//! Upload of new files against the fake server: sizes, round trip through the verified
//! download, the format on the wire, the independent reading by the fake's own `proton_rpgp`
//! code, name conflicts, failures halfway, a lost commit answer, the sandbox guard.

#![cfg(test)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{
    DriveBuilder, FakeProton, Fault, KeyMaterial, RecordedRequest, SignatureCheck, inspect_file,
};
use pdrive_proton::account::{AccountKeys, ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::NetworkPolicy;
use pdrive_proton::drive::{
    AbortCause, CheckSandboxError, CommitConfirmation, CommitReadBack, DeclaredCheck, DraftCleanup,
    DriveClient, ListedNode, ModificationTime, MyFiles, NewName, NodeState, Sha1Digest,
    UPLOAD_BLOCK_SIZE, UnlockedFolder, UploadBlockError, UploadError, UploadedFile, list_folder,
    open_my_files,
};
use pdrive_proton::ids::LinkId;
use pdrive_proton::sandbox::{PrecheckDestinationRefusal, Sandbox};
use pdrive_proton::session::AuthenticatedClient;
use sha1::Digest as _;

struct Opened {
    fake: FakeProton,
    address_key: KeyMaterial,
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open_with(build: impl FnOnce(&mut DriveBuilder), policy: NetworkPolicy) -> Opened {
    let (user, address_key) = alice_with_drive_and_key(build);
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, policy);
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

fn open(build: impl FnOnce(&mut DriveBuilder)) -> Opened {
    open_with(build, fast_policy())
}

/// Bytes that differ from block to block, from a seed.
fn content(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn sha1_of(bytes: &[u8]) -> Sha1Digest {
    Sha1Digest::from_bytes(sha1::Sha1::digest(bytes).into())
}

fn name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

fn mtime() -> ModificationTime {
    ModificationTime::from_unix(1_795_000_000, 250_000_000).unwrap()
}

fn upload_with(
    drive: &DriveClient<'_>,
    folder: &UnlockedFolder,
    file_name: &str,
    bytes: &[u8],
) -> Result<UploadedFile, UploadError> {
    drive.upload_new(
        folder,
        &name(file_name),
        &mut &bytes[..],
        ByteCount::new(bytes.len() as u64),
        Some(mtime()),
    )
}

fn is_storage_upload(request: &RecordedRequest) -> bool {
    request.method == "POST" && request.path == "storage/uploads"
}

fn is_commit(request: &RecordedRequest) -> bool {
    request.method == "PUT" && request.path.contains("/revisions/")
}

fn is_draft_deletion(request: &RecordedRequest) -> bool {
    request.path.ends_with("/delete_multiple")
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

    fn root(&self) -> &UnlockedFolder {
        self.my_files.root()
    }

    fn upload(&self, file_name: &str, bytes: &[u8]) -> Result<UploadedFile, UploadError> {
        upload_with(&self.drive(), self.root(), file_name, bytes)
    }

    fn children(&self, folder: &UnlockedFolder) -> Vec<ListedNode> {
        list_folder(&self.client, &self.account, &self.my_files, folder).unwrap()
    }

    fn child(&self, folder: &UnlockedFolder, link_id: &LinkId) -> ListedNode {
        self.children(folder)
            .into_iter()
            .find(|child| child.node().link_id == *link_id)
            .unwrap()
    }

    fn count(&self, matches: impl Fn(&RecordedRequest) -> bool) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|request| matches(request))
            .count()
    }

    /// Names of the root's children, as listed.
    fn root_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .children(self.root())
            .iter()
            .map(|child| child.node().name.as_ref().unwrap().as_str().to_owned())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn every_size_uploads_and_comes_back_byte_for_byte() {
    let opened = open(|_| {});
    let sizes = [
        0,
        1,
        UPLOAD_BLOCK_SIZE,
        UPLOAD_BLOCK_SIZE + 1,
        10 * 1024 * 1024,
    ];
    for (seed, size) in sizes.into_iter().enumerate() {
        let bytes = content(size, seed as u64);
        let file_name = format!("file-{size}.bin");

        let uploaded = opened.upload(&file_name, &bytes).unwrap();

        assert_eq!(uploaded.size, ByteCount::new(size as u64), "{size}");
        assert_eq!(uploaded.sha1, sha1_of(&bytes), "{size}");
        assert_eq!(uploaded.blocks, size.div_ceil(UPLOAD_BLOCK_SIZE), "{size}");
        assert_eq!(uploaded.confirmed, CommitConfirmation::Answered);

        let listed = opened.child(opened.root(), &uploaded.link_id);
        let node = listed.node();
        assert_eq!(node.state, NodeState::Active);
        assert_eq!(node.name.as_ref().unwrap().as_str(), file_name);
        assert_eq!(node.revision.as_ref(), Some(&uploaded.revision_id));
        let attributes = node.attributes.as_ref().unwrap();
        assert_eq!(attributes.size, Some(ByteCount::new(size as u64)));
        assert_eq!(attributes.sha1, Some(sha1_of(&bytes)));
        assert_eq!(
            attributes.modification_time,
            ModificationTime::from_unix(1_795_000_000, 250_000_000)
        );
        assert_eq!(node.signatures.first_problem(), None, "{size}");

        let mut written = Vec::new();
        let report = opened
            .drive()
            .download(node, opened.root(), &mut written)
            .unwrap();
        assert_eq!(
            (written.len(), sha1_of(&written)),
            (bytes.len(), sha1_of(&bytes)),
            "{size}"
        );
        assert_eq!(report.declared_size, DeclaredCheck::Matched);
        assert_eq!(report.declared_sha1, DeclaredCheck::Matched);
    }
    assert_eq!(opened.count(is_draft_deletion), 0);
}

/// The fake's account factory reads what pdrive wrote with `proton_rpgp` alone, the way the
/// official clients would: an independent implementation, an oracle for the format.
#[test]
fn an_uploaded_file_is_readable_by_an_independent_implementation() {
    let opened = open(|_| {});
    let bytes = content(2 * UPLOAD_BLOCK_SIZE + 12_345, 7);

    let uploaded = opened.upload("Résumé — été.pdf", &bytes).unwrap();

    let drive = opened.fake.drive().unwrap();
    let inspected = inspect_file(&drive, &opened.address_key, uploaded.link_id.as_str()).unwrap();
    assert_eq!(inspected.node.name, "Résumé — été.pdf");
    assert!(inspected.node.name_hash_matches);
    assert_eq!(inspected.node.name_signature, SignatureCheck::Valid);
    assert_eq!(inspected.node.passphrase_signature, SignatureCheck::Valid);
    assert!(inspected.file_key_announces_seipdv2);
    assert_eq!(inspected.content_key_signature, SignatureCheck::Valid);
    assert_eq!(inspected.manifest_signature, SignatureCheck::Valid);
    assert_eq!(inspected.xattr_signature, SignatureCheck::Valid);
    assert_eq!(
        inspected.block_signatures,
        vec![Some(SignatureCheck::Valid); 3]
    );
    assert_eq!(
        (inspected.content.len(), sha1_of(&inspected.content)),
        (bytes.len(), sha1_of(&bytes))
    );
    assert_eq!(
        inspected.xattr,
        serde_json::json!({
            "Common": {
                "ModificationTime": "2026-11-18T11:06:40.250Z",
                "Size": bytes.len(),
                "BlockSizes": [UPLOAD_BLOCK_SIZE, UPLOAD_BLOCK_SIZE, 12_345],
                "Digests": { "SHA1": sha1_of(&bytes).to_string() },
            }
        })
    );
}

#[test]
fn the_media_type_follows_the_extension_so_that_the_web_app_can_preview() {
    let opened = open(|_| {});
    let mut sent = Vec::new();
    for file_name in ["hello.txt", "image.PNG", "random.bin", "README"] {
        let uploaded = opened.upload(file_name, b"x").unwrap();
        let drive = opened.fake.drive().unwrap();
        let link = drive
            .links
            .iter()
            .find(|link| link.link_id == uploaded.link_id.as_str())
            .unwrap();
        sent.push(link.file.as_ref().unwrap().media_type.clone());
    }
    assert_eq!(
        sent,
        [
            "text/plain",
            "image/png",
            "application/octet-stream",
            "application/octet-stream"
        ]
    );
}

/// "Crypto 1.5" on the wire: the content key packet is a PKESK v6 (RFC 9580 § 5.1), every block a
/// lone SEIPD packet of version 2 (§ 5.13.2), as the official clients write new files.
#[test]
fn the_content_key_is_a_pkesk_v6_and_the_blocks_are_seipdv2() {
    let opened = open(|_| {});

    let uploaded = opened
        .upload("two-blocks.bin", &content(UPLOAD_BLOCK_SIZE + 10, 3))
        .unwrap();

    let drive = opened.fake.drive().unwrap();
    let file = drive
        .links
        .iter()
        .find(|link| link.link_id == uploaded.link_id.as_str())
        .and_then(|link| link.file.as_ref())
        .unwrap();
    let key_packet = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &file.content_key_packet,
    )
    .unwrap();
    assert_eq!(key_packet[0], 0xC1, "a new-format PKESK packet");
    assert_eq!(fake_proton::packet_version(&key_packet), Some(6));
    let blocks = &file.active_revision.as_ref().unwrap().blocks;
    assert_eq!(blocks.len(), 2);
    for block in blocks {
        assert_eq!(
            block.data[0], 0xD2,
            "a new-format SEIPD packet, nothing before it"
        );
        assert_eq!(fake_proton::packet_version(&block.data), Some(2));
    }
    // The draft carried this installation's identifier, and no exact size under 200 000 bytes
    // is revealed (above, a multiple of 100 000).
    let draft = opened
        .fake
        .requests()
        .into_iter()
        .find(|request| request.method == "POST" && request.path.ends_with("/files"))
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&draft.body).unwrap();
    assert_eq!(body["ClientUID"], "pdrive-test-client");
    assert_eq!(body["IntendedUploadSize"], 4_100_000);
    assert_eq!(body["MIMEType"], "application/octet-stream");
}

#[test]
fn a_name_already_taken_is_a_typed_error_and_nothing_is_created() {
    let mut taken = String::new();
    let mut draft = String::new();
    let opened = open(|builder| {
        let root = builder.root();
        taken = builder
            .file_with_content(
                &root,
                "taken.txt",
                b"mine",
                &fake_proton::ContentOptions::current(),
            )
            .unwrap();
        // An unfinished upload of a client that gave no `ClientUID`: never ours.
        draft = builder.draft(&root, "unfinished.bin").unwrap();
    });
    let links_before = opened.fake.drive().unwrap().links.len();

    match opened.upload("taken.txt", b"other") {
        Err(UploadError::AlreadyExists { conflict }) => {
            assert_eq!(conflict.unwrap().as_str(), taken.as_str());
        }
        other => panic!("{other:?}"),
    }
    match opened.upload("unfinished.bin", b"other") {
        Err(UploadError::DraftByOtherClient { conflict }) => {
            assert_eq!(conflict.unwrap().as_str(), draft.as_str());
        }
        other => panic!("{other:?}"),
    }

    assert_eq!(opened.fake.drive().unwrap().links.len(), links_before);
    assert_eq!(opened.count(is_storage_upload), 0);
    assert_eq!(
        opened.count(is_draft_deletion),
        0,
        "another client's draft is left alone"
    );
    // Case and Unicode form are part of the name, as on Linux.
    assert!(opened.upload("Taken.txt", b"other").is_ok());
}

#[test]
fn a_cut_during_a_block_deletes_the_draft_and_leaves_nothing_visible() {
    let opened = open(|_| {});
    let uploads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&uploads);
    // The storage answers the first block, then fails for good (every retry included).
    opened.fake.fail_matching(
        move |request| is_storage_upload(request) && counted.fetch_add(1, Ordering::SeqCst) >= 1,
        503,
    );

    let error = opened
        .upload("cut.bin", &content(2 * UPLOAD_BLOCK_SIZE + 1, 5))
        .unwrap_err();

    match &error {
        UploadError::Aborted { cause, draft, .. } => {
            assert!(
                matches!(
                    **cause,
                    AbortCause::Block(UploadBlockError::Storage { index: 2, .. })
                ),
                "{cause}"
            );
            assert!(matches!(draft, DraftCleanup::Deleted), "{draft:?}");
        }
        other @ (UploadError::Sandbox(_)
        | UploadError::Unauthenticated(_)
        | UploadError::Ancestry(_)
        | UploadError::ParentHashKey(_)
        | UploadError::NoServerTime
        | UploadError::NoSigningKey
        | UploadError::FileKey(_)
        | UploadError::Passphrase(_)
        | UploadError::Name(_)
        | UploadError::ContentKey(_)
        | UploadError::Route(_)
        | UploadError::AlreadyExists { .. }
        | UploadError::DraftByOtherClient { .. }
        | UploadError::OwnDraftNotCleared { .. }
        | UploadError::ParentNotFound
        | UploadError::DraftRefused(_)
        | UploadError::DraftUnknown(_)
        | UploadError::UnexpectedDraft { .. }
        | UploadError::CommitUnconfirmed { .. }) => panic!("{other:?}"),
    }
    assert!(
        error.to_string().contains("nothing was left behind"),
        "{error}"
    );
    assert_eq!(opened.count(is_draft_deletion), 1);
    assert_eq!(opened.count(is_commit), 0);
    assert!(opened.root_names().is_empty(), "{:?}", opened.root_names());
    // Only the root is left: the name is free again.
    assert_eq!(opened.fake.drive().unwrap().links.len(), 1);
}

#[test]
fn a_file_that_changes_while_it_is_read_is_not_committed() {
    let opened = open(|_| {});
    let bytes = content(UPLOAD_BLOCK_SIZE + 100, 9);

    // Shorter than announced.
    let shorter = opened.drive().upload_new(
        opened.root(),
        &name("shrunk.bin"),
        &mut &bytes[..UPLOAD_BLOCK_SIZE + 50],
        ByteCount::new(bytes.len() as u64),
        None,
    );
    // Longer than announced: the extra block is never sent.
    let longer = opened.drive().upload_new(
        opened.root(),
        &name("grown.bin"),
        &mut &bytes[..],
        ByteCount::new(UPLOAD_BLOCK_SIZE as u64 - 1),
        None,
    );
    // A read error halfway.
    let failing = opened.drive().upload_new(
        opened.root(),
        &name("failing.bin"),
        &mut Failing(UPLOAD_BLOCK_SIZE + 3),
        ByteCount::new(2 * UPLOAD_BLOCK_SIZE as u64),
        None,
    );

    for (result, expected) in [
        (shorter, "the file changed while it was read"),
        (longer, "the file changed while it was read"),
        (failing, "disk unplugged"),
    ] {
        match result {
            Err(UploadError::Aborted { cause, draft, .. }) => {
                assert!(cause.to_string().contains(expected), "{cause}");
                assert!(matches!(draft, DraftCleanup::Deleted), "{draft:?}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(opened.count(is_commit), 0);
    // Both blocks of "shorter", none of "longer" (stopped before sending more than announced),
    // the first block of "failing".
    assert_eq!(opened.count(is_storage_upload), 2 + 1);
    assert!(opened.root_names().is_empty());
}

/// Gives this many bytes, then fails like a disk that goes away.
struct Failing(usize);

impl std::io::Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.0 == 0 {
            return Err(std::io::Error::other("disk unplugged"));
        }
        let length = buffer.len().min(self.0);
        buffer[..length].fill(7);
        self.0 -= length;
        Ok(length)
    }
}

fn short_timeouts() -> NetworkPolicy {
    NetworkPolicy {
        request_timeout: Duration::from_millis(1_500),
        ..fast_policy()
    }
}

#[test]
fn a_lost_commit_answer_is_read_back_and_never_replayed() {
    let opened = open_with(|_| {}, short_timeouts());
    // The fake commits, then answers after the client has given up.
    opened
        .fake
        .fault_matching(is_commit, Fault::AnswerLate(Duration::from_secs(3)))
        .unwrap();
    let bytes = content(1_000, 11);

    let uploaded = opened.upload("lost-answer.txt", &bytes).unwrap();

    assert_eq!(uploaded.confirmed, CommitConfirmation::ReadBack);
    assert_eq!(uploaded.sha1, sha1_of(&bytes));
    assert_eq!(opened.count(is_commit), 1);
    assert_eq!(opened.count(is_draft_deletion), 0);
    assert_eq!(opened.root_names(), ["lost-answer.txt"]);
    let listed = opened.child(opened.root(), &uploaded.link_id);
    let mut written = Vec::new();
    opened
        .drive()
        .download(listed.node(), opened.root(), &mut written)
        .unwrap();
    assert_eq!(written, bytes);
}

#[test]
fn a_commit_lost_before_it_happened_is_reported_as_not_committed() {
    let opened = open_with(|_| {}, short_timeouts());
    // The fake only processes the commit after the client has given up and read back.
    opened
        .fake
        .fault_matching(is_commit, Fault::Delay(Duration::from_secs(4)))
        .unwrap();

    let error = opened.upload("late.txt", b"late").unwrap_err();

    match &error {
        UploadError::CommitUnconfirmed { read_back, .. } => {
            assert!(
                matches!(read_back, CommitReadBack::NotCommitted),
                "{read_back:?}"
            );
        }
        other @ (UploadError::Sandbox(_)
        | UploadError::Unauthenticated(_)
        | UploadError::Ancestry(_)
        | UploadError::ParentHashKey(_)
        | UploadError::NoServerTime
        | UploadError::NoSigningKey
        | UploadError::FileKey(_)
        | UploadError::Passphrase(_)
        | UploadError::Name(_)
        | UploadError::ContentKey(_)
        | UploadError::Route(_)
        | UploadError::AlreadyExists { .. }
        | UploadError::DraftByOtherClient { .. }
        | UploadError::OwnDraftNotCleared { .. }
        | UploadError::ParentNotFound
        | UploadError::DraftRefused(_)
        | UploadError::DraftUnknown(_)
        | UploadError::UnexpectedDraft { .. }
        | UploadError::Aborted { .. }) => panic!("{other:?}"),
    }
    assert!(
        error.to_string().contains("nothing was sent again"),
        "{error}"
    );
    assert_eq!(opened.count(is_commit), 1);
    // The caller decides: the draft is not deleted under a commit that may still land.
    assert_eq!(opened.count(is_draft_deletion), 0);
}

/// Read back after a lost commit answer, a file still without an active revision is a draft
/// whatever its `State` says (the listing's rule): not committed, rather than unknown.
#[test]
fn a_commit_lost_before_it_happened_is_not_committed_whatever_the_draft_state_says() {
    let opened = open_with(|_| {}, short_timeouts());
    opened
        .fake
        .change_drive_before(is_commit, |drive| {
            for link in &mut drive.links {
                if link.is_draft() {
                    link.state = 1;
                }
            }
        })
        .unwrap();
    opened
        .fake
        .fault_matching(is_commit, Fault::Delay(Duration::from_secs(4)))
        .unwrap();

    let error = opened.upload("late.txt", b"late").unwrap_err();

    match &error {
        UploadError::CommitUnconfirmed { read_back, .. } => {
            assert!(
                matches!(read_back, CommitReadBack::NotCommitted),
                "{read_back:?}"
            );
        }
        other @ (UploadError::Sandbox(_)
        | UploadError::Unauthenticated(_)
        | UploadError::Ancestry(_)
        | UploadError::ParentHashKey(_)
        | UploadError::NoServerTime
        | UploadError::NoSigningKey
        | UploadError::FileKey(_)
        | UploadError::Passphrase(_)
        | UploadError::Name(_)
        | UploadError::ContentKey(_)
        | UploadError::Route(_)
        | UploadError::AlreadyExists { .. }
        | UploadError::DraftByOtherClient { .. }
        | UploadError::OwnDraftNotCleared { .. }
        | UploadError::ParentNotFound
        | UploadError::DraftRefused(_)
        | UploadError::DraftUnknown(_)
        | UploadError::UnexpectedDraft { .. }
        | UploadError::Aborted { .. }) => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_draft_deletion), 0);
}

#[test]
fn an_expired_storage_url_is_renewed_once() {
    let opened = open(|_| {});
    let expired_once = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&expired_once);
    opened.fake.fail_matching(
        move |request| is_storage_upload(request) && counted.fetch_add(1, Ordering::SeqCst) == 0,
        404,
    );

    let uploaded = opened.upload("renewed.bin", &content(3_000, 2)).unwrap();

    assert_eq!(uploaded.blocks, 1);
    assert_eq!(opened.count(is_storage_upload), 2);
    assert_eq!(
        opened.count(|request| request.path == "drive/blocks"),
        2,
        "a new URL for the same block"
    );

    // Expired again right after the renewal: the upload stops, its draft is deleted.
    opened.fake.fail_matching(is_storage_upload, 404);
    match opened.upload("expiring.bin", b"x") {
        Err(UploadError::Aborted { cause, draft, .. }) => {
            assert!(
                matches!(
                    *cause,
                    AbortCause::Block(UploadBlockError::BlockExpired { index: 1 })
                ),
                "{cause}"
            );
            assert!(matches!(draft, DraftCleanup::Deleted), "{draft:?}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn uploads_stay_inside_the_test_folder() {
    let mut test_folder = String::new();
    let mut outside = String::new();
    let opened = open(|builder| {
        let root = builder.root();
        test_folder = builder.folder(&root, "proton-drive-linux-tests").unwrap();
        builder.folder(&test_folder, "run").unwrap();
        outside = builder.folder(&root, "Documents").unwrap();
    });
    let sandboxed = DriveClient::new(
        &opened.client,
        &opened.account,
        &opened.my_files,
        Sandbox::TestFolder(LinkId::new(test_folder.clone()).unwrap()),
    );
    let children = opened.children(opened.root());
    let folder = |link_id: &str| {
        children
            .iter()
            .find(|child| child.node().link_id.as_str() == link_id)
            .and_then(ListedNode::folder)
            .unwrap()
    };
    let requests_before = opened.fake.requests().len();

    assert!(matches!(
        upload_with(&sandboxed, opened.root(), "a.txt", b"a"),
        Err(UploadError::Sandbox(PrecheckDestinationRefusal::Root))
    ));
    assert_eq!(
        opened.fake.requests().len(),
        requests_before,
        "refused before any request"
    );
    assert!(matches!(
        upload_with(&sandboxed, folder(&outside), "a.txt", b"a"),
        Err(UploadError::Ancestry(CheckSandboxError::Refused(_)))
    ));
    assert!(
        !opened
            .fake
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/files")),
        "no draft outside the test folder"
    );

    let uploaded = upload_with(&sandboxed, folder(&test_folder), "a.txt", b"a").unwrap();
    let test_folder_node = opened
        .children(folder(&test_folder))
        .into_iter()
        .find(|child| child.node().link_id == uploaded.link_id)
        .unwrap();
    assert_eq!(test_folder_node.node().state, NodeState::Active);
}
