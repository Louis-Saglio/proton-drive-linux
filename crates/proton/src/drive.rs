//! Drive, read side: the "My files" share, its nodes, their names and extended attributes.
//!
//! Follows the official SDKs (note 02 §§ 4–8): `GET drive/v2/shares/my-files` opens the share,
//! `folders/{id}/children` gives the child IDs page by page, `POST volumes/{id}/links` their
//! metadata by batches, and every key, name and attribute is decrypted down the key chain
//! address → share → root → children.
//!
//! Two rules matter more than the rest, because a sync client acts on what it reads:
//! - a node that cannot be decrypted is returned with its error, **never omitted** (an omitted
//!   node reads as a deleted one: bug B212 of the community client, note 12 § 4.1);
//! - a listing is complete or it is an error: one failed page fails it all.
//!
//! Signatures are checked and reported, never blocking, like the official clients.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::account::{AccountKeys, ByteCount};
use crate::api::{Method, QueryName, QueryRefused, Route, RouteRefused, ServerTime};
use crate::crypto::{
    ArmoredMessage, DecryptMessageError, DetachedSignature, LockedPrivateKey, NameHashKey,
    PublicKey, UnlockWithEncryptedPassphraseError, UnlockedPrivateKey, VerificationResult,
    decrypt_and_verify, unlock_with_encrypted_passphrase,
};
use crate::ids::{LinkId, RevisionId, ShareId, VolumeId};
use crate::session::{AuthenticatedClient, RequestError};

/// IDs per `POST volumes/{id}/links`: the JS SDK's batch (`nodes/apiService.ts:32`), the
/// largest an official client sends.
pub const MAX_LINKS_PER_BATCH: usize = 100;

/// Before these dates, the web client did not sign names (2021-01-01) nor hash keys
/// (2021-08-01); the JS SDK accepts a missing signature on nodes that old
/// (`nodes/cryptoService.ts:347-395, 533-571`), so do we.
const UNSIGNED_NAMES_BEFORE: i64 = 1_609_459_200;
const UNSIGNED_HASH_KEYS_BEFORE: i64 = 1_627_776_000;

/// A decrypted node name: valid, non-empty UTF-8, exactly the bytes the writer encrypted (no
/// normalization). Whether Linux can use it (`/`, `.`, length) is the sync engine's decision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeName(String);

impl NodeName {
    pub fn new(name: String) -> Result<Self, NameError> {
        if name.is_empty() {
            Err(NameError::Empty)
        } else {
            Ok(Self(name))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn from_plaintext(bytes: &[u8]) -> Result<Self, NameError> {
        let text = std::str::from_utf8(bytes).map_err(|_| NameError::NotUtf8)?;
        if text.is_empty() {
            Err(NameError::Empty)
        } else {
            Ok(Self(text.to_owned()))
        }
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("the name cannot be decrypted: {0}")]
    Undecryptable(DecryptMessageError),
    #[error("the decrypted name is not UTF-8")]
    NotUtf8,
    #[error("the decrypted name is empty")]
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Folder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    Active,
    Trashed,
    /// A file whose first revision was never committed (an upload in progress or abandoned).
    Draft,
}

/// SHA-1 of a file's plaintext, as its writer declared it in the extended attributes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha1Digest([u8; 20]);

impl Sha1Digest {
    /// 40 hexadecimal digits, either case (the official clients write lowercase).
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 40 {
            return None;
        }
        let mut digest = [0_u8; 20];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (slot, [high, low]) in digest.iter_mut().zip(pairs) {
            *slot = (hex_value(*high)? << 4) | hex_value(*low)?;
        }
        Some(Self(digest))
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

impl fmt::Display for Sha1Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha1Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Sha1Digest({self})")
    }
}

/// A point in time with the precision of the extended attributes (they may carry up to
/// nanoseconds: the C# SDK writes seven fractional digits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModificationTime {
    unix_seconds: i64,
    nanoseconds: u32,
}

impl ModificationTime {
    #[must_use]
    pub fn unix_seconds(self) -> i64 {
        self.unix_seconds
    }

    #[must_use]
    pub fn nanoseconds(self) -> u32 {
        self.nanoseconds
    }

    /// `(year, month, day, hour, minute, second)` in UTC.
    #[must_use]
    pub fn utc(self) -> (i64, u32, u32, u32, u32, u32) {
        let days = self.unix_seconds.div_euclid(86_400);
        let second_of_day = self.unix_seconds.rem_euclid(86_400);
        let (year, month, day) = crate::time::civil_from_days(days);
        // Below 86 400 by construction.
        let second_of_day = u32::try_from(second_of_day).unwrap_or(0);
        (
            year,
            month,
            day,
            second_of_day / 3_600,
            second_of_day / 60 % 60,
            second_of_day % 60,
        )
    }

    /// RFC 3339 / ISO 8601 as the official clients write it: `2009-02-13T23:31:30.000Z` (JS),
    /// `2009-02-13T23:31:30.0000000+01:00` (C#), and also `+0100` offsets. Anything else, or an
    /// impossible date, is `None`: the attribute is then unknown, as in the JS SDK.
    #[must_use]
    pub fn parse_rfc3339(text: &str) -> Option<Self> {
        fn number(text: &str) -> Option<u32> {
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            text.parse().ok()
        }
        let (date, rest) = text.split_once(['T', 't'])?;
        let mut date_parts = date.split('-');
        let (year, month, day) = match (
            date_parts.next(),
            date_parts.next(),
            date_parts.next(),
            date_parts.next(),
        ) {
            (Some(year), Some(month), Some(day), None)
                if year.len() == 4 && month.len() == 2 && day.len() == 2 =>
            {
                (i64::from(number(year)?), number(month)?, number(day)?)
            }
            _ => return None,
        };
        if !(1..=12).contains(&month) || day == 0 || day > crate::time::days_in_month(year, month) {
            return None;
        }
        let zone_start = rest.find(['Z', 'z', '+', '-'])?;
        let (clock, zone) = rest.split_at(zone_start);
        let (clock, fraction) = match clock.split_once('.') {
            Some((clock, fraction)) => (clock, Some(fraction)),
            None => (clock, None),
        };
        let mut clock_parts = clock.split(':');
        let (hour, minute, second) = match (
            clock_parts.next(),
            clock_parts.next(),
            clock_parts.next(),
            clock_parts.next(),
        ) {
            (Some(hour), Some(minute), Some(second), None)
                if hour.len() == 2 && minute.len() == 2 && second.len() == 2 =>
            {
                (number(hour)?, number(minute)?, number(second)?)
            }
            _ => return None,
        };
        // 60: a leap second, which Unix time folds into the next one.
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let nanoseconds = match fraction {
            None => 0,
            Some(digits) => {
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                // Nanoseconds: the first nine digits, padded with zeros; finer ones dropped.
                let mut padded: String = digits.chars().take(9).collect();
                while padded.len() < 9 {
                    padded.push('0');
                }
                number(&padded)?
            }
        };
        let offset_seconds: i64 = match zone {
            "Z" | "z" => 0,
            _ => {
                let (sign, digits) = zone.split_at(1);
                let (hours, minutes) = match digits.split_once(':') {
                    Some((hours, minutes)) => (hours, minutes),
                    None if digits.len() == 4 => digits.split_at(2),
                    None => return None,
                };
                if hours.len() != 2 || minutes.len() != 2 {
                    return None;
                }
                let (hours, minutes) = (number(hours)?, number(minutes)?);
                if hours > 23 || minutes > 59 {
                    return None;
                }
                let magnitude = i64::from(hours * 3_600 + minutes * 60);
                if sign == "-" { -magnitude } else { magnitude }
            }
        };
        let days = crate::time::days_from_civil(year, month, day);
        let local =
            days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
        Some(Self {
            unix_seconds: local - offset_seconds,
            nanoseconds,
        })
    }
}

/// What the writer of a node declared in its extended attributes. Each value is optional:
/// absent, or of an unexpected type, it is unknown, never guessed (in particular, the size is
/// never replaced by the encrypted size, which differs, note 12 § 4.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attributes {
    /// Plaintext size of the active revision (files only).
    pub size: Option<ByteCount>,
    /// SHA-1 of the plaintext of the active revision (files only).
    pub sha1: Option<Sha1Digest>,
    pub modification_time: Option<ModificationTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttributesError {
    #[error("the node key is not available to decrypt them")]
    NodeKeyUnavailable,
    #[error("they cannot be decrypted: {0}")]
    Undecryptable(DecryptMessageError),
    #[error("they are not a JSON object")]
    NotJson,
}

/// Parses decrypted extended attributes (note 02 § 8), as tolerantly as the JS SDK: a field of
/// an unexpected type is ignored, not an error.
fn parse_attributes(json: &[u8]) -> Result<Attributes, AttributesError> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|_| AttributesError::NotJson)?;
    let Some(object) = value.as_object() else {
        return Err(AttributesError::NotJson);
    };
    let common = object.get("Common");
    let field = |name: &str| common.and_then(|common| common.get(name));
    Ok(Attributes {
        size: field("Size")
            .and_then(serde_json::Value::as_u64)
            .map(ByteCount::new),
        sha1: field("Digests")
            .and_then(|digests| digests.get("SHA1"))
            .and_then(serde_json::Value::as_str)
            .and_then(Sha1Digest::from_hex),
        modification_time: field("ModificationTime")
            .and_then(serde_json::Value::as_str)
            .and_then(ModificationTime::parse_rfc3339),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NodeKeyError {
    #[error("the node key cannot be unlocked: {0}")]
    Unlock(UnlockWithEncryptedPassphraseError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HashKeyError {
    #[error("the folder has no hash key")]
    Missing,
    #[error("the node key is not available to decrypt it")]
    NodeKeyUnavailable,
    #[error("the hash key cannot be decrypted: {0}")]
    Undecryptable(DecryptMessageError),
}

/// Which signed part of a node a verification result is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedPart {
    NodeKey,
    Name,
    HashKey,
    Attributes,
}

/// The signature checks of one node; `None` where the part could not be decrypted or does not
/// exist (a file has no hash key, a folder may have no attributes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Signatures {
    pub node_key: Option<VerificationResult>,
    pub name: Option<VerificationResult>,
    pub hash_key: Option<VerificationResult>,
    pub attributes: Option<VerificationResult>,
}

impl Signatures {
    /// The first part whose signature is not valid, in the JS SDK's order of report.
    #[must_use]
    pub fn first_problem(&self) -> Option<(SignedPart, VerificationResult)> {
        [
            (SignedPart::NodeKey, self.node_key),
            (SignedPart::Name, self.name),
            (SignedPart::HashKey, self.hash_key),
            (SignedPart::Attributes, self.attributes),
        ]
        .into_iter()
        .find_map(|(part, result)| match result {
            Some(VerificationResult::Valid) | None => None,
            Some(problem) => Some((part, problem)),
        })
    }
}

/// A node as pdrive sees it: metadata, decrypted as far as possible, each failure explicit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteNode {
    pub link_id: LinkId,
    /// `None` for the root of the share.
    pub parent: Option<LinkId>,
    pub kind: NodeKind,
    pub state: NodeState,
    pub name: Result<NodeName, NameError>,
    /// Active revision of a file; `None` for a folder or a draft.
    pub revision: Option<RevisionId>,
    pub attributes: Result<Attributes, AttributesError>,
    /// Without its key, a folder cannot be listed and a file cannot be downloaded.
    pub node_key: Result<(), NodeKeyError>,
    pub signatures: Signatures,
}

impl RemoteNode {
    /// Whether everything pdrive reads about the node decrypted (signatures aside).
    #[must_use]
    pub fn is_readable(&self) -> bool {
        self.name.is_ok() && self.node_key.is_ok() && self.attributes.is_ok()
    }
}

/// A folder whose key is unlocked: what listing its children (and later, writing in it) needs.
#[derive(Debug)]
pub struct UnlockedFolder {
    link_id: LinkId,
    key: UnlockedPrivateKey,
    hash_key: Result<NameHashKey, HashKeyError>,
}

impl UnlockedFolder {
    #[must_use]
    pub fn link_id(&self) -> &LinkId {
        &self.link_id
    }

    /// The key of the `NameHash`es of its children; needed to create or rename in it.
    pub fn hash_key(&self) -> Result<&NameHashKey, &HashKeyError> {
        self.hash_key.as_ref()
    }
}

/// A node with, for a folder whose key unlocked, what is needed to go further down.
#[derive(Debug)]
pub struct ListedNode {
    node: RemoteNode,
    folder: Option<UnlockedFolder>,
}

impl ListedNode {
    #[must_use]
    pub fn node(&self) -> &RemoteNode {
        &self.node
    }

    #[must_use]
    pub fn folder(&self) -> Option<&UnlockedFolder> {
        self.folder.as_ref()
    }

    #[must_use]
    pub fn into_node(self) -> RemoteNode {
        self.node
    }
}

/// The opened "My files" share: its volume, and its root folder, unlocked.
#[derive(Debug)]
pub struct MyFiles {
    volume: VolumeId,
    share: ShareId,
    share_signature: VerificationResult,
    root_node: RemoteNode,
    root: UnlockedFolder,
}

impl MyFiles {
    #[must_use]
    pub fn volume(&self) -> &VolumeId {
        &self.volume
    }

    #[must_use]
    pub fn share(&self) -> &ShareId {
        &self.share
    }

    /// Signature of the share's passphrase by its creator.
    #[must_use]
    pub fn share_signature(&self) -> VerificationResult {
        self.share_signature
    }

    #[must_use]
    pub fn root_node(&self) -> &RemoteNode {
        &self.root_node
    }

    #[must_use]
    pub fn root(&self) -> &UnlockedFolder {
        &self.root
    }
}

// ----- Wire format (note 02 § 6.2, `driveTypes.ts:4591-4757`) -----

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawLinkDetails {
    link: RawLink,
    #[serde(default)]
    folder: Option<RawFolder>,
    #[serde(default)]
    file: Option<RawFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawLink {
    #[serde(rename = "LinkID")]
    link_id: LinkId,
    #[serde(rename = "Type")]
    kind: i64,
    #[serde(rename = "ParentLinkID", default)]
    parent_link_id: Option<LinkId>,
    state: i64,
    create_time: i64,
    name: String,
    node_key: String,
    node_passphrase: String,
    #[serde(default)]
    node_passphrase_signature: Option<String>,
    #[serde(default)]
    signature_email: Option<String>,
    #[serde(default)]
    name_signature_email: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFolder {
    #[serde(default)]
    node_hash_key: Option<String>,
    #[serde(rename = "XAttr", default)]
    xattr: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFile {
    #[serde(default)]
    active_revision: Option<RawRevision>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawRevision {
    #[serde(rename = "RevisionID")]
    revision_id: RevisionId,
    #[serde(rename = "XAttr", default)]
    xattr: Option<String>,
    #[serde(default)]
    signature_email: Option<String>,
}

/// go-proton-api and older servers send absent values as empty strings: same meaning.
fn present(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

/// A link whose shape contradicts the API's own rules: the response is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnexpectedLink {
    #[error("node {link_id} has type {kind}, which pdrive does not know (or no details for it)")]
    Kind { link_id: LinkId, kind: i64 },
    #[error("node {link_id} is in state {state}, which pdrive does not know")]
    State { link_id: LinkId, state: i64 },
}

/// Public keys of one of the account's own addresses. Another person's address (a collaborator
/// writing in a shared folder) gives none: the signature is then reported as `NoKey`.
fn own_public_keys<'a>(account: &'a AccountKeys, email: Option<&str>) -> Vec<&'a PublicKey> {
    let Some(email) = email else {
        return Vec::new();
    };
    account
        .addresses()
        .iter()
        .filter(|address| address.email().as_str().eq_ignore_ascii_case(email))
        .flat_map(|address| address.keys().iter().map(|key| key.key().public_key()))
        .collect()
}

fn tolerate_legacy(result: VerificationResult, created: i64, cutoff: i64) -> VerificationResult {
    if result == VerificationResult::NotSigned && created < cutoff {
        VerificationResult::Valid
    } else {
        result
    }
}

/// Decrypts one node with its parent's key (sequence S-NODE, note 02 § 6.3). Cryptographic
/// failures are recorded in the node; only a structurally impossible link is an error.
fn decode_node(
    raw: RawLinkDetails,
    parent_key: &UnlockedPrivateKey,
    account: &AccountKeys,
    now: ServerTime,
) -> Result<ListedNode, UnexpectedLink> {
    let RawLinkDetails { link, folder, file } = raw;
    let (kind, folder, revision) = match (link.kind, folder, file) {
        (1, Some(folder), _) => (NodeKind::Folder, Some(folder), None),
        (2, _, Some(file)) => (NodeKind::File, None, file.active_revision),
        (kind, ..) => {
            return Err(UnexpectedLink::Kind {
                link_id: link.link_id,
                kind,
            });
        }
    };
    let state = match link.state {
        0 => NodeState::Draft,
        1 => NodeState::Active,
        2 => NodeState::Trashed,
        state => {
            return Err(UnexpectedLink::State {
                link_id: link.link_id,
                state,
            });
        }
    };
    // A file without an active revision is a draft whatever its state says
    // (`nodes/apiService.ts:782-786`).
    let state = if kind == NodeKind::File && revision.is_none() {
        NodeState::Draft
    } else {
        state
    };
    let signature_email = present(link.signature_email);
    let name_signature_email = present(link.name_signature_email);
    // Verification keys as the JS SDK chooses them (`nodes/cryptoService.ts:96-117`): the
    // signer's address keys, or for an anonymous node (no signer) the parent's key.
    let parent_keys: Vec<&PublicKey> = if link.parent_link_id.is_some() {
        vec![parent_key.public_key()]
    } else {
        Vec::new()
    };
    let signer_keys = own_public_keys(account, signature_email.as_deref());
    let key_keys = if signature_email.is_some() {
        signer_keys.clone()
    } else {
        parent_keys.clone()
    };
    let name_keys = if name_signature_email == signature_email {
        key_keys.clone()
    } else if name_signature_email.is_some() {
        own_public_keys(account, name_signature_email.as_deref())
    } else {
        parent_keys
    };
    let mut signatures = Signatures::default();

    let unlocked = unlock_with_encrypted_passphrase(
        &LockedPrivateKey::from_armored(link.node_key),
        &ArmoredMessage::from_armored(link.node_passphrase),
        present(link.node_passphrase_signature)
            .map(DetachedSignature::from_armored)
            .as_ref(),
        &[parent_key],
        &key_keys,
        now,
    );
    let node_key = match unlocked {
        Ok((key, verification)) => {
            signatures.node_key = Some(verification);
            Ok(key)
        }
        Err(error) => Err(NodeKeyError::Unlock(error)),
    };

    let name = match decrypt_and_verify(
        &ArmoredMessage::from_armored(link.name),
        &[parent_key],
        &name_keys,
        now,
    ) {
        Ok((plaintext, verification)) => {
            signatures.name = Some(tolerate_legacy(
                verification,
                link.create_time,
                UNSIGNED_NAMES_BEFORE,
            ));
            NodeName::from_plaintext(plaintext.expose())
        }
        Err(error) => Err(NameError::Undecryptable(error)),
    };

    // A folder's attributes are signed by the node's signer, a file's by its revision's.
    let (armored_attributes, attributes_signer) = match (&folder, &revision) {
        (Some(folder), _) => (present(folder.xattr.clone()), signature_email.clone()),
        (None, Some(revision)) => (
            present(revision.xattr.clone()),
            present(revision.signature_email.clone()),
        ),
        (None, None) => (None, None),
    };
    let attributes = match (armored_attributes, &node_key) {
        (None, _) => Ok(Attributes::default()),
        (Some(_), Err(_)) => Err(AttributesError::NodeKeyUnavailable),
        (Some(armored), Ok(key)) => {
            // Without a declared signer (anonymous upload), the node key itself signs.
            let verification_keys = match attributes_signer.as_deref() {
                Some(signer) => own_public_keys(account, Some(signer)),
                None => vec![key.public_key()],
            };
            match decrypt_and_verify(
                &ArmoredMessage::from_armored(armored),
                &[key],
                &verification_keys,
                now,
            ) {
                Ok((plaintext, verification)) => {
                    signatures.attributes = Some(verification);
                    parse_attributes(plaintext.expose())
                }
                Err(error) => Err(AttributesError::Undecryptable(error)),
            }
        }
    };

    let hash_key = match (&folder, &node_key) {
        (None, _) => None,
        (Some(_), Err(_)) => Some(Err(HashKeyError::NodeKeyUnavailable)),
        (Some(folder), Ok(key)) => Some(match present(folder.node_hash_key.clone()) {
            None => Err(HashKeyError::Missing),
            Some(armored) => {
                // Signed by the node key (recent SDKs) or by the address key (older clients,
                // C# roots): both are accepted (note 02 § 4.2).
                let mut verification_keys = vec![key.public_key()];
                verification_keys.extend(signer_keys.iter().copied());
                match decrypt_and_verify(
                    &ArmoredMessage::from_armored(armored),
                    &[key],
                    &verification_keys,
                    now,
                ) {
                    Ok((plaintext, verification)) => {
                        signatures.hash_key = Some(tolerate_legacy(
                            verification,
                            link.create_time,
                            UNSIGNED_HASH_KEYS_BEFORE,
                        ));
                        Ok(NameHashKey::from_plaintext(plaintext))
                    }
                    Err(error) => Err(HashKeyError::Undecryptable(error)),
                }
            }
        }),
    };

    let (node_key_status, folder) = match (node_key, hash_key) {
        (Ok(key), Some(hash_key)) => (
            Ok(()),
            Some(UnlockedFolder {
                link_id: link.link_id.clone(),
                key,
                hash_key,
            }),
        ),
        (Ok(_), None) => (Ok(()), None),
        (Err(error), _) => (Err(error), None),
    };
    Ok(ListedNode {
        node: RemoteNode {
            link_id: link.link_id,
            parent: link.parent_link_id,
            kind,
            state,
            name,
            revision: revision.map(|revision| revision.revision_id),
            attributes,
            node_key: node_key_status,
            signatures,
        },
        folder,
    })
}

// ----- Bootstrap (note 02 § 5.1) -----

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MyFilesResponse {
    volume: RawVolume,
    share: RawShare,
    link: RawLinkDetails,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawVolume {
    #[serde(rename = "VolumeID")]
    volume_id: VolumeId,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawShare {
    #[serde(rename = "ShareID")]
    share_id: ShareId,
    creator_email: String,
    key: String,
    passphrase: String,
    #[serde(default)]
    passphrase_signature: Option<String>,
    #[serde(rename = "AddressID")]
    address_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenMyFilesError {
    // Creating a volume could re-activate a locked one (note 02 § 5.2): never done on our own.
    #[error(
        "this Proton account has no Drive volume yet; open Proton Drive once on the web to \
         create it"
    )]
    NoDriveVolume,
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from drive/v2/shares/my-files (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error("the \"My files\" share belongs to an address that is not among the account's")]
    UnknownShareAddress,
    #[error("the key of the \"My files\" share cannot be unlocked: {0}")]
    ShareKey(UnlockWithEncryptedPassphraseError),
    #[error("the root of \"My files\" is not a folder at the root of its share")]
    RootNotAFolder,
    #[error(transparent)]
    RootLink(UnexpectedLink),
    #[error("the root folder of \"My files\" cannot be unlocked: {0}")]
    RootKey(NodeKeyError),
}

/// `GET drive/v2/shares/my-files`, then unlocks the share key with the keys of the share's
/// address and the root folder with the share key.
pub fn open_my_files(
    client: &AuthenticatedClient,
    account: &AccountKeys,
) -> Result<MyFiles, OpenMyFilesError> {
    let body = match client.request(&Route::MY_FILES, None) {
        Ok(body) => body,
        Err(RequestError::Send(crate::api::SendError::Api { failure, .. }))
            if failure.code == Some(crate::api::ApiCode::NotExists) =>
        {
            return Err(OpenMyFilesError::NoDriveVolume);
        }
        Err(error) => return Err(OpenMyFilesError::Request(error)),
    };
    let response: MyFilesResponse =
        serde_json::from_slice(&body).map_err(|error| OpenMyFilesError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    let now = client
        .api()
        .server_time()
        .ok_or(OpenMyFilesError::NoServerTime)?;
    let share = response.share;
    let address = account
        .addresses()
        .iter()
        .find(|address| address.id().as_str() == share.address_id)
        .ok_or(OpenMyFilesError::UnknownShareAddress)?;
    let decryption_keys: Vec<&UnlockedPrivateKey> = address
        .keys()
        .iter()
        .map(crate::account::UnlockedAddressKey::key)
        .collect();
    let (share_key, share_signature) = unlock_with_encrypted_passphrase(
        &LockedPrivateKey::from_armored(share.key),
        &ArmoredMessage::from_armored(share.passphrase),
        present(share.passphrase_signature)
            .map(DetachedSignature::from_armored)
            .as_ref(),
        &decryption_keys,
        &own_public_keys(account, Some(&share.creator_email)),
        now,
    )
    .map_err(OpenMyFilesError::ShareKey)?;
    if response.link.link.parent_link_id.is_some() {
        return Err(OpenMyFilesError::RootNotAFolder);
    }
    let root =
        decode_node(response.link, &share_key, account, now).map_err(OpenMyFilesError::RootLink)?;
    if root.node.kind != NodeKind::Folder {
        return Err(OpenMyFilesError::RootNotAFolder);
    }
    let ListedNode { node, folder } = root;
    let root = match (folder, &node.node_key) {
        (Some(folder), _) => folder,
        (None, Err(error)) => return Err(OpenMyFilesError::RootKey(error.clone())),
        // A folder whose key unlocked always comes with its `UnlockedFolder`.
        (None, Ok(())) => return Err(OpenMyFilesError::RootNotAFolder),
    };
    Ok(MyFiles {
        volume: response.volume.volume_id,
        share: share.share_id,
        share_signature,
        root_node: node,
        root,
    })
}

// ----- Listing (note 02 § 6) -----

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ChildrenPage {
    #[serde(rename = "LinkIDs")]
    link_ids: Vec<LinkId>,
    #[serde(rename = "AnchorID", default)]
    anchor_id: Option<LinkId>,
    more: bool,
}

#[derive(Serialize)]
struct LinksRequest<'a> {
    #[serde(rename = "LinkIDs")]
    link_ids: &'a [LinkId],
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LinksResponse {
    links: Vec<RawLinkDetails>,
}

#[derive(Debug, thiserror::Error)]
pub enum ListFolderError {
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Query(QueryRefused),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from {route} (line {line}, column {column})")]
    Unexpected {
        route: &'static str,
        line: usize,
        column: usize,
    },
    #[error("the listing of folder {folder} came back to a page already seen; incomplete")]
    PaginationLoop { folder: LinkId },
    #[error("the listing of folder {folder} announced more pages without saying where; incomplete")]
    PaginationWithoutAnchor { folder: LinkId },
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error(
        "node {link_id} was listed in folder {folder} but its metadata did not come back (deleted \
         meanwhile?); listing incomplete, try again"
    )]
    Missing { folder: LinkId, link_id: LinkId },
    #[error("node {link_id} is no longer in folder {folder} (moved meanwhile?); try again")]
    Moved { folder: LinkId, link_id: LinkId },
    #[error("Proton returned node {link_id}, which was not asked for")]
    Unrequested { link_id: LinkId },
    #[error(transparent)]
    Link(UnexpectedLink),
}

/// Every child of `folder`, decrypted, in the order of the listing (which the API does not
/// define). All or nothing: if any page or batch fails, so does the listing.
pub fn list_folder(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &MyFiles,
    folder: &UnlockedFolder,
) -> Result<Vec<ListedNode>, ListFolderError> {
    let volume = &my_files.volume;
    let children = Route::new(
        Method::Get,
        &format!(
            "drive/v2/volumes/{volume}/folders/{}/children",
            folder.link_id
        ),
    )
    .map_err(ListFolderError::Route)?;
    let mut ids: Vec<LinkId> = Vec::new();
    let mut seen: HashSet<LinkId> = HashSet::new();
    let mut anchors: HashSet<LinkId> = HashSet::new();
    let mut anchor: Option<LinkId> = None;
    loop {
        let route = match &anchor {
            None => children.clone(),
            Some(anchor) => children
                .clone()
                .with_query(QueryName::AnchorId, anchor.as_str())
                .map_err(ListFolderError::Query)?,
        };
        let body = client
            .request(&route, None)
            .map_err(ListFolderError::Request)?;
        let page: ChildrenPage =
            serde_json::from_slice(&body).map_err(|error| ListFolderError::Unexpected {
                route: "folders/{id}/children",
                line: error.line(),
                column: error.column(),
            })?;
        for id in page.link_ids {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
        match (page.more, page.anchor_id) {
            (false, _) => break,
            (true, None) => {
                return Err(ListFolderError::PaginationWithoutAnchor {
                    folder: folder.link_id.clone(),
                });
            }
            (true, Some(next)) => {
                if !anchors.insert(next.clone()) {
                    return Err(ListFolderError::PaginationLoop {
                        folder: folder.link_id.clone(),
                    });
                }
                anchor = Some(next);
            }
        }
    }
    let now = client
        .api()
        .server_time()
        .ok_or(ListFolderError::NoServerTime)?;
    let links = Route::new(Method::Post, &format!("drive/v2/volumes/{volume}/links"))
        .map_err(ListFolderError::Route)?;
    let mut nodes = Vec::with_capacity(ids.len());
    for batch in ids.chunks(MAX_LINKS_PER_BATCH) {
        let request = serde_json::to_vec(&LinksRequest { link_ids: batch }).map_err(|error| {
            ListFolderError::Unexpected {
                route: "volumes/{id}/links (request)",
                line: error.line(),
                column: error.column(),
            }
        })?;
        let body = client
            .request(&links, Some(&request))
            .map_err(ListFolderError::Request)?;
        let response: LinksResponse =
            serde_json::from_slice(&body).map_err(|error| ListFolderError::Unexpected {
                route: "volumes/{id}/links",
                line: error.line(),
                column: error.column(),
            })?;
        let requested: HashSet<&LinkId> = batch.iter().collect();
        let mut received: HashMap<LinkId, RawLinkDetails> = HashMap::new();
        for raw in response.links {
            if !requested.contains(&raw.link.link_id) {
                return Err(ListFolderError::Unrequested {
                    link_id: raw.link.link_id,
                });
            }
            received.insert(raw.link.link_id.clone(), raw);
        }
        for id in batch {
            // An absent node is how the API says "does not exist" (note 02 § 6.2): it may have
            // been deleted after the listing. Reading it as absent would be a guess.
            let raw = received
                .remove(id)
                .ok_or_else(|| ListFolderError::Missing {
                    folder: folder.link_id.clone(),
                    link_id: id.clone(),
                })?;
            if raw.link.parent_link_id.as_ref() != Some(&folder.link_id) {
                return Err(ListFolderError::Moved {
                    folder: folder.link_id.clone(),
                    link_id: id.clone(),
                });
            }
            nodes.push(decode_node(raw, &folder.key, account, now).map_err(ListFolderError::Link)?);
        }
    }
    Ok(nodes)
}

// ----- Paths -----

/// A path in "My files" as a user types it: `/`, `/Documents`, `/Documents/2026/`. Names are
/// compared exactly, byte for byte, like the server and Linux do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayPath(Vec<String>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseDisplayPathError {
    #[error("a path in \"My files\" starts with `/` (got `{0}`)")]
    NotAbsolute(String),
    #[error("`.` and `..` are not allowed in a path in \"My files\"")]
    DotSegment,
}

impl DisplayPath {
    /// Empty segments (`//`, a trailing `/`) are ignored.
    pub fn parse(text: &str) -> Result<Self, ParseDisplayPathError> {
        let Some(rest) = text.strip_prefix('/') else {
            return Err(ParseDisplayPathError::NotAbsolute(text.to_owned()));
        };
        let mut segments = Vec::new();
        for segment in rest.split('/').filter(|segment| !segment.is_empty()) {
            if segment == "." || segment == ".." {
                return Err(ParseDisplayPathError::DotSegment);
            }
            segments.push(segment.to_owned());
        }
        Ok(Self(segments))
    }

    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.0
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for DisplayPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return formatter.write_str("/");
        }
        for segment in &self.0 {
            write!(formatter, "/{segment}")?;
        }
        Ok(())
    }
}

/// Where a path leads.
#[derive(Debug)]
pub enum Resolved<'a> {
    Root(&'a MyFiles),
    // Boxed: an unlocked key is large, a reference is not.
    Node(Box<ListedNode>),
}

impl Resolved<'_> {
    #[must_use]
    pub fn node(&self) -> &RemoteNode {
        match self {
            Self::Root(my_files) => &my_files.root_node,
            Self::Node(listed) => &listed.node,
        }
    }

    #[must_use]
    pub fn folder(&self) -> Option<&UnlockedFolder> {
        match self {
            Self::Root(my_files) => Some(&my_files.root),
            Self::Node(listed) => listed.folder.as_ref(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResolvePathError {
    #[error(transparent)]
    List(ListFolderError),
    #[error("{path}: no such file or folder")]
    NotFound {
        path: String,
        /// Siblings whose name could not be decrypted: one of them may be the one sought.
        unreadable_siblings: usize,
    },
    #[error("{path}: not a folder")]
    NotAFolder { path: String },
    #[error("{path}: its key cannot be unlocked, its content is unreadable")]
    Locked { path: String },
    #[error("{path}: several entries have this name")]
    Ambiguous { path: String },
}

/// Follows `path` from the root, one listing per segment. Only active nodes are followed: a
/// trashed node or a draft is not "in" its folder.
pub fn resolve_path<'a>(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &'a MyFiles,
    path: &DisplayPath,
) -> Result<Resolved<'a>, ResolvePathError> {
    let mut current = Resolved::Root(my_files);
    let mut walked = String::new();
    for segment in &path.0 {
        let parent_path = if walked.is_empty() {
            "/".to_owned()
        } else {
            walked.clone()
        };
        walked.push('/');
        walked.push_str(segment);
        let folder = match current.folder() {
            Some(folder) => folder,
            None if current.node().kind == NodeKind::Folder => {
                return Err(ResolvePathError::Locked { path: parent_path });
            }
            None => return Err(ResolvePathError::NotAFolder { path: parent_path }),
        };
        let children =
            list_folder(client, account, my_files, folder).map_err(ResolvePathError::List)?;
        let unreadable_siblings = children
            .iter()
            .filter(|child| child.node.name.is_err())
            .count();
        let mut matches = children.into_iter().filter(|child| {
            child.node.state == NodeState::Active
                && child
                    .node
                    .name
                    .as_ref()
                    .is_ok_and(|name| name.as_str() == segment)
        });
        let found = matches.next().ok_or_else(|| ResolvePathError::NotFound {
            path: walked.clone(),
            unreadable_siblings,
        })?;
        if matches.next().is_some() {
            return Err(ResolvePathError::Ambiguous { path: walked });
        }
        current = Resolved::Node(Box::new(found));
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> Option<(i64, u32)> {
        ModificationTime::parse_rfc3339(text).map(|time| (time.unix_seconds(), time.nanoseconds()))
    }

    #[test]
    fn modification_times_of_both_sdks_parse() {
        assert_eq!(time("2009-02-13T23:31:30.000Z"), Some((1_234_567_890, 0)));
        assert_eq!(time("2009-02-13T23:31:30Z"), Some((1_234_567_890, 0)));
        assert_eq!(
            time("2009-02-13T23:31:30.1234567+00:00"),
            Some((1_234_567_890, 123_456_700))
        );
        assert_eq!(
            time("2009-02-14T00:31:30.5+01:00"),
            Some((1_234_567_890, 500_000_000))
        );
        assert_eq!(time("2009-02-13T18:31:30-0500"), Some((1_234_567_890, 0)));
        assert_eq!(
            time("2009-02-13T23:31:30.1234567891Z"),
            Some((1_234_567_890, 123_456_789))
        );
        assert_eq!(time("1969-12-31T23:59:59Z"), Some((-1, 0)));
        assert_eq!(time("2024-02-29T00:00:00Z"), Some((1_709_164_800, 0)));
    }

    #[test]
    fn malformed_modification_times_are_unknown() {
        for text in [
            "",
            "2009-02-13",
            "2009-02-13T23:31:30",
            "2009-02-13 23:31:30Z",
            "2009-2-13T23:31:30Z",
            "2023-02-29T00:00:00Z",
            "2009-13-01T00:00:00Z",
            "2009-02-13T24:00:00Z",
            "2009-02-13T23:31:30.Z",
            "2009-02-13T23:31:30+1:00",
            "2009-02-13T23:31:30+01",
            "+2009-02-13T23:31:30Z",
            "1234567890",
        ] {
            assert_eq!(time(text), None, "{text:?}");
        }
    }

    #[test]
    fn utc_components() {
        let time = ModificationTime::parse_rfc3339("2026-11-28T14:30:05.999Z").unwrap();
        assert_eq!(time.utc(), (2026, 11, 28, 14, 30, 5));
    }

    #[test]
    fn file_attributes_of_the_js_sdk_parse() {
        let attributes = parse_attributes(
            br#"{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,
                "BlockSizes":[1200,34],"Digests":{"SHA1":"0A4D55A8D778E5022FAB701977C5D840BBC486D0"}},
                "Media":{"Width":100,"Height":100}}"#,
        )
        .unwrap();
        assert_eq!(attributes.size, Some(ByteCount::new(1234)));
        assert_eq!(
            attributes.sha1.unwrap().to_string(),
            "0a4d55a8d778e5022fab701977c5d840bbc486d0"
        );
        assert_eq!(
            attributes.modification_time.unwrap().unix_seconds(),
            1_234_567_890
        );
    }

    #[test]
    fn unexpected_attribute_values_are_ignored_not_guessed() {
        let attributes = parse_attributes(
            br#"{"Common":{"ModificationTime":123,"Size":"1234","Digests":{"SHA1":"abc"}}}"#,
        )
        .unwrap();
        assert_eq!(attributes, Attributes::default());
        assert_eq!(
            parse_attributes(br#"{"Common":{"Size":-5}}"#).unwrap().size,
            None
        );
        assert_eq!(parse_attributes(b"{}").unwrap(), Attributes::default());
        assert_eq!(parse_attributes(b"[1]"), Err(AttributesError::NotJson));
        assert_eq!(parse_attributes(b"not json"), Err(AttributesError::NotJson));
    }

    #[test]
    fn sha1_digests_need_forty_hex_digits() {
        assert!(Sha1Digest::from_hex("da39a3ee5e6b4b0d3255bfef95601890afd80709").is_some());
        assert!(Sha1Digest::from_hex("da39a3ee5e6b4b0d3255bfef95601890afd8070").is_none());
        assert!(Sha1Digest::from_hex("da39a3ee5e6b4b0d3255bfef95601890afd8070g").is_none());
        assert!(Sha1Digest::from_hex("é9a3ee5e6b4b0d3255bfef95601890afd80709").is_none());
    }

    #[test]
    fn display_paths() {
        assert!(DisplayPath::parse("/").unwrap().is_root());
        assert_eq!(
            DisplayPath::parse("/Documents//2026/").unwrap().segments(),
            ["Documents", "2026"]
        );
        assert_eq!(
            DisplayPath::parse("/a b/Été").unwrap().to_string(),
            "/a b/Été"
        );
        assert!(matches!(
            DisplayPath::parse("Documents"),
            Err(ParseDisplayPathError::NotAbsolute(_))
        ));
        assert_eq!(
            DisplayPath::parse("/a/../b"),
            Err(ParseDisplayPathError::DotSegment)
        );
        assert_eq!(
            DisplayPath::parse("/./b"),
            Err(ParseDisplayPathError::DotSegment)
        );
    }

    #[test]
    fn the_first_signature_problem_is_reported_in_order() {
        let mut signatures = Signatures {
            node_key: Some(VerificationResult::Valid),
            name: Some(VerificationResult::Valid),
            hash_key: None,
            attributes: Some(VerificationResult::NoKey),
        };
        assert_eq!(
            signatures.first_problem(),
            Some((SignedPart::Attributes, VerificationResult::NoKey))
        );
        signatures.name = Some(VerificationResult::Invalid);
        assert_eq!(
            signatures.first_problem(),
            Some((SignedPart::Name, VerificationResult::Invalid))
        );
        assert_eq!(Signatures::default().first_problem(), None);
    }

    #[test]
    fn old_unsigned_names_are_tolerated_like_the_js_sdk() {
        assert_eq!(
            tolerate_legacy(
                VerificationResult::NotSigned,
                1_500_000_000,
                UNSIGNED_NAMES_BEFORE
            ),
            VerificationResult::Valid
        );
        assert_eq!(
            tolerate_legacy(
                VerificationResult::NotSigned,
                1_700_000_000,
                UNSIGNED_NAMES_BEFORE
            ),
            VerificationResult::NotSigned
        );
        assert_eq!(
            tolerate_legacy(
                VerificationResult::Invalid,
                1_500_000_000,
                UNSIGNED_NAMES_BEFORE
            ),
            VerificationResult::Invalid
        );
    }
}
