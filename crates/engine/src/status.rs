//! What `pdrive status` and `pdrive filestatus` say (ARCHITECTURE § 11, ticket 018), decided
//! from what the daemon knows: pure, so that every state and every priority between them is
//! tested without a daemon.
//!
//! The daemon gathers the facts (its activity, the paths it still has work for, the problems of
//! its last run, what a path is on the disk and in the synced state); these functions only rank
//! them. The texts are Dropbox's where Dropbox has one (`Up to date`, `Syncing 3 files`,
//! `up to date`, `syncing`, `unsyncable`, `unwatched`).

use std::collections::BTreeSet;
use std::fmt;

use crate::model::LocalPath;

/// What the daemon is doing, apart from its pending work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    /// Started, its first run not over yet.
    Starting,
    /// Connected, running or waiting for something to do.
    Running,
    /// Paused by the user (`pdrive pause`): nothing runs, nothing is polled.
    Paused,
    /// Proton does not answer (the reason is the last error).
    Offline(String),
    /// Something only the user can fix: the session, the synced folders.
    NeedsAttention(String),
    /// The state database or the local folder failed.
    Error(String),
}

/// Everything the headline of `pdrive status` is decided from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub activity: Activity,
    /// Files and folders with work left: changed a moment ago, planned, held while being written,
    /// waiting for a retry, plus remote changes still being checked.
    pub pending: usize,
    /// Deletions held until the user confirms them (`pdrive resume --allow-deletions`).
    pub held_deletions: usize,
    /// What the last run could not sync (unsyncable, failed, unreadable).
    pub problems: usize,
}

/// The first line of `pdrive status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Headline {
    /// No daemon answers.
    NotRunning,
    Starting,
    UpToDate,
    Syncing(usize),
    Paused,
    Offline(String),
    WaitingForConfirmation(usize),
    /// Synced, except what could not be.
    Incomplete(usize),
    NeedsAttention(String),
    Error(String),
}

/// The headline for `overview`. What needs the user comes first (paused, failing, offline,
/// deletions to confirm), then the work in progress, then what the last run left unsynced.
#[must_use]
pub fn headline(overview: &Overview) -> Headline {
    match &overview.activity {
        Activity::Paused => Headline::Paused,
        Activity::Error(reason) => Headline::Error(reason.clone()),
        Activity::NeedsAttention(reason) => Headline::NeedsAttention(reason.clone()),
        Activity::Offline(reason) => Headline::Offline(reason.clone()),
        Activity::Starting | Activity::Running if overview.held_deletions > 0 => {
            Headline::WaitingForConfirmation(overview.held_deletions)
        }
        Activity::Starting | Activity::Running if overview.pending > 0 => {
            Headline::Syncing(overview.pending)
        }
        Activity::Starting => Headline::Starting,
        Activity::Running if overview.problems > 0 => Headline::Incomplete(overview.problems),
        Activity::Running => Headline::UpToDate,
    }
}

fn counted(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

impl Headline {
    /// The machine-readable name of the state (`pdrive status --json`, the waybar module).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::Starting => "starting",
            Self::UpToDate => "up_to_date",
            Self::Syncing(_) => "syncing",
            Self::Paused => "paused",
            Self::Offline(_) => "offline",
            Self::WaitingForConfirmation(_) => "waiting",
            Self::Incomplete(_) => "incomplete",
            Self::NeedsAttention(_) => "attention",
            Self::Error(_) => "error",
        }
    }
}

impl fmt::Display for Headline {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => formatter.write_str("Not running"),
            Self::Starting => formatter.write_str("Starting..."),
            Self::UpToDate => formatter.write_str("Up to date"),
            Self::Syncing(count) => {
                write!(formatter, "Syncing {}", counted(*count, "file", "files"))
            }
            Self::Paused => formatter.write_str("Paused"),
            // The reason is a detail line of its own: an error of the network stack, long.
            Self::Offline(_) => formatter.write_str("Offline"),
            Self::WaitingForConfirmation(count) => write!(
                formatter,
                "Waiting: {} confirmation (pdrive resume --allow-deletions)",
                counted(*count, "deletion needs", "deletions need")
            ),
            Self::Incomplete(count) => write!(
                formatter,
                "Synced, except {}",
                counted(*count, "problem", "problems")
            ),
            Self::NeedsAttention(reason) => write!(formatter, "Needs attention: {reason}"),
            Self::Error(reason) => write!(formatter, "Error: {reason}"),
        }
    }
}

/// Where a path asked about is, relative to the synced folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Not below the synced folder.
    Outside,
    /// The synced folder itself.
    Root,
    /// `.pdrive` at the root, or below it: pdrive's own, never synced.
    Reserved,
    /// A folder excluded from the sync (`pdrive exclude add`), or below it.
    Excluded,
    /// Below the synced folder, with a name pdrive could sync.
    Inside(LocalPath),
    /// Below the synced folder, but a component cannot be synced (not UTF-8, `.pdrive` deeper):
    /// the reason, as the user reads it.
    Unnameable(String),
}

/// Whether something is at a path on the disk (a link is something).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDisk {
    Present,
    Absent,
}

/// Whether the daemon has work left for a path or for something below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkLeft {
    Pending,
    Nothing,
}

/// Whether a path's name is a conflict copy's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameShape {
    ConflictCopy,
    Plain,
}

/// Whether the state database holds a synced row at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncedRow {
    Recorded,
    Unrecorded,
}

/// What is known of one path, for `pdrive filestatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathFacts {
    pub place: Place,
    pub on_disk: OnDisk,
    /// The last run reported a problem about the path: why, as the user reads it.
    pub problem: Option<String>,
    pub work: WorkLeft,
    pub name: NameShape,
    pub row: SyncedRow,
}

/// The state of one path in `pdrive filestatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileStatus {
    UpToDate,
    Syncing,
    Unsyncable(String),
    Excluded,
    Conflict,
    Unwatched,
    DoesNotExist,
}

/// The state of a path. A folder is `syncing` as long as anything below it is, so `work`
/// already covers the descendants ([`has_pending`]). A file on the disk that the synced state
/// does not hold and that nothing reported is about to be synced: `syncing`, never `up to date`.
#[must_use]
pub fn file_status(facts: &PathFacts) -> FileStatus {
    match &facts.place {
        Place::Outside => FileStatus::Unwatched,
        Place::Reserved | Place::Excluded => FileStatus::Excluded,
        _ if facts.on_disk == OnDisk::Absent => FileStatus::DoesNotExist,
        Place::Unnameable(reason) => FileStatus::Unsyncable(reason.clone()),
        Place::Root | Place::Inside(_) => {
            if let Some(problem) = &facts.problem {
                FileStatus::Unsyncable(problem.clone())
            } else if facts.work == WorkLeft::Pending {
                FileStatus::Syncing
            } else if facts.name == NameShape::ConflictCopy {
                FileStatus::Conflict
            } else if facts.row == SyncedRow::Recorded || facts.place == Place::Root {
                FileStatus::UpToDate
            } else {
                FileStatus::Syncing
            }
        }
    }
}

impl fmt::Display for FileStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UpToDate => formatter.write_str("up to date"),
            Self::Syncing => formatter.write_str("syncing"),
            Self::Unsyncable(reason) => write!(formatter, "unsyncable ({reason})"),
            Self::Excluded => formatter.write_str("excluded"),
            Self::Conflict => formatter.write_str("conflict"),
            Self::Unwatched => formatter.write_str("unwatched"),
            Self::DoesNotExist => formatter.write_str("doesn't exist"),
        }
    }
}

impl FileStatus {
    /// The machine-readable name of the state (`pdrive filestatus --json`).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::Syncing => "syncing",
            Self::Unsyncable(_) => "unsyncable",
            Self::Excluded => "excluded",
            Self::Conflict => "conflict",
            Self::Unwatched => "unwatched",
            Self::DoesNotExist => "does_not_exist",
        }
    }
}

/// Whether `pending` holds `path` or anything below it (`None`: the synced folder itself, which
/// everything is below). The set is ordered so that a folder's descendants follow it.
#[must_use]
pub fn has_pending(pending: &BTreeSet<LocalPath>, path: Option<&LocalPath>) -> bool {
    match path {
        None => !pending.is_empty(),
        Some(path) => pending
            .range(path.clone()..)
            .next()
            .is_some_and(|first| first.components().starts_with(path.components())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NodeName;

    fn path(text: &str) -> LocalPath {
        LocalPath::new(
            text.split('/')
                .map(|name| NodeName::new(name.to_owned()).unwrap())
                .collect(),
        )
        .unwrap()
    }

    fn overview(activity: Activity, pending: usize, held: usize, problems: usize) -> Overview {
        Overview {
            activity,
            pending,
            held_deletions: held,
            problems,
        }
    }

    #[test]
    fn every_headline_and_its_priority() {
        let cases = [
            (
                overview(Activity::Running, 0, 0, 0),
                "Up to date",
                "up_to_date",
            ),
            (
                overview(Activity::Running, 1, 0, 0),
                "Syncing 1 file",
                "syncing",
            ),
            (
                overview(Activity::Running, 3, 0, 2),
                "Syncing 3 files",
                "syncing",
            ),
            (
                overview(Activity::Running, 0, 0, 2),
                "Synced, except 2 problems",
                "incomplete",
            ),
            (
                overview(Activity::Running, 0, 0, 1),
                "Synced, except 1 problem",
                "incomplete",
            ),
            (
                overview(Activity::Running, 4, 60, 1),
                "Waiting: 60 deletions need confirmation (pdrive resume --allow-deletions)",
                "waiting",
            ),
            (
                overview(Activity::Running, 0, 1, 0),
                "Waiting: 1 deletion needs confirmation (pdrive resume --allow-deletions)",
                "waiting",
            ),
            (
                overview(Activity::Starting, 0, 0, 0),
                "Starting...",
                "starting",
            ),
            (
                overview(Activity::Starting, 2, 0, 0),
                "Syncing 2 files",
                "syncing",
            ),
            (overview(Activity::Paused, 5, 60, 1), "Paused", "paused"),
            (
                overview(Activity::Offline("timed out".to_owned()), 5, 60, 1),
                "Offline",
                "offline",
            ),
            (
                overview(Activity::NeedsAttention("signed out".to_owned()), 5, 0, 0),
                "Needs attention: signed out",
                "attention",
            ),
            (
                overview(Activity::Error("disk full".to_owned()), 5, 0, 0),
                "Error: disk full",
                "error",
            ),
        ];
        for (overview, text, kind) in cases {
            let headline = headline(&overview);
            assert_eq!(headline.to_string(), text, "{overview:?}");
            assert_eq!(headline.kind(), kind, "{overview:?}");
        }
        assert_eq!(Headline::NotRunning.to_string(), "Not running");
        assert_eq!(Headline::NotRunning.kind(), "not_running");
    }

    fn facts(place: Place) -> PathFacts {
        PathFacts {
            place,
            on_disk: OnDisk::Present,
            problem: None,
            work: WorkLeft::Nothing,
            name: NameShape::Plain,
            row: SyncedRow::Unrecorded,
        }
    }

    #[test]
    fn every_file_status_and_its_priority() {
        let inside = || Place::Inside(path("a/b.txt"));
        assert_eq!(file_status(&facts(Place::Outside)), FileStatus::Unwatched);
        assert_eq!(
            file_status(&PathFacts {
                on_disk: OnDisk::Absent,
                ..facts(Place::Outside)
            }),
            FileStatus::Unwatched
        );
        assert_eq!(file_status(&facts(Place::Reserved)), FileStatus::Excluded);
        assert_eq!(file_status(&facts(Place::Excluded)), FileStatus::Excluded);
        assert_eq!(file_status(&facts(Place::Root)), FileStatus::UpToDate);
        assert_eq!(
            file_status(&PathFacts {
                work: WorkLeft::Pending,
                ..facts(Place::Root)
            }),
            FileStatus::Syncing
        );
        assert_eq!(
            file_status(&PathFacts {
                row: SyncedRow::Recorded,
                ..facts(inside())
            }),
            FileStatus::UpToDate
        );
        // On the disk, not synced, nothing reported: about to be.
        assert_eq!(file_status(&facts(inside())), FileStatus::Syncing);
        assert_eq!(
            file_status(&PathFacts {
                row: SyncedRow::Recorded,
                work: WorkLeft::Pending,
                ..facts(inside())
            }),
            FileStatus::Syncing
        );
        assert_eq!(
            file_status(&PathFacts {
                row: SyncedRow::Recorded,
                name: NameShape::ConflictCopy,
                ..facts(inside())
            }),
            FileStatus::Conflict
        );
        // A problem outranks the work left.
        assert_eq!(
            file_status(&PathFacts {
                row: SyncedRow::Recorded,
                work: WorkLeft::Pending,
                problem: Some("HTTP 422".to_owned()),
                ..facts(inside())
            }),
            FileStatus::Unsyncable("HTTP 422".to_owned())
        );
        assert_eq!(
            file_status(&facts(Place::Unnameable("not UTF-8".to_owned()))),
            FileStatus::Unsyncable("not UTF-8".to_owned())
        );
        assert_eq!(
            file_status(&PathFacts {
                on_disk: OnDisk::Absent,
                row: SyncedRow::Recorded,
                ..facts(inside())
            }),
            FileStatus::DoesNotExist
        );
        let shown: Vec<String> = [
            FileStatus::UpToDate,
            FileStatus::Syncing,
            FileStatus::Unsyncable("why".to_owned()),
            FileStatus::Excluded,
            FileStatus::Conflict,
            FileStatus::Unwatched,
            FileStatus::DoesNotExist,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            shown,
            [
                "up to date",
                "syncing",
                "unsyncable (why)",
                "excluded",
                "conflict",
                "unwatched",
                "doesn't exist"
            ]
        );
    }

    #[test]
    fn a_folder_is_pending_when_anything_below_it_is() {
        let pending: BTreeSet<LocalPath> = [path("a/b/c.txt"), path("ab"), path("z")]
            .into_iter()
            .collect();
        assert!(has_pending(&pending, None));
        assert!(has_pending(&pending, Some(&path("a"))));
        assert!(has_pending(&pending, Some(&path("a/b"))));
        assert!(has_pending(&pending, Some(&path("a/b/c.txt"))));
        assert!(has_pending(&pending, Some(&path("ab"))));
        assert!(!has_pending(&pending, Some(&path("a/c"))));
        assert!(!has_pending(&pending, Some(&path("a/b/c.txt/d"))));
        // `a-b` sorts between `a/…` and `ab`; `a b` before `a`.
        assert!(!has_pending(&pending, Some(&path("a-b"))));
        assert!(!has_pending(&pending, Some(&path("a b"))));
        assert!(!has_pending(&pending, Some(&path("y"))));
        assert!(!has_pending(&BTreeSet::new(), None));
    }
}
