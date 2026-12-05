//! HTTP transport to the Proton API: base URL, mandatory headers, response envelope, route
//! allow-list, retry policy and server clock.
//!
//! Everything that leaves the process goes through [`ApiClient::send`], which only accepts a
//! [`Route`]; a route can only be built from the allow-list, so a call to Mail, Contacts,
//! Calendar or account settings cannot even be expressed.
//!
//! Retries. The route's [`Effect`] decides, not its method: only a `ReadOnly` route is replayed
//! automatically (the GETs and the one read `POST`, the batch of `volumes/{id}/links`). A write,
//! the session refresh included, is never replayed: the caller re-reads and decides. A 429 or 503
//! honors `Retry-After` in seconds (capped, with a default when absent or unreadable); other 5xx,
//! a timeout or a lost connection back off exponentially with jitter. A body over its bound (the
//! API's, or [`MAX_BLOCK_BYTES`] for a block) is a response, not a network failure: it is
//! `ResponseTooLarge`, classified `Refused` and never replayed, whereas `ureq` reports it as an
//! I/O error that would otherwise pass for "no answer".
//!
//! Pacing. One token bucket shared by every thread of an [`ApiClient`] is applied to each
//! attempt, retries and refresh included.
//!
//! Routes. Query parameters are typed and allowed route by route, each with its own value rule.
//! The request to a block's storage URL carries the storage token and the session headers, like
//! the clients that work against the real storage, and its body is read into a buffer bounded by
//! [`MAX_BLOCK_BYTES`].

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

/// `text` as it may be shown in a terminal: at most `max_chars` characters, without control
/// characters (escape sequences start with one) nor bidirectional formatting characters (which
/// make a terminal show text in another order than it is). For text a server chose: a crafted
/// value must not be able to rewrite the user's screen.
pub(crate) fn displayable(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    character,
                    '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
        .take(max_chars)
        .collect()
}

/// Where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiBase {
    url: String,
    target: Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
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

    #[must_use]
    pub fn target(&self) -> Target {
        self.target
    }
}

/// The storage URL of one block (`BareURL` of a revision listing), checked before anything is
/// sent there: the request carries the session's tokens, so it may only go to Proton's storage
/// over HTTPS (`*.proton.me`), or to the fake server on the loopback interface in tests.
#[derive(Clone, PartialEq, Eq)]
pub struct BlockUrl(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BlockUrlRefused {
    #[error("a block URL must be https://<host>.proton.me/…; refused before sending")]
    NotProtonStorage,
    #[error("a block URL must be on the fake server of the tests; refused before sending")]
    NotLoopback,
    #[error("the block URL contains characters pdrive does not send; refused before sending")]
    Characters,
}

/// Characters of a path and query string that no URL parser reads otherwise than we do: printable
/// ASCII, without `\` (some parsers take it for `/`), `#` (a fragment) or space.
fn is_plain_url_text(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#'))
}

impl BlockUrl {
    pub(crate) fn parse(text: &str, base: &ApiBase) -> Result<Self, BlockUrlRefused> {
        if !is_plain_url_text(text) {
            return Err(BlockUrlRefused::Characters);
        }
        match base.target {
            Target::Production => {
                let rest = text
                    .strip_prefix("https://")
                    .ok_or(BlockUrlRefused::NotProtonStorage)?;
                let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
                let (host, _) = rest.split_at(authority_end);
                // Only lowercase labels: no user information, no port, no IP address.
                let plain_host = !host.is_empty()
                    && host.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'.' | b'-')
                    })
                    && !host.contains("..");
                if plain_host && host.ends_with(".proton.me") {
                    Ok(Self(text.to_owned()))
                } else {
                    Err(BlockUrlRefused::NotProtonStorage)
                }
            }
            Target::Loopback => match text.strip_prefix(base.url.as_str()) {
                Some(path) if !path.is_empty() => Ok(Self(text.to_owned())),
                _ => Err(BlockUrlRefused::NotLoopback),
            },
        }
    }
}

impl fmt::Debug for BlockUrl {
    // The URL names a block of the user's file; harmless but noisy, and kept out of logs.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BlockUrl(..)")
    }
}

/// The `Token` that comes with a block URL (`pm-storage-token`): it grants access to that block
/// for 30 minutes (docs/protocol/06-upload-download.md § Constants), so it is a credential.
#[derive(Clone, PartialEq, Eq)]
pub struct StorageToken(zeroize::Zeroizing<String>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a storage token must be printable ASCII; refused before sending")]
pub struct StorageTokenRefused;

impl StorageToken {
    pub(crate) fn new(token: String) -> Result<Self, StorageTokenRefused> {
        if !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()) {
            Ok(Self(zeroize::Zeroizing::new(token)))
        } else {
            Err(StorageTokenRefused)
        }
    }
}

impl fmt::Debug for StorageToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StorageToken(<redacted>)")
    }
}

/// The body of a block upload to the storage: `multipart/form-data` with one part, `Block`, file
/// name `blob`, as the three official implementations send it (docs/protocol/06-upload-download.md
/// § Upload to storage (E6)). The block is written straight into the body, between its framing, so
/// that a 4 MiB block is never copied to be sent.
pub(crate) struct MultipartBlock {
    boundary: String,
    body: Vec<u8>,
    data_start: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("the kernel's random number generator is unavailable: {0}")]
pub struct BoundaryUnavailable(#[source] getrandom::Error);

impl MultipartBlock {
    /// Framing for a block of about `capacity` bytes. The boundary is random: 128 bits, so that
    /// it cannot occur in the ciphertext (a collision would only make the storage see a
    /// truncated block, whose hash then fails the signed manifest, never a silent corruption).
    pub(crate) fn new(capacity: usize) -> Result<Self, BoundaryUnavailable> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(BoundaryUnavailable)?;
        let mut boundary = String::from("pdrive-");
        for byte in random {
            use std::fmt::Write as _;
            // Writing to a String cannot fail.
            let _ = write!(boundary, "{byte:02x}");
        }
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"Block\"; filename=\"blob\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        );
        let mut body = Vec::with_capacity(head.len() + capacity + boundary.len() + 8);
        body.extend_from_slice(head.as_bytes());
        Ok(Self {
            data_start: body.len(),
            boundary,
            body,
        })
    }

    /// Where the block is written: everything appended goes into the part.
    pub(crate) fn data_buffer(&mut self) -> &mut Vec<u8> {
        &mut self.body
    }

    /// The block written so far.
    pub(crate) fn data(&self) -> &[u8] {
        self.body.get(self.data_start..).unwrap_or_default()
    }

    /// Forgets the block, keeping the framing: for a block encrypted again.
    pub(crate) fn clear_data(&mut self) {
        self.body.truncate(self.data_start);
    }

    /// Closes the part; nothing can be written to the block any more.
    pub(crate) fn finish(mut self) -> FramedBlock {
        self.body.extend_from_slice(b"\r\n--");
        self.body.extend_from_slice(self.boundary.as_bytes());
        self.body.extend_from_slice(b"--\r\n");
        FramedBlock {
            content_type: format!("multipart/form-data; boundary={}", self.boundary),
            body: self.body,
        }
    }
}

/// A block upload ready to be sent, and sent again if a try fails.
pub(crate) struct FramedBlock {
    content_type: String,
    body: Vec<u8>,
}

/// Largest block body accepted from the storage. The API declares 5 300 000 bytes as the largest
/// encrypted block (`BlockMaxSizeInBytes`, docs/protocol/06-upload-download.md § Constants); the
/// margin keeps a slightly larger block of an old client readable, while a broken server still
/// cannot exhaust memory.
pub const MAX_BLOCK_BYTES: u64 = 6 * 1024 * 1024;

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

/// A query parameter pdrive may send. Each one has its own rule for values (see
/// [`QueryName::accepts`]), and every value is percent-encoded but for the unreserved characters
/// of RFC 3986, so that no value can ever add a parameter or end the query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryName {
    /// Pagination of `folders/{id}/children`: the last `LinkID` of the previous page.
    AnchorId,
    /// Pagination of a revision's blocks: how many per page (docs/protocol/06-upload-download.md §
    /// Revision and blocks (E13)).
    PageSize,
    /// Pagination of a revision's blocks: index of the first block of the page, from 1.
    FromBlockIndex,
    /// `core/v4/keys/all`: whose public keys.
    Email,
    /// `core/v4/keys/all`: only Proton addresses, never keys published by others (always `1`,
    /// like the SDK, `accountApi.ts:248-267`).
    InternalOnly,
}

/// Longest e-mail address accepted as a query value (RFC 5321 § 4.5.3.1.3).
const MAX_EMAIL_LENGTH: usize = 254;

impl QueryName {
    fn as_str(self) -> &'static str {
        match self {
            Self::AnchorId => "AnchorID",
            Self::PageSize => "PageSize",
            Self::FromBlockIndex => "FromBlockIndex",
            Self::Email => "Email",
            Self::InternalOnly => "InternalOnly",
        }
    }

    fn accepts(self, value: &str) -> bool {
        let is_count = |value: &str| {
            !value.is_empty()
                && value.len() <= 9
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && !value.starts_with('0')
        };
        match self {
            Self::AnchorId => crate::ids::is_opaque_id(value),
            Self::PageSize | Self::FromBlockIndex => is_count(value),
            Self::Email => {
                !value.is_empty()
                    && value.len() <= MAX_EMAIL_LENGTH
                    && value.contains('@')
                    && !value
                        .chars()
                        .any(|character| character.is_control() || character.is_whitespace())
            }
            Self::InternalOnly => value == "1",
        }
    }
}

/// Percent-encoding of everything but the unreserved characters (RFC 3986 § 2.3).
fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            // Writing to a String cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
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
/// pdrive inside Drive. Drive routes are added here one by one when a feature needs them,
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
    // Public keys of another Proton user, to check what they signed (a collaborator's file in a
    // shared folder).
    allowed(
        Method::Get,
        "core/v4/keys/all",
        Effect::ReadOnly,
        &[QueryName::Email, QueryName::InternalOnly],
    ),
    // Bootstrap: volume, root share and root folder of "My files"
    // (docs/protocol/04-nodes-and-keys.md § S-BOOT: "My files").
    allowed(
        Method::Get,
        "drive/v2/shares/my-files",
        Effect::ReadOnly,
        &[],
    ),
    // Child IDs of a folder, paginated by `AnchorID` (docs/protocol/04-nodes-and-keys.md § Listing
    // a folder).
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/folders/{id}/children",
        Effect::ReadOnly,
        &[QueryName::AnchorId],
    ),
    // A POST only because the batch of IDs is a body: it reads metadata and changes nothing
    // (docs/protocol/04-nodes-and-keys.md § Loading nodes in batches), so replaying it after a lost
    // response is harmless.
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/links",
        Effect::ReadOnly,
        &[],
    ),
    // A revision and a page of its blocks, with their storage URLs
    // (docs/protocol/06-upload-download.md § Revision and blocks (E13)).
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/files/{id}/revisions/{id}",
        Effect::ReadOnly,
        &[QueryName::PageSize, QueryName::FromBlockIndex],
    ),
    // The version history of a file: its revisions' metadata, no content
    // (docs/protocol/06-upload-download.md § Endpoints, E15), to see that a refused upload created
    // nothing and what an interrupted one left behind.
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/files/{id}/revisions",
        Effect::ReadOnly,
        &[],
    ),
    // The event stream of a volume (docs/protocol/07-events.md § Endpoints): its latest event, and
    // the light (v2) events after a given one. Reads only: the cursor is the client's, nothing
    // changes on the server.
    allowed(
        Method::Get,
        "drive/volumes/{id}/events/latest",
        Effect::ReadOnly,
        &[],
    ),
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/events/{id}",
        Effect::ReadOnly,
        &[],
    ),
    // Metadata writes (docs/protocol/05-metadata-writes.md), each sent once and never replayed.
    // There is deliberately no route for permanent deletion (`trash/delete_multiple`,
    // `delete_multiple`, `remove-mine`) nor for emptying the trash: pdrive only ever moves things
    // to the trash.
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
    // Upload of a new file (docs/protocol/06-upload-download.md § Upload of a new file), each write
    // sent once: the draft (link and first revision), the verification data of the draft revision,
    // the storage URLs of its blocks, and its commit. Deleting our own failed draft is not on this
    // list: `delete_multiple` deletes for good, so only `Route::delete_own_drafts` builds it, for
    // the upload alone.
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/files",
        Effect::Writes,
        &[],
    ),
    allowed(
        Method::Get,
        "drive/v2/volumes/{id}/links/{id}/revisions/{id}/verification",
        Effect::ReadOnly,
        &[],
    ),
    allowed(Method::Post, "drive/blocks", Effect::Writes, &[]),
    allowed(
        Method::Put,
        "drive/v2/volumes/{id}/files/{id}/revisions/{id}",
        Effect::Writes,
        &[],
    ),
    // A new revision of an existing file (docs/protocol/06-upload-download.md § New revision of an
    // existing file): the draft revision, created only if the file's active revision is still the
    // one named in `CurrentRevisionID`; then the same verification data, blocks and commit as
    // above. Deleting a draft revision is not on this list either: the same `DELETE` deletes an
    // obsolete revision (the file's history) for good, so only `Route::delete_own_revision_draft`
    // builds it.
    allowed(
        Method::Post,
        "drive/v2/volumes/{id}/files/{id}/revisions",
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
    #[error("the value of `{}` is not acceptable for it; refused before sending", .name.as_str())]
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
    pub(crate) const AUTH_INFO: Route =
        Route::trusted(Method::Post, "auth/v4/info", Effect::Writes);
    pub(crate) const AUTH: Route = Route::trusted(Method::Post, "auth/v4", Effect::Writes);
    pub(crate) const AUTH_2FA: Route = Route::trusted(Method::Post, "auth/v4/2fa", Effect::Writes);
    pub(crate) const LOGOUT: Route = Route::trusted(Method::Delete, "auth/v4", Effect::Writes);
    pub(crate) const KEY_SALTS: Route =
        Route::trusted(Method::Get, "core/v4/keys/salts", Effect::ReadOnly);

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

    /// Adds a query parameter, if the route takes it and `value` follows the parameter's rule.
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
        if !name.accepts(value) {
            return Err(QueryRefused::InvalidValue { name });
        }
        self.query.push((name, value.to_owned()));
        Ok(self)
    }

    /// `POST drive/v2/volumes/{v}/delete_multiple`, which [`Route::new`] refuses: it deletes for
    /// good, and "can only be done for draft links" (`driveTypes.ts:585-590`). Only the upload
    /// builds it, to delete the draft it created itself, after reading it back as a draft
    /// (`drive/upload.rs`); no other code can express it.
    pub(crate) fn delete_own_drafts(volume: &crate::ids::VolumeId) -> Self {
        Self {
            method: Method::Post,
            path: Cow::Owned(format!("drive/v2/volumes/{volume}/delete_multiple")),
            effect: Effect::Writes,
            allowed_query: &[],
            query: Vec::new(),
        }
    }

    /// `DELETE drive/v2/volumes/{v}/files/{l}/revisions/{r}` (docs/protocol/06-upload-download.md §
    /// Endpoints, E9), which [`Route::new`] refuses: it deletes a draft revision, but also an
    /// obsolete one (the file's history), for good. Only the upload builds it, to delete a draft
    /// revision of its own, after reading it back as a draft (`drive/upload.rs`).
    pub(crate) fn delete_own_revision_draft(
        volume: &crate::ids::VolumeId,
        link: &crate::ids::LinkId,
        revision: &crate::ids::RevisionId,
    ) -> Self {
        Self {
            method: Method::Delete,
            path: Cow::Owned(format!(
                "drive/v2/volumes/{volume}/files/{link}/revisions/{revision}"
            )),
            effect: Effect::Writes,
            allowed_query: &[],
            query: Vec::new(),
        }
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
            // In an opaque identifier, only `=` (base64 padding) gets encoded, as `%3D`, the
            // form the real server accepts.
            target.push_str(&percent_encode(value));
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
    /// 2061: an identifier the server cannot read (an event cursor it does not know the shape
    /// of, docs/protocol/07-events.md § Errors).
    InvalidId,
    AppVersionNameInvalid,
    AlreadyExists,
    NotExists,
    ActiveRevision,
    AppVersionMissing,
    AppVersionInvalid,
    AppVersionTooOld,
    InvalidCredentials,
    /// 8100: the account signs in through its organization's single sign-on, not with SRP.
    SsoRequired,
    HumanVerificationRequired,
    DeviceVerificationRequired,
    AccountDeleted,
    AccountDisabled,
    InvalidRefreshToken,
    /// 33102: `core/v4/keys/all` for an address Proton does not know (`accountApi.ts:7-8`).
    AddressMissing,
    /// 33103: `core/v4/keys/all` for an address of a domain outside Proton
    /// (`addresses.ts:166-168`).
    DomainExternal,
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
            2061 => Self::InvalidId,
            2064 => Self::AppVersionNameInvalid,
            2500 => Self::AlreadyExists,
            2501 => Self::NotExists,
            2511 => Self::ActiveRevision,
            5001 => Self::AppVersionMissing,
            5002 => Self::AppVersionInvalid,
            5003 => Self::AppVersionTooOld,
            8002 => Self::InvalidCredentials,
            8100 => Self::SsoRequired,
            9001 => Self::HumanVerificationRequired,
            9002 => Self::DeviceVerificationRequired,
            10002 => Self::AccountDeleted,
            10003 => Self::AccountDisabled,
            10013 => Self::InvalidRefreshToken,
            33_102 => Self::AddressMissing,
            33_103 => Self::DomainExternal,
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
            Self::InvalidId => 2061,
            Self::AppVersionNameInvalid => 2064,
            Self::AlreadyExists => 2500,
            Self::NotExists => 2501,
            Self::ActiveRevision => 2511,
            Self::AppVersionMissing => 5001,
            Self::AppVersionInvalid => 5002,
            Self::AppVersionTooOld => 5003,
            Self::InvalidCredentials => 8002,
            Self::SsoRequired => 8100,
            Self::HumanVerificationRequired => 9001,
            Self::DeviceVerificationRequired => 9002,
            Self::AccountDeleted => 10002,
            Self::AccountDisabled => 10003,
            Self::InvalidRefreshToken => 10013,
            Self::AddressMissing => 33_102,
            Self::DomainExternal => 33_103,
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
    /// `Details` of a 2500 ("already exists"); all absent for any other failure. Boxed: every
    /// request error carries an `ApiFailure`, and the details are rarely there.
    pub conflict: Box<ConflictDetails>,
    /// `Details` of a 9001 (human verification required); `None` for any other failure, or if
    /// they cannot be read.
    pub human_verification: Option<Box<HumanVerificationChallenge>>,
}

/// What a 9001 asks (docs/protocol/02-authentication.md § Human verification (9001)): the challenge
/// token, the methods the user may use, and the page where to solve it. Each value is kept only if
/// it is well formed and printable: they are shown in a terminal, and a crafted one must not be
/// able to send escape sequences to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanVerificationChallenge {
    pub token: HumanVerificationToken,
    /// An open set (`captcha`, `email`, `sms`, …): kept as the server names them.
    pub methods: Vec<VerificationMethod>,
    /// `Details.WebUrl`, only if it is an `https://` URL on a `proton.me` host.
    pub web_url: Option<String>,
}

/// The token of a human verification challenge: shown to the user in the verification URL and
/// sent back with the replayed request. Not a credential of the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanVerificationToken(String);

impl HumanVerificationToken {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One method of a human verification (`captcha`, `email`, `sms`…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationMethod(String);

impl VerificationMethod {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl HumanVerificationChallenge {
    /// The page where the user solves the challenge: `Details.WebUrl` when the server gave a usable
    /// one (the field the official Rust mail client reads), otherwise the verification page built
    /// from the token and methods, as go-proton-api's users do (docs/protocol/02-authentication.md
    /// § Human verification (9001)).
    #[must_use]
    pub fn page(&self) -> String {
        if let Some(url) = &self.web_url {
            return url.clone();
        }
        let methods: Vec<&str> = self
            .methods
            .iter()
            .map(VerificationMethod::as_str)
            .collect();
        format!(
            "https://verify.proton.me/?methods={}&token={}",
            percent_encode(&methods.join(",")),
            percent_encode(self.token.as_str())
        )
    }
}

/// What the user proved by solving a challenge: sent with the replay of the refused request as
/// `x-pm-human-verification-token` and `x-pm-human-verification-token-type` (the methods,
/// comma-separated), like go-proton-api (`manager_auth.go:140-141`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanVerificationProof {
    token: HumanVerificationToken,
    kind: String,
}

impl HumanVerificationProof {
    #[must_use]
    pub fn of(challenge: &HumanVerificationChallenge) -> Self {
        let methods: Vec<&str> = challenge
            .methods
            .iter()
            .map(VerificationMethod::as_str)
            .collect();
        Self {
            token: challenge.token.clone(),
            kind: methods.join(","),
        }
    }
}

/// Longest token or method kept from a 9001; anything longer is not what Proton sends.
const MAX_CHALLENGE_TEXT: usize = 512;

/// The `Details` of a 9001, or `None` if its token is missing or not plain printable ASCII.
fn human_verification_details(details: &serde_json::Value) -> Option<HumanVerificationChallenge> {
    let printable = |text: &str, extra: &[u8]| {
        !text.is_empty()
            && text.len() <= MAX_CHALLENGE_TEXT
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
    };
    let token = details
        .get("HumanVerificationToken")
        .and_then(serde_json::Value::as_str)
        .filter(|token| printable(token, b"-_=.+/~"))?;
    let methods = details
        .get("HumanVerificationMethods")
        .and_then(serde_json::Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|method| printable(method, b"-_"))
                .map(|method| VerificationMethod(method.to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let web_url = details
        .get("WebUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|url| is_verification_page(url))
        .map(str::to_owned);
    Some(HumanVerificationChallenge {
        token: HumanVerificationToken(token.to_owned()),
        methods,
        web_url,
    })
}

/// `https://<host>.proton.me/…` (or `https://proton.me/…`), in plain printable ASCII without
/// spaces or quotes: a page of Proton's, safe to print.
fn is_verification_page(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_ok = (host == "proton.me" || host.ends_with(".proton.me"))
        && host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        });
    host_ok
        && url.len() <= 2048
        && url.bytes().all(|byte| {
            byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\' | b'<' | b'>' | b'`')
        })
}

/// What a 2500 names (`ConflictErrorDetailsDto`, `driveTypes.ts:6948-6977`): the node that holds
/// the name, its active revision, and the draft revision open on it with the `ClientUID` of the
/// client that opened it. A value is kept only if it is well formed: a detail pdrive cannot read
/// is absent, never guessed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictDetails {
    pub link_id: Option<crate::ids::LinkId>,
    pub revision_id: Option<crate::ids::RevisionId>,
    pub draft_revision_id: Option<crate::ids::RevisionId>,
    /// As the other client wrote it; compared byte for byte with ours, never parsed.
    pub draft_client_uid: Option<String>,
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
    /// No session yet: the first two steps of a sign-in (`auth/v4/info`, `auth/v4`). With the
    /// proof of a solved human verification when this request is the replay of one refused
    /// with 9001.
    Anonymous(Option<&'a HumanVerificationProof>),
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
    #[error(
        "Proton answered HTTP {status} with a body over {limit} bytes, which pdrive does not read"
    )]
    ResponseTooLarge { status: u16, limit: u64 },
}

/// What a request that failed says about Proton, for a status: `Offline` (try again later,
/// nothing is wrong with what was asked) or `Error` (the server refused it, and asking again
/// will not change that).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Not answered: the network, a timeout, a server in trouble (5xx), or still throttled
    /// (429) once the retries are spent.
    NoAnswer,
    /// Answered with a refusal (4xx: a human verification, an access denied, a request the
    /// server does not accept), or with something that is not a Proton response.
    Refused,
}

impl SendError {
    #[must_use]
    pub fn kind(&self) -> FailureKind {
        let status = match self {
            Self::Transport { .. } => return FailureKind::NoAnswer,
            // A server that sends more than any answer can hold will send it again.
            Self::ResponseTooLarge { .. } => return FailureKind::Refused,
            Self::Api { failure, .. } => failure.status,
            // A proxy's page in front of a server in trouble (502, 503) is not an answer.
            Self::UnreadableResponse { status } => *status,
        };
        match status {
            429 | 500..=599 => FailureKind::NoAnswer,
            _ => FailureKind::Refused,
        }
    }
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
    TooLarge {
        status: u16,
        limit: u64,
    },
    Transport(ureq::Error),
}

/// What a client has sent since it was created: what a run cost Proton (`pdrive sync
/// --stats`, the real-account trials).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Attempts at API requests, retries included.
    pub api_requests: u64,
    /// Attempts at block transfers with the storage servers, retries included.
    pub block_transfers: u64,
    /// Attempts that repeated an earlier one (of either kind).
    pub retries: u64,
    /// Time spent waiting before sending: for the pace, and between attempts (backoff,
    /// `Retry-After`).
    pub paced: Duration,
}

/// Saturating: a client would have to wait for half a million years to overflow.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Blocking client for the Proton API. Shared by reference between threads.
pub struct ApiClient {
    agent: ureq::Agent,
    base: ApiBase,
    policy: NetworkPolicy,
    limiter: Mutex<RateLimiter>,
    /// Latest server time seen, in Unix seconds; 0 until the first response.
    latest_server_time: AtomicU64,
    api_requests: AtomicU64,
    block_transfers: AtomicU64,
    retries: AtomicU64,
    paced_micros: AtomicU64,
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
            api_requests: AtomicU64::new(0),
            block_transfers: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            paced_micros: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn base(&self) -> &ApiBase {
        &self.base
    }

    /// What this client has sent so far.
    #[must_use]
    pub fn traffic(&self) -> Traffic {
        Traffic {
            api_requests: self.api_requests.load(Ordering::Relaxed),
            block_transfers: self.block_transfers.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            paced: Duration::from_micros(self.paced_micros.load(Ordering::Relaxed)),
        }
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
        self.send_request(Request::Api { route, body }, auth)
    }

    /// Downloads one encrypted block from the storage (`GET {BareURL}` with `pm-storage-token`,
    /// docs/protocol/06-upload-download.md § Block (E14)) and returns its raw bytes. Retried like a
    /// read; an expired token is a 404, which is not retried: the caller asks for a new URL.
    pub(crate) fn fetch_block(
        &self,
        url: &BlockUrl,
        token: &StorageToken,
        auth: Auth<'_>,
    ) -> Result<Vec<u8>, SendError> {
        self.send_request(Request::Block { url, token }, auth)
    }

    /// Uploads one encrypted block to the storage (`POST {BareURL}`, `multipart/form-data`,
    /// `pm-storage-token`, docs/protocol/06-upload-download.md § Upload to storage (E6)). Retried
    /// like a read, as both SDKs do (docs/protocol/06-upload-download.md § Expiry and retries): a
    /// try sends the same bytes for the same slot of the same draft, which the token alone
    /// designates, so a repeat can only store the same block again. An expired token is a 404, not
    /// retried: the caller asks for a new URL.
    pub(crate) fn upload_block(
        &self,
        url: &BlockUrl,
        token: &StorageToken,
        block: &FramedBlock,
        auth: Auth<'_>,
    ) -> Result<Vec<u8>, SendError> {
        self.send_request(Request::BlockUpload { url, token, block }, auth)
    }

    fn send_request(&self, request: Request<'_>, auth: Auth<'_>) -> Result<Vec<u8>, SendError> {
        let retryable = match request {
            Request::Api { route, .. } => route.effect == Effect::ReadOnly,
            Request::Block { .. } | Request::BlockUpload { .. } => true,
        };
        let mut attempt: u32 = 1;
        loop {
            let outcome = self.attempt(request, auth);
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
                    self.paced_micros
                        .fetch_add(micros(delay), Ordering::Relaxed);
                    self.retries.fetch_add(1, Ordering::Relaxed);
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
                (Outcome::TooLarge { status, limit }, None) => {
                    return Err(SendError::ResponseTooLarge { status, limit });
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

    fn attempt(&self, request: Request<'_>, auth: Auth<'_>) -> Outcome {
        // The limiter only holds plain numbers, so a panic elsewhere cannot have left it
        // half-updated: recovering from poisoning is sound.
        let wait = self
            .limiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reserve(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait);
            self.paced_micros.fetch_add(micros(wait), Ordering::Relaxed);
        }
        match request {
            Request::Api { .. } => &self.api_requests,
            Request::Block { .. } | Request::BlockUpload { .. } => &self.block_transfers,
        }
        .fetch_add(1, Ordering::Relaxed);
        let sent = match request {
            Request::Api { route, body } => {
                let url = format!("{}{}", self.base.url, route.target());
                match route.method {
                    Method::Get => with_headers(self.agent.get(&url), auth).call(),
                    Method::Delete => with_headers(self.agent.delete(&url), auth).call(),
                    Method::Post => send_with_body(with_headers(self.agent.post(&url), auth), body),
                    Method::Put => send_with_body(with_headers(self.agent.put(&url), auth), body),
                }
            }
            Request::Block { url, token } => with_headers(self.agent.get(&url.0), auth)
                .header("pm-storage-token", token.0.as_str())
                .call(),
            Request::BlockUpload { url, token, block } => {
                with_headers(self.agent.post(&url.0), auth)
                    .header("pm-storage-token", token.0.as_str())
                    .header("content-type", block.content_type.as_str())
                    .send(block.body.as_slice())
            }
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
        // The storage is another service, on other hosts: only the API's clock is the reference.
        if let Request::Api { .. } = request
            && let Some(seconds) = header("date").as_deref().and_then(parse_http_date)
        {
            self.latest_server_time
                .fetch_max(seconds, Ordering::Relaxed);
        }
        let retry_after = header("retry-after").as_deref().and_then(parse_retry_after);
        let limit = match request {
            Request::Api { .. } | Request::BlockUpload { .. } => MAX_RESPONSE_BYTES,
            Request::Block { .. } => MAX_BLOCK_BYTES,
        };
        // Reserved from the announced length, so that a 4 MiB block is not copied into 8 MiB
        // of doubling buffers while it arrives; never beyond the limit, whatever is announced.
        let capacity = response
            .body()
            .content_length()
            .filter(|length| *length <= limit)
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or(0);
        let mut bytes = Vec::with_capacity(capacity);
        if let Err(error) = std::io::Read::read_to_end(
            &mut response.body_mut().with_config().limit(limit).reader(),
            &mut bytes,
        ) {
            // ureq reports its limit as an I/O error; unwrapped, it is an answer and not a
            // network failure: the server would send the same body again.
            return match ureq::Error::from(error) {
                ureq::Error::BodyExceedsLimit(limit) => Outcome::TooLarge { status, limit },
                other => Outcome::Transport(other),
            };
        }
        if let Request::Block { .. } = request {
            // A block is raw bytes; only a failure may carry a Proton envelope.
            if (200..300).contains(&status) {
                return Outcome::Success(bytes);
            }
            return match decode_envelope(status, &bytes) {
                Envelope::Failure(failure) => Outcome::Failure {
                    failure,
                    retry_after,
                },
                Envelope::Success | Envelope::Unreadable => Outcome::Unreadable { status },
            };
        }
        if let Request::BlockUpload { .. } = request {
            // The C# SDK reads a Proton envelope from the storage, the JS SDK only the status:
            // a success status is enough, unless the body is an envelope that says otherwise.
            return match decode_envelope(status, &bytes) {
                Envelope::Failure(failure) => Outcome::Failure {
                    failure,
                    retry_after,
                },
                Envelope::Success => Outcome::Success(bytes),
                Envelope::Unreadable if (200..300).contains(&status) => Outcome::Success(bytes),
                Envelope::Unreadable => Outcome::Unreadable { status },
            };
        }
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

/// What one request is: a call to the API, or the download or upload of a block at the storage.
#[derive(Clone, Copy)]
enum Request<'a> {
    Api {
        route: &'a Route,
        body: Option<&'a [u8]>,
    },
    Block {
        url: &'a BlockUrl,
        token: &'a StorageToken,
    },
    BlockUpload {
        url: &'a BlockUrl,
        token: &'a StorageToken,
        block: &'a FramedBlock,
    },
}

fn with_headers<B>(builder: ureq::RequestBuilder<B>, auth: Auth<'_>) -> ureq::RequestBuilder<B> {
    let builder = builder.header("x-pm-appversion", APP_VERSION);
    match auth {
        Auth::Anonymous(None) => builder,
        Auth::Anonymous(Some(proof)) => builder
            .header("x-pm-human-verification-token", proof.token.as_str())
            .header("x-pm-human-verification-token-type", proof.kind.as_str()),
        Auth::Uid(uid) => builder.header("x-pm-uid", uid),
        Auth::Bearer { uid, access_token } => {
            // Sized up front so that no reallocation leaves an unwiped copy of the token behind.
            let mut authorization = zeroize::Zeroizing::new(String::with_capacity(
                "Bearer ".len() + access_token.len(),
            ));
            authorization.push_str("Bearer ");
            authorization.push_str(access_token);
            builder
                .header("x-pm-uid", uid)
                .header("authorization", authorization.as_str())
        }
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

/// The conflict `Details`, each field kept only if it is there and well formed.
fn conflict_details(details: &serde_json::Value) -> ConflictDetails {
    let text = |name: &str| {
        details
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    ConflictDetails {
        link_id: text("ConflictLinkID").and_then(|id| crate::ids::LinkId::new(id).ok()),
        revision_id: text("ConflictRevisionID").and_then(|id| crate::ids::RevisionId::new(id).ok()),
        draft_revision_id: text("ConflictDraftRevisionID")
            .and_then(|id| crate::ids::RevisionId::new(id).ok()),
        // Bounded and printable: it may end up in a message.
        draft_client_uid: text("ConflictDraftClientUID").filter(|uid| {
            !uid.is_empty() && uid.len() <= 256 && uid.bytes().all(|byte| byte.is_ascii_graphic())
        }),
    }
}

/// Decodes one entry of a batch answer (`Responses[].Response`, docs/protocol/01-api.md §
/// Multi-status responses): a success only with a success `Code` and no `Error`
/// (`nodes/apiService.ts:716-738`). `status` is the HTTP status of the whole batch.
pub(crate) fn decode_batch_item(status: u16, value: &serde_json::Value) -> Result<(), ApiFailure> {
    let raw = serde_json::from_value::<RawEnvelope>(value.clone()).ok();
    let code = raw.as_ref().and_then(|raw| raw.code);
    let error = raw.as_ref().and_then(|raw| raw.error.clone());
    match (code, &error) {
        (Some(1000..=1002), None) => Ok(()),
        _ => Err(ApiFailure {
            status,
            code: code.map(ApiCode::from_number),
            message: error.map(|message| displayable(&message, MAX_MESSAGE_CHARS)),
            conflict: Box::new(
                raw.as_ref()
                    .map(|raw| conflict_details(&raw.details))
                    .unwrap_or_default(),
            ),
            human_verification: None,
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
                conflict: Box::default(),
                human_verification: None,
            })
        };
    };
    match raw.code {
        Some(1000..=1002) if success_status => Envelope::Success,
        None if success_status => Envelope::Unreadable,
        code => Envelope::Failure(ApiFailure {
            status,
            code: code.map(ApiCode::from_number),
            conflict: Box::new(conflict_details(&raw.details)),
            human_verification: match code {
                Some(9001) => human_verification_details(&raw.details).map(Box::new),
                _ => None,
            },
            message: raw
                .error
                .map(|message| displayable(&message, MAX_MESSAGE_CHARS)),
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
        Outcome::Success(_) | Outcome::TooLarge { .. } => return None,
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
            Route::AUTH_INFO,
            Route::AUTH,
            Route::AUTH_2FA,
            Route::LOGOUT,
            Route::KEY_SALTS,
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
    fn block_pages_and_key_lookups_take_only_their_own_parameters() {
        let revision =
            Route::new(Method::Get, "drive/v2/volumes/v==/files/l==/revisions/r==").unwrap();
        assert_eq!(revision.effect(), Effect::ReadOnly);
        let paged = revision
            .clone()
            .with_query(QueryName::PageSize, "10")
            .unwrap()
            .with_query(QueryName::FromBlockIndex, "11")
            .unwrap();
        assert_eq!(
            paged.target(),
            "drive/v2/volumes/v==/files/l==/revisions/r==?PageSize=10&FromBlockIndex=11"
        );
        for value in ["", "0", "01", "-1", "1.5", "1&x=2", "1234567890"] {
            assert!(
                revision
                    .clone()
                    .with_query(QueryName::FromBlockIndex, value)
                    .is_err(),
                "{value:?}"
            );
        }
        assert!(
            revision
                .clone()
                .with_query(QueryName::AnchorId, "x")
                .is_err()
        );
        assert!(revision.with_query(QueryName::Email, "a@b.c").is_err());

        let keys = Route::new(Method::Get, "core/v4/keys/all")
            .unwrap()
            .with_query(QueryName::Email, "jo+drive@proton.me")
            .unwrap()
            .with_query(QueryName::InternalOnly, "1")
            .unwrap();
        // Every reserved character is encoded: `+` would otherwise read as a space.
        assert_eq!(
            keys.target(),
            "core/v4/keys/all?Email=jo%2Bdrive%40proton.me&InternalOnly=1"
        );
        let keys = Route::new(Method::Get, "core/v4/keys/all").unwrap();
        for (name, value) in [
            (QueryName::Email, "no-at-sign"),
            (QueryName::Email, "a b@c"),
            (QueryName::Email, "a@c\r\nX-Header: 1"),
            (QueryName::Email, ""),
            (QueryName::InternalOnly, "0"),
        ] {
            assert!(
                matches!(
                    keys.clone().with_query(name, value),
                    Err(QueryRefused::InvalidValue { .. })
                ),
                "{value:?}"
            );
        }
        let encoded = Route::new(Method::Get, "core/v4/keys/all")
            .unwrap()
            .with_query(QueryName::Email, "a&InternalOnly=0@x")
            .unwrap();
        assert_eq!(
            encoded.target(),
            "core/v4/keys/all?Email=a%26InternalOnly%3D0%40x"
        );
    }

    #[test]
    fn block_urls_go_only_to_proton_storage_over_https() {
        let production = ApiBase::production();
        for good in [
            "https://fra-storage.proton.me/storage/blocks",
            "https://storage.proton.me/storage/blocks?x=1",
            "https://storage.proton.me",
        ] {
            assert!(BlockUrl::parse(good, &production).is_ok(), "{good}");
        }
        for bad in [
            "http://storage.proton.me/storage/blocks",
            "https://storage.proton.me.evil.example/blocks",
            "https://evil.example/storage.proton.me/",
            "https://evilproton.me/blocks",
            "https://proton.me@evil.example/blocks",
            "https://evil.example?.proton.me",
            "https://storage.proton.me:8443/blocks",
            "https://STORAGE.proton.me/blocks",
            "https://storage..proton.me/blocks",
            "https://storage.proton.me\\@evil.example/",
            "https://storage.proton.me/a b",
            "https://storage.proton.me/#x",
            "https://127.0.0.1/",
            "",
        ] {
            assert!(BlockUrl::parse(bad, &production).is_err(), "{bad}");
        }
        let loopback = ApiBase::loopback("http://127.0.0.1:8080/").unwrap();
        assert!(BlockUrl::parse("http://127.0.0.1:8080/storage/blocks/b1", &loopback).is_ok());
        for bad in [
            "http://127.0.0.1:8081/storage/blocks/b1",
            "http://127.0.0.1:8080/",
            "https://storage.proton.me/storage/blocks",
        ] {
            assert!(BlockUrl::parse(bad, &loopback).is_err(), "{bad}");
        }
        assert!(StorageToken::new("abc".to_owned()).is_ok());
        assert!(StorageToken::new("a\r\nb".to_owned()).is_err());
        assert!(StorageToken::new(String::new()).is_err());
        let token = StorageToken::new("secret-token".to_owned()).unwrap();
        assert!(!format!("{token:?}").contains("secret"));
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
    fn upload_routes_are_writes_and_draft_deletion_is_not_on_the_list() {
        for (method, path, effect) in [
            (Method::Post, "drive/v2/volumes/v==/files", Effect::Writes),
            (
                Method::Get,
                "drive/v2/volumes/v==/links/l==/revisions/r==/verification",
                Effect::ReadOnly,
            ),
            (Method::Post, "drive/blocks", Effect::Writes),
            (
                Method::Put,
                "drive/v2/volumes/v==/files/l==/revisions/r==",
                Effect::Writes,
            ),
            (
                Method::Post,
                "drive/v2/volumes/v==/files/l==/revisions",
                Effect::Writes,
            ),
        ] {
            assert_eq!(
                Route::new(method, path).unwrap().effect(),
                effect,
                "{method} {path}"
            );
        }
        for (method, path) in [
            (Method::Post, "drive/v2/volumes/v==/delete_multiple"),
            (
                Method::Delete,
                "drive/v2/volumes/v==/files/l==/revisions/r==",
            ),
            (Method::Post, "drive/v2/volumes/v==/files/small"),
            (
                Method::Post,
                "drive/v2/volumes/v==/files/l==/revisions/small",
            ),
            (
                Method::Post,
                "drive/v2/volumes/v==/files/l==/revisions/r==/restore",
            ),
            (Method::Get, "drive/blocks"),
        ] {
            assert!(Route::new(method, path).is_err(), "{method} {path}");
        }
        let volume = crate::ids::VolumeId::new("v==".to_owned()).unwrap();
        let deletion = Route::delete_own_drafts(&volume);
        assert_eq!(
            (deletion.method(), deletion.path(), deletion.effect()),
            (
                Method::Post,
                "drive/v2/volumes/v==/delete_multiple",
                Effect::Writes
            )
        );
        let link = crate::ids::LinkId::new("l==".to_owned()).unwrap();
        let revision = crate::ids::RevisionId::new("r==".to_owned()).unwrap();
        let deletion = Route::delete_own_revision_draft(&volume, &link, &revision);
        assert_eq!(
            (deletion.method(), deletion.path(), deletion.effect()),
            (
                Method::Delete,
                "drive/v2/volumes/v==/files/l==/revisions/r==",
                Effect::Writes
            )
        );
    }

    #[test]
    fn the_version_history_is_read_only_and_restoring_a_revision_is_not_on_the_list() {
        let route = Route::new(Method::Get, "drive/v2/volumes/v==/files/l==/revisions").unwrap();
        assert_eq!(route.effect(), Effect::ReadOnly);
        for (method, path) in [
            (
                Method::Get,
                "drive/v2/volumes/v==/files/l==/revisions?PageSize=1",
            ),
            (Method::Delete, "drive/v2/volumes/v==/files/l==/revisions"),
            (
                Method::Post,
                "drive/v2/volumes/v==/files/l==/revisions/r==/restore",
            ),
        ] {
            assert!(Route::new(method, path).is_err(), "{method} {path}");
        }
    }

    #[test]
    fn a_block_is_framed_as_the_official_clients_send_it() {
        let mut block = MultipartBlock::new(5).unwrap();
        block.data_buffer().extend_from_slice(b"wrong");
        block.clear_data();
        block.data_buffer().extend_from_slice(b"\x00\r\n--x");
        assert_eq!(block.data(), b"\x00\r\n--x");
        let boundary = block.boundary.clone();
        let framed = block.finish();

        assert_eq!(boundary.len(), 39);
        assert_eq!(
            framed.content_type,
            format!("multipart/form-data; boundary={boundary}")
        );
        assert_eq!(
            framed.body,
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"Block\"; \
                 filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\r\n--x\
                 \r\n--{boundary}--\r\n"
            )
            .into_bytes()
        );
        assert_ne!(MultipartBlock::new(0).unwrap().boundary, boundary);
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
        assert_eq!(failure.conflict.link_id.unwrap().as_str(), "abc-123==");
        assert_eq!(failure.conflict.draft_revision_id, None);
        // Details as an empty array, or an identifier that is not one: the code still counts.
        for body in [
            r#"{"Code":2500,"Details":[]}"#,
            r#"{"Code":2500,"Details":{"ConflictLinkID":"../x"}}"#,
        ] {
            let Envelope::Failure(failure) = decode_envelope(422, body.as_bytes()) else {
                panic!("expected a failure");
            };
            assert_eq!(failure.code, Some(ApiCode::AlreadyExists), "{body}");
            assert_eq!(*failure.conflict, ConflictDetails::default(), "{body}");
        }
    }

    /// A draft open on a file (docs/protocol/06-upload-download.md § Draft conflicts): the details
    /// say whose it is.
    #[test]
    fn a_draft_conflict_names_the_draft_and_its_client() {
        let Envelope::Failure(failure) = decode_envelope(
            409,
            br#"{"Code":2500,"Error":"Draft already exists on this revision",
                "Details":{"ConflictLinkID":"l==","ConflictRevisionID":"r1==",
                "ConflictDraftRevisionID":"r2==","ConflictDraftClientUID":"pdrive-0a1b"}}"#,
        ) else {
            panic!("expected a failure");
        };
        assert_eq!(
            *failure.conflict,
            ConflictDetails {
                link_id: Some(crate::ids::LinkId::new("l==".to_owned()).unwrap()),
                revision_id: Some(crate::ids::RevisionId::new("r1==".to_owned()).unwrap()),
                draft_revision_id: Some(crate::ids::RevisionId::new("r2==".to_owned()).unwrap()),
                draft_client_uid: Some("pdrive-0a1b".to_owned()),
            }
        );
        // Null values, a revision that is not an identifier, a client UID with a control
        // character: absent.
        let Envelope::Failure(failure) = decode_envelope(
            409,
            b"{\"Code\":2500,\"Details\":{\"ConflictRevisionID\":null,\
              \"ConflictDraftRevisionID\":\"a/b\",\"ConflictDraftClientUID\":\"x\\ny\"}}",
        ) else {
            panic!("expected a failure");
        };
        assert_eq!(*failure.conflict, ConflictDetails::default());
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
        assert_eq!(failure.conflict.link_id.unwrap().as_str(), "x");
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
        assert_eq!(failure.human_verification, None);
    }

    #[test]
    fn a_human_verification_challenge_is_read_and_its_page_is_safe_to_print() {
        let Envelope::Failure(failure) = decode_envelope(
            422,
            br#"{"Code":9001,"Error":"CAPTCHA","Details":{"HumanVerificationToken":"tok-1_A=",
                "HumanVerificationMethods":["captcha","email","\u001b[31m"],
                "WebUrl":"https://verify.proton.me/?methods=captcha&token=tok-1_A%3D"}}"#,
        ) else {
            panic!("expected a failure");
        };
        let challenge = failure.human_verification.unwrap();
        assert_eq!(challenge.token.as_str(), "tok-1_A=");
        let methods: Vec<&str> = challenge
            .methods
            .iter()
            .map(VerificationMethod::as_str)
            .collect();
        assert_eq!(methods, ["captcha", "email"]);
        assert_eq!(
            challenge.page(),
            "https://verify.proton.me/?methods=captcha&token=tok-1_A%3D"
        );
        let proof = HumanVerificationProof::of(&challenge);
        assert_eq!(proof.kind, "captcha,email");

        for refused in [
            "http://verify.proton.me/",
            "https://verify.proton.me.evil.test/",
            "https://evil.test/?proton.me",
            "https://verify.proton.me/\u{1b}[2J",
            "https://verify.proton.me/ space",
        ] {
            assert!(!is_verification_page(refused), "{refused:?}");
        }
        let built = HumanVerificationChallenge {
            web_url: None,
            ..*challenge
        };
        assert_eq!(
            built.page(),
            "https://verify.proton.me/?methods=captcha%2Cemail&token=tok-1_A%3D"
        );
        let Envelope::Failure(failure) = decode_envelope(
            422,
            br#"{"Code":9001,"Details":{"HumanVerificationToken":"bad token"}}"#,
        ) else {
            panic!("expected a failure");
        };
        assert_eq!(failure.human_verification, None);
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
    fn a_server_message_cannot_send_escape_sequences_or_reorder_text() {
        let body = serde_json::json!({
            "Code": 2001,
            "Error": "Bad\u{1b}[2J\u{1b}]0;title\u{7} value\r\n\u{202e}txt.exe\u{2066}é\u{2069}\u{200f}",
        })
        .to_string();
        let Envelope::Failure(failure) = decode_envelope(400, body.as_bytes()) else {
            panic!("expected a failure");
        };
        assert_eq!(
            failure.message.as_deref(),
            Some("Bad[2J]0;title valuetxt.exeé")
        );
        let batch = serde_json::json!({"Code": 2001, "Error": "a\u{1b}b\u{202d}c"});
        let failure = decode_batch_item(200, &batch).unwrap_err();
        assert_eq!(failure.message.as_deref(), Some("abc"));
        assert_eq!(displayable("\u{1b}x\u{9b}yz", 2), "xy");
    }

    #[test]
    fn api_code_round_trips() {
        for number in [2000, 2028, 2064, 5001, 9001, 10013, 200_501, 424_242] {
            assert_eq!(ApiCode::from_number(number).number(), number);
        }
        assert_eq!(ApiCode::from_number(424_242), ApiCode::Unknown(424_242));
    }

    #[test]
    fn a_failure_is_unanswered_or_refused() {
        let api = |status: u16, code: Option<ApiCode>| SendError::Api {
            failure: ApiFailure {
                status,
                code,
                message: None,
                conflict: Box::default(),
                human_verification: None,
            },
            attempts: 3,
        };
        let transport = SendError::Transport {
            attempts: 3,
            source: ureq::Error::ConnectionFailed,
        };
        assert_eq!(transport.kind(), FailureKind::NoAnswer);
        for status in [429, 500, 502, 503, 504] {
            assert_eq!(api(status, None).kind(), FailureKind::NoAnswer, "{status}");
            assert_eq!(
                SendError::UnreadableResponse { status }.kind(),
                FailureKind::NoAnswer,
                "{status}"
            );
        }
        for (status, code) in [
            (422, Some(ApiCode::HumanVerificationRequired)),
            (422, Some(ApiCode::from_number(2028))),
            (403, None),
            (404, Some(ApiCode::NotExists)),
            (400, None),
        ] {
            assert_eq!(api(status, code).kind(), FailureKind::Refused, "{status}");
        }
        assert_eq!(
            SendError::UnreadableResponse { status: 200 }.kind(),
            FailureKind::Refused
        );
        for status in [200, 503] {
            assert_eq!(
                SendError::ResponseTooLarge { status, limit: 1 }.kind(),
                FailureKind::Refused
            );
        }
    }

    fn failure(status: u16, retry_after: Option<Duration>) -> Outcome {
        Outcome::Failure {
            failure: ApiFailure {
                status,
                code: None,
                message: None,
                conflict: Box::default(),
                human_verification: None,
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
