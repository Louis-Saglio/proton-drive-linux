//! Real-account trial of `pdrive daemon` (ticket 023): the daemon syncs a temporary local folder
//! with `/proton-drive-linux-tests/daemon-<UTC time>` while files are created, edited, renamed,
//! moved and deleted on this side; it is stopped by `SIGTERM` in the middle of uploads, the same
//! kinds of changes are made "elsewhere" meanwhile, and the restarted daemon converges. `status`
//! and `filestatus` are checked along the way; the delays local → Proton and Proton → local, and
//! the requests per minute while idle, are measured.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis », and Louis's instruction of 01/12 (never spam Proton): a few small files,
//! **one** pass, every request counted (`--stats` of the daemon and of `init`, `traffic()` of the
//! probe) against a budget of [`BUDGET`]; the trial stops at the first warning or error of the
//! daemon (`Offline`, `Error`, a file not synced…), at the first retried request (a 429 among
//! them), or when the budget is spent. Run once per ticket, by hand, never at the same time as
//! another real test:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive --test live_daemon -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! The daemon runs with the production delays (`PDRIVE_DAEMON_TIMINGS` is refused against
//! Proton), the imported session, and a temporary `HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME` and
//! `XDG_RUNTIME_DIR`: Louis's state, trash and control socket are never touched. Every line it
//! writes is checked to hold no token.
//!
//! **One session, one process at a time.** The daemon holds the session file's lock for its whole
//! life, and two clients on one session could each rotate the other's tokens (BRIEF: a lost
//! refresh token loses the session, and no other may be opened). So the changes made "elsewhere"
//! are made while the daemon is stopped, by an in-process [`Probe`] opened for that step only
//! (sandboxed to the test folder, decrypting nothing outside the run's folder but the root's
//! names, downloading nothing); the restarted daemon finds them in the event stream. The delay
//! Proton → local is therefore measured from the restart, not from a change made while the daemon
//! polls: a second device would need a second session, which only a new sign-in gives.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`, short delays), and
//! the real trial runs it again first: if it fails against the fake, no real request is sent.

#![cfg(test)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use fake_proton::{DriveBuilder, FakeProton, FakeUser};
use pdrive_proton::account::{AccountKeys, ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
use pdrive_proton::drive::{
    BatchOutcome, DisplayPath, DriveClient, ListedNode, MyFiles, NewName, NodeKind, NodeState,
    Resolved, UnlockedFolder, list_folder, open_my_files, resolve_path,
};
use pdrive_proton::ids::LinkId;
use pdrive_proton::sandbox::{Sandbox, TEST_FOLDER_NAME};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore};
use rustix::process::{Pid, Signal, kill_process};

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// Requests to Proton (API and blocks) the whole trial may send (BRIEF, 01/12).
const BUDGET: u64 = 200;

/// The rehearsal's delays: the same scenario in seconds rather than minutes.
const FAST: &str = "poll_ms=300,settle_ms=300,settle_limit_ms=1500,offline_base_ms=300,\
                    offline_cap_ms=1000,attention_retry_ms=300,error_retry_ms=500,\
                    stop_grace_ms=2000,request_timeout_ms=3000,network_backoff_ms=100";

/// Polls in the idle window, where every poll must cost exactly one request.
const IDLE_POLLS: usize = 4;

/// Against Proton with the production delays, or against the fake server with short ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    Production,
    Rehearsal,
}

impl Pace {
    /// How long a step may take before the trial stops: a poll (30 s ±20 %), the 3 s read
    /// delay, a few runs.
    fn patience(self) -> Duration {
        match self {
            Self::Production => Duration::from_secs(150),
            Self::Rehearsal => Duration::from_secs(60),
        }
    }

    /// The shortest interval between two polls, jitter and a margin included.
    fn shortest_poll(self) -> Duration {
        match self {
            Self::Production => Duration::from_secs(23),
            Self::Rehearsal => Duration::from_millis(200),
        }
    }
}

struct Target<'a> {
    session: &'a Path,
    api_url: Option<String>,
    home: &'a Path,
    pace: Pace,
}

impl Target<'_> {
    fn local(&self) -> PathBuf {
        self.home.join("ProtonDrive")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The report, printed as it goes (`--nocapture`): what happened before a STOP is not lost.
struct Report(Vec<String>);

impl Report {
    fn line(&mut self, line: String) {
        println!("{line}");
        self.0.push(line);
    }
}

/// The token values of the session file as it is now, to check that no output shows them;
/// never printed.
fn secrets(session: &Path) -> Vec<String> {
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(session).unwrap()).unwrap();
    [
        "client_uid",
        "client_access_token",
        "client_refresh_token",
        "client_salted_key_pass",
    ]
    .iter()
    .filter_map(|field| document[field].as_str())
    .filter(|value| value.len() >= 8)
    .map(str::to_owned)
    .collect()
}

fn assert_no_secret(target: &Target<'_>, before: &[String], shown: &str, step: &str) {
    for secret in before.iter().chain(&secrets(target.session)) {
        assert!(
            !shown.contains(secret.as_str()),
            "STOP ({step}): a secret is in the output"
        );
    }
}

/// `daemon-20261201T031500Z`, from this machine's clock.
fn folder_name() -> String {
    let seconds = i64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "daemon-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

// =============================================================================================
// The cost
// =============================================================================================

/// What a `Stats:` line counts: requests to the API and block transfers, and how many of them
/// were retries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cost {
    requests: u64,
    blocks: u64,
    retried: u64,
}

impl Cost {
    fn total(self) -> u64 {
        self.requests + self.blocks
    }
}

/// `Stats: 42 requests to Proton (2 retried), 1 block transfer, …` (with or without the
/// daemon's level prefix).
fn cost(line: &str) -> Option<Cost> {
    let rest = line.split_once("Stats: ")?.1;
    let (requests, rest) = rest.split_once(' ')?;
    let rest = rest.split_once("to Proton (")?.1;
    let (retried, rest) = rest.split_once(" retried), ")?;
    let (blocks, _) = rest.split_once(' ')?;
    Some(Cost {
        requests: requests.parse().ok()?,
        blocks: blocks.parse().ok()?,
        retried: retried.parse().ok()?,
    })
}

/// The requests of the trial so far, but the running daemon's.
struct Budget {
    spent: u64,
}

impl Budget {
    fn add(&mut self, report: &mut Report, what: &str, cost: Cost) {
        assert_eq!(cost.retried, 0, "STOP ({what}): a request was retried");
        self.spent += cost.total();
        report.line(format!(
            "  cost of {what}: {} requests + {} block transfers; {} in all so far",
            cost.requests, cost.blocks, self.spent
        ));
        assert!(
            self.spent <= BUDGET,
            "STOP ({what}): {} requests, over the budget of {BUDGET}",
            self.spent
        );
    }
}

// =============================================================================================
// The binary
// =============================================================================================

fn environment(target: &Target<'_>, command: &mut Command) {
    command
        .env_remove("PDRIVE_API_URL")
        .env_remove("PDRIVE_DAEMON_TIMINGS")
        .env_remove("NOTIFY_SOCKET")
        .env("PDRIVE_SESSION_FILE", target.session)
        .env("HOME", target.home)
        .env("XDG_STATE_HOME", target.home.join("state"))
        .env("XDG_DATA_HOME", target.home.join("data"))
        .env("XDG_RUNTIME_DIR", target.home.join("runtime"));
    if let Some(url) = &target.api_url {
        command.env("PDRIVE_API_URL", url);
    }
}

/// Runs `pdrive args` in the local folder, which must succeed; its output.
fn pdrive(target: &Target<'_>, report: &mut Report, args: &[&str]) -> Output {
    let before = secrets(target.session);
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    command.args(args).current_dir(target.local());
    environment(target, &mut command);
    let output = command.output().unwrap();
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert_no_secret(target, &before, &shown, args.first().unwrap_or(&""));
    report.line(format!(
        "pdrive {}: exit {:?}",
        args.join(" "),
        output.status.code()
    ));
    for line in shown.lines() {
        report.line(format!("  {line}"));
    }
    assert!(
        output.status.success(),
        "STOP (pdrive {}): {shown}",
        args.join(" ")
    );
    output
}

/// `pdrive status`: must be `Up to date`, at once or within a run (the run of the step may still
/// be finishing when it is asked). pdrive's own writes on this side (a download, a local move)
/// no longer show as `Syncing` once that run is over (ticket 026, proved against the fake in
/// `daemon.rs`; this trial predates it).
fn up_to_date(target: &Target<'_>, report: &mut Report, step: &str) {
    let asked = Instant::now();
    loop {
        let output = pdrive(target, report, &["status"]);
        let shown = text(&output.stdout);
        if shown == "Up to date\n" {
            report.line(format!("  (after {:.1} s)", asked.elapsed().as_secs_f64()));
            return;
        }
        assert!(
            shown.starts_with("Syncing ") && asked.elapsed() < Duration::from_secs(20),
            "STOP ({step}): status {shown}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// `pdrive filestatus paths…`: each must be `up to date`.
fn files_up_to_date(target: &Target<'_>, report: &mut Report, step: &str, paths: &[&str]) {
    let mut args = vec!["filestatus"];
    args.extend_from_slice(paths);
    let output = pdrive(target, report, &args);
    let shown: BTreeMap<String, String> = text(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(path, state)| (path.to_owned(), state.trim().to_owned()))
        .collect();
    let expected: BTreeMap<String, String> = paths
        .iter()
        .map(|path| ((*path).to_owned(), "up to date".to_owned()))
        .collect();
    assert_eq!(shown, expected, "STOP ({step}): filestatus");
}

/// A running `pdrive daemon --stats`, its log collected line by line with the moment it came.
struct Daemon {
    child: Option<Child>,
    lines: Arc<Mutex<Vec<(Instant, String)>>>,
    started: Instant,
    patience: Duration,
}

/// The log's lines that tell what the sync did (`<6>Uploaded a.txt`), as opposed to its state.
fn effect(line: &str) -> Option<&str> {
    let line = line.strip_prefix("<6>")?;
    let state = [
        "Status: ",
        "Stats: ",
        "Connected to Proton Drive",
        "pdrive ",
        "Stopping",
        "Stopped",
        "The machine woke up",
    ];
    (!state.iter().any(|prefix| line.starts_with(prefix))).then_some(line)
}

impl Daemon {
    fn start(target: &Target<'_>, report: &mut Report) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(["daemon", "--stats"]);
        environment(target, &mut command);
        if target.pace == Pace::Rehearsal {
            command.env("PDRIVE_DAEMON_TIMINGS", FAST);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&lines);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                collected.lock().unwrap().push((Instant::now(), line));
            }
        });
        report.line("pdrive daemon --stats: started".to_owned());
        Self {
            child: Some(child),
            lines,
            started: Instant::now(),
            patience: target.pace.patience(),
        }
    }

    fn lines(&self) -> Vec<(Instant, String)> {
        self.lines.lock().unwrap().clone()
    }

    fn log(&self) -> String {
        self.lines()
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What it sent so far (its last `Stats:` line).
    fn cost(&self) -> Cost {
        self.lines()
            .iter()
            .rev()
            .find_map(|(_, line)| cost(line))
            .unwrap_or_default()
    }

    /// Stops the trial at the first warning or error, retried request, or spent budget.
    fn check(&self, budget: &Budget, step: &str) {
        let lines = self.lines();
        if let Some((_, line)) = lines
            .iter()
            .find(|(_, line)| line.starts_with("<3>") || line.starts_with("<4>"))
        {
            panic!("STOP ({step}): the daemon says `{line}`\n{}", self.log());
        }
        let cost = self.cost();
        assert_eq!(
            cost.retried,
            0,
            "STOP ({step}): a request was retried\n{}",
            self.log()
        );
        assert!(
            budget.spent + cost.total() <= BUDGET,
            "STOP ({step}): over the budget of {BUDGET} requests\n{}",
            self.log()
        );
    }

    /// Waits until `done` holds of the log, checking it all along.
    fn until(
        &self,
        budget: &Budget,
        step: &str,
        mut done: impl FnMut(&[(Instant, String)]) -> bool,
    ) {
        let deadline = Instant::now() + self.patience;
        loop {
            self.check(budget, step);
            if done(&self.lines()) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "STOP ({step}): waited too long\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn count(lines: &[(Instant, String)], needle: &str) -> usize {
        lines
            .iter()
            .filter(|(_, line)| line.contains(needle))
            .count()
    }

    /// Waits for each of `expected` effects after line `from`, then for `Up to date` after the
    /// last of them; every effect after `from` must be one of them, once. Returns when each was
    /// logged, and the index of the last line seen.
    fn effects(
        &self,
        budget: &Budget,
        report: &mut Report,
        step: &str,
        from: usize,
        expected: &[&str],
    ) -> (BTreeMap<String, Instant>, usize) {
        let mut seen: BTreeMap<String, Instant> = BTreeMap::new();
        let mut end = from;
        self.until(budget, step, |lines| {
            seen.clear();
            for (at, line) in lines.iter().skip(from) {
                if let Some(effect) = effect(line) {
                    assert!(
                        expected.contains(&effect) && !seen.contains_key(effect),
                        "STOP ({step}): unexpected `{effect}`\n{}",
                        self.log()
                    );
                    seen.insert(effect.to_owned(), *at);
                }
            }
            let last = lines
                .iter()
                .enumerate()
                .skip(from)
                .filter(|(_, (_, line))| effect(line).is_some())
                .map(|(index, _)| index)
                .max();
            let settled = seen.len() == expected.len()
                && last.is_some_and(|last| {
                    lines
                        .iter()
                        .skip(last)
                        .any(|(_, line)| line == "<6>Status: Up to date")
                });
            if settled {
                end = lines.len();
            }
            settled
        });
        for effect in expected {
            report.line(format!("  {effect}"));
        }
        (seen, end)
    }

    /// `SIGTERM`, then the exit; its log must end with `Stopped`, and hold no effect but those
    /// `allowed` (each once).
    fn stop(
        mut self,
        target: &Target<'_>,
        budget: &mut Budget,
        report: &mut Report,
        step: &str,
        allowed: &[&str],
    ) {
        let before = secrets(target.session);
        let mut child = self.child.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        kill_process(pid, Signal::TERM).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status: ExitStatus = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "STOP ({step}): still running");
            std::thread::sleep(Duration::from_millis(50));
        };
        // The reader thread ends with the pipe; give it a moment to take the last lines.
        std::thread::sleep(Duration::from_millis(200));
        let log = self.log();
        assert_no_secret(target, &before, &log, step);
        report.line(format!(
            "pdrive daemon: exit {:?} after {:.1} s",
            status.code(),
            self.started.elapsed().as_secs_f64()
        ));
        self.check(budget, step);
        assert!(status.success(), "STOP ({step}): {log}");
        assert!(log.ends_with("<6>Stopped"), "STOP ({step}): {log}");
        // What each run and poll cost, in order: `R12` a run, `P1` a poll.
        let mut previous = 0;
        let mut steps: Vec<String> = Vec::new();
        for line in log.lines() {
            if let Some(cost) = cost(line) {
                let kind = if line.ends_with("; after a poll") {
                    "P"
                } else {
                    "R"
                };
                steps.push(format!("{kind}{}", cost.total() - previous));
                previous = cost.total();
            }
        }
        report.line(format!(
            "  requests by run (R) and poll (P): {}",
            steps.join(" ")
        ));
        let effects: Vec<&str> = log.lines().filter_map(effect).collect();
        for done in &effects {
            assert!(
                allowed.contains(done)
                    && effects.iter().filter(|other| *other == done).count() == 1,
                "STOP ({step}): unexpected `{done}`\n{log}"
            );
        }
        budget.add(report, "the daemon", self.cost());
    }
}

impl Drop for Daemon {
    /// A trial that stops leaves the daemon as `SIGTERM` does, its action finished: never killed
    /// in the middle of a write if it can be helped.
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::TERM);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// What the local folder holds (`.pdrive` aside): `None` for a folder, a file's content.
fn local_tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(folder: &Path, prefix: &str, tree: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if prefix.is_empty() && name == ".pdrive" {
                continue;
            }
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.file_type().unwrap().is_dir() {
                tree.insert(path.clone(), None);
                walk(&entry.path(), &path, tree);
            } else {
                tree.insert(path, Some(std::fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut tree = BTreeMap::new();
    walk(root, "", &mut tree);
    tree
}

// =============================================================================================
// The probe
// =============================================================================================

/// An in-process client on the session file, for one step while the daemon is stopped (see the
/// module's documentation), sandboxed to the test folder.
struct Probe {
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open_probe(target: &Target<'_>) -> Probe {
    let store = FileSessionStore::open(target.session)
        .unwrap_or_else(|error| panic!("STOP (probe): cannot open the session: {error}"));
    let base = match &target.api_url {
        None => ApiBase::production(),
        Some(url) => ApiBase::loopback(url).unwrap(),
    };
    let client = AuthenticatedClient::new(
        ApiClient::new(base, NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .unwrap_or_else(|error| panic!("STOP (probe): {error}"));
    let user = fetch_user_info(&client).unwrap_or_else(|error| panic!("STOP (probe): {error}"));
    let account = unlock_account_keys(&client, &user.keys)
        .unwrap_or_else(|error| panic!("STOP (probe): {error}"));
    let my_files =
        open_my_files(&client, &account).unwrap_or_else(|error| panic!("STOP (probe): {error}"));
    Probe {
        client,
        account,
        my_files,
    }
}

/// The run's folder and what is active below it, by path from it.
struct Walk {
    run: Box<ListedNode>,
    nodes: BTreeMap<String, ListedNode>,
}

impl Walk {
    fn node(&self, path: &str) -> &ListedNode {
        self.nodes
            .get(path)
            .unwrap_or_else(|| panic!("STOP (probe): {path} is not in the run's folder"))
    }

    fn run_folder(&self) -> &UnlockedFolder {
        self.run.folder().unwrap()
    }

    /// Paths and kinds, `true` for a folder.
    fn shape(&self) -> BTreeMap<String, bool> {
        self.nodes
            .iter()
            .map(|(path, node)| (path.clone(), node.node().kind == NodeKind::Folder))
            .collect()
    }
}

fn name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

impl Probe {
    /// The test folder, listed from the root (its names are listed, never anything's content).
    fn test_folder(&self) -> ListedNode {
        let mut tests: Vec<ListedNode> = list_folder(
            &self.client,
            &self.account,
            &self.my_files,
            self.my_files.root(),
        )
        .unwrap_or_else(|error| panic!("STOP (probe, list the root): {error}"))
        .into_iter()
        .filter(|child| {
            child.node().state == NodeState::Active
                && child.folder().is_some()
                && child
                    .node()
                    .name
                    .as_ref()
                    .is_ok_and(|name| name.as_str() == TEST_FOLDER_NAME)
        })
        .collect();
        assert_eq!(
            tests.len(),
            1,
            "STOP (probe): the test folder is not there once"
        );
        tests.remove(0)
    }

    /// Writes confined to the test folder `tests`. Once the run's folder exists, its parent:
    /// the root is not listed again.
    fn drive<'a>(&'a self, tests: &LinkId) -> DriveClient<'a> {
        DriveClient::new(
            &self.client,
            &self.account,
            &self.my_files,
            Sandbox::TestFolder(tests.clone()),
        )
    }

    fn walk(&self, run: &str) -> Walk {
        let path = DisplayPath::parse(run).unwrap();
        let resolved = resolve_path(&self.client, &self.account, &self.my_files, &path)
            .unwrap_or_else(|error| panic!("STOP (probe, resolve {run}): {error}"));
        let Resolved::Node(run_node) = resolved else {
            panic!("STOP (probe): {run} is the root");
        };
        let mut nodes: BTreeMap<String, ListedNode> = BTreeMap::new();
        let mut pending: Vec<String> = vec![String::new()];
        while let Some(prefix) = pending.pop() {
            let folder = if prefix.is_empty() {
                run_node.folder()
            } else {
                nodes.get(&prefix).and_then(ListedNode::folder)
            }
            .unwrap_or_else(|| panic!("STOP (probe): a folder of the run does not unlock"));
            let children = list_folder(&self.client, &self.account, &self.my_files, folder)
                .unwrap_or_else(|error| panic!("STOP (probe, list): {error}"));
            for child in children {
                if child.node().state != NodeState::Active {
                    continue;
                }
                let name = child
                    .node()
                    .name
                    .as_ref()
                    .unwrap_or_else(|_| panic!("STOP (probe): a name of the run does not decrypt"))
                    .as_str()
                    .to_owned();
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if child.folder().is_some() {
                    pending.push(path.clone());
                }
                nodes.insert(path, child);
            }
        }
        Walk {
            run: run_node,
            nodes,
        }
    }

    /// What it sent, once it is no longer needed.
    fn close(self) -> Cost {
        let traffic = self.client.api().traffic();
        Cost {
            requests: traffic.api_requests,
            blocks: traffic.block_transfers,
            retried: traffic.retries,
        }
    }
}

// =============================================================================================
// The scenario
// =============================================================================================

/// The idle daemon: a window of [`IDLE_POLLS`] polls with no run between them, each costing one
/// request. A run in the window (the echo of pdrive's own writes, or a change elsewhere on the
/// volume) ends it at once, and the next poll starts a new one; three windows at most, and only
/// reported if none is quiet.
fn idle(daemon: &Daemon, target: &Target<'_>, budget: &Budget, report: &mut Report) {
    const POLL: &str = "; after a poll";
    const RUN: &str = "; after a run";
    for _ in 0..3 {
        let polls = Daemon::count(&daemon.lines(), POLL);
        daemon.until(budget, "idle", |lines| Daemon::count(lines, POLL) > polls);
        let first = daemon
            .lines()
            .iter()
            .rposition(|(_, line)| line.ends_with(POLL))
            .unwrap();
        daemon.until(budget, "idle", |lines| {
            let after = &lines[first..];
            Daemon::count(after, RUN) > 0 || Daemon::count(after, POLL) > IDLE_POLLS
        });
        let lines = daemon.lines();
        let window: Vec<&(Instant, String)> = lines[first..]
            .iter()
            .filter(|(_, line)| line.contains("Stats: "))
            .take(IDLE_POLLS + 1)
            .collect();
        if window.iter().any(|(_, line)| line.ends_with(RUN)) {
            report.line("  a run in the idle window: looking again from the next poll".to_owned());
            continue;
        }
        let costs: Vec<u64> = window
            .iter()
            .map(|(_, line)| cost(line).unwrap().total())
            .collect();
        let intervals: Vec<f64> = window
            .windows(2)
            .map(|pair| pair[1].0.duration_since(pair[0].0).as_secs_f64())
            .collect();
        let elapsed = window[IDLE_POLLS].0.duration_since(window[0].0);
        let requests = costs[IDLE_POLLS] - costs[0];
        report.line(format!(
            "  idle: {requests} requests in {:.1} s over {IDLE_POLLS} polls ({:.2} per minute); \
             intervals {intervals:.1?} s",
            elapsed.as_secs_f64(),
            f64::from(u32::try_from(requests).unwrap()) * 60.0 / elapsed.as_secs_f64()
        ));
        assert!(
            costs.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "STOP (idle): a poll cost more than one request: {costs:?}"
        );
        let shortest = target.pace.shortest_poll().as_secs_f64();
        assert!(
            intervals.iter().all(|interval| *interval >= shortest),
            "STOP (idle): polls closer than {shortest} s: {intervals:?}"
        );
        return;
    }
    report.line("  idle: no quiet window found (not measured)".to_owned());
}

fn scenario(target: &Target<'_>) -> Vec<String> {
    let started = Instant::now();
    let mut report = Report(Vec::new());
    let mut budget = Budget { spent: 0 };
    let run_name = folder_name();
    let run = format!("/{TEST_FOLDER_NAME}/{run_name}");
    let local = target.local();
    let runtime = target.home.join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(local.join("docs")).unwrap();
    let write = |path: &str, content: &[u8]| std::fs::write(local.join(path), content).unwrap();
    write("a.txt", b"alpha\n");
    write("docs/b.txt", b"bravo\n");
    report.line(format!("==== {run}"));

    report.line("== 1. the run's folder (probe), init".to_owned());
    let probe = open_probe(target);
    let tests = probe.test_folder();
    probe
        .drive(&tests.node().link_id)
        .create_folder(tests.folder().unwrap(), &name(&run_name))
        .unwrap_or_else(|error| panic!("STOP (mkdir): {error}"));
    drop(tests);
    budget.add(&mut report, "the probe", probe.close());
    let output = pdrive(
        target,
        &mut report,
        &[
            "init",
            "--local",
            local.to_str().unwrap(),
            "--remote",
            &run,
            "--stats",
        ],
    );
    let init_cost = cost(&text(&output.stderr)).expect("init --stats prints its cost");
    budget.add(&mut report, "init", init_cost);

    report.line("== 2. start: first upload".to_owned());
    let daemon = Daemon::start(target, &mut report);
    let first_upload = [
        "Uploaded a.txt",
        "Created folder docs in Proton Drive",
        "Uploaded docs/b.txt",
    ];
    let (seen, _) = daemon.effects(&budget, &mut report, "first upload", 0, &first_upload);
    let last = seen.values().max().unwrap();
    report.line(format!(
        "  first upload done {:.1} s after the start",
        last.duration_since(daemon.started).as_secs_f64()
    ));
    up_to_date(target, &mut report, "first upload");
    files_up_to_date(
        target,
        &mut report,
        "first upload",
        &["a.txt", "docs", "docs/b.txt"],
    );

    report.line("== 3. idle".to_owned());
    idle(&daemon, target, &budget, &mut report);

    report.line("== 4. edit, rename and move, delete here".to_owned());
    let from = daemon.lines().len();
    let changed = Instant::now();
    write("a.txt", b"alpha, edited here\n");
    std::fs::rename(local.join("docs/b.txt"), local.join("b-moved.txt")).unwrap();
    std::fs::remove_dir(local.join("docs")).unwrap();
    let changes_here = [
        "Uploaded a new version of a.txt",
        "Moved docs/b.txt to b-moved.txt in Proton Drive",
        "Moved to Proton Drive's trash: docs (deleted here)",
    ];
    let (seen, _) = daemon.effects(&budget, &mut report, "changes here", from, &changes_here);
    for (effect, at) in &seen {
        report.line(format!(
            "  local → Proton: {:.1} s for `{effect}`",
            at.duration_since(changed).as_secs_f64()
        ));
    }
    up_to_date(target, &mut report, "changes here");
    files_up_to_date(
        target,
        &mut report,
        "changes here",
        &["a.txt", "b-moved.txt"],
    );

    report.line("== 5. SIGTERM during an upload".to_owned());
    let from = daemon.lines().len();
    write("e1.txt", b"echo 1\n");
    write("e2.txt", b"echo 2\n");
    daemon.until(&budget, "upload before SIGTERM", |lines| {
        lines
            .iter()
            .skip(from)
            .any(|(_, line)| line.starts_with("<6>Uploaded e"))
    });
    // One upload done, the other most likely under way: the signal lands during it, which is let
    // finish; a stop between the two leaves it for the restart.
    let mut allowed: Vec<&str> = first_upload.to_vec();
    allowed.extend(changes_here);
    allowed.extend(["Uploaded e1.txt", "Uploaded e2.txt"]);
    daemon.stop(target, &mut budget, &mut report, "SIGTERM", &allowed);

    // Which upload the stop left for the restart: what Proton has (the probe's walk).
    report.line("== 6. changed elsewhere while stopped (probe)".to_owned());
    let probe = open_probe(target);
    let walk = probe.walk(&run);
    let drive = probe.drive(walk.run.node().parent.as_ref().unwrap());
    let content = b"made elsewhere\n";
    drive
        .upload_new(
            walk.run_folder(),
            &name("elsewhere.txt"),
            &mut &content[..],
            ByteCount::new(u64::try_from(content.len()).unwrap()),
            None,
        )
        .unwrap_or_else(|error| panic!("STOP (upload elsewhere): {error}"));
    drive
        .rename(
            walk.node("b-moved.txt").node(),
            walk.run_folder(),
            &name("b-elsewhere.txt"),
        )
        .unwrap_or_else(|error| panic!("STOP (rename elsewhere): {error}"));
    let outcomes = drive
        .trash(&[walk.node("a.txt").node()])
        .unwrap_or_else(|error| panic!("STOP (trash elsewhere): {error}"));
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| *outcome == BatchOutcome::Done),
        "STOP (trash elsewhere): {outcomes:?}"
    );
    let left: Vec<&str> = ["e1.txt", "e2.txt"]
        .into_iter()
        .filter(|file| !walk.nodes.contains_key(*file))
        .collect();
    drop((drive, walk));
    budget.add(&mut report, "the probe", probe.close());
    report.line(format!("  left for the restart: {left:?}"));

    report.line("== 7. restart: what was left, and what changed elsewhere".to_owned());
    let daemon = Daemon::start(target, &mut report);
    let mut expected: Vec<String> = left.iter().map(|file| format!("Uploaded {file}")).collect();
    expected.extend(
        [
            "Downloaded elsewhere.txt",
            "Moved b-moved.txt to b-elsewhere.txt",
            "Moved to the trash: a.txt (deleted in Proton Drive)",
        ]
        .map(str::to_owned),
    );
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    let (seen, _) = daemon.effects(&budget, &mut report, "restart", 0, &expected);
    for (effect, at) in &seen {
        report.line(format!(
            "  {:.1} s after the restart: `{effect}`",
            at.duration_since(daemon.started).as_secs_f64()
        ));
    }
    up_to_date(target, &mut report, "restart");
    files_up_to_date(
        target,
        &mut report,
        "restart",
        &["elsewhere.txt", "b-elsewhere.txt", "e2.txt"],
    );
    daemon.stop(target, &mut budget, &mut report, "last stop", &expected);

    report.line("== 8. both sides, then the run's folder to Proton's trash (probe)".to_owned());
    let expected_local: BTreeMap<String, Option<Vec<u8>>> = [
        ("b-elsewhere.txt", &b"bravo\n"[..]),
        ("e1.txt", b"echo 1\n"),
        ("e2.txt", b"echo 2\n"),
        ("elsewhere.txt", b"made elsewhere\n"),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), Some(content.to_vec())))
    .collect();
    assert_eq!(local_tree(&local), expected_local, "STOP (local tree)");
    assert_eq!(
        std::fs::read(target.home.join("data/Trash/files/a.txt")).unwrap(),
        b"alpha, edited here\n",
        "STOP (a.txt is not in the temporary XDG trash)"
    );
    let probe = open_probe(target);
    let walk = probe.walk(&run);
    let expected_remote: BTreeMap<String, bool> = expected_local
        .keys()
        .map(|path| (path.clone(), false))
        .collect();
    assert_eq!(walk.shape(), expected_remote, "STOP (remote tree)");
    let outcomes = probe
        .drive(walk.run.node().parent.as_ref().unwrap())
        .trash(&[walk.run.node()])
        .unwrap_or_else(|error| panic!("STOP (trash the run's folder): {error}"));
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| *outcome == BatchOutcome::Done),
        "STOP (trash the run's folder): {outcomes:?}"
    );
    drop(walk);
    budget.add(&mut report, "the probe", probe.close());
    report.line(format!(
        "total: {} requests to Proton (budget {BUDGET}), {:.1} s",
        budget.spent,
        started.elapsed().as_secs_f64()
    ));
    report.0
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn daemon_on_the_real_account() {
    let Some(session) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    let session = PathBuf::from(session);
    // The rehearsal first: if the scenario fails against the fake, no real request is sent.
    rehearsal_against_the_fake_server();

    let home = tempfile::tempdir().unwrap();
    let target = Target {
        session: &session,
        api_url: None,
        home: home.path(),
        pace: Pace::Production,
    };
    println!("==== the real account");
    scenario(&target);
}

#[test]
fn rehearsal_against_the_fake_server() {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    let fake = FakeProton::start(FakeUser {
        drive: Some(drive.build()),
        ..user
    })
    .unwrap();
    let tokens = fake.open_session();
    let home = tempfile::tempdir().unwrap();
    // A folder of its own: a session file's lock is on its folder.
    let session = home.path().join("session/session.json");
    std::fs::create_dir_all(session.parent().unwrap()).unwrap();
    let document = serde_json::json!({
        "client_uid": tokens.uid,
        "client_access_token": tokens.access_token,
        "client_refresh_token": tokens.refresh_token,
        "client_salted_key_pass": KEY_PASSPHRASE_BASE64,
        "username": "alice",
    });
    std::fs::write(&session, document.to_string()).unwrap();
    let target = Target {
        session: &session,
        api_url: Some(fake.base_url().to_owned()),
        home: home.path(),
        pace: Pace::Rehearsal,
    };
    std::fs::create_dir_all(target.local()).unwrap();
    let mut setup = Report(Vec::new());
    pdrive(
        &target,
        &mut setup,
        &["mkdir", &format!("/{TEST_FOLDER_NAME}")],
    );
    let before = fake.requests().len();
    println!("==== rehearsal against the fake server");
    let report = scenario(&target);
    // What the trial counted is exactly what the fake received: the budget holds.
    let total = report
        .last()
        .and_then(|line| line.strip_prefix("total: "))
        .and_then(|line| line.split_once(' '))
        .and_then(|(count, _)| count.parse::<usize>().ok())
        .unwrap();
    assert_eq!(total, fake.requests().len() - before);
}
