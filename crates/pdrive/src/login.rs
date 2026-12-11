//! `pdrive login` and `pdrive logout`: the password sign-in, its session
//! stored in the Secret Service, and its revocation. The password, the second password and the
//! codes are read from the terminal without echo where it makes sense, held only in wiped memory,
//! and never written anywhere.

use std::io::{BufRead, Write};
use std::os::fd::AsFd;

use pdrive_proton::account::login::{
    LoginAttemptError, LogoutError, Next, RetryLoginError, Revocation, SecondFactorCode,
    SecondFactorError, SecondPasswordError, SignedIn, StartLoginError, Started, Username,
    logout as revoke, start,
};
use pdrive_proton::api::ApiClient;
use pdrive_proton::crypto::{KeyPassword, LoginPassword};
use pdrive_proton::session::{AuthenticatedClient, ClientUid, MemorySessionStore, NewClientError};
use zeroize::Zeroizing;

use crate::secret_store::{
    self, FindSessionError, LOGIN_LOCK_PATIENCE, LockWait, Prompting, Removal, SessionLock,
    StoredSessionError,
};
use crate::{Environment, Exit, RunError, THIRD_PARTY_NOTICE, api_base, fail, state_folder};

/// Whether the terminal shows what is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Echo {
    On,
    Off,
}

#[derive(Debug, thiserror::Error)]
enum ReadAnswerError {
    #[error("no answer (end of input)")]
    EndOfInput,
    #[error("cannot read the answer: {0}")]
    Io(#[from] std::io::Error),
}

/// One line typed on standard input, without its line ending. With [`Echo::Off`] on a terminal,
/// what is typed is not shown (the line feed is); from a pipe, the line as it comes.
fn read_answer(echo: Echo) -> Result<Zeroizing<String>, ReadAnswerError> {
    use rustix::termios::{LocalModes, OptionalActions, isatty, tcgetattr, tcsetattr};
    let stdin = std::io::stdin();
    let restore = if echo == Echo::Off && isatty(stdin.as_fd()) {
        let original = tcgetattr(stdin.as_fd()).map_err(std::io::Error::from)?;
        let mut silent = original.clone();
        silent.local_modes.remove(LocalModes::ECHO);
        silent.local_modes.insert(LocalModes::ECHONL);
        tcsetattr(stdin.as_fd(), OptionalActions::Now, &silent).map_err(std::io::Error::from)?;
        Some(original)
    } else {
        None
    };
    // Reserved up front, so that a long password is not copied into growing buffers that would
    // not be wiped.
    let mut line = Zeroizing::new(String::with_capacity(1024));
    let read = stdin.lock().read_line(&mut line);
    if let Some(original) = restore {
        // Best effort: nothing more can be done for a terminal that refuses its own settings.
        let _ = tcsetattr(stdin.as_fd(), OptionalActions::Now, &original);
    }
    if read? == 0 {
        return Err(ReadAnswerError::EndOfInput);
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(line)
}

#[derive(Debug)]
enum AskError {
    /// The question could not be written.
    Output(std::io::Error),
    Answer(ReadAnswerError),
}

/// Prints `question` and reads the answer.
fn ask(question: &str, echo: Echo, stdout: &mut impl Write) -> Result<Zeroizing<String>, AskError> {
    write!(stdout, "{question}").map_err(AskError::Output)?;
    stdout.flush().map_err(AskError::Output)?;
    read_answer(echo).map_err(AskError::Answer)
}

/// What the user reads when no answer came.
fn unanswered(error: AskError, stderr: &mut impl Write) -> Result<Exit, RunError> {
    match error {
        AskError::Output(error) => Err(RunError::Output(error)),
        AskError::Answer(error) => fail(stderr, &format!("Error: {error}")),
    }
}

/// The message of a failed sign-in.
fn start_message(error: &LoginAttemptError) -> String {
    format!("Error: {error}")
}

#[derive(Debug, thiserror::Error)]
enum RevokeSessionError {
    #[error(transparent)]
    Client(NewClientError),
    #[error(transparent)]
    Revoke(LogoutError),
}

/// Ends `session` on Proton's side (`DELETE auth/v4`).
fn revoke_session(
    api: ApiClient,
    session: pdrive_proton::session::Session,
) -> Result<Revocation, RevokeSessionError> {
    let client = AuthenticatedClient::new(api, Box::new(MemorySessionStore::new(session)))
        .map_err(RevokeSessionError::Client)?;
    revoke(&client).map_err(RevokeSessionError::Revoke)
}

/// `pdrive login`.
pub fn login(
    username: Option<String>,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    writeln!(stdout, "{THIRD_PARTY_NOTICE}").map_err(RunError::Output)?;
    let (base, policy) = match api_base(environment) {
        Ok(base) => base,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let folder = match state_folder(environment) {
        Ok(folder) => folder,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    // Held until the new session is stored: no other pdrive uses the item meanwhile. A daemon
    // that is signed out holds it only while it looks in the keyring (waited for), and picks
    // the new session up by itself.
    let lock = match SessionLock::acquire(&folder, LockWait::UpTo(LOGIN_LOCK_PATIENCE)) {
        Ok(lock) => lock,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let access = environment.secret_service;
    let previous = match secret_store::stored(&lock, access, Prompting::Allowed) {
        Ok(previous) => previous,
        Err(
            error @ StoredSessionError::Find(
                FindSessionError::Unreadable(_) | FindSessionError::Ambiguous,
            ),
        ) => {
            return fail(
                stderr,
                &format!("Error: {error}; run `pdrive logout` first to remove it"),
            );
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let username = match username {
        Some(username) => username,
        None => match ask("Username: ", Echo::On, stdout) {
            Ok(answer) => answer.as_str().to_owned(),
            Err(error) => return unanswered(error, stderr),
        },
    };
    let username = match Username::new(&username) {
        Ok(username) => username,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let password = match ask("Password: ", Echo::Off, stdout) {
        Ok(answer) => LoginPassword::new(answer.as_str().to_owned()),
        Err(error) => return unanswered(error, stderr),
    };
    let api = ApiClient::new(base, policy);
    let next = match start(api, &username, password) {
        Ok(Started::Authenticated(next)) => next,
        Ok(Started::HumanVerification(needed)) => {
            writeln!(
                stdout,
                "Proton asks you to prove that you are human. Open this page in a browser, \
                 complete the verification, then press Enter here:\n\n  {}\n",
                needed.challenge().page()
            )
            .map_err(RunError::Output)?;
            if let Err(error) = ask("", Echo::On, stdout) {
                return unanswered(error, stderr);
            }
            match needed.retry() {
                Ok(next) => next,
                Err(RetryLoginError::Login(error)) => return fail(stderr, &start_message(&error)),
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            }
        }
        Err(StartLoginError(error)) => return fail(stderr, &start_message(&error)),
    };
    let next = match next {
        Next::SecondFactor(pending) => {
            let code = match ask("Two-factor code: ", Echo::On, stdout) {
                Ok(answer) => answer,
                Err(error) => return unanswered(error, stderr),
            };
            let code = match SecondFactorCode::new(&code) {
                Ok(code) => code,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            match pending.submit(&code) {
                Ok(next) => next,
                Err(SecondFactorError::WrongCode) => {
                    return fail(
                        stderr,
                        "Error: wrong two-factor code; nothing was kept, run `pdrive login` \
                         again",
                    );
                }
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            }
        }
        other @ (Next::SecondPassword(_) | Next::SignedIn(_)) => other,
    };
    let signed_in: SignedIn = match next {
        Next::SignedIn(signed_in) => signed_in,
        Next::SecondPassword(pending) => {
            let password = match ask("Second password (mailbox password): ", Echo::Off, stdout) {
                Ok(answer) => KeyPassword::new(answer.as_str().to_owned()),
                Err(error) => return unanswered(error, stderr),
            };
            match pending.submit(&password) {
                Ok(signed_in) => signed_in,
                Err(SecondPasswordError::WrongSecondPassword) => {
                    return fail(
                        stderr,
                        "Error: wrong second password; nothing was kept, run `pdrive login` \
                         again",
                    );
                }
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            }
        }
        // Submitting the code only ever leads to the second password or the end.
        Next::SecondFactor(_) => {
            return fail(stderr, "Error: Proton asked for the two-factor code twice");
        }
    };
    let account = signed_in.account().clone();
    // The drafts of interrupted uploads name this installation's `ClientUID`: a new sign-in of
    // the same account keeps it, or they would block their names (bug B287 of the community
    // client).
    let (client_uid, replaced) = match previous {
        Some(previous) if previous.account == account => (
            previous.session.client_uid().clone(),
            Some(previous.session),
        ),
        Some(previous) => {
            signed_in.abandon();
            return fail(
                stderr,
                &format!(
                    "Error: pdrive is signed in as {}; run `pdrive logout` first to sign in as {}",
                    previous.account.as_str(),
                    account.as_str()
                ),
            );
        }
        None => match ClientUid::generate() {
            Ok(client_uid) => (client_uid, None),
            Err(error) => {
                signed_in.abandon();
                return fail(stderr, &format!("Error: {error}"));
            }
        },
    };
    let (api, session) = signed_in.into_session(client_uid);
    if let Err(error) = secret_store::store(&lock, access, &account, &session) {
        // Best effort: without its tokens, which are nowhere else, the session is useless.
        let _ = revoke_session(api, session);
        return fail(
            stderr,
            &format!("Error: {error}; the new session was revoked, nothing was kept"),
        );
    }
    drop(session);
    writeln!(
        stdout,
        "Signed in as {}. The session is kept in the system keyring (never your password).",
        account.as_str()
    )
    .map_err(RunError::Output)?;
    // The session it replaces would otherwise stay open on Proton's side until it expires.
    if let Some(replaced) = replaced
        && let Err(error) = revoke_session(api, replaced)
    {
        writeln!(
            stderr,
            "Warning: the previous session could not be revoked on Proton's side ({error}); end \
             it in the security settings of your account if you want it closed now"
        )
        .map_err(RunError::Output)?;
    }
    Ok(Exit::Success)
}

/// `pdrive logout`: revokes the keyring's session (`DELETE auth/v4`), then removes it, even if
/// Proton could not be reached (like the official Windows client). An imported session file is
/// never touched.
pub fn logout(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let (base, policy) = match api_base(environment) {
        Ok(base) => base,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let folder = match state_folder(environment) {
        Ok(folder) => folder,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let lock = match SessionLock::acquire(&folder, LockWait::No) {
        Ok(lock) => lock,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let access = environment.secret_service;
    let stored = match secret_store::stored(&lock, access, Prompting::Allowed) {
        Ok(stored) => stored,
        // A broken item is still removed: that is what logout is for.
        Err(StoredSessionError::Find(
            FindSessionError::Unreadable(_) | FindSessionError::Ambiguous,
        )) => None,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let revoked = stored
        .as_ref()
        .map(|stored| revoke_session(ApiClient::new(base, policy), stored.session.clone()));
    let removed = match secret_store::remove(&lock, access) {
        Ok(removed) => removed,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    match (stored, revoked) {
        (Some(stored), Some(Ok(Revocation::Revoked | Revocation::AlreadyGone))) => writeln!(
            stdout,
            "Signed out of {}: the session is revoked and removed from the system keyring.",
            stored.account.as_str()
        )
        .map_err(RunError::Output)?,
        (Some(stored), Some(Err(error))) => {
            writeln!(
                stdout,
                "Signed out of {}: the session is removed from the system keyring.",
                stored.account.as_str()
            )
            .map_err(RunError::Output)?;
            writeln!(
                stderr,
                "Warning: it could not be revoked on Proton's side ({error}); end it in the \
                 security settings of your account if you want it closed now"
            )
            .map_err(RunError::Output)?;
        }
        _ if removed == Removal::Removed => writeln!(
            stdout,
            "Signed out: an unreadable session was removed from the system keyring."
        )
        .map_err(RunError::Output)?,
        _ => writeln!(stdout, "Not signed in.").map_err(RunError::Output)?,
    }
    Ok(Exit::Success)
}
