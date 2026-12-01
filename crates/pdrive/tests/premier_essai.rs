//! `docs/premier-essai.md`, steps 1 to 5, end to end: the real binary, signed in with
//! `pdrive login` against the fake server and a **private** keyring (`common`), runs every
//! command the procedure asks Louis to type, in its order, and shows what it says he will see.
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
const TO_CHECK: &str = "/proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z";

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
    "docs/premier-essai.md",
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

/// The fake account (`alice`, TOTP), with what Louis's Drive holds for the procedure: files at
/// the root, the test folder and the files left in it on 28/11 for him to check.
struct World {
    fake: FakeProton,
    address_key: KeyMaterial,
    keyring: PrivateKeyring,
    home: tempfile::TempDir,
    /// The web app: a second session of the account, in a session file.
    web_session: PathBuf,
    web_tokens: IssuedTokens,
    /// What `docs/premier-essai.md` says is in `bonjour.txt`: 354 bytes, its last line
    /// starting with « Version 2 ».
    bonjour: Vec<u8>,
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
                "codes-de-recuperation.txt",
                b"never downloaded by the procedure",
                &ContentOptions::current(),
            )
            .unwrap();
        let tests = drive.folder(&root, "proton-drive-linux-tests").unwrap();
        let to_check = drive.folder(&tests, "a-verifier-par-louis").unwrap();
        let run = drive.folder(&to_check, "run-20261128T024649Z").unwrap();
        let mut bonjour =
            "Bonjour ! Ce fichier a été envoyé par pdrive, accents et « guillemets » compris.\n"
                .as_bytes()
                .to_vec();
        let last = "Version 2 : la même chose, une ligne plus loin.\n".as_bytes();
        bonjour.resize(354 - last.len() - 1, b'.');
        bonjour.push(b'\n');
        bonjour.extend_from_slice(last);
        drive
            .file_with_content(&run, "bonjour.txt", &bonjour, &ContentOptions::current())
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
            bonjour,
            ran: RefCell::new(Vec::new()),
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.path().join(relative)
    }

    /// `pdrive <args>` as Louis types it: his home, his keyring, the daemon's socket; noted for
    /// the documents' check.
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
    assert_eq!(
        world.ok(&["ls", "/"]),
        "codes-de-recuperation.txt\nproton-drive-linux-tests/\n"
    );
    assert!(
        world
            .ok(&["ls", "--long", "/"])
            .contains("proton-drive-linux-tests")
    );
    let drive_before = world.fake.drive().unwrap().links.len();

    // Step 2: one file of the test folder, downloaded and checked.
    std::fs::create_dir(world.path("tmp")).unwrap();
    let source = format!("{TO_CHECK}/bonjour.txt");
    let shown = world.ok(&["get", &source, &format!("{}/", local(&world, "tmp"))]);
    assert_eq!(
        shown,
        format!(
            "Downloaded {source} to {} (354 B)\n",
            local(&world, "tmp/bonjour.txt")
        )
    );
    let downloaded = std::fs::read(world.path("tmp/bonjour.txt")).unwrap();
    assert_eq!(downloaded, world.bonjour);
    assert!(
        text(&downloaded)
            .lines()
            .last()
            .unwrap()
            .starts_with("Version 2")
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
    assert!(
        lines(&shown).contains(&"Downloaded a-verifier-par-louis/run-20261128T024649Z/bonjour.txt"),
        "{shown}"
    );
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert_eq!(
        std::fs::read(
            world.path("ProtonDriveTest/a-verifier-par-louis/run-20261128T024649Z/bonjour.txt")
        )
        .unwrap(),
        world.bonjour
    );
    let essai = world.path("ProtonDriveTest/essai");
    let sync = || world.ok(&["sync", "--once"]);

    // 1. Create.
    std::fs::create_dir(&essai).unwrap();
    std::fs::write(essai.join("notes.txt"), "bonjour\n").unwrap();
    std::fs::write(essai.join("a-supprimer.txt"), "bonjour\n").unwrap();
    let shown = sync();
    for line in [
        "Created folder essai in Proton Drive",
        "Uploaded essai/notes.txt",
        "Uploaded essai/a-supprimer.txt",
        "Up to date",
    ] {
        assert!(lines(&shown).contains(&line), "{line}\n{shown}");
    }
    assert!(world.remote_files(1).contains("notes.txt"));
    // 2. Edit.
    std::fs::write(essai.join("notes.txt"), "bonjour\nune ligne de plus\n").unwrap();
    assert_eq!(
        sync(),
        "Uploaded a new version of essai/notes.txt\nUp to date\n"
    );
    // 3. Rename.
    std::fs::rename(essai.join("notes.txt"), essai.join("journal.txt")).unwrap();
    assert_eq!(
        sync(),
        "Moved essai/notes.txt to essai/journal.txt in Proton Drive\nUp to date\n"
    );
    // 4. A file sent from the web app.
    world.web_upload(
        &format!("{TEST_FOLDER}/essai/du-web.txt"),
        b"from the web\n",
        false,
    );
    assert_eq!(sync(), "Downloaded essai/du-web.txt\nUp to date\n");
    // 5. Conflict: edited here and replaced from the web before the next sync.
    std::fs::write(essai.join("journal.txt"), "édité ici\n").unwrap();
    world.web_upload(
        &format!("{TEST_FOLDER}/essai/journal.txt"),
        b"edited on the web\n",
        true,
    );
    let shown = sync();
    assert!(
        lines(&shown).iter().any(|line| line.starts_with(
            "Conflict: essai/journal.txt changed on both sides; this computer's version is now \
             essai/journal (conflicted copy "
        )),
        "{shown}"
    );
    assert!(shown.ends_with("Up to date\n"), "{shown}");
    assert_eq!(
        std::fs::read(essai.join("journal.txt")).unwrap(),
        b"edited on the web\n"
    );
    let copy = std::fs::read_dir(&essai)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .find(|name| name.starts_with("journal (conflicted copy "))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(essai.join(&copy)).unwrap(),
        "édité ici\n"
    );
    assert!(
        world.remote_files(1).contains(&copy),
        "the copy is uploaded"
    );
    // 6. Deleted here: to Proton Drive's trash.
    std::fs::remove_file(essai.join("a-supprimer.txt")).unwrap();
    assert_eq!(
        sync(),
        "Moved to Proton Drive's trash: essai/a-supprimer.txt (deleted here)\nUp to date\n"
    );
    assert!(world.remote_files(2).contains("a-supprimer.txt"));
    // 7. Deleted in the web app: to the desktop's trash.
    world.web("rm", &[&format!("{TEST_FOLDER}/essai/du-web.txt")]);
    assert_eq!(
        sync(),
        "Moved to the trash: essai/du-web.txt (deleted in Proton Drive)\nUp to date\n"
    );
    assert_eq!(
        std::fs::read(world.path("data/Trash/files/du-web.txt")).unwrap(),
        b"from the web\n"
    );
    assert!(world.path("data/Trash/info/du-web.txt.trashinfo").is_file());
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
    assert!(listing.contains("a-verifier-par-louis"), "{listing}");

    // Step 4: the daemon.
    assert_eq!(systemd("stop"), "pdrive isn't running!\n");
    let output = world.run(&["status"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(text(&output.stdout), "Not running\n");
    assert_eq!(systemd("start"), "Starting pdrive...\nDone!\n");
    world.wait_state("up_to_date", &log);
    assert_eq!(world.ok(&["status"]), "Up to date\n");
    let essai_path = local(&world, "ProtonDriveTest/essai");
    assert_eq!(
        world.ok(&["filestatus", &essai_path]),
        format!("{essai_path}: up to date\n")
    );
    let copy_path = format!("{essai_path}/{copy}");
    let files: serde_json::Value =
        serde_json::from_str(&world.ok(&["filestatus", "--json", &copy_path])).unwrap();
    assert_eq!(files[0]["state"], "conflict", "{files}");
    // Written here: synced within seconds.
    std::fs::write(essai.join("du-demon.txt"), "envoyé par le démon\n").unwrap();
    eventually("uploaded by the daemon", &log, || {
        world.remote_files(1).contains("du-demon.txt")
    });
    world.wait_state("up_to_date", &log);
    // Changed in the web app: fetched by the daemon.
    world.web_upload(
        &format!("{TEST_FOLDER}/essai/du-web-2.txt"),
        b"from the web, again\n",
        false,
    );
    eventually("downloaded by the daemon", &log, || {
        essai.join("du-web-2.txt").is_file()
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
    let to_check = local(&world, "ProtonDriveTest/a-verifier-par-louis");
    assert_eq!(
        world.ok(&["exclude", "add", &to_check]),
        "Excluded:\na-verifier-par-louis\n"
    );
    assert!(!Path::new(&to_check).exists());
    assert!(world.remote_files(1).contains("bonjour.txt"));
    assert_eq!(
        world.ok(&["exclude", "remove", &to_check]),
        "No longer excluded:\na-verifier-par-louis\n"
    );
    eventually("downloaded again", &log, || {
        Path::new(&to_check)
            .join("run-20261128T024649Z/bonjour.txt")
            .is_file()
    });
    world.wait_state("up_to_date", &log);
    // Reset while running: merged again, nothing deleted.
    assert_eq!(world.ok(&["reset"]), RESET_DONE);
    world.wait_state("up_to_date", &log);
    assert!(essai.join("journal.txt").is_file());
    assert!(essai.join(&copy).is_file());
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
    std::fs::rename(world.path("state/pdrive"), world.path("state/pdrive-essai")).unwrap();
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
        lines(&shown).contains(&"Downloaded codes-de-recuperation.txt"),
        "{shown}"
    );
    assert!(
        lines(&shown).contains(&"Downloaded proton-drive-linux-tests/essai/journal.txt"),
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
    let report = world.path("rapport.pdf");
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
            .ok(&["put", "--replace", report, "/Documents/rapport.pdf"])
            .starts_with("Uploaded ")
    );
    assert_eq!(world.ok(&["ls", "/Documents"]), "rapport.pdf\n");
    assert_eq!(
        world.ok(&["mkdir", "/Archives"]),
        "Created folder /Archives\n"
    );
    assert_eq!(
        world.ok(&["mv", "/Documents/rapport.pdf", "/Archives/"]),
        "Moved /Documents/rapport.pdf to /Archives/rapport.pdf\n"
    );
    assert_eq!(
        world.ok(&["rm", "/Archives/rapport.pdf"]),
        "Moved to trash: /Archives/rapport.pdf\n"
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
