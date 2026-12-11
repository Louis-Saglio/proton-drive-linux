//! New revisions of existing files against the fake server: content replaced and
//! read back, never on top of a revision committed elsewhere, in the format of the file's first
//! revision, and the drafts left by interrupted uploads — this installation's deleted, another
//! client's left alone.

#![cfg(test)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use common::{CLIENT_UID, alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{
    ContentFormat, ContentOptions, DriveBuilder, FakeDraft, FakeDrive, FakeProton, FakeRevision,
    Fault, KeyMaterial, RecordedRequest, RevisionSigner, SignatureCheck, content_key_packet_for,
    forged_content_key_packet, inspect_file, realistic_id,
};
use pdrive_proton::account::{AccountKeys, ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::api::NetworkPolicy;
use pdrive_proton::drive::{
    AbortCause, CheckSandboxError, CommitConfirmation, CommitReadBack, DeclaredCheck,
    DownloadError, DownloadSeenError, DraftCleanup, DriveClient, ListedNode, ModificationTime,
    MyFiles, NewName, RemoteNode, RevisionState, Sha1Digest, SignatureFault, UPLOAD_BLOCK_SIZE,
    UnlockedFolder, UploadBlockError, UploadError, UploadRevisionError, UploadRevisionSeenError,
    UploadedRevision, list_folder, open_my_files,
};
use pdrive_proton::ids::{LinkId, RevisionId};
use pdrive_proton::sandbox::{PrecheckNodeRefusal, Sandbox};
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

/// A Drive with one file, `doc.txt`, at the root, holding `first` in `format`; its link ID.
fn with_file(
    first: &'static [u8],
    format: ContentFormat,
    policy: NetworkPolicy,
) -> (Opened, String) {
    let mut file = String::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            file = builder
                .file_with_content(
                    &root,
                    "doc.txt",
                    first,
                    &ContentOptions {
                        format,
                        ..ContentOptions::current()
                    },
                )
                .unwrap();
        },
        policy,
    );
    (opened, file)
}

const FIRST: &[u8] = b"first version, written by another device";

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

fn mtime() -> ModificationTime {
    ModificationTime::from_unix(1_796_000_000, 0).unwrap()
}

fn is_new_revision(request: &RecordedRequest) -> bool {
    request.method == "POST" && request.path.ends_with("/revisions")
}

fn is_revision_deletion(request: &RecordedRequest) -> bool {
    request.method == "DELETE"
}

fn is_storage_upload(request: &RecordedRequest) -> bool {
    request.method == "POST" && request.path == "storage/uploads"
}

/// `POST drive/v2/volumes/{id}/links`: a batch read despite its method.
fn is_links_batch(request: &RecordedRequest) -> bool {
    request.method == "POST"
        && matches!(
            request.path.split('/').collect::<Vec<_>>().as_slice(),
            ["drive", "v2", "volumes", _, "links"]
        )
}

/// Requests that change something on the account.
fn writes(opened: &Opened) -> usize {
    opened
        .fake
        .requests()
        .iter()
        .filter(|request| request.method != "GET" && !is_links_batch(request))
        .count()
}

fn is_commit(request: &RecordedRequest) -> bool {
    request.method == "PUT" && request.path.contains("/revisions/")
}

fn short_timeouts() -> NetworkPolicy {
    NetworkPolicy {
        request_timeout: Duration::from_millis(1_500),
        ..fast_policy()
    }
}

/// What another device's commit does on the server: the active revision becomes obsolete, a
/// new one (same blocks, another ID) takes its place.
fn commit_elsewhere(drive: &mut FakeDrive, link_id: &str, new_revision: &str) {
    let file = drive
        .links
        .iter_mut()
        .find(|link| link.link_id == link_id)
        .and_then(|link| link.file.as_mut())
        .unwrap();
    let active = file.active_revision.clone().unwrap();
    file.obsolete_revisions.push(active.clone());
    file.active_revision = Some(FakeRevision {
        revision_id: new_revision.to_owned(),
        ..active
    });
}

fn open_draft(drive: &mut FakeDrive, link_id: &str, revision_id: &str, client: Option<&str>) {
    let file = drive
        .links
        .iter_mut()
        .find(|link| link.link_id == link_id)
        .and_then(|link| link.file.as_mut())
        .unwrap();
    file.draft = Some(FakeDraft::opened(
        revision_id.to_owned(),
        client.map(str::to_owned),
    ));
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

    fn children(&self, folder: &UnlockedFolder) -> Vec<ListedNode> {
        list_folder(&self.client, &self.account, &self.my_files, folder).unwrap()
    }

    /// The node `link_id` as listed in the root now.
    fn node(&self, link_id: &str) -> RemoteNode {
        self.children(self.root())
            .into_iter()
            .find(|child| child.node().link_id.as_str() == link_id)
            .unwrap()
            .into_node()
    }

    fn upload_revision_with(
        &self,
        drive: &DriveClient<'_>,
        node: &RemoteNode,
        expected: &RevisionId,
        bytes: &[u8],
    ) -> Result<UploadedRevision, UploadRevisionError> {
        drive.upload_revision(
            node,
            self.root(),
            expected,
            &mut &bytes[..],
            ByteCount::new(bytes.len() as u64),
            Some(mtime()),
        )
    }

    /// A new revision of `node` on top of the revision it was listed with.
    fn upload_revision(
        &self,
        node: &RemoteNode,
        bytes: &[u8],
    ) -> Result<UploadedRevision, UploadRevisionError> {
        self.upload_revision_with(&self.drive(), node, node.revision.as_ref().unwrap(), bytes)
    }

    fn download(&self, link_id: &str) -> Vec<u8> {
        let node = self.node(link_id);
        let mut written = Vec::new();
        let report = self
            .drive()
            .download(&node, self.root(), &mut written)
            .unwrap();
        assert_eq!(report.declared_size, DeclaredCheck::Matched);
        assert_eq!(report.declared_sha1, DeclaredCheck::Matched);
        written
    }

    fn count(&self, matches: impl Fn(&RecordedRequest) -> bool) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|request| matches(request))
            .count()
    }

    fn file_on_server(&self, link_id: &str) -> fake_proton::FakeFile {
        self.fake
            .drive()
            .unwrap()
            .links
            .into_iter()
            .find(|link| link.link_id == link_id)
            .and_then(|link| link.file)
            .unwrap()
    }
}

#[test]
fn a_new_revision_replaces_the_content_and_reads_back_identical() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let mut previous = opened.node(&file).revision.unwrap();
    let mut history = vec![previous.clone()];
    for (seed, size) in [1, 0, UPLOAD_BLOCK_SIZE + 1].into_iter().enumerate() {
        let bytes = content(size, seed as u64);
        let node = opened.node(&file);

        let uploaded = opened.upload_revision(&node, &bytes).unwrap();

        assert_eq!(uploaded.size, ByteCount::new(size as u64), "{size}");
        assert_eq!(uploaded.sha1, sha1_of(&bytes), "{size}");
        assert_eq!(uploaded.blocks, size.div_ceil(UPLOAD_BLOCK_SIZE), "{size}");
        assert_eq!(uploaded.confirmed, CommitConfirmation::Answered);
        assert_ne!(uploaded.revision_id, previous);
        let listed = opened.node(&file);
        assert_eq!(listed.revision.as_ref(), Some(&uploaded.revision_id));
        assert_eq!(listed.name.as_ref().unwrap().as_str(), "doc.txt");
        let attributes = listed.attributes.as_ref().unwrap();
        assert_eq!(attributes.size, Some(ByteCount::new(size as u64)));
        assert_eq!(attributes.sha1, Some(sha1_of(&bytes)));
        assert_eq!(attributes.modification_time, Some(mtime()));
        assert_eq!(listed.signatures.first_problem(), None);
        assert_eq!(opened.download(&file), bytes, "{size}");

        // The independent reading: the new revision is what the official clients would read.
        let inspected =
            inspect_file(&opened.fake.drive().unwrap(), &opened.address_key, &file).unwrap();
        assert_eq!(inspected.manifest_signature, SignatureCheck::Valid);
        assert_eq!(inspected.xattr_signature, SignatureCheck::Valid);
        assert_eq!(inspected.content, bytes);

        // The replaced revision is kept as history; nothing was deleted.
        let server = opened.file_on_server(&file);
        let obsolete: Vec<String> = server
            .obsolete_revisions
            .iter()
            .map(|revision| revision.revision_id.clone())
            .collect();
        let expected: Vec<String> = history.iter().map(|id| id.as_str().to_owned()).collect();
        assert_eq!(obsolete, expected);
        assert!(server.draft.is_none());
        previous = uploaded.revision_id;
        history.push(previous.clone());
    }
    // The draft carried `CurrentRevisionID` and this installation's identifier.
    let request = opened
        .fake
        .requests()
        .into_iter()
        .find(is_new_revision)
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["CurrentRevisionID"], history[0].as_str());
    assert_eq!(body["ClientUID"], CLIENT_UID);
    assert_eq!(opened.count(is_revision_deletion), 0);
}

/// A new revision reuses the file's session key, which the server could have chosen —
/// a `ContentKeyPacket` needs nothing but the file's public key — and then read everything
/// uploaded with it. Only a packet whose signature verifies under the file's own key is used;
/// otherwise nothing is sent, not even a draft. Each case: the server's packet with the
/// former signature kept, the server's packet unsigned, the file's packet signed for another
/// file.
#[test]
fn a_content_key_the_file_never_signed_gets_no_revision() {
    let mut files = Vec::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            for name in ["kept", "unsigned", "borrowed", "other"] {
                files.push(
                    builder
                        .file_with_content(&root, name, FIRST, &ContentOptions::current())
                        .unwrap(),
                );
            }
        },
        fast_policy(),
    );
    let other_signature = opened
        .file_on_server(&files[3])
        .content_key_packet_signature;
    let (kept, unsigned, borrowed) = (files[0].clone(), files[1].clone(), files[2].clone());
    opened
        .fake
        .change_drive(|drive| {
            for link in &mut drive.links {
                let forged = forged_content_key_packet(&link.node_key).unwrap();
                let Some(file) = link.file.as_mut() else {
                    continue;
                };
                if link.link_id == kept {
                    file.content_key_packet = forged;
                } else if link.link_id == unsigned {
                    file.content_key_packet = forged;
                    file.content_key_packet_signature = String::new();
                } else if link.link_id == borrowed {
                    file.content_key_packet_signature
                        .clone_from(&other_signature);
                }
            }
        })
        .unwrap();
    let writes_before = writes(&opened);

    for (link_id, expected) in [
        (&kept, SignatureFault::Invalid),
        (&unsigned, SignatureFault::Missing),
        (&borrowed, SignatureFault::NotByNodeKey),
    ] {
        let node = opened.node(link_id);
        match opened.upload_revision(&node, b"secret") {
            Err(UploadRevisionError::Seen(UploadRevisionSeenError::ContentKeySignature(fault))) => {
                assert_eq!(fault, expected, "{link_id}");
            }
            other => panic!("{link_id}: {other:?}"),
        }
    }
    assert_eq!(writes(&opened), writes_before);
    assert_eq!(opened.count(is_new_revision), 0);
    assert_eq!(opened.count(is_storage_upload), 0);
}

/// A manifest is signed by the address key, carries no context, and for a one-block file
/// without thumbnails is 32 bytes the server holds: exactly an AES-256 session key. Served as
/// another file's content key with its `ManifestSignature` as `ContentKeyPacketSignature`, it
/// must not pass for a new revision: only the file's own key vouches for a key pdrive encrypts
/// under. Nothing is sent. A download accepts the address key there, and is still safe: the
/// manifest vouches for the account's encrypted blocks, which the planted key cannot decrypt, so
/// nothing is written.
#[test]
fn a_manifest_and_its_signature_moved_onto_a_content_key_are_refused() {
    let mut files = Vec::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            for name in ["donor", "target"] {
                files.push(
                    builder
                        .file_with_content(&root, name, FIRST, &ContentOptions::current())
                        .unwrap(),
                );
            }
        },
        fast_policy(),
    );
    let (donor, target) = (files[0].clone(), files[1].clone());
    let donor_revision = opened.file_on_server(&donor).active_revision.unwrap();
    let manifest: Vec<u8> = donor_revision
        .blocks
        .iter()
        .flat_map(|block| {
            base64::engine::general_purpose::STANDARD
                .decode(&block.hash)
                .unwrap()
        })
        .collect();
    assert_eq!(manifest.len(), 32, "a one-block file without thumbnails");
    let manifest_signature = donor_revision.manifest_signature.unwrap();
    opened
        .fake
        .change_drive(|drive| {
            let link = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == target)
                .unwrap();
            let packet = content_key_packet_for(&link.node_key, &manifest).unwrap();
            let file = link.file.as_mut().unwrap();
            file.content_key_packet = packet;
            file.content_key_packet_signature = manifest_signature;
        })
        .unwrap();
    let writes_before = writes(&opened);

    let node = opened.node(&target);
    match opened.upload_revision(&node, b"secret") {
        Err(UploadRevisionError::Seen(UploadRevisionSeenError::ContentKeySignature(fault))) => {
            assert_eq!(fault, SignatureFault::NotByNodeKey);
        }
        other => panic!("{other:?}"),
    }
    let mut written = Vec::new();
    match opened.drive().download(&node, opened.root(), &mut written) {
        Err(DownloadError::Seen(DownloadSeenError::BlockDecryption { index: 1, .. })) => {}
        other => panic!("{other:?}"),
    }
    assert!(written.is_empty());
    assert_eq!(writes(&opened), writes_before);
    assert_eq!(opened.count(is_new_revision), 0);
    assert_eq!(opened.count(is_storage_upload), 0);
}

/// Older clients signed the content key with the address key. A download accepts it, since
/// the manifest, by the account's own key, vouches for the blocks; a new revision does not, as
/// it would encrypt new content under a key an address-key signature cannot vouch for. The
/// manifest still has to be the account's: by a key of its own, the file is not downloaded.
#[test]
fn a_content_key_an_older_client_signed_downloads_but_gets_no_revision() {
    let mut files = Vec::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            for (name, signer) in [
                ("old", RevisionSigner::Owner),
                ("old-by-stranger", RevisionSigner::Stranger),
            ] {
                let options = ContentOptions {
                    signer,
                    ..ContentOptions::current()
                };
                let file = builder
                    .file_with_content(&root, name, FIRST, &options)
                    .unwrap();
                builder.sign_content_key_with_address_key(&file).unwrap();
                files.push(file);
            }
        },
        fast_policy(),
    );
    let (old, by_stranger) = (files[0].clone(), files[1].clone());

    assert_eq!(opened.download(&old), FIRST);
    let mut written = Vec::new();
    match opened
        .drive()
        .download(&opened.node(&by_stranger), opened.root(), &mut written)
    {
        Err(DownloadError::Seen(DownloadSeenError::Manifest(_))) => {}
        other => panic!("{other:?}"),
    }
    assert!(written.is_empty());
    let writes_before = writes(&opened);
    match opened.upload_revision(&opened.node(&old), b"new") {
        Err(UploadRevisionError::Seen(UploadRevisionSeenError::ContentKeySignature(fault))) => {
            assert_eq!(fault, SignatureFault::NotByNodeKey);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(writes(&opened), writes_before);
}

/// The copy of the content key `…/verification` serves is what the blocks are checked against
/// before they are sent: one that does not open to the key the file's own key vouched for stops
/// the upload before any block, and the draft is deleted.
#[test]
fn a_verification_copy_of_another_content_key_stops_the_upload() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let node_key = opened
        .fake
        .drive()
        .unwrap()
        .links
        .into_iter()
        .find(|link| link.link_id == file)
        .unwrap()
        .node_key;
    opened
        .fake
        .serve_verification_content_key_packet(forged_content_key_packet(&node_key).unwrap());
    let before = opened.node(&file).revision;

    let error = opened
        .upload_revision(&opened.node(&file), b"secret")
        .unwrap_err();

    match &error {
        UploadRevisionError::Seen(UploadRevisionSeenError::Aborted { cause, draft, .. }) => {
            assert!(matches!(**cause, AbortCause::ContentKeyMismatch), "{cause}");
            assert!(matches!(draft, DraftCleanup::Deleted), "{draft:?}");
        }
        other @ (UploadRevisionError::Sandbox(_)
        | UploadRevisionError::NotAFile
        | UploadRevisionError::WrongParent
        | UploadRevisionError::Seen(_)) => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_storage_upload), 0);
    assert_eq!(opened.count(is_commit), 0);
    assert!(opened.file_on_server(&file).draft.is_none());
    assert_eq!(opened.node(&file).revision, before);
}

/// The community client's bug B249: an upload planned on a stale view became the current
/// revision over the one another computer had just committed.
#[test]
fn a_revision_committed_elsewhere_since_the_listing_stops_the_upload() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let seen = opened.node(&file);
    let elsewhere = realistic_id("revision-from-another-device");
    opened
        .fake
        .change_drive(|drive| commit_elsewhere(drive, &file, &elsewhere))
        .unwrap();

    let error = opened.upload_revision(&seen, b"mine").unwrap_err();

    match &error {
        UploadRevisionError::Seen(UploadRevisionSeenError::RevisionChanged { current }) => {
            assert_eq!(current.as_ref().unwrap().as_str(), elsewhere);
        }
        other @ (UploadRevisionError::Sandbox(_)
        | UploadRevisionError::NotAFile
        | UploadRevisionError::WrongParent
        | UploadRevisionError::Seen(_)) => panic!("{other:?}"),
    }
    assert!(
        error.to_string().contains("nothing was uploaded"),
        "{error}"
    );
    // Stopped by the fresh read: not even a draft was asked for.
    assert_eq!(opened.count(is_new_revision), 0);
    let server = opened.file_on_server(&file);
    assert_eq!(server.active_revision.unwrap().revision_id, elsewhere);
    assert!(server.draft.is_none());
    assert_eq!(opened.download(&file), FIRST);
}

/// The same race, in the instant between pdrive's fresh read and its draft: the server's own
/// check of `CurrentRevisionID` stops it. Its answer, seen on the real server, is
/// 409/2511 without any detail: pdrive learns the new revision only by reading the file again.
#[test]
fn a_revision_committed_elsewhere_right_before_the_draft_is_refused_by_the_server() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let seen = opened.node(&file);
    let elsewhere = realistic_id("revision-from-another-device");
    let target = file.clone();
    let id = elsewhere.clone();
    opened
        .fake
        .change_drive_before(is_new_revision, move |drive| {
            commit_elsewhere(drive, &target, &id);
        })
        .unwrap();

    let error = opened
        .upload_revision(&seen, &content(UPLOAD_BLOCK_SIZE + 5, 3))
        .unwrap_err();

    match &error {
        UploadRevisionError::Seen(UploadRevisionSeenError::RevisionChanged { current }) => {
            assert_eq!(current.as_ref().unwrap().as_str(), elsewhere);
        }
        other @ (UploadRevisionError::Sandbox(_)
        | UploadRevisionError::NotAFile
        | UploadRevisionError::WrongParent
        | UploadRevisionError::Seen(_)) => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_new_revision), 1);
    assert_eq!(opened.count(is_storage_upload), 0);
    assert_eq!(opened.count(is_commit), 0);
    let server = opened.file_on_server(&file);
    assert_eq!(server.active_revision.unwrap().revision_id, elsewhere);
    assert!(server.draft.is_none());
    assert_eq!(
        server.obsolete_revisions.len(),
        1,
        "only the other device's commit"
    );
}

/// The server refuses a revision in another format than the file's
/// (docs/protocol/08-server-behavior.md § Checks the real server makes, rule 26): the file's own
/// content key keeps the format of its first revision.
#[test]
fn a_seipdv1_file_gets_a_seipdv1_revision() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV1, fast_policy());
    let bytes = content(UPLOAD_BLOCK_SIZE + 17, 8);

    opened.upload_revision(&opened.node(&file), &bytes).unwrap();

    let server = opened.file_on_server(&file);
    let key_packet = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &server.content_key_packet,
    )
    .unwrap();
    assert_eq!(fake_proton::packet_version(&key_packet), Some(3));
    let blocks = &server.active_revision.as_ref().unwrap().blocks;
    assert_eq!(blocks.len(), 2);
    for block in blocks {
        assert_eq!(block.data[0], 0xD2);
        assert_eq!(fake_proton::packet_version(&block.data), Some(1));
    }
    assert_eq!(opened.download(&file), bytes);

    // And a current file stays `SEIPDv2`.
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    opened.upload_revision(&opened.node(&file), b"v2").unwrap();
    let server = opened.file_on_server(&file);
    let block = &server.active_revision.as_ref().unwrap().blocks[0];
    assert_eq!(fake_proton::packet_version(&block.data), Some(2));
}

#[test]
fn our_orphan_revision_draft_is_deleted_then_the_upload_succeeds() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let orphan = realistic_id("orphan-draft-revision");
    opened
        .fake
        .change_drive(|drive| open_draft(drive, &file, &orphan, Some(CLIENT_UID)))
        .unwrap();

    let uploaded = opened
        .upload_revision(&opened.node(&file), b"second")
        .unwrap();

    assert_eq!(
        opened.count(is_new_revision),
        2,
        "refused once, then opened"
    );
    let deletions: Vec<String> = opened
        .fake
        .requests()
        .into_iter()
        .filter(is_revision_deletion)
        .map(|request| request.path)
        .collect();
    assert_eq!(deletions.len(), 1);
    assert!(
        deletions[0].ends_with(&format!("/files/{file}/revisions/{orphan}")),
        "{deletions:?}"
    );
    assert_eq!(opened.node(&file).revision, Some(uploaded.revision_id));
    assert_eq!(opened.download(&file), b"second");
    assert_eq!(opened.file_on_server(&file).obsolete_revisions.len(), 1);
}

/// The leftover of a run whose draft answer was lost: the next run recognizes it by its
/// `ClientUID` (saved with the session), deletes it and uploads.
#[test]
fn a_draft_left_by_a_lost_answer_is_cleared_by_the_next_upload() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, short_timeouts());
    let lost = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&lost);
    opened
        .fake
        .fault_matching(
            move |request| is_new_revision(request) && counted.fetch_add(1, Ordering::SeqCst) == 0,
            Fault::AnswerLate(Duration::from_secs(3)),
        )
        .unwrap();

    let error = opened
        .upload_revision(&opened.node(&file), b"lost")
        .unwrap_err();
    assert!(
        matches!(
            error,
            UploadRevisionError::Seen(UploadRevisionSeenError::DraftUnknown(_))
        ),
        "{error:?}"
    );
    assert!(
        opened.file_on_server(&file).draft.is_some(),
        "the draft was opened"
    );

    let uploaded = opened
        .upload_revision(&opened.node(&file), b"found")
        .unwrap();

    assert_eq!(opened.count(is_revision_deletion), 1);
    assert_eq!(opened.node(&file).revision, Some(uploaded.revision_id));
    assert_eq!(opened.download(&file), b"found");
}

#[test]
fn another_clients_revision_draft_is_a_typed_error_and_is_left_alone() {
    for client in [Some("official-web-client-0001"), None] {
        let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
        let theirs = realistic_id("their-draft-revision");
        opened
            .fake
            .change_drive(|drive| open_draft(drive, &file, &theirs, client))
            .unwrap();

        let error = opened
            .upload_revision(&opened.node(&file), b"mine")
            .unwrap_err();

        match &error {
            UploadRevisionError::Seen(UploadRevisionSeenError::DraftByOtherClient { draft }) => {
                assert_eq!(draft.as_ref().unwrap().as_str(), theirs, "{client:?}");
            }
            other @ (UploadRevisionError::Sandbox(_)
            | UploadRevisionError::NotAFile
            | UploadRevisionError::WrongParent
            | UploadRevisionError::Seen(_)) => panic!("{client:?}: {other:?}"),
        }
        assert!(error.to_string().contains("try again later"), "{error}");
        assert_eq!(opened.count(is_revision_deletion), 0);
        assert_eq!(opened.count(is_new_revision), 1);
        let server = opened.file_on_server(&file);
        assert_eq!(server.draft.unwrap().revision_id, theirs);
        assert_eq!(opened.download(&file), FIRST);
    }
}

#[test]
fn a_failure_halfway_deletes_our_revision_draft_and_keeps_the_file_as_it_was() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let before = opened.node(&file).revision;
    let uploads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&uploads);
    opened.fake.fail_matching(
        move |request| is_storage_upload(request) && counted.fetch_add(1, Ordering::SeqCst) >= 1,
        503,
    );

    let error = opened
        .upload_revision(&opened.node(&file), &content(2 * UPLOAD_BLOCK_SIZE, 4))
        .unwrap_err();

    match &error {
        UploadRevisionError::Seen(UploadRevisionSeenError::Aborted { cause, draft, .. }) => {
            assert!(
                matches!(
                    **cause,
                    AbortCause::Block(UploadBlockError::Storage { index: 2, .. })
                ),
                "{cause}"
            );
            assert!(matches!(draft, DraftCleanup::Deleted), "{draft:?}");
        }
        other @ (UploadRevisionError::Sandbox(_)
        | UploadRevisionError::NotAFile
        | UploadRevisionError::WrongParent
        | UploadRevisionError::Seen(_)) => panic!("{other:?}"),
    }
    // Read back as a draft before the deletion.
    let requests = opened.fake.requests();
    let deletion = requests.iter().position(is_revision_deletion).unwrap();
    assert!(
        requests[..deletion]
            .iter()
            .any(|request| request.method == "GET" && request.path.contains("/revisions/")),
        "the draft is read back first"
    );
    assert_eq!(opened.count(is_commit), 0);
    let server = opened.file_on_server(&file);
    assert!(server.draft.is_none());
    assert!(server.obsolete_revisions.is_empty());
    assert_eq!(opened.node(&file).revision, before);
    assert_eq!(opened.download(&file), FIRST);
}

#[test]
fn a_lost_commit_answer_is_read_back_and_never_replayed() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, short_timeouts());
    opened
        .fake
        .fault_matching(is_commit, Fault::AnswerLate(Duration::from_secs(3)))
        .unwrap();

    let uploaded = opened
        .upload_revision(&opened.node(&file), b"late")
        .unwrap();

    assert_eq!(uploaded.confirmed, CommitConfirmation::ReadBack);
    assert_eq!(opened.count(is_commit), 1);
    assert_eq!(opened.count(is_revision_deletion), 0);
    assert_eq!(opened.node(&file).revision, Some(uploaded.revision_id));
}

#[test]
fn a_commit_lost_before_it_happened_is_reported_and_its_draft_kept() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, short_timeouts());
    let before = opened.node(&file).revision;
    opened
        .fake
        .fault_matching(is_commit, Fault::Delay(Duration::from_secs(4)))
        .unwrap();

    let error = opened
        .upload_revision(&opened.node(&file), b"late")
        .unwrap_err();

    match &error {
        UploadRevisionError::Seen(UploadRevisionSeenError::CommitUnconfirmed {
            read_back, ..
        }) => {
            assert!(
                matches!(read_back, CommitReadBack::NotCommitted),
                "{read_back:?}"
            );
        }
        other @ (UploadRevisionError::Sandbox(_)
        | UploadRevisionError::NotAFile
        | UploadRevisionError::WrongParent
        | UploadRevisionError::Seen(_)) => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_commit), 1);
    // The caller decides: a commit that may still land is not pulled from under it.
    assert_eq!(opened.count(is_revision_deletion), 0);
    assert_eq!(opened.node(&file).revision, before);
}

#[test]
fn revisions_stay_inside_the_test_folder_and_need_the_file_as_listed() {
    let mut test_folder = String::new();
    let mut outside = String::new();
    let mut documents = String::new();
    let mut nested = String::new();
    let mut inside = String::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            test_folder = builder.folder(&root, "proton-drive-linux-tests").unwrap();
            outside = builder
                .file_with_content(&root, "secret.txt", FIRST, &ContentOptions::current())
                .unwrap();
            documents = builder.folder(&root, "Documents").unwrap();
            nested = builder
                .file_with_content(&documents, "notes.txt", FIRST, &ContentOptions::current())
                .unwrap();
            inside = builder
                .file_with_content(&test_folder, "mine.txt", FIRST, &ContentOptions::current())
                .unwrap();
        },
        fast_policy(),
    );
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
    let in_folder = |folder: &UnlockedFolder, link_id: &str| {
        opened
            .children(folder)
            .into_iter()
            .find(|child| child.node().link_id.as_str() == link_id)
            .unwrap()
            .into_node()
    };
    let revise = |node: &RemoteNode, parent: &UnlockedFolder| {
        sandboxed.upload_revision(
            node,
            parent,
            node.revision.as_ref().unwrap(),
            &mut &b"overwritten"[..],
            ByteCount::new(11),
            None,
        )
    };

    // A file at the root: refused before any request.
    let secret = opened.node(&outside);
    let before = opened.fake.requests().len();
    assert!(matches!(
        revise(&secret, opened.root()),
        Err(UploadRevisionError::Sandbox(PrecheckNodeRefusal::Outside(
            _
        )))
    ));
    assert_eq!(
        opened.fake.requests().len(),
        before,
        "refused before any request"
    );
    // A file deeper outside: refused on its ancestors as the server gives them.
    let notes = in_folder(folder(&documents), &nested);
    assert!(matches!(
        revise(&notes, folder(&documents)),
        Err(UploadRevisionError::Seen(
            UploadRevisionSeenError::Ancestry(CheckSandboxError::Refused(_))
        ))
    ));
    assert_eq!(
        opened.count(is_new_revision),
        0,
        "no draft outside the test folder"
    );
    assert_eq!(opened.download(&outside), FIRST);
    // Inside the test folder: allowed.
    let mine = in_folder(folder(&test_folder), &inside);
    assert!(revise(&mine, folder(&test_folder)).is_ok());
    let secret = opened.node(&outside);

    // A folder is not a file; a file listed in another folder is refused.
    let folder_node = opened.node(&test_folder);
    assert!(matches!(
        opened.upload_revision_with(
            &opened.drive(),
            &folder_node,
            &RevisionId::new("x".to_owned()).unwrap(),
            b"x"
        ),
        Err(UploadRevisionError::NotAFile)
    ));
    assert!(matches!(
        opened.drive().upload_revision(
            &secret,
            folder(&test_folder),
            secret.revision.as_ref().unwrap(),
            &mut &b"x"[..],
            ByteCount::new(1),
            None,
        ),
        Err(UploadRevisionError::Seen(
            UploadRevisionSeenError::WrongParent
        ))
    ));
}

// ----- Drafts of new files (`upload_new`) -----

#[test]
fn our_orphan_draft_of_a_new_file_is_deleted_then_the_upload_succeeds() {
    let opened = open_with(|_| {}, short_timeouts());
    let lost = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&lost);
    // The first draft is created, but its answer never arrives in time.
    opened
        .fake
        .fault_matching(
            move |request| {
                request.method == "POST"
                    && request.path.ends_with("/files")
                    && counted.fetch_add(1, Ordering::SeqCst) == 0
            },
            Fault::AnswerLate(Duration::from_secs(3)),
        )
        .unwrap();
    let name = NewName::new("report.pdf".to_owned()).unwrap();
    let upload = |bytes: &[u8]| {
        opened.drive().upload_new(
            opened.root(),
            &name,
            &mut &bytes[..],
            ByteCount::new(bytes.len() as u64),
            None,
        )
    };

    let error = upload(b"lost").unwrap_err();
    assert!(matches!(error, UploadError::DraftUnknown(_)), "{error:?}");
    let orphan: Vec<String> = opened
        .fake
        .drive()
        .unwrap()
        .links
        .iter()
        .filter(|link| link.state == 0)
        .map(|link| link.link_id.clone())
        .collect();
    assert_eq!(orphan.len(), 1, "the draft holds the name");

    let uploaded = upload(b"found").unwrap();

    let deletions: Vec<RecordedRequest> = opened
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/delete_multiple"))
        .collect();
    assert_eq!(deletions.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&deletions[0].body).unwrap();
    assert_eq!(body["LinkIDs"], serde_json::json!([orphan[0]]));
    let drive = opened.fake.drive().unwrap();
    assert!(drive.links.iter().all(|link| link.link_id != orphan[0]));
    assert_eq!(
        drive.links.len(),
        2,
        "the root and the uploaded file, nothing else"
    );
    let listed = opened.node(uploaded.link_id.as_str());
    assert_eq!(listed.name.as_ref().unwrap().as_str(), "report.pdf");
    assert_eq!(opened.download(uploaded.link_id.as_str()), b"found");
}

#[test]
fn our_draft_that_cannot_be_deleted_is_reported_and_nothing_else_happens() {
    let mut draft = String::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            draft = builder.draft(&root, "report.pdf").unwrap();
        },
        fast_policy(),
    );
    let target = draft.clone();
    opened
        .fake
        .change_drive(|drive| {
            let file = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == target)
                .and_then(|link| link.file.as_mut())
                .unwrap();
            file.draft.as_mut().unwrap().client_uid = Some(CLIENT_UID.to_owned());
        })
        .unwrap();
    opened
        .fake
        .fail_matching(|request| request.path.ends_with("/delete_multiple"), 503);

    let error = opened
        .drive()
        .upload_new(
            opened.root(),
            &NewName::new("report.pdf".to_owned()).unwrap(),
            &mut &b"x"[..],
            ByteCount::new(1),
            None,
        )
        .unwrap_err();

    match &error {
        UploadError::OwnDraftNotCleared {
            cleanup: DraftCleanup::Kept(_),
        } => {}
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
        | UploadError::Aborted { .. }
        | UploadError::CommitUnconfirmed { .. }) => panic!("{other:?}"),
    }
    assert!(
        error
            .to_string()
            .contains("the next upload will delete it first"),
        "{error}"
    );
    assert_eq!(
        opened.count(|request| request.method == "POST" && request.path.ends_with("/files")),
        1,
        "not created again"
    );
    assert!(
        opened
            .fake
            .drive()
            .unwrap()
            .links
            .iter()
            .any(|link| link.link_id == draft)
    );
}

/// A draft is a file without an active revision, whatever its `State` says (the JS SDK's rule,
/// the listing's): one of ours shown with `State` 1 is ours to delete all the same, and the
/// upload goes ahead, instead of stopping on a draft the listing itself calls a draft.
#[test]
fn our_draft_without_an_active_revision_is_deleted_whatever_its_state_says() {
    let mut draft = String::new();
    let opened = open_with(
        |builder| {
            let root = builder.root();
            draft = builder.draft(&root, "report.pdf").unwrap();
        },
        fast_policy(),
    );
    let target = draft.clone();
    opened
        .fake
        .change_drive(|drive| {
            let link = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == target)
                .unwrap();
            link.state = 1;
            let file = link.file.as_mut().unwrap();
            file.draft.as_mut().unwrap().client_uid = Some(CLIENT_UID.to_owned());
        })
        .unwrap();
    let listed = opened.node(&draft);
    assert_eq!(listed.state, pdrive_proton::drive::NodeState::Draft);

    let uploaded = opened
        .drive()
        .upload_new(
            opened.root(),
            &NewName::new("report.pdf".to_owned()).unwrap(),
            &mut &b"x"[..],
            ByteCount::new(1),
            None,
        )
        .unwrap();

    assert_eq!(
        opened.count(|request| request.path.ends_with("/delete_multiple")),
        1
    );
    let drive = opened.fake.drive().unwrap();
    assert!(drive.links.iter().all(|link| link.link_id != draft));
    assert_eq!(opened.download(uploaded.link_id.as_str()), b"x");
}

#[test]
fn the_version_history_lists_every_revision_with_its_state_and_uploader() {
    let (opened, file) = with_file(FIRST, ContentFormat::SeipdV2, fast_policy());
    let first = opened.node(&file).revision.unwrap();
    let link_id = LinkId::new(file.clone()).unwrap();
    let drive = opened.drive();
    let listed = |drive: &DriveClient<'_>| -> Vec<(RevisionId, RevisionState, Option<String>)> {
        drive
            .list_revisions(&link_id)
            .unwrap()
            .into_iter()
            .map(|revision| (revision.revision_id, revision.state, revision.client_uid))
            .collect()
    };
    assert_eq!(
        listed(&drive),
        [(first.clone(), RevisionState::Active, None)]
    );

    let second = opened
        .upload_revision(&opened.node(&file), b"second")
        .unwrap();
    let third = opened
        .upload_revision(&opened.node(&file), b"third")
        .unwrap();
    // A refused upload from a stale revision adds nothing to the history.
    let stale = opened.upload_revision_with(&drive, &opened.node(&file), &first, b"stale");
    assert!(matches!(
        stale,
        Err(UploadRevisionError::Seen(
            UploadRevisionSeenError::RevisionChanged { .. }
        ))
    ));
    // Like the real server: no `ClientUID` once committed, even for ours.
    assert_eq!(
        listed(&drive),
        [
            (first.clone(), RevisionState::Obsolete, None),
            (second.revision_id.clone(), RevisionState::Obsolete, None),
            (third.revision_id.clone(), RevisionState::Active, None),
        ]
    );
    let ours = Some(CLIENT_UID.to_owned());

    let draft = realistic_id("left-open");
    opened
        .fake
        .change_drive(|drive| open_draft(drive, &file, &draft, Some(CLIENT_UID)))
        .unwrap();
    let history = drive.list_revisions(&link_id).unwrap();
    assert_eq!(history.len(), 4);
    let last = history.last().unwrap();
    assert_eq!(
        (
            last.revision_id.as_str(),
            last.state,
            last.client_uid.clone()
        ),
        (draft.as_str(), RevisionState::Draft, ours)
    );
    // The sizes are those of the encrypted blocks: more than the plaintext, never less.
    assert!(
        history
            .iter()
            .take(3)
            .all(|revision| revision.size.get() > 0)
    );
}
