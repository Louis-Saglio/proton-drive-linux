//! Helpers shared by the integration tests against the fake server.

// Makes these helpers test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]
#![allow(dead_code, reason = "each test crate uses its own subset")]

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fake_proton::{DriveBuilder, FakeProton, FakeUser, IssuedTokens};
use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
use pdrive_proton::session::{
    AccessToken, AuthenticatedClient, KeyPassphrase, MemorySessionStore, RefreshToken, Session, Uid,
};

/// 31 bytes, the size of a real key passphrase; it locks the fake account's user keys.
pub const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
/// [`KEY_PASSPHRASE`] in base64, as the session file stores it.
pub const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

pub fn alice() -> FakeUser {
    FakeUser {
        used_space: 1_288_490_189,
        max_space: 536_870_912_000,
        ..FakeUser::generated("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap()
    }
}

pub fn fake() -> FakeProton {
    FakeProton::start(alice()).unwrap()
}

/// Alice with a Drive whose tree `build` makes (its root is `builder.root()`).
pub fn alice_with_drive(build: impl FnOnce(&mut DriveBuilder)) -> FakeUser {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let mut builder =
        DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    build(&mut builder);
    FakeUser {
        drive: Some(builder.build()),
        ..user
    }
}

/// Short delays so that retry tests run in milliseconds.
pub fn fast_policy() -> NetworkPolicy {
    NetworkPolicy {
        max_attempts: NonZeroU32::new(3).unwrap(),
        backoff_base: Duration::from_millis(10),
        backoff_cap: Duration::from_millis(50),
        default_retry_after: Duration::from_millis(10),
        retry_after_cap: Duration::from_secs(5),
        request_timeout: Duration::from_secs(5),
        // No pacing in the tests: the production pace is covered by the unit tests.
        requests_per_second: NonZeroU32::new(1_000_000).unwrap(),
        burst: NonZeroU32::new(1_000).unwrap(),
    }
}

pub fn api(fake: &FakeProton, policy: NetworkPolicy) -> ApiClient {
    ApiClient::new(ApiBase::loopback(fake.base_url()).unwrap(), policy)
}

pub fn session(tokens: &IssuedTokens) -> Session {
    Session::new(
        Uid::new(tokens.uid.clone()),
        AccessToken::new(tokens.access_token.clone()),
        RefreshToken::new(tokens.refresh_token.clone()),
        KeyPassphrase::new(KEY_PASSPHRASE.to_vec()),
    )
}

pub fn memory_client(
    fake: &FakeProton,
    policy: NetworkPolicy,
) -> (AuthenticatedClient, MemorySessionStore, IssuedTokens) {
    let tokens = fake.open_session();
    let store = MemorySessionStore::new(session(&tokens));
    let client = AuthenticatedClient::new(api(fake, policy), Box::new(store.clone())).unwrap();
    (client, store, tokens)
}

/// Writes a session file in rclone's format, with fields pdrive does not know about.
pub fn write_session_file(directory: &Path, tokens: &IssuedTokens) -> PathBuf {
    let path = directory.join("live-session.json");
    let document = serde_json::json!({
        "client_uid": tokens.uid,
        "client_access_token": tokens.access_token,
        "client_refresh_token": tokens.refresh_token,
        "client_salted_key_pass": KEY_PASSPHRASE_BASE64,
        "username": "alice",
        "written_by": { "tool": "hermes", "notes": [1, 2, 3] },
    });
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    path
}

pub fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}
