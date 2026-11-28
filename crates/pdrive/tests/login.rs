//! `pdrive login` and `pdrive logout`, the real binary against the fake server and a **private**
//! gnome-keyring: its own D-Bus daemon (a configuration with no service to activate) and its own
//! keyring files in a temporary home. The developer's keyring is never reached: the binary only
//! uses the Secret Service against a test server when `PDRIVE_TEST_KEYRING_BUS` names the bus it
//! was given, and every other test points it at a bus that does not exist.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use fake_proton::{
    DriveBuilder, FakeChallenge, FakeLogin, FakeProton, FakeSecondFactor, FakeUser,
    VerificationStep,
};

const PASSWORD: &str = "correct horse battery staple";
const SECOND_PASSWORD: &str = "the mailbox password";
const CODE: &str = "246810";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A D-Bus session bus and a gnome-keyring of the test's own, in a temporary folder.
struct PrivateKeyring {
    root: tempfile::TempDir,
    address: String,
    bus: Child,
    keyring: Child,
}

impl PrivateKeyring {
    fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["home", "data", "config", "cache", "run"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        std::fs::set_permissions(
            root.path().join("run"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let socket = root.path().join("bus");
        let address = format!("unix:path={}", socket.display());
        // No <servicedir>: nothing can be activated on this bus, least of all the developer's
        // own keyring daemon.
        let config = format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n"
        );
        let config_path = root.path().join("bus.conf");
        std::fs::write(&config_path, config).unwrap();
        let bus = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config_path.display()))
            .args(["--nofork", "--nopidfile"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon is needed by this test (package dbus)");
        wait_for(|| socket.exists(), "the private bus");
        let mut keyring = Command::new("gnome-keyring-daemon")
            .args(["--foreground", "--components=secrets", "--unlock"])
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("HOME", root.path().join("home"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("XDG_RUNTIME_DIR", root.path().join("run"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("gnome-keyring-daemon is needed by this test (package gnome-keyring)");
        // `--unlock` reads the login keyring's password until the end of input, and creates
        // the keyring with it.
        {
            let mut stdin = keyring.stdin.take().unwrap();
            stdin.write_all(b"private-test-keyring").unwrap();
        }
        let started = Self {
            root,
            address,
            bus,
            keyring,
        };
        wait_for(|| started.has_default_collection(), "the private keyring");
        started
    }

    fn busctl(&self, args: &[&str]) -> Output {
        Command::new("busctl")
            .arg(format!("--address={}", self.address))
            .args(args)
            .env_clear()
            .output()
            .unwrap()
    }

    fn has_default_collection(&self) -> bool {
        let output = self.busctl(&[
            "call",
            "org.freedesktop.secrets",
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "ReadAlias",
            "s",
            "default",
        ]);
        output.status.success() && text(&output.stdout).contains("/collection/")
    }

    /// The paths of the items pdrive made (`application = pdrive`), unlocked ones.
    fn pdrive_items(&self) -> Vec<String> {
        let output = self.busctl(&[
            "call",
            "org.freedesktop.secrets",
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "SearchItems",
            "a{ss}",
            "1",
            "application",
            "pdrive",
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
            .split('"')
            .filter(|part| part.starts_with("/org/freedesktop/secrets/collection/"))
            .map(str::to_owned)
            .collect()
    }

    /// The secret of the one pdrive item, as `secret-tool` reads it.
    fn pdrive_secret(&self) -> serde_json::Value {
        let output = Command::new("secret-tool")
            .args(["lookup", "application", "pdrive"])
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn files(&self) -> &Path {
        self.root.path()
    }
}

impl Drop for PrivateKeyring {
    fn drop(&mut self) {
        for child in [&mut self.keyring, &mut self.bus] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for(mut ready: impl FnMut() -> bool, what: &str) {
    let started = Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{what} did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The fake account, which signs in as `login` says, with a Drive.
fn account(login: &FakeLogin) -> FakeProton {
    let passphrase = login.key_passphrase().unwrap();
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", &passphrase).unwrap();
    let mut drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    let root = drive.root();
    drive.folder(&root, "Documents").unwrap();
    let fake = FakeProton::start(FakeUser {
        drive: Some(drive.build()),
        ..user
    })
    .unwrap();
    fake.enable_login(login.clone()).unwrap();
    fake
}

struct World {
    fake: FakeProton,
    keyring: PrivateKeyring,
    home: tempfile::TempDir,
}

impl World {
    fn new(login: &FakeLogin) -> Self {
        Self {
            fake: account(login),
            keyring: PrivateKeyring::start(),
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("XDG_RUNTIME_DIR", self.runtime())
            .env("PDRIVE_API_URL", self.fake.base_url())
            .env("DBUS_SESSION_BUS_ADDRESS", &self.keyring.address)
            .env("PDRIVE_TEST_KEYRING_BUS", &self.keyring.address);
        command
    }

    fn runtime(&self) -> PathBuf {
        let runtime = self.home.path().join("run");
        if !runtime.exists() {
            std::fs::create_dir(&runtime).unwrap();
            std::fs::set_permissions(
                &runtime,
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
        }
        runtime
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).stdin(Stdio::null()).output().unwrap();
        self.assert_no_secret(&output);
        output
    }

    /// `pdrive login` with `answers` typed, one per line.
    fn login(&self, answers: &[&str]) -> Output {
        let mut child = self
            .command(&["login"])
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
        self.assert_no_secret(&output);
        output
    }

    /// Neither the passwords nor any token the fake ever issued is in what pdrive printed.
    fn assert_no_secret(&self, output: &Output) {
        let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
        for secret in self.secrets() {
            assert!(!shown.contains(&secret), "{shown}");
        }
    }

    fn secrets(&self) -> Vec<String> {
        let mut secrets = vec![PASSWORD.to_owned(), SECOND_PASSWORD.to_owned()];
        for uid in self.fake.open_sessions() {
            if let Some(tokens) = self.fake.tokens(&uid) {
                secrets.extend([tokens.uid, tokens.access_token, tokens.refresh_token]);
            }
        }
        secrets
    }

    /// No file pdrive or the keyring wrote holds a password or a token in clear.
    fn assert_no_secret_on_disk(&self) {
        let secrets = self.secrets();
        for root in [self.home.path(), self.keyring.files()] {
            for file in files_under(root) {
                let Ok(bytes) = std::fs::read(&file) else {
                    continue;
                };
                let content = text(&bytes);
                for secret in &secrets {
                    assert!(!content.contains(secret.as_str()), "{}", file.display());
                }
            }
        }
    }
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found
}

fn totp_login() -> FakeLogin {
    FakeLogin {
        second_factor: FakeSecondFactor::Totp(CODE.to_owned()),
        ..FakeLogin::new("alice", PASSWORD)
    }
}

#[test]
fn login_keeps_the_session_in_the_keyring_for_every_command_and_logout_revokes_it() {
    let world = World::new(&totp_login());

    let output = world.login(&["alice", PASSWORD, CODE]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    let shown = text(&output.stdout);
    assert!(
        shown
            .starts_with("This is a third-party application not officially supported by Proton.\n"),
        "{shown}"
    );
    assert!(
        shown.contains("Username: Password: Two-factor code: "),
        "{shown}"
    );
    assert!(shown.contains("Signed in as alice."), "{shown}");
    assert_eq!(world.keyring.pdrive_items().len(), 1);
    let stored = world.keyring.pdrive_secret();
    let client_uid = stored["client_uid"].as_str().unwrap().to_owned();
    assert!(client_uid.starts_with("pdrive-"), "{client_uid}");
    assert_eq!(world.fake.open_sessions().len(), 1);
    world.assert_no_secret_on_disk();

    // Every command without a session file uses the keyring's session.
    let whoami = world.run(&["whoami"]);
    assert!(whoami.status.success(), "{}", text(&whoami.stderr));
    assert!(text(&whoami.stdout).starts_with("Logged in as alice\n"));

    // A refresh is saved to the keyring before it is used: after a second one, only the
    // tokens saved by the first can work.
    for _ in 0..2 {
        world.fake.expire_access_tokens();
        let whoami = world.run(&["whoami"]);
        assert!(whoami.status.success(), "{}", text(&whoami.stderr));
    }
    let uid = world.fake.open_sessions().pop().unwrap();
    let fresh = world.fake.tokens(&uid).unwrap();
    assert_eq!(
        world.keyring.pdrive_secret()["refresh_token"].as_str(),
        Some(fresh.refresh_token.as_str())
    );
    world.assert_no_secret_on_disk();

    // A session of `pdrive login` writes anywhere in "My files", not only in the test folder.
    let mkdir = world.run(&["mkdir", "/Projects"]);
    assert!(mkdir.status.success(), "{}", text(&mkdir.stderr));
    assert_eq!(text(&mkdir.stdout), "Created folder /Projects\n");

    // Signing in again keeps this installation's ClientUID (its drafts stay its own) and
    // closes the session it replaces.
    let again = world.login(&["alice", PASSWORD, CODE]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(world.keyring.pdrive_items().len(), 1);
    assert_eq!(
        world.keyring.pdrive_secret()["client_uid"].as_str(),
        Some(client_uid.as_str())
    );
    let sessions = world.fake.open_sessions();
    assert_eq!(sessions.len(), 1);
    assert_ne!(sessions.first(), Some(&uid));

    let logout = world.run(&["logout"]);
    assert!(logout.status.success(), "{}", text(&logout.stderr));
    assert_eq!(
        text(&logout.stdout),
        "Signed out of alice: the session is revoked and removed from the system keyring.\n"
    );
    assert!(world.fake.open_sessions().is_empty());
    assert!(world.keyring.pdrive_items().is_empty());
    let whoami = world.run(&["whoami"]);
    assert_eq!(whoami.status.code(), Some(1));
    assert!(
        text(&whoami.stderr).contains("Not signed in: run `pdrive login`"),
        "{}",
        text(&whoami.stderr)
    );
    let logout = world.run(&["logout"]);
    assert_eq!(text(&logout.stdout), "Not signed in.\n");
}

#[test]
fn two_passwords_without_second_factor_sign_in() {
    let world = World::new(&FakeLogin {
        second_password: Some(SECOND_PASSWORD.to_owned()),
        ..FakeLogin::new("alice", PASSWORD)
    });

    let output = world.login(&["alice", PASSWORD, SECOND_PASSWORD]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("Second password (mailbox password): "));
    let whoami = world.run(&["whoami"]);
    assert!(whoami.status.success(), "{}", text(&whoami.stderr));
    world.assert_no_secret_on_disk();
}

#[test]
fn wrong_answers_are_refused_once_and_nothing_is_kept() {
    let world = World::new(&FakeLogin {
        second_password: Some(SECOND_PASSWORD.to_owned()),
        ..totp_login()
    });

    for (answers, message) in [
        (
            vec!["alice", "not the password"],
            "Error: wrong username or password\n",
        ),
        (
            vec!["alice", PASSWORD, "135791"],
            "Error: wrong two-factor code; nothing was kept, run `pdrive login` again\n",
        ),
        (
            vec!["alice", PASSWORD, CODE, "not the second password"],
            "Error: wrong second password; nothing was kept, run `pdrive login` again\n",
        ),
    ] {
        let output = world.login(&answers);

        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stderr), message);
        assert!(world.keyring.pdrive_items().is_empty());
        assert!(world.fake.open_sessions().is_empty());
    }
    let auths = world
        .fake
        .requests()
        .iter()
        .filter(|request| request.method == "POST" && request.path == "auth/v4")
        .count();
    assert_eq!(auths, 3, "one attempt per login, never replayed");
}

#[test]
fn a_human_verification_shows_its_page_waits_for_enter_and_replays_once() {
    let world = World::new(&FakeLogin::new("alice", PASSWORD));
    world.fake.require_human_verification(FakeChallenge {
        step: VerificationStep::Auth,
        token: "hv-token".to_owned(),
        web_url: Some("https://verify.proton.me/?methods=captcha&token=hv-token".to_owned()),
        solved: true,
    });

    let output = world.login(&["alice", PASSWORD, ""]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    let shown = text(&output.stdout);
    assert!(
        shown.contains(
            "Proton asks you to prove that you are human. Open this page in a browser, \
             complete the verification, then press Enter here:\n\n  \
             https://verify.proton.me/?methods=captcha&token=hv-token\n"
        ),
        "{shown}"
    );
    let replay = world
        .fake
        .requests()
        .into_iter()
        .rfind(|request| request.method == "POST" && request.path == "auth/v4")
        .unwrap();
    assert_eq!(
        replay.header("x-pm-human-verification-token"),
        Some("hv-token")
    );
    assert_eq!(world.keyring.pdrive_items().len(), 1);
}

#[test]
fn login_is_refused_while_another_pdrive_holds_the_session() {
    let world = World::new(&FakeLogin::new("alice", PASSWORD));
    // A first `pdrive login` waits for its username, the session's lock held.
    let mut first = world
        .command(&["login"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lock = world.home.path().join("state/pdrive/session.lock");
    wait_for(|| lock.exists(), "the first login");
    // The file exists from the moment it is opened; its lock follows at once.
    std::thread::sleep(Duration::from_millis(300));

    let second = world.login(&["alice", PASSWORD]);

    assert_eq!(second.status.code(), Some(1));
    assert!(
        text(&second.stderr).contains("another pdrive process (the daemon?) is using the session"),
        "{}",
        text(&second.stderr)
    );
    {
        let mut stdin = first.stdin.take().unwrap();
        writeln!(stdin, "alice\n{PASSWORD}").unwrap();
    }
    let first = first.wait_with_output().unwrap();
    assert!(first.status.success(), "{}", text(&first.stderr));
}

#[test]
fn the_keyring_is_never_used_against_a_test_server_without_a_private_one() {
    let world = World::new(&FakeLogin::new("alice", PASSWORD));

    let output = world
        .command(&["login"])
        .env_remove("PDRIVE_TEST_KEYRING_BUS")
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("the system keyring is not available to pdrive here"),
        "{}",
        text(&output.stderr)
    );
    // Refused before any question, any request.
    assert!(world.fake.requests().is_empty());
}

/// `pdrive status --json`, parsed.
fn status(world: &World) -> serde_json::Value {
    let output = world.run(&["status", "--json"]);
    serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null)
}

/// Waits until `pdrive status --json` is in `state`; panics with the daemon's log otherwise.
fn wait_status(world: &World, daemon: &mut Child, state: &str) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let last = status(world);
        if last["state"] == state {
            return last;
        }
        if started.elapsed() > Duration::from_mins(1) || daemon.try_wait().unwrap().is_some() {
            let _ = daemon.kill();
            let _ = daemon.wait();
            let mut log = String::new();
            if let Some(mut stderr) = daemon.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut stderr, &mut log);
            }
            panic!("waited for {state}, last {last}\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

const FAST: &str = "poll_ms=300,settle_ms=300,settle_limit_ms=1500,offline_base_ms=300,\
                    offline_cap_ms=1000,attention_retry_ms=300,error_retry_ms=500,\
                    stop_grace_ms=2000,request_timeout_ms=3000,network_backoff_ms=100";

fn daemon(world: &World) -> Child {
    world
        .command(&["daemon"])
        .env("PDRIVE_DAEMON_TIMINGS", FAST)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Stops the daemon (SIGTERM) and checks that its journal holds no secret.
fn terminate(world: &World, daemon: Child) {
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let output = daemon.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    world.assert_no_secret(&output);
}

#[test]
fn the_daemon_syncs_with_the_keyring_session_and_picks_up_a_new_sign_in() {
    let world = World::new(&FakeLogin::new("alice", PASSWORD));
    assert!(world.login(&["alice", PASSWORD]).status.success());
    let local = world.home.path().join("ProtonDrive");
    // A session of `pdrive login` syncs any folder, not only the test folder.
    let init = world.run(&["init", "--local", local.to_str().unwrap(), "--remote", "/"]);
    assert!(init.status.success(), "{}", text(&init.stderr));

    let mut running = daemon(&world);
    wait_status(&world, &mut running, "up_to_date");
    assert!(local.join("Documents").is_dir());
    // The daemon holds the session: a sign-in now would race its refreshes.
    let refused = world.login(&["alice", PASSWORD]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        text(&refused.stderr).contains("another pdrive process (the daemon?) is using the session"),
        "{}",
        text(&refused.stderr)
    );
    terminate(&world, running);

    // Signed out, the daemon waits for a session without holding the lock, and takes the new
    // one as soon as `pdrive login` has stored it.
    assert!(world.run(&["logout"]).status.success());
    let mut running = daemon(&world);
    let waiting = wait_status(&world, &mut running, "attention");
    assert!(waiting.to_string().contains("Not signed in"), "{waiting}");
    let login = world.login(&["alice", PASSWORD]);
    assert!(login.status.success(), "{}", text(&login.stderr));
    wait_status(&world, &mut running, "up_to_date");
    std::fs::write(
        local.join("from-the-daemon.txt"),
        b"synced with the keyring's session",
    )
    .unwrap();
    let started = Instant::now();
    while !world.fake.drive().is_some_and(|drive| {
        drive
            .links
            .iter()
            .any(|link| link.file.is_some() && link.state == 1)
    }) {
        assert!(started.elapsed() < Duration::from_mins(1), "never uploaded");
        std::thread::sleep(Duration::from_millis(100));
    }
    terminate(&world, running);
}
