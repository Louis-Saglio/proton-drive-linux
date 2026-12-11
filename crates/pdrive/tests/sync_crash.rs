//! The orchestrator interrupted at every boundary of every action (`DEVELOPER_GUIDE` § Crash
//! recovery, § Building and testing): before the intent, before the effect, after the effect,
//! after the transaction. The ports are in memory (`MemoryFs`, `MemoryDrive`: they are "the
//! world" and survive the crash), the state database is the real one, in a temporary folder,
//! closed at the crash and opened again — then the startup recovery and a normal run. After it,
//! the engine's invariants: both sides equal, nothing lost (every version the "user" wrote is
//! somewhere: in a tree, a trash, a revision history), no duplicate (no content twice in the
//! tree), and one more run does nothing.
//!
//! Scenarios: the engine's interruption scenarios (`crates/engine/tests/interruptions.rs`),
//! then seeded random perturbations of both sides. Writes that fail or lose their answer are
//! injected too.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use pdrive::local::memory::{MemoryFs, MemoryNode};
use pdrive::remote::memory::{MEMORY_VOLUME, MemoryDrive, RemoteContent};
use pdrive::state::{Settings, StateDb, UnixSeconds};
use pdrive::sync::{
    Boundary, Clock, Interrupt, Now, Outcome, Problem, Proceed, Report, SyncError, SyncOptions,
    Uninterrupted, recover, sync_once,
};
use pdrive_engine::guards::{DeletionAllowance, LocalRootRecord, RemoteRootRecord, RootMarker};
use pdrive_engine::{ConflictTime, DeviceName, LinkId, LocalPath, NodeName, VolumeId};
use pdrive_proton::drive::DisplayPath;
use pdrive_proton::ids::ShareId;

struct FixedClock;

impl Clock for FixedClock {
    fn now(&mut self) -> Now {
        Now {
            unix: UnixSeconds(1_800_000_000),
            local: ConflictTime::new(2027, 1, 15, 8, 0, 0).unwrap(),
        }
    }

    // The memory drive has no read delay: nothing is ever waited for.
    fn wait_until(&mut self, _at: UnixSeconds) {}
}

/// Crashes at the `at`-th boundary (counting from 1).
struct CrashAt {
    at: usize,
    seen: usize,
}

impl Interrupt for CrashAt {
    fn at(&mut self, _boundary: Boundary) -> Proceed {
        self.seen += 1;
        if self.seen == self.at {
            Proceed::Crash
        } else {
            Proceed::Continue
        }
    }
}

fn path(text: &str) -> LocalPath {
    LocalPath::new(
        text.split('/')
            .map(|name| NodeName::new(name.to_owned()).unwrap())
            .collect(),
    )
    .unwrap()
}

fn segments(text: &str) -> Vec<&str> {
    text.split('/').collect()
}

/// Both sides, and the database's folder.
struct World {
    local: MemoryFs,
    remote: MemoryDrive,
    state: tempfile::TempDir,
    settings: Settings,
}

/// What a tree holds by path: `None` for a folder.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

impl World {
    fn new() -> Self {
        let local = MemoryFs::new();
        let remote = MemoryDrive::new();
        let settings = Settings {
            local_root: PathBuf::from("/memory"),
            local_root_record: LocalRootRecord {
                identity: local.root_identity(),
                marker: RootMarker("memory".to_owned()),
            },
            remote_root: RemoteRootRecord {
                volume: VolumeId(MEMORY_VOLUME.to_owned()),
                link: remote.root().clone(),
            },
            share: ShareId::new("memory-share".to_owned()).unwrap(),
            remote_display_path: DisplayPath::parse("/memory").unwrap(),
            device: DeviceName::new("test-host".to_owned()).unwrap(),
        };
        let state = tempfile::tempdir().unwrap();
        let mut db = StateDb::open(state.path()).unwrap();
        let transaction = db.begin().unwrap();
        transaction.save_settings(&settings).unwrap();
        transaction.commit().unwrap();
        Self {
            local,
            remote,
            state,
            settings,
        }
    }

    /// One process: open the database, recover, sync. The database is closed at the end, as
    /// at a crash.
    fn run(
        &mut self,
        interrupt: &mut dyn Interrupt,
        deletions: DeletionAllowance,
    ) -> (Result<Outcome, SyncError>, Vec<Report>) {
        let mut db = StateDb::open(self.state.path()).unwrap();
        let mut reports = Vec::new();
        let mut sink = |report: Report| reports.push(report);
        let recovery = recover(&mut db, &mut self.local, FixedClock.now(), &mut sink).unwrap();
        let outcome = sync_once(
            &mut db,
            &self.settings,
            &mut self.local,
            &mut self.remote,
            SyncOptions::once(deletions),
            &recovery,
            &mut FixedClock,
            interrupt,
            &mut sink,
        );
        (outcome, reports)
    }

    /// Runs until up to date (a few runs at most: a failure is not retried in the same run).
    fn settle(&mut self, context: &str) {
        for _ in 0..4 {
            let (outcome, _) = self.run(&mut Uninterrupted, DeletionAllowance::Confirmed);
            match outcome.unwrap_or_else(|error| panic!("{context}: {error}")) {
                Outcome::UpToDate => return,
                Outcome::Incomplete => {}
                other @ (Outcome::WaitingForConfirmation(_) | Outcome::Stopped(_)) => {
                    panic!("{context}: {other:?}")
                }
            }
        }
        panic!(
            "{context}: not up to date after 4 runs\nlocal: {:?}\nremote: {:?}",
            self.local_tree().keys().collect::<Vec<_>>(),
            self.remote_tree().keys().collect::<Vec<_>>()
        );
    }

    fn local_tree(&self) -> Tree {
        self.local
            .tree()
            .iter()
            .map(|(key, node)| {
                let path = key
                    .iter()
                    .map(NodeName::as_str)
                    .collect::<Vec<_>>()
                    .join("/");
                let content = match node {
                    MemoryNode::File { content, .. } => Some(content.clone()),
                    MemoryNode::Folder { .. } | MemoryNode::Symlink { .. } => None,
                };
                (path, content)
            })
            .collect()
    }

    fn remote_tree(&self) -> Tree {
        self.remote
            .tree()
            .into_iter()
            .map(|(key, content)| {
                let content = match content {
                    RemoteContent::File(content) => Some(content),
                    RemoteContent::Folder => None,
                };
                (key.join("/"), content)
            })
            .collect()
    }

    /// Every content the user may look for: in either tree, in the XDG trash, in Proton (any
    /// revision, trashed or not).
    fn everything_kept(&self) -> BTreeSet<Vec<u8>> {
        let mut kept: BTreeSet<Vec<u8>> = self
            .local_tree()
            .into_values()
            .flatten()
            .chain(self.remote.every_content())
            .collect();
        for trashed in self.local.trashed() {
            for node in trashed.nodes.values() {
                if let MemoryNode::File { content, .. } = node {
                    kept.insert(content.clone());
                }
            }
        }
        kept
    }

    /// The contents the user wrote: what both sides hold now.
    fn written(&self) -> BTreeSet<Vec<u8>> {
        self.local_tree()
            .into_values()
            .chain(self.remote_tree().into_values())
            .flatten()
            .collect()
    }

    fn local_write(&mut self, at: &str, content: &str) {
        let at = path(at);
        for depth in 1..at.components().len() {
            let parent = LocalPath::new(at.components()[..depth].to_vec()).unwrap();
            if self.local.identity(&parent).is_none() {
                self.local.create_folder(&parent).unwrap();
            }
        }
        self.local.write_file(&at, content.as_bytes()).unwrap();
    }

    fn remote_write(&mut self, at: &str, content: &str) {
        let parts = segments(at);
        for depth in 1..parts.len() {
            if self.remote.link_at(&parts[..depth]).is_none() {
                self.remote.create_folder_at(&parts[..depth]).unwrap();
            }
        }
        self.remote
            .write_file_at(&parts, content.as_bytes())
            .unwrap();
    }
}

/// The synced base of every scenario.
fn base() -> World {
    let mut world = World::new();
    world.local_write("docs/a.txt", "a1");
    world.local_write("docs/sub/c.txt", "c1");
    world.local_write("b.txt", "b1");
    world.local.create_folder(&path("x")).unwrap();
    world.settle("base");
    assert_eq!(world.local_tree(), world.remote_tree());
    world
}

type Perturbation = fn(&mut World);

fn scenarios() -> Vec<(&'static str, Perturbation)> {
    vec![
        ("edit conflict", |world| {
            world.local_write("b.txt", "mine");
            world.remote_write("b.txt", "theirs");
        }),
        ("creation conflict", |world| {
            world.local_write("n.txt", "mine n");
            world.remote_write("n.txt", "theirs n");
        }),
        ("B214: deleted here, added below there", |world| {
            world.local.remove(&path("docs"));
            world.remote_write("docs/sub/new.txt", "added");
        }),
        ("B211: edited here, trashed there", |world| {
            world.local_write("docs/sub/c.txt", "edited c");
            world.remote.trash_at(&["docs"]);
        }),
        ("swap of two names there", |world| {
            assert!(world.remote.move_at(&["b.txt"], &["tmp"]));
            assert!(world.remote.move_at(&["docs", "a.txt"], &["b.txt"]));
            assert!(world.remote.move_at(&["tmp"], &["docs", "a.txt"]));
        }),
        ("cycle of moves", |world| {
            assert!(world.local.rename(&path("docs"), &path("x/docs")));
            assert!(world.remote.move_at(&["x"], &["docs", "x"]));
        }),
        ("new trees on both sides", |world| {
            world.local_write("l/m/f", "lf");
            world.remote_write("r/s/g", "rg");
            world.local_write("both/x", "same");
            world.remote_write("both/x", "same");
        }),
        ("moved out, then deleted", |world| {
            assert!(world.local.rename(&path("docs/sub/c.txt"), &path("c.txt")));
            world.local.remove(&path("docs"));
        }),
        ("renamed onto a remote creation", |world| {
            assert!(world.local.rename(&path("b.txt"), &path("z.txt")));
            world.remote_write("z.txt", "remote z");
        }),
        ("folder against file", |world| {
            world.local_write("thing/inside", "inside");
            world.remote_write("thing", "file thing");
        }),
        ("edits, moves and deletions on both sides", |world| {
            world.local_write("docs/a.txt", "a2 here");
            assert!(world.remote.move_at(&["docs", "sub"], &["sub2"]));
            world.remote.trash_at(&["b.txt"]);
            world.local_write("x/new.txt", "new here");
            world.remote_write("x/other.txt", "new there");
        }),
        ("edited there, deleted here", |world| {
            world.remote_write("b.txt", "b2 there");
            world.local.remove(&path("b.txt"));
            world.local.remove(&path("x"));
        }),
    ]
}

/// The invariants of a settled world, given what the user had written.
fn check(world: &mut World, written: &BTreeSet<Vec<u8>>, context: &str) {
    let local = world.local_tree();
    assert_eq!(local, world.remote_tree(), "{context}: the sides differ");
    let kept = world.everything_kept();
    for content in written {
        assert!(
            kept.contains(content),
            "{context}: {:?} was lost",
            String::from_utf8_lossy(content)
        );
    }
    let mut seen = BTreeSet::new();
    for (path, content) in &local {
        if let Some(content) = content {
            assert!(
                seen.insert(content.clone()),
                "{context}: {:?} is in the tree twice (again at {path})\n{local:?}",
                String::from_utf8_lossy(content)
            );
        }
    }
    let (outcome, reports) = world.run(&mut Uninterrupted, DeletionAllowance::AskFirst);
    assert_eq!(outcome.unwrap(), Outcome::UpToDate, "{context}");
    // Nothing done, nothing reported, nothing even planned.
    assert!(
        reports
            .iter()
            .all(|report| *report == Report::Pending(Vec::new())),
        "{context}: one more run did {reports:?}"
    );
    let db = StateDb::open(world.state.path()).unwrap();
    assert!(db.load_intents().unwrap().is_empty(), "{context}");
}

/// How the first run after the perturbation goes wrong.
#[derive(Debug, Clone, Copy)]
enum Mishap {
    Crash(usize),
    FailingWrite,
    LostAnswer,
}

/// Runs `perturb` on a fresh base, then the first run with `mishap`, then settles and checks.
/// Returns whether the mishap happened (beyond the last boundary of the run, it does not).
fn trial(name: &str, perturb: Perturbation, mishap: Mishap) -> bool {
    trial_world(name, perturb, mishap).0
}

/// [`trial`], with the settled world.
fn trial_world(name: &str, perturb: Perturbation, mishap: Mishap) -> (bool, World) {
    let mut world = base();
    perturb(&mut world);
    let written = world.written();
    let context = format!("{name}, {mishap:?}");
    let happened = match mishap {
        Mishap::Crash(at) => {
            let mut crash = CrashAt { at, seen: 0 };
            let (outcome, _) = world.run(&mut crash, DeletionAllowance::Confirmed);
            match outcome {
                Err(SyncError::Interrupted) => true,
                Ok(_) => false,
                Err(error) => panic!("{context}: {error}"),
            }
        }
        Mishap::FailingWrite | Mishap::LostAnswer => {
            // The first remote write of the run goes wrong.
            if matches!(mishap, Mishap::LostAnswer) {
                world.remote.lose_next_answer();
            } else {
                world.remote.fail_next_write();
            }
            let (outcome, _) = world.run(&mut Uninterrupted, DeletionAllowance::Confirmed);
            outcome.unwrap_or_else(|error| panic!("{context}: {error}"));
            true
        }
    };
    world.settle(&context);
    check(&mut world, &written, &context);
    (happened, world)
}

/// A folder moved on one side and deleted on the other comes back with everything it
/// held, whatever stops the run that puts it back (a crash at any boundary, a write refused or
/// whose answer is lost): nothing it held passes through either trash.
#[test]
fn a_folder_put_back_never_sends_what_it_held_to_a_trash() {
    let scenarios: [(&str, Perturbation); 2] = [
        ("moved here, trashed there", |world| {
            assert!(world.local.rename(&path("docs"), &path("archive")));
            assert!(world.remote.trash_at(&["docs"]));
        }),
        ("deleted here, moved there", |world| {
            world.local.remove(&path("docs"));
            assert!(world.remote.move_at(&["docs"], &["docs2"]));
        }),
    ];
    for (name, perturb) in scenarios {
        let trashed_by_the_user: BTreeSet<LinkId> = {
            let mut world = base();
            perturb(&mut world);
            trashed_links(&world)
        };
        let mut mishaps = vec![Mishap::FailingWrite, Mishap::LostAnswer];
        mishaps.extend((1..200).map(Mishap::Crash));
        for mishap in mishaps {
            let (happened, world) = trial_world(name, perturb, mishap);
            let context = format!("{name}, {mishap:?}");
            assert!(world.local.trashed().is_empty(), "{context}: XDG trash");
            assert_eq!(
                trashed_links(&world),
                trashed_by_the_user,
                "{context}: Proton's trash"
            );
            if !happened {
                break;
            }
        }
    }
}

/// The remote nodes put in the trash themselves (not those under a trashed folder).
fn trashed_links(world: &World) -> BTreeSet<LinkId> {
    world
        .remote
        .nodes()
        .iter()
        .filter(|(_, node)| node.trashed)
        .map(|(link, _)| link.clone())
        .collect()
}

#[test]
fn each_scenario_converges_from_a_crash_at_every_boundary() {
    for (name, perturb) in scenarios() {
        // Uninterrupted first: the reference.
        assert!(!trial(name, perturb, Mishap::Crash(usize::MAX)));
        let mut at = 1;
        while trial(name, perturb, Mishap::Crash(at)) {
            at += 1;
        }
        assert!(at > 1, "{name}: the first run had no boundary at all");
    }
}

#[test]
fn each_scenario_converges_when_a_remote_write_fails_or_loses_its_answer() {
    for (name, perturb) in scenarios() {
        trial(name, perturb, Mishap::FailingWrite);
        trial(name, perturb, Mishap::LostAnswer);
    }
}

#[test]
fn a_crash_between_a_conflict_copy_and_its_record_does_not_copy_the_copy() {
    // The rename to a conflict copy done, its set-aside row not recorded: the startup records
    // it from the intent (`DEVELOPER_GUIDE` § Crash recovery), or the engine would take the copy
    // for the synced file moved and edited, and copy it again.
    for at in 1..200 {
        let mut world = base();
        world.local_write("b.txt", "mine");
        world.remote_write("b.txt", "theirs");
        let mut crash = CrashAt { at, seen: 0 };
        let (outcome, reports) = world.run(&mut crash, DeletionAllowance::Confirmed);
        let renamed = reports.iter().any(|report| {
            matches!(
                report,
                Report::Done(pdrive::sync::Effect::ConflictCopy { .. })
            )
        });
        match outcome {
            Err(SyncError::Interrupted) => {}
            Ok(_) => break,
            Err(error) => panic!("{error}"),
        }
        world.settle("conflict copy");
        let copies: Vec<String> = world
            .local_tree()
            .into_keys()
            .filter(|path| path.contains("conflicted copy"))
            .collect();
        assert_eq!(
            copies.len(),
            1,
            "crash at {at} (renamed: {renamed}): {copies:?}"
        );
        assert!(
            !copies[0].contains("conflicted copy test-host 2027-01-15 080000) (conflicted"),
            "{copies:?}"
        );
    }
}

// =============================================================================================
// Seeded random perturbations
// =============================================================================================

/// `SplitMix64`: a deterministic stream from a seed, without a dependency.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).unwrap()).unwrap()
    }

    fn pick<'a>(&mut self, items: &'a [String]) -> Option<&'a String> {
        if items.is_empty() {
            None
        } else {
            items.get(self.below(items.len()))
        }
    }
}

const NAMES: [&str; 6] = ["a", "b.txt", "c", "docs", "d.txt", "e"];

/// One to four changes on each side, drawn from `random`; contents unique per change.
fn perturb_randomly(world: &mut World, random: &mut Random, seed: u64) {
    for change in 0..=random.below(4) {
        let local_paths: Vec<String> = world.local_tree().into_keys().collect();
        let local_folders: Vec<String> = world
            .local_tree()
            .into_iter()
            .filter(|(_, content)| content.is_none())
            .map(|(path, _)| path)
            .collect();
        let name = NAMES[random.below(NAMES.len())];
        let content = format!("local {seed} {change}");
        match random.below(5) {
            0 | 1 => {
                // A new file or an edit, at the root or in a folder.
                let at = match random.pick(&local_folders) {
                    Some(folder) if random.below(2) == 0 => format!("{folder}/{name}"),
                    _ => name.to_owned(),
                };
                if world.local.identity(&path(&at)).is_none()
                    || world.local.read(&path(&at)).is_some()
                {
                    world.local_write(&at, &content);
                }
            }
            2 => {
                if let Some(from) = random.pick(&local_paths) {
                    world.local.remove(&path(from));
                }
            }
            3 => {
                if let Some(from) = random.pick(&local_paths).cloned() {
                    let to = match random.pick(&local_folders) {
                        Some(folder) if random.below(2) == 0 => format!("{folder}/{name}"),
                        _ => name.to_owned(),
                    };
                    world.local.rename(&path(&from), &path(&to));
                }
            }
            _ => {
                if world.local.identity(&path(name)).is_none() {
                    world.local.create_folder(&path(name));
                }
            }
        }
    }
    for change in 0..=random.below(4) {
        let remote_paths: Vec<String> = world.remote_tree().into_keys().collect();
        let remote_folders: Vec<String> = world
            .remote_tree()
            .into_iter()
            .filter(|(_, content)| content.is_none())
            .map(|(path, _)| path)
            .collect();
        let name = NAMES[random.below(NAMES.len())];
        let content = format!("remote {seed} {change}");
        match random.below(5) {
            0 | 1 => {
                let at = match random.pick(&remote_folders) {
                    Some(folder) if random.below(2) == 0 => format!("{folder}/{name}"),
                    _ => name.to_owned(),
                };
                let parts = segments(&at);
                let is_folder = remote_folders.contains(&at);
                if !is_folder {
                    world.remote.write_file_at(&parts, content.as_bytes());
                }
            }
            2 => {
                if let Some(from) = random.pick(&remote_paths) {
                    world.remote.trash_at(&segments(from));
                }
            }
            3 => {
                if let Some(from) = random.pick(&remote_paths).cloned() {
                    let to = match random.pick(&remote_folders) {
                        Some(folder) if random.below(2) == 0 => format!("{folder}/{name}"),
                        _ => name.to_owned(),
                    };
                    world.remote.move_at(&segments(&from), &segments(&to));
                }
            }
            _ => {
                world.remote.create_folder_at(&[name]);
            }
        }
    }
}

#[test]
fn random_perturbations_converge_from_a_crash_at_every_boundary() {
    let cases: u64 = std::env::var("PDRIVE_CRASH_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(12);
    let first: u64 = std::env::var("PDRIVE_CRASH_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(1);
    for seed in first..first + cases {
        let mut at = 0;
        loop {
            let mut world = base();
            let mut random = Random(seed);
            perturb_randomly(&mut world, &mut random, seed);
            let written = world.written();
            let context = format!("seed {seed}, crash at {at}");
            if at > 0 {
                let mut crash = CrashAt { at, seen: 0 };
                let (outcome, _) = world.run(&mut crash, DeletionAllowance::Confirmed);
                match outcome {
                    Err(SyncError::Interrupted) => {}
                    Ok(_) => break,
                    Err(error) => panic!("{context}: {error}"),
                }
            }
            world.settle(&context);
            check(&mut world, &written, &context);
            at += 1;
        }
    }
}

/// A download in place whose `fsync` failed afterwards is done, not failed: recorded (the next
/// run has nothing to do), and the doubt said.
#[test]
fn a_download_whose_flush_fails_after_its_rename_is_recorded_and_said() {
    let mut world = base();
    world.remote_write("b.txt", "b2");
    world.local.unconfirm_next_rename();

    let (outcome, reports) = world.run(&mut Uninterrupted, DeletionAllowance::Confirmed);

    assert_eq!(outcome.unwrap(), Outcome::UpToDate, "{reports:?}");
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Problem(Problem::NotDurable { path: doubted, .. }) if *doubted == path("b.txt")
        )),
        "{reports:?}"
    );
    assert_eq!(world.local_tree(), world.remote_tree());

    let (outcome, reports) = world.run(&mut Uninterrupted, DeletionAllowance::Confirmed);
    assert_eq!(outcome.unwrap(), Outcome::UpToDate, "{reports:?}");
    assert!(
        !reports
            .iter()
            .any(|report| matches!(report, Report::Done(_))),
        "{reports:?}"
    );
}

#[test]
fn the_memory_drive_and_link_ids_are_valid_for_the_database() {
    // The memory drive's identifiers go through the same validation as Proton's.
    let mut drive = MemoryDrive::new();
    let link = drive.create_folder_at(&["a"]).unwrap();
    assert!(pdrive_proton::ids::LinkId::new(link.0.to_string()).is_ok());
    assert!(pdrive_proton::ids::LinkId::new(drive.root().0.to_string()).is_ok());
    let _: LinkId = link;
}
