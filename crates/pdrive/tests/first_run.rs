//! `docs/first-run.md`, steps 1 to 5, end to end: the real binary, signed in with
//! `pdrive login` against the fake server and a **private** keyring (`common`), runs every
//! command the procedure asks the reader to type, in its order, and checks what it says they will see.
//! The web app is played by a second session of the same account (an imported session file,
//! confined to the test folder like the web app's changes in the procedure), and systemd by a
//! stand-in for `systemctl` (`PDRIVE_SYSTEMCTL`).
//!
//! Then every `pdrive …` command that the documents cite (README, CHANGELOG, the guides, the
//! procedure) must be one this test ran, with the same subcommand and at least the cited options:
//! a command added to a document and never run fails the gate.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

mod common;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use common::{PrivateKeyring, text};
use fake_proton::{
    ContentOptions, DriveBuilder, FakeLogin, FakeProton, FakeSecondFactor, FakeUser, IssuedTokens,
    KeyMaterial,
};

const PASSWORD: &str = "correct horse battery staple";
const CODE: &str = "246810";

const TEST_FOLDER: &str = "/proton-drive-linux-tests";

/// What the reader uploads as `hello.txt` in the web application (a non-ASCII character keeps
/// UTF-8 covered end to end).
const HELLO: &str = "Hello, café!\n";

const FAST: &str = "poll_ms=300,settle_ms=300,settle_limit_ms=1500,offline_base_ms=300,\
                    offline_cap_ms=1000,attention_retry_ms=300,error_retry_ms=500,\
                    stop_grace_ms=2000,request_timeout_ms=3000,network_backoff_ms=100";

const PATIENCE: Duration = Duration::from_mins(1);

const SIGNED_IN: &str =
    "Signed in as alice. The session is kept in the system keyring (never your password).\n";

const RESET_DONE: &str = "pdrive forgot what was synced: the next sync merges both sides \
                          (nothing is deleted; files that differ on the two sides are kept as \
                          conflicted copies).\n";

/// The documents whose `pdrive` commands must all have been run.
const DOCUMENTS: [&str; 6] = [
    "README.md",
    "CHANGELOG.md",
    "docs/USER_GUIDE.md",
    "docs/DEVELOPER_GUIDE.md",
    "docs/first-run.md",
    "packaging/omarchy-plugin/README.md",
];

/// The stand-in for `systemctl`: starts `pdrive daemon` in the background (and notes that it
/// ran it), stops it with SIGTERM and waits for it to end, as systemd would.
const FAKE_SYSTEMCTL: &str = r#"#!/bin/sh
case "$2" in
  start)
    echo daemon >>"$PDRIVE_TEST_RAN"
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

/// A `pdrive` command as a document cites it or as the test ran it: its subcommand (with
/// `exclude`'s own), and its options without their values.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Invocation {
    subcommand: Vec<String>,
    options: BTreeSet<String>,
}

fn invocation(words: &[String]) -> Invocation {
    let subcommand: Vec<String> = match words {
        [first, second, ..]
            if first == "exclude" && ["add", "remove", "list"].contains(&second.as_str()) =>
        {
            vec![first.clone(), second.clone()]
        }
        [first, ..] if !first.starts_with('-') => vec![first.clone()],
        _ => Vec::new(),
    };
    let options = words
        .iter()
        .filter(|word| word.starts_with('-') && word.len() > 1)
        .map(|word| word.split('=').next().unwrap_or(word).to_owned())
        .collect();
    Invocation {
        subcommand,
        options,
    }
}

/// The `pdrive` commands of one piece of code (a line of a code block, or an inline span): a
/// `pdrive` word that starts the code, or follows a shell separator or a `$` prompt, then its
/// words up to the next separator.
fn commands_in(code: &str) -> Vec<Invocation> {
    const SEPARATORS: [&str; 7] = ["$", "|", "||", "&&", ";", ">", "#"];
    let tokens: Vec<&str> = code.split_whitespace().collect();
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let starts = match token.strip_prefix('(') {
            Some(rest) => rest == "pdrive",
            None => {
                *token == "pdrive"
                    && (index == 0
                        || tokens
                            .get(index - 1)
                            .is_some_and(|previous| SEPARATORS.contains(previous)))
            }
        };
        if !starts {
            continue;
        }
        let mut words = Vec::new();
        for word in tokens.iter().skip(index + 1) {
            if SEPARATORS.contains(word) || word.starts_with('#') {
                break;
            }
            let ends = word.ends_with(';') || word.ends_with(')');
            words.push(word.trim_end_matches([';', ')']).to_owned());
            if ends {
                break;
            }
        }
        if !words.is_empty() {
            found.push(invocation(&words));
        }
    }
    found
}

/// Every `pdrive` command a Markdown document cites, in code blocks and inline code (a span may
/// run over several lines of a paragraph).
fn cited(document: &str) -> Vec<Invocation> {
    let mut found = Vec::new();
    let mut paragraph = String::new();
    let mut fenced = false;
    let inline = |paragraph: &str| -> Vec<Invocation> {
        paragraph
            .split('`')
            .skip(1)
            .step_by(2)
            .flat_map(commands_in)
            .collect()
    };
    for line in document.lines() {
        if line.trim_start().starts_with("```") {
            found.extend(inline(&paragraph));
            paragraph.clear();
            fenced = !fenced;
        } else if fenced {
            found.extend(commands_in(line));
        } else if line.trim().is_empty() {
            found.extend(inline(&paragraph));
            paragraph.clear();
        } else {
            paragraph.push(' ');
            paragraph.push_str(line);
        }
    }
    found.extend(inline(&paragraph));
    found
}

#[test]
fn the_documents_commands_are_found_as_written() {
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
    let document = "Run `pdrive sync --once` then `pdrive status`.\n\
                    \n\
                    ```sh\n\
                    pdrive init --local ~/ProtonDriveTest --remote /proton-drive-linux-tests\n\
                    journalctl --user -u pdrive --since today\n\
                    cargo install --path crates/pdrive --locked\n\
                    $ pdrive exclude add ~/ProtonDrive/Photos\n\
                    ```\n\
                    A span over two lines: `Waiting: 2 deletions need confirmation\n\
                    (pdrive resume --allow-deletions)` and `pdrive` alone, \
                    `run pdrive login again`, `pdrive.service`, `pdrive --version`.\n";

    let found = cited(document);

    assert_eq!(
        found,
        vec![
            invocation(&words("sync --once")),
            invocation(&words("status")),
            invocation(&words("init --local ~ --remote /")),
            invocation(&words("exclude add ~/ProtonDrive/Photos")),
            invocation(&words("resume --allow-deletions")),
            invocation(&words("--version")),
        ]
    );
    assert_eq!(found[3].subcommand, ["exclude", "add"]);
    assert!(found[2].options.contains("--remote"));
}

/// The fake account (`alice`, TOTP), with what a new user's Drive holds when the procedure
/// starts: a file at the root. The test folder and `hello.txt` are created later, in the web
/// application, as the procedure asks.
struct World {
    fake: FakeProton,
    address_key: KeyMaterial,
    keyring: PrivateKeyring,
    home: tempfile::TempDir,
    /// The web app: a second session of the account, in a session file.
    web_session: PathBuf,
    web_tokens: IssuedTokens,
    ran: RefCell<Vec<Vec<String>>>,
}

impl World {
    fn new() -> Self {
        let login = FakeLogin {
            second_factor: FakeSecondFactor::Totp(CODE.to_owned()),
            ..FakeLogin::new("alice", PASSWORD)
        };
        let passphrase = login.key_passphrase().unwrap();
        let (user, address_key) =
            FakeUser::generated_with_address_key("alice", "alice@proton.test", &passphrase)
                .unwrap();
        let mut drive =
            DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
        let root = drive.root();
        drive
            .file_with_content(
                &root,
                "private-notes.txt",
                b"never downloaded by the procedure",
                &ContentOptions::current(),
            )
            .unwrap();
        let fake = FakeProton::start(FakeUser {
            drive: Some(drive.build()),
            ..user
        })
        .unwrap();
        fake.enable_login(login).unwrap();
        let home = tempfile::tempdir().unwrap();
        let web_tokens = fake.open_session();
        let web_session = home.path().join("web-app/session.json");
        std::fs::create_dir_all(web_session.parent().unwrap()).unwrap();
        let salted = base64::engine::general_purpose::STANDARD.encode(&passphrase);
        std::fs::write(
            &web_session,
            format!(
                r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{salted}","username":"alice"}}"#,
                web_tokens.uid, web_tokens.access_token, web_tokens.refresh_token
            ),
        )
        .unwrap();
        let runtime = home.path().join("run");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            fake,
            address_key,
            keyring: PrivateKeyring::start(),
            home,
            web_session,
            web_tokens,
            ran: RefCell::new(Vec::new()),
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    /// `pdrive <args>` as the user types it: their home, their keyring, the daemon's socket;
    /// noted for the documents' check.
    fn command(&self, args: &[&str]) -> Command {
        self.ran
            .borrow_mut()
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command
            .args(args)
            .current_dir(self.home.path())
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("PDRIVE_API_URL", self.fake.base_url())
            .env("PDRIVE_DAEMON_TIMINGS", FAST)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.keyring.address)
            .env("PDRIVE_TEST_KEYRING_BUS", &self.keyring.address);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).stdin(Stdio::null()).output().unwrap();
        self.assert_no_secret(&format!("{}{}", text(&output.stdout), text(&output.stderr)));
        output
    }

    /// Runs `args`, which must succeed; its standard output.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "pdrive {args:?}\n{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// `pdrive login [more]`, with `answers` typed one per line.
    fn login(&self, more: &[&str], answers: &[&str]) -> String {
        let args: Vec<&str> = std::iter::once("login")
            .chain(more.iter().copied())
            .collect();
        let mut child = self
            .command(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            for answer in answers {
                writeln!(stdin, "{answer}").unwrap();
            }
        }
        let output = child.wait_with_output().unwrap();
        let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
        self.assert_no_secret(&shown);
        assert!(output.status.success(), "{shown}");
        text(&output.stdout)
    }

    /// A change made in the web app: `pdrive <subcommand> --session-file <web> <rest>`.
    fn web(&self, subcommand: &str, rest: &[&str]) -> String {
        let session = self.web_session.to_str().unwrap();
        let args: Vec<&str> = [subcommand, "--session-file", session]
            .into_iter()
            .chain(rest.iter().copied())
            .collect();
        self.ok(&args)
    }

    /// The web app uploads `content` as `remote` (a new version with `--replace`).
    fn web_upload(&self, remote: &str, content: &[u8], replace: bool) {
        let source = self.path("web-app/upload");
        std::fs::write(&source, content).unwrap();
        let source = source.to_str().unwrap().to_owned();
        if replace {
            self.web("put", &["--replace", &source, remote]);
        } else {
            self.web("put", &[&source, remote]);
        }
    }

    fn secrets(&self) -> Vec<String> {
        let mut secrets = vec![PASSWORD.to_owned()];
        for uid in self.fake.open_sessions() {
            if let Some(tokens) = self.fake.tokens(&uid) {
                secrets.extend([tokens.uid, tokens.access_token, tokens.refresh_token]);
            }
        }
        secrets.extend([
            self.web_tokens.access_token.clone(),
            self.web_tokens.refresh_token.clone(),
        ]);
        secrets
    }

    fn assert_no_secret(&self, shown: &str) {
        for secret in self.secrets() {
            assert!(!shown.contains(&secret), "{shown}");
        }
    }

    /// `pdrive status --json`, parsed (exit code 3 when the daemon is not running).
    fn status_json(&self) -> serde_json::Value {
        let output = self.run(&["status", "--json"]);
        assert!(
            matches!(output.status.code(), Some(0 | 3)),
            "{}",
            text(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn wait_state(&self, state: &str, log: &dyn Fn() -> String) {
        let started = Instant::now();
        loop {
            let last = self.status_json();
            if last["state"] == state {
                return;
            }
            assert!(
                started.elapsed() < PATIENCE,
                "waited for {state}, last {last}\n{}",
                log()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The names of the files in Proton Drive in `state` (1 active, 2 trashed).
    fn remote_files(&self, state: i64) -> BTreeSet<String> {
        let drive = self.fake.drive().unwrap();
        drive
            .links
            .iter()
            .filter(|link| {
                link.state == state
                    && link
                        .file
                        .as_ref()
                        .is_some_and(|file| file.active_revision.is_some())
            })
            .map(|link| {
                fake_proton::inspect_node(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .name
            })
            .collect()
    }

    /// The first line of a long-running `pdrive <args>`, which is then stopped.
    fn first_line(&self, args: &[&str]) -> String {
        let mut child = self
            .command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let _ = child.kill();
        let _ = child.wait();
        line
    }
}

/// Kills a daemon the test started if the test ends without stopping it.
struct Reaper {
    pid_file: PathBuf,
    child: Option<Child>,
}

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn eventually(what: &str, log: &dyn Fn() -> String, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < PATIENCE, "{what}\n{}", log());
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn lines(output: &str) -> Vec<&str> {
    output.lines().collect()
}

fn local(world: &World, relative: &str) -> String {
    world.path(relative).to_str().unwrap().to_owned()
}

#[test]
fn the_first_trial_runs_step_by_step_and_runs_every_documented_command() {
    let world = World::new();
    let script = world.path("fake-systemctl");
    std::fs::write(&script, FAKE_SYSTEMCTL).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let systemd_ran = world.path("systemd-ran");
    let daemon_log = world.path("daemon.log");
    let pid_file = world.path("daemon.pid");
    let mut reaper = Reaper {
        pid_file: pid_file.clone(),
        child: None,
    };
    let log = || std::fs::read_to_string(&daemon_log).unwrap_or_default();
    // `pdrive start` and `stop`, systemd played by the stand-in.
    let systemd = |action: &str| -> String {
        let output = world
            .command(&[action])
            .env("PDRIVE_SYSTEMCTL", &script)
            .env("PDRIVE_TEST_BINARY", env!("CARGO_BIN_EXE_pdrive"))
            .env("PDRIVE_TEST_PID", &pid_file)
            .env("PDRIVE_TEST_LOG", &daemon_log)
            .env("PDRIVE_TEST_RAN", &systemd_ran)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
        world.assert_no_secret(&shown);
        assert!(
            output.status.success(),
            "pdrive {action}\n{shown}\n{}",
            log()
        );
        text(&output.stdout)
    };

    // Before: built, installed.
    assert_eq!(
        world.ok(&["--version"]),
        format!("pdrive {}\n", env!("CARGO_PKG_VERSION"))
    );

    // Step 1: sign in, then look without writing anything.
    let shown = world.login(&[], &["alice", PASSWORD, CODE]);
    assert!(
        shown
            .starts_with("This is a third-party application not officially supported by Proton.\n"),
        "{shown}"
    );
    assert!(
        shown.contains("Username: Password: Two-factor code: "),
        "{shown}"
    );
    assert!(shown.ends_with(SIGNED_IN), "{shown}");
    assert_eq!(world.keyring.pdrive_items().len(), 1);
    let whoami = world.ok(&["whoami"]);
    assert!(whoami.starts_with("Logged in as alice\nUsed "), "{whoami}");
    assert!(
        whoami.contains(
            "\nKeys unlocked: 1 user key, 1 address key\nSigning address: alice@proton.test\n"
        ),
        "{whoami}"
    );
    assert_eq!(world.ok(&["ls", "/"]), "private-notes.txt\n");

    // Before step 2, in the web application: the test folder and a small text file.
    world.web("mkdir", &[TEST_FOLDER]);
    world.web_upload(&format!("{TEST_FOLDER}/hello.txt"), HELLO.as_bytes(), false);
    assert_eq!(
        world.ok(&["ls", "/"]),
        "private-notes.txt\nproton-drive-linux-tests/\n"
    );
    assert!(
        world
            .ok(&["ls", "--long", "/"])
            .contains("proton-drive-linux-tests")
    );
    let drive_before = world.fake.drive().unwrap().links.len();

    // Step 2: the file of the test folder, downloaded and checked.
    std::fs::create_dir(world.path("tmp")).unwrap();
    let source = format!("{TEST_FOLDER}/hello.txt");
    let shown = world.ok(&["get", &source, &format!("{}/", local(&world, "tmp"))]);
    assert_eq!(
        shown,
        format!(
            "Downloaded {source} to {} ({} B)\n",
            local(&world, "tmp/hello.txt"),
            HELLO.len()
        )
    );
    assert_eq!(
        std::fs::read(world.path("tmp/hello.txt")).unwrap(),
        HELLO.as_bytes()
    );
    // Reading wrote nothing in Proton Drive.
    assert_eq!(world.fake.drive().unwrap().links.len(), drive_before);

    // Step 3: the test folder, synced once.
    let test_root = local(&world, "ProtonDriveTest");
    assert_eq!(
        world.ok(&["init", "--local", &test_root, "--remote", TEST_FOLDER]),
        format!(
            "pdrive will sync {test_root} with {TEST_FOLDER} in Proton Drive.\nRun `pdrive sync \
             --once` to sync now.\n"
        )
    );
    let shown = world.ok(&["sync", "--once"]);
    assert!(lines(&shown).contains(&"Downloaded hello.txt"), "{shown}");
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert_eq!(
        std::fs::read(world.path("ProtonDriveTest/hello.txt")).unwrap(),
        HELLO.as_bytes()
    );
    let trial = world.path("ProtonDriveTest/trial");
    let sync = || world.ok(&["sync", "--once"]);

    // 1. Create.
    std::fs::create_dir(&trial).unwrap();
    std::fs::write(trial.join("notes.txt"), "hello\n").unwrap();
    std::fs::write(trial.join("to-delete.txt"), "hello\n").unwrap();
    let shown = sync();
    for line in [
        "Created folder trial in Proton Drive",
        "Uploaded trial/notes.txt",
        "Uploaded trial/to-delete.txt",
        "Up to date",
    ] {
        assert!(lines(&shown).contains(&line), "{line}\n{shown}");
    }
    assert!(world.remote_files(1).contains("notes.txt"));
    // 2. Edit.
    std::fs::write(trial.join("notes.txt"), "hello\none more line\n").unwrap();
    assert_eq!(
        sync(),
        "Uploaded a new version of trial/notes.txt\nUp to date\n"
    );
    // 3. Rename.
    std::fs::rename(trial.join("notes.txt"), trial.join("journal.txt")).unwrap();
    assert_eq!(
        sync(),
        "Moved trial/notes.txt to trial/journal.txt in Proton Drive\nUp to date\n"
    );
    // The web application reads what pdrive uploaded: downloaded from there, the file is
    // identical to the local one.
    let web_downloads = world.path("web-app/downloads");
    std::fs::create_dir(&web_downloads).unwrap();
    world.web(
        "get",
        &[
            &format!("{TEST_FOLDER}/trial/journal.txt"),
            &format!("{}/", web_downloads.to_str().unwrap()),
        ],
    );
    assert_eq!(
        std::fs::read(web_downloads.join("journal.txt")).unwrap(),
        std::fs::read(trial.join("journal.txt")).unwrap()
    );
    // 4. A file sent from the web app.
    world.web_upload(
        &format!("{TEST_FOLDER}/trial/from-web.txt"),
        b"from the web\n",
        false,
    );
    assert_eq!(sync(), "Downloaded trial/from-web.txt\nUp to date\n");
    // 5. Conflict: edited here and replaced from the web before the next sync.
    std::fs::write(trial.join("journal.txt"), "edited here, naïvely\n").unwrap();
    world.web_upload(
        &format!("{TEST_FOLDER}/trial/journal.txt"),
        b"edited on the web\n",
        true,
    );
    let shown = sync();
    assert!(
        lines(&shown).iter().any(|line| line.starts_with(
            "Conflict: trial/journal.txt changed on both sides; this computer's version is now \
             trial/journal (conflicted copy "
        )),
        "{shown}"
    );
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert_eq!(
        std::fs::read(trial.join("journal.txt")).unwrap(),
        b"edited on the web\n"
    );
    let copy = std::fs::read_dir(&trial)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .find(|name| name.starts_with("journal (conflicted copy "))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(trial.join(&copy)).unwrap(),
        "edited here, naïvely\n"
    );
    assert!(
        world.remote_files(1).contains(&copy),
        "the copy is uploaded"
    );
    // 6. Deleted here: to Proton Drive's trash.
    std::fs::remove_file(trial.join("to-delete.txt")).unwrap();
    assert_eq!(
        sync(),
        "Moved to Proton Drive's trash: trial/to-delete.txt (deleted here)\nUp to date\n"
    );
    assert!(world.remote_files(2).contains("to-delete.txt"));
    // 7. Deleted in the web app: to the desktop's trash.
    world.web("rm", &[&format!("{TEST_FOLDER}/trial/from-web.txt")]);
    assert_eq!(
        sync(),
        "Moved to the trash: trial/from-web.txt (deleted in Proton Drive)\nUp to date\n"
    );
    assert_eq!(
        std::fs::read(world.path("data/Trash/files/from-web.txt")).unwrap(),
        b"from the web\n"
    );
    assert!(
        world
            .path("data/Trash/info/from-web.txt.trashinfo")
            .is_file()
    );
    // 8. Nothing left to do.
    assert_eq!(sync(), "Up to date\n");
    assert_eq!(
        world.ok(&["sync", "--once", "--allow-deletions"]),
        "Up to date\n"
    );
    let output = world.run(&["sync", "--once", "--stats"]);
    assert!(output.status.success());
    assert!(
        text(&output.stderr).starts_with("Stats: "),
        "{}",
        text(&output.stderr)
    );
    // The developer's look at the test folder, with the imported session.
    let listing = world.web("ls", &["--long", TEST_FOLDER]);
    assert!(listing.contains("trial"), "{listing}");
    assert!(listing.contains("hello.txt"), "{listing}");

    // Step 4: the daemon.
    assert_eq!(systemd("stop"), "pdrive isn't running!\n");
    let output = world.run(&["status"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(text(&output.stdout), "Not running\n");
    assert_eq!(systemd("start"), "Starting pdrive...\nDone!\n");
    world.wait_state("up_to_date", &log);
    assert_eq!(world.ok(&["status"]), "Up to date\n");
    let trial_path = local(&world, "ProtonDriveTest/trial");
    assert_eq!(
        world.ok(&["filestatus", &trial_path]),
        format!("{trial_path}: up to date\n")
    );
    let copy_path = format!("{trial_path}/{copy}");
    let files: serde_json::Value =
        serde_json::from_str(&world.ok(&["filestatus", "--json", &copy_path])).unwrap();
    assert_eq!(files[0]["state"], "conflict", "{files}");
    // Written here: synced within seconds.
    std::fs::write(
        trial.join("from-daemon.txt"),
        "sent by the daemon, café au lait\n",
    )
    .unwrap();
    eventually("uploaded by the daemon", &log, || {
        world.remote_files(1).contains("from-daemon.txt")
    });
    world.wait_state("up_to_date", &log);
    // Changed in the web app: fetched by the daemon.
    world.web_upload(
        &format!("{TEST_FOLDER}/trial/from-web-2.txt"),
        b"from the web, again\n",
        false,
    );
    eventually("downloaded by the daemon", &log, || {
        trial.join("from-web-2.txt").is_file()
    });
    // While the daemon holds the session, the direct tools are refused.
    let output = world.run(&["whoami"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("another pdrive process (the daemon?) is using the session"),
        "{}",
        text(&output.stderr)
    );
    // What the bar reads.
    world.wait_state("up_to_date", &log);
    assert_eq!(world.first_line(&["status", "--follow"]), "Up to date\n");
    let followed: serde_json::Value =
        serde_json::from_str(&world.first_line(&["status", "--json", "--follow"])).unwrap();
    assert_eq!(followed["state"], "up_to_date");
    assert_eq!(followed["local_root"], test_root.as_str());
    // Pause and resume.
    assert_eq!(
        world.ok(&["pause"]),
        "Paused (a transfer in progress finishes first). Run `pdrive resume` to sync again.\n"
    );
    assert_eq!(world.ok(&["status"]), "Paused\n");
    assert_eq!(world.ok(&["resume"]), "Resumed.\n");
    assert_eq!(
        world.ok(&["resume", "--allow-deletions"]),
        "Not paused.\nNo deletions are waiting for confirmation.\n"
    );
    world.wait_state("up_to_date", &log);
    // Selective sync.
    assert_eq!(
        world.ok(&["exclude", "list"]),
        "No directories are being excluded.\n"
    );
    assert_eq!(
        world.ok(&["exclude"]),
        "No directories are being excluded.\n"
    );
    let excluded = local(&world, "ProtonDriveTest/trial");
    assert_eq!(
        world.ok(&["exclude", "add", &excluded]),
        "Excluded:\ntrial\n"
    );
    assert!(!Path::new(&excluded).exists());
    assert!(world.remote_files(1).contains("journal.txt"));
    assert_eq!(
        world.ok(&["exclude", "remove", &excluded]),
        "No longer excluded:\ntrial\n"
    );
    // Where the excluded folder's local copy went, and why.
    let shown = world.ok(&["log"]);
    assert!(
        shown.lines().any(|line| {
            line.contains("  Trashed here: trial, in the trash as ")
                && line.ends_with(" (excluded from the sync; it stays in Proton Drive)")
        }),
        "{shown}"
    );
    eventually("downloaded again", &log, || {
        [
            "journal.txt",
            "from-daemon.txt",
            "from-web-2.txt",
            copy.as_str(),
        ]
        .iter()
        .all(|name| trial.join(name).is_file())
    });
    world.wait_state("up_to_date", &log);
    // Reset while running: merged again, nothing deleted.
    assert_eq!(world.ok(&["reset"]), RESET_DONE);
    world.wait_state("up_to_date", &log);
    assert!(trial.join("journal.txt").is_file());
    assert!(trial.join(&copy).is_file());
    assert_eq!(systemd("stop"), "pdrive daemon stopped.\n");
    assert!(log().contains("Stopped"), "{}", log());
    world.assert_no_secret(&log());

    // Diagnosis: the daemon by hand, with what it costs.
    let mut daemon = world
        .command(&["daemon", "--stats"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = rustix::process::Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
    let stderr = daemon.stderr.take().unwrap();
    reaper.child = Some(daemon);
    world.wait_state("up_to_date", &|| String::new());
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    let mut journal = String::new();
    std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut journal).unwrap();
    let status = reaper.child.take().unwrap().wait().unwrap();
    assert!(status.success(), "{journal}");
    assert!(journal.contains("Stats: "), "{journal}");
    world.assert_no_secret(&journal);

    // Step 5: all of "My files" in ~/ProtonDrive, the test's setup set aside.
    assert_eq!(systemd("stop"), "pdrive isn't running!\n");
    std::fs::rename(world.path("state/pdrive"), world.path("state/pdrive-trial")).unwrap();
    let everything = local(&world, "ProtonDrive");
    assert_eq!(
        world.ok(&["init", "--local", &everything, "--remote", "/"]),
        format!(
            "pdrive will sync {everything} with / in Proton Drive.\nRun `pdrive sync --once` to \
             sync now.\n"
        )
    );
    let shown = world.ok(&["sync", "--once"]);
    assert!(
        lines(&shown).contains(&"Downloaded private-notes.txt"),
        "{shown}"
    );
    assert!(
        lines(&shown).contains(&"Downloaded proton-drive-linux-tests/trial/journal.txt"),
        "{shown}"
    );
    assert!(
        lines(&shown)
            .iter()
            .all(|line| !line.starts_with("Uploaded") && !line.starts_with("Moved")),
        "a merge into an empty folder only downloads\n{shown}"
    );
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert_eq!(systemd("start"), "Starting pdrive...\nDone!\n");
    world.wait_state("up_to_date", &log);
    assert_eq!(systemd("stop"), "pdrive daemon stopped.\n");

    // Going back: reset with the daemon stopped, sign out, sign in again.
    assert_eq!(world.ok(&["reset"]), RESET_DONE);
    let shown = world.ok(&["sync", "--once"]);
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert!(!shown.contains("trash"), "a reset deletes nothing\n{shown}");
    assert_eq!(
        world.ok(&["logout"]),
        "Signed out of alice: the session is revoked and removed from the system keyring.\n"
    );
    assert!(world.keyring.pdrive_items().is_empty());
    let shown = world.login(&["--username", "alice"], &[PASSWORD, CODE]);
    assert!(shown.ends_with(SIGNED_IN), "{shown}");
    assert!(world.ok(&["whoami"]).starts_with("Logged in as alice\n"));
    // The tools on Proton Drive, as the user guide shows them.
    let report = world.path("report.pdf");
    std::fs::write(&report, b"%PDF-1.7 a report").unwrap();
    let report = report.to_str().unwrap();
    assert_eq!(
        world.ok(&["mkdir", "/Documents"]),
        "Created folder /Documents\n"
    );
    assert!(
        world
            .ok(&["put", report, "/Documents/"])
            .starts_with("Uploaded ")
    );
    assert!(
        world
            .ok(&["put", "--replace", report, "/Documents/report.pdf"])
            .starts_with("Uploaded ")
    );
    assert_eq!(world.ok(&["ls", "/Documents"]), "report.pdf\n");
    assert_eq!(
        world.ok(&["mkdir", "/Archives"]),
        "Created folder /Archives\n"
    );
    assert_eq!(
        world.ok(&["mv", "/Documents/report.pdf", "/Archives/"]),
        "Moved /Documents/report.pdf to /Archives/report.pdf\n"
    );
    assert_eq!(
        world.ok(&["rm", "/Archives/report.pdf"]),
        "Moved to trash: /Archives/report.pdf\n"
    );

    // Every command the documents cite was run here.
    let mut ran: Vec<Invocation> = world
        .ran
        .borrow()
        .iter()
        .map(|args| invocation(args))
        .collect();
    let by_systemd = std::fs::read_to_string(&systemd_ran).unwrap();
    assert!(!by_systemd.is_empty());
    ran.extend(
        by_systemd
            .lines()
            .map(|line| invocation(&line.split(' ').map(str::to_owned).collect::<Vec<_>>())),
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut missing = BTreeSet::new();
    let mut cited_count = 0;
    for document in DOCUMENTS {
        let content = std::fs::read_to_string(root.join(document)).unwrap();
        for wanted in cited(&content) {
            // pdrive's own answers, quoted by the documents (`pdrive will sync …`, `pdrive
            // 0.1.0`), and the crate graph (`pdrive → pdrive-engine`): not commands. Any other
            // word must be a command this test ran.
            if wanted.subcommand.first().is_some_and(|word| {
                ["will", "is", "isn't", "→", env!("CARGO_PKG_VERSION")].contains(&word.as_str())
            }) {
                continue;
            }
            cited_count += 1;
            let covered = ran.iter().any(|done| {
                done.subcommand == wanted.subcommand && wanted.options.is_subset(&done.options)
            });
            if !covered {
                missing.insert(format!("{document}: {wanted:?}"));
            }
        }
    }
    assert!(
        cited_count > 50,
        "the documents cite {cited_count} commands"
    );
    assert!(
        missing.is_empty(),
        "cited in the documents, never run by this test:\n{missing:#?}"
    );
}
