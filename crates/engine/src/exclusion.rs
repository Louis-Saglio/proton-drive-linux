//! Selective sync (`DEVELOPER_GUIDE` § Selective sync): a folder the user excluded stays in Proton
//! Drive and leaves the disk; excluding it never deletes anything remotely (the community client's
//! bug B197: adding an exclusion pattern trashed the remote copy, "in the database, absent from the
//! scan" read as a deletion).
//!
//! A folder is excluded by its link, so that the exclusion follows it when another client moves
//! or renames it, and survives a trash and restore (same link). The engine applies the same
//! filter to the three states ([`crate::delta::pair`], [`crate::reconcile`]): an excluded
//! folder and what is below it in the remote mirror are paired with nothing and never touched;
//! a synced node moved into it by another client leaves the sync (its local copy goes to the
//! trash, as for a node moved out of the synced folder); a local entry at its place is a
//! "selective sync conflict", neither uploaded nor deleted.
//!
//! This module decides what `pdrive exclude add` may do with a folder ([`excludable`]): only a
//! folder whose local subtree is entirely synced leaves the disk, since the remote copy is then
//! the same; and, after a crash between the two steps of an exclusion, what is left to do
//! ([`removal`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::delta::{Anchoring, DeletionProof, Delta, Pairing, pair};
use crate::model::{
    Completeness, LinkId, LocalEntryId, LocalEntryKind, LocalInode, LocalName, LocalObservation,
    LocalPath, NodeKind, NodeName, RemoteKind, RemoteName, RemoteObservation, SyncedId, SyncedNode,
    SyncedParent, SyncedTree,
};
use crate::reconcile::UnsyncableReason;

/// The remote folders excluded from the sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exclusions(BTreeSet<LinkId>);

impl Exclusions {
    #[must_use]
    pub fn new(links: impl IntoIterator<Item = LinkId>) -> Self {
        Self(links.into_iter().collect())
    }

    #[must_use]
    pub fn contains(&self, link: &LinkId) -> bool {
        self.0.contains(link)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn links(&self) -> impl Iterator<Item = &LinkId> {
        self.0.iter()
    }
}

/// Where a remote node is below the synced root, by names: `None` if a name on the way cannot be
/// held locally, or if the node does not hang from the root in the mirror.
#[must_use]
pub fn remote_path(remote: &RemoteObservation, link: &LinkId) -> Option<LocalPath> {
    let mut names = Vec::new();
    let mut current = remote.get(link)?;
    for _ in 0..=remote.nodes().len() {
        let RemoteName::Valid(name) = &current.name else {
            return None;
        };
        names.push(name.clone());
        if current.parent == *remote.root() {
            names.reverse();
            return LocalPath::new(names);
        }
        current = remote.get(&current.parent)?;
    }
    None
}

/// What is not synced yet below a folder to exclude.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    /// A local file or folder Proton Drive does not have.
    NotInProtonDrive,
    /// Edited, moved or renamed here, not synced yet.
    ChangedHere,
    /// Deleted here, and Proton Drive does not know yet.
    DeletedHere,
    /// The folder itself changed in Proton Drive (moved, renamed, trashed), not synced yet.
    ChangedInProtonDrive,
    /// Proton Drive's version cannot be checked (a name that cannot be decrypted or held here,
    /// a node the mirror does not show): the local copy may be the only one that can be read.
    UncheckedInProtonDrive,
    /// What pdrive never syncs (a link, a name that is not UTF-8, a folder it cannot read): it
    /// would leave the disk without being anywhere else.
    Unsyncable(UnsyncableReason),
}

impl fmt::Display for Pending {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInProtonDrive => formatter.write_str("is not in Proton Drive yet"),
            Self::ChangedHere => formatter.write_str("changed here and is not synced yet"),
            Self::DeletedHere => {
                formatter.write_str("was deleted here and Proton Drive does not know yet")
            }
            Self::ChangedInProtonDrive => {
                formatter.write_str("changed in Proton Drive and is not synced yet")
            }
            Self::UncheckedInProtonDrive => formatter.write_str(
                "cannot be checked in Proton Drive (its copy here may be the only one that can \
                 be read)",
            ),
            Self::Unsyncable(UnsyncableReason::LocalNameNotUtf8) => {
                formatter.write_str("has a name that is not valid UTF-8, which pdrive cannot sync")
            }
            Self::Unsyncable(UnsyncableReason::LocalFolderUnreadable) => {
                formatter.write_str("cannot be read")
            }
            Self::Unsyncable(_) => formatter.write_str("is something pdrive does not sync"),
        }
    }
}

/// The first thing below a folder that is not synced: where (`None` for a name that is not
/// UTF-8, which has no path to show), and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotSynced {
    pub path: Option<LocalPath>,
    pub pending: Pending,
}

/// What excluding a folder takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Excludable {
    /// Synced, here as in Proton Drive: the local folder goes to the trash, these rows (the
    /// folder's and every one below it) are forgotten.
    Synced {
        link: LinkId,
        folder: LocalEntryId,
        identity: LocalInode,
        rows: Vec<SyncedId>,
    },
    /// Only in Proton Drive (not downloaded yet): nothing to remove.
    RemoteOnly { link: LinkId },
}

/// Children of each synced row (and of the root) by name.
fn synced_children(synced: &SyncedTree) -> HashMap<(SyncedParent, &NodeName), &SyncedNode> {
    synced
        .nodes()
        .iter()
        .map(|node| ((node.parent, &node.name), node))
        .collect()
}

fn synced_path(synced: &SyncedTree, id: SyncedId) -> Option<LocalPath> {
    let mut names = Vec::new();
    let mut current = synced.get(id)?;
    for _ in 0..=synced.len() {
        names.push(current.name.clone());
        match current.parent {
            SyncedParent::Root => {
                names.reverse();
                return LocalPath::new(names);
            }
            SyncedParent::Node(parent) => current = synced.get(parent)?,
        }
    }
    None
}

/// The paths of the observation's entries (`None` below a name that is not UTF-8).
fn entry_paths(local: &LocalObservation) -> Vec<Option<Vec<NodeName>>> {
    let mut paths: Vec<Option<Vec<NodeName>>> = Vec::with_capacity(local.entries().len());
    for entry in local.entries() {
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
}

/// The row and every row below it, parents first.
fn subtree(synced: &SyncedTree, top: SyncedId) -> Vec<SyncedId> {
    let mut inside: HashSet<SyncedId> = HashSet::from([top]);
    let mut rows = vec![top];
    for node in synced.nodes() {
        if let SyncedParent::Node(parent) = node.parent
            && inside.contains(&parent)
            && inside.insert(node.id)
        {
            rows.push(node.id);
        }
    }
    rows
}

/// Why a synced folder cannot leave the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncedNotExcludable {
    /// Its row is not in the pairing, or its local entry not in the observation.
    NotFound,
    NotAFolder,
    /// Another client moved it into an excluded folder.
    AlreadyExcluded,
    /// Excluding it now would take off the disk what Proton Drive does not have.
    NotSynced(NotSynced),
}

/// Whether a synced folder can leave the disk: everything below it, here, is what was synced,
/// unchanged; and the folder is where it was in Proton Drive.
fn check_synced(
    synced: &SyncedTree,
    local: &LocalObservation,
    remote: &RemoteObservation,
    pairing: &Pairing,
    row: &SyncedNode,
) -> Result<Excludable, SyncedNotExcludable> {
    let not_synced = |path: Option<LocalPath>, pending| {
        Err(SyncedNotExcludable::NotSynced(NotSynced { path, pending }))
    };
    let path = synced_path(synced, row.id);
    if row.node_kind() != NodeKind::Folder {
        return Err(SyncedNotExcludable::NotAFolder);
    }
    let Some((local_delta, remote_delta)) = pairing.deltas(row.id) else {
        return Err(SyncedNotExcludable::NotFound);
    };
    match remote_delta {
        Delta::Unchanged => {}
        Delta::Deleted(DeletionProof::Excluded) => {
            return Err(SyncedNotExcludable::AlreadyExcluded);
        }
        Delta::Moved
        | Delta::Edited
        | Delta::MovedAndEdited
        | Delta::Deleted(_)
        | Delta::Vacant
        | Delta::Unknown(_) => return not_synced(path, Pending::ChangedInProtonDrive),
    }
    let folder = match (local_delta, pairing.local_entry(row.id)) {
        (Delta::Unchanged, Some(folder)) => folder,
        (Delta::Deleted(_), _) => return not_synced(path, Pending::DeletedHere),
        _ => return not_synced(path, Pending::ChangedHere),
    };
    let Some(entry) = local.get(folder) else {
        return Err(SyncedNotExcludable::NotFound);
    };
    // Where it was synced, on both sides: a folder above it moved and not synced yet is a
    // change still to carry out.
    let paths = entry_paths(local);
    let here = paths
        .get(folder.0)
        .cloned()
        .flatten()
        .and_then(LocalPath::new);
    if here != path {
        return not_synced(path, Pending::ChangedHere);
    }
    if remote_path(remote, &row.remote) != path {
        return not_synced(path, Pending::ChangedInProtonDrive);
    }
    if let LocalEntryKind::Folder(Completeness::Unknown(_)) = entry.kind {
        return not_synced(
            path,
            Pending::Unsyncable(UnsyncableReason::LocalFolderUnreadable),
        );
    }
    let rows = subtree(synced, row.id);
    let inside: HashSet<SyncedId> = rows.iter().copied().collect();
    // Every local entry below the folder must be one of these rows (what cannot be read or
    // synced is said first: it explains the rows not seen below it).
    let shown = |index: usize| paths.get(index).cloned().flatten().and_then(LocalPath::new);
    let mut below = vec![false; local.entries().len()];
    for (index, candidate) in local.entries().iter().enumerate() {
        let Some(parent) = candidate.parent else {
            continue;
        };
        if parent != folder && !below.get(parent.0).copied().unwrap_or(false) {
            continue;
        }
        if let Some(flag) = below.get_mut(index) {
            *flag = true;
        }
        let pending = match (&candidate.name, &candidate.kind) {
            (LocalName::NotUtf8, _) => {
                Some(Pending::Unsyncable(UnsyncableReason::LocalNameNotUtf8))
            }
            (_, LocalEntryKind::Unsupported(kind)) => Some(Pending::Unsyncable(
                UnsyncableReason::LocalUnsupported(*kind),
            )),
            (_, LocalEntryKind::Folder(Completeness::Unknown(_))) => {
                Some(Pending::Unsyncable(UnsyncableReason::LocalFolderUnreadable))
            }
            _ => match pairing
                .synced_of_local
                .get(index)
                .copied()
                .flatten()
                .and_then(|position| synced.nodes().get(position))
                .map(|node| node.id)
            {
                None => Some(Pending::NotInProtonDrive),
                Some(id) if !inside.contains(&id) => Some(Pending::ChangedHere),
                Some(_) => None,
            },
        };
        if let Some(pending) = pending {
            return not_synced(shown(index), pending);
        }
    }
    // And every row below it must still be there, as synced (an entry found above is one);
    // and be in Proton Drive as something pdrive can check.
    for &id in rows.iter().skip(1) {
        match pairing.deltas(id) {
            Some((Delta::Unchanged | Delta::Vacant, Delta::Unknown(_))) => {
                return not_synced(synced_path(synced, id), Pending::UncheckedInProtonDrive);
            }
            // Deleted in Proton Drive while pdrive puts it back there: the local copy may be the
            // only one.
            Some((_, Delta::Vacant)) => {
                return not_synced(synced_path(synced, id), Pending::NotInProtonDrive);
            }
            Some((Delta::Unchanged | Delta::Vacant, _)) => {}
            Some((Delta::Deleted(_), _)) => {
                return not_synced(synced_path(synced, id), Pending::DeletedHere);
            }
            _ => return not_synced(synced_path(synced, id), Pending::ChangedHere),
        }
    }
    Ok(Excludable::Synced {
        link: row.remote.clone(),
        folder,
        identity: entry.identity,
        rows,
    })
}

/// Why a folder cannot be excluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotExcludable {
    /// Neither synced nor in Proton Drive.
    NotFound,
    NotAFolder,
    /// The folder is excluded already, or is inside an excluded folder.
    AlreadyExcluded,
    /// Excluding it now would take off the disk what Proton Drive does not have.
    NotSynced(NotSynced),
}

impl From<SyncedNotExcludable> for NotExcludable {
    fn from(refusal: SyncedNotExcludable) -> Self {
        match refusal {
            SyncedNotExcludable::NotFound => Self::NotFound,
            SyncedNotExcludable::NotAFolder => Self::NotAFolder,
            SyncedNotExcludable::AlreadyExcluded => Self::AlreadyExcluded,
            SyncedNotExcludable::NotSynced(not_synced) => Self::NotSynced(not_synced),
        }
    }
}

/// What `pdrive exclude add <target>` may do. `target` is a path below the local root, as the
/// user sees it: a synced folder (it must be entirely synced, here as in Proton Drive), or a
/// folder only in Proton Drive (nothing with its path here).
pub fn excludable(
    synced: &SyncedTree,
    local: &LocalObservation,
    remote: &RemoteObservation,
    exclusions: &Exclusions,
    target: &LocalPath,
) -> Result<Excludable, NotExcludable> {
    let pairing = pair(synced, local, remote, exclusions);
    let children = synced_children(synced);
    let mut parent = SyncedParent::Root;
    let mut row = None;
    for name in target.components() {
        let Some(node) = children.get(&(parent, name)) else {
            row = None;
            break;
        };
        parent = SyncedParent::Node(node.id);
        row = Some(*node);
    }
    if let Some(row) = row {
        return check_synced(synced, local, remote, &pairing, row).map_err(NotExcludable::from);
    }

    // Not synced: a folder of the mirror, not downloaded yet.
    let mut by_place: HashMap<(&LinkId, &NodeName), usize> = HashMap::new();
    for (index, node) in remote.nodes().iter().enumerate() {
        if let RemoteName::Valid(name) = &node.name {
            by_place.insert((&node.parent, name), index);
        }
    }
    let mut parent_link = remote.root();
    let mut found = None;
    for name in target.components() {
        let Some(&index) = by_place.get(&(parent_link, name)) else {
            return Err(NotExcludable::NotFound);
        };
        let Some(node) = remote.nodes().get(index) else {
            return Err(NotExcludable::NotFound);
        };
        match pairing.anchoring.get(index) {
            Some(Anchoring::Rooted) => {}
            Some(Anchoring::Excluded) => return Err(NotExcludable::AlreadyExcluded),
            _ => return Err(NotExcludable::NotFound),
        }
        parent_link = &node.link;
        found = Some(node);
    }
    let (Some(node), Some(top)) = (found, found.and_then(|node| remote.position(&node.link)))
    else {
        return Err(NotExcludable::NotFound);
    };
    if !matches!(node.kind, RemoteKind::Folder(_)) {
        return Err(NotExcludable::NotAFolder);
    }
    // Neither it nor anything below it may be synced: that is a synced node another client moved
    // here, not applied here yet; excluding it now would take its local copy off the disk
    // without the checks above.
    let synced_below = remote.nodes().iter().enumerate().any(|(index, _)| {
        pairing
            .synced_of_remote
            .get(index)
            .copied()
            .flatten()
            .is_some()
            && remote_within(remote, index, top)
    });
    if synced_below {
        return Err(NotExcludable::NotSynced(NotSynced {
            path: Some(target.clone()),
            pending: Pending::ChangedInProtonDrive,
        }));
    }
    let paths = entry_paths(local);
    if paths
        .iter()
        .any(|path| path.as_deref() == Some(target.components()))
    {
        // Here too, not synced yet: the next sync merges the two first.
        return Err(NotExcludable::NotSynced(NotSynced {
            path: Some(target.clone()),
            pending: Pending::NotInProtonDrive,
        }));
    }
    Ok(Excludable::RemoteOnly {
        link: node.link.clone(),
    })
}

/// Whether the remote node at `index` is the one at `top`, or below it.
fn remote_within(remote: &RemoteObservation, index: usize, top: usize) -> bool {
    let mut current = index;
    for _ in 0..=remote.nodes().len() {
        if current == top {
            return true;
        }
        let Some(parent) = remote
            .nodes()
            .get(current)
            .and_then(|node| remote.position(&node.parent))
        else {
            return false;
        };
        current = parent;
    }
    false
}

/// What is left of an exclusion that stopped between its two steps (its row recorded, its local
/// folder perhaps not trashed yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// Still synced as it was: to the trash, then these rows forgotten.
    Trash {
        folder: LocalEntryId,
        identity: LocalInode,
        path: LocalPath,
        rows: Vec<SyncedId>,
    },
    /// Gone from the disk where it was (trashed before the stop): these rows forgotten.
    Gone { rows: Vec<SyncedId> },
    /// It changed meanwhile: the exclusion is given up, nothing is removed.
    GiveUp(SyncedNotExcludable),
}

/// After a stop between the two steps of `pdrive exclude add`: whether the folder (by its link)
/// still leaves the disk. `exclusions` are the active ones (not this one).
#[must_use]
pub fn removal(
    synced: &SyncedTree,
    local: &LocalObservation,
    remote: &RemoteObservation,
    exclusions: &Exclusions,
    link: &LinkId,
) -> Removal {
    let Some(row) = synced.nodes().iter().find(|node| node.remote == *link) else {
        return Removal::Gone { rows: Vec::new() };
    };
    let pairing = pair(synced, local, remote, exclusions);
    match check_synced(synced, local, remote, &pairing, row) {
        Ok(Excludable::Synced {
            folder,
            identity,
            rows,
            ..
        }) => match synced_path(synced, row.id) {
            Some(path) => Removal::Trash {
                folder,
                identity,
                path,
                rows,
            },
            None => Removal::GiveUp(SyncedNotExcludable::NotFound),
        },
        Ok(Excludable::RemoteOnly { .. }) => Removal::Gone { rows: Vec::new() },
        Err(refusal) => {
            if matches!(pairing.deltas(row.id), Some((Delta::Deleted(_), _))) {
                Removal::Gone {
                    rows: subtree(synced, row.id),
                }
            } else {
                Removal::GiveUp(refusal)
            }
        }
    }
}
