//! Session refresh and storage against the fake server.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake_proton::Fault;
use pdrive_proton::account::{FetchUserInfoError, fetch_user_info};
use pdrive_proton::session::{
    AuthenticatedClient, FileSessionStore, LoadSessionError, OpenSessionFileError, RequestError,
    SaveSessionError, Session, SessionStore,
};

fn expired(error: &FetchUserInfoError) -> bool {
    matches!(
        error,
        FetchUserInfoError::Request(RequestError::SessionExpired)
    )
}

#[test]
fn expired_access_token_is_refreshed_once_and_saved_before_the_replay() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let tokens = fake.open_session();
    let path = common::write_session_file(directory.path(), &tokens);
    let before = common::read_json(&path);
    // What the session file contains when each request reaches the server.
    let seen: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::default();
    {
        let seen = Arc::clone(&seen);
        let path = path.clone();
        fake.on_request(move |request| {
            seen.lock()
                .unwrap()
                .push((request.path.clone(), common::read_json(&path)));
        });
    }
    fake.expire_access_tokens();
    let store = FileSessionStore::open(&path).unwrap();
    let client =
        AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
            .unwrap();

    let user = fetch_user_info(&client).unwrap();

    assert_eq!(user.name.as_str(), "alice");
    assert_eq!(client.refreshes(), 1);
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert_ne!(fresh.refresh_token, tokens.refresh_token);
    let seen = seen.lock().unwrap();
    let paths: Vec<&str> = seen.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["core/v4/users", "auth/v4/refresh", "core/v4/users"]);
    // Before the refresh, the file still holds the old pair...
    assert_eq!(seen[1].1["client_refresh_token"], tokens.refresh_token);
    // ...and when the replayed request arrives, it already holds the new one.
    let at_replay = &seen[2].1;
    assert_eq!(at_replay["client_access_token"], fresh.access_token);
    assert_eq!(at_replay["client_refresh_token"], fresh.refresh_token);
    // Everything else is kept as it was, unknown fields included; pdrive added its own client
    // UID when it first opened the file.
    let after = common::read_json(&path);
    let mut expected = before.clone();
    expected["client_access_token"] = fresh.access_token.clone().into();
    expected["client_refresh_token"] = fresh.refresh_token.clone().into();
    expected["pdrive_client_uid"] = client.client_uid().as_str().into();
    assert_eq!(after, expected);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // No temporary file is left next to the session.
    let names: Vec<String> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["live-session.json"]);
}

/// The `ClientUID` that marks this installation's drafts outlives the process: generated and
/// written to the session file the first time pdrive opens it (before any draft can carry it),
/// then read back unchanged by every later run and kept by every refresh.
#[test]
fn the_client_uid_is_written_once_and_kept_from_run_to_run() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let tokens = fake.open_session();
    let path = common::write_session_file(directory.path(), &tokens);
    assert!(common::read_json(&path).get("pdrive_client_uid").is_none());

    let first = {
        let store = FileSessionStore::open(&path).unwrap();
        let written = common::read_json(&path);
        let client =
            AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
                .unwrap();
        assert_eq!(written["pdrive_client_uid"], client.client_uid().as_str());
        // The rest of the file is untouched by that write.
        assert_eq!(written["client_refresh_token"], tokens.refresh_token);
        assert_eq!(written["written_by"]["tool"], "hermes");
        client.client_uid().clone()
    };
    assert!(first.as_str().starts_with("pdrive-"));
    assert_eq!(first.as_str().len(), 39);

    fake.expire_access_tokens();
    let store = FileSessionStore::open(&path).unwrap();
    let client =
        AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
            .unwrap();
    fetch_user_info(&client).unwrap();
    assert_eq!(client.refreshes(), 1);
    assert_eq!(client.client_uid(), &first);
    assert_eq!(
        common::read_json(&path)["pdrive_client_uid"],
        first.as_str()
    );
    drop(client);

    // One that is not an identifier is refused by name, never replaced.
    let mut document = common::read_json(&path);
    document["pdrive_client_uid"] = "a b/c".into();
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert!(matches!(
        FileSessionStore::open(&path),
        Err(OpenSessionFileError::InvalidClientUid { .. })
    ));
    assert_eq!(common::read_json(&path)["pdrive_client_uid"], "a b/c");
}

#[test]
fn a_reloaded_session_file_works_without_another_refresh() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let path = common::write_session_file(directory.path(), &fake.open_session());
    fake.expire_access_tokens();
    {
        let store = FileSessionStore::open(&path).unwrap();
        let client =
            AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
                .unwrap();
        fetch_user_info(&client).unwrap();
    }

    let store = FileSessionStore::open(&path).unwrap();
    let client =
        AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
            .unwrap();
    fetch_user_info(&client).unwrap();

    assert_eq!(client.refreshes(), 0);
}

#[test]
fn a_refused_refresh_expires_the_session_and_nothing_more_is_sent() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let tokens = fake.open_session();
    let path = common::write_session_file(directory.path(), &tokens);
    // Somebody else refreshed this session: our refresh token is already consumed.
    {
        let mut thief = pdrive_proton::session::MemorySessionStore::new(common::session(&tokens));
        let thief_client = AuthenticatedClient::new(
            common::api(&fake, common::fast_policy()),
            Box::new(thief.clone()),
        )
        .unwrap();
        fake.expire_access_tokens();
        fetch_user_info(&thief_client).unwrap();
        assert_ne!(thief.load().unwrap(), common::session(&tokens));
    }
    let store = FileSessionStore::open(&path).unwrap();
    let client =
        AuthenticatedClient::new(common::api(&fake, common::fast_policy()), Box::new(store))
            .unwrap();
    fake.expire_access_tokens();
    let before = fake.requests().len();

    let error = fetch_user_info(&client).unwrap_err();

    assert!(expired(&error), "{error:?}");
    let new_requests: Vec<String> = fake.requests()[before..]
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(new_requests, ["core/v4/users", "auth/v4/refresh"]);
    // The file is left untouched, and the client stays silent from now on.
    assert_eq!(
        common::read_json(&path)["client_refresh_token"],
        tokens.refresh_token
    );
    let error = fetch_user_info(&client).unwrap_err();
    assert!(expired(&error), "{error:?}");
    assert_eq!(fake.requests().len(), before + 2);
}

#[test]
fn unauthorized_right_after_a_refresh_expires_the_session() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    let unauthorized = || Fault::Status {
        status: 401,
        retry_after: None,
    };
    fake.push_fault(unauthorized()).unwrap();
    fake.push_fault(Fault::Delay(Duration::ZERO)).unwrap();
    fake.push_fault(unauthorized()).unwrap();

    let error = fetch_user_info(&client).unwrap_err();

    assert!(expired(&error), "{error:?}");
    assert_eq!(fake.requests().len(), 3);
    assert!(expired(&fetch_user_info(&client).unwrap_err()));
    assert_eq!(fake.requests().len(), 3);
}

#[test]
fn a_second_store_on_the_same_session_is_refused() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let path = common::write_session_file(directory.path(), &fake.open_session());
    let first = FileSessionStore::open(&path).unwrap();

    let second = FileSessionStore::open(&path);

    assert!(
        matches!(second, Err(OpenSessionFileError::AlreadyLocked { .. })),
        "the second store must not get the lock"
    );
    drop(first);
    FileSessionStore::open(&path).unwrap();
}

#[test]
fn the_lock_survives_the_rename_done_by_a_save() {
    let fake = common::fake();
    let directory = tempfile::tempdir().unwrap();
    let path = common::write_session_file(directory.path(), &fake.open_session());
    let mut first = FileSessionStore::open(&path).unwrap();
    // A save replaces the file by rename: the lock must survive it.
    let session = first.load().unwrap();
    first.save(&session).unwrap();

    assert!(matches!(
        FileSessionStore::open(&path),
        Err(OpenSessionFileError::AlreadyLocked { .. })
    ));
}

#[test]
fn a_session_file_with_a_missing_field_is_refused_by_name() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    std::fs::write(
        &path,
        r#"{"client_uid":"u","client_access_token":"a","client_salted_key_pass":"AAAA"}"#,
    )
    .unwrap();

    let Err(error) = FileSessionStore::open(&path) else {
        panic!("a session without refresh token must be refused");
    };

    assert!(
        error.to_string().contains("client_refresh_token"),
        "{error}"
    );
}

#[test]
fn errors_about_the_session_file_never_quote_its_secrets() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    std::fs::write(
        &path,
        r#"{"client_uid":"uid-secret","client_access_token":"access-secret",
            "client_refresh_token":"refresh-secret","client_salted_key_pass":"not base64 secret!"}"#,
    )
    .unwrap();

    let Err(error) = FileSessionStore::open(&path) else {
        panic!("an invalid key passphrase must be refused");
    };

    let shown = format!("{error} {error:?}");
    assert!(shown.contains("client_salted_key_pass"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
}

#[test]
fn debug_output_of_a_session_reveals_no_secret() {
    let fake = common::fake();
    let tokens = fake.open_session();
    let directory = tempfile::tempdir().unwrap();
    let path = common::write_session_file(directory.path(), &tokens);
    let mut store = FileSessionStore::open(&path).unwrap();
    let session = store.load().unwrap();

    let shown = format!("{session:?} {session:#?}");

    for secret in [
        tokens.uid.as_str(),
        tokens.access_token.as_str(),
        tokens.refresh_token.as_str(),
        common::KEY_PASSPHRASE_BASE64,
        "salted-key-pass",
    ] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains("redacted"));
}

/// Store whose saves fail until told otherwise.
#[derive(Clone)]
struct FlakyStore {
    session: Arc<Mutex<Session>>,
    failing: Arc<Mutex<bool>>,
}

impl SessionStore for FlakyStore {
    fn load(&mut self) -> Result<Session, LoadSessionError> {
        Ok(self.session.lock().unwrap().clone())
    }

    fn save(&mut self, session: &Session) -> Result<(), SaveSessionError> {
        if *self.failing.lock().unwrap() {
            return Err(SaveSessionError("disk full".into()));
        }
        *self.session.lock().unwrap() = session.clone();
        Ok(())
    }
}

#[test]
fn nothing_is_sent_while_a_refreshed_session_is_not_saved() {
    let fake = common::fake();
    let tokens = fake.open_session();
    let store = FlakyStore {
        session: Arc::new(Mutex::new(common::session(&tokens))),
        failing: Arc::new(Mutex::new(true)),
    };
    let client = AuthenticatedClient::new(
        common::api(&fake, common::fast_policy()),
        Box::new(store.clone()),
    )
    .unwrap();
    fake.expire_access_tokens();

    let error = fetch_user_info(&client).unwrap_err();

    assert!(
        matches!(
            error,
            FetchUserInfoError::Request(RequestError::SaveSession(_))
        ),
        "{error:?}"
    );
    assert_eq!(fake.requests().len(), 2);
    // Still failing: the client refuses to send anything.
    assert!(fetch_user_info(&client).is_err());
    assert_eq!(fake.requests().len(), 2);
    // Once the save succeeds, the client goes on with the new tokens, without a new refresh.
    *store.failing.lock().unwrap() = false;
    fetch_user_info(&client).unwrap();
    assert_eq!(fake.requests().len(), 3);
    assert_eq!(client.refreshes(), 1);
    let saved = store.session.lock().unwrap().clone();
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert_eq!(saved, {
        let mut expected = fresh.clone();
        expected.uid = tokens.uid.clone();
        common::session(&expected)
    });
}

#[test]
fn an_unsaved_refreshed_session_is_known_and_saved_again_on_demand() {
    let fake = common::fake();
    let tokens = fake.open_session();
    let store = FlakyStore {
        session: Arc::new(Mutex::new(common::session(&tokens))),
        failing: Arc::new(Mutex::new(true)),
    };
    let client = AuthenticatedClient::new(
        common::api(&fake, common::fast_policy()),
        Box::new(store.clone()),
    )
    .unwrap();
    assert!(!client.has_unsaved_session());
    client.save_pending().unwrap();
    fake.expire_access_tokens();

    assert!(fetch_user_info(&client).is_err());

    assert!(client.has_unsaved_session());
    assert!(client.save_pending().is_err());
    assert!(client.has_unsaved_session());
    *store.failing.lock().unwrap() = false;
    client.save_pending().unwrap();
    assert!(!client.has_unsaved_session());
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert_eq!(
        store.session.lock().unwrap().refresh_token(),
        &pdrive_proton::session::RefreshToken::new(fresh.refresh_token)
    );
    // Nothing was sent to save it.
    assert_eq!(fake.requests().len(), 2);
}
