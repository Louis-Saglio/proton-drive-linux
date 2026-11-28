//! The requests of `pdrive exclude add|remove|list` (ticket 019), carried out by the daemon's
//! control thread between two runs or, when no daemon runs, by the command itself: the paths as
//! the user gave them (absolute), placed in the synced folder, then
//! [`crate::sync::exclusion`].

use std::path::Path;

use pdrive_engine::LocalPath;
use pdrive_engine::status::Place;

use crate::daemon::serve::place_of;
use crate::ipc::ExclusionsView;
use crate::local::LocalFs;
use crate::state::{Settings, StateDb};
use crate::sync::exclusion::{self, Added};
use crate::sync::{Effect, Now, Uninterrupted};

/// A path asked about, as a path below the synced folder; `Err` says why it cannot be excluded.
fn placed(asked: &str, root: &Path) -> Result<LocalPath, String> {
    match place_of(Path::new(asked), root) {
        Place::Inside(path) => Ok(path),
        Place::Root => Err(format!(
            "cannot exclude {asked}: it is the synced folder itself"
        )),
        Place::Reserved => Err(format!(
            "cannot exclude {asked}: it is pdrive's own folder, never synced"
        )),
        Place::Outside => Err(format!(
            "cannot exclude {asked}: it is not in the synced folder ({})",
            root.display()
        )),
        Place::Unnameable(reason) => Err(format!("cannot exclude {asked}: {reason}")),
        Place::Excluded => Err(format!("{asked} is excluded already")),
    }
}

/// The paths of the exclusions now, relative to the synced folder, sorted.
pub fn listed(db: &StateDb, settings: &Settings) -> Result<Vec<String>, String> {
    Ok(exclusion::list(db, settings)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|listed| listed.path.to_string())
        .collect())
}

/// `pdrive exclude list`.
pub fn list(db: &StateDb, settings: &Settings) -> Result<ExclusionsView, String> {
    Ok(ExclusionsView {
        excluded: listed(db, settings)?,
        removed: Vec::new(),
        refused: Vec::new(),
    })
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
) -> Result<ExclusionsView, String> {
    let mut refused = Vec::new();
    for asked in paths {
        let path = match placed(asked, &settings.local_root) {
            Ok(path) => path,
            Err(reason) => {
                refused.push(reason);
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
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(ExclusionsView {
        excluded: listed(db, settings)?,
        removed: Vec::new(),
        refused,
    })
}

/// `pdrive exclude remove`: the folders are synced again from the next run on.
pub fn remove(
    db: &mut StateDb,
    settings: &Settings,
    paths: &[String],
) -> Result<ExclusionsView, String> {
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
            _ => {
                refused.push(format!("{asked} is not excluded"));
                continue;
            }
        };
        match exclusion::remove(db, settings, &path) {
            Ok(shown) => removed.push(shown.to_string()),
            Err(error @ exclusion::RemoveError::NotExcluded(_)) => refused.push(error.to_string()),
            Err(error) => return Err(error.to_string()),
        }
    }
    removed.sort();
    Ok(ExclusionsView {
        excluded: listed(db, settings)?,
        removed,
        refused,
    })
}
