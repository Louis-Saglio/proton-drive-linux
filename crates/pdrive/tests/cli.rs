//! Runs the real binary, the way a user or a systemd unit would.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fake_proton::{Damage, DriveBuilder, FakeProton, FakeUser, FileSpec, IssuedTokens};

fn pdrive() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    // Whatever the developer's shell exports must not leak into the tests.
    command
        .env_remove("PDRIVE_SESSION_FILE")
        .env_remove("PDRIVE_API_URL");
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Locks the fake account's user key.
const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
/// [`KEY_PASSPHRASE`] in base64, as the session file stores it.
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

fn fake() -> FakeProton {
    FakeProton::start(FakeUser {
        used_space: 1_288_490_189,
        max_space: 536_870_912_000,
        ..FakeUser::generated("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap()
    })
    .unwrap()
}

fn write_session_file(directory: &Path, tokens: &IssuedTokens) -> PathBuf {
    write_session_file_with_key_pass(directory, tokens, KEY_PASSPHRASE_BASE64)
}

fn write_session_file_with_key_pass(
    directory: &Path,
    tokens: &IssuedTokens,
    key_pass_base64: &str,
) -> PathBuf {
    let path = directory.join("session.json");
    let document = format!(
        r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{key_pass_base64}","username":"alice"}}"#,
        tokens.uid, tokens.access_token, tokens.refresh_token
    );
    std::fs::write(&path, document).unwrap();
    path
}

fn assert_no_secret(output: &Output, tokens: &IssuedTokens) {
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    for secret in [&tokens.uid, &tokens.access_token, &tokens.refresh_token] {
        assert!(!shown.contains(secret.as_str()), "{shown}");
    }
}

#[test]
fn binary_prints_its_version() {
    let output = pdrive().arg("--version").output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        text(&output.stdout),
        format!("pdrive {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn binary_exits_with_2_on_unknown_command() {
    let output = pdrive().arg("frobnicate").output().unwrap();

    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn whoami_shows_the_account_and_its_storage() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);
    fake.expire_access_tokens();

    let output = pdrive()
        .args(["whoami", "--session-file"])
        .arg(&path)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "Logged in as alice\n\
         Used 1.2 GiB of 500 GiB\n\
         Keys unlocked: 1 user key, 1 address key\n\
         Signing address: alice@proton.test\n"
    );
    assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
    assert_no_secret(&output, &tokens);
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert!(text(&std::fs::read(&path).unwrap()).contains(&fresh.refresh_token));
    assert_no_secret(&output, &fresh);
}

#[test]
fn whoami_reads_the_session_file_from_the_environment() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = pdrive()
        .arg("whoami")
        .env("PDRIVE_SESSION_FILE", &path)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).starts_with("Logged in as alice\n"));
}

#[test]
fn whoami_without_a_session_fails_with_a_clear_message() {
    let output = pdrive().arg("whoami").output().unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("--session-file"));
}

#[test]
fn whoami_refuses_an_api_override_that_is_not_the_loopback() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = pdrive()
        .args(["whoami", "--session-file"])
        .arg(&path)
        .env("PDRIVE_API_URL", "https://drive-api.example.com/")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("127.0.0.1"));
    assert_no_secret(&output, &tokens);
    assert!(fake.requests().is_empty());
}

#[test]
fn whoami_reports_an_expired_session_without_secrets() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let mut stale = tokens.clone();
    stale.refresh_token = "already-consumed".to_owned();
    let path = write_session_file(directory.path(), &stale);
    fake.expire_access_tokens();

    let output = pdrive()
        .args(["whoami", "--session-file"])
        .arg(&path)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("Sign in again"));
    assert_no_secret(&output, &tokens);
    assert!(!text(&output.stderr).contains("already-consumed"));
}

#[test]
fn whoami_reports_a_wrong_key_passphrase_without_secrets() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    // Base64 of "not-the-key-passphrase-of-alice": 31 bytes, but not the ones that lock
    // alice's keys.
    let wrong = "bm90LXRoZS1rZXktcGFzc3BocmFzZS1vZi1hbGljZQ==";
    let path = write_session_file_with_key_pass(directory.path(), &tokens, wrong);

    let output = pdrive()
        .args(["whoami", "--session-file"])
        .arg(&path)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(text(&output.stderr).contains("key passphrase"), "{shown}");
    assert_no_secret(&output, &tokens);
    for secret in [wrong, "not-the-key-passphrase", "BEGIN PGP"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

fn fake_with_drive() -> FakeProton {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let mut drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    let root = drive.root();
    let documents = drive.folder(&root, "Documents").unwrap();
    drive.folder(&root, "Photos").unwrap();
    drive
        .file(
            &root,
            "notes.txt",
            &FileSpec {
                size: 42,
                sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
                modification_time: "2026-11-20T08:05:00.000Z".to_owned(),
            },
        )
        .unwrap();
    drive
        .damaged(&root, "hidden", None, Damage::UndecryptableName)
        .unwrap();
    drive
        .file(
            &documents,
            "rapport été.pdf",
            &FileSpec {
                size: 1_048_576,
                sha1: "84983e441c3bd26ebaae4aa1f95129e5e54670f1".to_owned(),
                modification_time: "2026-11-21T09:30:00+01:00".to_owned(),
            },
        )
        .unwrap();
    FakeProton::start(FakeUser {
        drive: Some(drive.build()),
        ..user
    })
    .unwrap()
}

fn ls(fake: &FakeProton, session: &Path, args: &[&str]) -> Output {
    pdrive()
        .arg("ls")
        .args(args)
        .env("PDRIVE_SESSION_FILE", session)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap()
}

#[test]
fn ls_lists_the_root_of_my_files() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);
    fake.expire_access_tokens();

    let output = ls(&fake, &path, &[]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "Documents/\nPhotos/\nnotes.txt\n<name cannot be decrypted>/\n"
    );
    // The undecryptable entry is shown and explained, never silently left out.
    let stderr = text(&output.stderr);
    assert!(stderr.starts_with("Warning: entry fake-link-"), "{stderr}");
    assert!(stderr.contains("the name cannot be decrypted"), "{stderr}");
    assert_no_secret(&output, &tokens);
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert!(text(&std::fs::read(&path).unwrap()).contains(&fresh.refresh_token));
    assert_no_secret(&output, &fresh);
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(!shown.contains("BEGIN PGP"), "{shown}");
    // Read-only: nothing but reads was sent.
    assert!(fake.requests().iter().all(|request| request.method == "GET"
        || request.path == "auth/v4/refresh"
        || request.path.ends_with("/links")));
}

#[test]
fn ls_long_shows_sizes_times_digests_revisions_and_signatures() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = ls(&fake, &path, &["--long", "/Documents"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let [header, entry] = lines.as_slice() else {
        panic!("{stdout}")
    };
    assert!(header.starts_with("TYPE"), "{stdout}");
    let columns: Vec<&str> = entry.split("  ").filter(|cell| !cell.is_empty()).collect();
    assert_eq!(columns[0], "file");
    assert_eq!(columns[1].trim(), "1048576");
    assert_eq!(columns[2], "2026-11-21 08:30");
    assert_eq!(columns[3], "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
    assert!(columns[4].starts_with("fake-revision-"), "{entry}");
    assert_eq!(columns[5].trim(), "valid");
    assert_eq!(columns[6], "rapport été.pdf");
    assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
}

#[test]
fn ls_of_a_file_shows_that_file() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = ls(&fake, &path, &["/Documents/rapport été.pdf"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "rapport été.pdf\n");
}

#[test]
fn ls_of_a_missing_path_fails_with_a_clear_message() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = ls(&fake, &path, &["/documents"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        text(&output.stderr),
        "Error: /documents: no such file or folder\n"
    );
}

#[test]
fn ls_on_an_account_without_drive_says_so_and_creates_nothing() {
    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);

    let output = ls(&fake, &path, &[]);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("no Drive volume"),
        "{}",
        text(&output.stderr)
    );
    assert!(
        fake.requests()
            .iter()
            .all(|request| request.method == "GET")
    );
}

fn command(fake: &FakeProton, session: &Path, args: &[&str]) -> Output {
    pdrive()
        .args(args)
        .env("PDRIVE_SESSION_FILE", session)
        .env("PDRIVE_API_URL", fake.base_url())
        .output()
        .unwrap()
}

/// Requests that change something, as `METHOD last-path-segment`.
fn writes(fake: &FakeProton) -> Vec<String> {
    fake.requests()
        .into_iter()
        .filter(|request| {
            request.method != "GET"
                && request.path != "auth/v4/refresh"
                && !request.path.ends_with("/links")
        })
        .map(|request| {
            format!(
                "{} {}",
                request.method,
                request.path.rsplit('/').next().unwrap()
            )
        })
        .collect()
}

#[test]
fn mkdir_mv_and_rm_work_inside_the_test_folder() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let run = |args: &[&str]| {
        let output = command(&fake, &session, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert_no_secret(&output, &tokens);
        text(&output.stdout)
    };

    assert_eq!(
        run(&["mkdir", "/proton-drive-linux-tests"]),
        "Created folder /proton-drive-linux-tests\n"
    );
    run(&["mkdir", "/proton-drive-linux-tests/run"]);
    run(&["mkdir", "/proton-drive-linux-tests/run/a"]);
    assert_eq!(
        run(&[
            "mv",
            "/proton-drive-linux-tests/run/a",
            "/proton-drive-linux-tests/run/b"
        ]),
        "Moved /proton-drive-linux-tests/run/a to /proton-drive-linux-tests/run/b\n"
    );
    run(&["mkdir", "/proton-drive-linux-tests/run/c"]);
    assert_eq!(
        run(&[
            "mv",
            "/proton-drive-linux-tests/run/b",
            "/proton-drive-linux-tests/run/c"
        ]),
        "Moved /proton-drive-linux-tests/run/b to /proton-drive-linux-tests/run/c/b\n"
    );
    assert_eq!(run(&["ls", "/proton-drive-linux-tests/run/c"]), "b/\n");
    assert_eq!(
        run(&["rm", "/proton-drive-linux-tests/run/c"]),
        "Moved to trash: /proton-drive-linux-tests/run/c\n"
    );
    assert_eq!(run(&["ls", "/proton-drive-linux-tests/run"]), "");
    assert_eq!(
        writes(&fake),
        [
            "POST folders",
            "POST folders",
            "POST folders",
            "PUT rename",
            "POST folders",
            "PUT move",
            "POST trash_multiple",
        ]
    );
}

#[test]
fn write_commands_refuse_everything_outside_the_test_folder() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let refused = |args: &[&str], expected: &str| {
        let output = command(&fake, &session, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert_no_secret(&output, &tokens);
    };

    // No test folder yet: nothing can be written but the test folder itself.
    refused(
        &["mkdir", "/Documents/x"],
        "/proton-drive-linux-tests does not exist",
    );
    refused(
        &["rm", "/notes.txt"],
        "/proton-drive-linux-tests does not exist",
    );
    command(&fake, &session, &["mkdir", "/proton-drive-linux-tests"]);
    command(&fake, &session, &["mkdir", "/proton-drive-linux-tests/run"]);
    let before = writes(&fake).len();

    refused(&["mkdir", "/elsewhere"], "outside the test folder");
    refused(&["mkdir", "/Documents/x"], "not inside the test folder");
    refused(&["rm", "/notes.txt"], "not inside the test folder");
    refused(&["rm", "/proton-drive-linux-tests"], "itself is never");
    refused(
        &["mv", "/notes.txt", "/proton-drive-linux-tests/"],
        "not inside the test folder",
    );
    refused(
        &["mv", "/proton-drive-linux-tests/run", "/"],
        "outside the test folder",
    );
    refused(
        &["mv", "/Documents", "/Archive"],
        "not inside the test folder",
    );
    refused(
        &["mkdir", "/proton-drive-linux-tests"],
        "/proton-drive-linux-tests already exists",
    );

    assert_eq!(writes(&fake).len(), before, "{:?}", writes(&fake));
    let output = command(&fake, &session, &["ls"]);
    assert_eq!(
        text(&output.stdout),
        "Documents/\nPhotos/\nnotes.txt\nproton-drive-linux-tests/\n<name cannot be decrypted>/\n"
    );
}

#[test]
fn whoami_help_states_the_client_is_unofficial() {
    let output = pdrive().args(["whoami", "--help"]).output().unwrap();

    assert!(output.status.success());
    assert!(
        text(&output.stdout)
            .contains("This is a third-party application not officially supported by Proton.")
    );
}
