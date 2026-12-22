//! `pdrive status`, `filestatus`, `pause`, `resume`, `reset`, `start`, `stop` and `exclude` end
//! to end: the real binary as daemon and as command line, the fake Proton server, a temporary
//! home with its own `XDG_RUNTIME_DIR` (the control socket), the daemon's delays shortened.
//!
//! What another user's process sees cannot be tested without a second user account:
//! the decision is a pure function tested in `ipc.rs` (`only_the_same_user_is_answered`), the
//! socket's folder is checked here to be the user's only (0700), and `SO_PEERCRED` is checked to
//! accept the same user.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fake_proton::{
    BLOCK_SIZE, DriveBuilder, FakeProton, FakeUser, Fault, IssuedTokens, KeyMaterial,
};
use serde_json::Value;

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

const REMOTE: &str = "/proton-drive-linux-tests/sync";

const FAST: &str = "poll_ms=300,settle_ms=300,settle_limit_ms=1500,offline_base_ms=300,\
                    offline_cap_ms=1000,attention_retry_ms=300,error_retry_ms=500,\
                    stop_grace_ms=2000,request_timeout_ms=3000,network_backoff_ms=100";

const PATIENCE: Duration = Duration::from_secs(60);

const CONFLICT_COPY: &str = "notes (conflicted copy laptop 2026-11-28 143005).txt";

const RESET_DONE: &str = "pdrive forgot what was synced: the next sync merges both sides \
                          (nothing is deleted; files that differ on the two sides are kept as \
                          conflicted copies).\n";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn session_json(tokens: &IssuedTokens) -> String {
    format!(
        r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{KEY_PASSPHRASE_BASE64}","username":"alice"}}"#,
        tokens.uid, tokens.access_token, tokens.refresh_token
    )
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

type Tree = BTreeMap<String, Option<Vec<u8>>>;

struct World {
    fake: FakeProton,
    address_key: KeyMaterial,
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

impl Daemon {
    fn log(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    fn terminate(mut self) -> String {
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap(),
            rustix::process::Signal::TERM,
        )
        .unwrap();
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(100));
                assert!(status.success(), "{status}\n{}", self.log());
                return self.log();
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

    fn runtime(&self) -> PathBuf {
        self.home.path().join("runtime")
    }

    fn state(&self) -> PathBuf {
        self.home.path().join("state/pdrive")
    }

    fn environment(&self, command: &mut Command, session: &Path) {
        command
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("XDG_RUNTIME_DIR", self.runtime())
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
        self.command_in(session, args, self.home.path())
    }

    fn command_in(&self, session: &Path, args: &[&OsStr], folder: &Path) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(args).current_dir(folder);
        self.environment(&mut command, session);
        let output = command.output().unwrap();
        self.assert_no_secret(&format!("{}{}", text(&output.stdout), text(&output.stderr)));
        output
    }

    /// `pdrive <args>` on this device.
    fn pdrive(&self, args: &[&str]) -> Output {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        self.command(&self.session, &args)
    }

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

    fn daemon(&self, timings: &str) -> Daemon {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.arg("daemon");
        self.environment(&mut command, &self.session);
        command.env("PDRIVE_DAEMON_TIMINGS", timings);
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

    /// `bulk/`: 1001 nodes with itself, one more than what may be deleted without confirmation.
    /// Mostly folders, quicker to sync than files.
    fn write_bulk(&self) {
        for index in 0..11 {
            self.write(
                &format!("bulk/{index}.txt"),
                format!("file {index}").as_bytes(),
            );
        }
        for index in 0..989 {
            std::fs::create_dir(self.local().join(format!("bulk/folder {index}"))).unwrap();
        }
    }

    fn write(&self, path: &str, content: &[u8]) {
        let path = self.local().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// `pdrive status`: exit code and output.
    fn status(&self) -> (Option<i32>, String) {
        let output = self.pdrive(&["status"]);
        (output.status.code(), text(&output.stdout))
    }

    fn status_json(&self) -> Value {
        let output = self.pdrive(&["status", "--json"]);
        assert!(
            matches!(output.status.code(), Some(0 | 3)),
            "{}",
            text(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// Waits until `pdrive status --json` is in `state`; panics with the log otherwise.
    fn wait_state(&self, daemon: &Daemon, state: &str) -> Value {
        let mut last = Value::Null;
        let reached = eventually(PATIENCE, || {
            last = self.status_json();
            last["state"] == state
        });
        assert!(reached, "waited for {state}, last {last}\n{}", daemon.log());
        last
    }

    /// `pdrive filestatus <paths>` run in the synced folder: each path's state as printed.
    fn filestatus(&self, paths: &[&str]) -> Vec<(String, String)> {
        let args: Vec<&OsStr> = std::iter::once(OsStr::new("filestatus"))
            .chain(paths.iter().map(OsStr::new))
            .collect();
        let output = self.command_in(&self.session, &args, &self.local());
        assert!(output.status.success(), "{}", text(&output.stderr));
        let shown = text(&output.stdout);
        // Aligned: every state starts in the same column.
        let width = paths
            .iter()
            .map(|path| path.chars().count() + 1)
            .max()
            .unwrap();
        shown
            .lines()
            .map(|line| {
                let (name, rest) = line.split_once(": ").unwrap();
                let padding = width - (name.chars().count() + 1);
                assert!(rest.starts_with(&" ".repeat(padding)), "{shown}");
                (name.to_owned(), rest.trim_start().to_owned())
            })
            .collect()
    }

    fn file_state(&self, path: &str) -> String {
        self.filestatus(&[path]).remove(0).1
    }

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

    fn remote_has(&self, path: &str, content: &[u8]) -> bool {
        self.remote_tree().get(path) == Some(&Some(content.to_vec()))
    }

    /// The names of the nodes in Proton Drive's trash. Decrypts only them, where `remote_tree`
    /// decrypts everything: too slow in a tree large enough for the mass-deletion guard.
    fn remote_trash(&self) -> Vec<String> {
        let drive = self.fake.drive().unwrap();
        drive
            .links
            .iter()
            .filter(|link| link.state == 2)
            .map(|link| {
                fake_proton::inspect_node(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .name
            })
            .collect()
    }

    /// How many nodes of Proton Drive are neither drafts nor in its trash.
    fn remote_active(&self) -> usize {
        let drive = self.fake.drive().unwrap();
        drive.links.iter().filter(|link| link.state == 1).count()
    }

    fn local_has(&self, path: &str, content: &[u8]) -> bool {
        std::fs::read(self.local().join(path)).is_ok_and(|read| read == content)
    }
}

#[test]
fn status_and_filestatus_follow_the_daemon_through_its_states() {
    let mut world = World::new();

    // No daemon: `Not running`, exit code 3, as text and as JSON.
    assert_eq!(world.status(), (Some(3), "Not running\n".to_owned()));
    let json = world.status_json();
    assert_eq!(json["state"], "not_running");
    assert_eq!(json["text"], "Not running");
    let output = world.pdrive(&["filestatus", "/"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(text(&output.stdout), "pdrive isn't running!\n");

    world.write("synced.txt", b"synced at the start");
    world.write("docs/inner.txt", b"inside a folder");
    world.write(CONFLICT_COPY, b"a conflict copy");
    std::os::unix::fs::symlink("synced.txt", world.local().join("link")).unwrap();
    let daemon = world.daemon(FAST);

    // The link cannot be synced: listed under the headline.
    world.wait_state(&daemon, "incomplete");
    let (code, shown) = world.status();
    assert_eq!(code, Some(0));
    let mut lines = shown.lines();
    assert_eq!(lines.next(), Some("Synced, except 1 problem"));
    let problem = lines.next().unwrap();
    assert!(
        problem.starts_with("  link: unsyncable (pdrive does not sync this kind of file"),
        "{shown}"
    );
    assert_eq!(lines.next(), None);
    let json = world.status_json();
    assert_eq!(json["text"], "Synced, except 1 problem");
    assert_eq!(json["problems"][0]["path"], "link");
    assert!(world.remote_has("synced.txt", b"synced at the start"));

    // One line per path, aligned, in the order asked.
    let states = world.filestatus(&[
        "synced.txt",
        "docs",
        "docs/inner.txt",
        "link",
        CONFLICT_COPY,
        ".",
        "..",
        ".pdrive",
        "missing.txt",
    ]);
    let names: Vec<&str> = states.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "synced.txt",
            "docs",
            "docs/inner.txt",
            "link",
            CONFLICT_COPY,
            ".",
            "..",
            ".pdrive",
            "missing.txt"
        ]
    );
    let states: Vec<&str> = states.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states[0], "up to date");
    assert_eq!(states[1], "up to date");
    assert_eq!(states[2], "up to date");
    assert!(
        states[3].starts_with("unsyncable (pdrive does not sync this kind of file"),
        "{states:?}"
    );
    assert_eq!(states[4], "conflict");
    assert_eq!(states[5], "up to date");
    assert_eq!(states[6], "unwatched");
    assert_eq!(states[7], "excluded");
    assert_eq!(states[8], "doesn't exist");
    // An absolute path outside the folder, and JSON.
    let output = world.command(
        &world.session,
        &[
            OsStr::new("filestatus"),
            OsStr::new("--json"),
            world.local().join("synced.txt").as_os_str(),
            OsStr::new("/etc"),
        ],
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json[0]["state"], "up_to_date");
    assert_eq!(json[0]["text"], "up to date");
    assert_eq!(json[1]["path"], "/etc");
    assert_eq!(json[1]["state"], "unwatched");

    // Paused: a new file waits, `syncing`, and so do its folder and the root.
    let output = world.pdrive(&["pause"]);
    assert!(output.status.success());
    assert!(
        text(&output.stdout).starts_with("Paused"),
        "{}",
        text(&output.stdout)
    );
    world.wait_state(&daemon, "paused");
    assert!(world.status().1.starts_with("Paused\n  link: unsyncable"));
    assert_eq!(text(&world.pdrive(&["pause"]).stdout), "Already paused.\n");
    world.write("docs/new.txt", b"written while paused");
    assert!(
        eventually(PATIENCE, || world.file_state("docs/new.txt") == "syncing"),
        "{}",
        daemon.log()
    );
    let states = world.filestatus(&["docs/new.txt", "docs", ".", "synced.txt", "docs/inner.txt"]);
    let states: Vec<&str> = states.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(
        states,
        ["syncing", "syncing", "syncing", "up to date", "up to date"]
    );
    let json = world.status_json();
    assert_eq!(json["state"], "paused");
    assert!(json["syncing"].as_u64().unwrap() >= 1, "{json}");
    std::thread::sleep(Duration::from_secs(1));
    assert!(!world.remote_tree().contains_key("docs/new.txt"));

    let output = world.pdrive(&["resume"]);
    assert_eq!(text(&output.stdout), "Resumed.\n");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("docs/new.txt", b"written while paused")
            && world.file_state("docs/new.txt") == "up to date"),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "incomplete");
    assert_eq!(text(&world.pdrive(&["resume"]).stdout), "Not paused.\n");

    // Proton does not answer: `Offline`, the reason below.
    world.fake.stop();
    let json = world.wait_state(&daemon, "offline");
    assert_eq!(json["text"], "Offline");
    let (code, shown) = world.status();
    assert_eq!(code, Some(0));
    assert!(shown.starts_with("Offline\n  "), "{shown}");
    world.fake.restart().unwrap();
    world.wait_state(&daemon, "incomplete");

    // The folder cannot be read: `Error: …`, until it can again.
    std::fs::set_permissions(world.local(), std::fs::Permissions::from_mode(0o000)).unwrap();
    world.put_elsewhere("from-elsewhere.txt", b"makes the daemon run");
    let json = world.wait_state(&daemon, "error");
    assert!(
        json["text"].as_str().unwrap().starts_with("Error: "),
        "{json}"
    );
    std::fs::set_permissions(world.local(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        eventually(PATIENCE, || world
            .local_has("from-elsewhere.txt", b"makes the daemon run")),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "incomplete");

    // The folder is gone: `Needs attention: …`, until it is back.
    let away = world.home.path().join("moved-away");
    std::fs::rename(world.local(), &away).unwrap();
    let json = world.wait_state(&daemon, "attention");
    assert!(
        json["text"]
            .as_str()
            .unwrap()
            .starts_with("Needs attention: "),
        "{json}"
    );
    std::fs::rename(&away, world.local()).unwrap();
    world.wait_state(&daemon, "incomplete");

    // Fixed: `Up to date`.
    std::fs::remove_file(world.local().join("link")).unwrap();
    world.wait_state(&daemon, "up_to_date");
    assert_eq!(world.status(), (Some(0), "Up to date\n".to_owned()));

    let log = daemon.terminate();
    world.assert_no_secret(&log);
    assert_eq!(world.status(), (Some(3), "Not running\n".to_owned()));
}

#[test]
fn a_file_being_written_is_syncing_until_it_is_uploaded() {
    let world = World::new();
    world.write("first.txt", b"synced at the start");
    // Uploads wait for 3 s of quiet: long enough to look at the file in between.
    let daemon = world.daemon("poll_ms=300,settle_ms=3000,settle_limit_ms=6000,stop_grace_ms=2000");
    world.wait_state(&daemon, "up_to_date");
    // Each upload takes a second: whether the folder is created while the files settle or in
    // the run that uploads them, both files are syncing long enough to be seen, however fast
    // the fake server answers otherwise.
    world
        .fake
        .fault_matching(
            |request| request.method == "POST" && request.path.starts_with("storage/uploads"),
            Fault::Delay(Duration::from_secs(1)),
        )
        .unwrap();
    world.write("docs/fresh.txt", b"just written");
    world.write("docs/other.txt", b"just written too");
    assert!(
        eventually(PATIENCE, || world.status().1 == "Syncing 2 files\n"),
        "{:?}\n{}",
        world.status(),
        daemon.log()
    );
    let states = world.filestatus(&["docs/fresh.txt", "docs", "first.txt"]);
    let states: Vec<&str> = states.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states, ["syncing", "syncing", "up to date"]);
    assert!(
        eventually(PATIENCE, || world
            .remote_has("docs/fresh.txt", b"just written")),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    assert_eq!(world.file_state("docs/fresh.txt"), "up to date");
    assert_eq!(world.file_state("docs"), "up to date");
    daemon.terminate();
}

fn content(size: usize, seed: u8) -> Vec<u8> {
    (0..size)
        .map(|index| u8::try_from(index % 251).unwrap() ^ seed)
        .collect()
}

#[test]
fn a_pause_during_a_transfer_answers_at_once_and_holds_after_it() {
    let world = World::new();
    // The default request timeout: a slow block must not time out on a loaded machine.
    let daemon = world.daemon("poll_ms=300,settle_ms=300,settle_limit_ms=1500,stop_grace_ms=2000");
    world.wait_state(&daemon, "up_to_date");
    // Every block upload is slow: the run is busy for seconds with each file.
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
    let first = content(2 * BLOCK_SIZE + 10, 1);
    let second = content(2 * BLOCK_SIZE + 20, 2);
    world.write("one.bin", &first);
    world.write("two.bin", &second);
    assert!(
        eventually(PATIENCE, || world
            .fake
            .requests()
            .iter()
            .any(|request| request.path.starts_with("storage/uploads"))),
        "{}",
        daemon.log()
    );
    // Answered from the snapshot: not after the transfer.
    let asked = Instant::now();
    let output = world.pdrive(&["pause"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        asked.elapsed() < Duration::from_millis(1400),
        "{:?}",
        asked.elapsed()
    );
    let shown = world.status();
    assert!(asked.elapsed() < Duration::from_millis(1500), "{shown:?}");
    // The upload in progress finishes; the other one waits for `resume`.
    assert!(
        eventually(PATIENCE, || world.status_json()["state"] == "paused"),
        "{}\n{}\n{:?}",
        world.status_json(),
        daemon.log(),
        world
            .fake
            .requests()
            .iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .collect::<Vec<_>>()
    );
    let uploaded = |log: &str| {
        log.lines()
            .filter(|line| line.contains("Uploaded one.bin") || line.contains("Uploaded two.bin"))
            .count()
    };
    assert!(
        eventually(PATIENCE, || uploaded(&daemon.log()) == 1),
        "{}",
        daemon.log()
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(uploaded(&daemon.log()), 1, "{}", daemon.log());
    assert_eq!(world.status_json()["state"], "paused");
    // Paused, the daemon does not spin: no run is started while it waits.
    let runs_while_paused = daemon.log().matches("Status: Syncing").count();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        daemon.log().matches("Status: Syncing").count(),
        runs_while_paused
    );

    slow.store(false, Ordering::SeqCst);
    let output = world.pdrive(&["resume"]);
    assert_eq!(text(&output.stdout), "Resumed.\n");
    assert!(
        eventually(PATIENCE, || world.remote_has("one.bin", &first)
            && world.remote_has("two.bin", &second)),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    daemon.terminate();
}

#[test]
fn a_held_mass_deletion_waits_for_resume_allow_deletions() {
    let world = World::new();
    world.write("kept.txt", b"stays");
    world.write_bulk();
    let daemon = world.daemon(FAST);
    world.wait_state(&daemon, "up_to_date");

    // More than 1000 synced nodes deleted at once: held.
    std::fs::remove_dir_all(world.local().join("bulk")).unwrap();
    let json = world.wait_state(&daemon, "waiting");
    assert_eq!(json["held_deletions"], 1001);
    assert_eq!(
        world.status(),
        (
            Some(0),
            "Waiting: 1001 deletions need confirmation (pdrive resume --allow-deletions)\n"
                .to_owned()
        )
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(world.remote_trash(), Vec::<String>::new());

    // `resume` alone confirms nothing.
    let output = world.pdrive(&["resume"]);
    assert_eq!(text(&output.stdout), "Not paused.\n");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(world.remote_trash(), Vec::<String>::new());
    world.wait_state(&daemon, "waiting");

    let output = world.pdrive(&["resume", "--allow-deletions"]);
    assert_eq!(
        text(&output.stdout),
        "Not paused.\nThe 1001 deletions held are confirmed: they go to the trash on the other \
         side.\n"
    );
    assert!(
        eventually(PATIENCE, || world.remote_trash() == ["bulk"]),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    // `bulk` alone, not `kept.txt`.
    assert_eq!(world.remote_trash(), ["bulk"]);
    // Nothing else to confirm now.
    let output = world.pdrive(&["resume", "--allow-deletions"]);
    assert_eq!(
        text(&output.stdout),
        "Not paused.\nNo deletions are waiting for confirmation.\n"
    );
    daemon.terminate();
}

#[test]
fn reset_while_running_merges_back_what_a_held_deletion_would_have_trashed() {
    let world = World::new();
    world.write_bulk();
    world.write("kept.txt", b"stays");
    let daemon = world.daemon(FAST);
    world.wait_state(&daemon, "up_to_date");
    let active = world.remote_active();
    std::fs::remove_dir_all(world.local().join("bulk")).unwrap();
    world.wait_state(&daemon, "waiting");

    let output = world.pdrive(&["reset"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), RESET_DONE);
    // The merge brings the files back; nothing went to any trash.
    assert!(
        eventually(PATIENCE, || (0..11).all(|index| world.local_has(
            &format!("bulk/{index}.txt"),
            format!("file {index}").as_bytes()
        ))),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    assert_eq!(world.remote_trash(), Vec::<String>::new());
    assert_eq!(world.remote_active(), active);
    assert!(!world.home.path().join("data/Trash/files").exists());
    daemon.terminate();
}

#[test]
fn reset_with_the_daemon_stopped_forgets_or_sets_aside_the_database() {
    let world = World::new();
    world.write("a.txt", b"first");
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));

    // A readable database: forgotten, then merged back with nothing to do but adopt.
    let output = world.pdrive(&["reset"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), RESET_DONE);
    {
        let db = pdrive::state::StateDb::open(&world.state()).unwrap();
        assert!(db.load_synced().unwrap().is_empty());
        assert!(db.load_settings().unwrap().is_some());
    }
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Up to date\n");

    // Another schema version: refused, then set aside by `reset`, the settings kept.
    {
        let raw = rusqlite::Connection::open(world.state().join("state.db")).unwrap();
        raw.execute_batch("PRAGMA user_version = 99").unwrap();
    }
    let before = std::fs::read(world.state().join("state.db")).unwrap();
    let output = world.pdrive(&["sync", "--once"]);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("pdrive reset"),
        "{}",
        text(&output.stderr)
    );
    let output = world.pdrive(&["reset"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let shown = text(&output.stdout);
    let mut lines = shown.lines();
    let moved = lines.next().unwrap();
    assert!(
        moved.starts_with("The state database could not be opened; it was moved to "),
        "{shown}"
    );
    assert_eq!(
        format!("{}\n", lines.collect::<Vec<_>>().join("\n")),
        RESET_DONE
    );
    let backups: Vec<PathBuf> = std::fs::read_dir(world.state())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".bak"))
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(moved.contains(&backups[0].display().to_string()), "{shown}");
    assert_eq!(std::fs::read(&backups[0]).unwrap(), before);
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Up to date\n");

    // Not a database at all: set aside too; the settings are lost, `init` is asked for.
    std::fs::write(world.state().join("state.db"), vec![0x5a_u8; 8192]).unwrap();
    for leftover in ["state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(world.state().join(leftover));
    }
    let output = world.pdrive(&["reset"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let shown = text(&output.stdout);
    assert!(shown.contains("it was moved to "), "{shown}");
    assert!(shown.contains("run `pdrive init"), "{shown}");
    let backups = std::fs::read_dir(world.state())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .to_string_lossy()
                .ends_with(".bak")
        })
        .count();
    assert_eq!(backups, 2);
    let output = world.pdrive(&["sync", "--once"]);
    assert!(
        text(&output.stderr).contains("Not set up"),
        "{}",
        text(&output.stderr)
    );
    // The local files were never touched.
    assert!(world.local_has("a.txt", b"first"));
}

/// The stand-in for `systemctl` that `PDRIVE_SYSTEMCTL` points to: starts the daemon in the
/// background, stops it with SIGTERM and waits for it to end, as systemd would.
const FAKE_SYSTEMCTL: &str = r#"#!/bin/sh
case "$2" in
  start)
    "$PDRIVE_TEST_BINARY" daemon >>"$PDRIVE_TEST_LOG" 2>&1 </dev/null &
    echo $! >"$PDRIVE_TEST_PID"
    ;;
  stop)
    read -r pid <"$PDRIVE_TEST_PID"
    kill -TERM "$pid"
    while kill -0 "$pid" 2>/dev/null; do sleep 0.1; done
    ;;
  *) exit 2 ;;
esac
"#;

/// Kills the background daemon of the fake `systemctl` if the test ends without stopping it.
struct Reaper(PathBuf);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

#[test]
fn start_and_stop_drive_the_unit_and_report_the_result() {
    let world = World::new();
    let script = world.home.path().join("fake-systemctl");
    std::fs::write(&script, FAKE_SYSTEMCTL).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let pid_file = world.home.path().join("daemon.pid");
    let log = world.home.path().join("daemon.log");
    let _reaper = Reaper(pid_file.clone());
    let run = |action: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.arg(action);
        world.environment(&mut command, &world.session);
        command
            .env("PDRIVE_SYSTEMCTL", &script)
            .env("PDRIVE_DAEMON_TIMINGS", FAST)
            .env("PDRIVE_TEST_BINARY", env!("CARGO_BIN_EXE_pdrive"))
            .env("PDRIVE_TEST_PID", &pid_file)
            .env("PDRIVE_TEST_LOG", &log);
        let output = command.output().unwrap();
        (
            output.status.code(),
            text(&output.stdout),
            text(&output.stderr),
        )
    };
    let daemon_log = || std::fs::read_to_string(&log).unwrap_or_default();

    assert_eq!(
        run("stop"),
        (Some(0), "pdrive isn't running!\n".to_owned(), String::new())
    );
    let (code, shown, said) = run("start");
    assert_eq!(code, Some(0), "{said}\n{}", daemon_log());
    assert_eq!(shown, "Starting pdrive...\nDone!\n");
    assert_eq!(
        run("start"),
        (
            Some(0),
            "pdrive is already running!\n".to_owned(),
            String::new()
        )
    );
    world.write("started.txt", b"synced by the started daemon");
    assert!(
        eventually(PATIENCE, || world
            .remote_has("started.txt", b"synced by the started daemon")),
        "{}",
        daemon_log()
    );
    let (code, shown, said) = run("stop");
    assert_eq!(code, Some(0), "{said}\n{}", daemon_log());
    assert_eq!(shown, "pdrive daemon stopped.\n");
    assert_eq!(world.status(), (Some(3), "Not running\n".to_owned()));
    assert!(daemon_log().contains("Stopped"), "{}", daemon_log());
    world.assert_no_secret(&daemon_log());

    // The stand-in is for the tests only: never against Proton.
    let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
        .arg("start")
        .env_clear()
        .env("HOME", world.home.path())
        .env("XDG_RUNTIME_DIR", world.runtime())
        .env("PDRIVE_SYSTEMCTL", &script)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("only for the tests"));
}

#[test]
fn the_socket_is_the_users_only_and_subscribers_hear_every_change() {
    let world = World::new();
    let daemon = world.daemon(FAST);
    world.wait_state(&daemon, "up_to_date");

    let folder = world.runtime().join("pdrive");
    let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    let socket = folder.join("control.sock");
    let stream = UnixStream::connect(&socket).unwrap();
    // The same user: the kernel says so, and the daemon answers.
    assert_eq!(
        pdrive::ipc::peer_uid(&stream).unwrap(),
        rustix::process::getuid().as_raw()
    );
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    writer.write_all(b"{\"request\":\"subscribe\"}\n").unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let first: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(first["status"]["state"], "up_to_date", "{line}");

    // A change of state is a new line, at once.
    let output = world.pdrive(&["pause"]);
    assert!(output.status.success());
    line.clear();
    reader.read_line(&mut line).unwrap();
    let next: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(next["status"]["state"], "paused", "{line}");
    assert_eq!(next["status"]["text"], "Paused");
    world.pdrive(&["resume"]);
    line.clear();
    reader.read_line(&mut line).unwrap();
    let resumed: Value = serde_json::from_str(&line).unwrap();
    assert_ne!(resumed["status"]["state"], "paused", "{line}");

    // Not a request: an error, and the connection stays usable.
    let mut other = UnixStream::connect(&socket).unwrap();
    other
        .write_all(b"{\"request\":\"format_the_disk\"}\n")
        .unwrap();
    other.write_all(b"{\"request\":\"status\"}\n").unwrap();
    let mut answers = BufReader::new(other);
    line.clear();
    answers.read_line(&mut line).unwrap();
    assert!(line.contains("\"error\""), "{line}");
    line.clear();
    answers.read_line(&mut line).unwrap();
    assert!(line.contains("\"status\""), "{line}");
    daemon.terminate();
}

/// A running `pdrive status --json --follow` (what the bar's widget runs), each line of its
/// standard output kept as it arrives, with when it arrived.
struct Follow {
    child: Child,
    lines: Arc<Mutex<Vec<(Instant, String)>>>,
}

impl Follow {
    fn start(world: &World) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(["status", "--json", "--follow"]);
        world.environment(&mut command, &world.session);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&lines);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                collected.lock().unwrap().push((Instant::now(), line));
            }
        });
        Self { child, lines }
    }

    fn shown(&self) -> String {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .map(|(_, line)| line.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The first line from `from` on whose `state` is `state`: its index, when it came, and it.
    fn wait_for(
        &self,
        from: usize,
        state: &str,
        log: &dyn Fn() -> String,
    ) -> (usize, Instant, Value) {
        let mut found = None;
        let reached = eventually(PATIENCE, || {
            found = self
                .lines
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .skip(from)
                .map(|(index, (when, line))| {
                    (index, *when, serde_json::from_str::<Value>(line).unwrap())
                })
                .find(|(_, _, value)| value["state"] == state);
            found.is_some()
        });
        assert!(reached, "waited for {state}\n{}\n{}", self.shown(), log());
        found.unwrap()
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn follow_shows_not_running_then_the_daemon_and_each_change_as_it_happens() {
    let world = World::new();
    let follow = Follow::start(&world);
    let nothing = || String::new();
    let root = world.local().to_str().unwrap().to_owned();

    // No daemon: `not_running`, at once, as `pdrive status --json` prints it.
    let (index, _, first) = follow.wait_for(0, "not_running", &nothing);
    assert_eq!(index, 0);
    assert_eq!(first["text"], "Not running");
    assert_eq!(first["local_root"], Value::Null);
    let status = world.pdrive(&["status", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&text(&status.stdout)).unwrap(),
        first
    );
    // Tried again every 5 s, but the same state is not printed again.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(follow.lines.lock().unwrap().len(), 1, "{}", follow.shown());

    // Started: the real state, within the 5 s of the next attempt, with the synced folder.
    let daemon = world.daemon(FAST);
    let log = || daemon.log();
    let (index, _, up) = follow.wait_for(1, "up_to_date", &log);
    assert_eq!(up["text"], "Up to date");
    assert_eq!(up["local_root"], root.as_str());
    assert_eq!(up["in_progress"], serde_json::json!([]));

    // A change of state is a new line at once: pushed by the daemon, not polled (only polled
    // while no daemon runs, every 5 s).
    let output = world.pdrive(&["pause"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let asked = Instant::now();
    let (index, when, paused) = follow.wait_for(index + 1, "paused", &log);
    assert!(
        when.saturating_duration_since(asked) < Duration::from_secs(2),
        "{:?}",
        when.saturating_duration_since(asked)
    );
    assert_eq!(paused["text"], "Paused");
    world.pdrive(&["resume"]);
    let (index, _, _) = follow.wait_for(index + 1, "up_to_date", &log);

    // A local change: `syncing` while it waits to settle, naming the file, then up to date.
    world.write("from-the-bar.txt", b"watched by the bar");
    let (index, _, syncing) = follow.wait_for(index + 1, "syncing", &log);
    assert_eq!(syncing["text"], "Syncing 1 file");
    assert_eq!(
        syncing["in_progress"],
        serde_json::json!(["from-the-bar.txt"])
    );
    let (index, _, _) = follow.wait_for(index + 1, "up_to_date", &log);
    assert!(world.remote_has("from-the-bar.txt", b"watched by the bar"));

    // Stopped: `not_running` as soon as the daemon is gone, then back when it starts again.
    daemon.terminate();
    let gone = Instant::now();
    let (index, when, _) = follow.wait_for(index + 1, "not_running", &nothing);
    assert!(
        when.saturating_duration_since(gone) < Duration::from_secs(2),
        "{:?}",
        when.saturating_duration_since(gone)
    );
    let daemon = world.daemon(FAST);
    let log = || daemon.log();
    follow.wait_for(index + 1, "up_to_date", &log);

    // Every line is one status of `pdrive status --json`'s fields, never twice the same in a
    // row, and nothing else was printed.
    let lines: Vec<String> = follow
        .lines
        .lock()
        .unwrap()
        .iter()
        .map(|(_, line)| line.clone())
        .collect();
    for line in &lines {
        let value: Value = serde_json::from_str(line).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "held_deletions",
                "in_progress",
                "local_root",
                "problems",
                "reason",
                "state",
                "syncing",
                "text"
            ],
            "{line}"
        );
    }
    assert!(
        lines.windows(2).all(|pair| pair[0] != pair[1]),
        "{}",
        follow.shown()
    );
    world.assert_no_secret(&follow.shown());
    daemon.terminate();
}

#[test]
fn follow_ends_when_its_reader_is_gone_whether_or_not_the_daemon_runs() {
    let world = World::new();
    let start = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(["status", "--json", "--follow"]);
        world.environment(&mut command, &world.session);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    // Reads the first line, then closes the pipe as a bar that went away would: it ends at once,
    // not at the next change.
    let first_then_hang_up = |mut child: Child| {
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        drop(reader);
        let closed = Instant::now();
        let ended = eventually(Duration::from_secs(3), || {
            child.try_wait().unwrap().is_some()
        });
        if !ended {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(
            ended,
            "still running {:?} after its reader left",
            closed.elapsed()
        );
        value
    };

    // Waiting to try again (no daemon).
    assert_eq!(first_then_hang_up(start())["state"], "not_running");

    // Subscribed, nothing changing.
    let daemon = world.daemon(FAST);
    world.wait_state(&daemon, "up_to_date");
    assert_eq!(first_then_hang_up(start())["state"], "up_to_date");
    daemon.terminate();
}

/// `pdrive <args>` run in the synced folder (relative paths are the user's there).
fn pdrive_here(world: &World, args: &[&str]) -> Output {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    world.command_in(&world.session, &args, &world.local())
}

#[test]
fn exclude_while_running_takes_a_folder_off_the_disk_and_never_out_of_proton_drive() {
    let world = World::new();
    world.write("docs/a.txt", b"a");
    world.write("docs/sub/c.txt", b"c");
    world.write("keep.txt", b"kept");
    let daemon = world.daemon(FAST);
    world.wait_state(&daemon, "up_to_date");

    let output = world.pdrive(&["exclude"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "No directories are being excluded.\n");

    // Not entirely synced (paused, a file written meanwhile): refused, nothing removed.
    let output = world.pdrive(&["pause"]);
    assert!(output.status.success());
    world.write("docs/new.txt", b"not uploaded yet");
    let output = pdrive_here(&world, &["exclude", "add", "docs"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stdout));
    assert_eq!(
        text(&output.stderr),
        "cannot exclude docs: docs/new.txt is not in Proton Drive yet; nothing was changed (try \
         again once it is synced)\n"
    );
    assert_eq!(text(&output.stdout), "No directories are being excluded.\n");
    assert!(world.local_has("docs/new.txt", b"not uploaded yet"));
    assert!(world.local_has("docs/a.txt", b"a"));
    let output = world.pdrive(&["resume"]);
    assert!(output.status.success());
    assert!(
        eventually(PATIENCE, || world
            .remote_has("docs/new.txt", b"not uploaded yet")),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");

    // Synced: excluded, to the XDG trash; Proton Drive keeps it.
    let output = pdrive_here(&world, &["exclude", "add", "docs"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Excluded:\ndocs\n");
    assert!(!world.local().join("docs").exists());
    assert!(
        world
            .home
            .path()
            .join("data/Trash/files/docs/a.txt")
            .exists()
    );
    assert!(world.remote_has("docs/a.txt", b"a"));
    assert!(world.remote_has("docs/sub/c.txt", b"c"));
    let output = world.pdrive(&["exclude", "list"]);
    assert_eq!(text(&output.stdout), "Excluded:\ndocs\n");
    assert_eq!(
        world.filestatus(&["docs", "docs/a.txt", "keep.txt"]),
        [
            ("docs".to_owned(), "excluded".to_owned()),
            ("docs/a.txt".to_owned(), "excluded".to_owned()),
            ("keep.txt".to_owned(), "up to date".to_owned()),
        ]
    );
    assert!(
        daemon.log().contains("Excluded docs from the sync"),
        "{}",
        daemon.log()
    );

    // What another device adds to it is not downloaded.
    world.put_elsewhere("docs/from-elsewhere.txt", b"elsewhere");
    world.put_elsewhere("other.txt", b"other");
    assert!(
        eventually(PATIENCE, || world.local_has("other.txt", b"other")),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    assert!(!world.local().join("docs").exists());

    // A local folder of its name: a selective sync conflict, neither uploaded nor deleted.
    world.write("docs/mine.txt", b"mine");
    let json = world.wait_state(&daemon, "incomplete");
    let problem = json["problems"][0]["problem"].as_str().unwrap().to_owned();
    assert!(
        problem.starts_with("docs: unsyncable (selective sync conflict"),
        "{json}"
    );
    assert!(!world.remote_tree().contains_key("docs/mine.txt"));
    assert_eq!(world.file_state("docs/mine.txt"), "excluded");

    // Included again: downloaded and merged with the local folder.
    let output = pdrive_here(&world, &["exclude", "remove", "docs"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "No longer excluded:\ndocs\n");
    assert!(
        eventually(PATIENCE, || world
            .local_has("docs/from-elsewhere.txt", b"elsewhere")
            && world.remote_has("docs/mine.txt", b"mine")),
        "{}",
        daemon.log()
    );
    world.wait_state(&daemon, "up_to_date");
    assert!(world.local_has("docs/sub/c.txt", b"c"));
    assert_eq!(world.file_state("docs/a.txt"), "up to date");
    let output = pdrive_here(&world, &["exclude", "remove", "docs"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "docs is not excluded\n");
    let output = world.pdrive(&["exclude", "remove", "/etc"]);
    assert_eq!(
        text(&output.stderr),
        format!(
            "/etc is not excluded: it is not in the synced folder ({})\n",
            world.local().display()
        )
    );
    // Nothing ever went to Proton Drive's trash.
    let drive = world.fake.drive().unwrap();
    let trashed: Vec<&str> = drive
        .links
        .iter()
        .filter(|link| link.state != 1 && link.link_id != drive.root_link_id)
        .map(|link| link.link_id.as_str())
        .collect();
    assert!(trashed.is_empty(), "trashed in Proton Drive: {trashed:?}");
    daemon.terminate();
}

#[test]
fn exclude_with_the_daemon_stopped_works_on_the_database() {
    let world = World::new();
    world.write("docs/a.txt", b"a");
    world.write("keep.txt", b"kept");
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));

    let output = pdrive_here(&world, &["exclude", "add", "docs", "keep.txt", "/etc"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stdout), "Excluded:\ndocs\n");
    assert_eq!(
        text(&output.stderr),
        format!(
            "cannot exclude keep.txt: it is not a folder (only folders can be excluded)\n\
             cannot exclude /etc: it is not in the synced folder ({})\n",
            world.local().display()
        )
    );
    assert!(!world.local().join("docs").exists());
    let output = world.pdrive(&["exclude", "list"]);
    assert_eq!(text(&output.stdout), "Excluded:\ndocs\n");

    // The next sync leaves it alone: nothing trashed in Proton Drive, nothing downloaded.
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Up to date\n");
    assert!(world.remote_has("docs/a.txt", b"a"));
    assert!(!world.local().join("docs").exists());

    let output = pdrive_here(&world, &["exclude", "remove", "docs"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "No longer excluded:\ndocs\n");
    let output = world.pdrive(&["exclude", "list"]);
    assert_eq!(text(&output.stdout), "No directories are being excluded.\n");
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(world.local_has("docs/a.txt", b"a"));
}

/// An `XDG_RUNTIME_DIR` that is not absolute names no socket, like an unset one: `exclude` and
/// `reset` work on the database (whose lock tells whether a daemon runs) instead of failing.
#[test]
fn a_relative_runtime_folder_is_no_socket_and_the_database_is_used() {
    let world = World::new();
    world.write("docs/a.txt", b"a");
    let output = world.pdrive(&["sync", "--once"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let relative = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command.args(args).current_dir(world.local());
        world.environment(&mut command, &world.session);
        let output = command.env("XDG_RUNTIME_DIR", "runtime").output().unwrap();
        world.assert_no_secret(&format!("{}{}", text(&output.stdout), text(&output.stderr)));
        output
    };

    let output = relative(&["exclude", "list"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "No directories are being excluded.\n");
    let output = relative(&["exclude", "add", "docs"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Excluded:\ndocs\n");
    let output = relative(&["reset"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), RESET_DONE);
}
