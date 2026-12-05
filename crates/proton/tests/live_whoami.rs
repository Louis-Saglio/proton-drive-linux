//! Real-account test (read-only): `core/v4/users` with the imported session.
//!
//! Ignored by default and never run by `gate.sh`. Rules: `docs/DEVELOPER_GUIDE.md` § Tests on a
//! real account. Run once, by hand:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive-proton --test live_whoami -- --ignored --test-threads=1
//! ```
//!
//! Prints nothing but the outcome: no name, no token, no quota.

use pdrive_proton::account::{FetchUserInfoError, fetch_user_info};
use pdrive_proton::api::{ApiBase, ApiClient, ApiCode, NetworkPolicy, SendError};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore, RequestError};

#[test]
#[ignore = "real Proton account: run by hand, once (see docs/DEVELOPER_GUIDE.md § Tests on a real account)"]
fn whoami_on_the_real_account() {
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

    let outcome = fetch_user_info(&client);
    let refreshed = client.refreshes();

    match outcome {
        Ok(_) => println!("whoami OK (refreshes: {refreshed})"),
        Err(FetchUserInfoError::Request(RequestError::SessionExpired)) => {
            panic!("STOP: 401 after the refresh, or refresh refused (refreshes: {refreshed})")
        }
        Err(FetchUserInfoError::Request(
            RequestError::Send(SendError::Api { failure, .. })
            | RequestError::RefreshUnavailable(SendError::Api { failure, .. }),
        )) if failure.code == Some(ApiCode::HumanVerificationRequired) => {
            panic!("STOP: human verification required (9001): {failure}")
        }
        Err(error) => panic!("STOP: unexpected answer (refreshes: {refreshed}): {error}"),
    }
}
