//! `pdrive`: daemon and command-line client.
//!
//! This crate wires the pure engine to the real world: local filesystem, state database,
//! system keyring, IPC between the daemon and the CLI. The binary in `main.rs` stays a
//! thin shell around [`run`] so that everything is reachable from tests.
//!
//! See `docs/DEVELOPER_GUIDE.md`.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use pdrive_proton::account::{
    AccountKeys, ByteCount, FetchUserInfoError, KeyUnlockFailure, UnlockAccountKeysError,
    UnlockKeyChainError, fetch_user_info, unlock_account_keys,
};
use pdrive_proton::api::{ApiBase, ApiClient, LoopbackBaseError, NetworkPolicy};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    BatchOutcome, ChangeTrashStateError, CheckSandboxError, CreateFolderError, CreateFolderInError,
    CreateTestFolderError, DeclaredCheck, DisplayPath, DownloadError, DownloadSeenError,
    DriveClient, KeyChain, ListFolderError, ListedNode, MAX_NODES_PER_BATCH, ModificationTime,
    MoveNodeError, MyFiles, NewName, NodeKind, NodeState, OpenMyFilesError, ReadLinksError,
    RemoteNode, RenameError, ResolvePathError, Resolved, RevisionPageError, SignatureFault,
    SignedPart, TrashError, UploadError, UploadRevisionError, UploadRevisionSeenError,
    create_test_folder, list_folder, open_my_files, resolve_path,
};
use pdrive_proton::sandbox::{Sandbox, TEST_FOLDER_NAME};
use pdrive_proton::session::{
    AuthenticatedClient, FileSessionStore, NewClientError, OpenSessionFileError, RequestError,
    SessionStore,
};

mod cli;
pub mod daemon;
mod exclude;
mod follow;
pub mod ipc;
pub mod local;
pub mod local_time;
mod login;
pub mod remote;
pub mod secret_store;
pub mod state;
pub mod sync;
use local::fs::{DiskFs, OpenDiskFsError};
use local::{Durability, PartFile};
use pdrive_engine::guards::{DeletionAllowance, LocalRootRecord, RemoteRootRecord, RootProblem};
use pdrive_engine::{ConflictTime, DeviceName};
use secret_store::{
    AcquireSessionLockError, ConnectKeyringError, FindSessionError, LockWait,
    OpenSecretServiceStoreError, Prompting, SecretServiceAccess, SecretServiceStore, SessionLock,
};
use state::{
    BeginError, CommitError, ForgetSyncError, NoStateDirectory, OpenStateError, SaveSettingsError,
    Settings, StateDb, UnixSeconds,
};
use sync::{Clock, Now, Outcome, RecoverError, Report, SyncError, SyncOptions, Uninterrupted};

/// What the process should report to its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    /// The command ran and failed (exit code 1).
    Failure,
    /// The command line itself is wrong (exit code 2).
    Usage,
    /// `status` and the commands that need the daemon: it is not running (exit code 3).
    NotRunning,
}

/// The environment variables `pdrive` reads, gathered by `main` so that [`run`] stays a
/// function of its inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// `PDRIVE_SESSION_FILE`: imported session, when `--session-file` is not given.
    pub session_file: Option<OsString>,
    /// `PDRIVE_API_URL`: API base override, accepted only on `127.0.0.1` (tests).
    pub api_url: Option<OsString>,
    /// `XDG_STATE_HOME`: where the state database lives (`pdrive/state.db`).
    pub state_home: Option<OsString>,
    /// `XDG_DATA_HOME`: where the home trash is (`Trash/`).
    pub data_home: Option<OsString>,
    /// `HOME`: the fallback of both.
    pub home: Option<OsString>,
    /// `NOTIFY_SOCKET`: where systemd listens for `READY=1` (`Type=notify`).
    pub notify_socket: Option<OsString>,
    /// `PDRIVE_DAEMON_TIMINGS`: the daemon's delays, shortened by the tests (accepted only with
    /// `PDRIVE_API_URL`, against the fake server).
    pub daemon_timings: Option<OsString>,
    /// `XDG_RUNTIME_DIR`: where the daemon's control socket is (`pdrive/control.sock`).
    pub runtime_dir: Option<OsString>,
    /// `PDRIVE_SYSTEMCTL`: the program `pdrive start` and `stop` run instead of `systemctl`
    /// (accepted only with `PDRIVE_API_URL`: the tests' stand-in).
    pub systemctl: Option<OsString>,
    /// Whether the session may be read from and written to the Secret Service (decided by
    /// `main`; never in the in-process tests).
    pub secret_service: SecretServiceAccess,
}

const THIRD_PARTY_NOTICE: &str =
    "This is a third-party application not officially supported by Proton.";

const SIGNED_OUT: &str =
    "Signed out: the Proton session has expired or was revoked. Sign in again.";

#[derive(Debug, Parser)]
#[command(
    name = "pdrive",
    version,
    about = "pdrive: unofficial Proton Drive sync client for Linux.",
    long_about = None,
    after_help = THIRD_PARTY_NOTICE,
    color = clap::ColorChoice::Never,
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign in to Proton with the password (and the two-factor code, and the second password,
    /// if the account has them). The session is kept in the system keyring; the password never
    /// is.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Login {
        /// The Proton username or address (asked if not given).
        #[arg(long, value_name = "NAME")]
        username: Option<String>,
    },
    /// Sign out: the session is revoked on Proton's side and removed from the system keyring.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Logout,
    /// Show the Proton account in use, its storage, and whether its keys unlock.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Whoami {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
    },
    /// List a folder of "My files" (decrypted names; no file content is downloaded).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Ls {
        /// Also show type, real size, modification time, SHA-1, revision and signature state,
        /// and the entries that are not in the folder for the user (drafts, trash).
        #[arg(short, long)]
        long: bool,
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// Folder (or file) in "My files", from its root: `/`, `/Documents/2026`.
        #[arg(default_value = "/")]
        path: String,
    },
    /// Create a folder in "My files". With an imported session, only inside
    /// /proton-drive-linux-tests (or that folder itself, at the root).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Mkdir {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// The folder to create, from the root of "My files": `/Documents/2026`.
        path: String,
    },
    /// Move or rename a file or folder of "My files", like mv: into a folder that exists, or
    /// to a new name. With an imported session, only inside /proton-drive-linux-tests.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Mv {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        source: String,
        destination: String,
    },
    /// Set up the sync: which local folder is kept in sync with which folder of "My files".
    /// With an imported session, only /proton-drive-linux-tests or a folder inside it.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Init {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// The local folder (created if it does not exist; an existing one is merged, nothing
        /// in it is deleted).
        #[arg(long, value_name = "FOLDER")]
        local: PathBuf,
        /// The folder of "My files", from its root.
        #[arg(long, value_name = "PATH", default_value = "/")]
        remote: String,
        /// Also print, last, the requests it sent to Proton (once set up).
        #[arg(long)]
        stats: bool,
    },
    /// Sync the local folder and Proton Drive both ways, then exit. Deleted files go to the
    /// trash on the other side; conflicts keep both versions.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Sync {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// Sync until both sides agree, then exit (the continuous sync is `pdrive daemon`).
        #[arg(long)]
        once: bool,
        /// Carry out the deletions held back because there were too many at once.
        #[arg(long)]
        allow_deletions: bool,
        /// Also print, last, what the run cost: requests sent to Proton, events read, time
        /// spent waiting.
        #[arg(long)]
        stats: bool,
    },
    /// Sync continuously, both ways, until stopped (SIGTERM): what systemd runs (`pdrive.service`).
    /// Local changes are seen as they happen, remote ones within about 30 seconds.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Daemon {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// Also log, after each poll of Proton and each run of the sync, what the daemon has
        /// cost since it started: requests sent to Proton, events read, memory.
        #[arg(long)]
        stats: bool,
    },
    /// Show what the daemon is doing: up to date, syncing, paused, offline, waiting for a
    /// confirmation, or what stops it; then what it could not sync.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Status {
        /// Print it as one JSON object.
        #[arg(long)]
        json: bool,
        /// Keep printing it: now, then at each change, until the reader goes away (with
        /// `--json`, one line each time: what a status bar reads). While the daemon is not
        /// running: `Not running`, tried again every 5 seconds.
        #[arg(long)]
        follow: bool,
    },
    /// Show whether files and folders are synced: up to date, syncing, unsyncable (why),
    /// excluded, conflict, or unwatched (outside the synced folder).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Filestatus {
        /// Print them as one JSON array.
        #[arg(long)]
        json: bool,
        /// Files or folders (default: the current folder).
        paths: Vec<PathBuf>,
    },
    /// Pause the sync: nothing is sent, fetched or polled until `pdrive resume` (a transfer in
    /// progress finishes first).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Pause,
    /// Resume the sync.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Resume {
        /// Also carry out the deletions held because there were too many at once (they go to
        /// the trash on the other side).
        #[arg(long)]
        allow_deletions: bool,
    },
    /// Start the daemon (`systemctl --user start pdrive.service`).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Start,
    /// Stop the daemon (`systemctl --user stop pdrive.service`).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Stop,
    /// Forget what was synced, then merge both sides again: nothing is deleted, files that
    /// differ are kept as conflicted copies. The way out of a held mass deletion, of an emptied
    /// folder, or of a state database that cannot be read (it is moved aside, never deleted).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Reset,
    /// Selective sync: an excluded folder stays in Proton Drive and leaves this computer (its
    /// local copy goes to the trash); nothing is ever deleted in Proton Drive. Without a
    /// subcommand: `list`.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Exclude {
        #[command(subcommand)]
        action: Option<ExcludeAction>,
    },
    /// Download a file of "My files", verified (signed block list, size, SHA-1) before it takes
    /// its name; never over an existing file. With an imported session, only from inside
    /// /proton-drive-linux-tests.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Get {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// The file, from the root of "My files": `/Documents/report.pdf`.
        source: String,
        /// Where to write it: a new file, or a folder to put it in under its own name.
        destination: PathBuf,
    },
    /// Upload a local file into "My files", encrypted like the official apps do. An existing
    /// file is only replaced with --replace, as a new version (the previous one stays in its
    /// version history). With an imported session, only into /proton-drive-linux-tests.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Put {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// If the file exists, upload a new version of it; refused if it changes in Proton
        /// Drive meanwhile (another device), so that no version is ever overwritten unseen.
        #[arg(long)]
        replace: bool,
        /// The local file to upload.
        source: PathBuf,
        /// Where to put it: a folder of "My files" to put it in under its own name, or a new
        /// name in a folder: `/Documents/report.pdf`.
        destination: String,
    },
    /// Move files or folders of "My files" to Proton Drive's trash, from which the web app
    /// restores them; nothing is ever deleted for good. With an imported session, only inside
    /// /proton-drive-linux-tests.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Rm {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`), for the tests on a
        /// real account; without it, the session of `pdrive login`. Rewritten in place whenever
        /// the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        #[arg(required = true)]
        paths: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ExcludeAction {
    /// List the excluded folders.
    List,
    /// Exclude folders: refused for a folder that holds anything not synced yet (nothing is
    /// changed then).
    Add {
        /// Folders of the synced folder.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Sync excluded folders again: they are downloaded (merged with a local folder of the same
    /// name, if there is one).
    Remove {
        /// Excluded folders, where they would be in the synced folder.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Debug)]
pub enum RunError {
    /// The terminal or pipe we were asked to write to is gone.
    Output(std::io::Error),
}

/// Runs one invocation of the command line.
///
/// Output streams are parameters so tests can observe exactly what a user would see.
pub fn run(
    args: &[OsString],
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let cli = match Cli::try_parse_from(
        std::iter::once(OsString::from("pdrive")).chain(args.iter().cloned()),
    ) {
        Ok(cli) => cli,
        Err(error) => {
            let rendered = error.render().to_string();
            return if error.use_stderr() {
                write!(stderr, "{rendered}").map_err(RunError::Output)?;
                Ok(Exit::Usage)
            } else {
                write!(stdout, "{rendered}").map_err(RunError::Output)?;
                Ok(Exit::Success)
            };
        }
    };
    match cli.command {
        Command::Login { username } => login::login(username, environment, stdout, stderr),
        Command::Logout => login::logout(environment, stdout, stderr),
        Command::Whoami { session_file } => whoami(session_file, environment, stdout, stderr),
        Command::Ls {
            long,
            session_file,
            path,
        } => ls(
            if long {
                ListingFormat::Long
            } else {
                ListingFormat::Short
            },
            session_file,
            &path,
            environment,
            stdout,
            stderr,
        ),
        Command::Mkdir { session_file, path } => {
            mkdir(session_file, &path, environment, stdout, stderr)
        }
        Command::Mv {
            session_file,
            source,
            destination,
        } => mv(
            session_file,
            &source,
            &destination,
            environment,
            stdout,
            stderr,
        ),
        Command::Get {
            session_file,
            source,
            destination,
        } => get(
            session_file,
            &source,
            &destination,
            environment,
            stdout,
            stderr,
        ),
        Command::Put {
            session_file,
            replace,
            source,
            destination,
        } => put(
            session_file,
            if replace {
                Existing::Replace
            } else {
                Existing::Refuse
            },
            &source,
            &destination,
            environment,
            stdout,
            stderr,
        ),
        Command::Rm {
            session_file,
            paths,
        } => rm(session_file, &paths, environment, stdout, stderr),
        Command::Init {
            session_file,
            local,
            remote,
            stats,
        } => init(
            session_file,
            &local,
            &remote,
            if stats { Stats::Print } else { Stats::Quiet },
            environment,
            stdout,
            stderr,
        ),
        Command::Daemon {
            session_file,
            stats,
        } => Ok(daemon::run(
            session_file,
            if stats { Stats::Print } else { Stats::Quiet },
            environment,
        )),
        Command::Status { json, follow } => {
            let rendering = if json {
                cli::Rendering::Json
            } else {
                cli::Rendering::Text
            };
            if follow {
                // The statuses go to `stdout`; the reader's leaving is seen on the process's own
                // standard output, which `stdout` is in the binary.
                let process_stdout = std::io::stdout();
                follow::run(
                    rendering,
                    environment,
                    stdout,
                    std::os::fd::AsFd::as_fd(&process_stdout),
                )
            } else {
                cli::status(rendering, environment, stdout, stderr)
            }
        }
        Command::Filestatus { json, paths } => cli::filestatus(
            if json {
                cli::Rendering::Json
            } else {
                cli::Rendering::Text
            },
            &paths,
            environment,
            stdout,
            stderr,
        ),
        Command::Pause => cli::pause(environment, stdout, stderr),
        Command::Resume { allow_deletions } => cli::resume(
            if allow_deletions {
                DeletionAllowance::Confirmed
            } else {
                DeletionAllowance::AskFirst
            },
            environment,
            stdout,
            stderr,
        ),
        Command::Start => cli::start(environment, stdout, stderr),
        Command::Stop => cli::stop(environment, stdout, stderr),
        Command::Reset => cli::reset(environment, stdout, stderr),
        Command::Exclude { action } => {
            let command = match action.unwrap_or(ExcludeAction::List) {
                ExcludeAction::List => cli::ExcludeCommand::List,
                ExcludeAction::Add { paths } => cli::ExcludeCommand::Add(paths),
                ExcludeAction::Remove { paths } => cli::ExcludeCommand::Remove(paths),
            };
            cli::exclude(&command, environment, stdout, stderr)
        }
        Command::Sync {
            session_file,
            once,
            allow_deletions,
            stats,
        } => {
            if !once {
                writeln!(
                    stderr,
                    "Error: `pdrive sync` needs --once (it syncs, then exits); the continuous \
                     sync is `pdrive daemon`"
                )
                .map_err(RunError::Output)?;
                return Ok(Exit::Usage);
            }
            let deletions = if allow_deletions {
                DeletionAllowance::Confirmed
            } else {
                DeletionAllowance::AskFirst
            };
            let stats = if stats { Stats::Print } else { Stats::Quiet };
            sync(session_file, deletions, stats, environment, stdout, stderr)
        }
    }
}

fn fail(stderr: &mut dyn Write, message: &str) -> Result<Exit, RunError> {
    writeln!(stderr, "{message}").map_err(RunError::Output)?;
    Ok(Exit::Failure)
}

/// Requests per second (and burst) against a server on the loopback: the tests' fake server.
const LOOPBACK_PACE: std::num::NonZeroU32 = std::num::NonZeroU32::MIN.saturating_add(999);

/// Where the session comes from, which decides where pdrive may write
/// (`DEVELOPER_GUIDE` § Tests on a real account).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionSource {
    /// `--session-file` or `PDRIVE_SESSION_FILE`: the real-account tests' imported session.
    /// Writes are confined to the test folder.
    Imported(PathBuf),
    /// `pdrive login`'s session, in the Secret Service: everywhere in "My files".
    Keyring,
}

impl SessionSource {
    fn of(session_file: Option<PathBuf>, environment: &Environment) -> Self {
        match session_file.or_else(|| environment.session_file.clone().map(PathBuf::from)) {
            Some(path) => Self::Imported(path),
            None => Self::Keyring,
        }
    }
}

/// Where the session came from, kept with the connection: it decides the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Imported,
    Keyring,
}

/// A session opened against the API.
struct Connected {
    client: AuthenticatedClient,
    origin: Origin,
}

/// Why no session could be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectFailure {
    /// There is no usable session: only a new one (`pdrive login`, another file) helps.
    SignedOut,
    /// The keyring is locked or unreachable, or another process holds the session: later.
    TryLater,
    /// Anything else (a bad file, a bad API base).
    Failed,
}

#[derive(Debug, thiserror::Error)]
enum ApiBaseError {
    #[error("the API base override must be http://127.0.0.1:<port>/")]
    NotUtf8,
    #[error(transparent)]
    NotLoopback(LoopbackBaseError),
}

/// The API base and its pace: production, or a fake server on the loopback.
fn api_base(environment: &Environment) -> Result<(ApiBase, NetworkPolicy), ApiBaseError> {
    match &environment.api_url {
        None => Ok((ApiBase::production(), NetworkPolicy::PRODUCTION)),
        Some(url) => {
            let url = url.to_str().ok_or(ApiBaseError::NotUtf8)?;
            let base = ApiBase::loopback(url).map_err(ApiBaseError::NotLoopback)?;
            // The pace protects Proton's servers; a fake server on the loopback needs no sparing,
            // and a sync test sends hundreds of requests.
            Ok((
                base,
                NetworkPolicy {
                    requests_per_second: LOOPBACK_PACE,
                    burst: LOOPBACK_PACE,
                    ..NetworkPolicy::PRODUCTION
                },
            ))
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ConnectWithError {
    #[error(transparent)]
    ApiBase(ApiBaseError),
    #[error(transparent)]
    StateFolder(StateFolderError),
    #[error(transparent)]
    SessionFile(OpenSessionFileError),
    #[error(transparent)]
    SessionLock(AcquireSessionLockError),
    #[error(transparent)]
    Keyring(OpenSecretServiceStoreError),
    #[error(transparent)]
    Client(NewClientError),
}

impl ConnectWithError {
    /// What can be done about it.
    fn failure(&self) -> ConnectFailure {
        match self {
            // A file that is missing or unusable is waited out until it changes, like a session
            // that expired.
            Self::SessionFile(OpenSessionFileError::AlreadyLocked { .. })
            | Self::SessionLock(AcquireSessionLockError::Busy)
            | Self::Keyring(
                OpenSecretServiceStoreError::Connect(ConnectKeyringError::Unreachable(_))
                | OpenSecretServiceStoreError::Find(FindSessionError::Keyring(_)),
            ) => ConnectFailure::TryLater,
            Self::SessionFile(_)
            | Self::Keyring(
                OpenSecretServiceStoreError::NotSignedIn
                | OpenSecretServiceStoreError::Find(
                    FindSessionError::Unreadable(_) | FindSessionError::Ambiguous,
                ),
            ) => ConnectFailure::SignedOut,
            Self::ApiBase(_)
            | Self::StateFolder(_)
            | Self::SessionLock(AcquireSessionLockError::Io { .. })
            | Self::Keyring(OpenSecretServiceStoreError::Connect(ConnectKeyringError::Refused))
            | Self::Client(_) => ConnectFailure::Failed,
        }
    }

    /// What a command prints.
    fn message(&self) -> String {
        match self {
            // Already a sentence of its own, with what to do.
            Self::Keyring(OpenSecretServiceStoreError::NotSignedIn) => self.to_string(),
            _ => format!("Error: {self}"),
        }
    }
}

/// Opens the session of `source` against the API, the keyring allowed to prompt or not, the
/// network policy adjusted by `tune` (the daemon's tests).
fn connect_with(
    source: &SessionSource,
    environment: &Environment,
    prompting: Prompting,
    tune: &dyn Fn(NetworkPolicy) -> NetworkPolicy,
) -> Result<Connected, ConnectWithError> {
    let (base, policy) = api_base(environment).map_err(ConnectWithError::ApiBase)?;
    let (store, origin): (Box<dyn SessionStore>, Origin) = match source {
        SessionSource::Imported(path) => (
            Box::new(FileSessionStore::open(path).map_err(ConnectWithError::SessionFile)?),
            Origin::Imported,
        ),
        SessionSource::Keyring => {
            let folder = state_folder(environment).map_err(ConnectWithError::StateFolder)?;
            let lock = SessionLock::acquire(&folder, LockWait::No)
                .map_err(ConnectWithError::SessionLock)?;
            let store = SecretServiceStore::open(lock, environment.secret_service, prompting)
                .map_err(ConnectWithError::Keyring)?;
            (Box::new(store), Origin::Keyring)
        }
    };
    let client = AuthenticatedClient::new(ApiClient::new(base, tune(policy)), store)
        .map_err(ConnectWithError::Client)?;
    Ok(Connected { client, origin })
}

/// A one-shot command with the session: connected (the keyring may prompt), `command` run, then
/// the session made safe. A refresh whose save failed left the only copy of the session in the
/// client, its previous refresh token consumed: the save is tried once more, and the user told
/// if it still fails, instead of the session being dropped without a word.
fn with_session<O: Write, E: Write>(
    session_file: Option<PathBuf>,
    environment: &Environment,
    stdout: &mut O,
    stderr: &mut E,
    command: impl FnOnce(&Connected, &mut O, &mut E) -> Result<Exit, RunError>,
) -> Result<Exit, RunError> {
    let connected = match connect_with(
        &SessionSource::of(session_file, environment),
        environment,
        Prompting::Allowed,
        &|policy| policy,
    ) {
        Ok(connected) => connected,
        Err(error) => return fail(stderr, &error.message()),
    };
    let exit = command(&connected, stdout, stderr);
    if connected.client.has_unsaved_session()
        && let Err(error) = connected.client.save_pending()
    {
        writeln!(
            stderr,
            "Warning: the refreshed session could not be saved ({error}); sign in again with \
             `pdrive login`"
        )
        .map_err(RunError::Output)?;
    }
    exit
}

#[derive(Debug, thiserror::Error)]
enum AccountKeysError {
    #[error(transparent)]
    Fetch(FetchUserInfoError),
    #[error(transparent)]
    Unlock(UnlockAccountKeysError),
}

/// The account's keys, unlocked.
fn account_keys(client: &AuthenticatedClient) -> Result<AccountKeys, AccountKeysError> {
    let user = fetch_user_info(client).map_err(AccountKeysError::Fetch)?;
    unlock_account_keys(client, &user.keys).map_err(AccountKeysError::Unlock)
}

fn unlock_error_message(error: &UnlockAccountKeysError) -> String {
    match error {
        UnlockAccountKeysError::Request(RequestError::SessionExpired) => SIGNED_OUT.to_owned(),
        UnlockAccountKeysError::KeyChain(UnlockKeyChainError::WrongKeyPassphrase) => {
            "Error: the key passphrase of this session does not unlock the account keys. \
             Sign in again."
                .to_owned()
        }
        error => format!("Error: {error}"),
    }
}

/// How `pdrive ls` prints a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListingFormat {
    /// One name per line.
    Short,
    /// `--long`: a table, and what is not in the folder for the user.
    Long,
}

fn ls(
    format: ListingFormat,
    session_file: Option<PathBuf>,
    path: &str,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let path = match DisplayPath::parse(path) {
        Ok(path) => path,
        Err(error) => {
            writeln!(stderr, "Error: {error}").map_err(RunError::Output)?;
            return Ok(Exit::Usage);
        }
    };
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let Remote {
                client,
                account,
                my_files,
                ..
            } = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let resolved = match resolve_path(client, &account, &my_files, &path) {
                Ok(resolved) => resolved,
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            let entries: Vec<RemoteNode> = match resolved.folder() {
                Some(folder) => match list_folder(client, &account, &my_files, folder) {
                    Ok(children) => children.into_iter().map(ListedNode::into_node).collect(),
                    Err(error) => {
                        return fail(
                            stderr,
                            &proton_message(&ProtonFailure::List(&error), None, ""),
                        );
                    }
                },
                None if resolved.node().kind == NodeKind::Folder => {
                    return fail(
                        stderr,
                        &format!(
                            "Error: {path}: its key cannot be unlocked, its content is unreadable"
                        ),
                    );
                }
                // `ls` of a file shows that file, like ls(1).
                None => vec![resolved.node().clone()],
            };
            let rendered = render_listing(entries, format);
            for line in &rendered.lines {
                writeln!(stdout, "{line}").map_err(RunError::Output)?;
            }
            for warning in &rendered.warnings {
                writeln!(stderr, "Warning: {warning}").map_err(RunError::Output)?;
            }
            Ok(Exit::Success)
        },
    )
}

/// A failed operation on Proton Drive, as the one-shot commands show it ([`proton_message`]).
enum ProtonFailure<'a> {
    Resolve(&'a ResolvePathError),
    List(&'a ListFolderError),
    CreateFolder(&'a CreateFolderError),
    Rename(&'a RenameError),
    Move(&'a MoveNodeError),
    Trash(&'a TrashError),
    Download(&'a DownloadError),
    Upload(&'a UploadError),
    Revision(&'a UploadRevisionError),
}

/// What the user reads of `failure`: `Error: <context>: <failure><after>`. A session that expired
/// meanwhile reads the same whatever operation it cut ([`SIGNED_OUT`]).
fn proton_message(
    failure: &ProtonFailure<'_>,
    context: Option<&dyn fmt::Display>,
    after: &str,
) -> String {
    let expired = |error: &RequestError| matches!(error, RequestError::SessionExpired);
    let read =
        |error: &ReadLinksError| matches!(error, ReadLinksError::Request(error) if expired(error));
    let ancestry =
        |error: &CheckSandboxError| matches!(error, CheckSandboxError::Read(error) if read(error));
    let listing = |error: &ListFolderError| matches!(error, ListFolderError::Request(error) if expired(error));
    let (lost, shown): (bool, &dyn fmt::Display) = match failure {
        ProtonFailure::Resolve(error) => (
            matches!(error, ResolvePathError::List(error) if listing(error)),
            error,
        ),
        ProtonFailure::List(error) => (listing(error), error),
        ProtonFailure::CreateFolder(error) => (
            match error {
                CreateFolderError::Ancestry(error) => ancestry(error),
                CreateFolderError::Create(CreateFolderInError::Request(error)) => expired(error),
                _ => false,
            },
            error,
        ),
        ProtonFailure::Rename(error) => (
            match error {
                RenameError::Ancestry(error) => ancestry(error),
                RenameError::Read(error) => read(error),
                RenameError::Request(error) => expired(error),
                _ => false,
            },
            error,
        ),
        ProtonFailure::Move(error) => (
            match error {
                MoveNodeError::Ancestry(error) => ancestry(error),
                MoveNodeError::Read(error) => read(error),
                MoveNodeError::Request(error) => expired(error),
                _ => false,
            },
            error,
        ),
        ProtonFailure::Trash(error) => (
            match &error.0 {
                ChangeTrashStateError::Ancestry(error) => ancestry(error),
                ChangeTrashStateError::Read(error) => read(error),
                ChangeTrashStateError::Request(error) => expired(error),
                _ => false,
            },
            error,
        ),
        ProtonFailure::Download(error) => (
            match error {
                DownloadError::Seen(DownloadSeenError::Ancestry(error)) => ancestry(error),
                DownloadError::Seen(DownloadSeenError::Read(error)) => read(error),
                DownloadError::Seen(DownloadSeenError::Page(RevisionPageError::Request(error))) => {
                    expired(error)
                }
                _ => false,
            },
            error,
        ),
        ProtonFailure::Upload(error) => (
            match error {
                UploadError::DraftRefused(error) => expired(error),
                UploadError::Ancestry(error) => ancestry(error),
                _ => false,
            },
            error,
        ),
        ProtonFailure::Revision(error) => (
            match error {
                UploadRevisionError::Seen(UploadRevisionSeenError::DraftRefused {
                    error, ..
                }) => expired(error),
                UploadRevisionError::Seen(UploadRevisionSeenError::Read(error)) => read(error),
                UploadRevisionError::Seen(UploadRevisionSeenError::Ancestry(error)) => {
                    ancestry(error)
                }
                _ => false,
            },
            error,
        ),
    };
    match (lost, context) {
        (true, _) => SIGNED_OUT.to_owned(),
        (false, Some(context)) => format!("Error: {context}: {shown}{after}"),
        (false, None) => format!("Error: {shown}{after}"),
    }
}

/// An opened "My files": the session, the account's keys, the share.
struct Remote<'a> {
    client: &'a AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
    origin: Origin,
}

#[derive(Debug, thiserror::Error)]
enum OpenRemoteError {
    #[error(transparent)]
    AccountKeys(AccountKeysError),
    #[error(transparent)]
    MyFiles(OpenMyFilesError),
}

impl OpenRemoteError {
    /// What a command prints.
    fn message(&self) -> String {
        match self {
            Self::AccountKeys(AccountKeysError::Fetch(FetchUserInfoError::Request(
                RequestError::SessionExpired,
            )))
            | Self::MyFiles(OpenMyFilesError::Request(RequestError::SessionExpired)) => {
                SIGNED_OUT.to_owned()
            }
            Self::AccountKeys(AccountKeysError::Unlock(error)) => unlock_error_message(error),
            _ => format!("Error: {self}"),
        }
    }
}

/// Opens "My files" with the session of `connected`.
fn open_remote(connected: &Connected) -> Result<Remote<'_>, OpenRemoteError> {
    let client = &connected.client;
    let account = account_keys(client).map_err(OpenRemoteError::AccountKeys)?;
    let my_files = open_my_files(client, &account).map_err(OpenRemoteError::MyFiles)?;
    Ok(Remote {
        client,
        account,
        my_files,
        origin: connected.origin,
    })
}

/// The test folder is missing; the commands say why it matters to them.
const NO_TEST_FOLDER: &str = "/proton-drive-linux-tests does not exist. With an imported session, \
                              pdrive only writes in that folder: create it first with `pdrive \
                              mkdir /proton-drive-linux-tests`.";

#[derive(Debug, thiserror::Error)]
enum FindTestFolderError {
    #[error(transparent)]
    List(ListFolderError),
    #[error("/{TEST_FOLDER_NAME} is not a folder that pdrive can open")]
    NotAFolder,
    #[error("several entries are named /{TEST_FOLDER_NAME}; pdrive will not choose")]
    Ambiguous,
}

/// The test folder, by its exact name among the active children of the root: the one time
/// pdrive goes by name. From then on the sandbox knows it by ID and checks every write against
/// the ancestors the server reports (`pdrive_proton::sandbox`).
fn find_test_folder(remote: &Remote<'_>) -> Result<Option<ListedNode>, FindTestFolderError> {
    let children = list_folder(
        remote.client,
        &remote.account,
        &remote.my_files,
        remote.my_files.root(),
    )
    .map_err(FindTestFolderError::List)?;
    let mut named: Vec<ListedNode> = children
        .into_iter()
        .filter(|child| {
            child.node().state == NodeState::Active
                && child
                    .node()
                    .name
                    .as_ref()
                    .is_ok_and(|name| name.as_str() == TEST_FOLDER_NAME)
        })
        .collect();
    match (named.pop(), named.is_empty()) {
        (None, _) => Ok(None),
        (Some(folder), true) if folder.folder().is_some() => Ok(Some(folder)),
        (Some(_), true) => Err(FindTestFolderError::NotAFolder),
        (Some(_), false) => Err(FindTestFolderError::Ambiguous),
    }
}

/// Where a command may write and download (`DEVELOPER_GUIDE` § Tests on a real account).
enum Reach {
    /// The session of `pdrive login`: all of "My files".
    Everywhere,
    /// An imported session, the real-account tests': strictly inside the test folder, which the
    /// sandbox then knows by ID and checks every write against (`pdrive_proton::sandbox`).
    TestFolder(Box<ListedNode>),
}

#[derive(Debug, thiserror::Error)]
enum ReachError {
    #[error("{NO_TEST_FOLDER}")]
    TestFolderMissing,
    #[error(transparent)]
    Find(FindTestFolderError),
}

impl ReachError {
    /// What a command prints; `missing` says what the missing test folder stops (writing,
    /// downloading).
    fn message(&self, missing: &str) -> String {
        match self {
            Self::TestFolderMissing => format!("Error: {missing}"),
            Self::Find(FindTestFolderError::List(error)) => {
                proton_message(&ProtonFailure::List(error), None, "")
            }
            Self::Find(error) => format!("Error: {error}"),
        }
    }
}

/// The reach of `remote`'s session.
fn reach(remote: &Remote<'_>) -> Result<Reach, ReachError> {
    match remote.origin {
        Origin::Keyring => Ok(Reach::Everywhere),
        Origin::Imported => match find_test_folder(remote).map_err(ReachError::Find)? {
            Some(folder) => Ok(Reach::TestFolder(Box::new(folder))),
            None => Err(ReachError::TestFolderMissing),
        },
    }
}

/// Every write goes through the sandbox of the session's reach.
fn drive<'a>(remote: &'a Remote<'_>, reach: &Reach) -> DriveClient<'a> {
    DriveClient::new(
        remote.client,
        &remote.account,
        &remote.my_files,
        match reach {
            Reach::Everywhere => Sandbox::Unrestricted,
            Reach::TestFolder(folder) => Sandbox::TestFolder(folder.node().link_id.clone()),
        },
    )
}

#[derive(Debug, thiserror::Error)]
enum FolderAtError {
    #[error(transparent)]
    Resolve(ResolvePathError),
    #[error("{0}: its key cannot be unlocked, its content is unreadable")]
    Unreadable(DisplayPath),
    #[error("{0}: not a folder")]
    NotAFolder(DisplayPath),
}

impl FolderAtError {
    /// What a command prints.
    fn message(&self) -> String {
        match self {
            Self::Resolve(error) => proton_message(&ProtonFailure::Resolve(error), None, ""),
            Self::Unreadable(_) | Self::NotAFolder(_) => format!("Error: {self}"),
        }
    }
}

/// The folder at `path`, ready to receive nodes.
fn folder_at<'a>(
    remote: &'a Remote<'_>,
    path: &DisplayPath,
) -> Result<Resolved<'a>, FolderAtError> {
    let resolved = resolve_path(remote.client, &remote.account, &remote.my_files, path)
        .map_err(FolderAtError::Resolve)?;
    match (resolved.folder(), resolved.node().kind) {
        (Some(_), _) => Ok(resolved),
        (None, NodeKind::Folder) => Err(FolderAtError::Unreadable(path.clone())),
        (None, NodeKind::File) => Err(FolderAtError::NotAFolder(path.clone())),
    }
}

fn parse_path(text: &str, stderr: &mut impl Write) -> Result<Option<DisplayPath>, RunError> {
    match DisplayPath::parse(text) {
        Ok(path) => Ok(Some(path)),
        Err(error) => {
            writeln!(stderr, "Error: {error}").map_err(RunError::Output)?;
            Ok(None)
        }
    }
}

fn mkdir(
    session_file: Option<PathBuf>,
    path: &str,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let Some(path) = parse_path(path, stderr)? else {
        return Ok(Exit::Usage);
    };
    let Some((parent_path, last)) = path.split_last() else {
        writeln!(stderr, "Error: / already exists").map_err(RunError::Output)?;
        return Ok(Exit::Usage);
    };
    let name = match NewName::new(last.to_owned()) {
        Ok(name) => name,
        Err(error) => {
            writeln!(stderr, "Error: {error}").map_err(RunError::Output)?;
            return Ok(Exit::Usage);
        }
    };
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let created = if remote.origin == Origin::Imported
                && parent_path.is_root()
                && name.as_str() == TEST_FOLDER_NAME
            {
                // The one write outside the sandbox of an imported session: the sandbox itself.
                match find_test_folder(&remote) {
                    Ok(Some(_)) => return fail(stderr, &format!("Error: {path} already exists")),
                    Ok(None) => {
                        create_test_folder(remote.client, &remote.account, &remote.my_files)
                            .map_err(|CreateTestFolderError(error)| {
                                CreateFolderError::Create(error)
                            })
                    }
                    Err(error) => {
                        return fail(stderr, &ReachError::Find(error).message(NO_TEST_FOLDER));
                    }
                }
            } else {
                let reach = match reach(&remote) {
                    Ok(reach) => reach,
                    Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER)),
                };
                let parent = match folder_at(&remote, &parent_path) {
                    Ok(parent) => parent,
                    Err(error) => return fail(stderr, &error.message()),
                };
                let Some(folder) = parent.folder() else {
                    return fail(stderr, &format!("Error: {parent_path}: not a folder"));
                };
                drive(&remote, &reach).create_folder(folder, &name)
            };
            match created {
                Ok(_) => {
                    writeln!(stdout, "Created folder {path}").map_err(RunError::Output)?;
                    Ok(Exit::Success)
                }
                Err(CreateFolderError::Create(CreateFolderInError::AlreadyExists { .. })) => {
                    fail(stderr, &format!("Error: {path} already exists"))
                }
                Err(error) => fail(
                    stderr,
                    &proton_message(&ProtonFailure::CreateFolder(&error), Some(&path), ""),
                ),
            }
        },
    )
}

fn mv(
    session_file: Option<PathBuf>,
    source: &str,
    destination: &str,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let (Some(source), Some(destination)) = (
        parse_path(source, stderr)?,
        parse_path(destination, stderr)?,
    ) else {
        return Ok(Exit::Usage);
    };
    let Some((source_parent_path, source_name)) = source.split_last() else {
        writeln!(stderr, "Error: the root of \"My files\" cannot be moved")
            .map_err(RunError::Output)?;
        return Ok(Exit::Usage);
    };
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let reach = match reach(&remote) {
                Ok(reach) => reach,
                Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER)),
            };
            let source_parent = match folder_at(&remote, &source_parent_path) {
                Ok(parent) => parent,
                Err(error) => return fail(stderr, &error.message()),
            };
            let node = match resolve_path(remote.client, &remote.account, &remote.my_files, &source)
            {
                Ok(resolved) => resolved.node().clone(),
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            // Like mv(1): into a folder that exists, keeping the name; otherwise to the new name.
            let (target_parent, target_name, target_path) = match resolve_path(
                remote.client,
                &remote.account,
                &remote.my_files,
                &destination,
            ) {
                Ok(resolved) if resolved.folder().is_some() => {
                    let shown = if destination.is_root() {
                        format!("/{source_name}")
                    } else {
                        format!("{destination}/{source_name}")
                    };
                    (resolved, source_name.to_owned(), shown)
                }
                Ok(_) => return fail(stderr, &format!("Error: {destination} already exists")),
                Err(ResolvePathError::NotFound { .. }) => {
                    let Some((parent_path, last)) = destination.split_last() else {
                        return fail(stderr, &format!("Error: {destination}: no such folder"));
                    };
                    match folder_at(&remote, &parent_path) {
                        Ok(parent) => (parent, last.to_owned(), destination.to_string()),
                        Err(error) => return fail(stderr, &error.message()),
                    }
                }
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            let name = match NewName::new(target_name) {
                Ok(name) => name,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            let (Some(from), Some(to)) = (source_parent.folder(), target_parent.folder()) else {
                return fail(stderr, "Error: a folder on the way cannot be opened");
            };
            let drive = drive(&remote, &reach);
            let failed =
                if from.link_id() == to.link_id() {
                    if node
                        .name
                        .as_ref()
                        .is_ok_and(|current| current.as_str() == name.as_str())
                    {
                        return fail(stderr, "Error: source and destination are the same");
                    }
                    drive.rename(&node, from, &name).err().map(|error| {
                        proton_message(&ProtonFailure::Rename(&error), Some(&source), "")
                    })
                } else {
                    drive.move_node(&node, from, to, &name).err().map(|error| {
                        proton_message(&ProtonFailure::Move(&error), Some(&source), "")
                    })
                };
            match failed {
                None => {
                    writeln!(stdout, "Moved {source} to {target_path}")
                        .map_err(RunError::Output)?;
                    Ok(Exit::Success)
                }
                Some(message) => fail(stderr, &message),
            }
        },
    )
}

const NO_TEST_FOLDER_TO_READ: &str = "/proton-drive-linux-tests does not exist. With an imported \
                                      session, pdrive only downloads files from that folder.";

fn get(
    session_file: Option<PathBuf>,
    source: &str,
    destination: &Path,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let Some(source) = parse_path(source, stderr)? else {
        return Ok(Exit::Usage);
    };
    let Some((parent_path, name)) = source.split_last() else {
        writeln!(stderr, "Error: / is a folder").map_err(RunError::Output)?;
        return Ok(Exit::Usage);
    };
    // Like cp(1): into a folder that exists, under the file's own name.
    let target = if destination.is_dir() {
        destination.join(name)
    } else {
        destination.to_path_buf()
    };
    // Checked again, atomically, when the download takes its name; this only spares a useless
    // download.
    if target.symlink_metadata().is_ok() {
        return fail(
            stderr,
            &format!("Error: {} already exists", target.display()),
        );
    }
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let reach = match reach(&remote) {
                Ok(reach) => reach,
                Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER_TO_READ)),
            };
            let parent = match folder_at(&remote, &parent_path) {
                Ok(parent) => parent,
                Err(error) => return fail(stderr, &error.message()),
            };
            let file = match resolve_path(remote.client, &remote.account, &remote.my_files, &source)
            {
                Ok(resolved) if resolved.node().kind == NodeKind::Folder => {
                    return fail(stderr, &format!("Error: {source} is a folder"));
                }
                Ok(resolved) => resolved.node().clone(),
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            let Some(folder) = parent.folder() else {
                return fail(stderr, &format!("Error: {parent_path}: not a folder"));
            };
            let mut part = match PartFile::create(&target) {
                Ok(part) => part,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            let report = match drive(&remote, &reach).download(&file, folder, part.writer()) {
                Ok(report) => report,
                Err(error) => {
                    part.discard();
                    return fail(
                        stderr,
                        &proton_message(
                            &ProtonFailure::Download(&error),
                            Some(&source),
                            "; nothing was written",
                        ),
                    );
                }
            };
            let durability = match part.publish() {
                Ok(durability) => durability,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            writeln!(
                stdout,
                "Downloaded {source} to {} ({})",
                target.display(),
                format_bytes(report.size.get())
            )
            .map_err(RunError::Output)?;
            if let Durability::Unconfirmed { reason } = durability {
                writeln!(
                    stderr,
                    "Warning: the disk did not confirm the download ({reason}); a power cut now \
                     could undo it"
                )
                .map_err(RunError::Output)?;
            }
            if report.declared_size != DeclaredCheck::Matched
                || report.declared_sha1 != DeclaredCheck::Matched
            {
                writeln!(
                    stderr,
                    "Warning: Proton has no size or SHA-1 for this file; it was checked against \
                     its signed block list only"
                )
                .map_err(RunError::Output)?;
            }
            Ok(Exit::Success)
        },
    )
}

const NO_TEST_FOLDER_TO_WRITE: &str = "/proton-drive-linux-tests does not exist. With an \
                                       imported session, pdrive only uploads into that folder: \
                                       create it first with `pdrive mkdir \
                                       /proton-drive-linux-tests`.";

/// What says that a local file changed: if any of it differs after an upload, what was read may
/// mix two versions (a torn read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    size: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

fn file_identity(metadata: &std::fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt as _;
    FileIdentity {
        size: metadata.len(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
        changed_seconds: metadata.ctime(),
        changed_nanoseconds: metadata.ctime_nsec(),
    }
}

/// What `put` does when the destination is an existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Existing {
    /// Like cp(1) with `-n`: the default, nothing is overwritten by surprise.
    Refuse,
    /// `--replace`: a new version, on top of the one seen just now.
    Replace,
}

fn put(
    session_file: Option<PathBuf>,
    existing: Existing,
    source: &Path,
    destination: &str,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    use std::os::unix::fs::MetadataExt as _;
    let Some(destination) = parse_path(destination, stderr)? else {
        return Ok(Exit::Usage);
    };
    let Some(local_name) = source.file_name().and_then(|name| name.to_str()) else {
        return fail(
            stderr,
            &format!(
                "Error: {}: pdrive only uploads files whose name is UTF-8",
                source.display()
            ),
        );
    };
    // Read from the descriptor opened here, whatever happens to the path meanwhile.
    let mut file = match std::fs::File::open(source) {
        Ok(file) => file,
        Err(error) => return fail(stderr, &format!("Error: {}: {error}", source.display())),
    };
    let before = match file.metadata() {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return fail(
                stderr,
                &format!("Error: {} is not a regular file", source.display()),
            );
        }
        Err(error) => return fail(stderr, &format!("Error: {}: {error}", source.display())),
    };
    let modification_time = u32::try_from(before.mtime_nsec())
        .ok()
        .and_then(|nanoseconds| ModificationTime::from_unix(before.mtime(), nanoseconds));
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let reach = match reach(&remote) {
                Ok(reach) => reach,
                Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER_TO_WRITE)),
            };
            // Like cp(1): into a folder that exists, under the file's own name; otherwise to that
            // name.
            let (parent_path, name, listed) = match resolve_path(
                remote.client,
                &remote.account,
                &remote.my_files,
                &destination,
            ) {
                Ok(resolved) if resolved.folder().is_some() => {
                    (destination.clone(), local_name.to_owned(), None)
                }
                Ok(resolved) => match destination.split_last() {
                    Some((parent_path, last)) => {
                        (parent_path, last.to_owned(), Some(resolved.node().clone()))
                    }
                    None => return fail(stderr, &format!("Error: {destination} already exists")),
                },
                Err(ResolvePathError::NotFound { .. }) => match destination.split_last() {
                    Some((parent_path, last)) => (parent_path, last.to_owned(), None),
                    None => {
                        return fail(stderr, &format!("Error: {destination}: no such folder"));
                    }
                },
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            let target = if parent_path.is_root() {
                format!("/{name}")
            } else {
                format!("{parent_path}/{name}")
            };
            let already_exists = format!(
                "Error: {target} already exists (pass --replace to upload a new version of a file)"
            );
            if listed.is_some() && existing == Existing::Refuse {
                return fail(stderr, &already_exists);
            }
            let parent = match folder_at(&remote, &parent_path) {
                Ok(parent) => parent,
                Err(error) => return fail(stderr, &error.message()),
            };
            let Some(folder) = parent.folder() else {
                return fail(stderr, "Error: the destination folder cannot be opened");
            };
            let name = match NewName::new(name) {
                Ok(name) => name,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            let drive = drive(&remote, &reach);
            let size = ByteCount::new(before.len());
            let uploaded_size = 'upload: {
                // As for a new name, the server's refusal says the name is taken, like the SDKs:
                // no lookup first.
                let present = match listed {
                    Some(node) => node,
                    None => {
                        match drive.upload_new(folder, &name, &mut file, size, modification_time) {
                            Ok(uploaded) => break 'upload uploaded.size,
                            Err(UploadError::AlreadyExists {
                                conflict: Some(conflict),
                            }) if existing == Existing::Replace => {
                                match list_folder(
                                    remote.client,
                                    &remote.account,
                                    &remote.my_files,
                                    folder,
                                ) {
                                    Ok(children) => match children
                                        .into_iter()
                                        .map(ListedNode::into_node)
                                        .find(|child| child.link_id == conflict)
                                    {
                                        Some(node) => node,
                                        None => return fail(stderr, &already_exists),
                                    },
                                    Err(error) => {
                                        return fail(
                                            stderr,
                                            &proton_message(&ProtonFailure::List(&error), None, ""),
                                        );
                                    }
                                }
                            }
                            Err(UploadError::AlreadyExists { .. }) => {
                                return fail(stderr, &already_exists);
                            }
                            Err(error) => {
                                return fail(
                                    stderr,
                                    &proton_message(
                                        &ProtonFailure::Upload(&error),
                                        Some(&target),
                                        "",
                                    ),
                                );
                            }
                        }
                    }
                };
                let revision = match (&present.kind, &present.state, &present.revision) {
                    (NodeKind::File, NodeState::Active, Some(revision)) => revision.clone(),
                    (NodeKind::Folder, ..) => {
                        return fail(
                            stderr,
                            &format!("Error: {target} is a folder; only a file can be replaced"),
                        );
                    }
                    _ => {
                        return fail(
                            stderr,
                            &format!("Error: {target} has no committed content to replace"),
                        );
                    }
                };
                // A refused draft read nothing; start from the first byte whatever happened.
                if let Err(error) = std::io::Seek::rewind(&mut file) {
                    return fail(stderr, &format!("Error: {}: {error}", source.display()));
                }
                match drive.upload_revision(
                    &present,
                    folder,
                    &revision,
                    &mut file,
                    size,
                    modification_time,
                ) {
                    Ok(uploaded) => uploaded.size,
                    Err(error) => {
                        return fail(
                            stderr,
                            &proton_message(&ProtonFailure::Revision(&error), Some(&target), ""),
                        );
                    }
                }
            };
            writeln!(
                stdout,
                "Uploaded {} to {target} ({})",
                source.display(),
                format_bytes(uploaded_size.get())
            )
            .map_err(RunError::Output)?;
            let changed = file.metadata().map_or(true, |after| {
                file_identity(&after) != file_identity(&before)
            });
            if changed {
                writeln!(
                    stderr,
                    "Warning: {} changed while it was uploaded; the copy in Proton Drive may mix \
                     its old and new content",
                    source.display()
                )
                .map_err(RunError::Output)?;
            }
            Ok(Exit::Success)
        },
    )
}

fn rm(
    session_file: Option<PathBuf>,
    paths: &[String],
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let mut parsed = Vec::with_capacity(paths.len());
    for path in paths {
        match parse_path(path, stderr)? {
            Some(path) if path.is_root() => {
                writeln!(stderr, "Error: the root of \"My files\" cannot be trashed")
                    .map_err(RunError::Output)?;
                return Ok(Exit::Usage);
            }
            Some(path) => parsed.push(path),
            None => return Ok(Exit::Usage),
        }
    }
    if parsed.len() > MAX_NODES_PER_BATCH {
        writeln!(
            stderr,
            "Error: at most {MAX_NODES_PER_BATCH} paths at a time"
        )
        .map_err(RunError::Output)?;
        return Ok(Exit::Usage);
    }
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let reach = match reach(&remote) {
                Ok(reach) => reach,
                Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER)),
            };
            // Every path is found before anything is trashed: one that is missing stops them all.
            let mut nodes: Vec<(DisplayPath, RemoteNode)> = Vec::with_capacity(parsed.len());
            for path in parsed {
                match resolve_path(remote.client, &remote.account, &remote.my_files, &path) {
                    Ok(resolved) => {
                        let node = resolved.node().clone();
                        nodes.push((path, node));
                    }
                    Err(error) => {
                        return fail(
                            stderr,
                            &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                        );
                    }
                }
            }
            let targets: Vec<&RemoteNode> = nodes.iter().map(|(_, node)| node).collect();
            let outcomes = match drive(&remote, &reach).trash(&targets) {
                Ok(outcomes) => outcomes,
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Trash(&error), None, ""),
                    );
                }
            };
            let mut exit = Exit::Success;
            for ((path, _), (_, outcome)) in nodes.iter().zip(&outcomes) {
                match outcome {
                    BatchOutcome::Done => {
                        writeln!(stdout, "Moved to trash: {path}").map_err(RunError::Output)?;
                    }
                    other => {
                        exit = Exit::Failure;
                        let reason = match other {
                            BatchOutcome::Vanished => "it no longer exists".to_owned(),
                            BatchOutcome::Changed => {
                                "it changed meanwhile; nothing done".to_owned()
                            }
                            BatchOutcome::Refused(failure) => format!("Proton refused: {failure}"),
                            BatchOutcome::Done | BatchOutcome::Unknown => {
                                "no answer for it; check with `pdrive ls`".to_owned()
                            }
                        };
                        writeln!(stderr, "Error: {path}: {reason}").map_err(RunError::Output)?;
                    }
                }
            }
            Ok(exit)
        },
    )
}

// =============================================================================================
// `pdrive init` and `pdrive sync --once`
// =============================================================================================

/// The machine's name in conflict copies: the host name, made fit for a file name.
fn device_name(hostname: &str) -> DeviceName {
    let cleaned: String = hostname
        .trim()
        .chars()
        .map(|character| {
            if character == '/' || character.is_control() {
                '-'
            } else {
                character
            }
        })
        .collect();
    let limit = pdrive_engine::conflict_name::MAX_DEVICE_NAME_BYTES;
    let end = (0..=limit.min(cleaned.len()))
        .rev()
        .find(|&index| cleaned.is_char_boundary(index))
        .unwrap_or(0);
    let cut = cleaned.get(..end).unwrap_or("").trim_end();
    DeviceName::new(cut.to_owned())
        .or_else(|_| DeviceName::new("linux".to_owned()))
        .unwrap_or_else(|_| fallback_device())
}

#[expect(
    clippy::expect_used,
    reason = "`linux` is 5 bytes of letters: neither empty, nor over 64 bytes, nor holding `/` or \
              a control character, the only refusals of DeviceName::new"
)]
fn fallback_device() -> DeviceName {
    DeviceName::new("linux".to_owned()).expect("a valid device name")
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct StateFolderError(#[from] NoStateDirectory);

/// The state folder of this user, from the environment.
fn state_folder(environment: &Environment) -> Result<PathBuf, StateFolderError> {
    Ok(state::state_directory(
        environment.state_home.as_deref(),
        environment.home.as_deref(),
    )?)
}

#[derive(Debug, thiserror::Error)]
enum OpenStateDbError {
    #[error(transparent)]
    Folder(StateFolderError),
    #[error(transparent)]
    Open(OpenStateError),
}

/// The state database; its errors say what to do (another pdrive running, `pdrive reset`).
fn open_state(environment: &Environment) -> Result<StateDb, OpenStateDbError> {
    let folder = state_folder(environment).map_err(OpenStateDbError::Folder)?;
    StateDb::open(&folder).map_err(OpenStateDbError::Open)
}

/// The machine's time zone, from its zone file; UTC when it cannot be read or understood (only
/// the hour of the names is then off).
fn system_zone() -> local_time::Zone {
    std::fs::read(local_time::SYSTEM_ZONE_FILE)
        .ok()
        .and_then(|bytes| local_time::Zone::from_tzif(&bytes))
        .unwrap_or_else(local_time::Zone::utc)
}

/// Seconds since the epoch, by the machine's clock (0 before 1970, the largest after 2^63 s).
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The process's peak memory now (`/proc/self/status`); `None` when it cannot be read.
fn peak_now() -> Option<PeakResident> {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| peak_resident(&status))
}

/// What `pdrive reset` says once done.
const RESET_DONE: &str = "pdrive forgot what was synced: the next sync merges both sides (nothing \
                          is deleted; files that differ on the two sides are kept as conflicted \
                          copies).";

#[derive(Debug, thiserror::Error)]
enum ResetStateError {
    #[error("{}: {source} (the synced folder must be there)", .root.display())]
    Identity {
        root: PathBuf,
        #[source]
        source: local::scan::RootIdentityError,
    },
    #[error("{}: {source}", .root.display())]
    Marker {
        root: PathBuf,
        #[source]
        source: local::scan::RootMarkerError,
    },
    #[error(transparent)]
    CreateMarker(local::scan::CreateRootMarkerError),
    #[error(transparent)]
    Begin(BeginError),
    #[error(transparent)]
    Forget(ForgetSyncError),
    #[error(transparent)]
    Save(SaveSettingsError),
    #[error(transparent)]
    Commit(CommitError),
}

/// `pdrive reset` on an open database: the synced state forgotten (`DEVELOPER_GUIDE` § First sync
/// and `reset`), and the folder found at the synced path recorded again as the synced folder
/// (its identity, its marker, written if it has none), so that the root guards of a replaced
/// folder are lifted too. Returns the new settings. The remote folder stays the one recorded: a remote root that changed is
/// not reset's to resolve.
fn reset_state(db: &mut StateDb, settings: &Settings) -> Result<Settings, ResetStateError> {
    let root = &settings.local_root;
    let identity =
        local::scan::root_identity(root).map_err(|source| ResetStateError::Identity {
            root: root.clone(),
            source,
        })?;
    let marker = match local::scan::root_marker(root) {
        Ok(Some(marker)) => marker,
        Ok(None) => local::scan::create_root_marker(root).map_err(ResetStateError::CreateMarker)?,
        Err(source) => {
            return Err(ResetStateError::Marker {
                root: root.clone(),
                source,
            });
        }
    };
    let settings = Settings {
        local_root_record: LocalRootRecord { identity, marker },
        ..settings.clone()
    };
    let transaction = db.begin().map_err(ResetStateError::Begin)?;
    transaction.forget_sync().map_err(ResetStateError::Forget)?;
    transaction
        .save_settings(&settings)
        .map_err(ResetStateError::Save)?;
    transaction.commit().map_err(ResetStateError::Commit)?;
    Ok(settings)
}

/// What stopped the sync and what the user can do about it, without the `Error: ` the command
/// line puts before it (the daemon's status has none).
fn root_problem(problem: RootProblem, settings: &Settings) -> String {
    let local = settings.local_root.display();
    let remote = &settings.remote_display_path;
    let hint = match problem {
        RootProblem::LocalRootMissing => format!("is {local} on a disk that is not mounted?"),
        RootProblem::LocalRootReplaced
        | RootProblem::LocalMarkerMissing
        | RootProblem::LocalMarkerDifferent => {
            format!("{local} is not the folder that was set up")
        }
        RootProblem::LocalRootEmptied => {
            format!("is {local} on a disk that is not mounted? nothing was deleted")
        }
        RootProblem::RemoteRootChanged
        | RootProblem::RemoteVolumeChanged
        | RootProblem::RemoteRootOutsideMyFiles
        | RootProblem::RemoteRootMissing => {
            format!(
                "was {remote} moved or renamed in Proton Drive? After a password reset, Proton \
                 Drive starts again from a new, empty root: recover your previous keys in \
                 Proton's web settings and restore your files, then run `pdrive reset`"
            )
        }
        RootProblem::RemoteRootTrashed => format!("restore {remote} from Proton Drive's trash"),
    };
    format!("{problem}; nothing was done ({hint})")
}

fn init(
    session_file: Option<PathBuf>,
    local: &Path,
    remote_path: &str,
    stats: Stats,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let started = std::time::Instant::now();
    let Some(remote_path) = parse_path(remote_path, stderr)? else {
        return Ok(Exit::Usage);
    };
    let local = match std::path::absolute(local) {
        Ok(local) => local,
        Err(error) => return fail(stderr, &format!("Error: {}: {error}", local.display())),
    };
    let mut db = match open_state(environment) {
        Ok(db) => db,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    match db.load_settings() {
        Ok(None) => {}
        Ok(Some(settings)) => {
            return fail(
                stderr,
                &format!(
                    "Error: pdrive is already set up: it syncs {} with {}",
                    settings.local_root.display(),
                    settings.remote_display_path
                ),
            );
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            // An imported session only ever writes in the test folder: it only syncs below it.
            if remote.origin == Origin::Imported
                && remote_path.segments().first().map(String::as_str) != Some(TEST_FOLDER_NAME)
            {
                writeln!(
                    stderr,
                    "Error: with an imported session, pdrive only syncs /{TEST_FOLDER_NAME} or a \
                     folder inside it"
                )
                .map_err(RunError::Output)?;
                return Ok(Exit::Usage);
            }
            if let Err(error) = reach(&remote) {
                return fail(stderr, &error.message(NO_TEST_FOLDER));
            }
            let folder = match folder_at(&remote, &remote_path) {
                Ok(folder) => folder,
                Err(error) => return fail(stderr, &error.message()),
            };
            if let Err(error) = std::fs::create_dir_all(&local) {
                return fail(stderr, &format!("Error: {}: {error}", local.display()));
            }
            // Read before the marker is written: a marker left by a failed `init` would refuse
            // the next one.
            let identity = match local::scan::root_identity(&local) {
                Ok(identity) => identity,
                Err(error) => {
                    return fail(stderr, &format!("Error: {}: {error}", local.display()));
                }
            };
            let marker = match local::scan::create_root_marker(&local) {
                Ok(marker) => marker,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            // A host name that cannot be read is no reason to refuse: the device is then named
            // `linux` in the names of conflict copies (`device_name`).
            let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
            let settings = Settings {
                local_root: local.clone(),
                local_root_record: LocalRootRecord { identity, marker },
                remote_root: RemoteRootRecord {
                    volume: pdrive_engine::VolumeId(remote.my_files.volume().as_str().to_owned()),
                    link: pdrive_engine::LinkId(folder.node().link_id.as_str().into()),
                },
                share: remote.my_files.share().clone(),
                remote_display_path: remote_path.clone(),
                device: device_name(&hostname),
            };
            if let Err(error) = record_settings(&mut db, &settings) {
                return fail(
                    stderr,
                    &format!(
                        "Error: {error}; remove {}/.pdrive/root-id before trying again",
                        local.display()
                    ),
                );
            }
            writeln!(
                stdout,
                "pdrive will sync {} with {remote_path} in Proton Drive.\nRun `pdrive sync \
                 --once` to sync now.",
                local.display()
            )
            .map_err(RunError::Output)?;
            if stats == Stats::Print {
                let line = stats_line(
                    remote.client.api().traffic(),
                    remote::proton::EventsRead::default(),
                    remote.client.refreshes(),
                    std::time::Duration::ZERO,
                    started.elapsed(),
                    peak_now(),
                );
                writeln!(stderr, "{line}").map_err(RunError::Output)?;
            }
            Ok(Exit::Success)
        },
    )
}

#[derive(Debug, thiserror::Error)]
enum RecordSettingsError {
    #[error(transparent)]
    Begin(BeginError),
    #[error(transparent)]
    Save(SaveSettingsError),
    #[error(transparent)]
    Commit(CommitError),
}

/// `pdrive init`'s settings, in one transaction.
fn record_settings(db: &mut StateDb, settings: &Settings) -> Result<(), RecordSettingsError> {
    let transaction = db.begin().map_err(RecordSettingsError::Begin)?;
    transaction
        .save_settings(settings)
        .map_err(RecordSettingsError::Save)?;
    transaction.commit().map_err(RecordSettingsError::Commit)
}

/// Whether `sync`, `init` or the daemon tell what they cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stats {
    Print,
    Quiet,
}

/// The machine's clock, read in its own time zone.
struct SystemClock {
    zone: local_time::Zone,
    /// Slept in [`Clock::wait_until`]: for reads by ID to catch up with the events.
    waited: std::time::Duration,
}

#[expect(
    clippy::expect_used,
    reason = "1970-01-01 00:00:00 is within the years 1 to 9999 with a valid month, day and time, \
              the only refusals of ConflictTime::new"
)]
fn epoch() -> ConflictTime {
    ConflictTime::new(1970, 1, 1, 0, 0, 0).expect("a valid date")
}

impl Clock for SystemClock {
    fn now(&mut self) -> Now {
        let unix = unix_now();
        Now {
            unix: UnixSeconds(unix),
            local: self.zone.local_time(unix).unwrap_or_else(epoch),
        }
    }

    fn wait_until(&mut self, at: UnixSeconds) {
        let now = self.now().unix;
        // Bounded: the refresh only waits for a read delay of a few seconds.
        let seconds = at.0.saturating_sub(now.0).clamp(0, 60);
        let wait = std::time::Duration::from_secs(seconds.unsigned_abs());
        std::thread::sleep(wait);
        self.waited += wait;
    }
}

/// Why `pdrive sync --once` did not go through, shown by [`sync`].
enum Failed {
    Recover(RecoverError),
    Sync(SyncError),
}

fn sync(
    session_file: Option<PathBuf>,
    deletions: DeletionAllowance,
    stats: Stats,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let started = std::time::Instant::now();
    let mut db = match open_state(environment) {
        Ok(db) => db,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let settings = match db.load_settings() {
        Ok(Some(settings)) => settings,
        Ok(None) => {
            return fail(
                stderr,
                "Not set up: run `pdrive init --local <FOLDER> --remote <PATH>` first.",
            );
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let data_home = match local::trash::data_home(
        environment.data_home.as_deref(),
        environment.home.as_deref(),
    ) {
        Ok(data_home) => data_home,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let stopped = |problem: RootProblem| format!("Error: {}", root_problem(problem, &settings));
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| {
            let remote = match open_remote(connected) {
                Ok(remote) => remote,
                Err(error) => return fail(stderr, &error.message()),
            };
            let reach = match reach(&remote) {
                Ok(reach) => reach,
                Err(error) => return fail(stderr, &error.message(NO_TEST_FOLDER)),
            };
            let root = match resolve_path(
                remote.client,
                &remote.account,
                &remote.my_files,
                &settings.remote_display_path,
            ) {
                Ok(root) if root.folder().is_some() => root,
                Ok(_)
                | Err(ResolvePathError::NotFound { .. } | ResolvePathError::NotAFolder { .. }) => {
                    return fail(stderr, &stopped(RootProblem::RemoteRootMissing));
                }
                Err(error) => {
                    return fail(
                        stderr,
                        &proton_message(&ProtonFailure::Resolve(&error), None, ""),
                    );
                }
            };
            if root.node().link_id.as_str() != &*settings.remote_root.link.0 {
                return fail(stderr, &stopped(RootProblem::RemoteRootChanged));
            }
            let mut local = match DiskFs::open(&settings.local_root, &data_home) {
                Ok(local) => local,
                Err(OpenDiskFsError::Root { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    return fail(stderr, &stopped(RootProblem::LocalRootMissing));
                }
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            let mut drive = remote::proton::ProtonDrive::new(
                remote.client,
                &remote.account,
                &remote.my_files,
                drive(&remote, &reach),
                root,
            );
            let mut clock = SystemClock {
                zone: system_zone(),
                waited: std::time::Duration::ZERO,
            };
            // Lines are written as the sync goes; a write error is kept for the end, so that the
            // sync itself is never cut halfway by a closed terminal.
            let mut output: Result<(), std::io::Error> = Ok(());
            let mut problems = 0_usize;
            let mut report = |report: Report| {
                let written = match report {
                    Report::Done(effect) => writeln!(stdout, "{effect}"),
                    Report::Problem(problem) => {
                        problems += 1;
                        writeln!(stderr, "{}: {problem}", problem.label())
                    }
                    Report::Pending(_) => Ok(()),
                };
                if output.is_ok() {
                    output = written;
                }
            };
            let now = clock.now();
            let outcome = sync::recover(&mut db, &mut local, now, &mut report)
                .map_err(Failed::Recover)
                .and_then(|recovery| {
                    sync::sync_once(
                        &mut db,
                        &settings,
                        &mut local,
                        &mut drive,
                        SyncOptions::once(deletions),
                        &recovery,
                        &mut clock,
                        &mut Uninterrupted,
                        &mut report,
                    )
                    .map_err(Failed::Sync)
                });
            output.map_err(RunError::Output)?;
            let exit = match outcome {
                Ok(Outcome::UpToDate) => {
                    writeln!(stdout, "Up to date").map_err(RunError::Output)?;
                    Exit::Success
                }
                Ok(Outcome::Incomplete) => fail(
                    stderr,
                    &format!(
                        "Synced, except what is listed above ({})",
                        plural(problems, "problem")
                    ),
                )?,
                Ok(Outcome::WaitingForConfirmation(mass)) => fail(
                    stderr,
                    &format!(
                        "Waiting: {} need confirmation, nothing was deleted (run `pdrive sync \
                         --once --allow-deletions` to move them to the trash)",
                        plural(mass.local + mass.remote, "deletion")
                    ),
                )?,
                Ok(Outcome::Stopped(problem)) => fail(stderr, &stopped(problem))?,
                Err(Failed::Sync(SyncError::SignedOut)) => fail(stderr, SIGNED_OUT)?,
                Err(Failed::Sync(error)) => fail(stderr, &format!("Error: {error}"))?,
                Err(Failed::Recover(error)) => fail(stderr, &format!("Error: {error}"))?,
            };
            if stats == Stats::Print {
                // Read last: the high-water mark of the whole run, scan and transfers included.
                let line = stats_line(
                    remote.client.api().traffic(),
                    drive.events_read(),
                    remote.client.refreshes(),
                    clock.waited,
                    started.elapsed(),
                    peak_now(),
                );
                writeln!(stderr, "{line}").map_err(RunError::Output)?;
            }
            Ok(exit)
        },
    )
}

/// The most memory the process has held at once, as the kernel counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeakResident {
    kib: u64,
}

/// `VmHWM` of a `/proc/<pid>/status` (`VmHWM:   12345 kB`); `None` if absent or unreadable.
fn peak_resident(status: &str) -> Option<PeakResident> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix("kB"))
        .and_then(|kib| kib.trim().parse().ok())
        .map(|kib| PeakResident { kib })
}

/// The last line of `pdrive sync --once --stats`. Only counts and durations: nothing of the
/// session, of the account or of the files.
fn stats_line(
    traffic: pdrive_proton::api::Traffic,
    events: remote::proton::EventsRead,
    session_refreshes: u32,
    waited_for_reads: std::time::Duration,
    elapsed: std::time::Duration,
    peak: Option<PeakResident>,
) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a size shown in MiB with one decimal"
    )]
    let peak = peak.map_or_else(
        || "peak memory unknown".to_owned(),
        |peak| format!("peak memory {:.1} MiB", peak.kib as f64 / 1024.0),
    );
    format!(
        "Stats: {} to Proton ({} retried), {}, {} in {} ({} resynced), {}, {:.1} s waiting \
         for reads to catch up, {:.1} s paced, {:.1} s in all, {peak}",
        plural(usize_of(traffic.api_requests), "request"),
        traffic.retries,
        plural(usize_of(traffic.block_transfers), "block transfer"),
        plural(usize_of(events.events), "event"),
        plural(usize_of(events.pages), "page"),
        events.resyncs,
        match session_refreshes {
            1 => "1 session refresh".to_owned(),
            count => format!("{count} session refreshes"),
        },
        waited_for_reads.as_secs_f64(),
        traffic.paced.as_secs_f64(),
        elapsed.as_secs_f64()
    )
}

fn usize_of(count: u64) -> usize {
    usize::try_from(count).unwrap_or(usize::MAX)
}

/// What `pdrive ls` prints: one line per entry, and the problems to report.
#[derive(Debug, Default, PartialEq, Eq)]
struct Listing {
    lines: Vec<String>,
    warnings: Vec<String>,
}

const UNREADABLE_NAME: &str = "<name cannot be decrypted>";

/// Sorted by name (byte order, like `LC_ALL=C ls`), unreadable names last. Folders end with
/// `/`. Trashed nodes and drafts are not in the folder for the user: shown only with `--long`.
fn render_listing(mut entries: Vec<RemoteNode>, format: ListingFormat) -> Listing {
    let long = format == ListingFormat::Long;
    entries.sort_by(|left, right| match (&left.name, &right.name) {
        (Ok(left), Ok(right)) => left.cmp(right),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => left.link_id.cmp(&right.link_id),
    });
    let mut listing = Listing::default();
    let mut rows: Vec<[String; 7]> = Vec::new();
    for node in &entries {
        if !long && node.state != NodeState::Active {
            continue;
        }
        let mut name = match &node.name {
            Ok(name) => name.as_str().to_owned(),
            Err(_) => UNREADABLE_NAME.to_owned(),
        };
        if node.kind == NodeKind::Folder {
            name.push('/');
        }
        match node.state {
            NodeState::Active => {}
            NodeState::Trashed => name.push_str("  (trashed)"),
            NodeState::Draft => name.push_str("  (draft: upload not finished)"),
        }
        let shown = || match &node.name {
            Ok(name) => format!("{name:?}"),
            Err(_) => format!("entry {}", node.link_id),
        };
        if let Err(error) = &node.name {
            listing
                .warnings
                .push(format!("entry {}: {error}", node.link_id));
        }
        if let Err(error) = &node.node_key {
            listing.warnings.push(format!("{}: {error}", shown()));
        }
        if let KeyChain::Broken(link) = &node.chain
            && link.node.as_ref() == Some(&node.link_id)
        {
            listing.warnings.push(format!(
                "{}: not authenticated, pdrive writes nothing in or under it: {link}",
                shown()
            ));
        }
        if let Err(error) = &node.attributes {
            listing.warnings.push(format!(
                "{}: its attributes are unreadable: {error}",
                shown()
            ));
        }
        if !long {
            listing.lines.push(name);
            continue;
        }
        let attributes = node.attributes.as_ref().ok();
        let size = match (node.kind, attributes.and_then(|attributes| attributes.size)) {
            (NodeKind::Folder, _) => "-".to_owned(),
            (NodeKind::File, Some(size)) => size.get().to_string(),
            (NodeKind::File, None) => "?".to_owned(),
        };
        let modified = attributes
            .and_then(|attributes| attributes.modification_time)
            .map_or_else(
                || "-".to_owned(),
                |time| {
                    let (year, month, day, hour, minute, _) = time.utc();
                    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
                },
            );
        let sha1 = attributes
            .and_then(|attributes| attributes.sha1)
            .map_or_else(|| "-".to_owned(), |sha1| sha1.to_string());
        let revision = node
            .revision
            .as_ref()
            .map_or_else(|| "-".to_owned(), |revision| revision.as_str().to_owned());
        let fault_text = |fault: &SignatureFault| match fault {
            SignatureFault::Missing => "not signed",
            SignatureFault::Invalid => "invalid",
            SignatureFault::UnknownSigner { .. } => "unknown signer",
            SignatureFault::RetiredKey => "retired key",
            SignatureFault::CompromisedKey => "compromised key",
            SignatureFault::NotByNodeKey => "not by node key",
            SignatureFault::AddressKeyNotNodeKey => "address key, not node key",
            SignatureFault::UnexpectedContent => "misplaced signature",
            SignatureFault::NotChecked => "unchecked",
        };
        let signature = match (&node.chain, node.signatures.first_problem()) {
            (KeyChain::Broken(link), _) if link.node.as_ref() == Some(&node.link_id) => {
                format!("key {}", fault_text(&link.fault))
            }
            (KeyChain::Broken(_), _) => "chain broken above".to_owned(),
            (KeyChain::Authenticated, Some((SignedPart::HashKey, _))) => {
                node.hash_key_fault.as_ref().map_or_else(
                    || "valid".to_owned(),
                    |fault| format!("hash key {}", fault_text(fault)),
                )
            }
            (KeyChain::Authenticated, None) => "valid".to_owned(),
            (KeyChain::Authenticated, Some((part, result))) => {
                let part = match part {
                    SignedPart::NodeKey => "key",
                    SignedPart::Name => "name",
                    SignedPart::HashKey => "hash key",
                    SignedPart::Attributes => "attributes",
                };
                let result = match result {
                    VerificationResult::Valid => "valid",
                    VerificationResult::Invalid => "invalid",
                    VerificationResult::NotSigned => "not signed",
                    VerificationResult::NoKey => "unknown signer",
                    VerificationResult::UnexpectedContent => "misplaced signature",
                };
                format!("{part} {result}")
            }
        };
        let kind = match node.kind {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
        };
        rows.push([
            kind.to_owned(),
            size,
            modified,
            sha1,
            revision,
            signature,
            name,
        ]);
    }
    if long {
        let header = [
            "TYPE",
            "SIZE",
            "MODIFIED (UTC)",
            "SHA-1",
            "REVISION",
            "SIGNATURE",
            "NAME",
        ]
        .map(str::to_owned);
        let mut widths = header.clone().map(|cell| cell.chars().count());
        for row in &rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
        }
        for row in std::iter::once(&header).chain(&rows) {
            let mut line = String::new();
            for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
                let padding = width.saturating_sub(cell.chars().count());
                if index == 1 {
                    // Sizes align to the right, like ls -l.
                    line.push_str(&" ".repeat(padding));
                    line.push_str(cell);
                } else if index + 1 == row.len() {
                    line.push_str(cell);
                } else {
                    line.push_str(cell);
                    line.push_str(&" ".repeat(padding));
                }
                if index + 1 < row.len() {
                    line.push_str("  ");
                }
            }
            listing.lines.push(line);
        }
    }
    listing
}

fn whoami(
    session_file: Option<PathBuf>,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    with_session(
        session_file,
        environment,
        stdout,
        stderr,
        |connected, stdout, stderr| account_summary(&connected.client, stdout, stderr),
    )
}

/// What `pdrive whoami` prints of the account of `client`.
fn account_summary(
    client: &AuthenticatedClient,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let user = match fetch_user_info(client) {
        Ok(user) => user,
        Err(FetchUserInfoError::Request(RequestError::SessionExpired)) => {
            return fail(stderr, SIGNED_OUT);
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    writeln!(stdout, "Logged in as {}", user.name.as_str()).map_err(RunError::Output)?;
    writeln!(
        stdout,
        "Used {} of {}",
        format_bytes(user.used_space.get()),
        format_bytes(user.max_space.get())
    )
    .map_err(RunError::Output)?;
    let keys = match unlock_account_keys(client, &user.keys) {
        Ok(keys) => keys,
        Err(error) => return fail(stderr, &unlock_error_message(&error)),
    };
    writeln!(
        stdout,
        "Keys unlocked: {}, {}",
        plural(keys.user_keys().len(), "user key"),
        plural(keys.address_key_count(), "address key")
    )
    .map_err(RunError::Output)?;
    match keys.primary_address() {
        Some(address) if address.primary_key().is_some() => {
            writeln!(stdout, "Signing address: {}", address.email().as_str())
        }
        Some(address) => writeln!(
            stdout,
            "Signing address: none (the primary key of {} could not be unlocked)",
            address.email().as_str()
        ),
        None => writeln!(stdout, "Signing address: none (no enabled address)"),
    }
    .map_err(RunError::Output)?;
    if !keys.failures().is_empty() {
        writeln!(
            stderr,
            "Warning: {} could not be unlocked; what they protect is unreadable:",
            plural(keys.failures().len(), "key")
        )
        .map_err(RunError::Output)?;
        for failure in keys.failures() {
            match failure {
                KeyUnlockFailure::UserKey { key_id, error } => {
                    writeln!(stderr, "  user key {}: {error}", key_id.as_str())
                }
                KeyUnlockFailure::AddressKey {
                    address_id,
                    key_id,
                    error,
                } => {
                    let email = keys
                        .addresses()
                        .iter()
                        .find(|address| address.id() == address_id)
                        .map_or(address_id.as_str(), |address| address.email().as_str());
                    writeln!(
                        stderr,
                        "  address key {} of {email}: {error}",
                        key_id.as_str()
                    )
                }
            }
            .map_err(RunError::Output)?;
        }
    }
    Ok(Exit::Success)
}

/// `1 user key`, `2 user keys`.
fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Binary units, one decimal, like `1.5 GiB`; whole numbers without the decimal.
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let value = u128::from(bytes);
    let mut unit_size: u128 = 1024;
    let mut chosen = ("KiB", 0);
    for unit in UNITS {
        // Tenths, rounded half up, in integers: no float conversion of a byte count. The unit
        // is chosen after rounding, so that 1048575 bytes read "1 MiB", not "1024 KiB".
        let tenths = (value * 10 + unit_size / 2) / unit_size;
        chosen = (unit, tenths);
        if tenths < 10 * 1024 {
            break;
        }
        unit_size *= 1024;
    }
    let (chosen, tenths) = chosen;
    let (whole, fraction) = (tenths / 10, tenths % 10);
    if fraction == 0 {
        format!("{whole} {chosen}")
    } else {
        format!("{whole}.{fraction} {chosen}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdrive_proton::account::ByteCount;
    use pdrive_proton::drive::{
        Attributes, ModificationTime, NameError, NodeName, Sha1Digest, Signatures,
    };
    use pdrive_proton::ids::{LinkId, RevisionId};

    fn invoke(args: &[&str]) -> (Exit, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = run(&args, &Environment::default(), &mut stdout, &mut stderr).unwrap();
        (
            exit,
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    #[test]
    fn the_stats_line_gives_counts_and_durations() {
        let line = stats_line(
            pdrive_proton::api::Traffic {
                api_requests: 42,
                block_transfers: 1,
                retries: 2,
                paced: std::time::Duration::from_millis(1_250),
            },
            remote::proton::EventsRead {
                pages: 3,
                events: 1,
                resyncs: 0,
            },
            1,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_millis(8_420),
            Some(PeakResident { kib: 25_088 }),
        );

        assert_eq!(
            line,
            "Stats: 42 requests to Proton (2 retried), 1 block transfer, 1 event in 3 pages \
             (0 resynced), 1 session refresh, 3.0 s waiting for reads to catch up, 1.2 s paced, \
             8.4 s in all, peak memory 24.5 MiB"
        );
    }

    #[test]
    fn the_peak_memory_is_the_high_water_mark_of_the_status() {
        let status =
            "Name:\tpdrive\nVmPeak:\t  300000 kB\nVmHWM:\t   25088 kB\nVmRSS:\t 20000 kB\n";

        assert_eq!(peak_resident(status), Some(PeakResident { kib: 25_088 }));
        assert_eq!(peak_resident("Name:\tpdrive\n"), None);
        assert_eq!(peak_resident("VmHWM:\t lots kB\n"), None);
    }

    #[test]
    fn version_goes_to_stdout() {
        let (exit, stdout, stderr) = invoke(&["--version"]);

        assert_eq!(exit, Exit::Success);
        assert_eq!(stdout, format!("pdrive {}\n", env!("CARGO_PKG_VERSION")));
        assert!(stderr.is_empty());
    }

    #[test]
    fn unknown_command_prints_usage_on_stderr() {
        let (exit, stdout, stderr) = invoke(&["frobnicate"]);

        assert_eq!(exit, Exit::Usage);
        assert!(stdout.is_empty());
        assert!(stderr.contains("Usage:"));
    }

    #[test]
    fn help_states_the_client_is_unofficial() {
        let (exit, stdout, _) = invoke(&["--help"]);

        assert_eq!(exit, Exit::Success);
        assert!(stdout.contains(THIRD_PARTY_NOTICE));
        assert!(stdout.contains("whoami"));
    }

    #[test]
    fn whoami_help_states_the_client_is_unofficial() {
        let (exit, stdout, _) = invoke(&["whoami", "--help"]);

        assert_eq!(exit, Exit::Success);
        assert!(stdout.contains(THIRD_PARTY_NOTICE));
        assert!(stdout.contains("--session-file"));
    }

    #[test]
    fn without_a_session_file_the_keyring_is_used_and_never_reached_from_a_test() {
        let state = tempfile::tempdir().unwrap();
        let environment = Environment {
            state_home: Some(state.path().as_os_str().to_owned()),
            ..Environment::default()
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        let exit = run(
            &[OsString::from("whoami")],
            &environment,
            &mut stdout,
            &mut stderr,
        )
        .unwrap();

        assert_eq!(exit, Exit::Failure);
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(
            stderr.contains("the system keyring is not available to pdrive here"),
            "{stderr}"
        );
        // The session's lock is taken first: its folder is the state folder, made private.
        let lock = state.path().join("pdrive/session.lock");
        assert!(lock.is_file());
        let mode = std::fs::metadata(state.path().join("pdrive"))
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o700
        );
    }

    #[test]
    fn ls_refuses_a_relative_path_before_connecting() {
        let (exit, stdout, stderr) = invoke(&["ls", "Documents"]);

        assert_eq!(exit, Exit::Usage);
        assert!(stdout.is_empty());
        assert!(stderr.contains("starts with `/`"), "{stderr}");
    }

    fn node(name: Result<&str, NameError>, kind: NodeKind, id: &str) -> RemoteNode {
        RemoteNode {
            link_id: LinkId::new(id.to_owned()).unwrap(),
            parent: Some(LinkId::new("parent".to_owned()).unwrap()),
            kind,
            state: NodeState::Active,
            name: name.map(|name| NodeName::new(name.to_owned()).unwrap()),
            name_hash: None,
            revision: None,
            attributes: Ok(Attributes::default()),
            node_key: Ok(()),
            signatures: Signatures {
                node_key: Some(VerificationResult::Valid),
                name: Some(VerificationResult::Valid),
                hash_key: None,
                attributes: None,
            },
            chain: KeyChain::Authenticated,
            hash_key_fault: None,
        }
    }

    fn file(name: &str, id: &str) -> RemoteNode {
        RemoteNode {
            revision: Some(RevisionId::new(format!("rev-{id}")).unwrap()),
            attributes: Ok(Attributes {
                size: Some(ByteCount::new(1_234)),
                sha1: Sha1Digest::from_hex("a9993e364706816aba3e25717850c26c9cd0d89d"),
                modification_time: ModificationTime::parse_rfc3339("2026-11-20T08:05:59Z"),
            }),
            ..node(Ok(name), NodeKind::File, id)
        }
    }

    #[test]
    fn short_listing_sorts_marks_folders_and_hides_drafts() {
        let mut draft = file("partial.bin", "l4");
        draft.state = NodeState::Draft;
        draft.revision = None;
        let entries = vec![
            file("b.txt", "l1"),
            node(Err(NameError::Empty), NodeKind::File, "l2"),
            node(Ok("Archive"), NodeKind::Folder, "l3"),
            draft,
            file("a.txt", "l5"),
        ];

        let listing = render_listing(entries, ListingFormat::Short);

        assert_eq!(
            listing.lines,
            ["Archive/", "a.txt", "b.txt", UNREADABLE_NAME]
        );
        assert_eq!(listing.warnings, ["entry l2: the decrypted name is empty"]);
    }

    #[test]
    fn long_listing_shows_every_column() {
        let mut forged = file("forged.txt", "l2");
        forged.signatures.name = Some(VerificationResult::NoKey);
        let mut draft = file("partial.bin", "l4");
        draft.state = NodeState::Draft;
        draft.revision = None;
        draft.attributes = Ok(Attributes::default());
        let entries = vec![
            file("report.pdf", "l1"),
            forged,
            node(Ok("Docs"), NodeKind::Folder, "l3"),
            draft,
        ];

        let listing = render_listing(entries, ListingFormat::Long);

        assert_eq!(
            listing.lines,
            [
                "TYPE    SIZE  MODIFIED (UTC)    SHA-1                                     REVISION  SIGNATURE            NAME",
                "folder     -  -                 -                                         -         valid                Docs/",
                "file    1234  2026-11-20 08:05  a9993e364706816aba3e25717850c26c9cd0d89d  rev-l2    name unknown signer  forged.txt",
                "file       ?  -                 -                                         -         valid                partial.bin  (draft: upload not finished)",
                "file    1234  2026-11-20 08:05  a9993e364706816aba3e25717850c26c9cd0d89d  rev-l1    valid                report.pdf",
            ]
        );
        assert!(listing.warnings.is_empty());
    }

    /// A hash key the account's own address key signed where the folder's key is required (an
    /// older mobile client's folder) is named as such, not as a foreign key's.
    #[test]
    fn a_hash_key_by_the_address_key_is_not_called_foreign() {
        let mut mobile = node(Ok("Mobile"), NodeKind::Folder, "l1");
        mobile.signatures.hash_key = Some(VerificationResult::NoKey);
        mobile.hash_key_fault = Some(SignatureFault::AddressKeyNotNodeKey);

        let listing = render_listing(vec![mobile], ListingFormat::Long);

        assert!(
            listing.lines[1].contains("hash key address key, not node key"),
            "{:?}",
            listing.lines
        );
        assert!(!listing.lines[1].contains("unknown signer"));
    }

    #[test]
    fn the_device_name_is_the_host_name_made_fit_for_a_file_name() {
        assert_eq!(device_name("laptop\n").as_str(), "laptop");
        assert_eq!(device_name("a/b\tc").as_str(), "a-b-c");
        assert_eq!(device_name("").as_str(), "linux");
        assert_eq!(device_name(" \n").as_str(), "linux");
        let long = "é".repeat(40);
        let cut = device_name(&long);
        assert_eq!(cut.as_str(), "é".repeat(32));
    }

    #[test]
    fn counts_agree_with_their_noun() {
        assert_eq!(plural(0, "user key"), "0 user keys");
        assert_eq!(plural(1, "user key"), "1 user key");
        assert_eq!(plural(2, "address key"), "2 address keys");
    }

    #[test]
    fn bytes_are_formatted_in_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1_288_490_189), "1.2 GiB");
        assert_eq!(format_bytes(536_870_912_000), "500 GiB");
        assert_eq!(format_bytes(1024 * 1024 - 1), "1 MiB");
        assert_eq!(format_bytes(u64::MAX), "16 EiB");
    }
}
