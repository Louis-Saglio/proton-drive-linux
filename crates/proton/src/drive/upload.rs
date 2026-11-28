//! Upload of a new file, in the format the official clients write today ("crypto 1.5", note 03
//! § 3): a file key that announces AEAD, a `SEIPDv2` content key in a PKESK v6, blocks of 4 MiB
//! encrypted under it and signed by the share's address, a verification token per block, a
//! signed manifest and signed extended attributes.
//!
//! Three rules matter more than the rest:
//! - every block is checked before it leaves: it must decrypt, with the server's copy of the
//!   content key, back to the plaintext read (the JS SDK's check, note 03 § 4.4), so that a key
//!   the server would not give back, or a damaged encryption, never reaches the storage;
//! - a failure before the commit deletes the draft pdrive created, and only that one, after
//!   reading it back as a draft: nothing half-uploaded stays visible, and nothing else is ever
//!   deleted;
//! - the commit is sent once; if its answer is lost, the file is read back and the answer is
//!   what the server holds, never a second commit (note 03 § 6.4).
//!
//! Memory: one block of plaintext, its encrypted copy and, while it is checked, its decryption,
//! whatever the size of the file.

use std::collections::HashMap;
use std::io::Read;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use sha1::Digest as _;

use super::{
    BatchResponse, CheckSandboxError, DriveClient, HashKeyError, NewName, Sha1Digest,
    UnlockedFolder, api_failure, read_links, share_signer,
};
use crate::account::ByteCount;
use crate::api::{
    ApiCode, BlockUrl, BlockUrlRefused, BoundaryUnavailable, Method, MultipartBlock, Route,
    RouteRefused, SendError, StorageToken, StorageTokenRefused,
};
use crate::crypto::{
    Compression, ContentKeyPacketError, DecryptContentKeyError, EncryptBlockError,
    EncryptSignedError, EncryptWithDetachedSignatureError, GenerateNodeKeyError, KeyPurpose,
    SignError, decrypt_block, decrypt_content_key, encrypt_block, encrypt_block_signature,
    encrypt_signed, encrypt_with_detached_signature, generate_content_key, generate_node_key,
    name_hash, sign_detached,
};
use crate::drive::ModificationTime;
use crate::ids::{LinkId, RevisionId};
use crate::sandbox::{Reach, SandboxRefusal, precheck_destination};
use crate::session::RequestError;

/// Plaintext bytes per block: 4 MiB, like every official client (note 03 § 4.1).
pub const UPLOAD_BLOCK_SIZE: usize = 4 * 1024 * 1024;

/// What the official clients put in `MIMEType` when they do not know better (note 03 § 3).
const MEDIA_TYPE: &str = "application/octet-stream";

/// The JS SDK does not reveal the exact size of what it uploads: below 200 000 bytes nothing,
/// above a multiple of 100 000 (`upload/apiService.ts:101-110`). The server only uses it for an
/// early quota check.
const INTENDED_SIZE_PRECISION: u64 = 100_000;

/// The identifier of this installation in the drafts it creates (`ClientUID`, note 03 § 3): a
/// draft left by an interrupted upload is recognized as one's own by it (ticket 008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientUid(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a client UID is 1 to 64 letters, digits, `-` or `_`")]
pub struct InvalidClientUid;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the kernel's random number generator is unavailable: {0}")]
pub struct ClientUidUnavailable(String);

impl ClientUid {
    pub fn new(value: String) -> Result<Self, InvalidClientUid> {
        let valid = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if valid {
            Ok(Self(value))
        } else {
            Err(InvalidClientUid)
        }
    }

    /// `pdrive-` and 128 random bits in hexadecimal, like the official CLI's
    /// `<prefix>-<uuid>` (`cli/clientUid.ts:18-41`).
    pub fn generate() -> Result<Self, ClientUidUnavailable> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| ClientUidUnavailable(error.to_string()))?;
        let mut value = String::from("pdrive-");
        for byte in random {
            use std::fmt::Write as _;
            // Writing to a String cannot fail.
            let _ = write!(value, "{byte:02x}");
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How the commit of an upload is known to have happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitConfirmation {
    /// The server answered the commit.
    Answered,
    /// The answer was lost; the file read back has the uploaded revision as its active one.
    ReadBack,
}

/// A file uploaded and committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedFile {
    pub link_id: LinkId,
    pub revision_id: RevisionId,
    /// Plaintext bytes uploaded.
    pub size: ByteCount,
    /// SHA-1 of the plaintext uploaded, computed while reading it: what the synced state records.
    pub sha1: Sha1Digest,
    pub blocks: usize,
    pub confirmed: CommitConfirmation,
}

/// What became of the draft of an upload that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftCleanup {
    /// Deleted: nothing of the upload remains.
    Deleted,
    /// The server no longer had it.
    AlreadyGone,
    /// Left as it is, for this reason; it holds the name until it is deleted (ticket 008).
    Kept(String),
}

impl std::fmt::Display for DraftCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deleted | Self::AlreadyGone => formatter.write_str("nothing was left behind"),
            Self::Kept(reason) => write!(
                formatter,
                "its unfinished draft could not be deleted ({reason}) and holds the name"
            ),
        }
    }
}

/// What reading back a file whose commit answer was lost showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitReadBack {
    /// Still a draft: the revision was not committed (the draft is left as it is).
    NotCommitted,
    /// The file could not be read back, or is in another state: unknown.
    Unknown(String),
}

/// Why an upload stopped after its draft was created.
#[derive(Debug, thiserror::Error)]
pub enum AbortCause {
    #[error(transparent)]
    Route(RouteRefused),
    #[error("cannot get the verification data of the draft: {0}")]
    Verification(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from {route} (line {line}, column {column})")]
    Unexpected {
        route: &'static str,
        line: usize,
        column: usize,
    },
    #[error("the verification code of the draft is not 32 bytes of base64")]
    VerificationCode,
    #[error("the content key packet the server holds is not base64")]
    ServerContentKeyNotBase64,
    #[error("the content key packet the server holds cannot be opened: {0}")]
    ServerContentKey(DecryptContentKeyError),
    #[error("the server holds another content key than the one pdrive encrypts with")]
    ContentKeyMismatch,
    #[error("cannot read the file: {0}")]
    Read(std::io::Error),
    #[error(
        "the file changed while it was read: {} bytes expected, {} read so far", .declared.get(),
        .read.get()
    )]
    SizeChanged {
        declared: ByteCount,
        read: ByteCount,
    },
    #[error(transparent)]
    Framing(BoundaryUnavailable),
    #[error("cannot encrypt block {index}: {error}")]
    Encrypt {
        index: u64,
        error: EncryptBlockError,
    },
    #[error("block {index} does not decrypt back to what was read, twice: not sent")]
    BlockVerification { index: u64 },
    #[error("cannot get a storage URL for block {index}: {error}")]
    BlockRequest { index: u64, error: RequestError },
    #[error("Proton gave no storage URL for block {index}")]
    MissingUploadLink { index: u64 },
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
    #[error("block {index} cannot be sent to the storage: {error}")]
    Storage { index: u64, error: RequestError },
    #[error("the storage URL of block {index} expired again right after it was renewed")]
    BlockExpired { index: u64 },
    #[error("cannot sign the manifest: {0}")]
    Manifest(SignError),
    #[error("cannot encrypt the extended attributes: {0}")]
    Attributes(EncryptSignedError),
    #[error("Proton refused the commit: {0}")]
    CommitRefused(RequestError),
}

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Sandbox(SandboxRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error("nothing can be created in this folder: {0}")]
    ParentHashKey(HashKeyError),
    #[error("Proton's clock is unknown (no readable Date header): keys cannot be dated")]
    NoServerTime,
    #[error("the address of \"My files\" has no unlocked primary key to sign with")]
    NoSigningKey,
    #[error(transparent)]
    FileKey(GenerateNodeKeyError),
    #[error("cannot encrypt the new file's passphrase: {0}")]
    Passphrase(EncryptWithDetachedSignatureError),
    #[error("cannot encrypt the new file's name: {0}")]
    Name(EncryptSignedError),
    #[error(transparent)]
    ContentKey(ContentKeyPacketError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error("a file or folder with this name already exists there")]
    AlreadyExists { conflict: Option<LinkId> },
    #[error("the folder no longer exists or is not active (in the trash?)")]
    ParentNotFound,
    #[error("Proton refused the draft of the file: {0}")]
    DraftRefused(RequestError),
    #[error(
        "the draft of the file may or may not have been created (no answer: {0}); an unfinished \
         draft may hold the name"
    )]
    DraftUnknown(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from volumes/{{id}}/files (line {line}, column {column})")]
    UnexpectedDraft { line: usize, column: usize },
    #[error("the upload stopped: {cause}; {draft}")]
    Aborted {
        link_id: LinkId,
        cause: Box<AbortCause>,
        draft: DraftCleanup,
    },
    #[error(
        "the answer to the commit was lost and the file is {}; nothing was sent again",
        describe_read_back(.read_back)
    )]
    CommitUnconfirmed {
        link_id: LinkId,
        revision_id: RevisionId,
        read_back: CommitReadBack,
    },
}

fn describe_read_back(read_back: &CommitReadBack) -> String {
    match read_back {
        CommitReadBack::NotCommitted => "still an unfinished draft".to_owned(),
        CommitReadBack::Unknown(reason) => format!("in an unknown state ({reason})"),
    }
}

/// Whether a write that failed with `error` certainly did not happen: the server answered a
/// refusal (4xx), or the request was never sent (401 handling, session trouble). A transport
/// failure, an unreadable answer or a 5xx (a proxy may answer for a backend that wrote) leave
/// the outcome unknown.
fn certainly_not_done(error: &RequestError) -> bool {
    match error {
        RequestError::Send(SendError::Api { failure, .. }) => failure.status < 500,
        RequestError::Send(SendError::Transport { .. } | SendError::UnreadableResponse { .. }) => {
            false
        }
        RequestError::SessionExpired
        | RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_) => true,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CreatedFile {
    file: CreatedFileIds,
}

#[derive(Deserialize)]
struct CreatedFileIds {
    #[serde(rename = "ID")]
    id: LinkId,
    #[serde(rename = "RevisionID")]
    revision_id: RevisionId,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VerificationData {
    verification_code: String,
    content_key_packet: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UploadLinks {
    #[serde(default)]
    upload_links: Vec<UploadLink>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UploadLink {
    index: u64,
    #[serde(rename = "BareURL")]
    bare_url: String,
    token: String,
}

/// `base64(verificationCode XOR first bytes of the encrypted block, zero-padded)`
/// (`driveTypes.ts:5229-5232`, `upload/cryptoService.ts:225-227`).
fn verification_token(code: &[u8; 32], encrypted_block: &[u8]) -> [u8; 32] {
    let mut token = *code;
    for (slot, byte) in token.iter_mut().zip(encrypted_block) {
        *slot ^= byte;
    }
    token
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(bytes).into()
}

/// Reads up to one block: until it is full or the source ends.
fn read_block(source: &mut impl Read, block: &mut Vec<u8>) -> Result<(), std::io::Error> {
    block.clear();
    let limit = u64::try_from(UPLOAD_BLOCK_SIZE).unwrap_or(u64::MAX);
    source.take(limit).read_to_end(block).map(|_| ())
}

/// What is needed to fill and commit a draft.
struct Draft<'a> {
    link_id: &'a LinkId,
    revision_id: &'a RevisionId,
    file_key: &'a crate::crypto::UnlockedPrivateKey,
    content_key: &'a crate::crypto::SessionKey,
    signer: &'a crate::crypto::UnlockedPrivateKey,
    signer_email: &'a str,
}

/// How filling a draft can end before it is committed.
enum Failure {
    /// Certainly not committed: the draft is deleted.
    Abort(AbortCause),
    /// The commit was sent and its outcome is unknown.
    CommitLost { sha1: Sha1Digest, blocks: usize },
}

impl DriveClient<'_> {
    /// Uploads a new file `name` into `parent`, reading its `size` bytes from `source`, and
    /// commits it. `modification_time` goes into the extended attributes; `client_uid` names this
    /// installation in the draft.
    ///
    /// In order: the sandbox guard on `parent` (in test mode, the test folder or below it), the
    /// keys and the name, the draft (`POST volumes/{v}/files`), its verification data, then each
    /// block read, encrypted, checked, announced with its verification token and sent, and the
    /// commit with the signed manifest and attributes. `source` must give exactly `size` bytes:
    /// fewer or more is a file that changed while it was read, and stops the upload.
    pub fn upload_new(
        &self,
        parent: &UnlockedFolder,
        name: &NewName,
        source: &mut impl Read,
        size: ByteCount,
        modification_time: Option<ModificationTime>,
        client_uid: &ClientUid,
    ) -> Result<UploadedFile, UploadError> {
        precheck_destination(&self.sandbox, &self.my_files.root.link_id, &parent.link_id)
            .map_err(UploadError::Sandbox)?;
        let parent_hash_key = parent
            .hash_key
            .as_ref()
            .map_err(|error| UploadError::ParentHashKey(error.clone()))?;
        self.check(&HashMap::new(), &[(&parent.link_id, Reach::BelowOrSelf)])
            .map_err(UploadError::Ancestry)?;
        let now = self
            .client
            .api()
            .server_time()
            .ok_or(UploadError::NoServerTime)?;
        let signer = share_signer(self.account, self.my_files).ok_or(UploadError::NoSigningKey)?;
        let file_key = generate_node_key(KeyPurpose::File, now).map_err(UploadError::FileKey)?;
        let (passphrase, passphrase_signature) = encrypt_with_detached_signature(
            file_key.passphrase.expose(),
            parent.key.public_key(),
            None,
            signer.key,
            now,
        )
        .map_err(UploadError::Passphrase)?;
        let encrypted_name = encrypt_signed(
            name.as_str().as_bytes(),
            parent.key.public_key(),
            None,
            signer.key,
            Compression::None,
            now,
        )
        .map_err(UploadError::Name)?;
        let hash = name_hash(parent_hash_key, name.as_str());
        let content_key = generate_content_key();
        let (key_packets, key_packet_signature) =
            crate::crypto::content_key_packet(&content_key, &file_key.unlocked, now)
                .map_err(UploadError::ContentKey)?;
        let intended_size = (size.get() >= 2 * INTENDED_SIZE_PRECISION)
            .then(|| size.get() / INTENDED_SIZE_PRECISION * INTENDED_SIZE_PRECISION);
        let body = serde_json::json!({
            "ParentLinkID": parent.link_id.as_str(),
            "Name": encrypted_name.armored(),
            "Hash": hash.as_str(),
            "MIMEType": MEDIA_TYPE,
            "ClientUID": client_uid.as_str(),
            "IntendedUploadSize": intended_size,
            "NodeKey": file_key.locked.armored(),
            "NodePassphrase": passphrase.armored(),
            "NodePassphraseSignature": passphrase_signature.armored(),
            "ContentKeyPacket": STANDARD.encode(&key_packets),
            "ContentKeyPacketSignature": key_packet_signature.armored(),
            // `SignatureAddress` here, unlike folders (`upload/apiService.ts:127`).
            "SignatureAddress": signer.email,
        });
        let route = Route::new(
            Method::Post,
            &format!("drive/v2/volumes/{}/files", self.my_files.volume),
        )
        .map_err(UploadError::Route)?;
        let response = match self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
        {
            Ok(response) => response,
            Err(error) => {
                return Err(match api_failure(&error).and_then(|failure| failure.code) {
                    Some(ApiCode::AlreadyExists) => UploadError::AlreadyExists {
                        conflict: api_failure(&error)
                            .and_then(|failure| failure.conflict_link_id.clone()),
                    },
                    Some(ApiCode::NotExists | ApiCode::NotEnoughPermissions) => {
                        UploadError::ParentNotFound
                    }
                    _ if certainly_not_done(&error) => UploadError::DraftRefused(error),
                    _ => UploadError::DraftUnknown(error),
                });
            }
        };
        let created: CreatedFile =
            serde_json::from_slice(&response).map_err(|error| UploadError::UnexpectedDraft {
                line: error.line(),
                column: error.column(),
            })?;
        let (link_id, revision_id) = (created.file.id, created.file.revision_id);
        let draft = Draft {
            link_id: &link_id,
            revision_id: &revision_id,
            file_key: &file_key.unlocked,
            content_key: &content_key,
            signer: signer.key,
            signer_email: signer.email,
        };
        match self.fill_and_commit(&draft, source, size, modification_time, now) {
            Ok((sha1, blocks)) => Ok(UploadedFile {
                link_id,
                revision_id,
                size,
                sha1,
                blocks,
                confirmed: CommitConfirmation::Answered,
            }),
            Err(Failure::Abort(cause)) => {
                let draft = self.delete_own_draft(&link_id);
                Err(UploadError::Aborted {
                    link_id,
                    cause: Box::new(cause),
                    draft,
                })
            }
            Err(Failure::CommitLost { sha1, blocks }) => {
                match self.read_back_commit(&link_id, &revision_id) {
                    Ok(()) => Ok(UploadedFile {
                        link_id,
                        revision_id,
                        size,
                        sha1,
                        blocks,
                        confirmed: CommitConfirmation::ReadBack,
                    }),
                    Err(read_back) => Err(UploadError::CommitUnconfirmed {
                        link_id,
                        revision_id,
                        read_back,
                    }),
                }
            }
        }
    }

    /// Everything after the draft: verification data, blocks, manifest, attributes, commit.
    /// Returns the SHA-1 of what was read and the number of blocks.
    fn fill_and_commit(
        &self,
        draft: &Draft<'_>,
        source: &mut impl Read,
        size: ByteCount,
        modification_time: Option<ModificationTime>,
        now: crate::api::ServerTime,
    ) -> Result<(Sha1Digest, usize), Failure> {
        let volume = &self.my_files.volume;
        let route = Route::new(
            Method::Get,
            &format!(
                "drive/v2/volumes/{volume}/links/{}/revisions/{}/verification",
                draft.link_id, draft.revision_id
            ),
        )
        .map_err(|error| Failure::Abort(AbortCause::Route(error)))?;
        let response = self
            .client
            .request(&route, None)
            .map_err(|error| Failure::Abort(AbortCause::Verification(error)))?;
        let verification: VerificationData =
            serde_json::from_slice(&response).map_err(|error| {
                Failure::Abort(AbortCause::Unexpected {
                    route: "revisions/{id}/verification",
                    line: error.line(),
                    column: error.column(),
                })
            })?;
        let code: [u8; 32] = STANDARD
            .decode(verification.verification_code.as_bytes())
            .ok()
            .and_then(|code| <[u8; 32]>::try_from(code).ok())
            .ok_or(Failure::Abort(AbortCause::VerificationCode))?;
        // The JS SDK checks blocks against the server's copy of the content key, to catch a key
        // packet stored that would not open to the key used here (`blockVerifier.ts:35-42`).
        let server_packet = STANDARD
            .decode(verification.content_key_packet.as_bytes())
            .map_err(|_| Failure::Abort(AbortCause::ServerContentKeyNotBase64))?;
        let server_key = decrypt_content_key(&server_packet, draft.file_key)
            .map_err(|error| Failure::Abort(AbortCause::ServerContentKey(error)))?;
        if !server_key.same_key_as(draft.content_key) {
            return Err(Failure::Abort(AbortCause::ContentKeyMismatch));
        }

        let declared = size.get();
        let mut read: u64 = 0;
        let mut sha1 = sha1::Sha1::new();
        let mut block_sizes: Vec<u64> = Vec::new();
        let mut manifest: Vec<u8> = Vec::new();
        let mut plaintext: Vec<u8> = Vec::with_capacity(UPLOAD_BLOCK_SIZE);
        let mut index: u64 = 0;
        loop {
            read_block(source, &mut plaintext)
                .map_err(|error| Failure::Abort(AbortCause::Read(error)))?;
            if plaintext.is_empty() {
                break;
            }
            let length = u64::try_from(plaintext.len()).unwrap_or(u64::MAX);
            read = read.saturating_add(length);
            if read > declared {
                return Err(Failure::Abort(AbortCause::SizeChanged {
                    declared: size,
                    read: ByteCount::new(read),
                }));
            }
            sha1.update(&plaintext);
            index += 1;
            let hash = self
                .upload_block(draft, &code, &server_key, index, &plaintext, now)
                .map_err(Failure::Abort)?;
            manifest.extend_from_slice(&hash);
            block_sizes.push(length);
        }
        if read != declared {
            return Err(Failure::Abort(AbortCause::SizeChanged {
                declared: size,
                read: ByteCount::new(read),
            }));
        }
        let sha1 = Sha1Digest::from_bytes(sha1.finalize().into());
        let blocks = block_sizes.len();

        // Thumbnails would come first, sorted by type; pdrive sends none (note 03 § 6.1).
        let manifest_signature = sign_detached(&manifest, draft.signer, now)
            .map_err(|error| Failure::Abort(AbortCause::Manifest(error)))?;
        let mut common = serde_json::Map::new();
        if let Some(time) = modification_time {
            common.insert("ModificationTime".to_owned(), time.to_rfc3339().into());
        }
        common.insert("Size".to_owned(), declared.into());
        common.insert("BlockSizes".to_owned(), block_sizes.into());
        common.insert(
            "Digests".to_owned(),
            serde_json::json!({ "SHA1": sha1.to_string() }),
        );
        let attributes = serde_json::json!({ "Common": common }).to_string();
        let encrypted_attributes = encrypt_signed(
            attributes.as_bytes(),
            draft.file_key.public_key(),
            None,
            draft.signer,
            Compression::Zlib,
            now,
        )
        .map_err(|error| Failure::Abort(AbortCause::Attributes(error)))?;
        let body = serde_json::json!({
            "ManifestSignature": manifest_signature.armored(),
            "SignatureAddress": draft.signer_email,
            "XAttr": encrypted_attributes.armored(),
            // Only true when the caller checked the SHA-1 against one computed apart, as the
            // official CLI does (`streamUploader.ts:632-673`); pdrive's comes from this very read.
            "ChecksumVerified": false,
            "Photo": null,
        });
        let route = Route::new(
            Method::Put,
            &format!(
                "drive/v2/volumes/{volume}/files/{}/revisions/{}",
                draft.link_id, draft.revision_id
            ),
        )
        .map_err(|error| Failure::Abort(AbortCause::Route(error)))?;
        match self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
        {
            Ok(_) => Ok((sha1, blocks)),
            Err(error) if certainly_not_done(&error) => {
                Err(Failure::Abort(AbortCause::CommitRefused(error)))
            }
            Err(_) => Err(Failure::CommitLost { sha1, blocks }),
        }
    }

    /// One block: encrypted, checked (re-encrypted once if the check fails, like both SDKs,
    /// note 03 § 4.4), announced with its verification token, sent. Returns the SHA-256 of the
    /// encrypted block, which the manifest signs.
    fn upload_block(
        &self,
        draft: &Draft<'_>,
        code: &[u8; 32],
        server_key: &crate::crypto::SessionKey,
        index: u64,
        plaintext: &[u8],
        now: crate::api::ServerTime,
    ) -> Result<[u8; 32], AbortCause> {
        // OpenPGP adds a few hundred bytes to a block (packet header, AEAD tags).
        let mut framed = MultipartBlock::new(plaintext.len().saturating_add(4096))
            .map_err(AbortCause::Framing)?;
        let mut retried = false;
        let signature = loop {
            framed.clear_data();
            let signature = encrypt_block(
                plaintext,
                draft.content_key,
                draft.signer,
                now,
                framed.data_buffer(),
            )
            .map_err(|error| AbortCause::Encrypt { index, error })?;
            let verified = decrypt_block(framed.data(), server_key)
                .is_ok_and(|decrypted| decrypted == plaintext);
            if verified {
                break signature;
            }
            if retried {
                return Err(AbortCause::BlockVerification { index });
            }
            retried = true;
        };
        let hash = sha256(framed.data());
        let token = verification_token(code, framed.data());
        let encrypted_signature =
            encrypt_block_signature(&signature, draft.file_key.public_key(), now)
                .map_err(|error| AbortCause::Encrypt { index, error })?;
        let request = serde_json::json!({
            "AddressID": self.my_files.share_address_id,
            "VolumeID": self.my_files.volume.as_str(),
            "LinkID": draft.link_id.as_str(),
            "RevisionID": draft.revision_id.as_str(),
            "BlockList": [{
                "Index": index,
                "EncSignature": encrypted_signature.armored(),
                "Verifier": { "Token": STANDARD.encode(token) },
            }],
            "ThumbnailList": [],
        })
        .to_string();
        let framed = framed.finish();
        let (mut url, mut storage_token) = self.upload_link(&request, index)?;
        let mut renewed = false;
        loop {
            match self.client.upload_block(&url, &storage_token, &framed) {
                Ok(_) => return Ok(hash),
                // The storage says an expired token is not found (note 03 § 4.7): a new URL for
                // the same block, once, like the C# SDK.
                Err(RequestError::Send(SendError::Api { failure, .. }))
                    if failure.status == 404 =>
                {
                    if renewed {
                        return Err(AbortCause::BlockExpired { index });
                    }
                    renewed = true;
                    (url, storage_token) = self.upload_link(&request, index)?;
                }
                Err(error) => return Err(AbortCause::Storage { index, error }),
            }
        }
    }

    /// `POST drive/blocks` for one block (note 03 § 4.5): its storage URL and token, checked.
    fn upload_link(
        &self,
        request: &str,
        index: u64,
    ) -> Result<(BlockUrl, StorageToken), AbortCause> {
        let route = Route::new(Method::Post, "drive/blocks").map_err(AbortCause::Route)?;
        let response = self
            .client
            .request(&route, Some(request.as_bytes()))
            .map_err(|error| AbortCause::BlockRequest { index, error })?;
        let links: UploadLinks =
            serde_json::from_slice(&response).map_err(|error| AbortCause::Unexpected {
                route: "drive/blocks",
                line: error.line(),
                column: error.column(),
            })?;
        let link = links
            .upload_links
            .into_iter()
            .find(|link| link.index == index)
            .ok_or(AbortCause::MissingUploadLink { index })?;
        Ok((
            BlockUrl::parse(&link.bare_url, self.client.api().base())
                .map_err(|refused| AbortCause::BlockUrl { index, refused })?,
            StorageToken::new(link.token)
                .map_err(|refused| AbortCause::StorageToken { index, refused })?,
        ))
    }

    /// Deletes the draft this upload created, best effort: only if the server still describes
    /// it as a draft file without any active revision. `delete_multiple` deletes for good and
    /// is meant for drafts only (`driveTypes.ts:585-590`); reading the node first means that
    /// even a server that would not enforce it never sees pdrive ask to delete anything else.
    fn delete_own_draft(&self, link_id: &LinkId) -> DraftCleanup {
        let fresh = match read_links(
            self.client,
            &self.my_files.volume,
            std::slice::from_ref(link_id),
        ) {
            Ok(fresh) => fresh,
            Err(error) => return DraftCleanup::Kept(format!("it cannot be read back: {error}")),
        };
        let Some(current) = fresh.get(link_id) else {
            return DraftCleanup::AlreadyGone;
        };
        let is_draft = current.link.kind == 2
            && current.link.state == 0
            && current
                .file
                .as_ref()
                .is_some_and(|file| file.active_revision.is_none());
        if !is_draft {
            return DraftCleanup::Kept("the server no longer describes it as a draft".to_owned());
        }
        let route = Route::delete_own_drafts(&self.my_files.volume);
        let body = serde_json::json!({ "LinkIDs": [link_id.as_str()] });
        let response = match self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
        {
            Ok(response) => response,
            Err(error) => return DraftCleanup::Kept(error.to_string()),
        };
        let Ok(response) = serde_json::from_slice::<BatchResponse>(&response) else {
            return DraftCleanup::Kept("unexpected answer to the deletion".to_owned());
        };
        match response
            .responses
            .iter()
            .find(|item| item.link_id == link_id.as_str())
            .map(|item| crate::api::decode_batch_item(200, &item.response))
        {
            Some(Ok(())) => DraftCleanup::Deleted,
            Some(Err(failure)) if failure.code == Some(ApiCode::NotExists) => {
                DraftCleanup::AlreadyGone
            }
            Some(Err(failure)) => DraftCleanup::Kept(failure.to_string()),
            None => DraftCleanup::Kept("the answer does not mention it".to_owned()),
        }
    }

    /// After a lost commit answer: committed if the file is active with this revision as its
    /// active one (`upload/manager.ts:405-427`).
    fn read_back_commit(
        &self,
        link_id: &LinkId,
        revision_id: &RevisionId,
    ) -> Result<(), CommitReadBack> {
        let fresh = read_links(
            self.client,
            &self.my_files.volume,
            std::slice::from_ref(link_id),
        )
        .map_err(|error| CommitReadBack::Unknown(format!("it cannot be read back: {error}")))?;
        let current = fresh
            .get(link_id)
            .ok_or_else(|| CommitReadBack::Unknown("it no longer exists".to_owned()))?;
        let active = current
            .file
            .as_ref()
            .and_then(|file| file.active_revision.as_ref())
            .map(|revision| &revision.revision_id);
        match (current.link.state, active) {
            (1, Some(active)) if active == revision_id => Ok(()),
            (0, None) => Err(CommitReadBack::NotCommitted),
            _ => Err(CommitReadBack::Unknown(
                "it has another state or revision".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verification_token_xors_the_code_with_the_start_of_the_block() {
        let code = [0b1010_1010; 32];
        let token = verification_token(&code, &[0xFF, 0x00, 0x0F]);
        assert_eq!(&token[..3], &[0x55, 0xAA, 0xA5]);
        assert!(token[3..].iter().all(|byte| *byte == 0b1010_1010));
        let long: Vec<u8> = (0..40).collect();
        let token = verification_token(&[0; 32], &long);
        assert_eq!(token.as_slice(), &long[..32]);
    }

    #[test]
    fn client_uids_are_plain_identifiers() {
        let generated = ClientUid::generate().unwrap();
        assert_eq!(generated.as_str().len(), 39);
        assert!(ClientUid::new(generated.as_str().to_owned()).is_ok());
        assert_ne!(ClientUid::generate().unwrap(), generated);
        for bad in ["", "a b", "a/b", &"x".repeat(65)] {
            assert!(ClientUid::new(bad.to_owned()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_a_refusal_or_an_unsent_request_is_certainly_not_done() {
        let api = |status| {
            RequestError::Send(SendError::Api {
                failure: crate::api::ApiFailure {
                    status,
                    code: None,
                    message: None,
                    conflict_link_id: None,
                },
                attempts: 1,
            })
        };
        assert!(certainly_not_done(&api(422)));
        assert!(certainly_not_done(&RequestError::SessionExpired));
        assert!(!certainly_not_done(&api(502)));
        assert!(!certainly_not_done(&RequestError::Send(
            SendError::UnreadableResponse { status: 200 }
        )));
    }
}
