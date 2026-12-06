//! The state database: every table round-trips, a transaction that is not committed
//! writes nothing, a second instance is refused by the lock, and a database pdrive cannot use is
//! refused without being touched.

#![cfg(test)]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use pdrive::state::{
    AUDIT_RETENTION_SECONDS, AuditCause, AuditEntry, AuditEvent, Authenticity, ConflictCopyIntent,
    DATABASE_FILE, EventCursor, Generation, Intent, IntentKind, MirrorFile, MirrorKind, MirrorName,
    MirrorNode, MirrorPresence, OpenStateError, RecordAuditError, RecordedLocal, RetrySubject,
    SCHEMA_VERSION, Settings, StateDb, UnixSeconds, VacantSide, VolumeState, remote_observation,
};
use pdrive_engine::guards::{LocalRootRecord, RemoteMode, RemoteRootRecord, RootMarker};
use pdrive_engine::remote_decision::{DirtyLine, DirtyReason, ScanDepth};
use pdrive_engine::{
    Completeness, ContentSignature, DeviceName, FileSize, LinkId, LocalFileBinding, LocalFileState,
    LocalFolderBinding, LocalInode, LocalPath, ModificationTime, NameDefect, NodeName,
    RemoteBinding, RemoteFile, RemoteGone, RemoteKind, RemoteName, RevisionId, Sha1Digest,
    SyncedFile, SyncedId, SyncedKind, SyncedNode, SyncedParent, UnknownReason, VolumeId,
};
use pdrive_proton::drive::DisplayPath;
use pdrive_proton::ids::ShareId;

fn name(text: &str) -> NodeName {
    NodeName::new(text.to_owned()).unwrap()
}

fn link(text: &str) -> LinkId {
    LinkId(format!("{text}==").into())
}

fn revision(text: &str) -> RevisionId {
    RevisionId(format!("{text}==").into())
}

fn path(components: &[&str]) -> LocalPath {
    LocalPath::new(components.iter().map(|component| name(component)).collect()).unwrap()
}

fn bound(inode: u64, size: u64, seconds: i64, nanoseconds: u32) -> LocalFileBinding {
    LocalFileBinding::Bound(LocalFileState {
        identity: LocalInode(inode),
        signature: ContentSignature {
            size: FileSize(size),
            modified: ModificationTime::new(seconds, nanoseconds).unwrap(),
        },
    })
}

fn file(local: LocalFileBinding, digest: u8, revision_name: &str) -> SyncedKind {
    SyncedKind::File(SyncedFile {
        local,
        sha1: Sha1Digest([digest; 20]),
        revision: revision(revision_name),
    })
}

fn sorted(mut nodes: Vec<SyncedNode>) -> Vec<SyncedNode> {
    nodes.sort_by_key(|node| node.id);
    nodes
}

fn settings() -> Settings {
    Settings {
        // Not UTF-8: a Linux path is bytes, and is stored as such.
        local_root: <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(
            b"/home/l/Proton\xffDrive".to_vec(),
        )
        .into(),
        local_root_record: LocalRootRecord {
            identity: LocalInode(1 << 63),
            marker: RootMarker("0123456789abcdef0123456789abcdef".to_owned()),
        },
        remote_root: RemoteRootRecord {
            volume: VolumeId("volume==".to_owned()),
            link: link("tests"),
        },
        share: ShareId::new("share==".to_owned()).unwrap(),
        remote_display_path: DisplayPath::parse("/proton-drive-linux-tests").unwrap(),
        device: DeviceName::new("laptop".to_owned()).unwrap(),
    }
}

fn mirror() -> Vec<MirrorNode> {
    let node = |link_name: &str, parent: &str, name, kind, presence| MirrorNode {
        link: link(link_name),
        parent: link(parent),
        name,
        kind,
        presence,
        seen_generation: Generation(7),
        authenticity: Authenticity::Verified,
    };
    vec![
        node(
            "a-folder",
            "root",
            MirrorName::Decrypted("Documents".to_owned()),
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Active,
        ),
        node(
            "b-folder-unknown",
            "a-folder",
            MirrorName::Decrypted("Photos".to_owned()),
            MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                "listing interrupted".to_owned(),
            ))),
            MirrorPresence::Active,
        ),
        node(
            "c-file",
            "a-folder",
            MirrorName::Decrypted("report.pdf".to_owned()),
            MirrorKind::File(MirrorFile {
                revision: revision("r2"),
                previous_revision: Some(revision("r1")),
                size: Some(FileSize(u64::MAX)),
                sha1: Some(Sha1Digest([9; 20])),
            }),
            MirrorPresence::Active,
        ),
        // A revision without extended attributes (seen on the real account): nothing known.
        node(
            "d-file-bare",
            "root",
            MirrorName::Decrypted("old.bin".to_owned()),
            MirrorKind::File(MirrorFile {
                revision: revision("r9"),
                previous_revision: None,
                size: None,
                sha1: None,
            }),
            MirrorPresence::Active,
        ),
        node(
            "e-undecryptable",
            "root",
            MirrorName::Undecryptable,
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Active,
        ),
        // Decrypted, but Linux cannot hold it: kept as the server gave it.
        node(
            "f-unsyncable",
            "root",
            MirrorName::Decrypted("a/b\0".to_owned()),
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Active,
        ),
        node(
            "g-trashed",
            "root",
            MirrorName::Decrypted("gone".to_owned()),
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Gone(RemoteGone::Trashed),
        ),
        node(
            "h-left",
            "a-folder",
            MirrorName::Decrypted("moved away".to_owned()),
            MirrorKind::File(MirrorFile {
                revision: revision("r3"),
                previous_revision: None,
                size: Some(FileSize(3)),
                sha1: None,
            }),
            MirrorPresence::Gone(RemoteGone::LeftScope),
        ),
        node(
            "i-absent",
            "root",
            MirrorName::Decrypted("vanished".to_owned()),
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Gone(RemoteGone::ConfirmedAbsent),
        ),
        node(
            "j-pending",
            "root",
            MirrorName::Decrypted("unsure".to_owned()),
            MirrorKind::Folder(Completeness::Complete),
            MirrorPresence::Pending,
        ),
    ]
}

fn intents() -> Vec<Intent> {
    vec![
        Intent {
            kind: IntentKind::Upload,
            local: vec![path(&["a", "b.txt"])],
            remote: vec![link("a-folder")],
        },
        Intent {
            kind: IntentKind::RenameLocalToConflictCopy(ConflictCopyIntent {
                copy: path(&["a", "b (conflicted copy laptop 2026-11-28 143005).txt"]),
                identity: LocalInode(u64::MAX),
                sets_aside: Some(SyncedId(12)),
            }),
            local: vec![
                path(&["a", "b.txt"]),
                path(&["a", "b (conflicted copy laptop 2026-11-28 143005).txt"]),
            ],
            remote: Vec::new(),
        },
        Intent {
            kind: IntentKind::RenameLocalToConflictCopy(ConflictCopyIntent {
                copy: path(&["c (conflicted copy laptop 2026-11-28 143005)"]),
                identity: LocalInode(4),
                sets_aside: None,
            }),
            local: vec![path(&["c"])],
            remote: vec![link("x"), link("y")],
        },
        Intent {
            kind: IntentKind::TrashRemote,
            local: Vec::new(),
            remote: vec![link("c-file")],
        },
    ]
}

fn file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

#[test]
fn a_new_database_is_private_durable_and_empty() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join("state").join("pdrive");
    let state = StateDb::open(&directory).unwrap();

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&directory), 0o700);
    assert_eq!(mode(&directory.join(DATABASE_FILE)), 0o600);
    assert_eq!(mode(&directory.join("lock")), 0o600);
    // SQLite's own files take the database's permissions: the journal holds names too.
    assert_eq!(mode(&directory.join(format!("{DATABASE_FILE}-wal"))), 0o600);
    assert_eq!(mode(&directory.join(format!("{DATABASE_FILE}-shm"))), 0o600);
    assert_eq!(state.path(), directory.join(DATABASE_FILE));

    assert_eq!(state.load_settings().unwrap(), None);
    assert!(state.load_synced().unwrap().is_empty());
    assert!(state.load_mirror().unwrap().is_empty());
    assert_eq!(state.load_volume_state().unwrap(), None);
    assert!(state.load_intents().unwrap().is_empty());
    drop(state);

    // Seen from another connection: WAL is persistent, and the schema is marked as pdrive's.
    let raw = rusqlite::Connection::open(directory.join(DATABASE_FILE)).unwrap();
    let pragma = |name: &str| -> String {
        raw.query_row(&format!("PRAGMA {name}"), [], |row| {
            row.get::<_, rusqlite::types::Value>(0)
        })
        .map(|value| match value {
            rusqlite::types::Value::Integer(number) => number.to_string(),
            rusqlite::types::Value::Text(text) => text,
            other => format!("{other:?}"),
        })
        .unwrap()
    };
    assert_eq!(pragma("journal_mode"), "wal");
    assert_eq!(pragma("user_version"), SCHEMA_VERSION.to_string());
    assert_eq!(pragma("application_id"), 0x7064_7276.to_string());
}

#[test]
fn every_table_round_trips_and_survives_a_reopening() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();

    let transaction = state.begin().unwrap();
    transaction.save_settings(&settings()).unwrap();
    let documents = transaction
        .insert_synced(
            SyncedParent::Root,
            &name("Documents"),
            &link("a-folder"),
            &SyncedKind::Folder {
                local: LocalFolderBinding::Bound(LocalInode(100)),
            },
        )
        .unwrap();
    let report = transaction
        .insert_synced(
            SyncedParent::Node(documents),
            &name("report.pdf"),
            &link("c-file"),
            &file(bound(u64::MAX, u64::MAX, -5, 999_999_999), 1, "r2"),
        )
        .unwrap();
    let set_aside = transaction
        .insert_synced(
            SyncedParent::Node(documents),
            &name("notes.txt"),
            &link("n-file"),
            &file(LocalFileBinding::SetAside, 2, "r7"),
        )
        .unwrap();
    let state_mirror = mirror();
    for node in &state_mirror {
        transaction.save_mirror_node(node).unwrap();
    }
    let volume = VolumeState {
        cursor: Some(EventCursor("event-1==".to_owned())),
        mode: RemoteMode::Steady,
        generation: Generation(7),
        renewed_at: UnixSeconds(1_800_000_000),
    };
    transaction.save_volume_state(&volume).unwrap();
    let recorded: Vec<_> = intents()
        .iter()
        .map(|intent| transaction.record_intent(intent).unwrap())
        .collect();
    transaction.commit().unwrap();

    let expected_synced = vec![
        SyncedNode {
            id: documents,
            parent: SyncedParent::Root,
            name: name("Documents"),
            remote: link("a-folder"),
            remote_binding: RemoteBinding::Bound,
            kind: SyncedKind::Folder {
                local: LocalFolderBinding::Bound(LocalInode(100)),
            },
        },
        SyncedNode {
            id: report,
            parent: SyncedParent::Node(documents),
            name: name("report.pdf"),
            remote: link("c-file"),
            remote_binding: RemoteBinding::Bound,
            kind: file(bound(u64::MAX, u64::MAX, -5, 999_999_999), 1, "r2"),
        },
        SyncedNode {
            id: set_aside,
            parent: SyncedParent::Node(documents),
            name: name("notes.txt"),
            remote: link("n-file"),
            remote_binding: RemoteBinding::Bound,
            kind: file(LocalFileBinding::SetAside, 2, "r7"),
        },
    ];
    let check = |state: &StateDb| {
        assert_eq!(state.load_settings().unwrap(), Some(settings()));
        assert_eq!(
            sorted(state.load_synced().unwrap().nodes().to_vec()),
            expected_synced
        );
        assert_eq!(state.load_mirror().unwrap(), state_mirror);
        assert_eq!(state.load_volume_state().unwrap(), Some(volume.clone()));
        let loaded = state.load_intents().unwrap();
        assert_eq!(
            loaded.iter().map(|intent| intent.id).collect::<Vec<_>>(),
            recorded
        );
        assert_eq!(
            loaded
                .into_iter()
                .map(|intent| intent.intent)
                .collect::<Vec<_>>(),
            intents()
        );
    };
    check(&state);
    drop(state);
    let state = StateDb::open(home.path()).unwrap();
    check(&state);
}

/// What the daemon compares with the disk at a path inotify reported: the local
/// side of each synced row along the path, down to the first component without one.
#[test]
fn the_local_side_is_read_along_a_path_down_to_the_first_missing_row() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let folder = LocalInode(1);
    let transaction = state.begin().unwrap();
    let a = transaction
        .insert_synced(
            SyncedParent::Root,
            &name("a"),
            &link("a"),
            &SyncedKind::Folder {
                local: LocalFolderBinding::Bound(folder),
            },
        )
        .unwrap();
    transaction
        .insert_synced(
            SyncedParent::Node(a),
            &name("f"),
            &link("f"),
            &file(bound(2, 10, 1_700_000_000, 5), 3, "rf"),
        )
        .unwrap();
    transaction
        .insert_synced(
            SyncedParent::Node(a),
            &name("set aside"),
            &link("s"),
            &file(LocalFileBinding::SetAside, 4, "rs"),
        )
        .unwrap();
    // Same name at the root: rows are found by their parent, not by their name alone.
    transaction
        .insert_synced(
            SyncedParent::Root,
            &name("f"),
            &link("f2"),
            &file(bound(9, 1, 1_700_000_000, 0), 5, "rf2"),
        )
        .unwrap();
    transaction.commit().unwrap();

    assert_eq!(
        state.recorded_along(&path(&["a", "f"])).unwrap(),
        [
            RecordedLocal::Folder(folder),
            RecordedLocal::File(bound(2, 10, 1_700_000_000, 5))
        ]
    );
    assert_eq!(
        state.recorded_along(&path(&["a", "set aside"])).unwrap(),
        [
            RecordedLocal::Folder(folder),
            RecordedLocal::File(LocalFileBinding::SetAside)
        ]
    );
    assert_eq!(
        state
            .recorded_along(&path(&["a", "new", "deeper"]))
            .unwrap(),
        [RecordedLocal::Folder(folder)]
    );
    assert_eq!(state.recorded_along(&path(&["new"])).unwrap(), []);
    assert_eq!(
        state.recorded_along(&path(&["f"])).unwrap(),
        [RecordedLocal::File(bound(9, 1, 1_700_000_000, 0))]
    );
}

/// The rows of a folder pdrive puts back, and of what comes back with it, are
/// marked vacant on that side with the intent; they load as such, the daemon sees a vacant
/// folder as news, and a rewrite of the row (the node recorded on both sides) clears the mark.
#[test]
fn rows_marked_vacant_load_as_such_until_rewritten() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let transaction = state.begin().unwrap();
    let folder = transaction
        .insert_synced(
            SyncedParent::Root,
            &name("a"),
            &link("a"),
            &SyncedKind::Folder {
                local: LocalFolderBinding::Bound(LocalInode(1)),
            },
        )
        .unwrap();
    let inside = transaction
        .insert_synced(
            SyncedParent::Node(folder),
            &name("f"),
            &link("f"),
            &file(bound(2, 10, 1_700_000_000, 5), 3, "rf"),
        )
        .unwrap();
    let remote = transaction
        .insert_synced(
            SyncedParent::Root,
            &name("g"),
            &link("g"),
            &file(bound(3, 10, 1_700_000_000, 5), 4, "rg"),
        )
        .unwrap();
    transaction.commit().unwrap();

    let transaction = state.begin().unwrap();
    transaction.mark_vacant(folder, VacantSide::Local).unwrap();
    transaction.mark_vacant(inside, VacantSide::Local).unwrap();
    transaction.mark_vacant(remote, VacantSide::Remote).unwrap();
    // A row gone since has nothing to put back.
    transaction
        .mark_vacant(SyncedId(999), VacantSide::Remote)
        .unwrap();
    transaction.commit().unwrap();

    let loaded = state.load_synced().unwrap();
    let row = |id| loaded.get(id).unwrap().clone();
    assert_eq!(
        row(folder).kind,
        SyncedKind::Folder {
            local: LocalFolderBinding::Vacant
        }
    );
    assert_eq!(row(folder).remote_binding, RemoteBinding::Bound);
    assert_eq!(row(inside).kind, file(LocalFileBinding::SetAside, 3, "rf"));
    assert_eq!(row(remote).remote_binding, RemoteBinding::Vacant);
    assert_eq!(
        row(remote).kind,
        file(bound(3, 10, 1_700_000_000, 5), 4, "rg")
    );
    assert_eq!(
        state.recorded_along(&path(&["a", "f"])).unwrap(),
        [
            RecordedLocal::VacantFolder,
            RecordedLocal::File(LocalFileBinding::SetAside)
        ]
    );

    let transaction = state.begin().unwrap();
    transaction
        .replace_synced(&SyncedNode {
            remote_binding: RemoteBinding::Bound,
            ..row(remote)
        })
        .unwrap();
    transaction.commit().unwrap();
    assert_eq!(
        state
            .load_synced()
            .unwrap()
            .get(remote)
            .unwrap()
            .remote_binding,
        RemoteBinding::Bound
    );
}

#[test]
fn rows_are_rewritten_deleted_and_never_reuse_an_id() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let folder = |inode| SyncedKind::Folder {
        local: LocalFolderBinding::Bound(LocalInode(inode)),
    };

    let transaction = state.begin().unwrap();
    let a = transaction
        .insert_synced(SyncedParent::Root, &name("a"), &link("a"), &folder(1))
        .unwrap();
    let b = transaction
        .insert_synced(
            SyncedParent::Node(a),
            &name("b"),
            &link("b"),
            &file(bound(2, 10, 1_700_000_000, 5), 3, "rb"),
        )
        .unwrap();
    transaction.commit().unwrap();

    // A download recorded: the file is a new inode with new content; then it moves to the root.
    let rewritten = SyncedNode {
        id: b,
        parent: SyncedParent::Root,
        name: name("b2"),
        remote: link("b"),
        remote_binding: RemoteBinding::Bound,
        kind: file(bound(20, 11, 1_700_000_001, 6), 4, "rb2"),
    };
    let transaction = state.begin().unwrap();
    transaction.replace_synced(&rewritten).unwrap();
    transaction.delete_synced(a).unwrap();
    assert!(transaction.delete_synced(a).is_err());
    assert!(
        transaction
            .replace_synced(&SyncedNode {
                id: SyncedId(999),
                ..rewritten.clone()
            })
            .is_err()
    );
    transaction.commit().unwrap();
    assert_eq!(state.load_synced().unwrap().nodes(), [rewritten]);

    let transaction = state.begin().unwrap();
    let c = transaction
        .insert_synced(SyncedParent::Root, &name("c"), &link("c"), &folder(3))
        .unwrap();
    transaction.commit().unwrap();
    assert!(c.0 > a.0 && c.0 > b.0, "{c:?} reuses an id");

    // The mirror: a node rewritten in place, then removed.
    let mut node = mirror().remove(2);
    let transaction = state.begin().unwrap();
    transaction.save_mirror_node(&node).unwrap();
    node.presence = MirrorPresence::Gone(RemoteGone::Trashed);
    node.seen_generation = Generation(8);
    transaction.save_mirror_node(&node).unwrap();
    transaction.commit().unwrap();
    assert_eq!(state.load_mirror().unwrap(), [node.clone()]);
    // Its signature problem, kept for `pdrive status`, then cleared.
    for authenticity in [
        Authenticity::Unverified("the signature of its name is missing".to_owned()),
        Authenticity::Verified,
    ] {
        node.authenticity = authenticity;
        let transaction = state.begin().unwrap();
        transaction.save_mirror_node(&node).unwrap();
        transaction.commit().unwrap();
        assert_eq!(state.load_mirror().unwrap(), [node.clone()]);
    }
    let transaction = state.begin().unwrap();
    transaction.delete_mirror_node(&node.link).unwrap();
    assert!(transaction.delete_mirror_node(&node.link).is_err());
    transaction.commit().unwrap();
    assert!(state.load_mirror().unwrap().is_empty());
}

#[test]
fn the_database_refuses_rows_that_break_the_synced_invariants() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let folder = |inode| SyncedKind::Folder {
        local: LocalFolderBinding::Bound(LocalInode(inode)),
    };
    let transaction = state.begin().unwrap();
    let a = transaction
        .insert_synced(SyncedParent::Root, &name("a"), &link("a"), &folder(1))
        .unwrap();
    // Same place.
    assert!(
        transaction
            .insert_synced(SyncedParent::Root, &name("a"), &link("other"), &folder(2))
            .is_err()
    );
    // Same link.
    assert!(
        transaction
            .insert_synced(SyncedParent::Root, &name("b"), &link("a"), &folder(3))
            .is_err()
    );
    // Same local folder twice.
    assert!(
        transaction
            .insert_synced(SyncedParent::Root, &name("c"), &link("c"), &folder(1))
            .is_err()
    );
    // The same place under another parent is another place.
    transaction
        .insert_synced(SyncedParent::Node(a), &name("a"), &link("aa"), &folder(4))
        .unwrap();
    transaction.commit().unwrap();

    // A parent deleted while a child still names it: refused at commit, nothing written.
    let transaction = state.begin().unwrap();
    transaction.delete_synced(a).unwrap();
    assert!(transaction.commit().is_err());
    assert_eq!(state.load_synced().unwrap().len(), 2);

    // A missing parent is refused at commit too.
    let transaction = state.begin().unwrap();
    transaction
        .insert_synced(
            SyncedParent::Node(SyncedId(4242)),
            &name("orphan"),
            &link("orphan"),
            &folder(9),
        )
        .unwrap();
    assert!(transaction.commit().is_err());
    assert_eq!(state.load_synced().unwrap().len(), 2);
}

#[test]
fn an_inconsistent_synced_state_is_reported_never_repaired() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let transaction = state.begin().unwrap();
    let file_row = transaction
        .insert_synced(
            SyncedParent::Root,
            &name("f"),
            &link("f"),
            &file(bound(1, 1, 1, 1), 1, "r"),
        )
        .unwrap();
    // The schema cannot say "the parent is a folder"; the engine's validation on load does.
    transaction
        .insert_synced(
            SyncedParent::Node(file_row),
            &name("under-a-file"),
            &link("u"),
            &file(bound(2, 1, 1, 1), 1, "r"),
        )
        .unwrap();
    transaction.commit().unwrap();
    assert!(matches!(
        state.load_synced(),
        Err(pdrive::state::LoadSyncedError::Tree(_))
    ));
    // Still there, as it was: nothing was deleted to make the state load.
    drop(state);
    let raw = rusqlite::Connection::open(home.path().join(DATABASE_FILE)).unwrap();
    let rows: i64 = raw
        .query_row("SELECT count(*) FROM synced", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 2);
}

#[test]
fn a_transaction_that_is_not_committed_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    {
        let transaction = state.begin().unwrap();
        transaction.save_settings(&settings()).unwrap();
        transaction
            .insert_synced(
                SyncedParent::Root,
                &name("a"),
                &link("a"),
                &SyncedKind::Folder {
                    local: LocalFolderBinding::Bound(LocalInode(1)),
                },
            )
            .unwrap();
        for node in mirror() {
            transaction.save_mirror_node(&node).unwrap();
        }
        transaction
            .save_volume_state(&VolumeState {
                cursor: None,
                mode: RemoteMode::Bootstrap,
                generation: Generation(0),
                renewed_at: UnixSeconds(0),
            })
            .unwrap();
        for intent in intents() {
            transaction.record_intent(&intent).unwrap();
        }
        // Dropped here: rolled back.
    }
    let check = |state: &StateDb| {
        assert_eq!(state.load_settings().unwrap(), None);
        assert!(state.load_synced().unwrap().is_empty());
        assert!(state.load_mirror().unwrap().is_empty());
        assert_eq!(state.load_volume_state().unwrap(), None);
        assert!(state.load_intents().unwrap().is_empty());
    };
    check(&state);
    drop(state);
    check(&StateDb::open(home.path()).unwrap());
}

#[test]
fn intents_learn_links_and_are_closed_one_by_one() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let transaction = state.begin().unwrap();
    let ids: Vec<_> = intents()
        .iter()
        .map(|intent| transaction.record_intent(intent).unwrap())
        .collect();
    transaction.commit().unwrap();

    // The upload's draft is created: its link is known before any event can echo it.
    let transaction = state.begin().unwrap();
    transaction
        .add_intent_link(ids[0], &link("new-draft"))
        .unwrap();
    transaction.close_intent(ids[1]).unwrap();
    assert!(transaction.close_intent(ids[1]).is_err());
    transaction.commit().unwrap();

    let mut expected = intents();
    expected[0].remote.push(link("new-draft"));
    expected.remove(1);
    let loaded = state.load_intents().unwrap();
    assert_eq!(
        loaded.iter().map(|intent| intent.id).collect::<Vec<_>>(),
        [ids[0], ids[2], ids[3]]
    );
    assert_eq!(
        loaded
            .into_iter()
            .map(|intent| intent.intent)
            .collect::<Vec<_>>(),
        expected
    );

    let transaction = state.begin().unwrap();
    assert!(transaction.add_intent_link(ids[1], &link("late")).is_err());
    for id in [ids[0], ids[2], ids[3]] {
        transaction.close_intent(id).unwrap();
    }
    transaction.commit().unwrap();
    assert!(state.load_intents().unwrap().is_empty());
}

#[test]
fn the_mirror_becomes_the_engines_remote_observation() {
    let observation = remote_observation(link("root"), &mirror()).unwrap();
    assert_eq!(observation.root(), &link("root"));
    assert_eq!(observation.nodes().len(), 6);
    assert_eq!(
        observation.get(&link("c-file")).map(|node| &node.kind),
        Some(&RemoteKind::File(RemoteFile {
            revision: revision("r2"),
            sha1: Some(Sha1Digest([9; 20])),
        }))
    );
    assert_eq!(
        observation
            .get(&link("b-folder-unknown"))
            .map(|node| &node.kind),
        Some(&RemoteKind::Folder(Completeness::Unknown(UnknownReason(
            "listing interrupted".to_owned()
        ))))
    );
    assert_eq!(
        observation
            .get(&link("e-undecryptable"))
            .map(|node| &node.name),
        Some(&RemoteName::Undecryptable)
    );
    assert_eq!(
        observation
            .get(&link("f-unsyncable"))
            .map(|node| &node.name),
        Some(&RemoteName::Unsyncable(NameDefect::ContainsSlash))
    );
    let gone: HashMap<_, _> = ["g-trashed", "h-left", "i-absent"]
        .into_iter()
        .map(|name| (name, observation.gone(&link(name))))
        .collect();
    assert_eq!(
        gone,
        HashMap::from([
            ("g-trashed", Some(RemoteGone::Trashed)),
            ("h-left", Some(RemoteGone::LeftScope)),
            ("i-absent", Some(RemoteGone::ConfirmedAbsent)),
        ])
    );
    assert!(observation.get(&link("g-trashed")).is_none());

    // The synced root is the frame of the mirror, never one of its nodes.
    assert!(remote_observation(link("a-folder"), &mirror()).is_err());
}

#[test]
fn a_second_instance_is_refused_by_the_lock() {
    let home = tempfile::tempdir().unwrap();
    let first = StateDb::open(home.path()).unwrap();
    assert!(matches!(
        StateDb::open(home.path()),
        Err(OpenStateError::Locked(_))
    ));
    drop(first);
    StateDb::open(home.path()).unwrap();
}

#[test]
fn a_database_of_another_schema_version_is_refused_and_left_intact() {
    let home = tempfile::tempdir().unwrap();
    {
        let mut state = StateDb::open(home.path()).unwrap();
        let transaction = state.begin().unwrap();
        transaction.save_settings(&settings()).unwrap();
        transaction.commit().unwrap();
    }
    let database = home.path().join(DATABASE_FILE);
    {
        let raw = rusqlite::Connection::open(&database).unwrap();
        raw.execute_batch("PRAGMA user_version = 99").unwrap();
    }
    let before = file_bytes(&database);

    let error = StateDb::open(home.path()).unwrap_err();
    assert!(
        matches!(
            error,
            OpenStateError::SchemaMismatch {
                found: 99,
                expected: SCHEMA_VERSION,
                ..
            }
        ),
        "{error}"
    );
    assert!(error.to_string().contains("pdrive reset"), "{error}");
    assert_eq!(file_bytes(&database), before);
    // The data is still there: only the user decides to start over.
    let raw = rusqlite::Connection::open(&database).unwrap();
    let rows: i64 = raw
        .query_row("SELECT count(*) FROM settings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

/// A database of schema 7, which recorded the device numbers too, is refused with a clear
/// message (nothing migrated), then moved aside by `pdrive reset`, never deleted; its settings,
/// read without the device, carry over to the new database.
#[test]
fn a_schema_7_database_is_refused_then_set_aside_with_its_settings() {
    let home = tempfile::tempdir().unwrap();
    let database = home.path().join(DATABASE_FILE);
    {
        let raw = rusqlite::Connection::open(&database).unwrap();
        raw.execute_batch(
            "PRAGMA application_id = 1885631094;
             PRAGMA user_version = 7;
             CREATE TABLE settings (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 local_root BLOB NOT NULL,
                 local_root_device INTEGER NOT NULL,
                 local_root_inode INTEGER NOT NULL,
                 root_marker TEXT NOT NULL,
                 volume_id TEXT NOT NULL,
                 share_id TEXT NOT NULL,
                 remote_root_link_id TEXT NOT NULL,
                 remote_root_path TEXT NOT NULL,
                 device_name TEXT NOT NULL
             ) STRICT;
             CREATE TABLE synced (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 local_device INTEGER,
                 local_inode INTEGER
             ) STRICT;
             INSERT INTO settings VALUES (1, CAST('/home/someone/ProtonDrive' AS BLOB), 54, 256,
                 'marker', 'volume==', 'share==', 'tests==', '/proton-drive-linux-tests',
                 'laptop');
             INSERT INTO synced (local_device, local_inode) VALUES (54, 300);",
        )
        .unwrap();
    }
    let before = file_bytes(&database);

    let error = StateDb::open(home.path()).unwrap_err();
    assert!(
        matches!(
            error,
            OpenStateError::SchemaMismatch {
                found: 7,
                expected: SCHEMA_VERSION,
                ..
            }
        ),
        "{error}"
    );
    assert!(error.to_string().contains("run `pdrive reset`"), "{error}");
    assert_eq!(file_bytes(&database), before);

    let (state, set_aside) = StateDb::set_aside(home.path(), "20261205-100000").unwrap();
    assert_eq!(file_bytes(&set_aside.backup), before);
    let expected = Settings {
        local_root: PathBuf::from("/home/someone/ProtonDrive"),
        local_root_record: LocalRootRecord {
            identity: LocalInode(256),
            marker: RootMarker("marker".to_owned()),
        },
        remote_root: RemoteRootRecord {
            volume: VolumeId("volume==".to_owned()),
            link: link("tests"),
        },
        share: ShareId::new("share==".to_owned()).unwrap(),
        remote_display_path: DisplayPath::parse("/proton-drive-linux-tests").unwrap(),
        device: DeviceName::new("laptop".to_owned()).unwrap(),
    };
    assert_eq!(set_aside.settings.as_ref(), Some(&expected));
    assert_eq!(state.load_settings().unwrap(), Some(expected));
    assert!(state.load_synced().unwrap().is_empty());
}

#[test]
fn a_database_of_another_application_or_a_damaged_file_is_refused_and_left_intact() {
    let home = tempfile::tempdir().unwrap();
    let database = home.path().join(DATABASE_FILE);
    {
        let raw = rusqlite::Connection::open(&database).unwrap();
        raw.execute_batch("CREATE TABLE notes (text TEXT); INSERT INTO notes VALUES ('mine');")
            .unwrap();
    }
    let before = file_bytes(&database);
    assert!(matches!(
        StateDb::open(home.path()),
        Err(OpenStateError::NotPdrive(_))
    ));
    assert_eq!(file_bytes(&database), before);

    std::fs::write(&database, b"this is not a database, but someone's file").unwrap();
    let before = file_bytes(&database);
    assert!(matches!(
        StateDb::open(home.path()),
        Err(OpenStateError::Damaged { .. })
    ));
    assert_eq!(file_bytes(&database), before);
}

#[test]
fn a_database_whose_pages_are_damaged_is_refused() {
    let home = tempfile::tempdir().unwrap();
    {
        let mut state = StateDb::open(home.path()).unwrap();
        let transaction = state.begin().unwrap();
        for index in 0..2_000_u64 {
            transaction
                .insert_synced(
                    SyncedParent::Root,
                    &name(&format!("folder-{index:05}")),
                    &link(&format!("l{index}")),
                    &SyncedKind::Folder {
                        local: LocalFolderBinding::Bound(LocalInode(index)),
                    },
                )
                .unwrap();
        }
        transaction.commit().unwrap();
    }
    let database = home.path().join(DATABASE_FILE);
    let mut bytes = file_bytes(&database);
    let page = 4096;
    assert!(bytes.len() > 8 * page);
    // Scribble over a few whole pages of the table and its indexes (a bad sector, a write torn
    // by a disk that lies about `fsync`).
    for start in [3 * page, 5 * page, 7 * page] {
        for byte in &mut bytes[start..start + page] {
            *byte = 0xa5;
        }
    }
    std::fs::write(&database, &bytes).unwrap();
    let error = StateDb::open(home.path()).unwrap_err();
    assert!(matches!(error, OpenStateError::Damaged { .. }), "{error}");
    assert_eq!(file_bytes(&database), bytes);
}

fn audit_entries() -> Vec<AuditEntry> {
    vec![
        AuditEntry {
            at: UnixSeconds(1_800_000_000),
            subject: PathBuf::from("docs/old.txt"),
            event: AuditEvent::TrashedLocally {
                trashed_as: PathBuf::from("/home/l/.local/share/Trash/files/old.txt"),
            },
            cause: AuditCause::DeletedRemotely,
        },
        AuditEntry {
            at: UnixSeconds(1_800_000_100),
            subject: PathBuf::from("gone.txt"),
            event: AuditEvent::TrashedRemotely,
            cause: AuditCause::DeletedLocally,
        },
        AuditEntry {
            at: UnixSeconds(1_800_000_200),
            subject: PathBuf::from("a.txt"),
            event: AuditEvent::ConflictCopy {
                copy: path(&["a (conflicted copy laptop 2026-11-28 143005).txt"]),
            },
            cause: AuditCause::EditedDuringDownload,
        },
        AuditEntry {
            at: UnixSeconds(1_800_000_300),
            subject: PathBuf::from("b.txt"),
            event: AuditEvent::ConflictCopy {
                copy: path(&["b (conflicted copy laptop 2026-11-28 143005).txt"]),
            },
            cause: AuditCause::EditConflict,
        },
        AuditEntry {
            at: UnixSeconds(1_800_000_400),
            // A leftover's name need not be UTF-8.
            subject: PathBuf::from(OsStr::from_bytes(b".pdrive/tmp/\xff")),
            event: AuditEvent::TrashedLocally {
                trashed_as: PathBuf::from("/t/files/\u{fffd}"),
            },
            cause: AuditCause::LeftByInterruptedReplacement,
        },
    ]
}

#[test]
fn audit_lines_round_trip_in_order_and_are_pruned_after_their_retention() {
    let home = tempfile::tempdir().unwrap();
    let mut state = StateDb::open(home.path()).unwrap();
    let transaction = state.begin().unwrap();
    for entry in audit_entries() {
        transaction.record_audit(&entry).unwrap();
    }
    transaction.commit().unwrap();
    drop(state);
    let mut state = StateDb::open(home.path()).unwrap();
    assert_eq!(state.load_audit().unwrap(), audit_entries());

    let transaction = state.begin().unwrap();
    assert_eq!(
        transaction.prune_audit(UnixSeconds(1_800_000_200)).unwrap(),
        2
    );
    transaction.commit().unwrap();
    assert_eq!(state.load_audit().unwrap(), audit_entries()[2..].to_vec());
    assert_eq!(AUDIT_RETENTION_SECONDS, 90 * 86_400);

    let transaction = state.begin().unwrap();
    assert!(matches!(
        transaction.record_audit(&AuditEntry {
            subject: PathBuf::new(),
            ..audit_entries()[0].clone()
        }),
        Err(RecordAuditError::NoSubject)
    ));
}

#[test]
fn the_database_refuses_audit_lines_of_no_known_shape() {
    let home = tempfile::tempdir().unwrap();
    drop(StateDb::open(home.path()).unwrap());
    let raw = rusqlite::Connection::open(home.path().join(DATABASE_FILE)).unwrap();
    for refused in [
        // Proton's trash has no local destination.
        "INSERT INTO audit (at, event, subject, destination, cause)
         VALUES (1, 'trashed_remotely', x'61', x'62', 'deleted_locally')",
        // The XDG trash always has one.
        "INSERT INTO audit (at, event, subject, destination, cause)
         VALUES (1, 'trashed_locally', x'61', NULL, 'deleted_remotely')",
        "INSERT INTO audit (at, event, subject, destination, cause)
         VALUES (1, 'deleted', x'61', NULL, 'deleted_locally')",
        "INSERT INTO audit (at, event, subject, destination, cause)
         VALUES (1, 'trashed_remotely', x'61', NULL, 'because')",
        "INSERT INTO audit (at, event, subject, destination, cause)
         VALUES (1, 'trashed_remotely', x'', NULL, 'deleted_locally')",
    ] {
        assert!(raw.execute(refused, []).is_err(), "{refused}");
    }
}

#[test]
fn failed_actions_count_up_wait_longer_and_are_forgotten_on_success() {
    let directory = tempfile::tempdir().unwrap();
    let mut db = StateDb::open(directory.path()).unwrap();
    let upload = RetrySubject::Local(path(&["docs", "a.txt"]));
    let trash = RetrySubject::Synced(SyncedId(7));
    let transaction = db.begin().unwrap();
    let first = transaction
        .record_failure(&upload, "docs/a.txt", "busy", UnixSeconds(1_000))
        .unwrap();
    let second = transaction
        .record_failure(&upload, "docs/a.txt", "still busy", UnixSeconds(2_000))
        .unwrap();
    transaction
        .record_failure(&trash, "b.txt", "refused", UnixSeconds(2_000))
        .unwrap();
    transaction.commit().unwrap();
    assert_eq!(
        (first.attempts, first.next_attempt),
        (1, UnixSeconds(1_060))
    );
    assert_eq!(
        (second.attempts, second.next_attempt),
        (2, UnixSeconds(2_120))
    );
    drop(db);

    let mut db = StateDb::open(directory.path()).unwrap();
    let stored = db.load_failures().unwrap();
    assert_eq!(stored.len(), 2);
    assert!(stored.contains(&second));
    let transaction = db.begin().unwrap();
    transaction.clear_failure(&upload).unwrap();
    // Clearing what never failed is fine.
    transaction
        .clear_failure(&RetrySubject::Remote(link("never")))
        .unwrap();
    transaction.commit().unwrap();
    let left = db.load_failures().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].subject, trash);
    assert_eq!(left[0].last_error, "refused");
}

#[test]
fn marks_and_examinations_round_trip_merge_and_are_done_one_by_one() {
    let directory = tempfile::tempdir().unwrap();
    let mut db = StateDb::open(directory.path()).unwrap();
    let now = UnixSeconds(1_000);
    let line = DirtyLine {
        link: link("a"),
        reason: DirtyReason::Created,
        first_seen: now,
        not_before: UnixSeconds(1_030),
        read_after: UnixSeconds(1_003),
        attempts: 2,
        absent_since: Some(UnixSeconds(999)),
    };
    let transaction = db.begin().unwrap();
    transaction.save_dirty(&line).unwrap();
    transaction
        .mark_dirty(&link("b"), DirtyReason::Verify, now)
        .unwrap();
    // Merged with the line it has: the first absence and the read delay are kept, the backoff
    // is cut short.
    transaction
        .mark_dirty(&link("a"), DirtyReason::Verify, UnixSeconds(1_001))
        .unwrap();
    transaction.save_scan(&link("f"), ScanDepth::Deep).unwrap();
    transaction
        .save_scan(&link("f"), ScanDepth::Shallow)
        .unwrap();
    transaction
        .save_scan(&link("g"), ScanDepth::Shallow)
        .unwrap();
    transaction.commit().unwrap();
    drop(db);

    let mut db = StateDb::open(directory.path()).unwrap();
    assert_eq!(
        db.load_dirty().unwrap(),
        vec![
            DirtyLine {
                not_before: UnixSeconds(1_001),
                ..line
            },
            DirtyLine {
                link: link("b"),
                reason: DirtyReason::Verify,
                first_seen: now,
                not_before: now,
                read_after: now,
                attempts: 0,
                absent_since: None,
            },
        ]
    );
    assert_eq!(
        db.load_scans().unwrap(),
        vec![
            (link("f"), ScanDepth::Deep),
            (link("g"), ScanDepth::Shallow)
        ]
    );
    let transaction = db.begin().unwrap();
    transaction.delete_dirty(&link("a")).unwrap();
    transaction.delete_dirty(&link("never-marked")).unwrap();
    transaction.delete_scan(&link("f")).unwrap();
    transaction.commit().unwrap();
    assert_eq!(db.load_dirty().unwrap().len(), 1);
    assert_eq!(
        db.load_scans().unwrap(),
        vec![(link("g"), ScanDepth::Shallow)]
    );
}

#[test]
fn verdicts_no_synced_row_names_are_pruned_and_the_others_kept() {
    let directory = tempfile::tempdir().unwrap();
    let mut db = StateDb::open(directory.path()).unwrap();
    let transaction = db.begin().unwrap();
    for node in mirror() {
        transaction.save_mirror_node(&node).unwrap();
    }
    transaction
        .insert_synced(
            SyncedParent::Root,
            &name("kept"),
            &link("h-left"),
            &SyncedKind::Folder {
                local: LocalFolderBinding::Bound(LocalInode(1)),
            },
        )
        .unwrap();
    let pruned = transaction.prune_gone_mirror_nodes().unwrap();
    transaction.commit().unwrap();
    let left: Vec<(LinkId, MirrorPresence)> = db
        .load_mirror()
        .unwrap()
        .into_iter()
        .map(|node| (node.link, node.presence))
        .collect();
    let gone = mirror()
        .iter()
        .filter(|node| matches!(node.presence, MirrorPresence::Gone(_)))
        .count();
    assert_eq!(pruned, gone - 1);
    let kept = link("h-left");
    assert!(
        left.iter().all(|(link, presence)| *link == kept
            || matches!(presence, MirrorPresence::Active | MirrorPresence::Pending)),
        "{left:?}"
    );
    assert!(left.iter().any(|(link, _)| *link == kept));
}
