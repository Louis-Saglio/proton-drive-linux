//! The requests of `pdrive exclude add|remove|list`, carried out by the daemon's
//! control thread between two runs or, when no daemon runs, by the command itself: the paths as
//! the user gave them (absolute), placed in the synced folder, then
//! [`crate::sync::exclusion`].

use std::path::{Path, PathBuf};

use pdrive_engine::LocalPath;
use pdrive_engine::status::Place;

use crate::daemon::serve::place_of;
use crate::ipc::ExclusionsView;
use crate::local::LocalFs;
use crate::state::{Settings, StateDb};
use crate::sync::exclusion::{self, Added};
use crate::sync::{Effect, Now, Uninterrupted};

/// Why a path asked about cannot be excluded, before anything is looked at.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum PlaceRefusal {
    #[error("cannot exclude {0}: it is the synced folder itself")]
    Root(String),
    #[error("cannot exclude {0}: it is pdrive's own folder, never synced")]
    Reserved(String),
    #[error("cannot exclude {asked}: it is not in the synced folder ({})", .root.display())]
    Outside { asked: String, root: PathBuf },
    #[error("cannot exclude {asked}: {reason}")]
    Unnameable { asked: String, reason: String },
    #[error("{0} is excluded already")]
    Excluded(String),
}

/// A path asked about, as a path below the synced folder.
fn placed(asked: &str, root: &Path) -> Result<LocalPath, PlaceRefusal> {
    match place_of(Path::new(asked), root) {
        Place::Inside(path) => Ok(path),
        Place::Root => Err(PlaceRefusal::Root(asked.to_owned())),
        Place::Reserved => Err(PlaceRefusal::Reserved(asked.to_owned())),
        Place::Outside => Err(PlaceRefusal::Outside {
            asked: asked.to_owned(),
            root: root.to_path_buf(),
        }),
        Place::Unnameable(reason) => Err(PlaceRefusal::Unnameable {
            asked: asked.to_owned(),
            reason,
        }),
        Place::Excluded => Err(PlaceRefusal::Excluded(asked.to_owned())),
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ListedError(#[from] exclusion::ListError);

/// The paths of the exclusions now, relative to the synced folder, sorted.
pub fn listed(db: &StateDb, settings: &Settings) -> Result<Vec<String>, ListedError> {
    Ok(exclusion::list(db, settings)?
        .into_iter()
        .map(|listed| listed.path.to_string())
        .collect())
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ListExclusionsError(#[from] ListedError);

/// `pdrive exclude list`.
pub fn list(db: &StateDb, settings: &Settings) -> Result<ExclusionsView, ListExclusionsError> {
    Ok(ExclusionsView {
        excluded: listed(db, settings)?,
        removed: Vec::new(),
        refused: Vec::new(),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum AddExclusionsError {
    #[error(transparent)]
    Exclude(exclusion::AddError),
    #[error(transparent)]
    Listed(ListedError),
}

/// `pdrive exclude add`: each folder in turn (each from a new scan: the previous one changed the
/// disk); what is refused is said, the rest is done. `done` hears of each exclusion carried out.
pub fn add<L: LocalFs>(
    db: &mut StateDb,
    settings: &Settings,
    local: &mut L,
    paths: &[String],
    now: Now,
    done: &mut dyn FnMut(Effect),
) -> Result<ExclusionsView, AddExclusionsError> {
    let mut refused = Vec::new();
    for asked in paths {
        let path = match placed(asked, &settings.local_root) {
            Ok(path) => path,
            Err(refusal) => {
                refused.push(refusal.to_string());
                continue;
            }
        };
        match exclusion::add(db, settings, local, &path, now, &mut Uninterrupted) {
            Ok(Added::Excluded { path, trashed_as }) => {
                done(Effect::Excluded { path, trashed_as });
            }
            Ok(Added::AlreadyExcluded) => {}
            Err(
                error @ (exclusion::AddError::Refused(_)
                | exclusion::AddError::Trash { .. }
                | exclusion::AddError::KeptChanging),
            ) => refused.push(error.to_string()),
            Err(error) => return Err(AddExclusionsError::Exclude(error)),
        }
    }
    Ok(ExclusionsView {
        excluded: listed(db, settings).map_err(AddExclusionsError::Listed)?,
        removed: Vec::new(),
        refused,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveExclusionsError {
    #[error(transparent)]
    Remove(exclusion::RemoveError),
    #[error(transparent)]
    Listed(ListedError),
}

/// `pdrive exclude remove`: the folders are synced again from the next run on.
pub fn remove(
    db: &mut StateDb,
    settings: &Settings,
    paths: &[String],
) -> Result<ExclusionsView, RemoveExclusionsError> {
    let mut removed = Vec::new();
    let mut refused = Vec::new();
    for asked in paths {
        let path = match place_of(Path::new(asked), &settings.local_root) {
            Place::Inside(path) => path,
            Place::Outside => {
                refused.push(format!(
                    "{asked} is not excluded: it is not in the synced folder ({})",
                    settings.local_root.display()
                ));
                continue;
            }
            Place::Root | Place::Reserved | Place::Excluded | Place::Unnameable(_) => {
                refused.push(format!("{asked} is not excluded"));
                continue;
            }
        };
        match exclusion::remove(db, settings, &path) {
            Ok(shown) => removed.push(shown.to_string()),
            Err(error @ exclusion::RemoveError::NotExcluded(_)) => refused.push(error.to_string()),
            Err(error) => return Err(RemoveExclusionsError::Remove(error)),
        }
    }
    removed.sort();
    Ok(ExclusionsView {
        excluded: listed(db, settings).map_err(RemoveExclusionsError::Listed)?,
        removed,
        refused,
    })
}
