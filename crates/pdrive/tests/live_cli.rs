//! Real-account test of the binary's transfer commands, inside the sandbox (ticket 009).
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis ». Run once per ticket, by hand, never at the same time as another real test:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive --test live_cli -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! `pdrive` itself, as Louis would type it, with the imported session (rewritten in place by the
//! binary when it refreshes): `mkdir /proton-drive-linux-tests/cli-<UTC time>`, `put` of a local
//! file of 5 MiB + 3 B, `get` and compare, `put` again without `--replace` (refused), `put
//! --replace` with other content, `get` and compare, `ls --long`, and `rm` of the folder (to the
//! trash). Only files this test uploaded are downloaded. The report gives exit codes, times and
//! rates; every output is checked to hold no token.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`) first.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Instant, SystemTime};

use fake_proton::{DriveBuilder, FakeProton, FakeUser};

const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// Where the binary talks to: the real API (no override), or the fake server.
struct Target<'a> {
    session: &'a Path,
    api_url: Option<String>,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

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

/// `cli-20261128T031500Z`, from this machine's clock (the binary does not tell the server's).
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
        "cli-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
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
        .env("PDRIVE_SESSION_FILE", target.session);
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
        "STOP (pdrive {}): exit {:?}: {}",
        args.first().unwrap_or(&""),
        output.status.code(),
        text(&output.stderr)
    );
    report.push(format!(
        "pdrive {}: exit 0 in {elapsed:.2} s",
        args.first().unwrap_or(&"")
    ));
    text(&output.stdout)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a rate for a report, a few significant digits"
)]
fn mib_per_second(bytes: usize, seconds: f64) -> f64 {
    bytes as f64 / 1_048_576.0 / seconds
}

/// Downloads `remote` into `local` with `pdrive get` and checks it is `expected`.
fn get_and_compare(
    target: &Target<'_>,
    report: &mut Vec<String>,
    remote: &str,
    local: &Path,
    expected: &[u8],
) {
    let started = Instant::now();
    succeed(target, report, &["get", remote, local.to_str().unwrap()]);
    let seconds = started.elapsed().as_secs_f64();
    let back = std::fs::read(local).unwrap();
    assert!(
        back == expected,
        "STOP (pdrive get): {} bytes read back, not the {} uploaded",
        back.len(),
        expected.len()
    );
    report.push(format!(
        "  identical, {} bytes, {:.2} MiB/s",
        back.len(),
        mib_per_second(back.len(), seconds)
    ));
}

/// The scenario; `work` is an empty local folder. Returns the report.
fn scenario(target: &Target<'_>, work: &Path) -> Vec<String> {
    let mut report = Vec::new();
    let folder = format!("/proton-drive-linux-tests/{}", folder_name());
    let local = work.join("pdrive-cli.bin");
    let local_text = local.to_str().unwrap();
    let remote = format!("{folder}/pdrive-cli.bin");

    let shown = succeed(target, &mut report, &["mkdir", &folder]);
    assert_eq!(shown, format!("Created folder {folder}\n"));

    let first = content(5 * 1_048_576 + 3, 900);
    std::fs::write(&local, &first).unwrap();
    let started = Instant::now();
    let shown = succeed(target, &mut report, &["put", local_text, &folder]);
    report.push(format!(
        "  {:.2} MiB/s",
        mib_per_second(first.len(), started.elapsed().as_secs_f64())
    ));
    assert!(
        shown.starts_with(&format!("Uploaded {local_text} to {remote} (")),
        "STOP (pdrive put): {shown}"
    );
    get_and_compare(
        target,
        &mut report,
        &remote,
        &work.join("back-1.bin"),
        &first,
    );

    let second = content(1_048_576 + 17, 901);
    std::fs::write(&local, &second).unwrap();
    let refused = pdrive(target, &["put", local_text, &folder]);
    assert_eq!(
        refused.status.code(),
        Some(1),
        "STOP (put over an existing file)"
    );
    assert!(
        text(&refused.stderr).contains("already exists (pass --replace"),
        "STOP (put over an existing file): {}",
        text(&refused.stderr)
    );
    report.push("pdrive put over the existing file: refused, exit 1".to_owned());

    let started = Instant::now();
    let shown = succeed(
        target,
        &mut report,
        &["put", "--replace", local_text, &remote],
    );
    report.push(format!(
        "  {:.2} MiB/s",
        mib_per_second(second.len(), started.elapsed().as_secs_f64())
    ));
    assert!(
        shown.starts_with(&format!("Uploaded {local_text} to {remote} (")),
        "STOP (pdrive put): {shown}"
    );
    get_and_compare(
        target,
        &mut report,
        &remote,
        &work.join("back-2.bin"),
        &second,
    );

    let listed = succeed(target, &mut report, &["ls", "--long", &folder]);
    // A header line, then the one file.
    assert_eq!(
        listed
            .lines()
            .filter(|line| line.contains("pdrive-cli.bin"))
            .count(),
        1,
        "STOP (pdrive ls): {listed}"
    );

    let shown = succeed(target, &mut report, &["rm", &folder]);
    assert_eq!(shown, format!("Moved to trash: {folder}\n"));
    report
}

fn rehearsal_fake() -> FakeProton {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    FakeProton::start(FakeUser {
        drive: Some(drive.build()),
        ..user
    })
    .unwrap()
}

fn rehearsal_session(fake: &FakeProton, directory: &Path) -> PathBuf {
    let tokens = fake.open_session();
    let path = directory.join("session.json");
    let document = serde_json::json!({
        "client_uid": tokens.uid,
        "client_access_token": tokens.access_token,
        "client_refresh_token": tokens.refresh_token,
        "client_salted_key_pass": KEY_PASSPHRASE_BASE64,
        "username": "alice",
    });
    std::fs::write(&path, document.to_string()).unwrap();
    path
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn the_binary_on_the_real_account() {
    let Some(session) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    let session = PathBuf::from(session);
    // The rehearsal first: if the scenario fails against the fake, no real request is sent.
    rehearsal_against_the_fake_server();

    let work = tempfile::tempdir().unwrap();
    let target = Target {
        session: &session,
        api_url: None,
    };
    for line in scenario(&target, work.path()) {
        println!("{line}");
    }
}

#[test]
fn rehearsal_against_the_fake_server() {
    let fake = rehearsal_fake();
    let directory = tempfile::tempdir().unwrap();
    let session = rehearsal_session(&fake, directory.path());
    let target = Target {
        session: &session,
        api_url: Some(fake.base_url().to_owned()),
    };
    succeed(
        &target,
        &mut Vec::new(),
        &["mkdir", "/proton-drive-linux-tests"],
    );
    let work = tempfile::tempdir().unwrap();
    let report = scenario(&target, work.path());
    println!("{}", report.join("\n"));
    // One file, two revisions, and the run's folder in the trash.
    let drive = fake.drive().unwrap();
    let files: Vec<_> = drive
        .links
        .iter()
        .filter_map(|link| link.file.as_ref())
        .collect();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].obsolete_revisions.len(), 1);
    assert_eq!(drive.links.iter().filter(|link| link.state == 2).count(), 1);
}
