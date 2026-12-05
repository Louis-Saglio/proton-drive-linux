//! Session: tokens, their storage, and the single refresh on 401.
//!
//! Proton rotates refresh tokens: each refresh consumes the current one. A new pair that is not
//! persisted before it is used is a lost session, so the authenticated client saves every new
//! pair before sending anything else, and refuses to send while a save is pending.
//!
//! Refresh. On a 401, a single refresh under the lock, sent with `x-pm-uid` alone (not the old
//! `Authorization`), then a single replay. A refused refresh (400, 401, 422) or a 401 right after
//! it is a dead session: no further request, and never an automatic sign-in (a client that piles
//! up failures gets blocked). A 429, 5xx, network failure or 9001 on the refresh keeps the
//! tokens: it is a temporary error. A 401 with 10002 or 10003 (account deleted or disabled) is not
//! refreshed.
//!
//! The imported session file (real-account tests only) gets pdrive's own `pdrive_client_uid`,
//! added by an atomic rewrite on the first opening when missing; a present but malformed field is
//! refused, never replaced. Rewrites are mode 0600.

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize as _, Zeroizing};

use crate::api::{ApiClient, ApiCode, Auth, BlockUrl, FailureKind, Route, SendError, StorageToken};

/// Session identifier (`UID`). Not a credential on its own, but it names the session in the
/// account's session list: kept out of logs like the tokens.
#[derive(Clone, PartialEq, Eq)]
pub struct Uid(String);

impl Uid {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// For a session store, which must write the secret somewhere: nothing else needs it.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.expose()
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Uid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Uid(<redacted>)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(Zeroizing<String>);

impl AccessToken {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// For a session store, which must write the secret somewhere: nothing else needs it.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.expose()
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AccessToken(<redacted>)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RefreshToken(Zeroizing<String>);

impl RefreshToken {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// For a session store, which must write the secret somewhere: nothing else needs it.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.expose()
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RefreshToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RefreshToken(<redacted>)")
    }
}

/// The key passphrase ("salted key pass"): unlocks every user key. As sensitive as the keys.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPassphrase(Zeroizing<Vec<u8>>);

impl KeyPassphrase {
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// For a session store, which must write the secret somewhere: nothing else needs it.
    #[must_use]
    pub fn expose_secret(&self) -> &[u8] {
        self.expose()
    }

    pub(crate) fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for KeyPassphrase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("KeyPassphrase(<redacted>)")
    }
}

/// The identifier of this installation in the drafts it creates (`ClientUID`,
/// docs/protocol/06-upload-download.md § Draft conflicts). A draft left by an interrupted upload
/// names it; the next upload recognizes the draft as its own by it and deletes it, and leaves any
/// other client's alone. It must therefore outlive the process (the community client's bug B287: a
/// new identifier at each start, and every draft left behind blocked its name). It lives with the
/// session, in the session's store, and is saved there before any draft carries it. Not a secret:
/// it only tells drafts apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientUid(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a client UID is 1 to 64 letters, digits, `-` or `_`")]
pub struct InvalidClientUid;

impl ClientUid {
    pub fn new(value: String) -> Result<Self, InvalidClientUid> {
        let valid = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if valid {
            Ok(Self(value))
        } else {
            Err(InvalidClientUid)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the kernel's random number generator is unavailable: {0}")]
pub struct ClientUidUnavailable(#[source] getrandom::Error);

impl ClientUid {
    /// `pdrive-` and 128 random bits in hexadecimal, like the official CLI's
    /// `<prefix>-<uuid>` (`cli/clientUid.ts:18-41`).
    pub fn generate() -> Result<Self, ClientUidUnavailable> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(ClientUidUnavailable)?;
        let mut value = String::from("pdrive-");
        for byte in random {
            use std::fmt::Write as _;
            // Writing to a String cannot fail.
            let _ = write!(value, "{byte:02x}");
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An authenticated Proton session, and the identifier of the installation that uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    uid: Uid,
    access_token: AccessToken,
    refresh_token: RefreshToken,
    key_passphrase: KeyPassphrase,
    client_uid: ClientUid,
}

impl Session {
    #[must_use]
    pub fn new(
        uid: Uid,
        access_token: AccessToken,
        refresh_token: RefreshToken,
        key_passphrase: KeyPassphrase,
        client_uid: ClientUid,
    ) -> Self {
        Self {
            uid,
            access_token,
            refresh_token,
            key_passphrase,
            client_uid,
        }
    }

    #[must_use]
    pub fn client_uid(&self) -> &ClientUid {
        &self.client_uid
    }

    #[must_use]
    pub fn uid(&self) -> &Uid {
        &self.uid
    }

    #[must_use]
    pub fn access_token(&self) -> &AccessToken {
        &self.access_token
    }

    #[must_use]
    pub fn refresh_token(&self) -> &RefreshToken {
        &self.refresh_token
    }

    #[must_use]
    pub fn key_passphrase(&self) -> &KeyPassphrase {
        &self.key_passphrase
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct LoadSessionError(pub Box<dyn std::error::Error + Send + Sync>);

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct SaveSessionError(pub Box<dyn std::error::Error + Send + Sync>);

/// Where the session lives between runs. Production: the Secret Service; real-account tests:
/// the imported session file; unit tests: memory.
pub trait SessionStore: Send {
    fn load(&mut self) -> Result<Session, LoadSessionError>;

    /// Must be durable when it returns `Ok`: the previous refresh token is already consumed.
    fn save(&mut self, session: &Session) -> Result<(), SaveSessionError>;
}

/// In-memory store, for tests. Clones share the same session, so a test can keep one and look
/// at what the client saved.
#[derive(Debug, Clone)]
pub struct MemorySessionStore {
    session: std::sync::Arc<Mutex<Session>>,
}

impl MemorySessionStore {
    #[must_use]
    pub fn new(session: Session) -> Self {
        Self {
            session: std::sync::Arc::new(Mutex::new(session)),
        }
    }

    #[must_use]
    pub fn current(&self) -> Session {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl SessionStore for MemorySessionStore {
    fn load(&mut self) -> Result<Session, LoadSessionError> {
        Ok(self.current())
    }

    fn save(&mut self, session: &Session) -> Result<(), SaveSessionError> {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = session.clone();
        Ok(())
    }
}

const FIELD_UID: &str = "client_uid";
const FIELD_ACCESS_TOKEN: &str = "client_access_token";
const FIELD_REFRESH_TOKEN: &str = "client_refresh_token";
const FIELD_KEY_PASSPHRASE: &str = "client_salted_key_pass";
/// pdrive's own field, added to the file the first time pdrive opens it. Not `client_uid`,
/// which in rclone's format is the session's `UID`.
const FIELD_DRAFT_CLIENT_UID: &str = "pdrive_client_uid";

/// The imported session file, in the format of go-proton-api and rclone's Proton Drive backend.
///
/// Holds an exclusive `flock` on the file's directory for its whole life: a second process
/// using the same session could refresh it behind our back and make us lose it. Locking the
/// directory rather than the file survives our own atomic `rename`, and creates nothing.
pub struct FileSessionStore {
    path: PathBuf,
    /// Open handle whose `flock` is the lock; also the handle we `fsync` after a rename.
    directory: File,
    /// The JSON object without the session's own fields, so that the fields we do not know
    /// survive a rewrite. The tokens and the key passphrase are never kept here, where nothing
    /// would wipe them: they live in `session` alone, and go back only into the copy that is
    /// written ([`write_session`]).
    document: serde_json::Map<String, serde_json::Value>,
    session: Session,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenSessionFileError {
    #[error("cannot open the directory of the session file {path}: {source}")]
    OpenDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "another pdrive process is using the session in {path}; stop it first (two processes \
         refreshing one session lose it)"
    )]
    AlreadyLocked { path: PathBuf },
    #[error("cannot lock the directory of the session file {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot read the session file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    // The parser's message gives a position, never the content.
    #[error("the session file {path} is not valid JSON ({source})")]
    NotJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the session file {path} is not a JSON object")]
    NotAnObject { path: PathBuf },
    #[error("the session file {path} has no text field `{field}`")]
    MissingField { path: PathBuf, field: &'static str },
    #[error("the field `{FIELD_KEY_PASSPHRASE}` of the session file {path} is not standard base64")]
    KeyPassphraseNotBase64 { path: PathBuf },
    #[error("the field `{FIELD_DRAFT_CLIENT_UID}` of the session file {path}: {error}")]
    InvalidClientUid {
        path: PathBuf,
        error: InvalidClientUid,
    },
    #[error("cannot give this installation a client UID: {0}")]
    ClientUidUnavailable(ClientUidUnavailable),
    #[error("cannot record this installation's client UID in the session file: {0}")]
    SaveClientUid(WriteDocumentError),
}

impl FileSessionStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, OpenSessionFileError> {
        let path = path.into();
        let directory_path = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let directory =
            File::open(&directory_path).map_err(|source| OpenSessionFileError::OpenDirectory {
                path: directory_path.clone(),
                source,
            })?;
        match directory.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(OpenSessionFileError::AlreadyLocked { path });
            }
            Err(TryLockError::Error(source)) => {
                return Err(OpenSessionFileError::Lock { path, source });
            }
        }
        let text =
            Zeroizing::new(
                std::fs::read(&path).map_err(|source| OpenSessionFileError::Read {
                    path: path.clone(),
                    source,
                })?,
            );
        let value: serde_json::Value =
            serde_json::from_slice(&text).map_err(|source| OpenSessionFileError::NotJson {
                path: path.clone(),
                source,
            })?;
        let serde_json::Value::Object(mut document) = value else {
            return Err(OpenSessionFileError::NotAnObject { path });
        };
        // The session's fields are all taken out of the document at once, each secret into a
        // type that wipes it when dropped, whatever error follows: the document the store keeps
        // holds none of them.
        let uid = take_text(&mut document, FIELD_UID).map(Uid::new);
        let access_token = take_text(&mut document, FIELD_ACCESS_TOKEN).map(AccessToken::new);
        let refresh_token = take_text(&mut document, FIELD_REFRESH_TOKEN).map(RefreshToken::new);
        let encoded_passphrase = take_text(&mut document, FIELD_KEY_PASSPHRASE).map(Zeroizing::new);
        let recorded_client_uid = document.remove(FIELD_DRAFT_CLIENT_UID);
        let missing = |field: &'static str| OpenSessionFileError::MissingField {
            path: path.clone(),
            field,
        };
        let uid = uid.ok_or_else(|| missing(FIELD_UID))?;
        let access_token = access_token.ok_or_else(|| missing(FIELD_ACCESS_TOKEN))?;
        let refresh_token = refresh_token.ok_or_else(|| missing(FIELD_REFRESH_TOKEN))?;
        let encoded_passphrase = encoded_passphrase.ok_or_else(|| missing(FIELD_KEY_PASSPHRASE))?;
        // Canonical padding is required, so re-encoding on save rewrites the very same text.
        let key_passphrase =
            KeyPassphrase::new(BASE64.decode(encoded_passphrase.as_bytes()).map_err(|_| {
                OpenSessionFileError::KeyPassphraseNotBase64 { path: path.clone() }
            })?);
        let session = match recorded_client_uid {
            Some(serde_json::Value::String(text)) => {
                let client_uid = ClientUid::new(text).map_err(|error| {
                    OpenSessionFileError::InvalidClientUid {
                        path: path.clone(),
                        error,
                    }
                })?;
                Session::new(uid, access_token, refresh_token, key_passphrase, client_uid)
            }
            Some(_) => {
                return Err(OpenSessionFileError::InvalidClientUid {
                    path,
                    error: InvalidClientUid,
                });
            }
            // First use by pdrive: the identifier is written to the file now, before any draft
            // can carry it, so that every later run knows the drafts of this one.
            None => {
                let client_uid =
                    ClientUid::generate().map_err(OpenSessionFileError::ClientUidUnavailable)?;
                let session =
                    Session::new(uid, access_token, refresh_token, key_passphrase, client_uid);
                write_session(&directory, &path, &document, &session)
                    .map_err(OpenSessionFileError::SaveClientUid)?;
                session
            }
        };
        Ok(Self {
            path,
            directory,
            document,
            session,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SessionStore for FileSessionStore {
    fn load(&mut self) -> Result<Session, LoadSessionError> {
        Ok(self.session.clone())
    }

    fn save(&mut self, session: &Session) -> Result<(), SaveSessionError> {
        write_session(&self.directory, &self.path, &self.document, session)
            .map_err(|error| SaveSessionError(Box::new(error)))?;
        self.session = session.clone();
        Ok(())
    }
}

/// The text of `field`, taken out of `document`, if it is a non-empty one. A value of another
/// type is taken out all the same: the caller refuses the file then.
fn take_text(
    document: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Option<String> {
    match document.remove(field) {
        Some(serde_json::Value::String(text)) if !text.is_empty() => Some(text),
        _ => None,
    }
}

/// The fields of the session file that are secrets: wiped from the copy that was written.
const SECRET_FIELDS: [&str; 4] = [
    FIELD_UID,
    FIELD_ACCESS_TOKEN,
    FIELD_REFRESH_TOKEN,
    FIELD_KEY_PASSPHRASE,
];

/// The session file's JSON object as it is about to be written, the session's fields included:
/// their texts are wiped when it is dropped, on every path.
struct WrittenDocument(serde_json::Map<String, serde_json::Value>);

impl Drop for WrittenDocument {
    fn drop(&mut self) {
        for field in SECRET_FIELDS {
            if let Some(serde_json::Value::String(text)) = self.0.get_mut(field) {
                text.zeroize();
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WriteDocumentError {
    // The serializer names a position or a type, never a value.
    #[error("cannot serialize the session file: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error(transparent)]
    Write(WriteSessionFileError),
}

/// The session file: the fields `document` kept, and those of `session` put back into a copy of
/// it, pretty-printed as rclone writes it, replaced atomically. The copy is wiped once written,
/// whatever the outcome.
fn write_session(
    directory: &File,
    path: &Path,
    document: &serde_json::Map<String, serde_json::Value>,
    session: &Session,
) -> Result<(), WriteDocumentError> {
    let mut written = WrittenDocument(document.clone());
    for (field, value) in [
        (FIELD_UID, session.uid.expose().to_owned()),
        (FIELD_ACCESS_TOKEN, session.access_token.expose().to_owned()),
        (
            FIELD_REFRESH_TOKEN,
            session.refresh_token.expose().to_owned(),
        ),
        (
            FIELD_KEY_PASSPHRASE,
            BASE64.encode(session.key_passphrase.expose()),
        ),
        (
            FIELD_DRAFT_CLIENT_UID,
            session.client_uid.as_str().to_owned(),
        ),
    ] {
        written
            .0
            .insert(field.to_owned(), serde_json::Value::String(value));
    }
    let mut bytes = Zeroizing::new(
        serde_json::to_vec_pretty(&written.0).map_err(WriteDocumentError::Serialize)?,
    );
    bytes.push(b'\n');
    write_atomically(directory, path, &bytes).map_err(WriteDocumentError::Write)
}

#[derive(Debug, thiserror::Error)]
pub enum WriteSessionFileError {
    #[error("cannot write the temporary session file {path}: {source}")]
    Temporary {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot replace the session file {path}: {source}")]
    Rename {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot flush the directory of the session file {path}: {source}")]
    SyncDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Replaces `path` so that a crash at any point leaves either the old or the new content, never
/// a mix: temporary file in the same directory (same filesystem), `fsync`, `rename`, `fsync` of
/// the directory so the rename itself is durable.
fn write_atomically(
    directory: &File,
    path: &Path,
    bytes: &[u8],
) -> Result<(), WriteSessionFileError> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{file_name}.pdrive-tmp"));
    let temporary_error = |source| WriteSessionFileError::Temporary {
        path: temporary.clone(),
        source,
    };
    // We hold the directory lock: a leftover temporary file can only come from a crashed run.
    match std::fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(temporary_error(error)),
    }
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        // The umask could only remove bits, but never trust it for a secret.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = written {
        // Best effort: the leftover would be removed by the next save anyway.
        let _ = std::fs::remove_file(&temporary);
        return Err(temporary_error(error));
    }
    if let Err(source) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(WriteSessionFileError::Rename {
            path: path.to_path_buf(),
            source,
        });
    }
    directory
        .sync_all()
        .map_err(|source| WriteSessionFileError::SyncDirectory {
            path: path.to_path_buf(),
            source,
        })
}

/// Whether the session in memory is also in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Persistence {
    Saved,
    /// A refresh succeeded but saving failed: nothing is sent until a save succeeds.
    Pending,
}

enum State {
    Live {
        session: Session,
        persistence: Persistence,
    },
    /// Refresh refused or 401 right after a refresh: no request is ever sent again.
    Expired,
}

struct Inner {
    store: Box<dyn SessionStore>,
    state: State,
    refreshes: u32,
}

/// Client for authenticated requests: adds the session headers and handles 401.
pub struct AuthenticatedClient {
    api: ApiClient,
    /// Of the session loaded at the start; a refresh never changes it.
    client_uid: ClientUid,
    inner: Mutex<Inner>,
}

/// Owned copy of what authenticates one request, so the lock is not held while it is in flight.
struct Credentials {
    uid: Uid,
    access_token: AccessToken,
}

impl Credentials {
    fn auth(&self) -> Auth<'_> {
        Auth::Bearer {
            uid: self.uid.expose(),
            access_token: self.access_token.expose(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct RefreshRequest<'a> {
    response_type: &'static str,
    grant_type: &'static str,
    refresh_token: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RefreshResponse {
    access_token: String,
    refresh_token: String,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot load the session: {0}")]
pub struct NewClientError(#[source] LoadSessionError);

impl AuthenticatedClient {
    pub fn new(api: ApiClient, mut store: Box<dyn SessionStore>) -> Result<Self, NewClientError> {
        let session = store.load().map_err(NewClientError)?;
        Ok(Self {
            api,
            client_uid: session.client_uid.clone(),
            inner: Mutex::new(Inner {
                store,
                state: State::Live {
                    session,
                    persistence: Persistence::Saved,
                },
                refreshes: 0,
            }),
        })
    }

    #[must_use]
    pub fn api(&self) -> &ApiClient {
        &self.api
    }

    /// The identifier this installation puts in its drafts, saved with the session.
    #[must_use]
    pub fn client_uid(&self) -> &ClientUid {
        &self.client_uid
    }

    /// The key passphrase of the live session; `None` once the session has expired.
    pub(crate) fn key_passphrase(&self) -> Option<KeyPassphrase> {
        match &self.lock().state {
            State::Live { session, .. } => Some(session.key_passphrase.clone()),
            State::Expired => None,
        }
    }

    /// Whether the session is dead (refresh refused, or revoked): no request will ever be sent
    /// again. Lets a caller tell "sign in again" from an error of one operation, whatever error
    /// type carried the refusal.
    #[must_use]
    pub fn is_signed_out(&self) -> bool {
        matches!(self.lock().state, State::Expired)
    }

    /// Number of successful refreshes since the client was created.
    #[must_use]
    pub fn refreshes(&self) -> u32 {
        self.lock().refreshes
    }

    /// Whether a refreshed session is still only in memory, its save having failed: dropping
    /// the client now would lose the session (the previous refresh token is consumed).
    #[must_use]
    pub fn has_unsaved_session(&self) -> bool {
        matches!(
            self.lock().state,
            State::Live {
                persistence: Persistence::Pending,
                ..
            }
        )
    }

    /// Tries again to save a refreshed session whose save failed; `Ok` if nothing is pending.
    pub fn save_pending(&self) -> Result<(), SaveSessionError> {
        let mut inner = self.lock();
        let Inner { store, state, .. } = &mut *inner;
        if let State::Live {
            session,
            persistence: persistence @ Persistence::Pending,
        } = state
        {
            store.save(session)?;
            *persistence = Persistence::Saved;
        }
        Ok(())
    }
}

/// The transport error of authenticated requests: shared by `request`, `fetch_block`,
/// `upload_block` and the helpers they go through.
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error("the Proton session has expired or was revoked; sign in again")]
    SessionExpired,
    #[error("the Proton account is deleted or disabled ({0})")]
    AccountUnavailable(crate::api::ApiFailure),
    #[error("the Proton session needs a refresh that cannot be done right now: {0}")]
    RefreshUnavailable(#[source] SendError),
    #[error(
        "Proton accepted the session refresh but its answer is unreadable; the session is \
         probably lost"
    )]
    RefreshResponseUnreadable,
    #[error("the refreshed session could not be saved, nothing will be sent until it is: {0}")]
    SaveSession(#[source] SaveSessionError),
    #[error(transparent)]
    Send(SendError),
}

impl RequestError {
    /// Whether Proton did not answer (try again later) or refused; a session that is gone is a
    /// refusal, which callers tell apart first with [`AuthenticatedClient::is_signed_out`].
    #[must_use]
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Send(error) | Self::RefreshUnavailable(error) => error.kind(),
            Self::SessionExpired
            | Self::AccountUnavailable(_)
            | Self::RefreshResponseUnreadable
            | Self::SaveSession(_) => FailureKind::Refused,
        }
    }
}

impl AuthenticatedClient {
    /// Sends an authenticated request; on 401, refreshes the session once (saving the new
    /// tokens first) and replays the request once.
    pub fn request(&self, route: &Route, body: Option<&[u8]>) -> Result<Vec<u8>, RequestError> {
        self.authenticated(|auth| self.api.send(route, body, auth))
    }

    /// Downloads one encrypted block from the storage, with the session's headers (as the Go
    /// clients do against the real server) and the same handling of 401.
    pub(crate) fn fetch_block(
        &self,
        url: &BlockUrl,
        token: &StorageToken,
    ) -> Result<Vec<u8>, RequestError> {
        self.authenticated(|auth| self.api.fetch_block(url, token, auth))
    }

    /// Uploads one encrypted block to the storage, with the session's headers like the
    /// downloads, and the same handling of 401.
    pub(crate) fn upload_block(
        &self,
        url: &BlockUrl,
        token: &StorageToken,
        block: &crate::api::FramedBlock,
    ) -> Result<Vec<u8>, RequestError> {
        self.authenticated(|auth| self.api.upload_block(url, token, block, auth))
    }

    fn authenticated(
        &self,
        send: impl Fn(Auth<'_>) -> Result<Vec<u8>, SendError>,
    ) -> Result<Vec<u8>, RequestError> {
        let used = self.credentials()?;
        let failure = match send(used.auth()) {
            Err(SendError::Api { failure, .. }) if failure.status == 401 => failure,
            other => return other.map_err(RequestError::Send),
        };
        let fresh = self.recover(&used, failure)?;
        match send(fresh.auth()) {
            Err(SendError::Api { failure, .. }) if failure.status == 401 => {
                self.lock().state = State::Expired;
                Err(RequestError::SessionExpired)
            }
            other => other.map_err(RequestError::Send),
        }
    }

    // Every update of `Inner` is a single assignment, so even a panic elsewhere while the lock
    // was held cannot leave it half-written: recovering from poisoning is sound.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn credentials(&self) -> Result<Credentials, RequestError> {
        let mut inner = self.lock();
        let Inner { store, state, .. } = &mut *inner;
        match state {
            State::Expired => Err(RequestError::SessionExpired),
            State::Live {
                session,
                persistence,
            } => {
                if *persistence == Persistence::Pending {
                    store.save(session).map_err(RequestError::SaveSession)?;
                    *persistence = Persistence::Saved;
                }
                Ok(Credentials {
                    uid: session.uid.clone(),
                    access_token: session.access_token.clone(),
                })
            }
        }
    }

    /// Handles a 401 received with `used`. Holds the lock throughout, so that two threads
    /// never refresh at once: the second one finds the token already replaced and replays.
    fn recover(
        &self,
        used: &Credentials,
        failure: crate::api::ApiFailure,
    ) -> Result<Credentials, RequestError> {
        let mut inner = self.lock();
        if matches!(
            failure.code,
            Some(ApiCode::AccountDeleted | ApiCode::AccountDisabled)
        ) {
            inner.state = State::Expired;
            return Err(RequestError::AccountUnavailable(failure));
        }
        let Inner { store, state, .. } = &mut *inner;
        let session = match state {
            State::Expired => return Err(RequestError::SessionExpired),
            State::Live {
                session,
                persistence,
            } => {
                if *persistence == Persistence::Pending {
                    store.save(session).map_err(RequestError::SaveSession)?;
                    *persistence = Persistence::Saved;
                }
                session.clone()
            }
        };
        if session.access_token != used.access_token {
            return Ok(Credentials {
                uid: session.uid,
                access_token: session.access_token,
            });
        }
        #[expect(
            clippy::expect_used,
            reason = "`RefreshRequest` derives `Serialize` over three string fields and nothing \
                      else; serde_json only fails on a failing writer (a `Vec` never fails), a \
                      map with non-string keys or a failing custom `Serialize`, none of which \
                      it has"
        )]
        let request = Zeroizing::new(
            serde_json::to_vec(&RefreshRequest {
                response_type: "token",
                grant_type: "refresh_token",
                refresh_token: session.refresh_token.expose(),
            })
            .expect("a struct of strings always serializes"),
        );
        let response = match self.api.send(
            &Route::REFRESH,
            Some(&request),
            Auth::Uid(session.uid.expose()),
        ) {
            Ok(bytes) => Zeroizing::new(bytes),
            // A challenge says nothing about the tokens: keep them, let the user decide.
            Err(SendError::Api { failure, attempts })
                if failure.code == Some(ApiCode::HumanVerificationRequired) =>
            {
                return Err(RequestError::RefreshUnavailable(SendError::Api {
                    failure,
                    attempts,
                }));
            }
            // Invalid or already consumed refresh token: the session is gone for good.
            Err(SendError::Api { failure, .. }) if matches!(failure.status, 400 | 401 | 422) => {
                inner.state = State::Expired;
                return Err(RequestError::SessionExpired);
            }
            // Throttled, server or network trouble: the refresh token may still be valid.
            Err(error) => return Err(RequestError::RefreshUnavailable(error)),
        };
        let Ok(tokens) = serde_json::from_slice::<RefreshResponse>(&response) else {
            inner.state = State::Expired;
            return Err(RequestError::RefreshResponseUnreadable);
        };
        let refreshed = Session {
            access_token: AccessToken::new(tokens.access_token),
            refresh_token: RefreshToken::new(tokens.refresh_token),
            ..session
        };
        inner.refreshes = inner.refreshes.saturating_add(1);
        let saved = inner.store.save(&refreshed);
        let persistence = if saved.is_ok() {
            Persistence::Saved
        } else {
            Persistence::Pending
        };
        let credentials = Credentials {
            uid: refreshed.uid.clone(),
            access_token: refreshed.access_token.clone(),
        };
        inner.state = State::Live {
            session: refreshed,
            persistence,
        };
        saved.map_err(RequestError::SaveSession)?;
        Ok(credentials)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session file in rclone's format, with fields pdrive does not know about.
    fn session_file(directory: &Path) -> PathBuf {
        let path = directory.join("live-session.json");
        let document = serde_json::json!({
            "client_uid": "uid-secret",
            "client_access_token": "access-secret",
            "client_refresh_token": "refresh-secret",
            "client_salted_key_pass": BASE64.encode(b"key-passphrase-secret"),
            "username": "alice",
            "written_by": { "tool": "hermes", "notes": [1, 2, 3] },
        });
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        path
    }

    /// What the store keeps of the document between saves: never a secret, every unknown field;
    /// the secrets go back only into the copy that is written.
    #[test]
    fn the_kept_document_holds_no_secret_and_every_unknown_field() {
        let directory = tempfile::tempdir().unwrap();
        let path = session_file(directory.path());
        let mut store = FileSessionStore::open(&path).unwrap();
        let unknown = |document: &serde_json::Map<String, serde_json::Value>| {
            (
                document.get("username").cloned(),
                document.get("written_by").cloned(),
            )
        };
        let expected = (
            Some(serde_json::json!("alice")),
            Some(serde_json::json!({ "tool": "hermes", "notes": [1, 2, 3] })),
        );
        let secrets = [
            FIELD_UID,
            FIELD_ACCESS_TOKEN,
            FIELD_REFRESH_TOKEN,
            FIELD_KEY_PASSPHRASE,
        ];

        let opened = store.document.clone();
        let refreshed = Session {
            access_token: AccessToken::new("new-access-secret".to_owned()),
            refresh_token: RefreshToken::new("new-refresh-secret".to_owned()),
            ..store.load().unwrap()
        };
        store.save(&refreshed).unwrap();

        for document in [&opened, &store.document] {
            for field in secrets {
                assert!(document.get(field).is_none(), "{field} kept");
            }
            assert_eq!(unknown(document), expected);
        }
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["client_uid"], "uid-secret");
        assert_eq!(written["client_access_token"], "new-access-secret");
        assert_eq!(written["client_refresh_token"], "new-refresh-secret");
        assert_eq!(
            written["client_salted_key_pass"],
            BASE64.encode(b"key-passphrase-secret")
        );
        assert_eq!(written["pdrive_client_uid"], refreshed.client_uid.as_str());
        assert_eq!(written["username"], "alice");
        assert_eq!(written["written_by"]["notes"], serde_json::json!([1, 2, 3]));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
