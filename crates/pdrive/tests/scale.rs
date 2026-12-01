//! Large trees and large files (ticket 022): the real binary against the fake server, measured.
//! Slow, so ignored by the gate; run in release (the binary the user runs), a few minutes, and
//! the numbers recorded in the ticket:
//!
//! `cargo test --release -p pdrive --test scale -- --ignored --nocapture --test-threads=1`
//!
//! `PDRIVE_SCALE_TOP=<n>` changes the number of top folders of the tree (2 by default, 1 250
//! files each), to see how a phase grows with the tree. Louis asked for no scaling target
//! (01/12): the default stays small, and these runs never involve Proton.
//!
//! The peak memory of each run is the binary's own `VmHWM`, which `pdrive sync --once --stats`
//! prints last; the fake server runs in this process and does not count.

#![cfg(test)]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use fake_proton::{DriveBuilder, FakeDrive, FakeProton, FakeUser, IssuedTokens, RecordedRequest};
use pdrive::local::scan::{HashPolicy, scan};
use pdrive::state::{SharedIds, StateDb, remote_observation};
use pdrive_engine::{ConflictLabel, ConflictTime, Exclusions, reconcile};

/// Counts the heap of this process, for the breakdown of a run's structures.
#[global_allocator]
static HEAP: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc;

/// Locks the fake account's user key.
const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// The synced folder, inside the test folder (the sandbox of an imported session).
const REMOTE: &str = "/proton-drive-linux-tests/sync";

const SUBFOLDERS: usize = 49;
const FILES_PER_FOLDER: usize = 25;

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What a run of `pdrive sync --once --stats` cost.
struct Measured {
    elapsed: Duration,
    /// CPU time of this process meanwhile: the fake server's, the test only waits.
    fake_cpu: Duration,
    /// The binary's `VmHWM`.
    peak_mib: f64,
    /// Requests the fake received during the run, by method and path.
    requests: Vec<RecordedRequest>,
    stats: String,
}

impl Measured {
    fn count(&self, matches: impl Fn(&RecordedRequest) -> bool) -> usize {
        self.requests
            .iter()
            .filter(|request| matches(request))
            .count()
    }

    fn show(&self, phase: &str) {
        eprintln!(
            "{phase}: {:.1} s ({:.1} s in the fake), peak {:.1} MiB, {} requests ({} listings of \
             children)\n    {}",
            self.elapsed.as_secs_f64(),
            self.fake_cpu.as_secs_f64(),
            self.peak_mib,
            self.requests.len(),
            self.count(|request| listed_folder(request).is_some()),
            self.stats
        );
    }

    /// Listings of a folder of the synced tree (the synced folder or below): resolving the
    /// synced folder's path lists its ancestors at every run, whatever the size of the tree.
    fn tree_listings(&self, fake: &FakeProton, synced: &str) -> usize {
        let drive = fake.drive().unwrap();
        let parents: HashMap<&str, Option<&str>> = drive
            .links
            .iter()
            .map(|link| (link.link_id.as_str(), link.parent_link_id.as_deref()))
            .collect();
        self.requests
            .iter()
            .filter_map(listed_folder)
            .filter(|folder| {
                std::iter::successors(Some(*folder), |link| parents.get(link).copied().flatten())
                    .any(|link| link == synced)
            })
            .count()
    }
}

/// User and system time of this process, all threads (`/proc/self/stat`, in ticks of 1/100 s,
/// Linux's `USER_HZ`).
fn own_cpu() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    // The command name, in parentheses, may hold spaces: the fields count from after it.
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    Duration::from_millis(ticks * 10)
}

/// The folder a `…/folders/{link}/children` request lists.
fn listed_folder(request: &RecordedRequest) -> Option<&str> {
    let path = request.path.split('?').next()?;
    let segments: Vec<&str> = path.split('/').collect();
    match segments.as_slice() {
        [.., "folders", link, "children"] => Some(link),
        _ => None,
    }
}

/// One device: its home, its session on the fake, its synced folder at `local`.
struct Device {
    home: tempfile::TempDir,
    session: PathBuf,
    tokens: IssuedTokens,
    base_url: String,
}

impl Device {
    /// A device whose files live under `parent` (the repository's target folder for the large
    /// files: `/tmp` is in memory on Louis's machine).
    fn new(fake: &FakeProton, parent: &Path) -> Self {
        let tokens = fake.open_session();
        let home = tempfile::tempdir_in(parent).unwrap();
        let session = home.path().join("session.json");
        std::fs::write(
            &session,
            format!(
                r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{KEY_PASSPHRASE_BASE64}","username":"alice"}}"#,
                tokens.uid, tokens.access_token, tokens.refresh_token
            ),
        )
        .unwrap();
        Self {
            home,
            session,
            tokens,
            base_url: fake.base_url().to_owned(),
        }
    }

    fn local(&self) -> PathBuf {
        self.home.path().join("ProtonDrive")
    }

    fn run(&self, args: &[&OsStr]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("PDRIVE_SESSION_FILE", &self.session)
            .env("PDRIVE_API_URL", &self.base_url)
            .output()
            .unwrap();
        let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
        for secret in [
            &self.tokens.uid,
            &self.tokens.access_token,
            &self.tokens.refresh_token,
        ] {
            assert!(!shown.contains(secret.as_str()));
        }
        output
    }

    /// `pdrive sync --once` in this process, which must end up to date: the peak of the heap
    /// it grew (the fake, idle but for answering, allocates little meanwhile), and its duration.
    fn sync_in_process(&self) -> (usize, Duration) {
        let environment = pdrive::Environment {
            session_file: Some(self.session.clone().into_os_string()),
            api_url: Some(self.base_url.clone().into()),
            state_home: Some(self.home.path().join("state").into_os_string()),
            data_home: Some(self.home.path().join("data").into_os_string()),
            home: Some(self.home.path().as_os_str().to_owned()),
            ..pdrive::Environment::default()
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let before = HEAP.current_usage();
        HEAP.reset_peak_usage();
        let started = Instant::now();
        let exit = pdrive::run(
            &["sync".into(), "--once".into()],
            &environment,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();
        let elapsed = started.elapsed();
        let peak = HEAP.peak_usage().saturating_sub(before);
        assert!(
            exit == pdrive::Exit::Success && text(&stdout).ends_with("Up to date\n"),
            "{}",
            text(&stderr)
        );
        (peak, elapsed)
    }

    fn init(&self) {
        let local = self.local();
        std::fs::create_dir_all(&local).unwrap();
        let output = self.run(&[
            OsStr::new("init"),
            OsStr::new("--local"),
            local.as_os_str(),
            OsStr::new("--remote"),
            OsStr::new(REMOTE),
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    /// A sync that must end up to date, measured.
    fn sync(&self, fake: &FakeProton) -> Measured {
        let before = fake.requests().len();
        let cpu = own_cpu();
        let started = Instant::now();
        let output = self.run(&[
            OsStr::new("sync"),
            OsStr::new("--once"),
            OsStr::new("--stats"),
        ]);
        let elapsed = started.elapsed();
        let fake_cpu = own_cpu().saturating_sub(cpu);
        let stdout = text(&output.stdout);
        let stderr = text(&output.stderr);
        assert!(
            output.status.success() && stdout.ends_with("Up to date\n"),
            "{}\n{stderr}",
            stdout.lines().rev().take(20).collect::<Vec<_>>().join("\n")
        );
        let stats = stderr
            .lines()
            .find(|line| line.starts_with("Stats: "))
            .unwrap()
            .to_owned();
        let peak_mib = stats
            .rsplit_once("peak memory ")
            .and_then(|(_, peak)| peak.strip_suffix(" MiB"))
            .unwrap()
            .parse()
            .unwrap();
        Measured {
            elapsed,
            fake_cpu,
            peak_mib,
            requests: fake.requests().split_off(before),
            stats,
        }
    }
}

/// An account whose Drive has the test folder and the synced folder in it; `fill` adds to the
/// synced folder (given its ID). The fake, and the synced folder's ID.
fn start(fill: impl FnOnce(&mut DriveBuilder, &str)) -> (FakeProton, String) {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let mut drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    let root = drive.root();
    let tests = drive.folder(&root, "proton-drive-linux-tests").unwrap();
    let synced = drive.folder(&tests, "sync").unwrap();
    fill(&mut drive, &synced);
    let fake = FakeProton::start(FakeUser {
        drive: Some(drive.build()),
        ..user
    })
    .unwrap();
    fake.log_paths_only();
    (fake, synced)
}

/// Active files with a committed revision in the Drive.
fn committed_files(drive: &FakeDrive) -> usize {
    drive
        .links
        .iter()
        .filter(|link| {
            link.state == 1
                && link
                    .file
                    .as_ref()
                    .is_some_and(|file| file.active_revision.is_some())
        })
        .count()
}

fn top_folders() -> usize {
    std::env::var("PDRIVE_SCALE_TOP")
        .ok()
        .and_then(|top| top.parse().ok())
        .unwrap_or(2)
}

/// `top` folders of 49 subfolders, 25 small files in each of them: 100 folders and 2 500 files
/// with the default 2 (40 would give the 50 000 files in 2 000 folders of the ticket).
fn write_tree(local: &Path, top: usize) -> usize {
    let mut files = 0;
    for top in 0..top {
        let top_folder = local.join(format!("folder {top:03}"));
        let folders = std::iter::once(top_folder.clone())
            .chain((0..SUBFOLDERS).map(|sub| top_folder.join(format!("subfolder {sub:02}"))));
        for folder in folders {
            std::fs::create_dir_all(&folder).unwrap();
            for file in 0..FILES_PER_FOLDER {
                std::fs::write(
                    folder.join(format!("document {file:02}.txt")),
                    format!("{} {file}\n", folder.display()),
                )
                .unwrap();
                files += 1;
            }
        }
    }
    files
}

#[test]
#[ignore = "slow: thousands of files through the binary and the fake server, measured"]
fn thousands_of_files_sync_in_bounded_memory_and_without_relisting() {
    let (fake, synced) = start(|_, _| {});
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let device = Device::new(&fake, scratch);
    device.init();
    let top = top_folders();
    let written = Instant::now();
    let files = write_tree(&device.local(), top);
    let folders = top * (SUBFOLDERS + 1);
    eprintln!(
        "{files} files in {folders} folders written in {:.1} s",
        written.elapsed().as_secs_f64()
    );

    let first = device.sync(&fake);
    first.show("first upload");
    assert_eq!(committed_files(&fake.drive().unwrap()), files);

    let unchanged = device.sync(&fake);
    unchanged.show("sync without change");
    heap_breakdown(&device, files + folders);
    // The remote side comes from the events since the last run, never from a new listing.
    assert_eq!(unchanged.tree_listings(&fake, &synced), 0);
    assert!(unchanged.requests.len() < 20, "{}", unchanged.stats);

    let edited: Vec<PathBuf> = (0..100)
        .map(|n| {
            device
                .local()
                .join(format!("folder {:03}", n % top))
                .join(format!("subfolder {:02}", n % SUBFOLDERS))
                .join(format!("document {:02}.txt", n % FILES_PER_FOLDER))
        })
        .collect();
    for path in &edited {
        std::fs::write(path, format!("edited {}\n", path.display())).unwrap();
    }
    let edits = device.sync(&fake);
    edits.show("100 edits");
    assert_eq!(edits.tree_listings(&fake, &synced), 0);
    // A handful of requests per new revision, nothing per file left alone.
    assert!(edits.requests.len() < 100 * 20, "{}", edits.stats);

    let other = Device::new(&fake, scratch);
    other.init();
    let downloaded = other.sync(&fake);
    downloaded.show("first download on another device");
    let local_files = walk_files(&other.local());
    assert_eq!(local_files, files);

    let third = Device::new(&fake, scratch);
    third.init();
    let (heap, elapsed) = third.sync_in_process();
    eprintln!(
        "first download in this process: {:.1} s, heap peak {:.1} MiB ({} bytes per entry)",
        elapsed.as_secs_f64(),
        mib(heap),
        heap / (files + folders)
    );
    let (heap, _) = third.sync_in_process();
    eprintln!(
        "sync without change in this process: heap peak {:.1} MiB ({} bytes per entry)",
        mib(heap),
        heap / (files + folders)
    );

    let again = other.sync(&fake);
    again.show("sync without change on the other device");
    assert_eq!(again.tree_listings(&fake, &synced), 0);
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a byte count shown in MiB with one decimal"
)]
fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// What each structure of a run without change holds, in this process: the state the binary
/// left, loaded and reconciled as `sync_once` does.
fn heap_breakdown(device: &Device, entries: usize) {
    let db = StateDb::open(&device.home.path().join("state").join("pdrive")).unwrap();
    let settings = db.load_settings().unwrap().unwrap();
    let mut held = Vec::new();
    let mut measure = |what: &str, before: usize| {
        let after = HEAP.current_usage();
        let peak = HEAP.peak_usage();
        held.push(format!(
            "{what}: {:.1} MiB held ({} bytes per entry), {:.1} MiB at the peak",
            mib(after.saturating_sub(before)),
            after.saturating_sub(before) / entries.max(1),
            mib(peak.saturating_sub(before))
        ));
        HEAP.reset_peak_usage();
        HEAP.current_usage()
    };
    HEAP.reset_peak_usage();
    let start = HEAP.current_usage();
    let mut shared = SharedIds::default();
    let synced = db.load_synced_sharing(&mut shared).unwrap();
    let next = measure("synced tree", start);
    let mirror = db.load_mirror_sharing(&mut shared).unwrap();
    drop(shared);
    let next = measure("mirror", next);
    let remote = remote_observation(settings.remote_root.link.clone(), &mirror).unwrap();
    let next = measure("remote observation", next);
    let scanned = scan(&settings.local_root, &HashPolicy::new(&synced, &[])).unwrap();
    let next = measure("local scan", next);
    let label = ConflictLabel {
        device: settings.device.clone(),
        time: ConflictTime::new(2026, 12, 1, 0, 0, 0).unwrap(),
    };
    let plan = reconcile(
        &synced,
        &scanned.observation,
        &remote,
        &Exclusions::new([]),
        &label,
    );
    measure("reconcile", next);
    assert!(plan.actions.is_empty(), "{:?}", plan.actions.first());
    eprintln!("    heap of a run without change, {entries} entries:");
    for line in held {
        eprintln!("      {line}");
    }
}

/// Regular files below `folder`, `.pdrive` left out.
fn walk_files(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != ".pdrive")
        .map(|entry| {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk_files(&entry.path())
            } else {
                usize::from(kind.is_file())
            }
        })
        .sum()
}

const FIVE_GIB: u64 = 5 * 1024 * 1024 * 1024;
const SIXTY_FOUR_MIB: u64 = 64 * 1024 * 1024;

/// A file of `size` zero bytes downloaded by a new device, then a sparse file of `size` bytes
/// uploaded by it: what each run cost.
fn both_ways(size: u64) -> (Measured, Measured) {
    let (fake, _) = start(|drive, synced| {
        drive.file_of_zeros(synced, "zeros.bin", size).unwrap();
    });
    // The fake keeps the hashes of what is uploaded, not gigabytes of it.
    fake.discard_uploaded_content();
    let device = Device::new(&fake, Path::new(env!("CARGO_TARGET_TMPDIR")));
    device.init();

    let download = device.sync(&fake);
    let downloaded = device.local().join("zeros.bin");
    assert_eq!(std::fs::metadata(&downloaded).unwrap().len(), size);
    // Every byte was checked against the signed manifest and the declared SHA-1 before the
    // file was published; its space is given back as the sparse file comes (an emptied folder
    // would stop the sync, rightly).
    let sparse = device.local().join("sparse.bin");
    std::fs::File::create(&sparse)
        .unwrap()
        .set_len(size)
        .unwrap();
    std::fs::remove_file(&downloaded).unwrap();
    let upload = device.sync(&fake);
    let drive = fake.drive().unwrap();
    let blocks = drive
        .links
        .iter()
        .filter(|link| link.state == 1)
        .filter_map(|link| link.file.as_ref())
        .filter_map(|file| file.active_revision.as_ref())
        .map(|revision| revision.blocks.len())
        .collect::<Vec<_>>();
    // The sparse file alone (the downloaded one went to Proton's trash), in blocks of 4 MiB.
    assert_eq!(
        blocks,
        [usize::try_from(size.div_ceil(4 * 1024 * 1024)).unwrap()]
    );
    (download, upload)
}

#[test]
#[ignore = "slow: 5 GiB each way through the binary and the fake server, run once and measured"]
fn a_sparse_file_of_5_gib_downloads_and_uploads_in_bounded_memory() {
    let (small_download, small_upload) = both_ways(SIXTY_FOUR_MIB);
    small_download.show("download of 64 MiB");
    small_upload.show("upload of 64 MiB");
    let (download, upload) = both_ways(FIVE_GIB);
    download.show("download of 5 GiB");
    upload.show("upload of 5 GiB");
    // Eighty times the size, the same memory: the transfers stream, a few blocks at a time.
    // The margin covers the block listing (about 1 KiB per block) and the allocator.
    for (large, small) in [(&download, &small_download), (&upload, &small_upload)] {
        assert!(
            large.peak_mib < small.peak_mib + 8.0,
            "{:.1} MiB for 5 GiB, {:.1} MiB for 64 MiB",
            large.peak_mib,
            small.peak_mib
        );
    }
}
