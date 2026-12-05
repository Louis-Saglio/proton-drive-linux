//! Signing in with a password (docs/protocol/02-authentication.md § Password sign-in to § Key
//! passphrase): `auth/v4/info`, `auth/v4`, `auth/v4/2fa`, `core/v4/keys/salts`, `DELETE auth/v4`,
//! with Proton's own server side of SRP (`proton_srp::ServerInteraction`) and a modulus really
//! signed by Proton's modulus key, so that the client's signature check stays on in the tests
//! (docs/protocol/02-authentication.md § Test vectors).

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::{FakeSession, RecordedRequest, Reply, State};

/// The modulus of go-srp's and proton-srp's tests (`srp_round_trip.rs`), signed by Proton's modulus
/// key ([V]
/// <https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/srp_test.go#L40-L52>).
pub const SIGNED_MODULUS: &str = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nW2z5HBi8RvsfYzZTS7qBaUxxPhsfHJFZpu3Kd6s1JafNrCCH9rfvPLrfuqocxWPgWDH2R8neK7PkNvjxto9TStuY5z7jAzWRvFWN9cQhAKkdWgy0JY6ywVn22+HFpF4cYesHrqFIKUPDMSSIlWjBVmEJZ/MusD44ZT29xcPrOqeZvwtCffKtGAIjLYPZIEbZKnDM1Dm3q2K/xS5h+xdhjnndhsrkwm9U9oyA2wxzSXFL+pdfj2fOdRwuR5nW0J2NFrq3kJjkRmpO/Genq1UW+TEknIWAb6VzJJJA244K/H8cnSx2+nSNZO3bbo6Ys228ruV9A8m6DhxmS+bihN3ttQ==\n-----BEGIN PGP SIGNATURE-----\nVersion: ProtonMail\nComment: https://protonmail.com\n\nwl4EARYIABAFAlwB1j0JEDUFhcTpUY8mAAD8CgEAnsFnF4cF0uSHKkXa1GIa\nGO86yMV4zDZEZcDSJo0fgr8A/AlupGN9EdHlsrZLmTA1vhIx+rOgxdEff28N\nkvNM7qIK\n=q6vu\n-----END PGP SIGNATURE-----";

/// The account's second factor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeSecondFactor {
    None,
    /// An authenticator app; the only code accepted is this one.
    Totp(String),
    /// A security key and nothing else (`2FA.Enabled = 2`).
    SecurityKeyOnly,
}

/// How the fake account signs in with a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeLogin {
    pub username: String,
    pub password: String,
    /// `Some`: two-password mode (`PasswordMode = 2`), this one locks the keys.
    pub second_password: Option<String>,
    pub second_factor: FakeSecondFactor,
    /// `auth/v4/info`'s `Version`; 3 and 4 hash the same way.
    pub srp_version: i64,
    /// The bcrypt salt of the primary user key (`core/v4/keys/salts`).
    pub key_salt: [u8; 16],
}

impl FakeLogin {
    /// One password, no second factor, version 4.
    #[must_use]
    pub fn new(username: &str, password: &str) -> Self {
        Self {
            username: username.to_owned(),
            password: password.to_owned(),
            second_password: None,
            second_factor: FakeSecondFactor::None,
            srp_version: 4,
            key_salt: *b"fake-key-salt-16",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot derive the key passphrase")]
pub struct KeyPassphraseError(#[from] proton_srp::MailboxHashError);

impl FakeLogin {
    /// The key passphrase this login derives, which must lock the account's user keys: the last 31
    /// characters of bcrypt of the key password ([V] docs/protocol/02-authentication.md § Key
    /// passphrase).
    pub fn key_passphrase(&self) -> Result<Vec<u8>, KeyPassphraseError> {
        let password = self.second_password.as_ref().unwrap_or(&self.password);
        let hash = proton_srp::mailbox_password_hash(password, &self.key_salt)?;
        Ok(hash.hashed_password().to_vec())
    }
}

/// Where a human verification is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationStep {
    Info,
    Auth,
}

/// A human verification (9001) the fake asks for, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeChallenge {
    pub step: VerificationStep,
    pub token: String,
    /// `Details.WebUrl`; `None`: absent from the answer.
    pub web_url: Option<String>,
    /// Whether the user "solved" it: if not, a replay with the token is challenged again.
    pub solved: bool,
}

/// Faults of the sign-in, each for the next exchange.
#[derive(Debug, Default)]
struct Faults {
    /// One character of the signed modulus changed: its signature no longer verifies.
    tamper_modulus: bool,
    /// The `ServerProof` of the next `auth/v4` is not the right one.
    corrupt_server_proof: bool,
    /// The next `auth/v4` is refused with 8002 whatever the proof.
    refuse_next_auth: bool,
    challenge: Option<FakeChallenge>,
}

pub(crate) struct LoginState {
    login: FakeLogin,
    srp_salt: String,
    verifier: proton_srp::ServerClientVerifier,
    /// Pending SRP exchanges by `SRPSession`; each is consumed by its `auth/v4`.
    exchanges: HashMap<String, proton_srp::ServerInteraction>,
    faults: Faults,
}

#[derive(Debug, thiserror::Error)]
pub enum NewLoginStateError {
    #[error("cannot make the password's SRP verifier")]
    Verifier(#[source] proton_srp::SRPError),
    #[error("the server side of SRP refuses the password's verifier")]
    ServerVerifier(#[source] proton_srp::SRPError),
}

impl LoginState {
    pub(crate) fn new(login: FakeLogin) -> Result<Self, NewLoginStateError> {
        let verifier: proton_srp::SRPVerifierB64 = proton_srp::SRPAuth::generate_verifier(
            &proton_srp::RPGPVerifier::default(),
            &login.password,
            None,
            SIGNED_MODULUS,
        )
        .map_err(NewLoginStateError::Verifier)?
        .into();
        Ok(Self {
            srp_salt: verifier.salt.clone(),
            verifier: proton_srp::ServerClientVerifier::try_from(&verifier)
                .map_err(NewLoginStateError::ServerVerifier)?,
            login,
            exchanges: HashMap::new(),
            faults: Faults::default(),
        })
    }

    pub(crate) fn tamper_modulus(&mut self) {
        self.faults.tamper_modulus = true;
    }

    pub(crate) fn corrupt_server_proof(&mut self) {
        self.faults.corrupt_server_proof = true;
    }

    pub(crate) fn refuse_next_auth(&mut self) {
        self.faults.refuse_next_auth = true;
    }

    pub(crate) fn challenge(&mut self, challenge: FakeChallenge) {
        self.faults.challenge = Some(challenge);
    }
}

/// What a session may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Full,
    /// Signed in with the password, waiting for the second factor: only `auth/v4/2fa` and
    /// `DELETE auth/v4`.
    SecondFactorPending,
}

/// [V] 9001 is a 422 with the challenge in `Details` (docs/protocol/02-authentication.md § Human
/// verification (9001)). With the right token in `x-pm-human-verification-token` and its type in
/// `-type`, a solved challenge lets the request through and is gone.
fn human_verification(
    state: &mut LoginState,
    step: VerificationStep,
    request: &RecordedRequest,
) -> Option<Reply> {
    let challenge = state.faults.challenge.as_ref()?;
    if challenge.step != step {
        return None;
    }
    let presented = request.header("x-pm-human-verification-token") == Some(&challenge.token)
        && request
            .header("x-pm-human-verification-token-type")
            .is_some_and(|kind| kind.split(',').any(|method| method == "captcha"));
    if presented && challenge.solved {
        state.faults.challenge = None;
        return None;
    }
    let mut details = json!({
        "HumanVerificationToken": challenge.token,
        "HumanVerificationMethods": ["captcha", "email"],
        "Title": "Human verification",
        "Description": "For security reasons, please complete CAPTCHA.",
        "Direct": 1,
        "ExpiresAt": 4_102_444_800_u64,
    });
    if let (Some(url), Some(object)) = (&challenge.web_url, details.as_object_mut()) {
        object.insert("WebUrl".to_owned(), Value::String(url.clone()));
    }
    Some(Reply {
        status: 422,
        body: json!({
            "Code": 9001,
            "Error": "For security reasons, please complete CAPTCHA.",
            "Details": details,
        }),
        raw: None,
        headers: Vec::new(),
    })
}

fn no_login() -> Reply {
    Reply::error(422, 8002, "Incorrect login credentials. Please try again.")
}

/// `POST auth/v4/info`: [V] `api-auth-types.ts:2064-2089`.
pub(crate) fn info(state: &mut State, request: &RecordedRequest) -> Reply {
    let serial = state.serial();
    let Some(login) = state.login.as_mut() else {
        return no_login();
    };
    if let Some(reply) = human_verification(login, VerificationStep::Info, request) {
        return reply;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Reply::error(400, 2001, "Body is not JSON");
    };
    // [S] an unknown name is refused like a wrong password.
    if body.get("Username").and_then(Value::as_str) != Some(login.login.username.as_str()) {
        return no_login();
    }
    let mut server = match proton_srp::ServerInteraction::new_with_modulus_extractor(
        &proton_srp::RPGPVerifier::default(),
        SIGNED_MODULUS,
        &login.verifier,
    ) {
        Ok(server) => server,
        Err(error) => return Reply::error(500, 500, &format!("fake-proton SRP: {error}")),
    };
    let ephemeral = server.generate_challenge().encode_b64();
    let srp_session = format!("{serial:032x}");
    login.exchanges.insert(srp_session.clone(), server);
    let modulus = if std::mem::take(&mut login.faults.tamper_modulus) {
        SIGNED_MODULUS.replacen("W2z5", "W2z6", 1)
    } else {
        SIGNED_MODULUS.to_owned()
    };
    Reply::ok(json!({
        "Code": 1000,
        "Modulus": modulus,
        "ServerEphemeral": ephemeral,
        "Version": login.login.srp_version,
        "Salt": login.srp_salt,
        "SRPSession": srp_session,
    }))
}

/// `POST auth/v4`: [V] `api-auth-types.ts:2222-2283`. [V] a challenge is consumed by its first
/// use (`go-proton-api/server/backend/api_auth.go:45-51`).
pub(crate) fn auth(state: &mut State, request: &RecordedRequest) -> Reply {
    let serial = state.serial();
    let Some(login) = state.login.as_mut() else {
        return no_login();
    };
    if let Some(reply) = human_verification(login, VerificationStep::Auth, request) {
        return reply;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Reply::error(400, 2001, "Body is not JSON");
    };
    let text = |name: &str| body.get(name).and_then(Value::as_str).unwrap_or_default();
    // [S] stricter: pdrive sends exactly these fields, never `Payload` nor `PersistentCookies`.
    let fields: Vec<&String> = body
        .as_object()
        .map(|object| object.keys().collect())
        .unwrap_or_default();
    if fields.len() != 4 {
        return Reply::error(400, 2001, "Unexpected fields (fake-proton)");
    }
    let Some(mut server) = login.exchanges.remove(text("SRPSession")) else {
        return Reply::error(422, 2001, "Invalid SRP session");
    };
    if text("Username") != login.login.username {
        return no_login();
    }
    let Ok(proof) =
        proton_srp::ServerClientProof::new(text("ClientEphemeral"), text("ClientProof"))
    else {
        return no_login();
    };
    let Ok(server_proof) = server.verify_proof(&proof) else {
        return no_login();
    };
    if std::mem::take(&mut login.faults.refuse_next_auth) {
        return no_login();
    }
    let mut server_proof = server_proof.0;
    if std::mem::take(&mut login.faults.corrupt_server_proof)
        && let Some(byte) = server_proof.first_mut()
    {
        *byte ^= 1;
    }
    let enabled = match login.login.second_factor {
        FakeSecondFactor::None => 0,
        FakeSecondFactor::Totp(_) => 1,
        FakeSecondFactor::SecurityKeyOnly => 2,
    };
    let scope = if enabled == 0 {
        Scope::Full
    } else {
        Scope::SecondFactorPending
    };
    let password_mode = if login.login.second_password.is_some() {
        2
    } else {
        1
    };
    let session = FakeSession {
        uid: format!("fake-uid-{serial}"),
        access_token: format!("fake-access-{serial}"),
        refresh_token: format!("fake-refresh-{serial}"),
        access_expired: false,
        scope,
        salts_open: true,
    };
    let reply = Reply::ok(json!({
        "Code": 1000,
        "UID": session.uid,
        "UserID": "fake-user-id",
        "AccessToken": session.access_token,
        "RefreshToken": session.refresh_token,
        "TokenType": "Bearer",
        "ExpiresIn": 360_000,
        "Scopes": scopes(scope),
        "ServerProof": STANDARD.encode(server_proof),
        "PasswordMode": password_mode,
        "2FA": { "Enabled": enabled, "FIDO2": { "AuthenticationOptions": null, "RegisteredKeys": [] } },
        "TemporaryPassword": 0,
        "EventID": "fake-event",
        "LocalID": 0,
    }));
    state.sessions.push(session);
    reply
}

/// [S] the scope names of a session waiting for its second factor are not in the sources read:
/// anything without `full`.
pub(crate) fn scopes(scope: Scope) -> Value {
    match scope {
        Scope::Full => json!(["full", "self", "drive"]),
        Scope::SecondFactorPending => json!(["twofactor"]),
    }
}

/// `POST auth/v4/2fa`: [V] 422 for a wrong code (`loginActions.ts:241-246`).
pub(crate) fn second_factor(state: &mut State, request: &RecordedRequest) -> Reply {
    let expected = match state.login.as_ref().map(|login| &login.login.second_factor) {
        Some(FakeSecondFactor::Totp(code)) => code.clone(),
        _ => return Reply::error(422, 2001, "No second factor to check"),
    };
    let Some(session) = session_of(state, request) else {
        return Reply::error(401, 401, "Invalid access token");
    };
    if session.scope != Scope::SecondFactorPending {
        return Reply::error(422, 2001, "Already authenticated");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Reply::error(400, 2001, "Body is not JSON");
    };
    if body.get("TwoFactorCode").and_then(Value::as_str) != Some(expected.as_str()) {
        return Reply::error(422, 8002, "Incorrect code. Please try again.");
    }
    session.scope = Scope::Full;
    Reply::ok(json!({ "Code": 1000, "Scopes": scopes(Scope::Full) }))
}

/// `GET core/v4/keys/salts`: [V] a "locked route" (`api-core-types.ts:1413-1417`), [R] open only
/// for a while after a password sign-in. [S] the fake keeps it open until the session is first
/// refreshed, and never for a session that was not opened by a password; elsewhere 403.
pub(crate) fn salts(state: &mut State, request: &RecordedRequest) -> Reply {
    let Some(session) = session_of(state, request) else {
        return Reply::error(401, 401, "Invalid access token");
    };
    if session.scope != Scope::Full || !session.salts_open {
        return Reply::error(403, 9101, "Access to this resource is locked (fake-proton)");
    }
    let Some(login) = state.login.as_ref() else {
        return Reply::error(403, 9101, "Access to this resource is locked (fake-proton)");
    };
    let primary = state
        .user
        .user_keys
        .iter()
        .find(|key| key.primary)
        .or(state.user.user_keys.first())
        .map(|key| key.id.clone());
    // The others first, each with another salt: a client that takes "the first of the list"
    // instead of the primary key's derives a wrong passphrase.
    let mut salts: Vec<Value> = state
        .user
        .user_keys
        .iter()
        .filter(|key| Some(&key.id) != primary.as_ref())
        .map(|key| json!({ "ID": key.id, "KeySalt": STANDARD.encode(*b"another-salt-16b") }))
        .collect();
    if let Some(primary) = primary {
        salts.push(json!({ "ID": primary, "KeySalt": STANDARD.encode(login.login.key_salt) }));
    }
    Reply::ok(json!({ "Code": 1000, "KeySalts": salts }))
}

/// `DELETE auth/v4`: revokes the session ([V] `go-proton-api/auth.go:15-19`).
pub(crate) fn logout(state: &mut State, request: &RecordedRequest) -> Reply {
    let Some(uid) = session_of(state, request).map(|session| session.uid.clone()) else {
        return Reply::error(401, 401, "Invalid access token");
    };
    state.sessions.retain(|session| session.uid != uid);
    Reply::ok(json!({ "Code": 1000 }))
}

/// The session of a request's `x-pm-uid` and bearer token, whatever its scope.
fn session_of<'a>(state: &'a mut State, request: &RecordedRequest) -> Option<&'a mut FakeSession> {
    let uid = request.header("x-pm-uid")?;
    let token = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))?;
    state.sessions.iter_mut().find(|session| {
        session.uid == uid && session.access_token == token && !session.access_expired
    })
}
