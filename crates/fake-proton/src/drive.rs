//! Drive trees for the fake server: a "My files" share and its nodes, encrypted and signed directly
//! with `proton_rpgp` the way the official clients do it (docs/protocol/04-nodes-and-keys.md § Key
//! hierarchy, § Names, § Extended attributes), never with pdrive's `crypto` module, so that each
//! implementation checks the other.
//!
//! The data kept here is what the real server keeps: armored keys, messages and signatures,
//! never a plaintext. The builder alone holds the unlocked keys, while it makes the tree.

use std::collections::HashMap;
use std::string::FromUtf8Error;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::Mac as _;
use proton_rpgp::pgp::crypto::sym::SymmetricKeyAlgorithm;
use proton_rpgp::{
    AsPublicKeyRef as _, DEFAULT_PROFILE, DataEncoding, Decryptor, EncryptedMessage, Encryptor,
    KeyLock, LockedPrivateKey, PrivateKey, SessionKey, Signer, Verifier,
};
use sha2::Digest as _;

use crate::keys::{
    GenerateKeyError, KeyMaterial, LockError, generate_key, lock, random_passphrase,
};

/// The user ID of node and share keys as both SDKs make them: `Drive key <no-reply@proton.me>`
/// (`CS/Cryptography/CryptoGenerator.cs:23-26`).
const DRIVE_KEY_NAME: &str = "Drive key";
const DRIVE_KEY_EMAIL: &str = "no-reply@proton.me";

/// The `ShareDto` of `drive/v2/shares/my-files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeShare {
    pub share_id: String,
    pub address_id: String,
    pub creator_email: String,
    /// Armored, locked by the passphrase below.
    pub key: String,
    /// Armored message encrypted to the address key.
    pub passphrase: String,
    /// Armored detached signature of the passphrase by the address key.
    pub passphrase_signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeFolder {
    pub node_hash_key: String,
    pub xattr: Option<String>,
}

/// One encrypted block of a revision, as the storage keeps it.
#[derive(Clone, PartialEq, Eq)]
pub struct FakeBlock {
    /// From 1.
    pub index: u64,
    /// The data packet, exactly as uploaded. A test may alter it (`Arc::make_mut`) to see the
    /// client catch it. Shared: a file of gigabytes of zeros holds one block for all its
    /// indices, and cloning the Drive does not copy its content.
    pub data: Arc<Vec<u8>>,
    /// Base64 of the SHA-256 of `data` as uploaded: [V] computed by the server at upload
    /// (`driveTypes.ts:5250-5253`), so it does not follow a later alteration of `data`.
    pub hash: String,
    /// Length of `data` as uploaded, kept when the fake discards the content
    /// ([`crate::FakeProton::discard_uploaded_content`]): a revision's encrypted size is the sum
    /// of its blocks'.
    pub size: u64,
    /// `EncSignature` as the uploader announced it (deprecated, docs/protocol/06-upload-download.md
    /// § `EncSignature`); `None` for the files the builder makes.
    pub enc_signature: Option<String>,
}

/// A block announced by `POST drive/blocks`, waiting for its upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedBlock {
    pub index: u64,
    /// The `Verifier.Token` the block must match when it reaches the storage.
    pub verifier: Vec<u8>,
    pub enc_signature: String,
}

/// The draft revision of a file being uploaded (docs/protocol/06-upload-download.md § Upload of a
/// new file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeDraft {
    pub revision_id: String,
    pub client_uid: Option<String>,
    /// 32 random bytes per draft: [S] the client must use what `…/verification` gives, never a
    /// value it derives itself.
    pub verification_code: Vec<u8>,
    pub requested: Vec<RequestedBlock>,
    /// Uploaded so far, by index.
    pub blocks: Vec<FakeBlock>,
}

impl FakeDraft {
    /// A draft with nothing uploaded yet, opened by the client `client_uid` (`None`: a client
    /// that gave none): what an interrupted upload leaves behind.
    #[must_use]
    pub fn opened(revision_id: String, client_uid: Option<String>) -> Self {
        Self {
            revision_id,
            client_uid,
            verification_code: crate::upload::random_code(),
            requested: Vec::new(),
            blocks: Vec::new(),
        }
    }
}

impl std::fmt::Debug for FakeBlock {
    // Megabytes of ciphertext help no one reading a failed assertion.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "FakeBlock({}, {} bytes)",
            self.index,
            self.data.len()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeThumbnail {
    pub thumbnail_id: String,
    /// 1 small, 2 large (`ThumbnailType`).
    pub kind: i64,
    /// Base64 SHA-256 of the encrypted thumbnail; the fake never serves the thumbnail itself.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRevision {
    pub revision_id: String,
    pub xattr: Option<String>,
    pub signature_email: Option<String>,
    /// Armored detached signature of the manifest (docs/protocol/06-upload-download.md § Manifest)
    /// by the revision's signer.
    pub manifest_signature: Option<String>,
    pub thumbnails: Vec<FakeThumbnail>,
    pub blocks: Vec<FakeBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeFile {
    /// `None`: a draft whose first revision was never committed.
    pub active_revision: Option<FakeRevision>,
    pub media_type: String,
    /// What the server bills: never the plaintext size.
    pub total_encrypted_size: u64,
    /// Base64 of the key packets of the content's session key, encrypted to the file's key.
    pub content_key_packet: String,
    /// Armored detached signature of the raw session key by the file's key.
    pub content_key_packet_signature: String,
    /// The revision being uploaded, until it is committed. [V] One at most per file
    /// (docs/protocol/08-server-behavior.md § Checks the real server makes, rule 11).
    pub draft: Option<FakeDraft>,
    /// Revisions a later commit superseded (state 2, "obsolete"), oldest first: the file's
    /// history, which a client must never delete by mistake.
    pub obsolete_revisions: Vec<FakeRevision>,
}

/// How a test file's blocks are encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentFormat {
    /// Older files: PKESK v3, `SEIPDv1`.
    SeipdV1,
    /// What the official clients write now ("crypto 1.5"): PKESK v6, `SEIPDv2` AES-256-GCM.
    SeipdV2,
}

/// What the uploader declares in the extended attributes of a file with content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Declared {
    /// Size, block sizes and SHA-1 of the content, as an honest client writes them.
    Truthful,
    /// No extended attributes at all ([O] one real file is like this).
    Nothing,
    /// One byte more than the content.
    WrongSize,
    /// The SHA-1 of other bytes.
    WrongSha1,
}

/// Who signs the manifest of a file with content (and its extended attributes).
#[derive(Clone)]
pub enum RevisionSigner {
    /// The address of the share, like any file the account wrote.
    Owner,
    /// Another Proton user ([`crate::other_user`]), named in `SignatureEmail`.
    OtherUser {
        // Boxed: an unlocked key is large, the other variants are empty.
        key: Box<KeyMaterial>,
        email: String,
    },
    /// A former key of the share's address ([`crate::inactive_address_key`]), named by the
    /// address's e-mail in `SignatureEmail`: a file written before a password reset.
    // Boxed: an unlocked key is large, the other variants are empty.
    FormerOwnerKey(Box<KeyMaterial>),
    /// A key that is not the one `SignatureEmail` names: the manifest does not verify.
    Stranger,
    /// No manifest signature at all.
    Nobody,
}

/// How [`DriveBuilder::file_with_content`] makes a file.
#[derive(Clone)]
pub struct ContentOptions {
    pub format: ContentFormat,
    /// Plaintext bytes per block: 4 MiB for the official clients, [V] not always for old ones
    /// (bug B85 of the community client).
    pub block_size: usize,
    pub declared: Declared,
    pub signer: RevisionSigner,
    /// Types of thumbnails listed with the revision, in the order the listing gives them; their
    /// hashes come first in the manifest, sorted by type, as both SDKs sign it.
    pub thumbnails: Vec<i64>,
}

/// The block size of the official clients: 4 MiB of plaintext.
pub const BLOCK_SIZE: usize = 4 * 1024 * 1024;

impl ContentOptions {
    /// A file as an official client writes it today.
    #[must_use]
    pub fn current() -> Self {
        Self {
            format: ContentFormat::SeipdV2,
            block_size: BLOCK_SIZE,
            declared: Declared::Truthful,
            signer: RevisionSigner::Owner,
            thumbnails: Vec::new(),
        }
    }
}

/// One link (`LinkDto` and its `FolderDto` or `FileDto`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeLink {
    pub link_id: String,
    pub parent_link_id: Option<String>,
    /// 0 draft, 1 active, 2 trashed.
    pub state: i64,
    pub create_time: i64,
    pub modify_time: i64,
    pub name: String,
    /// `None` for the root.
    pub name_hash: Option<String>,
    pub node_key: String,
    pub node_passphrase: String,
    pub node_passphrase_signature: String,
    pub signature_email: Option<String>,
    pub name_signature_email: Option<String>,
    pub folder: Option<FakeFolder>,
    pub file: Option<FakeFile>,
}

impl FakeLink {
    /// An upload not committed yet: `State` 0 (the C# SDK's rule), or a file without an active
    /// revision whatever its state says (the JS SDK's, `nodes/apiService.ts:787-791`). The
    /// fake's one definition, for the event stream as for what may be deleted as a draft.
    #[must_use]
    pub fn is_draft(&self) -> bool {
        self.state == 0
            || self
                .file
                .as_ref()
                .is_some_and(|file| file.active_revision.is_none())
    }
}

/// A volume with its "My files" share. The root is the first link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeDrive {
    pub volume_id: String,
    pub share: FakeShare,
    pub root_link_id: String,
    pub links: Vec<FakeLink>,
}

/// What a test can break in a node it makes, to see how the client copes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Damage {
    None,
    /// The name is encrypted to an unrelated key: nobody can decrypt it.
    UndecryptableName,
    /// The name is signed by a key that is not the signer's.
    NameSignedByStranger,
    /// The name is not signed at all (what the web client wrote before 2021).
    UnsignedName,
    /// The node passphrase is encrypted to an unrelated key: the node key cannot be unlocked.
    UndecryptableNodeKey,
}

/// The extended attributes of a test file, as its writer declares them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSpec {
    pub size: u64,
    /// Lowercase hexadecimal, as the official clients write it.
    pub sha1: String,
    /// RFC 3339, as the official clients write it.
    pub modification_time: String,
}

/// An identifier shaped like the real ones: 88 characters of URL-safe base64 ending in `==`
/// ([O] the IDs of the real root listing), so that every test path and query goes
/// through the `=` → `%3D` encoding. `label` (well under 86 characters) keeps it readable.
#[must_use]
pub fn realistic_id(label: &str) -> String {
    let mut id = format!("{label}-");
    while id.len() < 86 {
        id.push('A');
    }
    id.push_str("==");
    id
}

/// A creation time for nodes made by the tests: 2026-11-01, after every legacy cut-off.
const CREATE_TIME: i64 = 1_793_491_200;

/// What a test file is made of.
enum FileBody<'a> {
    /// Declared attributes and no blocks: a file for listings.
    Declared(&'a FileSpec),
    Content(&'a [u8], &'a ContentOptions),
    /// So many zero bytes, as an official client writes them today: one encrypted block shared
    /// by every full index (and one for a shorter last block), so that a file of gigabytes
    /// weighs two blocks in the fake.
    Zeros(u64),
}

fn hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

struct NodeSecrets {
    key: PrivateKey,
    hash_key: Option<Vec<u8>>,
    passphrase: String,
}

/// Makes a [`FakeDrive`] node by node.
pub struct DriveBuilder {
    /// Signs every node, name, attribute and manifest made from now on: the share's address key
    /// unless [`DriveBuilder::sign_with`] says otherwise.
    address_key: PrivateKey,
    email: String,
    /// Signs and encrypts the damaged parts.
    stranger: PrivateKey,
    share_key: PrivateKey,
    share_passphrase: String,
    /// The passphrase and signature of the next node, if a test transplants them.
    next_passphrase: Option<Transplant>,
    secrets: HashMap<String, NodeSecrets>,
    drive: FakeDrive,
    serial: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum EncryptWithDetachedSignatureError {
    #[error("cannot encrypt")]
    Encryption(#[source] Box<proton_rpgp::Error>),
    #[error("cannot sign")]
    Signature(#[source] Box<proton_rpgp::Error>),
    #[error("an armored message or signature is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
}

/// P5 (docs/protocol/03-cryptography.md § Primitives): encrypted to `to`, with a detached signature
/// by `signer` over the plaintext.
fn encrypt_with_detached_signature(
    data: &[u8],
    to: &PrivateKey,
    signer: &PrivateKey,
) -> Result<(String, String), EncryptWithDetachedSignatureError> {
    let message = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(to.as_public_key())
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(|error| EncryptWithDetachedSignatureError::Encryption(Box::new(error)))?;
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(signer)
        .sign_detached(data, DataEncoding::Armored)
        .map_err(|error| EncryptWithDetachedSignatureError::Signature(Box::new(error)))?;
    Ok((
        String::from_utf8(message).map_err(EncryptWithDetachedSignatureError::NotUtf8)?,
        String::from_utf8(signature).map_err(EncryptWithDetachedSignatureError::NotUtf8)?,
    ))
}

/// Whether a message is compressed before it is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compression {
    Compressed,
    Plain,
}

#[derive(Debug, thiserror::Error)]
pub enum EncryptSignedError {
    #[error("cannot encrypt and sign")]
    Encryption(#[source] Box<proton_rpgp::Error>),
    #[error("the armored message is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
}

/// P4 (docs/protocol/03-cryptography.md § Primitives): encrypted to `to`, signed inside by
/// `signer`.
fn encrypt_signed(
    data: &[u8],
    to: &PrivateKey,
    signer: &PrivateKey,
    compression: Compression,
) -> Result<String, EncryptSignedError> {
    let encryptor = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(to.as_public_key())
        .with_signing_key(signer);
    let encryptor = match compression {
        Compression::Compressed => encryptor.compress(),
        Compression::Plain => encryptor,
    };
    let armored = encryptor
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(|error| EncryptSignedError::Encryption(Box::new(error)))?;
    String::from_utf8(armored).map_err(EncryptSignedError::NotUtf8)
}

/// Encrypted to `to`, without any signature.
fn encrypt_unsigned(data: &[u8], to: &PrivateKey) -> Result<String, EncryptSignedError> {
    let armored = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(to.as_public_key())
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(|error| EncryptSignedError::Encryption(Box::new(error)))?;
    String::from_utf8(armored).map_err(EncryptSignedError::NotUtf8)
}

#[derive(Debug, thiserror::Error)]
#[error("HMAC refuses the hash key: {0}")]
pub struct NameHashError(hmac::digest::InvalidLength);

/// `NameHash`: HMAC-SHA256 of the name under the parent's hash key, lowercase hexadecimal
/// (docs/protocol/04-nodes-and-keys.md § Name hash), computed here independently of pdrive.
fn name_hash(hash_key: &[u8], name: &str) -> Result<String, NameHashError> {
    let digest = hmac::Hmac::<sha2::Sha256>::new_from_slice(hash_key)
        .map_err(NameHashError)?
        .chain_update(name.as_bytes())
        .finalize()
        .into_bytes();
    Ok(hex(&digest))
}

/// Whether a signature verifies with the key an official client would check it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureCheck {
    Valid,
    Invalid,
}

impl SignatureCheck {
    fn of<T, E>(result: &Result<T, E>) -> Self {
        if result.is_ok() {
            Self::Valid
        } else {
            Self::Invalid
        }
    }
}

/// What [`inspect_node`] found in a node, decrypting it the way the official clients would.
/// Test data: the secrets are the fake account's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedNode {
    pub name: String,
    pub passphrase: Vec<u8>,
    /// `NodePassphraseSignature`, by the address key, over the decrypted passphrase.
    pub passphrase_signature: SignatureCheck,
    /// The name's inline signature, by the address key.
    pub name_signature: SignatureCheck,
    /// A folder's decrypted hash key.
    pub hash_key: Option<Vec<u8>>,
    /// A folder's hash key's inline signature, by the node key itself, as the SDKs sign it.
    pub hash_key_signature: Option<SignatureCheck>,
    /// `NameHash` equals the HMAC of the name under the parent's hash key.
    pub name_hash_matches: bool,
    /// The session keys of the name and of the passphrase: a rename or a move must keep them
    /// (docs/protocol/04-nodes-and-keys.md § Session keys reused for life).
    pub name_session_key: Vec<u8>,
    pub passphrase_session_key: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionKeyError {
    #[error("not an armored message")]
    Message(#[source] Box<proton_rpgp::Error>),
    #[error("the message has no key packets")]
    KeyPackets(#[source] Box<proton_rpgp::Error>),
    #[error("cannot decrypt the message's session key")]
    Decryption(#[source] Box<proton_rpgp::Error>),
}

/// The session key of an armored message, as bytes.
fn session_key(armored: &str, key: &PrivateKey) -> Result<Vec<u8>, SessionKeyError> {
    let message = EncryptedMessage::from_armor(armored.as_bytes())
        .map_err(|error| SessionKeyError::Message(Box::new(error)))?;
    let key_packets = message
        .as_key_packets()
        .map_err(|error| SessionKeyError::KeyPackets(Box::new(error)))?;
    let session_key = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_key(key)
        .decrypt_session_key(key_packets)
        .map_err(|error| SessionKeyError::Decryption(Box::new(error)))?;
    Ok(session_key.export_bytes().as_ref().to_vec())
}

#[derive(Debug, thiserror::Error)]
pub enum InspectNodeError {
    #[error("cannot decrypt the share passphrase with the address key")]
    SharePassphrase(#[source] Box<proton_rpgp::Error>),
    #[error("cannot unlock the share key")]
    ShareKey(#[source] Box<proton_rpgp::Error>),
    #[error("no link {0}")]
    NoLink(String),
    #[error("the parents of {0} loop")]
    ParentsLoop(String),
    #[error("cannot decrypt the passphrase of {link_id}")]
    Passphrase {
        link_id: String,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("cannot unlock the node key of {link_id}")]
    NodeKey {
        link_id: String,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("cannot decrypt the name of {link_id}")]
    Name {
        link_id: String,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("the name of {link_id} is not UTF-8")]
    NameNotUtf8 {
        link_id: String,
        #[source]
        source: FromUtf8Error,
    },
    #[error("cannot compute the name hash of {link_id}")]
    NameHash {
        link_id: String,
        #[source]
        source: NameHashError,
    },
    #[error("cannot decrypt the hash key of {link_id}")]
    HashKey {
        link_id: String,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("cannot read the session key of the name of {link_id}")]
    NameSessionKey {
        link_id: String,
        #[source]
        source: SessionKeyError,
    },
    #[error("cannot read the session key of the passphrase of {link_id}")]
    PassphraseSessionKey {
        link_id: String,
        #[source]
        source: SessionKeyError,
    },
}

/// Decrypts `link_id` and everything above it, from the share down, with nothing but the
/// address key and `proton_rpgp`: the independent check that what a client wrote is readable by
/// the official clients (keys, passphrase, signatures, `NameHash`).
pub fn inspect_node(
    drive: &FakeDrive,
    address_key: &KeyMaterial,
    link_id: &str,
) -> Result<InspectedNode, InspectNodeError> {
    let address = &address_key.0;
    let decrypt = |armored: &str, key: &PrivateKey, verifier: &PrivateKey| {
        Decryptor::new(DEFAULT_PROFILE.clone())
            .with_decryption_key(key)
            .with_verification_key(verifier.as_public_key())
            .decrypt(armored.as_bytes(), DataEncoding::Armored)
            .map(|decrypted| {
                let check = SignatureCheck::of(&decrypted.verification_result);
                (decrypted.into_unverified_data(), check)
            })
            .map_err(Box::new)
    };
    let unlock = |armored: &str, passphrase: &[u8]| {
        LockedPrivateKey::import(armored.as_bytes(), DataEncoding::Armored)
            .and_then(|locked| locked.unlock(passphrase, KeyLock::Expected))
            .map_err(Box::new)
    };
    let (share_passphrase, _) = decrypt(&drive.share.passphrase, address, address)
        .map_err(InspectNodeError::SharePassphrase)?;
    let share_key =
        unlock(&drive.share.key, &share_passphrase).map_err(InspectNodeError::ShareKey)?;
    let mut chain: Vec<&FakeLink> = Vec::new();
    let mut current = Some(link_id.to_owned());
    while let Some(id) = current.take() {
        let link = drive
            .links
            .iter()
            .find(|link| link.link_id == id)
            .ok_or_else(|| InspectNodeError::NoLink(id.clone()))?;
        if chain.len() > drive.links.len() {
            return Err(InspectNodeError::ParentsLoop(link_id.to_owned()));
        }
        chain.push(link);
        current.clone_from(&link.parent_link_id);
    }
    chain.reverse();
    let mut parent_key = share_key;
    let mut parent_hash_key: Option<Vec<u8>> = None;
    let mut inspected = None;
    for link in chain {
        let link_id = || link.link_id.clone();
        let passphrase = Decryptor::new(DEFAULT_PROFILE.clone())
            .with_decryption_key(&parent_key)
            .decrypt(link.node_passphrase.as_bytes(), DataEncoding::Armored)
            .map(proton_rpgp::DataVerificationResult::into_unverified_data)
            .map_err(|source| InspectNodeError::Passphrase {
                link_id: link_id(),
                source: Box::new(source),
            })?;
        let passphrase_signature = SignatureCheck::of(
            &Verifier::new(DEFAULT_PROFILE.clone())
                .with_verification_key(address.as_public_key())
                .verify_detached(
                    &passphrase,
                    link.node_passphrase_signature.as_bytes(),
                    DataEncoding::Armored,
                ),
        );
        let node_key =
            unlock(&link.node_key, &passphrase).map_err(|source| InspectNodeError::NodeKey {
                link_id: link_id(),
                source,
            })?;
        let (name, name_signature) =
            decrypt(&link.name, &parent_key, address).map_err(|source| InspectNodeError::Name {
                link_id: link_id(),
                source,
            })?;
        let name = String::from_utf8(name).map_err(|source| InspectNodeError::NameNotUtf8 {
            link_id: link_id(),
            source,
        })?;
        let name_hash_matches = match (&parent_hash_key, &link.name_hash) {
            (Some(hash_key), Some(stored)) => {
                name_hash(hash_key, &name).map_err(|source| InspectNodeError::NameHash {
                    link_id: link_id(),
                    source,
                })? == *stored
            }
            (None, None) => true,
            _ => false,
        };
        let (hash_key, hash_key_signature) = match &link.folder {
            Some(folder) => {
                let (hash_key, check) = decrypt(&folder.node_hash_key, &node_key, &node_key)
                    .map_err(|source| InspectNodeError::HashKey {
                        link_id: link_id(),
                        source,
                    })?;
                (Some(hash_key), Some(check))
            }
            None => (None, None),
        };
        inspected = Some(InspectedNode {
            name_session_key: session_key(&link.name, &parent_key).map_err(|source| {
                InspectNodeError::NameSessionKey {
                    link_id: link_id(),
                    source,
                }
            })?,
            passphrase_session_key: session_key(&link.node_passphrase, &parent_key).map_err(
                |source| InspectNodeError::PassphraseSessionKey {
                    link_id: link_id(),
                    source,
                },
            )?,
            name,
            passphrase: passphrase.clone(),
            passphrase_signature,
            name_signature,
            hash_key: hash_key.clone(),
            hash_key_signature,
            name_hash_matches,
        });
        parent_key = node_key;
        parent_hash_key = hash_key;
    }
    // The chain ends with `link_id`'s own link, or the loop above already failed on it.
    inspected.ok_or_else(|| InspectNodeError::NoLink(link_id.to_owned()))
}

/// What [`inspect_file`] found in a file's active revision, reading it the way the official
/// clients would, with `proton_rpgp` alone. Test data.
#[derive(Clone, PartialEq, Eq)]
pub struct InspectedFile {
    pub node: InspectedNode,
    /// The file's key announces `SEIPDv2` in its self-signature (the SDKs' AEAD file keys).
    pub file_key_announces_seipdv2: bool,
    /// Version of the PKESK of `ContentKeyPacket`: 6 for the current format.
    pub key_packet_version: Option<u8>,
    /// `ContentKeyPacketSignature` over the raw session key, by the file's key.
    pub content_key_signature: SignatureCheck,
    /// Version of each block's SEIPD packet, by index: 2 for the current format.
    pub block_versions: Vec<Option<u8>>,
    /// Each block's `EncSignature`, decrypted with the file's key, over the block's plaintext,
    /// by the address key; `None` where the uploader sent none.
    pub block_signatures: Vec<Option<SignatureCheck>>,
    /// The manifest (SHA-256 of the blocks by index) signature, by the address key.
    pub manifest_signature: SignatureCheck,
    /// The decrypted extended attributes.
    pub xattr: serde_json::Value,
    pub xattr_signature: SignatureCheck,
    /// The plaintext, block after block.
    pub content: Vec<u8>,
}

impl std::fmt::Debug for InspectedFile {
    // Megabytes of content help no one reading a failed assertion.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InspectedFile")
            .field("node", &self.node)
            .field(
                "file_key_announces_seipdv2",
                &self.file_key_announces_seipdv2,
            )
            .field("key_packet_version", &self.key_packet_version)
            .field("content_key_signature", &self.content_key_signature)
            .field("block_versions", &self.block_versions)
            .field("block_signatures", &self.block_signatures)
            .field("manifest_signature", &self.manifest_signature)
            .field("xattr", &self.xattr)
            .field("xattr_signature", &self.xattr_signature)
            .field("content", &format_args!("<{} bytes>", self.content.len()))
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InspectFileError {
    #[error("cannot inspect the file's node")]
    Node(#[from] InspectNodeError),
    #[error("no link {0}")]
    NoLink(String),
    #[error("not a file")]
    NotAFile,
    #[error("the file has no active revision")]
    NoActiveRevision,
    #[error("cannot unlock the file's key")]
    FileKey(#[source] Box<proton_rpgp::Error>),
    #[error("the content key packet is not base64")]
    ContentKeyPacketNotBase64(#[source] base64::DecodeError),
    #[error("cannot decrypt the content's session key")]
    ContentSessionKey(#[source] Box<proton_rpgp::Error>),
    #[error("cannot decrypt block {index}")]
    Block {
        index: u64,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("cannot decrypt the signature of block {index}")]
    BlockSignature {
        index: u64,
        #[source]
        source: Box<proton_rpgp::Error>,
    },
    #[error("the hash of block {index} is not base64")]
    BlockHashNotBase64 {
        index: u64,
        #[source]
        source: base64::DecodeError,
    },
    #[error("the revision has no extended attributes")]
    NoExtendedAttributes,
    #[error("cannot decrypt the extended attributes")]
    ExtendedAttributes(#[source] Box<proton_rpgp::Error>),
    #[error("the extended attributes are not JSON")]
    ExtendedAttributesNotJson(#[source] serde_json::Error),
}

/// Decrypts the active revision of the file `link_id`, from the share down, with nothing but
/// the address key and `proton_rpgp`: the independent check that a file a client uploaded is
/// readable by the official clients (key, name, content key, blocks, signatures, attributes).
pub fn inspect_file(
    drive: &FakeDrive,
    address_key: &KeyMaterial,
    link_id: &str,
) -> Result<InspectedFile, InspectFileError> {
    let address = &address_key.0;
    let node = inspect_node(drive, address_key, link_id)?;
    let link = drive
        .links
        .iter()
        .find(|link| link.link_id == link_id)
        .ok_or_else(|| InspectFileError::NoLink(link_id.to_owned()))?;
    let file = link.file.as_ref().ok_or(InspectFileError::NotAFile)?;
    let revision = file
        .active_revision
        .as_ref()
        .ok_or(InspectFileError::NoActiveRevision)?;
    let file_key = LockedPrivateKey::import(link.node_key.as_bytes(), DataEncoding::Armored)
        .and_then(|locked| locked.unlock(&node.passphrase, KeyLock::Expected))
        .map_err(|error| InspectFileError::FileKey(Box::new(error)))?;
    let file_key_announces_seipdv2 = file_key
        .as_public_key()
        .as_signed_public_key()
        .details
        .users
        .iter()
        .flat_map(|user| user.signatures.iter())
        .any(|signature| {
            signature
                .features()
                .is_some_and(proton_rpgp::pgp::packet::Features::seipd_v2)
        });
    let key_packets = BASE64
        .decode(&file.content_key_packet)
        .map_err(InspectFileError::ContentKeyPacketNotBase64)?;
    let session_key = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_key(&file_key)
        .decrypt_session_key(&key_packets)
        .map_err(|error| InspectFileError::ContentSessionKey(Box::new(error)))?;
    let content_key_signature = SignatureCheck::of(
        &Verifier::new(DEFAULT_PROFILE.clone())
            .with_verification_key(file_key.as_public_key())
            .verify_detached(
                session_key.export_bytes().as_ref(),
                file.content_key_packet_signature.as_bytes(),
                DataEncoding::Armored,
            ),
    );
    let mut blocks = revision.blocks.clone();
    blocks.sort_by_key(|block| block.index);
    let mut content = Vec::new();
    let mut manifest = Vec::new();
    let mut block_versions = Vec::new();
    let mut block_signatures = Vec::new();
    for block in &blocks {
        let plaintext = Decryptor::new(DEFAULT_PROFILE.clone())
            .with_session_key(&session_key)
            .decrypt(block.data.as_slice(), DataEncoding::Unarmored)
            .map(proton_rpgp::DataVerificationResult::into_unverified_data)
            .map_err(|source| InspectFileError::Block {
                index: block.index,
                source: Box::new(source),
            })?;
        block_signatures.push(
            block
                .enc_signature
                .as_ref()
                .map(|armored| {
                    let signature = Decryptor::new(DEFAULT_PROFILE.clone())
                        .with_decryption_key(&file_key)
                        .decrypt(armored.as_bytes(), DataEncoding::Armored)
                        .map(proton_rpgp::DataVerificationResult::into_unverified_data)
                        .map_err(|source| InspectFileError::BlockSignature {
                            index: block.index,
                            source: Box::new(source),
                        })?;
                    Ok::<_, InspectFileError>(SignatureCheck::of(
                        &Verifier::new(DEFAULT_PROFILE.clone())
                            .with_verification_key(address.as_public_key())
                            .verify_detached(&plaintext, &signature, DataEncoding::Unarmored),
                    ))
                })
                .transpose()?,
        );
        block_versions.push(crate::upload::packet_version(&block.data));
        manifest.extend(BASE64.decode(&block.hash).map_err(|source| {
            InspectFileError::BlockHashNotBase64 {
                index: block.index,
                source,
            }
        })?);
        content.extend(plaintext);
    }
    let manifest_signature = SignatureCheck::of(
        &Verifier::new(DEFAULT_PROFILE.clone())
            .with_verification_key(address.as_public_key())
            .verify_detached(
                &manifest,
                revision
                    .manifest_signature
                    .as_deref()
                    .unwrap_or_default()
                    .as_bytes(),
                DataEncoding::Armored,
            ),
    );
    let armored_xattr = revision
        .xattr
        .as_deref()
        .ok_or(InspectFileError::NoExtendedAttributes)?;
    let decrypted = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_key(&file_key)
        .with_verification_key(address.as_public_key())
        .decrypt(armored_xattr.as_bytes(), DataEncoding::Armored)
        .map_err(|error| InspectFileError::ExtendedAttributes(Box::new(error)))?;
    let xattr_signature = SignatureCheck::of(&decrypted.verification_result);
    let xattr = serde_json::from_slice(&decrypted.into_unverified_data())
        .map_err(InspectFileError::ExtendedAttributesNotJson)?;
    Ok(InspectedFile {
        node,
        file_key_announces_seipdv2,
        key_packet_version: crate::upload::packet_version(&key_packets),
        content_key_signature,
        block_versions,
        block_signatures,
        manifest_signature,
        xattr,
        xattr_signature,
        content,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum NewDriveBuilderError {
    #[error("cannot make the key that signs and encrypts the damaged parts")]
    StrangerKey(#[source] GenerateKeyError),
    #[error("cannot make the share key")]
    ShareKey(#[source] GenerateKeyError),
    #[error("cannot encrypt or sign the share passphrase")]
    SharePassphrase(#[source] EncryptWithDetachedSignatureError),
    #[error("cannot lock the share key")]
    ShareKeyLock(#[source] LockError),
    #[error("cannot make the root folder")]
    Root(#[source] NodeError),
}

impl DriveBuilder {
    /// A volume whose "My files" share belongs to the address `address_id` (`email`), whose
    /// unlocked key is `address_key`: share key, root folder named `root` like the SDKs.
    pub fn new(
        address_key: &KeyMaterial,
        address_id: &str,
        email: &str,
    ) -> Result<Self, NewDriveBuilderError> {
        Self::with_share_passphrase(address_key, address_id, email, None)
    }

    /// [`DriveBuilder::new`], with a share key the server made: locked with the transplant's
    /// plaintext, served with its signature.
    pub fn with_transplanted_share(
        address_key: &KeyMaterial,
        address_id: &str,
        email: &str,
        transplant: &Transplant,
    ) -> Result<Self, NewDriveBuilderError> {
        Self::with_share_passphrase(address_key, address_id, email, Some(transplant))
    }

    fn with_share_passphrase(
        address_key: &KeyMaterial,
        address_id: &str,
        email: &str,
        transplant: Option<&Transplant>,
    ) -> Result<Self, NewDriveBuilderError> {
        let address_key = address_key.0.clone();
        let stranger = generate_key(DRIVE_KEY_NAME, DRIVE_KEY_EMAIL)
            .map_err(NewDriveBuilderError::StrangerKey)?;
        let share_key = generate_key(DRIVE_KEY_NAME, DRIVE_KEY_EMAIL)
            .map_err(NewDriveBuilderError::ShareKey)?;
        let share_passphrase =
            transplant.map_or_else(random_passphrase, |transplant| transplant.plaintext.clone());
        let (passphrase, signed) = encrypt_with_detached_signature(
            share_passphrase.as_bytes(),
            &address_key,
            &address_key,
        )
        .map_err(NewDriveBuilderError::SharePassphrase)?;
        let passphrase_signature =
            transplant.map_or(signed, |transplant| transplant.signature.clone());
        let share = FakeShare {
            share_id: realistic_id("fake-share-1"),
            address_id: address_id.to_owned(),
            creator_email: email.to_owned(),
            key: lock(&share_key, share_passphrase.as_bytes())
                .map_err(NewDriveBuilderError::ShareKeyLock)?,
            passphrase,
            passphrase_signature,
        };
        let mut builder = Self {
            address_key,
            email: email.to_owned(),
            stranger,
            share_key,
            share_passphrase,
            next_passphrase: None,
            secrets: HashMap::new(),
            drive: FakeDrive {
                volume_id: realistic_id("fake-volume-1"),
                share,
                root_link_id: String::new(),
                links: Vec::new(),
            },
            serial: 0,
        };
        let root = builder
            .node(None, "root", None, Damage::None)
            .map_err(NewDriveBuilderError::Root)?;
        builder.drive.root_link_id = root;
        Ok(builder)
    }

    #[must_use]
    pub fn root(&self) -> String {
        self.drive.root_link_id.clone()
    }

    #[must_use]
    pub fn build(self) -> FakeDrive {
        self.drive
    }

    /// From now on, every signature is `signer`'s, still under the address's e-mail: a key the
    /// server planted, a compromised key, a key a password reset retired, or one reactivated.
    pub fn sign_with(&mut self, signer: &KeyMaterial) {
        self.address_key = signer.0.clone();
    }
}

/// A secret the server chose, served with a valid signature it took from other data the
/// account signed: Proton signatures carry no context.
#[derive(Clone)]
pub struct Transplant {
    pub plaintext: String,
    pub signature: String,
}

/// Who signs a passphrase a test forges.
pub enum Forgery<'a> {
    /// A key of the server's own.
    Stranger,
    Key(&'a KeyMaterial),
    /// No signature at all.
    Unsigned,
}

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("the builder made no node {0}")]
    UnknownNode(String),
    #[error("cannot sign the passphrase")]
    Signature(#[source] Box<proton_rpgp::Error>),
    #[error("an armored signature is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
    #[error("cannot encrypt the forged part")]
    Encryption(#[source] EncryptSignedError),
    #[error("the file's content key packet is not base64")]
    ContentKeyNotBase64,
}

impl DriveBuilder {
    /// The next node made gets a key the server made, locked with the transplant's plaintext
    /// and served with its signature.
    pub fn transplant_next_passphrase(&mut self, transplant: Transplant) {
        self.next_passphrase = Some(transplant);
    }

    /// Folder `link_id`'s hash key replaced by `plaintext`, signed by `signer` (`None`: the
    /// folder's own key).
    pub fn forge_hash_key(
        &mut self,
        link_id: &str,
        plaintext: &[u8],
        signer: Option<&KeyMaterial>,
    ) -> Result<(), ForgeError> {
        let key = self
            .secrets
            .get(link_id)
            .map(|secrets| secrets.key.clone())
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        let signer = signer.map_or(&key, |signer| &signer.0);
        let armored = encrypt_signed(plaintext, &key, signer, Compression::Plain)
            .map_err(ForgeError::Encryption)?;
        let folder = self
            .drive
            .links
            .iter_mut()
            .find(|link| link.link_id == link_id)
            .and_then(|link| link.folder.as_mut())
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        folder.node_hash_key = armored;
        Ok(())
    }

    /// File `link_id`'s content key signed by the address key (the current signer) instead of
    /// the file's own key, as older clients signed it.
    pub fn sign_content_key_with_address_key(&mut self, link_id: &str) -> Result<(), ForgeError> {
        let key = self
            .secrets
            .get(link_id)
            .map(|secrets| secrets.key.clone())
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        let file = self
            .drive
            .links
            .iter_mut()
            .find(|link| link.link_id == link_id)
            .and_then(|link| link.file.as_mut())
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        let key_packets = BASE64
            .decode(&file.content_key_packet)
            .map_err(|_| ForgeError::ContentKeyNotBase64)?;
        let session_key = Decryptor::new(DEFAULT_PROFILE.clone())
            .with_decryption_key(&key)
            .decrypt_session_key(&key_packets)
            .map_err(|error| ForgeError::Signature(Box::new(error)))?;
        let signature = Signer::new(DEFAULT_PROFILE.clone())
            .with_signing_key(&self.address_key)
            .sign_detached(session_key.export_bytes().as_ref(), DataEncoding::Armored)
            .map_err(|error| ForgeError::Signature(Box::new(error)))?;
        file.content_key_packet_signature =
            String::from_utf8(signature).map_err(ForgeError::NotUtf8)?;
        Ok(())
    }

    /// Node `link_id`'s name replaced by `plaintext`, signed by `signer`, under a session key
    /// the server chose.
    pub fn forge_name(
        &mut self,
        link_id: &str,
        plaintext: &[u8],
        signer: &KeyMaterial,
    ) -> Result<(), ForgeError> {
        let link = self
            .drive
            .links
            .iter()
            .find(|link| link.link_id == link_id)
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        let parent_key = match &link.parent_link_id {
            None => self.share_key.clone(),
            Some(parent) => self
                .secrets
                .get(parent)
                .map(|secrets| secrets.key.clone())
                .ok_or_else(|| ForgeError::UnknownNode(parent.clone()))?,
        };
        let armored = encrypt_signed(plaintext, &parent_key, &signer.0, Compression::Plain)
            .map_err(ForgeError::Encryption)?;
        if let Some(link) = self
            .drive
            .links
            .iter_mut()
            .find(|link| link.link_id == link_id)
        {
            link.name = armored;
        }
        Ok(())
    }

    fn forged_signature(&self, passphrase: &str, by: &Forgery<'_>) -> Result<String, ForgeError> {
        let signer = match by {
            Forgery::Unsigned => return Ok(String::new()),
            Forgery::Stranger => &self.stranger,
            Forgery::Key(key) => &key.0,
        };
        let signature = Signer::new(DEFAULT_PROFILE.clone())
            .with_signing_key(signer)
            .sign_detached(passphrase.as_bytes(), DataEncoding::Armored)
            .map_err(|error| ForgeError::Signature(Box::new(error)))?;
        String::from_utf8(signature).map_err(ForgeError::NotUtf8)
    }

    /// The share's passphrase signed by another key than the address's, as a server that made
    /// the share key itself would have to sign it.
    pub fn forge_share(&mut self, by: &Forgery<'_>) -> Result<(), ForgeError> {
        self.drive.share.passphrase_signature =
            self.forged_signature(&self.share_passphrase, by)?;
        Ok(())
    }

    /// The passphrase of node `link_id` signed by another key than its signer's: the node key
    /// may be the server's.
    pub fn forge_node(&mut self, link_id: &str, by: &Forgery<'_>) -> Result<(), ForgeError> {
        let passphrase = self
            .secrets
            .get(link_id)
            .map(|secrets| secrets.passphrase.clone())
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        let signature = self.forged_signature(&passphrase, by)?;
        let link = self
            .drive
            .links
            .iter_mut()
            .find(|link| link.link_id == link_id)
            .ok_or_else(|| ForgeError::UnknownNode(link_id.to_owned()))?;
        link.node_passphrase_signature = signature;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ForgeContentKeyError {
    #[error("the node key is not a readable OpenPGP key")]
    NodeKey(#[source] Box<proton_rpgp::Error>),
    #[error("cannot encrypt the session key")]
    KeyPackets(#[source] Box<proton_rpgp::Error>),
}

/// A `ContentKeyPacket` of `session_key` (AES-256) for the file whose armored, locked
/// `NodeKey` is `node_key`: what a server that knows the bytes it wants as a content key serves.
pub fn content_key_packet_for(
    node_key: &str,
    session_key: &[u8],
) -> Result<String, ForgeContentKeyError> {
    let locked = proton_rpgp::LockedPrivateKey::import_single_enforce(
        node_key.as_bytes(),
        DataEncoding::Armored,
    )
    .map_err(|error| ForgeContentKeyError::NodeKey(Box::new(error)))?;
    let session_key = SessionKey::new(session_key, SymmetricKeyAlgorithm::AES256);
    let key_packets = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(locked.as_public_key())
        .encrypt_session_key(&session_key)
        .map_err(|error| ForgeContentKeyError::KeyPackets(Box::new(error)))?;
    Ok(BASE64.encode(key_packets))
}

/// A `ContentKeyPacket` a server can make with nothing but the file's public key (read from its
/// armored, locked `NodeKey`): a session key of its own choosing, which it therefore knows. The
/// packet only; its signature is the test's to choose.
pub fn forged_content_key_packet(node_key: &str) -> Result<String, ForgeContentKeyError> {
    let locked = proton_rpgp::LockedPrivateKey::import_single_enforce(
        node_key.as_bytes(),
        DataEncoding::Armored,
    )
    .map_err(|error| ForgeContentKeyError::NodeKey(Box::new(error)))?;
    let session_key =
        SessionKey::generate_for_seipdv2(SymmetricKeyAlgorithm::AES256, &DEFAULT_PROFILE);
    let key_packets = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(locked.as_public_key())
        .encrypt_session_key(&session_key)
        .map_err(|error| ForgeContentKeyError::KeyPackets(Box::new(error)))?;
    Ok(BASE64.encode(key_packets))
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FolderError(#[from] NodeError);

impl DriveBuilder {
    pub fn folder(&mut self, parent: &str, name: &str) -> Result<String, FolderError> {
        Ok(self.node(Some(parent), name, None, Damage::None)?)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FileError(#[from] NodeError);

impl DriveBuilder {
    /// A file that declares `spec` but has no content blocks: for listings, not for downloads
    /// (see [`DriveBuilder::file_with_content`]).
    pub fn file(&mut self, parent: &str, name: &str, spec: &FileSpec) -> Result<String, FileError> {
        Ok(self.node(
            Some(parent),
            name,
            Some(FileBody::Declared(spec)),
            Damage::None,
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FileWithContentError(#[from] NodeError);

impl DriveBuilder {
    /// A file whose active revision holds `content`, encrypted, in blocks, with its manifest,
    /// as `options` say.
    pub fn file_with_content(
        &mut self,
        parent: &str,
        name: &str,
        content: &[u8],
        options: &ContentOptions,
    ) -> Result<String, FileWithContentError> {
        Ok(self.node(
            Some(parent),
            name,
            Some(FileBody::Content(content, options)),
            Damage::None,
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FileOfZerosError(#[from] NodeError);

impl DriveBuilder {
    /// A file of `size` zero bytes in blocks of 4 MiB, as [`DriveBuilder::file_with_content`]
    /// makes it with [`ContentOptions::current`], but holding two encrypted blocks whatever its
    /// size (every full block is the same packet): to download gigabytes from the fake.
    pub fn file_of_zeros(
        &mut self,
        parent: &str,
        name: &str,
        size: u64,
    ) -> Result<String, FileOfZerosError> {
        Ok(self.node(
            Some(parent),
            name,
            Some(FileBody::Zeros(size)),
            Damage::None,
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct DamagedError(#[from] NodeError);

impl DriveBuilder {
    /// A folder (`spec` = `None`) or a file, with `damage`.
    pub fn damaged(
        &mut self,
        parent: &str,
        name: &str,
        spec: Option<&FileSpec>,
        damage: Damage,
    ) -> Result<String, DamagedError> {
        Ok(self.node(Some(parent), name, spec.map(FileBody::Declared), damage)?)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct DraftError(#[from] NodeError);

impl DriveBuilder {
    /// A file whose upload never committed: no active revision, and its draft revision open,
    /// by a client that gave no `ClientUID` (so never pdrive's).
    pub fn draft(&mut self, parent: &str, name: &str) -> Result<String, DraftError> {
        let spec = FileSpec {
            size: 0,
            sha1: "da39a3ee5e6b4b0d3255bfef95601890afd80709".to_owned(),
            modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
        };
        let id = self.node(
            Some(parent),
            name,
            Some(FileBody::Declared(&spec)),
            Damage::None,
        )?;
        self.serial += 1;
        let draft_revision = realistic_id(&format!("fake-draft-revision-{}", self.serial));
        if let Some(link) = self.drive.links.iter_mut().find(|link| link.link_id == id) {
            link.state = 0;
            if let Some(file) = &mut link.file {
                file.active_revision = None;
                file.draft = Some(FakeDraft::opened(draft_revision, None));
            }
        }
        Ok(id)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FileWithoutAttributesError(#[from] NodeError);

impl DriveBuilder {
    /// A file whose revision has no extended attributes: size, SHA-1 and date unknown. [O] one
    /// of the files at the root of the real account is like this (probably written
    /// by an old client).
    pub fn file_without_attributes(
        &mut self,
        parent: &str,
        name: &str,
    ) -> Result<String, FileWithoutAttributesError> {
        let spec = FileSpec {
            size: 0,
            sha1: "da39a3ee5e6b4b0d3255bfef95601890afd80709".to_owned(),
            modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
        };
        let id = self.node(
            Some(parent),
            name,
            Some(FileBody::Declared(&spec)),
            Damage::None,
        )?;
        if let Some(revision) = self
            .drive
            .links
            .iter_mut()
            .find(|link| link.link_id == id)
            .and_then(|link| link.file.as_mut())
            .and_then(|file| file.active_revision.as_mut())
        {
            revision.xattr = None;
        }
        Ok(id)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FileNodeError {
    #[error("cannot encrypt the content's session key to the file's key")]
    KeyPackets(#[source] Box<proton_rpgp::Error>),
    #[error("cannot sign the content's session key")]
    KeyPacketSignature(#[source] Box<proton_rpgp::Error>),
    #[error("cannot encrypt a block")]
    Block(#[source] Box<proton_rpgp::Error>),
    #[error("a hash of the manifest is not base64")]
    ManifestHash(#[source] base64::DecodeError),
    #[error("cannot sign the manifest")]
    ManifestSignature(#[source] Box<proton_rpgp::Error>),
    #[error("an armored signature is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
    #[error("cannot encrypt the extended attributes")]
    ExtendedAttributes(#[source] EncryptSignedError),
}

impl DriveBuilder {
    /// A file: its key packets, its revision's blocks, manifest and attributes, the way the
    /// official clients make them (docs/protocol/06-upload-download.md § Who encrypts and signs
    /// what to § Commit).
    fn file_node(
        &mut self,
        node_key: &PrivateKey,
        body: &FileBody<'_>,
    ) -> Result<FakeFile, FileNodeError> {
        let (content, options) = match body {
            FileBody::Declared(_) | FileBody::Zeros(_) => (&[][..], ContentOptions::current()),
            FileBody::Content(content, options) => (*content, (*options).clone()),
        };
        let session_key = match options.format {
            ContentFormat::SeipdV1 => {
                SessionKey::generate_for_seipdv1(SymmetricKeyAlgorithm::AES256, &DEFAULT_PROFILE)
            }
            ContentFormat::SeipdV2 => {
                SessionKey::generate_for_seipdv2(SymmetricKeyAlgorithm::AES256, &DEFAULT_PROFILE)
            }
        };
        let key_packets = Encryptor::new(DEFAULT_PROFILE.clone())
            .with_encryption_key(node_key.as_public_key())
            .encrypt_session_key(&session_key)
            .map_err(|error| FileNodeError::KeyPackets(Box::new(error)))?;
        // [V] the raw session key, signed by the file's own key (`driveCrypto.ts:126-134`).
        let key_packet_signature = String::from_utf8(
            Signer::new(DEFAULT_PROFILE.clone())
                .with_signing_key(node_key)
                .sign_detached(session_key.export_bytes().as_ref(), DataEncoding::Armored)
                .map_err(|error| FileNodeError::KeyPacketSignature(Box::new(error)))?,
        )
        .map_err(FileNodeError::NotUtf8)?;
        // [V] a lone data packet under the content's session key, no key packet, not
        // compressed (`driveCrypto.ts:768-794`).
        let encrypt = |chunk: &[u8]| -> Result<FakeBlock, FileNodeError> {
            let data = Encryptor::new(DEFAULT_PROFILE.clone())
                .with_session_key(&session_key)
                .encrypt_raw(chunk, DataEncoding::Unarmored)
                .map_err(|error| FileNodeError::Block(Box::new(error)))?;
            Ok(FakeBlock {
                index: 0,
                hash: BASE64.encode(sha2::Sha256::digest(&data)),
                size: u64::try_from(data.len()).unwrap_or(u64::MAX),
                data: Arc::new(data),
                enc_signature: None,
            })
        };
        let block_sizes: Vec<usize> = match body {
            FileBody::Zeros(size) => {
                let block_size = u64::try_from(options.block_size.max(1)).unwrap_or(u64::MAX);
                let last = size % block_size;
                std::iter::repeat_n(
                    options.block_size.max(1),
                    usize::try_from(size / block_size).unwrap_or(0),
                )
                .chain((last > 0).then(|| usize::try_from(last).unwrap_or(0)))
                .collect()
            }
            FileBody::Declared(_) | FileBody::Content(..) => content
                .chunks(options.block_size.max(1))
                .map(<[u8]>::len)
                .collect(),
        };
        let blocks: Vec<FakeBlock> = match body {
            FileBody::Zeros(_) => {
                let mut encrypted: HashMap<usize, FakeBlock> = HashMap::new();
                let mut blocks = Vec::with_capacity(block_sizes.len());
                for (length, index) in block_sizes.iter().zip(1_u64..) {
                    let block = if let Some(block) = encrypted.get(length) {
                        block.clone()
                    } else {
                        let block = encrypt(&vec![0; *length])?;
                        encrypted.insert(*length, block.clone());
                        block
                    };
                    blocks.push(FakeBlock { index, ..block });
                }
                blocks
            }
            FileBody::Declared(_) | FileBody::Content(..) => content
                .chunks(options.block_size.max(1))
                .zip(1_u64..)
                .map(|(chunk, index)| {
                    Ok(FakeBlock {
                        index,
                        ..encrypt(chunk)?
                    })
                })
                .collect::<Result<_, FileNodeError>>()?,
        };
        let thumbnails: Vec<FakeThumbnail> = options
            .thumbnails
            .iter()
            .map(|kind| {
                self.serial += 1;
                FakeThumbnail {
                    thumbnail_id: realistic_id(&format!("fake-thumbnail-{}", self.serial)),
                    kind: *kind,
                    hash: BASE64.encode(sha2::Sha256::digest(format!("thumbnail {kind}"))),
                }
            })
            .collect();
        // [V] SHA-256 of the thumbnails by type, then of the blocks by index, concatenated
        // (`streamUploader.ts:706-714`, `RevisionWriter.cs:168,184-200`).
        let mut sorted_thumbnails = thumbnails.clone();
        sorted_thumbnails.sort_by_key(|thumbnail| thumbnail.kind);
        let mut manifest = Vec::new();
        for hash in sorted_thumbnails
            .iter()
            .map(|thumbnail| &thumbnail.hash)
            .chain(blocks.iter().map(|block| &block.hash))
        {
            manifest.extend(BASE64.decode(hash).map_err(FileNodeError::ManifestHash)?);
        }
        let (signer, signature_email) = match &options.signer {
            RevisionSigner::Owner => (Some(self.address_key.clone()), self.email.clone()),
            RevisionSigner::OtherUser { key, email } => (Some(key.0.clone()), email.clone()),
            RevisionSigner::FormerOwnerKey(key) => (Some(key.0.clone()), self.email.clone()),
            RevisionSigner::Stranger => (Some(self.stranger.clone()), self.email.clone()),
            RevisionSigner::Nobody => (None, self.email.clone()),
        };
        let manifest_signature = signer
            .as_ref()
            .map(|signer| {
                String::from_utf8(
                    Signer::new(DEFAULT_PROFILE.clone())
                        .with_signing_key(signer)
                        .sign_detached(&manifest, DataEncoding::Armored)
                        .map_err(|error| FileNodeError::ManifestSignature(Box::new(error)))?,
                )
                .map_err(FileNodeError::NotUtf8)
            })
            .transpose()?;
        let attributes = match body {
            FileBody::Declared(spec) => Some(serde_json::json!({
                "Common": {
                    "ModificationTime": spec.modification_time,
                    "Size": spec.size,
                    "BlockSizes": if spec.size == 0 { vec![] } else { vec![spec.size] },
                    "Digests": { "SHA1": spec.sha1 },
                }
            })),
            FileBody::Zeros(size) => {
                let mut sha1 = sha1::Sha1::new();
                let zeros = vec![0; options.block_size.max(1)];
                for length in &block_sizes {
                    sha1.update(zeros.get(..*length).unwrap_or_default());
                }
                Some(serde_json::json!({
                    "Common": {
                        "ModificationTime": "2026-11-01T10:00:00.000Z",
                        "Size": size,
                        "BlockSizes": block_sizes,
                        "Digests": { "SHA1": hex(&sha1.finalize()) },
                    }
                }))
            }
            FileBody::Content(..) => {
                let (size, sha1_of) = match options.declared {
                    Declared::Nothing => (None, &[][..]),
                    Declared::Truthful => (Some(content.len()), content),
                    Declared::WrongSize => (Some(content.len() + 1), content),
                    Declared::WrongSha1 => (Some(content.len()), &b"other bytes"[..]),
                };
                size.map(|size| {
                    serde_json::json!({
                        "Common": {
                            "ModificationTime": "2026-11-01T10:00:00.000Z",
                            "Size": size,
                            "BlockSizes": block_sizes,
                            "Digests": { "SHA1": hex(&sha1::Sha1::digest(sha1_of)) },
                        }
                    })
                })
            }
        };
        let xattr = attributes
            .map(|attributes| {
                encrypt_signed(
                    attributes.to_string().as_bytes(),
                    node_key,
                    signer.as_ref().unwrap_or(&self.address_key),
                    Compression::Compressed,
                )
                .map_err(FileNodeError::ExtendedAttributes)
            })
            .transpose()?;
        let total_encrypted_size = match body {
            // Roughly what OpenPGP adds; deliberately not the plaintext size.
            FileBody::Declared(spec) => spec.size + 600,
            FileBody::Content(..) | FileBody::Zeros(_) => {
                blocks.iter().map(|block| block.size).sum()
            }
        };
        self.serial += 1;
        Ok(FakeFile {
            active_revision: Some(FakeRevision {
                revision_id: realistic_id(&format!("fake-revision-{}", self.serial)),
                xattr,
                signature_email: Some(signature_email),
                manifest_signature,
                thumbnails,
                blocks,
            }),
            media_type: "application/octet-stream".to_owned(),
            total_encrypted_size,
            content_key_packet: BASE64.encode(key_packets),
            content_key_packet_signature: key_packet_signature,
            draft: None,
            obsolete_revisions: Vec::new(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("the builder made no node {0}")]
    UnknownParent(String),
    #[error("the parent {0} is not a folder")]
    ParentNotAFolder(String),
    #[error("cannot make the node key")]
    NodeKey(#[source] GenerateKeyError),
    #[error("cannot encrypt or sign the node passphrase")]
    Passphrase(#[source] EncryptWithDetachedSignatureError),
    #[error("cannot encrypt the name")]
    Name(#[source] EncryptSignedError),
    #[error("cannot compute the name hash")]
    NameHash(#[source] NameHashError),
    #[error("cannot encrypt the folder's extended attributes")]
    FolderAttributes(#[source] EncryptSignedError),
    #[error("cannot encrypt the folder's hash key")]
    HashKey(#[source] EncryptSignedError),
    #[error("cannot make the file")]
    File(#[source] FileNodeError),
    #[error("cannot lock the node key")]
    NodeKeyLock(#[source] LockError),
}

impl DriveBuilder {
    fn node(
        &mut self,
        parent: Option<&str>,
        name: &str,
        file: Option<FileBody<'_>>,
        damage: Damage,
    ) -> Result<String, NodeError> {
        let (parent_key, parent_hash_key) = match parent {
            None => (self.share_key.clone(), None),
            Some(parent) => {
                let secrets = self
                    .secrets
                    .get(parent)
                    .ok_or_else(|| NodeError::UnknownParent(parent.to_owned()))?;
                (secrets.key.clone(), secrets.hash_key.clone())
            }
        };
        if let Some(parent) = parent
            && parent_hash_key.is_none()
        {
            return Err(NodeError::ParentNotAFolder(parent.to_owned()));
        }
        self.serial += 1;
        let link_id = realistic_id(&format!("fake-link-{}", self.serial));
        let node_key = generate_key(DRIVE_KEY_NAME, DRIVE_KEY_EMAIL).map_err(NodeError::NodeKey)?;
        let transplant = self.next_passphrase.take();
        let node_passphrase = transplant
            .as_ref()
            .map_or_else(random_passphrase, |transplant| transplant.plaintext.clone());
        let passphrase_recipient = if damage == Damage::UndecryptableNodeKey {
            &self.stranger
        } else {
            &parent_key
        };
        let (passphrase, signed) = encrypt_with_detached_signature(
            node_passphrase.as_bytes(),
            passphrase_recipient,
            &self.address_key,
        )
        .map_err(NodeError::Passphrase)?;
        let passphrase_signature = transplant.map_or(signed, |transplant| transplant.signature);
        let name_recipient = if damage == Damage::UndecryptableName {
            &self.stranger
        } else {
            &parent_key
        };
        let name_signer = if damage == Damage::NameSignedByStranger {
            &self.stranger
        } else {
            &self.address_key
        };
        let encrypted_name = if damage == Damage::UnsignedName {
            encrypt_unsigned(name.as_bytes(), name_recipient)
        } else {
            encrypt_signed(
                name.as_bytes(),
                name_recipient,
                name_signer,
                Compression::Plain,
            )
        }
        .map_err(NodeError::Name)?;
        let name_hash = parent_hash_key
            .as_deref()
            .map(|hash_key| name_hash(hash_key, name))
            .transpose()
            .map_err(NodeError::NameHash)?;
        let (folder, file, hash_key) = match file {
            None => {
                // The JS SDK's format: 32 random bytes as base64; any opaque bytes do.
                let hash_key = random_passphrase().into_bytes();
                // [O] the real root of "My files" has no extended attributes.
                let xattr = if parent.is_none() {
                    None
                } else {
                    Some(
                        encrypt_signed(
                            br#"{"Common":{"ModificationTime":"2026-11-01T10:00:00.000Z"}}"#,
                            &node_key,
                            &self.address_key,
                            Compression::Compressed,
                        )
                        .map_err(NodeError::FolderAttributes)?,
                    )
                };
                let folder = FakeFolder {
                    node_hash_key: encrypt_signed(
                        &hash_key,
                        &node_key,
                        &node_key,
                        Compression::Plain,
                    )
                    .map_err(NodeError::HashKey)?,
                    xattr,
                };
                (Some(folder), None, Some(hash_key))
            }
            Some(body) => (
                None,
                Some(self.file_node(&node_key, &body).map_err(NodeError::File)?),
                None,
            ),
        };
        self.drive.links.push(FakeLink {
            link_id: link_id.clone(),
            parent_link_id: parent.map(str::to_owned),
            state: 1,
            create_time: CREATE_TIME,
            modify_time: CREATE_TIME,
            name: encrypted_name,
            name_hash,
            node_key: lock(&node_key, node_passphrase.as_bytes())
                .map_err(NodeError::NodeKeyLock)?,
            node_passphrase: passphrase,
            node_passphrase_signature: passphrase_signature,
            signature_email: Some(self.email.clone()),
            name_signature_email: Some(self.email.clone()),
            folder,
            file,
        });
        self.secrets.insert(
            link_id.clone(),
            NodeSecrets {
                key: node_key,
                hash_key,
                passphrase: node_passphrase,
            },
        );
        Ok(link_id)
    }
}
