//! Real-account test (read-only): unlocks the user and address keys with the imported session.
//!
//! Ignored by default and never run by `gate.sh`. Rules: `docs/DEVELOPER_GUIDE.md` § Tests on a
//! real account. Run once, by hand:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive-proton --test live_keys -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Prints counts only: no name, no address, no key ID, no token, no key material.

// Makes the helper below test code for clippy's `allow-panic-in-tests`, like the test.
#![cfg(test)]

use pdrive_proton::account::{
    FetchUserInfoError, KeyUnlockFailure, UnlockAccountKeysError, fetch_user_info,
    unlock_account_keys,
};
use pdrive_proton::api::{ApiBase, ApiClient, ApiCode, NetworkPolicy, SendError};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore, RequestError};

fn stop_on_request_error(step: &str, error: &RequestError, refreshes: u32) -> ! {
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

#[test]
#[ignore = "real Proton account: run by hand, once (see docs/DEVELOPER_GUIDE.md § Tests on a real account)"]
fn keys_unlock_on_the_real_account() {
    let Some(path) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    let store = FileSessionStore::open(path)
        .unwrap_or_else(|error| panic!("STOP: cannot open the session: {error}"));
    let client = AuthenticatedClient::new(
        ApiClient::new(ApiBase::production(), NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .unwrap_or_else(|error| panic!("STOP: {error}"));

    let user = match fetch_user_info(&client) {
        Ok(user) => user,
        Err(FetchUserInfoError::Request(error)) => {
            stop_on_request_error("core/v4/users", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (core/v4/users): {error}"),
    };
    let keys = match unlock_account_keys(&client, &user.keys) {
        Ok(keys) => keys,
        Err(UnlockAccountKeysError::Request(error)) => {
            stop_on_request_error("core/v4/addresses", &error, client.refreshes())
        }
        // Typed errors of the key chain name no secret.
        Err(error) => panic!(
            "STOP (unlocking, refreshes: {}): {error}",
            client.refreshes()
        ),
    };

    let failed_user_keys = keys
        .failures()
        .iter()
        .filter(|failure| matches!(failure, KeyUnlockFailure::UserKey { .. }))
        .count();
    let failed_address_keys = keys.failures().len() - failed_user_keys;
    let signing = keys
        .primary_address()
        .and_then(|address| address.primary_key())
        .is_some();
    println!(
        "user keys: {} unlocked ({} listed, {failed_user_keys} failed), \
         address keys: {} unlocked over {} addresses ({failed_address_keys} failed), \
         signing key: {}, refreshes: {}",
        keys.user_keys().len(),
        user.keys.len(),
        keys.address_key_count(),
        keys.addresses().len(),
        if signing { "yes" } else { "no" },
        client.refreshes()
    );
    for failure in keys.failures() {
        // The reason only (typed, no key ID, no address): enough to diagnose, nothing personal.
        match failure {
            KeyUnlockFailure::UserKey { error, .. } => println!("  user key failed: {error}"),
            KeyUnlockFailure::AddressKey { error, .. } => {
                println!("  address key failed: {error}");
            }
        }
    }
    assert!(signing, "no signing key: the account cannot write to Drive");
}
