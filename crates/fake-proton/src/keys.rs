//! Test-account factory: user keys, address keys, tokens and signatures, made directly with
//! `proton_rpgp` the way the web client makes them
//! (<https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/keys/addressKeys.ts>),
//! and never with pdrive's own `crypto` module, so that the two implementations check each other.

use std::hash::{BuildHasher, RandomState};
use std::string::FromUtf8Error;
use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};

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
    /// [V] bit 1: not compromised (may verify), bit 2: not obsolete (may encrypt); 3 for a sound
    /// key.
    pub flags: i64,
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

#[derive(Debug, thiserror::Error)]
pub enum SignDetachedError {
    #[error("cannot sign")]
    Signature(#[source] Box<proton_rpgp::Error>),
    #[error("an armored signature is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
}

impl KeyMaterial {
    /// An armored detached signature of `data`: what Proton applications other than Drive
    /// store in clear beside the data the same keys signed (Calendar's signed parts by the
    /// address key, Contacts' signed cards by the user key).
    pub fn sign_detached(&self, data: &[u8]) -> Result<String, SignDetachedError> {
        let signature = Signer::new(DEFAULT_PROFILE.clone())
            .with_signing_key(&self.0)
            .sign_detached(data, DataEncoding::Armored)
            .map_err(|error| SignDetachedError::Signature(Box::new(error)))?;
        String::from_utf8(signature).map_err(SignDetachedError::NotUtf8)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot make the other user's key")]
pub struct OtherUserError(#[from] GenerateKeyError);

/// The key of another Proton user (or of anyone posing as one): a key the server alone could
/// vouch for.
pub fn other_user(email: &str) -> Result<KeyMaterial, OtherUserError> {
    Ok(KeyMaterial(generate_key(email, email)?))
}

#[derive(Debug, thiserror::Error)]
pub enum GenerateKeyError {
    #[error("the system clock is before 1970")]
    Clock(#[source] SystemTimeError),
    #[error("cannot generate a test key")]
    Generation(#[source] Box<proton_rpgp::Error>),
}

/// An ECC key with the user ID `name <email>`.
pub(crate) fn generate_key(name: &str, email: &str) -> Result<PrivateKey, GenerateKeyError> {
    // Dated an hour ago, like a key made at sign-up: a key "from the future" would be refused
    // by any verifier whose clock is a little behind.
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(GenerateKeyError::Clock)?
        .as_secs()
        .saturating_sub(3600);
    KeyGenerator::new(DEFAULT_PROFILE.clone())
        .with_user_id(name, email)
        .with_key_type(KeyGenerationType::ECC)
        .at_date(UnixTime::new(created))
        .generate()
        .map_err(|error| GenerateKeyError::Generation(Box::new(error)))
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("cannot lock the key")]
    Export(#[source] Box<proton_rpgp::Error>),
    #[error("the armored locked key is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
}

pub(crate) fn lock(key: &PrivateKey, passphrase: &[u8]) -> Result<String, LockError> {
    let armored = key
        .export(&DEFAULT_PROFILE, passphrase, DataEncoding::Armored)
        .map_err(|error| LockError::Export(Box::new(error)))?;
    String::from_utf8(armored).map_err(LockError::NotUtf8)
}

/// 32 random bytes, hex-encoded: the shape of the web client's address key tokens. Randomness
/// from the standard library's hasher seeds is plenty for a test passphrase.
pub(crate) fn random_token() -> String {
    let [a, b, c, d] = [0_u8, 1, 2, 3].map(|part| RandomState::new().hash_one(part));
    format!("{a:016x}{b:016x}{c:016x}{d:016x}")
}

/// 32 random bytes in standard base64 with padding: the shape of the share and node
/// passphrases and of the JS SDK's hash keys (P1 of docs/protocol/03-cryptography.md).
pub(crate) fn random_passphrase() -> String {
    use base64::Engine as _;
    let bytes: Vec<u8> = [0_u8, 1, 2, 3]
        .iter()
        .flat_map(|part| RandomState::new().hash_one(part).to_le_bytes())
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[derive(Debug, thiserror::Error)]
pub enum UserKeyError {
    #[error("cannot make the user key")]
    Key(#[from] GenerateKeyError),
    #[error("cannot lock the user key")]
    Lock(#[from] LockError),
}

/// A primary, active user key locked by `key_passphrase`.
pub fn user_key(
    id: &str,
    email: &str,
    key_passphrase: &[u8],
) -> Result<(FakeUserKey, KeyMaterial), UserKeyError> {
    let key = generate_key(email, email)?;
    let fake = FakeUserKey {
        id: id.to_owned(),
        private_key: lock(&key, key_passphrase)?,
        primary: true,
        active: true,
    };
    Ok((fake, KeyMaterial(key)))
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct AddressKeyError(#[from] AddressKeyWithMaterialError);

/// A primary, active address key in the current format: locked by a random token, the token
/// encrypted to `encrypt_to` and signed by `sign_with` (both the user key, normally).
pub fn address_key(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    sign_with: &KeyMaterial,
) -> Result<FakeAddressKey, AddressKeyError> {
    Ok(address_key_with_material(id, email, encrypt_to, sign_with).map(|(key, _)| key)?)
}

#[derive(Debug, thiserror::Error)]
pub enum AddressKeyWithMaterialError {
    #[error("cannot make the address key")]
    Key(#[from] GenerateKeyError),
    #[error("cannot encrypt the address key's token")]
    TokenEncryption(#[source] Box<proton_rpgp::Error>),
    #[error("cannot sign the address key's token")]
    TokenSignature(#[source] Box<proton_rpgp::Error>),
    #[error("an armored token or signature is not UTF-8")]
    NotUtf8(#[source] FromUtf8Error),
    #[error("cannot lock the address key")]
    Lock(#[from] LockError),
}

/// [`address_key`], with the unlocked key kept to make the account's Drive tree.
pub(crate) fn address_key_with_material(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    sign_with: &KeyMaterial,
) -> Result<(FakeAddressKey, KeyMaterial), AddressKeyWithMaterialError> {
    let token = random_token();
    let signature = Signer::new(DEFAULT_PROFILE.clone())
        .with_signing_key(&sign_with.0)
        .sign_detached(token.as_bytes(), DataEncoding::Armored)
        .map_err(|error| AddressKeyWithMaterialError::TokenSignature(Box::new(error)))?;
    address_key_with_token(
        id,
        email,
        encrypt_to,
        &token,
        &String::from_utf8(signature).map_err(AddressKeyWithMaterialError::NotUtf8)?,
    )
}

/// An address key locked by `token`, which is encrypted to `encrypt_to` and served with
/// `signature`: a key the server made, with a token signature it took from elsewhere.
pub fn address_key_with_token(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    token: &str,
    signature: &str,
) -> Result<(FakeAddressKey, KeyMaterial), AddressKeyWithMaterialError> {
    let key = generate_key(email, email)?;
    let encrypted = Encryptor::new(DEFAULT_PROFILE.clone())
        .with_encryption_key(encrypt_to.0.as_public_key())
        .encrypt_raw(token.as_bytes(), DataEncoding::Armored)
        .map_err(|error| AddressKeyWithMaterialError::TokenEncryption(Box::new(error)))?;
    let fake = FakeAddressKey {
        id: id.to_owned(),
        private_key: lock(&key, token.as_bytes())?,
        token: Some(String::from_utf8(encrypted).map_err(AddressKeyWithMaterialError::NotUtf8)?),
        signature: Some(signature.to_owned()),
        primary: true,
        active: true,
        flags: 3,
    };
    Ok((fake, KeyMaterial(key)))
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct InactiveAddressKeyError(#[from] AddressKeyWithMaterialError);

/// A former address key, as a password reset leaves it: inactive, no longer primary, its token
/// encrypted to `encrypt_to` and signed by `sign_with` (the user key of that time, normally
/// inactive too, or gone). With its unlocked key, to sign what it signed back then.
pub fn inactive_address_key(
    id: &str,
    email: &str,
    encrypt_to: &KeyMaterial,
    sign_with: &KeyMaterial,
) -> Result<(FakeAddressKey, KeyMaterial), InactiveAddressKeyError> {
    let (key, material) = address_key_with_material(id, email, encrypt_to, sign_with)?;
    Ok((
        FakeAddressKey {
            primary: false,
            active: false,
            ..key
        },
        material,
    ))
}

#[derive(Debug, thiserror::Error)]
pub enum LegacyAddressKeyError {
    #[error("cannot make the address key")]
    Key(#[from] GenerateKeyError),
    #[error("cannot lock the address key")]
    Lock(#[from] LockError),
}

/// A primary, active address key in the legacy format: no token, locked by the key passphrase.
pub fn legacy_address_key(
    id: &str,
    email: &str,
    key_passphrase: &[u8],
) -> Result<FakeAddressKey, LegacyAddressKeyError> {
    let key = generate_key(email, email)?;
    Ok(FakeAddressKey {
        id: id.to_owned(),
        private_key: lock(&key, key_passphrase)?,
        token: None,
        signature: None,
        primary: true,
        active: true,
        flags: 3,
    })
}
