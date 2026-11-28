//! Real-account trial of selective sync (ticket 019): the binary syncs a temporary local folder
//! with `/proton-drive-linux-tests/exclude-<UTC time>`, excludes a folder (refused first, while a
//! file in it is not uploaded), lets another device change it and move a synced file into it,
//! then includes it again. Proton Drive must keep everything; nothing goes to its trash but the
//! run's folder at the end.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis ». Run once per ticket, by hand, never at the same time as another real test:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive --test live_exclude -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! The binary runs with the imported session and a temporary `HOME`, `XDG_STATE_HOME` and
//! `XDG_DATA_HOME`: Louis's own state database and trash are never touched. Every output is
//! checked to hold no token. Changes "made elsewhere" are made by the binary's diagnostic
//! commands (`put`, `mv`), each one process like another device; `ls` lists names in the run's
//! folder only. The same scenario runs against the fake server in the gate (`rehearsal_…`), and
//! the real trial runs it again first: if it fails against the fake, no real request is sent.

#![cfg(test)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime};

use fake_proton::{DriveBuilder, FakeProton, FakeUser};
use pdrive_proton::sandbox::TEST_FOLDER_NAME;

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

struct Target<'a> {
    session: &'a Path,
    api_url: Option<String>,
    home: &'a Path,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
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

/// `exclude-20261128T031500Z`, from this machine's clock.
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
        "exclude-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

/// Runs `pdrive args` in `folder`; stops at the first output that shows a secret.
fn pdrive_in(target: &Target<'_>, folder: &Path, args: &[&str]) -> Output {
    let before = secrets(target.session);
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    command
        .args(args)
        .current_dir(folder)
        .env_remove("PDRIVE_API_URL")
        .env_remove("XDG_RUNTIME_DIR")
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
    println!("pdrive {}: exit {:?}", args.join(" "), output.status.code());
    for line in shown.lines() {
        println!("  {line}");
    }
    output
}

fn pdrive(target: &Target<'_>, args: &[&str]) -> Output {
    pdrive_in(target, target.home, args)
}

/// Runs `pdrive args`, which must succeed; its standard output.
fn succeed(target: &Target<'_>, args: &[&str]) -> String {
    let output = pdrive(target, args);
    assert!(
        output.status.success(),
        "STOP (pdrive {}): exit {:?}: {}{}",
        args.join(" "),
        output.status.code(),
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// `sync --once` until its outputs, together, hold a line for each of `expected` (prefixes) and
/// end up to date, and nothing else: the events of a change made elsewhere may reach the stream a
/// few seconds after it.
fn sync_until(target: &Target<'_>, step: &str, expected: &[&str]) -> String {
    let mut printed = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(10));
        }
        let output = pdrive(target, &["sync", "--once", "--stats"]);
        let stdout = text(&output.stdout);
        let stderr = text(&output.stderr);
        let still_checking = stderr.contains("still being checked");
        assert!(
            output.status.success() || still_checking,
            "STOP ({step}): exit {:?}: {stdout}{stderr}",
            output.status.code()
        );
        printed.push_str(&stdout);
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
        let seen = expected
            .iter()
            .all(|prefix| lines.iter().any(|line| line.starts_with(prefix)));
        if seen && output.status.success() {
            return printed;
        }
    }
    panic!("STOP ({step}): not seen after 4 runs:\n{printed}");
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

fn scenario(target: &Target<'_>) {
    let started = Instant::now();
    let run = format!("/{TEST_FOLDER_NAME}/{}", folder_name());
    let local = target.home.join("ProtonDrive");
    let scratch = target.home.join("scratch");
    std::fs::create_dir_all(local.join("big/sub")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let write = |path: &str, content: &[u8]| std::fs::write(local.join(path), content).unwrap();
    write("keep.txt", b"keep\n");
    write("big/x.txt", b"x\n");
    write("big/sub/y.txt", b"y\n");
    let put = |path: &str, content: &[u8]| {
        let source = scratch.join("upload");
        std::fs::write(&source, content).unwrap();
        succeed(
            target,
            &["put", source.to_str().unwrap(), &format!("{run}/{path}")],
        );
    };

    println!("== 1. init and first upload");
    succeed(target, &["mkdir", &run]);
    succeed(
        target,
        &["init", "--local", local.to_str().unwrap(), "--remote", &run],
    );
    sync_until(
        target,
        "first sync",
        &[
            "Uploaded keep.txt",
            "Created folder big in Proton Drive",
            "Uploaded big/x.txt",
            "Created folder big/sub in Proton Drive",
            "Uploaded big/sub/y.txt",
        ],
    );

    println!("== 2. refused while a file in it is not uploaded");
    write("big/pending.txt", b"pending\n");
    let output = pdrive_in(target, &local, &["exclude", "add", "big"]);
    assert_eq!(output.status.code(), Some(1), "STOP (refusal)");
    assert_eq!(
        text(&output.stderr),
        "cannot exclude big: big/pending.txt is not in Proton Drive yet; nothing was changed \
         (try again once it is synced)\n",
        "STOP (refusal)"
    );
    assert!(local.join("big/pending.txt").exists(), "STOP (refusal)");
    sync_until(target, "pending upload", &["Uploaded big/pending.txt"]);

    println!("== 3. excluded: off the disk, still in Proton Drive");
    let output = pdrive_in(target, &local, &["exclude", "add", "big"]);
    assert!(output.status.success(), "STOP (exclude add)");
    assert_eq!(
        text(&output.stdout),
        "Excluded:\nbig\n",
        "STOP (exclude add)"
    );
    assert!(!local.join("big").exists(), "STOP (exclude add)");
    assert_eq!(
        std::fs::read(target.home.join("data/Trash/files/big/sub/y.txt")).unwrap(),
        b"y\n",
        "STOP (exclude add): not in the temporary XDG trash"
    );
    assert_eq!(
        succeed(target, &["sync", "--once"]),
        "Up to date\n",
        "STOP (sync after exclude)"
    );
    let listed = succeed(target, &["ls", &format!("{run}/big")]);
    assert_eq!(
        listed, "pending.txt\nsub/\nx.txt\n",
        "STOP (exclude add): Proton Drive must keep it"
    );

    println!("== 4. changed elsewhere: ignored; a change outside it is synced");
    put("big/z.txt", b"z, made elsewhere\n");
    put("other.txt", b"other, made elsewhere\n");
    sync_until(target, "changes elsewhere", &["Downloaded other.txt"]);
    assert!(!local.join("big").exists(), "STOP (changes elsewhere)");

    println!("== 5. a synced file moved into it elsewhere: leaves the disk, stays in Proton");
    succeed(
        target,
        &["mv", &format!("{run}/keep.txt"), &format!("{run}/big")],
    );
    sync_until(
        target,
        "moved into the excluded folder",
        &["Moved to the trash: keep.txt (moved in Proton Drive into a folder excluded"],
    );
    let listed = succeed(target, &["ls", &format!("{run}/big")]);
    assert_eq!(
        listed, "keep.txt\npending.txt\nsub/\nx.txt\nz.txt\n",
        "STOP (moved into the excluded folder)"
    );

    println!("== 6. included again: downloaded");
    let output = pdrive_in(target, &local, &["exclude", "remove", "big"]);
    assert!(output.status.success(), "STOP (exclude remove)");
    assert_eq!(
        text(&output.stdout),
        "No longer excluded:\nbig\n",
        "STOP (exclude remove)"
    );
    sync_until(
        target,
        "included again",
        &["Created folder big", "Downloaded big/"],
    );
    assert_eq!(
        succeed(target, &["sync", "--once"]),
        "Up to date\n",
        "STOP (last sync)"
    );
    let expected: BTreeMap<String, Option<Vec<u8>>> = [
        ("big", None),
        ("big/keep.txt", Some(&b"keep\n"[..])),
        ("big/pending.txt", Some(&b"pending\n"[..])),
        ("big/sub", None),
        ("big/sub/y.txt", Some(&b"y\n"[..])),
        ("big/x.txt", Some(&b"x\n"[..])),
        ("big/z.txt", Some(&b"z, made elsewhere\n"[..])),
        ("other.txt", Some(&b"other, made elsewhere\n"[..])),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), content.map(<[u8]>::to_vec)))
    .collect();
    assert_eq!(
        local_tree(&local),
        expected,
        "STOP (last sync): the local tree"
    );

    // The run's folder to Proton's trash; the test folder stays.
    succeed(target, &["rm", &run]);
    println!("total: {:.1} s", started.elapsed().as_secs_f64());
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn exclude_on_the_real_account() {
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
    succeed(&target, &["mkdir", &format!("/{TEST_FOLDER_NAME}")]);
    scenario(&target);
}
