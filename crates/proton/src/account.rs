//! The Proton account behind the session: identity, storage, and the key chain that every Drive
//! key hangs from (user keys, then address keys).

use serde::Deserialize;

use crate::api::{Route, ServerTime};
use crate::crypto::{
    ArmoredMessage, DecryptMessageError, DetachedSignature, LockedPrivateKey, PublicKey,
    SignerKeyId, UnlockKeyError, UnlockedPrivateKey, VerificationResult, decrypt_message,
    verify_detached,
};
use crate::session::{AuthenticatedClient, KeyPassphrase, RequestError};

pub mod login;

/// Account name as Proton shows it (the username, or the address for accounts without one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountName(String);

impl AccountName {
    /// As a session store kept it (the name of the account it belongs to).
    #[must_use]
    pub fn new(name: String) -> Self {
        Self(name)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ByteCount(u64);

impl ByteCount {
    #[must_use]
    pub fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Opaque identifier of a user or address key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyId(String);

impl KeyId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `Active` of a key. Inactive keys are kept by Proton for reactivation only: "they are not
/// trusted, and should not be unlocked" (`api-core-types.ts:8066-8070`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Active,
    Inactive,
}

/// `Primary` of a user or address key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRole {
    Primary,
    Secondary,
}

/// A user key as `core/v4/users` lists it, still locked by the key passphrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedUserKey {
    id: KeyId,
    private_key: LockedPrivateKey,
    role: KeyRole,
    state: KeyState,
}

impl LockedUserKey {
    #[must_use]
    pub fn id(&self) -> &KeyId {
        &self.id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub name: AccountName,
    /// Storage used by the whole account (all products share one quota).
    pub used_space: ByteCount,
    pub max_space: ByteCount,
    /// In the API's order, which is the order of preference.
    pub keys: Vec<LockedUserKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UsersResponse {
    user: RawUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUser {
    name: Option<String>,
    email: Option<String>,
    used_space: u64,
    max_space: u64,
    // Absent for an account that never had keys; such an account cannot use Drive, which the
    // unlocking step reports.
    #[serde(default)]
    keys: Vec<RawUserKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUserKey {
    #[serde(rename = "ID")]
    id: String,
    private_key: String,
    primary: i64,
    active: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadUserInfoError {
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from core/v4/users (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error("the Proton account has neither a name nor an address")]
    Nameless,
}

/// The body of `GET core/v4/users`.
fn read_user_info(body: &[u8]) -> Result<UserInfo, ReadUserInfoError> {
    let response: UsersResponse =
        serde_json::from_slice(body).map_err(|error| ReadUserInfoError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    let user = response.user;
    let name = [user.name, user.email]
        .into_iter()
        .flatten()
        .find(|candidate| !candidate.is_empty())
        .ok_or(ReadUserInfoError::Nameless)?;
    Ok(UserInfo {
        name: AccountName(name),
        used_space: ByteCount(user.used_space),
        max_space: ByteCount(user.max_space),
        keys: user
            .keys
            .into_iter()
            .map(|key| LockedUserKey {
                id: KeyId(key.id),
                private_key: LockedPrivateKey::from_armored(key.private_key),
                role: key_role(key.primary),
                state: key_state(key.active),
            })
            .collect(),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum FetchUserInfoError {
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Read(ReadUserInfoError),
}

/// `GET core/v4/users`.
pub fn fetch_user_info(client: &AuthenticatedClient) -> Result<UserInfo, FetchUserInfoError> {
    let body = client
        .request(&Route::USERS, None)
        .map_err(FetchUserInfoError::Request)?;
    read_user_info(&body).map_err(FetchUserInfoError::Read)
}

/// The key the official clients encrypt and sign with: the first active key flagged `Primary`
/// (go-proton-api `keyring.go:126-134`), or else the first active one (the web client's order,
/// `keys.ts:22-31`; both coincide on a sound account). `flags` gives a key's role and state.
fn primary_among<K>(keys: &[K], flags: impl Fn(&K) -> (KeyRole, KeyState)) -> Option<&K> {
    let mut active = keys
        .iter()
        .filter(|key| matches!(flags(key), (_, KeyState::Active)));
    active
        .clone()
        .find(|key| matches!(flags(key), (KeyRole::Primary, _)))
        .or_else(|| active.next())
}

/// The user key whose unlocking proves the key passphrase.
fn primary_user_key(keys: &[LockedUserKey]) -> Option<&LockedUserKey> {
    primary_among(keys, |key| (key.role, key.state))
}

fn key_state(active: i64) -> KeyState {
    if active == 1 {
        KeyState::Active
    } else {
        KeyState::Inactive
    }
}

fn key_role(primary: i64) -> KeyRole {
    if primary == 1 {
        KeyRole::Primary
    } else {
        KeyRole::Secondary
    }
}

/// Opaque identifier of an address.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct AddressId(String);

impl AddressId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAddress(String);

impl EmailAddress {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `Status` of an address (`api-core-types.ts:8251-8338`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressStatus {
    Disabled,
    Enabled,
    Deleting,
    /// A value this version does not know: treated as not usable for signing.
    Other(i64),
}

/// How the passphrase of an address key is obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AddressKeyProtection {
    /// Current format: a random passphrase encrypted to the user keys and signed by them.
    Token {
        token: ArmoredMessage,
        signature: DetachedSignature,
    },
    /// A token without signature belongs to an organization-managed key: not supported.
    UnsignedToken,
    /// Legacy format: the address key is locked by the key passphrase itself.
    KeyPassphrase,
}

/// Whether a decrypted address-key token has the shape Proton generates: 64 hexadecimal
/// characters (docs/protocol/02-authentication.md § Address keys). Checked before the token's
/// signature counts: the user keys also sign data the server holds in clear (Proton Contacts'
/// signed cards), and a signature carries no context, so a signature over such data must not
/// let a key the server made unlock as the account's.
fn is_generated_token(plaintext: &[u8]) -> bool {
    plaintext.len() == 64 && plaintext.iter().all(u8::is_ascii_hexdigit)
}

/// Bit 1 of an address key's `Flags`: set while the key may verify signatures; Proton clears it
/// when the key is compromised (docs/protocol/02-authentication.md § Address keys).
const KEY_FLAG_NOT_COMPROMISED: i64 = 1;

/// What an address key's `Flags` say about verifying with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compromise {
    NotCompromised,
    /// Flagged compromised, or no `Flags` at all: it may still decrypt, never verify.
    Compromised,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LockedAddressKey {
    id: KeyId,
    private_key: LockedPrivateKey,
    protection: AddressKeyProtection,
    role: KeyRole,
    state: KeyState,
    compromise: Compromise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LockedAddress {
    id: AddressId,
    email: EmailAddress,
    status: AddressStatus,
    keys: Vec<LockedAddressKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AddressesResponse {
    addresses: Vec<RawAddress>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAddress {
    #[serde(rename = "ID")]
    id: String,
    email: String,
    status: i64,
    #[serde(default)]
    order: Option<i64>,
    #[serde(default)]
    keys: Vec<RawAddressKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAddressKey {
    #[serde(rename = "ID")]
    id: String,
    private_key: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    // Absent: no key is flagged, and the first active one is the primary.
    #[serde(default)]
    primary: i64,
    active: i64,
    #[serde(default)]
    flags: Option<i64>,
}

/// Addresses in the order of preference: by `Order`, as go-proton-api sorts them
/// (`address.go:23-25`); the API's order is kept between equal or missing values.
fn locked_addresses(raw: Vec<RawAddress>) -> Vec<LockedAddress> {
    let mut raw = raw;
    raw.sort_by_key(|address| address.order.unwrap_or(i64::MAX));
    raw.into_iter()
        .map(|address| LockedAddress {
            id: AddressId(address.id),
            email: EmailAddress(address.email),
            status: match address.status {
                0 => AddressStatus::Disabled,
                1 => AddressStatus::Enabled,
                2 => AddressStatus::Deleting,
                other => AddressStatus::Other(other),
            },
            keys: address
                .keys
                .into_iter()
                .map(|key| {
                    // go-proton-api sends absent values as empty strings: same meaning.
                    let token = key.token.filter(|value| !value.is_empty());
                    let signature = key.signature.filter(|value| !value.is_empty());
                    LockedAddressKey {
                        id: KeyId(key.id),
                        private_key: LockedPrivateKey::from_armored(key.private_key),
                        protection: match (token, signature) {
                            (Some(token), Some(signature)) => AddressKeyProtection::Token {
                                token: ArmoredMessage::from_armored(token),
                                signature: DetachedSignature::from_armored(signature),
                            },
                            (Some(_), None) => AddressKeyProtection::UnsignedToken,
                            (None, _) => AddressKeyProtection::KeyPassphrase,
                        },
                        role: key_role(key.primary),
                        state: key_state(key.active),
                        compromise: match key.flags {
                            Some(flags) if flags & KEY_FLAG_NOT_COMPROMISED != 0 => {
                                Compromise::NotCompromised
                            }
                            _ => Compromise::Compromised,
                        },
                    }
                })
                .collect(),
        })
        .collect()
}

#[derive(Debug)]
pub struct UnlockedUserKey {
    id: KeyId,
    key: UnlockedPrivateKey,
}

impl UnlockedUserKey {
    #[must_use]
    pub fn id(&self) -> &KeyId {
        &self.id
    }

    #[must_use]
    pub fn key(&self) -> &UnlockedPrivateKey {
        &self.key
    }
}

#[derive(Debug)]
pub struct UnlockedAddressKey {
    id: KeyId,
    key: UnlockedPrivateKey,
}

impl UnlockedAddressKey {
    #[must_use]
    pub fn id(&self) -> &KeyId {
        &self.id
    }

    #[must_use]
    pub fn key(&self) -> &UnlockedPrivateKey {
        &self.key
    }
}

/// The public part of an address key that chains to the key passphrase: unlocked by pdrive with
/// a token a user key signed (or, for a legacy key, with the key passphrase itself), and not
/// flagged compromised. Only this module makes one, so that no signature by an own address is
/// ever checked against a key the server merely listed.
#[derive(Debug, Clone)]
pub struct AuthenticatedPublicKey(PublicKey);

impl AuthenticatedPublicKey {
    #[must_use]
    pub fn public_key(&self) -> &PublicKey {
        &self.0
    }
}

/// An address with those of its active keys that could be unlocked.
#[derive(Debug)]
pub struct UnlockedAddress {
    id: AddressId,
    email: EmailAddress,
    status: AddressStatus,
    keys: Vec<UnlockedAddressKey>,
    verification_keys: Vec<AuthenticatedPublicKey>,
    /// The key IDs of its inactive keys: see [`UnlockedAddress::is_retired`].
    retired_key_ids: Vec<SignerKeyId>,
    /// The key IDs of its keys flagged compromised: see [`UnlockedAddress::is_compromised`].
    compromised_key_ids: Vec<SignerKeyId>,
    /// The active key flagged primary (else the first active one), whether or not it could be
    /// unlocked: signing with another key than the one the official clients would choose is not
    /// an option.
    primary_key_id: Option<KeyId>,
}

impl UnlockedAddress {
    #[must_use]
    pub fn id(&self) -> &AddressId {
        &self.id
    }

    #[must_use]
    pub fn email(&self) -> &EmailAddress {
        &self.email
    }

    #[must_use]
    pub fn status(&self) -> AddressStatus {
        self.status
    }

    #[must_use]
    pub fn keys(&self) -> &[UnlockedAddressKey] {
        &self.keys
    }

    /// What verifies a signature by this address: its keys that pdrive unlocked through the
    /// key passphrase, in the API's order, less those flagged compromised. An inactive key, or
    /// one that did not unlock, verifies nothing: the server alone vouches for it, and a key it
    /// planted would otherwise sign as the user. What an old key signed reads again once the
    /// user reactivates it (a reactivated key is active and unlocks like the others); until
    /// then [`UnlockedAddress::is_retired`] names it.
    #[must_use]
    pub fn verification_keys(&self) -> &[AuthenticatedPublicKey] {
        &self.verification_keys
    }

    /// Whether `signer` is the key ID of one of the address's inactive keys: a key a password
    /// reset retired and nobody reactivated. Names a signature, never makes it valid.
    #[must_use]
    pub fn is_retired(&self, signer: SignerKeyId) -> bool {
        self.retired_key_ids.contains(&signer)
    }

    /// Whether the address has inactive keys at all: what a password reset leaves.
    #[must_use]
    pub fn has_retired_keys(&self) -> bool {
        !self.retired_key_ids.is_empty()
    }

    /// Whether `signer` is the key ID of one of the address's keys flagged compromised. Like
    /// [`UnlockedAddress::is_retired`], a name for a signature, never a verdict: the key ID in a
    /// signature is the signer's (or the server's) to write.
    #[must_use]
    pub fn is_compromised(&self, signer: SignerKeyId) -> bool {
        self.compromised_key_ids.contains(&signer)
    }

    /// The key that signs for this address, if it could be unlocked.
    #[must_use]
    pub fn primary_key(&self) -> Option<&UnlockedAddressKey> {
        let primary = self.primary_key_id.as_ref()?;
        self.keys.iter().find(|key| key.id == *primary)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UnlockAddressKeyError {
    #[error("its token cannot be decrypted with the user keys: {0}")]
    TokenUndecryptable(DecryptMessageError),
    #[error("the signature of its token is not valid ({0:?})")]
    TokenSignature(VerificationResult),
    #[error("its token is not signed (organization keys are not supported)")]
    UnsignedToken,
    #[error(
        "its token is not the 64 hexadecimal characters Proton generates: its signature may have \
         been taken from other data the account signed"
    )]
    TokenShape,
    #[error(transparent)]
    Key(UnlockKeyError),
}

/// A key that stayed locked. Not fatal: what it protects is unreadable, the rest works.
#[derive(Debug)]
pub enum KeyUnlockFailure {
    UserKey {
        key_id: KeyId,
        error: UnlockKeyError,
    },
    AddressKey {
        address_id: AddressId,
        key_id: KeyId,
        error: UnlockAddressKeyError,
    },
}

/// Every key of the account that pdrive could unlock, and why the others could not.
#[derive(Debug)]
pub struct AccountKeys {
    user_keys: Vec<UnlockedUserKey>,
    addresses: Vec<UnlockedAddress>,
    failures: Vec<KeyUnlockFailure>,
}

impl AccountKeys {
    #[must_use]
    pub fn user_keys(&self) -> &[UnlockedUserKey] {
        &self.user_keys
    }

    /// In order of preference; disabled addresses included, because old shares may still be
    /// encrypted to their keys.
    #[must_use]
    pub fn addresses(&self) -> &[UnlockedAddress] {
        &self.addresses
    }

    #[must_use]
    pub fn failures(&self) -> &[KeyUnlockFailure] {
        &self.failures
    }

    #[must_use]
    pub fn address_key_count(&self) -> usize {
        self.addresses
            .iter()
            .map(|address| address.keys.len())
            .sum()
    }

    /// Whether `signer` is a key of the account's own addresses that a password reset retired
    /// ([`UnlockedAddress::is_retired`]).
    #[must_use]
    pub fn is_retired_key(&self, signer: SignerKeyId) -> bool {
        self.addresses
            .iter()
            .any(|address| address.is_retired(signer))
    }

    /// Whether `signer` is a key of the account's own addresses flagged compromised
    /// ([`UnlockedAddress::is_compromised`]).
    #[must_use]
    pub fn is_compromised_key(&self, signer: SignerKeyId) -> bool {
        self.addresses
            .iter()
            .any(|address| address.is_compromised(signer))
    }

    /// The first enabled address: the one that creates the Drive volume and signs by default.
    #[must_use]
    pub fn primary_address(&self) -> Option<&UnlockedAddress> {
        self.addresses
            .iter()
            .find(|address| address.status == AddressStatus::Enabled)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UnlockKeyChainError {
    #[error("the Proton account has no active user key; sign in once on the web to set it up")]
    NoActiveUserKey,
    #[error("the key passphrase is wrong: it does not unlock the primary user key")]
    WrongKeyPassphrase,
    #[error("the primary user key cannot be unlocked: {0}")]
    PrimaryUserKeyUnusable(UnlockKeyError),
}

/// Unlocks the user keys with the key passphrase, then the address keys with the user keys.
///
/// Every active key is tried; a key that fails is listed, not fatal, unless it is the primary
/// user key: then the passphrase itself is wrong (`getDecryptedUserKeys.ts:42-47`).
fn unlock_key_chain(
    user_keys: &[LockedUserKey],
    addresses: &[LockedAddress],
    passphrase: &KeyPassphrase,
    now: ServerTime,
) -> Result<AccountKeys, UnlockKeyChainError> {
    let active: Vec<&LockedUserKey> = user_keys
        .iter()
        .filter(|key| key.state == KeyState::Active)
        .collect();
    let primary = primary_user_key(user_keys).ok_or(UnlockKeyChainError::NoActiveUserKey)?;
    let primary_key =
        primary
            .private_key
            .unlock(passphrase.expose())
            .map_err(|error| match error {
                UnlockKeyError::WrongPassphrase => UnlockKeyChainError::WrongKeyPassphrase,
                other @ (UnlockKeyError::Malformed
                | UnlockKeyError::NotLocked
                | UnlockKeyError::Inconsistent
                | UnlockKeyError::Other(_)) => UnlockKeyChainError::PrimaryUserKeyUnusable(other),
            })?;
    let mut failures = Vec::new();
    // The primary first: it is the one the official clients use to encrypt and sign.
    let user_keys: Vec<UnlockedUserKey> = std::iter::once(UnlockedUserKey {
        id: primary.id.clone(),
        key: primary_key,
    })
    .chain(
        active
            .iter()
            .filter(|key| key.id != primary.id)
            .filter_map(|key| match key.private_key.unlock(passphrase.expose()) {
                Ok(unlocked) => Some(UnlockedUserKey {
                    id: key.id.clone(),
                    key: unlocked,
                }),
                Err(error) => {
                    failures.push(KeyUnlockFailure::UserKey {
                        key_id: key.id.clone(),
                        error,
                    });
                    None
                }
            }),
    )
    .collect();
    let decryption_keys: Vec<&UnlockedPrivateKey> =
        user_keys.iter().map(|user_key| &user_key.key).collect();
    let user_public_keys: Vec<&PublicKey> =
        decryption_keys.iter().map(|key| key.public_key()).collect();
    let addresses = addresses
        .iter()
        .map(|address| {
            let primary_key_id =
                primary_among(&address.keys, |key| (key.role, key.state)).map(|key| key.id.clone());
            let mut verification_keys = Vec::new();
            let mut retired_key_ids = Vec::new();
            let mut compromised_key_ids = Vec::new();
            let keys = address
                .keys
                .iter()
                .filter_map(|key| {
                    if key.state == KeyState::Inactive {
                        // Never unlocked: what it signed reads `NoKey`, named as retired.
                        retired_key_ids.extend(key.private_key.key_ids().unwrap_or_default());
                        return None;
                    }
                    let unlocked = match &key.protection {
                        AddressKeyProtection::Token { token, signature } => {
                            decrypt_message(token, &decryption_keys)
                                .map_err(UnlockAddressKeyError::TokenUndecryptable)
                                .and_then(|passphrase| {
                                    if !is_generated_token(passphrase.expose()) {
                                        return Err(UnlockAddressKeyError::TokenShape);
                                    }
                                    // A token whose signature does not verify may have been
                                    // planted by the server: the key is rejected
                                    // (`proton-crypto-account/src/crypto/key_import.rs:20-45`).
                                    match verify_detached(
                                        passphrase.expose(),
                                        signature,
                                        &user_public_keys,
                                        now,
                                    ) {
                                        VerificationResult::Valid => key
                                            .private_key
                                            .unlock(passphrase.expose())
                                            .map_err(UnlockAddressKeyError::Key),
                                        other @ (VerificationResult::Invalid
                                        | VerificationResult::NotSigned
                                        | VerificationResult::NoKey
                                        | VerificationResult::UnexpectedContent) => {
                                            Err(UnlockAddressKeyError::TokenSignature(other))
                                        }
                                    }
                                })
                        }
                        AddressKeyProtection::UnsignedToken => {
                            Err(UnlockAddressKeyError::UnsignedToken)
                        }
                        AddressKeyProtection::KeyPassphrase => key
                            .private_key
                            .unlock(passphrase.expose())
                            .map_err(UnlockAddressKeyError::Key),
                    };
                    match unlocked {
                        Ok(unlocked) => {
                            match key.compromise {
                                Compromise::NotCompromised => verification_keys
                                    .push(AuthenticatedPublicKey(unlocked.public_key().clone())),
                                Compromise::Compromised => compromised_key_ids
                                    .extend(key.private_key.key_ids().unwrap_or_default()),
                            }
                            Some(UnlockedAddressKey {
                                id: key.id.clone(),
                                key: unlocked,
                            })
                        }
                        Err(error) => {
                            failures.push(KeyUnlockFailure::AddressKey {
                                address_id: address.id.clone(),
                                key_id: key.id.clone(),
                                error,
                            });
                            None
                        }
                    }
                })
                .collect();
            UnlockedAddress {
                id: address.id.clone(),
                email: address.email.clone(),
                status: address.status,
                keys,
                verification_keys,
                retired_key_ids,
                compromised_key_ids,
                primary_key_id,
            }
        })
        .collect();
    Ok(AccountKeys {
        user_keys,
        addresses,
        failures,
    })
}

#[derive(Debug, thiserror::Error)]
// Deliberately without the parser's message: it may quote values of the response.
#[error("unexpected response from core/v4/addresses (line {line}, column {column})")]
pub struct ReadAddressesError {
    line: usize,
    column: usize,
}

/// The body of `GET core/v4/addresses`, in the order of preference.
fn read_addresses(body: &[u8]) -> Result<Vec<LockedAddress>, ReadAddressesError> {
    let response: AddressesResponse =
        serde_json::from_slice(body).map_err(|error| ReadAddressesError {
            line: error.line(),
            column: error.column(),
        })?;
    Ok(locked_addresses(response.addresses))
}

#[derive(Debug, thiserror::Error)]
pub enum UnlockAccountKeysError {
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Unexpected(ReadAddressesError),
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error(transparent)]
    KeyChain(UnlockKeyChainError),
}

/// `GET core/v4/addresses`, then unlocks `user_keys` (from [`fetch_user_info`]) with the
/// session's key passphrase and the address keys with them, verifying signatures against the
/// server's clock.
pub fn unlock_account_keys(
    client: &AuthenticatedClient,
    user_keys: &[LockedUserKey],
) -> Result<AccountKeys, UnlockAccountKeysError> {
    let body = client
        .request(&Route::ADDRESSES, None)
        .map_err(UnlockAccountKeysError::Request)?;
    let addresses = read_addresses(&body).map_err(UnlockAccountKeysError::Unexpected)?;
    let passphrase = client
        .key_passphrase()
        .ok_or(UnlockAccountKeysError::Request(
            RequestError::SessionExpired,
        ))?;
    let now = client
        .api()
        .server_time()
        .ok_or(UnlockAccountKeysError::NoServerTime)?;
    unlock_key_chain(user_keys, &addresses, &passphrase, now)
        .map_err(UnlockAccountKeysError::KeyChain)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn a_token_is_64_hexadecimal_characters_and_nothing_else() {
        assert!(is_generated_token(&[b'a'; 64]));
        assert!(is_generated_token(
            &"0123456789abcdefABCDEF".repeat(3).as_bytes()[..64]
        ));
        assert!(!is_generated_token(&[b'a'; 63]));
        assert!(!is_generated_token(&[b'a'; 65]));
        assert!(!is_generated_token(&[b'g'; 64]));
        assert!(!is_generated_token(b"BEGIN:VCARD\r\nEND:VCARD"));
    }
    use crate::crypto::{KeyPassword, KeySalt, derive_key_passphrase};

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/account_keys.json")).unwrap()
    }

    fn text(value: &Value, pointer: &str) -> String {
        value.pointer(pointer).unwrap().as_str().unwrap().to_owned()
    }

    fn now() -> ServerTime {
        ServerTime::from_unix_seconds(1_764_288_000)
    }

    fn user_key(id: &str, armored: String, role: KeyRole, state: KeyState) -> LockedUserKey {
        LockedUserKey {
            id: KeyId(id.to_owned()),
            private_key: LockedPrivateKey::from_armored(armored),
            role,
            state,
        }
    }

    fn token_user_key() -> LockedUserKey {
        let vectors = vectors();
        user_key(
            &text(&vectors, "/token_user_key/id"),
            text(&vectors, "/token_user_key/private_key"),
            KeyRole::Primary,
            KeyState::Active,
        )
    }

    fn address(keys: Vec<LockedAddressKey>) -> LockedAddress {
        LockedAddress {
            id: AddressId("address-1".to_owned()),
            email: EmailAddress("lubux4@proton.black".to_owned()),
            status: AddressStatus::Enabled,
            keys,
        }
    }

    fn token_address_key() -> LockedAddressKey {
        let vectors = vectors();
        LockedAddressKey {
            id: KeyId(text(&vectors, "/address_key/id")),
            private_key: LockedPrivateKey::from_armored(text(&vectors, "/address_key/private_key")),
            protection: AddressKeyProtection::Token {
                token: ArmoredMessage::from_armored(text(&vectors, "/address_key/token")),
                signature: DetachedSignature::from_armored(text(
                    &vectors,
                    "/address_key/signature",
                )),
            },
            role: KeyRole::Primary,
            state: KeyState::Active,
            compromise: Compromise::NotCompromised,
        }
    }

    /// The legacy vector: the address key is locked by the key passphrase itself.
    fn legacy_address_key() -> LockedAddressKey {
        LockedAddressKey {
            id: KeyId("legacy".to_owned()),
            private_key: LockedPrivateKey::from_armored(text(
                &vectors(),
                "/token_user_key/private_key",
            )),
            protection: AddressKeyProtection::KeyPassphrase,
            role: KeyRole::Primary,
            state: KeyState::Active,
            compromise: Compromise::NotCompromised,
        }
    }

    fn passphrase(text: &str) -> KeyPassphrase {
        KeyPassphrase::new(text.as_bytes().to_vec())
    }

    #[test]
    fn official_vectors_unlock_through_the_whole_chain() {
        let keys = unlock_key_chain(
            &[token_user_key()],
            &[address(vec![token_address_key(), legacy_address_key()])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        assert!(keys.failures().is_empty(), "{:?}", keys.failures());
        assert_eq!(keys.user_keys().len(), 1);
        assert_eq!(keys.address_key_count(), 2);
        let primary = keys.primary_address().unwrap();
        assert_eq!(primary.email().as_str(), "lubux4@proton.black");
        assert_eq!(
            primary.primary_key().unwrap().id().as_str(),
            text(&vectors(), "/address_key/id")
        );
    }

    #[test]
    fn a_wrong_key_passphrase_is_a_typed_error() {
        let result = unlock_key_chain(
            &[token_user_key()],
            &[address(vec![token_address_key()])],
            &passphrase("password1"),
            now(),
        );

        assert!(matches!(
            result,
            Err(UnlockKeyChainError::WrongKeyPassphrase)
        ));
    }

    #[test]
    fn the_salted_user_key_unlocks_with_the_bcrypt_passphrase() {
        let vectors = vectors();
        let key = user_key(
            "salted",
            text(&vectors, "/salted_user_key/private_key"),
            KeyRole::Primary,
            KeyState::Active,
        );
        let salt = KeySalt::from_base64(&text(&vectors, "/salted_user_key/key_salt")).unwrap();
        let derived = derive_key_passphrase(
            &KeyPassword::new(text(&vectors, "/salted_user_key/password")),
            &salt,
        )
        .unwrap();

        let keys = unlock_key_chain(&[key], &[], &derived, now()).unwrap();

        assert_eq!(keys.user_keys().len(), 1);
        assert!(keys.primary_address().is_none());
    }

    #[test]
    fn a_secondary_key_that_fails_is_listed_and_inactive_keys_are_not_tried() {
        let vectors = vectors();
        let keys = unlock_key_chain(
            &[
                user_key(
                    "inactive",
                    "not even a key".to_owned(),
                    KeyRole::Secondary,
                    KeyState::Inactive,
                ),
                user_key(
                    "other-passphrase",
                    text(&vectors, "/salted_user_key/private_key"),
                    KeyRole::Secondary,
                    KeyState::Active,
                ),
                token_user_key(),
            ],
            &[address(vec![token_address_key()])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        assert_eq!(keys.user_keys().len(), 1);
        assert_eq!(keys.address_key_count(), 1);
        match keys.failures() {
            [
                KeyUnlockFailure::UserKey {
                    key_id,
                    error: UnlockKeyError::WrongPassphrase,
                },
            ] => assert_eq!(key_id.as_str(), "other-passphrase"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn without_an_active_user_key_nothing_unlocks() {
        let mut key = token_user_key();
        key.state = KeyState::Inactive;

        let result = unlock_key_chain(&[key], &[], &passphrase("password"), now());

        assert!(matches!(result, Err(UnlockKeyChainError::NoActiveUserKey)));
    }

    #[test]
    fn an_unsigned_token_is_refused_and_the_primary_key_stays_the_first_active_one() {
        let mut unsigned = token_address_key();
        unsigned.protection = AddressKeyProtection::UnsignedToken;
        let mut inactive = legacy_address_key();
        inactive.id = KeyId("inactive".to_owned());
        inactive.state = KeyState::Inactive;

        let keys = unlock_key_chain(
            &[token_user_key()],
            &[address(vec![inactive, unsigned, legacy_address_key()])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        assert_eq!(keys.address_key_count(), 1);
        assert!(matches!(
            keys.failures(),
            [KeyUnlockFailure::AddressKey {
                error: UnlockAddressKeyError::UnsignedToken,
                ..
            }]
        ));
        // The legacy key unlocked, but it is not the address's primary key: no signing key.
        assert!(keys.primary_address().unwrap().primary_key().is_none());
    }

    /// The key IDs of the vector's address key, as a signature by it names them.
    fn address_key_ids() -> Vec<SignerKeyId> {
        LockedPrivateKey::from_armored(text(&vectors(), "/address_key/private_key"))
            .key_ids()
            .unwrap()
    }

    #[test]
    fn an_inactive_address_key_verifies_nothing_and_is_named_retired() {
        let mut inactive = token_address_key();
        inactive.state = KeyState::Inactive;

        let keys = unlock_key_chain(
            &[token_user_key()],
            &[address(vec![inactive])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        let address = keys.addresses().first().unwrap();
        assert!(address.verification_keys().is_empty());
        assert!(address.keys().is_empty());
        let ids = address_key_ids();
        assert!(!ids.is_empty());
        assert!(ids.iter().all(|id| keys.is_retired_key(*id)));
    }

    #[test]
    fn an_address_key_whose_token_does_not_decrypt_verifies_nothing() {
        let vectors = vectors();
        // The token is encrypted to the vector's other user key, not to this one.
        let user = user_key(
            "salted",
            text(&vectors, "/salted_user_key/private_key"),
            KeyRole::Primary,
            KeyState::Active,
        );
        let salt = KeySalt::from_base64(&text(&vectors, "/salted_user_key/key_salt")).unwrap();
        let derived = derive_key_passphrase(
            &KeyPassword::new(text(&vectors, "/salted_user_key/password")),
            &salt,
        )
        .unwrap();

        let keys = unlock_key_chain(
            &[user],
            &[address(vec![token_address_key()])],
            &derived,
            now(),
        )
        .unwrap();

        assert!(matches!(
            keys.failures(),
            [KeyUnlockFailure::AddressKey {
                error: UnlockAddressKeyError::TokenUndecryptable(_),
                ..
            }]
        ));
        let address = keys.addresses().first().unwrap();
        assert!(address.verification_keys().is_empty());
        // Active, merely locked: not a key a password reset retired.
        assert!(!address_key_ids().iter().any(|id| keys.is_retired_key(*id)));
    }

    #[test]
    fn a_compromised_address_key_still_decrypts_but_verifies_nothing() {
        let mut compromised = token_address_key();
        compromised.compromise = Compromise::Compromised;

        let keys = unlock_key_chain(
            &[token_user_key()],
            &[address(vec![compromised, legacy_address_key()])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        let address = keys.addresses().first().unwrap();
        assert_eq!(address.keys().len(), 2);
        assert_eq!(address.verification_keys().len(), 1);
    }

    #[test]
    fn flags_without_the_not_compromised_bit_or_absent_mean_compromised() {
        let raw: Vec<RawAddress> = serde_json::from_value(serde_json::json!([
            { "ID": "a", "Email": "a@x", "Status": 1, "Keys": [
                { "ID": "ok", "PrivateKey": "k", "Active": 1, "Flags": 3 },
                { "ID": "bad", "PrivateKey": "k", "Active": 1, "Flags": 2 },
                { "ID": "none", "PrivateKey": "k", "Active": 1 },
            ] },
        ]))
        .unwrap();

        let compromise: Vec<Compromise> = locked_addresses(raw)
            .remove(0)
            .keys
            .iter()
            .map(|key| key.compromise)
            .collect();

        assert_eq!(
            compromise,
            [
                Compromise::NotCompromised,
                Compromise::Compromised,
                Compromise::Compromised
            ]
        );
    }

    #[test]
    fn addresses_follow_their_order_and_the_primary_one_is_enabled() {
        let raw: Vec<RawAddress> = serde_json::from_value(serde_json::json!([
            { "ID": "c", "Email": "c@x", "Status": 1, "Order": 3, "Keys": [] },
            { "ID": "a", "Email": "a@x", "Status": 0, "Order": 1, "Keys": [] },
            { "ID": "b", "Email": "b@x", "Status": 1, "Order": 2, "Keys": [
                { "ID": "k", "PrivateKey": "armored", "Token": "", "Signature": null, "Active": 1 }
            ] },
        ]))
        .unwrap();

        let addresses = locked_addresses(raw);
        let keys = unlock_key_chain(
            &[token_user_key()],
            &addresses,
            &passphrase("password"),
            now(),
        )
        .unwrap();

        let order: Vec<&str> = addresses
            .iter()
            .map(|address| address.id.as_str())
            .collect();
        assert_eq!(order, ["a", "b", "c"]);
        let k = addresses.get(1).unwrap().keys.first().unwrap();
        assert_eq!(k.protection, AddressKeyProtection::KeyPassphrase);
        assert_eq!(keys.primary_address().unwrap().id().as_str(), "b");
    }

    #[test]
    fn debug_output_of_the_unlocked_keys_never_shows_secrets() {
        let vectors = vectors();
        let user = token_user_key();
        let token_plaintext = {
            let unlocked = user.private_key.unlock(b"password").unwrap();
            let token = ArmoredMessage::from_armored(text(&vectors, "/address_key/token"));
            let plaintext = decrypt_message(&token, &[&unlocked]).unwrap();
            String::from_utf8(plaintext.expose().to_vec()).unwrap()
        };
        let keys = unlock_key_chain(
            std::slice::from_ref(&user),
            &[address(vec![token_address_key(), legacy_address_key()])],
            &passphrase("password"),
            now(),
        )
        .unwrap();

        let shown = format!("{keys:?} {user:?}");

        assert!(!shown.contains(&token_plaintext), "{shown}");
        assert!(!shown.contains("BEGIN PGP"), "{shown}");
        assert!(!shown.contains("password"), "{shown}");
        assert!(shown.contains("lubux4@proton.black"));
    }
}
