//! Test-account factory: user keys, address keys, tokens and signatures, made directly with
//! `proton_rpgp` the way the web client makes them (`refs/WebClients/packages/shared/lib/keys/
//! addressKeys.ts`), and never with pdrive's own `crypto` module, so that the two
//! implementations check each other.

use std::hash::{BuildHasher, RandomState};
use std::time::{SystemTime, UNIX_EPOCH};

use proton_rpgp::{
    AsPublicKeyRef as _, DEFAULT_PROFILE, DataEncoding, Encryptor, KeyGenerationType, KeyGenerator,
    PrivateKey, Signer, UnixTime,
};

/// A user key as `core/v4/users` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeUserKey {
    pub id: String,
    /// Armored, locked by the key passphrase.
    pub private_key: String,
    pub primary: bool,
    pub active: bool,
}

/// An address key as `core/v4/addresses` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAddressKey {
    pub id: String,
    /// Armored, locked by the token's plaintext (or by the key passphrase for a legacy key).
    pub private_key: String,
    pub token: Option<String>,
    pub signature: Option<String>,
    pub primary: bool,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAddress {
    pub id: String,
    pub email: String,
    /// 0 disabled, 1 enabled, 2 being deleted.
    pub status: i64,
    pub order: i64,
    pub keys: Vec<FakeAddressKey>,
}

/// An unlocked key the test keeps to make further keys (encrypt a token to it, sign with it).
#[derive(Clone)]
pub struct KeyMaterial(pub(crate) PrivateKey);

/// Another Proton user, as `core/v4/keys/all` describes them: a collaborator who signs what they
/// write in a shared folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeOtherUser {
    pub email: String,
    /// Armored public keys with their `Flags` (bit 1: not compromised, bit 2: not obsolete).
    pub public_keys: Vec<(String, i64)>,
}

/// Another user with one key, not compromised, and that key, to sign with.
pub fn other_user(email: &str) -> Result<(FakeOtherUser, KeyMaterial), KeyFactoryError> {
    let key = generate(email)?;
    let armored = key
        .as_public_key()
        .export(DataEncoding::Armored)
        .map_err(|error| KeyFactoryError(error.to_string()))?;
    let armored = String::from_utf8(armored).map_err(|error| KeyFactoryError(error.to_string()))?;
    Ok((
        FakeOtherUser {
            email: email.to_owned(),
            public_keys: vec![(armored, 3)],
        },
        KeyMaterial(key),
    ))
}

#[derive(Debug)]
pub struct KeyFactoryError(pub String);

impl std::fmt::Display for KeyFactoryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "cannot make a test key: {}", self.0)
    }
}

impl std::error::Error for KeyFactoryError {}

/// A node or share key as both SDKs make it: ECC, user ID `Drive key <no-reply@proton.me>`
/// (`CS/Cryptography/CryptoGenerator.cs:23-26`).
pub(crate) fn generate_drive_key() -> Result<PrivateKey, KeyFactoryError> {
    generate_with_user_id("Drive key", "no-reply@proton.me")
}

fn generate(email: &str) -> Result<PrivateKey, KeyFactoryError> {
    generate_with_user_id(email, email)
}

fn generate_with_user_id(name: &str, email: &str) -> Result<PrivateKey, KeyFactoryError> {
    // Dated an hour ago, like a key made at sign-up: a key "from the future" would be refused
    // by any verifier whose clock is a little behind.
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| KeyFactoryError(error.to_string()))?
        .as_secs()
        .saturating_sub(3600);
    KeyGenerator::new(DEFAULT_PROFILE.clone())
        .with_user_id(name, email)
        .with_key_type(KeyGenerationType::ECC)
        .at_date(UnixTime::new(created))
        .generate()
        .map_err(|error| KeyFactoryError(error.to_string()))
}

pub(crate) fn lock(key: &PrivateKey, passphrase: &[u8]) -> Result<String, KeyFactoryError> {
    let armored = key
        .export(&DEFAULT_PROFILE, passphrase, DataEncoding::Armored)
        .map_err(|error| KeyFactoryError(error.to_string()))?;
    String::from_utf8(armored).map_err(|error| KeyFactoryError(error.to_string()))
}

/// 32 random bytes, hex-encoded: the shape of the web client's address key tokens. Randomness
/// from the standard library's hasher seeds is plenty for a test passphrase.
pub(crate) fn random_token() -> String {
    let [a, b, c, d] = [0_u8, 1, 2, 3].map(|part| RandomState::new().hash_one(part));
    format!("{a:016x}{b:016x}{c:016x}{d:016x}")
}

/// A primary, active user key locked by `key_passphrase`.
pub fn user_key(
    id: &str,
    email: &str,
    key_passphrase: &[u8],
) -> Result<(FakeUserKey, KeyMaterial), KeyFactoryError> {
    let key = generate(email)?;
    let fake = FakeUserKey {
        id: id.to_owned(),
        private_key: lock(&key, key_passphrase)?,
        primary: true,
        active: true,
    };
    Ok((fake, KeyMaterial(key)))
}

/// A primary, active address key in the current format: locked by a random token, the token
/// encrypted to `encrypt_to` and signed by `sign_with` (both the user key, normally).
pub fn address_key(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    sign_with: &KeyMaterial,
) -> Result<FakeAddressKey, KeyFactoryError> {
    address_key_with_material(id, email, encrypt_to, sign_with).map(|(key, _)| key)
}

/// [`address_key`], with the unlocked key kept to make the account's Drive tree.
pub(crate) fn address_key_with_material(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    sign_with: &KeyMaterial,
) -> Result<(FakeAddressKey, KeyMaterial), KeyFactoryError> {
    let key = generate(email)?;
    let token = random_token();
    let encrypted = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(encrypt_to.0.as_public_key())
        .encrypt_raw(token.as_bytes(), DataEncoding::Armored)
        .map_err(|error| KeyFactoryError(error.to_string()))?;
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(&sign_with.0)
        .sign_detached(token.as_bytes(), DataEncoding::Armored)
        .map_err(|error| KeyFactoryError(error.to_string()))?;
    let fake = FakeAddressKey {
        id: id.to_owned(),
        private_key: lock(&key, token.as_bytes())?,
        token: Some(
            String::from_utf8(encrypted).map_err(|error| KeyFactoryError(error.to_string()))?,
        ),
        signature: Some(
            String::from_utf8(signature).map_err(|error| KeyFactoryError(error.to_string()))?,
        ),
        primary: true,
        active: true,
    };
    Ok((fake, KeyMaterial(key)))
}

/// A primary, active address key in the legacy format: no token, locked by the key passphrase.
pub fn legacy_address_key(
    id: &str,
    email: &str,
    key_passphrase: &[u8],
) -> Result<FakeAddressKey, KeyFactoryError> {
    let key = generate(email)?;
    Ok(FakeAddressKey {
        id: id.to_owned(),
        private_key: lock(&key, key_passphrase)?,
        token: None,
        signature: None,
        primary: true,
        active: true,
    })
}
