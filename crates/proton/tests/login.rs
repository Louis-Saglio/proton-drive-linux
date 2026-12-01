//! Signing in with the password against the fake server, whose side of SRP is Proton's own
//! (`proton_srp::ServerInteraction`) and whose modulus is really signed by Proton's modulus key.

#![cfg(test)]

mod common;

use common::{CLIENT_UID, api, fast_policy};
use fake_proton::{
    FakeChallenge, FakeLogin, FakeProton, FakeSecondFactor, FakeUser, RecordedRequest,
    VerificationStep,
};
use pdrive_proton::account::login::{
    LoginAttemptError, Next, RetryLoginError, Revocation, SecondFactorCode, SecondFactorError,
    SecondPasswordError, SignedIn, StartLoginError, Started, Username, logout, start,
};
use pdrive_proton::account::{fetch_user_info, unlock_account_keys};
use pdrive_proton::crypto::{KeyPassword, LoginPassword, SrpProofsError};
use pdrive_proton::session::{AuthenticatedClient, ClientUid, MemorySessionStore};

const PASSWORD: &str = "correct horse battery staple ä";
const SECOND_PASSWORD: &str = "mailbox password";
const CODE: &str = "123456";

fn account(login: &FakeLogin) -> FakeProton {
    let passphrase = login.key_passphrase().unwrap();
    let user = FakeUser::generated("alice", "alice@proton.test", &passphrase).unwrap();
    let fake = FakeProton::start(user).unwrap();
    fake.enable_login(login.clone()).unwrap();
    fake
}

fn login(two_passwords: bool, totp: bool) -> FakeLogin {
    FakeLogin {
        second_password: two_passwords.then(|| SECOND_PASSWORD.to_owned()),
        second_factor: if totp {
            FakeSecondFactor::Totp(CODE.to_owned())
        } else {
            FakeSecondFactor::None
        },
        ..FakeLogin::new("alice", PASSWORD)
    }
}

fn begin(fake: &FakeProton, password: &str) -> Result<Started, LoginAttemptError> {
    start(
        api(fake, fast_policy()),
        &Username::new(" alice ").unwrap(),
        LoginPassword::new(password.to_owned()),
    )
    .map_err(|StartLoginError(error)| error)
}

fn authenticated(started: Started) -> Next {
    match started {
        Started::Authenticated(next) => next,
        Started::HumanVerification(_) => panic!("unexpected human verification"),
    }
}

/// Goes through every step the account asks for, with the right answers.
fn finish(next: Next) -> SignedIn {
    match next {
        Next::SignedIn(signed_in) => signed_in,
        Next::SecondFactor(pending) => finish(
            pending
                .submit(&SecondFactorCode::new(CODE).unwrap())
                .unwrap(),
        ),
        Next::SecondPassword(pending) => pending
            .submit(&KeyPassword::new(SECOND_PASSWORD.to_owned()))
            .unwrap(),
    }
}

fn count(fake: &FakeProton, method: &str, path: &str) -> usize {
    fake.requests()
        .iter()
        .filter(|request| request.method == method && request.path == path)
        .count()
}

fn requests_to(fake: &FakeProton, method: &str, path: &str) -> Vec<RecordedRequest> {
    fake.requests()
        .into_iter()
        .filter(|request| request.method == method && request.path == path)
        .collect()
}

/// The session works for what pdrive does next: its tokens read the account, its key
/// passphrase unlocks the keys.
fn assert_usable(fake: &FakeProton, signed_in: SignedIn) {
    assert_eq!(signed_in.account().as_str(), "alice");
    assert_eq!(signed_in.keys().user_keys().len(), 1);
    let (api, session) = signed_in.into_session(ClientUid::new(CLIENT_UID.to_owned()).unwrap());
    assert_eq!(fake.open_sessions().len(), 1);
    let client = AuthenticatedClient::new(api, Box::new(MemorySessionStore::new(session))).unwrap();
    let user = fetch_user_info(&client).unwrap();
    let keys = unlock_account_keys(&client, &user.keys).unwrap();
    assert!(keys.primary_address().unwrap().primary_key().is_some());
}

#[test]
fn signs_in_with_one_or_two_passwords_with_or_without_a_second_factor() {
    for (two_passwords, totp) in [(false, false), (false, true), (true, false), (true, true)] {
        let fake = account(&login(two_passwords, totp));

        let next = authenticated(begin(&fake, PASSWORD).unwrap());
        match (&next, two_passwords, totp) {
            (Next::SecondFactor(_), _, true)
            | (Next::SecondPassword(_), true, false)
            | (Next::SignedIn(_), false, false) => {}
            _ => panic!("unexpected step for {two_passwords} {totp}"),
        }
        let signed_in = finish(next);

        assert_eq!(fake.open_sessions().len(), 1, "{two_passwords} {totp}");
        // The salts are read during the sign-in, once: their route closes after it.
        assert_eq!(count(&fake, "GET", "core/v4/keys/salts"), 1);
        assert_eq!(count(&fake, "POST", "auth/v4/2fa"), usize::from(totp));
        assert_usable(&fake, signed_in);
        // The password itself never leaves the process, only SRP's proofs of it.
        for request in fake.requests() {
            let body = String::from_utf8_lossy(&request.body);
            assert!(
                !body.contains(PASSWORD),
                "{} {}",
                request.method,
                request.path
            );
            assert!(!body.contains(SECOND_PASSWORD), "{}", request.path);
        }
    }
}

#[test]
fn version_3_signs_in_and_older_versions_are_refused_before_any_proof() {
    let fake = account(&FakeLogin {
        srp_version: 3,
        ..login(false, false)
    });
    assert_usable(
        &fake,
        finish(authenticated(begin(&fake, PASSWORD).unwrap())),
    );

    let fake = account(&FakeLogin {
        srp_version: 2,
        ..login(false, false)
    });
    assert!(matches!(
        begin(&fake, PASSWORD),
        Err(LoginAttemptError::UnsupportedVersion(2))
    ));
    assert_eq!(count(&fake, "POST", "auth/v4"), 0);
}

#[test]
fn a_wrong_password_is_refused_once_and_not_replayed() {
    let fake = account(&login(false, true));

    assert!(matches!(
        begin(&fake, "wrong password"),
        Err(LoginAttemptError::WrongPassword)
    ));
    assert_eq!(count(&fake, "POST", "auth/v4/info"), 1);
    assert_eq!(count(&fake, "POST", "auth/v4"), 1);
    assert!(fake.open_sessions().is_empty());

    // 8002 whatever the proof (injected): the same typed error, the same single request.
    fake.refuse_next_sign_in().unwrap();
    assert!(matches!(
        begin(&fake, PASSWORD),
        Err(LoginAttemptError::WrongPassword)
    ));
    assert_eq!(count(&fake, "POST", "auth/v4"), 2);
    assert!(fake.open_sessions().is_empty());
}

#[test]
fn a_wrong_second_factor_code_ends_the_sign_in_and_revokes_its_session() {
    let fake = account(&login(false, true));
    let Next::SecondFactor(pending) = authenticated(begin(&fake, PASSWORD).unwrap()) else {
        panic!("expected the second factor step");
    };
    assert_eq!(fake.open_sessions().len(), 1);

    let result = pending.submit(&SecondFactorCode::new("654 321").unwrap());

    assert!(matches!(result, Err(SecondFactorError::WrongCode)));
    assert_eq!(count(&fake, "POST", "auth/v4/2fa"), 1);
    assert_eq!(count(&fake, "DELETE", "auth/v4"), 1);
    assert!(fake.open_sessions().is_empty());
    assert!(SecondFactorCode::new("").is_err());
    assert!(SecondFactorCode::new("12\u{1b}34").is_err());
}

#[test]
fn a_wrong_second_password_ends_the_sign_in_and_revokes_its_session() {
    let fake = account(&login(true, false));
    let Next::SecondPassword(pending) = authenticated(begin(&fake, PASSWORD).unwrap()) else {
        panic!("expected the second password step");
    };
    assert_eq!(pending.account().as_str(), "alice");

    // The login password does not lock the keys of a two-password account.
    let result = pending.submit(&KeyPassword::new(PASSWORD.to_owned()));

    assert!(matches!(
        result,
        Err(SecondPasswordError::WrongSecondPassword)
    ));
    assert_eq!(count(&fake, "DELETE", "auth/v4"), 1);
    assert!(fake.open_sessions().is_empty());
}

#[test]
fn a_modulus_whose_signature_does_not_verify_is_refused_before_any_proof_is_sent() {
    let fake = account(&login(false, false));
    fake.tamper_next_modulus().unwrap();

    assert!(matches!(
        begin(&fake, PASSWORD),
        Err(LoginAttemptError::Srp(SrpProofsError::ModulusRejected(_)))
    ));
    assert_eq!(count(&fake, "POST", "auth/v4"), 0);
}

#[test]
fn a_wrong_server_proof_is_refused_and_its_tokens_never_used() {
    let fake = account(&login(false, false));
    fake.corrupt_next_server_proof().unwrap();

    assert!(matches!(
        begin(&fake, PASSWORD),
        Err(LoginAttemptError::ServerProofMismatch)
    ));
    // Nothing more was sent with the session of a server that could not prove itself.
    let last = fake.requests().last().cloned().unwrap();
    assert_eq!(
        (last.method.as_str(), last.path.as_str()),
        ("POST", "auth/v4")
    );
}

#[test]
fn a_security_key_as_the_only_second_factor_is_refused_clearly() {
    let fake = account(&FakeLogin {
        second_factor: FakeSecondFactor::SecurityKeyOnly,
        ..login(false, false)
    });

    assert!(matches!(
        begin(&fake, PASSWORD),
        Err(LoginAttemptError::SecurityKeyOnly)
    ));
    assert!(fake.open_sessions().is_empty());
}

#[test]
fn a_human_verification_is_shown_then_the_challenged_request_replayed_once_with_its_token() {
    for step in [VerificationStep::Auth, VerificationStep::Info] {
        let fake = account(&login(false, true));
        fake.require_human_verification(FakeChallenge {
            step,
            token: "hv-token-1".to_owned(),
            web_url: Some("https://verify.proton.me/?methods=captcha&token=hv-token-1".to_owned()),
            solved: true,
        })
        .unwrap();

        let Started::HumanVerification(needed) = begin(&fake, PASSWORD).unwrap() else {
            panic!("expected a human verification");
        };
        assert_eq!(
            needed.challenge().page(),
            "https://verify.proton.me/?methods=captcha&token=hv-token-1"
        );
        let signed_in = finish(needed.retry().unwrap());

        let (challenged, other) = match step {
            VerificationStep::Auth => ("auth/v4", "auth/v4/info"),
            VerificationStep::Info => ("auth/v4/info", "auth/v4"),
        };
        let replays = requests_to(&fake, "POST", challenged);
        assert_eq!(replays.len(), 2);
        let replay = replays.last().unwrap();
        assert_eq!(
            replay.header("x-pm-human-verification-token"),
            Some("hv-token-1")
        );
        assert_eq!(
            replay.header("x-pm-human-verification-token-type"),
            Some("captcha,email")
        );
        assert!(
            replays
                .first()
                .unwrap()
                .header("x-pm-human-verification-token")
                .is_none()
        );
        for request in requests_to(&fake, "POST", other) {
            assert!(request.header("x-pm-human-verification-token").is_none());
        }
        assert_usable(&fake, signed_in);
    }
}

#[test]
fn a_human_verification_that_is_not_solved_ends_the_sign_in_after_the_one_replay() {
    let fake = account(&login(false, false));
    fake.require_human_verification(FakeChallenge {
        step: VerificationStep::Auth,
        token: "hv-token-2".to_owned(),
        web_url: None,
        solved: false,
    })
    .unwrap();

    let Started::HumanVerification(needed) = begin(&fake, PASSWORD).unwrap() else {
        panic!("expected a human verification");
    };
    // Without `WebUrl`, the verification page is built from the token.
    assert_eq!(
        needed.challenge().page(),
        "https://verify.proton.me/?methods=captcha%2Cemail&token=hv-token-2"
    );

    assert!(matches!(
        needed.retry(),
        Err(RetryLoginError::ChallengedAgain)
    ));
    assert_eq!(count(&fake, "POST", "auth/v4"), 2);
    assert!(fake.open_sessions().is_empty());
}

#[test]
fn logout_revokes_the_session_and_a_revoked_one_is_already_gone() {
    let fake = account(&login(false, false));
    let signed_in = finish(authenticated(begin(&fake, PASSWORD).unwrap()));
    let (api, session) = signed_in.into_session(ClientUid::new(CLIENT_UID.to_owned()).unwrap());
    let uid = fake.open_sessions().pop().unwrap();
    let client = AuthenticatedClient::new(api, Box::new(MemorySessionStore::new(session))).unwrap();

    assert_eq!(logout(&client).unwrap(), Revocation::Revoked);
    assert!(!fake.session_is_open(&uid));
    assert_eq!(logout(&client).unwrap(), Revocation::AlreadyGone);
}
