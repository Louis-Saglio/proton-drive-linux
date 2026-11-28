//! Real-account test of `pdrive init` and `pdrive sync --once`, inside the sandbox (ticket 014):
//! a first look at the sync on the real server before the full trial of ticket 016.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis ». Run once per ticket, by hand, never at the same time as another real test:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive --test live_sync_once -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! The binary with the imported session, and a temporary `HOME`, `XDG_STATE_HOME` and
//! `XDG_DATA_HOME` (Louis's own state database and trash are never touched):
//! `mkdir /proton-drive-linux-tests/sync-<UTC time>`, a local tree of three small files,
//! `init`, `sync --once` (uploads), `sync --once` again (nothing to do), then a local edit, a
//! remote edit (`put --replace`) and a remote deletion (`rm`), `sync --once` (a revision sent, a
//! revision downloaded — a file this test uploaded —, the deleted file to the temporary XDG
//! trash: the read by ID of a trashed node on the real server), a local deletion and `sync
//! --once` (to Proton's trash), and `rm` of the run's folder. The report gives each command's
//! exit code and time; every output is checked to hold no token.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`) first.
//!
//! Since ticket 015 the remote side is read through the volume's event stream: a change made
//! "elsewhere" reaches pdrive once its event is in the stream, which on the real server may take
//! a few seconds (note 10 § 5: about 9 s seen by osirison). A sync that must see such a change
//! is run again (three times at most, 10 s apart) until it does, and the report says after how
//! long.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Instant, SystemTime};

use fake_proton::{DriveBuilder, FakeProton, FakeUser};

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// Where the binary talks to, with which session, and its temporary home.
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

/// `sync-20261128T031500Z`, from this machine's clock.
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
        "sync-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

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

/// Runs `pdrive args`, which must succeed; its standard output.
fn succeed(target: &Target<'_>, report: &mut Vec<String>, args: &[&str]) -> String {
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
    report.push(format!(
        "pdrive {}: exit 0 in {elapsed:.2} s",
        args.join(" ")
    ));
    let stdout = text(&output.stdout);
    for line in stdout.lines() {
        report.push(format!("  {line}"));
    }
    stdout
}

/// `sync --once` until its outputs, together, hold every `expected` line: the events of a
/// change made elsewhere may reach the stream a few seconds after the change. Every run must
/// succeed.
fn sync_until(target: &Target<'_>, report: &mut Vec<String>, expected: &[&str]) -> String {
    let started = Instant::now();
    let mut printed = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
        printed.push_str(&succeed(target, report, &["sync", "--once"]));
        if expected.iter().all(|line| printed.contains(line)) {
            report.push(format!(
                "  (seen after {} run(s), {:.1} s)",
                attempt + 1,
                started.elapsed().as_secs_f64()
            ));
            return printed;
        }
    }
    printed
}

/// The scenario, in the temporary home of `target`. Returns the report.
fn scenario(target: &Target<'_>) -> Vec<String> {
    let mut report = Vec::new();
    let folder = format!("/proton-drive-linux-tests/{}", folder_name());
    let local = target.home.join("ProtonDrive");
    std::fs::create_dir_all(local.join("docs")).unwrap();
    std::fs::write(local.join("a.txt"), b"a, version 1\n").unwrap();
    std::fs::write(local.join("docs/b.txt"), b"b, deleted elsewhere\n").unwrap();
    std::fs::write(local.join("docs/c.txt"), b"c, version 1\n").unwrap();

    succeed(target, &mut report, &["mkdir", &folder]);
    succeed(
        target,
        &mut report,
        &[
            "init",
            "--local",
            local.to_str().unwrap(),
            "--remote",
            &folder,
        ],
    );
    let first = succeed(target, &mut report, &["sync", "--once"]);
    for expected in [
        "Uploaded a.txt",
        "Created folder docs in Proton Drive",
        "Uploaded docs/b.txt",
        "Uploaded docs/c.txt",
        "Up to date",
    ] {
        assert!(first.contains(expected), "STOP (first sync): {first}");
    }
    let second = succeed(target, &mut report, &["sync", "--once"]);
    assert_eq!(second, "Up to date\n", "STOP (second sync)");

    std::fs::write(local.join("a.txt"), b"a, version 2, edited here\n").unwrap();
    let scratch = target.home.join("scratch.txt");
    std::fs::write(&scratch, b"c, version 2, edited elsewhere\n").unwrap();
    succeed(
        target,
        &mut report,
        &[
            "put",
            "--replace",
            scratch.to_str().unwrap(),
            &format!("{folder}/docs/c.txt"),
        ],
    );
    succeed(
        target,
        &mut report,
        &["rm", &format!("{folder}/docs/b.txt")],
    );
    let expected = [
        "Uploaded a new version of a.txt",
        "Downloaded a new version of docs/c.txt",
        "Moved to the trash: docs/b.txt (deleted in Proton Drive)",
        "Up to date",
    ];
    let third = sync_until(target, &mut report, &expected);
    for expected in expected {
        assert!(third.contains(expected), "STOP (third sync): {third}");
    }
    assert_eq!(
        std::fs::read(local.join("docs/c.txt")).unwrap(),
        b"c, version 2, edited elsewhere\n",
        "STOP (third sync): the downloaded version differs"
    );
    assert_eq!(
        std::fs::read(target.home.join("data/Trash/files/b.txt")).unwrap(),
        b"b, deleted elsewhere\n",
        "STOP (third sync): docs/b.txt is not in the temporary XDG trash"
    );

    std::fs::remove_file(local.join("a.txt")).unwrap();
    let fourth = succeed(target, &mut report, &["sync", "--once"]);
    assert!(
        fourth.contains("Moved to Proton Drive's trash: a.txt (deleted here)"),
        "STOP (fourth sync): {fourth}"
    );
    let listed = succeed(target, &mut report, &["ls", &format!("{folder}/docs")]);
    assert_eq!(listed, "c.txt\n", "STOP (ls)");

    succeed(target, &mut report, &["rm", &folder]);
    report
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn sync_once_on_the_real_account() {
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
    let started = Instant::now();
    for line in scenario(&target) {
        println!("{line}");
    }
    println!("total: {:.1} s", started.elapsed().as_secs_f64());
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
    succeed(
        &target,
        &mut Vec::new(),
        &["mkdir", "/proton-drive-linux-tests"],
    );
    let report = scenario(&target);
    println!("{}", report.join("\n"));
}
