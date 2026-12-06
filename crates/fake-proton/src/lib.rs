//! In-memory fake of the Proton API, for tests only.
//!
//! No test in this repository may reach a real Proton server: the remote adapter is
//! exercised over real HTTP against this fake, which keeps accounts, keys, nodes, blocks
//! and events in memory and never decrypts anything, exactly like the real service.
//!
//! Each rule cites where it comes from and how sure we are: `[V]` verified in official code,
//! `[R]` reported by third parties against the real server, `[O]` observed by pdrive's own
//! real-account tests (`crates/proton/tests/live_*.rs`), `[S]` our
//! assumption, in which case the fake is deliberately stricter than the real server is known
//! to be.
//!
//! This crate is never linked into the `pdrive` binary.
//!
//! See `docs/DEVELOPER_GUIDE.md` § Building and testing.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

mod auth;
pub use auth::{
    FakeChallenge, FakeLogin, FakeSecondFactor, KeyPassphraseError, NewLoginStateError,
    SIGNED_MODULUS, VerificationStep,
};
mod download;
mod drive;
pub use drive::{
    BLOCK_SIZE, ContentFormat, ContentOptions, Damage, DamagedError, Declared, DraftError,
    DriveBuilder, EncryptSignedError, EncryptWithDetachedSignatureError, FakeBlock, FakeDraft,
    FakeDrive, FakeFile, FakeFolder, FakeLink, FakeRevision, FakeShare, FakeThumbnail, FileError,
    FileNodeError, FileOfZerosError, FileSpec, FileWithContentError, FileWithoutAttributesError,
    FolderError, ForgeContentKeyError, ForgeError, Forgery, InspectFileError, InspectNodeError,
    InspectedFile, InspectedNode, NameHashError, NewDriveBuilderError, NodeError, RequestedBlock,
    RevisionSigner, SessionKeyError, SignatureCheck, Transplant, content_key_packet_for,
    forged_content_key_packet, inspect_file, inspect_node, realistic_id,
};
mod upload;
pub use upload::packet_version;
mod events;
mod keys;
mod writes;
pub use events::{DEFAULT_EVENTS_PAGE_SIZE, FakeEvent};
pub use keys::{
    AddressKeyError, AddressKeyWithMaterialError, FakeAddress, FakeAddressKey, FakeUserKey,
    GenerateKeyError, InactiveAddressKeyError, KeyMaterial, LegacyAddressKeyError, LockError,
    OtherUserError, SignDetachedError, UserKeyError, address_key, address_key_with_token,
    inactive_address_key, legacy_address_key, other_user, user_key,
};

/// The account served by the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeUser {
    pub name: String,
    pub email: String,
    pub used_space: u64,
    pub max_space: u64,
    /// In the order `core/v4/users` lists them.
    pub user_keys: Vec<FakeUserKey>,
    /// In the order `core/v4/addresses` lists them, which need not follow `order`: sorting is
    /// the client's job (go-proton-api `address.go:23-25`).
    pub addresses: Vec<FakeAddress>,
    /// `None`: the account never opened Drive, or its volume is locked after a password reset
    /// (`my-files` answers 2501).
    pub drive: Option<FakeDrive>,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct GeneratedError(#[from] GeneratedWithAddressKeyError);

impl FakeUser {
    /// An account the way sign-up makes it: one user key locked by `key_passphrase`, one
    /// enabled address (`email`) with one key in the current, token-protected format.
    pub fn generated(
        name: &str,
        email: &str,
        key_passphrase: &[u8],
    ) -> Result<Self, GeneratedError> {
        Ok(Self::generated_with_address_key(name, email, key_passphrase).map(|(user, _)| user)?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GeneratedWithAddressKeyError {
    #[error("cannot make the account's user key")]
    UserKey(#[from] UserKeyError),
    #[error("cannot make the account's address key")]
    AddressKey(#[from] AddressKeyWithMaterialError),
}

impl FakeUser {
    /// Like [`FakeUser::generated`], with the unlocked key of the address, from which a test
    /// builds a Drive tree ([`DriveBuilder::new`] with the address `fake-address-1`).
    pub fn generated_with_address_key(
        name: &str,
        email: &str,
        key_passphrase: &[u8],
    ) -> Result<(Self, KeyMaterial), GeneratedWithAddressKeyError> {
        let (user_key, material) = user_key("fake-user-key-1", email, key_passphrase)?;
        let (address_key, address_material) =
            keys::address_key_with_material("fake-address-key-1", email, &material, &material)?;
        let user = Self {
            name: name.to_owned(),
            email: email.to_owned(),
            used_space: 0,
            max_space: 0,
            user_keys: vec![user_key],
            addresses: vec![FakeAddress {
                id: "fake-address-1".to_owned(),
                email: email.to_owned(),
                status: 1,
                order: 1,
                keys: vec![address_key],
            }],
            drive: None,
        };
        Ok((user, address_material))
    }
}

/// Tokens of a session opened on the fake, as a client would store them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedTokens {
    pub uid: String,
    pub access_token: String,
    pub refresh_token: String,
}

/// One request as received, in arrival order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub method: String,
    /// Path relative to the API base, without the leading `/`, query string included.
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// Case-insensitive, like HTTP header names.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Failure injected into the next request (one fault per request, in order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Answer with this status and a Proton error body, without processing the request.
    Status {
        status: u16,
        retry_after: Option<String>,
    },
    /// Wait before processing the request normally.
    Delay(Duration),
    /// Process the request at once, then wait before answering: a write that happened but whose
    /// answer a client that gives up sooner never gets (a lost commit answer,
    /// docs/protocol/06-upload-download.md § Lost commit response).
    AnswerLate(Duration),
    /// Answer 200 with a body of this many bytes, without processing the request: a broken
    /// server or proxy that sends more than any answer can hold.
    OversizedBody(usize),
}

type Hook = Box<dyn FnMut(&RecordedRequest) + Send>;
type Matcher = Box<dyn Fn(&RecordedRequest) -> bool + Send>;

/// Children per page of `folders/{id}/children` unless a test says otherwise. [S] The real page
/// size is not documented.
pub const DEFAULT_CHILDREN_PAGE_SIZE: usize = 150;

/// Largest `LinkIDs` batch accepted by `volumes/{id}/links`. [S] stricter than the real server
/// may be: 100 is the largest batch an official client sends (JS SDK).
pub const MAX_LINKS_PER_BATCH: usize = 100;

struct FakeSession {
    uid: String,
    access_token: String,
    refresh_token: String,
    access_expired: bool,
    scope: auth::Scope,
    /// `core/v4/keys/salts` answers: only after a password sign-in, until the first refresh.
    salts_open: bool,
}

struct State {
    user: FakeUser,
    /// `None`: the account cannot sign in with a password (sessions are opened by the test).
    login: Option<auth::LoginState>,
    sessions: Vec<FakeSession>,
    /// Refresh tokens already exchanged: presenting one again is the "same token refreshed
    /// twice" case that loses the session.
    consumed_refresh_tokens: Vec<String>,
    faults: VecDeque<Fault>,
    /// Faults applied to every matching request, for as long as the fake runs.
    persistent_faults: Vec<(Matcher, Fault)>,
    children_page_size: usize,
    /// Listed among the children but absent from metadata batches: deleted in between.
    missing_from_batches: Vec<String>,
    log: Vec<RecordedRequest>,
    next_serial: u64,
    /// `http://127.0.0.1:<port>/`, the host of the block URLs the fake hands out.
    base_url: String,
    /// Storage tokens handed out with block URLs.
    storage_tokens: HashMap<String, download::IssuedToken>,
    /// Block fetches received so far.
    block_fetches: u64,
    /// At this fetch (counted from 1), every token handed out so far expires first.
    expire_at_fetch: Option<u64>,
    /// At this fetch, the Drive changes first.
    change_at_fetch: Option<(u64, DriveChange)>,
    /// Before the first request that matches, the Drive changes (once).
    change_before: Vec<(Matcher, DriveChange)>,
    /// Storage tokens handed out for block uploads.
    upload_tokens: HashMap<String, upload::UploadToken>,
    /// `Discarded`: only the hash and size of uploaded blocks are kept, not their bytes, for the
    /// memory measure of an upload, which must not count the fake's own copy of the file.
    uploaded_content: upload::UploadedContent,
    /// Keep only the method and path of each request in the log: a sync of tens of thousands
    /// of files sends hundreds of thousands of requests, whose bodies would weigh gigabytes.
    log_paths_only: bool,
    /// The volume's event stream, derived from every change of the Drive.
    journal: events::Journal,
    /// `volumes/{id}/links` answers from this older Drive for so many more batches: a read that
    /// lags behind the writes ([R] docs/protocol/07-events.md § Pitfalls of the service, I6).
    stale_links: Option<(u32, FakeDrive)>,
    /// What `…/verification` serves as `ContentKeyPacket` instead of the file's own.
    verification_content_key_packet: Option<String>,
}

type DriveChange = Box<dyn FnOnce(&mut FakeDrive) + Send>;

impl State {
    fn serial(&mut self) -> u64 {
        self.next_serial += 1;
        self.next_serial
    }
}

struct Shared {
    state: Mutex<State>,
    hook: Mutex<Option<Hook>>,
}

impl Shared {
    // The fake never panics while holding a lock; a test thread that panicked elsewhere must
    // not turn every later assertion into a poisoning error.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running fake server on `127.0.0.1`, on a free port. Stopped when dropped.
pub struct FakeProton {
    base_url: String,
    port: u16,
    shared: Arc<Shared>,
    /// `None` while stopped ([`FakeProton::stop`]).
    server: Option<Arc<tiny_http::Server>>,
    worker: Option<JoinHandle<()>>,
}

/// Answers the requests of `server` until it is unblocked.
fn serve(server: &Arc<tiny_http::Server>, shared: &Arc<Shared>) -> JoinHandle<()> {
    let server = Arc::clone(server);
    let shared = Arc::clone(shared);
    std::thread::spawn(move || {
        // `recv` fails once `unblock` is called from `stop` or `Drop`.
        while let Ok(request) = server.recv() {
            handle(&shared, request);
        }
    })
}

#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    #[error("cannot listen on 127.0.0.1")]
    Bind(#[source] std::io::Error),
    #[error("cannot set TCP_NODELAY on the listening socket")]
    NoDelay(#[source] rustix::io::Errno),
    #[error("cannot serve HTTP on the listening socket")]
    Server(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// A server on `127.0.0.1:port` (0: any free port) whose connections send each write at once.
/// `tiny_http` writes a response of more than 1 KiB in two writes; with Nagle's algorithm the
/// second waits for the client's delayed acknowledgement of the first, 40 ms on Linux, which
/// made a sync of a thousand files spend minutes waiting. Linux gives an accepted
/// connection the `TCP_NODELAY` of its listening socket.
fn listen(port: u16) -> Result<tiny_http::Server, ListenError> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(ListenError::Bind)?;
    rustix::net::sockopt::set_tcp_nodelay(&listener, true).map_err(ListenError::NoDelay)?;
    tiny_http::Server::from_listener(listener, None).map_err(ListenError::Server)
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot start the fake Proton server")]
    Listen(#[from] ListenError),
    #[error("the fake Proton server is not listening on an IP address")]
    NotAnIpAddress,
}

impl FakeProton {
    pub fn start(user: FakeUser) -> Result<Self, StartError> {
        let server = listen(0)?;
        let port = server
            .server_addr()
            .to_ip()
            .map(|address| address.port())
            .ok_or(StartError::NotAnIpAddress)?;
        let server = Arc::new(server);
        let base_url = format!("http://127.0.0.1:{port}/");
        let journal = events::Journal::new(user.drive.as_ref());
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                user,
                login: None,
                sessions: Vec::new(),
                consumed_refresh_tokens: Vec::new(),
                faults: VecDeque::new(),
                persistent_faults: Vec::new(),
                children_page_size: DEFAULT_CHILDREN_PAGE_SIZE,
                missing_from_batches: Vec::new(),
                log: Vec::new(),
                next_serial: 0,
                base_url: base_url.clone(),
                storage_tokens: HashMap::new(),
                block_fetches: 0,
                expire_at_fetch: None,
                change_at_fetch: None,
                change_before: Vec::new(),
                upload_tokens: HashMap::new(),
                uploaded_content: upload::UploadedContent::Kept,
                log_paths_only: false,
                journal,
                stale_links: None,
                verification_content_key_packet: None,
            }),
            hook: Mutex::new(None),
        });
        let worker = serve(&server, &shared);
        Ok(Self {
            base_url,
            port,
            shared,
            server: Some(server),
            worker: Some(worker),
        })
    }

    /// Stops listening, everything kept: to a client, the server is down or the network gone
    /// (new connections refused) until [`FakeProton::restart`]. A connection the client keeps
    /// open (keep-alive) is not closed — `tiny_http` keeps reading it — and its next request is
    /// never answered: to the client, a server that vanished without a word, until its own
    /// timeout.
    pub fn stop(&mut self) {
        let server = self.server.take();
        if let Some(server) = &server {
            server.unblock();
        }
        if let Some(worker) = self.worker.take() {
            // A panic in the worker has already been reported on stderr; nothing to add.
            let _ = worker.join();
        }
        // A request already read but not answered yet is answered 503, as a server going down.
        if let Some(server) = server {
            while let Ok(Some(request)) = server.try_recv() {
                respond(
                    request,
                    Reply::error(503, 503, "The server is stopped (fake-proton)"),
                );
            }
        }
    }

    /// `http://127.0.0.1:<port>/`
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Opens a new session, as a successful sign-in would.
    #[must_use]
    pub fn open_session(&self) -> IssuedTokens {
        let mut state = self.shared.state();
        let serial = state.serial();
        let session = FakeSession {
            uid: format!("fake-uid-{serial}"),
            access_token: format!("fake-access-{serial}"),
            refresh_token: format!("fake-refresh-{serial}"),
            access_expired: false,
            scope: auth::Scope::Full,
            salts_open: false,
        };
        let issued = IssuedTokens {
            uid: session.uid.clone(),
            access_token: session.access_token.clone(),
            refresh_token: session.refresh_token.clone(),
        };
        state.sessions.push(session);
        issued
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot listen again on the fake Proton server's port")]
pub struct RestartError(#[from] ListenError);

impl FakeProton {
    /// Listens again on the same port, with the same accounts, sessions, Drive and events.
    pub fn restart(&mut self) -> Result<(), RestartError> {
        if self.server.is_some() {
            return Ok(());
        }
        let server = Arc::new(listen(self.port)?);
        self.worker = Some(serve(&server, &self.shared));
        self.server = Some(server);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot enable the password sign-in")]
pub struct EnableLoginError(#[from] NewLoginStateError);

impl FakeProton {
    /// Lets the account sign in with a password, as `login` says. Its user keys must be locked
    /// by [`FakeLogin::key_passphrase`].
    pub fn enable_login(&self, login: FakeLogin) -> Result<(), EnableLoginError> {
        self.shared.state().login = Some(auth::LoginState::new(login)?);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no modulus to tamper with: the fake has no password sign-in (see `enable_login`)")]
pub struct TamperNextModulusError;

impl FakeProton {
    /// The next `auth/v4/info` serves a modulus whose signature does not verify.
    pub fn tamper_next_modulus(&self) -> Result<(), TamperNextModulusError> {
        let mut state = self.shared.state();
        let login = state.login.as_mut().ok_or(TamperNextModulusError)?;
        login.tamper_modulus();
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no server proof to corrupt: the fake has no password sign-in (see `enable_login`)")]
pub struct CorruptNextServerProofError;

impl FakeProton {
    /// The next `auth/v4` answers with a wrong `ServerProof`: a server that does not know the
    /// password's verifier.
    pub fn corrupt_next_server_proof(&self) -> Result<(), CorruptNextServerProofError> {
        let mut state = self.shared.state();
        let login = state.login.as_mut().ok_or(CorruptNextServerProofError)?;
        login.corrupt_server_proof();
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no sign-in to refuse: the fake has no password sign-in (see `enable_login`)")]
pub struct RefuseNextSignInError;

impl FakeProton {
    /// The next `auth/v4` is refused with 8002 (wrong credentials), whatever it proves.
    pub fn refuse_next_sign_in(&self) -> Result<(), RefuseNextSignInError> {
        let mut state = self.shared.state();
        let login = state.login.as_mut().ok_or(RefuseNextSignInError)?;
        login.refuse_next_auth();
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no sign-in to challenge: the fake has no password sign-in (see `enable_login`)")]
pub struct RequireHumanVerificationError;

impl FakeProton {
    /// Asks for a human verification (9001) at `challenge.step`, until a replay presents its
    /// token (and it is `solved`).
    pub fn require_human_verification(
        &self,
        challenge: FakeChallenge,
    ) -> Result<(), RequireHumanVerificationError> {
        let mut state = self.shared.state();
        let login = state.login.as_mut().ok_or(RequireHumanVerificationError)?;
        login.challenge(challenge);
        Ok(())
    }

    /// Whether a session with this `UID` is still open (`DELETE auth/v4` closes it).
    #[must_use]
    pub fn session_is_open(&self, uid: &str) -> bool {
        self.shared
            .state()
            .sessions
            .iter()
            .any(|session| session.uid == uid)
    }

    /// The `UID`s of the sessions open now, in the order they were opened.
    #[must_use]
    pub fn open_sessions(&self) -> Vec<String> {
        self.shared
            .state()
            .sessions
            .iter()
            .map(|session| session.uid.clone())
            .collect()
    }

    /// Current tokens of a session, after any refresh.
    #[must_use]
    pub fn tokens(&self, uid: &str) -> Option<IssuedTokens> {
        self.shared
            .state()
            .sessions
            .iter()
            .find(|session| session.uid == uid)
            .map(|session| IssuedTokens {
                uid: session.uid.clone(),
                access_token: session.access_token.clone(),
                refresh_token: session.refresh_token.clone(),
            })
    }

    /// Makes every current access token answer 401 until refreshed.
    pub fn expire_access_tokens(&self) {
        for session in &mut self.shared.state().sessions {
            session.access_expired = true;
        }
    }

    /// Answers `status` (with a Proton error body) to every request for which `matches` is
    /// true, from now on: a permanent outage of one route or one page.
    pub fn fail_matching(
        &self,
        matches: impl Fn(&RecordedRequest) -> bool + Send + 'static,
        status: u16,
    ) {
        let fault = Fault::Status {
            status,
            retry_after: None,
        };
        self.shared
            .state()
            .persistent_faults
            .push((Box::new(matches), fault));
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PushFaultError {
    /// `respond` could not send it: the fault would answer without the header the test wants.
    #[error("`Retry-After: {0:?}` is not a header value the fake can send")]
    InvalidRetryAfter(String),
}

impl FakeProton {
    pub fn push_fault(&self, fault: Fault) -> Result<(), PushFaultError> {
        if let Fault::Status {
            retry_after: Some(value),
            ..
        } = &fault
            && tiny_http::Header::from_bytes("Retry-After", value.as_bytes()).is_err()
        {
            return Err(PushFaultError::InvalidRetryAfter(value.clone()));
        }
        self.shared.state().faults.push_back(fault);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FaultMatchingError {
    /// `respond` could not send it: the fault would answer without the header the test wants.
    #[error("`Retry-After: {0:?}` is not a header value the fake can send")]
    InvalidRetryAfter(String),
}

impl FakeProton {
    /// Applies `fault` to every request for which `matches` is true, from now on.
    pub fn fault_matching(
        &self,
        matches: impl Fn(&RecordedRequest) -> bool + Send + 'static,
        fault: Fault,
    ) -> Result<(), FaultMatchingError> {
        if let Fault::Status {
            retry_after: Some(value),
            ..
        } = &fault
            && tiny_http::Header::from_bytes("Retry-After", value.as_bytes()).is_err()
        {
            return Err(FaultMatchingError::InvalidRetryAfter(value.clone()));
        }
        self.shared
            .state()
            .persistent_faults
            .push((Box::new(matches), fault));
        Ok(())
    }

    pub fn set_children_page_size(&self, size: usize) {
        self.shared.state().children_page_size = size.max(1);
    }

    /// Keeps listing `link_id` among its folder's children but leaves it out of metadata
    /// batches, as the real server does for a node deleted between the two requests.
    pub fn omit_from_batches(&self, link_id: &str) {
        self.shared
            .state()
            .missing_from_batches
            .push(link_id.to_owned());
    }

    /// Expires every storage token handed out so far, as 30 minutes would: the storage answers
    /// 404 for them, and a new listing of the revision gives new ones.
    pub fn expire_block_urls(&self) {
        let mut state = self.shared.state();
        for token in state.storage_tokens.values_mut() {
            token.expired = true;
        }
        for token in state.upload_tokens.values_mut() {
            token.expired = true;
        }
    }

    /// From now on, keeps the hash of each uploaded block but not its bytes, neither in the
    /// Drive nor in the request log: the files uploaded can no longer be downloaded, and the
    /// fake's memory no longer grows with them.
    pub fn discard_uploaded_content(&self) {
        self.shared.state().uploaded_content = upload::UploadedContent::Discarded;
    }

    /// From now on, logs only the method and path of each request ([`FakeProton::requests`]
    /// gives them with no header and no body): for the syncs of tens of thousands of files.
    pub fn log_paths_only(&self) {
        self.shared.state().log_paths_only = true;
    }

    /// Expires every token handed out so far just before the `fetch`-th block fetch from now
    /// (1: the next one) is answered: a download that runs past the tokens' 30 minutes.
    pub fn expire_block_urls_at_fetch(&self, fetch: u64) {
        let mut state = self.shared.state();
        state.expire_at_fetch = Some(state.block_fetches + fetch);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no Drive to change: the fake's account never opened Drive")]
pub struct ChangeDriveAtFetchError;

impl FakeProton {
    /// Runs `change` on the Drive just before the `fetch`-th block fetch from now is answered
    /// (and before tokens expire, if they do then): the server's state moving under a download.
    pub fn change_drive_at_fetch(
        &self,
        fetch: u64,
        change: impl FnOnce(&mut FakeDrive) + Send + 'static,
    ) -> Result<(), ChangeDriveAtFetchError> {
        let mut state = self.shared.state();
        // Nothing takes the account's Drive away: there now, it is there when the change runs.
        if state.user.drive.is_none() {
            return Err(ChangeDriveAtFetchError);
        }
        let at = state.block_fetches + fetch;
        state.change_at_fetch = Some((at, Box::new(change)));
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no Drive to change: the fake's account never opened Drive")]
pub struct ChangeDriveBeforeError;

impl FakeProton {
    /// Runs `change` on the Drive just before the first request for which `matches` is true is
    /// processed: another device writing in the instant between a client's read and its write.
    pub fn change_drive_before(
        &self,
        matches: impl Fn(&RecordedRequest) -> bool + Send + 'static,
        change: impl FnOnce(&mut FakeDrive) + Send + 'static,
    ) -> Result<(), ChangeDriveBeforeError> {
        let mut state = self.shared.state();
        // Nothing takes the account's Drive away: there now, it is there when the change runs.
        if state.user.drive.is_none() {
            return Err(ChangeDriveBeforeError);
        }
        state
            .change_before
            .push((Box::new(matches), Box::new(change)));
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no Drive to change: the fake's account never opened Drive")]
pub struct ChangeDriveError;

impl FakeProton {
    /// Runs `change` on the Drive the fake serves, between two requests: a test alters a block,
    /// a signature, a revision, as the server (or someone else) might.
    pub fn change_drive(
        &self,
        change: impl FnOnce(&mut FakeDrive),
    ) -> Result<(), ChangeDriveError> {
        let mut state = self.shared.state();
        let drive = state.user.drive.as_mut().ok_or(ChangeDriveError)?;
        change(drive);
        let State { journal, user, .. } = &mut *state;
        journal.record(user.drive.as_ref());
        Ok(())
    }

    /// From now on, `…/verification` serves `packet` as the file's `ContentKeyPacket`: a
    /// server that substitutes only the copy an upload checks its blocks against.
    pub fn serve_verification_content_key_packet(&self, packet: String) {
        self.shared.state().verification_content_key_packet = Some(packet);
    }

    /// Events per page of `events/{id}` from now on.
    pub fn set_events_page_size(&self, size: usize) {
        self.shared.state().journal.page_size = size.max(1);
    }

    /// Every event cursor handed out so far is forgotten: asking from one gets `Refresh`.
    pub fn forget_event_cursors(&self) {
        self.shared.state().journal.forget_cursors();
    }

    /// The cursor moves on with no event for the user (docs/protocol/07-events.md § Guarantees, row
    /// "Empty advance").
    pub fn advance_events_silently(&self) {
        self.shared.state().journal.advance_silently();
    }

    /// From now on, every event of a page comes twice.
    pub fn duplicate_events(&self) {
        let journal = &mut self.shared.state().journal;
        journal.delivery = match journal.delivery {
            events::Delivery::AsRecorded | events::Delivery::Duplicated => {
                events::Delivery::Duplicated
            }
            events::Delivery::Reversed | events::Delivery::Both => events::Delivery::Both,
        };
    }

    /// From now on, the events of a page come in reverse order.
    pub fn reverse_event_pages(&self) {
        let journal = &mut self.shared.state().journal;
        journal.delivery = match journal.delivery {
            events::Delivery::AsRecorded | events::Delivery::Reversed => events::Delivery::Reversed,
            events::Delivery::Duplicated | events::Delivery::Both => events::Delivery::Both,
        };
    }

    /// From now on, `events/{id}` refuses every cursor with code 2061.
    pub fn refuse_event_cursors(&self) {
        self.shared.state().journal.service = events::Service::RefusingCursors;
    }

    /// From now on, both event routes answer as they should.
    pub fn serve_events_normally(&self) {
        self.shared.state().journal.service = events::Service::Normal;
    }

    /// From now on, both event routes answer code 2501: the volume's events are gone.
    pub fn make_events_unavailable(&self) {
        self.shared.state().journal.service = events::Service::Unavailable;
    }

    /// An event of the test's own making (an unknown type, an event without `Link`).
    pub fn push_event(&self, event: FakeEvent) {
        self.shared.state().journal.push_event(event);
    }

    /// Every event the stream recorded, oldest first.
    #[must_use]
    pub fn events(&self) -> Vec<FakeEvent> {
        self.shared.state().journal.events()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no links to serve stale: the fake's account never opened Drive")]
pub struct ServeStaleLinksError;

impl FakeProton {
    /// The next `batches` reads of `volumes/{id}/links` answer from the Drive as it is now,
    /// whatever changes in between: a read that lags behind the writes.
    pub fn serve_stale_links(&self, batches: u32) -> Result<(), ServeStaleLinksError> {
        let mut state = self.shared.state();
        let drive = state.user.drive.clone().ok_or(ServeStaleLinksError)?;
        state.stale_links = Some((batches, drive));
        Ok(())
    }

    /// The Drive as the fake holds it now (after the client's writes), to inspect with
    /// [`inspect_node`].
    #[must_use]
    pub fn drive(&self) -> Option<FakeDrive> {
        self.shared.state().user.drive.clone()
    }

    /// Every request received so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.state().log.clone()
    }

    /// Called for each request after it is recorded and before it is answered: lets a test
    /// look at the world (e.g. a file) at the exact moment the request arrives.
    pub fn on_request(&self, hook: impl FnMut(&RecordedRequest) + Send + 'static) {
        *self
            .shared
            .hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }
}

impl Drop for FakeProton {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Reply {
    status: u16,
    body: Value,
    /// Sent instead of `body`, as `application/octet-stream`: a block from the storage.
    raw: Option<Vec<u8>>,
    headers: Vec<(&'static str, String)>,
}

impl Reply {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            raw: None,
            headers: Vec::new(),
        }
    }

    fn bytes(data: Vec<u8>) -> Self {
        Self {
            status: 200,
            body: Value::Null,
            raw: Some(data),
            headers: Vec::new(),
        }
    }

    fn error(status: u16, code: i64, message: &str) -> Self {
        Self {
            status,
            body: json!({ "Code": code, "Error": message, "Details": {} }),
            raw: None,
            headers: Vec::new(),
        }
    }
}

fn handle(shared: &Arc<Shared>, mut request: tiny_http::Request) {
    let mut body = Vec::new();
    let read = request.as_reader().read_to_end(&mut body);
    let recorded = RecordedRequest {
        method: request.method().as_str().to_owned(),
        path: request.url().trim_start_matches('/').to_owned(),
        headers: request
            .headers()
            .iter()
            .map(|header| (header.field.as_str().to_string(), header.value.to_string()))
            .collect(),
        body,
    };
    let fault = {
        let mut state = shared.state();
        if state.log_paths_only {
            state.log.push(RecordedRequest {
                method: recorded.method.clone(),
                path: recorded.path.clone(),
                headers: Vec::new(),
                body: Vec::new(),
            });
        } else if state.uploaded_content == upload::UploadedContent::Discarded
            && recorded.path == upload::UPLOAD_PATH
        {
            state.log.push(RecordedRequest {
                body: Vec::new(),
                ..recorded.clone()
            });
        } else {
            state.log.push(recorded.clone());
        }
        // Recorded with what arrived of its body, so that a test sees the request it sent.
        if read.is_err() {
            drop(state);
            respond(
                request,
                Reply::error(400, 2001, "Unreadable request body (fake-proton)"),
            );
            return;
        }
        if let Some(position) = state
            .change_before
            .iter()
            .position(|(matches, _)| matches(&recorded))
        {
            let (_, change) = state.change_before.remove(position);
            if let Some(drive) = state.user.drive.as_mut() {
                change(drive);
            }
            let State { journal, user, .. } = &mut *state;
            journal.record(user.drive.as_ref());
        }
        let persistent = state
            .persistent_faults
            .iter()
            .find(|(matches, _)| matches(&recorded))
            .map(|(_, fault)| fault.clone());
        persistent.or_else(|| state.faults.pop_front())
    };
    if let Some(hook) = shared
        .hook
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        hook(&recorded);
    }
    match fault {
        Some(Fault::Status {
            status,
            retry_after,
        }) => {
            // [R] 429 carries `Retry-After` in seconds and Code 2011 (rclone #9880).
            let code = if status == 429 {
                2011
            } else {
                i64::from(status)
            };
            let mut reply = Reply::error(status, code, "Injected failure (fake-proton)");
            if let Some(value) = retry_after {
                reply.headers.push(("Retry-After", value));
            }
            respond(request, reply);
        }
        Some(Fault::Delay(delay)) => {
            // On its own thread, so that a slow answer does not hold back the requests that
            // follow it (a client that timed out retries while this one still waits).
            let shared = Arc::clone(shared);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let reply = route_recorded(&mut shared.state(), &recorded);
                respond(request, reply);
            });
        }
        Some(Fault::OversizedBody(length)) => {
            respond(request, Reply::bytes(vec![b' '; length]));
        }
        Some(Fault::AnswerLate(delay)) => {
            let reply = route_recorded(&mut shared.state(), &recorded);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                respond(request, reply);
            });
        }
        None => {
            let reply = route_recorded(&mut shared.state(), &recorded);
            respond(request, reply);
        }
    }
}

fn respond(request: tiny_http::Request, reply: Reply) {
    let (data, content_type) = match reply.raw {
        Some(data) => (data, "application/octet-stream"),
        None => (reply.body.to_string().into_bytes(), "application/json"),
    };
    let mut response =
        tiny_http::Response::from_data(data).with_status_code(tiny_http::StatusCode(reply.status));
    for (field, value) in
        std::iter::once(("Content-Type", content_type.to_owned())).chain(reply.headers)
    {
        if let Ok(header) = tiny_http::Header::from_bytes(field.as_bytes(), value.as_bytes()) {
            response.add_header(header);
        }
    }
    // The client may have given up (timeout); nothing to do about it here.
    let _ = request.respond(response);
}

/// `external-drive-{name}@{major}.{minor}.{patch}[-{channel}][+{suffix}]`, name in lowercase
/// letters, digits and underscores ([V]
/// <https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L49-L62>).
fn is_well_formed_app_version(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("external-drive-") else {
        return false;
    };
    let Some((name, version)) = rest.split_once('@') else {
        return false;
    };
    let name_ok = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    let (version, _suffix) = version.split_once('+').unwrap_or((version, ""));
    let (semver, channel) = version.split_once('-').unwrap_or((version, "stable"));
    let numbers: Vec<&str> = semver.split('.').collect();
    let semver_ok = numbers.len() == 3
        && numbers
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    name_ok && semver_ok && matches!(channel, "stable" | "beta" | "alpha")
}

/// Whether `request` is one the fake answers without touching any link: reads, and the routes
/// that only fill a draft's blocks.
fn leaves_links_alone(request: &RecordedRequest) -> bool {
    let path = request.path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = path.split('/').collect();
    match request.method.as_str() {
        "GET" => true,
        "POST" => {
            path == "drive/blocks"
                || path == upload::UPLOAD_PATH
                // The batch read of links by ID.
                || matches!(segments.as_slice(), ["drive", "v2", "volumes", _, "links"])
        }
        _ => false,
    }
}

/// [`route`], and the events of whatever it changed.
fn route_recorded(state: &mut State, request: &RecordedRequest) -> Reply {
    // Comparing the whole Drive before and after every request made a tree of 50 000 links
    // quadratic to serve; a request that cannot change a link skips it, unless a
    // test changes the Drive at a block fetch.
    if leaves_links_alone(request) && state.change_at_fetch.is_none() {
        return route(state, request);
    }
    let reply = route(state, request);
    let State { journal, user, .. } = state;
    journal.record(user.drive.as_ref());
    reply
}

fn route(state: &mut State, request: &RecordedRequest) -> Reply {
    // [V] mandatory on every request; missing: 400, Code 5001 (go-proton-api
    // `server/router.go:170-178`). Malformed: [R] 400, Code 2064 (docs/protocol/01-api.md §
    // x-pm-appversion).
    match request.header("x-pm-appversion") {
        None => return Reply::error(400, 5001, "Missing x-pm-appversion header"),
        Some(value) if !is_well_formed_app_version(value) => {
            return Reply::error(400, 2064, "Invalid x-pm-appversion header");
        }
        Some(_) => {}
    }
    // [S] stricter than the real server: pdrive must always say what it accepts and who it is.
    if request.header("accept") != Some("application/vnd.protonmail.v1+json")
        || request.header("user-agent").is_none_or(str::is_empty)
    {
        return Reply::error(
            400,
            2001,
            "Missing Accept or User-Agent header (fake-proton)",
        );
    }
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "auth/v4/refresh") => refresh(state, request),
        ("POST", "auth/v4/info") => auth::info(state, request),
        ("POST", "auth/v4") => auth::auth(state, request),
        ("POST", "auth/v4/2fa") => auth::second_factor(state, request),
        ("DELETE", "auth/v4") => auth::logout(state, request),
        ("GET", "core/v4/keys/salts") => auth::salts(state, request),
        ("GET", "core/v4/users") => match authenticate(state, request) {
            Ok(()) => users(state),
            Err(reply) => reply,
        },
        ("GET", "core/v4/addresses") => match authenticate(state, request) {
            Ok(()) => addresses(state),
            Err(reply) => reply,
        },
        // [S] The storage is reached with the session's headers, as the Go clients do; the
        // token, not the session, is what opens the block.
        ("GET", download::STORAGE_PATH) => {
            state.block_fetches += 1;
            if state
                .change_at_fetch
                .as_ref()
                .is_some_and(|(at, _)| *at == state.block_fetches)
                && let Some((_, change)) = state.change_at_fetch.take()
                && let Some(drive) = state.user.drive.as_mut()
            {
                change(drive);
            }
            if state.expire_at_fetch == Some(state.block_fetches) {
                for token in state.storage_tokens.values_mut() {
                    token.expired = true;
                }
            }
            download::storage(
                state.user.drive.as_ref(),
                &state.storage_tokens,
                request.header("pm-storage-token"),
            )
        }
        // [S] As for downloads: the token opens the slot, the session headers come along.
        ("POST", upload::UPLOAD_PATH) => upload::store_block(
            state.user.drive.as_mut(),
            &state.upload_tokens,
            request.header("pm-storage-token"),
            request.header("content-type"),
            &request.body,
            state.uploaded_content,
        ),
        (method, path) if path.starts_with("drive/") => match authenticate(state, request) {
            Ok(()) => drive_route(state, method, path, &request.body),
            Err(reply) => reply,
        },
        _ => Reply::error(404, 404, "Unknown route (fake-proton)"),
    }
}

/// [V] 2501 for a volume, share or link that does not exist or is not active
/// (docs/protocol/01-api.md § Error codes).
fn not_exists() -> Reply {
    Reply::error(422, 2501, "The requested item does not exist")
}

/// A route that writes to the Drive with a JSON body, and the IDs its path names.
enum Write<'a> {
    CreateFolder,
    CreateFile,
    CreateRevision { link: &'a str },
    Commit { link: &'a str, revision: &'a str },
    DeleteDrafts,
    Rename { link: &'a str },
    Move { link: &'a str },
    Trash,
    Restore,
}

fn drive_route(state: &mut State, method: &str, target: &str, body: &[u8]) -> Reply {
    let serial = state.serial();
    if (method, target) == ("POST", "drive/blocks") {
        let State {
            user,
            upload_tokens,
            base_url,
            ..
        } = state;
        let Some(drive) = user.drive.as_mut() else {
            return not_exists();
        };
        let Ok(body) = serde_json::from_slice::<Value>(body) else {
            return Reply::error(400, 2001, "Body is not JSON");
        };
        return upload::request_blocks(drive, upload_tokens, base_url, serial, &body);
    }
    {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let segments: Vec<&str> = path.split('/').collect();
        if let (
            "GET",
            [
                "drive",
                "v2",
                "volumes",
                volume,
                "files",
                link,
                "revisions",
                revision,
            ],
        ) = (method, segments.as_slice())
        {
            let State {
                user,
                storage_tokens,
                base_url,
                ..
            } = state;
            return match &user.drive {
                Some(drive) if drive.volume_id == *volume => download::revision(
                    drive,
                    storage_tokens,
                    base_url,
                    serial,
                    (link, revision),
                    query,
                ),
                _ => not_exists(),
            };
        }
        if let (
            "GET",
            [
                "drive",
                "v2",
                "volumes",
                volume,
                "links",
                link,
                "revisions",
                revision,
                "verification",
            ],
        ) = (method, segments.as_slice())
            && query.is_empty()
        {
            return match &state.user.drive {
                Some(drive) if drive.volume_id == *volume => upload::verification(
                    drive,
                    link,
                    revision,
                    state.verification_content_key_packet.as_deref(),
                ),
                _ => not_exists(),
            };
        }
        if let ("GET", ["drive", "v2", "volumes", volume, "files", link, "revisions"]) =
            (method, segments.as_slice())
        {
            if !query.is_empty() {
                return Reply::error(400, 2001, "Unknown query parameter (fake-proton)");
            }
            return match &state.user.drive {
                Some(drive) if drive.volume_id == *volume => download::revisions(drive, link),
                _ => not_exists(),
            };
        }
    }
    {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let segments: Vec<&str> = path.split('/').collect();
        let injected =
            |code| Reply::error(422, code, "Injected event stream failure (fake-proton)");
        let answer = match (method, segments.as_slice()) {
            ("GET", ["drive", "volumes", volume, "events", "latest"]) => {
                let reply = match state.journal.latest_reply() {
                    Ok(body) => Reply::ok(body),
                    Err(events::LatestReplyError::Unavailable) => injected(2501),
                };
                Some((*volume, reply))
            }
            ("GET", ["drive", "v2", "volumes", volume, "events", cursor]) => {
                let reply = match state.journal.page_reply(cursor) {
                    Ok(body) => Reply::ok(body),
                    Err(events::PageReplyError::Unavailable) => injected(2501),
                    Err(events::PageReplyError::CursorRefused) => injected(2061),
                };
                Some((*volume, reply))
            }
            _ => None,
        };
        if let Some((volume, reply)) = answer {
            if !query.is_empty() {
                return Reply::error(400, 2001, "Unexpected query string (fake-proton)");
            }
            return match &state.user.drive {
                Some(drive) if drive.volume_id == volume => reply,
                _ => not_exists(),
            };
        }
    }
    let stale_links = match &mut state.stale_links {
        Some((remaining, drive)) if *remaining > 0 && target.ends_with("/links") => {
            *remaining -= 1;
            Some(drive.clone())
        }
        _ => None,
    };
    let emails: Vec<String> = state
        .user
        .addresses
        .iter()
        .map(|address| address.email.clone())
        .collect();
    let children_page_size = state.children_page_size;
    let missing_from_batches = state.missing_from_batches.clone();
    let addresses = state.user.addresses.clone();
    let Some(drive) = &mut state.user.drive else {
        // [V] `my-files` without a volume: Code 2501 (`shares/manager.ts:76-80`).
        return not_exists();
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let segments: Vec<&str> = path.split('/').collect();
    if let (
        "DELETE",
        [
            "drive",
            "v2",
            "volumes",
            volume,
            "files",
            link,
            "revisions",
            revision,
        ],
    ) = (method, segments.as_slice())
    {
        if !query.is_empty() {
            return Reply::error(400, 2001, "Unexpected query string (fake-proton)");
        }
        if *volume != drive.volume_id {
            return not_exists();
        }
        // [S] stricter: pdrive sends no body with a `DELETE`.
        if !body.is_empty() {
            return Reply::error(400, 2001, "Unexpected body (fake-proton)");
        }
        return upload::delete_revision(drive, (*link, *revision));
    }
    let write = match (method, segments.as_slice()) {
        ("POST", ["drive", "v2", "volumes", volume, "folders"]) => {
            Some((*volume, Write::CreateFolder))
        }
        ("POST", ["drive", "v2", "volumes", volume, "files"]) => Some((*volume, Write::CreateFile)),
        (
            "PUT",
            [
                "drive",
                "v2",
                "volumes",
                volume,
                "files",
                link,
                "revisions",
                revision,
            ],
        ) => Some((*volume, Write::Commit { link, revision })),
        ("POST", ["drive", "v2", "volumes", volume, "files", link, "revisions"]) => {
            Some((*volume, Write::CreateRevision { link }))
        }
        ("POST", ["drive", "v2", "volumes", volume, "delete_multiple"]) => {
            Some((*volume, Write::DeleteDrafts))
        }
        ("PUT", ["drive", "v2", "volumes", volume, "links", link, "rename"]) => {
            Some((*volume, Write::Rename { link }))
        }
        ("PUT", ["drive", "v2", "volumes", volume, "links", link, "move"]) => {
            Some((*volume, Write::Move { link }))
        }
        ("POST", ["drive", "v2", "volumes", volume, "trash_multiple"]) => {
            Some((*volume, Write::Trash))
        }
        (
            "PUT",
            [
                "drive",
                "v2",
                "volumes",
                volume,
                "trash",
                "restore_multiple",
            ],
        ) => Some((*volume, Write::Restore)),
        _ => None,
    };
    if let Some((volume, write)) = write {
        if !query.is_empty() {
            return Reply::error(400, 2001, "Unexpected query string (fake-proton)");
        }
        if volume != drive.volume_id {
            return not_exists();
        }
        let Ok(body) = serde_json::from_slice::<Value>(body) else {
            return Reply::error(400, 2001, "Body is not JSON");
        };
        return match write {
            Write::CreateFolder => writes::create_folder(drive, &emails, &body, serial),
            Write::CreateFile => upload::create_file(drive, &emails, &body, serial),
            Write::CreateRevision { link } => upload::create_revision(drive, link, &body, serial),
            Write::Commit { link, revision } => {
                upload::commit(drive, &addresses, (link, revision), &body)
            }
            Write::DeleteDrafts => upload::delete_drafts(drive, &body),
            Write::Rename { link } => writes::rename(drive, &emails, link, &body),
            Write::Move { link } => writes::move_node(drive, &emails, link, &body),
            Write::Trash => writes::trash(drive, &body),
            Write::Restore => writes::restore(drive, &body),
        };
    }
    let drive = &*drive;
    match (method, segments.as_slice()) {
        ("GET", ["drive", "v2", "shares", "my-files"]) if query.is_empty() => my_files(drive),
        (
            "GET",
            [
                "drive",
                "v2",
                "volumes",
                volume,
                "folders",
                folder,
                "children",
            ],
        ) => {
            if *volume != drive.volume_id {
                return not_exists();
            }
            children(drive, folder, query, children_page_size)
        }
        ("POST", ["drive", "v2", "volumes", volume, "links"]) if query.is_empty() => {
            if *volume != drive.volume_id {
                return not_exists();
            }
            links(
                stale_links.as_ref().unwrap_or(drive),
                body,
                &missing_from_batches,
            )
        }
        _ => Reply::error(404, 404, "Unknown route (fake-proton)"),
    }
}

/// [V] `PrimaryRootShareResponseDto` (`driveTypes.ts:6052-6077`).
fn my_files(drive: &FakeDrive) -> Reply {
    let Some(root) = drive
        .links
        .iter()
        .find(|link| link.link_id == drive.root_link_id)
    else {
        return not_exists();
    };
    Reply::ok(json!({
        "Code": 1000,
        "Volume": { "VolumeID": drive.volume_id, "UsedSpace": 0 },
        "Share": {
            "ShareID": drive.share.share_id,
            "CreatorEmail": drive.share.creator_email,
            "Key": drive.share.key,
            "Passphrase": drive.share.passphrase,
            "PassphraseSignature": drive.share.passphrase_signature,
            "AddressID": drive.share.address_id,
            // [O] present and null on the real "My files" share.
            "InviteeSharePassphraseSessionKeySignature": null,
            "InviterSharePassphraseKeyPacketSignature": null,
        },
        "Link": link_details(drive, root),
    }))
}

/// [V] `ListChildrenResponseDto` (`driveTypes.ts:4432-4444`): IDs only, `AnchorID` = last ID
/// of the page, `More`. [O] `AnchorID` is set on the last page too (`More` false), and an
/// `AnchorID` sent back, `=` encoded `%3D`, means "after this ID". [O] trashed
/// children are not listed (a folder just trashed vanished from its parent's
/// listing at once, and was back at once after its restoration).
fn children(drive: &FakeDrive, folder: &str, query: &str, page_size: usize) -> Reply {
    let is_folder = drive
        .links
        .iter()
        .any(|link| link.link_id == folder && link.folder.is_some() && link.state == 1);
    if !is_folder {
        return not_exists();
    }
    let mut anchor = None;
    for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
        match parameter.split_once('=') {
            // [S] stricter: a raw `=` (the padding of every real ID) must arrive encoded.
            Some(("AnchorID", value)) if !value.contains('=') => {
                anchor = Some(value.replace("%3D", "="));
            }
            // [S] stricter: pdrive sends nothing else.
            _ => return Reply::error(400, 2001, "Unknown query parameter (fake-proton)"),
        }
    }
    let listed: Vec<&str> = drive
        .links
        .iter()
        .filter(|link| link.parent_link_id.as_deref() == Some(folder) && link.state != 2)
        .map(|link| link.link_id.as_str())
        .collect();
    let start = match &anchor {
        None => 0,
        Some(anchor) => match listed.iter().position(|id| id == anchor) {
            Some(position) => position + 1,
            None => return not_exists(),
        },
    };
    let page: Vec<&str> = listed.iter().skip(start).take(page_size).copied().collect();
    let more = start + page.len() < listed.len();
    Reply::ok(json!({
        "Code": 1000,
        "LinkIDs": page,
        "AnchorID": page.last().copied(),
        "More": more,
    }))
}

/// [V] `LoadLinkDetailsResponseDto`: unknown IDs are left out, not an error
/// (docs/protocol/04-nodes-and-keys.md § Loading nodes in batches).
fn links(drive: &FakeDrive, body: &[u8], missing: &[String]) -> Reply {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return Reply::error(400, 2001, "Body is not JSON");
    };
    let Some(ids) = request.get("LinkIDs").and_then(Value::as_array) else {
        return Reply::error(400, 2001, "Missing LinkIDs");
    };
    if ids.is_empty() || ids.len() > MAX_LINKS_PER_BATCH {
        return Reply::error(400, 2001, "Too many or too few LinkIDs (fake-proton)");
    }
    let details: Vec<Value> = ids
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| !missing.iter().any(|hidden| hidden == id))
        .filter_map(|id| drive.links.iter().find(|link| link.link_id == id))
        .map(|link| link_details(drive, link))
        .collect();
    Reply::ok(json!({ "Code": 1000, "Links": details }))
}

/// [V] `FolderDetailsDto` / `FileDetailsDto` (`driveTypes.ts:4591-4757`).
fn link_details(drive: &FakeDrive, link: &FakeLink) -> Value {
    let is_folder = link.folder.is_some();
    json!({
        "Link": {
            "LinkID": link.link_id,
            "Type": if is_folder { 1 } else { 2 },
            "ParentLinkID": link.parent_link_id,
            "State": link.state,
            "CreateTime": link.create_time,
            "ModifyTime": link.modify_time,
            "TrashTime": if link.state == 2 { Some(link.modify_time) } else { None },
            "Name": link.name,
            "NameHash": link.name_hash,
            "NodeKey": link.node_key,
            "NodePassphrase": link.node_passphrase,
            "NodePassphraseSignature": link.node_passphrase_signature,
            "SignatureEmail": link.signature_email,
            "NameSignatureEmail": link.name_signature_email,
            "OwnedBy": { "Email": drive.share.creator_email, "Organization": null },
            "DirectPermissions": null,
            "ThirdParty": false,
            "Sdk": false,
        },
        "Folder": link.folder.as_ref().map(|folder| json!({
            "NodeHashKey": folder.node_hash_key,
            "XAttr": folder.xattr,
            "IsImported": false,
        })),
        "File": link.file.as_ref().map(|file| json!({
            "MediaType": file.media_type,
            "TotalEncryptedSize": file.total_encrypted_size,
            // [O] both strings on the real files.
            "ContentKeyPacket": file.content_key_packet,
            "ContentKeyPacketSignature": file.content_key_packet_signature,
            "ActiveRevision": file.active_revision.as_ref().map(|revision| json!({
                "RevisionID": revision.revision_id,
                "CreateTime": link.create_time,
                "EncryptedSize": file.total_encrypted_size,
                "ChecksumVerified": true,
                "XAttr": revision.xattr,
                "Thumbnails": [],
                "SignatureEmail": revision.signature_email,
                // [O] a string on the real files.
                "ManifestSignature": revision.manifest_signature,
                // [O] present on real files.
                "Photo": null,
                "IsImported": false,
                "ThirdParty": false,
                "Sdk": false,
            })),
        })),
        "Album": null,
        // [O] null even for the root of "My files", whose share is its own.
        "Sharing": null,
        "Membership": null,
    })
}

/// [V] `x-pm-uid` and `Authorization: Bearer` on authenticated requests; expired or unknown
/// access token: 401. [V] a session still waiting for its second factor: 403 with the missing
/// scopes (`withApiHandlers.ts:111-119`).
fn authenticate(state: &State, request: &RecordedRequest) -> Result<(), Reply> {
    let uid = request.header("x-pm-uid");
    let token = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "));
    let session = state.sessions.iter().find(|session| {
        Some(session.uid.as_str()) == uid
            && Some(session.access_token.as_str()) == token
            && !session.access_expired
    });
    match session.map(|session| session.scope) {
        Some(auth::Scope::Full) => Ok(()),
        Some(auth::Scope::SecondFactorPending) => Err(Reply {
            status: 403,
            body: json!({
                "Code": 2011,
                "Error": "Access token does not have sufficient scope",
                "Details": { "MissingScopes": ["full"] },
            }),
            raw: None,
            headers: Vec::new(),
        }),
        None => Err(Reply::error(401, 401, "Invalid access token")),
    }
}

fn users(state: &State) -> Reply {
    let user = &state.user;
    // [V] shape of go-proton-api `user_types.go` and the web client's `core/v4/users`.
    Reply::ok(json!({
        "Code": 1000,
        "User": {
            "ID": "fake-user-id",
            "Name": user.name,
            "DisplayName": user.name,
            "Email": user.email,
            "UsedSpace": user.used_space,
            "MaxSpace": user.max_space,
            "MaxUpload": user.max_space,
            "Keys": user.user_keys.iter().map(|key| json!({
                "ID": key.id,
                "Version": 3,
                "PrivateKey": key.private_key,
                "Primary": i64::from(key.primary),
                "Active": i64::from(key.active),
            })).collect::<Vec<_>>(),
        }
    }))
}

fn addresses(state: &State) -> Reply {
    // [V] shape of go-proton-api `address_types.go` and `api-core-types.ts:8168-8338`; Token and
    // Signature are null for a legacy key.
    let addresses: Vec<Value> = state
        .user
        .addresses
        .iter()
        .map(|address| {
            json!({
                "ID": address.id,
                "Email": address.email,
                "Send": 1,
                "Receive": 1,
                "Status": address.status,
                "Type": 1,
                "Order": address.order,
                "DisplayName": state.user.name,
                "Keys": address.keys.iter().map(|key| json!({
                    "ID": key.id,
                    "Version": 3,
                    "PrivateKey": key.private_key,
                    "Token": key.token,
                    "Signature": key.signature,
                    "Primary": i64::from(key.primary),
                    "Active": i64::from(key.active),
                    "Flags": key.flags,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Reply::ok(json!({ "Code": 1000, "Addresses": addresses }))
}

/// [V] rotation: each refresh returns a new pair and consumes the refresh token. [R] presenting
/// a consumed or unknown refresh token: 400, Code 10013 (rclone #9880).
fn refresh(state: &mut State, request: &RecordedRequest) -> Reply {
    let invalid = || Reply::error(400, 10013, "Invalid refresh token");
    let Some(uid) = request.header("x-pm-uid").map(str::to_owned) else {
        return Reply::error(401, 401, "Missing x-pm-uid header");
    };
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Reply::error(400, 2001, "Body is not JSON");
    };
    if body.get("ResponseType").and_then(Value::as_str) != Some("token")
        || body.get("GrantType").and_then(Value::as_str) != Some("refresh_token")
    {
        return Reply::error(400, 2001, "Invalid grant");
    }
    let Some(presented) = body.get("RefreshToken").and_then(Value::as_str) else {
        return Reply::error(400, 2001, "Missing RefreshToken");
    };
    if state
        .consumed_refresh_tokens
        .iter()
        .any(|consumed| consumed == presented)
    {
        return invalid();
    }
    let serial = state.serial();
    let Some(session) = state
        .sessions
        .iter_mut()
        .find(|session| session.uid == uid && session.refresh_token == presented)
    else {
        return invalid();
    };
    let consumed = std::mem::replace(&mut session.refresh_token, format!("fake-refresh-{serial}"));
    session.access_token = format!("fake-access-{serial}");
    session.access_expired = false;
    session.salts_open = false;
    let reply = Reply::ok(json!({
        "Code": 1000,
        "UID": session.uid,
        "AccessToken": session.access_token,
        "RefreshToken": session.refresh_token,
        "TokenType": "Bearer",
        "Scopes": auth::scopes(session.scope),
        "RefreshCounter": serial,
    }));
    state.consumed_refresh_tokens.push(consumed);
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realistic_ids_look_like_the_real_ones() {
        let id = realistic_id("fake-link-12");
        assert_eq!(id.len(), 88);
        assert!(
            id.starts_with("fake-link-12-") && id.ends_with("AA=="),
            "{id}"
        );
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'='))
        );
    }

    #[test]
    fn app_version_rules() {
        for good in [
            "external-drive-pdrive@0.1.0-alpha",
            "external-drive-photo_backup@1.0.0-alpha+abc123f",
            "external-drive-myapp@1.2.3",
        ] {
            assert!(is_well_formed_app_version(good), "{good}");
        }
        for bad in [
            "",
            "pdrive@0.1.0",
            "external-drive-p-drive@0.1.0",
            "external-drive-PDrive@0.1.0",
            "external-drive-pdrive@0.1",
            "external-drive-pdrive@0.1.0-nightly",
            "external-drive-pdrive",
        ] {
            assert!(!is_well_formed_app_version(bad), "{bad}");
        }
    }
}
