//! Download of a file's active revision, verified before it can be published
//! (docs/protocol/06-upload-download.md § Download).
//!
//! The official SDKs write blocks out as they arrive and check the manifest at the end
//! (docs/protocol/06-upload-download.md § Verification). pdrive checks the signed manifest
//! **first**, from the hashes of the block listing, so that every block is compared to a hash its
//! uploader signed before a byte of it is written; then at the end the total size and SHA-1 against
//! what the uploader declared. The caller still writes to a temporary file and publishes it only
//! when [`DriveClient::download`] returns `Ok`: a failure halfway leaves a partial file behind.
//!
//! A file without extended attributes (one exists on real accounts) is downloaded on the signed
//! manifest alone: the report says `NotDeclared` or `Unreadable`, and the SHA-1 computed during
//! the download becomes the synced state's.
//!
//! Memory: one encrypted block and its plaintext at a time, whatever the size of the file.

use std::io::Write;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use sha1::Digest as _;

use super::{
    DriveClient, NodeKeyError, NodeKind, NodeState, RemoteNode, SeenFile, UnexpectedLink,
    UnlockedFolder, check_sandbox, classify_link, decode_node_keeping_file_key, own_public_keys,
    present, read_links,
};
use crate::account::ByteCount;
use crate::api::{
    ApiCode, BlockUrl, BlockUrlRefused, Method, QueryName, QueryRefused, Route, RouteRefused,
    SendError, StorageToken, StorageTokenRefused,
};
use crate::crypto::{
    DecryptBlockError, DecryptContentKeyError, DetachedSignature, ImportPublicKeyError, PublicKey,
    SessionKey, UnlockedPrivateKey, VerificationResult, decrypt_block, decrypt_content_key,
    verify_content_key, verify_detached,
};
use crate::drive::{CheckSandboxError, ReadLinksError, Sha1Digest};
use crate::ids::RevisionId;
use crate::sandbox::{PrecheckNodeRefusal, Reach, precheck_node};
use crate::session::RequestError;

/// Blocks per page of the revision listing: the C# SDK's page (`RevisionReader.cs:15`), used by
/// the official Windows client against the real server. A shorter page is the last one: a
/// server that cut pages shorter would make the manifest check fail, never a short file.
const BLOCKS_PER_PAGE: usize = 10;

/// Far beyond any real file (16 TiB in blocks of 4 MiB): a listing that goes on longer is
/// broken, and following it would never end.
const MAX_BLOCKS: usize = 4 * 1024 * 1024;

/// How the plaintext compares to a value its uploader declared in the extended attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredCheck {
    Matched,
    /// The attributes do not give it (old clients wrote none, a case seen on the real account):
    /// only the signed manifest vouches for the content.
    NotDeclared,
    /// The attributes are there but cannot be decrypted or read: same as not declared.
    Unreadable,
}

/// What a download that verified established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadReport {
    pub revision: RevisionId,
    pub blocks: usize,
    /// Plaintext bytes written.
    pub size: ByteCount,
    /// SHA-1 of the plaintext written, computed while writing: what the synced state records,
    /// declared or not.
    pub sha1: Sha1Digest,
    pub declared_size: DeclaredCheck,
    pub declared_sha1: DeclaredCheck,
    /// `ContentKeyPacketSignature`; reported, not blocking, like the SDKs: the signed manifest
    /// already ties the content to its uploader.
    pub content_key_signature: VerificationResult,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct KeysResponse {
    #[serde(default)]
    address: Option<KeysAddress>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct KeysAddress {
    #[serde(default)]
    keys: Vec<RawPublicKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPublicKey {
    public_key: String,
    #[serde(default)]
    flags: i64,
}

/// `Flags` bit of a key that may still verify signatures: a key without it is compromised
/// (`KEY_FLAG.FLAG_NOT_COMPROMISED` of the web client).
const KEY_FLAG_NOT_COMPROMISED: i64 = 1;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RevisionResponse {
    revision: RawRevisionPage,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawRevisionPage {
    #[serde(rename = "ID")]
    id: RevisionId,
    #[serde(default)]
    manifest_signature: Option<String>,
    #[serde(default)]
    signature_email: Option<String>,
    #[serde(default)]
    thumbnails: Vec<RawThumbnail>,
    #[serde(default)]
    blocks: Vec<RawBlock>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawThumbnail {
    #[serde(rename = "Type")]
    kind: i64,
    hash: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawBlock {
    index: u64,
    hash: String,
    #[serde(rename = "BareURL")]
    bare_url: String,
    token: String,
}

/// One block as listed: its place, the SHA-256 of its encrypted bytes (which the manifest
/// signs), and where to fetch it.
struct ListedBlock {
    index: u64,
    hash: [u8; 32],
    url: BlockUrl,
    token: StorageToken,
}

fn describe(result: VerificationResult) -> &'static str {
    match result {
        VerificationResult::Valid => "valid",
        VerificationResult::Invalid => "invalid",
        VerificationResult::NotSigned => "missing",
        VerificationResult::NoKey => "by an unknown key",
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(bytes).into()
}

fn decode_sha256(encoded: &str) -> Option<[u8; 32]> {
    STANDARD
        .decode(encoded)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
}

#[derive(Debug, thiserror::Error)]
pub enum FetchPublicKeysError {
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Query(QueryRefused),
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from core/v4/keys/all (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("a public key of {email} cannot be read: {error}")]
    Key {
        email: String,
        error: ImportPublicKeyError,
    },
}

impl DriveClient<'_> {
    /// Public keys that verify what `email` signed: the account's own address keys, or another
    /// Proton user's (`core/v4/keys/all`, cached). An address unknown to Proton has none.
    fn signer_keys(&self, email: &str) -> Result<Vec<PublicKey>, FetchPublicKeysError> {
        let own: Vec<PublicKey> = own_public_keys(self.account, Some(email))
            .into_iter()
            .cloned()
            .collect();
        let is_own = self
            .account
            .addresses()
            .iter()
            .any(|address| address.email().as_str().eq_ignore_ascii_case(email));
        if is_own {
            return Ok(own);
        }
        // The cache only holds plain values, each inserted whole: a panic elsewhere cannot have
        // left it half-updated, so recovering from poisoning is sound.
        if let Some(keys) = self
            .other_users_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(email)
        {
            return Ok(keys.clone());
        }
        let route = Route::new(Method::Get, "core/v4/keys/all")
            .map_err(FetchPublicKeysError::Route)?
            .with_query(QueryName::Email, email)
            .map_err(FetchPublicKeysError::Query)?
            .with_query(QueryName::InternalOnly, "1")
            .map_err(FetchPublicKeysError::Query)?;
        let keys = match self.client.request(&route, None) {
            Ok(body) => {
                let response: KeysResponse = serde_json::from_slice(&body).map_err(|error| {
                    FetchPublicKeysError::Unexpected {
                        line: error.line(),
                        column: error.column(),
                    }
                })?;
                response
                    .address
                    .map(|address| address.keys)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|key| key.flags & KEY_FLAG_NOT_COMPROMISED != 0)
                    .map(|key| {
                        PublicKey::from_armored(&key.public_key).map_err(|error| {
                            FetchPublicKeysError::Key {
                                email: email.to_owned(),
                                error,
                            }
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            // An address that is not a Proton one: no keys, not an error (`accountApi.ts:7-8`,
            // `addresses.ts:166-168`).
            Err(RequestError::Send(SendError::Api { failure, .. }))
                if matches!(
                    failure.code,
                    Some(ApiCode::AddressMissing | ApiCode::DomainExternal)
                ) =>
            {
                Vec::new()
            }
            Err(error) => return Err(FetchPublicKeysError::Request(error)),
        };
        self.other_users_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(email.to_owned(), keys.clone());
        Ok(keys)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RevisionPageError {
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Query(QueryRefused),
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from the revision listing (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("Proton listed another revision than the one asked for")]
    OtherRevision,
}

impl DriveClient<'_> {
    /// One page of the revision's blocks, from `from_index` (docs/protocol/06-upload-download.md §
    /// Revision and blocks (E13)).
    fn revision_page(
        &self,
        file: &SeenFile<'_>,
        revision: &RevisionId,
        from_index: u64,
    ) -> Result<RawRevisionPage, RevisionPageError> {
        let route = Route::new(
            Method::Get,
            &format!(
                "drive/v2/volumes/{}/files/{}/revisions/{revision}",
                self.my_files.volume, file.link_id
            ),
        )
        .map_err(RevisionPageError::Route)?
        .with_query(QueryName::PageSize, &BLOCKS_PER_PAGE.to_string())
        .map_err(RevisionPageError::Query)?
        .with_query(QueryName::FromBlockIndex, &from_index.to_string())
        .map_err(RevisionPageError::Query)?;
        let body = self
            .client
            .request(&route, None)
            .map_err(RevisionPageError::Request)?;
        let response: RevisionResponse =
            serde_json::from_slice(&body).map_err(|error| RevisionPageError::Unexpected {
                line: error.line(),
                column: error.column(),
            })?;
        if response.revision.id != *revision {
            return Err(RevisionPageError::OtherRevision);
        }
        Ok(response.revision)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ListedBlocksError {
    #[error("the block listing is not consecutive: block {expected} expected, {got} listed")]
    BlockOrder { expected: u64, got: u64 },
    #[error("the listed hash of block {index} is not a base64 SHA-256")]
    BlockHashEncoding { index: u64 },
    #[error("the storage URL of block {index}: {refused}")]
    BlockUrl {
        index: u64,
        refused: BlockUrlRefused,
    },
    #[error("the storage token of block {index}: {refused}")]
    StorageToken {
        index: u64,
        refused: StorageTokenRefused,
    },
}

impl DriveClient<'_> {
    /// The blocks of a page, checked: consecutive from `from_index`, hashes that are SHA-256,
    /// URLs and tokens that may be sent.
    fn listed_blocks(
        &self,
        page: Vec<RawBlock>,
        from_index: u64,
    ) -> Result<Vec<ListedBlock>, ListedBlocksError> {
        page.into_iter()
            .zip(from_index..)
            .map(|(raw, expected)| {
                if raw.index != expected {
                    return Err(ListedBlocksError::BlockOrder {
                        expected,
                        got: raw.index,
                    });
                }
                let index = raw.index;
                Ok(ListedBlock {
                    index,
                    hash: decode_sha256(&raw.hash)
                        .ok_or(ListedBlocksError::BlockHashEncoding { index })?,
                    url: BlockUrl::parse(&raw.bare_url, self.client.api().base())
                        .map_err(|refused| ListedBlocksError::BlockUrl { index, refused })?,
                    token: StorageToken::new(raw.token)
                        .map_err(|refused| ListedBlocksError::StorageToken { index, refused })?,
                })
            })
            .collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error("only a file can be downloaded")]
    NotAFile,
    #[error("the file has no committed content yet (an upload in progress or abandoned)")]
    Draft,
    #[error("the file changed since it was listed (new content, moved or trashed); list it again")]
    Changed,
    #[error("the folder given is not the one the file was listed in")]
    WrongParent,
    #[error(transparent)]
    Seen(#[from] DownloadSeenError),
}

impl DriveClient<'_> {
    /// Downloads the active revision of `file` (listed in `parent`) into `destination`, and
    /// returns what was verified. In order, before anything is written:
    /// - the sandbox guard (in test mode, only below the test folder), then a fresh read of the
    ///   file, which must still have the revision the caller saw;
    /// - the content key, from the file's own key;
    /// - the whole block listing, then the manifest signature over the hashes it lists
    ///   (thumbnails first, by type, then blocks by index), by the revision's signer; anything
    ///   but a valid signature stops here;
    ///
    /// then block by block: the SHA-256 of the encrypted bytes against the signed hash (fetched
    /// again once if it differs), the decryption (integrity included), the write. At the end, the
    /// size and SHA-1 of the plaintext against the extended attributes, where declared.
    ///
    /// An expired storage URL (404) is renewed once per block by listing its page again; the
    /// renewed listing must give the same hashes. What was written to `destination` is
    /// meaningless unless this returns `Ok`.
    pub fn download(
        &self,
        file: &RemoteNode,
        parent: &UnlockedFolder,
        destination: &mut impl Write,
    ) -> Result<DownloadReport, DownloadError> {
        precheck_node(
            &self.sandbox,
            &self.my_files.root.link_id,
            &file.link_id,
            file.parent.as_ref(),
        )
        .map_err(DownloadError::Sandbox)?;
        if file.kind != NodeKind::File {
            return Err(DownloadError::NotAFile);
        }
        let revision = match (&file.revision, file.state) {
            (Some(revision), NodeState::Active) => revision,
            (None, _) | (_, NodeState::Draft) => return Err(DownloadError::Draft),
            (Some(_), NodeState::Trashed) => return Err(DownloadError::Changed),
        };
        let Some(file_parent) = file.parent.as_ref() else {
            return Err(DownloadError::WrongParent);
        };
        Ok(self.download_seen(
            &SeenFile {
                link_id: &file.link_id,
                parent: file_parent,
                revision,
            },
            parent,
            destination,
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadSeenError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error("only a file can be downloaded")]
    NotAFile,
    #[error("the folder given is not the one the file was listed in")]
    WrongParent,
    #[error(transparent)]
    Read(ReadLinksError),
    #[error("the file no longer exists")]
    Vanished,
    #[error("the file changed since it was listed (new content, moved or trashed); list it again")]
    Changed,
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error(transparent)]
    Link(UnexpectedLink),
    #[error("the file's key cannot be unlocked: {0}")]
    FileKey(NodeKeyError),
    #[error("the file has no content key packet")]
    NoContentKey,
    #[error("the file's content key packet is not base64")]
    ContentKeyNotBase64,
    #[error(transparent)]
    ContentKey(DecryptContentKeyError),
    #[error(transparent)]
    Page(#[from] RevisionPageError),
    #[error(transparent)]
    Blocks(#[from] ListedBlocksError),
    #[error("the block listing goes on beyond {MAX_BLOCKS} blocks; refused")]
    TooManyBlocks,
    #[error("a thumbnail's listed hash is not a base64 SHA-256")]
    ThumbnailHashEncoding,
    #[error("cannot get the public keys of the signer: {0}")]
    SignerKeys(FetchPublicKeysError),
    #[error(
        "the manifest signature of the revision is {}: the content cannot be trusted", describe(*.0)
    )]
    Manifest(VerificationResult),
    #[error("block {index} is not the one listed (its SHA-256 differs), twice")]
    BlockHash { index: u64 },
    #[error("block {index} cannot be decrypted: {error}")]
    BlockDecryption {
        index: u64,
        error: DecryptBlockError,
    },
    #[error("block {index} cannot be fetched from the storage: {error}")]
    Storage { index: u64, error: RequestError },
    #[error("the storage URL of block {index} expired again right after it was renewed")]
    BlockExpired { index: u64 },
    #[error("block {index} is listed with another hash than at first: the revision changed")]
    BlockRelisted { index: u64 },
    #[error("cannot write the downloaded content: {0}")]
    Write(std::io::Error),
    #[error("the content is {} bytes but its author declared {} bytes", .actual.get(), .declared.get())]
    SizeMismatch {
        declared: ByteCount,
        actual: ByteCount,
    },
    #[error("the content's SHA-1 is {actual} but its author declared {declared}")]
    Sha1Mismatch {
        declared: Sha1Digest,
        actual: Sha1Digest,
    },
}

impl DriveClient<'_> {
    /// [`DriveClient::download`] of a file the caller knows only by where it saw it and which
    /// revision was active then (a sync's mirror), without its decrypted node: the fresh read
    /// checks both, and decrypts what the download needs.
    pub fn download_seen(
        &self,
        file: &SeenFile<'_>,
        parent: &UnlockedFolder,
        destination: &mut impl Write,
    ) -> Result<DownloadReport, DownloadSeenError> {
        precheck_node(
            &self.sandbox,
            &self.my_files.root.link_id,
            file.link_id,
            Some(file.parent),
        )
        .map_err(DownloadSeenError::Sandbox)?;
        if *file.parent != parent.link_id {
            return Err(DownloadSeenError::WrongParent);
        }
        let revision = file.revision.clone();
        let fresh = read_links(
            self.client,
            &self.my_files.volume,
            std::slice::from_ref(file.link_id),
        )
        .map_err(DownloadSeenError::Read)?;
        let current = fresh.get(file.link_id).ok_or(DownloadSeenError::Vanished)?;
        // A rename does not matter to the content; a move does (the file's key is unlocked with
        // its parent's), and so does any other revision.
        let current_revision = current
            .file
            .as_ref()
            .and_then(|raw| raw.active_revision.as_ref())
            .map(|raw| &raw.revision_id);
        if classify_link(current) != Ok((NodeKind::File, NodeState::Active))
            || current.link.parent_link_id.as_ref() != Some(&parent.link_id)
            || current_revision != Some(&revision)
        {
            return Err(DownloadSeenError::Changed);
        }
        check_sandbox(
            self.client,
            self.my_files,
            &self.sandbox,
            &fresh,
            &[(file.link_id, Reach::Below)],
        )
        .map_err(DownloadSeenError::Ancestry)?;
        let now = self
            .client
            .api()
            .server_time()
            .ok_or(DownloadSeenError::NoServerTime)?;
        let raw_file = current.file.clone();
        let link_signer = present(current.link.signature_email.clone());
        let (listed, file_key) =
            decode_node_keeping_file_key(current.clone(), &parent.key, self.account, now)
                .map_err(DownloadSeenError::Link)?;
        let file_key: UnlockedPrivateKey = match (file_key, listed.node.node_key.clone()) {
            (Some(key), _) => key,
            (None, Err(error)) => return Err(DownloadSeenError::FileKey(error)),
            (None, Ok(())) => return Err(DownloadSeenError::NotAFile),
        };

        let key_packet = raw_file
            .as_ref()
            .and_then(|raw| present(raw.content_key_packet.clone()))
            .ok_or(DownloadSeenError::NoContentKey)?;
        let key_packet = STANDARD
            .decode(key_packet.as_bytes())
            .map_err(|_| DownloadSeenError::ContentKeyNotBase64)?;
        let session_key: SessionKey =
            decrypt_content_key(&key_packet, &file_key).map_err(DownloadSeenError::ContentKey)?;
        // Signed by the file's key, or by the address key for older clients
        // (`nodes/cryptoService.ts:657-664`).
        let content_key_signature = match raw_file
            .as_ref()
            .and_then(|raw| present(raw.content_key_packet_signature.clone()))
        {
            None => VerificationResult::NotSigned,
            Some(armored) => {
                let mut keys = vec![file_key.public_key().clone()];
                if let Some(email) = &link_signer {
                    keys.extend(
                        self.signer_keys(email)
                            .map_err(DownloadSeenError::SignerKeys)?,
                    );
                }
                let keys: Vec<&PublicKey> = keys.iter().collect();
                verify_content_key(
                    &session_key,
                    &DetachedSignature::from_armored(armored),
                    &keys,
                    now,
                )
            }
        };

        // The whole listing first: the manifest is checked before any block is fetched.
        let first = self.revision_page(file, &revision, 1)?;
        let manifest_signature = present(first.manifest_signature);
        // The links batch names the same revision's signer: a listing that left it out would
        // otherwise read as an anonymous upload, checked against the wrong key.
        let revision_signer = present(first.signature_email).or_else(|| {
            raw_file
                .as_ref()
                .and_then(|raw| raw.active_revision.as_ref())
                .and_then(|raw| present(raw.signature_email.clone()))
        });
        let mut thumbnails: Vec<(i64, [u8; 32])> = first
            .thumbnails
            .iter()
            .map(|thumbnail| {
                decode_sha256(&thumbnail.hash)
                    .map(|hash| (thumbnail.kind, hash))
                    .ok_or(DownloadSeenError::ThumbnailHashEncoding)
            })
            .collect::<Result<_, _>>()?;
        let mut last_page_full = first.blocks.len() >= BLOCKS_PER_PAGE;
        let mut blocks = self.listed_blocks(first.blocks, 1)?;
        while last_page_full {
            if blocks.len() > MAX_BLOCKS {
                return Err(DownloadSeenError::TooManyBlocks);
            }
            let from_index = blocks.last().map_or(1, |block| block.index + 1);
            let page = self.revision_page(file, &revision, from_index)?;
            last_page_full = page.blocks.len() >= BLOCKS_PER_PAGE;
            blocks.extend(self.listed_blocks(page.blocks, from_index)?);
        }

        let manifest_keys: Vec<PublicKey> = match &revision_signer {
            Some(email) => self
                .signer_keys(email)
                .map_err(DownloadSeenError::SignerKeys)?,
            // An anonymous upload (through a public link) is signed by the file's key.
            None => vec![file_key.public_key().clone()],
        };
        let manifest_keys: Vec<&PublicKey> = manifest_keys.iter().collect();
        let Some(manifest_signature) = manifest_signature.map(DetachedSignature::from_armored)
        else {
            return Err(DownloadSeenError::Manifest(VerificationResult::NotSigned));
        };
        let manifest = |thumbnails: &[(i64, [u8; 32])]| -> Vec<u8> {
            thumbnails
                .iter()
                .map(|(_, hash)| hash)
                .chain(blocks.iter().map(|block| &block.hash))
                .flatten()
                .copied()
                .collect()
        };
        // Uploaders sort thumbnails by type (both SDKs); the JS SDK checks them in the order of
        // the listing, the C# SDK sorted. Either order the uploader signed is the uploader's.
        let listed_order = manifest(&thumbnails);
        thumbnails.sort_by_key(|(kind, _)| *kind);
        let sorted_order = manifest(&thumbnails);
        let mut verification =
            verify_detached(&sorted_order, &manifest_signature, &manifest_keys, now);
        if verification != VerificationResult::Valid && listed_order != sorted_order {
            verification = verify_detached(&listed_order, &manifest_signature, &manifest_keys, now);
        }
        if verification != VerificationResult::Valid {
            return Err(DownloadSeenError::Manifest(verification));
        }

        let mut sha1 = sha1::Sha1::new();
        let mut size: u64 = 0;
        let mut position = 0;
        while let Some(block) = blocks.get(position) {
            let (index, hash) = (block.index, block.hash);
            let (mut url, mut token) = (block.url.clone(), block.token.clone());
            let mut renewed = false;
            let mut refetched = false;
            let plaintext = loop {
                match self.client.fetch_block(&url, &token) {
                    Ok(encrypted) => {
                        if sha256(&encrypted) != hash {
                            // A transfer damaged on the way deserves a second try; a block that
                            // is wrong on the server fails again.
                            if refetched {
                                return Err(DownloadSeenError::BlockHash { index });
                            }
                            refetched = true;
                            continue;
                        }
                        break decrypt_block(&encrypted, &session_key).map_err(|error| {
                            DownloadSeenError::BlockDecryption { index, error }
                        })?;
                    }
                    // The storage says an expired token is not found
                    // (docs/protocol/06-upload-download.md § Block (E14)).
                    Err(RequestError::Send(SendError::Api { failure, .. }))
                        if failure.status == 404 =>
                    {
                        if renewed {
                            return Err(DownloadSeenError::BlockExpired { index });
                        }
                        renewed = true;
                        let page = self.revision_page(file, &revision, index)?;
                        let fresh_blocks = self.listed_blocks(page.blocks, index)?;
                        if fresh_blocks.is_empty() {
                            return Err(DownloadSeenError::BlockExpired { index });
                        }
                        for fresh_block in fresh_blocks {
                            let Some(slot) = blocks
                                .iter_mut()
                                .find(|listed| listed.index == fresh_block.index)
                            else {
                                // More blocks than at first: the revision changed.
                                return Err(DownloadSeenError::BlockRelisted {
                                    index: fresh_block.index,
                                });
                            };
                            if slot.hash != fresh_block.hash {
                                return Err(DownloadSeenError::BlockRelisted {
                                    index: fresh_block.index,
                                });
                            }
                            *slot = fresh_block;
                        }
                        // Slots are replaced, never removed: the block is still at its place.
                        let renewed_block = blocks
                            .get(position)
                            .ok_or(DownloadSeenError::BlockExpired { index })?;
                        url = renewed_block.url.clone();
                        token = renewed_block.token.clone();
                    }
                    Err(error) => return Err(DownloadSeenError::Storage { index, error }),
                }
            };
            sha1.update(&plaintext);
            size = size.saturating_add(u64::try_from(plaintext.len()).unwrap_or(u64::MAX));
            destination
                .write_all(&plaintext)
                .map_err(DownloadSeenError::Write)?;
            position += 1;
        }
        destination.flush().map_err(DownloadSeenError::Write)?;

        let size = ByteCount::new(size);
        let sha1 = Sha1Digest::from_bytes(sha1.finalize().into());
        let (declared_size, declared_sha1) = match &listed.node.attributes {
            Err(_) => (DeclaredCheck::Unreadable, DeclaredCheck::Unreadable),
            Ok(attributes) => {
                let declared_size = match attributes.size {
                    None => DeclaredCheck::NotDeclared,
                    Some(declared) if declared == size => DeclaredCheck::Matched,
                    Some(declared) => {
                        return Err(DownloadSeenError::SizeMismatch {
                            declared,
                            actual: size,
                        });
                    }
                };
                let declared_sha1 = match attributes.sha1 {
                    None => DeclaredCheck::NotDeclared,
                    Some(declared) if declared == sha1 => DeclaredCheck::Matched,
                    Some(declared) => {
                        return Err(DownloadSeenError::Sha1Mismatch {
                            declared,
                            actual: sha1,
                        });
                    }
                };
                (declared_size, declared_sha1)
            }
        };
        Ok(DownloadReport {
            revision,
            blocks: blocks.len(),
            size,
            sha1,
            declared_size,
            declared_sha1,
            content_key_signature,
        })
    }
}
