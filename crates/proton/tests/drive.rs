//! Reading "My files" against the fake server, whose trees are encrypted with `proton_rpgp`
//! directly (cross-implementation check).

#![cfg(test)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};

use common::{alice, alice_with_drive, fast_policy, memory_client};
use fake_proton::{Damage, FakeProton, FakeUser, FileSpec};
use pdrive_proton::account::{AccountKeys, ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::SendError;
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    Attributes, AttributesError, DisplayPath, ListFolderError, ListedNode, MyFiles, NameError,
    NodeKind, NodeState, OpenMyFilesError, RemoteNode, ResolvePathError, Resolved, SignedPart,
    list_folder, open_my_files, resolve_path,
};
use pdrive_proton::session::{AuthenticatedClient, RequestError};

fn spec(size: u64, sha1: &str, modification_time: &str) -> FileSpec {
    FileSpec {
        size,
        sha1: sha1.to_owned(),
        modification_time: modification_time.to_owned(),
    }
}

const SHA1_A: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
const SHA1_B: &str = "84983e441c3bd26ebaae4aa1f95129e5e54670f1";
const SHA1_C: &str = "34aa973cd4c4daa4f61eeb2bdbad27316534016f";

struct Opened {
    fake: FakeProton,
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open(user: FakeUser) -> Opened {
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();
    let my_files = open_my_files(&client, &account).unwrap();
    Opened {
        fake,
        client,
        account,
        my_files,
    }
}

impl Opened {
    fn list_root(&self) -> Result<Vec<ListedNode>, ListFolderError> {
        list_folder(
            &self.client,
            &self.account,
            &self.my_files,
            self.my_files.root(),
        )
    }

    fn resolve(&self, path: &str) -> Result<Resolved<'_>, ResolvePathError> {
        resolve_path(
            &self.client,
            &self.account,
            &self.my_files,
            &DisplayPath::parse(path).unwrap(),
        )
    }

    fn list(&self, path: &str) -> Vec<RemoteNode> {
        let resolved = self.resolve(path).unwrap();
        list_folder(
            &self.client,
            &self.account,
            &self.my_files,
            resolved.folder().unwrap(),
        )
        .unwrap()
        .into_iter()
        .map(ListedNode::into_node)
        .collect()
    }
}

fn name(node: &RemoteNode) -> &str {
    node.name.as_ref().unwrap().as_str()
}

fn by_name<'a>(nodes: &'a [RemoteNode], wanted: &str) -> &'a RemoteNode {
    nodes
        .iter()
        .find(|node| node.name.as_ref().is_ok_and(|name| name.as_str() == wanted))
        .unwrap_or_else(|| panic!("{wanted} not listed"))
}

fn all_valid(node: &RemoteNode) {
    assert_eq!(node.signatures.first_problem(), None, "{node:?}");
    assert_eq!(node.signatures.node_key, Some(VerificationResult::Valid));
    assert_eq!(node.signatures.name, Some(VerificationResult::Valid));
}

#[test]
fn a_three_level_tree_lists_with_names_sizes_times_and_digests() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        let documents = drive.folder(&root, "Documents").unwrap();
        drive
            .file(
                &root,
                "photo.jpg",
                &spec(3, SHA1_A, "2026-11-20T08:00:00.000Z"),
            )
            .unwrap();
        let projects = drive.folder(&documents, "Projets 2026").unwrap();
        drive
            .file(
                &documents,
                "notes été.txt",
                &spec(56, SHA1_B, "2026-11-21T09:30:00.1234567+01:00"),
            )
            .unwrap();
        drive
            .file(
                &projects,
                "rapport.pdf",
                &spec(1_000_000, SHA1_C, "2026-11-22T10:15:30Z"),
            )
            .unwrap();
    }));

    assert_eq!(opened.my_files.share_signature(), VerificationResult::Valid);
    let root = opened.my_files.root_node();
    assert_eq!(name(root), "root");
    assert_eq!(root.kind, NodeKind::Folder);
    assert_eq!(root.parent, None);
    all_valid(root);

    let top = opened.list("/");
    assert_eq!(top.len(), 2);
    let documents = by_name(&top, "Documents");
    assert_eq!(documents.kind, NodeKind::Folder);
    assert_eq!(documents.state, NodeState::Active);
    assert_eq!(documents.revision, None);
    assert_eq!(
        documents.signatures.hash_key,
        Some(VerificationResult::Valid)
    );
    all_valid(documents);
    let photo = by_name(&top, "photo.jpg");
    assert_eq!(photo.kind, NodeKind::File);
    assert!(photo.revision.is_some());
    let attributes = photo.attributes.as_ref().unwrap();
    assert_eq!(attributes.size, Some(ByteCount::new(3)));
    assert_eq!(attributes.sha1.unwrap().to_string(), SHA1_A);
    assert_eq!(
        attributes.modification_time.unwrap().unix_seconds(),
        1_795_161_600
    );
    assert_eq!(photo.signatures.attributes, Some(VerificationResult::Valid));
    all_valid(photo);

    let second = opened.list("/Documents");
    assert_eq!(second.len(), 2);
    let notes = by_name(&second, "notes été.txt");
    let attributes = notes.attributes.as_ref().unwrap();
    assert_eq!(attributes.size, Some(ByteCount::new(56)));
    assert_eq!(attributes.sha1.unwrap().to_string(), SHA1_B);
    let time = attributes.modification_time.unwrap();
    assert_eq!(
        (time.unix_seconds(), time.nanoseconds()),
        (1_795_249_800, 123_456_700)
    );
    assert_eq!(notes.parent.as_ref(), Some(&documents.link_id));

    let third = opened.list("/Documents/Projets 2026/");
    let [report] = third.as_slice() else {
        panic!("{third:?}")
    };
    assert_eq!(name(report), "rapport.pdf");
    let attributes = report.attributes.as_ref().unwrap();
    assert_eq!(attributes.size, Some(ByteCount::new(1_000_000)));
    assert_eq!(attributes.sha1.unwrap().to_string(), SHA1_C);
    assert_eq!(
        attributes.modification_time.unwrap().unix_seconds(),
        1_795_342_530
    );
    all_valid(report);

    let resolved = opened
        .resolve("/Documents/Projets 2026/rapport.pdf")
        .unwrap();
    assert_eq!(resolved.node().link_id, report.link_id);
    assert!(resolved.folder().is_none());
}

#[test]
fn every_page_of_children_is_read() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        for index in 0..23 {
            drive.folder(&root, &format!("folder {index:02}")).unwrap();
        }
    }));
    opened.fake.set_children_page_size(5);

    let children = opened.list_root().unwrap();

    let mut names: Vec<String> = children
        .iter()
        .map(|child| name(child.node()).to_owned())
        .collect();
    names.sort();
    let expected: Vec<String> = (0..23).map(|index| format!("folder {index:02}")).collect();
    assert_eq!(names, expected);
    let pages: Vec<String> = opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.path.contains("/children"))
        .map(|request| request.path)
        .collect();
    // The real server sets `AnchorID` on the last page too (ticket 004): `More` alone ends the
    // listing, so a sixth request would be a bug.
    assert_eq!(pages.len(), 5, "{pages:?}");
    assert!(!pages[0].contains("AnchorID"));
    // Real IDs end in `==`: the anchor must travel encoded (the fake refuses a raw `=`).
    for page in &pages[1..] {
        let (_, anchor) = page.split_once("?AnchorID=").unwrap();
        assert!(
            anchor.ends_with("%3D%3D") && !anchor.contains('='),
            "{page}"
        );
    }
}

#[test]
fn a_single_page_with_an_anchor_but_no_more_is_the_whole_listing() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
        drive.folder(&root, "b").unwrap();
    }));

    assert_eq!(opened.list_root().unwrap().len(), 2);

    let pages = opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.path.contains("/children"))
        .count();
    assert_eq!(pages, 1);
}

#[test]
fn a_file_without_extended_attributes_is_listed_with_its_metadata_unknown() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive
            .file_without_attributes(&root, "old upload.bin")
            .unwrap();
    }));

    let children = opened.list_root().unwrap();

    let [child] = children.as_slice() else {
        panic!("{children:?}")
    };
    let node = child.node();
    assert_eq!(name(node), "old upload.bin");
    assert_eq!((node.kind, node.state), (NodeKind::File, NodeState::Active));
    assert!(node.revision.is_some());
    // Unknown, never guessed (and never an error: the real account has such a file).
    assert_eq!(node.attributes, Ok(Attributes::default()));
    assert!(node.is_readable());
    assert_eq!(node.signatures.attributes, None);
    assert_eq!(node.signatures.first_problem(), None);
}

#[test]
fn the_root_of_my_files_has_no_extended_attributes_like_the_real_one() {
    let opened = open(alice_with_drive(|_| {}));

    let root = opened.my_files.root_node();

    assert_eq!(root.attributes, Ok(Attributes::default()));
    assert_eq!(root.signatures.attributes, None);
    assert_eq!(root.signatures.first_problem(), None);
    assert!(opened.my_files.root().hash_key().is_ok());
    assert!(opened.list_root().unwrap().is_empty());
}

#[test]
fn more_than_a_batch_of_children_is_read_in_several_batches() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        for index in 0..130 {
            drive
                .file(
                    &root,
                    &format!("file {index:03}.txt"),
                    &spec(index, SHA1_A, "2026-11-20T08:00:00Z"),
                )
                .unwrap();
        }
    }));

    let children = opened.list_root().unwrap();

    assert_eq!(children.len(), 130);
    for child in &children {
        let node = child.node();
        let index: u64 = name(node)[5..8].parse().unwrap();
        assert_eq!(
            node.attributes.as_ref().unwrap().size,
            Some(ByteCount::new(index))
        );
    }
    let batches: Vec<usize> = opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path.ends_with("/links"))
        .map(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            body["LinkIDs"].as_array().unwrap().len()
        })
        .collect();
    assert_eq!(batches, [100, 30]);
}

#[test]
fn a_node_that_cannot_be_decrypted_is_listed_with_its_error() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, "readable").unwrap();
        drive
            .damaged(
                &root,
                "secret name",
                Some(&spec(1, SHA1_A, "2026-11-20T08:00:00Z")),
                Damage::UndecryptableName,
            )
            .unwrap();
        drive
            .damaged(&root, "locked folder", None, Damage::UndecryptableNodeKey)
            .unwrap();
        drive
            .damaged(&root, "forged", None, Damage::NameSignedByStranger)
            .unwrap();
    }));

    let children: Vec<RemoteNode> = opened
        .list_root()
        .unwrap()
        .into_iter()
        .map(ListedNode::into_node)
        .collect();

    assert_eq!(children.len(), 4, "no node may be omitted: {children:?}");
    let unreadable: Vec<&RemoteNode> = children.iter().filter(|node| node.name.is_err()).collect();
    let [unreadable] = unreadable.as_slice() else {
        panic!("{unreadable:?}")
    };
    assert!(matches!(unreadable.name, Err(NameError::Undecryptable(_))));
    assert_eq!(unreadable.kind, NodeKind::File);
    // Only the name is broken: the rest of the node is still read.
    assert!(unreadable.node_key.is_ok());
    assert!(unreadable.revision.is_some());
    assert_eq!(
        unreadable.attributes.as_ref().unwrap().size,
        Some(ByteCount::new(1))
    );
    assert!(!unreadable.is_readable());

    let locked = by_name(&children, "locked folder");
    assert!(locked.node_key.is_err());
    assert_eq!(locked.attributes, Err(AttributesError::NodeKeyUnavailable));
    assert_eq!(locked.signatures.node_key, None);

    let forged = by_name(&children, "forged");
    assert!(forged.is_readable());
    assert_eq!(
        forged.signatures.first_problem(),
        Some((SignedPart::Name, VerificationResult::NoKey))
    );
    all_valid(by_name(&children, "readable"));

    assert!(matches!(
        opened.resolve("/locked folder/anything"),
        Err(ResolvePathError::Locked { .. })
    ));
    match opened.resolve("/secret name") {
        Err(ResolvePathError::NotFound {
            unreadable_siblings,
            ..
        }) => assert_eq!(unreadable_siblings, 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_page_that_keeps_failing_fails_the_whole_listing() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        for index in 0..6 {
            drive.folder(&root, &format!("folder {index}")).unwrap();
        }
    }));
    opened.fake.set_children_page_size(3);
    opened
        .fake
        .fail_matching(|request| request.path.contains("AnchorID="), 503);

    let result = opened.list_root();

    match result {
        Err(ListFolderError::Request(RequestError::Send(SendError::Api { failure, attempts }))) => {
            assert_eq!(failure.status, 503);
            assert_eq!(attempts, 3, "retried within the policy, then given up");
        }
        other => panic!("expected the listing to fail, got {other:?}"),
    }
    assert!(
        !opened
            .fake
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/links")),
        "nothing is read of a listing that is not complete"
    );
}

#[test]
fn a_failing_batch_fails_the_whole_listing() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
    }));
    opened
        .fake
        .fail_matching(|request| request.path.ends_with("/links"), 503);

    assert!(matches!(
        opened.list_root(),
        Err(ListFolderError::Request(_))
    ));
}

#[test]
fn a_node_missing_from_its_batch_fails_the_listing_instead_of_vanishing() {
    let mut missing = String::new();
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, "kept").unwrap();
        missing = drive.folder(&root, "deleted meanwhile").unwrap();
    }));
    opened.fake.omit_from_batches(&missing);

    match opened.list_root() {
        Err(ListFolderError::Missing { link_id, .. }) => assert_eq!(link_id.as_str(), missing),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_batch_read_lost_in_transit_is_replayed() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
    }));
    let failed_once = AtomicBool::new(false);
    opened.fake.fail_matching(
        move |request| {
            request.path.ends_with("/links") && !failed_once.swap(true, Ordering::SeqCst)
        },
        503,
    );

    let children = opened.list_root().unwrap();

    assert_eq!(children.len(), 1);
    let batches = opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/links"))
        .count();
    assert_eq!(batches, 2, "a POST that only reads is replayed like a GET");
}

#[test]
fn drafts_are_listed_as_drafts() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive.draft(&root, "uploading.bin").unwrap();
    }));

    let children = opened.list_root().unwrap();

    let [draft] = children.as_slice() else {
        panic!("{children:?}")
    };
    assert_eq!(draft.node().state, NodeState::Draft);
    assert_eq!(draft.node().kind, NodeKind::File);
    assert_eq!(draft.node().revision, None);
    assert!(matches!(
        opened.resolve("/uploading.bin"),
        Err(ResolvePathError::NotFound { .. })
    ));
}

#[test]
fn paths_through_files_or_to_nothing_are_errors() {
    let opened = open(alice_with_drive(|drive| {
        let root = drive.root();
        drive
            .file(&root, "a.txt", &spec(1, SHA1_A, "2026-11-20T08:00:00Z"))
            .unwrap();
        drive.folder(&root, "Docs").unwrap();
    }));

    assert!(matches!(
        opened.resolve("/a.txt/b"),
        Err(ResolvePathError::NotAFolder { .. })
    ));
    // Exact comparison: no case folding.
    assert!(matches!(
        opened.resolve("/docs"),
        Err(ResolvePathError::NotFound { .. })
    ));
    assert!(matches!(opened.resolve("/"), Ok(Resolved::Root(_))));
}

#[test]
fn an_account_without_drive_is_reported_and_no_volume_is_created() {
    let fake = FakeProton::start(alice()).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();

    let result = open_my_files(&client, &account);

    assert!(matches!(result, Err(OpenMyFilesError::NoDriveVolume)));
    let after_keys: Vec<(String, String)> = fake
        .requests()
        .into_iter()
        .skip(2)
        .map(|request| (request.method, request.path))
        .collect();
    assert_eq!(
        after_keys,
        [("GET".to_owned(), "drive/v2/shares/my-files".to_owned())]
    );
}
