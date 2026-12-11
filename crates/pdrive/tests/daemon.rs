//! `pdrive daemon` end to end: the real binary, the fake Proton server, a temporary
//! home, the daemon's delays shortened by `PDRIVE_DAEMON_TIMINGS`. Changes "made elsewhere" go
//! through the binary's diagnostic commands with a session of their own (another device); the
//! remote tree is read back from the fake server's state, decrypted by `proton-rpgp` alone.
//!
//! The daemon's log (stderr, `sd-daemon` prefixes) is how the tests see its status: `Status:
//! Offline (…)`, `Status: Up to date`.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fake_proton::{
    BLOCK_SIZE, DriveBuilder, FakeProton, FakeUser, Fault, IssuedTokens, KeyMaterial,
};
use rustix::process::{Pid, Signal, kill_process};

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// The synced folder, inside the test folder (the sandbox of an imported session).
const REMOTE: &str = "/proton-drive-linux-tests/sync";

/// Short delays: a poll every 300 ms, a file settled after 300 ms without events.
const FAST: &str = "poll_ms=300,settle_ms=300,settle_limit_ms=1500,offline_base_ms=300,\
                    offline_cap_ms=1000,attention_retry_ms=300,error_retry_ms=500,\
                    stop_grace_ms=2000,request_timeout_ms=3000,network_backoff_ms=100";

/// Long enough for a run against the fake server, a full scan and a few transfers.
const PATIENCE: Duration = Duration::from_secs(60);

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;

fn session_json(tokens: &IssuedTokens) -> String {
    format!(
        r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{KEY_PASSPHRASE_BASE64}","username":"alice"}}"#,
        tokens.uid, tokens.access_token, tokens.refresh_token
    )
}

struct World {
    fake: FakeProton,
    address_key: KeyMaterial,
    /// The daemon's session, and another device's.
    tokens: IssuedTokens,
    elsewhere: IssuedTokens,
    home: tempfile::TempDir,
    session: PathBuf,
    other_session: PathBuf,
}

/// A running `pdrive daemon`, its stderr collected line by line.
struct Daemon {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

fn eventually(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Daemon {
    fn log(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    fn count(&self, needle: &str) -> usize {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(needle))
            .count()
    }

    /// Waits until a line with `then` comes after the last line with `first` (the stats line of
    /// the run that logged an effect); panics with the log otherwise.
    fn wait_after(&self, first: &str, then: &str) {
        let done = || {
            let lines = self.lines.lock().unwrap();
            lines
                .iter()
                .rposition(|line| line.contains(first))
                .is_some_and(|at| lines.iter().skip(at).any(|line| line.contains(then)))
        };
        assert!(
            eventually(PATIENCE, done),
            "waited for {then:?} after {first:?}\n{}",
            self.log()
        );
    }

    /// Waits until the log has `needle` (`times` times in all); panics with the log otherwise.
    fn wait_for(&self, needle: &str, times: usize) {
        assert!(
            eventually(PATIENCE, || self.count(needle) >= times),
            "waited for {needle:?} × {times}\n{}",
            self.log()
        );
    }

    fn pid(&self) -> Pid {
        Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap()
    }

    fn signal(&self, signal: Signal) {
        kill_process(self.pid(), signal).unwrap();
    }

    /// `SIGTERM`, then the exit status (within the patience).
    fn terminate(mut self) -> (std::process::ExitStatus, String) {
        self.signal(Signal::TERM);
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // The reader thread ends with the pipe; give it a moment to take the last lines.
                std::thread::sleep(Duration::from_millis(100));
                return (status, self.log());
            }
            assert!(Instant::now() < deadline, "still running\n{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl World {
    fn new() -> Self {
        let (user, address_key) =
            FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE)
                .unwrap();
        let drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
        let fake = FakeProton::start(FakeUser {
            drive: Some(drive.build()),
            ..user
        })
        .unwrap();
        let tokens = fake.open_session();
        let elsewhere = fake.open_session();
        let home = tempfile::tempdir().unwrap();
        // One folder each: a session file's lock is on its folder.
        let session = home.path().join("this-device/session.json");
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        std::fs::write(&session, session_json(&tokens)).unwrap();
        let other_session = home.path().join("other-device/session.json");
        std::fs::create_dir_all(other_session.parent().unwrap()).unwrap();
        std::fs::write(&other_session, session_json(&elsewhere)).unwrap();
        let world = Self {
            fake,
            address_key,
            tokens,
            elsewhere,
            home,
            session,
            other_session,
        };
        world.elsewhere(&["mkdir", "/proton-drive-linux-tests"]);
        world.elsewhere(&["mkdir", REMOTE]);
        let local = world.local();
        let output = world.command(
            &world.session,
            &[
                OsStr::new("init"),
                OsStr::new("--local"),
                local.as_os_str(),
                OsStr::new("--remote"),
                OsStr::new(REMOTE),
            ],
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
        world
    }

    fn local(&self) -> PathBuf {
        self.home.path().join("ProtonDrive")
    }

    fn environment(&self, command: &mut Command, session: &Path) {
        command
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("PDRIVE_SESSION_FILE", session)
            .env("PDRIVE_API_URL", self.fake.base_url());
    }

    fn assert_no_secret(&self, shown: &str) {
        for tokens in [&self.tokens, &self.elsewhere] {
            for secret in [&tokens.uid, &tokens.access_token, &tokens.refresh_token] {
                assert!(!shown.contains(secret.as_str()), "{shown}");
            }
        }
        assert!(!shown.contains(KEY_PASSPHRASE_BASE64), "{shown}");
    }

    fn command(&self, session: &Path, args: &[&OsStr]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(args);
        self.environment(&mut command, session);
        let output = command.output().unwrap();
        self.assert_no_secret(&format!("{}{}", text(&output.stdout), text(&output.stderr)));
        output
    }

    /// A diagnostic command of another device, which must succeed.
    fn elsewhere(&self, args: &[&str]) {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let output = self.command(&self.other_session, &args);
        assert!(
            output.status.success(),
            "pdrive {args:?}\n{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
    }

    /// Uploads `content` to `path` below the synced folder, from another device.
    fn put_elsewhere(&self, path: &str, content: &[u8]) {
        let source = self.home.path().join("upload-elsewhere");
        std::fs::write(&source, content).unwrap();
        let destination = format!("{REMOTE}/{path}");
        let output = self.command(
            &self.other_session,
            &[
                OsStr::new("put"),
                source.as_os_str(),
                OsStr::new(&destination),
            ],
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    fn daemon(&self, timings: &str, extra: &[(&str, &OsStr)]) -> Daemon {
        self.daemon_with_session(timings, extra, &self.session, &[])
    }

    fn daemon_with_session(
        &self,
        timings: &str,
        extra: &[(&str, &OsStr)],
        session: &Path,
        options: &[&str],
    ) -> Daemon {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.arg("daemon").args(options);
        self.environment(&mut command, session);
        command.env("PDRIVE_DAEMON_TIMINGS", timings);
        for (name, value) in extra {
            command.env(name, value);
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
                collected.lock().unwrap().push(line);
            }
        });
        Daemon { child, lines }
    }

    fn write(&self, path: &str, content: &[u8]) {
        let path = self.local().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// The synced folder as the fake server holds it: active nodes reachable from it.
    fn remote_tree(&self) -> Tree {
        let drive = self.fake.drive().unwrap();
        let by_id: BTreeMap<&str, &fake_proton::FakeLink> = drive
            .links
            .iter()
            .map(|link| (link.link_id.as_str(), link))
            .collect();
        let name = |id: &str| {
            fake_proton::inspect_node(&drive, &self.address_key, id)
                .unwrap()
                .name
        };
        let prefix = format!("{}/", REMOTE.trim_start_matches('/'));
        let mut tree = Tree::new();
        for link in &drive.links {
            if link.link_id == drive.root_link_id
                || link.state != 1
                || link
                    .file
                    .as_ref()
                    .is_some_and(|file| file.active_revision.is_none())
            {
                continue;
            }
            let mut components = Vec::new();
            let mut current = Some(link.link_id.as_str());
            let mut active = true;
            while let Some(id) = current {
                if id == drive.root_link_id {
                    break;
                }
                let node = by_id[id];
                active &= node.state == 1;
                components.push(name(id));
                current = node.parent_link_id.as_deref();
            }
            components.reverse();
            let path = components.join("/");
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            if !active {
                continue;
            }
            let content = link.file.as_ref().map(|_| {
                fake_proton::inspect_file(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .content
            });
            tree.insert(relative.to_owned(), content);
        }
        tree
    }

    fn local_tree(&self) -> Tree {
        fn walk(folder: &Path, prefix: &str, tree: &mut Tree) {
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
        let mut tree = Tree::new();
        walk(&self.local(), "", &mut tree);
        tree
    }

    fn remote_has(&self, path: &str, content: &[u8]) -> bool {
        self.remote_tree().get(path) == Some(&Some(content.to_vec()))
    }

    fn local_has(&self, path: &str, content: &[u8]) -> bool {
        std::fs::read(self.local().join(path)).is_ok_and(|read| read == content)
    }

    /// Revisions a file has had in the fake (the active one and the superseded ones).
    fn revisions(&self, name: &str) -> usize {
        let drive = self.fake.drive().unwrap();
        drive
            .links
            .iter()
            .filter(|link| link.state == 1 && link.link_id != drive.root_link_id)
            .filter(|link| {
                fake_proton::inspect_node(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .name
                    == name
            })
            .filter_map(|link| link.file.as_ref())
            .map(|file| usize::from(file.active_revision.is_some()) + file.obsolete_revisions.len())
            .sum()
    }
}

fn content(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..size)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33).to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn local_and_remote_changes_converge_while_the_daemon_runs_and_it_stops_on_sigterm() {
    let world = World::new();
    world.write("before.txt", b"made while the daemon was stopped");
    let notify_path = world.home.path().join("notify.sock");
    let notifications = UnixDatagram::bind(&notify_path).unwrap();
    notifications
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let daemon = world.daemon(FAST, &[("NOTIFY_SOCKET", notify_path.as_os_str())]);
    let mut buffer = [0_u8; 64];
    let read = notifications.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..read], b"READY=1");

    // The startup's full scan finds what changed while it was stopped.
    daemon.wait_for("Status: Up to date", 1);
    assert!(world.remote_has("before.txt", b"made while the daemon was stopped"));

    // The database is the daemon's for as long as it runs.
    let output = world.command(&world.session, &[OsStr::new("sync"), OsStr::new("--once")]);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("another pdrive"),
        "{}",
        text(&output.stderr)
    );

    // Created here: in Proton Drive a moment later, without any poll needed.
    world.write("docs/here.txt", b"written on this computer");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("docs/here.txt", b"written on this computer")),
        "{}",
        daemon.log()
    );
    daemon.wait_for("Uploaded docs/here.txt", 1);

    // Created elsewhere: here after a poll of the event stream.
    world.put_elsewhere("there.txt", b"written on another device");
    assert!(
        eventually(PATIENCE, || world
            .local_has("there.txt", b"written on another device")),
        "{}",
        daemon.log()
    );

    // Edited here, renamed elsewhere: both arrive.
    world.write("before.txt", b"edited while the daemon runs");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("before.txt", b"edited while the daemon runs")),
        "{}",
        daemon.log()
    );
    world.elsewhere(&[
        "mv",
        &format!("{REMOTE}/there.txt"),
        &format!("{REMOTE}/moved.txt"),
    ]);
    assert!(
        eventually(PATIENCE, || world
            .local_has("moved.txt", b"written on another device")
            && !world.local().join("there.txt").exists()),
        "{}",
        daemon.log()
    );
    assert!(
        eventually(PATIENCE, || world.local_tree() == world.remote_tree()),
        "{}",
        daemon.log()
    );

    let (status, log) = daemon.terminate();
    assert!(status.success(), "{status}\n{log}");
    let read = notifications.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..read], b"STOPPING=1");
    assert!(log.lines().last().unwrap().ends_with("Stopped"), "{log}");
    world.assert_no_secret(&log);
    // Every line carries an sd-daemon level.
    assert!(
        log.lines().all(|line| ["<3>", "<4>", "<6>", "<7>"]
            .iter()
            .any(|level| line.starts_with(level))),
        "{log}"
    );
}

/// `pdrive log` reads the database without its lock: the same lines while the daemon runs (which
/// holds the lock and goes on syncing) and after it stopped.
#[test]
fn log_reads_the_same_lines_while_the_daemon_runs_and_after_it_stopped() {
    let world = World::new();
    world.write("gone.txt", b"deleted on another device");
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for("Uploaded gone.txt", 1);
    world.elsewhere(&["rm", &format!("{REMOTE}/gone.txt")]);
    daemon.wait_for("Moved to the trash: gone.txt (deleted in Proton Drive)", 1);
    let log = || {
        let output = world.command(&world.session, &[OsStr::new("log")]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    };

    let while_running = log();

    assert_eq!(while_running.lines().count(), 1, "{while_running}");
    assert!(
        while_running.contains("  Trashed here: gone.txt, in the trash as "),
        "{while_running}"
    );
    // The lock is the daemon's all along, and it keeps syncing.
    let output = world.command(&world.session, &[OsStr::new("sync"), OsStr::new("--once")]);
    assert!(
        text(&output.stderr).contains("another pdrive"),
        "{}",
        text(&output.stderr)
    );
    world.write("after.txt", b"written after the log was read");
    daemon.wait_for("Uploaded after.txt", 1);
    let (status, daemon_log) = daemon.terminate();
    assert!(status.success(), "{status}\n{daemon_log}");
    assert_eq!(log(), while_running);
}

/// What pdrive itself writes in the local folder — a folder created, a download, a new version,
/// a local move, the XDG trash — comes back through inotify. Those events find the
/// synced state as recorded: no run follows them (no request to Proton), and `Syncing` is never
/// published once the run that wrote is over.
#[test]
fn pdrives_own_local_writes_make_no_run_and_no_syncing() {
    let world = World::new();
    let daemon = world.daemon_with_session(FAST, &[], &world.session, &["--stats"]);
    daemon.wait_for("Status: Up to date", 1);
    // A run the events would cause comes 300 ms (settle) after them; ten polls are 3 s. Counted
    // from the run that logged the effect: exactly that one, and no `Syncing` after it.
    let quiet_after = |effect: &str| {
        daemon.wait_after(effect, "; after a run");
        let requests = world.fake.requests().len();
        let polls = daemon.count("; after a poll");
        daemon.wait_for("; after a poll", polls + 10);
        let lines = daemon.lines.lock().unwrap().clone();
        let at = lines
            .iter()
            .rposition(|line| line.contains(effect))
            .unwrap();
        let after: Vec<&String> = lines.iter().skip(at).collect();
        let ran = after
            .iter()
            .position(|line| line.contains("; after a run"))
            .unwrap();
        assert_eq!(
            after
                .iter()
                .filter(|line| line.contains("; after a run"))
                .count(),
            1,
            "a run after {effect:?}\n{}",
            daemon.log()
        );
        assert!(
            !after
                .iter()
                .skip(ran)
                .any(|line| line.contains("Status: Syncing")),
            "Syncing after {effect:?}\n{}",
            daemon.log()
        );
        // The events did come back, and were told apart (not lost).
        assert!(
            after
                .iter()
                .any(|line| line.contains("showed only pdrive's own writes")),
            "no event after {effect:?}\n{}",
            daemon.log()
        );
        // Polls only: one request each.
        let polled = daemon.count("; after a poll") - polls;
        assert!(
            world.fake.requests().len() - requests <= polled + 1,
            "requests after {effect:?}\n{}",
            daemon.log()
        );
    };

    world.elsewhere(&["mkdir", &format!("{REMOTE}/docs")]);
    world.put_elsewhere("docs/a.txt", b"first version");
    daemon.wait_for("Downloaded docs/a.txt", 1);
    quiet_after("Downloaded docs/a.txt");
    assert!(world.local_has("docs/a.txt", b"first version"));

    let source = world.home.path().join("second-version");
    std::fs::write(&source, b"second version, longer").unwrap();
    let output = world.command(
        &world.other_session,
        &[
            OsStr::new("put"),
            OsStr::new("--replace"),
            source.as_os_str(),
            OsStr::new(&format!("{REMOTE}/docs/a.txt")),
        ],
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    daemon.wait_for("Downloaded a new version of docs/a.txt", 1);
    quiet_after("Downloaded a new version of docs/a.txt");

    world.elsewhere(&["mkdir", &format!("{REMOTE}/archive")]);
    world.elsewhere(&[
        "mv",
        &format!("{REMOTE}/docs/a.txt"),
        &format!("{REMOTE}/archive/b.txt"),
    ]);
    daemon.wait_for("Moved docs/a.txt to archive/b.txt", 1);
    quiet_after("Moved docs/a.txt to archive/b.txt");

    world.elsewhere(&["rm", &format!("{REMOTE}/archive")]);
    daemon.wait_for("Moved to the trash: archive", 1);
    quiet_after("Moved to the trash: archive");

    assert!(
        eventually(PATIENCE, || world.local_tree() == world.remote_tree()),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

/// The other side of that rule: an edit made right after a download — before or after its
/// events reach the daemon, before or after the run records it — is still a change, and is
/// uploaded. The edits keep the size of the download: only the modification time tells them.
#[test]
fn an_edit_right_after_a_download_is_still_uploaded() {
    let world = World::new();
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for("Status: Up to date", 1);
    for (round, delay_ms) in [0_u64, 0, 30, 150, 600].into_iter().enumerate() {
        let name = format!("raced-{round}.txt");
        let downloaded = format!("downloaded in round {round}").into_bytes();
        let edited = format!("edited     in round {round}").into_bytes();
        assert_eq!(downloaded.len(), edited.len());
        world.put_elsewhere(&name, &downloaded);
        let path = world.local().join(&name);
        assert!(
            eventually(PATIENCE, || std::fs::read(&path)
                .is_ok_and(|read| read == downloaded)),
            "{}",
            daemon.log()
        );
        std::thread::sleep(Duration::from_millis(delay_ms));
        std::fs::write(&path, &edited).unwrap();
        assert!(
            eventually(PATIENCE, || world.remote_has(&name, &edited)),
            "round {round} ({delay_ms} ms): the edit is not in Proton Drive\n{}",
            daemon.log()
        );
    }
    assert!(
        eventually(PATIENCE, || world.local_tree() == world.remote_tree()),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
    assert!(!log.contains("conflicted copy"), "{log}");
}

#[test]
fn a_file_written_in_several_goes_is_uploaded_once_and_only_once_stable() {
    let world = World::new();
    // Quiet for 1 s before upload; a run at most 1.5 s after a first change: runs happen while
    // the file is still being written, and must leave it alone.
    let daemon = world.daemon(
        "poll_ms=300,settle_ms=1000,settle_limit_ms=1500,stop_grace_ms=2000",
        &[],
    );
    daemon.wait_for("Status: Up to date", 1);
    world.write("other.txt", b"a quiet file");
    let mut file = std::fs::File::create(world.local().join("growing.log")).unwrap();
    let mut written = Vec::new();
    // Written every 300 ms, at least 12 times, and until the quiet file is in Proton Drive
    // (however slow the machine): runs happen meanwhile.
    let deadline = Instant::now() + PATIENCE;
    for chunk in 0_u32.. {
        let line = format!("line {chunk} of a file written in several goes\n");
        file.write_all(line.as_bytes()).unwrap();
        file.flush().unwrap();
        written.extend_from_slice(line.as_bytes());
        std::thread::sleep(Duration::from_millis(300));
        if chunk >= 11 && world.remote_has("other.txt", b"a quiet file")
            || Instant::now() > deadline
        {
            break;
        }
    }
    // The quiet file went up while the other was still being written.
    assert!(
        world.remote_has("other.txt", b"a quiet file"),
        "{}",
        daemon.log()
    );
    assert!(
        !world.remote_tree().contains_key("growing.log"),
        "{}",
        daemon.log()
    );
    drop(file);
    assert!(
        eventually(PATIENCE, || world.remote_has("growing.log", &written)),
        "{}",
        daemon.log()
    );
    // Give a would-be second upload its chance, then count.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(world.revisions("growing.log"), 1, "{}", daemon.log());
    assert_eq!(daemon.count("Uploaded growing.log"), 1, "{}", daemon.log());
    assert_eq!(daemon.count("Uploaded a new version of growing.log"), 0);
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

#[test]
fn a_stopped_server_makes_it_offline_then_everything_resumes_without_loss() {
    let mut world = World::new();
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for("Status: Up to date", 1);
    world.write("kept.txt", b"synced before the outage");
    assert!(eventually(PATIENCE, || world
        .remote_has("kept.txt", b"synced before the outage")));

    world.fake.stop();
    daemon.wait_for("Status: Offline", 1);
    // Changed during the outage, on this side: kept for when Proton answers again.
    world.write("offline.txt", b"written while offline");
    world.write("kept.txt", b"edited while offline");
    std::thread::sleep(Duration::from_secs(2));
    world.fake.restart().unwrap();

    assert!(
        eventually(PATIENCE, || world
            .remote_has("offline.txt", b"written while offline")
            && world.remote_has("kept.txt", b"edited while offline")),
        "{}",
        daemon.log()
    );
    // Nothing was concluded from the outage: nothing deleted, nothing in any trash.
    assert!(
        eventually(PATIENCE, || world.local_tree() == world.remote_tree()),
        "{}",
        daemon.log()
    );
    assert!(!world.home.path().join("data/Trash/files").exists());
    let up_to_date = daemon.count("Status: Up to date");
    daemon.wait_for("Status: Up to date", up_to_date.max(2));
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
    world.assert_no_secret(&log);
}

/// `--stats`: after each poll and each run, what the daemon sent since it started, which is what
/// the server received; nothing else. What the real-account trial counts.
#[test]
fn stats_count_what_the_daemon_sent() {
    let world = World::new();
    world.write("a.txt", b"alpha");
    let before = world.fake.requests().len();
    let daemon = world.daemon_with_session(FAST, &[], &world.session, &["--stats"]);
    daemon.wait_for("Uploaded a.txt", 1);
    daemon.wait_for("; after a run", 1);
    // A few idle polls: one request each.
    let polls = daemon.count("; after a poll");
    daemon.wait_for("; after a poll", polls + 3);
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
    world.assert_no_secret(&log);

    let requests = world.fake.requests().split_off(before);
    let blocks = requests
        .iter()
        .filter(|request| request.header("pm-storage-token").is_some())
        .count();
    assert!(blocks >= 1, "{log}");
    let last = log.lines().rfind(|line| line.contains("Stats: ")).unwrap();
    let expected = format!(
        "<6>Stats: {} requests to Proton (0 retried), {blocks} block transfer",
        requests.len() - blocks
    );
    assert!(last.starts_with(&expected), "{last}\n{expected}\n{log}");
    assert!(
        last.ends_with("; after a poll") || last.ends_with("; after a run"),
        "{last}"
    );
    // An idle poll after the first: exactly one request more than the line before it.
    let counts: Vec<(u64, &str)> = log
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("<6>Stats: ")?;
            let (count, _) = rest.split_once(' ')?;
            let step = line.rsplit_once("; ")?.1;
            Some((count.parse().ok()?, step))
        })
        .collect();
    let idle = counts
        .windows(2)
        .rev()
        .take_while(|pair| pair[1].1 == "after a poll")
        .filter(|pair| pair[1].0 == pair[0].0 + 1)
        .count();
    assert!(idle >= 3, "{counts:?}");
}

/// A refusal (4xx) is not an outage: `Error`, with Proton's answer; a server in trouble (5xx)
/// is `Offline`. Both are tried again with the same backoff, and pass once Proton answers.
#[test]
fn a_refusal_is_an_error_and_a_server_in_trouble_is_offline() {
    let world = World::new();
    let refuse = Arc::new(AtomicBool::new(false));
    let trouble = Arc::new(AtomicBool::new(false));
    let events = |flag: &Arc<AtomicBool>| {
        let flag = Arc::clone(flag);
        move |request: &fake_proton::RecordedRequest| {
            flag.load(Ordering::SeqCst) && request.path.contains("/events/")
        }
    };
    world.fake.fail_matching(events(&refuse), 422);
    // 500 rather than 503, whose default wait before a retry (10 s) would slow the test.
    world.fake.fail_matching(events(&trouble), 500);
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for("Status: Up to date", 1);

    refuse.store(true, Ordering::SeqCst);
    daemon.wait_for("Status: Error", 1);
    assert_eq!(daemon.count("Status: Offline"), 0, "{}", daemon.log());
    let line = daemon
        .lines
        .lock()
        .unwrap()
        .iter()
        .find(|line| line.contains("Status: Error"))
        .cloned()
        .unwrap();
    assert!(
        line.starts_with("<3>") && line.contains("422"),
        "{}",
        daemon.log()
    );
    refuse.store(false, Ordering::SeqCst);
    daemon.wait_for("Status: Up to date", 2);

    trouble.store(true, Ordering::SeqCst);
    daemon.wait_for("Status: Offline", 1);
    assert_eq!(daemon.count("Status: Error"), 1, "{}", daemon.log());
    trouble.store(false, Ordering::SeqCst);
    daemon.wait_for("Status: Up to date", 3);

    // Synced as before.
    world.write("after.txt", b"after both");
    assert!(
        eventually(PATIENCE, || world.remote_has("after.txt", b"after both")),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

/// A write Proton does not answer (5xx) is `Offline`, not `Error`, like a read; it is done once
/// Proton answers again, once, without waiting for a retry delay.
#[test]
fn a_write_proton_does_not_answer_is_offline_and_done_once_it_answers() {
    let world = World::new();
    let trouble = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&trouble);
    world.fake.fail_matching(
        move |request| {
            gate.load(Ordering::SeqCst)
                && request.method == "POST"
                && request.path.ends_with("/folders")
        },
        500,
    );
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for("Status: Up to date", 1);
    trouble.store(true, Ordering::SeqCst);
    world.write("made-here/f.txt", b"f");
    daemon.wait_for("Status: Offline", 1);
    assert_eq!(daemon.count("Status: Error"), 0, "{}", daemon.log());
    trouble.store(false, Ordering::SeqCst);
    assert!(
        eventually(PATIENCE, || world.remote_has("made-here/f.txt", b"f")),
        "{}",
        daemon.log()
    );
    daemon.wait_for("Status: Up to date", 2);
    assert_eq!(world.remote_tree(), world.local_tree());
    assert_eq!(daemon.count("Status: Error"), 0, "{}", daemon.log());
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

#[test]
fn sigterm_during_an_upload_then_a_restart_converges_without_duplicates() {
    let world = World::new();
    // A file of three blocks, each block slow to upload.
    let big = content(2 * BLOCK_SIZE + 1000, 7);
    let slow = Arc::new(AtomicBool::new(true));
    let gate = Arc::clone(&slow);
    world
        .fake
        .fault_matching(
            move |request| {
                gate.load(Ordering::SeqCst)
                    && request.method == "POST"
                    && request.path.starts_with("storage/uploads")
            },
            Fault::Delay(Duration::from_millis(1500)),
        )
        .unwrap();
    let daemon = world.daemon(
        "poll_ms=300,settle_ms=300,settle_limit_ms=1500,stop_grace_ms=500",
        &[],
    );
    daemon.wait_for("Status: Up to date", 1);
    world.write("big.bin", &big);
    assert!(
        eventually(PATIENCE, || world
            .fake
            .requests()
            .iter()
            .any(|request| request.path.starts_with("storage/uploads"))),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{status}\n{log}");
    assert!(!log.contains("Uploaded big.bin"), "{log}");
    assert!(log.contains("Stopping now"), "{log}");

    // Started again, at full speed: the interrupted intent is settled, the file sent once.
    slow.store(false, Ordering::SeqCst);
    let daemon = world.daemon(FAST, &[]);
    assert!(
        eventually(PATIENCE, || world.remote_has("big.bin", &big)),
        "{}",
        daemon.log()
    );
    daemon.wait_for("Status: Up to date", 1);
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(world.revisions("big.bin"), 1);
    assert!(world.local_has("big.bin", &big));
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

#[test]
fn an_inotify_overflow_makes_it_scan_everything_and_watch_every_folder_again() {
    let world = World::new();
    // No poll, no periodic scan within the test: only inotify can make the daemon look.
    let daemon = world.daemon(
        "poll_ms=3600000,full_rescan_ms=3600000,settle_ms=200,settle_limit_ms=1000",
        &[],
    );
    daemon.wait_for("Status: Up to date", 1);
    daemon.wait_for("Every local folder is watched", 1);

    // Frozen, the daemon cannot drain the kernel's queue: churn fills it past its limit.
    daemon.signal(Signal::STOP);
    let limit: usize = std::fs::read_to_string("/proc/sys/fs/inotify/max_queued_events")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let churn = world.local().join("churn");
    for _ in 0..limit / 2 + 100 {
        std::fs::write(&churn, b"x").unwrap();
        std::fs::remove_file(&churn).unwrap();
    }
    // Made after the overflow: no event of it reaches the daemon.
    world.write("unseen/first.txt", b"its events were lost");
    daemon.signal(Signal::CONT);

    daemon.wait_for("Local events were lost", 1);
    assert!(
        eventually(PATIENCE, || world
            .remote_has("unseen/first.txt", b"its events were lost")),
        "{}",
        daemon.log()
    );
    // The folder born during the overflow is watched now.
    world.write("unseen/second.txt", b"seen through the new watch");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("unseen/second.txt", b"seen through the new watch")),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

#[test]
fn past_the_watch_limit_unwatched_folders_are_found_by_periodic_scans() {
    let world = World::new();
    world.write("deep/inside.txt", b"before");
    // Only the root has a watch.
    let daemon = world.daemon(
        "poll_ms=3600000,full_rescan_ms=3600000,unwatched_rescan_ms=1000,settle_ms=200,\
         max_watches=1",
        &[],
    );
    daemon.wait_for("The inotify watch limit is reached (1 folders watched)", 1);
    daemon.wait_for("Status: Up to date", 1);
    world.write("deep/inside.txt", b"after, unseen by inotify");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("deep/inside.txt", b"after, unseen by inotify")),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

#[test]
fn without_its_session_it_waits_and_signs_in_once_the_session_is_there() {
    let world = World::new();
    let missing = world.home.path().join("later/session.json");
    std::fs::create_dir_all(missing.parent().unwrap()).unwrap();
    let daemon = world.daemon_with_session(FAST, &[], &missing, &[]);
    daemon.wait_for("Status: Needs attention", 1);
    world.write("waiting.txt", b"written before the session came");
    std::fs::copy(&world.session, &missing).unwrap();
    assert!(
        eventually(PATIENCE, || world
            .remote_has("waiting.txt", b"written before the session came")),
        "{}",
        daemon.log()
    );
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

/// Two entries named like the test folder: only the user can sort that out. `Needs attention`,
/// looked at again later; not an outage (`Offline`, polled with a backoff), and its reason
/// without an `Error: ` before it.
#[test]
fn two_test_folders_need_attention_and_are_not_an_outage() {
    let world = World::new();
    world
        .fake
        .change_drive(|drive| {
            let root = drive.root_link_id.clone();
            let mut twin = drive
                .links
                .iter()
                .find(|link| link.parent_link_id.as_deref() == Some(root.as_str()))
                .cloned()
                .unwrap();
            twin.link_id = "twin-of-the-test-folder".to_owned();
            drive.links.push(twin);
        })
        .unwrap();
    let daemon = world.daemon(FAST, &[]);
    daemon.wait_for(
        "Status: Needs attention: several entries are named /proton-drive-linux-tests; pdrive \
         will not choose",
        1,
    );
    assert_eq!(daemon.count("Status: Offline"), 0, "{}", daemon.log());
    assert_eq!(daemon.count("Error: "), 0, "{}", daemon.log());
    let (status, log) = daemon.terminate();
    assert!(status.success(), "{log}");
}

/// A stop asked while a refreshed session waits to be saved (here: its folder cannot be written)
/// is not lost in that wait: the daemon stops at once, says so and removes its socket, instead
/// of sleeping on until the grace period kills it.
#[test]
fn a_stop_while_the_session_waits_to_be_saved_stops_at_once() {
    use std::os::unix::fs::PermissionsExt as _;

    let world = World::new();
    let folder = world.session.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    world.fake.expire_access_tokens();
    let runtime = world.home.path().join("runtime");
    let daemon = world.daemon(
        "poll_ms=300,settle_ms=300,attention_retry_ms=60000,stop_grace_ms=20000",
        &[("XDG_RUNTIME_DIR", runtime.as_os_str())],
    );
    daemon.wait_for("the refreshed session cannot be saved", 1);
    let socket = runtime.join("pdrive/control.sock");
    assert!(socket.exists(), "{}", daemon.log());

    let asked = Instant::now();
    let (status, log) = daemon.terminate();
    let took = asked.elapsed();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(status.success(), "{log}");
    assert!(took < Duration::from_secs(10), "{took:?}\n{log}");
    assert!(log.contains("<6>Stopped"), "{log}");
    assert!(!log.contains("Stopping now"), "{log}");
    assert!(!socket.exists(), "{log}");
    world.assert_no_secret(&log);
}

#[test]
fn the_test_timings_are_refused_against_proton() {
    let world = World::new();
    let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
        .arg("daemon")
        .env_clear()
        .env("HOME", world.home.path())
        .env("XDG_STATE_HOME", world.home.path().join("state"))
        .env("PDRIVE_SESSION_FILE", &world.session)
        .env("PDRIVE_DAEMON_TIMINGS", "poll_ms=1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr).contains("only for the tests"),
        "{}",
        text(&output.stderr)
    );
}

/// `systemd-run --user --wait` runs the daemon as a transient `Type=notify` unit: `READY=1` must
/// reach systemd (or the start times out), and a `systemctl --user stop` must end it cleanly.
/// Needs a user manager (`systemctl --user`): ignored by default.
#[test]
#[ignore = "needs a running systemd user manager"]
fn it_runs_as_a_notify_unit_under_systemd_run() {
    let world = World::new();
    let unit = format!("pdrive-test-{}", std::process::id());
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--wait",
        "--collect",
        "--quiet",
        "-p",
        "Type=notify",
    ]);
    command.arg(format!("--unit={unit}"));
    for (name, value) in [
        ("HOME", world.home.path().as_os_str().to_owned()),
        (
            "XDG_STATE_HOME",
            world.home.path().join("state").into_os_string(),
        ),
        (
            "XDG_DATA_HOME",
            world.home.path().join("data").into_os_string(),
        ),
        (
            "PDRIVE_SESSION_FILE",
            world.session.clone().into_os_string(),
        ),
        ("PDRIVE_API_URL", world.fake.base_url().into()),
        ("PDRIVE_DAEMON_TIMINGS", FAST.into()),
    ] {
        let mut setting = std::ffi::OsString::from(format!("--setenv={name}="));
        setting.push(value);
        command.arg(setting);
    }
    command.arg(env!("CARGO_BIN_EXE_pdrive")).arg("daemon");
    let mut run = command.spawn().unwrap();
    world.write("under-systemd.txt", b"synced by a systemd unit");
    let synced = eventually(PATIENCE, || {
        world.remote_has("under-systemd.txt", b"synced by a systemd unit")
    });
    let stopped = Command::new("systemctl")
        .args(["--user", "stop", &unit])
        .status()
        .unwrap();
    let status = run.wait().unwrap();
    assert!(synced);
    assert!(stopped.success());
    assert!(status.success(), "{status}");
}
