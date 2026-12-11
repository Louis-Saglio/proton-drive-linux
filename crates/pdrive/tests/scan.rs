//! The scan of the local folder: each kind of entry classified, an unreadable
//! folder `Unknown` for its own subtree only, an unreadable root an error, the inode kept across
//! a rename, SHA-1 only on demand, and the root's identity and marker for the guard.

#![cfg(test)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use pdrive::local::scan::{
    CreateRootMarkerError, FoundLocal, HashPolicy, LocalScan, ScanError, create_root_marker,
    look_along, scan,
};
use pdrive_engine::guards::{
    LocalRootRecord, LocalRootState, RemoteRootObservation, RemoteRootRecord, RemoteRootStatus,
    RootProblem, check_roots,
};
use pdrive_engine::{
    Completeness, ContentSignature, FileSize, HardLinks, HashRequest, LinkId, LocalEntry,
    LocalEntryId, LocalEntryKind, LocalFileBinding, LocalFileState, LocalInode, LocalName,
    LocalPath, ModificationTime, NodeName, RevisionId, Sha1Digest, SyncedFile, SyncedId,
    SyncedKind, SyncedNode, SyncedParent, SyncedTree, UnsupportedKind, VolumeId,
};
use sha1::Digest;

/// Gives a folder its permissions back when the test ends, even on failure, so that the
/// temporary folder can be removed.
struct Restore(PathBuf);

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

fn lock_away(path: &Path, mode: u32) -> Option<Restore> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let restore = Restore(path.to_path_buf());
    // A privileged user reads through any permission: the case cannot be produced.
    if std::fs::read_dir(path).is_ok() && mode & 0o400 == 0 {
        eprintln!("permissions are not enforced here (root?): case skipped");
        return None;
    }
    Some(restore)
}

/// The path of each entry, from the root, as bytes joined by `/`.
fn path_of(scan: &LocalScan, id: LocalEntryId) -> Vec<u8> {
    let mut components = Vec::new();
    let mut current = Some(id);
    while let Some(id) = current {
        let entry = scan.observation.get(id).unwrap();
        components.push(match &entry.name {
            LocalName::Valid(name) => name.as_str().as_bytes().to_vec(),
            LocalName::NotUtf8 => b"<not utf-8>".to_vec(),
        });
        current = entry.parent;
    }
    components.reverse();
    components.join(&b'/')
}

fn find<'a>(scan: &'a LocalScan, path: &str) -> &'a LocalEntry {
    let (index, entry) = scan
        .observation
        .entries()
        .iter()
        .enumerate()
        .find(|(index, _)| path_of(scan, LocalEntryId(*index)) == path.as_bytes())
        .unwrap_or_else(|| panic!("{path} not scanned"));
    assert_eq!(path_of(scan, LocalEntryId(index)), path.as_bytes());
    entry
}

fn paths(scan: &LocalScan) -> Vec<String> {
    let mut paths: Vec<String> = (0..scan.observation.entries().len())
        .map(|index| String::from_utf8(path_of(scan, LocalEntryId(index))).unwrap())
        .collect();
    paths.sort();
    paths
}

fn identity(path: &Path) -> LocalInode {
    let metadata = std::fs::symlink_metadata(path).unwrap();
    LocalInode(metadata.ino())
}

fn signature(path: &Path) -> ContentSignature {
    let metadata = std::fs::symlink_metadata(path).unwrap();
    ContentSignature {
        size: FileSize(metadata.size()),
        modified: ModificationTime::new(
            metadata.mtime(),
            u32::try_from(metadata.mtime_nsec()).unwrap(),
        )
        .unwrap(),
    }
}

fn sha1_of(bytes: &[u8]) -> Sha1Digest {
    Sha1Digest(sha1::Sha1::digest(bytes).into())
}

fn name(text: &str) -> NodeName {
    NodeName::new(text.to_owned()).unwrap()
}

#[test]
fn every_kind_of_entry_is_classified_and_an_unreadable_folder_is_unknown_alone() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ProtonDrive");
    std::fs::create_dir_all(root.join("a/sub")).unwrap();
    std::fs::write(root.join("a/b.txt"), b"hello").unwrap();
    std::fs::write(root.join("a/sub/deep.txt"), b"deep").unwrap();
    // Only `.pdrive` at the root is pdrive's: elsewhere it is the user's.
    std::fs::create_dir(root.join("a/.pdrive")).unwrap();
    std::os::unix::fs::symlink("a", root.join("link-to-a")).unwrap();
    std::os::unix::fs::symlink("/nowhere", root.join("dangling")).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        root.join("fifo"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(root.join("socket")).unwrap();
    std::fs::write(root.join(OsStr::from_bytes(b"caf\xe9.txt")), b"latin-1").unwrap();
    std::fs::create_dir(root.join(OsStr::from_bytes(b"dossier-\xff"))).unwrap();
    std::fs::write(
        root.join(OsStr::from_bytes(b"dossier-\xff"))
            .join("inside.txt"),
        b"x",
    )
    .unwrap();
    std::fs::write(root.join("c"), b"linked").unwrap();
    std::fs::hard_link(root.join("c"), root.join("c2")).unwrap();
    std::fs::create_dir_all(root.join("locked/child")).unwrap();
    std::fs::write(root.join("locked/secret.txt"), b"secret").unwrap();
    // Readable names but no right to examine them (`r--`): unknown too.
    std::fs::create_dir(root.join("listable")).unwrap();
    std::fs::write(root.join("listable/f"), b"f").unwrap();
    let marker = create_root_marker(&root).unwrap();
    std::fs::write(root.join(".pdrive/should-not-appear"), b"").unwrap();
    let Some(_locked) = lock_away(&root.join("locked"), 0o000) else {
        return;
    };
    let Some(_listable) = lock_away(&root.join("listable"), 0o400) else {
        return;
    };

    let scanned = scan(&root, &HashPolicy::default()).unwrap();

    assert_eq!(
        paths(&scanned),
        [
            "<not utf-8>",
            "<not utf-8>",
            "<not utf-8>/inside.txt",
            "a",
            "a/.pdrive",
            "a/b.txt",
            "a/sub",
            "a/sub/deep.txt",
            "c",
            "c2",
            "dangling",
            "fifo",
            "link-to-a",
            "listable",
            "locked",
            "socket",
        ]
    );
    assert_eq!(scanned.root, identity(&root));
    assert_eq!(scanned.marker, Some(marker.clone()));
    assert_eq!(
        scanned.root_state(),
        LocalRootState::Present {
            identity: identity(&root),
            marker: Some(marker),
        }
    );

    let complete = LocalEntryKind::Folder(Completeness::Complete);
    assert_eq!(find(&scanned, "a").kind, complete);
    assert_eq!(find(&scanned, "a/sub").kind, complete);
    assert_eq!(find(&scanned, "a/.pdrive").kind, complete);
    let b = find(&scanned, "a/b.txt");
    assert_eq!(b.identity, identity(&root.join("a/b.txt")));
    assert_eq!(
        b.kind,
        LocalEntryKind::File(pdrive_engine::LocalFile {
            signature: signature(&root.join("a/b.txt")),
            links: HardLinks::Single,
            sha1: None,
        })
    );
    for (path, kind) in [
        ("link-to-a", UnsupportedKind::Symlink),
        ("dangling", UnsupportedKind::Symlink),
        ("fifo", UnsupportedKind::Fifo),
        ("socket", UnsupportedKind::Socket),
    ] {
        assert_eq!(
            find(&scanned, path).kind,
            LocalEntryKind::Unsupported(kind),
            "{path}"
        );
    }
    for path in ["c", "c2"] {
        assert!(
            matches!(
                find(&scanned, path).kind,
                LocalEntryKind::File(pdrive_engine::LocalFile {
                    links: HardLinks::Multiple,
                    ..
                })
            ),
            "{path}"
        );
    }
    let not_utf8: Vec<&LocalEntryKind> = scanned
        .observation
        .entries()
        .iter()
        .filter(|entry| entry.parent.is_none() && entry.name == LocalName::NotUtf8)
        .map(|entry| &entry.kind)
        .collect();
    assert_eq!(not_utf8.len(), 2);
    assert!(not_utf8.contains(&&complete));
    assert!(
        not_utf8
            .iter()
            .any(|kind| matches!(kind, LocalEntryKind::File(_)))
    );

    // The unreadable folders: unknown, with a reason, and nothing listed below them, while
    // everything else is complete.
    for path in ["locked", "listable"] {
        match &find(&scanned, path).kind {
            LocalEntryKind::Folder(Completeness::Unknown(reason)) => {
                assert!(!reason.0.is_empty());
            }
            other @ (LocalEntryKind::Folder(_)
            | LocalEntryKind::File(_)
            | LocalEntryKind::Unsupported(_)) => panic!("{path} is {other:?}"),
        }
    }
    let unknown = scanned
        .observation
        .entries()
        .iter()
        .filter(|entry| matches!(entry.kind, LocalEntryKind::Folder(Completeness::Unknown(_))))
        .count();
    assert_eq!(unknown, 2);
    assert!(scanned.hash_failures.is_empty());
}

#[test]
fn a_renamed_or_moved_file_keeps_its_inode_between_two_scans() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::create_dir(root.join("dir")).unwrap();
    std::fs::write(root.join("report.txt"), b"v1").unwrap();
    let before = scan(root, &HashPolicy::default()).unwrap();

    std::fs::rename(root.join("report.txt"), root.join("dir/renamed.txt")).unwrap();
    let after = scan(root, &HashPolicy::default()).unwrap();

    assert_eq!(
        find(&before, "report.txt").identity,
        find(&after, "dir/renamed.txt").identity
    );
    assert_eq!(paths(&after), ["dir", "dir/renamed.txt"]);
}

fn synced_file(id: u64, file_name: &str, state: LocalFileState) -> SyncedNode {
    SyncedNode {
        id: SyncedId(id),
        parent: SyncedParent::Root,
        name: name(file_name),
        remote: LinkId(format!("link-{id}").into()),
        remote_binding: pdrive_engine::RemoteBinding::Bound,
        kind: SyncedKind::File(SyncedFile {
            local: LocalFileBinding::Bound(state),
            sha1: Sha1Digest([0; 20]),
            revision: RevisionId("r".into()),
        }),
    }
}

#[test]
fn a_file_is_hashed_only_when_its_signature_changed_or_the_plan_asked() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for (file_name, content) in [
        ("unchanged", b"same".as_slice()),
        ("edited", b"new content"),
        ("new", b"never synced"),
        ("requested", b"asked for"),
    ] {
        std::fs::write(root.join(file_name), content).unwrap();
    }
    let state = |file_name: &str| LocalFileState {
        identity: identity(&root.join(file_name)),
        signature: signature(&root.join(file_name)),
    };
    let mut edited_before = state("edited");
    edited_before.signature.size = FileSize(3);
    let synced = SyncedTree::new(vec![
        synced_file(1, "unchanged", state("unchanged")),
        synced_file(2, "edited", edited_before),
    ])
    .unwrap();
    let requests = [HashRequest {
        entry: LocalEntryId(0),
        path: LocalPath::new(vec![name("requested")]).unwrap(),
        expected: state("requested"),
    }];

    let scanned = scan(root, &HashPolicy::new(&synced, &requests)).unwrap();

    let sha1 = |path: &str| match &find(&scanned, path).kind {
        LocalEntryKind::File(file) => file.sha1,
        other @ (LocalEntryKind::Folder(_) | LocalEntryKind::Unsupported(_)) => {
            panic!("{path} is {other:?}")
        }
    };
    assert_eq!(sha1("unchanged"), None);
    assert_eq!(sha1("edited"), Some(sha1_of(b"new content")));
    assert_eq!(sha1("new"), None);
    assert_eq!(sha1("requested"), Some(sha1_of(b"asked for")));
}

#[test]
fn a_large_file_is_hashed_in_a_stream_and_an_unreadable_one_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let content: Vec<u8> = (0..5 * 1024 * 1024 + 7_u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(root.join("big.bin"), &content).unwrap();
    std::fs::write(root.join("private"), b"x").unwrap();
    let requests: Vec<HashRequest> = ["big.bin", "private"]
        .into_iter()
        .map(|file_name| HashRequest {
            entry: LocalEntryId(0),
            path: LocalPath::new(vec![name(file_name)]).unwrap(),
            expected: LocalFileState {
                identity: identity(&root.join(file_name)),
                signature: signature(&root.join(file_name)),
            },
        })
        .collect();
    let Some(_private) = lock_away(&root.join("private"), 0o000) else {
        return;
    };

    let scanned = scan(root, &HashPolicy::new(&SyncedTree::default(), &requests)).unwrap();

    match &find(&scanned, "big.bin").kind {
        LocalEntryKind::File(file) => assert_eq!(file.sha1, Some(sha1_of(&content))),
        other @ (LocalEntryKind::Folder(_) | LocalEntryKind::Unsupported(_)) => panic!("{other:?}"),
    }
    let private = scanned
        .observation
        .entries()
        .iter()
        .position(|entry| entry.name == LocalName::Valid(name("private")))
        .unwrap();
    assert_eq!(scanned.hash_failures.len(), 1);
    assert_eq!(scanned.hash_failures[0].entry, LocalEntryId(private));
    match &find(&scanned, "private").kind {
        LocalEntryKind::File(file) => assert_eq!(file.sha1, None),
        other @ (LocalEntryKind::Folder(_) | LocalEntryKind::Unsupported(_)) => panic!("{other:?}"),
    }
}

#[test]
fn a_missing_unreadable_or_non_folder_root_is_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ProtonDrive");
    assert!(matches!(
        scan(&root, &HashPolicy::default()),
        Err(ScanError::RootMissing(_))
    ));

    std::fs::write(&root, b"a file").unwrap();
    assert!(matches!(
        scan(&root, &HashPolicy::default()),
        Err(ScanError::RootNotFolder(_))
    ));
    std::fs::remove_file(&root).unwrap();

    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("f"), b"f").unwrap();
    let Some(_restore) = lock_away(&root, 0o000) else {
        return;
    };
    // Never an empty, complete root: that would read as "everything was deleted".
    assert!(matches!(
        scan(&root, &HashPolicy::default()),
        Err(ScanError::RootUnreadable { .. })
    ));
}

#[test]
fn the_root_marker_is_written_once_and_the_guard_recognizes_its_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ProtonDrive");
    std::fs::create_dir(&root).unwrap();
    let marker = create_root_marker(&root).unwrap();
    assert_eq!(marker.0.len(), 32);
    assert!(marker.0.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        std::fs::metadata(root.join(".pdrive"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".pdrive/root-id")).unwrap(),
        format!("{}\n", marker.0)
    );
    assert!(matches!(
        create_root_marker(&root),
        Err(CreateRootMarkerError::AlreadyMarked(_))
    ));
    let other = directory.path().join("other");
    std::fs::create_dir(&other).unwrap();
    assert_ne!(create_root_marker(&other).unwrap(), marker);

    std::fs::write(root.join("synced.txt"), b"x").unwrap();
    let record = LocalRootRecord {
        identity: identity(&root),
        marker: marker.clone(),
    };
    let remote_record = RemoteRootRecord {
        volume: VolumeId("v".to_owned()),
        link: LinkId("root".into()),
    };
    let remote = RemoteRootObservation {
        volume: VolumeId("v".to_owned()),
        link: LinkId("root".into()),
        status: RemoteRootStatus::Active,
    };
    let synced = SyncedTree::new(vec![synced_file(
        1,
        "synced.txt",
        LocalFileState {
            identity: identity(&root.join("synced.txt")),
            signature: signature(&root.join("synced.txt")),
        },
    )])
    .unwrap();
    let guard = |scanned: &LocalScan| {
        check_roots(
            &record,
            &scanned.root_state(),
            &scanned.observation,
            &remote_record,
            &remote,
            &synced,
        )
    };

    assert_eq!(guard(&scan(&root, &HashPolicy::default()).unwrap()), Ok(()));

    // The marker is gone (the folder was emptied of pdrive's files).
    std::fs::rename(root.join(".pdrive"), directory.path().join("away")).unwrap();
    assert_eq!(
        guard(&scan(&root, &HashPolicy::default()).unwrap()),
        Err(RootProblem::LocalMarkerMissing)
    );
    // A `.pdrive` that is a link to a marker elsewhere is not a marker.
    std::os::unix::fs::symlink(directory.path().join("away"), root.join(".pdrive")).unwrap();
    assert_eq!(scan(&root, &HashPolicy::default()).unwrap().marker, None);
    std::fs::remove_file(root.join(".pdrive")).unwrap();
    std::fs::rename(directory.path().join("away"), root.join(".pdrive")).unwrap();

    // Another folder at the same path, marker copied over: not the same root.
    std::fs::rename(&root, directory.path().join("old")).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(root.join(".pdrive")).unwrap();
    std::fs::copy(
        directory.path().join("old/.pdrive/root-id"),
        root.join(".pdrive/root-id"),
    )
    .unwrap();
    std::fs::write(root.join("synced.txt"), b"x").unwrap();
    assert_eq!(
        guard(&scan(&root, &HashPolicy::default()).unwrap()),
        Err(RootProblem::LocalRootReplaced)
    );
}

#[test]
fn entries_come_parents_first_through_a_deep_tree() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut deep = root.to_path_buf();
    for level in 0..40 {
        deep = deep.join(format!("level-{level}"));
        std::fs::create_dir(&deep).unwrap();
        std::fs::write(deep.join("file"), level.to_string()).unwrap();
    }
    let scanned = scan(root, &HashPolicy::default()).unwrap();
    assert_eq!(scanned.observation.entries().len(), 80);
    for (index, entry) in scanned.observation.entries().iter().enumerate() {
        if let Some(parent) = entry.parent {
            assert!(parent.0 < index);
        }
    }
}

#[test]
fn a_file_moved_back_and_forth_during_the_scans_is_never_missing_from_an_observation() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    for folder in ["a", "m", "z"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        for index in 0..300 {
            std::fs::write(root.join(folder).join(format!("filler-{index}")), b"").unwrap();
        }
    }
    std::fs::write(root.join("a/moving"), b"me").unwrap();
    let moving = identity(&root.join("a/moving"));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mover = {
        let root = root.clone();
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut moves = 0_u64;
            let places = [root.join("a/moving"), root.join("z/moving")];
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let (from, to) = if moves.is_multiple_of(2) {
                    (&places[0], &places[1])
                } else {
                    (&places[1], &places[0])
                };
                std::fs::rename(from, to).unwrap();
                moves += 1;
                // Bursts of moves faster than a walk, then quiet long enough for walks to
                // complete.
                std::thread::sleep(std::time::Duration::from_micros(
                    if moves.is_multiple_of(64) {
                        20_000
                    } else {
                        300
                    },
                ));
            }
            moves
        })
    };

    let (mut snapshots, mut refused) = (0, 0);
    for _ in 0..200 {
        match scan(&root, &HashPolicy::default()) {
            Ok(scanned) => {
                snapshots += 1;
                let found = scanned
                    .observation
                    .entries()
                    .iter()
                    .filter(|entry| entry.identity == moving)
                    .count();
                assert_eq!(found, 1, "a snapshot lost or doubled the moving file");
                assert_eq!(scanned.observation.entries().len(), 3 + 900 + 1);
            }
            Err(ScanError::KeptChanging { .. }) => refused += 1,
            Err(other) => panic!("{other}"),
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let done = mover.join().unwrap();
    eprintln!("{snapshots} snapshots, {refused} refusals, {done} moves");
    assert!(done > 0);
}

/// `look_along`: what the daemon compares with the synced state when inotify
/// reports a path — each component from the root, classified as the scan classifies it, never
/// through a link, ending at the first absent entry or the first that is not a folder.
#[test]
fn a_path_is_looked_at_component_by_component_without_following_links() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("a/b")).unwrap();
    std::fs::write(root.path().join("a/b/f.txt"), b"content").unwrap();
    std::fs::write(root.path().join("a/linked.txt"), b"two names").unwrap();
    std::fs::hard_link(
        root.path().join("a/linked.txt"),
        root.path().join("linked-too.txt"),
    )
    .unwrap();
    std::fs::write(elsewhere.path().join("f.txt"), b"outside").unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join("link")).unwrap();
    let path = |text: &str| LocalPath::new(text.split('/').map(name).collect()).unwrap();
    let folder = |relative: &str| FoundLocal::Folder(identity(&root.path().join(relative)));
    let file = |relative: &str, links| FoundLocal::File {
        state: LocalFileState {
            identity: identity(&root.path().join(relative)),
            signature: signature(&root.path().join(relative)),
        },
        links,
    };
    let look = |text: &str| look_along(root.path(), &path(text)).unwrap();

    let found = look("a/b/f.txt");
    assert_eq!(found.root, identity(root.path()));
    assert_eq!(
        found.found,
        [
            folder("a"),
            folder("a/b"),
            file("a/b/f.txt", HardLinks::Single)
        ]
    );
    assert_eq!(
        look("a/linked.txt").found,
        [folder("a"), file("a/linked.txt", HardLinks::Multiple)]
    );
    // Absent: the walk ends where nothing is.
    assert_eq!(look("a/gone/deeper.txt").found, [folder("a")]);
    assert_eq!(look("gone").found, []);
    // A link is not followed; a file ends the walk.
    assert_eq!(look("link/f.txt").found, [FoundLocal::Other]);
    assert_eq!(look("a/b/f.txt/below").found.len(), 3);
}
