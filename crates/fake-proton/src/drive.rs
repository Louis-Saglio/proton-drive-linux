//! Drive trees for the fake server: a "My files" share and its nodes, encrypted and signed
//! directly with `proton_rpgp` the way the official clients do it (note 02 §§ 4, 7, 8), never
//! with pdrive's `crypto` module, so that each implementation checks the other.
//!
//! The data kept here is what the real server keeps: armored keys, messages and signatures,
//! never a plaintext. The builder alone holds the unlocked keys, while it makes the tree.

use std::collections::HashMap;

use hmac::Mac as _;
use proton_rpgp::{
    AsPublicKeyRef as _, DEFAULT_PROFILE, DataEncoding, Decryptor, EncryptedMessage, Encryptor,
    KeyLock, LockedPrivateKey, PrivateKey, Signer, Verifier,
};

use crate::keys::{KeyFactoryError, KeyMaterial, generate_drive_key, lock, random_token};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRevision {
    pub revision_id: String,
    pub xattr: Option<String>,
    pub signature_email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeFile {
    /// `None`: a draft whose first revision was never committed.
    pub active_revision: Option<FakeRevision>,
    pub media_type: String,
    /// What the server bills: never the plaintext size.
    pub total_encrypted_size: u64,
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
/// ([O] the IDs of the real root listing, ticket 004), so that every test path and query goes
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

struct NodeSecrets {
    key: PrivateKey,
    hash_key: Option<Vec<u8>>,
}

/// Makes a [`FakeDrive`] node by node.
pub struct DriveBuilder {
    address_key: PrivateKey,
    email: String,
    /// Signs and encrypts the damaged parts.
    stranger: PrivateKey,
    share_key: PrivateKey,
    secrets: HashMap<String, NodeSecrets>,
    drive: FakeDrive,
    serial: u64,
}

fn text(bytes: Vec<u8>) -> Result<String, KeyFactoryError> {
    String::from_utf8(bytes).map_err(|error| KeyFactoryError(error.to_string()))
}

fn failed(error: impl std::fmt::Display) -> KeyFactoryError {
    KeyFactoryError(error.to_string())
}

/// P5 of note 02: encrypted to `to`, with a detached signature by `signer` over the plaintext.
fn encrypt_with_detached_signature(
    data: &[u8],
    to: &PrivateKey,
    signer: &PrivateKey,
) -> Result<(String, String), KeyFactoryError> {
    let message = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(to.as_public_key())
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(failed)?;
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(signer)
        .sign_detached(data, DataEncoding::Armored)
        .map_err(failed)?;
    Ok((text(message)?, text(signature)?))
}

/// P4 of note 02: encrypted to `to`, signed inside by `signer`, optionally compressed.
fn encrypt_signed(
    data: &[u8],
    to: &PrivateKey,
    signer: &PrivateKey,
    compress: bool,
) -> Result<String, KeyFactoryError> {
    let encryptor = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(to.as_public_key())
        .with_signing_key(signer);
    let encryptor = if compress {
        encryptor.compress()
    } else {
        encryptor
    };
    text(
        encryptor
            .encrypt_raw(data, DataEncoding::Armored)
            .map_err(failed)?,
    )
}

/// `NameHash`: HMAC-SHA256 of the name under the parent's hash key, lowercase hexadecimal
/// (note 02 § 7.2), computed here independently of pdrive.
fn name_hash(hash_key: &[u8], name: &str) -> Result<String, KeyFactoryError> {
    let digest = hmac::Hmac::<sha2::Sha256>::new_from_slice(hash_key)
        .map_err(failed)?
        .chain_update(name.as_bytes())
        .finalize()
        .into_bytes();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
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
    /// (note 02 § 4.3).
    pub name_session_key: Vec<u8>,
    pub passphrase_session_key: Vec<u8>,
}

/// The session key of an armored message, as bytes.
fn session_key(armored: &str, key: &PrivateKey) -> Result<Vec<u8>, KeyFactoryError> {
    let message = EncryptedMessage::from_armor(armored.as_bytes()).map_err(failed)?;
    let key_packets = message.as_key_packets().map_err(failed)?;
    let session_key = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_key(key)
        .decrypt_session_key(key_packets)
        .map_err(failed)?;
    Ok(session_key.export_bytes().as_ref().to_vec())
}

/// Decrypts `link_id` and everything above it, from the share down, with nothing but the
/// address key and `proton_rpgp`: the independent check that what a client wrote is readable by
/// the official clients (keys, passphrase, signatures, `NameHash`).
pub fn inspect_node(
    drive: &FakeDrive,
    address_key: &KeyMaterial,
    link_id: &str,
) -> Result<InspectedNode, KeyFactoryError> {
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
            .map_err(failed)
    };
    let unlock = |armored: &str, passphrase: &[u8]| {
        LockedPrivateKey::import(armored.as_bytes(), DataEncoding::Armored)
            .and_then(|locked| locked.unlock(passphrase, KeyLock::Expected))
            .map_err(failed)
    };
    let (share_passphrase, _) = decrypt(&drive.share.passphrase, address, address)?;
    let share_key = unlock(&drive.share.key, &share_passphrase)?;
    let mut chain: Vec<&FakeLink> = Vec::new();
    let mut current = Some(link_id.to_owned());
    while let Some(id) = current.take() {
        let link = drive
            .links
            .iter()
            .find(|link| link.link_id == id)
            .ok_or_else(|| KeyFactoryError(format!("no link {id}")))?;
        if chain.len() > drive.links.len() {
            return Err(KeyFactoryError("the parents loop".to_owned()));
        }
        chain.push(link);
        current.clone_from(&link.parent_link_id);
    }
    chain.reverse();
    let mut parent_key = share_key;
    let mut parent_hash_key: Option<Vec<u8>> = None;
    let mut inspected = None;
    for link in chain {
        let passphrase = Decryptor::new(DEFAULT_PROFILE.clone())
            .with_decryption_key(&parent_key)
            .decrypt(link.node_passphrase.as_bytes(), DataEncoding::Armored)
            .map(proton_rpgp::DataVerificationResult::into_unverified_data)
            .map_err(failed)?;
        let passphrase_signature = SignatureCheck::of(
            &Verifier::new(DEFAULT_PROFILE.clone())
                .with_verification_key(address.as_public_key())
                .verify_detached(
                    &passphrase,
                    link.node_passphrase_signature.as_bytes(),
                    DataEncoding::Armored,
                ),
        );
        let node_key = unlock(&link.node_key, &passphrase)?;
        let (name, name_signature) = decrypt(&link.name, &parent_key, address)?;
        let name = String::from_utf8(name).map_err(failed)?;
        let name_hash_matches = match (&parent_hash_key, &link.name_hash) {
            (Some(hash_key), Some(stored)) => name_hash(hash_key, &name)? == *stored,
            (None, None) => true,
            _ => false,
        };
        let (hash_key, hash_key_signature) = match &link.folder {
            Some(folder) => {
                let (hash_key, check) = decrypt(&folder.node_hash_key, &node_key, &node_key)?;
                (Some(hash_key), Some(check))
            }
            None => (None, None),
        };
        inspected = Some(InspectedNode {
            name_session_key: session_key(&link.name, &parent_key)?,
            passphrase_session_key: session_key(&link.node_passphrase, &parent_key)?,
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
    inspected.ok_or_else(|| KeyFactoryError("empty chain".to_owned()))
}

impl DriveBuilder {
    /// A volume whose "My files" share belongs to the address `address_id` (`email`), whose
    /// unlocked key is `address_key`: share key, root folder named `root` like the SDKs.
    pub fn new(
        address_key: &KeyMaterial,
        address_id: &str,
        email: &str,
    ) -> Result<Self, KeyFactoryError> {
        let address_key = address_key.0.clone();
        let stranger = generate_drive_key()?;
        let share_key = generate_drive_key()?;
        let share_passphrase = random_token();
        let (passphrase, passphrase_signature) = encrypt_with_detached_signature(
            share_passphrase.as_bytes(),
            &address_key,
            &address_key,
        )?;
        let share = FakeShare {
            share_id: realistic_id("fake-share-1"),
            address_id: address_id.to_owned(),
            creator_email: email.to_owned(),
            key: lock(&share_key, share_passphrase.as_bytes())?,
            passphrase,
            passphrase_signature,
        };
        let mut builder = Self {
            address_key,
            email: email.to_owned(),
            stranger,
            share_key,
            secrets: HashMap::new(),
            drive: FakeDrive {
                volume_id: realistic_id("fake-volume-1"),
                share,
                root_link_id: String::new(),
                links: Vec::new(),
            },
            serial: 0,
        };
        let root = builder.node(None, "root", None, Damage::None)?;
        builder.drive.root_link_id = root;
        Ok(builder)
    }

    #[must_use]
    pub fn root(&self) -> String {
        self.drive.root_link_id.clone()
    }

    pub fn folder(&mut self, parent: &str, name: &str) -> Result<String, KeyFactoryError> {
        self.node(Some(parent), name, None, Damage::None)
    }

    pub fn file(
        &mut self,
        parent: &str,
        name: &str,
        spec: &FileSpec,
    ) -> Result<String, KeyFactoryError> {
        self.node(Some(parent), name, Some(spec), Damage::None)
    }

    /// A folder (`spec` = `None`) or a file, with `damage`.
    pub fn damaged(
        &mut self,
        parent: &str,
        name: &str,
        spec: Option<&FileSpec>,
        damage: Damage,
    ) -> Result<String, KeyFactoryError> {
        self.node(Some(parent), name, spec, damage)
    }

    /// A file whose upload never committed: no active revision.
    pub fn draft(&mut self, parent: &str, name: &str) -> Result<String, KeyFactoryError> {
        let spec = FileSpec {
            size: 0,
            sha1: "da39a3ee5e6b4b0d3255bfef95601890afd80709".to_owned(),
            modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
        };
        let id = self.node(Some(parent), name, Some(&spec), Damage::None)?;
        if let Some(link) = self.drive.links.iter_mut().find(|link| link.link_id == id) {
            link.state = 0;
            if let Some(file) = &mut link.file {
                file.active_revision = None;
            }
        }
        Ok(id)
    }

    /// A file whose revision has no extended attributes: size, SHA-1 and date unknown. [O] one
    /// of the files at the root of the real account is like this (ticket 004; probably written
    /// by an old client).
    pub fn file_without_attributes(
        &mut self,
        parent: &str,
        name: &str,
    ) -> Result<String, KeyFactoryError> {
        let spec = FileSpec {
            size: 0,
            sha1: "da39a3ee5e6b4b0d3255bfef95601890afd80709".to_owned(),
            modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
        };
        let id = self.node(Some(parent), name, Some(&spec), Damage::None)?;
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

    #[must_use]
    pub fn build(self) -> FakeDrive {
        self.drive
    }

    fn node(
        &mut self,
        parent: Option<&str>,
        name: &str,
        file: Option<&FileSpec>,
        damage: Damage,
    ) -> Result<String, KeyFactoryError> {
        let (parent_key, parent_hash_key) = match parent {
            None => (self.share_key.clone(), None),
            Some(parent) => {
                let secrets = self
                    .secrets
                    .get(parent)
                    .ok_or_else(|| KeyFactoryError(format!("unknown parent {parent}")))?;
                (secrets.key.clone(), secrets.hash_key.clone())
            }
        };
        if parent.is_some() && parent_hash_key.is_none() {
            return Err(KeyFactoryError("the parent is not a folder".to_owned()));
        }
        self.serial += 1;
        let link_id = realistic_id(&format!("fake-link-{}", self.serial));
        let node_key = generate_drive_key()?;
        let node_passphrase = random_token();
        let passphrase_recipient = if damage == Damage::UndecryptableNodeKey {
            &self.stranger
        } else {
            &parent_key
        };
        let (passphrase, passphrase_signature) = encrypt_with_detached_signature(
            node_passphrase.as_bytes(),
            passphrase_recipient,
            &self.address_key,
        )?;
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
        let encrypted_name = encrypt_signed(name.as_bytes(), name_recipient, name_signer, false)?;
        let name_hash = parent_hash_key
            .as_deref()
            .map(|hash_key| name_hash(hash_key, name))
            .transpose()?;
        let (folder, file, hash_key) = match file {
            None => {
                // The JS SDK's format: 32 random bytes as base64; any opaque bytes do.
                let hash_key = random_token().into_bytes();
                // [O] the real root of "My files" has no extended attributes (ticket 004).
                let xattr = if parent.is_none() {
                    None
                } else {
                    Some(encrypt_signed(
                        br#"{"Common":{"ModificationTime":"2026-11-01T10:00:00.000Z"}}"#,
                        &node_key,
                        &self.address_key,
                        true,
                    )?)
                };
                let folder = FakeFolder {
                    node_hash_key: encrypt_signed(&hash_key, &node_key, &node_key, false)?,
                    xattr,
                };
                (Some(folder), None, Some(hash_key))
            }
            Some(spec) => {
                let attributes = serde_json::json!({
                    "Common": {
                        "ModificationTime": spec.modification_time,
                        "Size": spec.size,
                        "BlockSizes": if spec.size == 0 { vec![] } else { vec![spec.size] },
                        "Digests": { "SHA1": spec.sha1 },
                    }
                });
                self.serial += 1;
                let file = FakeFile {
                    active_revision: Some(FakeRevision {
                        revision_id: realistic_id(&format!("fake-revision-{}", self.serial)),
                        xattr: Some(encrypt_signed(
                            attributes.to_string().as_bytes(),
                            &node_key,
                            &self.address_key,
                            true,
                        )?),
                        signature_email: Some(self.email.clone()),
                    }),
                    media_type: "application/octet-stream".to_owned(),
                    // Roughly what OpenPGP adds; deliberately not the plaintext size.
                    total_encrypted_size: spec.size + 600,
                };
                (None, Some(file), None)
            }
        };
        self.drive.links.push(FakeLink {
            link_id: link_id.clone(),
            parent_link_id: parent.map(str::to_owned),
            state: 1,
            create_time: CREATE_TIME,
            modify_time: CREATE_TIME,
            name: encrypted_name,
            name_hash,
            node_key: lock(&node_key, node_passphrase.as_bytes())?,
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
            },
        );
        Ok(link_id)
    }
}
