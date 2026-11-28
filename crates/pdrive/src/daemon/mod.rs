//! `pdrive daemon` (ARCHITECTURE § 10, ticket 017): the sync, continuously, until `SIGTERM`.
//!
//! One **control** thread is the only one to touch the state database and the ports: it waits
//! for a message or for the next moment something is due ([`schedule`]), then runs the sync
//! (`sync_once`: local scan, remote refresh, plan, actions) or polls the event stream. Two
//! threads feed it through one `mpsc` channel: the **inotify** watcher (`local::watch`), which
//! drains the kernel's queue even while a transfer runs, and the **signals** thread (`SIGTERM`,
//! `SIGINT`). Transfers run in the control thread, one at a time (workers: ticket 022).
//!
//! Nothing is ever concluded from a failure: Proton not answering is `Offline`, polled with a
//! backoff, and the next run starts from what the database recorded. A stop leaves the intent of
//! the action in progress journaled; the next start resumes from it (`sync::recover`).
//!
//! The daemon writes its log on stderr, one line per event, prefixed with the `sd-daemon` level
//! (`<3>` error, `<4>` warning, `<6>` information, `<7>` debug) that journald reads. Never a
//! secret: the lines are the effects and problems of the sync (paths below the synced folder),
//! the status, and the errors of the ports, which carry no token.

pub mod schedule;
pub mod systemd;

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use pdrive_engine::guards::DeletionAllowance;
use pdrive_engine::{LocalPath, NodeName};
use pdrive_proton::account::{
    FetchUserInfoError, UnlockAccountKeysError, UnlockKeyChainError, fetch_user_info,
    unlock_account_keys,
};
use pdrive_proton::api::NetworkPolicy;
use pdrive_proton::drive::{
    ListFolderError, ListedNode, OpenMyFilesError, ResolvePathError, open_my_files, resolve_path,
};
use pdrive_proton::session::RequestError;

use crate::local::fs::{DiskFs, OpenDiskFsError};
use crate::local::watch::{self, Coverage, WatchSignal};
use crate::remote::{EventPage, EventsError, RemoteDrive};
use crate::state::{Settings, StateDb, UnixSeconds};
use crate::sync::{
    self, Boundary, Clock, Interrupt, Now, Outcome, Problem, Proceed, Recovery, Report, Retries,
    SyncError, SyncOptions,
};
use crate::{
    Environment, Exit, NO_TEST_FOLDER, Remote, SIGNED_OUT, connect_with, epoch, find_test_folder,
    local_time, open_state, root_problem_message, sandboxed,
};
use schedule::{Elapsed, PollEnd, RunEnd, Schedule, Timings, Work};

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

/// What the daemon shows of itself (`pdrive status` will read it, ticket 018).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Starting,
    UpToDate,
    /// Something is left for a moment: files still being written, remote changes to confirm,
    /// failed actions waiting for their retry.
    Syncing,
    Incomplete(usize),
    WaitingForConfirmation(usize),
    Offline(String),
    NeedsAttention(String),
    Error(String),
}

impl Status {
    fn show(&self) -> String {
        match self {
            Self::Starting => "Starting".to_owned(),
            Self::UpToDate => "Up to date".to_owned(),
            Self::Syncing => "Syncing".to_owned(),
            Self::Incomplete(problems) => {
                format!("Synced, except {}", crate::plural(*problems, "problem"))
            }
            Self::WaitingForConfirmation(deletions) => format!(
                "Waiting: {} need confirmation, nothing was deleted",
                crate::plural(*deletions, "deletion")
            ),
            Self::Offline(reason) => format!("Offline ({reason})"),
            Self::NeedsAttention(reason) => format!("Needs attention: {reason}"),
            Self::Error(reason) => format!("Error: {reason}"),
        }
    }
}

enum Message {
    Watch(WatchSignal),
    Stop,
}

/// The machine's clock, in its own time zone. It never sleeps: what the refresh would wait for
/// (the read delay) is left for a later run, at its moment ([`schedule`]).
struct DaemonClock {
    zone: local_time::Zone,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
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

/// A stop asked: the run ends before its next action (or its next write of the mirror), as a
/// crash would, its journal consistent. An action that already started is let finish, so that
/// what it did is recorded.
struct StopRequested(Arc<AtomicBool>);

impl Interrupt for StopRequested {
    fn at(&mut self, boundary: Boundary) -> Proceed {
        match boundary {
            Boundary::BeforeIntent | Boundary::BeforeMirrorWrite
                if self.0.load(Ordering::SeqCst) =>
            {
                Proceed::Crash
            }
            _ => Proceed::Continue,
        }
    }
}

/// Why the daemon left the synced state of a connection.
enum Ended {
    Stop,
    /// The session is gone: nothing works until it is replaced.
    SignedOut(String),
    /// Proton does not answer.
    Unreachable(String),
    /// Something only the user can fix (the root folder, the test folder, the account).
    Attention(String),
    /// The database or the local folder failed.
    Failed(String),
}

/// What a request error says about the connection.
fn ended_by(error: &RequestError) -> Ended {
    match error {
        RequestError::SessionExpired | RequestError::RefreshResponseUnreadable => {
            Ended::SignedOut(SIGNED_OUT.to_owned())
        }
        RequestError::Send(_) | RequestError::RefreshUnavailable(_) => {
            Ended::Unreachable(error.to_string())
        }
        RequestError::AccountUnavailable(_) | RequestError::SaveSession(_) => {
            Ended::Attention(error.to_string())
        }
    }
}

/// An opened "My files" and its test folder (the sandbox of an imported session).
struct Target {
    remote: Remote,
    test_folder: ListedNode,
}

/// Signs in with the session file and opens "My files" (about ten requests, once per
/// connection: the daemon then keeps the session and the keys).
fn open_target(
    session_file: &Path,
    environment: &Environment,
    timings: &Timings,
) -> Result<Target, Ended> {
    let tune = |policy: NetworkPolicy| NetworkPolicy {
        request_timeout: timings.request_timeout.unwrap_or(policy.request_timeout),
        backoff_base: timings.network_backoff.unwrap_or(policy.backoff_base),
        ..policy
    };
    let client = connect_with(Some(session_file.to_path_buf()), environment, &tune)
        .map_err(|message| Ended::SignedOut(message.trim_start_matches("Error: ").to_owned()))?;
    let user = fetch_user_info(&client).map_err(|error| match error {
        FetchUserInfoError::Request(request) => ended_by(&request),
        error => Ended::Unreachable(error.to_string()),
    })?;
    let account = unlock_account_keys(&client, &user.keys).map_err(|error| match error {
        UnlockAccountKeysError::Request(request) => ended_by(&request),
        UnlockAccountKeysError::KeyChain(UnlockKeyChainError::WrongKeyPassphrase) => {
            Ended::SignedOut(
                "the key passphrase of this session does not unlock the account keys; sign in \
                 again"
                    .to_owned(),
            )
        }
        error => Ended::Unreachable(error.to_string()),
    })?;
    let my_files = open_my_files(&client, &account).map_err(|error| match error {
        OpenMyFilesError::Request(request) => ended_by(&request),
        OpenMyFilesError::NoDriveVolume => Ended::Attention(error.to_string()),
        error => Ended::Unreachable(error.to_string()),
    })?;
    let remote = Remote {
        client,
        account,
        my_files,
    };
    let test_folder = match find_test_folder(&remote) {
        Ok(Some(folder)) => folder,
        Ok(None) => return Err(Ended::Attention(NO_TEST_FOLDER.to_owned())),
        Err(_) if remote.client.is_signed_out() => {
            return Err(Ended::SignedOut(SIGNED_OUT.to_owned()));
        }
        Err(message) => return Err(Ended::Unreachable(message)),
    };
    Ok(Target {
        remote,
        test_folder,
    })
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

/// What the session file is now, to notice when it is replaced.
fn file_stamp(path: &Path) -> Option<(u64, i64, i64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|metadata| {
        (
            metadata.ino(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.len(),
        )
    })
}

/// A number in 0..=400 for the ±20 % of the poll: from the kernel, or the middle without it.
fn jitter() -> u32 {
    let mut bytes = [0_u8; 4];
    match getrandom::fill(&mut bytes) {
        Ok(()) => u32::from_le_bytes(bytes) % 401,
        Err(_) => 200,
    }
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
    status: Status,
    /// The problems logged by the last run: a problem is logged when it appears, not at every
    /// run.
    reported: HashSet<String>,
    /// What the startup left for the first run that goes through.
    recovery: Option<Recovery>,
}

/// Why a wait ended early.
struct Stopping;

impl Control {
    fn now(&self) -> Elapsed {
        Elapsed(self.started.elapsed())
    }

    fn set_status(&mut self, status: Status) {
        if status != self.status {
            let line = format!("Status: {}", status.show());
            match &status {
                Status::Error(_) => Log::error(&line),
                Status::Offline(_) | Status::NeedsAttention(_) | Status::Incomplete(_) => {
                    Log::warn(&line);
                }
                Status::WaitingForConfirmation(_) => Log::warn(&format!(
                    "{line} (run `pdrive sync --once --allow-deletions` with the daemon stopped \
                     to move them to the trash)"
                )),
                Status::Starting | Status::UpToDate | Status::Syncing => Log::info(&line),
            }
            self.status = status;
        }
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

    fn handle(&mut self, message: Message) -> Result<(), Stopping> {
        let now = self.now();
        match message {
            Message::Stop => return Err(Stopping),
            Message::Watch(WatchSignal::Changed(paths)) => {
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
                    Coverage::RootUnwatched => {
                        Log::warn("The local folder cannot be watched (missing or unmounted)");
                    }
                    Coverage::Unavailable(reason) => Log::warn(&format!(
                        "inotify is unavailable ({reason}): changes are found by a full scan \
                         every {} s",
                        self.schedule.timings().unwatched_rescan.as_secs()
                    )),
                }
                self.schedule
                    .set_unwatched(!matches!(coverage, Coverage::Complete));
            }
        }
        Ok(())
    }

    /// Waits for a message until `until`, at most 10 s at a time so that the clocks are looked
    /// at even when nothing happens.
    fn wait(&mut self, until: Elapsed) -> Result<(), Stopping> {
        let timeout = until.since(self.now()).min(Duration::from_secs(10));
        match self.receiver.recv_timeout(timeout) {
            Ok(message) => self.handle(message)?,
            Err(RecvTimeoutError::Timeout) => {}
            // Both feeding threads gone: nothing will ever come; only the timers remain.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(timeout),
        }
        self.look_at_the_clocks();
        Ok(())
    }

    /// Waits `duration` (messages handled meanwhile: local changes are kept for later).
    fn pause(&mut self, duration: Duration) -> Result<(), Stopping> {
        let until = self.now().plus(duration);
        while self.now() < until {
            self.wait(until)?;
        }
        Ok(())
    }

    /// When the next run is due for what the last one left: a remote change to confirm, a
    /// failed action due again. Never sooner than the settle delay: a mark due now that the
    /// refresh could not read must not make the daemon spin.
    fn follow_up(&self) -> Result<Option<Elapsed>, String> {
        let now_unix = unix_now();
        let dirty = self.db.load_dirty().map_err(|error| error.to_string())?;
        let failures = self.db.load_failures().map_err(|error| error.to_string())?;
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

    /// The startup's recovery (ARCHITECTURE § 9), once per process, before any run.
    fn recover_once(&mut self, local: &mut DiskFs) -> Result<(), String> {
        if self.recovery.is_some() {
            return Ok(());
        }
        let now = self.clock.now();
        let recovery = sync::recover(&mut self.db, local, now, &mut |report| match report {
            Report::Done(effect) => Log::info(&effect.to_string()),
            Report::Problem(problem) => Log::warn(&format!("Not synced: {problem}")),
        })
        .map_err(|error| error.to_string())?;
        self.recovery = Some(recovery);
        Ok(())
    }

    /// One run of the sync. `Err` ends the connection.
    fn run_sync<R: RemoteDrive>(&mut self, local: &mut DiskFs, drive: &mut R) -> Result<(), Ended> {
        let now = self.now();
        let settling: HashSet<LocalPath> = self
            .schedule
            .settling(now)
            .iter()
            .filter_map(|path| engine_path(path))
            .collect();
        let held = !settling.is_empty();
        self.schedule.run_started(now);
        let options = SyncOptions {
            // Confirming a mass deletion needs the user: `pdrive resume --allow-deletions`
            // (ticket 018).
            deletions: DeletionAllowance::AskFirst,
            retries: Retries::WhenDue,
            settling,
        };
        let recovery = self.recovery.clone().unwrap_or_default();
        let mut problems: Vec<Problem> = Vec::new();
        let mut report = |report: Report| match report {
            Report::Done(effect) => Log::info(&effect.to_string()),
            Report::Problem(problem) => problems.push(problem),
        };
        let outcome = sync::sync_once(
            &mut self.db,
            &self.settings,
            local,
            drive,
            options,
            &recovery,
            &mut self.clock,
            &mut StopRequested(Arc::clone(&self.stop)),
            &mut report,
        );
        let now = self.now();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(SyncError::Interrupted) => return Err(Ended::Stop),
            Err(SyncError::SignedOut) => return Err(Ended::SignedOut(SIGNED_OUT.to_owned())),
            Err(error @ SyncError::VolumeUnavailable) => {
                return Err(Ended::Attention(error.to_string()));
            }
            Err(SyncError::Remote(message)) => {
                self.schedule.run_ended(RunEnd::Unreachable, now, jitter());
                self.set_status(Status::Offline(message));
                return Ok(());
            }
            Err(SyncError::State(message) | SyncError::Local(message)) => {
                self.schedule.run_ended(RunEnd::Failed, now, jitter());
                self.set_status(Status::Error(message));
                return Ok(());
            }
        };
        // The intents of the startup are settled once a run went through.
        self.recovery = Some(Recovery::default());
        let mut still_checking = false;
        let mut shown: HashSet<String> = HashSet::new();
        for problem in &problems {
            if let Problem::RemoteStillChecking(count) = problem {
                still_checking = true;
                Log::debug(&format!(
                    "{count} change(s) in Proton Drive are still being checked"
                ));
                continue;
            }
            let line = problem.to_string();
            if !self.reported.contains(&line) {
                Log::warn(&format!("Not synced: {line}"));
            }
            shown.insert(line);
        }
        self.reported = shown;
        // A folder that kept changing during the scan (the user at work) is scanned again in a
        // moment, even if no event comes; so is a run that did not settle.
        let retry_soon = problems.iter().find_map(|problem| match problem {
            Problem::LocalKeptChanging(_) => Some(self.schedule.timings().settle_limit),
            Problem::NotSettled => Some(self.schedule.timings().error_retry),
            _ => None,
        });
        let follow_up = match self.follow_up() {
            Ok(follow_up) => [follow_up, retry_soon.map(|delay| now.plus(delay))]
                .into_iter()
                .flatten()
                .min(),
            Err(message) => {
                self.schedule.run_ended(RunEnd::Failed, now, jitter());
                self.set_status(Status::Error(message));
                return Ok(());
            }
        };
        self.schedule
            .run_ended(RunEnd::Settled { follow_up }, now, jitter());
        let status = match outcome {
            Outcome::Incomplete if !self.reported.is_empty() => {
                Status::Incomplete(self.reported.len())
            }
            Outcome::Incomplete if still_checking || held || follow_up.is_some() => Status::Syncing,
            Outcome::UpToDate | Outcome::Incomplete => Status::UpToDate,
            Outcome::WaitingForConfirmation(mass) => {
                Status::WaitingForConfirmation(mass.local + mass.remote)
            }
            // The roots are checked again from scratch (the local folder reopened, the remote
            // one resolved again by its path): a disk mounted again, a folder restored.
            Outcome::Stopped(problem) => {
                return Err(Ended::Attention(
                    root_problem_message(problem, &self.settings)
                        .trim_start_matches("Error: ")
                        .to_owned(),
                ));
            }
        };
        self.set_status(status);
        Ok(())
    }

    /// One page of the stream, nothing written: is a run worth it?
    fn poll<R: RemoteDrive>(&mut self, drive: &mut R) -> Result<(), Ended> {
        let cursor = self
            .db
            .load_volume_state()
            .map_err(|error| Ended::Failed(error.to_string()))?
            .and_then(|volume| volume.cursor);
        let now = self.now();
        let Some(cursor) = cursor else {
            self.schedule.poll_ended(PollEnd::Changes, now, jitter());
            return Ok(());
        };
        let end = match drive.events_since(&cursor) {
            Ok(EventPage::Events { events, next, .. }) if events.is_empty() && next == cursor => {
                PollEnd::Nothing
            }
            Ok(_) | Err(EventsError::CursorRefused | EventsError::VolumeUnavailable) => {
                PollEnd::Changes
            }
            Err(EventsError::SignedOut) => return Err(Ended::SignedOut(SIGNED_OUT.to_owned())),
            Err(EventsError::Failed(message)) => {
                self.set_status(Status::Offline(message));
                PollEnd::Unreachable
            }
        };
        let now = self.now();
        self.schedule.poll_ended(end, now, jitter());
        Ok(())
    }

    /// The sync while connected, until something ends it.
    fn connected(&mut self, target: &Target, local: &mut DiskFs) -> Ended {
        let remote = &target.remote;
        let root = match resolve_path(
            &remote.client,
            &remote.account,
            &remote.my_files,
            &self.settings.remote_display_path,
        ) {
            Ok(root) if root.folder().is_some() => root,
            Ok(_)
            | Err(ResolvePathError::NotFound { .. } | ResolvePathError::NotAFolder { .. }) => {
                return Ended::Attention(
                    root_problem_message(
                        pdrive_engine::guards::RootProblem::RemoteRootMissing,
                        &self.settings,
                    )
                    .trim_start_matches("Error: ")
                    .to_owned(),
                );
            }
            Err(ResolvePathError::List(ListFolderError::Request(request))) => {
                return ended_by(&request);
            }
            Err(error) => return Ended::Unreachable(error.to_string()),
        };
        if root.node().link_id.as_str() != self.settings.remote_root.link.0 {
            return Ended::Attention(
                root_problem_message(
                    pdrive_engine::guards::RootProblem::RemoteRootChanged,
                    &self.settings,
                )
                .trim_start_matches("Error: ")
                .to_owned(),
            );
        }
        let mut drive = crate::remote::proton::ProtonDrive::new(
            &remote.client,
            &remote.account,
            &remote.my_files,
            sandboxed(remote, &target.test_folder),
            root,
        );
        Log::info("Connected to Proton Drive");
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ended::Stop;
            }
            let now = self.now();
            let done = match self.schedule.due(now) {
                Some(Work::Run) => self.run_sync(local, &mut drive),
                Some(Work::Poll) => self.poll(&mut drive),
                None => {
                    let until = self.schedule.next_wake();
                    match self.wait(until) {
                        Ok(()) => Ok(()),
                        Err(Stopping) => Err(Ended::Stop),
                    }
                }
            };
            if let Err(ended) = done {
                return ended;
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("PDRIVE_DAEMON_TIMINGS is only for the tests, against a server on the loopback")]
    TimingsOutsideTests,
    #[error("PDRIVE_DAEMON_TIMINGS: {0}")]
    Timings(#[from] schedule::ParseTimingsError),
}

/// The daemon's delays: the defaults, or the tests' override.
fn timings(environment: &Environment) -> Result<Timings, DaemonError> {
    match &environment.daemon_timings {
        None => Ok(Timings::DEFAULT),
        // Short delays poll often: never against Proton's servers.
        Some(_) if environment.api_url.is_none() => Err(DaemonError::TimingsOutsideTests),
        Some(text) => Ok(schedule::parse_timings(&text.to_string_lossy())?),
    }
}

/// `SIGTERM` or `SIGINT`: the control thread stops at its next boundary; after `grace`, or at a
/// second signal, the process ends wherever it is — as a crash would, which every step of the
/// sync is made to survive (ARCHITECTURE § 9).
fn spawn_signals(
    stop: Arc<AtomicBool>,
    sender: Sender<Message>,
    notify_socket: Option<OsString>,
    grace: Duration,
) -> std::io::Result<()> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT])?;
    std::thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            let mut pending = signals.forever();
            if pending.next().is_none() {
                return;
            }
            stop.store(true, Ordering::SeqCst);
            if let Err(error) = systemd::notify(notify_socket.as_deref(), "STOPPING=1") {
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
}

/// `pdrive daemon`: returns when stopped (or when it cannot start at all).
#[expect(
    clippy::too_many_lines,
    reason = "the daemon's life in order: setup, threads, then the loop over connections"
)]
pub fn run(session_file: Option<PathBuf>, environment: &Environment) -> Exit {
    let timings = match timings(environment) {
        Ok(timings) => timings,
        Err(error) => {
            Log::error(&format!("Error: {error}"));
            return Exit::Usage;
        }
    };
    let Some(session_file) =
        session_file.or_else(|| environment.session_file.clone().map(PathBuf::from))
    else {
        Log::error("Not signed in: pass --session-file <PATH> or set PDRIVE_SESSION_FILE.");
        return Exit::Usage;
    };
    // The instance lock is held for the daemon's whole life: `sync --once` and the diagnostic
    // commands that open the database are refused meanwhile.
    let db = match open_state(environment) {
        Ok(db) => db,
        Err(message) => {
            Log::error(&message);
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
    let watched = sender;
    if let Err(error) = watch::spawn(
        settings.local_root.clone(),
        timings.max_watches,
        move |signal| watched.send(Message::Watch(signal)).is_ok(),
    ) {
        Log::error(&format!("Error: cannot start the inotify thread: {error}"));
        return Exit::Failure;
    }
    let zone = std::fs::read(local_time::SYSTEM_ZONE_FILE)
        .ok()
        .and_then(|bytes| local_time::Zone::from_tzif(&bytes))
        .unwrap_or_else(local_time::Zone::utc);
    let started = std::time::Instant::now();
    let mut control = Control {
        db,
        environment: environment.clone(),
        schedule: Schedule::new(timings, Elapsed(Duration::ZERO)),
        receiver,
        stop,
        clock: DaemonClock { zone },
        started,
        wall_started: SystemTime::now(),
        last_look: (Duration::ZERO, Some(Duration::ZERO)),
        status: Status::Starting,
        reported: HashSet::new(),
        recovery: None,
        settings,
    };
    // Up once the database is open and the settings read: a session or a folder that is not
    // there yet is a status (`Needs attention`) the daemon waits out, not a failed start that
    // systemd would restart in a loop.
    if let Err(error) = systemd::notify(environment.notify_socket.as_deref(), "READY=1") {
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
        let ended = match DiskFs::open(&control.settings.local_root, &data_home) {
            Err(OpenDiskFsError::Root { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ended::Attention(
                    root_problem_message(
                        pdrive_engine::guards::RootProblem::LocalRootMissing,
                        &control.settings,
                    )
                    .trim_start_matches("Error: ")
                    .to_owned(),
                )
            }
            Err(error) => Ended::Failed(error.to_string()),
            Ok(mut local) => {
                let recovered = control.recover_once(&mut local);
                match recovered {
                    Err(message) => Ended::Failed(message),
                    Ok(()) => match open_target(
                        &session_file,
                        &control.environment,
                        control.schedule.timings(),
                    ) {
                        Err(ended) => ended,
                        Ok(target) => {
                            unreachable = 0;
                            control.connected(&target, &mut local)
                        }
                    },
                }
            }
        };
        let waited = match ended {
            Ended::Stop => break,
            Ended::SignedOut(reason) => {
                control.set_status(Status::NeedsAttention(reason));
                // Nothing works until the session is replaced: wait for the file to change.
                let stamp = file_stamp(&session_file);
                let retry = control.schedule.timings().attention_retry;
                loop {
                    if let Err(Stopping) = control.pause(retry) {
                        break Err(Stopping);
                    }
                    if file_stamp(&session_file) != stamp {
                        Log::info("The session file changed: signing in again");
                        break Ok(());
                    }
                }
            }
            Ended::Unreachable(reason) => {
                control.set_status(Status::Offline(reason));
                unreachable = unreachable.saturating_add(1);
                let timings = *control.schedule.timings();
                control.pause(schedule::offline_delay(
                    unreachable,
                    timings.offline_base,
                    timings.offline_cap,
                ))
            }
            Ended::Attention(reason) => {
                control.set_status(Status::NeedsAttention(reason));
                let retry = control.schedule.timings().attention_retry;
                control.pause(retry)
            }
            Ended::Failed(reason) => {
                control.set_status(Status::Error(reason));
                let retry = control.schedule.timings().error_retry;
                control.pause(retry)
            }
        };
        if waited.is_err() {
            break;
        }
        // Whatever happened while disconnected is looked at by the first run.
        let now = control.now();
        control.schedule.look_again(now);
    }
    Log::info("Stopped");
    Exit::Success
}
