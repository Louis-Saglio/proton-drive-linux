//! Selective sync through the orchestrator (`DEVELOPER_GUIDE` § Selective sync): `exclude add`,
//! `list`, `remove` on the real state database, with the in-memory ports; the refusal of a
//! folder not entirely synced; a stop between the two steps of `add`, then the startup; and the
//! runs that follow, which never trash, download nor upload anything of an excluded folder.

#![cfg(test)]

use std::path::PathBuf;

use pdrive::local::memory::{MemoryFs, MemoryNode};
use pdrive::remote::memory::{MEMORY_VOLUME, MemoryDrive, RemoteContent};
use pdrive::state::{
    AuditCause, AuditEntry, AuditEvent, ExclusionStage, Settings, StateDb, StateReader, UnixSeconds,
};
use pdrive::sync::exclusion::{self, AddError, Added};
use pdrive::sync::{
    Boundary, Clock, Effect, Interrupt, Now, Outcome, Problem, Proceed, Report, SyncOptions,
    Uninterrupted, recover, sync_once,
};
use pdrive_engine::exclusion::{NotExcludable, Pending};
use pdrive_engine::guards::{DeletionAllowance, LocalRootRecord, RemoteRootRecord, RootMarker};
use pdrive_engine::{ConflictTime, DeviceName, LocalPath, NodeName, UnsyncableReason, VolumeId};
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

    fn wait_until(&mut self, _at: UnixSeconds) {}
}

/// Stops (as a crash would) at the first boundary of this kind.
struct StopAt(Boundary);

impl Interrupt for StopAt {
    fn at(&mut self, boundary: Boundary) -> Proceed {
        if boundary == self.0 {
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

type Tree = std::collections::BTreeMap<String, Option<Vec<u8>>>;

struct World {
    local: MemoryFs,
    remote: MemoryDrive,
    state: tempfile::TempDir,
    settings: Settings,
}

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

    fn db(&self) -> StateDb {
        StateDb::open(self.state.path()).unwrap()
    }

    fn audit(&self) -> Vec<AuditEntry> {
        StateReader::open(self.state.path())
            .unwrap()
            .load_audit()
            .unwrap()
    }

    /// One process: open the database, recover, sync.
    fn run(&mut self) -> (Outcome, Vec<Report>) {
        let mut db = self.db();
        let mut reports = Vec::new();
        let mut sink = |report: Report| reports.push(report);
        let recovery = recover(&mut db, &mut self.local, FixedClock.now(), &mut sink).unwrap();
        let outcome = sync_once(
            &mut db,
            &self.settings,
            &mut self.local,
            &mut self.remote,
            SyncOptions::once(DeletionAllowance::AskFirst),
            &recovery,
            &mut FixedClock,
            &mut Uninterrupted,
            &mut sink,
        )
        .unwrap();
        (outcome, reports)
    }

    /// Runs until up to date.
    fn settle(&mut self) {
        for _ in 0..4 {
            if self.run().0 == Outcome::UpToDate {
                return;
            }
        }
        panic!("not up to date after 4 runs");
    }

    /// `pdrive exclude add`, in a process of its own (as the command does without a daemon).
    fn exclude(&mut self, at: &str, interrupt: &mut dyn Interrupt) -> Result<Added, AddError> {
        let mut db = self.db();
        exclusion::resume(&mut db, &mut self.local, FixedClock.now(), &mut |_| {}).unwrap();
        exclusion::add(
            &mut db,
            &self.settings,
            &mut self.local,
            &path(at),
            FixedClock.now(),
            interrupt,
        )
    }

    fn listed(&self) -> Vec<String> {
        exclusion::list(&self.db(), &self.settings)
            .unwrap()
            .into_iter()
            .map(|listed| listed.path.to_string())
            .collect()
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

    /// Nothing was ever moved to Proton Drive's trash.
    fn assert_nothing_trashed_remotely(&self) {
        let trashed: Vec<&str> = self
            .remote
            .nodes()
            .values()
            .filter(|node| node.trashed)
            .map(|node| node.name.as_str())
            .collect();
        assert!(trashed.is_empty(), "trashed in Proton Drive: {trashed:?}");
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

fn base() -> World {
    let mut world = World::new();
    world.local_write("docs/a.txt", "a1");
    world.local_write("docs/sub/c.txt", "c1");
    world.local_write("b.txt", "b1");
    world.settle();
    assert_eq!(world.local_tree(), world.remote_tree());
    world
}

fn only(entries: &[(&str, Option<&str>)]) -> Tree {
    entries
        .iter()
        .map(|(path, content)| {
            (
                (*path).to_owned(),
                content.map(|content| content.as_bytes().to_vec()),
            )
        })
        .collect()
}

#[test]
fn add_list_remove() {
    let mut world = base();
    assert!(world.listed().is_empty());
    let remote_before = world.remote_tree();

    let added = world.exclude("docs", &mut Uninterrupted).unwrap();
    let Added::Excluded {
        trashed_as: Some(trashed_as),
        ..
    } = added
    else {
        panic!("{added:?}");
    };
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.local_tree(), only(&[("b.txt", Some("b1"))]));
    // In the XDG trash, everything in it.
    let trashed = &world.local.trashed()[0];
    assert_eq!(trashed.original, path("docs"));
    assert_eq!(trashed.trashed_as, trashed_as);
    assert_eq!(trashed.nodes.len(), 4);
    let db = world.db();
    let audit = world.audit();
    assert!(audit.iter().any(|entry| entry.cause == AuditCause::Excluded
        && entry.event
            == AuditEvent::TrashedLocally {
                trashed_as: trashed_as.clone()
            }));
    assert_eq!(
        db.load_synced().unwrap().len(),
        1,
        "the rows of docs are forgotten"
    );
    assert_eq!(
        db.load_exclusions().unwrap()[0].stage,
        ExclusionStage::Active
    );
    drop(db);

    // The runs that follow do nothing with it, whatever happens to it in Proton Drive.
    assert_eq!(world.run().0, Outcome::UpToDate);
    world.remote_write("docs/a.txt", "a2");
    world.remote_write("docs/new/n.txt", "n1");
    world.settle();
    assert_eq!(world.local_tree(), only(&[("b.txt", Some("b1"))]));
    world.assert_nothing_trashed_remotely();
    assert_eq!(world.remote_tree().len(), remote_before.len() + 2);

    // An excluded folder is excluded already.
    assert!(matches!(
        world.exclude("docs", &mut Uninterrupted),
        Ok(Added::AlreadyExcluded)
    ));
    assert!(matches!(
        world.exclude("docs/sub", &mut Uninterrupted),
        Ok(Added::AlreadyExcluded)
    ));

    // Included again: downloaded, as it is in Proton Drive now.
    let mut db = world.db();
    assert_eq!(
        exclusion::remove(&mut db, &world.settings, &path("docs"))
            .unwrap()
            .to_string(),
        "docs"
    );
    assert!(matches!(
        exclusion::remove(&mut db, &world.settings, &path("docs")),
        Err(exclusion::RemoveError::NotExcluded(_))
    ));
    drop(db);
    assert!(world.listed().is_empty());
    world.settle();
    assert_eq!(world.local_tree(), world.remote_tree());
    assert_eq!(
        world.local_tree()["docs/a.txt"].as_deref(),
        Some(&b"a2"[..])
    );
    world.assert_nothing_trashed_remotely();
}

#[test]
fn a_folder_with_a_file_not_uploaded_is_refused_and_nothing_is_removed() {
    let mut world = base();
    world.local_write("docs/sub/new.txt", "not uploaded yet");
    let local_before = world.local_tree();
    let refused = world.exclude("docs", &mut Uninterrupted).unwrap_err();
    let AddError::Refused(refusal) = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!(
        refusal.reason,
        NotExcludable::NotSynced(pdrive_engine::exclusion::NotSynced {
            path: Some(path("docs/sub/new.txt")),
            pending: Pending::NotInProtonDrive,
        })
    );
    assert_eq!(
        refused.to_string(),
        "cannot exclude docs: docs/sub/new.txt is not in Proton Drive yet; nothing was changed \
         (try again once it is synced)"
    );
    assert_eq!(world.local_tree(), local_before);
    assert!(world.local.trashed().is_empty());
    assert!(world.db().load_exclusions().unwrap().is_empty());
    // Once synced, it can be.
    world.settle();
    world.exclude("docs", &mut Uninterrupted).unwrap();
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/sub/new.txt"));
}

#[test]
fn a_file_or_nothing_cannot_be_excluded() {
    let mut world = base();
    assert!(matches!(
        world.exclude("b.txt", &mut Uninterrupted),
        Err(AddError::Refused(refusal)) if refusal.reason == NotExcludable::NotAFolder
    ));
    assert!(matches!(
        world.exclude("nowhere", &mut Uninterrupted),
        Err(AddError::Refused(refusal)) if refusal.reason == NotExcludable::NotFound
    ));
}

#[test]
fn a_folder_only_in_proton_drive_is_excluded_before_it_is_downloaded() {
    let mut world = base();
    world.remote_write("big/huge.iso", "h");
    // Seen by the mirror, not downloaded yet: a run stopped before its first action.
    let mut db = world.db();
    let stopped = sync_once(
        &mut db,
        &world.settings,
        &mut world.local,
        &mut world.remote,
        SyncOptions::once(DeletionAllowance::AskFirst),
        &pdrive::sync::Recovery::default(),
        &mut FixedClock,
        &mut StopAt(Boundary::BeforeIntent),
        &mut |_| {},
    );
    assert!(matches!(stopped, Err(pdrive::sync::SyncError::Interrupted)));
    drop(db);
    assert!(!world.local_tree().contains_key("big"));
    assert!(matches!(
        world.exclude("big", &mut Uninterrupted),
        Ok(Added::Excluded {
            trashed_as: None,
            ..
        })
    ));
    world.settle();
    assert!(!world.local_tree().contains_key("big"));
    assert!(world.remote_tree().contains_key("big/huge.iso"));
}

#[test]
fn a_local_folder_where_an_excluded_one_is_is_neither_uploaded_nor_deleted() {
    let mut world = base();
    world.exclude("docs", &mut Uninterrupted).unwrap();
    world.local_write("docs/mine.txt", "mine");
    let remote_before = world.remote_tree();
    let (outcome, reports) = world.run();
    assert_eq!(outcome, Outcome::Incomplete);
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Problem(Problem::Unsyncable {
                path,
                reason: UnsyncableReason::SelectiveSyncConflict,
            }) if path == "docs"
        )),
        "{reports:?}"
    );
    assert_eq!(world.remote_tree(), remote_before);
    assert_eq!(
        world.local_tree()["docs/mine.txt"].as_deref(),
        Some(&b"mine"[..])
    );
    // Included again: merged.
    exclusion::remove(&mut world.db(), &world.settings, &path("docs")).unwrap();
    world.settle();
    assert_eq!(world.local_tree(), world.remote_tree());
    assert!(world.remote_tree().contains_key("docs/mine.txt"));
    assert!(world.remote_tree().contains_key("docs/sub/c.txt"));
    world.assert_nothing_trashed_remotely();
}

#[test]
fn stopped_before_the_trash_the_exclusion_is_finished_at_startup() {
    let mut world = base();
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::BeforeEffect)),
        Err(AddError::Interrupted)
    ));
    // Recorded, nothing removed yet, the rows kept; not an exclusion the engine sees yet.
    let db = world.db();
    assert_eq!(
        db.load_exclusions().unwrap()[0].stage,
        ExclusionStage::RemovingLocal
    );
    assert_eq!(db.load_synced().unwrap().len(), 5);
    drop(db);
    assert!(world.listed().is_empty());
    assert!(world.local_tree().contains_key("docs/a.txt"));

    let (outcome, reports) = world.run();
    assert_eq!(outcome, Outcome::UpToDate);
    assert!(reports.iter().any(|report| matches!(
        report,
        Report::Done(Effect::Excluded {
            trashed_as: Some(_),
            ..
        })
    )));
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.local_tree(), only(&[("b.txt", Some("b1"))]));
    assert_eq!(world.db().load_synced().unwrap().len(), 1);
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/sub/c.txt"));
}

#[test]
fn stopped_after_the_trash_the_exclusion_is_finished_at_startup() {
    let mut world = base();
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::AfterEffect)),
        Err(AddError::Interrupted)
    ));
    // In the trash, but the rows still there: without the exclusion, the next run would see a
    // local deletion and trash it in Proton Drive (bug B197 of the community client).
    assert_eq!(world.local_tree(), only(&[("b.txt", Some("b1"))]));
    assert_eq!(world.db().load_synced().unwrap().len(), 5);

    let (outcome, reports) = world.run();
    assert_eq!(outcome, Outcome::UpToDate, "{reports:?}");
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.db().load_synced().unwrap().len(), 1);
    assert_eq!(world.local.trashed().len(), 1);
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/a.txt"));
}

#[test]
fn stopped_halfway_then_changed_the_exclusion_is_given_up_and_the_change_synced() {
    let mut world = base();
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::BeforeEffect)),
        Err(AddError::Interrupted)
    ));
    world.local_write("docs/sub/late.txt", "written meanwhile");
    let (_, reports) = world.run();
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Problem(Problem::NotExcluded { path, .. }) if path == "docs"
        )),
        "{reports:?}"
    );
    world.settle();
    assert!(world.listed().is_empty());
    assert!(world.db().load_exclusions().unwrap().is_empty());
    assert!(world.local.trashed().is_empty());
    assert_eq!(world.local_tree(), world.remote_tree());
    assert!(world.remote_tree().contains_key("docs/sub/late.txt"));
}

#[test]
fn stopped_after_the_transaction_nothing_is_left_to_do() {
    let mut world = base();
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::AfterTransaction)),
        Err(AddError::Interrupted)
    ));
    assert_eq!(world.listed(), ["docs"]);
    let (outcome, reports) = world.run();
    assert_eq!(outcome, Outcome::UpToDate);
    assert!(
        !reports
            .iter()
            .any(|report| matches!(report, Report::Done(_))),
        "{reports:?}"
    );
    world.assert_nothing_trashed_remotely();
}

#[test]
fn a_file_moved_into_an_excluded_folder_elsewhere_leaves_the_disk_and_stays_in_proton_drive() {
    let mut world = base();
    world.exclude("docs", &mut Uninterrupted).unwrap();
    assert!(world.remote.move_at(&["b.txt"], &["docs", "b.txt"]));
    let (_, reports) = world.run();
    let said: Vec<String> = reports
        .iter()
        .filter_map(|report| match report {
            Report::Done(effect) => Some(effect.to_string()),
            Report::Problem(_) | Report::Pending(_) => None,
        })
        .collect();
    assert_eq!(
        said,
        [
            "Moved to the trash: b.txt (moved in Proton Drive into a folder excluded from the \
          sync, where it stays)"
        ]
    );
    let audit = world.audit();
    assert_eq!(audit.last().unwrap().cause, AuditCause::Excluded);
    world.settle();
    assert!(world.local_tree().is_empty());
    assert!(world.remote_tree().contains_key("docs/b.txt"));
    world.assert_nothing_trashed_remotely();
    assert!(
        world
            .local
            .trashed()
            .iter()
            .any(|trashed| trashed.original == path("b.txt"))
    );
    // The mirror still knows it: included again, the folder comes back with it (a bug found by
    // the rehearsal of the real trial: the row's mirror line went with the row).
    exclusion::remove(&mut world.db(), &world.settings, &path("docs")).unwrap();
    world.settle();
    assert_eq!(
        world.local_tree()["docs/b.txt"].as_deref(),
        Some(&b"b1"[..])
    );
    assert_eq!(world.local_tree(), world.remote_tree());
}

/// A trash that moves the folder, then fails (an `fsync` after the rename): the folder is gone
/// from the disk all the same. Giving up would keep its rows, and the next run would read their
/// absence as a local deletion and trash the folder in Proton Drive.
#[test]
fn a_trash_that_fails_after_its_move_still_completes_the_exclusion() {
    let mut world = base();
    world.local.fail_after_next_trash();
    let added = world.exclude("docs", &mut Uninterrupted).unwrap();
    assert_eq!(
        added,
        Added::Excluded {
            path: path("docs"),
            trashed_as: None,
        }
    );
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.local_tree(), only(&[("b.txt", Some("b1"))]));
    assert_eq!(world.db().load_synced().unwrap().len(), 1);
    let (outcome, _) = world.run();
    assert_eq!(outcome, Outcome::UpToDate);
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/sub/c.txt"));
}

#[test]
fn a_trash_that_fails_after_its_move_at_startup_still_completes_the_exclusion() {
    let mut world = base();
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::BeforeEffect)),
        Err(AddError::Interrupted)
    ));
    world.local.fail_after_next_trash();
    let (outcome, reports) = world.run();
    assert_eq!(outcome, Outcome::UpToDate, "{reports:?}");
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Done(Effect::Excluded {
                trashed_as: None,
                ..
            })
        )),
        "{reports:?}"
    );
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.db().load_synced().unwrap().len(), 1);
    world.settle();
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/sub/c.txt"));
}

/// `pdrive exclude add` in the daemon, whose trash failed and whose folder could not be looked at
/// again, leaves the exclusion halfway after the daemon's startup recovery: the next run settles
/// it before it plans anything, and never reads the folder gone from the disk as a deletion to
/// carry to Proton Drive (even with deletions confirmed).
#[test]
fn a_run_settles_an_exclusion_left_halfway_before_it_plans_anything() {
    let mut world = base();
    // In the trash, the rows kept, the exclusion `removing_local`: what a trash that moved the
    // folder, then failed, leaves when the folder cannot be scanned again.
    assert!(matches!(
        world.exclude("docs", &mut StopAt(Boundary::AfterEffect)),
        Err(AddError::Interrupted)
    ));
    let mut db = world.db();
    let mut reports = Vec::new();
    let outcome = sync_once(
        &mut db,
        &world.settings,
        &mut world.local,
        &mut world.remote,
        SyncOptions::once(DeletionAllowance::Confirmed),
        // The startup's recovery was done before the exclusion: nothing left for this run.
        &pdrive::sync::Recovery::default(),
        &mut FixedClock,
        &mut Uninterrupted,
        &mut |report| reports.push(report),
    )
    .unwrap();
    drop(db);

    assert_eq!(outcome, Outcome::UpToDate, "{reports:?}");
    world.assert_nothing_trashed_remotely();
    assert!(world.remote_tree().contains_key("docs/sub/c.txt"));
    assert_eq!(world.listed(), ["docs"]);
    assert_eq!(world.db().load_synced().unwrap().len(), 1);
}

#[test]
fn reset_keeps_the_exclusions() {
    let mut world = base();
    world.exclude("docs", &mut Uninterrupted).unwrap();
    let mut db = world.db();
    let transaction = db.begin().unwrap();
    transaction.forget_sync().unwrap();
    transaction.commit().unwrap();
    drop(db);
    assert_eq!(world.listed(), ["docs"]);
    world.settle();
    assert!(!world.local_tree().contains_key("docs"));
    world.assert_nothing_trashed_remotely();
}
