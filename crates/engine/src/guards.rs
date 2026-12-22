//! Safety guards (`DEVELOPER_GUIDE` § Guards), pure and tested as such. They stop or hold what a
//! plan would destroy when the inputs look like an accident rather than the user's intent: a root
//! that disappeared or was replaced (an unmounted disk, a recreated folder), a wave of
//! deletions, a remote mirror that is not settled yet.
//!
//! The mass-deletion guard counts the rows a trash takes with it, not the actions: a folder of 60
//! files counts as 61.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::model::{LinkId, LocalInode, LocalObservation, SyncedTree, VolumeId};
use crate::reconcile::{Action, ActionId, Plan, PlannedAction};

/// How many deletions one side may take in one cycle without the user's confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletionLimit(pub usize);

/// The limit pdrive syncs with. High, because both trashes keep what is deleted, and a guard that
/// stops daily life (a git repository repacking itself deletes dozens of files at once) teaches
/// the user to confirm without looking. A number rather than a share of the synced nodes: a
/// handful of deletions would reach a share of a small tree, and a tree that grows would release
/// what was held.
pub const MASS_DELETION_LIMIT: DeletionLimit = DeletionLimit(1000);

/// The random identifier written in `.pdrive/root-id` at `pdrive init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootMarker(pub String);

/// The local root as recorded at `pdrive init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRootRecord {
    pub identity: LocalInode,
    pub marker: RootMarker,
}

/// The local root as found now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalRootState {
    Missing,
    Present {
        identity: LocalInode,
        marker: Option<RootMarker>,
    },
}

/// The synced remote folder as recorded at `pdrive init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRootRecord {
    pub volume: VolumeId,
    pub link: LinkId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteRootStatus {
    Active,
    Trashed,
    /// Moved out of "My files".
    OutsideMyFiles,
    Missing,
}

/// The synced remote folder as found now (the link resolved from the recorded path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRootObservation {
    pub volume: VolumeId,
    pub link: LinkId,
    pub status: RemoteRootStatus,
}

/// Why nothing may be done this cycle: the daemon stops and asks for intervention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootProblem {
    LocalRootMissing,
    /// Another folder (another inode) stands at the root's path.
    LocalRootReplaced,
    LocalMarkerMissing,
    LocalMarkerDifferent,
    /// Empty while nodes are synced: an unmounted disk looks exactly like this (the community
    /// client's bug B54).
    LocalRootEmptied,
    RemoteRootChanged,
    RemoteVolumeChanged,
    RemoteRootTrashed,
    RemoteRootOutsideMyFiles,
    RemoteRootMissing,
}

impl fmt::Display for RootProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::LocalRootMissing => "the local folder is missing",
            Self::LocalRootReplaced => "the local folder was replaced by another folder",
            Self::LocalMarkerMissing => "the local folder lost its .pdrive marker",
            Self::LocalMarkerDifferent => "the local folder belongs to another pdrive setup",
            Self::LocalRootEmptied => "the local folder is empty while files are synced",
            Self::RemoteRootChanged => "the remote folder is not the one set up",
            Self::RemoteVolumeChanged => "the remote folder moved to another volume",
            Self::RemoteRootTrashed => "the remote folder is in the trash",
            Self::RemoteRootOutsideMyFiles => "the remote folder left My files",
            Self::RemoteRootMissing => "the remote folder is missing",
        })
    }
}

impl std::error::Error for RootProblem {}

/// Checks both roots before anything is planned.
pub fn check_roots(
    expected_local: &LocalRootRecord,
    local: &LocalRootState,
    observation: &LocalObservation,
    expected_remote: &RemoteRootRecord,
    remote: &RemoteRootObservation,
    synced: &SyncedTree,
) -> Result<(), RootProblem> {
    match local {
        LocalRootState::Missing => return Err(RootProblem::LocalRootMissing),
        LocalRootState::Present { identity, marker } => {
            if *identity != expected_local.identity {
                return Err(RootProblem::LocalRootReplaced);
            }
            match marker {
                None => return Err(RootProblem::LocalMarkerMissing),
                Some(marker) if *marker != expected_local.marker => {
                    return Err(RootProblem::LocalMarkerDifferent);
                }
                Some(_) => {}
            }
        }
    }
    if observation.is_empty() && !synced.is_empty() {
        return Err(RootProblem::LocalRootEmptied);
    }
    if remote.volume != expected_remote.volume {
        return Err(RootProblem::RemoteVolumeChanged);
    }
    if remote.link != expected_remote.link {
        return Err(RootProblem::RemoteRootChanged);
    }
    match remote.status {
        RemoteRootStatus::Active => Ok(()),
        RemoteRootStatus::Trashed => Err(RootProblem::RemoteRootTrashed),
        RemoteRootStatus::OutsideMyFiles => Err(RootProblem::RemoteRootOutsideMyFiles),
        RemoteRootStatus::Missing => Err(RootProblem::RemoteRootMissing),
    }
}

/// The remote event consumer's mode (`crates/pdrive/src/sync/remote_mirror.rs`): only `Steady`
/// trusts the mirror enough to delete local files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteMode {
    Bootstrap,
    Steady,
    Resync,
}

/// Whether the user confirmed the pending deletions (`pdrive resume --allow-deletions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionAllowance {
    AskFirst,
    Confirmed,
}

/// How many synced nodes a plan would trash on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MassDeletion {
    pub local: usize,
    pub remote: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldCause {
    MassDeletion,
    RemoteNotSteady,
    /// Needs a held action.
    DependsOnHeld(ActionId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldAction {
    pub action: PlannedAction,
    pub cause: HoldCause,
}

/// A plan with its held actions taken out; the rest (creations, edits) goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedPlan {
    pub plan: Plan,
    pub held: Vec<HeldAction>,
    /// Set when the deletions wait for the user's confirmation.
    pub mass_deletion: Option<MassDeletion>,
}

/// Holds the trashes a cycle must not carry out on its own: all of them on both sides when one
/// side would lose more nodes than `limit` (unless confirmed), local ones while the remote mirror
/// is not settled; and whatever depends on a held action.
#[must_use]
pub fn hold_deletions(
    plan: Plan,
    mode: RemoteMode,
    allowance: DeletionAllowance,
    limit: DeletionLimit,
) -> GuardedPlan {
    let mut counts = MassDeletion {
        local: 0,
        remote: 0,
    };
    for planned in &plan.actions {
        match &planned.action {
            Action::TrashLocal { forgets, .. } => counts.local += forgets.len().max(1),
            Action::TrashRemote { forgets, .. } => counts.remote += forgets.len().max(1),
            Action::Adopt { .. }
            | Action::Forget { .. }
            | Action::Upload { .. }
            | Action::UploadRevision { .. }
            | Action::Download { .. }
            | Action::DownloadRevision { .. }
            | Action::CreateLocalFolder { .. }
            | Action::CreateRemoteFolder { .. }
            | Action::MoveLocal { .. }
            | Action::MoveRemote { .. }
            | Action::RenameLocalToConflictCopy { .. }
            | Action::ReportUnsyncable { .. } => {}
        }
    }
    let mass = (counts.local > limit.0 || counts.remote > limit.0)
        && allowance == DeletionAllowance::AskFirst;
    let trash_cause = |action: &Action| {
        let trash_local = matches!(action, Action::TrashLocal { .. });
        let trash_remote = matches!(action, Action::TrashRemote { .. });
        if mass && (trash_local || trash_remote) {
            Some(HoldCause::MassDeletion)
        } else if trash_local && mode != RemoteMode::Steady {
            Some(HoldCause::RemoteNotSteady)
        } else {
            None
        }
    };
    // A node to trash that sits where another must go is first parked under a hidden name
    // (DEVELOPER_GUIDE § Reconciliation), on the side of its trash; the trash then depends on
    // that move. Carried out while the trash waits, the parking would hide the user's file
    // under `.pdrive-swap-…` for as long as the deletion waits: it waits with it.
    let parkings: HashMap<ActionId, HoldCause> = plan
        .actions
        .iter()
        .filter_map(|planned| {
            let cause = trash_cause(&planned.action)?;
            let node = match &planned.action {
                Action::TrashLocal { node, .. } | Action::TrashRemote { node, .. } => *node,
                Action::Adopt { .. }
                | Action::Forget { .. }
                | Action::Upload { .. }
                | Action::UploadRevision { .. }
                | Action::Download { .. }
                | Action::DownloadRevision { .. }
                | Action::CreateLocalFolder { .. }
                | Action::CreateRemoteFolder { .. }
                | Action::MoveLocal { .. }
                | Action::MoveRemote { .. }
                | Action::RenameLocalToConflictCopy { .. }
                | Action::ReportUnsyncable { .. } => return None,
            };
            let local = matches!(planned.action, Action::TrashLocal { .. });
            Some(
                plan.actions
                    .iter()
                    .filter(move |candidate| planned.depends_on.contains(&candidate.id))
                    .filter(move |candidate| match &candidate.action {
                        Action::MoveLocal { node: moved, .. } => local && *moved == node,
                        Action::MoveRemote { node: moved, .. } => !local && *moved == node,
                        Action::Adopt { .. }
                        | Action::Forget { .. }
                        | Action::Upload { .. }
                        | Action::UploadRevision { .. }
                        | Action::Download { .. }
                        | Action::DownloadRevision { .. }
                        | Action::CreateLocalFolder { .. }
                        | Action::CreateRemoteFolder { .. }
                        | Action::TrashLocal { .. }
                        | Action::TrashRemote { .. }
                        | Action::RenameLocalToConflictCopy { .. }
                        | Action::ReportUnsyncable { .. } => false,
                    })
                    .map(move |parking| (parking.id, cause)),
            )
        })
        .flatten()
        .collect();
    let Plan {
        actions,
        hash_requests,
    } = plan;
    let mut kept = Vec::with_capacity(actions.len());
    let mut held: Vec<HeldAction> = Vec::new();
    let mut held_ids: HashSet<ActionId> = HashSet::new();
    for planned in actions {
        let cause = trash_cause(&planned.action)
            .or_else(|| parkings.get(&planned.id).copied())
            .or_else(|| {
                planned
                    .depends_on
                    .iter()
                    .find(|dependency| held_ids.contains(dependency))
                    .map(|&dependency| HoldCause::DependsOnHeld(dependency))
            });
        match cause {
            Some(cause) => {
                held_ids.insert(planned.id);
                held.push(HeldAction {
                    action: planned,
                    cause,
                });
            }
            None => kept.push(planned),
        }
    }
    GuardedPlan {
        plan: Plan {
            actions: kept,
            hash_requests,
        },
        held,
        mass_deletion: mass.then_some(counts),
    }
}
