//! The model test of the remote events: random histories of remote operations — create, edit,
//! rename, move inside, out of and into the synced folder, trash, restore, delete for good,
//! changes the stream does not describe — under random faults — pages repeated, reversed, small,
//! a stream that fails or refuses its cursor, forgotten cursors (`Refresh`), advances with no
//! event, reads that fail or lag, crashes at the mirror's transactions — through `sync_once` on
//! `MemoryDrive`, `MemoryFs` and the real database.
//!
//! At rest (faults lifted, enough time for the absences to be confirmed), these invariants of
//! `crates/pdrive/src/sync/remote_mirror.rs` hold:
//! - **S7** convergence: the mirror is the server's tree restricted to the synced folder, and
//!   the local folder holds the same tree;
//! - **S3, S4, S5, S12, S13, S14**: nothing went to the local trash that was not, at some point,
//!   trashed, deleted, moved out or replaced remotely (no deletion from an absence in a listing,
//!   from a failure, from a node unreadable or out of scope, from a `Refresh`);
//! - **S6** idempotence: replaying the stream from an old cursor changes nothing;
//! - nothing left to read, nothing left to examine, the mirror `Steady`, no intent left.
//!
//! `PDRIVE_EVENTS_CASES` and `PDRIVE_EVENTS_SEED` (through `cargo --config 'env.…'`) set a longer
//! campaign; the gate runs a fixed seed.

#![cfg(test)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use pdrive::local::memory::{MemoryFs, MemoryNode};
use pdrive::remote::memory::{
    MEMORY_VOLUME, MemoryDrive, MemoryRemoteKind, PageOrder, Recording, RemoteContent, Repetition,
    StreamFault,
};
use pdrive::state::{EventCursor, Settings, StateDb, UnixSeconds, VolumeState};
use pdrive::sync::{
    Boundary, Clock, Effect, Interrupt, Now, Outcome, Proceed, Report, SyncOptions, Uninterrupted,
    recover, sync_once,
};
use pdrive_engine::guards::{
    DeletionAllowance, LocalRootRecord, RemoteMode, RemoteRootRecord, RootMarker,
};
use pdrive_engine::remote_decision::{DelaySeconds, MirrorKind, MirrorName, MirrorPresence};
use pdrive_engine::{ConflictTime, DeviceName, LinkId, LocalPath, NodeName, VolumeId};
use pdrive_proton::drive::DisplayPath;
use pdrive_proton::ids::ShareId;

#[derive(Clone)]
struct TestClock(Rc<Cell<i64>>);

impl Clock for TestClock {
    fn now(&mut self) -> Now {
        Now {
            unix: UnixSeconds(self.0.get()),
            local: ConflictTime::new(2027, 1, 15, 8, 0, 0).unwrap(),
        }
    }

    fn wait_until(&mut self, at: UnixSeconds) {
        self.0.set(self.0.get().max(at.0));
    }
}

/// Crashes at the `nth` transaction of the mirror (before or after it).
struct CrashAt {
    boundary: Boundary,
    nth: usize,
    seen: usize,
}

impl Interrupt for CrashAt {
    fn at(&mut self, boundary: Boundary) -> Proceed {
        if boundary == self.boundary {
            self.seen += 1;
            if self.seen == self.nth {
                return Proceed::Crash;
            }
        }
        Proceed::Continue
    }
}

/// `SplitMix64`.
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
        usize::try_from(self.next() % u64::try_from(bound.max(1)).unwrap()).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        if items.is_empty() {
            None
        } else {
            items.get(self.below(items.len())).cloned()
        }
    }
}

const NAMES: [&str; 6] = ["a", "b.txt", "c", "docs", "d.txt", "e"];

struct World {
    local: MemoryFs,
    remote: MemoryDrive,
    state: tempfile::TempDir,
    settings: Settings,
    clock: TestClock,
    away: LinkId,
    /// Contents a local trash may hold: those of nodes that were, at some point, trashed,
    /// deleted, moved out of the synced folder, or replaced by a newer revision.
    doomed: BTreeSet<Vec<u8>>,
    /// Whether a change was made that the stream did not describe: only a `Refresh` reveals it.
    silent: bool,
    serial: u64,
}

impl World {
    fn new() -> Self {
        let local = MemoryFs::new();
        let mut remote = MemoryDrive::new();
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
            remote_display_path: DisplayPath::parse("/sync").unwrap(),
            device: DeviceName::new("test-host".to_owned()).unwrap(),
        };
        let state = tempfile::tempdir().unwrap();
        let mut db = StateDb::open(state.path()).unwrap();
        let transaction = db.begin().unwrap();
        transaction.save_settings(&settings).unwrap();
        transaction.commit().unwrap();
        let my_files = remote.my_files().clone();
        let away = remote.create_folder_in(&my_files, "away").unwrap();
        let clock = TestClock(Rc::new(Cell::new(1_800_000_000)));
        remote.share_time(Rc::clone(&clock.0));
        Self {
            local,
            remote,
            state,
            settings,
            clock,
            away,
            doomed: BTreeSet::new(),
            silent: false,
            serial: 0,
        }
    }

    fn run(&mut self, interrupt: &mut dyn Interrupt) -> (Option<Outcome>, Vec<Report>) {
        let mut db = StateDb::open(self.state.path()).unwrap();
        let mut reports = Vec::new();
        let mut sink = |report: Report| reports.push(report);
        let mut clock = self.clock.clone();
        let recovery = recover(&mut db, &mut self.local, clock.now(), &mut sink).unwrap();
        let outcome = sync_once(
            &mut db,
            &self.settings,
            &mut self.local,
            &mut self.remote,
            SyncOptions::once(DeletionAllowance::Confirmed),
            &recovery,
            &mut clock,
            interrupt,
            &mut sink,
        );
        (outcome.ok(), reports)
    }

    fn wait(&self, seconds: i64) {
        self.clock.0.set(self.clock.0.get() + seconds);
    }

    fn content(&mut self) -> Vec<u8> {
        self.serial += 1;
        format!("content {}", self.serial).into_bytes()
    }

    /// The active nodes below the synced folder, by link, with their path.
    fn in_scope(&self) -> Vec<(LinkId, Vec<String>, bool)> {
        self.remote
            .tree()
            .into_iter()
            .filter_map(|(path, content)| {
                let parts: Vec<&str> = path.iter().map(String::as_str).collect();
                let link = self.remote.link_at(&parts)?;
                Some((link, path, content == RemoteContent::Folder))
            })
            .collect()
    }

    fn folders_in_scope(&self) -> Vec<LinkId> {
        std::iter::once(self.remote.root().clone())
            .chain(
                self.in_scope()
                    .into_iter()
                    .filter(|(_, _, folder)| *folder)
                    .map(|(link, _, _)| link),
            )
            .collect()
    }

    /// Every revision of every file at or below `link`.
    fn contents_below(&self, link: &LinkId) -> Vec<Vec<u8>> {
        let nodes = self.remote.nodes();
        let mut found = Vec::new();
        let mut pending = vec![link.clone()];
        while let Some(current) = pending.pop() {
            if let Some(node) = nodes.get(&current)
                && let MemoryRemoteKind::File { revisions } = &node.kind
            {
                found.extend(revisions.iter().map(|(_, content)| content.clone()));
            }
            pending.extend(
                nodes
                    .iter()
                    .filter(|(_, node)| node.parent == current)
                    .map(|(child, _)| child.clone()),
            );
        }
        found
    }

    fn doom(&mut self, link: &LinkId) {
        let contents = self.contents_below(link);
        self.doomed.extend(contents);
    }

    /// One random remote operation.
    fn operate(&mut self, random: &mut Random) {
        let scope = self.in_scope();
        let folders = self.folders_in_scope();
        let name = NAMES[random.below(NAMES.len())].to_owned();
        let choice = random.below(10);
        if std::env::var_os("PDRIVE_EVENTS_TRACE").is_some() {
            eprintln!(
                "operation {choice} ({name}) on {:?}",
                self.remote_tree().keys().collect::<Vec<_>>()
            );
        }
        match choice {
            0 | 1 => {
                if let Some(folder) = random.pick(&folders) {
                    let content = self.content();
                    let previous = self
                        .remote
                        .nodes()
                        .iter()
                        .find(|(_, node)| {
                            node.parent == folder && node.name == name && !node.trashed
                        })
                        .map(|(link, _)| link.clone());
                    if let Some(previous) = previous {
                        self.doom(&previous);
                    }
                    self.remote.write_file_in(&folder, &name, &content);
                }
            }
            2 => {
                if let Some(folder) = random.pick(&folders) {
                    self.remote.create_folder_in(&folder, &name);
                }
            }
            3 | 4 => {
                if let (Some((link, _, _)), Some(folder)) =
                    (random.pick(&scope), random.pick(&folders))
                {
                    self.remote.move_link(&link, &folder, &name);
                }
            }
            5 => {
                if let Some((link, _, _)) = random.pick(&scope) {
                    self.doom(&link);
                    let away = self.away.clone();
                    if !self
                        .remote
                        .move_link(&link, &away, &format!("{name}-{}", self.serial))
                    {
                        // Not moved: not doomed either, but harmless to keep.
                    }
                }
            }
            6 => {
                let away: Vec<LinkId> = self
                    .remote
                    .nodes()
                    .iter()
                    .filter(|(_, node)| node.parent == self.away && !node.trashed)
                    .map(|(link, _)| link.clone())
                    .collect();
                if let (Some(link), Some(folder)) = (random.pick(&away), random.pick(&folders)) {
                    self.remote.move_link(&link, &folder, &name);
                }
            }
            7 => {
                if let Some((link, _, _)) = random.pick(&scope) {
                    self.doom(&link);
                    self.remote.trash_link(&link);
                }
            }
            8 => {
                let trashed: Vec<LinkId> = self
                    .remote
                    .nodes()
                    .iter()
                    .filter(|(_, node)| node.trashed)
                    .map(|(link, _)| link.clone())
                    .collect();
                if let Some(link) = random.pick(&trashed) {
                    self.remote.restore_link(&link);
                }
            }
            _ => {
                let candidates: Vec<LinkId> =
                    scope.iter().map(|(link, _, _)| link.clone()).collect();
                if let Some(link) = random.pick(&candidates) {
                    self.doom(&link);
                    self.remote.delete_link(&link);
                }
            }
        }
    }

    fn faults(&mut self, random: &mut Random) {
        if random.chance(20) {
            self.remote.set_repetition(Repetition::Twice);
        }
        if random.chance(20) {
            self.remote.set_page_order(PageOrder::Reversed);
        }
        if random.chance(20) {
            self.remote.set_page_size(1 + random.below(3));
        }
        if random.chance(10) {
            self.remote.push_stream_fault(StreamFault::Fail);
        }
        if random.chance(5) {
            self.remote.push_stream_fault(StreamFault::RefuseCursor);
        }
        if random.chance(5) {
            self.remote.push_stream_fault(StreamFault::StuckMore);
        }
        if random.chance(10) {
            self.remote.forget_cursors();
        }
        if random.chance(10) {
            self.remote.advance_silently();
        }
        if random.chance(10) {
            self.remote.fail_reads(1);
        }
    }

    fn local_tree(&self) -> BTreeMap<String, Option<Vec<u8>>> {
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

    fn remote_tree(&self) -> BTreeMap<String, Option<Vec<u8>>> {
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

    /// What the server has below the synced folder, as the mirror should hold it.
    fn server_view(&self) -> BTreeSet<(String, String, String)> {
        self.in_scope()
            .into_iter()
            .map(|(link, path, _)| {
                let node = self.remote.nodes().get(&link).unwrap();
                let detail = match &node.kind {
                    MemoryRemoteKind::Folder => "folder".to_owned(),
                    MemoryRemoteKind::File { revisions } => {
                        revisions.last().unwrap().0.0.to_string()
                    }
                };
                let _ = path;
                (
                    link.0.to_string(),
                    format!("{}/{}", node.parent.0, node.name),
                    detail,
                )
            })
            .collect()
    }

    fn mirror_view(&self) -> BTreeSet<(String, String, String)> {
        StateDb::open(self.state.path())
            .unwrap()
            .load_mirror()
            .unwrap()
            .into_iter()
            .filter(|node| node.presence == MirrorPresence::Active)
            .map(|node| {
                let name = match node.name {
                    MirrorName::Decrypted(name) => name,
                    MirrorName::Undecryptable => "?".to_owned(),
                };
                let detail = match node.kind {
                    MirrorKind::Folder(_) => "folder".to_owned(),
                    MirrorKind::File(file) => file.revision.0.to_string(),
                };
                (
                    node.link.0.to_string(),
                    format!("{}/{name}", node.parent.0),
                    detail,
                )
            })
            .collect()
    }

    /// Every file content the local trash received.
    fn locally_trashed(&self) -> Vec<Vec<u8>> {
        self.local
            .trashed()
            .iter()
            .flat_map(|trashed| trashed.nodes.values())
            .filter_map(|node| match node {
                MemoryNode::File { content, .. } => Some(content.clone()),
                MemoryNode::Folder { .. } | MemoryNode::Symlink { .. } => None,
            })
            .collect()
    }

    /// Faults lifted, the stream told about silent changes, absences given time: until up to
    /// date.
    fn settle(&mut self, context: &str) {
        self.remote.clear_faults();
        if self.silent {
            self.remote.forget_cursors();
            self.silent = false;
        }
        for _ in 0..12 {
            self.wait(31);
            let (outcome, reports) = self.run(&mut Uninterrupted);
            if std::env::var_os("PDRIVE_EVENTS_TRACE").is_some() {
                eprintln!("settle: {outcome:?} {reports:?}");
            }
            if outcome == Some(Outcome::UpToDate) {
                return;
            }
        }
        let (outcome, reports) = self.run(&mut Uninterrupted);
        panic!("{context}: not settled: {outcome:?} {reports:?}");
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

fn check(world: &mut World, context: &str) {
    assert_eq!(
        world.local_tree(),
        world.remote_tree(),
        "{context}: S7, the two sides"
    );
    assert_eq!(
        world.mirror_view(),
        world.server_view(),
        "{context}: S7, the mirror"
    );
    let db = StateDb::open(world.state.path()).unwrap();
    // Only announced links that were never readable may still be read again for a while.
    let mirror = db.load_mirror().unwrap();
    for line in db.load_dirty().unwrap() {
        assert!(
            !mirror.iter().any(|node| node.link == line.link
                && matches!(
                    node.presence,
                    MirrorPresence::Active | MirrorPresence::Pending
                )),
            "{context}: a node of the mirror is still marked: {line:?}"
        );
    }
    assert!(
        db.load_scans().unwrap().is_empty(),
        "{context}: examinations left"
    );
    assert!(
        db.load_intents().unwrap().is_empty(),
        "{context}: intents left"
    );
    assert_eq!(
        db.load_volume_state().unwrap().unwrap().mode,
        RemoteMode::Steady,
        "{context}"
    );
    for content in world.locally_trashed() {
        assert!(
            world.doomed.contains(&content),
            "{context}: {} went to the local trash, but it was never removed remotely",
            String::from_utf8_lossy(&content)
        );
    }
}

#[test]
fn random_remote_histories_under_random_faults_converge_and_delete_only_what_was_removed() {
    let cases: u64 = std::env::var("PDRIVE_EVENTS_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(40);
    let first: u64 = std::env::var("PDRIVE_EVENTS_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(1);
    for seed in first..first + cases {
        let context = format!("seed {seed}");
        let mut random = Random(seed);
        let mut world = World::new();
        // Reads lag behind the writes by up to 3 s, as Proton's replicas may (docs/protocol/07-events.md
        // § Pitfalls of the service, I6): the client is told to wait that long before reading what an event marks.
        let lag = i64::try_from(random.below(4)).unwrap();
        world.remote.set_read_lag(lag, DelaySeconds(3));
        for index in 0..=random.below(4) {
            let bytes = world.content();
            let name = NAMES[random.below(NAMES.len())];
            let at = if random.chance(50) {
                format!("docs/{name}{index}")
            } else {
                format!("{name}{index}")
            };
            let at = path(&at);
            if at.components().len() > 1 {
                let parent = LocalPath::new(at.components()[..1].to_vec()).unwrap();
                if world.local.identity(&parent).is_none() {
                    world.local.create_folder(&parent);
                }
            }
            world.local.write_file(&at, &bytes);
        }
        let away = world.away.clone();
        for index in 0..random.below(3) {
            let bytes = world.content();
            world
                .remote
                .write_file_in(&away, &format!("far{index}"), &bytes);
        }
        world.settle(&format!("{context}, base"));
        let replay_from: EventCursor = StateDb::open(world.state.path())
            .unwrap()
            .load_volume_state()
            .unwrap()
            .unwrap()
            .cursor
            .unwrap();

        for round in 0..=random.below(3) {
            for _ in 0..=random.below(5) {
                if random.chance(10) {
                    world.silent = true;
                    world.remote.set_recording(Recording::Off);
                    world.operate(&mut random);
                    world.remote.set_recording(Recording::On);
                } else {
                    world.operate(&mut random);
                }
            }
            world.faults(&mut random);

            let mut interrupt: Box<dyn Interrupt> = if random.chance(30) {
                Box::new(CrashAt {
                    boundary: if random.chance(50) {
                        Boundary::BeforeMirrorWrite
                    } else {
                        Boundary::AfterMirrorWrite
                    },
                    nth: 1 + random.below(8),
                    seen: 0,
                })
            } else {
                Box::new(Uninterrupted)
            };
            let (outcome, reports) = world.run(interrupt.as_mut());
            if std::env::var_os("PDRIVE_EVENTS_TRACE").is_some() {
                eprintln!(
                    "run: {outcome:?} {reports:?}\n  local {:?}\n  remote {:?}",
                    world.local_tree().keys().collect::<Vec<_>>(),
                    world.remote_tree().keys().collect::<Vec<_>>()
                );
            }
            world.wait(i64::try_from(random.below(40)).unwrap());
            let _ = round;
        }
        world.settle(&context);
        check(&mut world, &context);

        // Invariant S6 (crates/pdrive/src/sync/remote_mirror.rs): the stream replayed from an old cursor changes nothing.
        let mirror = world.mirror_view();
        let tree = world.local_tree();
        {
            let mut db = StateDb::open(world.state.path()).unwrap();
            let volume = db.load_volume_state().unwrap().unwrap();
            let transaction = db.begin().unwrap();
            transaction
                .save_volume_state(&VolumeState {
                    cursor: Some(replay_from),
                    ..volume
                })
                .unwrap();
            transaction.commit().unwrap();
        }
        let (_, reports) = world.run(&mut Uninterrupted);
        let effects: Vec<&Effect> = reports
            .iter()
            .filter_map(|report| match report {
                Report::Done(effect) => Some(effect),
                Report::Problem(_) | Report::Pending(_) => None,
            })
            .collect();
        assert!(
            effects.is_empty(),
            "{context}: S6, the replay did {effects:?}"
        );
        assert_eq!(world.mirror_view(), mirror, "{context}: S6, the mirror");
        assert_eq!(world.local_tree(), tree, "{context}: S6, the local folder");
    }
}
