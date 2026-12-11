//! Helpers shared by the integration tests against the fake server.

// Makes these helpers test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]
#![allow(dead_code, reason = "each test crate uses its own subset")]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fake_proton::{DriveBuilder, FakeProton, FakeUser, IssuedTokens, KeyMaterial};
use pdrive_proton::api::{ApiBase, ApiClient, ApiCode, NetworkPolicy, SendError};
use pdrive_proton::session::{
    AccessToken, AuthenticatedClient, ClientUid, KeyPassphrase, MemorySessionStore, RefreshToken,
    RequestError, Session, Uid,
};

/// The `ClientUID` of the test installation, in the drafts it creates.
pub const CLIENT_UID: &str = "pdrive-test-client";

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
    alice_with_drive_and_key(build).0
}

/// [`alice_with_drive`], with the unlocked address key, to inspect what a client wrote with
/// [`fake_proton::inspect_node`].
pub fn alice_with_drive_and_key(build: impl FnOnce(&mut DriveBuilder)) -> (FakeUser, KeyMaterial) {
    let (user, address_key) =
        FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE).unwrap();
    let mut builder =
        DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
    build(&mut builder);
    (
        FakeUser {
            drive: Some(builder.build()),
            ..user
        },
        address_key,
    )
}

/// The rule of every real-account test (§ 14): stop at once on a human verification (9001), a
/// session lost after a refresh, or any unexpected answer, and say which step it was.
pub fn stop_on_request_error(step: &str, error: &RequestError, refreshes: u32) -> ! {
    match error {
        RequestError::SessionExpired => {
            panic!(
                "STOP ({step}): 401 after the refresh, or refresh refused (refreshes: {refreshes})"
            )
        }
        RequestError::Send(SendError::Api { failure, .. })
        | RequestError::RefreshUnavailable(SendError::Api { failure, .. })
            if failure.code == Some(ApiCode::HumanVerificationRequired) =>
        {
            panic!("STOP ({step}): human verification required (9001): {failure}")
        }
        other @ (RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_)
        | RequestError::Send(_)) => {
            panic!("STOP ({step}): unexpected answer (refreshes: {refreshes}): {other}")
        }
    }
}

/// `run-20261128T031500Z`, from the server's clock.
pub fn run_name(client: &AuthenticatedClient) -> String {
    let seconds = i64::try_from(client.api().server_time().unwrap().unix_seconds()).unwrap();
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to civil date (Howard Hinnant's algorithm), for a readable folder name.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "run-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

// ----- Shapes of responses: field names and JSON types, never values -----

/// For each path in a JSON document (`Link.Name`, `Links[].File.ActiveRevision`), the JSON types
/// seen there. Arrays merge their elements, so the shape of a batch covers files and folders.
pub type Shape = BTreeMap<String, BTreeSet<&'static str>>;

fn json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        serde_json::Value::Number(_) => "float",
        serde_json::Value::String(text) if text.is_empty() => "empty string",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(items) if items.is_empty() => "empty array",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

pub fn record_shape(value: &serde_json::Value, path: &str, shape: &mut Shape) {
    shape
        .entry(path.to_owned())
        .or_default()
        .insert(json_type(value));
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                let child = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                record_shape(field, &child, shape);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                record_shape(item, &format!("{path}[]"), shape);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

pub fn shape_of(body: &[u8], step: &str) -> Shape {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_else(|error| {
        panic!(
            "STOP ({step}): the response is not JSON (line {})",
            error.line()
        )
    });
    let mut shape = Shape::new();
    record_shape(&value, "", &mut shape);
    shape
}

/// Differences between the real server's shape and the fake's, one line each.
pub fn compare_shapes(real: &Shape, fake: &Shape) -> Vec<String> {
    let mut differences = Vec::new();
    for (path, types) in real {
        match fake.get(path) {
            None => differences.push(format!("only real: {path} ({})", joined(types))),
            Some(fake_types) if fake_types != types => differences.push(format!(
                "types differ: {path}: real {} / fake {}",
                joined(types),
                joined(fake_types)
            )),
            Some(_) => {}
        }
    }
    for (path, types) in fake {
        if !real.contains_key(path) {
            differences.push(format!("only fake: {path} ({})", joined(types)));
        }
    }
    differences
}

fn joined(types: &BTreeSet<&'static str>) -> String {
    types.iter().copied().collect::<Vec<_>>().join("|")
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
        ClientUid::new(CLIENT_UID.to_owned()).unwrap(),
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
