//! `pdrive daemon`: the sync, continuously, until `SIGTERM`.
//!
//! One **control** thread is the only one to write the state database and to use the ports: it
//! waits for a message or for the next moment something is due ([`schedule`]), then runs the sync
//! (`sync_once`: local scan, remote refresh, plan, actions) or polls the event stream. Two
//! threads feed it through one `mpsc` channel: the **inotify** watcher (`local::watch`), which
//! drains the kernel's queue even while a transfer runs, and the **signals** thread (`SIGTERM`,
//! `SIGINT`). Transfers run in the control thread, one at a time, by decision: no parallel
//! transfers to Proton, so as not to load its servers.
//!
//! The **control socket** ([`serve`]) has threads of its own: `pdrive status` and
//! `filestatus` are answered from the [`serve::Snapshot`] the control thread keeps up to date
//! (and, for `filestatus`, a read-only look at the synced state); `pause`, `resume` and `reset`
//! reach the control thread through the same channel, with a `hold` flag that stops the run in
//! progress at its next boundary.
//!
//! Nothing is ever concluded from a failure: Proton not answering is `Offline`, polled with a
//! backoff, and the next run starts from what the database recorded. A stop leaves the intent of
//! the action in progress journaled; the next start resumes from it (`sync::recover`).
//!
//! How a connection ends decides the status and the wait before the next one:
//!
//! - signed out (session expired, revoked, missing, key passphrase refused): `Needs attention`,
//!   and the session store is read again every minute, with the session lock released meanwhile
//!   so that `pdrive login` can write (it waits up to `LOGIN_LOCK_PATIENCE` for the lock, which
//!   the daemon holds while it reads the keyring);
//! - keyring locked or unreachable, or session held by another process: `Needs attention`, a new
//!   attempt a minute later;
//! - network: `Offline`; refusal: `Error`; both with the offline backoff;
//! - local folder missing, root changed or root guard: `Needs attention`, everything reopened a
//!   minute later (a disk remounted, a folder restored);
//! - database or local error: `Error`, a minute later.
//!
//! The stop flag is raised before the `Stop` message is sent, and every wait of the control thread
//! looks at it first: a `Stop` already consumed by an earlier wait is never lost, which would
//! leave the daemon asleep until the grace period ran out, without removing its socket or saying
//! `Stopped`.
//!
//! Exit codes: 0 stopped, 1 startup failure (database locked…), 2 not configured, no session, or
//! test delays outside tests (the unit's `RestartPreventExitStatus=2` keeps systemd from
//! restarting a daemon that cannot work without the user).
//!
//! The daemon writes its log on stderr, one line per event, prefixed with the `sd-daemon` level
//! (`<3>` error, `<4>` warning, `<6>` information, `<7>` debug) that journald reads. Never a
//! secret: the lines are the effects and problems of the sync (paths below the synced folder),
//! the status, and the errors of the ports, which carry no token.

pub mod echo;
pub mod schedule;
pub mod serve;
pub mod systemd;

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use pdrive_engine::guards::{DeletionAllowance, RootProblem};
use pdrive_engine::status::{Activity, Headline};
use pdrive_engine::{LocalPath, NodeName, RESERVED_ROOT_NAME};
use pdrive_proton::account::{FetchUserInfoError, UnlockAccountKeysError, UnlockKeyChainError};
use pdrive_proton::api::{FailureKind, NetworkPolicy, Traffic};
use pdrive_proton::drive::{ListFolderError, OpenMyFilesError, ResolvePathError, resolve_path};
use pdrive_proton::session::RequestError;

use crate::exclude::{AddExclusionsError, RemoveExclusionsError};
use crate::ipc::{BindError, ExclusionsView, PauseState, StatusState};
use crate::local::fs::{DiskFs, OpenDiskFsError};
use crate::local::scan::look_along;
use crate::local::watch::{self, Coverage, WatchSignal};
use crate::remote::proton::EventsRead;
use crate::remote::{EventPage, EventsError, RemoteDrive};
use crate::secret_store::Prompting;
use crate::state::{LoadDirtyError, LoadFailuresError, Settings, StateDb, UnixSeconds};
use crate::sync::{
    self, Boundary, Clock, Effect, Interrupt, Now, Outcome, Problem, Proceed, RecoverError,
    Recovery, Report, Retries, SyncError, SyncOptions,
};
use crate::{
    AccountKeysError, ConnectFailure, Connected, Environment, Exit, FindTestFolderError,
    OpenRemoteError, Reach, ReachError, Remote, ResetStateError, SIGNED_OUT, SessionSource, Stats,
    connect_with, drive, epoch, local_time, open_remote, open_state, peak_now, reach, root_problem,
    stats_line, unix_now,
};
use echo::Seen;
use schedule::{Elapsed, PollEnd, RunEnd, Schedule, Timings, Watching, Work};
use systemd::NotifyState;

/// The daemon's log on stderr, with the `sd-daemon` level prefixes. A line that cannot be
/// written has nowhere else to go.
struct Log;

impl Log {
    fn line(level: u8, text: &str) {
        let mut stderr = std::io::stderr().lock();
        for part in text.lines() {
            let _ = writeln!(stderr, "<{level}>{part}");
        }
    }

    fn error(text: &str) {
        Self::line(3, text);
    }

    fn warn(text: &str) {
        Self::line(4, text);
    }

    fn info(text: &str) {
        Self::line(6, text);
    }

    fn debug(text: &str) {
        Self::line(7, text);
    }
}

/// The status as the log says it: once per change of state or reason, not at every file.
fn log_status(headline: &Headline) {
    let line = match headline {
        Headline::Offline(reason) => format!("Status: Offline ({reason})"),
        headline @ (Headline::NotRunning
        | Headline::Starting
        | Headline::UpToDate
        | Headline::Syncing(_)
        | Headline::Paused
        | Headline::WaitingForConfirmation(_)
        | Headline::Incomplete(_)
        | Headline::NeedsAttention(_)
        | Headline::Error(_)) => format!("Status: {headline}"),
    };
    match headline {
        Headline::Error(_) => Log::error(&line),
        Headline::Offline(_)
        | Headline::NeedsAttention(_)
        | Headline::Incomplete(_)
        | Headline::WaitingForConfirmation(_) => Log::warn(&line),
        Headline::NotRunning
        | Headline::Starting
        | Headline::UpToDate
        | Headline::Syncing(_)
        | Headline::Paused => Log::info(&line),
    }
}

/// What a headline is, for the log: its state and its reason, not its count.
fn headline_key(headline: &Headline) -> (StatusState, Option<String>) {
    let reason = match headline {
        Headline::Offline(reason) | Headline::NeedsAttention(reason) | Headline::Error(reason) => {
            Some(reason.clone())
        }
        Headline::NotRunning
        | Headline::Starting
        | Headline::UpToDate
        | Headline::Syncing(_)
        | Headline::Paused
        | Headline::WaitingForConfirmation(_)
        | Headline::Incomplete(_) => None,
    };
    (StatusState::of(headline), reason)
}

/// What `pdrive exclude` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionChange {
    Add,
    Remove,
}

pub enum Message {
    Watch(WatchSignal),
    Stop,
    /// `pdrive pause`: no run, no poll, until resumed.
    Pause,
    /// `pdrive resume`; `--allow-deletions` with deletions held confirms them for the next run.
    Resume {
        deletions: DeletionAllowance,
    },
    /// `pdrive reset`, carried out between two runs.
    Reset(Sender<Result<(), DaemonResetError>>),
    /// `pdrive exclude add|remove` (absolute paths), carried out between two runs.
    Exclude {
        change: ExclusionChange,
        paths: Vec<String>,
        reply: Sender<Result<ExclusionsView, ChangeExclusionsError>>,
    },
}

/// The machine's clock, in its own time zone. It never sleeps: what the refresh would wait for
/// (the read delay) is left for a later run, at its moment ([`schedule`]).
struct DaemonClock {
    zone: local_time::Zone,
}

impl Clock for DaemonClock {
    fn now(&mut self) -> Now {
        let unix = unix_now();
        Now {
            unix: UnixSeconds(unix),
            local: self.zone.local_time(unix).unwrap_or_else(epoch),
        }
    }

    fn wait_until(&mut self, _at: UnixSeconds) {}
}

/// A stop asked, or a request that waits for the end of the run (pause, reset): the run ends
/// before its next action (or its next write of the mirror), as a crash would, its journal
/// consistent — every intent before that boundary is closed, so the next run starts as any run
/// does. An action that already started is let finish, so that what it did is recorded.
struct StopRequested {
    stop: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
}

impl Interrupt for StopRequested {
    fn at(&mut self, boundary: Boundary) -> Proceed {
        match boundary {
            Boundary::BeforeIntent | Boundary::BeforeMirrorWrite
                if self.stop.load(Ordering::SeqCst) || self.hold.load(Ordering::SeqCst) =>
            {
                Proceed::Crash
            }
            Boundary::BeforeIntent
            | Boundary::BeforeEffect
            | Boundary::AfterEffect
            | Boundary::AfterTransaction
            | Boundary::BeforeMirrorWrite
            | Boundary::AfterMirrorWrite => Proceed::Continue,
        }
    }
}

/// Why the daemon left the synced state of a connection: an outcome it acts on (wait for a new
/// session, poll with a backoff, try again in a minute), not an error of any one function. The
/// texts are the status's reasons.
enum ConnectionEnd {
    Stop,
    /// The session is gone: nothing works until it is replaced.
    SignedOut(String),
    /// Proton does not answer.
    Unreachable(String),
    /// Proton refuses, or answers something unexpected: an `Error`, tried again as slowly as
    /// when it does not answer.
    Refused(String),
    /// Something only the user can fix (the root folder, the test folder, the account).
    Attention(String),
    /// The database or the local folder failed.
    Failed(String),
}

/// What a request error says about the connection.
fn ended_by(error: &RequestError) -> ConnectionEnd {
    match error {
        RequestError::SessionExpired | RequestError::RefreshResponseUnreadable => {
            ConnectionEnd::SignedOut(SIGNED_OUT.to_owned())
        }
        RequestError::Send(_) | RequestError::RefreshUnavailable(_) => match error.kind() {
            FailureKind::NoAnswer => ConnectionEnd::Unreachable(error.to_string()),
            FailureKind::Refused => ConnectionEnd::Refused(error.to_string()),
        },
        RequestError::AccountUnavailable(_) | RequestError::SaveSession(_) => {
            ConnectionEnd::Attention(error.to_string())
        }
    }
}

/// An opened "My files" and where the session may write (the test folder of an imported one).
struct Target<'a> {
    remote: Remote<'a>,
    reach: Reach,
}

/// What opening "My files" came to.
enum Opened<'a> {
    /// Boxed: the account's keys and "My files" are large, and this is once per connection.
    Ready(Box<Target<'a>>),
    Ended(ConnectionEnd),
}

/// Opens "My files" with the session of `connected` (about ten requests, once per connection:
/// the daemon then keeps the session and the keys).
fn open_target(connected: &Connected) -> Opened<'_> {
    let remote = match open_remote(connected) {
        Ok(remote) => remote,
        Err(error) => {
            return Opened::Ended(match &error {
                OpenRemoteError::AccountKeys(
                    AccountKeysError::Fetch(FetchUserInfoError::Request(request))
                    | AccountKeysError::Unlock(UnlockAccountKeysError::Request(request)),
                )
                | OpenRemoteError::MyFiles(OpenMyFilesError::Request(request)) => ended_by(request),
                OpenRemoteError::AccountKeys(AccountKeysError::Unlock(
                    UnlockAccountKeysError::KeyChain(UnlockKeyChainError::WrongKeyPassphrase),
                )) => ConnectionEnd::SignedOut(
                    "the key passphrase of this session does not unlock the account keys; sign \
                     in again"
                        .to_owned(),
                ),
                // Only the user can open Drive on the web or recover the keys after a password
                // reset: never worked around (no volume is ever created).
                OpenRemoteError::MyFiles(
                    OpenMyFilesError::NoDriveVolume | OpenMyFilesError::DriveLocked,
                ) => ConnectionEnd::Attention(error.to_string()),
                OpenRemoteError::AccountKeys(
                    AccountKeysError::Fetch(FetchUserInfoError::Read(_))
                    | AccountKeysError::Unlock(
                        UnlockAccountKeysError::Unexpected(_)
                        | UnlockAccountKeysError::NoServerTime
                        | UnlockAccountKeysError::KeyChain(
                            UnlockKeyChainError::NoActiveUserKey
                            | UnlockKeyChainError::PrimaryUserKeyUnusable(_),
                        ),
                    ),
                )
                | OpenRemoteError::MyFiles(
                    OpenMyFilesError::Unexpected { .. }
                    | OpenMyFilesError::NoServerTime
                    | OpenMyFilesError::UnknownShareAddress
                    | OpenMyFilesError::ShareKey(_)
                    | OpenMyFilesError::RootNotAFolder
                    | OpenMyFilesError::RootLink(_)
                    | OpenMyFilesError::RootKey(_),
                ) => ConnectionEnd::Refused(error.to_string()),
            });
        }
    };
    match reach(&remote) {
        Ok(reach) => Opened::Ready(Box::new(Target { remote, reach })),
        // Only the user can sort the test folder out: looked at again a minute later.
        Err(
            error @ (ReachError::TestFolderMissing
            | ReachError::Find(
                FindTestFolderError::NotAFolder | FindTestFolderError::Ambiguous,
            )),
        ) => Opened::Ended(ConnectionEnd::Attention(error.to_string())),
        Err(ReachError::Find(FindTestFolderError::List(ListFolderError::Request(request)))) => {
            Opened::Ended(ended_by(&request))
        }
        Err(error @ ReachError::Find(FindTestFolderError::List(_))) => {
            Opened::Ended(ConnectionEnd::Refused(error.to_string()))
        }
    }
}

/// A path the watcher reported, as the engine names it; `None` for what pdrive does not sync
/// (a name that is not UTF-8 or not a valid name).
fn engine_path(path: &Path) -> Option<LocalPath> {
    let components: Option<Vec<NodeName>> = path
        .components()
        .map(|component| {
            component
                .as_os_str()
                .to_str()
                .and_then(|name| NodeName::new(name.to_owned()).ok())
        })
        .collect();
    LocalPath::new(components?)
}

/// A path as a problem or an effect names it (`docs/a.txt`); `None` for `(unknown path)`.
fn reported_path(text: &str) -> Option<LocalPath> {
    let components: Option<Vec<NodeName>> = text
        .split('/')
        .map(|name| NodeName::new(name.to_owned()).ok())
        .collect();
    LocalPath::new(components?)
}

/// The local paths an effect is done with. The original of a conflict copy is not: its new
/// version is the next action's.
fn effect_paths(effect: &Effect) -> Vec<LocalPath> {
    match effect {
        Effect::Uploaded(path)
        | Effect::UploadedRevision(path)
        | Effect::Downloaded(path)
        | Effect::DownloadedRevision(path)
        | Effect::CreatedLocalFolder(path)
        | Effect::CreatedRemoteFolder(path)
        | Effect::TrashedLocally { path, .. }
        | Effect::TrashedLocallyAsExcluded { path, .. }
        | Effect::EditTrashed { path, .. }
        | Effect::Excluded { path, .. } => vec![path.clone()],
        Effect::MovedLocally { from, to } => vec![from.clone(), to.clone()],
        Effect::EditKeptAsConflictCopy { path, copy } => vec![path.clone(), copy.clone()],
        Effect::ConflictCopy { copy, .. } => vec![copy.clone()],
        Effect::MovedRemotely { from, to } => [from, to]
            .iter()
            .filter_map(|path| reported_path(path))
            .collect(),
        Effect::TrashedRemotely(path) => reported_path(path).into_iter().collect(),
        Effect::LeftoverTrashed { .. } => Vec::new(),
    }
}

/// What the stored session is now, to notice when it is replaced: the file's identity and
/// size, or the keyring's session itself (compared in memory, never written anywhere). `None`
/// when it cannot be read now (no file, no item, a locked keyring, a `pdrive login` holding the
/// session): only a readable change ends the wait.
#[derive(PartialEq, Eq)]
enum SessionStamp {
    File(Option<FileStamp>),
    Keyring(Option<pdrive_proton::session::Session>),
}

/// What changes when a session file is written again (it is replaced by a rename: a new inode).
#[derive(PartialEq, Eq)]
struct FileStamp {
    inode: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    size: u64,
}

fn session_stamp(source: &SessionSource, environment: &Environment) -> SessionStamp {
    use std::os::unix::fs::MetadataExt;
    match source {
        SessionSource::Imported(path) => {
            SessionStamp::File(std::fs::metadata(path).ok().map(|metadata| FileStamp {
                inode: metadata.ino(),
                modified_seconds: metadata.mtime(),
                modified_nanoseconds: metadata.mtime_nsec(),
                size: metadata.len(),
            }))
        }
        SessionSource::Keyring => SessionStamp::Keyring(
            crate::state_folder(environment)
                .ok()
                .and_then(|folder| {
                    crate::secret_store::SessionLock::acquire(
                        &folder,
                        crate::secret_store::LockWait::No,
                    )
                    .ok()
                })
                .and_then(|lock| {
                    crate::secret_store::stored(&lock, environment.secret_service, Prompting::Never)
                        .ok()
                        .flatten()
                })
                .map(|stored| stored.session),
        ),
    }
}

/// A number in 0..=400 for the ±20 % of the poll: from the kernel, or the middle without it.
fn jitter() -> u32 {
    let mut bytes = [0_u8; 4];
    match getrandom::fill(&mut bytes) {
        Ok(()) => u32::from_le_bytes(bytes) % 401,
        Err(_) => 200,
    }
}

/// What the daemon's connections that ended cost (`--stats`); the current one's is added to
/// it when logged.
#[derive(Debug, Clone, Copy, Default)]
struct Spent {
    traffic: Traffic,
    events: EventsRead,
    refreshes: u32,
}

fn traffic_sum(left: Traffic, right: Traffic) -> Traffic {
    Traffic {
        api_requests: left.api_requests.saturating_add(right.api_requests),
        block_transfers: left.block_transfers.saturating_add(right.block_transfers),
        retries: left.retries.saturating_add(right.retries),
        paced: left.paced.saturating_add(right.paced),
    }
}

fn events_sum(left: EventsRead, right: EventsRead) -> EventsRead {
    EventsRead {
        pages: left.pages.saturating_add(right.pages),
        events: left.events.saturating_add(right.events),
        resyncs: left.resyncs.saturating_add(right.resyncs),
    }
}

/// What a `--stats` line follows.
#[derive(Debug, Clone, Copy)]
enum Step {
    Poll,
    Run,
}

struct Control {
    db: StateDb,
    settings: Settings,
    environment: Environment,
    schedule: Schedule,
    receiver: Receiver<Message>,
    stop: Arc<AtomicBool>,
    clock: DaemonClock,
    started: std::time::Instant,
    wall_started: SystemTime,
    /// The two clocks at the last look, to notice a suspension.
    last_look: (Duration, Option<Duration>),
    /// What the control socket serves.
    shared: Arc<serve::Shared>,
    /// Raised by the socket for a request that waits for the end of the run in progress.
    hold: Arc<AtomicBool>,
    /// The state and reason of the last status logged.
    logged: (StatusState, Option<String>),
    /// The problems logged by the last run: a problem is logged when it appears, not at every
    /// run.
    reported: HashSet<String>,
    /// What the startup left for the first run that goes through.
    recovery: Option<Recovery>,
    /// `pdrive resume --allow-deletions`: the next run carries out the deletions held.
    deletions: DeletionAllowance,
    /// A request asked to look at everything again now: the wait in progress ends.
    wake: bool,
    /// Where the XDG trash is (`$XDG_DATA_HOME`), for a local folder that leaves the disk.
    data_home: PathBuf,
    stats: Stats,
    spent: Spent,
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// Its time came, or a message was handled: the daemon goes on.
    Continue,
    /// The daemon is asked to stop.
    Stop,
}

/// What a step of a connection leaves.
enum Next {
    Continue,
    End(ConnectionEnd),
}

/// `pdrive reset` in the daemon failed; the client is told why.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct DaemonResetError(ResetStateError);

/// `pdrive exclude add|remove` in the daemon failed; the client is told why.
#[derive(Debug, thiserror::Error)]
pub enum ChangeExclusionsError {
    #[error(transparent)]
    Local(OpenDiskFsError),
    #[error(transparent)]
    Recover(RecoverOnceError),
    #[error(transparent)]
    Add(AddExclusionsError),
    #[error(transparent)]
    Remove(RemoveExclusionsError),
}

#[derive(Debug, thiserror::Error)]
enum FollowUpError {
    #[error(transparent)]
    Dirty(LoadDirtyError),
    #[error(transparent)]
    Failures(LoadFailuresError),
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct RecoverOnceError(RecoverError);

/// How long the control thread waits for the request that raised `hold` to reach its channel
/// (the socket's thread raises the flag, then sends: a moment).
const HELD_REQUEST_PATIENCE: Duration = Duration::from_secs(2);

impl Control {
    fn now(&self) -> Elapsed {
        Elapsed(self.started.elapsed())
    }

    /// Changes what the socket serves, and logs the status when its state or reason changed.
    fn publish(&mut self, change: impl FnOnce(&mut serve::Snapshot)) {
        let headline = self.shared.update(change);
        let key = headline_key(&headline);
        if key != self.logged {
            log_status(&headline);
            self.logged = key;
        }
    }

    /// `--stats`: the cost so far, the connection in progress included, after each poll and
    /// run (what the real-account tests count).
    fn log_stats(
        &self,
        step: Step,
        client: &pdrive_proton::session::AuthenticatedClient,
        events: EventsRead,
    ) {
        if self.stats == Stats::Quiet {
            return;
        }
        let line = stats_line(
            traffic_sum(self.spent.traffic, client.api().traffic()),
            events_sum(self.spent.events, events),
            self.spent.refreshes.saturating_add(client.refreshes()),
            Duration::ZERO,
            self.started.elapsed(),
            peak_now(),
        );
        let step = match step {
            Step::Poll => "after a poll",
            Step::Run => "after a run",
        };
        Log::info(&format!("{line}; {step}"));
    }

    fn set_activity(&mut self, activity: Activity) {
        self.publish(|snapshot| snapshot.activity = activity);
    }

    /// A refresh whose save failed (a keyring locked meanwhile, a full disk) left the only
    /// copy of the session in `client`: it is kept, and the save tried again, until it works or
    /// the daemon is stopped. Dropping it would lose the session for good, its previous refresh
    /// token being consumed. A stop asked meanwhile ends the wait, and is passed on.
    fn keep_until_saved(&mut self, client: &pdrive_proton::session::AuthenticatedClient) -> Waited {
        while client.has_unsaved_session() {
            match client.save_pending() {
                Ok(()) => {
                    Log::info("The refreshed session is saved");
                    return Waited::Continue;
                }
                Err(error) => self.set_activity(Activity::NeedsAttention(format!(
                    "the refreshed session cannot be saved ({error}); retrying, and it is lost if \
                     pdrive stops before it is saved"
                ))),
            }
            let retry = self.schedule.timings().attention_retry;
            if self.sleep(retry) == Waited::Stop {
                return Waited::Stop;
            }
        }
        Waited::Continue
    }

    fn pause(&self) -> PauseState {
        self.shared.read(|snapshot| snapshot.pause)
    }

    /// `pdrive reset`: the synced state forgotten, the folder found at the synced path recorded
    /// again; the next run merges both sides.
    fn reset(&mut self) -> Result<(), DaemonResetError> {
        let settings =
            crate::reset_state(&mut self.db, &self.settings).map_err(DaemonResetError)?;
        self.settings = settings;
        // The journal is gone with the rest: nothing is left to verify. A startup recovery not
        // done yet (the local folder was missing) still runs first.
        if self.recovery.is_some() {
            self.recovery = Some(Recovery::default());
        }
        self.reported.clear();
        self.publish(|snapshot| {
            snapshot.planned.clear();
            snapshot.problems.clear();
            snapshot.held_deletions = 0;
            snapshot.still_checking = 0;
        });
        let now = self.now();
        self.schedule.look_again(now);
        Log::info("Reset: the synced state is forgotten; the next run merges both sides");
        Ok(())
    }

    /// The exclusions where they are now, for `pdrive exclude list` and `filestatus`.
    fn publish_exclusions(&mut self) {
        match sync::exclusion::list(&self.db, &self.settings) {
            Ok(listed) => self.publish(|snapshot| {
                snapshot.excluded = listed.into_iter().map(|listed| listed.path).collect();
            }),
            Err(error) => Log::warn(&format!("Cannot read the exclusions: {error}")),
        }
    }

    /// `pdrive exclude add|remove`, between two runs; the next run follows at once.
    fn change_exclusions(
        &mut self,
        change: ExclusionChange,
        paths: &[String],
    ) -> Result<ExclusionsView, ChangeExclusionsError> {
        let view = match change {
            ExclusionChange::Add => {
                let mut local = DiskFs::open(&self.settings.local_root, &self.data_home)
                    .map_err(ChangeExclusionsError::Local)?;
                // What a stop left is settled first, as before any run.
                self.recover_once(&mut local)
                    .map_err(ChangeExclusionsError::Recover)?;
                let now = self.clock.now();
                crate::exclude::add(
                    &mut self.db,
                    &self.settings,
                    &mut local,
                    paths,
                    now,
                    &mut |effect| Log::info(&effect.to_string()),
                )
                .map_err(ChangeExclusionsError::Add)?
            }
            ExclusionChange::Remove => {
                let view = crate::exclude::remove(&mut self.db, &self.settings, paths)
                    .map_err(ChangeExclusionsError::Remove)?;
                for path in &view.removed {
                    Log::info(&format!(
                        "No longer excluded: {path} (it is synced again from Proton Drive)"
                    ));
                }
                view
            }
        };
        for refusal in &view.refused {
            Log::warn(refusal);
        }
        self.publish_exclusions();
        let now = self.now();
        self.schedule.look_again(now);
        Ok(view)
    }

    /// Waits for messages as long as the sync is paused; first, serves the request that raised
    /// `hold` (it is in the channel, or about to be): until it is, every run would stop at its
    /// first boundary, and the daemon would only ever start runs.
    fn hold_while_paused(&mut self) -> Waited {
        let deadline = self.now().plus(HELD_REQUEST_PATIENCE);
        while self.hold.load(Ordering::SeqCst) {
            if self.now() >= deadline {
                // Its sender is gone without sending: nothing is waiting any more.
                self.hold.store(false, Ordering::SeqCst);
                break;
            }
            if self.wait(deadline) == Waited::Stop {
                return Waited::Stop;
            }
        }
        while self.pause() == PauseState::Paused {
            let until = self.now().plus(Duration::from_secs(3600));
            if self.wait(until) == Waited::Stop {
                return Waited::Stop;
            }
        }
        Waited::Continue
    }

    /// A suspension (or a jump of the wall clock): both sides are looked at again at once.
    fn look_at_the_clocks(&mut self) {
        let monotonic = self.started.elapsed();
        let wall = SystemTime::now().duration_since(self.wall_started).ok();
        let (last_monotonic, last_wall) = self.last_look;
        let wall_since = match (wall, last_wall) {
            (Some(wall), Some(last)) => wall.checked_sub(last),
            _ => None,
        };
        if schedule::woke_up(monotonic.saturating_sub(last_monotonic), wall_since) {
            Log::info("The machine woke up or its clock moved: looking at both sides again");
            let now = self.now();
            self.schedule.look_again(now);
        }
        self.last_look = (monotonic, wall);
    }

    fn handle(&mut self, message: Message) -> Waited {
        let now = self.now();
        match message {
            Message::Stop => return Waited::Stop,
            Message::Pause => {
                self.hold.store(false, Ordering::SeqCst);
                if self.pause() == PauseState::Running {
                    Log::info("Paused by the user");
                }
                self.publish(|snapshot| snapshot.pause = PauseState::Paused);
            }
            Message::Resume { deletions } => {
                if self.pause() == PauseState::Paused {
                    Log::info("Resumed by the user");
                }
                if deletions == DeletionAllowance::Confirmed {
                    Log::info("The deletions held are confirmed for the next run");
                    self.deletions = DeletionAllowance::Confirmed;
                }
                self.publish(|snapshot| snapshot.pause = PauseState::Running);
                self.schedule.look_again(now);
                self.wake = true;
            }
            Message::Reset(reply) => {
                self.hold.store(false, Ordering::SeqCst);
                let done = self.reset();
                if let Err(error) = &done {
                    Log::error(&format!("Reset failed: {error}"));
                }
                // The client may have hung up meanwhile; the reset is done all the same.
                let _ = reply.send(done);
                self.wake = true;
            }
            Message::Exclude {
                change,
                paths,
                reply,
            } => {
                self.hold.store(false, Ordering::SeqCst);
                let done = self.change_exclusions(change, &paths);
                if let Err(error) = &done {
                    Log::error(&format!("Exclusion failed: {error}"));
                }
                let _ = reply.send(done);
                self.wake = true;
            }
            Message::Watch(WatchSignal::Changed(paths)) => {
                // pdrive's own writes come back as events: only a path where the
                // disk differs from the synced state is a change.
                let (paths, own): (Vec<PathBuf>, Vec<PathBuf>) = paths
                    .into_iter()
                    .partition(|path| self.seen_at(path) == Seen::Changed);
                if !own.is_empty() {
                    Log::debug(&format!(
                        "{} local event(s) showed only pdrive's own writes",
                        own.len()
                    ));
                }
                if paths.is_empty() {
                    return Waited::Continue;
                }
                // `.pdrive/` is pdrive's own: its downloads in progress are not changes.
                let noticed: Vec<LocalPath> = paths
                    .iter()
                    .filter(|path| {
                        path.components().next().is_none_or(|first| {
                            first.as_os_str() != std::ffi::OsStr::new(RESERVED_ROOT_NAME)
                        })
                    })
                    .filter_map(|path| engine_path(path))
                    .collect();
                if !noticed.is_empty() {
                    self.publish(|snapshot| snapshot.noticed.extend(noticed));
                }
                self.schedule.local_changes(paths, now);
            }
            Message::Watch(WatchSignal::EventsLost) => {
                Log::info("Local events were lost (inotify queue overflow): scanning everything");
                self.schedule.look_again(now);
            }
            Message::Watch(WatchSignal::Coverage(coverage)) => {
                match &coverage {
                    Coverage::Complete => Log::debug("Every local folder is watched"),
                    Coverage::LimitReached { watched } => Log::warn(&format!(
                        "The inotify watch limit is reached ({watched} folders watched): changes \
                         in the other folders are found by a full scan every {} s (raise \
                         fs.inotify.max_user_watches to watch them all)",
                        self.schedule.timings().unwatched_rescan.as_secs()
                    )),
                    Coverage::FoldersUnwatched {
                        folders,
                        first,
                        reason,
                    } => Log::warn(&format!(
                        "{folders} local folder(s) cannot be watched ({}: {}): changes in them \
                         are found by a full scan every {} s; watching them is tried again \
                         every minute",
                        first.display(),
                        std::io::Error::from(*reason),
                        self.schedule.timings().unwatched_rescan.as_secs()
                    )),
                    Coverage::RootUnwatched => {
                        Log::warn("The local folder cannot be watched (missing or unmounted)");
                        // Looked at now, not at the next periodic scan: the root guard stops
                        // the run with nothing done, and the status says why.
                        self.schedule.look_again(now);
                    }
                    Coverage::Unavailable(reason) => Log::warn(&format!(
                        "inotify is unavailable ({reason}): changes are found by a full scan \
                         every {} s",
                        self.schedule.timings().unwatched_rescan.as_secs()
                    )),
                }
                self.schedule.set_watching(match coverage {
                    Coverage::Complete => Watching::Complete,
                    Coverage::LimitReached { .. }
                    | Coverage::FoldersUnwatched { .. }
                    | Coverage::RootUnwatched
                    | Coverage::Unavailable(_) => Watching::Partial,
                });
            }
        }
        Waited::Continue
    }

    /// What the disk shows at a path inotify reported ([`echo`]). Whatever cannot be looked at
    /// — `.pdrive/`, a name pdrive does not sync, a database or disk error — is a change, which
    /// the run sorts out.
    fn seen_at(&self, path: &Path) -> Seen {
        let reserved = path
            .components()
            .next()
            .is_some_and(|first| first.as_os_str() == std::ffi::OsStr::new(RESERVED_ROOT_NAME));
        let Some(local) = engine_path(path).filter(|_| !reserved) else {
            return Seen::Changed;
        };
        let recorded = match self.db.recorded_along(&local) {
            Ok(recorded) => recorded,
            Err(error) => {
                Log::debug(&format!(
                    "Cannot compare {local} with the synced state: {error}"
                ));
                return Seen::Changed;
            }
        };
        match look_along(&self.settings.local_root, &local) {
            Ok(along) => echo::seen(self.settings.local_root_record.identity, &recorded, &along),
            Err(error) => {
                Log::debug(&format!(
                    "Cannot compare {local} with the synced state: {error}"
                ));
                Seen::Changed
            }
        }
    }

    /// Waits for a message until `until`, at most 10 s at a time so that the clocks are looked
    /// at even when nothing happens. A stop already asked ends it at once: its message may have
    /// been taken by an earlier wait, which returned without its caller stopping (the flag is
    /// raised before the message is sent).
    fn wait(&mut self, until: Elapsed) -> Waited {
        if self.stop.load(Ordering::SeqCst) {
            return Waited::Stop;
        }
        let timeout = until.since(self.now()).min(Duration::from_secs(10));
        let waited = match self.receiver.recv_timeout(timeout) {
            Ok(message) => self.handle(message),
            Err(RecvTimeoutError::Timeout) => Waited::Continue,
            // Every feeding thread gone: nothing will ever come; only the timers remain.
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(timeout);
                Waited::Continue
            }
        };
        self.look_at_the_clocks();
        waited
    }

    /// Waits `duration` (messages handled meanwhile: local changes are kept for later), or until
    /// a request (resume, reset) asks to look again now.
    fn sleep(&mut self, duration: Duration) -> Waited {
        let until = self.now().plus(duration);
        self.wake = false;
        while self.now() < until && !self.wake {
            if self.wait(until) == Waited::Stop {
                return Waited::Stop;
            }
        }
        self.wake = false;
        Waited::Continue
    }

    /// When the next run is due for what the last one left: a remote change to confirm, a
    /// failed action due again. Never sooner than the settle delay: a mark due now that the
    /// refresh could not read must not make the daemon spin.
    fn follow_up(&self) -> Result<Option<Elapsed>, FollowUpError> {
        let now_unix = unix_now();
        let dirty = self.db.load_dirty().map_err(FollowUpError::Dirty)?;
        let failures = self.db.load_failures().map_err(FollowUpError::Failures)?;
        let soonest = dirty
            .iter()
            .map(pdrive_engine::remote_decision::DirtyLine::due_at)
            .chain(
                failures
                    .iter()
                    .map(|failure| failure.next_attempt)
                    .filter(|at| at.0 > now_unix),
            )
            .min();
        let floor = self.schedule.timings().settle.max(Duration::from_secs(1));
        Ok(soonest.map(|at| {
            let wait = Duration::from_secs(at.0.saturating_sub(now_unix).max(0).unsigned_abs());
            self.now().plus(wait.max(floor))
        }))
    }

    /// The startup's recovery (`sync::recover`), once per process, before any run.
    fn recover_once(&mut self, local: &mut DiskFs) -> Result<(), RecoverOnceError> {
        if self.recovery.is_some() {
            return Ok(());
        }
        let now = self.clock.now();
        let recovery = sync::recover(&mut self.db, local, now, &mut |report| match report {
            Report::Done(effect) => Log::info(&effect.to_string()),
            Report::Problem(problem) => Log::warn(&format!("{}: {problem}", problem.label())),
            Report::Pending(_) => {}
        })
        .map_err(RecoverOnceError)?;
        self.recovery = Some(recovery);
        Ok(())
    }

    /// One run of the sync.
    fn run_sync<R: RemoteDrive>(&mut self, local: &mut DiskFs, drive: &mut R) -> Next {
        let now = self.now();
        let settling: HashSet<LocalPath> = self
            .schedule
            .settling(now)
            .iter()
            .filter_map(|path| engine_path(path))
            .collect();
        self.schedule.run_started(now);
        // What inotify reported is what this run looks at: pending until its plan says.
        self.publish(|snapshot| {
            let noticed = std::mem::take(&mut snapshot.noticed);
            snapshot.planned.extend(noticed);
        });
        let options = SyncOptions {
            // Confirmed by the user (`pdrive resume --allow-deletions`), for this run only.
            deletions: std::mem::replace(&mut self.deletions, DeletionAllowance::AskFirst),
            retries: Retries::WhenDue,
            settling,
        };
        let recovery = self.recovery.clone().unwrap_or_default();
        let mut problems: Vec<Problem> = Vec::new();
        let shared = Arc::clone(&self.shared);
        let mut report = |report: Report| match report {
            Report::Done(effect) => {
                Log::info(&effect.to_string());
                let done = effect_paths(&effect);
                shared.update(|snapshot| {
                    for path in &done {
                        snapshot.planned.remove(path);
                    }
                });
            }
            Report::Problem(problem) => problems.push(problem),
            Report::Pending(paths) => {
                shared.update(|snapshot| snapshot.planned = paths.into_iter().collect());
            }
        };
        let outcome = sync::sync_once(
            &mut self.db,
            &self.settings,
            local,
            drive,
            options,
            &recovery,
            &mut self.clock,
            &mut StopRequested {
                stop: Arc::clone(&self.stop),
                hold: Arc::clone(&self.hold),
            },
            &mut report,
        );
        let now = self.now();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(SyncError::Interrupted) if self.stop.load(Ordering::SeqCst) => {
                return Next::End(ConnectionEnd::Stop);
            }
            // Stopped for a request (pause, reset), which the next wait handles; what was left
            // runs again after it.
            Err(SyncError::Interrupted) => {
                self.schedule
                    .run_ended(RunEnd::Settled { follow_up: None }, now, jitter());
                self.schedule.look_again(now);
                return Next::Continue;
            }
            Err(SyncError::SignedOut) => {
                return Next::End(ConnectionEnd::SignedOut(SIGNED_OUT.to_owned()));
            }
            Err(error @ SyncError::VolumeUnavailable) => {
                return Next::End(ConnectionEnd::Attention(error.to_string()));
            }
            Err(SyncError::Unreachable(message)) => {
                self.schedule.run_ended(RunEnd::Unreachable, now, jitter());
                self.set_activity(Activity::Offline(message));
                return Next::Continue;
            }
            // Asking again at once would be refused again: as slowly as when Proton does not
            // answer, but shown as what it is.
            Err(error @ SyncError::Remote(_)) => {
                self.schedule.run_ended(RunEnd::Unreachable, now, jitter());
                self.set_activity(Activity::Error(error.to_string()));
                return Next::Continue;
            }
            Err(SyncError::State(message) | SyncError::Local(message)) => {
                self.schedule.run_ended(RunEnd::Failed, now, jitter());
                self.set_activity(Activity::Error(message));
                return Next::Continue;
            }
        };
        // The intents of the startup are settled once a run went through.
        self.recovery = Some(Recovery::default());
        let mut still_checking = 0;
        let mut shown: HashSet<String> = HashSet::new();
        let mut listed: Vec<serve::ShownProblem> = Vec::new();
        for problem in &problems {
            if let Problem::RemoteStillChecking(count) = problem {
                still_checking = *count;
                Log::debug(&format!(
                    "{count} change(s) in Proton Drive are still being checked"
                ));
                continue;
            }
            let line = problem.to_string();
            if !self.reported.contains(&line) {
                Log::warn(&format!("{}: {line}", problem.label()));
            }
            if shown.insert(line.clone()) {
                let about = problem.about();
                listed.push(serve::ShownProblem {
                    path: about.as_ref().and_then(|(path, _)| reported_path(path)),
                    reason: about.map_or_else(|| line.clone(), |(_, reason)| reason),
                    line,
                });
            }
        }
        self.reported = shown;
        // A folder that kept changing during the scan (the user at work) is scanned again in a
        // moment, even if no event comes; so is a run that did not settle.
        let retry_soon = problems.iter().find_map(|problem| match problem {
            Problem::LocalKeptChanging(_) => Some(self.schedule.timings().settle_limit),
            Problem::NotSettled => Some(self.schedule.timings().error_retry),
            Problem::Unsyncable { .. }
            | Problem::Failed { .. }
            | Problem::KeptChanging { .. }
            | Problem::Unreadable { .. }
            | Problem::LeftInTemporaries { .. }
            | Problem::UnchangedLeftInTemporaries { .. }
            | Problem::NotDurable { .. }
            | Problem::StuckLeftover { .. }
            | Problem::RemoteStillChecking(_)
            | Problem::NotExcluded { .. }
            | Problem::Unverified { .. } => None,
        });
        let follow_up = match self.follow_up() {
            Ok(follow_up) => [follow_up, retry_soon.map(|delay| now.plus(delay))]
                .into_iter()
                .flatten()
                .min(),
            Err(error) => {
                self.schedule.run_ended(RunEnd::Failed, now, jitter());
                self.set_activity(Activity::Error(error.to_string()));
                return Next::Continue;
            }
        };
        self.schedule
            .run_ended(RunEnd::Settled { follow_up }, now, jitter());
        let held_deletions = match outcome {
            Outcome::WaitingForConfirmation(mass) => mass.local + mass.remote,
            Outcome::UpToDate | Outcome::Incomplete => 0,
            // The roots are checked again from scratch (the local folder reopened, the remote
            // one resolved again by its path): a disk mounted again, a folder restored.
            Outcome::Stopped(problem) => {
                return Next::End(ConnectionEnd::Attention(root_problem(
                    problem,
                    &self.settings,
                )));
            }
        };
        self.publish(|snapshot| {
            // What failed is shown as a problem, not as work in progress.
            snapshot.planned.retain(|path| {
                !listed
                    .iter()
                    .any(|problem| problem.path.as_ref() == Some(path))
            });
            if outcome == Outcome::UpToDate {
                snapshot.planned.clear();
            }
            snapshot.problems = listed;
            snapshot.still_checking = still_checking;
            snapshot.held_deletions = held_deletions;
            snapshot.activity = Activity::Running;
        });
        // Another client may have moved an excluded folder.
        self.publish_exclusions();
        Next::Continue
    }

    /// One page of the stream, nothing written: is a run worth it?
    fn poll<R: RemoteDrive>(&mut self, drive: &mut R) -> Next {
        let cursor = match self.db.load_volume_state() {
            Ok(volume) => volume.and_then(|volume| volume.cursor),
            Err(error) => return Next::End(ConnectionEnd::Failed(error.to_string())),
        };
        let now = self.now();
        let Some(cursor) = cursor else {
            self.schedule.poll_ended(PollEnd::Changes, now, jitter());
            return Next::Continue;
        };
        let end = match drive.events_since(&cursor) {
            Ok(EventPage::Events { events, next, .. }) if events.is_empty() && next == cursor => {
                PollEnd::Nothing
            }
            Ok(_) | Err(EventsError::CursorRefused | EventsError::VolumeUnavailable) => {
                PollEnd::Changes
            }
            Err(EventsError::SignedOut) => {
                return Next::End(ConnectionEnd::SignedOut(SIGNED_OUT.to_owned()));
            }
            Err(EventsError::Unreachable(message)) => {
                self.set_activity(Activity::Offline(message));
                PollEnd::Unreachable
            }
            Err(EventsError::Failed(message)) => {
                self.set_activity(Activity::Error(format!("Proton Drive: {message}")));
                PollEnd::Unreachable
            }
        };
        let now = self.now();
        self.schedule.poll_ended(end, now, jitter());
        Next::Continue
    }

    /// One connection: the session opened, "My files" opened, the sync until something ends
    /// it; then the session kept until it is saved. `unreachable` (the failures to reach Proton
    /// in a row) starts again from 0 once "My files" is open.
    fn connection(
        &mut self,
        source: &SessionSource,
        local: &mut DiskFs,
        unreachable: &mut u32,
    ) -> ConnectionEnd {
        let timings = *self.schedule.timings();
        let tune = |policy: NetworkPolicy| NetworkPolicy {
            request_timeout: timings.request_timeout.unwrap_or(policy.request_timeout),
            backoff_base: timings.network_backoff.unwrap_or(policy.backoff_base),
            ..policy
        };
        // Never a keyring dialog popping up in the background: a locked keyring is waited out.
        let connected = match connect_with(source, &self.environment, Prompting::Never, &tune) {
            Ok(connected) => connected,
            Err(error) => {
                let reason = error.to_string();
                return match error.failure() {
                    ConnectFailure::SignedOut => ConnectionEnd::SignedOut(reason),
                    ConnectFailure::TryLater => ConnectionEnd::Attention(reason),
                    ConnectFailure::Failed => ConnectionEnd::Failed(reason),
                };
            }
        };
        let ended = match open_target(&connected) {
            Opened::Ended(ended) => ended,
            Opened::Ready(target) => {
                *unreachable = 0;
                self.connected(&target, local)
            }
        };
        // Whatever ended the connection, a session refreshed but not saved is not dropped with
        // it.
        let saved = self.keep_until_saved(&connected.client);
        let client = &connected.client;
        self.spent.traffic = traffic_sum(self.spent.traffic, client.api().traffic());
        self.spent.refreshes = self.spent.refreshes.saturating_add(client.refreshes());
        match saved {
            Waited::Stop => ConnectionEnd::Stop,
            Waited::Continue => ended,
        }
    }

    /// The sync while connected, until something ends it.
    fn connected(&mut self, target: &Target<'_>, local: &mut DiskFs) -> ConnectionEnd {
        let remote = &target.remote;
        let root = match resolve_path(
            remote.client,
            &remote.account,
            &remote.my_files,
            &self.settings.remote_display_path,
        ) {
            Ok(root) if root.folder().is_some() => root,
            Ok(_)
            | Err(ResolvePathError::NotFound { .. } | ResolvePathError::NotAFolder { .. }) => {
                return ConnectionEnd::Attention(root_problem(
                    RootProblem::RemoteRootMissing,
                    &self.settings,
                ));
            }
            Err(ResolvePathError::List(ListFolderError::Request(request))) => {
                return ended_by(&request);
            }
            Err(error) => return ConnectionEnd::Refused(error.to_string()),
        };
        if root.node().link_id.as_str() != &*self.settings.remote_root.link.0 {
            return ConnectionEnd::Attention(root_problem(
                RootProblem::RemoteRootChanged,
                &self.settings,
            ));
        }
        let mut drive = crate::remote::proton::ProtonDrive::new(
            remote.client,
            &remote.account,
            &remote.my_files,
            drive(remote, &target.reach),
            root,
        );
        Log::info("Connected to Proton Drive");
        let ended = loop {
            if self.stop.load(Ordering::SeqCst) || self.hold_while_paused() == Waited::Stop {
                break ConnectionEnd::Stop;
            }
            let now = self.now();
            let next = match self.schedule.due(now) {
                Some(Work::Run) => {
                    let next = self.run_sync(local, &mut drive);
                    self.log_stats(Step::Run, remote.client, drive.events_read());
                    next
                }
                Some(Work::Poll) => {
                    let next = self.poll(&mut drive);
                    self.log_stats(Step::Poll, remote.client, drive.events_read());
                    next
                }
                None => {
                    let until = self.schedule.next_wake();
                    match self.wait(until) {
                        Waited::Continue => Next::Continue,
                        Waited::Stop => Next::End(ConnectionEnd::Stop),
                    }
                }
            };
            if let Next::End(ended) = next {
                break ended;
            }
        };
        self.spent.events = events_sum(self.spent.events, drive.events_read());
        ended
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TimingsError {
    #[error("PDRIVE_DAEMON_TIMINGS is only for the tests, against a server on the loopback")]
    OutsideTests,
    #[error("PDRIVE_DAEMON_TIMINGS: {0}")]
    Parse(#[from] schedule::ParseTimingsError),
}

/// The daemon's delays: the defaults, or the tests' override.
fn timings(environment: &Environment) -> Result<Timings, TimingsError> {
    match &environment.daemon_timings {
        None => Ok(Timings::DEFAULT),
        // Short delays poll often: never against Proton's servers.
        Some(_) if environment.api_url.is_none() => Err(TimingsError::OutsideTests),
        Some(text) => Ok(schedule::parse_timings(&text.to_string_lossy())?),
    }
}

/// `SIGTERM` or `SIGINT`: the control thread stops at its next boundary; after `grace`, or at a
/// second signal, the process ends wherever it is — as a crash would, which every step of the
/// sync is made to survive (`DEVELOPER_GUIDE` § Crash recovery).
fn spawn_signals(
    stop: Arc<AtomicBool>,
    sender: Sender<Message>,
    notify_socket: Option<OsString>,
    grace: Duration,
) -> Result<(), SpawnSignalsError> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT])
        .map_err(SpawnSignalsError::Register)?;
    std::thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            let mut pending = signals.forever();
            if pending.next().is_none() {
                return;
            }
            // Raised before the message is sent: a wait that comes after the message was taken
            // still sees it.
            stop.store(true, Ordering::SeqCst);
            if let Err(error) = systemd::notify(notify_socket.as_deref(), NotifyState::Stopping) {
                Log::warn(&error.to_string());
            }
            Log::info("Stopping");
            let _ = sender.send(Message::Stop);
            let forced = std::thread::Builder::new()
                .name("stop-grace".to_owned())
                .spawn(move || {
                    std::thread::sleep(grace);
                    Log::warn(
                        "Stopping now: the action in progress is abandoned (it resumes at the \
                         next start)",
                    );
                    std::process::exit(0);
                });
            if forced.is_err() {
                std::process::exit(0);
            }
            if pending.next().is_some() {
                Log::warn("Stopping now (second signal)");
                std::process::exit(0);
            }
        })
        .map(|_| ())
        .map_err(SpawnSignalsError::Thread)
}

#[derive(Debug, thiserror::Error)]
enum SpawnSignalsError {
    #[error(transparent)]
    Register(std::io::Error),
    #[error(transparent)]
    Thread(std::io::Error),
}

#[derive(Debug, thiserror::Error)]
enum ListenError {
    #[error(transparent)]
    Bind(BindError),
    #[error(transparent)]
    Spawn(serve::SpawnError),
}

/// The control socket. Without `XDG_RUNTIME_DIR` there is none (`None`), and the sync goes on
/// without it (`pdrive status` then says the daemon is not running); a socket that cannot be
/// bound or served is an error, and the daemon does not start.
fn listen(
    environment: &Environment,
    context: serve::Context,
) -> Result<Option<PathBuf>, ListenError> {
    let socket = match crate::ipc::socket_path(environment.runtime_dir.as_deref()) {
        Ok(socket) => socket,
        Err(error) => {
            Log::warn(&format!("No control socket: {error}"));
            return Ok(None);
        }
    };
    let listener = crate::ipc::bind(&socket).map_err(ListenError::Bind)?;
    serve::spawn(listener, context).map_err(ListenError::Spawn)?;
    Ok(Some(socket))
}

/// `pdrive daemon`: returns when stopped (or when it cannot start at all).
#[expect(
    clippy::too_many_lines,
    reason = "the daemon's life in order: setup, threads, then the loop over connections"
)]
pub(crate) fn run(session_file: Option<PathBuf>, stats: Stats, environment: &Environment) -> Exit {
    let timings = match timings(environment) {
        Ok(timings) => timings,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Usage;
        }
    };
    // Without a session file, the keyring's: `pdrive login`, now or later (the daemon waits).
    let source = SessionSource::of(session_file, environment);
    // The instance lock is held for the daemon's whole life: `sync --once` and the diagnostic
    // commands that open the database are refused meanwhile.
    let db = match open_state(environment) {
        Ok(db) => db,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Failure;
        }
    };
    let settings = match db.load_settings() {
        Ok(Some(settings)) => settings,
        Ok(None) => {
            Log::error("Not set up: run `pdrive init --local <FOLDER> --remote <PATH>` first.");
            return Exit::Usage;
        }
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Failure;
        }
    };
    let data_home = match crate::local::trash::data_home(
        environment.data_home.as_deref(),
        environment.home.as_deref(),
    ) {
        Ok(data_home) => data_home,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Failure;
        }
    };
    let state_folder = match crate::state_folder(environment) {
        Ok(folder) => folder,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Failure;
        }
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    if let Err(error) = spawn_signals(
        Arc::clone(&stop),
        sender.clone(),
        environment.notify_socket.clone(),
        timings.stop_grace,
    ) {
        Log::error(&format!("Error: cannot handle SIGTERM: {error}"));
        return Exit::Failure;
    }
    let shared = Arc::new(serve::Shared::new(serve::Snapshot::starting()));
    let hold = Arc::new(AtomicBool::new(false));
    // Before READY=1: once systemd says the service is up, `pdrive status` reaches it.
    let socket = match listen(
        environment,
        serve::Context {
            shared: Arc::clone(&shared),
            sender: sender.clone(),
            hold: Arc::clone(&hold),
            state_folder,
            local_root: settings.local_root.clone(),
        },
    ) {
        Ok(socket) => socket,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Failure;
        }
    };
    let watched = sender;
    if let Err(error) = watch::spawn(
        settings.local_root.clone(),
        timings.max_watches,
        move |signal| watched.send(Message::Watch(signal)).is_ok(),
    ) {
        Log::error(&format!("Error: cannot start the inotify thread: {error}"));
        return Exit::Failure;
    }
    let started = std::time::Instant::now();
    let mut control = Control {
        db,
        environment: environment.clone(),
        schedule: Schedule::new(timings, Elapsed(Duration::ZERO)),
        receiver,
        stop,
        clock: DaemonClock {
            zone: crate::system_zone(),
        },
        started,
        wall_started: SystemTime::now(),
        last_look: (Duration::ZERO, Some(Duration::ZERO)),
        shared,
        hold,
        logged: headline_key(&Headline::Starting),
        reported: HashSet::new(),
        recovery: None,
        deletions: DeletionAllowance::AskFirst,
        wake: false,
        data_home: data_home.clone(),
        settings,
        stats,
        spent: Spent::default(),
    };
    control.publish_exclusions();
    // Up once the database is open and the settings read: a session or a folder that is not
    // there yet is a status (`Needs attention`) the daemon waits out, not a failed start that
    // systemd would restart in a loop.
    if let Err(error) = systemd::notify(environment.notify_socket.as_deref(), NotifyState::Ready) {
        Log::warn(&error.to_string());
    }
    Log::info(&format!(
        "pdrive {} syncs {} with {} in Proton Drive",
        env!("CARGO_PKG_VERSION"),
        control.settings.local_root.display(),
        control.settings.remote_display_path
    ));
    let mut unreachable: u32 = 0;
    loop {
        if control.hold_while_paused() == Waited::Stop {
            break;
        }
        let ended = match DiskFs::open(&control.settings.local_root, &data_home) {
            Err(OpenDiskFsError::Root { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                ConnectionEnd::Attention(root_problem(
                    RootProblem::LocalRootMissing,
                    &control.settings,
                ))
            }
            Err(error) => ConnectionEnd::Failed(error.to_string()),
            Ok(mut local) => {
                if let Err(error) = control.recover_once(&mut local) {
                    ConnectionEnd::Failed(error.to_string())
                } else {
                    control.connection(&source, &mut local, &mut unreachable)
                }
            }
        };
        let waited = match ended {
            ConnectionEnd::Stop => break,
            ConnectionEnd::SignedOut(reason) => {
                control.set_activity(Activity::NeedsAttention(reason));
                // Nothing works until the session is replaced (a new file, `pdrive login`): wait
                // for it to change, without ever trying the dead one again. The keyring's lock
                // is not held meanwhile, so that `pdrive login` can store the new session.
                let stamp = session_stamp(&source, &control.environment);
                let retry = control.schedule.timings().attention_retry;
                loop {
                    if control.sleep(retry) == Waited::Stop {
                        break Waited::Stop;
                    }
                    let now = session_stamp(&source, &control.environment);
                    if now != stamp && !matches!(now, SessionStamp::Keyring(None)) {
                        Log::info("The session changed: signing in again");
                        break Waited::Continue;
                    }
                }
            }
            ConnectionEnd::Unreachable(reason) => {
                control.set_activity(Activity::Offline(reason));
                unreachable = unreachable.saturating_add(1);
                let timings = *control.schedule.timings();
                control.sleep(schedule::offline_delay(
                    unreachable,
                    timings.offline_base,
                    timings.offline_cap,
                ))
            }
            ConnectionEnd::Refused(reason) => {
                control.set_activity(Activity::Error(reason));
                unreachable = unreachable.saturating_add(1);
                let timings = *control.schedule.timings();
                control.sleep(schedule::offline_delay(
                    unreachable,
                    timings.offline_base,
                    timings.offline_cap,
                ))
            }
            ConnectionEnd::Attention(reason) => {
                control.set_activity(Activity::NeedsAttention(reason));
                let retry = control.schedule.timings().attention_retry;
                control.sleep(retry)
            }
            ConnectionEnd::Failed(reason) => {
                control.set_activity(Activity::Error(reason));
                let retry = control.schedule.timings().error_retry;
                control.sleep(retry)
            }
        };
        if waited == Waited::Stop {
            break;
        }
        // Whatever happened while disconnected is looked at by the first run.
        let now = control.now();
        control.schedule.look_again(now);
    }
    if let Some(socket) = socket {
        // Only ours: a later daemon replaces a stale one anyway.
        let _ = crate::ipc::remove_socket(&socket);
    }
    Log::info("Stopped");
    Exit::Success
}
