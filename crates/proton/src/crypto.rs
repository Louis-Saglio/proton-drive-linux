//! The only module that imports `proton_rpgp` and `proton_srp`.
//!
//! It exposes the operations pdrive needs on its own types, so that a change of Proton's
//! cryptographic model (Crypto v2) or of the library's API stays confined here. Every type that
//! holds secret material has a redacting `Debug` and no `Display`.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use proton_rpgp::{
    AsPublicKeyRef as _, CheckUnixTime, DEFAULT_PROFILE, DataEncoding, Decryptor, EncryptedMessage,
    Encryptor, HAZARD_AEAD_PROFILE, KeyGenerationType, KeyGenerator, KeyLock, KeyOperationError,
    Signer, UnixTime, VerificationError, Verifier,
};
use zeroize::Zeroizing;

use crate::api::ServerTime;
use crate::session::KeyPassphrase;

/// The official clients verify signatures as if it were 60 s later than the server says, so that
/// a signature made by a client whose clock is slightly ahead is still accepted
/// (`proton-crypto/src/crypto/mod.rs:38-46`).
const CLOCK_TOLERANCE_SECONDS: u64 = 60;

/// A private key as the API sends it: armored, protected by a passphrase.
///
/// Kept armored until it is unlocked, so that one malformed key in a list is reported as a
/// failure of that key and not of the whole response.
#[derive(Clone, PartialEq, Eq)]
pub struct LockedPrivateKey(String);

impl LockedPrivateKey {
    pub(crate) fn from_armored(armored: String) -> Self {
        Self(armored)
    }

    pub(crate) fn armored(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LockedPrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "LockedPrivateKey(<{} armored bytes>)",
            self.0.len()
        )
    }
}

/// An unlocked private key, usable to decrypt and sign. As sensitive as a password.
pub struct UnlockedPrivateKey {
    secret: proton_rpgp::PrivateKey,
    public: PublicKey,
}

impl UnlockedPrivateKey {
    #[must_use]
    pub fn public_key(&self) -> &PublicKey {
        &self.public
    }
}

impl fmt::Debug for UnlockedPrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("UnlockedPrivateKey(<redacted>)")
    }
}

/// The public part of a key: verifies signatures, encrypts to its owner.
#[derive(Clone)]
pub struct PublicKey(proton_rpgp::PublicKey);

impl fmt::Debug for PublicKey {
    // The derived form would print every key packet: noise, not secret.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PublicKey(..)")
    }
}

/// An armored `OpenPGP` message (`-----BEGIN PGP MESSAGE-----`).
#[derive(Clone, PartialEq, Eq)]
pub struct ArmoredMessage(String);

impl ArmoredMessage {
    pub(crate) fn from_armored(armored: String) -> Self {
        Self(armored)
    }

    pub(crate) fn armored(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ArmoredMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "ArmoredMessage(<{} armored bytes>)",
            self.0.len()
        )
    }
}

/// An armored detached signature (`-----BEGIN PGP SIGNATURE-----`).
#[derive(Clone, PartialEq, Eq)]
pub struct DetachedSignature(String);

impl DetachedSignature {
    pub(crate) fn from_armored(armored: String) -> Self {
        Self(armored)
    }

    pub(crate) fn armored(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DetachedSignature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "DetachedSignature(<{} armored bytes>)",
            self.0.len()
        )
    }
}

/// Decrypted bytes: key passphrases, tokens, names. Erased when dropped.
pub struct Plaintext(Zeroizing<Vec<u8>>);

impl Plaintext {
    pub(crate) fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Plaintext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Plaintext(<redacted>)")
    }
}

/// Outcome of checking a signature. A closed set, so that every caller decides explicitly what
/// an invalid or unverifiable signature means for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationResult {
    Valid,
    /// Made by one of the keys, but over other data, at an impossible time, or malformed.
    Invalid,
    /// No signature at all.
    NotSigned,
    /// Signed, but by none of the keys given.
    NoKey,
    /// Signed by one of the keys given, over data of a shape no Proton client writes there.
    /// Proton signatures carry no context, and the server holds data in clear that the same keys
    /// signed elsewhere (Drive manifests, other Proton applications' signed parts): such a
    /// signature may have been moved here, and proves nothing about this secret.
    UnexpectedContent,
}

/// Whether `plaintext` has the shape of a passphrase the Proton clients generate (P1 of
/// docs/protocol/03-cryptography.md): 32 bytes in standard base64 with padding, 44 characters.
/// Checked before a passphrase's signature counts, so that a signature over other data the
/// account signed cannot vouch for a key the server made.
pub(crate) fn is_generated_passphrase(plaintext: &[u8]) -> bool {
    plaintext.len() == 44
        && STANDARD
            .decode(plaintext)
            .is_ok_and(|bytes| Zeroizing::new(bytes).len() == 32)
}

/// A verification of a secret whose generated shape `shape` tells: a valid signature over a
/// `plaintext` of any other shape is [`VerificationResult::UnexpectedContent`].
pub(crate) fn of_generated_secret(
    verification: VerificationResult,
    plaintext: &[u8],
    shape: fn(&[u8]) -> bool,
) -> VerificationResult {
    match verification {
        VerificationResult::Valid if !shape(plaintext) => VerificationResult::UnexpectedContent,
        other @ (VerificationResult::Valid
        | VerificationResult::Invalid
        | VerificationResult::NotSigned
        | VerificationResult::NoKey
        | VerificationResult::UnexpectedContent) => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnlockKeyError {
    #[error("not a readable OpenPGP private key")]
    Malformed,
    #[error("the passphrase does not unlock the key")]
    WrongPassphrase,
    // Proton never sends an unprotected private key: one that is would not be Proton's.
    #[error("the private key is not protected by a passphrase")]
    NotLocked,
    #[error("the secret part of the key does not match its public part")]
    Inconsistent,
    #[error("the key cannot be unlocked: {0}")]
    Other(String),
}

impl LockedPrivateKey {
    /// Unlocks the key with `passphrase` and checks that its secret and public parts match.
    pub(crate) fn unlock(&self, passphrase: &[u8]) -> Result<UnlockedPrivateKey, UnlockKeyError> {
        let locked = proton_rpgp::LockedPrivateKey::import_single_enforce(
            self.0.as_bytes(),
            DataEncoding::Armored,
        )
        .map_err(|_| UnlockKeyError::Malformed)?;
        let secret = locked
            .unlock(passphrase, KeyLock::Expected)
            .map_err(|error| match error {
                // rPGP reports a wrong passphrase as a failure to remove the S2K protection.
                proton_rpgp::Error::KeyOperation(KeyOperationError::Unlock(..)) => {
                    UnlockKeyError::WrongPassphrase
                }
                proton_rpgp::Error::KeyOperation(KeyOperationError::ExpectLocked(_)) => {
                    UnlockKeyError::NotLocked
                }
                proton_rpgp::Error::KeyOperation(KeyOperationError::ValidatePublicParts(_)) => {
                    UnlockKeyError::Inconsistent
                }
                other @ (proton_rpgp::Error::KeyOperation(_)
                | proton_rpgp::Error::KeyGeneration(_)
                | proton_rpgp::Error::KeyValidation(_)
                | proton_rpgp::Error::KeyModification(_)
                | proton_rpgp::Error::KeyCertification(_)
                | proton_rpgp::Error::Signing(_)
                | proton_rpgp::Error::Decryption(_)
                | proton_rpgp::Error::Encryption(_)
                | proton_rpgp::Error::Verification(_)
                | proton_rpgp::Error::Armor(_)
                | proton_rpgp::Error::EncryptedMessage(_)
                | proton_rpgp::Error::VerificationResultUtility(_)
                | proton_rpgp::Error::ForwardingTransform(_)
                | proton_rpgp::Error::ForwardingInstance(_)
                | proton_rpgp::Error::ForwardingKeyGeneration(_)) => {
                    UnlockKeyError::Other(other.to_string())
                }
            })?;
        let public = PublicKey(secret.as_public_key().clone());
        Ok(UnlockedPrivateKey { secret, public })
    }
}

/// The `OpenPGP` key ID a signature names as its maker, or one of a key's. It names a signer,
/// never vouches for one: anyone can write any key ID into a signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SignerKeyId([u8; 8]);

impl SignerKeyId {
    fn from_key_id(key_id: proton_rpgp::pgp::types::KeyId) -> Option<Self> {
        <[u8; 8]>::try_from(key_id.as_ref()).ok().map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a readable OpenPGP private key")]
pub struct ReadKeyIdsError;

impl LockedPrivateKey {
    /// The key IDs of the key and its subkeys, read without its passphrase: what names the
    /// signatures a key that can no longer be unlocked made. Deliberately not its public part:
    /// a key nothing authenticates must not be able to verify anything.
    pub(crate) fn key_ids(&self) -> Result<Vec<SignerKeyId>, ReadKeyIdsError> {
        use proton_rpgp::AccessKeyInfo as _;
        let locked = proton_rpgp::LockedPrivateKey::import_single_enforce(
            self.0.as_bytes(),
            DataEncoding::Armored,
        )
        .map_err(|_| ReadKeyIdsError)?;
        Ok(locked
            .key_ids()
            .into_iter()
            .filter_map(SignerKeyId::from_key_id)
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the message cannot be decrypted with the keys at hand: {0}")]
pub struct DecryptMessageError(String);

/// Decrypts an armored message with the first of `keys` that can. Signatures inside the message,
/// if any, are not checked: callers that need one verify a detached signature.
pub(crate) fn decrypt_message(
    message: &ArmoredMessage,
    keys: &[&UnlockedPrivateKey],
) -> Result<Plaintext, DecryptMessageError> {
    let decrypted = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_keys(keys.iter().map(|key| &key.secret))
        .decrypt(message.0.as_bytes(), DataEncoding::Armored)
        // rPGP's messages name packets and key IDs, never plaintext.
        .map_err(|error| DecryptMessageError(error.to_string()))?;
    Ok(Plaintext(Zeroizing::new(decrypted.into_unverified_data())))
}

/// The moment signatures are checked at: the server's clock plus the official clients'
/// tolerance. The local clock may be wrong; the server's is the reference.
fn verification_date(now: ServerTime) -> CheckUnixTime {
    CheckUnixTime::new(now.unix_seconds().saturating_add(CLOCK_TOLERANCE_SECONDS))
}

fn classify<T>(result: &Result<T, VerificationError>) -> VerificationResult {
    match result {
        Ok(_) => VerificationResult::Valid,
        Err(VerificationError::NotSigned) => VerificationResult::NotSigned,
        Err(VerificationError::NoVerifier(..)) => VerificationResult::NoKey,
        Err(
            VerificationError::Failed(..)
            | VerificationError::BadContext(..)
            | VerificationError::RuntimeError(_),
        ) => VerificationResult::Invalid,
    }
}

/// The key ID `signature` names as its maker, if it is a readable signature: to say whose a
/// signature is when no key at hand verifies it.
pub(crate) fn signature_issuer(signature: &DetachedSignature) -> Option<SignerKeyId> {
    // Verified against no key at all, a readable signature can only fail for want of a key, and
    // that failure carries the key ID it names.
    match Verifier::new(DEFAULT_PROFILE.clone()).verify_detached(
        [],
        signature.0.as_bytes(),
        DataEncoding::Armored,
    ) {
        Err(VerificationError::NoVerifier(information, _)) => {
            SignerKeyId::from_key_id(information.key_id)
        }
        _ => None,
    }
}

/// Checks `signature` over `data` with `keys`, as of the server's clock.
pub(crate) fn verify_detached(
    data: &[u8],
    signature: &DetachedSignature,
    keys: &[&PublicKey],
    now: ServerTime,
) -> VerificationResult {
    let result = Verifier::new(DEFAULT_PROFILE.clone())
        .with_verification_keys(keys.iter().map(|key| &key.0))
        .at_date(verification_date(now))
        .verify_detached(data, signature.0.as_bytes(), DataEncoding::Armored);
    classify(&result)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the message cannot be decrypted with the keys at hand: {0}")]
pub struct DecryptAndVerifyError(String);

/// Decrypts a message signed inside (names, hash keys, extended attributes) and checks that
/// signature with `verification_keys`. A bad signature is reported, never an error: the
/// official clients still show the data (docs/protocol/04-nodes-and-keys.md § When a signature
/// does not verify).
pub(crate) fn decrypt_and_verify(
    message: &ArmoredMessage,
    decryption_keys: &[&UnlockedPrivateKey],
    verification_keys: &[&PublicKey],
    now: ServerTime,
) -> Result<(Plaintext, VerificationResult), DecryptAndVerifyError> {
    let decrypted = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_keys(decryption_keys.iter().map(|key| &key.secret))
        .with_verification_keys(verification_keys.iter().map(|key| &key.0))
        .at_date(verification_date(now))
        .decrypt(message.0.as_bytes(), DataEncoding::Armored)
        // rPGP's messages name packets and key IDs, never plaintext.
        .map_err(|error| DecryptAndVerifyError(error.to_string()))?;
    let verification = classify(&decrypted.verification_result);
    Ok((
        Plaintext(Zeroizing::new(decrypted.into_unverified_data())),
        verification,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnlockWithEncryptedPassphraseError {
    #[error("its passphrase cannot be decrypted: {0}")]
    Passphrase(DecryptMessageError),
    // The official clients decode the passphrase as strict UTF-8
    // (docs/protocol/04-nodes-and-keys.md § S-KEY: unlocking a share or node key).
    #[error("its passphrase is not UTF-8 text")]
    PassphraseNotText,
    #[error(transparent)]
    Key(UnlockKeyError),
}

/// Unlocks a share or node key whose passphrase is a message encrypted to `decryption_keys` (the
/// parent's key) with a detached signature (sequence S-KEY, docs/protocol/04-nodes-and-keys.md §
/// S-KEY: unlocking a share or node key). The result of the signature check comes with the key; it
/// never prevents the unlocking. A passphrase not of the generated shape makes a valid signature
/// [`VerificationResult::UnexpectedContent`].
pub(crate) fn unlock_with_encrypted_passphrase(
    key: &LockedPrivateKey,
    passphrase: &ArmoredMessage,
    signature: Option<&DetachedSignature>,
    decryption_keys: &[&UnlockedPrivateKey],
    verification_keys: &[&PublicKey],
    now: ServerTime,
) -> Result<(UnlockedPrivateKey, VerificationResult), UnlockWithEncryptedPassphraseError> {
    let plaintext = decrypt_message(passphrase, decryption_keys)
        .map_err(UnlockWithEncryptedPassphraseError::Passphrase)?;
    if std::str::from_utf8(plaintext.expose()).is_err() {
        return Err(UnlockWithEncryptedPassphraseError::PassphraseNotText);
    }
    let verification = match signature {
        Some(signature) => of_generated_secret(
            verify_detached(plaintext.expose(), signature, verification_keys, now),
            plaintext.expose(),
            is_generated_passphrase,
        ),
        None => VerificationResult::NotSigned,
    };
    let unlocked = key
        .unlock(plaintext.expose())
        .map_err(UnlockWithEncryptedPassphraseError::Key)?;
    Ok((unlocked, verification))
}

/// Whether a decrypted hash key has a shape the SDKs generate: a P1 passphrase (JS) or 32 raw
/// bytes (C#, `CryptoGenerator.cs:28-31`).
pub(crate) fn is_generated_hash_key(plaintext: &[u8]) -> bool {
    plaintext.len() == 32 || is_generated_passphrase(plaintext)
}

/// The key of a folder's `NameHash`es: opaque bytes, used as they decrypt (the JS SDK makes 44
/// base64 characters, the C# SDK 32 raw bytes; both coexist, docs/protocol/04-nodes-and-keys.md §
/// Name hash).
pub struct NameHashKey(Zeroizing<Vec<u8>>);

impl NameHashKey {
    pub(crate) fn from_plaintext(plaintext: Plaintext) -> Self {
        Self(plaintext.0)
    }
}

impl fmt::Debug for NameHashKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("NameHashKey(<redacted>)")
    }
}

/// `Hash` of a name in its folder: 64 lowercase hexadecimal characters. The server enforces
/// uniqueness on it, byte for byte (no case folding, no Unicode normalization).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NameHash(String);

impl NameHash {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// As the server sent it (`NameHash`): kept byte for byte, because it goes back as the
    /// `OriginalHash` of a rename or move and must be the server's, not a recomputed one (an old
    /// client may have hashed another form of the name, docs/protocol/05-metadata-writes.md §
    /// Rename).
    pub(crate) fn from_server(hash: String) -> Self {
        Self(hash)
    }
}

/// HMAC-SHA256 of the UTF-8 bytes of `name` under the parent folder's hash key, in lowercase
/// hexadecimal (`driveCrypto.ts:442-447`, `NodeCrypto.cs:69-83`).
///
/// # Panics
///
/// Never: see the `expect` below.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "HMAC accepts keys of any length (RFC 2104 § 2: longer keys are hashed first); \
              `Hmac::new_from_slice` documents that it never returns `InvalidLength`"
)]
pub fn name_hash(parent_hash_key: &NameHashKey, name: &str) -> NameHash {
    use hmac::Mac as _;
    let digest = hmac::Hmac::<sha2::Sha256>::new_from_slice(&parent_hash_key.0)
        .expect("HMAC takes keys of any length")
        .chain_update(name.as_bytes())
        .finalize()
        .into_bytes();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    NameHash(hex)
}

// ----- Writing: the primitives P1 to P6 (docs/protocol/03-cryptography.md) -----

/// Generated keys are dated this much before the server's clock (docs/protocol/03-cryptography.md §
/// Clock): a key "from the future" makes the server refuse what it signs (200501), which is what a
/// local clock a few seconds ahead would cause.
const KEY_BACKDATING_SECONDS: u64 = 60;

/// The symmetric key of one encrypted message. A rename or a move must reuse the session keys of
/// the node's name and passphrase (docs/protocol/04-nodes-and-keys.md § Session keys reused for
/// life): shares pointing at the node depend on them.
pub(crate) struct SessionKey(proton_rpgp::SessionKey);

impl fmt::Debug for SessionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SessionKey(<redacted>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionKeyError {
    #[error("not an encrypted OpenPGP message: {0}")]
    Malformed(String),
    #[error("none of the keys at hand opens the message: {0}")]
    NoKey(String),
}

/// P6: the session key of `message`, from its key packets, without decrypting its data.
pub(crate) fn session_key_of(
    message: &ArmoredMessage,
    keys: &[&UnlockedPrivateKey],
) -> Result<SessionKey, SessionKeyError> {
    let parsed = EncryptedMessage::from_armor(message.0.as_bytes())
        .map_err(|error| SessionKeyError::Malformed(error.to_string()))?;
    let key_packets = parsed
        .as_key_packets()
        .map_err(|error| SessionKeyError::Malformed(error.to_string()))?;
    Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_keys(keys.iter().map(|key| &key.secret))
        .decrypt_session_key(key_packets)
        .map(SessionKey)
        .map_err(|error| SessionKeyError::NoKey(error.to_string()))
}

#[derive(Debug, thiserror::Error)]
#[error("the kernel's random number generator is unavailable: {0}")]
pub struct RandomnessUnavailable(#[source] getrandom::Error);

/// P1: 32 random bytes in standard base64 with padding, 44 ASCII characters. The passphrase is
/// that text, not the bytes (`openPGPCrypto.ts:14-19`); the JS SDK makes the hash keys of new
/// folders the same way (`driveCrypto.ts:418-440`).
pub(crate) fn random_passphrase() -> Result<Plaintext, RandomnessUnavailable> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    getrandom::fill(bytes.as_mut_slice()).map_err(RandomnessUnavailable)?;
    Ok(Plaintext(Zeroizing::new(
        STANDARD.encode(bytes.as_slice()).into_bytes(),
    )))
}

/// Signatures are made at the server's time, for the same reason keys are backdated.
fn signing_date(now: ServerTime) -> CheckUnixTime {
    CheckUnixTime::new(now.unix_seconds())
}

/// A node key just made, with the passphrase that locks it.
pub(crate) struct GeneratedNodeKey {
    pub(crate) locked: LockedPrivateKey,
    pub(crate) unlocked: UnlockedPrivateKey,
    pub(crate) passphrase: Plaintext,
}

#[derive(Debug, thiserror::Error)]
pub enum GenerateNodeKeyError {
    #[error(transparent)]
    Randomness(RandomnessUnavailable),
    #[error("cannot generate a node key: {0}")]
    Generation(String),
    #[error("cannot lock the new node key: {0}")]
    Lock(String),
}

/// What a node key is for: it decides whether the key announces AEAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyPurpose {
    /// A folder's key: no AEAD preference (the SDKs force everything but file content to
    /// `SEIPDv1`, docs/protocol/06-upload-download.md § Who encrypts and signs what).
    Folder,
    /// A file's key announces `SEIPDv2` and the AEAD suites, like the official clients' (JS
    /// `aeadProtect: true`, C# `PgpProfile.ProtonAead`, docs/protocol/03-cryptography.md §
    /// Primitives). Still a v4 key: rclone's v6 node keys made files the official apps could not
    /// read (docs/protocol/03-cryptography.md § AEAD: the "crypto 1.5" format).
    File,
}

/// P1 + P2 + P3: a random passphrase and a new node key locked by it. Both SDKs make the same
/// key: v4, Ed25519 "legacy" primary key with a Curve25519 encryption subkey, user ID
/// `Drive key <no-reply@proton.me>` (`CryptoGenerator.cs:23-26`); a file's key announces AEAD.
pub(crate) fn generate_node_key(
    purpose: KeyPurpose,
    now: ServerTime,
) -> Result<GeneratedNodeKey, GenerateNodeKeyError> {
    let passphrase = random_passphrase().map_err(GenerateNodeKeyError::Randomness)?;
    let profile = match purpose {
        KeyPurpose::Folder => DEFAULT_PROFILE.clone(),
        KeyPurpose::File => HAZARD_AEAD_PROFILE.clone(),
    };
    let secret = KeyGenerator::new(profile)
        .with_user_id("Drive key", "no-reply@proton.me")
        .with_key_type(KeyGenerationType::ECC)
        .at_date(UnixTime::new(
            now.unix_seconds().saturating_sub(KEY_BACKDATING_SECONDS),
        ))
        .generate()
        .map_err(|error| GenerateNodeKeyError::Generation(error.to_string()))?;
    let armored = secret
        .export(&DEFAULT_PROFILE, passphrase.expose(), DataEncoding::Armored)
        .map_err(|error| GenerateNodeKeyError::Lock(error.to_string()))?;
    let armored = String::from_utf8(armored)
        .map_err(|error| GenerateNodeKeyError::Lock(error.to_string()))?;
    let public = PublicKey(secret.as_public_key().clone());
    Ok(GeneratedNodeKey {
        locked: LockedPrivateKey(armored),
        unlocked: UnlockedPrivateKey { secret, public },
        passphrase,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot encrypt and sign: {0}")]
pub struct EncryptSignedError(String);

/// Whether a signed message is compressed before encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compression {
    /// Names, hash keys: as the SDKs write them.
    None,
    /// Extended attributes: the SDKs compress them (`driveCrypto.ts:546-564`).
    Zlib,
}

/// P4: `data` encrypted to `recipient` (under `session_key` when given, a new one otherwise) and
/// signed inside by `signer`, as a binary literal, never AEAD (only file content is,
/// docs/protocol/03-cryptography.md § Primitives). For names, hash keys and extended attributes.
pub(crate) fn encrypt_signed(
    data: &[u8],
    recipient: &PublicKey,
    session_key: Option<&SessionKey>,
    signer: &UnlockedPrivateKey,
    compression: Compression,
    now: ServerTime,
) -> Result<ArmoredMessage, EncryptSignedError> {
    let encryptor = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(&recipient.0)
        .with_signing_key(&signer.secret)
        .at_date(signing_date(now));
    let encryptor = match session_key {
        Some(session_key) => encryptor.with_session_key(&session_key.0),
        None => encryptor,
    };
    let encryptor = match compression {
        Compression::None => encryptor,
        Compression::Zlib => encryptor.compress(),
    };
    let armored = encryptor
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(|error| EncryptSignedError(error.to_string()))?;
    String::from_utf8(armored)
        .map(ArmoredMessage)
        .map_err(|error| EncryptSignedError(error.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EncryptWithDetachedSignatureError {
    #[error("cannot encrypt: {0}")]
    Encrypt(String),
    #[error("cannot sign: {0}")]
    Sign(String),
}

/// P5: `data` encrypted to `recipient` (under `session_key` when given) without a signature
/// inside, and a detached, unencrypted signature of the plaintext by `signer`. For node
/// passphrases (`NodePassphrase`, `NodePassphraseSignature`).
pub(crate) fn encrypt_with_detached_signature(
    data: &[u8],
    recipient: &PublicKey,
    session_key: Option<&SessionKey>,
    signer: &UnlockedPrivateKey,
    now: ServerTime,
) -> Result<(ArmoredMessage, DetachedSignature), EncryptWithDetachedSignatureError> {
    let encryptor = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(&recipient.0)
        .at_date(signing_date(now));
    let encryptor = match session_key {
        Some(session_key) => encryptor.with_session_key(&session_key.0),
        None => encryptor,
    };
    let message = encryptor
        .encrypt_raw(data, DataEncoding::Armored)
        .map_err(|error| EncryptWithDetachedSignatureError::Encrypt(error.to_string()))?;
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(&signer.secret)
        .at_date(signing_date(now))
        .sign_detached(data, DataEncoding::Armored)
        .map_err(|error| EncryptWithDetachedSignatureError::Sign(error.to_string()))?;
    let message = String::from_utf8(message)
        .map_err(|error| EncryptWithDetachedSignatureError::Encrypt(error.to_string()))?;
    let signature = String::from_utf8(signature)
        .map_err(|error| EncryptWithDetachedSignatureError::Sign(error.to_string()))?;
    Ok((ArmoredMessage(message), DetachedSignature(signature)))
}

// ----- File content: the download primitives (06-upload-download.md § Download) -----

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the content key packet cannot be decrypted with the file's key: {0}")]
pub struct DecryptContentKeyError(String);

/// The session key of a file's content, from its `ContentKeyPacket` (binary key packets, a PKESK
/// v3 for the older `SEIPDv1` files, v6 for the current `SEIPDv2` ones) and the file's own key. The
/// session key says which of the two formats the blocks are in.
pub(crate) fn decrypt_content_key(
    key_packets: &[u8],
    file_key: &UnlockedPrivateKey,
) -> Result<SessionKey, DecryptContentKeyError> {
    Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_key(&file_key.secret)
        .decrypt_session_key(key_packets)
        .map(SessionKey)
        .map_err(|error| DecryptContentKeyError(error.to_string()))
}

/// `ContentKeyPacketSignature`: a detached signature of the raw bytes of the content's session
/// key, by the file's key (older clients: the address key; `nodes/cryptoService.ts:657-664`).
pub(crate) fn verify_content_key(
    session_key: &SessionKey,
    signature: &DetachedSignature,
    keys: &[&PublicKey],
    now: ServerTime,
) -> VerificationResult {
    verify_detached(session_key.0.export_bytes().as_ref(), signature, keys, now)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the block cannot be decrypted with the file's content key: {0}")]
pub struct DecryptBlockError(String);

/// Decrypts one block: a lone `OpenPGP` data packet, `SEIPDv1` or `SEIPDv2` as the session key
/// says, whose integrity (modification detection code, or AEAD tags) the decryption itself checks:
/// a block that was altered or cut short is an error, never shorter plaintext.
pub(crate) fn decrypt_block(
    data_packet: &[u8],
    session_key: &SessionKey,
) -> Result<Vec<u8>, DecryptBlockError> {
    Decryptor::new(DEFAULT_PROFILE.clone())
        .with_session_key(&session_key.0)
        .decrypt(data_packet, DataEncoding::Unarmored)
        .map(proton_rpgp::DataVerificationResult::into_unverified_data)
        // rPGP's messages name packets and algorithms, never plaintext.
        .map_err(|error| DecryptBlockError(error.to_string()))
}

// ----- File content: the upload primitives (06-upload-download.md § Blocks) -----

/// The content key of a new file: a session key for `SEIPDv2`, AES-256 (and then GCM, the library's
/// suite for a 32-byte key, as the SDKs write it: docs/protocol/06-upload-download.md § Who
/// encrypts and signs what), like `PgpSessionKey.GenerateForAead()` of the C# SDK.
pub(crate) fn generate_content_key() -> SessionKey {
    SessionKey(proton_rpgp::SessionKey::generate_for_seipdv2(
        proton_rpgp::pgp::crypto::sym::SymmetricKeyAlgorithm::AES256,
        &DEFAULT_PROFILE,
    ))
}

impl SessionKey {
    /// Whether `other` is the same key for the same format: the server's copy of a content key
    /// against the one pdrive encrypts with.
    pub(crate) fn same_key_as(&self, other: &SessionKey) -> bool {
        self.0.is_seipdv2_aead() == other.0.is_seipdv2_aead()
            && self.0.export_bytes().as_ref() == other.0.export_bytes().as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContentKeyPacketError {
    #[error("cannot encrypt the content key to the file's key: {0}")]
    Encrypt(String),
    #[error("cannot sign the content key: {0}")]
    Sign(String),
}

/// `ContentKeyPacket` and `ContentKeyPacketSignature` (docs/protocol/06-upload-download.md § U2 —
/// keys and name): the content key encrypted to the file's own key (binary key packets; a PKESK v6
/// for a `SEIPDv2` key, even to a v4 key), and a detached signature of its raw bytes by the file's
/// key (`NewFileDraftProvider.cs:120,143`).
pub(crate) fn content_key_packet(
    content_key: &SessionKey,
    file_key: &UnlockedPrivateKey,
    now: ServerTime,
) -> Result<(Vec<u8>, DetachedSignature), ContentKeyPacketError> {
    let key_packets = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(&file_key.public.0)
        .at_date(signing_date(now))
        .encrypt_session_key(&content_key.0)
        .map_err(|error| ContentKeyPacketError::Encrypt(error.to_string()))?;
    let signature = sign_detached(content_key.0.export_bytes().as_ref(), file_key, now)
        .map_err(|SignError(error)| ContentKeyPacketError::Sign(error))?;
    Ok((key_packets, signature))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot sign: {0}")]
pub struct SignError(String);

/// An armored detached signature of `data` by `signer`, at the server's time: the manifest, the
/// raw content key.
pub(crate) fn sign_detached(
    data: &[u8],
    signer: &UnlockedPrivateKey,
    now: ServerTime,
) -> Result<DetachedSignature, SignError> {
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(&signer.secret)
        .at_date(signing_date(now))
        .sign_detached(data, DataEncoding::Armored)
        .map_err(|error| SignError(error.to_string()))?;
    String::from_utf8(signature)
        .map(DetachedSignature)
        .map_err(|error| SignError(error.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot encrypt the block: {0}")]
pub struct EncryptBlockError(String);

/// One block of content (docs/protocol/06-upload-download.md § Encryption,
/// `ContentEncryptionOperations.cs:135-184`): the lone data packet under the content key, no key
/// packet, uncompressed, appended to `out` (so that the caller can frame it without a copy);
/// returns the binary detached signature of the plaintext by `signer` (the address key), which is
/// not part of the block.
pub(crate) fn encrypt_block(
    plaintext: &[u8],
    content_key: &SessionKey,
    signer: &UnlockedPrivateKey,
    now: ServerTime,
    out: &mut Vec<u8>,
) -> Result<Vec<u8>, EncryptBlockError> {
    let info = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_session_key(&content_key.0)
        .with_signing_key(&signer.secret)
        .using_detached_signature(false)
        .at_date(signing_date(now))
        .encrypt_stream(plaintext, DataEncoding::Unarmored, &mut *out)
        .map_err(|error| EncryptBlockError(error.to_string()))?;
    info.detached_signature()
        .ok_or_else(|| EncryptBlockError("no detached signature was made".to_owned()))?
        .unarmored()
        .map_err(|error| EncryptBlockError(error.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot encrypt the block: {0}")]
pub struct EncryptBlockSignatureError(String);

/// `EncSignature` of a block (docs/protocol/06-upload-download.md § `EncSignature`): its signature
/// encrypted to the file's key under a fresh session key, never AEAD, as the C# SDK and rclone make
/// it. Deprecated by the API but still sent by both SDKs, and checked by the Go clients when they
/// download.
pub(crate) fn encrypt_block_signature(
    signature: &[u8],
    file_key: &PublicKey,
    now: ServerTime,
) -> Result<ArmoredMessage, EncryptBlockSignatureError> {
    let armored = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(&file_key.0)
        .at_date(signing_date(now))
        .encrypt_raw(signature, DataEncoding::Armored)
        .map_err(|error| EncryptBlockSignatureError(error.to_string()))?;
    String::from_utf8(armored)
        .map(ArmoredMessage)
        .map_err(|error| EncryptBlockSignatureError(error.to_string()))
}

/// The 16-byte bcrypt salt of a user key (`core/v4/keys/salts`, `KeySalt`).
#[derive(Clone, PartialEq, Eq)]
pub struct KeySalt([u8; 16]);

impl fmt::Debug for KeySalt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("KeySalt(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeySaltFromBase64Error {
    #[error("the key salt is not standard base64")]
    NotBase64,
    #[error("the key salt is {0} bytes long instead of 16")]
    WrongLength(usize),
}

impl KeySalt {
    pub fn from_base64(encoded: &str) -> Result<Self, KeySaltFromBase64Error> {
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| KeySaltFromBase64Error::NotBase64)?;
        let length = bytes.len();
        <[u8; 16]>::try_from(bytes)
            .map(Self)
            .map_err(|_| KeySaltFromBase64Error::WrongLength(length))
    }
}

/// The password the key passphrase is derived from: the login password in one-password mode,
/// the second ("mailbox") password in two-password mode. Never stored.
pub struct KeyPassword(Zeroizing<String>);

impl KeyPassword {
    #[must_use]
    pub fn new(password: String) -> Self {
        Self(Zeroizing::new(password))
    }
}

impl fmt::Debug for KeyPassword {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("KeyPassword(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot derive the key passphrase: {0}")]
pub struct DeriveKeyPassphraseError(String);

/// `bcrypt_2y_10(password, salt)`, of which the key passphrase is the last 31 characters: the
/// derivation of every official client (`proton-srp/src/pmhash.rs:24-59`,
/// `go-proton-api/salt_types.go:26-36`).
pub fn derive_key_passphrase(
    password: &KeyPassword,
    salt: &KeySalt,
) -> Result<KeyPassphrase, DeriveKeyPassphraseError> {
    let hash = proton_srp::mailbox_password_hash(&password.0, &salt.0)
        .map_err(|error| DeriveKeyPassphraseError(error.to_string()))?;
    let passphrase = hash.hashed_password();
    // `hashed_password` yields an empty slice rather than failing on a short hash: refuse it,
    // an empty passphrase would silently unlock nothing.
    if passphrase.len() == 31 {
        Ok(KeyPassphrase::new(passphrase.to_vec()))
    } else {
        Err(DeriveKeyPassphraseError(format!(
            "the bcrypt hash has an unexpected length ({})",
            hash.len()
        )))
    }
}

/// The password typed to sign in. Only ever in memory, for the SRP exchange, and in
/// one-password mode for the key passphrase. Never stored.
pub struct LoginPassword(Zeroizing<String>);

impl LoginPassword {
    #[must_use]
    pub fn new(password: String) -> Self {
        Self(Zeroizing::new(password))
    }

    /// In one-password mode, the same password locks the keys (docs/protocol/02-authentication.md §
    /// Key passphrase).
    #[must_use]
    pub fn as_key_password(&self) -> KeyPassword {
        KeyPassword::new(self.0.as_str().to_owned())
    }
}

impl fmt::Debug for LoginPassword {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LoginPassword(<redacted>)")
    }
}

/// The SRP password hash versions pdrive accepts: the salted ones, the only ones the official SDK
/// modules handle (docs/protocol/02-authentication.md § SRP versions). Older accounts are upgraded
/// by one sign-in on the web.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrpVersion {
    V3,
    V4,
}

impl SrpVersion {
    /// `None` for 0, 1, 2 and anything unknown.
    #[must_use]
    pub fn from_number(number: i64) -> Option<Self> {
        match number {
            3 => Some(Self::V3),
            4 => Some(Self::V4),
            _ => None,
        }
    }
}

/// What `auth/v4/info` gives for one SRP exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrpChallenge {
    pub version: SrpVersion,
    /// The modulus as a cleartext-signed `OpenPGP` message; its signature is always checked.
    pub signed_modulus: String,
    /// Base64, 256 bytes.
    pub server_ephemeral: String,
    /// Base64, 10 bytes.
    pub salt: String,
}

/// The client's half of an SRP exchange, and the proof the server must answer with.
pub struct SrpProofs {
    /// Base64, sent as `ClientEphemeral`.
    pub client_ephemeral: Zeroizing<String>,
    /// Base64, sent as `ClientProof`.
    pub client_proof: Zeroizing<String>,
    proof: proton_srp::SRPProof,
}

impl fmt::Debug for SrpProofs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SrpProofs(..)")
    }
}

impl SrpProofs {
    /// Whether `server_proof` (base64, as `auth/v4` returns it) is the one only a server that
    /// knows the password's verifier can compute; compared in constant time. Anything that is
    /// not base64 of the right length is a mismatch.
    #[must_use]
    pub fn server_proof_matches(&self, server_proof: &str) -> bool {
        match STANDARD.decode(server_proof) {
            Ok(bytes) if bytes.len() == self.proof.expected_server_proof.len() => {
                self.proof.compare_server_proof(&bytes)
            }
            _ => false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SrpProofsError {
    #[error(
        "Proton's SRP modulus is not signed by Proton's modulus key ({0}); refusing to sign in"
    )]
    ModulusRejected(String),
    #[error("the SRP parameters sent by Proton are not usable: {0}")]
    InvalidChallenge(String),
}

/// The proofs of `password` for `challenge`, after checking the modulus's signature against
/// Proton's modulus key (bundled with `proton-srp`), its size and its primality, and the server
/// ephemeral: no option turns these checks off.
pub fn srp_proofs(
    password: &LoginPassword,
    challenge: &SrpChallenge,
) -> Result<SrpProofs, SrpProofsError> {
    let version = match challenge.version {
        SrpVersion::V3 => proton_srp::SrpHashVersion::V3,
        SrpVersion::V4 => proton_srp::SrpHashVersion::V4,
    };
    let classify = |error: proton_srp::SRPError| match error {
        proton_srp::SRPError::ModulusVerify(_) | proton_srp::SRPError::InvalidModulus(_) => {
            SrpProofsError::ModulusRejected(error.to_string())
        }
        other @ (proton_srp::SRPError::Base64Decode(_)
        | proton_srp::SRPError::BcryptError(_)
        | proton_srp::SRPError::MissingUsername(_)
        | proton_srp::SRPError::PassordHashFailed(_)
        | proton_srp::SRPError::InvalidMultiplier
        | proton_srp::SRPError::InvalidScramblingParameter
        | proton_srp::SRPError::InvalidSalt(_)
        | proton_srp::SRPError::InvalidVerifier
        | proton_srp::SRPError::InvalidGenerator
        | proton_srp::SRPError::InvalidServerEphemeral
        | proton_srp::SRPError::InvalidClientEphemeral
        | proton_srp::SRPError::InvalidClientProof
        | proton_srp::SRPError::InvalidServerState
        | proton_srp::SRPError::CannotFindClientSecret
        | proton_srp::SRPError::UnsupportedVersion
        | proton_srp::SRPError::FailedToGenerateClientSecret) => {
            SrpProofsError::InvalidChallenge(other.to_string())
        }
    };
    // Versions 3 and 4 hash without the username (`pmhash.rs:189-207`).
    let auth = proton_srp::SRPAuth::with_pgp(
        None,
        &password.0,
        version,
        &challenge.salt,
        &challenge.signed_modulus,
        &challenge.server_ephemeral,
    )
    .map_err(classify)?;
    let proof = auth.generate_proofs().map_err(classify)?;
    Ok(SrpProofs {
        client_ephemeral: Zeroizing::new(STANDARD.encode(proof.client_ephemeral)),
        client_proof: Zeroizing::new(STANDARD.encode(proof.client_proof)),
        proof,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn only_the_shapes_the_clients_generate_count_as_passphrases_and_hash_keys() {
        let passphrase = STANDARD.encode([7_u8; 32]);
        assert!(is_generated_passphrase(passphrase.as_bytes()));
        assert!(is_generated_hash_key(passphrase.as_bytes()));
        assert!(is_generated_hash_key(&[7; 32]));
        for other in [
            b"BEGIN:VCALENDAR".as_slice(),
            &[7; 32],
            STANDARD.encode([7_u8; 31]).as_bytes(),
            STANDARD.encode([7_u8; 33]).as_bytes(),
            &[b'='; 44],
        ] {
            assert!(!is_generated_passphrase(other), "{other:?}");
        }
        assert!(!is_generated_hash_key(&[7; 33]));
        assert!(!is_generated_hash_key(b"short"));
        assert_eq!(
            of_generated_secret(VerificationResult::Valid, b"x", is_generated_passphrase),
            VerificationResult::UnexpectedContent
        );
        assert_eq!(
            of_generated_secret(VerificationResult::NoKey, b"x", is_generated_passphrase),
            VerificationResult::NoKey
        );
    }

    /// The modulus of go-srp's and proton-srp's tests (`srp_round_trip.rs`), really signed by
    /// Proton's modulus key.
    const SIGNED_MODULUS: &str = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nW2z5HBi8RvsfYzZTS7qBaUxxPhsfHJFZpu3Kd6s1JafNrCCH9rfvPLrfuqocxWPgWDH2R8neK7PkNvjxto9TStuY5z7jAzWRvFWN9cQhAKkdWgy0JY6ywVn22+HFpF4cYesHrqFIKUPDMSSIlWjBVmEJZ/MusD44ZT29xcPrOqeZvwtCffKtGAIjLYPZIEbZKnDM1Dm3q2K/xS5h+xdhjnndhsrkwm9U9oyA2wxzSXFL+pdfj2fOdRwuR5nW0J2NFrq3kJjkRmpO/Genq1UW+TEknIWAb6VzJJJA244K/H8cnSx2+nSNZO3bbo6Ys228ruV9A8m6DhxmS+bihN3ttQ==\n-----BEGIN PGP SIGNATURE-----\nVersion: ProtonMail\nComment: https://protonmail.com\n\nwl4EARYIABAFAlwB1j0JEDUFhcTpUY8mAAD8CgEAnsFnF4cF0uSHKkXa1GIa\nGO86yMV4zDZEZcDSJo0fgr8A/AlupGN9EdHlsrZLmTA1vhIx+rOgxdEff28N\nkvNM7qIK\n=q6vu\n-----END PGP SIGNATURE-----";

    fn round_trip(password: &str, typed: &str, signed_modulus: &str) -> (bool, bool) {
        let verifier: proton_srp::SRPVerifierB64 = proton_srp::SRPAuth::generate_verifier(
            &proton_srp::RPGPVerifier::default(),
            password,
            None,
            SIGNED_MODULUS,
        )
        .unwrap()
        .into();
        let mut server = proton_srp::ServerInteraction::new_with_modulus_extractor(
            &proton_srp::RPGPVerifier::default(),
            SIGNED_MODULUS,
            &proton_srp::ServerClientVerifier::try_from(&verifier).unwrap(),
        )
        .unwrap();
        let challenge = SrpChallenge {
            version: SrpVersion::V4,
            signed_modulus: signed_modulus.to_owned(),
            server_ephemeral: server.generate_challenge().encode_b64(),
            salt: verifier.salt.clone(),
        };
        let proofs = srp_proofs(&LoginPassword::new(typed.to_owned()), &challenge).unwrap();
        let accepted = server.verify_proof(
            &proton_srp::ServerClientProof::new(&proofs.client_ephemeral, &proofs.client_proof)
                .unwrap(),
        );
        match accepted {
            Ok(server_proof) => (
                true,
                proofs.server_proof_matches(&server_proof.encode_b64()),
            ),
            Err(_) => (false, false),
        }
    }

    #[test]
    fn srp_proofs_convince_proton_s_own_server_side_and_its_proof_convinces_us() {
        assert_eq!(
            round_trip("hunter2 ä\n", "hunter2 ä\n", SIGNED_MODULUS),
            (true, true)
        );
        assert_eq!(
            round_trip("hunter2", "hunter3", SIGNED_MODULUS),
            (false, false)
        );
    }

    #[test]
    fn a_modulus_whose_signature_does_not_verify_is_refused() {
        // One character of the signed text changed: the signature no longer matches.
        let tampered = SIGNED_MODULUS.replacen("W2z5", "W2z6", 1);
        let challenge = SrpChallenge {
            version: SrpVersion::V4,
            signed_modulus: tampered,
            server_ephemeral: STANDARD.encode([7_u8; 256]),
            salt: STANDARD.encode([1_u8; 10]),
        };
        assert!(matches!(
            srp_proofs(&LoginPassword::new("password".to_owned()), &challenge),
            Err(SrpProofsError::ModulusRejected(_))
        ));
    }

    #[test]
    fn a_wrong_or_malformed_server_proof_does_not_match() {
        let verifier: proton_srp::SRPVerifierB64 = proton_srp::SRPAuth::generate_verifier(
            &proton_srp::RPGPVerifier::default(),
            "password",
            None,
            SIGNED_MODULUS,
        )
        .unwrap()
        .into();
        let mut server = proton_srp::ServerInteraction::new_with_modulus_extractor(
            &proton_srp::RPGPVerifier::default(),
            SIGNED_MODULUS,
            &proton_srp::ServerClientVerifier::try_from(&verifier).unwrap(),
        )
        .unwrap();
        let challenge = SrpChallenge {
            version: SrpVersion::V3,
            signed_modulus: SIGNED_MODULUS.to_owned(),
            server_ephemeral: server.generate_challenge().encode_b64(),
            salt: verifier.salt,
        };
        let proofs = srp_proofs(&LoginPassword::new("password".to_owned()), &challenge).unwrap();
        let mut genuine = STANDARD
            .decode(
                server
                    .verify_proof(
                        &proton_srp::ServerClientProof::new(
                            &proofs.client_ephemeral,
                            &proofs.client_proof,
                        )
                        .unwrap(),
                    )
                    .unwrap()
                    .encode_b64(),
            )
            .unwrap();
        assert!(proofs.server_proof_matches(&STANDARD.encode(&genuine)));
        if let Some(byte) = genuine.first_mut() {
            *byte ^= 1;
        }
        assert!(!proofs.server_proof_matches(&STANDARD.encode(&genuine)));
        assert!(!proofs.server_proof_matches("not base64!"));
        assert!(!proofs.server_proof_matches(&STANDARD.encode([0_u8; 32])));
        assert!(!format!("{proofs:?}").contains(proofs.client_proof.as_str()));
    }

    fn fixture(name: &str) -> Value {
        let text = match name {
            "account_keys" => include_str!("../tests/fixtures/account_keys.json"),
            "mailbox_password_hash" => include_str!("../tests/fixtures/mailbox_password_hash.json"),
            other => panic!("unknown fixture {other}"),
        };
        serde_json::from_str(text).unwrap()
    }

    fn text(value: &Value, pointer: &str) -> String {
        value.pointer(pointer).unwrap().as_str().unwrap().to_owned()
    }

    /// 2025-11-28: after every fixture was made.
    fn now() -> ServerTime {
        ServerTime::from_unix_seconds(1_764_288_000)
    }

    #[test]
    fn bcrypt_derivation_matches_the_official_vectors() {
        for vector in fixture("mailbox_password_hash").as_array().unwrap() {
            let password = KeyPassword::new(text(vector, "/password"));
            let salt = KeySalt::from_base64(&text(vector, "/salt")).unwrap();
            let expected = text(vector, "/hash");

            let passphrase = derive_key_passphrase(&password, &salt).unwrap();

            assert_eq!(passphrase.expose(), &expected.as_bytes()[29..]);
        }
    }

    #[test]
    fn key_salt_must_be_sixteen_bytes_of_base64() {
        assert_eq!(
            KeySalt::from_base64("not base64!"),
            Err(KeySaltFromBase64Error::NotBase64)
        );
        assert_eq!(
            KeySalt::from_base64("AAAA"),
            Err(KeySaltFromBase64Error::WrongLength(3))
        );
    }

    #[test]
    fn official_user_key_unlocks_with_the_derived_passphrase_only() {
        let vectors = fixture("account_keys");
        let key = LockedPrivateKey::from_armored(text(&vectors, "/salted_user_key/private_key"));
        let salt = KeySalt::from_base64(&text(&vectors, "/salted_user_key/key_salt")).unwrap();
        let right = KeyPassword::new(text(&vectors, "/salted_user_key/password"));
        let wrong = KeyPassword::new(text(&vectors, "/salted_user_key/wrong_password"));

        let right = derive_key_passphrase(&right, &salt).unwrap();
        let wrong = derive_key_passphrase(&wrong, &salt).unwrap();

        assert!(key.unlock(right.expose()).is_ok());
        assert_eq!(
            key.unlock(wrong.expose()).unwrap_err(),
            UnlockKeyError::WrongPassphrase
        );
    }

    #[test]
    fn official_address_token_decrypts_and_its_signature_verifies_at_server_time() {
        let vectors = fixture("account_keys");
        let user_key =
            LockedPrivateKey::from_armored(text(&vectors, "/token_user_key/private_key"))
                .unlock(text(&vectors, "/token_user_key/passphrase").as_bytes())
                .unwrap();
        let token = ArmoredMessage::from_armored(text(&vectors, "/address_key/token"));
        let signature = DetachedSignature::from_armored(text(&vectors, "/address_key/signature"));

        let plaintext = decrypt_message(&token, &[&user_key]).unwrap();

        // The web client's format: 32 random bytes, hex-encoded.
        assert_eq!(plaintext.expose().len(), 64);
        assert!(plaintext.expose().iter().all(u8::is_ascii_hexdigit));
        assert_eq!(
            verify_detached(
                plaintext.expose(),
                &signature,
                &[user_key.public_key()],
                now()
            ),
            VerificationResult::Valid
        );
        let address_key =
            LockedPrivateKey::from_armored(text(&vectors, "/address_key/private_key"));
        assert!(address_key.unlock(plaintext.expose()).is_ok());
    }

    #[test]
    fn a_signature_names_the_key_that_made_it_and_garbage_names_none() {
        let vectors = fixture("account_keys");
        let signature = DetachedSignature::from_armored(text(&vectors, "/address_key/signature"));
        let signer = LockedPrivateKey::from_armored(text(&vectors, "/token_user_key/private_key"))
            .key_ids()
            .unwrap();
        let other = LockedPrivateKey::from_armored(text(&vectors, "/address_key/private_key"))
            .key_ids()
            .unwrap();

        let issuer = signature_issuer(&signature).unwrap();

        assert!(signer.contains(&issuer));
        assert!(!other.contains(&issuer));
        assert_eq!(
            signature_issuer(&DetachedSignature::from_armored("garbage".to_owned())),
            None
        );
        assert_eq!(
            LockedPrivateKey::from_armored("garbage".to_owned()).key_ids(),
            Err(ReadKeyIdsError)
        );
    }

    #[test]
    fn signature_results_are_explicit() {
        let vectors = fixture("account_keys");
        let user_key =
            LockedPrivateKey::from_armored(text(&vectors, "/token_user_key/private_key"))
                .unlock(b"password")
                .unwrap();
        let other_key =
            LockedPrivateKey::from_armored(text(&vectors, "/salted_user_key/private_key"))
                .unlock(
                    derive_key_passphrase(
                        &KeyPassword::new("password".to_owned()),
                        &KeySalt::from_base64("6bIzN4A8bOwmsiEuCPj74g==").unwrap(),
                    )
                    .unwrap()
                    .expose(),
                )
                .unwrap();
        let token = ArmoredMessage::from_armored(text(&vectors, "/address_key/token"));
        let signature = DetachedSignature::from_armored(text(&vectors, "/address_key/signature"));
        let plaintext = decrypt_message(&token, &[&user_key]).unwrap();
        let verify = |data: &[u8], keys: &[&PublicKey], at: ServerTime| {
            verify_detached(data, &signature, keys, at)
        };

        assert_eq!(
            verify(b"other data", &[user_key.public_key()], now()),
            VerificationResult::Invalid
        );
        assert_eq!(
            verify(plaintext.expose(), &[other_key.public_key()], now()),
            VerificationResult::NoKey
        );
        // 2023-11-14, a month before the signature was made: the server clock is what counts.
        assert_ne!(
            verify(
                plaintext.expose(),
                &[user_key.public_key()],
                ServerTime::from_unix_seconds(1_700_000_000)
            ),
            VerificationResult::Valid
        );
        let not_a_signature = DetachedSignature::from_armored(String::new());
        assert_ne!(
            verify_detached(
                plaintext.expose(),
                &not_a_signature,
                &[user_key.public_key()],
                now()
            ),
            VerificationResult::Valid
        );
    }

    #[test]
    fn a_message_for_another_key_is_an_error_not_a_panic() {
        let vectors = fixture("account_keys");
        let other_key =
            LockedPrivateKey::from_armored(text(&vectors, "/token_user_key/private_key"))
                .unlock(b"password")
                .unwrap();
        let address_key =
            LockedPrivateKey::from_armored(text(&vectors, "/address_key/private_key"));
        let token = ArmoredMessage::from_armored(text(&vectors, "/address_key/token"));
        let plaintext = decrypt_message(&token, &[&other_key]).unwrap();
        let address_key = address_key.unlock(plaintext.expose()).unwrap();

        assert!(decrypt_message(&token, &[&address_key]).is_err());
        assert!(decrypt_message(&ArmoredMessage::from_armored("garbage".to_owned()), &[]).is_err());
    }

    /// Vectors of the JS SDK (`integration-tests/nodesCrypto.test.ts:37-40, 128, 196`),
    /// recomputed independently with Python's `hmac` module on 2026-11-28, plus a non-ASCII
    /// name computed the same way (no normalization: the UTF-8 bytes as typed).
    #[test]
    fn name_hash_matches_independent_vectors() {
        let key = NameHashKey(Zeroizing::new(
            b"+q1jLrJ6NiKSF/7/6eB4zgBAeUygMdTZ5rdp3WRkF+A=".to_vec(),
        ));
        for (name, expected) in [
            (
                "new folder",
                "758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a",
            ),
            (
                "changed name",
                "3b97d84974c61c722d2b2da26ba918cf910a1c8d101b0ca5914d2841d6aad12c",
            ),
            (
                "Résumé — été.txt",
                "44d9587aa58edc712c46cd3e3944f0c3a2cae1456454c5e5dbb0b4ed7d88d4fd",
            ),
        ] {
            assert_eq!(name_hash(&key, name).as_str(), expected, "{name}");
        }
        assert!(!format!("{key:?}").contains("+q1j"));
    }

    #[test]
    fn passphrases_are_44_characters_of_fresh_base64() {
        let first = random_passphrase().unwrap();
        let second = random_passphrase().unwrap();
        for passphrase in [&first, &second] {
            let bytes = passphrase.expose();
            assert_eq!(bytes.len(), 44);
            assert_eq!(STANDARD.decode(bytes).unwrap().len(), 32);
        }
        assert_ne!(first.expose(), second.expose());
    }

    #[test]
    fn a_generated_node_key_is_backdated_and_unlocks_with_its_passphrase() {
        use proton_rpgp::pgp::types::KeyDetails as _;
        let generated = generate_node_key(KeyPurpose::Folder, now()).unwrap();

        let unlocked = generated
            .locked
            .unlock(generated.passphrase.expose())
            .unwrap();
        assert!(generated.locked.unlock(b"wrong").is_err());
        let created = UnixTime::from(
            unlocked
                .secret
                .as_public_key()
                .as_signed_public_key()
                .primary_key
                .created_at(),
        );
        assert_eq!(
            created.unix_seconds(),
            now().unix_seconds() - KEY_BACKDATING_SECONDS
        );
        // What it signs at the server's time verifies at the server's time.
        let message = encrypt_signed(
            b"hash key",
            generated.unlocked.public_key(),
            None,
            &generated.unlocked,
            Compression::None,
            now(),
        )
        .unwrap();
        let (plaintext, verification) =
            decrypt_and_verify(&message, &[&unlocked], &[unlocked.public_key()], now()).unwrap();
        assert_eq!(plaintext.expose(), b"hash key");
        assert_eq!(verification, VerificationResult::Valid);
    }

    #[test]
    fn a_name_reencrypted_under_its_session_key_keeps_it() {
        let signer = generate_node_key(KeyPurpose::Folder, now())
            .unwrap()
            .unlocked;
        let old_parent = generate_node_key(KeyPurpose::Folder, now())
            .unwrap()
            .unlocked;
        let new_parent = generate_node_key(KeyPurpose::Folder, now())
            .unwrap()
            .unlocked;
        let original = encrypt_signed(
            b"a",
            old_parent.public_key(),
            None,
            &signer,
            Compression::None,
            now(),
        )
        .unwrap();
        let session_key = session_key_of(&original, &[&old_parent]).unwrap();

        let renamed = encrypt_signed(
            b"b",
            new_parent.public_key(),
            Some(&session_key),
            &signer,
            Compression::None,
            now(),
        )
        .unwrap();

        let again = session_key_of(&renamed, &[&new_parent]).unwrap();
        assert_eq!(
            again.0.export_bytes().as_ref(),
            session_key.0.export_bytes().as_ref()
        );
        assert!(session_key_of(&renamed, &[&old_parent]).is_err());
        let (plaintext, verification) =
            decrypt_and_verify(&renamed, &[&new_parent], &[signer.public_key()], now()).unwrap();
        assert_eq!(plaintext.expose(), b"b");
        assert_eq!(verification, VerificationResult::Valid);
        assert!(!format!("{session_key:?}").contains(&format!("{:?}", again.0)));
    }

    #[test]
    fn a_passphrase_comes_with_a_detached_signature_of_its_plaintext() {
        let signer = generate_node_key(KeyPurpose::Folder, now())
            .unwrap()
            .unlocked;
        let parent = generate_node_key(KeyPurpose::Folder, now())
            .unwrap()
            .unlocked;

        let (message, signature) = encrypt_with_detached_signature(
            b"passphrase",
            parent.public_key(),
            None,
            &signer,
            now(),
        )
        .unwrap();

        let (plaintext, inside) =
            decrypt_and_verify(&message, &[&parent], &[signer.public_key()], now()).unwrap();
        assert_eq!(plaintext.expose(), b"passphrase");
        assert_eq!(inside, VerificationResult::NotSigned);
        assert_eq!(
            verify_detached(b"passphrase", &signature, &[signer.public_key()], now()),
            VerificationResult::Valid
        );
    }

    /// The vectors of the C# SDK's crypto layer (`dotnet-crypto/tests/data/pgp/`, copied with
    /// their license in `tests/fixtures/dotnet-crypto/`).
    mod dotnet_vectors {
        use super::*;

        fn base64(text: &str) -> Vec<u8> {
            STANDARD.decode(text.trim()).unwrap()
        }

        fn key_v4() -> UnlockedPrivateKey {
            LockedPrivateKey::from_armored(
                include_str!("../tests/fixtures/dotnet-crypto/locked_private_key_v4.asc")
                    .to_owned(),
            )
            .unlock(include_bytes!(
                "../tests/fixtures/dotnet-crypto/passphrase.txt"
            ))
            .unwrap()
        }

        fn key_v6() -> UnlockedPrivateKey {
            LockedPrivateKey::from_armored(
                include_str!("../tests/fixtures/dotnet-crypto/locked_private_key_v6.asc")
                    .to_owned(),
            )
            .unlock(include_bytes!(
                "../tests/fixtures/dotnet-crypto/passphrase.txt"
            ))
            .unwrap()
        }

        fn token() -> Vec<u8> {
            base64(include_str!(
                "../tests/fixtures/dotnet-crypto/session_key_token.b64"
            ))
        }

        /// The `SEIPDv1` session key of the vectors: `session_key_token`, AES-256
        /// (`PgpSamples.cs:46`).
        fn token_key() -> SessionKey {
            SessionKey(proton_rpgp::SessionKey::new_for_seipdv1(
                &token(),
                proton_rpgp::pgp::crypto::sym::SymmetricKeyAlgorithm::AES256,
            ))
        }

        #[test]
        fn a_v3_key_packet_gives_an_aes256_seipdv1_content_key() {
            let key_packet = base64(include_str!(
                "../tests/fixtures/dotnet-crypto/key_packet_v4.b64"
            ));

            let session_key = decrypt_content_key(&key_packet, &key_v4()).unwrap();

            // The C# SDK's own test only checks that it decrypts (`PgpDecrypterTest.cs:7-19`).
            assert_eq!(
                session_key.0.algorithm(),
                Some(proton_rpgp::pgp::crypto::sym::SymmetricKeyAlgorithm::AES256)
            );
            assert_eq!(session_key.0.export_bytes().as_ref().len(), 32);
            assert!(decrypt_content_key(&key_packet, &key_v6()).is_err());
            assert!(decrypt_content_key(b"not a key packet", &key_v4()).is_err());
        }

        /// `data_packet` and `long_data_packet` are both under the token key, `SEIPDv1`
        /// (`PgpDecrypterTest.cs:69-76`; checked here for the short one).
        #[test]
        fn seipdv1_data_packets_decrypt_with_their_session_key() {
            for (data_packet, plaintext) in [
                (
                    include_str!("../tests/fixtures/dotnet-crypto/data_packet.b64"),
                    &include_bytes!("../tests/fixtures/dotnet-crypto/plain_text.txt")[..],
                ),
                (
                    include_str!("../tests/fixtures/dotnet-crypto/long_data_packet.b64"),
                    &include_bytes!("../tests/fixtures/dotnet-crypto/long_plain_text.txt")[..],
                ),
            ] {
                let data_packet = base64(data_packet);
                // A SEIPD packet of version 1 (RFC 9580 § 5.13.1).
                assert_eq!(data_packet.first().map(|tag| tag & 0x3f), Some(18));

                assert_eq!(
                    decrypt_block(&data_packet, &token_key()).unwrap(),
                    plaintext
                );
            }
        }

        #[test]
        fn a_v6_key_packet_gives_the_same_key_for_seipdv2() {
            let key_packet = base64(include_str!(
                "../tests/fixtures/dotnet-crypto/key_packet_v6.b64"
            ));

            let session_key = decrypt_content_key(&key_packet, &key_v6()).unwrap();

            assert_eq!(session_key.0.export_bytes().as_ref(), token().as_slice());
            assert!(decrypt_content_key(&key_packet, &key_v4()).is_err());
        }

        #[test]
        fn a_seipdv2_data_packet_decrypts_with_its_session_key() {
            let message = EncryptedMessage::from_armor(include_bytes!(
                "../tests/fixtures/dotnet-crypto/encrypted_aead_message_unsigned.asc"
            ))
            .unwrap();
            let key_packets = message.as_key_packets().unwrap();
            let data_packet = message.as_data_packet().unwrap();
            // A SEIPD packet of version 2 (RFC 9580 § 5.13.2), new packet format, tag 18.
            assert_eq!(data_packet.first().map(|tag| tag & 0x3f), Some(18));

            let session_key = decrypt_content_key(key_packets, &key_v6()).unwrap();

            assert_eq!(
                decrypt_block(data_packet, &session_key).unwrap(),
                include_bytes!("../tests/fixtures/dotnet-crypto/plain_text.txt")
            );
            // The AEAD tags catch what the MDC catches in SEIPDv1.
            let mut altered = data_packet.to_vec();
            let last = altered.len() - 1;
            altered[last] ^= 0x01;
            assert!(decrypt_block(&altered, &session_key).is_err());
            assert!(decrypt_block(&data_packet[..data_packet.len() - 17], &session_key).is_err());
        }

        #[test]
        fn an_altered_or_truncated_block_is_an_error_never_shorter_plaintext() {
            let session_key = token_key();
            let long = base64(include_str!(
                "../tests/fixtures/dotnet-crypto/long_data_packet.b64"
            ));
            let mut altered = long.clone();
            let middle = altered.len() / 2;
            altered[middle] ^= 0x01;

            assert!(decrypt_block(&altered, &session_key).is_err());
            assert!(decrypt_block(&long[..long.len() - 10], &session_key).is_err());
            assert!(decrypt_block(&long[..long.len() / 2], &session_key).is_err());
            assert!(decrypt_block(&[], &session_key).is_err());
        }

        #[test]
        fn the_content_key_signature_covers_the_raw_session_key() {
            let key_packet = base64(include_str!(
                "../tests/fixtures/dotnet-crypto/key_packet_v4.b64"
            ));
            let key = key_v4();
            let session_key = decrypt_content_key(&key_packet, &key).unwrap();
            let signature = Signer::new(DEFAULT_PROFILE.clone())
                .with_signing_key(&key.secret)
                .at_date(CheckUnixTime::new(1_764_288_000))
                .sign_detached(session_key.0.export_bytes().as_ref(), DataEncoding::Armored)
                .unwrap();
            let signature = DetachedSignature(String::from_utf8(signature).unwrap());

            assert_eq!(
                verify_content_key(&session_key, &signature, &[key.public_key()], now()),
                VerificationResult::Valid
            );
            assert_eq!(
                verify_content_key(&session_key, &signature, &[key_v6().public_key()], now()),
                VerificationResult::NoKey
            );
        }
    }

    #[test]
    fn malformed_keys_are_reported_as_such() {
        assert_eq!(
            LockedPrivateKey::from_armored("not a key".to_owned())
                .unlock(b"password")
                .unwrap_err(),
            UnlockKeyError::Malformed
        );
    }

    #[test]
    fn debug_output_never_shows_secrets() {
        let vectors = fixture("account_keys");
        let armored = text(&vectors, "/token_user_key/private_key");
        let locked = LockedPrivateKey::from_armored(armored.clone());
        let unlocked = locked.unlock(b"password").unwrap();
        let token = ArmoredMessage::from_armored(text(&vectors, "/address_key/token"));
        let plaintext = decrypt_message(&token, &[&unlocked]).unwrap();
        let token_text = String::from_utf8(plaintext.expose().to_vec()).unwrap();
        let password = KeyPassword::new("hunter2-hunter2".to_owned());

        let shown = format!(
            "{locked:?} {unlocked:?} {:?} {plaintext:?} {password:?} {token:?} {:?}",
            unlocked.public_key(),
            KeySalt::from_base64("6bIzN4A8bOwmsiEuCPj74g==").unwrap(),
        );

        assert!(!shown.contains(&token_text), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("BEGIN PGP"), "{shown}");
        assert!(!shown.contains("6bIzN4A8"), "{shown}");
        assert!(shown.contains("<redacted>"));
    }
}
