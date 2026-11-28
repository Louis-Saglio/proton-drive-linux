//! `pdrive exclude add|remove|list` (ARCHITECTURE § 6.5, ticket 019): a folder excluded from the
//! sync stays in Proton Drive and leaves the disk; an exclusion never deletes anything remotely.
//!
//! `add` is refused unless the folder's local subtree is entirely synced (the engine decides:
//! [`pdrive_engine::exclusion::excludable`]); then it goes in two steps, each durable before the
//! next:
//!
//! 1. the exclusion is recorded `removing_local` (its synced rows kept: they are what the local
//!    copy must still be);
//! 2. the local copy goes to the XDG trash, still as scanned (content included), then **one**
//!    transaction forgets the folder's synced rows, makes the exclusion `active` and writes the
//!    audit line.
//!
//! A stop between the two ([`resume`], at startup) finishes the exclusion if the local copy is
//! still as synced, or already gone; and gives it up otherwise (the rows were kept: the sync
//! carries on as before, nothing was removed). The engine never sees an exclusion before it is
//! `active`.

use std::fmt;
use std::path::PathBuf;

use pdrive_engine::exclusion::{
    Excludable, NotExcludable, Removal, excludable, remote_path, removal,
};
use pdrive_engine::{
    Exclusions, LinkId, LocalExpectation, LocalIdentity, LocalObservation, LocalPath,
    RemoteObservation, SyncedId, SyncedTree,
};

use super::{Boundary, Effect, Interrupt, Now, Problem, Proceed, Report};
use crate::local::scan::{HashPolicy, ScanError};
use crate::local::{LocalFs, TrashError, TrashExpectation, Trashed};
use crate::state::{
    AuditCause, AuditEntry, AuditEvent, Exclusion, ExclusionStage, RetrySubject, Settings, StateDb,
    remote_observation,
};

/// An exclusion, as `pdrive exclude list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub link: LinkId,
    /// Where the folder is in Proton Drive now (the mirror's place), or else the path it was
    /// excluded under.
    pub path: LocalPath,
}

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("state database: {0}")]
    State(String),
}

fn mirror_view(db: &StateDb, settings: &Settings) -> Result<RemoteObservation, String> {
    let mirror = db.load_mirror().map_err(|error| error.to_string())?;
    remote_observation(settings.remote_root.link.clone(), &mirror)
        .map_err(|error| error.to_string())
}

/// The active exclusions, as the engine takes them.
pub fn active(db: &StateDb) -> Result<Exclusions, String> {
    Ok(Exclusions::new(
        db.load_exclusions()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|exclusion| exclusion.stage == ExclusionStage::Active)
            .map(|exclusion| exclusion.link),
    ))
}

/// The active exclusions, sorted by the path they have now.
pub fn list(db: &StateDb, settings: &Settings) -> Result<Vec<Listed>, ListError> {
    let remote = mirror_view(db, settings).map_err(ListError::State)?;
    let mut listed: Vec<Listed> = db
        .load_exclusions()
        .map_err(|error| ListError::State(error.to_string()))?
        .into_iter()
        .filter(|exclusion| exclusion.stage == ExclusionStage::Active)
        .map(|exclusion| Listed {
            path: remote_path(&remote, &exclusion.link).unwrap_or(exclusion.path),
            link: exclusion.link,
        })
        .collect();
    listed.sort_by_key(|listed| listed.path.to_string());
    Ok(listed)
}

/// Why `pdrive exclude add` refused a folder, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub path: LocalPath,
    pub reason: NotExcludable,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = &self.path;
        match &self.reason {
            NotExcludable::NotFound => write!(
                formatter,
                "cannot exclude {path}: there is no such folder, here or in Proton Drive"
            ),
            NotExcludable::NotAFolder => write!(
                formatter,
                "cannot exclude {path}: it is not a folder (only folders can be excluded)"
            ),
            NotExcludable::AlreadyExcluded => write!(formatter, "{path} is excluded already"),
            NotExcludable::NotSynced(not_synced) => {
                let what = not_synced
                    .path
                    .as_ref()
                    .map_or_else(|| "something in it".to_owned(), ToString::to_string);
                write!(
                    formatter,
                    "cannot exclude {path}: {what} {}; nothing was changed (try again once it is \
                     synced)",
                    not_synced.pending
                )
            }
        }
    }
}

/// What `pdrive exclude add` did with a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    /// Excluded; its local copy is in the trash there (`None`: it was only in Proton Drive).
    Excluded {
        path: LocalPath,
        trashed_as: Option<PathBuf>,
    },
    /// It was already (or is inside a folder already excluded).
    AlreadyExcluded,
}

#[derive(Debug, thiserror::Error)]
pub enum AddError {
    #[error("{0}")]
    Refused(Refusal),
    /// The trash refused it (it changed since the scan, no trash can receive it…): the
    /// exclusion is given up, nothing was removed.
    #[error("cannot exclude {path}: {source}; nothing was changed")]
    Trash {
        path: LocalPath,
        #[source]
        source: TrashError,
    },
    #[error("the local folder kept changing while it was scanned; try again in a moment")]
    KeptChanging,
    #[error("local folder: {0}")]
    Local(String),
    #[error("state database: {0}")]
    State(String),
    /// Stopped at a boundary by the test's [`Interrupt`], as a crash.
    #[error("interrupted")]
    Interrupted,
}

/// The three states, for the engine's decisions.
struct Seen {
    synced: SyncedTree,
    observation: LocalObservation,
    remote: RemoteObservation,
    exclusions: Exclusions,
}

fn look<L: LocalFs>(db: &StateDb, settings: &Settings, local: &L) -> Result<Seen, AddError> {
    let state = |error: &dyn fmt::Display| AddError::State(error.to_string());
    let synced = db.load_synced().map_err(|error| state(&error))?;
    // Hashed where the signature changed: a file touched but not edited is still synced.
    let scan = match local.scan(&HashPolicy::new(&synced, &[])) {
        Ok(scan) => scan,
        Err(ScanError::KeptChanging { .. }) => return Err(AddError::KeptChanging),
        Err(error) => return Err(AddError::Local(error.to_string())),
    };
    Ok(Seen {
        remote: mirror_view(db, settings).map_err(AddError::State)?,
        exclusions: active(db).map_err(AddError::State)?,
        synced,
        observation: scan.observation,
    })
}

fn boundary(interrupt: &mut dyn Interrupt, at: Boundary) -> Result<(), AddError> {
    match interrupt.at(at) {
        Proceed::Continue => Ok(()),
        Proceed::Crash => Err(AddError::Interrupted),
    }
}

/// Step 2's transaction: the rows forgotten, the exclusion active, the audit line.
fn complete(
    db: &mut StateDb,
    exclusion: &Exclusion,
    rows: &[SyncedId],
    trashed: Option<&Trashed>,
    now: Now,
) -> Result<(), String> {
    let transaction = db.begin().map_err(|error| error.to_string())?;
    for &row in rows {
        transaction
            .delete_synced(row)
            .map_err(|error| error.to_string())?;
        transaction
            .clear_failure(&RetrySubject::Synced(row))
            .map_err(|error| error.to_string())?;
    }
    transaction
        .save_exclusion(&Exclusion {
            stage: ExclusionStage::Active,
            ..exclusion.clone()
        })
        .map_err(|error| error.to_string())?;
    if let Some(trashed) = trashed {
        transaction
            .record_audit(&AuditEntry {
                at: now.unix,
                subject: PathBuf::from(exclusion.path.to_string()),
                event: AuditEvent::TrashedLocally {
                    trashed_as: trashed.trashed_as.clone(),
                },
                cause: AuditCause::Excluded,
            })
            .map_err(|error| error.to_string())?;
    }
    // The verdicts only these rows named go with them.
    transaction
        .prune_gone_mirror_nodes()
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())
}

fn give_up(db: &mut StateDb, link: &LinkId) -> Result<(), String> {
    let transaction = db.begin().map_err(|error| error.to_string())?;
    transaction
        .delete_exclusion(link)
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())
}

/// The local copy of a folder to the trash, still as the scan saw it, everything in it included.
fn trash_folder<L: LocalFs>(
    local: &mut L,
    observation: &LocalObservation,
    path: &LocalPath,
    identity: LocalIdentity,
    now: Now,
) -> Result<Trashed, TrashError> {
    let expected =
        TrashExpectation::for_action(&LocalExpectation::Folder(identity), path, observation)
            .ok_or_else(|| TrashError::Changed(path.clone()))?;
    local.trash(path, &expected, now.local)
}

/// `pdrive exclude add <path>`. Between two runs of the sync (the caller sees to it: the daemon's
/// control thread, or the command itself when no daemon runs).
pub fn add<L: LocalFs>(
    db: &mut StateDb,
    settings: &Settings,
    local: &mut L,
    path: &LocalPath,
    now: Now,
    interrupt: &mut dyn Interrupt,
) -> Result<Added, AddError> {
    let seen = look(db, settings, local)?;
    let decided = excludable(
        &seen.synced,
        &seen.observation,
        &seen.remote,
        &seen.exclusions,
        path,
    );
    let (link, removal) = match decided {
        Ok(Excludable::Synced {
            link,
            identity,
            rows,
            ..
        }) => (link, Some((identity, rows))),
        Ok(Excludable::RemoteOnly { link }) => (link, None),
        Err(NotExcludable::AlreadyExcluded) => return Ok(Added::AlreadyExcluded),
        Err(reason) => {
            return Err(AddError::Refused(Refusal {
                path: path.clone(),
                reason,
            }));
        }
    };
    let exclusion = Exclusion {
        link: link.clone(),
        path: path.clone(),
        stage: ExclusionStage::RemovingLocal,
    };
    let Some((identity, rows)) = removal else {
        complete(db, &exclusion, &[], None, now).map_err(AddError::State)?;
        return Ok(Added::Excluded {
            path: path.clone(),
            trashed_as: None,
        });
    };
    // Step 1.
    let transaction = db
        .begin()
        .map_err(|error| AddError::State(error.to_string()))?;
    transaction
        .save_exclusion(&exclusion)
        .map_err(|error| AddError::State(error.to_string()))?;
    transaction
        .commit()
        .map_err(|error| AddError::State(error.to_string()))?;
    boundary(interrupt, Boundary::BeforeEffect)?;
    // Step 2.
    let trashed = match trash_folder(local, &seen.observation, path, identity, now) {
        Ok(trashed) => trashed,
        Err(source) => {
            give_up(db, &link).map_err(AddError::State)?;
            return Err(AddError::Trash {
                path: path.clone(),
                source,
            });
        }
    };
    boundary(interrupt, Boundary::AfterEffect)?;
    complete(db, &exclusion, &rows, Some(&trashed), now).map_err(AddError::State)?;
    boundary(interrupt, Boundary::AfterTransaction)?;
    Ok(Added::Excluded {
        path: path.clone(),
        trashed_as: Some(trashed.trashed_as),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveError {
    #[error("{0} is not excluded")]
    NotExcluded(LocalPath),
    #[error("state database: {0}")]
    State(String),
}

/// `pdrive exclude remove <path>`: the folder is synced again from the next run on (downloaded,
/// merged with a local folder of the same name). Returns its path as listed.
pub fn remove(
    db: &mut StateDb,
    settings: &Settings,
    path: &LocalPath,
) -> Result<LocalPath, RemoveError> {
    let listed = list(db, settings).map_err(|error| RemoveError::State(error.to_string()))?;
    let recorded = db
        .load_exclusions()
        .map_err(|error| RemoveError::State(error.to_string()))?;
    // By the path it has now, else by the one it was excluded under.
    let found = listed
        .iter()
        .find(|listed| listed.path == *path)
        .map(|listed| (listed.link.clone(), listed.path.clone()))
        .or_else(|| {
            recorded
                .iter()
                .find(|exclusion| {
                    exclusion.path == *path && exclusion.stage == ExclusionStage::Active
                })
                .map(|exclusion| (exclusion.link.clone(), exclusion.path.clone()))
        });
    let Some((link, shown)) = found else {
        return Err(RemoveError::NotExcluded(path.clone()));
    };
    give_up(db, &link).map_err(RemoveError::State)?;
    Ok(shown)
}

#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    #[error("state database: {0}")]
    State(String),
    #[error("local folder: {0}")]
    Local(String),
    #[error("the local folder kept changing while it was scanned")]
    KeptChanging,
}

/// At startup, before any sync: the exclusions a stop left between their two steps are finished
/// (the local copy still as synced goes to the trash; already gone, its rows are forgotten) or
/// given up (it changed meanwhile: it stays synced, nothing is removed).
pub fn resume<L: LocalFs>(
    db: &mut StateDb,
    local: &mut L,
    now: Now,
    report: &mut dyn FnMut(Report),
) -> Result<(), ResumeError> {
    let state = |error: &dyn fmt::Display| ResumeError::State(error.to_string());
    let halfway: Vec<Exclusion> = db
        .load_exclusions()
        .map_err(|error| state(&error))?
        .into_iter()
        .filter(|exclusion| exclusion.stage == ExclusionStage::RemovingLocal)
        .collect();
    if halfway.is_empty() {
        return Ok(());
    }
    let Some(settings) = db.load_settings().map_err(|error| state(&error))? else {
        return Err(ResumeError::State("pdrive is not set up".to_owned()));
    };
    for exclusion in halfway {
        // Looked at again for each: the previous one changed the disk and the rows.
        let seen = match look(db, &settings, local) {
            Ok(seen) => seen,
            Err(AddError::KeptChanging) => return Err(ResumeError::KeptChanging),
            Err(AddError::Local(message)) => return Err(ResumeError::Local(message)),
            Err(error) => return Err(ResumeError::State(error.to_string())),
        };
        match removal(
            &seen.synced,
            &seen.observation,
            &seen.remote,
            &seen.exclusions,
            &exclusion.link,
        ) {
            Removal::Trash {
                identity,
                path,
                rows,
                ..
            } => match trash_folder(local, &seen.observation, &path, identity, now) {
                Ok(trashed) => {
                    complete(db, &exclusion, &rows, Some(&trashed), now)
                        .map_err(ResumeError::State)?;
                    report(Report::Done(Effect::Excluded {
                        path,
                        trashed_as: Some(trashed.trashed_as),
                    }));
                }
                Err(error) => {
                    give_up(db, &exclusion.link).map_err(ResumeError::State)?;
                    report(Report::Problem(Problem::NotExcluded {
                        path: exclusion.path.to_string(),
                        reason: error.to_string(),
                    }));
                }
            },
            Removal::Gone { rows } => {
                complete(db, &exclusion, &rows, None, now).map_err(ResumeError::State)?;
                report(Report::Done(Effect::Excluded {
                    path: exclusion.path.clone(),
                    trashed_as: None,
                }));
            }
            Removal::GiveUp(reason) => {
                give_up(db, &exclusion.link).map_err(ResumeError::State)?;
                report(Report::Problem(Problem::NotExcluded {
                    path: exclusion.path.to_string(),
                    reason: Refusal {
                        path: exclusion.path.clone(),
                        reason,
                    }
                    .to_string(),
                }));
            }
        }
    }
    Ok(())
}
