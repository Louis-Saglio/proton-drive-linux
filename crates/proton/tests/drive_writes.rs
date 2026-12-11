//! Metadata writes and the sandbox guard, against the fake server. What pdrive writes is read
//! back twice: by pdrive's own listing, and by the account factory of the fake
//! (`fake_proton::inspect_node`), which decrypts it with `proton_rpgp` directly, as an official
//! client would.

#![cfg(test)]

mod common;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{
    Damage, FakeProton, FileSpec, Forgery, InspectedNode, KeyMaterial, RecordedRequest,
    SignatureCheck, inspect_node,
};
use pdrive_proton::account::{AccountKeys, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::{ApiCode, Method, Route, SendError};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    BatchOutcome, BrokenLink, ChainPart, ChangeTrashStateError, CheckDownloadError,
    CreateFolderError, CreateFolderInError, CreateTestFolderError, DriveClient, KeyChain,
    ListedNode, MAX_NODES_PER_BATCH, MoveNodeError, MyFiles, NewName, NodeKind, NodeState,
    RemoteNode, RenameError, SignatureFault, TrashError, UnlockedFolder, create_test_folder,
    list_folder, open_my_files,
};
use pdrive_proton::ids::LinkId;
use pdrive_proton::sandbox::{
    AncestryRefusal, PrecheckDestinationRefusal, PrecheckNodeRefusal, Sandbox, TEST_FOLDER_NAME,
};
use pdrive_proton::session::{AuthenticatedClient, RequestError};

struct Opened {
    fake: FakeProton,
    address_key: KeyMaterial,
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open(build: impl FnOnce(&mut fake_proton::DriveBuilder)) -> Opened {
    let (user, address_key) = alice_with_drive_and_key(build);
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();
    let my_files = open_my_files(&client, &account).unwrap();
    Opened {
        fake,
        address_key,
        client,
        account,
        my_files,
    }
}

fn name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

fn id(text: &str) -> LinkId {
    LinkId::new(text.to_owned()).unwrap()
}

impl Opened {
    fn drive(&self) -> DriveClient<'_> {
        DriveClient::new(
            &self.client,
            &self.account,
            &self.my_files,
            Sandbox::Unrestricted,
        )
    }

    fn sandboxed(&self, test_folder: &str) -> DriveClient<'_> {
        DriveClient::new(
            &self.client,
            &self.account,
            &self.my_files,
            Sandbox::TestFolder(id(test_folder)),
        )
    }

    fn root(&self) -> &UnlockedFolder {
        self.my_files.root()
    }

    fn list(&self, folder: &UnlockedFolder) -> Vec<ListedNode> {
        list_folder(&self.client, &self.account, &self.my_files, folder).unwrap()
    }

    /// The child of `folder` called `wanted`, whatever its state.
    fn child(&self, folder: &UnlockedFolder, wanted: &str) -> ListedNode {
        self.list(folder)
            .into_iter()
            .find(|child| {
                child
                    .node()
                    .name
                    .as_ref()
                    .is_ok_and(|name| name.as_str() == wanted)
            })
            .unwrap_or_else(|| panic!("{wanted} not listed"))
    }

    fn names(&self, folder: &UnlockedFolder) -> Vec<String> {
        let mut names: Vec<String> = self
            .list(folder)
            .iter()
            .filter(|child| child.node().state == NodeState::Active)
            .map(|child| child.node().name.as_ref().unwrap().as_str().to_owned())
            .collect();
        names.sort();
        names
    }

    fn inspect(&self, link_id: &LinkId) -> InspectedNode {
        inspect_node(
            &self.fake.drive().unwrap(),
            &self.address_key,
            link_id.as_str(),
        )
        .unwrap()
    }

    fn request_count(&self) -> usize {
        self.fake.requests().len()
    }

    /// Requests sent after the first `since`, other than reads.
    fn writes_since(&self, since: usize) -> Vec<RecordedRequest> {
        self.fake
            .requests()
            .into_iter()
            .skip(since)
            .filter(|request| {
                // `POST drive/v2/volumes/{id}/links` is a batch read despite its method.
                let is_links_batch = request.method == "POST"
                    && matches!(
                        request.path.split('/').collect::<Vec<_>>().as_slice(),
                        ["drive", "v2", "volumes", _, "links"]
                    );
                !(request.method == "GET" || is_links_batch)
            })
            .collect()
    }
}

fn readable_and_signed(node: &RemoteNode) {
    assert!(node.is_readable(), "{node:?}");
    assert_eq!(node.signatures.first_problem(), None, "{node:?}");
    assert_eq!(node.signatures.node_key, Some(VerificationResult::Valid));
    assert_eq!(node.signatures.name, Some(VerificationResult::Valid));
}

/// Signatures and `NameHash` as an official client checks them. (The passphrase format of what
/// pdrive creates is checked separately: `sdk_format`.)
fn well_formed(inspected: &InspectedNode, expected_name: &str) {
    assert_eq!(inspected.name, expected_name);
    assert_eq!(
        inspected.passphrase_signature,
        SignatureCheck::Valid,
        "{inspected:?}"
    );
    assert_eq!(
        inspected.name_signature,
        SignatureCheck::Valid,
        "{inspected:?}"
    );
    assert!(inspected.name_hash_matches, "{inspected:?}");
}

/// P1 (docs/protocol/03-cryptography.md § Primitives): 32 random bytes as standard base64 with
/// padding, 44 characters.
fn sdk_format(text: &[u8]) -> bool {
    text.len() == 44
        && text.ends_with(b"=")
        && text
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

fn spec() -> FileSpec {
    FileSpec {
        size: 3,
        sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
        modification_time: "2026-11-20T08:00:00.000Z".to_owned(),
    }
}

fn api_code(error: &RequestError) -> Option<ApiCode> {
    match error {
        RequestError::Send(SendError::Api { failure, .. }) => failure.code,
        RequestError::SessionExpired
        | RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_)
        | RequestError::Send(_) => None,
    }
}

// ----- An unauthenticated key chain -----

/// The fault a write must name: `part` of node `node` (`None`: the share) is by a key that is
/// not the account's.
fn by_stranger(node: Option<&LinkId>, part: ChainPart) -> BrokenLink {
    BrokenLink {
        node: node.cloned(),
        part,
        fault: SignatureFault::UnknownSigner {
            claimed: Some("alice@proton.test".to_owned()),
        },
    }
}

/// A share key the server made itself, its passphrase signed by a key of its own.
/// Everything still reads (the server holds the key, so it reads too), and is reported; nothing
/// is written under it, before a single request: what pdrive would encrypt there, the server
/// could read.
#[test]
fn nothing_is_written_under_a_share_key_the_account_never_signed() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
        drive.folder(&root, "b").unwrap();
        drive.forge_share(&Forgery::Stranger).unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");
    let b = opened.child(opened.root(), "b");
    let expected = by_stranger(None, ChainPart::Share);
    assert_eq!(opened.root().writable(), Err(expected.clone()));
    assert_eq!(a.node().chain, KeyChain::Broken(expected.clone()));
    assert_eq!(opened.names(opened.root()), ["a", "b"]);
    let before = opened.request_count();

    match drive.create_folder(opened.root(), &name("new")) {
        Err(CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))) => {
            assert_eq!(link, expected);
        }
        other => panic!("{other:?}"),
    }
    match drive.rename(a.node(), opened.root(), &name("c")) {
        Err(RenameError::Unauthenticated(link)) => assert_eq!(link, expected),
        other => panic!("{other:?}"),
    }
    match drive.move_node(a.node(), opened.root(), b.folder().unwrap(), &name("a")) {
        Err(MoveNodeError::Unauthenticated(link)) => assert_eq!(link, expected),
        other => panic!("{other:?}"),
    }
    assert_eq!(opened.request_count(), before);
}

/// One level down: a folder key the server swapped for its own, its passphrase signed
/// by a key of its own. Its siblings stay writable; nothing is created, renamed or moved in or
/// under it, and it is not moved either (the move would carry the forged key into a sound
/// folder). Trashing it encrypts nothing, and stays allowed.
#[test]
fn nothing_is_written_under_a_node_key_the_account_never_signed() {
    let mut forged = String::new();
    let opened = open(|drive| {
        let root = drive.root();
        forged = drive.folder(&root, "forged").unwrap();
        drive.folder(&forged, "inner").unwrap();
        drive.folder(&root, "sound").unwrap();
        drive.forge_node(&forged, &Forgery::Stranger).unwrap();
    });
    let drive = opened.drive();
    let forged_folder = opened.child(opened.root(), "forged");
    let sound = opened.child(opened.root(), "sound");
    let inner = opened.child(forged_folder.folder().unwrap(), "inner");
    let expected = by_stranger(Some(&id(&forged)), ChainPart::NodeKey);
    assert_eq!(
        forged_folder.node().chain,
        KeyChain::Broken(expected.clone())
    );
    assert_eq!(inner.node().chain, KeyChain::Broken(expected.clone()));
    assert_eq!(sound.node().chain, KeyChain::Authenticated);
    let before = opened.request_count();

    match drive.create_folder(forged_folder.folder().unwrap(), &name("new")) {
        Err(CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))) => {
            assert_eq!(link, expected);
        }
        other => panic!("{other:?}"),
    }
    match drive.move_node(
        sound.node(),
        opened.root(),
        forged_folder.folder().unwrap(),
        &name("sound"),
    ) {
        Err(MoveNodeError::Unauthenticated(link)) => assert_eq!(link, expected),
        other => panic!("{other:?}"),
    }
    match drive.move_node(
        forged_folder.node(),
        opened.root(),
        sound.folder().unwrap(),
        &name("forged"),
    ) {
        Err(MoveNodeError::Unauthenticated(link)) => assert_eq!(link, expected),
        other => panic!("{other:?}"),
    }
    match drive.rename(inner.node(), forged_folder.folder().unwrap(), &name("x")) {
        Err(RenameError::Unauthenticated(link)) => assert_eq!(link, expected),
        other => panic!("{other:?}"),
    }
    assert_eq!(opened.request_count(), before);

    drive
        .create_folder(sound.folder().unwrap(), &name("still writable"))
        .unwrap();
    let report = drive.trash(&[forged_folder.node()]).unwrap();
    assert_eq!(report, [(id(&forged), BatchOutcome::Done)]);
}

/// A rename or a move reuses the current name's session key: under a name the server wrote
/// (unsigned, or signed by a key of its own), the new name would be encrypted with a key the
/// server knows. Nothing is sent, whatever the node's `CreateTime` (a 2020 one included: the
/// server sets it too).
#[test]
fn a_name_the_account_never_signed_is_neither_renamed_nor_moved() {
    let mut ids = Vec::new();
    let opened = open(|drive| {
        let root = drive.root();
        for (name, damage) in [
            ("unsigned", Damage::UnsignedName),
            ("by-stranger", Damage::NameSignedByStranger),
        ] {
            ids.push(drive.damaged(&root, name, None, damage).unwrap());
        }
        drive.folder(&root, "target").unwrap();
    });
    // Created before names were signed, as the server says: the server says so alone.
    let unsigned = ids[0].clone();
    opened
        .fake
        .change_drive(|drive| {
            for link in &mut drive.links {
                if link.link_id == unsigned {
                    link.create_time = 1_577_836_800;
                }
            }
        })
        .unwrap();
    let drive = opened.drive();
    let target = opened.child(opened.root(), "target");
    let before = opened.request_count();

    for (wanted, fault) in [
        ("unsigned", SignatureFault::Missing),
        (
            "by-stranger",
            SignatureFault::UnknownSigner {
                claimed: Some("alice@proton.test".to_owned()),
            },
        ),
    ] {
        let node = opened.child(opened.root(), wanted);
        assert_eq!(node.node().chain, KeyChain::Authenticated, "{wanted}");
        let expected = BrokenLink {
            node: Some(node.node().link_id.clone()),
            part: ChainPart::Name,
            fault,
        };
        match drive.rename(node.node(), opened.root(), &name("renamed")) {
            Err(RenameError::Unauthenticated(link)) => assert_eq!(link, expected),
            other => panic!("{other:?}"),
        }
        match drive.move_node(
            node.node(),
            opened.root(),
            target.folder().unwrap(),
            &name(wanted),
        ) {
            Err(MoveNodeError::Unauthenticated(link)) => assert_eq!(link, expected),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(opened.writes_since(before), []);
}

// ----- Creating a folder -----

#[test]
fn a_created_folder_is_readable_by_the_account_factory_and_by_pdrive() {
    let opened = open(|_| {});
    let drive = opened.drive();
    let before = opened.request_count();

    let created = drive
        .create_folder(opened.root(), &name("Été 2026 — photos"))
        .unwrap();

    let node = created.node();
    assert_eq!(node.name.as_ref().unwrap().as_str(), "Été 2026 — photos");
    assert_eq!(
        (node.kind, node.state),
        (NodeKind::Folder, NodeState::Active)
    );
    assert_eq!(node.parent.as_ref(), Some(opened.root().link_id()));
    readable_and_signed(node);
    assert_eq!(node.signatures.hash_key, Some(VerificationResult::Valid));
    // Exactly one write, with the fields both SDKs send, signed by the share's address.
    let writes = opened.writes_since(before);
    let [create] = writes.as_slice() else {
        panic!("{writes:?}")
    };
    assert_eq!(
        (create.method.as_str(), create.path.as_str()),
        (
            "POST",
            format!("drive/v2/volumes/{}/folders", opened.my_files.volume()).as_str()
        )
    );
    let body: serde_json::Value = serde_json::from_slice(&create.body).unwrap();
    let mut fields: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "Hash",
            "Name",
            "NodeHashKey",
            "NodeKey",
            "NodePassphrase",
            "NodePassphraseSignature",
            "ParentLinkID",
            "SignatureEmail",
        ]
    );
    assert_eq!(body["SignatureEmail"], "alice@proton.test");

    // The official way of reading it: from the share down, with proton_rpgp alone.
    let inspected = opened.inspect(&node.link_id);
    well_formed(&inspected, "Été 2026 — photos");
    assert!(sdk_format(&inspected.passphrase), "{inspected:?}");
    assert_eq!(inspected.hash_key_signature, Some(SignatureCheck::Valid));
    assert!(inspected.hash_key.as_deref().is_some_and(sdk_format));

    // pdrive lists it like any other folder, and its keys work: a folder made inside it is
    // readable too.
    let listed = opened.child(opened.root(), "Été 2026 — photos");
    assert_eq!(listed.node().link_id, node.link_id);
    assert_eq!(listed.node().name_hash, node.name_hash);
    readable_and_signed(listed.node());
    let inner = drive
        .create_folder(created.folder().unwrap(), &name("inner"))
        .unwrap();
    well_formed(&opened.inspect(&inner.node().link_id), "inner");
    assert_eq!(opened.names(listed.folder().unwrap()), ["inner"]);
}

#[test]
fn a_name_already_taken_is_refused_with_the_node_that_holds_it() {
    let mut documents = String::new();
    let opened = open(|drive| {
        let root = drive.root();
        documents = drive.folder(&root, "Documents").unwrap();
    });

    let result = opened
        .drive()
        .create_folder(opened.root(), &name("Documents"));

    match result {
        Err(CreateFolderError::Create(CreateFolderInError::AlreadyExists { conflict })) => {
            assert_eq!(conflict.unwrap().as_str(), documents);
        }
        other => panic!("{other:?}"),
    }
    // Byte-exact: another case is another name.
    opened
        .drive()
        .create_folder(opened.root(), &name("documents"))
        .unwrap();
    assert_eq!(opened.names(opened.root()), ["Documents", "documents"]);
}

#[test]
fn nothing_is_created_in_a_folder_that_went_to_the_trash() {
    let opened = open(|_| {});
    let drive = opened.drive();
    let folder = drive.create_folder(opened.root(), &name("gone")).unwrap();
    let outcomes = drive.trash(&[folder.node()]).unwrap();
    assert_eq!(
        outcomes,
        [(folder.node().link_id.clone(), BatchOutcome::Done)]
    );

    let result = drive.create_folder(folder.folder().unwrap(), &name("child"));

    assert!(
        matches!(
            result,
            Err(CreateFolderError::Create(
                CreateFolderInError::ParentNotFound
            ))
        ),
        "{result:?}"
    );
}

#[test]
fn names_linux_could_not_hold_are_never_written() {
    for refused in ["", ".", "..", "a/b", "nul\0byte"] {
        assert!(NewName::new(refused.to_owned()).is_err(), "{refused:?}");
    }
    assert!(NewName::new("é".repeat(128)).is_err(), "256 bytes");
    assert!(NewName::new("a".repeat(255)).is_ok());
    assert!(NewName::new(" spaces and .dots. ".to_owned()).is_ok());
}

// ----- Renaming -----

#[test]
fn a_rename_keeps_the_name_session_key_and_is_read_back() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
        drive.file(&root, "keep.txt", &spec()).unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");
    let before = opened.inspect(&a.node().link_id);

    let renamed = drive.rename(a.node(), opened.root(), &name("b")).unwrap();

    assert_eq!(renamed.node().name.as_ref().unwrap().as_str(), "b");
    assert_eq!(renamed.node().link_id, a.node().link_id);
    assert_ne!(renamed.node().name_hash, a.node().name_hash);
    readable_and_signed(renamed.node());
    let after = opened.inspect(&a.node().link_id);
    well_formed(&after, "b");
    assert_eq!(after.name_session_key, before.name_session_key);
    assert_eq!(after.passphrase_session_key, before.passphrase_session_key);
    assert_eq!(opened.names(opened.root()), ["b", "keep.txt"]);
    let listed = opened.child(opened.root(), "b");
    assert_eq!(listed.node().name_hash, renamed.node().name_hash);
}

#[test]
fn a_rename_to_a_taken_name_or_from_a_stale_view_changes_nothing() {
    let mut taken = String::new();
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
        taken = drive.file(&root, "b", &spec()).unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");

    match drive.rename(a.node(), opened.root(), &name("b")) {
        Err(RenameError::AlreadyExists { conflict }) => {
            assert_eq!(conflict.unwrap().as_str(), taken);
        }
        other => panic!("{other:?}"),
    }
    // Renamed elsewhere since it was listed: the old view must not overwrite the new name.
    drive.rename(a.node(), opened.root(), &name("c")).unwrap();
    let before = opened.request_count();
    let result = drive.rename(a.node(), opened.root(), &name("d"));
    assert!(matches!(result, Err(RenameError::Changed)), "{result:?}");
    assert!(opened.writes_since(before).is_empty());
    assert_eq!(opened.names(opened.root()), ["b", "c"]);
    // The folder given must be the one the node was listed in.
    let c = opened.child(opened.root(), "c");
    let result = drive.rename(c.node(), c.folder().unwrap(), &name("d"));
    assert!(
        matches!(result, Err(RenameError::WrongParent)),
        "{result:?}"
    );
    // The root has no name to change.
    let result = drive.rename(opened.my_files.root_node(), opened.root(), &name("x"));
    assert!(matches!(result, Err(RenameError::Root)), "{result:?}");
}

// ----- Moving -----

#[test]
fn a_move_reencrypts_for_the_new_parent_and_keeps_the_session_keys() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "b").unwrap();
        drive.folder(&root, "c").unwrap();
    });
    let drive = opened.drive();
    let b = opened.child(opened.root(), "b");
    let c = opened.child(opened.root(), "c");
    let before = opened.inspect(&b.node().link_id);
    let count = opened.request_count();

    let moved = drive
        .move_node(b.node(), opened.root(), c.folder().unwrap(), &name("b"))
        .unwrap();

    assert_eq!(moved.node().parent.as_ref(), Some(&c.node().link_id));
    readable_and_signed(moved.node());
    let after = opened.inspect(&b.node().link_id);
    well_formed(&after, "b");
    assert_eq!(after.name_session_key, before.name_session_key);
    assert_eq!(after.passphrase_session_key, before.passphrase_session_key);
    assert_eq!(opened.names(opened.root()), ["c"]);
    assert_eq!(opened.names(c.folder().unwrap()), ["b"]);
    // The moved folder's own key did not change: what it held is still readable.
    let moved_folder = opened.child(c.folder().unwrap(), "b");
    assert!(moved_folder.folder().unwrap().hash_key().is_ok());
    let writes = opened.writes_since(count);
    let [request] = writes.as_slice() else {
        panic!("{writes:?}")
    };
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["ContentHash"], serde_json::Value::Null);
    assert!(body.get("NodePassphraseSignature").is_none());
    assert!(body.get("SignatureEmail").is_none());
}

#[test]
fn a_move_followed_by_an_immediate_rename_works() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "b").unwrap();
        drive.folder(&root, "c").unwrap();
    });
    let drive = opened.drive();
    let b = opened.child(opened.root(), "b");
    let c = opened.child(opened.root(), "c");
    let count = opened.request_count();

    let moved = drive
        .move_node(b.node(), opened.root(), c.folder().unwrap(), &name("b"))
        .unwrap();
    let renamed = drive
        .rename(moved.node(), c.folder().unwrap(), &name("b2"))
        .unwrap();

    assert_eq!(renamed.node().name.as_ref().unwrap().as_str(), "b2");
    assert_eq!(opened.names(c.folder().unwrap()), ["b2"]);
    well_formed(&opened.inspect(&b.node().link_id), "b2");
    let writes: Vec<String> = opened
        .writes_since(count)
        .into_iter()
        .map(|request| request.path.rsplit('/').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        writes,
        ["move", "rename"],
        "no request was refused and redone"
    );
}

#[test]
fn a_move_can_rename_in_the_same_request() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.file(&root, "draft.txt", &spec()).unwrap();
        drive.folder(&root, "Archive").unwrap();
    });
    let drive = opened.drive();
    let file = opened.child(opened.root(), "draft.txt");
    let archive = opened.child(opened.root(), "Archive");
    let count = opened.request_count();

    let moved = drive
        .move_node(
            file.node(),
            opened.root(),
            archive.folder().unwrap(),
            &name("final.txt"),
        )
        .unwrap();

    assert_eq!(moved.node().kind, NodeKind::File);
    assert_eq!(moved.node().revision, file.node().revision);
    assert_eq!(opened.names(archive.folder().unwrap()), ["final.txt"]);
    assert_eq!(opened.writes_since(count).len(), 1);
    // The file's attributes, encrypted to its own key, still read.
    let listed = opened.child(archive.folder().unwrap(), "final.txt");
    assert_eq!(listed.node().attributes, file.node().attributes);
    readable_and_signed(listed.node());
}

#[test]
fn impossible_or_stale_moves_change_nothing() {
    let mut taken = String::new();
    let opened = open(|drive| {
        let root = drive.root();
        let outer = drive.folder(&root, "outer").unwrap();
        drive.folder(&outer, "inner").unwrap();
        taken = drive.folder(&outer, "x").unwrap();
        drive.folder(&root, "x").unwrap();
    });
    let drive = opened.drive();
    let outer = opened.child(opened.root(), "outer");
    let inner = opened.child(outer.folder().unwrap(), "inner");
    let x = opened.child(opened.root(), "x");

    match drive.move_node(x.node(), opened.root(), outer.folder().unwrap(), &name("x")) {
        Err(MoveNodeError::AlreadyExists { conflict }) => {
            assert_eq!(conflict.unwrap().as_str(), taken);
        }
        other => panic!("{other:?}"),
    }
    let count = opened.request_count();
    let result = drive.move_node(
        outer.node(),
        opened.root(),
        outer.folder().unwrap(),
        &name("outer"),
    );
    assert!(
        matches!(result, Err(MoveNodeError::IntoItself)),
        "{result:?}"
    );
    assert_eq!(opened.request_count(), count, "refused before any request");
    // Below itself: the server refuses (2000).
    let result = drive.move_node(
        outer.node(),
        opened.root(),
        inner.folder().unwrap(),
        &name("outer"),
    );
    assert!(
        matches!(result, Err(MoveNodeError::OutOfSync)),
        "{result:?}"
    );
    // Moved elsewhere since it was listed: the stale view is refused before sending.
    drive
        .move_node(x.node(), opened.root(), inner.folder().unwrap(), &name("x"))
        .unwrap();
    let count = opened.request_count();
    let result = drive.move_node(x.node(), opened.root(), outer.folder().unwrap(), &name("y"));
    assert!(matches!(result, Err(MoveNodeError::Changed)), "{result:?}");
    assert!(opened.writes_since(count).is_empty());
    assert_eq!(opened.names(inner.folder().unwrap()), ["x"]);
}

// ----- Trash and restore -----

#[test]
fn trash_and_restore_report_node_by_node() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
        drive.file(&root, "b.txt", &spec()).unwrap();
        drive.folder(&root, "c").unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");
    let b = opened.child(opened.root(), "b.txt");
    let c = opened.child(opened.root(), "c");
    // Renamed since it was listed: not trashed on a stale view, the others are.
    drive.rename(c.node(), opened.root(), &name("c2")).unwrap();

    let outcomes = drive.trash(&[a.node(), b.node(), c.node()]).unwrap();

    assert_eq!(
        outcomes,
        [
            (a.node().link_id.clone(), BatchOutcome::Done),
            (b.node().link_id.clone(), BatchOutcome::Done),
            (c.node().link_id.clone(), BatchOutcome::Changed),
        ]
    );
    assert_eq!(opened.names(opened.root()), ["c2"]);
    let trashed_a = RemoteNode {
        state: NodeState::Trashed,
        ..a.node().clone()
    };
    let trashed_b = RemoteNode {
        state: NodeState::Trashed,
        ..b.node().clone()
    };

    let outcomes = drive.restore(&[&trashed_a, &trashed_b]).unwrap();

    assert_eq!(
        outcomes,
        [
            (a.node().link_id.clone(), BatchOutcome::Done),
            (b.node().link_id.clone(), BatchOutcome::Done),
        ]
    );
    assert_eq!(opened.names(opened.root()), ["a", "b.txt", "c2"]);
    readable_and_signed(opened.child(opened.root(), "b.txt").node());
}

#[test]
fn restoring_onto_a_taken_name_is_refused_with_the_holder() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");
    drive.trash(&[a.node()]).unwrap();
    let newcomer = drive.create_folder(opened.root(), &name("a")).unwrap();
    let trashed = RemoteNode {
        state: NodeState::Trashed,
        ..a.node().clone()
    };

    let outcomes = drive.restore(&[&trashed]).unwrap();

    let [(link_id, BatchOutcome::Refused(failure))] = outcomes.as_slice() else {
        panic!("{outcomes:?}")
    };
    assert_eq!(link_id, &a.node().link_id);
    assert_eq!(failure.code, Some(ApiCode::AlreadyExists));
    assert_eq!(
        failure.conflict.link_id.as_ref(),
        Some(&newcomer.node().link_id)
    );
}

#[test]
fn batches_that_cannot_be_right_are_refused_before_sending() {
    let opened = open(|drive| {
        let root = drive.root();
        drive.folder(&root, "a").unwrap();
    });
    let drive = opened.drive();
    let a = opened.child(opened.root(), "a");
    let count = opened.request_count();

    assert!(matches!(
        drive.trash(&[a.node(), a.node()]),
        Err(TrashError(ChangeTrashStateError::Duplicate(_)))
    ));
    assert!(matches!(
        drive.restore(&[a.node()]),
        Err(pdrive_proton::drive::RestoreError(
            ChangeTrashStateError::WrongState(_)
        ))
    ));
    let many = vec![a.node(); MAX_NODES_PER_BATCH + 1];
    assert!(matches!(
        drive.trash(&many),
        Err(TrashError(ChangeTrashStateError::TooMany(_)))
    ));
    assert_eq!(drive.trash(&[]).unwrap(), []);
    assert_eq!(opened.request_count(), count);
}

// ----- The sandbox -----

/// `secret.txt` and `Documents/inner/` outside; `proton-drive-linux-tests/run/a/` and
/// `…/run/file.txt` inside.
struct Sandboxed {
    opened: Opened,
    test_folder: String,
}

fn sandboxed() -> Sandboxed {
    let mut test_folder = String::new();
    let opened = open(|drive| {
        let root = drive.root();
        drive.file(&root, "secret.txt", &spec()).unwrap();
        let documents = drive.folder(&root, "Documents").unwrap();
        drive.folder(&documents, "inner").unwrap();
        test_folder = drive.folder(&root, TEST_FOLDER_NAME).unwrap();
        let run = drive.folder(&test_folder, "run").unwrap();
        drive.folder(&run, "a").unwrap();
        drive.file(&run, "file.txt", &spec()).unwrap();
    });
    Sandboxed {
        opened,
        test_folder,
    }
}

impl Sandboxed {
    fn drive(&self) -> DriveClient<'_> {
        self.opened.sandboxed(&self.test_folder)
    }

    fn tests(&self) -> ListedNode {
        self.opened.child(self.opened.root(), TEST_FOLDER_NAME)
    }

    fn run(&self) -> ListedNode {
        self.opened.child(self.tests().folder().unwrap(), "run")
    }
}

#[test]
fn the_guard_refuses_outside_the_test_folder_without_a_single_request() {
    let sandboxed = sandboxed();
    let opened = &sandboxed.opened;
    let drive = sandboxed.drive();
    let secret = opened.child(opened.root(), "secret.txt");
    let tests = sandboxed.tests();
    let run = sandboxed.run();
    let a = opened.child(run.folder().unwrap(), "a");
    let file = opened.child(run.folder().unwrap(), "file.txt");
    let root_node = opened.my_files.root_node();
    let before = opened.request_count();

    // Renaming a node of the root.
    assert!(matches!(
        drive.rename(secret.node(), opened.root(), &name("x")),
        Err(RenameError::Sandbox(PrecheckNodeRefusal::Outside(_)))
    ));
    // Moving a node of the test folder to the root.
    assert!(matches!(
        drive.move_node(a.node(), run.folder().unwrap(), opened.root(), &name("a")),
        Err(MoveNodeError::DestinationSandbox(
            PrecheckDestinationRefusal::Root
        ))
    ));
    // Trashing the root, or the test folder itself.
    assert!(matches!(
        drive.trash(&[root_node]),
        Err(TrashError(ChangeTrashStateError::Sandbox(
            PrecheckNodeRefusal::Root
        )))
    ));
    assert!(matches!(
        drive.trash(&[tests.node()]),
        Err(TrashError(ChangeTrashStateError::Sandbox(
            PrecheckNodeRefusal::TestFolderItself
        )))
    ));
    // A batch with one node outside sends nothing at all.
    assert!(drive.trash(&[file.node(), secret.node()]).is_err());
    // Downloading outside.
    assert!(matches!(
        drive.check_download(secret.node()),
        Err(CheckDownloadError::Sandbox(PrecheckNodeRefusal::Outside(_)))
    ));
    // Creating at the root, renaming or moving the test folder.
    assert!(matches!(
        drive.create_folder(opened.root(), &name("x")),
        Err(CreateFolderError::Sandbox(PrecheckDestinationRefusal::Root))
    ));
    assert!(matches!(
        drive.rename(tests.node(), opened.root(), &name("x")),
        Err(RenameError::Sandbox(PrecheckNodeRefusal::TestFolderItself))
    ));

    assert_eq!(
        opened.request_count(),
        before,
        "no request reached the server"
    );
}

#[test]
fn the_guard_follows_the_real_ancestors_not_the_caller_s_word() {
    let sandboxed = sandboxed();
    let opened = &sandboxed.opened;
    let drive = sandboxed.drive();
    let documents = opened.child(opened.root(), "Documents");
    let inner = opened.child(documents.folder().unwrap(), "inner");
    let run = sandboxed.run();
    let before = opened.request_count();

    // Not a child of the root, so the first check lets it through; its ancestors do not.
    assert!(matches!(
        drive.rename(inner.node(), documents.folder().unwrap(), &name("x")),
        Err(RenameError::Ancestry(
            pdrive_proton::drive::CheckSandboxError::Refused(AncestryRefusal::Outside(_))
        ))
    ));
    assert!(matches!(
        drive.create_folder(inner.folder().unwrap(), &name("x")),
        Err(CreateFolderError::Ancestry(_))
    ));
    let a = opened.child(run.folder().unwrap(), "a");
    assert!(matches!(
        drive.move_node(
            a.node(),
            run.folder().unwrap(),
            inner.folder().unwrap(),
            &name("a")
        ),
        Err(MoveNodeError::Ancestry(_))
    ));
    assert!(
        opened.writes_since(before).is_empty(),
        "only reads were sent"
    );
    assert_eq!(opened.names(documents.folder().unwrap()), ["inner"]);
}

#[test]
fn inside_the_test_folder_everything_works() {
    let sandboxed = sandboxed();
    let opened = &sandboxed.opened;
    let drive = sandboxed.drive();
    let tests = sandboxed.tests();
    let run = sandboxed.run();
    let run_folder = run.folder().unwrap();

    let created = drive.create_folder(run_folder, &name("new")).unwrap();
    let a = opened.child(run_folder, "a");
    let renamed = drive.rename(a.node(), run_folder, &name("b")).unwrap();
    let moved = drive
        .move_node(
            renamed.node(),
            run_folder,
            created.folder().unwrap(),
            &name("b"),
        )
        .unwrap();
    // Into the test folder itself, too.
    let top = drive
        .move_node(
            moved.node(),
            created.folder().unwrap(),
            tests.folder().unwrap(),
            &name("b"),
        )
        .unwrap();
    assert_eq!(top.node().parent.as_ref(), Some(&tests.node().link_id));
    let file = opened.child(run_folder, "file.txt");
    drive.check_download(file.node()).unwrap();
    assert_eq!(
        drive.trash(&[created.node()]).unwrap(),
        [(created.node().link_id.clone(), BatchOutcome::Done)]
    );
    let trashed = RemoteNode {
        state: NodeState::Trashed,
        ..created.node().clone()
    };
    assert_eq!(
        drive.restore(&[&trashed]).unwrap(),
        [(created.node().link_id.clone(), BatchOutcome::Done)]
    );
    assert_eq!(opened.names(tests.folder().unwrap()), ["b", "run"]);
    assert_eq!(opened.names(run_folder), ["file.txt", "new"]);
}

#[test]
fn a_sandbox_on_a_folder_that_is_not_right_under_the_root_allows_nothing() {
    let sandboxed = sandboxed();
    let opened = &sandboxed.opened;
    let documents = opened.child(opened.root(), "Documents");
    let inner = opened.child(documents.folder().unwrap(), "inner");
    let misplaced = opened.sandboxed(inner.node().link_id.as_str());
    let before = opened.request_count();

    let result = misplaced.create_folder(inner.folder().unwrap(), &name("x"));

    assert!(
        matches!(
            result,
            Err(CreateFolderError::Ancestry(
                pdrive_proton::drive::CheckSandboxError::Refused(
                    AncestryRefusal::TestFolderMisplaced(_)
                )
            ))
        ),
        "{result:?}"
    );
    assert!(opened.writes_since(before).is_empty());
    // And the root can never be the sandbox.
    let everything = opened.sandboxed(opened.root().link_id().as_str());
    let secret = opened.child(opened.root(), "secret.txt");
    assert!(everything.check_download(secret.node()).is_err());
    assert!(everything.create_folder(opened.root(), &name("x")).is_err());
}

#[test]
fn the_test_folder_is_the_one_thing_created_at_the_root_in_test_mode() {
    let opened = open(|_| {});

    let created = create_test_folder(&opened.client, &opened.account, &opened.my_files).unwrap();

    assert_eq!(
        created.node().name.as_ref().unwrap().as_str(),
        TEST_FOLDER_NAME
    );
    well_formed(&opened.inspect(&created.node().link_id), TEST_FOLDER_NAME);
    let drive = opened.sandboxed(created.node().link_id.as_str());
    let run = drive
        .create_folder(created.folder().unwrap(), &name("run"))
        .unwrap();
    assert_eq!(opened.names(created.folder().unwrap()), ["run"]);
    readable_and_signed(run.node());
    assert!(matches!(
        create_test_folder(&opened.client, &opened.account, &opened.my_files),
        Err(CreateTestFolderError(
            CreateFolderInError::AlreadyExists { .. }
        ))
    ));
}

// ----- The fake server is strict -----

fn raw(opened: &Opened, method: Method, path: &str, body: &serde_json::Value) -> RequestError {
    opened
        .client
        .request(
            &Route::new(method, path).unwrap(),
            Some(body.to_string().as_bytes()),
        )
        .unwrap_err()
}

#[test]
fn the_fake_server_checks_original_hashes_fields_and_signers() {
    let opened = open(|drive| {
        let root = drive.root();
        let a = drive.folder(&root, "a").unwrap();
        drive.folder(&a, "child").unwrap();
    });
    let a = opened.child(opened.root(), "a");
    let volume = opened.my_files.volume();
    let name_message = "-----BEGIN PGP MESSAGE-----\nx\n-----END PGP MESSAGE-----";
    let hash = "0".repeat(64);

    // A stale `OriginalHash`: 2000.
    let error = raw(
        &opened,
        Method::Put,
        &format!(
            "drive/v2/volumes/{volume}/links/{}/rename",
            a.node().link_id
        ),
        &serde_json::json!({
            "Name": name_message, "NameSignatureEmail": "alice@proton.test",
            "Hash": hash, "OriginalHash": "1".repeat(64),
        }),
    );
    assert_eq!(api_code(&error), Some(ApiCode::InvalidRequirements));
    // A signer that is not the account's, or a misnamed field: 2001.
    let error = raw(
        &opened,
        Method::Put,
        &format!(
            "drive/v2/volumes/{volume}/links/{}/rename",
            a.node().link_id
        ),
        &serde_json::json!({
            "Name": name_message, "NameSignatureEmail": "mallory@proton.test",
            "Hash": hash, "OriginalHash": a.node().name_hash.as_ref().unwrap().as_str(),
        }),
    );
    assert_eq!(api_code(&error), Some(ApiCode::InvalidValue));
    let error = raw(
        &opened,
        Method::Post,
        &format!("drive/v2/volumes/{volume}/folders"),
        &serde_json::json!({ "ParentLinkID": a.node().link_id, "SignatureAddress": "alice@proton.test" }),
    );
    assert_eq!(api_code(&error), Some(ApiCode::InvalidValue));
    // Trashing the root is refused, node by node.
    let body = opened
        .client
        .request(
            &Route::new(
                Method::Post,
                &format!("drive/v2/volumes/{volume}/trash_multiple"),
            )
            .unwrap(),
            Some(
                serde_json::json!({ "LinkIDs": [opened.root().link_id()] })
                    .to_string()
                    .as_bytes(),
            ),
        )
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["Code"], 1001);
    assert_eq!(body["Responses"][0]["Response"]["Code"], 2011);
    assert_eq!(opened.names(opened.root()), ["a"]);
}
