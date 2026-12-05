//! `pdrive exclude add|remove|list` (`docs/DEVELOPER_GUIDE.md § Selective sync`): a folder excluded
//! from the sync stays in Proton Drive and leaves the disk; an exclusion never deletes anything
//! remotely.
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
//! carries on as before, nothing was removed). A trash that fails is judged the same way, from a
//! new scan: it may have moved the folder before failing (an `fsync` after the rename). The
//! engine never sees an exclusion before it is `active`.
//!
//! [`resume`] runs at the end of [`super::recover`], before an `exclude add` without a daemon,
//! and at the start of each [`super::sync_once`] (one query when nothing is half-done): an
//! `exclude add` of the daemon whose trash failed without the folder being examined again would
//! otherwise leave a `removing_local` exclusion, and a plan would read the missing local copy as
//! a deletion to send to Proton.

use std::fmt;
use std::path::PathBuf;

use pdrive_engine::exclusion::{
    Excludable, NotExcludable, Removal, excludable, remote_path, removal,
};
use pdrive_engine::{
    Exclusions, LinkId, LocalExpectation, LocalInode, LocalObservation, LocalPath,
    RemoteObservation, SyncedId, SyncedTree,
};

use super::{Boundary, Effect, Interrupt, Now, Problem, Proceed, Report};
use crate::local::scan::{HashPolicy, ScanError};
use crate::local::{LocalFs, TrashError, TrashExpectation, Trashed};
use crate::state::{
    AuditCause, AuditEntry, AuditEvent, BeginError, ClearFailureError, CommitError,
    DeleteExclusionError, DeleteSyncedError, Exclusion, ExclusionStage, LoadExclusionsError,
    LoadMirrorError, LoadSettingsError, LoadSyncedError, MirrorObservationError, PruneMirrorError,
    RecordAuditError, RetrySubject, SaveExclusionError, Settings, StateDb, remote_observation,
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
pub enum MirrorViewError {
    #[error(transparent)]
    Load(#[from] LoadMirrorError),
    #[error(transparent)]
    Observation(#[from] MirrorObservationError),
}

fn mirror_view(db: &StateDb, settings: &Settings) -> Result<RemoteObservation, MirrorViewError> {
    let mirror = db.load_mirror()?;
    Ok(remote_observation(
        settings.remote_root.link.clone(),
        &mirror,
    )?)
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ActiveError(#[from] LoadExclusionsError);

/// The active exclusions, as the engine takes them.
pub fn active(db: &StateDb) -> Result<Exclusions, ActiveError> {
    Ok(Exclusions::new(
        db.load_exclusions()?
            .into_iter()
            .filter(|exclusion| exclusion.stage == ExclusionStage::Active)
            .map(|exclusion| exclusion.link),
    ))
}

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("state database: {0}")]
    Mirror(#[source] MirrorViewError),
    #[error("state database: {0}")]
    Exclusions(#[source] LoadExclusionsError),
}

/// The active exclusions, sorted by the path they have now.
pub fn list(db: &StateDb, settings: &Settings) -> Result<Vec<Listed>, ListError> {
    let remote = mirror_view(db, settings).map_err(ListError::Mirror)?;
    let mut listed: Vec<Listed> = db
        .load_exclusions()
        .map_err(ListError::Exclusions)?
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

/// The three states, for the engine's decisions.
struct Seen {
    synced: SyncedTree,
    observation: LocalObservation,
    remote: RemoteObservation,
    exclusions: Exclusions,
}

#[derive(Debug, thiserror::Error)]
pub enum LookError {
    #[error(transparent)]
    Synced(LoadSyncedError),
    #[error("the local folder kept changing while it was scanned")]
    KeptChanging,
    #[error(transparent)]
    Scan(ScanError),
    #[error(transparent)]
    Mirror(MirrorViewError),
    #[error(transparent)]
    Exclusions(ActiveError),
}

fn look<L: LocalFs>(db: &StateDb, settings: &Settings, local: &L) -> Result<Seen, LookError> {
    let synced = db.load_synced().map_err(LookError::Synced)?;
    // Hashed where the signature changed: a file touched but not edited is still synced.
    let scan = match local.scan(&HashPolicy::new(&synced, &[])) {
        Ok(scan) => scan,
        Err(ScanError::KeptChanging { .. }) => return Err(LookError::KeptChanging),
        Err(error) => return Err(LookError::Scan(error)),
    };
    Ok(Seen {
        remote: mirror_view(db, settings).map_err(LookError::Mirror)?,
        exclusions: active(db).map_err(LookError::Exclusions)?,
        synced,
        observation: scan.observation,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum CompleteError {
    #[error(transparent)]
    Begin(#[from] BeginError),
    #[error(transparent)]
    Forget(#[from] DeleteSyncedError),
    #[error(transparent)]
    ClearFailure(#[from] ClearFailureError),
    #[error(transparent)]
    SaveExclusion(#[from] SaveExclusionError),
    #[error(transparent)]
    Audit(#[from] RecordAuditError),
    #[error(transparent)]
    PruneMirror(#[from] PruneMirrorError),
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// Step 2's transaction: the rows forgotten, the exclusion active, the audit line (none when
/// where the local copy went is not known).
fn complete(
    db: &mut StateDb,
    exclusion: &Exclusion,
    rows: &[SyncedId],
    trashed: Option<&Trashed>,
    now: Now,
) -> Result<(), CompleteError> {
    let transaction = db.begin()?;
    for &row in rows {
        transaction.delete_synced(row)?;
        transaction.clear_failure(&RetrySubject::Synced(row))?;
    }
    transaction.save_exclusion(&Exclusion {
        stage: ExclusionStage::Active,
        ..exclusion.clone()
    })?;
    if let Some(trashed) = trashed {
        transaction.record_audit(&AuditEntry {
            at: now.unix,
            subject: PathBuf::from(exclusion.path.to_string()),
            event: AuditEvent::TrashedLocally {
                trashed_as: trashed.trashed_as.clone(),
            },
            cause: AuditCause::Excluded,
        })?;
    }
    // The verdicts only these rows named go with them.
    transaction.prune_gone_mirror_nodes()?;
    Ok(transaction.commit()?)
}

#[derive(Debug, thiserror::Error)]
pub enum GiveUpError {
    #[error(transparent)]
    Begin(#[from] BeginError),
    #[error(transparent)]
    Delete(#[from] DeleteExclusionError),
    #[error(transparent)]
    Commit(#[from] CommitError),
}

fn give_up(db: &mut StateDb, link: &LinkId) -> Result<(), GiveUpError> {
    let transaction = db.begin()?;
    transaction.delete_exclusion(link)?;
    Ok(transaction.commit()?)
}

/// The local copy of a folder to the trash, still as the scan saw it, everything in it included.
fn trash_folder<L: LocalFs>(
    local: &mut L,
    observation: &LocalObservation,
    path: &LocalPath,
    identity: LocalInode,
    now: Now,
) -> Result<Trashed, TrashError> {
    let expected =
        TrashExpectation::for_action(&LocalExpectation::Folder(identity), path, observation)
            .ok_or_else(|| TrashError::Changed(path.clone()))?;
    local.trash(path, &expected, now.local)
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct GoneAfterFailedTrashError(#[from] LookError);

/// After the trash reported a failure: the rows to forget if the local copy left the disk all
/// the same (a trash that moved it, then failed to make the move durable). Giving up then would
/// keep rows whose copy is gone, which the next run reads as a local deletion: the folder the
/// user wanted kept in Proton Drive would go to its trash.
fn gone_after_failed_trash<L: LocalFs>(
    db: &StateDb,
    settings: &Settings,
    local: &L,
    link: &LinkId,
) -> Result<Option<Vec<SyncedId>>, GoneAfterFailedTrashError> {
    let seen = look(db, settings, local)?;
    Ok(
        match removal(
            &seen.synced,
            &seen.observation,
            &seen.remote,
            &seen.exclusions,
            link,
        ) {
            Removal::Gone { rows } => Some(rows),
            Removal::Trash { .. } | Removal::GiveUp(_) => None,
        },
    )
}

/// What `pdrive exclude add` did with a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    /// Excluded; its local copy is in the trash there (`None`: it was only in Proton Drive, or
    /// it left the disk through a trash that failed afterwards, without saying where).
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
    Local(#[source] ScanError),
    #[error("state database: {0}")]
    Synced(#[source] LoadSyncedError),
    #[error("state database: {0}")]
    Mirror(#[source] MirrorViewError),
    #[error("state database: {0}")]
    Exclusions(#[source] ActiveError),
    #[error("state database: {0}")]
    Begin(#[source] BeginError),
    #[error("state database: {0}")]
    SaveExclusion(#[source] SaveExclusionError),
    #[error("state database: {0}")]
    Commit(#[source] CommitError),
    #[error("state database: {0}")]
    Complete(#[source] CompleteError),
    #[error("state database: {0}")]
    GiveUp(#[source] GiveUpError),
    /// The trash failed and the folder could not be looked at again: the exclusion stays
    /// halfway, finished or given up at the next startup ([`resume`]). Boxed: rare, and large.
    #[error("cannot exclude {path}: {trash}; and it cannot be checked again: {recheck}")]
    Unsettled {
        path: LocalPath,
        trash: Box<TrashError>,
        #[source]
        recheck: Box<GoneAfterFailedTrashError>,
    },
    /// Stopped at a boundary by the test's [`Interrupt`], as a crash.
    #[error("interrupted")]
    Interrupted,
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
    let seen = look(db, settings, local).map_err(|error| match error {
        LookError::Synced(error) => AddError::Synced(error),
        LookError::KeptChanging => AddError::KeptChanging,
        LookError::Scan(error) => AddError::Local(error),
        LookError::Mirror(error) => AddError::Mirror(error),
        LookError::Exclusions(error) => AddError::Exclusions(error),
    })?;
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
        complete(db, &exclusion, &[], None, now).map_err(AddError::Complete)?;
        return Ok(Added::Excluded {
            path: path.clone(),
            trashed_as: None,
        });
    };
    // Step 1.
    let transaction = db.begin().map_err(AddError::Begin)?;
    transaction
        .save_exclusion(&exclusion)
        .map_err(AddError::SaveExclusion)?;
    transaction.commit().map_err(AddError::Commit)?;
    if interrupt.at(Boundary::BeforeEffect) == Proceed::Crash {
        return Err(AddError::Interrupted);
    }
    // Step 2.
    let trashed = match trash_folder(local, &seen.observation, path, identity, now) {
        Ok(trashed) => trashed,
        Err(source) => {
            return match gone_after_failed_trash(db, settings, local, &link) {
                Ok(Some(rows)) => {
                    complete(db, &exclusion, &rows, None, now).map_err(AddError::Complete)?;
                    Ok(Added::Excluded {
                        path: path.clone(),
                        trashed_as: None,
                    })
                }
                Ok(None) => {
                    give_up(db, &link).map_err(AddError::GiveUp)?;
                    Err(AddError::Trash {
                        path: path.clone(),
                        source,
                    })
                }
                Err(recheck) => Err(AddError::Unsettled {
                    path: path.clone(),
                    trash: Box::new(source),
                    recheck: Box::new(recheck),
                }),
            };
        }
    };
    if interrupt.at(Boundary::AfterEffect) == Proceed::Crash {
        return Err(AddError::Interrupted);
    }
    complete(db, &exclusion, &rows, Some(&trashed), now).map_err(AddError::Complete)?;
    if interrupt.at(Boundary::AfterTransaction) == Proceed::Crash {
        return Err(AddError::Interrupted);
    }
    Ok(Added::Excluded {
        path: path.clone(),
        trashed_as: Some(trashed.trashed_as),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveError {
    #[error("{0} is not excluded")]
    NotExcluded(LocalPath),
    #[error(transparent)]
    List(ListError),
    #[error("state database: {0}")]
    Exclusions(#[source] LoadExclusionsError),
    #[error("state database: {0}")]
    GiveUp(#[source] GiveUpError),
}

/// `pdrive exclude remove <path>`: the folder is synced again from the next run on (downloaded,
/// merged with a local folder of the same name). Returns its path as listed.
pub fn remove(
    db: &mut StateDb,
    settings: &Settings,
    path: &LocalPath,
) -> Result<LocalPath, RemoveError> {
    let listed = list(db, settings).map_err(RemoveError::List)?;
    let recorded = db.load_exclusions().map_err(RemoveError::Exclusions)?;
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
    give_up(db, &link).map_err(RemoveError::GiveUp)?;
    Ok(shown)
}

#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    #[error("state database: {0}")]
    Exclusions(#[source] LoadExclusionsError),
    #[error("state database: {0}")]
    Settings(#[source] LoadSettingsError),
    #[error("state database: pdrive is not set up")]
    NotSetUp,
    #[error("state database: {0}")]
    Synced(#[source] LoadSyncedError),
    #[error("state database: {0}")]
    Mirror(#[source] MirrorViewError),
    #[error("state database: {0}")]
    Active(#[source] ActiveError),
    #[error("state database: {0}")]
    Complete(#[source] CompleteError),
    #[error("state database: {0}")]
    GiveUp(#[source] GiveUpError),
    #[error("local folder: {0}")]
    Local(#[source] ScanError),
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
    let looked = |error: LookError| match error {
        LookError::Synced(error) => ResumeError::Synced(error),
        LookError::KeptChanging => ResumeError::KeptChanging,
        LookError::Scan(error) => ResumeError::Local(error),
        LookError::Mirror(error) => ResumeError::Mirror(error),
        LookError::Exclusions(error) => ResumeError::Active(error),
    };
    let halfway: Vec<Exclusion> = db
        .load_exclusions()
        .map_err(ResumeError::Exclusions)?
        .into_iter()
        .filter(|exclusion| exclusion.stage == ExclusionStage::RemovingLocal)
        .collect();
    if halfway.is_empty() {
        return Ok(());
    }
    let Some(settings) = db.load_settings().map_err(ResumeError::Settings)? else {
        return Err(ResumeError::NotSetUp);
    };
    for exclusion in halfway {
        // Looked at again for each: the previous one changed the disk and the rows.
        let seen = look(db, &settings, local).map_err(looked)?;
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
                        .map_err(ResumeError::Complete)?;
                    report(Report::Done(Effect::Excluded {
                        path,
                        trashed_as: Some(trashed.trashed_as),
                    }));
                }
                Err(error) => {
                    let gone = gone_after_failed_trash(db, &settings, local, &exclusion.link)
                        .map_err(|GoneAfterFailedTrashError(error)| looked(error))?;
                    if let Some(rows) = gone {
                        complete(db, &exclusion, &rows, None, now)
                            .map_err(ResumeError::Complete)?;
                        report(Report::Done(Effect::Excluded {
                            path,
                            trashed_as: None,
                        }));
                    } else {
                        give_up(db, &exclusion.link).map_err(ResumeError::GiveUp)?;
                        report(Report::Problem(Problem::NotExcluded {
                            path: exclusion.path.to_string(),
                            reason: error.to_string(),
                        }));
                    }
                }
            },
            Removal::Gone { rows } => {
                complete(db, &exclusion, &rows, None, now).map_err(ResumeError::Complete)?;
                report(Report::Done(Effect::Excluded {
                    path: exclusion.path.clone(),
                    trashed_as: None,
                }));
            }
            Removal::GiveUp(reason) => {
                give_up(db, &exclusion.link).map_err(ResumeError::GiveUp)?;
                report(Report::Problem(Problem::NotExcluded {
                    path: exclusion.path.to_string(),
                    reason: Refusal {
                        path: exclusion.path.clone(),
                        reason: reason.into(),
                    }
                    .to_string(),
                }));
            }
        }
    }
    Ok(())
}
