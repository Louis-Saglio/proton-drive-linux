//! Real-account trial of `pdrive sync --once` (ticket 016): the binary syncs a temporary local
//! folder with `/proton-drive-linux-tests/run-<UTC time>` through a scenario that exercises
//! uploads, downloads, a conflict, renames, moves, both trashes, a restore and the event stream.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis ». Run once per ticket, by hand, never at the same time as another real test:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive --test live_sync -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! The binary runs with the imported session and a temporary `HOME`, `XDG_STATE_HOME` and
//! `XDG_DATA_HOME`: Louis's own state database and trash are never touched. Every output is
//! checked to hold no token. Changes "made elsewhere" are made by the binary's diagnostic
//! commands (`put`, `mv`, `rm`), each one process like another device, and the restore from
//! Proton's trash by an in-process [`Probe`] — sandboxed to the test folder like the binary.
//!
//! The probe also measures what the binary cannot see: how long after a write its event is in the
//! volume's stream, which event types the server gives for each kind of change (note 10,
//! uncertainties 2 to 4), and whether a read by ID made as soon as the event is there is already
//! fresh (the 3 s read delay of `remote/proton.rs` is an assumption of note 10). It is opened for
//! one step and dropped before the binary runs again: two live clients on one session file
//! would each hold tokens that the other may rotate, and a lost refresh token loses the session
//! (BRIEF). It decrypts nothing outside the run's folder (the root's names aside, which
//! resolving a path lists), downloads nothing, and prints no ID.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`) first, and the
//! real trial runs it again first: if it fails against the fake, no real request is sent.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime};

use fake_proton::{DriveBuilder, FakeProton, FakeUser};
use pdrive_proton::account::{AccountKeys, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
use pdrive_proton::drive::{
    BatchOutcome, DisplayPath, DriveClient, ListedNode, MyFiles, NodeKind, NodeRead, NodeState,
    RemoteNode, UnlockedFolder, list_folder, open_my_files, read_nodes, resolve_path,
};
use pdrive_proton::events::{EventKind, EventPage, Pagination, events_since, latest_event};
use pdrive_proton::ids::{EventId, LinkId, RevisionId};
use pdrive_proton::sandbox::{Sandbox, TEST_FOLDER_NAME};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore};

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// How long the probe waits for an event, then for a fresh read, before reporting it missing.
const EVENT_TIMEOUT: Duration = Duration::from_secs(60);
const FRESH_TIMEOUT: Duration = Duration::from_secs(30);
/// Between two polls of the probe: two requests a second at most, far below the pace.
const POLL: Duration = Duration::from_millis(500);

/// Where the binary talks to, with which session, and its temporary home.
struct Target<'a> {
    session: &'a Path,
    api_url: Option<String>,
    home: &'a Path,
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

/// `run-20261128T031500Z`, from this machine's clock.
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
        "run-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

// =============================================================================================
// The binary
// =============================================================================================

/// Runs `pdrive args`; stops at the first output that shows a secret.
fn pdrive(target: &Target<'_>, args: &[&str]) -> Output {
    let before = secrets(target.session);
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    command
        .args(args)
        .env_remove("PDRIVE_API_URL")
        .env("PDRIVE_SESSION_FILE", target.session)
        .env("HOME", target.home)
        .env("XDG_STATE_HOME", target.home.join("state"))
        .env("XDG_DATA_HOME", target.home.join("data"));
    if let Some(url) = &target.api_url {
        command.env("PDRIVE_API_URL", url);
    }
    let output = command.output().unwrap();
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    for secret in before.iter().chain(&secrets(target.session)) {
        assert!(
            !shown.contains(secret.as_str()),
            "STOP (pdrive {}): a secret is in the output",
            args.first().unwrap_or(&"")
        );
    }
    output
}

/// Runs `pdrive args`, which must succeed; its standard output. The `Stats:` line of a sync goes
/// to the report.
fn succeed(target: &Target<'_>, report: &mut Report, args: &[&str]) -> String {
    let started = Instant::now();
    let output = pdrive(target, args);
    let elapsed = started.elapsed().as_secs_f64();
    assert!(
        output.status.success(),
        "STOP (pdrive {}): exit {:?}: {}{}",
        args.join(" "),
        output.status.code(),
        text(&output.stdout),
        text(&output.stderr)
    );
    report.line(format!(
        "pdrive {}: exit 0 in {elapsed:.2} s",
        args.join(" ")
    ));
    let stdout = text(&output.stdout);
    for line in stdout.lines().chain(text(&output.stderr).lines()) {
        report.line(format!("  {line}"));
    }
    stdout
}

const SYNC: [&str; 3] = ["sync", "--once", "--stats"];

/// The lines a sync printed, "Up to date" aside, must each match one of `expected` (a prefix),
/// and each of `expected` must match one: nothing more happened than the step asked for.
fn exactly(step: &str, printed: &str, expected: &[&str]) {
    let lines: Vec<&str> = printed
        .lines()
        .filter(|line| *line != "Up to date")
        .collect();
    for line in &lines {
        assert!(
            expected.iter().any(|prefix| line.starts_with(prefix)),
            "STOP ({step}): unexpected `{line}` in\n{printed}"
        );
    }
    for prefix in expected {
        assert!(
            lines.iter().any(|line| line.starts_with(prefix)),
            "STOP ({step}): `{prefix}` missing from\n{printed}"
        );
    }
}

/// `sync --once` until its outputs, together, hold every `expected` line and end up to date: the
/// events of a change made elsewhere may reach the stream a few seconds after the change. A run
/// may end `Incomplete` only while Proton's changes "are still being checked".
fn sync_until(target: &Target<'_>, report: &mut Report, step: &str, expected: &[&str]) -> String {
    let started = Instant::now();
    let mut printed = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(10));
        }
        let run_started = Instant::now();
        let output = pdrive(target, &SYNC);
        let stdout = text(&output.stdout);
        let stderr = text(&output.stderr);
        report.line(format!(
            "pdrive sync --once --stats: exit {:?} in {:.2} s",
            output.status.code(),
            run_started.elapsed().as_secs_f64()
        ));
        for line in stdout.lines().chain(stderr.lines()) {
            report.line(format!("  {line}"));
        }
        let still_checking = stderr.contains("still being checked");
        assert!(
            output.status.success() || still_checking,
            "STOP ({step}): exit {:?}: {stdout}{stderr}",
            output.status.code()
        );
        assert!(
            stderr.lines().all(|line| line.starts_with("Stats: ")) || still_checking,
            "STOP ({step}): {stderr}"
        );
        printed.push_str(&stdout);
        let seen = expected
            .iter()
            .all(|prefix| printed.lines().any(|line| line.starts_with(prefix)));
        if seen && output.status.success() {
            report.line(format!(
                "  (seen after {} run(s), {:.1} s)",
                attempt + 1,
                started.elapsed().as_secs_f64()
            ));
            exactly(step, &printed, expected);
            return printed;
        }
    }
    panic!("STOP ({step}): not seen after 4 runs:\n{printed}");
}

/// The conflict copy of `stem.txt` among `names`.
fn conflict_copy<'n>(names: impl Iterator<Item = &'n String>, stem: &str) -> String {
    let copies: Vec<&String> = names
        .filter(|name| name.starts_with(&format!("{stem} (conflicted copy ")))
        .collect();
    assert_eq!(copies.len(), 1, "STOP (conflict copy): {copies:?}");
    copies[0].clone()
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

/// An in-process client on the session file, for one step (see the module's documentation).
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

/// The run's folder and what is active below it, by path from it, folders with their keys.
struct Walk {
    run: Box<ListedNode>,
    nodes: BTreeMap<String, ListedNode>,
}

impl Walk {
    fn folder(&self, link: &LinkId) -> Option<&UnlockedFolder> {
        if *link == self.run.node().link_id {
            return self.run.folder();
        }
        self.nodes
            .values()
            .find(|node| node.node().link_id == *link)
            .and_then(ListedNode::folder)
    }

    fn link(&self, path: &str) -> Option<LinkId> {
        self.nodes.get(path).map(|node| node.node().link_id.clone())
    }

    /// Paths and kinds, `true` for a folder.
    fn shape(&self) -> BTreeMap<String, bool> {
        self.nodes
            .iter()
            .map(|(path, node)| (path.clone(), node.node().kind == NodeKind::Folder))
            .collect()
    }
}

impl Probe {
    fn cursor(&self) -> EventId {
        latest_event(&self.client, self.my_files.volume())
            .unwrap_or_else(|error| panic!("STOP (probe, latest event): {error}"))
    }

    fn walk(&self, run: &str) -> Walk {
        let path = DisplayPath::parse(run).unwrap();
        let resolved = resolve_path(&self.client, &self.account, &self.my_files, &path)
            .unwrap_or_else(|error| panic!("STOP (probe, resolve {run}): {error}"));
        let pdrive_proton::drive::Resolved::Node(run_node) = resolved else {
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

    /// `link`, read by ID: in Proton's trash, named `name`, its parent a folder of the run. By
    /// ID rather than by listing: whether a listing still shows a trashed child is not what this
    /// trial is about.
    fn trashed(&self, walk: &Walk, link: &LinkId, name: &str) -> RemoteNode {
        let mut reads = read_nodes(
            &self.client,
            &self.account,
            &self.my_files,
            std::slice::from_ref(link),
            &|parent| walk.folder(parent),
        )
        .unwrap_or_else(|error| panic!("STOP (probe, read by ID): {error}"));
        let Some(NodeRead::Decoded(listed)) = reads.remove(link) else {
            panic!("STOP (probe): {name} is not readable in the run's folder");
        };
        let node = listed.into_node();
        assert!(
            node.state == NodeState::Trashed
                && node.name.as_ref().is_ok_and(|found| found.as_str() == name),
            "STOP (probe): {name} is not in Proton's trash"
        );
        node
    }

    /// Restores `link` (`name`, below the run) from Proton's trash, as Louis would from the web
    /// app.
    fn restore(&self, run: &str, link: &LinkId, name: &str) {
        let path = name;
        let root_children = list_folder(
            &self.client,
            &self.account,
            &self.my_files,
            self.my_files.root(),
        )
        .unwrap_or_else(|error| panic!("STOP (probe, list the root): {error}"));
        let mut tests: Vec<LinkId> = root_children
            .iter()
            .filter(|child| {
                child.node().state == NodeState::Active
                    && child.folder().is_some()
                    && child
                        .node()
                        .name
                        .as_ref()
                        .is_ok_and(|name| name.as_str() == TEST_FOLDER_NAME)
            })
            .map(|child| child.node().link_id.clone())
            .collect();
        assert_eq!(
            tests.len(),
            1,
            "STOP (probe): the test folder is not there once"
        );
        let drive = DriveClient::new(
            &self.client,
            &self.account,
            &self.my_files,
            Sandbox::TestFolder(tests.remove(0)),
        );
        let walk = self.walk(run);
        let node = self.trashed(&walk, link, name);
        let outcomes = drive
            .restore(&[&node])
            .unwrap_or_else(|error| panic!("STOP (probe, restore {path}): {error}"));
        assert_eq!(
            outcomes,
            [(node.link_id.clone(), BatchOutcome::Done)],
            "STOP (probe, restore {path})"
        );
    }

    /// Reads `links` by ID, decrypted when their parent is a folder of `walk`.
    fn read(&self, walk: &Walk, links: &[LinkId]) -> HashMap<LinkId, Seen> {
        read_nodes(
            &self.client,
            &self.account,
            &self.my_files,
            links,
            &|parent| walk.folder(parent),
        )
        .unwrap_or_else(|error| panic!("STOP (probe, read by ID): {error}"))
        .into_iter()
        .map(|(link, read)| {
            let seen = match read {
                NodeRead::Decoded(listed) => {
                    let node = listed.node();
                    Seen {
                        parent: node.parent.clone(),
                        kind: node.kind,
                        state: node.state,
                        revision: node.revision.clone(),
                        name: node.name.as_ref().ok().map(|name| name.as_str().to_owned()),
                    }
                }
                NodeRead::Locked(locked) => Seen {
                    parent: locked.parent,
                    kind: locked.kind,
                    state: locked.state,
                    revision: locked.revision,
                    name: None,
                },
            };
            (link, seen)
        })
        .collect()
    }
}

/// A node as a read by ID gives it.
#[derive(Debug)]
struct Seen {
    parent: Option<LinkId>,
    kind: NodeKind,
    state: NodeState,
    revision: Option<RevisionId>,
    /// `None` when its parent's key was not at hand.
    name: Option<String>,
}

/// What a fresh read of a changed node shows.
#[derive(Debug, Clone)]
enum Expect {
    /// Active, and a file has a revision: created (or restored).
    Active,
    /// A revision other than this one.
    Revised(RevisionId),
    /// This name (its parent unlocked by the walk).
    Named(String),
    /// Below this folder.
    Under(LinkId),
    Trashed,
}

impl Expect {
    fn holds(&self, seen: Option<&Seen>) -> bool {
        let Some(seen) = seen else {
            return false;
        };
        match self {
            Self::Active => {
                seen.state == NodeState::Active
                    && (seen.kind == NodeKind::Folder || seen.revision.is_some())
            }
            Self::Revised(before) => seen.revision.as_ref().is_some_and(|now| now != before),
            Self::Named(name) => seen.name.as_deref() == Some(name.as_str()),
            Self::Under(parent) => seen.parent.as_ref() == Some(parent),
            Self::Trashed => seen.state == NodeState::Trashed,
        }
    }
}

/// Which node a watch is about.
enum Subject {
    /// Known before the change, by its link.
    Known(LinkId),
    /// Created by the change: found by its path below the run once it is listed.
    New(String),
}

struct Watch {
    label: String,
    subject: Subject,
    expect: Expect,
}

fn watch(label: &str, subject: Subject, expect: Expect) -> Watch {
    Watch {
        label: label.to_owned(),
        subject,
        expect,
    }
}

/// What a step needs to know before its change: the stream's cursor and the run's tree.
struct Before {
    cursor: EventId,
    links: BTreeMap<String, LinkId>,
    revisions: BTreeMap<String, RevisionId>,
}

fn before(target: &Target<'_>, run: &str) -> Before {
    let probe = open_probe(target);
    // The cursor first: whatever happens after it is in the stream from it.
    let cursor = probe.cursor();
    let walk = probe.walk(run);
    Before {
        cursor,
        links: walk
            .nodes
            .iter()
            .map(|(path, node)| (path.clone(), node.node().link_id.clone()))
            .collect(),
        revisions: walk
            .nodes
            .iter()
            .filter_map(|(path, node)| Some((path.clone(), node.node().revision.clone()?)))
            .collect(),
    }
}

impl Before {
    fn link(&self, path: &str) -> LinkId {
        self.links
            .get(path)
            .cloned()
            .unwrap_or_else(|| panic!("STOP: {path} is not in the run"))
    }

    fn revision(&self, path: &str) -> RevisionId {
        self.revisions
            .get(path)
            .cloned()
            .unwrap_or_else(|| panic!("STOP: {path} has no revision"))
    }
}

/// After a change that ended at `ended`: when each watched node's event is in the stream (from
/// `cursor`), which types, and whether a read by ID right then is fresh. Measures only: what the
/// sync makes of it is checked by the scenario.
fn observe(
    target: &Target<'_>,
    report: &mut Report,
    run: &str,
    cursor: &EventId,
    ended: Instant,
    watches: &[Watch],
) {
    let probe = open_probe(target);
    let mut walk = probe.walk(run);
    let mut links: Vec<Option<LinkId>> = Vec::new();
    for item in watches {
        links.push(match &item.subject {
            Subject::Known(link) => Some(link.clone()),
            Subject::New(path) => walk.link(path),
        });
    }
    // A creation is found by listing: wait until the listing shows it.
    while links.iter().any(Option::is_none) && ended.elapsed() < EVENT_TIMEOUT {
        std::thread::sleep(POLL);
        walk = probe.walk(run);
        for (link, item) in links.iter_mut().zip(watches) {
            if let (None, Subject::New(path)) = (&link, &item.subject) {
                *link = walk.link(path);
            }
        }
    }
    let listed_after = ended.elapsed();
    let links: Vec<LinkId> = links
        .into_iter()
        .zip(watches)
        .map(|(link, item)| {
            link.unwrap_or_else(|| panic!("STOP (probe): {} never listed", item.label))
        })
        .collect();

    // The stream, from the cursor, until every watched link has an event.
    let mut cursor = cursor.clone();
    let mut kinds: HashMap<LinkId, Vec<EventKind>> = HashMap::new();
    let mut others = 0_usize;
    let mut first_seen: HashMap<LinkId, Duration> = HashMap::new();
    let mut poll = |cursor: &mut EventId,
                    kinds: &mut HashMap<LinkId, Vec<EventKind>>,
                    first_seen: &mut HashMap<LinkId, Duration>,
                    others: &mut usize| {
        loop {
            let page = events_since(&probe.client, probe.my_files.volume(), cursor)
                .unwrap_or_else(|error| panic!("STOP (probe, events): {error}"));
            match page {
                EventPage::Refresh { latest } => {
                    report.line("  probe: the stream answered Refresh".to_owned());
                    *cursor = latest;
                    return;
                }
                EventPage::Events {
                    events,
                    next,
                    pagination,
                } => {
                    for event in events {
                        match event.link.filter(|link| links.contains(link)) {
                            Some(link) => {
                                first_seen.entry(link.clone()).or_insert(ended.elapsed());
                                kinds.entry(link).or_default().push(event.kind);
                            }
                            None => *others += 1,
                        }
                    }
                    let moved = next != *cursor;
                    *cursor = next;
                    if pagination == Pagination::Last || !moved {
                        return;
                    }
                }
            }
        }
    };
    loop {
        poll(&mut cursor, &mut kinds, &mut first_seen, &mut others);
        if links.iter().all(|link| kinds.contains_key(link)) || ended.elapsed() > EVENT_TIMEOUT {
            break;
        }
        std::thread::sleep(POLL);
    }
    let events_at = ended.elapsed();

    // Read by ID at once, then until fresh.
    let mut reads = 0_u32;
    let fresh_at = loop {
        reads += 1;
        let seen = probe.read(&walk, &links);
        let fresh = watches
            .iter()
            .zip(&links)
            .all(|(item, link)| item.expect.holds(seen.get(link)));
        if fresh {
            break Some(ended.elapsed());
        }
        if ended.elapsed() > events_at + FRESH_TIMEOUT {
            break None;
        }
        std::thread::sleep(POLL);
    };
    // Late events of the same change (a second type for one write).
    // The fake server writes its events with the change: nothing comes late there.
    if target.api_url.is_none() {
        std::thread::sleep(Duration::from_secs(2));
    }
    poll(&mut cursor, &mut kinds, &mut first_seen, &mut others);

    for (item, link) in watches.iter().zip(&links) {
        let seen = match first_seen.get(link) {
            Some(at) => format!("event after {:.1} s", at.as_secs_f64()),
            None => format!("NO EVENT within {:.0} s", EVENT_TIMEOUT.as_secs_f64()),
        };
        report.line(format!(
            "  probe: {}: {seen}, types {:?}",
            item.label,
            kinds.get(link).cloned().unwrap_or_default()
        ));
    }
    report.line(format!(
        "  probe: listed after {:.1} s; all events after {:.1} s; read by ID {} ({} read(s)); {} \
         other event(s) on the volume",
        listed_after.as_secs_f64(),
        events_at.as_secs_f64(),
        match fresh_at {
            Some(at) if reads == 1 => format!("fresh at once ({:.1} s)", at.as_secs_f64()),
            Some(at) => format!("STALE at first, fresh after {:.1} s", at.as_secs_f64()),
            None => format!("STILL STALE after {:.0} s", FRESH_TIMEOUT.as_secs_f64()),
        },
        reads,
        others
    ));
}

// =============================================================================================
// The scenario
// =============================================================================================

/// The scenario, in the temporary home of `target`. Returns the report.
#[expect(
    clippy::too_many_lines,
    reason = "the steps of the trial, in order, each checked before the next"
)]
fn scenario(target: &Target<'_>) -> Vec<String> {
    let mut report = Report(Vec::new());
    let run = format!("/{TEST_FOLDER_NAME}/{}", folder_name());
    let local = target.home.join("ProtonDrive");
    let scratch = target.home.join("scratch");
    std::fs::create_dir_all(local.join("docs/old")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let write = |path: &str, content: &[u8]| std::fs::write(local.join(path), content).unwrap();
    write("a.txt", b"a, version 1\n");
    write("e.txt", b"e\n");
    write("f.txt", b"f\n");
    write("docs/b.txt", b"b, version 1\n");
    write("docs/c.txt", b"c, version 1\n");
    write("docs/old/d.txt", b"d\n");
    let started = Instant::now();
    let elsewhere = |report: &mut Report, args: &[&str]| -> Instant {
        succeed(target, report, args);
        Instant::now()
    };
    let put = |report: &mut Report, path: &str, content: &[u8], replace: bool| -> Instant {
        let source = scratch.join("upload");
        std::fs::write(&source, content).unwrap();
        let destination = format!("{run}/{path}");
        let mut args = vec!["put"];
        if replace {
            args.push("--replace");
        }
        args.push(source.to_str().unwrap());
        args.push(&destination);
        elsewhere(report, &args)
    };

    // 1. The first sync uploads the tree; the echo of our own writes is measured.
    report.line("== 1. init and first upload".to_owned());
    succeed(target, &mut report, &["mkdir", &run]);
    succeed(
        target,
        &mut report,
        &["init", "--local", local.to_str().unwrap(), "--remote", &run],
    );
    let step = before(target, &run);
    let first = succeed(target, &mut report, &SYNC);
    let ended = Instant::now();
    exactly(
        "first sync",
        &first,
        &[
            "Uploaded a.txt",
            "Uploaded e.txt",
            "Uploaded f.txt",
            "Created folder docs in Proton Drive",
            "Uploaded docs/b.txt",
            "Uploaded docs/c.txt",
            "Created folder docs/old in Proton Drive",
            "Uploaded docs/old/d.txt",
        ],
    );
    assert!(first.ends_with("Up to date\n"), "STOP (first sync)");
    let uploaded = [
        "a.txt",
        "e.txt",
        "f.txt",
        "docs",
        "docs/b.txt",
        "docs/c.txt",
        "docs/old",
        "docs/old/d.txt",
    ];
    let watches: Vec<Watch> = uploaded
        .iter()
        .map(|path| watch(path, Subject::New((*path).to_owned()), Expect::Active))
        .collect();
    observe(target, &mut report, &run, &step.cursor, ended, &watches);

    // 2. Nothing to do: the echo is absorbed.
    report.line("== 2. second sync, nothing to do".to_owned());
    let second = succeed(target, &mut report, &SYNC);
    assert_eq!(second, "Up to date\n", "STOP (second sync)");

    // 3. One-sided edits, and a file created elsewhere.
    report.line("== 3. edits on one side each, a file created elsewhere".to_owned());
    write("docs/c.txt", b"c, version 2, edited here\n");
    let step = before(target, &run);
    let ended = put(&mut report, "docs/new.txt", b"new, made elsewhere\n", false);
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "put docs/new.txt (creation)",
            Subject::New("docs/new.txt".to_owned()),
            Expect::Active,
        )],
    );
    let step = before(target, &run);
    let ended = put(
        &mut report,
        "docs/b.txt",
        b"b, version 2, edited elsewhere\n",
        true,
    );
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "put --replace docs/b.txt (revision)",
            Subject::Known(step.link("docs/b.txt")),
            Expect::Revised(step.revision("docs/b.txt")),
        )],
    );
    sync_until(
        target,
        &mut report,
        "one-sided edits",
        &[
            "Uploaded a new version of docs/c.txt",
            "Downloaded docs/new.txt",
            "Downloaded a new version of docs/b.txt",
        ],
    );
    assert_eq!(
        std::fs::read(local.join("docs/new.txt")).unwrap(),
        b"new, made elsewhere\n",
        "STOP (one-sided edits): docs/new.txt"
    );
    assert_eq!(
        std::fs::read(local.join("docs/b.txt")).unwrap(),
        b"b, version 2, edited elsewhere\n",
        "STOP (one-sided edits): docs/b.txt"
    );

    // 4. The same file edited on both sides: a conflict copy, on both sides.
    report.line("== 4. edited on both sides".to_owned());
    write("a.txt", b"a, version 2, edited here\n");
    let step = before(target, &run);
    let ended = put(
        &mut report,
        "a.txt",
        b"a, version 2, edited elsewhere\n",
        true,
    );
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "put --replace a.txt (revision)",
            Subject::Known(step.link("a.txt")),
            Expect::Revised(step.revision("a.txt")),
        )],
    );
    sync_until(
        target,
        &mut report,
        "conflict",
        &[
            "Conflict: a.txt changed on both sides; this computer's version is now \
             a (conflicted copy ",
            // This computer's version renamed away first: the name is free, a plain download.
            "Downloaded a.txt",
            "Uploaded a (conflicted copy ",
        ],
    );
    let tree = local_tree(&local);
    let copy = conflict_copy(tree.keys(), "a");
    assert_eq!(
        tree["a.txt"].as_deref(),
        Some(&b"a, version 2, edited elsewhere\n"[..]),
        "STOP (conflict): a.txt"
    );
    assert_eq!(
        tree[&copy].as_deref(),
        Some(&b"a, version 2, edited here\n"[..]),
        "STOP (conflict): the copy"
    );
    // The copy as Proton has it: downloaded, verified, compared.
    let downloaded = scratch.join("conflict-copy");
    succeed(
        target,
        &mut report,
        &[
            "get",
            &format!("{run}/{copy}"),
            downloaded.to_str().unwrap(),
        ],
    );
    assert_eq!(
        std::fs::read(&downloaded).unwrap(),
        b"a, version 2, edited here\n",
        "STOP (conflict): the copy in Proton Drive"
    );

    // 5. Renames and moves on both sides.
    report.line("== 5. renames and moves on both sides".to_owned());
    std::fs::rename(local.join("e.txt"), local.join("e-renamed.txt")).unwrap();
    std::fs::rename(local.join("docs/c.txt"), local.join("docs/old/c.txt")).unwrap();
    let step = before(target, &run);
    let ended = elsewhere(
        &mut report,
        &[
            "mv",
            &format!("{run}/f.txt"),
            &format!("{run}/f-renamed.txt"),
        ],
    );
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "mv f.txt f-renamed.txt (rename)",
            Subject::Known(step.link("f.txt")),
            Expect::Named("f-renamed.txt".to_owned()),
        )],
    );
    let step = before(target, &run);
    let ended = elsewhere(
        &mut report,
        &[
            "mv",
            &format!("{run}/docs/b.txt"),
            &format!("{run}/docs/old"),
        ],
    );
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "mv docs/b.txt docs/old (move between folders)",
            Subject::Known(step.link("docs/b.txt")),
            Expect::Under(step.link("docs/old")),
        )],
    );
    sync_until(
        target,
        &mut report,
        "renames and moves",
        &[
            "Moved e.txt to e-renamed.txt in Proton Drive",
            "Moved docs/c.txt to docs/old/c.txt in Proton Drive",
            "Moved f.txt to f-renamed.txt",
            "Moved docs/b.txt to docs/old/b.txt",
        ],
    );

    // 5b. A folder renamed elsewhere, its files with it.
    report.line("== 5b. a folder renamed elsewhere".to_owned());
    let step = before(target, &run);
    let ended = elsewhere(
        &mut report,
        &[
            "mv",
            &format!("{run}/docs/old"),
            &format!("{run}/docs/archive"),
        ],
    );
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "mv docs/old docs/archive (folder rename)",
            Subject::Known(step.link("docs/old")),
            Expect::Named("archive".to_owned()),
        )],
    );
    sync_until(
        target,
        &mut report,
        "folder rename",
        &["Moved docs/old to docs/archive"],
    );

    // 6. Deletions on both sides: each to the other side's trash.
    report.line("== 6. deletions on both sides".to_owned());
    std::fs::remove_file(local.join("e-renamed.txt")).unwrap();
    let step = before(target, &run);
    let deleted_here = step.link("e-renamed.txt");
    let ended = elsewhere(&mut report, &["rm", &format!("{run}/f-renamed.txt")]);
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "rm f-renamed.txt (to Proton's trash)",
            Subject::Known(step.link("f-renamed.txt")),
            Expect::Trashed,
        )],
    );
    sync_until(
        target,
        &mut report,
        "deletions",
        &[
            "Moved to Proton Drive's trash: e-renamed.txt (deleted here)",
            "Moved to the trash: f-renamed.txt (deleted in Proton Drive)",
        ],
    );
    assert_eq!(
        std::fs::read(target.home.join("data/Trash/files/f-renamed.txt")).unwrap(),
        b"f\n",
        "STOP (deletions): f-renamed.txt is not in the temporary XDG trash"
    );

    // 7. Restored from Proton's trash elsewhere: it comes back.
    report.line("== 7. restored from Proton's trash elsewhere".to_owned());
    let step = before(target, &run);
    {
        let probe = open_probe(target);
        probe.restore(&run, &deleted_here, "e-renamed.txt");
    }
    let ended = Instant::now();
    report.line("probe: restored e-renamed.txt from Proton's trash".to_owned());
    observe(
        target,
        &mut report,
        &run,
        &step.cursor,
        ended,
        &[watch(
            "restore e-renamed.txt",
            Subject::New("e-renamed.txt".to_owned()),
            Expect::Active,
        )],
    );
    sync_until(
        target,
        &mut report,
        "restore",
        &["Downloaded e-renamed.txt"],
    );
    assert_eq!(
        std::fs::read(local.join("e-renamed.txt")).unwrap(),
        b"e\n",
        "STOP (restore): e-renamed.txt"
    );

    // 8. Nothing more to do, and both sides hold the same tree.
    report.line("== 8. last sync, nothing to do".to_owned());
    let last = succeed(target, &mut report, &SYNC);
    assert_eq!(last, "Up to date\n", "STOP (last sync)");
    let tree = local_tree(&local);
    let expected: BTreeMap<String, Option<Vec<u8>>> = [
        ("a.txt", Some(&b"a, version 2, edited elsewhere\n"[..])),
        (copy.as_str(), Some(&b"a, version 2, edited here\n"[..])),
        ("docs", None),
        ("docs/archive", None),
        (
            "docs/archive/b.txt",
            Some(&b"b, version 2, edited elsewhere\n"[..]),
        ),
        (
            "docs/archive/c.txt",
            Some(&b"c, version 2, edited here\n"[..]),
        ),
        ("docs/archive/d.txt", Some(&b"d\n"[..])),
        ("docs/new.txt", Some(&b"new, made elsewhere\n"[..])),
        ("e-renamed.txt", Some(&b"e\n"[..])),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), content.map(<[u8]>::to_vec)))
    .collect();
    assert_eq!(tree, expected, "STOP (last sync): the local tree");
    let remote_shape = {
        let probe = open_probe(target);
        probe.walk(&run).shape()
    };
    let local_shape: BTreeMap<String, bool> = tree
        .iter()
        .map(|(path, content)| (path.clone(), content.is_none()))
        .collect();
    assert_eq!(
        remote_shape, local_shape,
        "STOP (last sync): the remote tree"
    );
    let remote_paths: BTreeSet<&String> = remote_shape.keys().collect();
    report.line(format!(
        "both sides hold the same {} entries",
        remote_paths.len()
    ));

    // The run's folder to Proton's trash; the test folder stays.
    succeed(target, &mut report, &["rm", &run]);
    report.line(format!("total: {:.1} s", started.elapsed().as_secs_f64()));
    report.0
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn sync_on_the_real_account() {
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
    let session = home.path().join("session.json");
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
    };
    println!("==== rehearsal against the fake server");
    succeed(
        &target,
        &mut Report(Vec::new()),
        &["mkdir", &format!("/{TEST_FOLDER_NAME}")],
    );
    scenario(&target);
}
