//! Reading "My files" against the fake server, whose trees are encrypted with `proton_rpgp`
//! directly (cross-implementation check).

#![cfg(test)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};

use common::{KEY_PASSPHRASE, alice, alice_with_drive, fast_policy, memory_client};
use fake_proton::{
    ContentOptions, Damage, DriveBuilder, FakeAddress, FakeAddressKey, FakeProton, FakeUser,
    FakeUserKey, FileSpec, Forgery, KeyMaterial, Transplant, address_key_with_token,
    inactive_address_key, other_user, user_key,
};
use pdrive_proton::account::{
    AccountKeys, ByteCount, KeyUnlockFailure, UnlockAddressKeyError, fetch_user_info,
    unlock_account_keys,
};
use pdrive_proton::api::SendError;
use pdrive_proton::crypto::{UnlockWithEncryptedPassphraseError, VerificationResult};
use pdrive_proton::drive::{
    Attributes, AttributesError, BrokenLink, ChainPart, CreateFolderError, CreateFolderInError,
    DisplayPath, DownloadError, DownloadSeenError, DriveClient, KeyChain, ListFolderError,
    ListedNode, MoveNodeError, MyFiles, NameError, NewName, NodeKind, NodeState, OpenMyFilesError,
    RemoteNode, RenameError, ResolvePathError, Resolved, SignatureFault, SignedPart, list_folder,
    open_my_files, resolve_path,
};
use pdrive_proton::sandbox::Sandbox;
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
    // The real server sets `AnchorID` on the last page too: `More` alone ends the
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

// ----- Keys that vouch for nothing, and a password reset -----

const EMAIL: &str = "alice@proton.test";

/// The keys of an account some of whose keys are not authenticated, each with its unlocked key
/// to sign with as a server, or a past client, would have.
struct Keys {
    /// The address key everything is normally signed with.
    current: KeyMaterial,
    /// Inactive since a password reset, never reactivated.
    retired: KeyMaterial,
    /// Active, but its token is encrypted to the user key of before the reset: it cannot be
    /// unlocked, so nothing says it is the account's.
    locked: KeyMaterial,
    /// Active and unlocked, but flagged compromised (`Flags` without bit 1).
    compromised: KeyMaterial,
    /// The user key and its address key of before a reset, reactivated: active, not primary,
    /// the user key locked with the current key passphrase.
    reactivated: KeyMaterial,
    /// Active, and its token decrypts, but the token is a contact card the user key signed in
    /// Proton Contacts, its signature moved over: a key the server made.
    planted: KeyMaterial,
}

/// A contact card as Proton Contacts signs it with the user key and stores it in clear: data
/// the server holds with a valid signature by the account.
const SIGNED_CARD: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Someone\r\nEND:VCARD";

/// A calendar event part as Proton Calendar signs it with the address key and stores it in
/// clear: UTF-8 text the server holds with a valid signature by the account.
const SIGNED_EVENT: &str =
    "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:event@proton.test\r\nEND:VEVENT\r\nEND:VCALENDAR";

/// Alice after a password reset whose previous keys she reactivated only in part, with "My
/// files" built by `build` (its share and root signed with [`Keys::current`]).
fn alice_after_a_reset(build: impl FnOnce(&mut DriveBuilder, &Keys)) -> FakeUser {
    let (current_user_key, current_user) =
        user_key("fake-user-key-1", EMAIL, KEY_PASSPHRASE).unwrap();
    let (gone_user_key, gone_user) =
        user_key("fake-user-key-0", EMAIL, b"the password before the reset").unwrap();
    let (reactivated_user_key, reactivated_user) =
        user_key("fake-user-key-2", EMAIL, KEY_PASSPHRASE).unwrap();
    let address_key = |id: &str, encrypt_to: &KeyMaterial, sign_with: &KeyMaterial| {
        inactive_address_key(id, EMAIL, encrypt_to, sign_with).unwrap()
    };
    let (current_key, current) = address_key("fake-address-key-1", &current_user, &current_user);
    let (retired_key, retired) = address_key("fake-address-key-0", &gone_user, &gone_user);
    let (locked_key, locked) = address_key("fake-address-key-2", &gone_user, &gone_user);
    let (compromised_key, compromised) =
        address_key("fake-address-key-3", &current_user, &current_user);
    let (reactivated_key, reactivated) =
        address_key("fake-address-key-4", &reactivated_user, &current_user);
    let (planted_key, planted) = address_key_with_token(
        "fake-address-key-5",
        EMAIL,
        &current_user,
        SIGNED_CARD,
        &current_user.sign_detached(SIGNED_CARD.as_bytes()).unwrap(),
    )
    .unwrap();
    let keys = Keys {
        current,
        retired,
        locked,
        compromised,
        reactivated,
        planted,
    };
    let mut builder = DriveBuilder::new(&keys.current, "fake-address-1", EMAIL).unwrap();
    build(&mut builder, &keys);
    FakeUser {
        user_keys: vec![
            current_user_key,
            FakeUserKey {
                primary: false,
                active: false,
                ..gone_user_key
            },
            FakeUserKey {
                primary: false,
                ..reactivated_user_key
            },
        ],
        addresses: vec![FakeAddress {
            id: "fake-address-1".to_owned(),
            email: EMAIL.to_owned(),
            status: 1,
            order: 1,
            keys: vec![
                FakeAddressKey {
                    primary: true,
                    active: true,
                    ..current_key
                },
                retired_key,
                FakeAddressKey {
                    active: true,
                    ..locked_key
                },
                FakeAddressKey {
                    active: true,
                    flags: 2,
                    ..compromised_key
                },
                FakeAddressKey {
                    active: true,
                    ..reactivated_key
                },
                FakeAddressKey {
                    primary: false,
                    ..planted_key
                },
            ],
        }],
        drive: Some(builder.build()),
        ..alice()
    }
}

fn drive_client(opened: &Opened) -> DriveClient<'_> {
    DriveClient::new(
        &opened.client,
        &opened.account,
        &opened.my_files,
        Sandbox::Unrestricted,
    )
}

/// `POST drive/v2/volumes/{id}/links`: a batch read despite its method.
fn is_links_batch(method: &str, path: &str) -> bool {
    method == "POST"
        && matches!(
            path.split('/').collect::<Vec<_>>().as_slice(),
            ["drive", "v2", "volumes", _, "links"]
        )
}

fn writes(opened: &Opened) -> Vec<(String, String)> {
    opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| {
            request.method != "GET" && !is_links_batch(&request.method, &request.path)
        })
        .map(|request| (request.method, request.path))
        .collect()
}

/// Which of the [`Keys`] signs.
type Signer = fn(&Keys) -> &KeyMaterial;

/// An inactive key, an active key that does not unlock, a key flagged compromised, and a key
/// whose token signature was moved from a contact card are the server's word alone. A share passphrase, a node passphrase or a manifest signed by one of
/// them verifies nothing: read and reported, never written under nor downloaded. The inactive
/// and the compromised ones are named for what they are.
#[test]
fn keys_that_are_not_authenticated_vouch_for_nothing() {
    let unknown = SignatureFault::UnknownSigner {
        claimed: Some(EMAIL.to_owned()),
    };
    let cases: [(Signer, SignatureFault); 4] = [
        (|keys| &keys.retired, SignatureFault::RetiredKey),
        (|keys| &keys.locked, unknown.clone()),
        (|keys| &keys.compromised, SignatureFault::CompromisedKey),
        (|keys| &keys.planted, unknown),
    ];
    for (signer, fault) in cases {
        let opened = open(alice_after_a_reset(|builder, keys| {
            let root = builder.root();
            builder.sign_with(signer(keys));
            builder.folder(&root, "folder").unwrap();
            builder
                .file_with_content(&root, "file", b"content", &ContentOptions::current())
                .unwrap();
            builder.forge_share(&Forgery::Key(signer(keys))).unwrap();
        }));
        let share = BrokenLink {
            node: None,
            part: ChainPart::Share,
            fault: fault.clone(),
        };
        assert_eq!(opened.my_files.root().writable(), Err(share.clone()));
        let children = opened.list_root().unwrap();
        let folder = children
            .iter()
            .find(|child| child.folder().is_some())
            .unwrap();
        let file = children
            .iter()
            .find(|child| child.folder().is_none())
            .unwrap();
        // Read all the same, and reported.
        assert_eq!(name(folder.node()), "folder");
        assert_eq!(
            folder.node().signatures.node_key,
            Some(VerificationResult::NoKey)
        );
        assert_eq!(folder.node().chain, KeyChain::Broken(share.clone()));
        let drive = drive_client(&opened);
        let before = writes(&opened);

        match drive.create_folder(
            folder.folder().unwrap(),
            &NewName::new("x".to_owned()).unwrap(),
        ) {
            Err(CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))) => {
                assert_eq!(link, share);
            }
            other => panic!("{other:?}"),
        }
        let mut written = Vec::new();
        match drive.download(file.node(), opened.my_files.root(), &mut written) {
            Err(DownloadError::Seen(DownloadSeenError::Unauthenticated(link))) => {
                assert_eq!(link, share);
            }
            other => panic!("{other:?}"),
        }
        assert!(written.is_empty());
        assert_eq!(writes(&opened), before);
    }
}

/// Below a sound share: the node a key that is not authenticated signed is the first
/// broken link, its siblings are untouched.
#[test]
fn a_node_signed_by_a_retired_key_is_named_and_nothing_is_written_under_it() {
    let opened = open(alice_after_a_reset(|builder, keys| {
        let root = builder.root();
        builder.folder(&root, "sound").unwrap();
        builder.sign_with(&keys.retired);
        builder.folder(&root, "retired").unwrap();
    }));
    let children: Vec<RemoteNode> = opened
        .list_root()
        .unwrap()
        .into_iter()
        .map(ListedNode::into_node)
        .collect();
    let retired = by_name(&children, "retired");
    assert_eq!(by_name(&children, "sound").chain, KeyChain::Authenticated);
    assert_eq!(
        retired.chain,
        KeyChain::Broken(BrokenLink {
            node: Some(retired.link_id.clone()),
            part: ChainPart::NodeKey,
            fault: SignatureFault::RetiredKey,
        })
    );
    let message = retired.chain.check().unwrap_err().to_string();
    assert!(
        message.contains("is by a key retired by a password reset and not recovered"),
        "{message}"
    );
    let retired_folder = opened.resolve("/retired").unwrap();
    let before = writes(&opened);
    match drive_client(&opened).create_folder(
        retired_folder.folder().unwrap(),
        &NewName::new("x".to_owned()).unwrap(),
    ) {
        Err(CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))) => {
            assert_eq!(link.fault, SignatureFault::RetiredKey);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(writes(&opened), before);
}

/// Password reset, stage 1: the account's keys are new, the volume's passphrases still
/// encrypted to the previous ones. A named stop, after reads only: no volume is created (which
/// would give Drive a new, empty root) and nothing is written.
#[test]
fn a_drive_locked_by_a_password_reset_is_a_named_stop_and_nothing_is_written() {
    let (old_user_key, old_user) =
        user_key("fake-user-key-0", EMAIL, b"the password before the reset").unwrap();
    let (old_address_key, old_address) =
        inactive_address_key("fake-address-key-0", EMAIL, &old_user, &old_user).unwrap();
    let mut builder = DriveBuilder::new(&old_address, "fake-address-1", EMAIL).unwrap();
    let root = builder.root();
    builder.folder(&root, "before the reset").unwrap();
    let mut user = alice();
    user.user_keys.push(FakeUserKey {
        primary: false,
        active: false,
        ..old_user_key
    });
    user.addresses[0].keys.push(old_address_key);
    user.drive = Some(builder.build());
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();

    let error = open_my_files(&client, &account).unwrap_err();

    assert!(matches!(error, OpenMyFilesError::DriveLocked), "{error:?}");
    assert!(error.to_string().contains("password reset"), "{error}");
    assert!(
        fake.requests()
            .iter()
            .all(|request| request.method == "GET"),
        "{:?}",
        fake.requests()
    );
}

/// Password reset, stages 3 and 4: the previous keys reactivated (the user key active but not
/// primary, its address key with a token signed by the current user key), and the files
/// restored in a folder signed by the current key, everything below it by the reactivated one.
/// All of it is authenticated: read, written and downloaded like any other.
#[test]
fn a_tree_restored_after_a_reset_with_reactivated_keys_verifies_and_is_writable() {
    let content = b"written before the reset".to_vec();
    let opened = open(alice_after_a_reset(|builder, keys| {
        let root = builder.root();
        let restored = builder.folder(&root, "Restored files").unwrap();
        builder.sign_with(&keys.reactivated);
        builder.folder(&restored, "photos").unwrap();
        builder
            .file_with_content(&restored, "notes.txt", &content, &ContentOptions::current())
            .unwrap();
    }));
    // Only the key whose token no active key decrypts and the planted one fail; the inactive
    // one is not tried.
    assert_eq!(
        opened.account.failures().len(),
        2,
        "{:?}",
        opened.account.failures()
    );
    let restored = opened.list("/Restored files");
    let drive = drive_client(&opened);
    let parent = opened.resolve("/Restored files").unwrap();
    for node in &restored {
        all_valid(node);
        assert_eq!(node.chain, KeyChain::Authenticated, "{}", name(node));
    }

    let mut written = Vec::new();
    drive
        .download(
            by_name(&restored, "notes.txt"),
            parent.folder().unwrap(),
            &mut written,
        )
        .unwrap();
    assert_eq!(written, content);
    let photos = opened.resolve("/Restored files/photos").unwrap();
    drive
        .create_folder(
            photos.folder().unwrap(),
            &NewName::new("after the reset".to_owned()).unwrap(),
        )
        .unwrap();
}

/// The planted key's token decrypts, and its signature is valid: by the user key, over a
/// contact card. Only the token's shape tells it is not a token: the key is refused and
/// verifies nothing.
#[test]
fn a_token_signature_moved_from_a_contact_card_unlocks_no_key() {
    let opened = open(alice_after_a_reset(|_, _| {}));

    assert!(
        opened.account.failures().iter().any(|failure| matches!(
            failure,
            KeyUnlockFailure::AddressKey {
                error: UnlockAddressKeyError::TokenShape,
                ..
            }
        )),
        "{:?}",
        opened.account.failures()
    );
    let address = &opened.account.addresses()[0];
    // The current, compromised (still decrypting) and reactivated keys; never the planted one.
    assert_eq!(address.keys().len(), 3);
    assert_eq!(address.verification_keys().len(), 2);
}

/// A key the server made, locked with a text the address key signed elsewhere (a calendar
/// event part) and served with that signature: the signature is valid, the passphrase is not
/// the shape a Proton client generates, so the key vouches for nothing: for a node and for the
/// share alike.
#[test]
fn a_passphrase_signature_moved_from_other_signed_text_authenticates_nothing() {
    let opened = open(alice_after_a_reset(|builder, keys| {
        let root = builder.root();
        builder.transplant_next_passphrase(Transplant {
            plaintext: SIGNED_EVENT.to_owned(),
            signature: keys.current.sign_detached(SIGNED_EVENT.as_bytes()).unwrap(),
        });
        builder.folder(&root, "planted").unwrap();
    }));
    let children: Vec<RemoteNode> = opened
        .list_root()
        .unwrap()
        .into_iter()
        .map(ListedNode::into_node)
        .collect();
    let planted = by_name(&children, "planted");
    assert_eq!(
        planted.signatures.node_key,
        Some(VerificationResult::UnexpectedContent)
    );
    let expected = BrokenLink {
        node: Some(planted.link_id.clone()),
        part: ChainPart::NodeKey,
        fault: SignatureFault::UnexpectedContent,
    };
    assert_eq!(planted.chain, KeyChain::Broken(expected.clone()));
    let folder = opened.resolve("/planted").unwrap();
    let before = writes(&opened);
    match drive_client(&opened).create_folder(
        folder.folder().unwrap(),
        &NewName::new("x".to_owned()).unwrap(),
    ) {
        Err(CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))) => {
            assert_eq!(link, expected);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(writes(&opened), before);

    // The share.
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", EMAIL, KEY_PASSPHRASE).unwrap();
    let transplant = Transplant {
        plaintext: SIGNED_EVENT.to_owned(),
        signature: address_key.sign_detached(SIGNED_EVENT.as_bytes()).unwrap(),
    };
    let builder =
        DriveBuilder::with_transplanted_share(&address_key, "fake-address-1", EMAIL, &transplant)
            .unwrap();
    let opened = open(FakeUser {
        drive: Some(builder.build()),
        ..user
    });
    assert_eq!(
        opened.my_files.root().writable(),
        Err(BrokenLink {
            node: None,
            part: ChainPart::Share,
            fault: SignatureFault::UnexpectedContent,
        })
    );
}

/// A hash key is signed by the folder's own key, and is 32 bytes (C#) or a passphrase (JS).
/// Under a folder: a hash key signed by the address key (a manifest's 32 bytes and signature
/// would pass for one), by a key that is not the account's, or by the folder's key but of
/// another shape, leaves the folder unwritable. The address key is refused there even over a
/// passphrase-shaped hash key, as older mobile clients signed it: a decision, named as such
/// (`DEVELOPER_GUIDE` § Known limits). At the root of the share, the address key is accepted,
/// as the C# SDK signs it there (a limit, same section).
#[test]
fn a_hash_key_not_signed_by_its_folder_or_not_of_a_generated_shape_is_refused() {
    let mut ids = Vec::new();
    let stranger = other_user(EMAIL).unwrap();
    let opened = open(alice_after_a_reset(|builder, keys| {
        let root = builder.root();
        for name in [
            "by-address-key",
            "wrong-shape",
            "by-older-mobile",
            "by-stranger",
        ] {
            ids.push(builder.folder(&root, name).unwrap());
        }
        builder
            .forge_hash_key(&ids[0], &[7; 32], Some(&keys.current))
            .unwrap();
        builder.forge_hash_key(&ids[1], b"short", None).unwrap();
        // 32 bytes in base64, as the older mobile clients made it, by the address key.
        let mobile = format!("{}=", "A".repeat(43));
        builder
            .forge_hash_key(&ids[2], mobile.as_bytes(), Some(&keys.current))
            .unwrap();
        builder
            .forge_hash_key(&ids[3], mobile.as_bytes(), Some(&stranger))
            .unwrap();
        builder
            .forge_hash_key(&root, &[9; 32], Some(&keys.current))
            .unwrap();
    }));

    for (path, fault) in [
        ("/by-address-key", SignatureFault::AddressKeyNotNodeKey),
        ("/wrong-shape", SignatureFault::UnexpectedContent),
        ("/by-older-mobile", SignatureFault::AddressKeyNotNodeKey),
        ("/by-stranger", SignatureFault::NotByNodeKey),
    ] {
        let folder = opened.resolve(path).unwrap();
        assert_eq!(
            folder.folder().unwrap().writable(),
            Err(BrokenLink {
                node: Some(folder.node().link_id.clone()),
                part: ChainPart::HashKey,
                fault,
            }),
            "{path}"
        );
    }
    assert_eq!(opened.my_files.root().writable(), Ok(()));
    // Named for what it is: the account's own key, not a foreign one.
    let message = opened
        .resolve("/by-older-mobile")
        .unwrap()
        .folder()
        .unwrap()
        .writable()
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("is by the account's address key instead of the folder's own key"),
        "{message}"
    );
}

/// A share passphrase none of the address's keys opens is a reset's doing only if the address
/// has inactive keys; otherwise it is named for what it is, not as a locked Drive.
#[test]
fn a_share_no_key_opens_without_a_reset_is_not_called_locked() {
    let (user, _) = FakeUser::generated_with_address_key("alice", EMAIL, KEY_PASSPHRASE).unwrap();
    let stranger = other_user(EMAIL).unwrap();
    let builder = DriveBuilder::new(&stranger, "fake-address-1", EMAIL).unwrap();
    let fake = FakeProton::start(FakeUser {
        drive: Some(builder.build()),
        ..user
    })
    .unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();

    let error = open_my_files(&client, &account).unwrap_err();

    assert!(
        matches!(
            error,
            OpenMyFilesError::ShareKey(UnlockWithEncryptedPassphraseError::Passphrase(_))
        ),
        "{error:?}"
    );
}

/// A rename or a move reuses the current name's session key. A name message the server made
/// around a signature by the address key over other data passes the signature check: the name
/// must also be one Linux can hold and the very name the caller saw. Here: binary data (a
/// manifest is), and a name swapped since the listing (another node's, validly signed).
#[test]
fn a_name_that_is_not_the_one_seen_is_neither_renamed_nor_moved() {
    let mut ids = Vec::new();
    let opened = open(alice_after_a_reset(|builder, keys| {
        let root = builder.root();
        for name in ["binary", "swapped", "other", "target"] {
            ids.push(builder.folder(&root, name).unwrap());
        }
        builder
            .forge_name(&ids[0], &[0xff; 32], &keys.current)
            .unwrap();
    }));
    let listed = opened.list_root().unwrap();
    let node = |link_id: &str| {
        listed
            .iter()
            .find(|child| child.node().link_id.as_str() == link_id)
            .unwrap()
    };
    let (binary, swapped, target) = (node(&ids[0]), node(&ids[1]), node(&ids[3]));
    assert_eq!(
        binary.node().signatures.name,
        Some(VerificationResult::Valid)
    );
    let (swapped_id, other_id) = (ids[1].clone(), ids[2].clone());
    opened
        .fake
        .change_drive(|drive| {
            let other_name = drive
                .links
                .iter()
                .find(|link| link.link_id == other_id)
                .unwrap()
                .name
                .clone();
            let link = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == swapped_id)
                .unwrap();
            link.name = other_name;
        })
        .unwrap();
    let drive = drive_client(&opened);
    let root = opened.my_files.root();
    let before = writes(&opened);

    for victim in [binary, swapped] {
        let expected = BrokenLink {
            node: Some(victim.node().link_id.clone()),
            part: ChainPart::Name,
            fault: SignatureFault::UnexpectedContent,
        };
        match drive.rename(
            victim.node(),
            root,
            &NewName::new("new".to_owned()).unwrap(),
        ) {
            Err(RenameError::Unauthenticated(link)) => assert_eq!(link, expected),
            other => panic!("{other:?}"),
        }
        match drive.move_node(
            victim.node(),
            root,
            target.folder().unwrap(),
            &NewName::new("moved".to_owned()).unwrap(),
        ) {
            Err(MoveNodeError::Unauthenticated(link)) => assert_eq!(link, expected),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(writes(&opened), before);
}
