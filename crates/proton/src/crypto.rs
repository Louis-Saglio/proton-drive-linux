//! The only module that imports `proton_rpgp` and `proton_srp`.
//!
//! It exposes the operations pdrive needs on its own types, so that a change of Proton's
//! cryptographic model (Crypto v2) or of the library's API stays confined here. Every type that
//! holds secret material has a redacting `Debug` and no `Display`.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use proton_rpgp::{
    AsPublicKeyRef as _, CheckUnixTime, DEFAULT_PROFILE, DataEncoding, Decryptor, KeyLock,
    KeyOperationError, VerificationError, Verifier,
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
                other => UnlockKeyError::Other(other.to_string()),
            })?;
        let public = PublicKey(secret.as_public_key().clone());
        Ok(UnlockedPrivateKey { secret, public })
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

/// Decrypts a message signed inside (names, hash keys, extended attributes) and checks that
/// signature with `verification_keys`. A bad signature is reported, never an error: the
/// official clients still show the data (note 02 § 6.4).
pub(crate) fn decrypt_and_verify(
    message: &ArmoredMessage,
    decryption_keys: &[&UnlockedPrivateKey],
    verification_keys: &[&PublicKey],
    now: ServerTime,
) -> Result<(Plaintext, VerificationResult), DecryptMessageError> {
    let decrypted = Decryptor::new(DEFAULT_PROFILE.clone())
        .with_decryption_keys(decryption_keys.iter().map(|key| &key.secret))
        .with_verification_keys(verification_keys.iter().map(|key| &key.0))
        .at_date(verification_date(now))
        .decrypt(message.0.as_bytes(), DataEncoding::Armored)
        .map_err(|error| DecryptMessageError(error.to_string()))?;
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
    // The official clients decode the passphrase as strict UTF-8 (note 02 § 4.4).
    #[error("its passphrase is not UTF-8 text")]
    PassphraseNotText,
    #[error(transparent)]
    Key(UnlockKeyError),
}

/// Unlocks a share or node key whose passphrase is a message encrypted to `decryption_keys`
/// (the parent's key) with a detached signature (sequence S-KEY, note 02 § 4.4). The result of
/// the signature check comes with the key; it never prevents the unlocking.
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
        Some(signature) => verify_detached(plaintext.expose(), signature, verification_keys, now),
        None => VerificationResult::NotSigned,
    };
    let unlocked = key
        .unlock(plaintext.expose())
        .map_err(UnlockWithEncryptedPassphraseError::Key)?;
    Ok((unlocked, verification))
}

/// The key of a folder's `NameHash`es: opaque bytes, used as they decrypt (the JS SDK makes
/// 44 base64 characters, the C# SDK 32 raw bytes; both coexist, note 02 § 7.2).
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

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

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
