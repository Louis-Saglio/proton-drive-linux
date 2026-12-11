//! Drive, read side: the "My files" share, its nodes, their names and extended attributes.
//!
//! Follows the official SDKs (docs/protocol/04-nodes-and-keys.md § Key hierarchy to §
//! Extended attributes): `GET drive/v2/shares/my-files` opens the share,
//! `folders/{id}/children` gives the child IDs page by page, `POST volumes/{id}/links` their
//! metadata by batches, and every key, name and attribute is decrypted down the key chain
//! address → share → root → children.
//!
//! Two rules matter more than the rest, because a sync client acts on what it reads:
//! - a node that cannot be decrypted is returned with its error, **never omitted** (an omitted
//!   node reads as a deleted one: bug B212 of the community client);
//! - a listing is complete or it is an error: one failed page fails it all.
//!
//! Signatures are checked against the account's own authenticated keys only, and every node
//! carries whether its key chain is authenticated, from the share down ([`KeyChain`]). Reads go
//! on whatever the signatures say, and report them; a write that would encrypt to a key, or
//! hash a name with a hash key, whose chain is not authenticated is refused before any request
//! (`docs/DEVELOPER_GUIDE.md` § Talking to Proton).
//!
//! Writes. A move uses the single-node endpoint (`PUT links/{id}/move`) with the target name, so
//! that a move and a rename are one request; `move-multiple`, the C# SDK's batch route, is not a
//! v2 route. The name and the passphrase are re-encrypted for the new parent's key under their
//! original session keys. The trash and restore results are read node by node: a node the
//! response does not mention is `Unknown`, never counted as done.

use std::collections::{HashMap, HashSet};
use std::fmt;

mod download;
pub use download::{
    DeclaredCheck, DownloadError, DownloadReport, DownloadSeenError, ListedBlocksError,
    RevisionPageError,
};
mod upload;
pub use upload::{
    AbortCause, BlockCheck, CommitConfirmation, CommitReadBack, DraftCleanup, KeptReason,
    UPLOAD_BLOCK_SIZE, UnknownCommit, UploadBlockError, UploadError, UploadLinkError,
    UploadRevisionError, UploadRevisionSeenError, UploadedFile, UploadedRevision,
};

use serde::{Deserialize, Serialize};

use crate::account::{AccountKeys, AddressId, AuthenticatedPublicKey, ByteCount};
use crate::api::{
    ApiCode, ApiFailure, Method, QueryName, QueryRefused, Route, RouteRefused, SendError,
    ServerTime,
};
use crate::crypto::{
    ArmoredMessage, Compression, DecryptAndVerifyError, DecryptMessageError, DetachedSignature,
    EncryptSignedError, EncryptWithDetachedSignatureError, GenerateNodeKeyError, KeyPurpose,
    LockedPrivateKey, NameHash, NameHashKey, PublicKey, RandomnessUnavailable, SessionKeyError,
    UnlockWithEncryptedPassphraseError, UnlockedPrivateKey, VerificationResult, decrypt_and_verify,
    decrypt_message, encrypt_signed, encrypt_with_detached_signature, generate_node_key,
    is_generated_hash_key, name_hash, of_generated_secret, random_passphrase, session_key_of,
    signature_issuer, unlock_with_encrypted_passphrase,
};
use crate::ids::{LinkId, RevisionId, ShareId, VolumeId};
use crate::sandbox::{
    Ancestor, AncestryRefusal, PrecheckDestinationRefusal, PrecheckNodeRefusal, Reach, Sandbox,
    TEST_FOLDER_NAME, check_ancestry, precheck_destination, precheck_node,
};
use crate::session::{AuthenticatedClient, RequestError};

/// IDs per `POST volumes/{id}/links`: the JS SDK's batch (`nodes/apiService.ts:32`), the
/// largest an official client sends.
pub const MAX_LINKS_PER_BATCH: usize = 100;

/// A decrypted node name: valid, non-empty UTF-8, exactly the bytes the writer encrypted (no
/// normalization). Whether Linux can use it (`/`, `.`, length) is the sync engine's decision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeName(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a name cannot be empty")]
pub struct EmptyName;

impl NodeName {
    pub fn new(name: String) -> Result<Self, EmptyName> {
        if name.is_empty() {
            Err(EmptyName)
        } else {
            Ok(Self(name))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum PlaintextNameError {
    #[error("the decrypted name is not UTF-8")]
    NotUtf8,
    #[error("the decrypted name is empty")]
    Empty,
}

impl NodeName {
    fn from_plaintext(bytes: &[u8]) -> Result<Self, PlaintextNameError> {
        let text = std::str::from_utf8(bytes).map_err(|_| PlaintextNameError::NotUtf8)?;
        if text.is_empty() {
            Err(PlaintextNameError::Empty)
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

/// Why the name of a node read from the server is unreadable: kept in the node
/// ([`RemoteNode::name`]), never an error of the read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("the name cannot be decrypted: {0}")]
    Undecryptable(DecryptAndVerifyError),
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

    /// The SHA-1 of bytes pdrive hashed itself (a download, a local file).
    #[must_use]
    pub fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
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

    /// A local file's modification time; `None` outside the years 1 to 9999, which RFC 3339
    /// cannot write (the attribute is then left out, as the SDKs do for an unknown time).
    #[must_use]
    pub fn from_unix(unix_seconds: i64, nanoseconds: u32) -> Option<Self> {
        let time = Self {
            unix_seconds,
            nanoseconds,
        };
        let (year, ..) = time.utc();
        (nanoseconds < 1_000_000_000 && (1..=9999).contains(&year)).then_some(time)
    }

    /// RFC 3339 in UTC with milliseconds, the JS SDK's `toISOString()` form
    /// (`2009-02-13T23:31:30.000Z`), which every official client reads.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        let (year, month, day, hour, minute, second) = self.utc();
        format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
            self.nanoseconds / 1_000_000
        )
    }

    /// `(year, month, day, hour, minute, second)` in UTC.
    ///
    /// # Panics
    ///
    /// Never: see the `expect` below.
    #[must_use]
    pub fn utc(self) -> (i64, u32, u32, u32, u32, u32) {
        let days = self.unix_seconds.div_euclid(86_400);
        let second_of_day = self.unix_seconds.rem_euclid(86_400);
        let (year, month, day) = crate::time::civil_from_days(days);
        #[expect(
            clippy::expect_used,
            reason = "`second_of_day` is a `rem_euclid(86_400)`, so in 0..=86_399: never negative \
                      nor above `u32::MAX`"
        )]
        let second_of_day =
            u32::try_from(second_of_day).expect("a second of the day is in 0..86_400");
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
/// never replaced by the encrypted size, which differs: docs/protocol/06-upload-download.md §
/// Comparing without downloading).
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
    Undecryptable(DecryptAndVerifyError),
    #[error("they are not a JSON object")]
    NotJson,
}

/// Parses decrypted extended attributes (docs/protocol/04-nodes-and-keys.md § Extended
/// attributes), as tolerantly as the JS SDK: a field of an unexpected type is ignored, not an
/// error.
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
    Undecryptable(DecryptAndVerifyError),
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

/// Why a signature does not vouch for what it signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureFault {
    Missing,
    /// Made by one of the keys given, but over other data, at an impossible time, or malformed.
    Invalid,
    /// By none of the account's authenticated keys. `claimed`: the e-mail the server names as
    /// the signer, if any (none: an anonymous node).
    UnknownSigner {
        claimed: Option<String>,
    },
    /// By a key of one of the account's addresses that a password reset retired and nobody
    /// reactivated.
    RetiredKey,
    /// By a key of one of the account's addresses flagged compromised.
    CompromisedKey,
    /// Not by the node's own key, the only key that signs this part (a content key, a folder's
    /// hash key).
    NotByNodeKey,
    /// By one of the account's own address keys, where only the node's own key is accepted (a
    /// folder's hash key below the root): what older mobile clients wrote, refused by choice
    /// (`DEVELOPER_GUIDE` § Known limits).
    AddressKeyNotNodeKey,
    /// A valid signature over data of a shape no Proton client writes there: likely moved from
    /// other data the account signed (`VerificationResult::UnexpectedContent`).
    UnexpectedContent,
    /// The key that would be checked cannot be unlocked.
    NotChecked,
}

impl fmt::Display for SignatureFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("is missing"),
            Self::Invalid => formatter.write_str("does not verify"),
            Self::UnknownSigner {
                claimed: Some(claimed),
            } => write!(
                formatter,
                "is by none of the account's keys (it names {claimed} as signer)"
            ),
            Self::UnknownSigner { claimed: None } => {
                formatter.write_str("is by none of the account's keys (it names no signer)")
            }
            Self::RetiredKey => formatter.write_str(
                "is by a key retired by a password reset and not recovered (reactivate the \
                 previous keys in Proton's web settings)",
            ),
            Self::CompromisedKey => formatter.write_str(
                "is by a key of the account flagged compromised (in Proton's web settings)",
            ),
            Self::NotByNodeKey => formatter.write_str("is not by the node's own key"),
            Self::AddressKeyNotNodeKey => formatter.write_str(
                "is by the account's address key instead of the folder's own key (as older \
                 mobile clients signed it; pdrive accepts only the folder's key there)",
            ),
            Self::UnexpectedContent => formatter.write_str(
                "covers data that is not what a Proton client writes there (a signature taken \
                 from elsewhere?)",
            ),
            Self::NotChecked => formatter.write_str("cannot be checked (the key does not unlock)"),
        }
    }
}

/// Names what is wrong with a signature `result` (`None`: valid). `signature` (detached) tells a
/// key a password reset retired, or one flagged compromised, from an unknown one: a label only,
/// since the key ID a signature names is its writer's choice. `claimed` is the signer the server
/// names.
fn signature_fault(
    result: VerificationResult,
    signature: Option<&DetachedSignature>,
    claimed: Option<&str>,
    account: &AccountKeys,
) -> Option<SignatureFault> {
    match result {
        VerificationResult::Valid => None,
        VerificationResult::NotSigned => Some(SignatureFault::Missing),
        VerificationResult::Invalid => Some(SignatureFault::Invalid),
        VerificationResult::UnexpectedContent => Some(SignatureFault::UnexpectedContent),
        VerificationResult::NoKey => Some(match signature.and_then(signature_issuer) {
            Some(issuer) if account.is_retired_key(issuer) => SignatureFault::RetiredKey,
            Some(issuer) if account.is_compromised_key(issuer) => SignatureFault::CompromisedKey,
            _ => SignatureFault::UnknownSigner {
                claimed: claimed.map(str::to_owned),
            },
        }),
    }
}

/// What is wrong with a signature that only the node's own key makes, if anything.
fn node_key_fault(result: VerificationResult) -> Option<SignatureFault> {
    match result {
        VerificationResult::Valid => None,
        VerificationResult::NotSigned => Some(SignatureFault::Missing),
        VerificationResult::Invalid => Some(SignatureFault::Invalid),
        VerificationResult::UnexpectedContent => Some(SignatureFault::UnexpectedContent),
        VerificationResult::NoKey => Some(SignatureFault::NotByNodeKey),
    }
}

/// What a file's content key is used for, which decides who may have signed it.
///
/// A new revision encrypts new content under that key, so the key must be one the server cannot
/// know: only the file's own key vouches for it. An address key does not: it also signs every
/// revision's manifest, which for a one-block file is 32 bytes the server holds, exactly an
/// AES-256 session key, and a signature carries no context; the file key signs nothing the
/// server sees in clear.
///
/// A download only decrypts, and what it writes out is vouched for by the manifest, checked
/// before any block against the account's own keys: the manifest signs the SHA-256 of the
/// *encrypted* blocks, so a content key the server substituted cannot decrypt the account's
/// blocks, and blocks of its own would need a manifest only the account signs. There, the
/// authenticated keys of the file's own addresses are accepted too, as older clients signed the
/// content key with them (the SDKs' fallback, `nodes/cryptoService.ts:657-664`).
pub(crate) enum ContentKeyUse<'a> {
    NewRevision,
    Download {
        account: &'a AccountKeys,
        /// The node's and the active revision's signers.
        signers: [Option<&'a str>; 2],
    },
}

/// What is wrong with the signature of a file's content key, if anything:
/// `ContentKeyPacketSignature` over the raw session key, by the file's own key (whose chain the
/// caller checks), or for `ContentKeyUse::Download` also by an own address key.
fn content_key_fault(
    content_key: &crate::crypto::SessionKey,
    raw_file: Option<&RawFile>,
    file_key: &UnlockedPrivateKey,
    usage: &ContentKeyUse<'_>,
    now: ServerTime,
) -> Option<SignatureFault> {
    let signature = raw_file
        .and_then(|raw| present(raw.content_key_packet_signature.clone()))
        .map(DetachedSignature::from_armored);
    let mut keys = vec![file_key.public_key()];
    if let ContentKeyUse::Download { account, signers } = usage {
        for signer in signers {
            keys.extend(public_keys(&own_public_keys(account, *signer)));
        }
    }
    let verification = match &signature {
        None => VerificationResult::NotSigned,
        Some(signature) => crate::crypto::verify_content_key(content_key, signature, &keys, now),
    };
    match usage {
        ContentKeyUse::NewRevision => node_key_fault(verification),
        // The server names no signer for a content key: the node's signer is only an
        // assumption, and naming it would point at the wrong address.
        ContentKeyUse::Download { account, .. } => {
            signature_fault(verification, signature.as_ref(), None, account)
        }
    }
}

/// The signature a link of the key chain stands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainPart {
    /// The share's `PassphraseSignature`.
    Share,
    /// A node's `NodePassphraseSignature`: it vouches for the node's key.
    NodeKey,
    /// A folder's hash key signature: names are hashed with that key, before anything is
    /// created, renamed or moved in the folder.
    HashKey,
    /// A node's current name, whose session key a rename or a move reuses.
    Name,
}

/// The first signature on the way down from the account's own keys to a node that does not
/// vouch for the next key: why pdrive reports the node and writes nothing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenLink {
    /// The node it is about; `None` for the share.
    pub node: Option<LinkId>,
    pub part: ChainPart,
    pub fault: SignatureFault,
}

impl fmt::Display for BrokenLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let part = match self.part {
            ChainPart::Share => "the passphrase signature",
            ChainPart::NodeKey => "the key signature",
            ChainPart::HashKey => "the hash key signature",
            ChainPart::Name => "the name signature",
        };
        match &self.node {
            None => write!(formatter, "{part} of the \"My files\" share {}", self.fault),
            Some(node) => write!(formatter, "{part} of node {node} {}", self.fault),
        }
    }
}

/// Whether a key chains, signature by signature, to the account's own authenticated keys (the
/// only keys the server cannot forge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChain {
    Authenticated,
    Broken(BrokenLink),
}

impl KeyChain {
    /// `Ok` if authenticated, otherwise the first broken link.
    pub fn check(&self) -> Result<(), BrokenLink> {
        match self {
            Self::Authenticated => Ok(()),
            Self::Broken(link) => Err(link.clone()),
        }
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
    /// The server's `NameHash`; `None` for the root. Compared, byte for byte, before any write
    /// on the node: it changes with every rename and move.
    pub name_hash: Option<NameHash>,
    /// Active revision of a file; `None` for a folder or a draft.
    pub revision: Option<RevisionId>,
    pub attributes: Result<Attributes, AttributesError>,
    /// Without its key, a folder cannot be listed and a file cannot be downloaded.
    pub node_key: Result<(), NodeKeyError>,
    pub signatures: Signatures,
    /// Whether the node's key chains to the account's own keys, through its ancestors.
    pub chain: KeyChain,
    /// What is wrong with a folder's hash key signature, if anything: unlike
    /// `signatures.hash_key`, it says which key was required (the folder's own, below the root)
    /// and which the account's own key made it instead.
    pub hash_key_fault: Option<SignatureFault>,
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
    chain: KeyChain,
    /// What is wrong with the hash key's signature, if anything.
    hash_key_fault: Option<SignatureFault>,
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

    /// Whether pdrive may write in the folder: its key chain authenticated, so that nothing is
    /// encrypted to a key the server made, and its hash key signed, so that the server cannot
    /// test guessed names against the hashes. The first broken link otherwise.
    pub fn writable(&self) -> Result<(), BrokenLink> {
        self.chain.check()?;
        match &self.hash_key_fault {
            None => Ok(()),
            Some(fault) => Err(BrokenLink {
                node: Some(self.link_id.clone()),
                part: ChainPart::HashKey,
                fault: fault.clone(),
            }),
        }
    }

    fn as_parent(&self) -> ParentKey<'_> {
        ParentKey {
            key: &self.key,
            chain: &self.chain,
            kind: ParentKind::Folder,
        }
    }
}

/// The key a node is decrypted with (its parent folder's, or the share's for the root), and
/// whether that key is authenticated.
#[derive(Clone, Copy)]
struct ParentKey<'a> {
    key: &'a UnlockedPrivateKey,
    chain: &'a KeyChain,
    kind: ParentKind,
}

/// What a node's parent key is: a folder's, or the share's (the node is the root).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentKind {
    Folder,
    Share,
}

/// A file as a caller last saw it: where, and with which active revision. A download or a new
/// revision rechecks all three against a fresh read before anything else, so that a caller
/// (the sync) needs not keep every file's decrypted node to name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeenFile<'s> {
    pub link_id: &'s LinkId,
    pub parent: &'s LinkId,
    pub revision: &'s RevisionId,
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
    /// The address the share belongs to: its primary key signs everything written in "My
    /// files" (docs/protocol/04-nodes-and-keys.md § Signing address).
    share_address_id: AddressId,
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

// ----- Wire format (`driveTypes.ts:4591-4757`, 04-nodes-and-keys.md § Loading nodes) -----

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawLinkDetails {
    link: RawLink,
    #[serde(default)]
    folder: Option<RawFolder>,
    #[serde(default)]
    file: Option<RawFile>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawLink {
    #[serde(rename = "LinkID")]
    link_id: LinkId,
    #[serde(rename = "Type")]
    kind: i64,
    #[serde(rename = "ParentLinkID", default)]
    parent_link_id: Option<LinkId>,
    state: i64,
    name: String,
    /// Absent (or empty) for the root of a share.
    #[serde(default)]
    name_hash: Option<String>,
    node_key: String,
    node_passphrase: String,
    #[serde(default)]
    node_passphrase_signature: Option<String>,
    #[serde(default)]
    signature_email: Option<String>,
    #[serde(default)]
    name_signature_email: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFolder {
    #[serde(default)]
    node_hash_key: Option<String>,
    #[serde(rename = "XAttr", default)]
    xattr: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFile {
    #[serde(default)]
    active_revision: Option<RawRevision>,
    /// Base64 of the key packets that carry the content's session key, encrypted to the file's own
    /// key; the same for every revision (docs/protocol/06-upload-download.md § Who encrypts and
    /// signs what).
    #[serde(default)]
    content_key_packet: Option<String>,
    #[serde(default)]
    content_key_packet_signature: Option<String>,
}

#[derive(Clone, Deserialize)]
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

/// The authenticated keys of one of the account's own addresses
/// ([`crate::account::UnlockedAddress::verification_keys`]): the only keys a signature by an
/// address is checked against. Another person's address, or none (an anonymous node), gives
/// none: the signature then reads `NoKey`.
fn own_public_keys<'a>(
    account: &'a AccountKeys,
    email: Option<&str>,
) -> Vec<&'a AuthenticatedPublicKey> {
    let Some(email) = email else {
        return Vec::new();
    };
    account
        .addresses()
        .iter()
        .filter(|address| address.email().as_str().eq_ignore_ascii_case(email))
        .flat_map(crate::account::UnlockedAddress::verification_keys)
        .collect()
}

fn public_keys<'a>(keys: &[&'a AuthenticatedPublicKey]) -> Vec<&'a PublicKey> {
    keys.iter().map(|key| key.public_key()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(transparent)]
pub struct DecodeNodeError(#[from] UnexpectedLink);

/// Decrypts one node with its parent's key (sequence S-NODE, docs/protocol/04-nodes-and-keys.md §
/// S-NODE: decrypting a node). Cryptographic failures are recorded in the node; only a structurally
/// impossible link is an error.
fn decode_node(
    raw: RawLinkDetails,
    parent: ParentKey<'_>,
    account: &AccountKeys,
    now: ServerTime,
) -> Result<ListedNode, DecodeNodeError> {
    let (listed, _) = decode_node_keeping_file_key(raw, parent, account, now)?;
    Ok(listed)
}

/// A link whose kind or state, as sent in clear, contradicts the API's own rules: the response
/// is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClassifyLinkError {
    #[error("node {link_id} has type {kind}, which pdrive does not know (or no details for it)")]
    Kind { link_id: LinkId, kind: i64 },
    #[error("node {link_id} is in state {state}, which pdrive does not know")]
    State { link_id: LinkId, state: i64 },
    #[error("node {link_id} is a draft (state 0) and yet has an active revision")]
    DraftWithRevision { link_id: LinkId },
}

/// Kind and state of a link as the server sends them in clear: the one reading of them, by the
/// listing as by every write that checks a node first (the deletion of a draft above all).
///
/// A draft is an upload not committed yet: a file without an active revision, whatever its
/// `State` says (the JS SDK's rule, `nodes/apiService.ts:787-791`), and any node in `State` 0
/// (the C# SDK's, `DtoToMetadataConverter.cs:87-97`). The two SDKs agree on every sound link;
/// where they would not, a file in `State` 0 with an active revision, the link is refused
/// rather than called a draft, which only a deletion for good follows.
fn classify_link(raw: &RawLinkDetails) -> Result<(NodeKind, NodeState), ClassifyLinkError> {
    let link_id = || raw.link.link_id.clone();
    let kind = match (raw.link.kind, &raw.folder, &raw.file) {
        (1, Some(_), _) => NodeKind::Folder,
        (2, _, Some(_)) => NodeKind::File,
        (kind, ..) => {
            return Err(ClassifyLinkError::Kind {
                link_id: link_id(),
                kind,
            });
        }
    };
    let committed = raw
        .file
        .as_ref()
        .and_then(|file| file.active_revision.as_ref())
        .is_some();
    match (kind, raw.link.state, committed) {
        (NodeKind::File, 0, true) => {
            Err(ClassifyLinkError::DraftWithRevision { link_id: link_id() })
        }
        (NodeKind::File, 0..=2, false) | (NodeKind::Folder, 0, _) => Ok((kind, NodeState::Draft)),
        (_, 1, _) => Ok((kind, NodeState::Active)),
        (_, 2, _) => Ok((kind, NodeState::Trashed)),
        (_, state, _) => Err(ClassifyLinkError::State {
            link_id: link_id(),
            state,
        }),
    }
}

/// A link whose shape contradicts the API's own rules: the response is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(transparent)]
pub struct UnexpectedLink(#[from] ClassifyLinkError);

/// [`decode_node`], and for a file whose key unlocked, that key: what opens its content. Kept
/// only by the download and the new revision, which decode the file afresh just before reading
/// it.
///
/// Every signature by an address is checked against the authenticated keys of the account's
/// own address it names, and only those (unlike the SDKs, which fall back to the parent's or the
/// node's own key for an anonymous node, and tolerate unsigned names and hash keys on nodes the
/// server dates from before 2021): an anonymous signer, another user, a planted or retired key
/// all read `NoKey`. The node's key is authenticated if its parent's is and its passphrase
/// signature is valid.
fn decode_node_keeping_file_key(
    raw: RawLinkDetails,
    parent: ParentKey<'_>,
    account: &AccountKeys,
    now: ServerTime,
) -> Result<(ListedNode, Option<UnlockedPrivateKey>), UnexpectedLink> {
    let (kind, state) = classify_link(&raw)?;
    let RawLinkDetails { link, folder, file } = raw;
    let (folder, revision) = match kind {
        NodeKind::Folder => (folder, None),
        NodeKind::File => (None, file.and_then(|file| file.active_revision)),
    };
    let signature_email = present(link.signature_email);
    let name_signature_email = present(link.name_signature_email);
    let signer_keys = public_keys(&own_public_keys(account, signature_email.as_deref()));
    let name_keys = public_keys(&own_public_keys(account, name_signature_email.as_deref()));
    let mut signatures = Signatures::default();

    let passphrase_signature =
        present(link.node_passphrase_signature).map(DetachedSignature::from_armored);
    let unlocked = unlock_with_encrypted_passphrase(
        &LockedPrivateKey::from_armored(link.node_key),
        &ArmoredMessage::from_armored(link.node_passphrase),
        passphrase_signature.as_ref(),
        &[parent.key],
        &signer_keys,
        now,
    );
    let (node_key, key_fault) = match unlocked {
        Ok((key, verification)) => {
            signatures.node_key = Some(verification);
            (
                Ok(key),
                signature_fault(
                    verification,
                    passphrase_signature.as_ref(),
                    signature_email.as_deref(),
                    account,
                ),
            )
        }
        Err(error) => (
            Err(NodeKeyError::Unlock(error)),
            Some(SignatureFault::NotChecked),
        ),
    };
    let chain = match (parent.chain, key_fault) {
        (KeyChain::Broken(link), _) => KeyChain::Broken(link.clone()),
        (KeyChain::Authenticated, None) => KeyChain::Authenticated,
        (KeyChain::Authenticated, Some(fault)) => KeyChain::Broken(BrokenLink {
            node: Some(link.link_id.clone()),
            part: ChainPart::NodeKey,
            fault,
        }),
    };

    let name = match decrypt_and_verify(
        &ArmoredMessage::from_armored(link.name),
        &[parent.key],
        &name_keys,
        now,
    ) {
        Ok((plaintext, verification)) => {
            signatures.name = Some(verification);
            NodeName::from_plaintext(plaintext.expose()).map_err(|error| match error {
                PlaintextNameError::NotUtf8 => NameError::NotUtf8,
                PlaintextNameError::Empty => NameError::Empty,
            })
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
            let verification_keys =
                public_keys(&own_public_keys(account, attributes_signer.as_deref()));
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

    // Whether a hash key the folder's key did not sign was signed by the account's own address
    // key instead: only to name the refusal, never to accept it.
    let mut hash_key_by_address_key = false;
    let hash_key = match (&folder, &node_key) {
        (None, _) => None,
        (Some(_), Err(_)) => Some(Err(HashKeyError::NodeKeyUnavailable)),
        (Some(folder), Ok(key)) => Some(match present(folder.node_hash_key.clone()) {
            None => Err(HashKeyError::Missing),
            Some(armored) => {
                // The node key signs it (both SDKs); the address key only at the root of a
                // volume the C# SDK created (`VolumeOperations.cs:228-260`). Nowhere else is an
                // address key accepted: it also signs manifests, 32 bytes the server holds, the
                // very shape of a C# hash key. Older mobile clients signed every folder's hash
                // key with it (`driveCrypto.ts:524-529`): such folders get nothing created in
                // them, a deliberate choice (DEVELOPER_GUIDE § Known limits). The node key vouches
                // for nothing unless its own chain holds, which `UnlockedFolder::writable` checks
                // first.
                let mut verification_keys = vec![key.public_key()];
                if parent.kind == ParentKind::Share {
                    verification_keys.extend(signer_keys.iter().copied());
                }
                match decrypt_and_verify(
                    &ArmoredMessage::from_armored(armored.clone()),
                    &[key],
                    &verification_keys,
                    now,
                ) {
                    Ok((plaintext, verification)) => {
                        hash_key_by_address_key = parent.kind == ParentKind::Folder
                            && verification == VerificationResult::NoKey
                            && decrypt_and_verify(
                                &ArmoredMessage::from_armored(armored),
                                &[key],
                                &signer_keys,
                                now,
                            )
                            .is_ok_and(|(_, by_address)| by_address == VerificationResult::Valid);
                        signatures.hash_key = Some(of_generated_secret(
                            verification,
                            plaintext.expose(),
                            is_generated_hash_key,
                        ));
                        Ok(NameHashKey::from_plaintext(plaintext))
                    }
                    Err(error) => Err(HashKeyError::Undecryptable(error)),
                }
            }
        }),
    };
    let hash_key_fault = signatures
        .hash_key
        .and_then(|verification| match parent.kind {
            ParentKind::Folder if hash_key_by_address_key => {
                Some(SignatureFault::AddressKeyNotNodeKey)
            }
            ParentKind::Folder => node_key_fault(verification),
            ParentKind::Share => {
                signature_fault(verification, None, signature_email.as_deref(), account)
            }
        });

    let (node_key_status, folder, file_key) = match (node_key, hash_key) {
        (Ok(key), Some(hash_key)) => (
            Ok(()),
            Some(UnlockedFolder {
                link_id: link.link_id.clone(),
                key,
                hash_key,
                chain: chain.clone(),
                hash_key_fault: hash_key_fault.clone(),
            }),
            None,
        ),
        // Only a folder has a hash key: this is a file.
        (Ok(key), None) => (Ok(()), None, Some(key)),
        (Err(error), _) => (Err(error), None, None),
    };
    Ok((
        ListedNode {
            node: RemoteNode {
                link_id: link.link_id,
                parent: link.parent_link_id,
                kind,
                state,
                name,
                name_hash: present(link.name_hash).map(NameHash::from_server),
                revision: revision.map(|revision| revision.revision_id),
                attributes,
                node_key: node_key_status,
                signatures,
                chain,
                hash_key_fault,
            },
            folder,
        },
        file_key,
    ))
}

// ----- Bootstrap (04-nodes-and-keys.md § S-BOOT: "My files") -----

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
    address_id: AddressId,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenMyFilesError {
    // Creating a volume could re-activate a locked one with a new, empty root
    // (docs/protocol/04-nodes-and-keys.md § Password reset): never done on our own. 2501 does
    // not say which of the two cases it is.
    #[error(
        "this Proton account has no active Drive volume: if Proton Drive was never opened, open \
         it once on the web to create it; if the password was reset, Proton Drive is locked: \
         recover your previous keys in Proton's web settings, then restore your files"
    )]
    NoDriveVolume,
    /// No active key of the share's address decrypts the share's passphrase: what a password
    /// reset leaves until the previous keys are reactivated.
    #[error(
        "Proton Drive is locked after a password reset: recover your previous keys in Proton's \
         web settings, then restore your files"
    )]
    DriveLocked,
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
    RootLink(DecodeNodeError),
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
        .find(|address| *address.id() == share.address_id)
        .ok_or(OpenMyFilesError::UnknownShareAddress)?;
    let decryption_keys: Vec<&UnlockedPrivateKey> = address
        .keys()
        .iter()
        .map(crate::account::UnlockedAddressKey::key)
        .collect();
    let passphrase_signature =
        present(share.passphrase_signature).map(DetachedSignature::from_armored);
    let (share_key, share_signature) = unlock_with_encrypted_passphrase(
        &LockedPrivateKey::from_armored(share.key),
        &ArmoredMessage::from_armored(share.passphrase),
        passphrase_signature.as_ref(),
        &decryption_keys,
        &public_keys(&own_public_keys(account, Some(&share.creator_email))),
        now,
    )
    .map_err(|error| match error {
        // A reset leaves the address's previous keys inactive: only then is a passphrase none of
        // its keys opens the reset's doing, and not a key that failed or a garbled passphrase.
        UnlockWithEncryptedPassphraseError::Passphrase(_) if address.has_retired_keys() => {
            OpenMyFilesError::DriveLocked
        }
        other @ (UnlockWithEncryptedPassphraseError::Passphrase(_)
        | UnlockWithEncryptedPassphraseError::PassphraseNotText
        | UnlockWithEncryptedPassphraseError::Key(_)) => OpenMyFilesError::ShareKey(other),
    })?;
    let share_chain = match signature_fault(
        share_signature,
        passphrase_signature.as_ref(),
        Some(&share.creator_email),
        account,
    ) {
        None => KeyChain::Authenticated,
        Some(fault) => KeyChain::Broken(BrokenLink {
            node: None,
            part: ChainPart::Share,
            fault,
        }),
    };
    if response.link.link.parent_link_id.is_some() {
        return Err(OpenMyFilesError::RootNotAFolder);
    }
    let root = decode_node(
        response.link,
        ParentKey {
            key: &share_key,
            chain: &share_chain,
            kind: ParentKind::Share,
        },
        account,
        now,
    )
    .map_err(OpenMyFilesError::RootLink)?;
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
        share_address_id: share.address_id,
        share_signature,
        root_node: node,
        root,
    })
}

// ----- Listing (04-nodes-and-keys.md § Reading) -----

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
pub enum ListChildrenError {
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Query(QueryRefused),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from folders/{{id}}/children (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("the listing of folder {folder} came back to a page already seen; incomplete")]
    PaginationLoop { folder: LinkId },
    #[error("the listing of folder {folder} announced more pages without saying where; incomplete")]
    PaginationWithoutAnchor { folder: LinkId },
}

/// The IDs of every child of `folder` (`GET …/folders/{id}/children`, every page), in the order of
/// the listing, nothing decrypted: what examining a folder needs (the remote mirror compares it
/// with its own copy: `crates/pdrive/src/sync/remote_mirror.rs`). All or nothing: a page that fails
/// fails the listing. Needs no key.
pub fn list_children(
    client: &AuthenticatedClient,
    volume: &VolumeId,
    folder: &LinkId,
) -> Result<Vec<LinkId>, ListChildrenError> {
    let children = Route::new(
        Method::Get,
        &format!("drive/v2/volumes/{volume}/folders/{folder}/children"),
    )
    .map_err(ListChildrenError::Route)?;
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
                .map_err(ListChildrenError::Query)?,
        };
        let body = client
            .request(&route, None)
            .map_err(ListChildrenError::Request)?;
        let page: ChildrenPage =
            serde_json::from_slice(&body).map_err(|error| ListChildrenError::Unexpected {
                line: error.line(),
                column: error.column(),
            })?;
        for id in page.link_ids {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
        match (page.more, page.anchor_id) {
            (false, _) => return Ok(ids),
            (true, None) => {
                return Err(ListChildrenError::PaginationWithoutAnchor {
                    folder: folder.clone(),
                });
            }
            (true, Some(next)) => {
                if !anchors.insert(next.clone()) {
                    return Err(ListChildrenError::PaginationLoop {
                        folder: folder.clone(),
                    });
                }
                anchor = Some(next);
            }
        }
    }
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
    Link(DecodeNodeError),
}

/// Every child of `folder`, decrypted, in the order of the listing (which the API does not
/// define). All or nothing: if any page or batch fails, so does the listing.
///
/// # Panics
///
/// Never: see the `expect` below.
pub fn list_folder(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &MyFiles,
    folder: &UnlockedFolder,
) -> Result<Vec<ListedNode>, ListFolderError> {
    let volume = &my_files.volume;
    let ids = list_children(client, volume, &folder.link_id).map_err(|error| match error {
        ListChildrenError::Request(error) => ListFolderError::Request(error),
        ListChildrenError::Route(error) => ListFolderError::Route(error),
        ListChildrenError::Query(error) => ListFolderError::Query(error),
        ListChildrenError::Unexpected { line, column } => ListFolderError::Unexpected {
            route: "folders/{id}/children",
            line,
            column,
        },
        ListChildrenError::PaginationLoop { folder } => ListFolderError::PaginationLoop { folder },
        ListChildrenError::PaginationWithoutAnchor { folder } => {
            ListFolderError::PaginationWithoutAnchor { folder }
        }
    })?;
    let now = client
        .api()
        .server_time()
        .ok_or(ListFolderError::NoServerTime)?;
    let links = Route::new(Method::Post, &format!("drive/v2/volumes/{volume}/links"))
        .map_err(ListFolderError::Route)?;
    let mut nodes = Vec::with_capacity(ids.len());
    for batch in ids.chunks(MAX_LINKS_PER_BATCH) {
        #[expect(
            clippy::expect_used,
            reason = "`LinksRequest` derives `Serialize` over a list of `LinkId`s, which serialize \
                      as strings; serde_json only fails on a failing writer (a `Vec` never \
                      fails), a map with non-string keys or a failing custom `Serialize`, none \
                      of which it has"
        )]
        let request = serde_json::to_vec(&LinksRequest { link_ids: batch })
            .expect("a list of strings always serializes");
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
            // An absent node is how the API says "does not exist"
            // (docs/protocol/04-nodes-and-keys.md § Loading nodes in batches): it may have been
            // deleted after the listing. Reading it as absent would be a guess.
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
            nodes.push(
                decode_node(raw, folder.as_parent(), account, now)
                    .map_err(ListFolderError::Link)?,
            );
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

    /// The folder that holds the path's last segment, and that segment; `None` for the root.
    #[must_use]
    pub fn split_last(&self) -> Option<(DisplayPath, &str)> {
        let (last, parent) = self.0.split_last()?;
        Some((DisplayPath(parent.to_vec()), last.as_str()))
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

// ----- Writes (docs/protocol/05-metadata-writes.md) -----

/// Largest batch of `trash_multiple` and `restore_multiple`: the JS SDK's
/// (`nodes/apiService.ts:921`).
pub const MAX_NODES_PER_BATCH: usize = 100;

/// Deepest chain of ancestors the sandbox guard follows. Far beyond any real tree: a longer one
/// is a loop or a broken answer, and then nothing is written.
const MAX_ANCESTRY_DEPTH: usize = 256;

/// A name pdrive is about to write. Stricter than the SDKs (non-empty, at most 255 UTF-16 units,
/// docs/protocol/04-nodes-and-keys.md § Validation): what Linux can hold, at most 255 bytes of
/// UTF-8, no `/` nor NUL, neither `.` nor `..`. pdrive never creates remotely a name it could not
/// apply locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewName(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidNewName {
    #[error("a name cannot be empty")]
    Empty,
    #[error("a name is at most 255 bytes long (this one is {0})")]
    TooLong(usize),
    #[error("a name cannot contain `/` or a NUL character")]
    ForbiddenCharacter,
    #[error("`.` and `..` cannot be names")]
    DotOrDotDot,
}

impl NewName {
    pub fn new(name: String) -> Result<Self, InvalidNewName> {
        if name.is_empty() {
            Err(InvalidNewName::Empty)
        } else if name.len() > 255 {
            Err(InvalidNewName::TooLong(name.len()))
        } else if name.contains(['/', '\0']) {
            Err(InvalidNewName::ForbiddenCharacter)
        } else if name == "." || name == ".." {
            Err(InvalidNewName::DotOrDotDot)
        } else {
            Ok(Self(name))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NewName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadLinksError {
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Route(RouteRefused),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from volumes/{{id}}/links (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("Proton returned node {link_id}, which was not asked for")]
    Unrequested { link_id: LinkId },
}

/// The current metadata of `ids`, by ID, nothing decrypted. A node the server leaves out does
/// not exist (any more): it is absent from the map, and each caller decides what that means.
fn read_links(
    client: &AuthenticatedClient,
    volume: &VolumeId,
    ids: &[LinkId],
) -> Result<HashMap<LinkId, RawLinkDetails>, ReadLinksError> {
    let route = Route::new(Method::Post, &format!("drive/v2/volumes/{volume}/links"))
        .map_err(ReadLinksError::Route)?;
    let mut found = HashMap::new();
    for batch in ids.chunks(MAX_LINKS_PER_BATCH) {
        #[expect(
            clippy::expect_used,
            reason = "`LinksRequest` derives `Serialize` over a list of `LinkId`s, which serialize \
                      as strings; serde_json only fails on a failing writer (a `Vec` never \
                      fails), a map with non-string keys or a failing custom `Serialize`, none \
                      of which it has"
        )]
        let request = serde_json::to_vec(&LinksRequest { link_ids: batch })
            .expect("a list of strings always serializes");
        let body = client
            .request(&route, Some(&request))
            .map_err(ReadLinksError::Request)?;
        let response: LinksResponse =
            serde_json::from_slice(&body).map_err(|error| ReadLinksError::Unexpected {
                line: error.line(),
                column: error.column(),
            })?;
        for raw in response.links {
            if !batch.contains(&raw.link.link_id) {
                return Err(ReadLinksError::Unrequested {
                    link_id: raw.link.link_id,
                });
            }
            found.insert(raw.link.link_id.clone(), raw);
        }
    }
    Ok(found)
}

/// Where a node is and whether it is active, as the server says now: what a sync client needs
/// about a node it no longer finds in its folder's listing (in the trash, or
/// below a node in the trash, or gone). Nothing decrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkState {
    /// `None` for the root of a share.
    pub parent: Option<LinkId>,
    pub state: NodeState,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadLinkStatesError {
    #[error(transparent)]
    Read(ReadLinksError),
    #[error(transparent)]
    Link(ClassifyLinkError),
}

/// [`LinkState`] of each of `ids`, by batches of [`MAX_LINKS_PER_BATCH`]; a node the server
/// leaves out does not exist (any more) and is absent from the map. Read-only, allowed anywhere
/// in the volume like a listing (no sandbox: nothing is written, nothing decrypted).
pub fn read_link_states(
    client: &AuthenticatedClient,
    my_files: &MyFiles,
    ids: &[LinkId],
) -> Result<HashMap<LinkId, LinkState>, ReadLinkStatesError> {
    let raw = read_links(client, &my_files.volume, ids).map_err(ReadLinkStatesError::Read)?;
    raw.into_iter()
        .map(|(link_id, raw)| {
            let (_, state) = classify_link(&raw).map_err(ReadLinkStatesError::Link)?;
            Ok((
                link_id,
                LinkState {
                    parent: raw.link.parent_link_id,
                    state,
                },
            ))
        })
        .collect()
}

/// What the server sends in clear about a node whose parent's key was not at hand: where it is
/// and what it is, not its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedNode {
    /// `None` for the root of a share.
    pub parent: Option<LinkId>,
    pub kind: NodeKind,
    pub state: NodeState,
    /// Active revision of a file.
    pub revision: Option<RevisionId>,
}

/// A node read by ID.
#[derive(Debug)]
pub enum NodeRead {
    /// Decrypted with its parent's key, each failure recorded in the node.
    Decoded(Box<ListedNode>),
    /// Its parent's key was not given: nothing decrypted.
    Locked(LockedNode),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadNodesError {
    #[error(transparent)]
    Read(ReadLinksError),
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error(transparent)]
    State(ClassifyLinkError),
    #[error(transparent)]
    Link(DecodeNodeError),
}

/// Each of `ids` as the server has it now (`POST …/links`, by batches), decrypted when
/// `parent_folder` gives the unlocked key of its parent, otherwise only read: the caller decides
/// which folders it decrypts under (pdrive: the synced folder alone). A node the server leaves
/// out does not exist (any more) or is no longer visible: it is absent from the map.
pub fn read_nodes<'k>(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &MyFiles,
    ids: &[LinkId],
    parent_folder: &dyn Fn(&LinkId) -> Option<&'k UnlockedFolder>,
) -> Result<HashMap<LinkId, NodeRead>, ReadNodesError> {
    let raw = read_links(client, &my_files.volume, ids).map_err(ReadNodesError::Read)?;
    let now = client
        .api()
        .server_time()
        .ok_or(ReadNodesError::NoServerTime)?;
    raw.into_iter()
        .map(|(link_id, raw)| {
            let (kind, state) = classify_link(&raw).map_err(ReadNodesError::State)?;
            let read = match raw.link.parent_link_id.as_ref().and_then(parent_folder) {
                Some(folder) => NodeRead::Decoded(Box::new(
                    decode_node(raw, folder.as_parent(), account, now)
                        .map_err(ReadNodesError::Link)?,
                )),
                None => NodeRead::Locked(LockedNode {
                    parent: raw.link.parent_link_id,
                    kind,
                    state,
                    revision: raw
                        .file
                        .and_then(|file| file.active_revision)
                        .map(|revision| revision.revision_id),
                }),
            };
            Ok((link_id, read))
        })
        .collect()
}

fn ancestor_of(raw: &RawLinkDetails) -> Ancestor {
    Ancestor {
        link_id: raw.link.link_id.clone(),
        parent: raw.link.parent_link_id.clone(),
        is_active_folder: classify_link(raw) == Ok((NodeKind::Folder, NodeState::Active)),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CheckSandboxError {
    #[error(transparent)]
    Refused(AncestryRefusal),
    #[error("cannot read the ancestors of the node to check the sandbox: {0}")]
    Read(ReadLinksError),
}

/// The second step of the guard (`sandbox.rs`): follows each target's `ParentLinkID`s, as the
/// server gives them now, up to the root, then applies [`check_ancestry`]. `known` holds the
/// nodes already re-read for the write itself, so that only their ancestors cost requests, one
/// batch per level. Nothing is read when the sandbox is `Unrestricted`.
fn check_sandbox(
    client: &AuthenticatedClient,
    my_files: &MyFiles,
    sandbox: &Sandbox,
    known: &HashMap<LinkId, RawLinkDetails>,
    targets: &[(&LinkId, Reach)],
) -> Result<(), CheckSandboxError> {
    if *sandbox == Sandbox::Unrestricted {
        return Ok(());
    }
    let mut ancestors: HashMap<LinkId, Ancestor> = known
        .values()
        .map(|raw| (raw.link.link_id.clone(), ancestor_of(raw)))
        .collect();
    // The root was read at bootstrap; it never moves.
    ancestors.insert(
        my_files.root.link_id.clone(),
        Ancestor {
            link_id: my_files.root.link_id.clone(),
            parent: None,
            is_active_folder: my_files.root_node.state == NodeState::Active,
        },
    );
    let mut absent: HashSet<LinkId> = HashSet::new();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        // The first unknown ID on each chain.
        let mut wanted: Vec<LinkId> = Vec::new();
        for (target, _) in targets {
            let mut current = Some((*target).clone());
            let mut steps = 0;
            while let Some(id) = current.take() {
                if absent.contains(&id) || steps > MAX_ANCESTRY_DEPTH {
                    break;
                }
                if let Some(ancestor) = ancestors.get(&id) {
                    current.clone_from(&ancestor.parent);
                    steps += 1;
                } else {
                    if !wanted.contains(&id) {
                        wanted.push(id);
                    }
                    break;
                }
            }
        }
        if wanted.is_empty() {
            break;
        }
        let read =
            read_links(client, &my_files.volume, &wanted).map_err(CheckSandboxError::Read)?;
        for id in wanted {
            match read.get(&id) {
                Some(raw) => {
                    ancestors.insert(id, ancestor_of(raw));
                }
                None => {
                    absent.insert(id);
                }
            }
        }
    }
    for (target, reach) in targets {
        let mut chain: Vec<Ancestor> = Vec::new();
        let mut current = Some((*target).clone());
        while let Some(id) = current.take() {
            let Some(ancestor) = ancestors.get(&id) else {
                break;
            };
            // A loop: the chain never ends at a root, which `check_ancestry` refuses.
            if chain.len() > MAX_ANCESTRY_DEPTH {
                break;
            }
            current.clone_from(&ancestor.parent);
            chain.push(ancestor.clone());
        }
        check_ancestry(sandbox, &my_files.root.link_id, &chain, *reach)
            .map_err(CheckSandboxError::Refused)?;
    }
    Ok(())
}

/// What must still hold on the server for a write to go ahead on the node the caller saw
/// a difference is not an error to work around but a sign that the caller's view is stale
/// (see `docs/DEVELOPER_GUIDE.md` § Executing an action safely).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expectation {
    /// Same kind, state, parent and name (by `NameHash`): renames, moves, restores.
    Placement,
    /// Also the same active revision: before a trash, so that content edited elsewhere is never
    /// trashed on a stale view.
    PlacementAndContent,
}

fn is_as_expected(expected: &RemoteNode, raw: &RawLinkDetails, expectation: Expectation) -> bool {
    let revision = raw
        .file
        .as_ref()
        .and_then(|file| file.active_revision.as_ref())
        .map(|revision| &revision.revision_id);
    let name_hash = present(raw.link.name_hash.clone()).map(NameHash::from_server);
    // A link that cannot be classified is not the node the caller saw.
    let placed = classify_link(raw) == Ok((expected.kind, expected.state))
        && raw.link.parent_link_id == expected.parent
        && name_hash == expected.name_hash;
    match expectation {
        Expectation::Placement => placed,
        Expectation::PlacementAndContent => placed && revision == expected.revision.as_ref(),
    }
}

/// Whether the current name of a node, as just read, is one an own key signed: a rename or a
/// move encrypts the new name under the session key of this one, which a name the server made
/// would let it read. The signature alone does not tell: the server may wrap a detached
/// signature over other data the account signed into a message of its own. So the name must
/// also be one Linux can hold and the very name the caller saw (`seen`), which rules out the
/// binary data the account signs (manifests); see `DEVELOPER_GUIDE` § Known limits for text.
fn authenticated_name(
    current: &RawLinkDetails,
    seen: &RemoteNode,
    parent: &UnlockedFolder,
    account: &AccountKeys,
    now: ServerTime,
) -> Result<(), BrokenLink> {
    let claimed = present(current.link.name_signature_email.clone());
    let keys = public_keys(&own_public_keys(account, claimed.as_deref()));
    let fault = match decrypt_and_verify(
        &ArmoredMessage::from_armored(current.link.name.clone()),
        &[&parent.key],
        &keys,
        now,
    ) {
        Ok((plaintext, verification)) => {
            let is_seen_name = |plaintext: &[u8]| {
                std::str::from_utf8(plaintext).is_ok_and(|text| {
                    NewName::new(text.to_owned()).is_ok()
                        && seen.name.as_ref().is_ok_and(|name| name.as_str() == text)
                })
            };
            signature_fault(
                match verification {
                    VerificationResult::Valid if !is_seen_name(plaintext.expose()) => {
                        VerificationResult::UnexpectedContent
                    }
                    other @ (VerificationResult::Valid
                    | VerificationResult::Invalid
                    | VerificationResult::NotSigned
                    | VerificationResult::NoKey
                    | VerificationResult::UnexpectedContent) => other,
                },
                None,
                claimed.as_deref(),
                account,
            )
        }
        Err(_) => Some(SignatureFault::Invalid),
    };
    match fault {
        None => Ok(()),
        Some(fault) => Err(BrokenLink {
            node: Some(current.link.link_id.clone()),
            part: ChainPart::Name,
            fault,
        }),
    }
}

/// The address key that signs what pdrive writes in "My files", and its e-mail.
struct ShareSigner<'a> {
    email: &'a str,
    key: &'a UnlockedPrivateKey,
}

fn share_signer<'a>(account: &'a AccountKeys, my_files: &MyFiles) -> Option<ShareSigner<'a>> {
    let address = account
        .addresses()
        .iter()
        .find(|address| *address.id() == my_files.share_address_id)?;
    Some(ShareSigner {
        email: address.email().as_str(),
        key: address.primary_key()?.key(),
    })
}

/// The API failure inside a request error, if the server answered one.
fn api_failure(error: &RequestError) -> Option<&ApiFailure> {
    match error {
        RequestError::Send(SendError::Api { failure, .. }) => Some(failure),
        RequestError::SessionExpired
        | RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_)
        | RequestError::Send(_) => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CreatedFolder {
    folder: CreatedFolderId,
}

#[derive(Deserialize)]
struct CreatedFolderId {
    #[serde(rename = "ID")]
    id: LinkId,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadBackError {
    #[error(transparent)]
    Link(DecodeNodeError),
    #[error("its name: {0}")]
    Name(NameError),
    #[error("its key: {0}")]
    NodeKey(NodeKeyError),
    #[error("its extended attributes: {0}")]
    Attributes(AttributesError),
    #[error("it does not decode as a folder")]
    NotAFolder,
}

/// What must decode back from a node pdrive has just written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadBack {
    Name,
    NameAndKey,
    /// Everything, and as a folder.
    Folder,
}

/// The node a write produced, decoded from what pdrive sent by the same code as any listed
/// node: what a write returns has been decrypted and verified, not assumed.
fn read_back(
    decoded: Result<ListedNode, DecodeNodeError>,
    needs: ReadBack,
) -> Result<ListedNode, ReadBackError> {
    let listed = decoded.map_err(ReadBackError::Link)?;
    if let Err(error) = &listed.node.name {
        return Err(ReadBackError::Name(error.clone()));
    }
    if needs != ReadBack::Name
        && let Err(error) = &listed.node.node_key
    {
        return Err(ReadBackError::NodeKey(error.clone()));
    }
    if needs == ReadBack::Folder {
        if let Err(error) = &listed.node.attributes {
            return Err(ReadBackError::Attributes(error.clone()));
        }
        if listed.folder.is_none() {
            return Err(ReadBackError::NotAFolder);
        }
    }
    Ok(listed)
}

#[derive(Debug, thiserror::Error)]
pub enum CreateFolderInError {
    #[error("nothing is created in a folder whose key chain is not authenticated: {0}")]
    Unauthenticated(BrokenLink),
    #[error("nothing can be created in this folder: {0}")]
    ParentHashKey(HashKeyError),
    #[error("Proton's clock is unknown (no readable Date header): keys cannot be dated")]
    NoServerTime,
    #[error("the address of \"My files\" has no unlocked primary key to sign with")]
    NoSigningKey,
    #[error(transparent)]
    NodeKey(GenerateNodeKeyError),
    #[error(transparent)]
    Randomness(RandomnessUnavailable),
    #[error("cannot encrypt the new folder's passphrase: {0}")]
    Passphrase(EncryptWithDetachedSignatureError),
    #[error("cannot encrypt the new folder's name: {0}")]
    Name(EncryptSignedError),
    #[error("cannot encrypt the new folder's hash key: {0}")]
    HashKey(EncryptSignedError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error("a file or folder with this name already exists there")]
    AlreadyExists { conflict: Option<LinkId> },
    #[error("the parent folder no longer exists or is not active (in the trash?)")]
    ParentNotFound,
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from volumes/{{id}}/folders (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error(
        "folder {link_id} was created, but what pdrive sent cannot be read back: please report"
    )]
    CreatedButUnreadable {
        link_id: LinkId,
        #[source]
        cause: ReadBackError,
    },
}

/// `POST drive/v2/volumes/{v}/folders` (docs/protocol/05-metadata-writes.md § Create a folder,
/// `nodes/cryptoService.ts:751-814`): a new node key locked by a new passphrase, the passphrase
/// encrypted to the parent's key and signed (detached) by the share's address, the name encrypted
/// to the parent's key and signed, its `Hash` under the parent's hash key, a new hash key encrypted
/// to and signed by the new node key. No extended attributes (the JS SDK only sends them with a
/// modification time).
///
/// No sandbox check: [`DriveClient::create_folder`] and [`create_test_folder`] decide where.
fn create_folder_in(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &MyFiles,
    parent: &UnlockedFolder,
    name: &NewName,
) -> Result<ListedNode, CreateFolderInError> {
    parent
        .writable()
        .map_err(CreateFolderInError::Unauthenticated)?;
    let parent_hash_key = parent
        .hash_key
        .as_ref()
        .map_err(|error| CreateFolderInError::ParentHashKey(error.clone()))?;
    let now = client
        .api()
        .server_time()
        .ok_or(CreateFolderInError::NoServerTime)?;
    let signer = share_signer(account, my_files).ok_or(CreateFolderInError::NoSigningKey)?;
    let node_key =
        generate_node_key(KeyPurpose::Folder, now).map_err(CreateFolderInError::NodeKey)?;
    let (passphrase, passphrase_signature) = encrypt_with_detached_signature(
        node_key.passphrase.expose(),
        parent.key.public_key(),
        None,
        signer.key,
        now,
    )
    .map_err(CreateFolderInError::Passphrase)?;
    let encrypted_name = encrypt_signed(
        name.as_str().as_bytes(),
        parent.key.public_key(),
        None,
        signer.key,
        Compression::None,
        now,
    )
    .map_err(CreateFolderInError::Name)?;
    let hash = name_hash(parent_hash_key, name.as_str());
    let hash_key = random_passphrase().map_err(CreateFolderInError::Randomness)?;
    let encrypted_hash_key = encrypt_signed(
        hash_key.expose(),
        node_key.unlocked.public_key(),
        None,
        &node_key.unlocked,
        Compression::None,
        now,
    )
    .map_err(CreateFolderInError::HashKey)?;
    let body = serde_json::json!({
        "ParentLinkID": parent.link_id.as_str(),
        "NodeKey": node_key.locked.armored(),
        "NodeHashKey": encrypted_hash_key.armored(),
        "NodePassphrase": passphrase.armored(),
        "NodePassphraseSignature": passphrase_signature.armored(),
        // Both SDKs send `SignatureEmail` here, whatever the generated types say
        // (docs/protocol/05-metadata-writes.md § Create a folder).
        "SignatureEmail": signer.email,
        "Name": encrypted_name.armored(),
        "Hash": hash.as_str(),
    });
    let route = Route::new(
        Method::Post,
        &format!("drive/v2/volumes/{}/folders", my_files.volume),
    )
    .map_err(CreateFolderInError::Route)?;
    let response = match client.request(&route, Some(body.to_string().as_bytes())) {
        Ok(response) => response,
        Err(error) => {
            return Err(match api_failure(&error).and_then(|failure| failure.code) {
                Some(ApiCode::AlreadyExists) => CreateFolderInError::AlreadyExists {
                    conflict: api_failure(&error)
                        .and_then(|failure| failure.conflict.link_id.clone()),
                },
                // 2011 is also documented for a parent that does not exist
                // (docs/protocol/05-metadata-writes.md § Create a folder).
                Some(ApiCode::NotExists | ApiCode::NotEnoughPermissions) => {
                    CreateFolderInError::ParentNotFound
                }
                _ => CreateFolderInError::Request(error),
            });
        }
    };
    let created: CreatedFolder =
        serde_json::from_slice(&response).map_err(|error| CreateFolderInError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    let link_id = created.folder.id;
    let sent = RawLinkDetails {
        link: RawLink {
            link_id: link_id.clone(),
            kind: 1,
            parent_link_id: Some(parent.link_id.clone()),
            state: 1,
            name: encrypted_name.armored().to_owned(),
            name_hash: Some(hash.as_str().to_owned()),
            node_key: node_key.locked.armored().to_owned(),
            node_passphrase: passphrase.armored().to_owned(),
            node_passphrase_signature: Some(passphrase_signature.armored().to_owned()),
            signature_email: Some(signer.email.to_owned()),
            name_signature_email: Some(signer.email.to_owned()),
        },
        folder: Some(RawFolder {
            node_hash_key: Some(encrypted_hash_key.armored().to_owned()),
            xattr: None,
        }),
        file: None,
    };
    read_back(
        decode_node(sent, parent.as_parent(), account, now),
        ReadBack::Folder,
    )
    .map_err(|cause| CreateFolderInError::CreatedButUnreadable { link_id, cause })
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct CreateTestFolderError(#[from] pub CreateFolderInError);

/// The one write outside the sandbox: creating the test folder itself,
/// `proton-drive-linux-tests/`, at the root of "My files", so that a sandbox can then be built
/// on its ID. Nothing else can be created at the root in test mode.
pub fn create_test_folder(
    client: &AuthenticatedClient,
    account: &AccountKeys,
    my_files: &MyFiles,
) -> Result<ListedNode, CreateTestFolderError> {
    let name = NewName(TEST_FOLDER_NAME.to_owned());
    Ok(create_folder_in(
        client,
        account,
        my_files,
        &my_files.root,
        &name,
    )?)
}

/// What happened to one node of a trash or restore batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchOutcome {
    Done,
    /// Not sent: the server no longer has the node.
    Vanished,
    /// Not sent: the node changed since the caller saw it (moved, renamed, edited, or already
    /// in the requested state); re-read it and decide again.
    Changed,
    /// The server refused it.
    Refused(ApiFailure),
    /// Sent, but the answer does not mention it: whether it happened is unknown, re-read it
    /// (the JS SDK counts it as done, `nodes/apiService.ts:730-737`; pdrive does not guess).
    Unknown,
}

/// Which way a batch goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrashDirection {
    ToTrash,
    OutOfTrash,
}

#[derive(Deserialize)]
struct BatchResponse {
    #[serde(rename = "Responses", default)]
    responses: Vec<BatchItem>,
}

#[derive(Deserialize)]
struct BatchItem {
    #[serde(rename = "LinkID")]
    link_id: String,
    #[serde(rename = "Response")]
    response: serde_json::Value,
}

/// What the server says a revision of a file is (`RevisionState`, `driveTypes.ts:5115`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionState {
    /// Being uploaded, not committed: not part of the file's history.
    Draft,
    /// The file's current content.
    Active,
    /// Superseded by a later commit: the file's version history.
    Obsolete,
}

/// A revision of a file, as its version history lists it (metadata only, no content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionSummary {
    pub revision_id: RevisionId,
    pub state: RevisionState,
    /// What the server counts: the size of the encrypted blocks, never the plaintext's.
    pub size: ByteCount,
    /// The `ClientUID` its uploader gave, if any: whose unfinished upload a draft is.
    pub client_uid: Option<String>,
}

/// `GET …/files/{l}/revisions` (`ListRevisionsResponseDto`, `driveTypes.ts:5122-5176`).
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RevisionList {
    revisions: Vec<RawRevisionSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawRevisionSummary {
    #[serde(rename = "ID")]
    id: RevisionId,
    state: i64,
    size: u64,
    #[serde(rename = "ClientUID")]
    client_uid: Option<String>,
}

/// Reads and writes "My files", within a [`Sandbox`].
///
/// Every write re-reads the nodes it touches by ID just before acting, and goes ahead only if they
/// are still as the caller saw them (parent, `NameHash`, state; and the revision before a trash).
/// The `NameHash` sent back as `OriginalHash` is the server's, freshly read: a rename right after a
/// move works (the community client's bug B46/B121), and a change made elsewhere meanwhile stops
/// the write instead of being overwritten.
///
/// Writes are sent once, never replayed: after a transport error the outcome is unknown, and
/// the caller re-reads.
pub struct DriveClient<'a> {
    client: &'a AuthenticatedClient,
    account: &'a AccountKeys,
    my_files: &'a MyFiles,
    sandbox: Sandbox,
}

impl<'a> DriveClient<'a> {
    #[must_use]
    pub fn new(
        client: &'a AuthenticatedClient,
        account: &'a AccountKeys,
        my_files: &'a MyFiles,
        sandbox: Sandbox,
    ) -> Self {
        Self {
            client,
            account,
            my_files,
            sandbox,
        }
    }

    #[must_use]
    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateFolderError {
    #[error(transparent)]
    Sandbox(PrecheckDestinationRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error(transparent)]
    Create(#[from] CreateFolderInError),
}

impl DriveClient<'_> {
    /// A new folder `name` in `parent`.
    pub fn create_folder(
        &self,
        parent: &UnlockedFolder,
        name: &NewName,
    ) -> Result<ListedNode, CreateFolderError> {
        precheck_destination(&self.sandbox, &self.my_files.root.link_id, &parent.link_id)
            .map_err(CreateFolderError::Sandbox)?;
        parent.writable().map_err(|link| {
            CreateFolderError::Create(CreateFolderInError::Unauthenticated(link))
        })?;
        check_sandbox(
            self.client,
            self.my_files,
            &self.sandbox,
            &HashMap::new(),
            &[(&parent.link_id, Reach::BelowOrSelf)],
        )
        .map_err(CreateFolderError::Ancestry)?;
        Ok(create_folder_in(
            self.client,
            self.account,
            self.my_files,
            parent,
            name,
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenameError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error("nothing is renamed in a folder whose key chain is not authenticated: {0}")]
    Unauthenticated(BrokenLink),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error("the folder given is not the one the node was listed in")]
    WrongParent,
    #[error("the root of \"My files\" cannot be renamed")]
    Root,
    #[error("nothing can be renamed in this folder: {0}")]
    ParentHashKey(HashKeyError),
    #[error(transparent)]
    Read(ReadLinksError),
    #[error("the node no longer exists")]
    Vanished,
    #[error("the node changed since it was listed (moved, renamed or trashed); list it again")]
    Changed,
    #[error("Proton's clock is unknown (no readable Date header): nothing can be signed")]
    NoServerTime,
    #[error("the address of \"My files\" has no unlocked primary key to sign with")]
    NoSigningKey,
    #[error("the session key of the current name cannot be recovered: {0}")]
    NameSessionKey(SessionKeyError),
    #[error("cannot encrypt the new name: {0}")]
    Name(EncryptSignedError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error("a file or folder with this name already exists there")]
    AlreadyExists { conflict: Option<LinkId> },
    #[error("Proton says the node changed meanwhile (2000); list it again")]
    OutOfSync,
    #[error("the node no longer exists or is not active")]
    NotFound,
    #[error(transparent)]
    Request(RequestError),
    #[error("node {link_id} was renamed, but what pdrive sent cannot be read back: please report")]
    RenamedButUnreadable {
        link_id: LinkId,
        #[source]
        cause: ReadBackError,
    },
}

impl DriveClient<'_> {
    /// `PUT drive/v2/volumes/{v}/links/{l}/rename` (docs/protocol/05-metadata-writes.md § Rename):
    /// the new name under the session key of the current one, its `Hash` under the parent's hash
    /// key, `OriginalHash` the server's current `NameHash`. `parent` is the folder `node` was
    /// listed in.
    pub fn rename(
        &self,
        node: &RemoteNode,
        parent: &UnlockedFolder,
        new_name: &NewName,
    ) -> Result<ListedNode, RenameError> {
        precheck_node(
            &self.sandbox,
            &self.my_files.root.link_id,
            &node.link_id,
            node.parent.as_ref(),
        )
        .map_err(RenameError::Sandbox)?;
        if node.parent.is_none() || node.name_hash.is_none() {
            return Err(RenameError::Root);
        }
        if node.parent.as_ref() != Some(&parent.link_id) {
            return Err(RenameError::WrongParent);
        }
        parent.writable().map_err(RenameError::Unauthenticated)?;
        let parent_hash_key = parent
            .hash_key
            .as_ref()
            .map_err(|error| RenameError::ParentHashKey(error.clone()))?;
        let fresh = read_links(
            self.client,
            &self.my_files.volume,
            std::slice::from_ref(&node.link_id),
        )
        .map_err(RenameError::Read)?;
        let current = fresh.get(&node.link_id).ok_or(RenameError::Vanished)?;
        if !is_as_expected(node, current, Expectation::Placement) {
            return Err(RenameError::Changed);
        }
        let original_hash = present(current.link.name_hash.clone()).ok_or(RenameError::Root)?;
        check_sandbox(
            self.client,
            self.my_files,
            &self.sandbox,
            &fresh,
            &[(&node.link_id, Reach::Below)],
        )
        .map_err(RenameError::Ancestry)?;
        let now = self
            .client
            .api()
            .server_time()
            .ok_or(RenameError::NoServerTime)?;
        let signer = share_signer(self.account, self.my_files).ok_or(RenameError::NoSigningKey)?;
        authenticated_name(current, node, parent, self.account, now)
            .map_err(RenameError::Unauthenticated)?;
        let session_key = session_key_of(
            &ArmoredMessage::from_armored(current.link.name.clone()),
            &[&parent.key],
        )
        .map_err(RenameError::NameSessionKey)?;
        let encrypted_name = encrypt_signed(
            new_name.as_str().as_bytes(),
            parent.key.public_key(),
            Some(&session_key),
            signer.key,
            Compression::None,
            now,
        )
        .map_err(RenameError::Name)?;
        let hash = name_hash(parent_hash_key, new_name.as_str());
        let body = serde_json::json!({
            "Name": encrypted_name.armored(),
            "NameSignatureEmail": signer.email,
            "Hash": hash.as_str(),
            "OriginalHash": original_hash,
        });
        let route = Route::new(
            Method::Put,
            &format!(
                "drive/v2/volumes/{}/links/{}/rename",
                self.my_files.volume, node.link_id
            ),
        )
        .map_err(RenameError::Route)?;
        if let Err(error) = self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
        {
            return Err(match api_failure(&error).and_then(|failure| failure.code) {
                Some(ApiCode::AlreadyExists) => RenameError::AlreadyExists {
                    conflict: api_failure(&error)
                        .and_then(|failure| failure.conflict.link_id.clone()),
                },
                Some(ApiCode::InvalidRequirements) => RenameError::OutOfSync,
                Some(ApiCode::NotExists) => RenameError::NotFound,
                _ => RenameError::Request(error),
            });
        }
        let mut renamed = current.clone();
        encrypted_name.armored().clone_into(&mut renamed.link.name);
        renamed.link.name_hash = Some(hash.as_str().to_owned());
        renamed.link.name_signature_email = Some(signer.email.to_owned());
        read_back(
            decode_node(renamed, parent.as_parent(), self.account, now),
            ReadBack::Name,
        )
        .map_err(|cause| RenameError::RenamedButUnreadable {
            link_id: node.link_id.clone(),
            cause,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MoveNodeError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error(
        "nothing is moved into a folder whose key chain is not authenticated, nor moved if its \
         own is not: {0}"
    )]
    Unauthenticated(BrokenLink),
    #[error(transparent)]
    DestinationSandbox(PrecheckDestinationRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error("the folder given is not the one the node was listed in")]
    WrongParent,
    #[error("the root of \"My files\" cannot be moved")]
    Root,
    #[error("a folder cannot be moved into itself")]
    IntoItself,
    #[error("nothing can be moved into this folder: {0}")]
    DestinationHashKey(HashKeyError),
    #[error(transparent)]
    Read(ReadLinksError),
    #[error("the node no longer exists")]
    Vanished,
    #[error("the node changed since it was listed (moved, renamed or trashed); list it again")]
    Changed,
    #[error("Proton's clock is unknown (no readable Date header): nothing can be signed")]
    NoServerTime,
    #[error("the address of \"My files\" has no unlocked primary key to sign with")]
    NoSigningKey,
    #[error("the session key of the current name cannot be recovered: {0}")]
    NameSessionKey(SessionKeyError),
    #[error("the session key of the node's passphrase cannot be recovered: {0}")]
    PassphraseSessionKey(SessionKeyError),
    #[error("the node's passphrase cannot be decrypted: {0}")]
    PassphraseUndecryptable(DecryptMessageError),
    #[error("cannot encrypt the name for the new folder: {0}")]
    Name(EncryptSignedError),
    #[error("cannot encrypt the passphrase for the new folder: {0}")]
    Passphrase(EncryptWithDetachedSignatureError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error("a file or folder with this name already exists there")]
    AlreadyExists { conflict: Option<LinkId> },
    #[error("Proton says the node changed meanwhile, or the move is impossible (2000)")]
    OutOfSync,
    #[error("the destination folder no longer exists or is not active")]
    DestinationNotFound,
    #[error(transparent)]
    Request(RequestError),
    #[error("node {link_id} was moved, but what pdrive sent cannot be read back: please report")]
    MovedButUnreadable {
        link_id: LinkId,
        #[source]
        cause: ReadBackError,
    },
}

impl DriveClient<'_> {
    /// `PUT drive/v2/volumes/{v}/links/{l}/move` (docs/protocol/05-metadata-writes.md § Move), with
    /// the name the node takes in its new folder, so that a move and a rename are one request. The
    /// name keeps its session key and the passphrase too, both re-encrypted to the new parent's
    /// key; the node key, its hash key and its content do not change. `parent` is the folder `node`
    /// was listed in.
    pub fn move_node(
        &self,
        node: &RemoteNode,
        parent: &UnlockedFolder,
        new_parent: &UnlockedFolder,
        name: &NewName,
    ) -> Result<ListedNode, MoveNodeError> {
        let root = &self.my_files.root.link_id;
        precheck_node(&self.sandbox, root, &node.link_id, node.parent.as_ref())
            .map_err(MoveNodeError::Sandbox)?;
        precheck_destination(&self.sandbox, root, &new_parent.link_id)
            .map_err(MoveNodeError::DestinationSandbox)?;
        if node.parent.is_none() || node.name_hash.is_none() {
            return Err(MoveNodeError::Root);
        }
        if node.parent.as_ref() != Some(&parent.link_id) {
            return Err(MoveNodeError::WrongParent);
        }
        if new_parent.link_id == node.link_id {
            return Err(MoveNodeError::IntoItself);
        }
        // The move re-encrypts the node's passphrase to the destination's key: both ends must
        // be the account's.
        new_parent
            .writable()
            .map_err(MoveNodeError::Unauthenticated)?;
        node.chain.check().map_err(MoveNodeError::Unauthenticated)?;
        let new_parent_hash_key = new_parent
            .hash_key
            .as_ref()
            .map_err(|error| MoveNodeError::DestinationHashKey(error.clone()))?;
        let fresh = read_links(
            self.client,
            &self.my_files.volume,
            &[node.link_id.clone(), new_parent.link_id.clone()],
        )
        .map_err(MoveNodeError::Read)?;
        let current = fresh.get(&node.link_id).ok_or(MoveNodeError::Vanished)?;
        if !is_as_expected(node, current, Expectation::Placement) {
            return Err(MoveNodeError::Changed);
        }
        let original_hash = present(current.link.name_hash.clone()).ok_or(MoveNodeError::Root)?;
        check_sandbox(
            self.client,
            self.my_files,
            &self.sandbox,
            &fresh,
            &[
                (&node.link_id, Reach::Below),
                (&new_parent.link_id, Reach::BelowOrSelf),
            ],
        )
        .map_err(MoveNodeError::Ancestry)?;
        let now = self
            .client
            .api()
            .server_time()
            .ok_or(MoveNodeError::NoServerTime)?;
        let signer =
            share_signer(self.account, self.my_files).ok_or(MoveNodeError::NoSigningKey)?;
        authenticated_name(current, node, parent, self.account, now)
            .map_err(MoveNodeError::Unauthenticated)?;
        let name_session_key = session_key_of(
            &ArmoredMessage::from_armored(current.link.name.clone()),
            &[&parent.key],
        )
        .map_err(MoveNodeError::NameSessionKey)?;
        let current_passphrase = ArmoredMessage::from_armored(current.link.node_passphrase.clone());
        let passphrase_session_key = session_key_of(&current_passphrase, &[&parent.key])
            .map_err(MoveNodeError::PassphraseSessionKey)?;
        let passphrase = decrypt_message(&current_passphrase, &[&parent.key])
            .map_err(MoveNodeError::PassphraseUndecryptable)?;
        let encrypted_name = encrypt_signed(
            name.as_str().as_bytes(),
            new_parent.key.public_key(),
            Some(&name_session_key),
            signer.key,
            Compression::None,
            now,
        )
        .map_err(MoveNodeError::Name)?;
        let hash = name_hash(new_parent_hash_key, name.as_str());
        let (encrypted_passphrase, _) = encrypt_with_detached_signature(
            passphrase.expose(),
            new_parent.key.public_key(),
            Some(&passphrase_session_key),
            signer.key,
            now,
        )
        .map_err(MoveNodeError::Passphrase)?;
        // The server keeps the passphrase signature: still valid, the passphrase is the same. A
        // node written anonymously, which would need a new one (`nodesManagement.ts:160-170`),
        // never gets here: its chain is not authenticated.
        let body = serde_json::json!({
            "ParentLinkID": new_parent.link_id.as_str(),
            "NodePassphrase": encrypted_passphrase.armored(),
            "Name": encrypted_name.armored(),
            "NameSignatureEmail": signer.email,
            "Hash": hash.as_str(),
            "OriginalHash": original_hash,
            "ContentHash": null,
        });
        let route = Route::new(
            Method::Put,
            &format!(
                "drive/v2/volumes/{}/links/{}/move",
                self.my_files.volume, node.link_id
            ),
        )
        .map_err(MoveNodeError::Route)?;
        if let Err(error) = self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
        {
            return Err(match api_failure(&error).and_then(|failure| failure.code) {
                Some(ApiCode::AlreadyExists) => MoveNodeError::AlreadyExists {
                    conflict: api_failure(&error)
                        .and_then(|failure| failure.conflict.link_id.clone()),
                },
                Some(ApiCode::InvalidRequirements) => MoveNodeError::OutOfSync,
                Some(ApiCode::NotExists) => MoveNodeError::DestinationNotFound,
                _ => MoveNodeError::Request(error),
            });
        }
        let mut moved = current.clone();
        moved.link.parent_link_id = Some(new_parent.link_id.clone());
        encrypted_name.armored().clone_into(&mut moved.link.name);
        moved.link.name_hash = Some(hash.as_str().to_owned());
        encrypted_passphrase
            .armored()
            .clone_into(&mut moved.link.node_passphrase);
        moved.link.name_signature_email = Some(signer.email.to_owned());
        read_back(
            decode_node(moved, new_parent.as_parent(), self.account, now),
            ReadBack::NameAndKey,
        )
        .map_err(|cause| MoveNodeError::MovedButUnreadable {
            link_id: node.link_id.clone(),
            cause,
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct TrashError(pub ChangeTrashStateError);

impl DriveClient<'_> {
    /// `POST drive/v2/volumes/{v}/trash_multiple` (docs/protocol/05-metadata-writes.md § Trash,
    /// restore, delete): into Proton's trash, from which the web client restores. A folder takes
    /// its whole subtree with it. One batch of at most [`MAX_NODES_PER_BATCH`] nodes, all active;
    /// the outcome is given node by node.
    pub fn trash(&self, nodes: &[&RemoteNode]) -> Result<Vec<(LinkId, BatchOutcome)>, TrashError> {
        self.change_trash_state(nodes, TrashDirection::ToTrash)
            .map_err(TrashError)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct RestoreError(pub ChangeTrashStateError);

impl DriveClient<'_> {
    /// `PUT drive/v2/volumes/{v}/trash/restore_multiple` (docs/protocol/05-metadata-writes.md §
    /// Trash, restore, delete): back to where they were. One batch of at most
    /// [`MAX_NODES_PER_BATCH`] trashed nodes.
    pub fn restore(
        &self,
        nodes: &[&RemoteNode],
    ) -> Result<Vec<(LinkId, BatchOutcome)>, RestoreError> {
        self.change_trash_state(nodes, TrashDirection::OutOfTrash)
            .map_err(RestoreError)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChangeTrashStateError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error("at most {MAX_NODES_PER_BATCH} nodes per batch (got {0})")]
    TooMany(usize),
    #[error("node {0} is given twice")]
    Duplicate(LinkId),
    #[error("node {0} is not in the state this operation starts from")]
    WrongState(LinkId),
    #[error(transparent)]
    Read(ReadLinksError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Request(RequestError),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from the batch (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
}

impl DriveClient<'_> {
    fn change_trash_state(
        &self,
        nodes: &[&RemoteNode],
        direction: TrashDirection,
    ) -> Result<Vec<(LinkId, BatchOutcome)>, ChangeTrashStateError> {
        let root = &self.my_files.root.link_id;
        if nodes.len() > MAX_NODES_PER_BATCH {
            return Err(ChangeTrashStateError::TooMany(nodes.len()));
        }
        let (from, expectation) = match direction {
            TrashDirection::ToTrash => (NodeState::Active, Expectation::PlacementAndContent),
            TrashDirection::OutOfTrash => (NodeState::Trashed, Expectation::Placement),
        };
        let mut ids: Vec<LinkId> = Vec::with_capacity(nodes.len());
        for node in nodes {
            precheck_node(&self.sandbox, root, &node.link_id, node.parent.as_ref())
                .map_err(ChangeTrashStateError::Sandbox)?;
            if ids.contains(&node.link_id) {
                return Err(ChangeTrashStateError::Duplicate(node.link_id.clone()));
            }
            if node.state != from {
                return Err(ChangeTrashStateError::WrongState(node.link_id.clone()));
            }
            ids.push(node.link_id.clone());
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let fresh = read_links(self.client, &self.my_files.volume, &ids)
            .map_err(ChangeTrashStateError::Read)?;
        let mut outcomes: Vec<(LinkId, Option<BatchOutcome>)> = nodes
            .iter()
            .map(|node| {
                let outcome = match fresh.get(&node.link_id) {
                    None => Some(BatchOutcome::Vanished),
                    Some(current) if !is_as_expected(node, current, expectation) => {
                        Some(BatchOutcome::Changed)
                    }
                    Some(_) => None,
                };
                (node.link_id.clone(), outcome)
            })
            .collect();
        let to_send: Vec<LinkId> = outcomes
            .iter()
            .filter(|(_, outcome)| outcome.is_none())
            .map(|(link_id, _)| link_id.clone())
            .collect();
        if to_send.is_empty() {
            return Ok(outcomes
                .into_iter()
                .map(|(link_id, outcome)| (link_id, outcome.unwrap_or(BatchOutcome::Unknown)))
                .collect());
        }
        let targets: Vec<(&LinkId, Reach)> = to_send
            .iter()
            .map(|link_id| (link_id, Reach::Below))
            .collect();
        check_sandbox(self.client, self.my_files, &self.sandbox, &fresh, &targets)
            .map_err(ChangeTrashStateError::Ancestry)?;
        let (method, path) = match direction {
            TrashDirection::ToTrash => (
                Method::Post,
                format!("drive/v2/volumes/{}/trash_multiple", self.my_files.volume),
            ),
            TrashDirection::OutOfTrash => (
                Method::Put,
                format!(
                    "drive/v2/volumes/{}/trash/restore_multiple",
                    self.my_files.volume
                ),
            ),
        };
        let route = Route::new(method, &path).map_err(ChangeTrashStateError::Route)?;
        let body = serde_json::json!({ "LinkIDs": to_send });
        let response = self
            .client
            .request(&route, Some(body.to_string().as_bytes()))
            .map_err(ChangeTrashStateError::Request)?;
        let response: BatchResponse = serde_json::from_slice(&response).map_err(|error| {
            ChangeTrashStateError::Unexpected {
                line: error.line(),
                column: error.column(),
            }
        })?;
        let mut answered: HashMap<String, Result<(), ApiFailure>> = response
            .responses
            .into_iter()
            .map(|item| {
                (
                    item.link_id,
                    crate::api::decode_batch_item(200, &item.response),
                )
            })
            .collect();
        for (link_id, outcome) in &mut outcomes {
            if outcome.is_none() {
                *outcome = Some(match answered.remove(link_id.as_str()) {
                    Some(Ok(())) => BatchOutcome::Done,
                    Some(Err(failure)) => BatchOutcome::Refused(failure),
                    None => BatchOutcome::Unknown,
                });
            }
        }
        Ok(outcomes
            .into_iter()
            .map(|(link_id, outcome)| (link_id, outcome.unwrap_or(BatchOutcome::Unknown)))
            .collect())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CheckDownloadError {
    #[error(transparent)]
    Sandbox(PrecheckNodeRefusal),
    #[error(transparent)]
    Ancestry(CheckSandboxError),
    #[error(transparent)]
    Read(ReadLinksError),
    #[error("the file no longer exists")]
    Vanished,
}

impl DriveClient<'_> {
    /// Whether the content of `file` may be downloaded: in test mode, only below the test
    /// folder (the rules forbid reading any file pdrive did not create there). Checked before
    /// any block is requested.
    pub fn check_download(&self, file: &RemoteNode) -> Result<(), CheckDownloadError> {
        precheck_node(
            &self.sandbox,
            &self.my_files.root.link_id,
            &file.link_id,
            file.parent.as_ref(),
        )
        .map_err(CheckDownloadError::Sandbox)?;
        if self.sandbox == Sandbox::Unrestricted {
            return Ok(());
        }
        let fresh = read_links(
            self.client,
            &self.my_files.volume,
            std::slice::from_ref(&file.link_id),
        )
        .map_err(CheckDownloadError::Read)?;
        if !fresh.contains_key(&file.link_id) {
            return Err(CheckDownloadError::Vanished);
        }
        check_sandbox(
            self.client,
            self.my_files,
            &self.sandbox,
            &fresh,
            &[(&file.link_id, Reach::Below)],
        )
        .map_err(CheckDownloadError::Ancestry)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ListRevisionsError {
    #[error(transparent)]
    Route(RouteRefused),
    #[error(transparent)]
    Request(RequestError),
    #[error("unexpected list of revisions from the server (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("revision {revision_id} has state {state}, which pdrive does not know")]
    State { revision_id: RevisionId, state: i64 },
}

impl DriveClient<'_> {
    /// The revisions of the file `file`, as the server lists them (`GET …/files/{l}/revisions`,
    /// `nodes/apiService.ts:600-610`): metadata only, so allowed anywhere, like a listing. Drafts
    /// are returned too when the server lists them (the JS SDK filters them out for its users);
    /// a state pdrive does not know fails the whole list rather than being skipped.
    pub fn list_revisions(
        &self,
        file: &LinkId,
    ) -> Result<Vec<RevisionSummary>, ListRevisionsError> {
        let route = Route::new(
            Method::Get,
            &format!(
                "drive/v2/volumes/{}/files/{file}/revisions",
                self.my_files.volume
            ),
        )
        .map_err(ListRevisionsError::Route)?;
        let body = self
            .client
            .request(&route, None)
            .map_err(ListRevisionsError::Request)?;
        let list: RevisionList =
            serde_json::from_slice(&body).map_err(|error| ListRevisionsError::Unexpected {
                line: error.line(),
                column: error.column(),
            })?;
        list.revisions
            .into_iter()
            .map(|raw| {
                let state = match raw.state {
                    0 => RevisionState::Draft,
                    1 => RevisionState::Active,
                    2 => RevisionState::Obsolete,
                    state => {
                        return Err(ListRevisionsError::State {
                            revision_id: raw.id,
                            state,
                        });
                    }
                };
                Ok(RevisionSummary {
                    revision_id: raw.id,
                    state,
                    size: ByteCount::new(raw.size),
                    client_uid: raw.client_uid,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> Option<(i64, u32)> {
        ModificationTime::parse_rfc3339(text).map(|time| (time.unix_seconds(), time.nanoseconds()))
    }

    /// A link of `kind` in `state`; a file with an active revision or not.
    fn raw_link(kind: i64, state: i64, committed: bool) -> RawLinkDetails {
        let details = if kind == 1 {
            serde_json::json!({ "Folder": {} })
        } else if committed {
            serde_json::json!({ "File": { "ActiveRevision": { "RevisionID": "r" } } })
        } else {
            serde_json::json!({ "File": { "ActiveRevision": null } })
        };
        let mut raw = serde_json::json!({
            "Link": {
                "LinkID": "l", "Type": kind, "State": state, "CreateTime": 0, "Name": "n",
                "NodeKey": "k", "NodePassphrase": "p",
            },
        });
        raw.as_object_mut()
            .unwrap()
            .extend(details.as_object().unwrap().clone());
        serde_json::from_value(raw).unwrap()
    }

    /// The one reading of a link's kind and state, by the listing and every write alike.
    #[test]
    fn a_draft_is_a_file_without_an_active_revision_or_a_node_in_state_zero() {
        use NodeKind::{File, Folder};
        use NodeState::{Active, Draft, Trashed};
        let classified = |kind, state, committed| classify_link(&raw_link(kind, state, committed));

        for (state, committed, expected) in [
            (1, true, Active),
            (2, true, Trashed),
            (0, false, Draft),
            (1, false, Draft),
            (2, false, Draft),
        ] {
            assert_eq!(
                classified(2, state, committed),
                Ok((File, expected)),
                "{state} {committed}"
            );
        }
        for (state, expected) in [(0, Draft), (1, Active), (2, Trashed)] {
            assert_eq!(classified(1, state, false), Ok((Folder, expected)));
        }
        // What the two SDKs would read differently is refused, never called a draft (which
        // only a deletion for good follows).
        assert!(matches!(
            classified(2, 0, true),
            Err(ClassifyLinkError::DraftWithRevision { .. })
        ));
        assert!(matches!(
            classified(2, 3, false),
            Err(ClassifyLinkError::State { state: 3, .. })
        ));
        assert!(matches!(
            classified(3, 1, false),
            Err(ClassifyLinkError::Kind { kind: 3, .. })
        ));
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
    fn modification_times_are_written_like_the_js_sdk_and_read_back() {
        let time = ModificationTime::from_unix(1_234_567_890, 123_456_789).unwrap();
        assert_eq!(time.to_rfc3339(), "2009-02-13T23:31:30.123Z");
        assert_eq!(
            ModificationTime::parse_rfc3339(&time.to_rfc3339()),
            ModificationTime::from_unix(1_234_567_890, 123_000_000)
        );
        assert_eq!(
            ModificationTime::from_unix(-1, 0).unwrap().to_rfc3339(),
            "1969-12-31T23:59:59.000Z"
        );
        assert!(ModificationTime::from_unix(0, 1_000_000_000).is_none());
        assert!(ModificationTime::from_unix(i64::MAX / 2, 0).is_none());
        assert!(ModificationTime::from_unix(-62_200_000_000, 0).is_none());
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
}
