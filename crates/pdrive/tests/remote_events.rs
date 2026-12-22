//! Scenarios of the remote side observed through the volume's event stream, against
//! `MemoryDrive` (the volume in memory, with its stream and its faults), `MemoryFs` and the real
//! state database, through `sync_once` as `pdrive sync --once` runs it. Each test states its
//! scenario in its own doc. The model test of the safety invariants (S1–S15 of
//! `crates/pdrive/src/sync/remote_mirror.rs`) is `remote_events_model.rs`.

#![cfg(test)]

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use pdrive::local::memory::{MemoryFs, MemoryNode};
use pdrive::remote::memory::{
    MEMORY_VOLUME, MemoryDrive, PageOrder, RemoteContent, Repetition, StreamFault,
};
use pdrive::remote::{
    CreateFolderError, DownloadError, Downloaded, EventPage, EventsError, LatestEventError,
    ListChildrenError, MoveError, ObserveRootError, ReadNodesError, ReadPlacementsError,
    RemoteDrive, RemotePlace, TrashError, UploadError, UploadRevisionError, UploadedFile,
    UploadedRevision,
};
use pdrive::state::{EventCursor, Settings, StateDb, UnixSeconds};
use pdrive::sync::{
    Boundary, Clock, Effect, Interrupt, Now, Outcome, Problem, Proceed, Recovery, Report, Retries,
    SyncError, SyncOptions, Uninterrupted, recover, sync_once,
};
use pdrive_engine::guards::{
    DeletionAllowance, LocalRootRecord, RemoteMode, RemoteRootRecord, RemoteRootStatus, RootMarker,
    RootProblem,
};
use pdrive_engine::remote_decision::{
    DelaySeconds, EventKind, MirrorPresence, Placement, ReadNode,
};
use pdrive_engine::{
    ConflictTime, DeviceName, FileSize, LinkId, LocalPath, ModificationTime, NodeName, RemoteGone,
    RevisionId, VolumeId,
};
use pdrive_proton::drive::DisplayPath;
use pdrive_proton::ids::ShareId;

const START: i64 = 1_800_000_000;

/// A clock the test moves forward.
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

/// The daemon's clock: it never waits.
struct NoWait(TestClock);

impl Clock for NoWait {
    fn now(&mut self) -> Now {
        self.0.now()
    }

    fn wait_until(&mut self, _at: UnixSeconds) {}
}

/// Crashes at the `nth` boundary of the given kind (from 1).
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

/// The memory drive, and a change to make just before the next listing of a folder's children:
/// another device writing while the bootstrap examines the tree.
struct Hooked {
    drive: MemoryDrive,
    before_listing: Option<Change>,
}

type Change = Box<dyn FnOnce(&mut MemoryDrive)>;

impl RemoteDrive for Hooked {
    fn read_delay(&self) -> DelaySeconds {
        self.drive.read_delay()
    }
    fn observe_root(
        &mut self,
    ) -> Result<pdrive_engine::guards::RemoteRootObservation, ObserveRootError> {
        self.drive.observe_root()
    }
    fn root_authenticity(&self) -> pdrive_engine::remote_decision::Authenticity {
        self.drive.root_authenticity()
    }
    fn latest_event(&mut self) -> Result<EventCursor, LatestEventError> {
        self.drive.latest_event()
    }
    fn events_since(&mut self, cursor: &EventCursor) -> Result<EventPage, EventsError> {
        self.drive.events_since(cursor)
    }
    fn read_nodes(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, ReadNode>, ReadNodesError> {
        self.drive.read_nodes(links)
    }
    fn read_placements(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, Placement>, ReadPlacementsError> {
        self.drive.read_placements(links)
    }
    fn list_children(&mut self, folder: &LinkId) -> Result<Vec<LinkId>, ListChildrenError> {
        if let Some(change) = self.before_listing.take() {
            change(&mut self.drive);
        }
        self.drive.list_children(folder)
    }
    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError> {
        self.drive.create_folder(at)
    }
    fn upload(
        &mut self,
        at: &RemotePlace,
        source: &mut dyn std::io::Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError> {
        self.drive.upload(at, source, size, modified)
    }
    fn upload_revision(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        expected: &RevisionId,
        source: &mut dyn std::io::Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError> {
        self.drive
            .upload_revision(link, parent, expected, source, size, modified)
    }
    fn download(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        revision: &RevisionId,
        destination: &mut dyn std::io::Write,
    ) -> Result<Downloaded, DownloadError> {
        self.drive.download(link, parent, revision, destination)
    }
    fn move_node(
        &mut self,
        link: &LinkId,
        from: &RemotePlace,
        to: &RemotePlace,
    ) -> Result<(), MoveError> {
        self.drive.move_node(link, from, to)
    }
    fn trash(
        &mut self,
        link: &LinkId,
        expected: &RemotePlace,
        expected_revision: Option<&RevisionId>,
    ) -> Result<(), TrashError> {
        self.drive.trash(link, expected, expected_revision)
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

type Tree = BTreeMap<String, Option<Vec<u8>>>;

struct World {
    local: MemoryFs,
    remote: Hooked,
    state: tempfile::TempDir,
    settings: Settings,
    clock: TestClock,
}

struct Run {
    outcome: Result<Outcome, SyncError>,
    reports: Vec<Report>,
}

impl Run {
    fn effects(&self) -> Vec<&Effect> {
        self.reports
            .iter()
            .filter_map(|report| match report {
                Report::Done(effect) => Some(effect),
                Report::Problem(_) | Report::Pending(_) => None,
            })
            .collect()
    }

    fn problems(&self) -> Vec<&Problem> {
        self.reports
            .iter()
            .filter_map(|report| match report {
                Report::Problem(problem) => Some(problem),
                Report::Done(_) | Report::Pending(_) => None,
            })
            .collect()
    }

    fn up_to_date(&self) -> bool {
        matches!(self.outcome, Ok(Outcome::UpToDate))
    }
}

impl World {
    fn new() -> Self {
        let local = MemoryFs::new();
        let drive = MemoryDrive::new();
        let settings = Settings {
            local_root: PathBuf::from("/memory"),
            local_root_record: LocalRootRecord {
                identity: local.root_identity(),
                marker: RootMarker("memory".to_owned()),
            },
            remote_root: RemoteRootRecord {
                volume: VolumeId(MEMORY_VOLUME.to_owned()),
                link: drive.root().clone(),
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
        Self {
            local,
            remote: Hooked {
                drive,
                before_listing: None,
            },
            state,
            settings,
            clock: TestClock(Rc::new(Cell::new(START))),
        }
    }

    fn drive(&mut self) -> &mut MemoryDrive {
        &mut self.remote.drive
    }

    fn wait(&self, seconds: i64) {
        self.clock.0.set(self.clock.0.get() + seconds);
    }

    fn run_with(&mut self, interrupt: &mut dyn Interrupt, deletions: DeletionAllowance) -> Run {
        self.run_options(interrupt, SyncOptions::once(deletions))
    }

    fn run_options(&mut self, interrupt: &mut dyn Interrupt, options: SyncOptions) -> Run {
        let mut clock = self.clock.clone();
        self.run_clock(interrupt, options, &mut clock)
    }

    /// A run of the daemon, whose clock never waits: what it would wait for is left for a later
    /// run.
    fn run_without_waiting(&mut self) -> Run {
        let mut clock = NoWait(self.clock.clone());
        self.run_clock(&mut Uninterrupted, daemon_options(&[]), &mut clock)
    }

    fn run_clock(
        &mut self,
        interrupt: &mut dyn Interrupt,
        options: SyncOptions,
        clock: &mut dyn Clock,
    ) -> Run {
        let mut db = StateDb::open(self.state.path()).unwrap();
        let mut reports = Vec::new();
        let mut sink = |report: Report| reports.push(report);
        let recovery = recover(&mut db, &mut self.local, clock.now(), &mut sink).unwrap();
        let outcome = sync_once(
            &mut db,
            &self.settings,
            &mut self.local,
            &mut self.remote,
            options,
            &recovery,
            clock,
            interrupt,
            &mut sink,
        );
        Run { outcome, reports }
    }

    fn run(&mut self) -> Run {
        self.run_with(&mut Uninterrupted, DeletionAllowance::Confirmed)
    }

    /// A run of the daemon after its first: the same process, no startup recovery before it.
    fn run_in_process(&mut self) -> Run {
        let mut db = StateDb::open(self.state.path()).unwrap();
        let mut reports = Vec::new();
        let mut clock = self.clock.clone();
        let outcome = sync_once(
            &mut db,
            &self.settings,
            &mut self.local,
            &mut self.remote,
            SyncOptions {
                deletions: DeletionAllowance::Confirmed,
                ..daemon_options(&[])
            },
            &Recovery::default(),
            &mut clock,
            &mut Uninterrupted,
            &mut |report| reports.push(report),
        );
        Run { outcome, reports }
    }

    fn settle(&mut self, context: &str) {
        for _ in 0..4 {
            if self.run().up_to_date() {
                return;
            }
            self.wait(31);
        }
        panic!("{context}: not up to date after 4 runs");
    }

    fn db(&self) -> StateDb {
        StateDb::open(self.state.path()).unwrap()
    }

    fn cursor(&self) -> Option<EventCursor> {
        self.db()
            .load_volume_state()
            .unwrap()
            .and_then(|volume| volume.cursor)
    }

    fn mode(&self) -> RemoteMode {
        self.db().load_volume_state().unwrap().unwrap().mode
    }

    fn dirty(&self) -> Vec<LinkId> {
        self.db()
            .load_dirty()
            .unwrap()
            .into_iter()
            .map(|line| line.link)
            .collect()
    }

    fn presence(&self, link: &LinkId) -> Option<MirrorPresence> {
        self.db()
            .load_mirror()
            .unwrap()
            .into_iter()
            .find(|node| node.link == *link)
            .map(|node| node.presence)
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
            .drive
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

    /// The paths the XDG trash received, in order.
    fn locally_trashed(&self) -> Vec<String> {
        self.local
            .trashed()
            .iter()
            .map(|trashed| trashed.original.to_string())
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

    fn remote_write(&mut self, at: &str, content: &str) -> LinkId {
        let parts = segments(at);
        for depth in 1..parts.len() {
            if self.drive().link_at(&parts[..depth]).is_none() {
                self.drive().create_folder_at(&parts[..depth]).unwrap();
            }
        }
        self.drive()
            .write_file_at(&parts, content.as_bytes())
            .unwrap()
    }

    fn link(&self, at: &str) -> LinkId {
        self.remote.drive.link_at(&segments(at)).unwrap()
    }

    fn content(&self, at: &str) -> Option<Vec<u8>> {
        self.local.read(&path(at)).map(<[u8]>::to_vec)
    }
}

/// The synced base of every scenario: `docs/a.txt`, `docs/sub/c.txt`, `b.txt`, `x/`.
fn base() -> World {
    let mut world = World::new();
    world.local_write("docs/a.txt", "a1");
    world.local_write("docs/sub/c.txt", "c1");
    world.local_write("b.txt", "b1");
    world.local.create_folder(&path("x")).unwrap();
    world.settle("base");
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(world.mode(), RemoteMode::Steady);
    world
}

/// A remote change made while the bootstrap examines the tree is seen once and applied once.
#[test]
fn a_change_during_the_bootstrap_examination_is_seen_once_and_applied_once() {
    let mut world = World::new();
    world.remote_write("docs/a.txt", "a1");
    world.remote.before_listing = Some(Box::new(|drive: &mut MemoryDrive| {
        let root = drive.root().clone();
        drive.write_file_in(&root, "late.txt", b"late").unwrap();
        let docs = drive.link_at(&["docs"]).unwrap();
        let a = drive.link_at(&["docs", "a.txt"]).unwrap();
        assert!(drive.move_link(&a, &docs, "renamed.txt"));
    }));
    let run = world.run();
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(world.content("late.txt"), Some(b"late".to_vec()));
    let downloads = run
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::Downloaded(_)))
        .count();
    assert_eq!(downloads, 2, "{:?}", run.effects());
    assert!(world.run().effects().is_empty());
}

/// A hard stop between the server's answer and the ingestion transaction: the replay has no double
/// effect.
#[test]
fn a_crash_between_the_answer_and_the_ingestion_replays_without_a_double_effect() {
    let mut world = base();
    world.remote_write("new.txt", "new");
    let cursor = world.cursor();
    let crashed = world.run_with(
        &mut CrashAt {
            boundary: Boundary::BeforeMirrorWrite,
            nth: 1,
            seen: 0,
        },
        DeletionAllowance::Confirmed,
    );
    assert!(matches!(crashed.outcome, Err(SyncError::Interrupted)));
    assert_eq!(world.cursor(), cursor);
    assert!(world.dirty().is_empty());
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(run.effects(), vec![&Effect::Downloaded(path("new.txt"))]);
    assert_eq!(world.local_tree(), world.remote_tree());
}

/// A hard stop after the ingestion, before the re-read: the marks are kept and handled at the
/// restart.
#[test]
fn a_crash_after_the_ingestion_keeps_the_marks_for_the_next_run() {
    let mut world = base();
    let new = world.remote_write("new.txt", "new");
    let cursor = world.cursor();
    let crashed = world.run_with(
        &mut CrashAt {
            boundary: Boundary::AfterMirrorWrite,
            nth: 1,
            seen: 0,
        },
        DeletionAllowance::Confirmed,
    );
    assert!(matches!(crashed.outcome, Err(SyncError::Interrupted)));
    assert_ne!(world.cursor(), cursor);
    assert_eq!(world.dirty(), vec![new]);
    let run = world.run();
    assert_eq!(run.effects(), vec![&Effect::Downloaded(path("new.txt"))]);
    assert!(world.dirty().is_empty());
}

/// Three pages with `More`, then `More` with an unchanged event id: everything is ingested and the
/// run does not loop.
#[test]
fn every_page_is_ingested_and_more_without_a_new_cursor_does_not_loop() {
    let mut world = base();
    world.drive().set_page_size(2);
    for index in 0..5 {
        world.remote_write(&format!("p{index}.txt"), &format!("p{index}"));
    }
    let before = world.remote.drive.requests.events;
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.local_tree(), world.remote_tree());
    // Three pages for the five events, then one page per later cycle.
    assert!(world.remote.drive.requests.events - before >= 3);

    world.drive().push_stream_fault(StreamFault::StuckMore);
    let before = world.remote.drive.requests.events;
    let run = world.run();
    assert!(run.up_to_date());
    assert!(world.remote.drive.requests.events - before <= 3);
}

/// A `Refresh` with the tree modified in the meantime: the cursor moves first, the mirror is checked
/// again, and local deletions wait until the mirror is at rest.
#[test]
fn a_refresh_moves_the_cursor_first_verifies_the_mirror_and_deletes_only_at_rest() {
    let mut world = base();
    let c = world.link("docs/sub/c.txt");
    let b = world.link("b.txt");
    world.drive().without_events(|drive| {
        let docs = drive.link_at(&["docs"]).unwrap();
        let a = drive.link_at(&["docs", "a.txt"]).unwrap();
        assert!(drive.move_link(&a, &docs, "a-renamed.txt"));
        assert!(drive.delete_link(&c));
        let root = drive.root().clone();
        drive.write_file_in(&root, "new.txt", b"new").unwrap();
    });
    world.drive().forget_cursors();
    let latest = world.remote.drive.clone().latest_event().unwrap();

    let first = world.run();
    assert_eq!(world.cursor(), Some(latest));
    assert_eq!(world.mode(), RemoteMode::Resync);
    // The mirror was never emptied, and the absence is not a deletion yet.
    assert_eq!(world.presence(&b), Some(MirrorPresence::Active));
    assert_eq!(world.presence(&c), Some(MirrorPresence::Active));
    assert_eq!(world.content("docs/sub/c.txt"), Some(b"c1".to_vec()));
    assert_eq!(world.content("new.txt"), Some(b"new".to_vec()));
    assert_eq!(world.content("docs/a-renamed.txt"), Some(b"a1".to_vec()));
    assert!(world.locally_trashed().is_empty());
    assert!(
        first
            .problems()
            .iter()
            .any(|problem| matches!(problem, Problem::RemoteStillChecking(1)))
    );

    world.wait(31);
    let second = world.run();
    assert!(second.up_to_date(), "{:?}", second.reports);
    assert_eq!(world.mode(), RemoteMode::Steady);
    assert_eq!(world.locally_trashed(), vec!["docs/sub/c.txt".to_owned()]);
    assert_eq!(world.local_tree(), world.remote_tree());
}

/// An answer with no events and a new event id: the stored cursor moves.
#[test]
fn an_empty_advance_still_moves_the_stored_cursor() {
    let mut world = base();
    world.drive().advance_silently();
    let latest = world.remote.drive.clone().latest_event().unwrap();
    assert_ne!(world.cursor(), Some(latest.clone()));
    assert!(world.run().up_to_date());
    assert_eq!(world.cursor(), Some(latest));
}

/// A file moved to Proton's trash and then restored: it goes to the local trash, then is downloaded
/// again.
#[test]
fn a_file_trashed_then_restored_goes_to_the_local_trash_then_comes_back() {
    let mut world = base();
    let b = world.link("b.txt");
    assert!(world.drive().trash_link(&b));
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.locally_trashed(), vec!["b.txt".to_owned()]);
    assert_eq!(world.content("b.txt"), None);
    assert!(world.drive().restore_link(&b));
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(run.effects(), vec![&Effect::Downloaded(path("b.txt"))]);
    assert_eq!(world.content("b.txt"), Some(b"b1".to_vec()));
}

/// A folder of 50 files trashed (one event) then restored (one event): the trash cascades to every
/// file, then the folder is examined deeply.
#[test]
fn a_folder_of_fifty_trashed_then_restored_with_one_event_each_time() {
    let mut world = base();
    for index in 0..50 {
        world.remote_write(&format!("big/f{index:02}.txt"), &format!("f{index}"));
    }
    world.settle("fifty");
    let big = world.link("big");
    assert!(world.drive().trash_link(&big));
    let reads = world.remote.drive.requests.reads;
    let run = world.run();
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert_eq!(world.locally_trashed(), vec!["big".to_owned()]);
    assert!(!world.local_tree().keys().any(|key| key.starts_with("big")));
    // The folder, then its fifty descendants verified in one batch.
    assert!(world.remote.drive.requests.reads - reads <= 4);

    assert!(world.drive().restore_link(&big));
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(
        world
            .local_tree()
            .keys()
            .filter(|key| key.starts_with("big/"))
            .count(),
        50
    );
}

/// Permanent deletion of a node already in Proton's trash changes nothing locally.
#[test]
fn deleting_for_good_what_is_already_in_the_trash_does_nothing_more() {
    let mut world = base();
    let b = world.link("b.txt");
    assert!(world.drive().trash_link(&b));
    assert!(world.run().up_to_date());
    assert!(world.drive().delete_link(&b));
    let run = world.run();
    assert!(run.up_to_date());
    assert!(run.effects().is_empty());
    assert_eq!(world.locally_trashed(), vec!["b.txt".to_owned()]);
}

/// A delete event on a node that is still active in the mirror: two findings of absence, then the
/// local trash.
#[test]
fn a_delete_event_on_an_active_node_needs_two_absences_then_the_local_trash() {
    let mut world = base();
    let b = world.link("b.txt");
    assert!(world.drive().delete_link(&b));
    let first = world.run();
    assert!(first.effects().is_empty());
    assert_eq!(world.content("b.txt"), Some(b"b1".to_vec()));
    assert!(matches!(first.outcome, Ok(Outcome::Incomplete)));
    world.wait(10);
    assert!(
        world.run().effects().is_empty(),
        "too soon for the second read"
    );
    world.wait(21);
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.locally_trashed(), vec!["b.txt".to_owned()]);
    assert_eq!(world.presence(&b), None, "the verdict is pruned once used");
}

/// A move inside the synced folder is a local move; a move out of it goes to the local trash; a full
/// folder moved into it is examined deeply.
#[test]
fn moves_inside_out_of_and_into_the_synced_folder() {
    let mut world = base();
    let b = world.link("b.txt");
    let x = world.link("x");
    assert!(world.drive().move_link(&b, &x, "b.txt"));
    let run = world.run();
    assert_eq!(
        run.effects(),
        vec![&Effect::MovedLocally {
            from: path("b.txt"),
            to: path("x/b.txt")
        }]
    );

    let outside = world.remote.drive.my_files().clone();
    let docs = world.link("docs");
    assert!(world.drive().move_link(&docs, &outside, "docs-elsewhere"));
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.locally_trashed(), vec!["docs".to_owned()]);
    assert_eq!(world.presence(&docs), None);

    let elsewhere = world.drive().create_folder_in(&outside, "brought").unwrap();
    world
        .drive()
        .write_file_in(&elsewhere, "one.txt", b"one")
        .unwrap();
    let inner = world.drive().create_folder_in(&elsewhere, "inner").unwrap();
    world
        .drive()
        .write_file_in(&inner, "two.txt", b"two")
        .unwrap();
    let root = world.remote.drive.root().clone();
    assert!(world.drive().move_link(&elsewhere, &root, "brought"));
    let run = world.run();
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert_eq!(world.content("brought/one.txt"), Some(b"one".to_vec()));
    assert_eq!(
        world.content("brought/inner/two.txt"),
        Some(b"two".to_vec())
    );
    assert_eq!(world.local_tree(), world.remote_tree());
}

/// Successive renames (A to B to C) read after the fact give a single local move, to C.
#[test]
fn renames_read_after_the_fact_give_one_local_move() {
    let mut world = base();
    let b = world.link("b.txt");
    let root = world.remote.drive.root().clone();
    for name in ["B.txt", "C.txt", "d.txt"] {
        assert!(world.drive().move_link(&b, &root, name));
    }
    let run = world.run();
    assert_eq!(
        run.effects(),
        vec![&Effect::MovedLocally {
            from: path("b.txt"),
            to: path("d.txt")
        }]
    );
}

/// A new remote revision is downloaded; the echo of pdrive's own upload does nothing; a re-read that
/// returns the old revision is rescheduled without a download.
#[test]
fn a_new_revision_the_echo_of_our_upload_and_a_stale_read() {
    let mut world = base();
    world.drive().remember_state();
    world.remote_write("b.txt", "b2");
    let run = world.run();
    assert_eq!(
        run.effects(),
        vec![&Effect::DownloadedRevision(path("b.txt"))]
    );

    // Our own upload: its event comes back, and finds the mirror as the upload left it.
    world.local_write("mine.txt", "mine");
    let run = world.run();
    assert_eq!(run.effects(), vec![&Effect::Uploaded(path("mine.txt"))]);
    // Its echo was read in the same run (the cycle after the upload): nothing is left.
    assert!(run.up_to_date());
    assert!(world.dirty().is_empty());
    let run = world.run();
    assert!(run.up_to_date());
    assert!(run.effects().is_empty());

    // A read that gives back the revision before: stale, not a change.
    let b = world.link("b.txt");
    world.drive().push_event(EventKind::Update, Some(b.clone()));
    world.drive().serve_remembered(1);
    let run = world.run();
    assert!(run.effects().is_empty());
    assert_eq!(world.content("b.txt"), Some(b"b2".to_vec()));
    assert_eq!(world.dirty(), vec![b]);
    world.wait(31);
    let run = world.run();
    assert!(run.up_to_date());
    assert!(run.effects().is_empty());
    assert!(world.dirty().is_empty());
}

/// Hundreds of events elsewhere on the volume (a folder outside the synced one, creations of links
/// with no parent) leave the mirror and the disk unchanged.
#[test]
fn hundreds_of_events_elsewhere_on_the_volume_change_nothing() {
    let mut world = base();
    let outside = world.remote.drive.my_files().clone();
    let elsewhere = world
        .drive()
        .create_folder_in(&outside, "elsewhere")
        .unwrap();
    for index in 0..250 {
        world
            .drive()
            .write_file_in(&elsewhere, &format!("e{index}"), b"other")
            .unwrap();
    }
    for index in 0..250 {
        world.drive().push_event(
            EventKind::Create,
            Some(LinkId(format!("rootless-{index}").into())),
        );
    }
    let mirror = world.db().load_mirror().unwrap();
    let run = world.run();
    // The creations announced but unreadable are read again for a while, silently.
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert!(run.effects().is_empty());
    assert_eq!(world.db().load_mirror().unwrap(), mirror);
    assert_eq!(world.local_tree(), world.remote_tree());
}

/// A stream that fails again and again (40 polls, 30 s apart) moves no cursor, forces no resync and
/// triggers no action; a read that fails keeps its mark for the next run.
#[test]
fn a_stream_that_fails_moves_nothing_and_does_nothing() {
    let mut world = base();
    let cursor = world.cursor();
    world.remote_write("new.txt", "new");
    for _ in 0..40 {
        world.drive().push_stream_fault(StreamFault::Fail);
        let run = world.run();
        assert!(matches!(run.outcome, Err(SyncError::Unreachable(_))));
        assert!(run.effects().is_empty());
        assert_eq!(world.cursor(), cursor);
        assert_eq!(world.mode(), RemoteMode::Steady);
        world.wait(30);
    }
    world.drive().fail_reads(1);
    let run = world.run();
    assert!(matches!(run.outcome, Err(SyncError::Unreachable(_))));
    assert!(run.effects().is_empty());
    assert_eq!(world.dirty().len(), 1, "the mark waits for the next run");
    let run = world.run();
    assert_eq!(run.effects(), vec![&Effect::Downloaded(path("new.txt"))]);
}

/// A stream Proton reports as unavailable (code 2501) stops the run with no local effect.
#[test]
fn an_inaccessible_stream_stops_the_run_with_nothing_done() {
    let mut world = base();
    let b = world.link("b.txt");
    assert!(world.drive().trash_link(&b));
    world.drive().make_stream_unavailable();
    let run = world.run();
    assert!(matches!(run.outcome, Err(SyncError::VolumeUnavailable)));
    assert!(run.effects().is_empty());
    assert_eq!(world.content("b.txt"), Some(b"b1".to_vec()));
}

/// An event of an unknown type that names a link is read by id; a change event without a link
/// triggers a resync.
#[test]
fn an_unknown_type_with_a_link_is_read_and_a_change_without_a_link_resyncs() {
    let mut world = base();
    let b = world.link("b.txt");
    world.drive().push_event(EventKind::Unknown, Some(b));
    let reads = world.remote.drive.requests.reads;
    assert!(world.run().up_to_date());
    assert!(world.remote.drive.requests.reads > reads);

    let generation = world.db().load_volume_state().unwrap().unwrap().generation;
    world.drive().push_event(EventKind::Create, None);
    let listings = world.remote.drive.requests.listings;
    let run = world.run();
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert!(run.effects().is_empty());
    let volume = world.db().load_volume_state().unwrap().unwrap();
    assert_eq!(volume.generation.0, generation.0 + 1);
    assert_eq!(volume.mode, RemoteMode::Steady);
    assert!(
        world.remote.drive.requests.listings >= listings + 4,
        "the whole tree examined"
    );
}

/// A node whose name cannot be decrypted is set aside; nothing is deleted.
#[test]
fn an_undecryptable_name_freezes_the_node_and_deletes_nothing() {
    let mut world = base();
    let b = world.link("b.txt");
    assert!(world.drive().spoil_name(&b));
    let run = world.run();
    assert!(run.effects().is_empty());
    assert!(run.problems().iter().any(|problem| matches!(
        problem,
        Problem::Unsyncable {
            reason: pdrive_engine::UnsyncableReason::RemoteUndecryptable,
            ..
        }
    )));
    assert_eq!(world.content("b.txt"), Some(b"b1".to_vec()));
    assert_eq!(world.presence(&b), Some(MirrorPresence::Active));
    assert!(world.locally_trashed().is_empty());
}

/// A creation announced while the node is still absent from reads, for several reads, is inserted
/// once it appears.
#[test]
fn a_creation_announced_before_it_can_be_read_is_inserted_in_the_end() {
    let mut world = base();
    world.drive().remember_state();
    world.remote_write("late.txt", "late");
    world.drive().serve_remembered(2);
    let first = world.run();
    assert!(first.effects().is_empty());
    world.wait(31);
    assert!(world.run().effects().is_empty());
    world.wait(61);
    let run = world.run();
    assert_eq!(run.effects(), vec![&Effect::Downloaded(path("late.txt"))]);
    assert!(run.up_to_date());
}

/// A folder update whose children were added and removed without events of their own: the folder is
/// examined shallowly; an addition is inserted, a removal is verified by id.
#[test]
fn a_folder_updated_without_events_for_its_children_is_examined() {
    let mut world = base();
    let a = world.link("docs/a.txt");
    world.drive().without_events(|drive| {
        let docs = drive.link_at(&["docs"]).unwrap();
        drive.write_file_in(&docs, "added.txt", b"added").unwrap();
        assert!(drive.delete_link(&a));
    });
    let docs = world.link("docs");
    world
        .drive()
        .push_event(EventKind::UpdateMetadata, Some(docs));
    let run = world.run();
    assert_eq!(
        run.effects(),
        vec![&Effect::Downloaded(path("docs/added.txt"))]
    );
    assert_eq!(world.content("docs/a.txt"), Some(b"a1".to_vec()));
    world.wait(31);
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.locally_trashed(), vec!["docs/a.txt".to_owned()]);
}

/// 1001 disappearances in one cycle: the run waits for confirmation (mass-deletion guard); once
/// confirmed, all of them go to the local trash.
#[test]
fn a_thousand_and_one_disappearances_in_one_cycle_wait_for_confirmation() {
    let mut world = base();
    for index in 0..1001 {
        world.remote_write(&format!("many/m{index:03}"), &format!("m{index}"));
    }
    world.settle("many");
    for index in 0..1001 {
        let link = world.link(&format!("many/m{index:03}"));
        assert!(world.drive().trash_link(&link));
    }
    let run = world.run_with(&mut Uninterrupted, DeletionAllowance::AskFirst);
    assert!(
        matches!(run.outcome, Ok(Outcome::WaitingForConfirmation(_))),
        "{:?}",
        run.outcome
    );
    assert!(world.locally_trashed().is_empty());
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(world.locally_trashed().len(), 1001);
}

/// A volume or root that differs from the recorded one stops the run before the mirror is touched.
#[test]
fn another_volume_or_a_trashed_root_stops_everything_before_the_mirror_is_touched() {
    let mut world = base();
    let cursor = world.cursor();
    world.remote_write("new.txt", "new");
    world.drive().set_volume("another-volume");
    let run = world.run();
    assert!(
        matches!(
            run.outcome,
            Ok(Outcome::Stopped(RootProblem::RemoteVolumeChanged))
        ),
        "{:?}",
        run.outcome
    );
    assert_eq!(world.cursor(), cursor);
    assert!(world.dirty().is_empty());
    world.drive().set_volume(MEMORY_VOLUME);
    world.drive().set_root_status(RemoteRootStatus::Trashed);
    let run = world.run();
    assert!(
        matches!(
            run.outcome,
            Ok(Outcome::Stopped(RootProblem::RemoteRootTrashed))
        ),
        "{:?}",
        run.outcome
    );
    assert_eq!(world.cursor(), cursor);
    assert!(world.content("new.txt").is_none());
}

/// A folder creation whose event arrives before the server's answer: the link id is adopted, with no
/// duplicate.
#[test]
fn a_folder_creation_whose_event_comes_before_its_answer_is_adopted() {
    let mut world = base();
    world.local.create_folder(&path("made-here")).unwrap();
    world.drive().lose_next_answer();
    let run = world.run();
    assert!(!run.up_to_date());
    let run = world.run();
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert_eq!(world.local_tree(), world.remote_tree());
    let made: Vec<_> = world
        .remote
        .drive
        .nodes()
        .values()
        .filter(|node| node.name.starts_with("made-here"))
        .collect();
    assert_eq!(made.len(), 1);
}

#[test]
fn duplicated_and_reversed_pages_change_nothing_more() {
    let mut world = base();
    world.drive().set_repetition(Repetition::Twice);
    world.drive().set_page_order(PageOrder::Reversed);
    world.remote_write("docs/new.txt", "new");
    let b = world.link("b.txt");
    let x = world.link("x");
    assert!(world.drive().move_link(&b, &x, "b2.txt"));
    let run = world.run();
    assert!(run.up_to_date());
    assert_eq!(run.effects().len(), 2, "{:?}", run.effects());
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(world.presence(&b), Some(MirrorPresence::Active));
    let _ = RemoteGone::Trashed;
}

// The daemon's options.

fn daemon_options(settling: &[&str]) -> SyncOptions {
    SyncOptions {
        deletions: DeletionAllowance::AskFirst,
        retries: Retries::WhenDue,
        settling: settling.iter().map(|at| path(at)).collect::<HashSet<_>>(),
    }
}

#[test]
fn the_daemon_tries_a_failed_action_again_only_once_its_delay_is_over() {
    let mut world = base();
    world.local_write("new.txt", "new");
    world.drive().fail_next_write();
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(
        run.problems()
            .iter()
            .any(|problem| matches!(problem, Problem::Failed { path, .. } if path == "new.txt")),
        "{:?}",
        run.reports
    );
    // Not due yet (a minute after the first failure): skipped, nothing reported again.
    world.wait(30);
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(matches!(run.outcome, Ok(Outcome::Incomplete)));
    assert!(run.effects().is_empty(), "{:?}", run.reports);
    assert!(!world.remote_tree().contains_key("new.txt"));
    // `sync --once` does not wait: the user asked now.
    let mut once = base();
    once.local_write("new.txt", "new");
    once.drive().fail_next_write();
    let _ = once.run();
    assert!(once.run().up_to_date());
    // Due: tried again, and done.
    world.wait(31);
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(
        matches!(run.outcome, Ok(Outcome::UpToDate)),
        "{:?}",
        run.reports
    );
    assert_eq!(run.effects(), [&Effect::Uploaded(path("new.txt"))]);
}

/// A failure is about its subject: once the subject is gone (a row forgotten, a new file deleted
/// before it could be uploaded), its retry entry goes too, or it would stay forever.
#[test]
fn the_failures_of_a_subject_that_is_gone_are_forgotten() {
    let mut world = base();
    // A row: its new version fails, then it is deleted on both sides and forgotten.
    world.local_write("b.txt", "b2");
    world.drive().fail_next_write();
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(
        matches!(run.outcome, Ok(Outcome::Incomplete)),
        "{:?}",
        run.reports
    );
    assert_eq!(world.db().load_failures().unwrap().len(), 1);
    let b = world.link("b.txt");
    assert!(world.local.remove(&path("b.txt")));
    assert!(world.drive().trash_link(&b));
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert!(world.db().load_failures().unwrap().is_empty());

    // A new file: its upload fails, then it is deleted here.
    world.local_write("new.txt", "new");
    world.drive().fail_next_write();
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(
        matches!(run.outcome, Ok(Outcome::Incomplete)),
        "{:?}",
        run.reports
    );
    assert_eq!(world.db().load_failures().unwrap().len(), 1);
    assert!(world.local.remove(&path("new.txt")));
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(run.up_to_date(), "{:?}", run.reports);
    assert!(world.db().load_failures().unwrap().is_empty());
}

type Scenario = (&'static str, fn(&mut World), fn(&mut Tree));

/// Proton stops answering during a write: the run stops as the daemon's `Offline` (not an
/// `Error`), with no failure recorded (no retry delay) and no intent left open; the next run of
/// the same process — no startup recovery in between — finds what the write did, or does it, once.
#[test]
fn a_write_proton_does_not_answer_stops_the_run_offline_and_the_next_run_converges() {
    let scenarios: [Scenario; 6] = [
        (
            "a new folder (done, its answer lost)",
            |world| {
                world.local.create_folder(&path("made-here")).unwrap();
                world.local_write("made-here/f.txt", "f");
            },
            |tree| {
                tree.insert("made-here".to_owned(), None);
                tree.insert("made-here/f.txt".to_owned(), Some(b"f".to_vec()));
            },
        ),
        (
            "a new file (stopped before its commit)",
            |world| world.local_write("new.txt", "new"),
            |tree| {
                tree.insert("new.txt".to_owned(), Some(b"new".to_vec()));
            },
        ),
        (
            "a new version (stopped before its commit)",
            |world| world.local_write("b.txt", "b2"),
            |tree| {
                tree.insert("b.txt".to_owned(), Some(b"b2".to_vec()));
            },
        ),
        (
            "a download",
            |world| {
                world.remote_write("docs/remote.txt", "r");
            },
            |tree| {
                tree.insert("docs/remote.txt".to_owned(), Some(b"r".to_vec()));
            },
        ),
        (
            "a move (done, its answer lost)",
            |world| assert!(world.local.rename(&path("b.txt"), &path("x/b2.txt"))),
            |tree| {
                let moved = tree.remove("b.txt").unwrap();
                tree.insert("x/b2.txt".to_owned(), moved);
            },
        ),
        (
            "a trash (done, its answer lost)",
            |world| assert!(world.local.remove(&path("docs/a.txt"))),
            |tree| {
                tree.remove("docs/a.txt");
            },
        ),
    ];
    for (what, change, expected) in scenarios {
        let mut world = base();
        let mut tree = world.remote_tree();
        expected(&mut tree);
        change(&mut world);
        world.drive().cut_off_next_write();
        let run = world.run_in_process();
        assert!(
            matches!(run.outcome, Err(SyncError::Unreachable(_))),
            "{what}: {:?}",
            run.outcome
        );
        assert!(world.db().load_failures().unwrap().is_empty(), "{what}");
        assert!(world.db().load_intents().unwrap().is_empty(), "{what}");
        let run = world.run_in_process();
        assert!(run.up_to_date(), "{what}: {:?}", run.reports);
        assert_eq!(world.remote_tree(), tree, "{what}");
        assert_eq!(world.local_tree(), tree, "{what}");
        assert!(world.local.trashed().is_empty(), "{what}");
        let trashed: Vec<&str> = world
            .remote
            .drive
            .nodes()
            .values()
            .filter(|node| node.trashed)
            .map(|node| node.name.as_str())
            .collect();
        let expected_trash: &[&str] = if what.starts_with("a trash") {
            &["a.txt"]
        } else {
            &[]
        };
        assert_eq!(trashed, expected_trash, "{what}");
    }
}

#[test]
fn a_file_still_being_written_is_not_uploaded_and_the_rest_is() {
    let mut world = base();
    world.local_write("growing.log", "first lines");
    world.local_write("quiet.txt", "done");
    let run = world.run_options(&mut Uninterrupted, daemon_options(&["growing.log"]));
    assert!(matches!(run.outcome, Ok(Outcome::Incomplete)));
    assert_eq!(run.effects(), [&Effect::Uploaded(path("quiet.txt"))]);
    assert!(run.problems().is_empty(), "{:?}", run.reports);
    assert!(!world.remote_tree().contains_key("growing.log"));
    // An edit of a synced file waits the same way.
    world.local_write("quiet.txt", "edited");
    let run = world.run_options(
        &mut Uninterrupted,
        daemon_options(&["growing.log", "quiet.txt"]),
    );
    assert!(run.effects().is_empty(), "{:?}", run.reports);
    let run = world.run_options(&mut Uninterrupted, daemon_options(&[]));
    assert!(
        matches!(run.outcome, Ok(Outcome::UpToDate)),
        "{:?}",
        run.reports
    );
    assert_eq!(world.local_tree(), world.remote_tree());
}

#[test]
fn a_daemon_that_never_waits_still_ends_a_renewal_once_the_read_delay_is_over() {
    let mut world = base();
    world.drive().set_read_lag(0, DelaySeconds(3));
    world.drive().without_events(|drive| {
        let root = drive.root().clone();
        drive.write_file_in(&root, "new.txt", b"new").unwrap();
    });
    world.drive().forget_cursors();
    // Nothing is read before the read delay after the cursor was put in place: the run leaves
    // the renewal for later instead of waiting.
    let first = world.run_without_waiting();
    assert!(!first.up_to_date(), "{:?}", first.reports);
    assert_eq!(world.mode(), RemoteMode::Resync);
    // A second at a time, as the daemon's timer would: the floor stays where the cursor was
    // put (counted from each run instead, it would never be passed).
    let mut runs = 0;
    while world.mode() != RemoteMode::Steady {
        runs += 1;
        assert!(runs <= 5, "the renewal never ends");
        world.wait(1);
        let _ = world.run_without_waiting();
    }
    assert!(world.run_without_waiting().up_to_date());
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(world.content("new.txt"), Some(b"new".to_vec()));
}
