//! Verified download against the fake server: sizes and formats, every check, every injected
//! failure, the sandbox guard. The fake's files are made by its account factory directly with
//! `proton_rpgp` (`DriveBuilder::file_with_content`), independently of pdrive's `crypto` module.

#![cfg(test)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{
    BLOCK_SIZE, ContentFormat, ContentOptions, Declared, DriveBuilder, FakeDrive, FakeProton,
    FakeUser, FakeUserKey, RecordedRequest, RevisionSigner, inactive_address_key, other_user,
    user_key,
};
use pdrive_proton::account::{AccountKeys, ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    CheckSandboxError, DeclaredCheck, DownloadError, DownloadReport, DownloadSeenError,
    DriveClient, ListedNode, MyFiles, NodeState, Sha1Digest, SignatureFault, UnlockedFolder,
    list_folder, open_my_files,
};
use pdrive_proton::ids::LinkId;
use pdrive_proton::sandbox::{AncestryRefusal, PrecheckNodeRefusal, Sandbox};
use pdrive_proton::session::AuthenticatedClient;
use sha1::Digest as _;

struct Opened {
    fake: FakeProton,
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open_user(user: FakeUser) -> Opened {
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

fn open(build: impl FnOnce(&mut DriveBuilder)) -> Opened {
    open_user(alice_with_drive_and_key(build).0)
}

/// Bytes that differ from block to block, from a seed: a block mixed up with another, or a
/// short read, would not go unnoticed.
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

/// Megabytes compared by length and digest, so that a failure stays readable.
fn assert_same(written: &[u8], expected: &[u8]) {
    assert_eq!(
        (written.len(), sha1_of(written)),
        (expected.len(), sha1_of(expected))
    );
}

fn options(format: ContentFormat) -> ContentOptions {
    ContentOptions {
        format,
        ..ContentOptions::current()
    }
}

fn is_block_fetch(request: &RecordedRequest) -> bool {
    request.path == "storage/blocks"
}

fn is_revision_listing(request: &RecordedRequest) -> bool {
    request.path.contains("/revisions/")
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
            Sandbox::TestFolder(LinkId::new(test_folder.to_owned()).unwrap()),
        )
    }

    fn root(&self) -> &UnlockedFolder {
        self.my_files.root()
    }

    fn child(&self, folder: &UnlockedFolder, link_id: &str) -> ListedNode {
        list_folder(&self.client, &self.account, &self.my_files, folder)
            .unwrap()
            .into_iter()
            .find(|child| child.node().link_id.as_str() == link_id)
            .unwrap()
    }

    /// Downloads `link_id`, a child of the root, with `drive`.
    fn download_with(
        &self,
        drive: &DriveClient<'_>,
        parent: &UnlockedFolder,
        link_id: &str,
    ) -> Result<(Vec<u8>, DownloadReport), DownloadError> {
        let file = self.child(parent, link_id);
        let mut written = Vec::new();
        drive
            .download(file.node(), parent, &mut written)
            .map(|report| (written, report))
    }

    fn download(&self, link_id: &str) -> Result<(Vec<u8>, DownloadReport), DownloadError> {
        self.download_with(&self.drive(), self.root(), link_id)
    }

    fn count(&self, matches: impl Fn(&RecordedRequest) -> bool) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|request| matches(request))
            .count()
    }
}

/// The file `link_id` of `drive`, to alter it.
fn revision_of<'a>(drive: &'a mut FakeDrive, link_id: &str) -> &'a mut fake_proton::FakeRevision {
    drive
        .links
        .iter_mut()
        .find(|link| link.link_id == link_id)
        .and_then(|link| link.file.as_mut())
        .and_then(|file| file.active_revision.as_mut())
        .unwrap()
}

#[test]
fn every_size_and_both_formats_download_and_verify() {
    let sizes = [0, 1, BLOCK_SIZE, BLOCK_SIZE + 1, 2 * BLOCK_SIZE + 12_345];
    for format in [ContentFormat::SeipdV1, ContentFormat::SeipdV2] {
        let mut ids = Vec::new();
        let opened = open(|builder| {
            let root = builder.root();
            for (seed, size) in sizes.iter().enumerate() {
                let bytes = content(*size, seed as u64);
                ids.push((
                    builder
                        .file_with_content(&root, &format!("f{size}"), &bytes, &options(format))
                        .unwrap(),
                    bytes,
                ));
            }
        });

        for (link_id, expected) in &ids {
            let (written, report) = opened.download(link_id).unwrap();

            assert_same(&written, expected);
            assert_eq!(report.size, ByteCount::new(expected.len() as u64));
            assert_eq!(report.sha1, sha1_of(expected));
            assert_eq!(report.blocks, expected.len().div_ceil(BLOCK_SIZE));
            assert_eq!(report.declared_size, DeclaredCheck::Matched);
            assert_eq!(report.declared_sha1, DeclaredCheck::Matched);
        }
    }
}

/// The two formats of the test above are what they say, on the wire: the key packet is a PKESK
/// v3 or v6 (RFC 9580 § 5.1), the blocks SEIPD v1 or v2 (§ 5.13).
#[test]
fn the_two_formats_are_distinct_packet_versions() {
    let mut ids = Vec::new();
    let opened = open(|builder| {
        let root = builder.root();
        for format in [ContentFormat::SeipdV1, ContentFormat::SeipdV2] {
            ids.push(
                builder
                    .file_with_content(
                        &root,
                        &format!("{format:?}"),
                        &content(50, 1),
                        &options(format),
                    )
                    .unwrap(),
            );
        }
    });
    let drive = opened.fake.drive().unwrap();
    for (link_id, version) in ids.iter().zip([(3, 1), (6, 2)]) {
        let file = drive
            .links
            .iter()
            .find(|link| &link.link_id == link_id)
            .and_then(|link| link.file.as_ref())
            .unwrap();
        let key_packet = base64::engine::general_purpose::STANDARD
            .decode(&file.content_key_packet)
            .unwrap();
        let block = &file.active_revision.as_ref().unwrap().blocks[0].data;
        // New-format headers with a one-octet length: tag, length, then the version.
        assert_eq!(
            (key_packet[0], key_packet[2], block[0], block[2]),
            (0xC1, version.0, 0xD2, version.1),
            "{link_id}"
        );
        assert!(opened.download(link_id).is_ok());
    }
}

#[test]
fn blocks_of_any_size_are_paged_ten_by_ten() {
    // B85 (a bug of the community client): old clients did not always cut 4 MiB blocks.
    let cases = [(25, 3), (10, 2), (9, 1), (20, 3)];
    let mut ids = Vec::new();
    let opened = open(|builder| {
        let root = builder.root();
        for (blocks, _) in cases {
            let bytes = content(blocks * 1_000, blocks as u64);
            let options = ContentOptions {
                block_size: 1_000,
                ..ContentOptions::current()
            };
            ids.push((
                builder
                    .file_with_content(&root, &format!("b{blocks}"), &bytes, &options)
                    .unwrap(),
                bytes,
            ));
        }
    });

    for ((link_id, expected), (blocks, pages)) in ids.iter().zip(cases) {
        let listings_before = opened.count(is_revision_listing);

        let (written, report) = opened.download(link_id).unwrap();

        assert_same(&written, expected);
        assert_eq!(report.blocks, blocks);
        // A full page is followed by one more request, which comes back short or empty.
        assert_eq!(
            opened.count(is_revision_listing) - listings_before,
            pages,
            "{blocks} blocks"
        );
    }
    let listings: Vec<String> = opened
        .fake
        .requests()
        .into_iter()
        .filter(is_revision_listing)
        .map(|request| request.path)
        .collect();
    assert!(
        listings
            .iter()
            .any(|path| path.ends_with("?PageSize=10&FromBlockIndex=21")),
        "{listings:?}"
    );
}

#[test]
fn a_file_without_attributes_downloads_on_the_signed_manifest_alone() {
    let mut id = String::new();
    let bytes = content(5_000, 7);
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            declared: Declared::Nothing,
            ..ContentOptions::current()
        };
        id = builder
            .file_with_content(&root, "old.bin", &bytes, &options)
            .unwrap();
    });

    let (written, report) = opened.download(&id).unwrap();

    assert_same(&written, &bytes);
    assert_eq!(report.declared_size, DeclaredCheck::NotDeclared);
    assert_eq!(report.declared_sha1, DeclaredCheck::NotDeclared);
    // What the synced state will record, since Proton has none.
    assert_eq!(report.sha1, sha1_of(&bytes));
}

#[test]
fn content_that_contradicts_its_declared_size_or_sha1_is_refused() {
    let mut ids = Vec::new();
    let bytes = content(3_000, 11);
    let opened = open(|builder| {
        let root = builder.root();
        for declared in [Declared::WrongSize, Declared::WrongSha1] {
            let options = ContentOptions {
                declared,
                ..ContentOptions::current()
            };
            ids.push(
                builder
                    .file_with_content(&root, &format!("{declared:?}"), &bytes, &options)
                    .unwrap(),
            );
        }
    });

    match opened.download(&ids[0]) {
        Err(DownloadError::Seen(DownloadSeenError::SizeMismatch { declared, actual })) => {
            assert_eq!(declared, ByteCount::new(3_001));
            assert_eq!(actual, ByteCount::new(3_000));
        }
        other => panic!("{other:?}"),
    }
    match opened.download(&ids[1]) {
        Err(DownloadError::Seen(DownloadSeenError::Sha1Mismatch { declared, actual })) => {
            assert_eq!(declared, sha1_of(b"other bytes"));
            assert_eq!(actual, sha1_of(&bytes));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_manifest_that_does_not_verify_stops_everything_before_any_block() {
    let mut ids = Vec::new();
    let opened = open(|builder| {
        let root = builder.root();
        for (name, signer) in [
            ("stranger", RevisionSigner::Stranger),
            ("nobody", RevisionSigner::Nobody),
            ("swapped", RevisionSigner::Owner),
        ] {
            let options = ContentOptions {
                signer,
                block_size: 1_000,
                ..ContentOptions::current()
            };
            ids.push(
                builder
                    .file_with_content(&root, name, &content(2_500, 3), &options)
                    .unwrap(),
            );
        }
    });
    // The server swaps a block for another one of its own, with its hash: everything matches
    // but the uploader's signature.
    let swapped = ids[2].clone();
    opened
        .fake
        .change_drive(|drive| {
            let revision = revision_of(drive, &swapped);
            let other = revision.blocks[0].clone();
            revision.blocks[1].data = other.data;
            revision.blocks[1].hash = other.hash;
        })
        .unwrap();

    for (link_id, expected) in ids.iter().zip([
        SignatureFault::UnknownSigner {
            claimed: Some("alice@proton.test".to_owned()),
        },
        SignatureFault::Missing,
        SignatureFault::Invalid,
    ]) {
        match opened.download(link_id) {
            Err(DownloadError::Seen(DownloadSeenError::Manifest(fault))) => {
                assert_eq!(fault, expected);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(opened.count(is_block_fetch), 0);
}

#[test]
fn an_altered_or_truncated_block_is_fetched_twice_then_refused() {
    let mut ids = Vec::new();
    let opened = open(|builder| {
        let root = builder.root();
        for name in ["altered", "truncated"] {
            let options = ContentOptions {
                block_size: 1_000,
                ..ContentOptions::current()
            };
            ids.push(
                builder
                    .file_with_content(&root, name, &content(3_000, 5), &options)
                    .unwrap(),
            );
        }
    });
    let (altered, truncated) = (ids[0].clone(), ids[1].clone());
    opened
        .fake
        .change_drive(|drive| {
            // The listed hash stays the one computed at upload, as on the real server.
            let block = std::sync::Arc::make_mut(&mut revision_of(drive, &altered).blocks[1].data);
            let middle = block.len() / 2;
            block[middle] ^= 0x01;
            let block =
                std::sync::Arc::make_mut(&mut revision_of(drive, &truncated).blocks[2].data);
            let half = block.len() / 2;
            block.truncate(half);
        })
        .unwrap();

    for (link_id, index) in [(&altered, 2), (&truncated, 3)] {
        let fetches_before = opened.count(is_block_fetch);

        match opened.download(link_id) {
            Err(DownloadError::Seen(DownloadSeenError::BlockHash { index: failed })) => {
                assert_eq!(failed, index);
            }
            other => panic!("{other:?}"),
        }
        // The blocks before it once each, the bad one twice, none after it.
        assert_eq!(
            opened.count(is_block_fetch) - fetches_before,
            usize::try_from(index).unwrap() + 1
        );
    }
}

#[test]
fn an_expired_url_is_renewed_once_by_listing_its_page_again() {
    let mut id = String::new();
    let bytes = content(3_000, 9);
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            block_size: 1_000,
            ..ContentOptions::current()
        };
        id = builder
            .file_with_content(&root, "slow.bin", &bytes, &options)
            .unwrap();
    });
    let file = opened.child(opened.root(), &id);
    // As if 30 minutes had passed between the first block and the second.
    opened.fake.expire_block_urls_at_fetch(2);

    let mut written = Vec::new();
    let report = opened
        .drive()
        .download(file.node(), opened.root(), &mut written)
        .unwrap();

    assert_same(&written, &bytes);
    assert_eq!(report.sha1, sha1_of(&bytes));
    let listings: Vec<String> = opened
        .fake
        .requests()
        .into_iter()
        .filter(is_revision_listing)
        .map(|request| request.path)
        .collect();
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(listings[1].ends_with("FromBlockIndex=2"), "{listings:?}");
    assert_eq!(opened.count(is_block_fetch), 4);
}

#[test]
fn a_url_that_expires_again_right_after_renewal_is_an_error() {
    let mut id = String::new();
    let opened = open(|builder| {
        let root = builder.root();
        id = builder
            .file_with_content(&root, "a", &content(10, 1), &ContentOptions::current())
            .unwrap();
    });
    opened.fake.fail_matching(is_block_fetch, 404);

    match opened.download(&id) {
        Err(DownloadError::Seen(DownloadSeenError::BlockExpired { index: 1 })) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_revision_listing), 2);
}

#[test]
fn a_renewed_listing_with_other_hashes_means_the_revision_changed() {
    let mut id = String::new();
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            block_size: 1_000,
            ..ContentOptions::current()
        };
        id = builder
            .file_with_content(&root, "a", &content(2_000, 1), &options)
            .unwrap();
    });
    let file = opened.child(opened.root(), &id);
    // After the manifest was checked and the first block served, the listing changes, and the
    // second block's URL has expired: the renewed listing is not the one that was verified.
    let changed = id.clone();
    opened
        .fake
        .change_drive_at_fetch(2, move |drive| {
            let revision = revision_of(drive, &changed);
            revision.blocks[1].hash = revision.blocks[0].hash.clone();
        })
        .unwrap();
    opened.fake.expire_block_urls_at_fetch(2);
    let mut written = Vec::new();

    match opened
        .drive()
        .download(file.node(), opened.root(), &mut written)
    {
        Err(DownloadError::Seen(DownloadSeenError::BlockRelisted { index: 2 })) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_revision_listing), 2);
}

#[test]
fn a_revision_made_obsolete_during_the_download_is_still_read() {
    let mut id = String::new();
    let bytes = content(2_000, 1);
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            block_size: 1_000,
            ..ContentOptions::current()
        };
        id = builder
            .file_with_content(&root, "a", &bytes, &options)
            .unwrap();
    });
    let file = opened.child(opened.root(), &id);
    // Another client commits a new revision after the first block was served, and the second
    // block's URL has expired: Proton still lists and serves the revision being read, now
    // obsolete, with the same hashes.
    let changed = id.clone();
    opened
        .fake
        .change_drive_at_fetch(2, move |drive| {
            let file = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == changed)
                .and_then(|link| link.file.as_mut())
                .unwrap();
            let mut newer = file.active_revision.clone().unwrap();
            newer.revision_id = format!("{}-newer", newer.revision_id);
            let older = file.active_revision.replace(newer).unwrap();
            file.obsolete_revisions.push(older);
        })
        .unwrap();
    opened.fake.expire_block_urls_at_fetch(2);
    let mut written = Vec::new();

    opened
        .drive()
        .download(file.node(), opened.root(), &mut written)
        .unwrap();
    assert_same(&written, &bytes);
    assert_eq!(opened.count(is_revision_listing), 2);
}

#[test]
fn a_transient_storage_failure_is_retried_and_a_lasting_one_is_reported() {
    let mut ids = Vec::new();
    let bytes = content(100, 4);
    let opened = open(|builder| {
        let root = builder.root();
        for name in ["a", "b"] {
            ids.push(
                builder
                    .file_with_content(&root, name, &bytes, &ContentOptions::current())
                    .unwrap(),
            );
        }
    });
    let failures = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&failures);
    opened.fake.fail_matching(
        move |request| is_block_fetch(request) && counter.fetch_add(1, Ordering::SeqCst) == 0,
        503,
    );

    let (written, _) = opened.download(&ids[0]).unwrap();
    assert_same(&written, &bytes);

    opened.fake.fail_matching(is_block_fetch, 503);
    match opened.download(&ids[1]) {
        Err(DownloadError::Seen(DownloadSeenError::Storage { index: 1, .. })) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn thumbnails_come_first_in_the_manifest_sorted_by_type() {
    let mut id = String::new();
    let bytes = content(2_000, 6);
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            thumbnails: vec![2, 1],
            ..ContentOptions::current()
        };
        id = builder
            .file_with_content(&root, "photo.jpg", &bytes, &options)
            .unwrap();
    });

    let (written, _) = opened.download(&id).unwrap();

    assert_same(&written, &bytes);
}

/// In "My files", only the account's own addresses vouch for content: another user's keys could
/// only come from the server, which would then choose who signs. Such a file, or one without a
/// signer (whose manifest the file's own key, which the server can make, would sign), is not
/// downloaded, and nobody is asked for keys.
#[test]
fn a_file_signed_by_another_user_or_by_nobody_named_is_not_downloaded() {
    let bob_key = other_user("bob@proton.test").unwrap();
    let mut ids = Vec::new();
    let bytes = content(1_500, 8);
    let opened = open(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            signer: RevisionSigner::OtherUser {
                key: Box::new(bob_key.clone()),
                email: "bob@proton.test".to_owned(),
            },
            ..ContentOptions::current()
        };
        ids.push(
            builder
                .file_with_content(&root, "by-bob", &bytes, &options)
                .unwrap(),
        );
        ids.push(
            builder
                .file_with_content(&root, "anonymous", &bytes, &ContentOptions::current())
                .unwrap(),
        );
    });
    let anonymous = ids[1].clone();
    opened
        .fake
        .change_drive(|drive| revision_of(drive, &anonymous).signature_email = None)
        .unwrap();

    for (link_id, claimed) in ids.iter().zip([Some("bob@proton.test".to_owned()), None]) {
        match opened.download(link_id) {
            Err(DownloadError::Seen(DownloadSeenError::Manifest(
                SignatureFault::UnknownSigner { claimed: named },
            ))) => assert_eq!(named, claimed),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(opened.count(is_block_fetch), 0);
    assert_eq!(
        opened.count(|request| request.path.starts_with("core/v4/keys")),
        0
    );
}

/// A file written before a password reset whose keys were never reactivated: its manifest is
/// signed by an address key that is now inactive, and locked for good. Nothing vouches for an
/// inactive key but the server: the file is named as signed by a retired key, and not
/// downloaded. Once the user reactivates the old keys, they are active and verify again.
#[test]
fn a_file_signed_by_a_retired_key_of_the_address_is_named_and_not_downloaded() {
    let (old_user_key, old_material) = user_key(
        "fake-user-key-0",
        "alice@proton.test",
        b"the password before the reset",
    )
    .unwrap();
    let (former_key, former_material) = inactive_address_key(
        "fake-address-key-0",
        "alice@proton.test",
        &old_material,
        &old_material,
    )
    .unwrap();
    let bytes = content(1_500, 9);
    let mut link_id = String::new();
    let (mut user, _) = alice_with_drive_and_key(|builder| {
        let root = builder.root();
        let options = ContentOptions {
            signer: RevisionSigner::FormerOwnerKey(Box::new(former_material.clone())),
            ..ContentOptions::current()
        };
        link_id = builder
            .file_with_content(&root, "before-the-reset.txt", &bytes, &options)
            .unwrap();
    });
    user.user_keys.push(FakeUserKey {
        primary: false,
        active: false,
        ..old_user_key
    });
    user.addresses[0].keys.push(former_key);

    let opened = open_user(user);

    assert!(
        opened.account.failures().is_empty(),
        "an inactive key is never unlocked: {:?}",
        opened.account.failures()
    );
    let listed = opened.child(opened.root(), &link_id);
    assert_eq!(
        listed.node().signatures.attributes,
        Some(VerificationResult::NoKey)
    );
    match opened.download(&link_id) {
        Err(DownloadError::Seen(DownloadSeenError::Manifest(SignatureFault::RetiredKey))) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(opened.count(is_block_fetch), 0);
}

/// The content key vouches for the blocks the manifest lists: a packet whose signature does not
/// verify (here, another file's) may be the server's, and the file is not downloaded.
#[test]
fn a_content_key_signature_that_does_not_verify_stops_the_download() {
    let mut ids = Vec::new();
    let bytes = content(700, 2);
    let opened = open(|builder| {
        let root = builder.root();
        for name in ["a", "b", "c"] {
            ids.push(
                builder
                    .file_with_content(&root, name, &bytes, &ContentOptions::current())
                    .unwrap(),
            );
        }
    });
    let (first, second, third) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
    opened
        .fake
        .change_drive(|drive| {
            let signature = drive
                .links
                .iter()
                .find(|link| link.link_id == second)
                .and_then(|link| link.file.as_ref())
                .map(|file| file.content_key_packet_signature.clone())
                .unwrap();
            for (link_id, signature) in [(&first, signature), (&third, String::new())] {
                drive
                    .links
                    .iter_mut()
                    .find(|link| link.link_id == *link_id)
                    .and_then(|link| link.file.as_mut())
                    .unwrap()
                    .content_key_packet_signature = signature;
            }
        })
        .unwrap();

    for (link_id, expected) in [
        (
            &first,
            SignatureFault::UnknownSigner {
                claimed: Some("alice@proton.test".to_owned()),
            },
        ),
        (&third, SignatureFault::Missing),
    ] {
        match opened.download(link_id) {
            Err(DownloadError::Seen(DownloadSeenError::ContentKeySignature(fault))) => {
                assert_eq!(fault, expected);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(opened.count(is_block_fetch), 0);
    assert_eq!(opened.count(is_revision_listing), 0);
}

#[test]
fn a_file_that_changed_since_it_was_listed_is_not_downloaded() {
    let mut ids = Vec::new();
    let opened = open(|builder| {
        let root = builder.root();
        for name in ["edited", "trashed", "deleted", "renamed"] {
            ids.push(
                builder
                    .file_with_content(&root, name, &content(100, 1), &ContentOptions::current())
                    .unwrap(),
            );
        }
    });
    let listed: Vec<ListedNode> = ids
        .iter()
        .map(|id| opened.child(opened.root(), id))
        .collect();
    let changed = ids.clone();
    opened
        .fake
        .change_drive(|drive| {
            revision_of(drive, &changed[0]).revision_id = fake_proton::realistic_id("new-revision");
            for link in &mut drive.links {
                if link.link_id == changed[1] {
                    link.state = 2;
                }
                if link.link_id == changed[3] {
                    link.name_hash = Some("0".repeat(64));
                }
            }
            drive.links.retain(|link| link.link_id != changed[2]);
        })
        .unwrap();
    let drive = opened.drive();
    let mut written = Vec::new();

    for (file, expected) in listed
        .iter()
        .zip(["changed", "changed", "vanished", "fine"])
    {
        let result = drive.download(file.node(), opened.root(), &mut written);
        match (expected, result) {
            ("changed", Err(DownloadError::Seen(DownloadSeenError::Changed)))
            | ("vanished", Err(DownloadError::Seen(DownloadSeenError::Vanished)))
            | ("fine", Ok(_)) => {}
            (expected, other) => panic!("{expected}: {other:?}"),
        }
    }
}

#[test]
fn only_files_with_content_from_their_own_folder_are_downloaded() {
    let (mut folder, mut file, mut draft) = (String::new(), String::new(), String::new());
    let opened = open(|builder| {
        let root = builder.root();
        folder = builder.folder(&root, "docs").unwrap();
        file = builder
            .file_with_content(&folder, "a", &content(10, 1), &ContentOptions::current())
            .unwrap();
        draft = builder.draft(&root, "partial").unwrap();
    });
    let docs = opened.child(opened.root(), &folder);
    let drive = opened.drive();
    let mut written = Vec::new();

    let listed_draft = opened.child(opened.root(), &draft);
    assert_eq!(listed_draft.node().state, NodeState::Draft);
    assert!(matches!(
        drive.download(listed_draft.node(), opened.root(), &mut written),
        Err(DownloadError::Draft)
    ));
    assert!(matches!(
        drive.download(docs.node(), opened.root(), &mut written),
        Err(DownloadError::NotAFile)
    ));
    let docs_folder = docs.folder().unwrap();
    let listed_file = opened.child(docs_folder, &file);
    assert!(matches!(
        drive.download(listed_file.node(), opened.root(), &mut written),
        Err(DownloadError::Seen(DownloadSeenError::WrongParent))
    ));
    assert!(written.is_empty());
    drive
        .download(listed_file.node(), docs_folder, &mut written)
        .unwrap();
    assert_eq!(written, content(10, 1));
}

#[test]
fn in_test_mode_only_files_below_the_test_folder_are_downloaded() {
    let [
        mut test_folder,
        mut sub,
        mut inside,
        mut deeper,
        mut at_root,
        mut elsewhere,
        mut other,
    ] = std::array::from_fn(|_| String::new());
    let opened = open(|builder| {
        let root = builder.root();
        let bytes = content(10, 1);
        let options = ContentOptions::current();
        test_folder = builder.folder(&root, "proton-drive-linux-tests").unwrap();
        inside = builder
            .file_with_content(&test_folder, "mine", &bytes, &options)
            .unwrap();
        sub = builder.folder(&test_folder, "run").unwrap();
        deeper = builder
            .file_with_content(&sub, "mine-too", &bytes, &options)
            .unwrap();
        at_root = builder
            .file_with_content(&root, "id_ed25519", &bytes, &options)
            .unwrap();
        other = builder.folder(&root, "Private").unwrap();
        elsewhere = builder
            .file_with_content(&other, "recovery-codes.txt", &bytes, &options)
            .unwrap();
    });
    let drive = opened.sandboxed(&test_folder);
    let tests = opened.child(opened.root(), &test_folder);
    let tests = tests.folder().unwrap();
    let private = opened.child(opened.root(), &other);
    let private = private.folder().unwrap();

    assert!(opened.download_with(&drive, tests, &inside).is_ok());
    let run = opened.child(tests, &sub);
    assert!(
        opened
            .download_with(&drive, run.folder().unwrap(), &deeper)
            .is_ok()
    );
    let fetches = opened.count(is_block_fetch);
    let listings = opened.count(is_revision_listing);

    match opened.download_with(&drive, opened.root(), &at_root) {
        Err(DownloadError::Sandbox(PrecheckNodeRefusal::Outside(_))) => {}
        other => panic!("{other:?}"),
    }
    match opened.download_with(&drive, private, &elsewhere) {
        Err(DownloadError::Seen(DownloadSeenError::Ancestry(CheckSandboxError::Refused(
            AncestryRefusal::Outside(_),
        )))) => {}
        other => panic!("{other:?}"),
    }
    // Nothing of their content was asked for.
    assert_eq!(opened.count(is_block_fetch), fetches);
    assert_eq!(opened.count(is_revision_listing), listings);
}
