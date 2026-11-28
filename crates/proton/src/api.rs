//! HTTP transport to the Proton API: base URL, mandatory headers, response envelope, route
//! allow-list, retry policy and server clock.
//!
//! Everything that leaves the process goes through [`ApiClient::send`], which only accepts a
//! [`Route`]; a route can only be built from the allow-list, so a call to Mail, Contacts,
//! Calendar or account settings cannot even be expressed.

use std::borrow::Cow;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

const PRODUCTION_BASE: &str = "https://drive-api.proton.me/";

/// Third-party identifier in the form imposed by the SDK README
/// (`external-drive-{name}@{semver}-{channel}`); the name must not contain a dash.
pub const APP_VERSION: &str = concat!(
    "external-drive-pdrive@",
    env!("CARGO_PKG_VERSION"),
    "-alpha"
);
pub const USER_AGENT: &str = concat!("pdrive/", env!("CARGO_PKG_VERSION"), " (Linux)");
pub const ACCEPT: &str = "application/vnd.protonmail.v1+json";

/// API responses are small JSON documents; anything bigger is a server or proxy failure, and
/// reading it whole could exhaust memory.
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

/// Server error messages are shown to the user but never interpreted; a bound keeps a broken
/// proxy page from flooding the terminal.
const MAX_MESSAGE_CHARS: usize = 300;

/// Where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiBase {
    url: String,
    target: Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Production,
    /// The fake server of the tests; never the network.
    Loopback,
}

#[derive(Debug, thiserror::Error)]
#[error("the API base override must be http://127.0.0.1:<port>/ (got `{given}`)")]
pub struct LoopbackBaseError {
    given: String,
}

impl ApiBase {
    /// The official Drive API domain, the only one the SDK README allows third parties to use.
    #[must_use]
    pub fn production() -> Self {
        Self {
            url: PRODUCTION_BASE.to_owned(),
            target: Target::Production,
        }
    }

    /// A server on the loopback interface, for tests against the fake server. Any other host is
    /// refused so that an environment variable can never redirect tokens elsewhere.
    pub fn loopback(url: &str) -> Result<Self, LoopbackBaseError> {
        let refuse = || LoopbackBaseError {
            given: url.to_owned(),
        };
        let rest = url.strip_prefix("http://127.0.0.1:").ok_or_else(refuse)?;
        let port_text = rest.strip_suffix('/').unwrap_or(rest);
        if port_text.is_empty() || !port_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(refuse());
        }
        let port: u16 = port_text.parse().map_err(|_| refuse())?;
        if port == 0 {
            return Err(refuse());
        }
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/"),
            target: Target::Loopback,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.url
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        })
    }
}

/// What a request does on the server, which decides whether it may be sent again after a
/// failure whose outcome is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing: replayed within the [`NetworkPolicy`].
    ReadOnly,
    /// May change something: sent exactly once, the caller re-reads and decides.
    Writes,
}

/// A query parameter pdrive may send. Values are always opaque identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryName {
    /// Pagination of `folders/{id}/children`: the last `LinkID` of the previous page.
    AnchorId,
}

impl QueryName {
    fn as_str(self) -> &'static str {
        match self {
            Self::AnchorId => "AnchorID",
        }
    }
}

/// The segment of a route template that stands for one opaque identifier.
const ID_SEGMENT: &str = "{id}";

struct AllowedRoute {
    method: Method,
    /// Relative to the API base; `{id}` matches exactly one segment that is an opaque
    /// identifier (`[A-Za-z0-9_=-]+`), everything else matches literally.
    template: &'static str,
    effect: Effect,
    query: &'static [QueryName],
}

const fn allowed(
    method: Method,
    template: &'static str,
    effect: Effect,
    query: &'static [QueryName],
) -> AllowedRoute {
    AllowedRoute {
        method,
        template,
        effect,
        query,
    }
}

/// Every request pdrive may send. Matching is exact: no prefix, no free query string, no `..`.
///
/// The token gives access to the whole Proton account, so this list is the line that keeps
/// pdrive inside Drive. Drive routes are added here by the ticket that needs them, one by one,
/// never by family; photos, devices, sharing, public links and "empty trash" never are.
const ALLOWED_ROUTES: &[AllowedRoute] = &[
    allowed(Method::Post, "auth/v4/info", Effect::Writes, &[]),
    allowed(Method::Post, "auth/v4", Effect::Writes, &[]),
    allowed(Method::Post, "auth/v4/2fa", Effect::Writes, &[]),
    allowed(Method::Post, "auth/v4/refresh", Effect::Writes, &[]),
    allowed(Method::Delete, "auth/v4", Effect::Writes, &[]),
    allowed(Method::Get, "core/v4/users", Effect::ReadOnly, &[]),
    allowed(Method::Get, "core/v4/addresses", Effect::ReadOnly, &[]),
    allowed(Method::Get, "core/v4/keys/salts", Effect::ReadOnly, &[]),
    allowed(Method::Get, "core/v4/keys/all", Effect::ReadOnly, &[]),
    // Bootstrap: volume, root share and root folder of "My files" (note 02 § 5.1).
    allowed(
        Method::Get,
        "drive/v2/shares/my-files",
        Effect::ReadOnly,
        &[],
    ),
    // Child IDs of a folder, paginated by `AnchorID` (note 02 § 6.1).
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/folders/{id}/children",
        Effect::ReadOnly,
        &[QueryName::AnchorId],
    ),
    // A POST only because the batch of IDs is a body: it reads metadata and changes nothing
    // (note 02 § 6.2), so replaying it after a lost response is harmless.
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/links",
        Effect::ReadOnly,
        &[],
    ),
    // Metadata writes (note 02 § 9), each sent once and never replayed. There is deliberately no
    // route for permanent deletion (`trash/delete_multiple`, `delete_multiple`, `remove-mine`)
    // nor for emptying the trash: pdrive only ever moves things to the trash.
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/folders",
        Effect::Writes,
        &[],
    ),
    allowed(
        Method::Put,
        "drive/v2/volumes/{id}/links/{id}/rename",
        Effect::Writes,
        &[],
    ),
    allowed(
        Method::Put,
        "drive/v2/volumes/{id}/links/{id}/move",
        Effect::Writes,
        &[],
    ),
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/trash_multiple",
        Effect::Writes,
        &[],
    ),
    allowed(
        Method::Put,
        "drive/v2/volumes/{id}/trash/restore_multiple",
        Effect::Writes,
        &[],
    ),
];

/// A request target that passed the allow-list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    method: Method,
    path: Cow<'static, str>,
    effect: Effect,
    allowed_query: &'static [QueryName],
    query: Vec<(QueryName, String)>,
}

#[derive(Debug, thiserror::Error)]
#[error("{method} {path} is not on pdrive's list of allowed Proton routes; refused before sending")]
pub struct RouteRefused {
    method: Method,
    path: String,
}

#[derive(Debug, thiserror::Error)]
pub enum QueryRefused {
    #[error("{method} {path} takes no `{}` parameter; refused before sending", .name.as_str())]
    NotAllowed {
        method: Method,
        path: String,
        name: QueryName,
    },
    #[error("`{}` is already set on {method} {path}", .name.as_str())]
    Repeated {
        method: Method,
        path: String,
        name: QueryName,
    },
    #[error("the value of `{}` is not an opaque identifier; refused before sending", .name.as_str())]
    InvalidValue { name: QueryName },
}

impl Route {
    pub(crate) const USERS: Route = Route::trusted(Method::Get, "core/v4/users", Effect::ReadOnly);
    pub(crate) const ADDRESSES: Route =
        Route::trusted(Method::Get, "core/v4/addresses", Effect::ReadOnly);
    pub(crate) const REFRESH: Route =
        Route::trusted(Method::Post, "auth/v4/refresh", Effect::Writes);
    pub(crate) const MY_FILES: Route =
        Route::trusted(Method::Get, "drive/v2/shares/my-files", Effect::ReadOnly);

    /// Checks `path` (relative to the API base) against the allow-list.
    pub fn new(method: Method, path: &str) -> Result<Self, RouteRefused> {
        match find_allowed(method, path) {
            Some(allowed) => Ok(Self {
                method,
                path: Cow::Owned(path.to_owned()),
                effect: allowed.effect,
                allowed_query: allowed.query,
                query: Vec::new(),
            }),
            None => Err(RouteRefused {
                method,
                path: path.to_owned(),
            }),
        }
    }

    /// Adds a query parameter, if the route takes it; `value` must be an opaque identifier, so
    /// that nothing but that one parameter can ever reach the query string.
    pub fn with_query(mut self, name: QueryName, value: &str) -> Result<Self, QueryRefused> {
        if !self.allowed_query.contains(&name) {
            return Err(QueryRefused::NotAllowed {
                method: self.method,
                path: self.path.into_owned(),
                name,
            });
        }
        if self.query.iter().any(|(present, _)| *present == name) {
            return Err(QueryRefused::Repeated {
                method: self.method,
                path: self.path.into_owned(),
                name,
            });
        }
        if !crate::ids::is_opaque_id(value) {
            return Err(QueryRefused::InvalidValue { name });
        }
        self.query.push((name, value.to_owned()));
        Ok(self)
    }

    /// For the crate's own constants; a unit test proves each of them is on the allow-list.
    const fn trusted(method: Method, path: &'static str, effect: Effect) -> Self {
        Self {
            method,
            path: Cow::Borrowed(path),
            effect,
            allowed_query: &[],
            query: Vec::new(),
        }
    }

    #[must_use]
    pub fn method(&self) -> Method {
        self.method
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn effect(&self) -> Effect {
        self.effect
    }

    /// Path and query string, relative to the API base.
    #[must_use]
    pub fn target(&self) -> String {
        let mut target = self.path.to_string();
        for (index, (name, value)) in self.query.iter().enumerate() {
            target.push(if index == 0 { '?' } else { '&' });
            target.push_str(name.as_str());
            target.push('=');
            // `=` (base64 padding) is the only character of an opaque identifier that is not
            // unreserved in a URL; encoded as browsers do, so no parser can mistake it.
            target.push_str(&value.replace('=', "%3D"));
        }
        target
    }
}

fn find_allowed(method: Method, path: &str) -> Option<&'static AllowedRoute> {
    ALLOWED_ROUTES
        .iter()
        .find(|allowed| allowed.method == method && matches_template(allowed.template, path))
}

fn matches_template(template: &str, path: &str) -> bool {
    let mut template_segments = template.split('/');
    let mut path_segments = path.split('/');
    loop {
        match (template_segments.next(), path_segments.next()) {
            (None, None) => return true,
            (Some(ID_SEGMENT), Some(segment)) if crate::ids::is_opaque_id(segment) => {}
            (Some(expected), Some(segment)) if expected != ID_SEGMENT && expected == segment => {}
            _ => return false,
        }
    }
}

/// Bounds on waiting, retrying and pacing. Only side-effect-free requests are ever retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkPolicy {
    /// Total attempts for a read, first one included.
    pub max_attempts: NonZeroU32,
    /// First backoff delay after a 5xx or a transport failure; doubled at each attempt.
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// Wait after a 429 or 503 without a usable `Retry-After`.
    pub default_retry_after: Duration,
    pub retry_after_cap: Duration,
    /// Whole-request deadline (connection, sending, response).
    pub request_timeout: Duration,
    /// Sustained pace of requests, all threads together (every attempt counts).
    pub requests_per_second: NonZeroU32,
    /// Requests that may go out at once after a quiet period.
    pub burst: NonZeroU32,
}

impl NetworkPolicy {
    /// 10 requests per second, 20 in a burst: a 1 000-folder tree lists in a few minutes,
    /// far below what the official clients send in parallel, so Proton has no reason to throttle
    /// us; 429 and `Retry-After` remain the real authority.
    pub const PRODUCTION: Self = Self {
        max_attempts: NonZeroU32::MIN.saturating_add(4),
        backoff_base: Duration::from_secs(1),
        backoff_cap: Duration::from_mins(5),
        default_retry_after: Duration::from_secs(10),
        retry_after_cap: Duration::from_mins(5),
        request_timeout: Duration::from_secs(60),
        requests_per_second: NonZeroU32::MIN.saturating_add(9),
        burst: NonZeroU32::MIN.saturating_add(19),
    };
}

/// Global pacing of requests: the generic cell rate algorithm, a token bucket expressed as the
/// time at which the next request would be "on schedule".
#[derive(Debug)]
struct RateLimiter {
    /// Time between two requests at the sustained pace.
    interval: Duration,
    /// How far ahead of schedule a request may go: `(burst - 1) × interval`.
    tolerance: Duration,
    /// When the next request is due at the sustained pace; `None` before the first one.
    schedule: Option<Instant>,
}

impl RateLimiter {
    fn new(policy: &NetworkPolicy) -> Self {
        let interval = Duration::from_secs(1) / policy.requests_per_second.get();
        Self {
            interval,
            tolerance: interval.saturating_mul(policy.burst.get() - 1),
            schedule: None,
        }
    }

    /// Books a slot for one request made at `now` and returns how long to wait before sending
    /// it. Booking before waiting keeps concurrent callers in line without holding a lock.
    fn reserve(&mut self, now: Instant) -> Duration {
        let due = self.schedule.map_or(now, |schedule| schedule.max(now));
        let wait = due
            .checked_sub(self.tolerance)
            .map_or(Duration::ZERO, |allowed| {
                allowed.saturating_duration_since(now)
            });
        self.schedule = Some(due.checked_add(self.interval).unwrap_or(due));
        wait
    }
}

/// Known `Code` values of the error envelope. Only what pdrive branches on or reports
/// specifically; everything else stays a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiCode {
    /// 2000: the request was based on stale state (e.g. `OriginalHash` mismatch).
    InvalidRequirements,
    InvalidValue,
    NotEnoughPermissions,
    /// 2028: blocked, also seen for "this version of the app is no longer supported".
    Blocked,
    TemporarilyDisabled,
    AppVersionNameInvalid,
    AlreadyExists,
    NotExists,
    ActiveRevision,
    AppVersionMissing,
    AppVersionInvalid,
    AppVersionTooOld,
    InvalidCredentials,
    HumanVerificationRequired,
    DeviceVerificationRequired,
    AccountDeleted,
    AccountDisabled,
    InvalidRefreshToken,
    InsufficientSpace,
    TooManyChildren,
    NestingTooDeep,
    /// 200501: block verification token or signature rejected (also caused by clock skew).
    VerificationFailed,
    Unknown(i64),
}

impl ApiCode {
    #[must_use]
    pub fn from_number(number: i64) -> Self {
        match number {
            2000 => Self::InvalidRequirements,
            2001 => Self::InvalidValue,
            2011 => Self::NotEnoughPermissions,
            2028 => Self::Blocked,
            2032 => Self::TemporarilyDisabled,
            2064 => Self::AppVersionNameInvalid,
            2500 => Self::AlreadyExists,
            2501 => Self::NotExists,
            2511 => Self::ActiveRevision,
            5001 => Self::AppVersionMissing,
            5002 => Self::AppVersionInvalid,
            5003 => Self::AppVersionTooOld,
            8002 => Self::InvalidCredentials,
            9001 => Self::HumanVerificationRequired,
            9002 => Self::DeviceVerificationRequired,
            10002 => Self::AccountDeleted,
            10003 => Self::AccountDisabled,
            10013 => Self::InvalidRefreshToken,
            200_002 => Self::InsufficientSpace,
            200_300 => Self::TooManyChildren,
            200_301 => Self::NestingTooDeep,
            200_501 => Self::VerificationFailed,
            other => Self::Unknown(other),
        }
    }

    #[must_use]
    pub fn number(self) -> i64 {
        match self {
            Self::InvalidRequirements => 2000,
            Self::InvalidValue => 2001,
            Self::NotEnoughPermissions => 2011,
            Self::Blocked => 2028,
            Self::TemporarilyDisabled => 2032,
            Self::AppVersionNameInvalid => 2064,
            Self::AlreadyExists => 2500,
            Self::NotExists => 2501,
            Self::ActiveRevision => 2511,
            Self::AppVersionMissing => 5001,
            Self::AppVersionInvalid => 5002,
            Self::AppVersionTooOld => 5003,
            Self::InvalidCredentials => 8002,
            Self::HumanVerificationRequired => 9001,
            Self::DeviceVerificationRequired => 9002,
            Self::AccountDeleted => 10002,
            Self::AccountDisabled => 10003,
            Self::InvalidRefreshToken => 10013,
            Self::InsufficientSpace => 200_002,
            Self::TooManyChildren => 200_300,
            Self::NestingTooDeep => 200_301,
            Self::VerificationFailed => 200_501,
            Self::Unknown(other) => other,
        }
    }
}

/// A response the server sent but that is not a success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiFailure {
    pub status: u16,
    /// Absent when the body is not a Proton envelope (proxy page, empty body).
    pub code: Option<ApiCode>,
    pub message: Option<String>,
    /// `Details.ConflictLinkID` of a 2500 ("a node with that name already exists"): the node
    /// that holds the name (`ConflictErrorDetailsDto`, `driveTypes.ts:6948-6960`).
    pub conflict_link_id: Option<crate::ids::LinkId>,
}

impl fmt::Display for ApiFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HTTP {}", self.status)?;
        if let Some(code) = self.code {
            write!(formatter, ", code {}", code.number())?;
        }
        if let Some(message) = &self.message {
            write!(formatter, ": {message}")?;
        }
        Ok(())
    }
}

/// Server time, from the `Date` header of the responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServerTime(u64);

impl ServerTime {
    #[must_use]
    pub fn unix_seconds(self) -> u64 {
        self.0
    }

    /// Outside tests, a server time only ever comes from a response.
    #[cfg(test)]
    pub(crate) fn from_unix_seconds(seconds: u64) -> Self {
        Self(seconds)
    }
}

/// How a request authenticates.
#[derive(Clone, Copy)]
pub(crate) enum Auth<'a> {
    /// `x-pm-uid` alone: the refresh route identifies the session without a bearer token.
    Uid(&'a str),
    Bearer {
        uid: &'a str,
        access_token: &'a str,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error("Proton answered {failure} (after {attempts} attempt(s))")]
    Api { failure: ApiFailure, attempts: u32 },
    #[error("cannot reach Proton after {attempts} attempt(s): {source}")]
    Transport {
        attempts: u32,
        #[source]
        source: ureq::Error,
    },
    #[error("Proton answered HTTP {status} with a body that is not a Proton response")]
    UnreadableResponse { status: u16 },
}

/// What one attempt produced, before deciding whether to try again.
enum Outcome {
    Success(Vec<u8>),
    Failure {
        failure: ApiFailure,
        retry_after: Option<Duration>,
    },
    Unreadable {
        status: u16,
    },
    Transport(ureq::Error),
}

/// Blocking client for the Proton API. Shared by reference between threads.
pub struct ApiClient {
    agent: ureq::Agent,
    base: ApiBase,
    policy: NetworkPolicy,
    limiter: Mutex<RateLimiter>,
    /// Latest server time seen, in Unix seconds; 0 until the first response.
    latest_server_time: AtomicU64,
}

impl ApiClient {
    #[must_use]
    pub fn new(base: ApiBase, policy: NetworkPolicy) -> Self {
        let proxy = match base.target {
            Target::Production => ureq::Proxy::try_from_env(),
            // The fake server is on this machine: an HTTP proxy from the environment must not
            // intercept it.
            Target::Loopback => None,
        };
        let config = ureq::Agent::config_builder()
            // Error statuses carry the Proton envelope: we decode them ourselves.
            .http_status_as_error(false)
            // A redirect would be a server change we have not reviewed; never follow one.
            .max_redirects(0)
            .timeout_global(Some(policy.request_timeout))
            .user_agent(USER_AGENT)
            .accept(ACCEPT)
            .proxy(proxy)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            base,
            limiter: Mutex::new(RateLimiter::new(&policy)),
            policy,
            latest_server_time: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn base(&self) -> &ApiBase {
        &self.base
    }

    /// Largest `Date` seen in a response so far.
    #[must_use]
    pub fn server_time(&self) -> Option<ServerTime> {
        match self.latest_server_time.load(Ordering::Relaxed) {
            0 => None,
            seconds => Some(ServerTime(seconds)),
        }
    }

    /// Sends one request and returns the body of a successful response.
    ///
    /// Reads are retried within [`NetworkPolicy`]; a write is sent exactly once, because a
    /// write whose response was lost may have happened: the caller must re-read and decide.
    pub(crate) fn send(
        &self,
        route: &Route,
        body: Option<&[u8]>,
        auth: Auth<'_>,
    ) -> Result<Vec<u8>, SendError> {
        let retryable = route.effect == Effect::ReadOnly;
        let mut attempt: u32 = 1;
        loop {
            let outcome = self.attempt(route, body, auth);
            let wait = if retryable && attempt < self.policy.max_attempts.get() {
                retry_delay(
                    &self.policy,
                    attempt,
                    &outcome,
                    RandomState::new().hash_one(attempt),
                )
            } else {
                None
            };
            match (outcome, wait) {
                (Outcome::Success(bytes), _) => return Ok(bytes),
                (_, Some(delay)) => {
                    std::thread::sleep(delay);
                    attempt += 1;
                }
                (Outcome::Failure { failure, .. }, None) => {
                    return Err(SendError::Api {
                        failure,
                        attempts: attempt,
                    });
                }
                (Outcome::Unreadable { status }, None) => {
                    return Err(SendError::UnreadableResponse { status });
                }
                (Outcome::Transport(source), None) => {
                    return Err(SendError::Transport {
                        attempts: attempt,
                        source,
                    });
                }
            }
        }
    }

    fn attempt(&self, route: &Route, body: Option<&[u8]>, auth: Auth<'_>) -> Outcome {
        // The limiter only holds plain numbers, so a panic elsewhere cannot have left it
        // half-updated: recovering from poisoning is sound.
        let wait = self
            .limiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reserve(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        let url = format!("{}{}", self.base.url, route.target());
        let sent = match route.method {
            Method::Get => with_headers(self.agent.get(&url), auth).call(),
            Method::Delete => with_headers(self.agent.delete(&url), auth).call(),
            Method::Post => send_with_body(with_headers(self.agent.post(&url), auth), body),
            Method::Put => send_with_body(with_headers(self.agent.put(&url), auth), body),
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(error) => return Outcome::Transport(error),
        };
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        if let Some(seconds) = header("date").as_deref().and_then(parse_http_date) {
            self.latest_server_time
                .fetch_max(seconds, Ordering::Relaxed);
        }
        let retry_after = header("retry-after").as_deref().and_then(parse_retry_after);
        let bytes = match response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
        {
            Ok(bytes) => bytes,
            Err(error) => return Outcome::Transport(error),
        };
        match decode_envelope(status, &bytes) {
            Envelope::Success => Outcome::Success(bytes),
            Envelope::Failure(failure) => Outcome::Failure {
                failure,
                retry_after,
            },
            Envelope::Unreadable => Outcome::Unreadable { status },
        }
    }
}

fn with_headers<B>(builder: ureq::RequestBuilder<B>, auth: Auth<'_>) -> ureq::RequestBuilder<B> {
    let builder = builder.header("x-pm-appversion", APP_VERSION);
    match auth {
        Auth::Uid(uid) => builder.header("x-pm-uid", uid),
        Auth::Bearer { uid, access_token } => builder
            .header("x-pm-uid", uid)
            .header("authorization", format!("Bearer {access_token}")),
    }
}

fn send_with_body(
    builder: ureq::RequestBuilder<ureq::typestate::WithBody>,
    body: Option<&[u8]>,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    match body {
        Some(bytes) => builder
            .header("content-type", "application/json")
            .send(bytes),
        None => builder.send_empty(),
    }
}

enum Envelope {
    Success,
    Failure(ApiFailure),
    /// A 2xx whose body is not a Proton envelope.
    Unreadable,
}

#[derive(Deserialize)]
struct RawEnvelope {
    #[serde(rename = "Code")]
    code: Option<i64>,
    #[serde(rename = "Error")]
    error: Option<String>,
    // A free-form value: the API sends an object, but an empty one may come as `[]`, and a
    // detail pdrive cannot read must not hide the code.
    #[serde(rename = "Details", default)]
    details: serde_json::Value,
}

/// `Details.ConflictLinkID`, if it is there and is an identifier.
fn conflict_link_id(details: &serde_json::Value) -> Option<crate::ids::LinkId> {
    details
        .get("ConflictLinkID")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| crate::ids::LinkId::new(id.to_owned()).ok())
}

/// Decodes one entry of a batch answer (`Responses[].Response`, note 02 § 1.3): a success only
/// with a success `Code` and no `Error` (`nodes/apiService.ts:716-738`). `status` is the HTTP
/// status of the whole batch.
pub(crate) fn decode_batch_item(status: u16, value: &serde_json::Value) -> Result<(), ApiFailure> {
    let raw = serde_json::from_value::<RawEnvelope>(value.clone()).ok();
    let code = raw.as_ref().and_then(|raw| raw.code);
    let error = raw.as_ref().and_then(|raw| raw.error.clone());
    match (code, &error) {
        (Some(1000..=1002), None) => Ok(()),
        _ => Err(ApiFailure {
            status,
            code: code.map(ApiCode::from_number),
            message: error.map(|message| message.chars().take(MAX_MESSAGE_CHARS).collect()),
            conflict_link_id: raw.as_ref().and_then(|raw| conflict_link_id(&raw.details)),
        }),
    }
}

/// Success is `Code` 1000 (single), 1001 (batch) or 1002 (accepted, asynchronous) in a 2xx
/// response; anything else is a failure, even under a 2xx status.
fn decode_envelope(status: u16, bytes: &[u8]) -> Envelope {
    let success_status = (200..300).contains(&status);
    let Ok(raw) = serde_json::from_slice::<RawEnvelope>(bytes) else {
        return if success_status {
            Envelope::Unreadable
        } else {
            Envelope::Failure(ApiFailure {
                status,
                code: None,
                message: None,
                conflict_link_id: None,
            })
        };
    };
    match raw.code {
        Some(1000..=1002) if success_status => Envelope::Success,
        None if success_status => Envelope::Unreadable,
        code => Envelope::Failure(ApiFailure {
            status,
            code: code.map(ApiCode::from_number),
            conflict_link_id: conflict_link_id(&raw.details),
            message: raw
                .error
                .map(|message| message.chars().take(MAX_MESSAGE_CHARS).collect()),
        }),
    }
}

/// Decides whether a failed read is tried again, and after how long. `random` feeds the
/// jitter, so that clients failing together do not retry together.
fn retry_delay(
    policy: &NetworkPolicy,
    attempt: u32,
    outcome: &Outcome,
    random: u64,
) -> Option<Duration> {
    let status = match outcome {
        Outcome::Success(_) => return None,
        Outcome::Failure { failure, .. } => failure.status,
        Outcome::Unreadable { status } => *status,
        Outcome::Transport(error) => {
            return is_transient(error).then(|| backoff(policy, attempt, random));
        }
    };
    match status {
        429 | 503 => {
            let asked = match outcome {
                Outcome::Failure {
                    retry_after: Some(delay),
                    ..
                } => *delay,
                _ => policy.default_retry_after,
            };
            Some(asked.min(policy.retry_after_cap))
        }
        500..=599 => Some(backoff(policy, attempt, random)),
        _ => None,
    }
}

fn is_transient(error: &ureq::Error) -> bool {
    matches!(
        error,
        ureq::Error::Io(_)
            | ureq::Error::Timeout(_)
            | ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::BodyStalled
    )
}

/// Exponential backoff with jitter: a random delay in `[d/2, d]` where `d` doubles from
/// `backoff_base` at each attempt, up to `backoff_cap`.
fn backoff(policy: &NetworkPolicy, attempt: u32, random: u64) -> Duration {
    let doublings = attempt.saturating_sub(1).min(31);
    let ceiling = policy
        .backoff_base
        .saturating_mul(1_u32 << doublings)
        .min(policy.backoff_cap);
    let ceiling_ms = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
    let half = ceiling_ms / 2;
    let spread = ceiling_ms - half;
    let jitter = random.checked_rem(spread.saturating_add(1)).unwrap_or(0);
    Duration::from_millis(half.saturating_add(jitter))
}

/// `Retry-After` in seconds. The HTTP-date form is not used by Proton; it falls back to the
/// default wait.
fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// Parses the IMF-fixdate form of RFC 9110 (`Sun, 06 Nov 1994 08:49:37 GMT`), the only one
/// servers are allowed to send, into Unix seconds.
fn parse_http_date(value: &str) -> Option<u64> {
    let parts: Vec<&str> = value.split_ascii_whitespace().collect();
    let [weekday, day, month, year, time, zone] = parts.as_slice() else {
        return None;
    };
    if !weekday.ends_with(',') || *zone != "GMT" || day.len() != 2 || year.len() != 4 {
        return None;
    }
    let day: u32 = day.parse().ok()?;
    let year: i64 = year.parse().ok()?;
    let month: u32 = match *month {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    if day == 0 || day > crate::time::days_in_month(year, month) {
        return None;
    }
    let clock: Vec<&str> = time.split(':').collect();
    let [hours, minutes, seconds] = clock.as_slice() else {
        return None;
    };
    if hours.len() != 2 || minutes.len() != 2 || seconds.len() != 2 {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;
    let seconds: i64 = seconds.parse().ok()?;
    if hours > 23 || minutes > 59 || seconds > 60 {
        return None;
    }
    let days = crate::time::days_from_civil(year, month, day);
    let unix = days * 86_400 + hours * 3_600 + minutes * 60 + seconds;
    u64::try_from(unix).ok().filter(|seconds| *seconds > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_version_has_the_third_party_form() {
        assert_eq!(
            APP_VERSION,
            format!("external-drive-pdrive@{}-alpha", env!("CARGO_PKG_VERSION"))
        );
        let name = APP_VERSION
            .strip_prefix("external-drive-")
            .and_then(|rest| rest.split('@').next())
            .unwrap();
        assert!(!name.contains('-'), "a dash in the name gives 400/2064");
    }

    #[test]
    fn loopback_base_accepts_only_127_0_0_1() {
        assert_eq!(
            ApiBase::loopback("http://127.0.0.1:8080").unwrap().as_str(),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(
            ApiBase::loopback("http://127.0.0.1:8080/")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/"
        );
        for refused in [
            "https://drive-api.proton.me/",
            "http://localhost:8080/",
            "http://127.0.0.1.evil.example:8080/",
            "http://127.0.0.1:8080@evil.example/",
            "http://127.0.0.1:8080/api/",
            "http://127.0.0.1:/",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:99999/",
            "http://10.0.0.1:8080/",
        ] {
            assert!(ApiBase::loopback(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn production_base_is_the_official_drive_domain() {
        assert_eq!(
            ApiBase::production().as_str(),
            "https://drive-api.proton.me/"
        );
    }

    #[test]
    fn crate_route_constants_are_on_the_allow_list() {
        for route in [
            Route::USERS,
            Route::ADDRESSES,
            Route::REFRESH,
            Route::MY_FILES,
        ] {
            let allowed = find_allowed(route.method(), route.path()).unwrap();
            assert_eq!(allowed.effect, route.effect(), "{route:?}");
            assert_eq!(allowed.query, route.allowed_query, "{route:?}");
        }
    }

    #[test]
    fn id_segments_accept_only_opaque_identifiers() {
        let children = "drive/v2/volumes/vol-1==/folders/Ab_9-x/children";
        assert_eq!(
            Route::new(Method::Get, children).unwrap().effect(),
            Effect::ReadOnly
        );
        for refused in [
            "drive/v2/volumes//folders/l/children",
            "drive/v2/volumes/v/folders//children",
            "drive/v2/volumes/../folders/l/children",
            "drive/v2/volumes/v/folders/../children",
            "drive/v2/volumes/v/w/folders/l/children",
            "drive/v2/volumes/v/folders/l/children?AnchorID=x",
            "drive/v2/volumes/v?x/folders/l/children",
            "drive/v2/volumes/v/folders/l/children/",
            "drive/v2/volumes/{id}/folders/{id}/children",
            "drive/v2/volumes/v%2Fw/folders/l/children",
            "drive/v2/volumes/v/folders/l",
            "drive/v2/volumes/v/trash",
        ] {
            assert!(Route::new(Method::Get, refused).is_err(), "{refused}");
        }
        assert!(Route::new(Method::Post, children).is_err());
        assert!(Route::new(Method::Get, "drive/v2/volumes/v/links").is_err());
    }

    #[test]
    fn the_batch_read_is_the_only_post_marked_replayable() {
        let links = Route::new(Method::Post, "drive/v2/volumes/v/links").unwrap();
        assert_eq!(links.effect(), Effect::ReadOnly);
        for route in ALLOWED_ROUTES {
            let replayable = route.effect == Effect::ReadOnly;
            let expected = route.method == Method::Get
                || (route.method, route.template) == (Method::Post, "drive/v2/volumes/{id}/links");
            assert_eq!(replayable, expected, "{} {}", route.method, route.template);
        }
    }

    #[test]
    fn query_parameters_are_typed_and_checked() {
        let route = Route::new(Method::Get, "drive/v2/volumes/v/folders/l/children").unwrap();
        assert_eq!(route.target(), "drive/v2/volumes/v/folders/l/children");
        let paged = route
            .clone()
            .with_query(QueryName::AnchorId, "a_B-9==")
            .unwrap();
        assert_eq!(
            paged.target(),
            "drive/v2/volumes/v/folders/l/children?AnchorID=a_B-9%3D%3D"
        );
        assert!(matches!(
            paged.with_query(QueryName::AnchorId, "again"),
            Err(QueryRefused::Repeated { .. })
        ));
        for value in ["", "a&Page=2", "a/b", "..", "a b", "a?b"] {
            assert!(
                matches!(
                    route.clone().with_query(QueryName::AnchorId, value),
                    Err(QueryRefused::InvalidValue { .. })
                ),
                "{value:?}"
            );
        }
        assert!(matches!(
            Route::USERS.with_query(QueryName::AnchorId, "x"),
            Err(QueryRefused::NotAllowed { .. })
        ));
    }

    #[test]
    fn the_rate_limiter_allows_a_burst_then_the_sustained_pace() {
        let policy = NetworkPolicy {
            requests_per_second: NonZeroU32::new(10).unwrap(),
            burst: NonZeroU32::new(3).unwrap(),
            ..NetworkPolicy::PRODUCTION
        };
        let mut limiter = RateLimiter::new(&policy);
        let start = Instant::now();
        let waits: Vec<u128> = (0..6).map(|_| limiter.reserve(start).as_millis()).collect();
        assert_eq!(waits, [0, 0, 0, 100, 200, 300]);
        // After a quiet second, the burst is available again.
        let later = start + Duration::from_secs(2);
        assert_eq!(limiter.reserve(later), Duration::ZERO);
        assert_eq!(limiter.reserve(later), Duration::ZERO);
        assert_eq!(limiter.reserve(later), Duration::ZERO);
        assert_eq!(limiter.reserve(later), Duration::from_millis(100));
    }

    #[test]
    fn production_pace_is_ten_per_second_with_bursts_of_twenty() {
        let mut limiter = RateLimiter::new(&NetworkPolicy::PRODUCTION);
        let start = Instant::now();
        let waits: Vec<Duration> = (0..21).map(|_| limiter.reserve(start)).collect();
        assert!(waits[..20].iter().all(Duration::is_zero));
        assert_eq!(waits[20], Duration::from_millis(100));
    }

    #[test]
    fn allow_list_matches_exactly() {
        assert!(Route::new(Method::Get, "core/v4/users").is_ok());
        for (method, path) in [
            (Method::Get, "mail/v4/messages"),
            (Method::Get, "contacts/v4/contacts"),
            (Method::Get, "calendar/v1"),
            (Method::Get, "core/v4/settings"),
            (Method::Delete, "core/v4/users"),
            (Method::Get, "core/v4/users/"),
            (Method::Get, "/core/v4/users"),
            (Method::Get, "core/v4/users?Foo=1"),
            (Method::Get, "core/v4/users/../../mail/v4/messages"),
            (Method::Get, "auth/v4/refresh"),
            (Method::Get, "drive/photos/volumes"),
            (Method::Delete, "drive/volumes/abc/trash"),
        ] {
            assert!(Route::new(method, path).is_err(), "{method} {path}");
        }
    }

    #[test]
    fn metadata_writes_are_allowed_but_never_replayed_and_nothing_deletes_for_good() {
        for (method, path) in [
            (Method::Post, "drive/v2/volumes/v==/folders"),
            (Method::Put, "drive/v2/volumes/v==/links/l==/rename"),
            (Method::Put, "drive/v2/volumes/v==/links/l==/move"),
            (Method::Post, "drive/v2/volumes/v==/trash_multiple"),
            (Method::Put, "drive/v2/volumes/v==/trash/restore_multiple"),
        ] {
            let route = Route::new(method, path).unwrap();
            assert_eq!(route.effect(), Effect::Writes, "{method} {path}");
        }
        for (method, path) in [
            (Method::Post, "drive/v2/volumes/v/trash/delete_multiple"),
            (Method::Post, "drive/v2/volumes/v/delete_multiple"),
            (Method::Post, "drive/v2/volumes/v/remove-mine"),
            (Method::Delete, "drive/volumes/v/trash"),
            (Method::Delete, "drive/v2/volumes/v/trash"),
            (Method::Put, "drive/volumes/v/links/move-multiple"),
            (Method::Post, "drive/volumes/v/links/l/copy"),
            (Method::Get, "drive/v2/volumes/v/folders"),
            (Method::Put, "drive/v2/volumes/v/links/l/rename/x"),
        ] {
            assert!(Route::new(method, path).is_err(), "{method} {path}");
        }
    }

    #[test]
    fn a_name_conflict_names_the_node_that_holds_the_name() {
        let Envelope::Failure(failure) = decode_envelope(
            422,
            br#"{"Code":2500,"Error":"A file or folder with that name already exists",
                "Details":{"ConflictLinkID":"abc-123=="}}"#,
        ) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.code, Some(ApiCode::AlreadyExists));
        assert_eq!(failure.conflict_link_id.unwrap().as_str(), "abc-123==");
        // Details as an empty array, or an identifier that is not one: the code still counts.
        for body in [
            r#"{"Code":2500,"Details":[]}"#,
            r#"{"Code":2500,"Details":{"ConflictLinkID":"../x"}}"#,
        ] {
            let Envelope::Failure(failure) = decode_envelope(422, body.as_bytes()) else {
                panic!("expected a failure");
            };
            assert_eq!(failure.code, Some(ApiCode::AlreadyExists), "{body}");
            assert_eq!(failure.conflict_link_id, None, "{body}");
        }
    }

    #[test]
    fn batch_items_succeed_only_with_a_success_code_and_no_error() {
        assert_eq!(
            decode_batch_item(200, &serde_json::json!({ "Code": 1000 })),
            Ok(())
        );
        for item in [
            serde_json::json!({}),
            serde_json::json!({ "Code": 1000, "Error": "but" }),
            serde_json::json!({ "Code": 2501, "Error": "gone" }),
            serde_json::json!("garbage"),
        ] {
            assert!(decode_batch_item(200, &item).is_err(), "{item}");
        }
        let failure = decode_batch_item(
            200,
            &serde_json::json!({ "Code": 2500, "Error": "taken", "Details": { "ConflictLinkID": "x" } }),
        )
        .unwrap_err();
        assert_eq!(failure.code, Some(ApiCode::AlreadyExists));
        assert_eq!(failure.conflict_link_id.unwrap().as_str(), "x");
    }

    #[test]
    fn envelope_success_codes() {
        for code in [1000, 1001, 1002] {
            let body = format!(r#"{{"Code":{code}}}"#);
            assert!(matches!(
                decode_envelope(200, body.as_bytes()),
                Envelope::Success
            ));
        }
    }

    #[test]
    fn envelope_error_is_typed() {
        let Envelope::Failure(failure) = decode_envelope(
            422,
            br#"{"Code":9001,"Error":"Human verification required","Details":{}}"#,
        ) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.status, 422);
        assert_eq!(failure.code, Some(ApiCode::HumanVerificationRequired));
        assert_eq!(
            failure.message.as_deref(),
            Some("Human verification required")
        );
    }

    #[test]
    fn envelope_with_error_code_under_200_is_a_failure() {
        let Envelope::Failure(failure) = decode_envelope(200, br#"{"Code":2501}"#) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.code, Some(ApiCode::NotExists));
    }

    #[test]
    fn envelope_non_json() {
        assert!(matches!(
            decode_envelope(200, b"<html>"),
            Envelope::Unreadable
        ));
        assert!(matches!(decode_envelope(200, b"{}"), Envelope::Unreadable));
        let Envelope::Failure(failure) = decode_envelope(502, b"<html>Bad gateway</html>") else {
            panic!("expected a failure");
        };
        assert_eq!(failure.code, None);
    }

    #[test]
    fn envelope_message_is_bounded() {
        let body = format!(r#"{{"Code":2001,"Error":"{}"}}"#, "x".repeat(10_000));
        let Envelope::Failure(failure) = decode_envelope(400, body.as_bytes()) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.message.unwrap().len(), MAX_MESSAGE_CHARS);
    }

    #[test]
    fn api_code_round_trips() {
        for number in [2000, 2028, 2064, 5001, 9001, 10013, 200_501, 424_242] {
            assert_eq!(ApiCode::from_number(number).number(), number);
        }
        assert_eq!(ApiCode::from_number(424_242), ApiCode::Unknown(424_242));
    }

    fn failure(status: u16, retry_after: Option<Duration>) -> Outcome {
        Outcome::Failure {
            failure: ApiFailure {
                status,
                code: None,
                message: None,
                conflict_link_id: None,
            },
            retry_after,
        }
    }

    #[test]
    fn retry_after_is_honoured_and_capped() {
        let policy = NetworkPolicy::PRODUCTION;
        assert_eq!(
            retry_delay(&policy, 1, &failure(429, Some(Duration::from_secs(1))), 0),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            retry_delay(&policy, 1, &failure(503, None), 0),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            retry_delay(&policy, 1, &failure(429, Some(Duration::from_hours(24))), 0),
            Some(Duration::from_mins(5))
        );
    }

    #[test]
    fn client_errors_are_not_retried() {
        let policy = NetworkPolicy::PRODUCTION;
        for status in [400, 401, 403, 404, 409, 422] {
            assert_eq!(retry_delay(&policy, 1, &failure(status, None), 0), None);
        }
    }

    #[test]
    fn backoff_doubles_with_jitter_and_is_capped() {
        let policy = NetworkPolicy::PRODUCTION;
        for (attempt, ceiling) in [
            (1, 1_000),
            (2, 2_000),
            (3, 4_000),
            (10, 300_000),
            (40, 300_000),
        ] {
            for random in [0, 1, 7, 499, u64::MAX] {
                let delay = backoff(&policy, attempt, random).as_millis();
                assert!(
                    delay >= ceiling / 2 && delay <= ceiling,
                    "attempt {attempt}: {delay} ms"
                );
            }
        }
        assert_eq!(
            retry_delay(&policy, 2, &failure(500, None), 0),
            Some(Duration::from_millis(1_000))
        );
    }

    #[test]
    fn retry_after_parsing() {
        assert_eq!(parse_retry_after("1"), Some(Duration::from_secs(1)));
        assert_eq!(parse_retry_after(" 30 "), Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after("-1"), None);
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    #[test]
    fn http_date_parsing() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Thu, 29 Feb 2024 00:00:00 GMT"),
            Some(1_709_164_800)
        );
        assert_eq!(
            parse_http_date("Sat, 28 Nov 2026 01:02:03 GMT"),
            Some(1_795_827_723)
        );
        for invalid in [
            "",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            "Sun, 06 Nov 1994 08:49:37 UTC",
            "Thu, 29 Feb 2023 00:00:00 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 24:00:00 GMT",
        ] {
            assert_eq!(parse_http_date(invalid), None, "{invalid}");
        }
    }
}
