//! Signing in with the password, as the official native clients do
//! (docs/protocol/02-authentication.md § Password sign-in): SRP (`auth/v4/info`, `auth/v4`), then
//! the second factor if the account has one (`auth/v4/2fa`), then the key salts while the sign-in
//! window keeps their route open (`core/v4/keys/salts`), the user and its addresses, and the second
//! password if the account has two; the key passphrase is derived and proven by unlocking the
//! primary user key before anything is handed back.
//!
//! A typed state machine: each step can only be reached from the one before it, and each state
//! owns what the next step needs (the password only as long as it is needed). Nothing is ever
//! retried behind the caller's back: a wrong password, code or second password ends the sign-in,
//! and the half-open session is revoked first. The one replay is the caller's: after a human
//! verification (9001) it may try once more ([`VerificationNeeded::retry`]), and a second
//! challenge ends it.
//!
//! No request of a sign-in refreshes the session: its tokens are minutes old, and a 401 on an
//! authentication route means the sign-in failed (`apiClient.ts:183-200`).

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AccountKeys, AccountName, LockedAddress, LockedUserKey, ReadAddressesError, ReadUserInfoError,
    UnlockKeyChainError, primary_user_key, read_addresses, read_user_info, unlock_key_chain,
};
use crate::api::{
    ApiClient, ApiCode, Auth, HumanVerificationChallenge, HumanVerificationProof, Route, SendError,
};
use crate::crypto::{
    DeriveKeyPassphraseError, KeyPassword, KeySalt, KeySaltFromBase64Error, LoginPassword,
    SrpChallenge, SrpProofsError, SrpVersion, derive_key_passphrase, srp_proofs,
};
use crate::session::{
    AccessToken, AuthenticatedClient, ClientUid, KeyPassphrase, RefreshToken, RequestError,
    Session, Uid,
};

/// The name typed to sign in: the username or an address of the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Username(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the username is empty")]
pub struct EmptyUsername;

impl Username {
    /// Surrounding whitespace is not part of a name: a pasted one often comes with it.
    pub fn new(typed: &str) -> Result<Self, EmptyUsername> {
        let trimmed = typed.trim();
        if trimmed.is_empty() {
            Err(EmptyUsername)
        } else {
            Ok(Self(trimmed.to_owned()))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A one-time code of the authenticator app, or one of the account's recovery codes (the same
/// field takes both, `api-auth-types.ts:2384-2387`).
pub struct SecondFactorCode(Zeroizing<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a two-factor code is 1 to 64 letters or digits")]
pub struct InvalidSecondFactorCode;

impl SecondFactorCode {
    /// Spaces and dashes are dropped: authenticator apps show `123 456`, recovery codes come
    /// with dashes in some exports.
    pub fn new(typed: &str) -> Result<Self, InvalidSecondFactorCode> {
        let code: String = typed
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '-')
            .collect();
        let code = Zeroizing::new(code);
        if code.is_empty()
            || code.len() > 64
            || !code.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            Err(InvalidSecondFactorCode)
        } else {
            Ok(Self(code))
        }
    }
}

impl std::fmt::Debug for SecondFactorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecondFactorCode(<redacted>)")
    }
}

/// What the account uses to lock its keys (`PasswordMode`).
enum KeysLockedBy {
    /// Mode 1: the login password.
    LoginPassword(KeyPassword),
    /// Mode 2: a second password, asked once the session is open.
    SecondPassword,
}

/// A session opened by `auth/v4`, not handed to the caller yet. Dropped without a word only
/// when the server could not prove it knows the password (nothing more is sent to it);
/// otherwise [`Pending::abandon`] revokes it.
struct Pending {
    api: ApiClient,
    uid: Uid,
    access_token: AccessToken,
    refresh_token: RefreshToken,
}

impl Pending {
    fn auth(&self) -> Auth<'_> {
        Auth::Bearer {
            uid: self.uid.expose(),
            access_token: self.access_token.expose(),
        }
    }

    /// Revokes the half-open session (`DELETE auth/v4`), so that a failed sign-in leaves none
    /// behind in the account's session list. Best effort: it is useless to anyone without its
    /// tokens, which die here.
    fn abandon(self) {
        let _ = self.api.send(&Route::LOGOUT, None, self.auth());
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct InfoRequest<'a> {
    username: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InfoResponse {
    modulus: Option<String>,
    server_ephemeral: Option<String>,
    version: Option<i64>,
    salt: Option<String>,
    #[serde(rename = "SRPSession")]
    srp_session: Option<String>,
    #[serde(rename = "SSOChallengeToken")]
    sso_challenge_token: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct AuthRequest<'a> {
    username: &'a str,
    client_ephemeral: &'a str,
    client_proof: &'a str,
    #[serde(rename = "SRPSession")]
    srp_session: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthResponse {
    #[serde(rename = "UID")]
    uid: String,
    access_token: String,
    refresh_token: String,
    server_proof: String,
    #[serde(default)]
    scopes: Vec<String>,
    password_mode: i64,
    #[serde(rename = "2FA")]
    two_factor: Option<TwoFactorInfo>,
    #[serde(default)]
    temporary_password: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TwoFactorInfo {
    /// Bit 1: TOTP; bit 2: security key (`manager_auth_types.go:74-80`).
    enabled: i64,
}

/// Which request of the SRP exchange a human verification interrupted: the replay carries the
/// proof on that one only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Challenged {
    Info,
    Auth,
}

/// The first step: the password.
pub enum Started {
    /// Proton wants the user to prove they are human first ([`VerificationNeeded`]).
    HumanVerification(VerificationNeeded),
    Authenticated(Next),
}

/// What the account asks for once the password is accepted.
pub enum Next {
    SecondFactor(SecondFactorNeeded),
    SecondPassword(SecondPasswordNeeded),
    SignedIn(SignedIn),
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct StartLoginError(#[from] pub LoginAttemptError);

/// Starts a sign-in: SRP with `password`, its modulus and the server's proof checked
/// (`auth/v4/info` then `auth/v4`).
pub fn start(
    api: ApiClient,
    username: &Username,
    password: LoginPassword,
) -> Result<Started, StartLoginError> {
    match attempt(api, username, password, None)? {
        Attempt::Challenged {
            api,
            password,
            step,
            challenge,
        } => Ok(Started::HumanVerification(VerificationNeeded {
            api,
            username: username.clone(),
            password,
            step,
            challenge,
        })),
        Attempt::Done(next) => Ok(Started::Authenticated(next)),
    }
}

enum Attempt {
    Challenged {
        api: ApiClient,
        password: LoginPassword,
        step: Challenged,
        challenge: Box<HumanVerificationChallenge>,
    },
    Done(Next),
}

#[derive(Debug, thiserror::Error)]
pub enum LoginAttemptError {
    #[error("wrong username or password")]
    WrongPassword,
    #[error(
        "this account uses single sign-on (SSO), which pdrive does not support; the official \
         apps do"
    )]
    SingleSignOn,
    #[error(
        "this account's password uses an old format (version {0}); sign in once on \
         account.proton.me to upgrade it, then try again"
    )]
    UnsupportedVersion(i64),
    #[error(transparent)]
    Srp(SrpProofsError),
    #[error(
        "Proton's answer does not prove that it knows this account's password (wrong server \
         proof); refusing the session"
    )]
    ServerProofMismatch,
    #[error(
        "Proton asks for a human verification that pdrive cannot show; sign in once on \
         account.proton.me, then try again"
    )]
    HumanVerificationUnreadable,
    #[error(
        "this account must choose a new password first: sign in on account.proton.me, then try \
         again"
    )]
    TemporaryPassword,
    #[error(
        "this account's only second factor is a security key, which pdrive does not support; \
         add an authenticator app on account.proton.me to sign in with pdrive"
    )]
    SecurityKeyOnly,
    #[error("Proton announced an unknown password mode ({0})")]
    UnknownPasswordMode(i64),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from {route} (line {line}, column {column})")]
    Unexpected {
        route: &'static str,
        line: usize,
        column: usize,
    },
    #[error(transparent)]
    Request(SendError),
    #[error(transparent)]
    Account(OpenAccountError),
}

/// One SRP exchange, from `auth/v4/info` (a challenge is consumed by its `auth/v4`, so a
/// replay starts over). `proof` goes on the request that was challenged.
fn attempt(
    api: ApiClient,
    username: &Username,
    password: LoginPassword,
    proof: Option<(Challenged, &HumanVerificationProof)>,
) -> Result<Attempt, LoginAttemptError> {
    let proof_on = |step: Challenged| match proof {
        Some((challenged, proof)) if challenged == step => Some(proof),
        _ => None,
    };
    #[expect(
        clippy::expect_used,
        reason = "`InfoRequest` derives `Serialize` over one string field; serde_json only fails \
                  on a failing writer (a `Vec` never fails), a map with non-string keys or a \
                  failing custom `Serialize`, none of which it has"
    )]
    let info_request = serde_json::to_vec(&InfoRequest {
        username: username.as_str(),
    })
    .expect("a struct of strings always serializes");
    let info = match api.send(
        &Route::AUTH_INFO,
        Some(&info_request),
        Auth::Anonymous(proof_on(Challenged::Info)),
    ) {
        Ok(body) => body,
        Err(SendError::Api { failure, attempts }) => {
            return match (failure.code, failure.human_verification) {
                (Some(ApiCode::HumanVerificationRequired), Some(challenge)) => {
                    Ok(Attempt::Challenged {
                        api,
                        password,
                        step: Challenged::Info,
                        challenge,
                    })
                }
                (Some(ApiCode::HumanVerificationRequired), None) => {
                    Err(LoginAttemptError::HumanVerificationUnreadable)
                }
                (Some(ApiCode::SsoRequired), _) => Err(LoginAttemptError::SingleSignOn),
                (Some(ApiCode::InvalidCredentials), _) => Err(LoginAttemptError::WrongPassword),
                (_, human_verification) => Err(LoginAttemptError::Request(SendError::Api {
                    failure: crate::api::ApiFailure {
                        human_verification,
                        ..failure
                    },
                    attempts,
                })),
            };
        }
        Err(error) => return Err(LoginAttemptError::Request(error)),
    };
    let info: InfoResponse =
        serde_json::from_slice(&info).map_err(|error| LoginAttemptError::Unexpected {
            route: "auth/v4/info",
            line: error.line(),
            column: error.column(),
        })?;
    if info.sso_challenge_token.is_some() {
        return Err(LoginAttemptError::SingleSignOn);
    }
    let (Some(modulus), Some(server_ephemeral), Some(version), Some(salt), Some(srp_session)) = (
        info.modulus,
        info.server_ephemeral,
        info.version,
        info.salt,
        info.srp_session,
    ) else {
        return Err(LoginAttemptError::Unexpected {
            route: "auth/v4/info",
            line: 0,
            column: 0,
        });
    };
    let challenge = SrpChallenge {
        version: SrpVersion::from_number(version)
            .ok_or(LoginAttemptError::UnsupportedVersion(version))?,
        signed_modulus: modulus,
        server_ephemeral,
        salt,
    };
    let proofs = srp_proofs(&password, &challenge).map_err(LoginAttemptError::Srp)?;
    // No `Payload` (the official apps' anti-abuse fingerprints) and no `PersistentCookies`:
    // a third party must not fabricate the former, and pdrive keeps tokens, not cookies.
    #[expect(
        clippy::expect_used,
        reason = "`AuthRequest` derives `Serialize` over four string fields; serde_json only \
                  fails on a failing writer (a `Vec` never fails), a map with non-string keys or \
                  a failing custom `Serialize`, none of which it has"
    )]
    let auth_request = Zeroizing::new(
        serde_json::to_vec(&AuthRequest {
            username: username.as_str(),
            client_ephemeral: &proofs.client_ephemeral,
            client_proof: &proofs.client_proof,
            srp_session: &srp_session,
        })
        .expect("a struct of strings always serializes"),
    );
    let body = match api.send(
        &Route::AUTH,
        Some(&auth_request),
        Auth::Anonymous(proof_on(Challenged::Auth)),
    ) {
        Ok(body) => Zeroizing::new(body),
        Err(SendError::Api { failure, attempts }) => {
            return match (failure.code, failure.human_verification) {
                (Some(ApiCode::HumanVerificationRequired), Some(challenge)) => {
                    Ok(Attempt::Challenged {
                        api,
                        password,
                        step: Challenged::Auth,
                        challenge,
                    })
                }
                (Some(ApiCode::HumanVerificationRequired), None) => {
                    Err(LoginAttemptError::HumanVerificationUnreadable)
                }
                (Some(ApiCode::InvalidCredentials), _) => Err(LoginAttemptError::WrongPassword),
                (_, human_verification) => Err(LoginAttemptError::Request(SendError::Api {
                    failure: crate::api::ApiFailure {
                        human_verification,
                        ..failure
                    },
                    attempts,
                })),
            };
        }
        Err(error) => return Err(LoginAttemptError::Request(error)),
    };
    let response: AuthResponse =
        serde_json::from_slice(&body).map_err(|error| LoginAttemptError::Unexpected {
            route: "auth/v4",
            line: error.line(),
            column: error.column(),
        })?;
    // Before anything else is sent with these tokens: a server that cannot prove it knows the
    // password's verifier is not Proton, and gets nothing more.
    if !proofs.server_proof_matches(&response.server_proof) {
        return Err(LoginAttemptError::ServerProofMismatch);
    }
    let pending = Pending {
        api,
        uid: Uid::new(response.uid),
        access_token: AccessToken::new(response.access_token),
        refresh_token: RefreshToken::new(response.refresh_token),
    };
    if response.temporary_password == 1 {
        pending.abandon();
        return Err(LoginAttemptError::TemporaryPassword);
    }
    let keys_locked_by = match response.password_mode {
        1 => KeysLockedBy::LoginPassword(password.as_key_password()),
        2 => KeysLockedBy::SecondPassword,
        other => {
            pending.abandon();
            return Err(LoginAttemptError::UnknownPasswordMode(other));
        }
    };
    drop(password);
    let enabled = response
        .two_factor
        .map_or(0, |two_factor| two_factor.enabled);
    if enabled & 1 == 1 {
        return Ok(Attempt::Done(Next::SecondFactor(SecondFactorNeeded {
            pending,
            keys_locked_by,
        })));
    }
    if enabled & 2 == 2 {
        pending.abandon();
        return Err(LoginAttemptError::SecurityKeyOnly);
    }
    open_account(pending, &response.scopes, keys_locked_by)
        .map(Attempt::Done)
        .map_err(LoginAttemptError::Account)
}

/// Proton asked for a human verification (code 9001): the user solves it at
/// [`HumanVerificationChallenge::page`], then [`VerificationNeeded::retry`] replays the sign-in
/// once, with the proof.
pub struct VerificationNeeded {
    api: ApiClient,
    username: Username,
    password: LoginPassword,
    step: Challenged,
    challenge: Box<HumanVerificationChallenge>,
}

#[derive(Debug, thiserror::Error)]
pub enum RetryLoginError {
    #[error(
        "Proton still asks for a human verification: it was not completed, or not accepted. \
         Try again later"
    )]
    ChallengedAgain,
    #[error(transparent)]
    Login(LoginAttemptError),
}

impl VerificationNeeded {
    #[must_use]
    pub fn challenge(&self) -> &HumanVerificationChallenge {
        &self.challenge
    }

    /// The one replay, the verified request carrying `x-pm-human-verification-token(-type)`.
    pub fn retry(self) -> Result<Next, RetryLoginError> {
        let proof = HumanVerificationProof::of(&self.challenge);
        match attempt(
            self.api,
            &self.username,
            self.password,
            Some((self.step, &proof)),
        ) {
            Ok(Attempt::Done(next)) => Ok(next),
            Ok(Attempt::Challenged { .. }) => Err(RetryLoginError::ChallengedAgain),
            Err(error) => Err(RetryLoginError::Login(error)),
        }
    }
}

/// The account has two-factor authentication: [`SecondFactorNeeded::submit`] the code.
pub struct SecondFactorNeeded {
    pending: Pending,
    keys_locked_by: KeysLockedBy,
}

#[derive(Debug, thiserror::Error)]
pub enum SecondFactorError {
    #[error("wrong two-factor code")]
    WrongCode,
    #[error("Proton ended the sign-in (too many attempts, or it took too long); start again")]
    SessionInvalidated,
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from auth/v4/2fa (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
    #[error(transparent)]
    Request(SendError),
    #[error(transparent)]
    Account(OpenAccountError),
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SecondFactorRequest<'a> {
    two_factor_code: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SecondFactorResponse {
    #[serde(default)]
    scopes: Vec<String>,
}

impl SecondFactorNeeded {
    /// `POST auth/v4/2fa`. A wrong code ends the sign-in (the session is revoked): pdrive never
    /// tries a code twice on its own.
    ///
    /// # Panics
    ///
    /// Never: see the `expect` below.
    pub fn submit(self, code: &SecondFactorCode) -> Result<Next, SecondFactorError> {
        #[expect(
            clippy::expect_used,
            reason = "`SecondFactorRequest` derives `Serialize` over one string field; serde_json \
                      only fails on a failing writer (a `Vec` never fails), a map with \
                      non-string keys or a failing custom `Serialize`, none of which it has"
        )]
        let request = Zeroizing::new(
            serde_json::to_vec(&SecondFactorRequest {
                two_factor_code: &code.0,
            })
            .expect("a struct of strings always serializes"),
        );
        let sent = self
            .pending
            .api
            .send(&Route::AUTH_2FA, Some(&request), self.pending.auth());
        let body = match sent {
            Ok(body) => body,
            // [V] 401 (code 8002): the session was invalidated; nothing left to revoke.
            Err(SendError::Api { failure, .. }) if failure.status == 401 => {
                return Err(SecondFactorError::SessionInvalidated);
            }
            // [V] 422: the code is wrong (`loginActions.ts:241-246`).
            Err(SendError::Api { failure, .. }) if failure.status == 422 => {
                self.pending.abandon();
                return Err(SecondFactorError::WrongCode);
            }
            Err(error) => {
                self.pending.abandon();
                return Err(SecondFactorError::Request(error));
            }
        };
        let response: SecondFactorResponse = match serde_json::from_slice(&body) {
            Ok(response) => response,
            Err(error) => {
                self.pending.abandon();
                return Err(SecondFactorError::Unexpected {
                    line: error.line(),
                    column: error.column(),
                });
            }
        };
        open_account(self.pending, &response.scopes, self.keys_locked_by)
            .map_err(SecondFactorError::Account)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SaltsResponse {
    key_salts: Vec<RawKeySalt>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawKeySalt {
    #[serde(rename = "ID")]
    id: String,
    key_salt: Option<String>,
}

/// What the session opened with full scope gives, read at once: the salts' route is only open for a
/// while after a password sign-in (docs/protocol/02-authentication.md § Key passphrase), and a
/// second password may take the user some time to type.
struct OpenedAccount {
    name: AccountName,
    user_keys: Vec<LockedUserKey>,
    addresses: Vec<LockedAddress>,
    /// Of the primary user key, matched by its `ID`, never "the first of the list".
    salt: KeySalt,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenAccountError {
    #[error(transparent)]
    Read(#[from] ReadAccountError),
    #[error(
        "the password signs in but does not unlock the account's keys (were they reset?); sign \
         in on account.proton.me to recover them"
    )]
    PasswordDoesNotUnlockKeys,
    #[error(transparent)]
    Unlock(UnlockError),
}

/// Checks the Drive scope, reads the salts, the user and the addresses, then unlocks the keys
/// with the login password (one-password mode) or asks for the second one. Revokes the session
/// on any failure.
fn open_account(
    pending: Pending,
    scopes: &[String],
    keys_locked_by: KeysLockedBy,
) -> Result<Next, OpenAccountError> {
    let opened = match read_account(&pending, scopes) {
        Ok(opened) => opened,
        Err(error) => {
            pending.abandon();
            return Err(OpenAccountError::Read(error));
        }
    };
    match keys_locked_by {
        KeysLockedBy::SecondPassword => Ok(Next::SecondPassword(SecondPasswordNeeded {
            pending,
            opened,
        })),
        KeysLockedBy::LoginPassword(password) => match unlock(&pending, &opened, &password) {
            Ok(unlocked) => Ok(Next::SignedIn(signed_in(pending, opened, unlocked))),
            Err(UnlockError::WrongPassphrase) => {
                pending.abandon();
                Err(OpenAccountError::PasswordDoesNotUnlockKeys)
            }
            Err(error) => {
                pending.abandon();
                Err(OpenAccountError::Unlock(error))
            }
        },
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadAccountError {
    #[error(
        "this Proton session has no access to Drive (no `drive` scope); is Drive enabled on \
         this account?"
    )]
    NoDriveScope,
    #[error("{route}: {source}")]
    Request {
        route: &'static str,
        #[source]
        source: SendError,
    },
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from core/v4/keys/salts (line {line}, column {column})")]
    UnexpectedSalts { line: usize, column: usize },
    #[error(transparent)]
    User(ReadUserInfoError),
    #[error(transparent)]
    Addresses(ReadAddressesError),
    #[error("the Proton account has no active user key; sign in once on the web to set it up")]
    NoActiveUserKey,
    #[error(
        "Proton gives no key salt for the primary user key; pdrive cannot derive the key \
         passphrase of this account"
    )]
    NoKeySalt,
    #[error("the key salt of the primary user key: {0}")]
    InvalidKeySalt(KeySaltFromBase64Error),
}

fn read_account(pending: &Pending, scopes: &[String]) -> Result<OpenedAccount, ReadAccountError> {
    // [V] the Windows client refuses a session without it: "Scopes are not refreshed without
    // signing out and signing in again" (`AccountService.cs:210-215`).
    if !scopes.iter().any(|scope| scope == "drive") {
        return Err(ReadAccountError::NoDriveScope);
    }
    let request = |route: &Route, name: &'static str| {
        pending
            .api
            .send(route, None, pending.auth())
            .map_err(|source| ReadAccountError::Request {
                route: name,
                source,
            })
    };
    let salts = Zeroizing::new(request(&Route::KEY_SALTS, "core/v4/keys/salts")?);
    let salts: SaltsResponse =
        serde_json::from_slice(&salts).map_err(|error| ReadAccountError::UnexpectedSalts {
            line: error.line(),
            column: error.column(),
        })?;
    let user = read_user_info(&request(&Route::USERS, "core/v4/users")?)
        .map_err(ReadAccountError::User)?;
    let addresses = read_addresses(&request(&Route::ADDRESSES, "core/v4/addresses")?)
        .map_err(ReadAccountError::Addresses)?;
    let primary = primary_user_key(&user.keys).ok_or(ReadAccountError::NoActiveUserKey)?;
    let salt = salts
        .key_salts
        .iter()
        .find(|salt| salt.id == primary.id().as_str())
        .and_then(|salt| salt.key_salt.as_deref())
        .ok_or(ReadAccountError::NoKeySalt)?;
    let salt = KeySalt::from_base64(salt).map_err(ReadAccountError::InvalidKeySalt)?;
    Ok(OpenedAccount {
        name: user.name,
        user_keys: user.keys,
        addresses,
        salt,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum UnlockError {
    /// The derived passphrase does not open the primary user key: the password is not the one
    /// that locks the keys. Each caller says it its own way.
    #[error("the derived key passphrase does not unlock the primary user key")]
    WrongPassphrase,
    #[error(transparent)]
    Derive(DeriveKeyPassphraseError),
    #[error("Proton's clock is unknown (no readable Date header): signatures cannot be checked")]
    NoServerTime,
    #[error(transparent)]
    KeyChain(UnlockKeyChainError),
}

/// Derives the key passphrase (bcrypt with the primary key's salt) and proves it on the keys.
fn unlock(
    pending: &Pending,
    opened: &OpenedAccount,
    password: &KeyPassword,
) -> Result<(KeyPassphrase, AccountKeys), UnlockError> {
    let passphrase = derive_key_passphrase(password, &opened.salt).map_err(UnlockError::Derive)?;
    let now = pending.api.server_time().ok_or(UnlockError::NoServerTime)?;
    match unlock_key_chain(&opened.user_keys, &opened.addresses, &passphrase, now) {
        Ok(keys) => Ok((passphrase, keys)),
        Err(UnlockKeyChainError::WrongKeyPassphrase) => Err(UnlockError::WrongPassphrase),
        Err(error) => Err(UnlockError::KeyChain(error)),
    }
}

fn signed_in(
    pending: Pending,
    opened: OpenedAccount,
    (key_passphrase, keys): (KeyPassphrase, AccountKeys),
) -> SignedIn {
    SignedIn {
        api: pending.api,
        uid: pending.uid,
        access_token: pending.access_token,
        refresh_token: pending.refresh_token,
        key_passphrase,
        account: opened.name,
        keys,
    }
}

/// The account has a second password (two-password mode): [`SecondPasswordNeeded::submit`] it.
pub struct SecondPasswordNeeded {
    pending: Pending,
    opened: OpenedAccount,
}

#[derive(Debug, thiserror::Error)]
pub enum SecondPasswordError {
    #[error("wrong second password")]
    WrongSecondPassword,
    #[error(transparent)]
    Unlock(UnlockError),
}

impl SecondPasswordNeeded {
    #[must_use]
    pub fn account(&self) -> &AccountName {
        &self.opened.name
    }

    /// Derives the key passphrase from the second password and proves it on the primary user
    /// key. A wrong one ends the sign-in (the session is revoked).
    pub fn submit(self, password: &KeyPassword) -> Result<SignedIn, SecondPasswordError> {
        match unlock(&self.pending, &self.opened, password) {
            Ok(unlocked) => Ok(signed_in(self.pending, self.opened, unlocked)),
            Err(UnlockError::WrongPassphrase) => {
                self.pending.abandon();
                Err(SecondPasswordError::WrongSecondPassword)
            }
            Err(error) => {
                self.pending.abandon();
                Err(SecondPasswordError::Unlock(error))
            }
        }
    }
}

/// The end of a sign-in: the session, the key passphrase proven on the keys, and the keys.
pub struct SignedIn {
    api: ApiClient,
    uid: Uid,
    access_token: AccessToken,
    refresh_token: RefreshToken,
    key_passphrase: KeyPassphrase,
    account: AccountName,
    keys: AccountKeys,
}

impl SignedIn {
    /// As Proton names it (`core/v4/users`): what the session is stored under.
    #[must_use]
    pub fn account(&self) -> &AccountName {
        &self.account
    }

    #[must_use]
    pub fn keys(&self) -> &AccountKeys {
        &self.keys
    }

    /// The session to store, with the `ClientUID` of this installation (the previous session's
    /// for this account if there was one, so that its drafts stay recognized as ours).
    #[must_use]
    pub fn into_session(self, client_uid: ClientUid) -> (ApiClient, Session) {
        (
            self.api,
            Session::new(
                self.uid,
                self.access_token,
                self.refresh_token,
                self.key_passphrase,
                client_uid,
            ),
        )
    }

    /// Revokes the new session: when it cannot be stored, nobody could ever use it.
    pub fn abandon(self) {
        Pending {
            api: self.api,
            uid: self.uid,
            access_token: self.access_token,
            refresh_token: self.refresh_token,
        }
        .abandon();
    }
}

/// What `pdrive logout` did to the session on Proton's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    Revoked,
    /// It had already expired or been revoked.
    AlreadyGone,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot revoke the session: {0}")]
pub struct LogoutError(#[source] RequestError);

/// `DELETE auth/v4`: revokes the session, as the official CLI does not
/// (docs/protocol/02-authentication.md § Revocation).
pub fn logout(client: &AuthenticatedClient) -> Result<Revocation, LogoutError> {
    match client.request(&Route::LOGOUT, None) {
        Ok(_) => Ok(Revocation::Revoked),
        Err(RequestError::SessionExpired) => Ok(Revocation::AlreadyGone),
        Err(error) => Err(LogoutError(error)),
    }
}
