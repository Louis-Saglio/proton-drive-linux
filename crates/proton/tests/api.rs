//! HTTP transport against the fake server: headers, retries, allow-list, server clock.

mod common;

use std::time::{Duration, Instant};

use fake_proton::Fault;
use pdrive_proton::account::{FetchUserInfoError, fetch_user_info};
use pdrive_proton::api::{
    APP_VERSION, ApiCode, FailureKind, Method, NetworkPolicy, Route, SendError, Traffic,
};
use pdrive_proton::session::RequestError;

#[test]
fn every_request_carries_the_mandatory_headers() {
    let fake = common::fake();
    let (client, _store, tokens) = common::memory_client(&fake, common::fast_policy());
    fake.expire_access_tokens();

    fetch_user_info(&client).unwrap();

    let requests = fake.requests();
    let routes: Vec<(&str, &str)> = requests
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        routes,
        [
            ("GET", "core/v4/users"),
            ("POST", "auth/v4/refresh"),
            ("GET", "core/v4/users"),
        ]
    );
    for request in &requests {
        assert_eq!(request.header("x-pm-appversion"), Some(APP_VERSION));
        assert_eq!(
            request.header("user-agent"),
            Some(format!("pdrive/{} (Linux)", env!("CARGO_PKG_VERSION")).as_str())
        );
        assert_eq!(
            request.header("accept"),
            Some("application/vnd.protonmail.v1+json")
        );
        assert_eq!(request.header("x-pm-uid"), Some(tokens.uid.as_str()));
        assert!(request.header("x-pm-drive-sdk-version").is_none());
    }
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {}", tokens.access_token).as_str())
    );
    // The refresh identifies the session by its UID only; the expired bearer is not sent.
    assert_eq!(requests[1].header("authorization"), None);
    assert_eq!(requests[1].header("content-type"), Some("application/json"));
    let fresh = fake.tokens(&tokens.uid).unwrap();
    assert_eq!(
        requests[2].header("authorization"),
        Some(format!("Bearer {}", fresh.access_token).as_str())
    );
}

#[test]
fn too_many_requests_waits_for_retry_after_then_succeeds() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    fake.push_fault(Fault::Status {
        status: 429,
        retry_after: Some("1".to_owned()),
    })
    .unwrap();

    let started = Instant::now();
    let user = fetch_user_info(&client).unwrap();

    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(user.name.as_str(), "alice");
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn the_traffic_counts_every_attempt_and_the_time_waited() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    assert_eq!(client.api().traffic(), Traffic::default());
    fake.push_fault(Fault::Status {
        status: 429,
        retry_after: Some("1".to_owned()),
    })
    .unwrap();

    fetch_user_info(&client).unwrap();
    fetch_user_info(&client).unwrap();

    let traffic = client.api().traffic();
    assert_eq!(traffic.api_requests, 3);
    assert_eq!(
        traffic.api_requests,
        u64::try_from(fake.requests().len()).unwrap()
    );
    assert_eq!(traffic.retries, 1);
    assert_eq!(traffic.block_transfers, 0);
    assert!(traffic.paced >= Duration::from_secs(1), "{traffic:?}");
}

#[test]
fn repeated_service_unavailable_gives_up_after_the_bounded_attempts() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    for _ in 0..10 {
        fake.push_fault(Fault::Status {
            status: 503,
            retry_after: None,
        })
        .unwrap();
    }

    let error = fetch_user_info(&client).unwrap_err();

    let FetchUserInfoError::Request(RequestError::Send(SendError::Api { failure, attempts })) =
        error
    else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(failure.status, 503);
    assert_eq!(attempts, 3);
    assert_eq!(fake.requests().len(), 3);
}

#[test]
fn server_errors_and_timeouts_are_retried_with_backoff() {
    let fake = common::fake();
    let policy = NetworkPolicy {
        request_timeout: Duration::from_millis(300),
        ..common::fast_policy()
    };
    let (client, _store, _tokens) = common::memory_client(&fake, policy);
    fake.push_fault(Fault::Status {
        status: 502,
        retry_after: None,
    })
    .unwrap();
    fake.push_fault(Fault::Delay(Duration::from_secs(1)))
        .unwrap();

    fetch_user_info(&client).unwrap();

    assert_eq!(fake.requests().len(), 3);
}

#[test]
fn an_oversized_answer_is_a_refusal_and_is_not_retried() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    // One byte more than the 16 MiB pdrive reads of an API answer.
    fake.push_fault(Fault::OversizedBody(16 * 1024 * 1024 + 1))
        .unwrap();

    let error = fetch_user_info(&client).unwrap_err();

    let FetchUserInfoError::Request(RequestError::Send(send)) = &error else {
        panic!("unexpected error: {error:?}");
    };
    assert!(
        matches!(send, SendError::ResponseTooLarge { status: 200, .. }),
        "{send:?}"
    );
    assert_eq!(send.kind(), FailureKind::Refused);
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn a_write_is_never_replayed() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    fake.expire_access_tokens();
    // First answer: the real 401; second: the refresh (a POST) fails with a 503.
    fake.push_fault(Fault::Delay(Duration::ZERO)).unwrap();
    fake.push_fault(Fault::Status {
        status: 503,
        retry_after: Some("0".to_owned()),
    })
    .unwrap();

    let error = fetch_user_info(&client).unwrap_err();

    assert!(
        matches!(
            error,
            FetchUserInfoError::Request(RequestError::RefreshUnavailable(_))
        ),
        "{error:?}"
    );
    let refreshes = fake
        .requests()
        .iter()
        .filter(|request| request.path == "auth/v4/refresh")
        .count();
    assert_eq!(refreshes, 1);
    // The refresh token was not consumed: the session is still usable.
    fetch_user_info(&client).unwrap();
}

#[test]
fn a_route_outside_the_allow_list_is_refused_before_any_request() {
    let fake = common::fake();
    let (_client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());

    for (method, path) in [
        (Method::Get, "mail/v4/messages"),
        (Method::Get, "contacts/v4/contacts"),
        (Method::Put, "core/v4/settings/email"),
        (Method::Delete, "drive/volumes/volume-id/trash"),
        (Method::Get, "drive/photos/volumes"),
    ] {
        let refused = Route::new(method, path).unwrap_err();
        assert!(refused.to_string().contains(path));
    }

    assert!(fake.requests().is_empty());
}

#[test]
fn server_time_is_taken_from_the_date_header() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    assert_eq!(client.api().server_time(), None);

    fetch_user_info(&client).unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let server = client.api().server_time().unwrap().unix_seconds();
    assert!(server.abs_diff(now) <= 5, "server {server}, local {now}");
}

#[test]
fn a_bad_request_is_reported_with_its_code_and_not_retried() {
    let fake = common::fake();
    let (client, _store, _tokens) = common::memory_client(&fake, common::fast_policy());
    fake.push_fault(Fault::Status {
        status: 422,
        retry_after: None,
    })
    .unwrap();

    let error = fetch_user_info(&client).unwrap_err();

    let FetchUserInfoError::Request(RequestError::Send(SendError::Api { failure, attempts })) =
        error
    else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(
        (failure.status, failure.code, attempts),
        (422, Some(ApiCode::Unknown(422)), 1)
    );
    assert_eq!(fake.requests().len(), 1);
}
