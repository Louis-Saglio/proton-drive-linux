//! The orchestrator of a sync run: observe both sides, reconcile, run the plan action by action,
//! until a cycle has nothing left to do.
//!
//! A run is at most [`MAX_CYCLES`] cycles of: local scan → root guards → remote refresh →
//! reconcile (hash what the plan asks, then reconcile again before acting) → hold deletions →
//! execute. A subject replanned `MAX_REPLANS` times in one run (it keeps changing) is reported
//! and left for the next run.
//!
//! Every action follows the durability order intent → effect → transaction
//! (`docs/DEVELOPER_GUIDE.md § Crash recovery`): **(1)** its intent is journaled (a transaction of
//! its own), **(2)** its effect is attempted, its preconditions checked by the ports just before,
//! **(3)** one transaction records the result in `synced`, the mirror and the audit, and closes
//! the intent. A crash anywhere leaves a state the next run converges from: the startup
//! ([`recover`]) empties `.pdrive/tmp/` and settles the journal, and the next cycle re-observes
//! both sides entirely; the engine absorbs an effect done but not recorded (same content on both
//! sides, same place: adopted).
//!
//! The plan is disposable: a failed precondition (`Changed`, `Taken`…) is not an error but
//! "replan from a new observation"; the next cycle does. What fails for another reason is
//! recorded in `retry` and not tried again in the same run; its dependents are skipped, the rest
//! goes on. The `retry` failures of a vanished subject are removed: a forgotten row's in the
//! transaction that forgets it, the others at the first cycle of each run.
//!
//! Proton not answering a write (`Unreachable`) stops the run like an unanswered read (offline,
//! not an error): the intent is closed and its links marked to be read again, with no failure
//! counted, since the write may have taken place (the re-read or the events say so; a folder
//! created twice merges). An upload is `Unreachable` only before its commit; a commit with no
//! answer is `Unconfirmed`.
//!
//! The remote side is the mirror kept by the volume's event stream ([`remote_mirror`], whose
//! module doc holds the design and the safety invariants S1–S15): refreshed at the start of every
//! cycle, it is the engine's remote observation; a remote deletion is proven only by a verdict
//! read by ID, and no local deletion is carried out until the mirror is `Steady` (bootstrap and
//! `Refresh` hold them).
pub mod exclusion;
pub mod remote_mirror;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use pdrive_engine::guards::{
    DeletionAllowance, LocalRootState, MASS_DELETION_LIMIT, MassDeletion, RootProblem, check_roots,
    hold_deletions,
};
use pdrive_engine::{
    Action, ActionId, Completeness, Completion, ConflictLabel, ConflictTime, Exclusions,
    HashRequest, LinkId, LocalEntryId, LocalExpectation, LocalFileBinding, LocalFileState,
    LocalFolderBinding, LocalName, LocalObservation, LocalPath, NodeName, PlannedAction,
    RecordKind, RemoteBinding, RemoteFolderRef, RevisionId, RowPlace, RowRef, Sha1Digest, Subject,
    SyncedFile, SyncedId, SyncedKind, SyncedNode, SyncedParent, SyncedParentRef, SyncedTree,
    UnsyncableReason, reconcile,
};

use crate::local::scan::{HashPolicy, ScanError};
use crate::local::{
    CreateDirError, Durability, LocalFs, MoveError, OpenSourceError, PreviousVersion,
    PublishNewError, RenameToConflictCopyError, ReplaceError, SyncedVersion, TrashError,
    TrashExpectation,
};
use crate::remote::{self, ObserveRootError, RemoteDrive};
use crate::state::{
    AUDIT_RETENTION_SECONDS, AuditCause, AuditEntry, AuditEvent, ConflictCopyIntent, Generation,
    Intent, IntentId, IntentKind, MirrorFile, MirrorKind, MirrorName, MirrorNode, MirrorPresence,
    RetrySubject, Settings, SharedIds, StateDb, UnixSeconds, VacantSide, remote_observation,
};
use pdrive_engine::remote_decision::{Authenticity, DirtyReason, descendants};

/// Cycles of one run at most: a run converges in a few (hashes asked, conflict copies sent,
/// parked names resolved); one that does not settle stops and says so.
pub const MAX_CYCLES: usize = 20;

/// Times the same node may be replanned in one run (its precondition failed: it kept changing).
const MAX_REPLANS: u32 = 3;

/// The time of a run's actions: Unix seconds for the audit, local civil time for the names of
/// conflict copies and the trash's `DeletionDate=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    pub unix: UnixSeconds,
    pub local: ConflictTime,
}

pub trait Clock {
    fn now(&mut self) -> Now;

    /// Returns at `at` or later (a real clock sleeps; a test's clock moves on).
    fn wait_until(&mut self, at: UnixSeconds);
}

/// The points of an action where a crash leaves a distinct state (`docs/DEVELOPER_GUIDE.md §
/// Crash recovery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    BeforeIntent,
    BeforeEffect,
    AfterEffect,
    AfterTransaction,
    /// Around each transaction of the remote mirror's refresh (ingestion, examinations, reads).
    BeforeMirrorWrite,
    AfterMirrorWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proceed {
    Continue,
    /// Stop right here, as a crash would: nothing more is written.
    Crash,
}

/// Lets the tests stop a run at any boundary; a real run never stops.
pub trait Interrupt {
    fn at(&mut self, boundary: Boundary) -> Proceed;
}

pub struct Uninterrupted;

impl Interrupt for Uninterrupted {
    fn at(&mut self, _boundary: Boundary) -> Proceed {
        Proceed::Continue
    }
}

/// When an action that failed (recorded in `retry`) is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retries {
    /// At every run: `sync --once` runs because the user asked, now.
    EveryRun,
    /// Once its delay is over (`retry.next_attempt_at`): the daemon runs again by itself, often;
    /// an action not due yet is skipped, with everything that depends on it.
    WhenDue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions {
    /// `--allow-deletions`: the user confirmed a mass deletion.
    pub deletions: DeletionAllowance,
    pub retries: Retries,
    /// Files written to a moment ago (inotify): not uploaded in this run,
    /// they may still be being written. Empty for `sync --once`.
    pub settling: HashSet<LocalPath>,
}

impl SyncOptions {
    /// What `sync --once` runs with.
    #[must_use]
    pub fn once(deletions: DeletionAllowance) -> Self {
        Self {
            deletions,
            retries: Retries::EveryRun,
            settling: HashSet::new(),
        }
    }
}

/// What a run did, as it does it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Uploaded(LocalPath),
    UploadedRevision(LocalPath),
    Downloaded(LocalPath),
    DownloadedRevision(LocalPath),
    CreatedLocalFolder(LocalPath),
    CreatedRemoteFolder(LocalPath),
    MovedLocally {
        from: LocalPath,
        to: LocalPath,
    },
    MovedRemotely {
        from: String,
        to: String,
    },
    TrashedLocally {
        path: LocalPath,
        trashed_as: PathBuf,
    },
    /// Moved by another client into a folder excluded from the sync: still in Proton Drive, its
    /// local copy is in the trash.
    TrashedLocallyAsExcluded {
        path: LocalPath,
        trashed_as: PathBuf,
    },
    TrashedRemotely(String),
    ConflictCopy {
        path: LocalPath,
        copy: LocalPath,
    },
    /// Edited here while its new version was downloading: the edit kept beside it.
    EditKeptAsConflictCopy {
        path: LocalPath,
        copy: LocalPath,
    },
    /// The same, moved to the XDG trash because no conflict copy could be made.
    EditTrashed {
        path: LocalPath,
        trashed_as: PathBuf,
    },
    LeftoverTrashed {
        temporary: String,
        trashed_as: PathBuf,
    },
    /// Excluded from the sync (`pdrive exclude add`, finished at startup after a stop): it stays
    /// in Proton Drive; its local copy is in the trash (`None`: it was not on the disk any more).
    Excluded {
        path: LocalPath,
        trashed_as: Option<PathBuf>,
    },
}

impl fmt::Display for Effect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uploaded(path) => write!(formatter, "Uploaded {path}"),
            Self::UploadedRevision(path) => write!(formatter, "Uploaded a new version of {path}"),
            Self::Downloaded(path) => write!(formatter, "Downloaded {path}"),
            Self::DownloadedRevision(path) => {
                write!(formatter, "Downloaded a new version of {path}")
            }
            Self::CreatedLocalFolder(path) => write!(formatter, "Created folder {path}"),
            Self::CreatedRemoteFolder(path) => {
                write!(formatter, "Created folder {path} in Proton Drive")
            }
            Self::MovedLocally { from, to } => write!(formatter, "Moved {from} to {to}"),
            Self::MovedRemotely { from, to } => {
                write!(formatter, "Moved {from} to {to} in Proton Drive")
            }
            Self::TrashedLocally { path, .. } => write!(
                formatter,
                "Moved to the trash: {path} (deleted in Proton Drive)"
            ),
            Self::TrashedLocallyAsExcluded { path, .. } => write!(
                formatter,
                "Moved to the trash: {path} (moved in Proton Drive into a folder excluded from \
                 the sync, where it stays)"
            ),
            Self::TrashedRemotely(path) => write!(
                formatter,
                "Moved to Proton Drive's trash: {path} (deleted here)"
            ),
            Self::ConflictCopy { path, copy } => write!(
                formatter,
                "Conflict: {path} changed on both sides; this computer's version is now {copy}"
            ),
            Self::EditKeptAsConflictCopy { path, copy } => write!(
                formatter,
                "Conflict: {path} was edited while its new version downloaded; the edit is now \
                 {copy}"
            ),
            Self::EditTrashed { path, trashed_as } => write!(
                formatter,
                "Conflict: {path} was edited while its new version downloaded; the edit is in \
                 the trash as {}",
                trashed_as.display()
            ),
            Self::LeftoverTrashed {
                temporary,
                trashed_as,
            } => write!(
                formatter,
                "Moved to the trash: .pdrive/tmp/{temporary}, left by an interrupted download, \
                 as {}",
                trashed_as.display()
            ),
            Self::Excluded {
                path,
                trashed_as: Some(trashed_as),
            } => write!(
                formatter,
                "Excluded {path} from the sync: it stays in Proton Drive; the local copy is in \
                 the trash as {}",
                trashed_as.display()
            ),
            Self::Excluded {
                path,
                trashed_as: None,
            } => write!(
                formatter,
                "Excluded {path} from the sync: it stays in Proton Drive"
            ),
        }
    }
}

/// Something the user should know: not synced, or not yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    Unsyncable {
        path: String,
        reason: UnsyncableReason,
    },
    Failed {
        path: String,
        error: String,
    },
    /// Its precondition kept failing: it kept changing during the run.
    KeptChanging {
        path: String,
        reason: String,
    },
    Unreadable {
        path: String,
        reason: String,
    },
    LeftInTemporaries {
        path: LocalPath,
        reason: String,
    },
    /// The version a download replaced, the synced one, could not be removed.
    UnchangedLeftInTemporaries {
        path: LocalPath,
        reason: String,
    },
    /// Written, but the disk did not confirm it would survive a power cut.
    NotDurable {
        path: LocalPath,
        reason: String,
    },
    StuckLeftover {
        temporary: String,
        reason: String,
    },
    LocalKeptChanging(String),
    NotSettled,
    /// Remote changes not settled yet (an absence to confirm, a read that lags): the next run
    /// reads them again.
    RemoteStillChecking(usize),
    /// An exclusion stopped halfway and given up at startup: the folder is synced as before.
    NotExcluded {
        path: String,
        reason: String,
    },
    /// In Proton Drive, a node whose signatures do not verify against the account's own keys:
    /// synced as read, but pdrive writes nothing in or under a node whose key it cannot trust.
    Unverified {
        path: String,
        problem: String,
    },
}

fn reason_text(reason: UnsyncableReason) -> String {
    match reason {
        UnsyncableReason::LocalNameNotUtf8 => "its name is not valid UTF-8".to_owned(),
        UnsyncableReason::LocalUnsupported(kind) => {
            format!("pdrive does not sync this kind of file ({kind:?})")
        }
        UnsyncableReason::LocalFolderUnreadable => "this folder cannot be read".to_owned(),
        UnsyncableReason::RemoteNameUnsyncable(invalid) => {
            format!("its name in Proton Drive cannot be used on Linux ({invalid})")
        }
        UnsyncableReason::RemoteUndecryptable => {
            "it cannot be decrypted in Proton Drive".to_owned()
        }
        UnsyncableReason::ReservedName => "the name .pdrive is reserved by pdrive".to_owned(),
        UnsyncableReason::KindChanged => {
            "it is a file on one side and a folder on the other".to_owned()
        }
        UnsyncableReason::NameTaken => {
            "its name is taken by something pdrive leaves alone".to_owned()
        }
        UnsyncableReason::DeletionBlocked => {
            "deleted on one side, but the other side holds what pdrive cannot see or move"
                .to_owned()
        }
        UnsyncableReason::AbsentWhileAFolderIsUnreadable => {
            "missing here, but it may have been moved into a folder pdrive cannot read: it is \
             not deleted in Proton Drive until that folder can be read"
                .to_owned()
        }
        UnsyncableReason::NoConflictName => "no name is free for its conflict copy".to_owned(),
        UnsyncableReason::Stalled => "pdrive found no order to sync it in".to_owned(),
        UnsyncableReason::SelectiveSyncConflict => {
            "selective sync conflict: a folder of this name in Proton Drive is excluded from the \
             sync (rename this one, or include that folder again with `pdrive exclude remove`)"
                .to_owned()
        }
    }
}

impl Problem {
    /// What the line says before the problem: an unverified node is synced as read, only
    /// reported.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unverified { .. } => "Warning",
            Self::Unsyncable { .. }
            | Self::Failed { .. }
            | Self::KeptChanging { .. }
            | Self::Unreadable { .. }
            | Self::LeftInTemporaries { .. }
            | Self::UnchangedLeftInTemporaries { .. }
            | Self::NotDurable { .. }
            | Self::StuckLeftover { .. }
            | Self::LocalKeptChanging(_)
            | Self::NotSettled
            | Self::RemoteStillChecking(_)
            | Self::NotExcluded { .. } => "Not synced",
        }
    }

    /// The path a problem is about, as reported (relative to the synced folder), and why it is
    /// not synced, as `pdrive filestatus` shows it after `unsyncable`; `None` for a problem of the
    /// whole run.
    #[must_use]
    pub fn about(&self) -> Option<(String, String)> {
        match self {
            Self::Unsyncable { path, reason } => Some((path.clone(), reason_text(*reason))),
            Self::Failed { path, error } => Some((path.clone(), error.clone())),
            Self::KeptChanging { path, reason } => {
                Some((path.clone(), format!("{reason}; it kept changing")))
            }
            Self::Unreadable { path, reason } => {
                Some((path.clone(), format!("cannot be read: {reason}")))
            }
            Self::LeftInTemporaries { path, .. } => Some((
                path.to_string(),
                "the version edited during its download is in .pdrive/tmp".to_owned(),
            )),
            Self::UnchangedLeftInTemporaries { path, .. } => Some((
                path.to_string(),
                "the version it replaced is in .pdrive/tmp".to_owned(),
            )),
            Self::NotDurable { path, reason } => Some((
                path.to_string(),
                format!("written, but not confirmed on disk ({reason})"),
            )),
            Self::NotExcluded { path, reason } => Some((path.clone(), reason.clone())),
            Self::Unverified { path, problem } => Some((
                path.clone(),
                format!("not verified in Proton Drive: {problem}"),
            )),
            Self::StuckLeftover { .. }
            | Self::LocalKeptChanging(_)
            | Self::NotSettled
            | Self::RemoteStillChecking(_) => None,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsyncable { path, reason } => {
                write!(formatter, "{path}: unsyncable ({})", reason_text(*reason))
            }
            Self::Failed { path, error } => write!(formatter, "{path}: {error}"),
            Self::KeptChanging { path, reason } => {
                write!(
                    formatter,
                    "{path}: {reason}; it kept changing, try again later"
                )
            }
            Self::Unreadable { path, reason } => {
                write!(formatter, "{path}: cannot be read ({reason})")
            }
            Self::LeftInTemporaries { path, reason } => write!(
                formatter,
                "{path}: the version edited during its download could not be kept beside it \
                 ({reason}); it stays in .pdrive/tmp and goes to the trash at the next start"
            ),
            Self::UnchangedLeftInTemporaries { path, reason } => write!(
                formatter,
                "{path}: the version it replaced, the same as the previous version in Proton \
                 Drive, could not be removed ({reason}); it stays in .pdrive/tmp and goes to the \
                 trash at the next start"
            ),
            Self::NotDurable { path, reason } => write!(
                formatter,
                "{path}: written, but the disk did not confirm it ({reason}); a power cut now \
                 could undo it"
            ),
            Self::StuckLeftover { temporary, reason } => write!(
                formatter,
                ".pdrive/tmp/{temporary} could not be cleaned up ({reason})"
            ),
            Self::LocalKeptChanging(reason) => write!(formatter, "{reason}; try again later"),
            Self::NotSettled => write!(
                formatter,
                "the sync did not settle in {MAX_CYCLES} cycles; run it again"
            ),
            Self::RemoteStillChecking(count) => write!(
                formatter,
                "{count} change(s) in Proton Drive are still being checked; run the sync again \
                 in a minute"
            ),
            Self::NotExcluded { path, reason } => write!(
                formatter,
                "{path}: not excluded after all ({reason}); it stays synced"
            ),
            Self::Unverified { path, problem } => {
                write!(
                    formatter,
                    "{path}: not verified in Proton Drive ({problem})"
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Done(Effect),
    Problem(Problem),
    /// At each cycle, before its actions: the local paths they are about (both ends of a move),
    /// those skipped for now included (still being written, retry not due), not the deletions
    /// held for confirmation. What the daemon shows as `syncing` until each is done.
    Pending(Vec<LocalPath>),
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Both sides agree on everything pdrive can sync.
    UpToDate,
    /// Some things are not synced (reported).
    Incomplete,
    /// Deletions wait for the user's confirmation; the rest was synced.
    WaitingForConfirmation(MassDeletion),
    /// A root guard stopped everything: nothing was done.
    Stopped(RootProblem),
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// Stopped at a boundary by the test's [`Interrupt`], as a crash.
    #[error("interrupted")]
    Interrupted,
    #[error("signed out")]
    SignedOut,
    /// The volume's events are no longer accessible (code 2501): nothing was done.
    #[error(
        "the events of the Proton Drive volume are no longer accessible; nothing was synced \
         (the volume was deleted or is no longer shared with this account)"
    )]
    VolumeUnavailable,
    #[error("state database: {0}")]
    State(String),
    #[error("local folder: {0}")]
    Local(String),
    /// Proton did not answer: the daemon is `Offline`.
    #[error("Proton Drive: {0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: the daemon shows an `Error`.
    #[error("Proton Drive: {0}")]
    Remote(String),
}

/// Why a run stops: the errors of the runner's steps, which all stop it for the same reasons.
enum Halt {
    Interrupted,
    SignedOut,
    VolumeUnavailable,
    State(String),
    Local(String),
    Unreachable(String),
    Remote(String),
}

impl From<Halt> for SyncError {
    fn from(halt: Halt) -> Self {
        match halt {
            Halt::Interrupted => Self::Interrupted,
            Halt::SignedOut => Self::SignedOut,
            Halt::VolumeUnavailable => Self::VolumeUnavailable,
            Halt::State(message) => Self::State(message),
            Halt::Local(message) => Self::Local(message),
            Halt::Unreachable(message) => Self::Unreachable(message),
            Halt::Remote(message) => Self::Remote(message),
        }
    }
}

fn state(error: impl fmt::Display) -> Halt {
    Halt::State(error.to_string())
}

/// What became of one action.
enum Settled {
    Done,
    /// Its precondition failed: the plan is stale for this node.
    Replan(String),
    /// Failed otherwise: recorded, not tried again in this run.
    Failed(String),
    /// A report, no effect.
    Reported,
}

/// What [`Runner::attempt`] makes of an effect that did not happen.
enum Missed {
    Settled(Settled),
    /// Proton did not answer: the run stops.
    Unreachable(String),
}

/// Why an effect did not happen.
enum Effecting {
    Replan(String),
    /// Something holds the name: replan, and read again the link that holds it, when the server
    /// names it (a node the mirror does not show yet).
    Taken {
        reason: String,
        conflict: Option<LinkId>,
    },
    Failed(String),
    SignedOut,
    /// Proton did not answer: the run stops (offline). The write may have reached it.
    Unreachable(String),
}

/// The paths of an observation's entries, parents first.
fn entry_paths(observation: &LocalObservation) -> Vec<Option<LocalPath>> {
    let mut paths: Vec<Option<Vec<NodeName>>> = Vec::with_capacity(observation.entries().len());
    for entry in observation.entries() {
        let parent = match entry.parent {
            None => Some(Vec::new()),
            Some(parent) => paths.get(parent.0).cloned().flatten(),
        };
        paths.push(match (&entry.name, parent) {
            (LocalName::Valid(name), Some(mut path)) => {
                path.push(name.clone());
                Some(path)
            }
            _ => None,
        });
    }
    paths
        .into_iter()
        .map(|path| path.and_then(LocalPath::new))
        .collect()
}

/// Where a row's node is locally, from the rows.
fn row_path(rows: &HashMap<SyncedId, SyncedNode>, id: SyncedId) -> Option<LocalPath> {
    let mut components = Vec::new();
    let mut current = rows.get(&id)?;
    for _ in 0..=rows.len() {
        components.push(current.name.clone());
        match current.parent {
            SyncedParent::Root => {
                components.reverse();
                return LocalPath::new(components);
            }
            SyncedParent::Node(parent) => current = rows.get(&parent)?,
        }
    }
    None
}

fn shown(path: Option<LocalPath>) -> String {
    path.map_or_else(|| "(unknown path)".to_owned(), |path| path.to_string())
}

/// What a failed action is about.
fn retry_subject(action: &Action) -> Option<RetrySubject> {
    let row = |row: &RowRef, otherwise: RetrySubject| match row {
        RowRef::Existing(id) => RetrySubject::Synced(*id),
        RowRef::New => otherwise,
    };
    Some(match action {
        Action::Adopt { .. } | Action::Forget { .. } | Action::ReportUnsyncable { .. } => {
            return None;
        }
        Action::Upload { row: r, source, .. }
        | Action::CreateRemoteFolder { row: r, source, .. } => {
            row(r, RetrySubject::Local(source.clone()))
        }
        Action::Download { row: r, link, .. } | Action::CreateLocalFolder { row: r, link, .. } => {
            row(r, RetrySubject::Remote(link.clone()))
        }
        Action::UploadRevision { node, .. }
        | Action::DownloadRevision { node, .. }
        | Action::MoveLocal { node, .. }
        | Action::MoveRemote { node, .. }
        | Action::TrashLocal { node, .. }
        | Action::TrashRemote { node, .. } => RetrySubject::Synced(*node),
        Action::RenameLocalToConflictCopy {
            from, sets_aside, ..
        } => sets_aside.map_or_else(|| RetrySubject::Local(from.clone()), RetrySubject::Synced),
    })
}

/// What one cycle's actions share: the observations the plan was made from, and what the
/// earlier actions of the plan created.
struct Cycle<'c> {
    observation: &'c LocalObservation,
    paths: Vec<Option<LocalPath>>,
    label: ConflictLabel,
    now: Now,
    generation: Generation,
    /// Row and link written by each earlier action, for `CreatedBy` references.
    created: HashMap<ActionId, (SyncedId, LinkId)>,
    /// The folders excluded from the sync the plan was made with.
    exclusions: Exclusions,
}

struct Runner<'r, L: LocalFs, R: RemoteDrive> {
    db: &'r mut StateDb,
    settings: &'r Settings,
    local: &'r mut L,
    remote: &'r mut R,
    interrupt: &'r mut dyn Interrupt,
    report: &'r mut dyn FnMut(Report),
    /// The rows as committed so far, kept in step with the database.
    rows: HashMap<SyncedId, SyncedNode>,
    mirror: HashMap<LinkId, MirrorNode>,
    replans: HashMap<RetrySubject, u32>,
    exhausted: HashSet<RetrySubject>,
    /// Failed in an earlier run, and not to be tried again before this run ([`Retries::WhenDue`]).
    not_due: HashSet<RetrySubject>,
    /// Being written: not uploaded in this run.
    settling: HashSet<LocalPath>,
    reported: HashSet<String>,
}

impl<L: LocalFs, R: RemoteDrive> Runner<'_, L, R> {
    fn boundary(&mut self, boundary: Boundary) -> Result<(), Halt> {
        match self.interrupt.at(boundary) {
            Proceed::Continue => Ok(()),
            Proceed::Crash => Err(Halt::Interrupted),
        }
    }

    fn done(&mut self, effect: Effect) {
        (self.report)(Report::Done(effect));
    }

    /// Reports a problem once per run.
    fn problem(&mut self, problem: Problem) {
        if self.reported.insert(problem.to_string()) {
            (self.report)(Report::Problem(problem));
        }
    }

    fn root_link(&self) -> &LinkId {
        &self.settings.remote_root.link
    }

    /// Every node of the synced folder whose signatures do not verify, once per run.
    fn report_unverified(&mut self) {
        let mut unverified: Vec<Problem> = self
            .mirror
            .values()
            .filter(|node| node.presence == MirrorPresence::Active)
            .filter_map(|node| match &node.authenticity {
                Authenticity::Verified => None,
                Authenticity::Unverified(problem) => Some(Problem::Unverified {
                    path: self.subject_path_remote(&node.link),
                    problem: problem.clone(),
                }),
            })
            .collect();
        unverified.sort_by_key(ToString::to_string);
        for problem in unverified {
            self.problem(problem);
        }
    }

    /// Whether the mirror has a remote node in an excluded folder (or as one).
    fn in_exclusion(&self, link: &LinkId, exclusions: &Exclusions) -> bool {
        let mut current = link;
        for _ in 0..=self.mirror.len() {
            if exclusions.contains(current) {
                return true;
            }
            match self.mirror.get(current) {
                Some(node) if node.presence == MirrorPresence::Active => current = &node.parent,
                _ => return false,
            }
        }
        false
    }

    /// The local path of a remote folder: the root, or a synced folder.
    fn remote_folder_path(&self, folder: &LinkId) -> Option<Vec<NodeName>> {
        if folder == self.root_link() {
            return Some(Vec::new());
        }
        let row = self.rows.values().find(|row| row.remote == *folder)?;
        row_path(&self.rows, row.id).map(|path| path.components().to_vec())
    }

    fn remote_path(&self, place: &remote::RemotePlace) -> String {
        match self.remote_folder_path(&place.parent) {
            Some(mut components) => {
                components.push(place.name.clone());
                shown(LocalPath::new(components))
            }
            None => format!("(unknown folder)/{}", place.name),
        }
    }

    fn subject_path(&self, subject: &Subject, cycle: &Cycle<'_>) -> String {
        match subject {
            Subject::Local(entry) => shown(cycle.paths.get(entry.0).cloned().flatten()),
            Subject::Synced(id) => shown(row_path(&self.rows, *id)),
            Subject::Remote(link) => self.subject_path_remote(link),
        }
    }

    fn subject_path_remote(&self, link: &LinkId) -> String {
        let Some(node) = self.mirror.get(link) else {
            return format!("(remote node {})", link.0);
        };
        let name = match &node.name {
            MirrorName::Decrypted(name) => name.clone(),
            MirrorName::Undecryptable => "(name cannot be decrypted)".to_owned(),
        };
        match self.remote_folder_path(&node.parent) {
            Some(components) => components
                .iter()
                .map(NodeName::as_str)
                .chain(std::iter::once(name.as_str()))
                .collect::<Vec<_>>()
                .join("/"),
            None => format!("(in Proton Drive)/{name}"),
        }
    }

    fn synced_parent(parent: &SyncedParentRef, cycle: &Cycle<'_>) -> Option<SyncedParent> {
        match parent {
            SyncedParentRef::Root => Some(SyncedParent::Root),
            SyncedParentRef::Node(id) => Some(SyncedParent::Node(*id)),
            SyncedParentRef::CreatedBy(action) => cycle
                .created
                .get(action)
                .map(|(row, _)| SyncedParent::Node(*row)),
        }
    }

    fn remote_folder(folder: &RemoteFolderRef, cycle: &Cycle<'_>) -> Option<LinkId> {
        match folder {
            RemoteFolderRef::Link(link) => Some(link.clone()),
            RemoteFolderRef::CreatedBy(action) => {
                cycle.created.get(action).map(|(_, link)| link.clone())
            }
        }
    }

    fn remote_place(
        place: &pdrive_engine::RemotePlace,
        cycle: &Cycle<'_>,
    ) -> Option<remote::RemotePlace> {
        Some(remote::RemotePlace {
            parent: Self::remote_folder(&place.parent, cycle)?,
            name: place.name.clone(),
        })
    }

    /// The row an action writes, its parent resolved.
    fn row_write(
        row: RowRef,
        place: &RowPlace,
        link: &LinkId,
        kind: SyncedKind,
        cycle: &Cycle<'_>,
    ) -> Result<RowWrite, Halt> {
        let parent = Self::synced_parent(&place.parent, cycle)
            .ok_or_else(|| Halt::State("an action's parent row was never written".to_owned()))?;
        Ok(match row {
            RowRef::New => RowWrite::New {
                parent,
                name: place.name.clone(),
                link: link.clone(),
                kind,
            },
            // Both sides hold the node as written: a mark of a place to fill is over.
            RowRef::Existing(id) => RowWrite::Replace(SyncedNode {
                id,
                parent,
                name: place.name.clone(),
                remote: link.clone(),
                remote_binding: RemoteBinding::Bound,
                kind,
            }),
        })
    }

    /// The row of a synced file with new content, at its place.
    fn file_write(&self, node: SyncedId, file: SyncedFile) -> Result<RowWrite, Halt> {
        let current = self
            .rows
            .get(&node)
            .cloned()
            .ok_or_else(|| Halt::State(format!("synced row {} vanished", node.0)))?;
        Ok(RowWrite::Replace(SyncedNode {
            kind: SyncedKind::File(file),
            ..current
        }))
    }

    /// Step 1 of the durability order (module doc), then the effect: the intent is journaled (a
    /// transaction of its own), `effect` runs; if it did not happen, the intent is closed and a
    /// failure counted, and the result is what became of the action. Proton not answering stops the
    /// run the same way, without a failure counted: the action is tried again as soon as Proton
    /// answers.
    fn attempt<T>(
        &mut self,
        intent: &Intent,
        subject: &RetrySubject,
        path: &str,
        now: Now,
        effect: impl FnOnce(&mut Self) -> Result<T, Effecting>,
    ) -> Result<Result<(IntentId, T), Settled>, Halt> {
        self.attempt_vacating(intent, None, subject, path, now, effect)
    }

    /// [`Self::attempt`] for a folder put back where it was deleted: the rows it `vacates` are
    /// marked so in the intent's transaction, before the effect. Whatever stops
    /// the run after the folder's own row is rewritten, what it held stays a place pdrive must
    /// fill, never a deletion; and a folder found at the place of a row so marked is the one
    /// pdrive was creating.
    fn attempt_vacating<T>(
        &mut self,
        intent: &Intent,
        vacates: Option<Vacates<'_>>,
        subject: &RetrySubject,
        path: &str,
        now: Now,
        effect: impl FnOnce(&mut Self) -> Result<T, Effecting>,
    ) -> Result<Result<(IntentId, T), Settled>, Halt> {
        self.boundary(Boundary::BeforeIntent)?;
        let id = {
            let transaction = self.db.begin().map_err(state)?;
            let id = transaction.record_intent(intent).map_err(state)?;
            if let Some(vacates) = vacates {
                for row in vacates.rows {
                    transaction.mark_vacant(*row, vacates.side).map_err(state)?;
                }
            }
            transaction.commit().map_err(state)?;
            id
        };
        if let Some(vacates) = vacates {
            for row in vacates.rows {
                if let Some(node) = self.rows.get_mut(row) {
                    match vacates.side {
                        VacantSide::Local => match &mut node.kind {
                            SyncedKind::Folder { local } => *local = LocalFolderBinding::Vacant,
                            SyncedKind::File(file) => file.local = LocalFileBinding::SetAside,
                        },
                        VacantSide::Remote => node.remote_binding = RemoteBinding::Vacant,
                    }
                }
            }
        }
        self.boundary(Boundary::BeforeEffect)?;
        let mut reread: Vec<LinkId> = intent.remote.clone();
        let outcome = match effect(self) {
            Ok(done) => return Ok(Ok((id, done))),
            Err(Effecting::SignedOut) => return Err(Halt::SignedOut),
            Err(Effecting::Replan(reason)) => Missed::Settled(Settled::Replan(reason)),
            Err(Effecting::Taken { reason, conflict }) => {
                reread.extend(conflict);
                Missed::Settled(Settled::Replan(reason))
            }
            Err(Effecting::Failed(error)) => Missed::Settled(Settled::Failed(error)),
            Err(Effecting::Unreachable(reason)) => Missed::Unreachable(reason),
        };
        self.boundary(Boundary::AfterEffect)?;
        let transaction = self.db.begin().map_err(state)?;
        // Closed even when Proton did not answer, rather than left to the next startup's
        // recovery: a daemon runs again in the same process once Proton answers, and what the
        // write may have done must be read again by then.
        transaction.close_intent(id).map_err(state)?;
        // What the effect found otherwise than the mirror said (or may have done, its answer
        // lost) is read again by ID at the next refresh.
        for link in &reread {
            transaction
                .mark_dirty(link, DirtyReason::Verify, now.unix)
                .map_err(state)?;
        }
        if let Missed::Settled(Settled::Failed(error)) = &outcome {
            transaction
                .record_failure(subject, path, error, now.unix)
                .map_err(state)?;
        }
        transaction.commit().map_err(state)?;
        self.boundary(Boundary::AfterTransaction)?;
        match outcome {
            Missed::Settled(settled) => Ok(Err(settled)),
            Missed::Unreachable(reason) => Err(Halt::Unreachable(reason)),
        }
    }

    /// Step 3 of the durability order after an effect that happened (or none, for an adoption): one
    /// transaction writes the result, closes the intent and forgets the failures of `subject`; then
    /// the in-memory copies follow. Returns the row written, if any.
    fn commit_result(
        &mut self,
        intent: Option<IntentId>,
        subject: Option<&RetrySubject>,
        writes: Writes,
    ) -> Result<Option<SyncedId>, Halt> {
        self.boundary(Boundary::AfterEffect)?;
        // A forgotten row's verdict goes with it; a node still active in Proton Drive stays in
        // the mirror (moved into an excluded folder: it is synced again if the folder is
        // included again). What pdrive itself trashed leaves it (`unmirrors`).
        let mut forgotten_links: Vec<LinkId> = writes
            .forgets
            .iter()
            .filter_map(|id| self.rows.get(id))
            .map(|row| row.remote.clone())
            .filter(|link| {
                self.mirror
                    .get(link)
                    .is_some_and(|node| node.presence != MirrorPresence::Active)
            })
            .chain(
                writes
                    .unmirrors
                    .iter()
                    .filter(|link| self.mirror.contains_key(*link))
                    .cloned(),
            )
            .collect();
        forgotten_links.sort();
        forgotten_links.dedup();
        // The place a row is written at is synced: a failure of a new entry there is over.
        let settled = writes.row.as_ref().and_then(|row| {
            let (parent, name) = match row {
                RowWrite::New { parent, name, .. } => (*parent, name),
                RowWrite::Replace(node) => (node.parent, &node.name),
            };
            let mut components = match parent {
                SyncedParent::Root => Vec::new(),
                SyncedParent::Node(id) => row_path(&self.rows, id)?.components().to_vec(),
            };
            components.push(name.clone());
            LocalPath::new(components)
        });
        let transaction = self.db.begin().map_err(state)?;
        let written = match &writes.row {
            None => None,
            Some(RowWrite::New {
                parent,
                name,
                link,
                kind,
            }) => Some(
                transaction
                    .insert_synced(*parent, name, link, kind)
                    .map_err(state)?,
            ),
            Some(RowWrite::Replace(node)) => {
                transaction.replace_synced(node).map_err(state)?;
                Some(node.id)
            }
        };
        for id in &writes.forgets {
            transaction.delete_synced(*id).map_err(state)?;
            // Its failures go with it: a later row may take its ID.
            transaction
                .clear_failure(&RetrySubject::Synced(*id))
                .map_err(state)?;
        }
        for link in &forgotten_links {
            transaction.delete_mirror_node(link).map_err(state)?;
        }
        if let Some(audit) = &writes.audit {
            transaction.record_audit(audit).map_err(state)?;
        }
        if let Some(node) = &writes.mirror {
            transaction.save_mirror_node(node).map_err(state)?;
        }
        if let Some(intent) = intent {
            transaction.close_intent(intent).map_err(state)?;
        }
        if let Some(subject) = subject {
            transaction.clear_failure(subject).map_err(state)?;
        }
        if let Some(path) = settled {
            transaction
                .clear_failure(&RetrySubject::Local(path))
                .map_err(state)?;
        }
        transaction.commit().map_err(state)?;
        match (writes.row, written) {
            (
                Some(RowWrite::New {
                    parent,
                    name,
                    link,
                    kind,
                }),
                Some(id),
            ) => {
                self.rows.insert(
                    id,
                    SyncedNode {
                        id,
                        parent,
                        name,
                        remote: link,
                        remote_binding: RemoteBinding::Bound,
                        kind,
                    },
                );
            }
            (Some(RowWrite::Replace(node)), _) => {
                self.rows.insert(node.id, node);
            }
            _ => {}
        }
        for id in &writes.forgets {
            self.rows.remove(id);
        }
        for link in forgotten_links {
            self.mirror.remove(&link);
        }
        if let Some(node) = writes.mirror {
            self.mirror.insert(node.link.clone(), node);
        }
        self.boundary(Boundary::AfterTransaction)?;
        Ok(written)
    }

    /// Records the row and link an action created, for the `CreatedBy` references after it.
    fn created(cycle: &mut Cycle<'_>, action: ActionId, row: Option<SyncedId>, link: &LinkId) {
        if let Some(row) = row {
            cycle.created.insert(action, (row, link.clone()));
        }
    }

    fn mirror_node(
        place: &remote::RemotePlace,
        link: &LinkId,
        kind: MirrorKind,
        generation: Generation,
    ) -> MirrorNode {
        MirrorNode {
            link: link.clone(),
            parent: place.parent.clone(),
            name: MirrorName::Decrypted(place.name.as_str().to_owned()),
            kind,
            presence: MirrorPresence::Active,
            seen_generation: generation,
            // Written by pdrive itself, which writes only where the key chain is the account's.
            authenticity: Authenticity::Verified,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per action of the plan, each the whole durability order for that action"
    )]
    fn run_action(
        &mut self,
        planned: &PlannedAction,
        cycle: &mut Cycle<'_>,
    ) -> Result<Settled, Halt> {
        let now = cycle.now;
        let subject = retry_subject(&planned.action);
        let generation = cycle.generation;
        match &planned.action {
            Action::ReportUnsyncable { subject, reason } => {
                let path = self.subject_path(subject, cycle);
                self.problem(Problem::Unsyncable {
                    path,
                    reason: *reason,
                });
                Ok(Settled::Reported)
            }
            Action::Adopt { row, record } => {
                let kind = match &record.kind {
                    RecordKind::Folder { local } => SyncedKind::Folder {
                        local: LocalFolderBinding::Bound(*local),
                    },
                    RecordKind::File {
                        local,
                        sha1,
                        revision,
                    } => SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(*local),
                        sha1: *sha1,
                        revision: revision.clone(),
                    }),
                };
                let row = Self::row_write(*row, &record.place, &record.remote, kind, cycle)?;
                let written = self.commit_result(
                    None,
                    None,
                    Writes {
                        row: Some(row),
                        ..Writes::default()
                    },
                )?;
                Self::created(cycle, planned.id, written, &record.remote);
                Ok(Settled::Done)
            }
            Action::Forget { node } => {
                self.commit_result(
                    None,
                    None,
                    Writes {
                        forgets: vec![*node],
                        ..Writes::default()
                    },
                )?;
                Ok(Settled::Done)
            }
            Action::Upload {
                row,
                source,
                expected,
                destination,
                place,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let Some(at) = Self::remote_place(destination, cycle) else {
                    return Ok(Settled::Replan(NOT_THERE_YET.to_owned()));
                };
                let intent = Intent {
                    kind: IntentKind::Upload,
                    local: vec![source.clone()],
                    remote: Vec::new(),
                };
                let attempt =
                    self.attempt(&intent, &subject, &source.to_string(), now, |runner| {
                        runner.upload(source, expected, |remote, reader| {
                            remote
                                .upload(
                                    &at,
                                    reader,
                                    expected.signature.size,
                                    expected.signature.modified,
                                )
                                .map_err(|error| match error {
                                    remote::UploadError::NameTaken { conflict } => {
                                        Effecting::Taken {
                                            reason: "the name is taken".to_owned(),
                                            conflict,
                                        }
                                    }
                                    remote::UploadError::Changed
                                    | remote::UploadError::SourceChanged => {
                                        Effecting::Replan(error.to_string())
                                    }
                                    remote::UploadError::SignedOut => Effecting::SignedOut,
                                    remote::UploadError::Unreachable(reason) => {
                                        Effecting::Unreachable(reason)
                                    }
                                    remote::UploadError::Busy
                                    | remote::UploadError::Unconfirmed(_)
                                    | remote::UploadError::Failed(_) => {
                                        Effecting::Failed(error.to_string())
                                    }
                                })
                        })
                    })?;
                let (intent, (uploaded, local)) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = Self::row_write(
                    *row,
                    place,
                    &uploaded.link,
                    SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(local),
                        sha1: uploaded.sha1,
                        revision: uploaded.revision.clone(),
                    }),
                    cycle,
                )?;
                let mirror = Self::mirror_node(
                    &at,
                    &uploaded.link,
                    MirrorKind::File(MirrorFile {
                        revision: uploaded.revision.clone(),
                        previous_revision: None,
                        size: Some(expected.signature.size),
                        sha1: Some(uploaded.sha1),
                    }),
                    generation,
                );
                let written = self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        mirror: Some(mirror),
                        ..Writes::default()
                    },
                )?;
                Self::created(cycle, planned.id, written, &uploaded.link);
                self.done(Effect::Uploaded(source.clone()));
                Ok(Settled::Done)
            }
            Action::UploadRevision {
                node,
                source,
                expected,
                link,
                expected_revision,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let intent = Intent {
                    kind: IntentKind::UploadRevision,
                    local: vec![source.clone()],
                    remote: vec![link.clone()],
                };
                let attempt =
                    self.attempt(&intent, &subject, &source.to_string(), now, |runner| {
                        let parent = runner.mirror_parent(link)?;
                        runner.upload(source, expected, |remote, reader| {
                            remote
                                .upload_revision(
                                    link,
                                    &parent,
                                    expected_revision,
                                    reader,
                                    expected.signature.size,
                                    expected.signature.modified,
                                )
                                .map_err(|error| match error {
                                    remote::UploadRevisionError::RevisionChanged
                                    | remote::UploadRevisionError::Changed
                                    | remote::UploadRevisionError::SourceChanged => {
                                        Effecting::Replan(error.to_string())
                                    }
                                    remote::UploadRevisionError::SignedOut => Effecting::SignedOut,
                                    remote::UploadRevisionError::Unreachable(reason) => {
                                        Effecting::Unreachable(reason)
                                    }
                                    remote::UploadRevisionError::Busy
                                    | remote::UploadRevisionError::Unconfirmed(_)
                                    | remote::UploadRevisionError::Failed(_) => {
                                        Effecting::Failed(error.to_string())
                                    }
                                })
                        })
                    })?;
                let (intent, (uploaded, local)) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = self.file_write(
                    *node,
                    SyncedFile {
                        local: LocalFileBinding::Bound(local),
                        sha1: uploaded.sha1,
                        revision: uploaded.revision.clone(),
                    },
                )?;
                let mirror = self.mirror.get(link).map(|mirrored| MirrorNode {
                    kind: MirrorKind::File(MirrorFile {
                        revision: uploaded.revision.clone(),
                        previous_revision: match &mirrored.kind {
                            MirrorKind::File(file) => Some(file.revision.clone()),
                            MirrorKind::Folder(_) => None,
                        },
                        size: Some(expected.signature.size),
                        sha1: Some(uploaded.sha1),
                    }),
                    ..mirrored.clone()
                });
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        mirror,
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::UploadedRevision(source.clone()));
                Ok(Settled::Done)
            }
            Action::Download {
                row,
                link,
                revision,
                destination,
                place,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let intent = Intent {
                    kind: IntentKind::Download,
                    local: vec![destination.clone()],
                    remote: vec![link.clone()],
                };
                let attempt =
                    self.attempt(&intent, &subject, &destination.to_string(), now, |runner| {
                        let (temp, sha1) = runner.download(link, revision)?;
                        let local = runner.local.publish_new(temp, destination).map_err(
                            |error| match error {
                                PublishNewError::Taken(_) | PublishNewError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (PublishNewError::Reserved(_)
                                | PublishNewError::Io { .. }) => {
                                    Effecting::Failed(error.to_string())
                                }
                            },
                        )?;
                        Ok((local, sha1))
                    })?;
                let (intent, (published, sha1)) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = Self::row_write(
                    *row,
                    place,
                    link,
                    SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(published.state),
                        sha1,
                        revision: revision.clone(),
                    }),
                    cycle,
                )?;
                let written = self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        ..Writes::default()
                    },
                )?;
                Self::created(cycle, planned.id, written, link);
                self.done(Effect::Downloaded(destination.clone()));
                if let Durability::Unconfirmed { reason } = published.durability {
                    self.problem(Problem::NotDurable {
                        path: destination.clone(),
                        reason,
                    });
                }
                Ok(Settled::Done)
            }
            Action::DownloadRevision {
                node,
                link,
                revision,
                destination,
                expected,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let intent = Intent {
                    kind: IntentKind::DownloadRevision,
                    local: vec![destination.clone()],
                    remote: vec![link.clone()],
                };
                let label = cycle.label.clone();
                // The version that leaves is removed only if its content is the row's: the
                // engine plans this only when the local file still holds the synced content.
                let synced = SyncedVersion {
                    state: *expected,
                    sha1: match self.rows.get(node).map(|row| &row.kind) {
                        Some(SyncedKind::File(file)) => Some(file.sha1),
                        Some(SyncedKind::Folder { .. }) | None => None,
                    },
                };
                let attempt =
                    self.attempt(&intent, &subject, &destination.to_string(), now, |runner| {
                        let (temp, sha1) = runner.download(link, revision)?;
                        let replaced = runner
                            .local
                            .replace(temp, destination, &synced, &label)
                            .map_err(|error| match error {
                                ReplaceError::TargetChanged(_) | ReplaceError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (ReplaceError::Reserved(_) | ReplaceError::Io { .. }) => {
                                    Effecting::Failed(error.to_string())
                                }
                            })?;
                        Ok((replaced, sha1))
                    })?;
                let (intent, (replaced, sha1)) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let audit = match &replaced.previous {
                    PreviousVersion::KeptAsConflictCopy { copy, .. } => {
                        Some(AuditEvent::ConflictCopy { copy: copy.clone() })
                    }
                    PreviousVersion::Trashed(trashed) => Some(AuditEvent::TrashedLocally {
                        trashed_as: trashed.trashed_as.clone(),
                    }),
                    PreviousVersion::Removed
                    | PreviousVersion::UnchangedLeftInTemporaries { .. }
                    | PreviousVersion::LeftInTemporaries { .. } => None,
                }
                .map(|event| AuditEntry {
                    at: now.unix,
                    subject: PathBuf::from(destination.to_string()),
                    event,
                    cause: AuditCause::EditedDuringDownload,
                });
                let row = self.file_write(
                    *node,
                    SyncedFile {
                        local: LocalFileBinding::Bound(replaced.state),
                        sha1,
                        revision: revision.clone(),
                    },
                )?;
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        audit,
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::DownloadedRevision(destination.clone()));
                if let Durability::Unconfirmed { reason } = replaced.durability {
                    self.problem(Problem::NotDurable {
                        path: destination.clone(),
                        reason,
                    });
                }
                match replaced.previous {
                    PreviousVersion::KeptAsConflictCopy { copy } => {
                        self.done(Effect::EditKeptAsConflictCopy {
                            path: destination.clone(),
                            copy,
                        });
                    }
                    PreviousVersion::Trashed(trashed) => self.done(Effect::EditTrashed {
                        path: destination.clone(),
                        trashed_as: trashed.trashed_as,
                    }),
                    PreviousVersion::LeftInTemporaries { reason } => {
                        self.problem(Problem::LeftInTemporaries {
                            path: destination.clone(),
                            reason,
                        });
                    }
                    PreviousVersion::UnchangedLeftInTemporaries { reason } => {
                        self.problem(Problem::UnchangedLeftInTemporaries {
                            path: destination.clone(),
                            reason,
                        });
                    }
                    PreviousVersion::Removed => {}
                }
                Ok(Settled::Done)
            }
            Action::CreateLocalFolder {
                row,
                link,
                destination,
                place,
                vacates,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let intent = Intent {
                    kind: IntentKind::CreateLocalFolder,
                    local: vec![destination.clone()],
                    remote: vec![link.clone()],
                };
                let vacates = Vacates {
                    rows: vacates,
                    side: VacantSide::Local,
                };
                let attempt = self.attempt_vacating(
                    &intent,
                    Some(vacates),
                    &subject,
                    &destination.to_string(),
                    now,
                    |runner| {
                        runner
                            .local
                            .create_dir(destination)
                            .map_err(|error| match error {
                                CreateDirError::Taken(_) | CreateDirError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (CreateDirError::Reserved(_)
                                | CreateDirError::Io { .. }) => {
                                    Effecting::Failed(error.to_string())
                                }
                            })
                    },
                )?;
                let (intent, identity) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = Self::row_write(
                    *row,
                    place,
                    link,
                    SyncedKind::Folder {
                        local: LocalFolderBinding::Bound(identity),
                    },
                    cycle,
                )?;
                let written = self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        ..Writes::default()
                    },
                )?;
                Self::created(cycle, planned.id, written, link);
                self.done(Effect::CreatedLocalFolder(destination.clone()));
                Ok(Settled::Done)
            }
            Action::CreateRemoteFolder {
                row,
                source,
                identity,
                destination,
                place,
                vacates,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let Some(at) = Self::remote_place(destination, cycle) else {
                    return Ok(Settled::Replan(NOT_THERE_YET.to_owned()));
                };
                let intent = Intent {
                    kind: IntentKind::CreateRemoteFolder,
                    local: vec![source.clone()],
                    remote: Vec::new(),
                };
                let vacates = Vacates {
                    rows: vacates,
                    side: VacantSide::Remote,
                };
                let attempt = self.attempt_vacating(
                    &intent,
                    Some(vacates),
                    &subject,
                    &source.to_string(),
                    now,
                    |runner| {
                        runner
                            .remote
                            .create_folder(&at)
                            .map_err(|error| match error {
                                remote::CreateFolderError::NameTaken { conflict } => {
                                    Effecting::Taken {
                                        reason: "the name is taken".to_owned(),
                                        conflict,
                                    }
                                }
                                remote::CreateFolderError::Changed => {
                                    Effecting::Replan(error.to_string())
                                }
                                remote::CreateFolderError::SignedOut => Effecting::SignedOut,
                                remote::CreateFolderError::Unreachable(reason) => {
                                    Effecting::Unreachable(reason)
                                }
                                remote::CreateFolderError::Failed(_) => {
                                    Effecting::Failed(error.to_string())
                                }
                            })
                    },
                )?;
                let (intent, link) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = Self::row_write(
                    *row,
                    place,
                    &link,
                    SyncedKind::Folder {
                        local: LocalFolderBinding::Bound(*identity),
                    },
                    cycle,
                )?;
                let mirror = Self::mirror_node(
                    &at,
                    &link,
                    MirrorKind::Folder(Completeness::Complete),
                    generation,
                );
                let written = self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row: Some(row),
                        mirror: Some(mirror),
                        ..Writes::default()
                    },
                )?;
                Self::created(cycle, planned.id, written, &link);
                self.done(Effect::CreatedRemoteFolder(source.clone()));
                Ok(Settled::Done)
            }
            Action::MoveLocal {
                node,
                from,
                to,
                expected,
                completes,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let intent = Intent {
                    kind: IntentKind::MoveLocal,
                    local: vec![from.clone(), to.clone()],
                    remote: Vec::new(),
                };
                let attempt =
                    self.attempt(&intent, &subject, &from.to_string(), now, |runner| {
                        runner
                            .local
                            .move_node(from, to, expected)
                            .map_err(|error| match error {
                                MoveError::SourceChanged(_)
                                | MoveError::Taken(_)
                                | MoveError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (MoveError::Reserved(_) | MoveError::Io { .. }) => {
                                    Effecting::Failed(error.to_string())
                                }
                            })
                    })?;
                let (intent, ()) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = self.moved_row(*node, completes, cycle)?;
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row,
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::MovedLocally {
                    from: from.clone(),
                    to: to.clone(),
                });
                Ok(Settled::Done)
            }
            Action::MoveRemote {
                node,
                link,
                from,
                to,
                completes,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let (Some(from), Some(to)) = (
                    Self::remote_place(from, cycle),
                    Self::remote_place(to, cycle),
                ) else {
                    return Ok(Settled::Replan(NOT_THERE_YET.to_owned()));
                };
                let shown_from = shown(row_path(&self.rows, *node));
                let intent = Intent {
                    kind: IntentKind::MoveRemote,
                    local: Vec::new(),
                    remote: vec![link.clone()],
                };
                let attempt = self.attempt(&intent, &subject, &shown_from, now, |runner| {
                    runner
                        .remote
                        .move_node(link, &from, &to)
                        .map_err(|error| match error {
                            remote::MoveError::NameTaken { conflict } => Effecting::Taken {
                                reason: "the name is taken".to_owned(),
                                conflict,
                            },
                            remote::MoveError::Changed => Effecting::Replan(error.to_string()),
                            remote::MoveError::SignedOut => Effecting::SignedOut,
                            remote::MoveError::Unreachable(reason) => {
                                Effecting::Unreachable(reason)
                            }
                            remote::MoveError::Failed(_) => Effecting::Failed(error.to_string()),
                        })
                })?;
                let (intent, ()) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let shown_to = self.remote_path(&to);
                let mirror = self.mirror.get(link).map(|mirrored| MirrorNode {
                    parent: to.parent.clone(),
                    name: MirrorName::Decrypted(to.name.as_str().to_owned()),
                    ..mirrored.clone()
                });
                let row = self.moved_row(*node, completes, cycle)?;
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row,
                        mirror,
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::MovedRemotely {
                    from: shown_from,
                    to: shown_to,
                });
                Ok(Settled::Done)
            }
            Action::TrashLocal {
                node,
                path,
                expected,
                forgets,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let Some(expectation) =
                    TrashExpectation::for_action(expected, path, cycle.observation)
                else {
                    return Ok(Settled::Replan(format!(
                        "{path} holds what pdrive cannot check before trashing it"
                    )));
                };
                let intent = Intent {
                    kind: IntentKind::TrashLocal,
                    local: vec![path.clone()],
                    remote: Vec::new(),
                };
                let attempt =
                    self.attempt(&intent, &subject, &path.to_string(), now, |runner| {
                        runner
                            .local
                            .trash(path, &expectation, now.local)
                            .map_err(|error| match error {
                                TrashError::Changed(_) | TrashError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (TrashError::Reserved(_)
                                | TrashError::NoTrash { .. }
                                | TrashError::Io { .. }) => Effecting::Failed(error.to_string()),
                            })
                    })?;
                let (intent, trashed) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let mut forgets = forgets.clone();
                if !forgets.contains(node) {
                    forgets.push(*node);
                }
                // Not deleted: moved elsewhere into an excluded folder.
                let excluded = self
                    .rows
                    .get(node)
                    .is_some_and(|row| self.in_exclusion(&row.remote, &cycle.exclusions));
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        forgets,
                        audit: Some(AuditEntry {
                            at: now.unix,
                            subject: PathBuf::from(path.to_string()),
                            event: AuditEvent::TrashedLocally {
                                trashed_as: trashed.trashed_as.clone(),
                            },
                            cause: if excluded {
                                AuditCause::Excluded
                            } else {
                                AuditCause::DeletedRemotely
                            },
                        }),
                        ..Writes::default()
                    },
                )?;
                self.done(if excluded {
                    Effect::TrashedLocallyAsExcluded {
                        path: path.clone(),
                        trashed_as: trashed.trashed_as,
                    }
                } else {
                    Effect::TrashedLocally {
                        path: path.clone(),
                        trashed_as: trashed.trashed_as,
                    }
                });
                Ok(Settled::Done)
            }
            Action::TrashRemote {
                node,
                link,
                expected,
                expected_revision,
                forgets,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let Some(expected) = Self::remote_place(expected, cycle) else {
                    return Ok(Settled::Replan(NOT_THERE_YET.to_owned()));
                };
                let path = shown(row_path(&self.rows, *node));
                let intent = Intent {
                    kind: IntentKind::TrashRemote,
                    local: Vec::new(),
                    remote: vec![link.clone()],
                };
                let attempt = self.attempt(&intent, &subject, &path, now, |runner| {
                    runner
                        .remote
                        .trash(link, &expected, expected_revision.as_ref())
                        .map_err(|error| match error {
                            remote::TrashError::Changed => Effecting::Replan(error.to_string()),
                            remote::TrashError::SignedOut => Effecting::SignedOut,
                            remote::TrashError::Unreachable(reason) => {
                                Effecting::Unreachable(reason)
                            }
                            remote::TrashError::Unconfirmed(_) | remote::TrashError::Failed(_) => {
                                Effecting::Failed(error.to_string())
                            }
                        })
                })?;
                let (intent, ()) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let mut forgets = forgets.clone();
                if !forgets.contains(node) {
                    forgets.push(*node);
                }
                // Proton's trash took the whole subtree: what the mirror knew below it too,
                // synced or not; the echo of the trash then finds nothing to change.
                let mut unmirrors = descendants(link, &self.mirror);
                unmirrors.push(link.clone());
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        forgets,
                        audit: Some(AuditEntry {
                            at: now.unix,
                            subject: PathBuf::from(&path),
                            event: AuditEvent::TrashedRemotely,
                            cause: AuditCause::DeletedLocally,
                        }),
                        unmirrors,
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::TrashedRemotely(path));
                Ok(Settled::Done)
            }
            Action::RenameLocalToConflictCopy {
                from,
                to,
                expected,
                sets_aside,
            } => {
                let Some(subject) = subject else {
                    return Ok(Settled::Reported);
                };
                let identity = match expected {
                    LocalExpectation::Folder(identity) => *identity,
                    LocalExpectation::File(state) => state.identity,
                };
                let intent = Intent {
                    kind: IntentKind::RenameLocalToConflictCopy(ConflictCopyIntent {
                        copy: to.clone(),
                        identity,
                        sets_aside: *sets_aside,
                    }),
                    local: vec![from.clone(), to.clone()],
                    remote: Vec::new(),
                };
                let attempt =
                    self.attempt(&intent, &subject, &from.to_string(), now, |runner| {
                        runner
                            .local
                            .rename_to_conflict_copy(from, to, expected)
                            .map_err(|error| match error {
                                RenameToConflictCopyError::SourceChanged(_)
                                | RenameToConflictCopyError::Taken(_)
                                | RenameToConflictCopyError::ParentChanged(_) => {
                                    Effecting::Replan(error.to_string())
                                }
                                error @ (RenameToConflictCopyError::Reserved(_)
                                | RenameToConflictCopyError::Io { .. }) => {
                                    Effecting::Failed(error.to_string())
                                }
                            })
                    })?;
                let (intent, ()) = match attempt {
                    Ok(done) => done,
                    Err(done) => return Ok(done),
                };
                let row = sets_aside
                    .and_then(|id| self.rows.get(&id).cloned())
                    .map(|row| RowWrite::Replace(set_aside_row(row)));
                self.commit_result(
                    Some(intent),
                    Some(&subject),
                    Writes {
                        row,
                        audit: Some(AuditEntry {
                            at: now.unix,
                            subject: PathBuf::from(from.to_string()),
                            event: AuditEvent::ConflictCopy { copy: to.clone() },
                            cause: AuditCause::EditConflict,
                        }),
                        ..Writes::default()
                    },
                )?;
                self.done(Effect::ConflictCopy {
                    path: from.clone(),
                    copy: to.clone(),
                });
                Ok(Settled::Done)
            }
        }
    }

    /// The row of a moved node, at its new place when both sides are there.
    fn moved_row(
        &self,
        node: SyncedId,
        completes: &Completion,
        cycle: &Cycle<'_>,
    ) -> Result<Option<RowWrite>, Halt> {
        let Completion::Records(place) = completes else {
            return Ok(None);
        };
        let current = self
            .rows
            .get(&node)
            .cloned()
            .ok_or_else(|| Halt::State(format!("synced row {} vanished", node.0)))?;
        let parent = Self::synced_parent(&place.parent, cycle)
            .ok_or_else(|| Halt::State("a move's parent row was never written".to_owned()))?;
        Ok(Some(RowWrite::Replace(SyncedNode {
            parent,
            name: place.name.clone(),
            ..current
        })))
    }

    /// Opens a local file as expected and sends it with `send`. The row records the file as it was
    /// opened: had it changed while read (a torn read, the community client's bug B40), the next
    /// scan sees it differ from the row, and the next cycle sends the new content.
    fn upload<T>(
        &mut self,
        source: &LocalPath,
        expected: &LocalFileState,
        send: impl FnOnce(&mut R, &mut dyn std::io::Read) -> Result<T, Effecting>,
    ) -> Result<(T, LocalFileState), Effecting> {
        let mut reader = self
            .local
            .open_source(source, expected)
            .map_err(|error| match error {
                OpenSourceError::SourceChanged(_) | OpenSourceError::ParentChanged(_) => {
                    Effecting::Replan(error.to_string())
                }
                error @ (OpenSourceError::Reserved(_) | OpenSourceError::Io { .. }) => {
                    Effecting::Failed(error.to_string())
                }
            })?;
        let uploaded = send(self.remote, &mut reader)?;
        Ok((uploaded, *expected))
    }

    /// The folder the mirror has `link` in: where a download or a new revision expects it, so
    /// that the remote side needs no node of its own to name it.
    fn mirror_parent(&self, link: &LinkId) -> Result<LinkId, Effecting> {
        self.mirror
            .get(link)
            .filter(|node| node.presence == MirrorPresence::Active)
            .map(|node| node.parent.clone())
            .ok_or_else(|| Effecting::Replan("the node is no longer in the mirror".to_owned()))
    }

    /// Downloads into a new temporary file; a failure discards it.
    fn download(
        &mut self,
        link: &LinkId,
        revision: &RevisionId,
    ) -> Result<(L::Temp, Sha1Digest), Effecting> {
        let parent = self.mirror_parent(link)?;
        let mut temp = self
            .local
            .create_temp()
            .map_err(|error| Effecting::Failed(error.to_string()))?;
        match self.remote.download(link, &parent, revision, &mut temp) {
            Ok(downloaded) => Ok((temp, downloaded.sha1)),
            Err(error) => {
                self.local.discard_temp(temp);
                Err(match error {
                    remote::DownloadError::SignedOut => Effecting::SignedOut,
                    remote::DownloadError::Unreachable(reason) => Effecting::Unreachable(reason),
                    remote::DownloadError::Changed => Effecting::Replan(error.to_string()),
                    remote::DownloadError::Failed(_) => Effecting::Failed(error.to_string()),
                })
            }
        }
    }
}

/// Whether a cycle's actions moved anything forward (a replan counts: the next cycle sees more).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Made,
    None,
}

/// What a cycle's actions came to.
struct Executed {
    progress: Progress,
    /// Actions reported, failed, or depending on one that is.
    blocked: usize,
}

/// A local observation, or the reason there is none this cycle.
struct Observed {
    root: LocalRootState,
    observation: LocalObservation,
    unreadable: Vec<(LocalEntryId, String)>,
}

impl<L: LocalFs, R: RemoteDrive> Runner<'_, L, R> {
    /// The local folder now; `None` if it kept changing (reported).
    fn scan(
        &mut self,
        synced: &SyncedTree,
        requests: &[HashRequest],
        verify: &[LocalPath],
    ) -> Result<Option<Observed>, Halt> {
        match self
            .local
            .scan(&HashPolicy::new(synced, requests).and_paths(verify))
        {
            Ok(scan) => Ok(Some(Observed {
                root: scan.root_state(),
                unreadable: scan
                    .hash_failures
                    .into_iter()
                    .map(|failure| (failure.entry, failure.reason.0))
                    .collect(),
                observation: scan.observation,
            })),
            // The root guard says it, with nothing done.
            Err(ScanError::RootMissing(_)) => Ok(Some(Observed {
                root: LocalRootState::Missing,
                observation: LocalObservation::default(),
                unreadable: Vec::new(),
            })),
            Err(error @ ScanError::KeptChanging { .. }) => {
                self.problem(Problem::LocalKeptChanging(error.to_string()));
                Ok(None)
            }
            Err(error) => Err(Halt::Local(error.to_string())),
        }
    }

    /// The synced folder as Proton has it now, for the root guard.
    fn observe_root(&mut self) -> Result<pdrive_engine::guards::RemoteRootObservation, Halt> {
        self.remote.observe_root().map_err(|error| match error {
            ObserveRootError::SignedOut => Halt::SignedOut,
            ObserveRootError::Unreachable(message) => Halt::Unreachable(message),
            ObserveRootError::Failed(message) => Halt::Remote(message),
        })
    }

    /// The path an action is about, for its problems.
    fn action_path(&self, action: &Action) -> String {
        match action {
            Action::Upload { source: path, .. }
            | Action::UploadRevision { source: path, .. }
            | Action::Download {
                destination: path, ..
            }
            | Action::DownloadRevision {
                destination: path, ..
            }
            | Action::CreateLocalFolder {
                destination: path, ..
            }
            | Action::CreateRemoteFolder { source: path, .. }
            | Action::MoveLocal { from: path, .. }
            | Action::TrashLocal { path, .. }
            | Action::RenameLocalToConflictCopy { from: path, .. } => path.to_string(),
            Action::MoveRemote { node, .. }
            | Action::TrashRemote { node, .. }
            | Action::Forget { node } => shown(row_path(&self.rows, *node)),
            Action::Adopt { record, .. } => record.place.name.to_string(),
            Action::ReportUnsyncable { .. } => String::new(),
        }
    }

    /// The local paths an action is about, for [`Report::Pending`]; none for what only records
    /// or reports.
    fn action_paths(&self, action: &Action) -> Vec<LocalPath> {
        match action {
            Action::Upload { source: path, .. }
            | Action::UploadRevision { source: path, .. }
            | Action::Download {
                destination: path, ..
            }
            | Action::DownloadRevision {
                destination: path, ..
            }
            | Action::CreateLocalFolder {
                destination: path, ..
            }
            | Action::CreateRemoteFolder { source: path, .. }
            | Action::TrashLocal { path, .. } => vec![path.clone()],
            Action::MoveLocal { from, to, .. }
            | Action::RenameLocalToConflictCopy { from, to, .. } => {
                vec![from.clone(), to.clone()]
            }
            Action::MoveRemote { node, .. } | Action::TrashRemote { node, .. } => {
                row_path(&self.rows, *node).into_iter().collect()
            }
            Action::Adopt { .. } | Action::Forget { .. } | Action::ReportUnsyncable { .. } => {
                Vec::new()
            }
        }
    }

    /// Runs the plan in order; an action whose dependency did not happen is skipped.
    fn execute(
        &mut self,
        actions: &[PlannedAction],
        cycle: &mut Cycle<'_>,
    ) -> Result<Executed, Halt> {
        let mut skipped: HashSet<ActionId> = HashSet::new();
        let mut progress = Progress::None;
        let mut blocked = 0;
        for planned in actions {
            let subject = retry_subject(&planned.action);
            let settling = match &planned.action {
                Action::Upload { source, .. } | Action::UploadRevision { source, .. } => {
                    self.settling.contains(source)
                }
                Action::Adopt { .. }
                | Action::Forget { .. }
                | Action::Download { .. }
                | Action::DownloadRevision { .. }
                | Action::CreateLocalFolder { .. }
                | Action::CreateRemoteFolder { .. }
                | Action::MoveLocal { .. }
                | Action::MoveRemote { .. }
                | Action::TrashLocal { .. }
                | Action::TrashRemote { .. }
                | Action::RenameLocalToConflictCopy { .. }
                | Action::ReportUnsyncable { .. } => false,
            };
            if settling
                || planned
                    .depends_on
                    .iter()
                    .any(|dependency| skipped.contains(dependency))
                || subject.as_ref().is_some_and(|subject| {
                    self.exhausted.contains(subject) || self.not_due.contains(subject)
                })
            {
                skipped.insert(planned.id);
                blocked += 1;
                continue;
            }
            match self.run_action(planned, cycle)? {
                Settled::Done => progress = Progress::Made,
                Settled::Reported => blocked += 1,
                Settled::Replan(reason) => {
                    skipped.insert(planned.id);
                    let Some(subject) = subject else {
                        blocked += 1;
                        continue;
                    };
                    let replans = self.replans.entry(subject.clone()).or_insert(0);
                    *replans += 1;
                    if *replans >= MAX_REPLANS {
                        self.exhausted.insert(subject);
                        let path = self.action_path(&planned.action);
                        self.problem(Problem::KeptChanging { path, reason });
                        blocked += 1;
                    } else {
                        progress = Progress::Made;
                    }
                }
                Settled::Failed(error) => {
                    skipped.insert(planned.id);
                    if let Some(subject) = subject {
                        self.exhausted.insert(subject);
                    }
                    let path = self.action_path(&planned.action);
                    self.problem(Problem::Failed { path, error });
                    blocked += 1;
                }
            }
        }
        Ok(Executed { progress, blocked })
    }

    /// The failures whose subject is gone are about nothing any more: a row forgotten (a later
    /// row may take its ID, and would wait for a delay that is not its own), a new local entry no
    /// longer there (deleted before it could be uploaded). The remote subjects stay: the mirror
    /// is not always complete.
    fn forget_stale_failures(
        &mut self,
        synced: &SyncedTree,
        observation: &LocalObservation,
    ) -> Result<(), Halt> {
        let present: HashSet<LocalPath> = entry_paths(observation).into_iter().flatten().collect();
        let stale: Vec<RetrySubject> = self
            .db
            .load_failures()
            .map_err(state)?
            .into_iter()
            .map(|failure| failure.subject)
            .filter(|subject| match subject {
                RetrySubject::Synced(id) => synced.get(*id).is_none(),
                RetrySubject::Local(path) => !present.contains(path),
                RetrySubject::Remote(_) => false,
            })
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        let transaction = self.db.begin().map_err(state)?;
        for subject in &stale {
            transaction.clear_failure(subject).map_err(state)?;
        }
        transaction.commit().map_err(state)
    }

    fn run(
        &mut self,
        deletions: DeletionAllowance,
        recovery: &Recovery,
        clock: &mut dyn Clock,
    ) -> Result<Outcome, Halt> {
        let mut requests: Vec<HashRequest> = Vec::new();
        for cycle in 0..MAX_CYCLES {
            let verify: &[LocalPath] = if cycle == 0 { &recovery.verify } else { &[] };
            // The previous cycle's copies go before this one loads its own: a tree of 100 000
            // nodes must not be held twice.
            self.rows = HashMap::new();
            self.mirror = HashMap::new();
            let mut shared = SharedIds::default();
            let synced = self.db.load_synced_sharing(&mut shared).map_err(state)?;
            let Some(mut observed) = self.scan(&synced, &requests, verify)? else {
                return Ok(Outcome::Incomplete);
            };
            let remote_root = self.observe_root()?;
            let check = |observed: &Observed| {
                check_roots(
                    &self.settings.local_root_record,
                    &observed.root,
                    &observed.observation,
                    &self.settings.remote_root,
                    &remote_root,
                    &synced,
                )
            };
            // Before the mirror is touched: a root that changed stops everything (invariants S11
            // and S15, `remote_mirror`).
            if let Err(problem) = check(&observed) {
                return Ok(Outcome::Stopped(problem));
            }
            if cycle == 0 {
                self.forget_stale_failures(&synced, &observed.observation)?;
            }
            let root = self.root_link().clone();
            let refreshed =
                remote_mirror::refresh(self.db, self.remote, &root, self.interrupt, clock)?;
            let now = clock.now();
            let generation = refreshed.generation;
            let mirror_nodes = self.db.load_mirror_sharing(&mut shared).map_err(state)?;
            drop(shared);
            let remote_view = remote_observation(root, &mirror_nodes).map_err(state)?;
            self.mirror = mirror_nodes
                .into_iter()
                .map(|node| (node.link.clone(), node))
                .collect();
            let label = ConflictLabel {
                device: self.settings.device.clone(),
                time: now.local,
            };
            let exclusions = exclusion::active(self.db).map_err(state)?;
            let mut plan = reconcile(
                &synced,
                &observed.observation,
                &remote_view,
                &exclusions,
                &label,
            );
            // Hash what the decisions need, then decide again before acting.
            if !plan.hash_requests.is_empty() {
                let Some(rescanned) = self.scan(&synced, &plan.hash_requests, verify)? else {
                    return Ok(Outcome::Incomplete);
                };
                if let Err(problem) = check(&rescanned) {
                    return Ok(Outcome::Stopped(problem));
                }
                observed = rescanned;
                plan = reconcile(
                    &synced,
                    &observed.observation,
                    &remote_view,
                    &exclusions,
                    &label,
                );
            }
            self.report_unverified();
            if let Authenticity::Unverified(problem) = self.remote.root_authenticity() {
                self.problem(Problem::Unverified {
                    path: format!("{} (the synced folder)", self.settings.remote_display_path),
                    problem,
                });
            }
            let paths = entry_paths(&observed.observation);
            for (entry, reason) in &observed.unreadable {
                let path = shown(paths.get(entry.0).cloned().flatten());
                self.problem(Problem::Unreadable {
                    path,
                    reason: reason.clone(),
                });
            }
            requests.clone_from(&plan.hash_requests);
            let guarded = hold_deletions(plan, refreshed.mode, deletions, MASS_DELETION_LIMIT);
            // From here on, the rows follow each action's transaction; the tree the plan was
            // made from is not needed any more.
            self.rows = synced
                .into_nodes()
                .into_iter()
                .map(|node| (node.id, node))
                .collect();
            let pending: Vec<LocalPath> = guarded
                .plan
                .actions
                .iter()
                .flat_map(|planned| self.action_paths(&planned.action))
                .collect();
            (self.report)(Report::Pending(pending));
            let mut cycle = Cycle {
                observation: &observed.observation,
                paths,
                label,
                now,
                generation,
                created: HashMap::new(),
                exclusions,
            };
            let Executed { progress, blocked } = self.execute(&guarded.plan.actions, &mut cycle)?;
            if progress == Progress::None && requests.is_empty() {
                if refreshed.pending > 0 {
                    self.problem(Problem::RemoteStillChecking(refreshed.pending));
                    return Ok(match guarded.mass_deletion {
                        Some(mass) => Outcome::WaitingForConfirmation(mass),
                        None => Outcome::Incomplete,
                    });
                }
                return Ok(match guarded.mass_deletion {
                    Some(mass) => Outcome::WaitingForConfirmation(mass),
                    None if blocked > 0 || !guarded.held.is_empty() => Outcome::Incomplete,
                    None => Outcome::UpToDate,
                });
            }
        }
        self.problem(Problem::NotSettled);
        Ok(Outcome::Incomplete)
    }
}

/// Runs cycles (observe both sides, reconcile, run the plan) until one has nothing left to do,
/// at most [`MAX_CYCLES`]. [`recover`] runs first, once per process, and gives `recovery`.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's ports and its outside world, each passed explicitly"
)]
pub fn sync_once<L: LocalFs, R: RemoteDrive>(
    db: &mut StateDb,
    settings: &Settings,
    local: &mut L,
    remote: &mut R,
    options: SyncOptions,
    recovery: &Recovery,
    clock: &mut dyn Clock,
    interrupt: &mut dyn Interrupt,
    report: &mut dyn FnMut(Report),
) -> Result<Outcome, SyncError> {
    let SyncOptions {
        deletions,
        retries,
        settling,
    } = options;
    // An exclusion left between its two steps is settled before anything is planned (why: the
    // module doc of `exclusion`).
    exclusion::resume(db, local, clock.now(), report).map_err(|error| match RecoverError::from(
        error,
    ) {
        RecoverError::State(message) => SyncError::State(message),
        RecoverError::Local(message) | RecoverError::KeptChanging(message) => {
            SyncError::Local(message)
        }
    })?;
    let mut runner = Runner {
        db,
        settings,
        local,
        remote,
        interrupt,
        report,
        rows: HashMap::new(),
        mirror: HashMap::new(),
        replans: HashMap::new(),
        exhausted: HashSet::new(),
        not_due: HashSet::new(),
        settling,
        reported: HashSet::new(),
    };
    if retries == Retries::WhenDue {
        let now = clock.now().unix;
        runner.not_due = runner
            .db
            .load_failures()
            .map_err(|error| SyncError::State(error.to_string()))?
            .into_iter()
            .filter(|failure| failure.next_attempt > now)
            .map(|failure| failure.subject)
            .collect();
    }
    runner
        .run(deletions, recovery, clock)
        .map_err(SyncError::from)
}

/// A row an action writes.
enum RowWrite {
    New {
        parent: SyncedParent,
        name: NodeName,
        link: LinkId,
        kind: SyncedKind,
    },
    Replace(SyncedNode),
}

/// What step 3 of the durability order writes for one action, in one transaction.
#[derive(Default)]
struct Writes {
    row: Option<RowWrite>,
    /// Rows gone from both sides, with their mirror lines.
    forgets: Vec<SyncedId>,
    audit: Option<AuditEntry>,
    mirror: Option<MirrorNode>,
    /// Links that leave the mirror (with the rows forgotten): what pdrive moved to Proton's
    /// trash, everything below it included.
    unmirrors: Vec<LinkId>,
}

/// The rows a folder creation marks vacant with its intent, and on which side.
#[derive(Debug, Clone, Copy)]
struct Vacates<'a> {
    rows: &'a [SyncedId],
    side: VacantSide,
}

/// The reason given when an action needs a folder an earlier action did not create.
const NOT_THERE_YET: &str = "its folder is not in Proton Drive yet";

/// The row of a file whose local version pdrive renamed away as a conflict copy.
fn set_aside_row(row: SyncedNode) -> SyncedNode {
    match row.kind {
        SyncedKind::File(file) => SyncedNode {
            kind: SyncedKind::File(SyncedFile {
                local: LocalFileBinding::SetAside,
                ..file
            }),
            ..row
        },
        SyncedKind::Folder { .. } => row,
    }
}

// =============================================================================================
// Startup
// =============================================================================================

/// What the startup leaves to the first cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The local places the intents of an interrupted run touched: hashed by the first scan,
    /// so that an effect done but not recorded is recognized (a download published, a file
    /// renamed) instead of being taken for a new file. Without its SHA-1, a download published
    /// but not recorded cannot be recognized as the remote content: it would become a conflicted
    /// copy and the remote version would end up twice.
    pub verify: Vec<LocalPath>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    #[error("state database: {0}")]
    State(String),
    #[error("local folder: {0}")]
    Local(String),
    /// A scan was needed to settle a conflict copy and the folder kept changing.
    #[error("{0}")]
    KeptChanging(String),
}

impl From<exclusion::ResumeError> for RecoverError {
    fn from(error: exclusion::ResumeError) -> Self {
        match error {
            exclusion::ResumeError::Exclusions(error) => Self::State(error.to_string()),
            exclusion::ResumeError::Settings(error) => Self::State(error.to_string()),
            exclusion::ResumeError::Synced(error) => Self::State(error.to_string()),
            exclusion::ResumeError::Mirror(error) => Self::State(error.to_string()),
            exclusion::ResumeError::Active(error) => Self::State(error.to_string()),
            exclusion::ResumeError::Complete(error) => Self::State(error.to_string()),
            exclusion::ResumeError::GiveUp(error) => Self::State(error.to_string()),
            exclusion::ResumeError::NotSetUp => Self::State("pdrive is not set up".to_owned()),
            exclusion::ResumeError::Local(error) => Self::Local(error.to_string()),
            error @ exclusion::ResumeError::KeptChanging => Self::KeptChanging(error.to_string()),
        }
    }
}

/// Before any cycle: `.pdrive/tmp/` emptied (its leftovers to the XDG trash, each with an audit
/// line), old audit lines pruned, and the journal settled. A conflict copy whose rename happened
/// but was not recorded records its set-aside row now — otherwise the engine would see the copy
/// as the synced file moved and edited, and copy it again — and its audit line; every other
/// intent is closed: the next cycle observes both sides entirely. Last, an exclusion stopped
/// between its two steps is finished or given up ([`exclusion::resume`]).
pub fn recover<L: LocalFs>(
    db: &mut StateDb,
    local: &mut L,
    now: Now,
    report: &mut dyn FnMut(Report),
) -> Result<Recovery, RecoverError> {
    let failed = |error: &dyn fmt::Display| RecoverError::State(error.to_string());
    let cleanup = local
        .clean_temporaries(now.local)
        .map_err(|error| RecoverError::Local(error.to_string()))?;
    let intents = db.load_intents().map_err(|error| failed(&error))?;
    let copies: Vec<&ConflictCopyIntent> = intents
        .iter()
        .filter_map(|recorded| match &recorded.intent.kind {
            IntentKind::RenameLocalToConflictCopy(copy) if copy.sets_aside.is_some() => Some(copy),
            IntentKind::Upload
            | IntentKind::UploadRevision
            | IntentKind::Download
            | IntentKind::DownloadRevision
            | IntentKind::CreateLocalFolder
            | IntentKind::CreateRemoteFolder
            | IntentKind::MoveLocal
            | IntentKind::MoveRemote
            | IntentKind::TrashLocal
            | IntentKind::TrashRemote
            | IntentKind::RenameLocalToConflictCopy(_) => None,
        })
        .collect();
    // The row to set aside, the copy, and where the row's file was (the audit's subject).
    let mut set_aside: Vec<(SyncedNode, &ConflictCopyIntent, String)> = Vec::new();
    if !copies.is_empty() {
        let synced = db.load_synced().map_err(|error| failed(&error))?;
        let rows: HashMap<SyncedId, SyncedNode> = synced
            .nodes()
            .iter()
            .map(|node| (node.id, node.clone()))
            .collect();
        let scan = match local.scan(&HashPolicy::default()) {
            Ok(scan) => scan,
            Err(error @ ScanError::KeptChanging { .. }) => {
                return Err(RecoverError::KeptChanging(error.to_string()));
            }
            Err(error) => return Err(RecoverError::Local(error.to_string())),
        };
        let paths = entry_paths(&scan.observation);
        for copy in copies {
            let found = scan
                .observation
                .entries()
                .iter()
                .zip(&paths)
                .any(|(entry, path)| {
                    path.as_ref() == Some(&copy.copy) && entry.identity == copy.identity
                });
            let row = copy.sets_aside.and_then(|id| synced.get(id));
            if let (true, Some(row)) = (found, row)
                && matches!(
                    row.kind,
                    SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(state),
                        ..
                    }) if state.identity == copy.identity
                )
            {
                set_aside.push((row.clone(), copy, shown(row_path(&rows, row.id))));
            }
        }
    }
    let transaction = db.begin().map_err(|error| failed(&error))?;
    for leftover in &cleanup.trashed {
        let name = leftover.temporary.to_string_lossy().into_owned();
        transaction
            .record_audit(&AuditEntry {
                at: now.unix,
                subject: PathBuf::from(".pdrive/tmp").join(&leftover.temporary),
                event: AuditEvent::TrashedLocally {
                    trashed_as: leftover.trashed.trashed_as.clone(),
                },
                cause: AuditCause::LeftByInterruptedReplacement,
            })
            .map_err(|error| failed(&error))?;
        report(Report::Done(Effect::LeftoverTrashed {
            temporary: name,
            trashed_as: leftover.trashed.trashed_as.clone(),
        }));
    }
    for (row, copy, original) in &set_aside {
        transaction
            .replace_synced(&set_aside_row(row.clone()))
            .map_err(|error| failed(&error))?;
        transaction
            .record_audit(&AuditEntry {
                at: now.unix,
                subject: PathBuf::from(original),
                event: AuditEvent::ConflictCopy {
                    copy: copy.copy.clone(),
                },
                cause: AuditCause::EditConflict,
            })
            .map_err(|error| failed(&error))?;
    }
    // What an interrupted effect touched remotely is read again by ID before it is trusted.
    for recorded in &intents {
        for link in &recorded.intent.remote {
            transaction
                .mark_dirty(link, DirtyReason::Verify, now.unix)
                .map_err(|error| failed(&error))?;
        }
        transaction
            .close_intent(recorded.id)
            .map_err(|error| failed(&error))?;
    }
    transaction
        .prune_audit(UnixSeconds(
            now.unix.0.saturating_sub(AUDIT_RETENTION_SECONDS),
        ))
        .map_err(|error| failed(&error))?;
    transaction.commit().map_err(|error| failed(&error))?;
    for stuck in cleanup.stuck {
        report(Report::Problem(Problem::StuckLeftover {
            temporary: stuck.temporary.to_string_lossy().into_owned(),
            reason: stuck.reason,
        }));
    }
    exclusion::resume(db, local, now, report)?;
    let mut verify: Vec<LocalPath> = intents
        .into_iter()
        .flat_map(|recorded| recorded.intent.local)
        .collect();
    verify.sort_by_key(ToString::to_string);
    verify.dedup();
    Ok(Recovery { verify })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pdrive_engine::guards::{LocalRootRecord, RemoteRootRecord};
    use pdrive_engine::{DeviceName, VolumeId};
    use pdrive_proton::drive::DisplayPath;
    use pdrive_proton::ids::ShareId;

    use super::*;
    use crate::local::fs::DiskFs;
    use crate::local::scan::{create_root_marker, root_identity, shift_devices_on_this_thread};
    use crate::remote::memory::{MEMORY_VOLUME, MemoryDrive, RemoteContent};

    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&mut self) -> Now {
            Now {
                unix: UnixSeconds(1_800_000_000),
                local: ConflictTime::new(2027, 1, 15, 8, 0, 0).unwrap(),
            }
        }

        // The memory drive has no read delay: nothing is ever waited for.
        fn wait_until(&mut self, _at: UnixSeconds) {}
    }

    /// One process on the real disk: open the database, recover, sync once. How the run ended,
    /// the effects done and the problems reported.
    fn run(
        root: &Path,
        home: &Path,
        settings: &Settings,
        remote: &mut MemoryDrive,
    ) -> (Outcome, Vec<Effect>, Vec<Problem>) {
        let mut db = StateDb::open(&home.join("state")).unwrap();
        let mut local = DiskFs::open(root, &home.join("data")).unwrap();
        let mut reports = Vec::new();
        let mut sink = |report: Report| reports.push(report);
        let recovery = recover(&mut db, &mut local, FixedClock.now(), &mut sink).unwrap();
        let outcome = sync_once(
            &mut db,
            settings,
            &mut local,
            remote,
            SyncOptions::once(DeletionAllowance::Confirmed),
            &recovery,
            &mut FixedClock,
            &mut Uninterrupted,
            &mut sink,
        )
        .unwrap();
        let mut effects = Vec::new();
        let mut problems = Vec::new();
        for report in reports {
            match report {
                Report::Done(effect) => effects.push(effect),
                Report::Problem(problem) => problems.push(problem),
                Report::Pending(_) => {}
            }
        }
        (outcome, effects, problems)
    }

    /// A reboot can give the root's file system another device number (a btrfs
    /// subvolume does). Nothing recorded holds it: after the reboot the root passes its guard,
    /// every node pairs with its row by inode, and a rename is one remote move (no upload, no
    /// deletion).
    #[test]
    fn a_reboot_that_renumbers_the_file_system_changes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("ProtonDrive");
        std::fs::create_dir_all(root.join("docs/deep")).unwrap();
        std::fs::create_dir(root.join("empty")).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(root.join("docs/b.txt"), b"b").unwrap();
        std::fs::write(root.join("docs/deep/c.txt"), b"c").unwrap();
        let marker = create_root_marker(&root).unwrap();
        let mut remote = MemoryDrive::new();
        let settings = Settings {
            local_root: root.clone(),
            local_root_record: LocalRootRecord {
                identity: root_identity(&root).unwrap(),
                marker,
            },
            remote_root: RemoteRootRecord {
                volume: VolumeId(MEMORY_VOLUME.to_owned()),
                link: remote.root().clone(),
            },
            share: ShareId::new("memory-share".to_owned()).unwrap(),
            remote_display_path: DisplayPath::parse("/sync").unwrap(),
            device: DeviceName::new("test-host".to_owned()).unwrap(),
        };
        {
            let mut db = StateDb::open(&home.path().join("state")).unwrap();
            let transaction = db.begin().unwrap();
            transaction.save_settings(&settings).unwrap();
            transaction.commit().unwrap();
        }
        let (outcome, effects, problems) = run(&root, home.path(), &settings, &mut remote);
        assert_eq!(outcome, Outcome::UpToDate, "{effects:?} {problems:?}");
        let uploads = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Uploaded(_)))
            .count();
        assert_eq!(uploads, 3, "{effects:?}");
        let synced_tree = remote.tree();

        // The reboot: the same disk, under another device number.
        shift_devices_on_this_thread(1_000);
        let (outcome, effects, problems) = run(&root, home.path(), &settings, &mut remote);
        assert_eq!(outcome, Outcome::UpToDate);
        assert_eq!(effects, [], "nothing changed: nothing is done");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(remote.tree(), synced_tree);

        // A rename and a move after the reboot are still recognized by their inodes.
        std::fs::rename(root.join("docs/b.txt"), root.join("docs/renamed.txt")).unwrap();
        std::fs::rename(root.join("docs/deep"), root.join("moved")).unwrap();
        let (outcome, effects, problems) = run(&root, home.path(), &settings, &mut remote);
        assert_eq!(outcome, Outcome::UpToDate, "{effects:?} {problems:?}");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(effects.len(), 2, "{effects:?}");
        assert!(
            effects
                .iter()
                .all(|effect| matches!(effect, Effect::MovedRemotely { .. })),
            "{effects:?}"
        );
        let tree = remote.tree();
        let at = |path: &[&str]| {
            tree.get(&path.iter().map(ToString::to_string).collect::<Vec<_>>())
                .cloned()
        };
        assert_eq!(
            at(&["docs", "renamed.txt"]),
            Some(RemoteContent::File(b"b".to_vec()))
        );
        assert_eq!(
            at(&["moved", "c.txt"]),
            Some(RemoteContent::File(b"c".to_vec()))
        );
        assert_eq!(at(&["docs", "b.txt"]), None);
        assert_eq!(at(&["empty"]), Some(RemoteContent::Folder));
        assert_eq!(tree.len(), synced_tree.len());
        assert!(!home.path().join("data/Trash/files").exists());

        // Another reboot later: nothing again.
        shift_devices_on_this_thread(2_000);
        let (outcome, effects, _) = run(&root, home.path(), &settings, &mut remote);
        assert_eq!(outcome, Outcome::UpToDate);
        assert_eq!(effects, []);
        shift_devices_on_this_thread(0);
    }
}
