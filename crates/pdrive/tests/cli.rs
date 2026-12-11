//! Runs the real binary, the way a user or a systemd unit would.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fake_proton::{
    ContentOptions, Damage, Declared, DriveBuilder, FakeDrive, FakeProton, FakeUser, FileSpec,
    IssuedTokens, RecordedRequest, RevisionSigner,
};

fn pdrive() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    // Whatever the developer's shell exports must not leak into the tests.
    command
        .env_remove("PDRIVE_SESSION_FILE")
        .env_remove("PDRIVE_API_URL")
        // Nor may a test ever reach the developer's own keyring (a bus that does not exist) or
        // home (one that cannot be created): what needs a home gets a temporary one.
        .env_remove("PDRIVE_TEST_KEYRING_BUS")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/pdrive-tests-never-use-the-real-bus",
        )
        .env("HOME", "/nonexistent/pdrive-tests-never-use-the-real-home")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_RUNTIME_DIR");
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
fn whoami_without_a_session_file_uses_the_keyring_and_says_why_it_cannot() {
    let home = tempfile::tempdir().unwrap();

    let output = pdrive()
        .arg("whoami")
        .env("HOME", home.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        text(&output.stderr).starts_with("Error: cannot reach the system keyring"),
        "{}",
        text(&output.stderr)
    );
    // The session's lock, in the state folder of that home, and nothing else.
    assert!(
        home.path()
            .join(".local/state/pdrive/session.lock")
            .is_file()
    );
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

/// A refresh whose save fails leaves the only copy of the session in memory (the previous
/// refresh token is consumed): the command tries the save once more before it exits, then says
/// that the session is lost, instead of dropping it silently.
#[test]
fn a_refreshed_session_that_cannot_be_saved_is_tried_again_then_reported() {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = write_session_file(directory.path(), &tokens);
    let whoami = || {
        pdrive()
            .args(["whoami", "--session-file"])
            .arg(&path)
            .env("PDRIVE_API_URL", fake.base_url())
            .output()
            .unwrap()
    };
    // A first run writes this installation's client UID into the file.
    let first = whoami();
    assert!(first.status.success(), "{}", text(&first.stderr));
    // The session file can be read, but nothing can be written next to it any more.
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    fake.expire_access_tokens();

    let output = whoami();

    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("Warning: the refreshed session could not be saved ("),
        "{stderr}"
    );
    assert!(
        stderr.ends_with("; sign in again with `pdrive login`\n"),
        "{stderr}"
    );
    assert_no_secret(&output, &tokens);
    assert_no_secret(&output, &fake.tokens(&tokens.uid).unwrap());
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
        text(&output.stderr).contains("no active Drive volume"),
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

/// Bytes from a seed, different in every block.
fn content(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// The encrypted blocks of the file `link_id`.
fn blocks_of<'a>(drive: &'a mut FakeDrive, link_id: &str) -> &'a mut Vec<fake_proton::FakeBlock> {
    &mut drive
        .links
        .iter_mut()
        .find(|link| link.link_id == link_id)
        .and_then(|link| link.file.as_mut())
        .and_then(|file| file.active_revision.as_mut())
        .unwrap()
        .blocks
}

/// Files with content: in the test folder (blocks of 1 000 bytes, so that a file has several),
/// one per way a download can go wrong, and one at the root, outside the sandbox.
fn fake_with_files() -> FakeProton {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let mut drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    let root = drive.root();
    let tests = drive.folder(&root, "proton-drive-linux-tests").unwrap();
    let mut ids = Vec::new();
    for (name, declared, signer) in [
        ("good.bin", Declared::Truthful, RevisionSigner::Owner),
        ("altered.bin", Declared::Truthful, RevisionSigner::Owner),
        ("truncated.bin", Declared::Truthful, RevisionSigner::Owner),
        ("forged.bin", Declared::Truthful, RevisionSigner::Stranger),
        ("wrong-size.bin", Declared::WrongSize, RevisionSigner::Owner),
        ("wrong-sha1.bin", Declared::WrongSha1, RevisionSigner::Owner),
        ("expiring.bin", Declared::Truthful, RevisionSigner::Owner),
    ] {
        let options = ContentOptions {
            declared,
            signer,
            block_size: 1_000,
            ..ContentOptions::current()
        };
        ids.push(
            drive
                .file_with_content(&tests, name, &content(3_500, 1), &options)
                .unwrap(),
        );
    }
    drive
        .file_with_content(
            &root,
            "id_ed25519",
            &content(400, 2),
            &ContentOptions::current(),
        )
        .unwrap();
    drive.folder(&tests, "folder").unwrap();
    let mut drive = drive.build();
    // The listed hashes stay those of the upload, as on the real server.
    let altered = std::sync::Arc::make_mut(&mut blocks_of(&mut drive, &ids[1])[1].data);
    let middle = altered.len() / 2;
    altered[middle] ^= 0x01;
    let truncated = std::sync::Arc::make_mut(&mut blocks_of(&mut drive, &ids[2])[3].data);
    let half = truncated.len() / 2;
    truncated.truncate(half);
    FakeProton::start(FakeUser {
        drive: Some(drive),
        ..user
    })
    .unwrap()
}

fn block_fetches(fake: &FakeProton) -> usize {
    fake.requests()
        .iter()
        .filter(|request| request.path == "storage/blocks")
        .count()
}

#[test]
fn get_downloads_a_verified_file_under_its_name_and_only_then() {
    let fake = fake_with_files();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let downloads = tempfile::tempdir().unwrap();
    let target = downloads.path().join("copy.bin");

    let output = command(
        &fake,
        &session,
        &[
            "get",
            "/proton-drive-linux-tests/good.bin",
            target.to_str().unwrap(),
        ],
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        format!(
            "Downloaded /proton-drive-linux-tests/good.bin to {} (3.4 KiB)\n",
            target.display()
        )
    );
    assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
    assert_eq!(std::fs::read(&target).unwrap(), content(3_500, 1));
    assert_eq!(std::fs::read_dir(downloads.path()).unwrap().count(), 1);
    assert_no_secret(&output, &tokens);
    // Reads only: nothing was written to the account.
    assert!(writes(&fake).is_empty(), "{:?}", writes(&fake));

    // Into a folder, under the file's own name; an expired URL on the way is renewed.
    fake.expire_block_urls_at_fetch(2);
    let output = command(
        &fake,
        &session,
        &[
            "get",
            "/proton-drive-linux-tests/expiring.bin",
            downloads.path().to_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        std::fs::read(downloads.path().join("expiring.bin")).unwrap(),
        content(3_500, 1)
    );
    assert_eq!(std::fs::read_dir(downloads.path()).unwrap().count(), 2);
}

#[test]
fn get_publishes_nothing_when_anything_fails_to_verify() {
    let fake = fake_with_files();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let downloads = tempfile::tempdir().unwrap();
    let get = |name: &str| {
        command(
            &fake,
            &session,
            &[
                "get",
                &format!("/proton-drive-linux-tests/{name}"),
                downloads.path().to_str().unwrap(),
            ],
        )
    };

    for (name, expected) in [
        ("altered.bin", "block 2 is not the one listed"),
        ("truncated.bin", "block 4 is not the one listed"),
        (
            "forged.bin",
            "manifest signature of the revision is by none of the account's keys",
        ),
        ("wrong-size.bin", "but its author declared 3501 bytes"),
        ("wrong-sha1.bin", "but its author declared"),
    ] {
        let output = get(name);

        assert_eq!(output.status.code(), Some(1), "{name}");
        assert!(output.stdout.is_empty(), "{name}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(expected), "{name}: {stderr}");
        assert!(stderr.contains("nothing was written"), "{name}: {stderr}");
        assert_no_secret(&output, &tokens);
        // Neither the file nor its part file.
        assert_eq!(
            std::fs::read_dir(downloads.path()).unwrap().count(),
            0,
            "{name}"
        );
    }

    // The storage keeps saying the URL expired, even once renewed.
    fake.fail_matching(|request| request.path == "storage/blocks", 404);
    let output = get("good.bin");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("expired again"),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(std::fs::read_dir(downloads.path()).unwrap().count(), 0);
}

#[test]
fn get_never_overwrites_and_never_reads_outside_the_test_folder() {
    let fake = fake_with_files();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let downloads = tempfile::tempdir().unwrap();
    let existing = downloads.path().join("good.bin");
    std::fs::write(&existing, b"mine").unwrap();
    let refused = |args: &[&str], expected: &str| {
        let output = command(&fake, &session, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert_no_secret(&output, &tokens);
    };
    let into = downloads.path().to_str().unwrap();

    refused(
        &["get", "/proton-drive-linux-tests/good.bin", into],
        "already exists",
    );
    refused(&["get", "/id_ed25519", into], "not inside the test folder");
    refused(
        &["get", "/proton-drive-linux-tests/folder", into],
        "is a folder",
    );
    refused(
        &["get", "/proton-drive-linux-tests/missing", into],
        "no such file",
    );

    assert_eq!(block_fetches(&fake), 0);
    assert!(
        !fake
            .requests()
            .iter()
            .any(|request| request.path.contains("/revisions/"))
    );
    assert_eq!(std::fs::read(&existing).unwrap(), b"mine");
    assert_eq!(std::fs::read_dir(downloads.path()).unwrap().count(), 1);
}

#[test]
fn put_uploads_into_the_test_folder_and_get_brings_it_back_identical() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("report été.bin");
    std::fs::write(&source, content(10_240, 3)).unwrap();
    let run = |args: &[&str]| {
        let output = command(&fake, &session, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert_no_secret(&output, &tokens);
        text(&output.stdout)
    };
    run(&["mkdir", "/proton-drive-linux-tests"]);
    run(&["mkdir", "/proton-drive-linux-tests/run"]);
    let writes_before = writes(&fake).len();

    // Into a folder, under its own name; then to a new name.
    assert_eq!(
        run(&[
            "put",
            source.to_str().unwrap(),
            "/proton-drive-linux-tests/run"
        ]),
        format!(
            "Uploaded {} to /proton-drive-linux-tests/run/report été.bin (10 KiB)\n",
            source.display()
        )
    );
    assert_eq!(
        run(&[
            "put",
            source.to_str().unwrap(),
            "/proton-drive-linux-tests/run/copy.bin"
        ]),
        format!(
            "Uploaded {} to /proton-drive-linux-tests/run/copy.bin (10 KiB)\n",
            source.display()
        )
    );
    assert_eq!(
        run(&["ls", "/proton-drive-linux-tests/run"]),
        "copy.bin\nreport été.bin\n"
    );
    // Draft, verification, block URL, block, commit, twice.
    let expected: Vec<String> = (0..2)
        .flat_map(|n| {
            [
                "POST files".to_owned(),
                "POST blocks".to_owned(),
                "POST uploads".to_owned(),
                format!("PUT {}", revision_of_upload(&fake, n)),
            ]
        })
        .collect();
    assert_eq!(writes(&fake)[writes_before..], expected);

    let downloads = tempfile::tempdir().unwrap();
    run(&[
        "get",
        "/proton-drive-linux-tests/run/report été.bin",
        downloads.path().to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read(downloads.path().join("report été.bin")).unwrap(),
        content(10_240, 3)
    );
}

#[test]
fn put_replace_uploads_a_new_version_and_get_brings_it_back() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("notes.txt");
    let source_text = source.to_str().unwrap();
    let run = |args: &[&str]| command(&fake, &session, args);
    assert!(
        run(&["mkdir", "/proton-drive-linux-tests"])
            .status
            .success()
    );
    std::fs::write(&source, b"first version").unwrap();
    assert!(
        run(&["put", source_text, "/proton-drive-linux-tests"])
            .status
            .success()
    );

    // Without --replace, the existing file is left as it is, and the way to replace it named.
    std::fs::write(&source, content(5_000, 9)).unwrap();
    for destination in [
        "/proton-drive-linux-tests",
        "/proton-drive-linux-tests/notes.txt",
    ] {
        let output = run(&["put", source_text, destination]);
        assert_eq!(output.status.code(), Some(1), "{destination}");
        assert!(
            text(&output.stderr).contains(
                "/proton-drive-linux-tests/notes.txt already exists (pass --replace to upload a \
                 new version of a file)"
            ),
            "{destination}: {}",
            text(&output.stderr)
        );
    }
    let writes_before = writes(&fake).len();

    // Into the folder (the server's conflict names the file), then by its own path.
    for (n, destination) in [
        "/proton-drive-linux-tests",
        "/proton-drive-linux-tests/notes.txt",
    ]
    .into_iter()
    .enumerate()
    {
        let bytes = content(5_000 + n, 10 + n as u64);
        std::fs::write(&source, &bytes).unwrap();
        let output = run(&["put", "--replace", source_text, destination]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        assert_eq!(
            text(&output.stdout),
            format!(
                "Uploaded {} to /proton-drive-linux-tests/notes.txt (4.9 KiB)\n",
                source.display()
            )
        );
        assert_no_secret(&output, &tokens);
        let downloads = tempfile::tempdir().unwrap();
        let output = run(&[
            "get",
            "/proton-drive-linux-tests/notes.txt",
            downloads.path().to_str().unwrap(),
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(
            std::fs::read(downloads.path().join("notes.txt")).unwrap(),
            bytes
        );
    }
    // The first through the refused draft of a new file (the server names the file that holds
    // the name); each one a new revision, never a new file.
    let commits = (1..=2).map(|n| format!("PUT {}", revision_of_upload(&fake, n)));
    let expected: Vec<String> = std::iter::once("POST files".to_owned())
        .chain(commits.flat_map(|commit| {
            [
                "POST revisions".to_owned(),
                "POST blocks".to_owned(),
                "POST uploads".to_owned(),
                commit,
            ]
        }))
        .collect();
    assert_eq!(writes(&fake)[writes_before..], expected);
    let uploaded: Vec<fake_proton::FakeLink> = fake
        .drive()
        .unwrap()
        .links
        .into_iter()
        .filter(|link| link.link_id.starts_with("fake-file-"))
        .collect();
    assert_eq!(uploaded.len(), 1, "one file, several versions");
    let file = uploaded[0].file.as_ref().unwrap();
    assert_eq!(file.obsolete_revisions.len(), 2, "the history is kept");

    // Never outside the test folder, even with --replace.
    let output = run(&["put", "--replace", source_text, "/notes.txt"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("not inside the test folder"),
        "{}",
        text(&output.stderr)
    );
}

/// The revision ID that the `n`-th commit of the run was for (the last segment of its path).
fn revision_of_upload(fake: &FakeProton, n: usize) -> String {
    fake.requests()
        .into_iter()
        .filter(|request| request.method == "PUT" && request.path.contains("/revisions/"))
        .nth(n)
        .unwrap()
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn put_never_overwrites_and_never_writes_outside_the_test_folder() {
    let fake = fake_with_drive();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let session = write_session_file(directory.path(), &tokens);
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("notes.txt");
    std::fs::write(&source, b"local notes").unwrap();
    let source = source.to_str().unwrap();
    let refused = |args: &[&str], expected: &str| {
        let output = command(&fake, &session, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert_no_secret(&output, &tokens);
    };

    refused(
        &["put", source, "/Documents"],
        "/proton-drive-linux-tests does not exist",
    );
    command(&fake, &session, &["mkdir", "/proton-drive-linux-tests"]);
    command(
        &fake,
        &session,
        &["put", source, "/proton-drive-linux-tests"],
    );
    let before = writes(&fake).len();

    refused(&["put", source, "/"], "outside the test folder");
    refused(&["put", source, "/Documents"], "not inside the test folder");
    refused(
        &["put", source, "/proton-drive-linux-tests"],
        "/proton-drive-linux-tests/notes.txt already exists",
    );
    refused(&["put", source, "/notes.txt"], "/notes.txt already exists");
    refused(
        &[
            "put",
            local.path().to_str().unwrap(),
            "/proton-drive-linux-tests",
        ],
        "is not a regular file",
    );
    refused(
        &[
            "put",
            local.path().join("missing").to_str().unwrap(),
            "/proton-drive-linux-tests",
        ],
        "No such file",
    );

    // Only the draft of the name already taken reached Proton, which refused it (like the SDKs,
    // pdrive does not look the name up first: the server's answer is the authority); nothing
    // else, and nothing was created.
    assert_eq!(writes(&fake)[before..], ["POST files"]);
    let links = fake.drive().unwrap().links.len();
    assert_eq!(
        links, 8,
        "the 6 nodes made, the test folder, the one upload"
    );
}

/// Whatever a command was doing when the session ended for good (its first request, blocks
/// sent or fetched, a commit), it says the same thing: signed out, sign in again.
#[test]
fn a_session_that_ends_at_any_step_of_a_command_reads_signed_out() {
    type Matcher = fn(&RecordedRequest) -> bool;
    let first_request: Matcher = |request| request.path == "core/v4/users";
    let block_sent: Matcher = |request| request.path == "storage/uploads";
    let block_fetched: Matcher = |request| request.path == "storage/blocks";
    let commit: Matcher = |request| request.method == "PUT" && request.path.contains("/revisions/");
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("notes.txt");
    std::fs::write(&source, content(5_000, 4)).unwrap();
    let source = source.to_str().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let downloads = downloads.path().to_str().unwrap();
    let existing = "/proton-drive-linux-tests/existing.txt";
    let cases: [(&str, Matcher, Vec<&str>); 6] = [
        ("first request", first_request, vec!["ls", "/"]),
        (
            "blocks of a new file",
            block_sent,
            vec!["put", source, "/proton-drive-linux-tests"],
        ),
        (
            "commit of a new file",
            commit,
            vec!["put", source, "/proton-drive-linux-tests"],
        ),
        (
            "blocks of a new revision",
            block_sent,
            vec!["put", "--replace", source, existing],
        ),
        (
            "commit of a new revision",
            commit,
            vec!["put", "--replace", source, existing],
        ),
        (
            "blocks of a download",
            block_fetched,
            vec!["get", existing, downloads],
        ),
    ];
    for (step, at, args) in cases {
        let fake = fake_with_drive();
        let tokens = fake.open_session();
        let directory = tempfile::tempdir().unwrap();
        let session = write_session_file(directory.path(), &tokens);
        for setup in [
            vec!["mkdir", "/proton-drive-linux-tests"],
            vec!["put", source, existing],
        ] {
            let output = command(&fake, &session, &setup);
            assert!(output.status.success(), "{step}: {}", text(&output.stderr));
        }
        let before = fake.requests().len();
        // The request answers 401, and so does the refresh it triggers: the refresh token was
        // revoked meanwhile.
        fake.fail_matching(at, 401);
        fake.fail_matching(|request| request.path == "auth/v4/refresh", 401);

        let output = command(&fake, &session, &args);

        assert!(
            fake.requests()[before..].iter().any(at),
            "{step}: the command never reached that step"
        );
        assert_eq!(output.status.code(), Some(1), "{step}");
        assert_eq!(
            text(&output.stderr),
            "Signed out: the Proton session has expired or was revoked. Sign in again.\n",
            "{step}"
        );
        assert_no_secret(&output, &tokens);
    }
    assert_eq!(
        std::fs::read_dir(downloads).unwrap().count(),
        0,
        "a download cut by the end of the session writes nothing"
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
