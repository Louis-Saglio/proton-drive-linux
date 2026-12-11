//! Pairing and deltas (`DEVELOPER_GUIDE` § Pairing and identity): which observed local entry and
//! which remote node are each synced node now, and what changed on each side since the last sync.
//!
//! Locally, a node is found again by its inode (renames and moves keep it). Two fallbacks go by
//! path: a file whose inode vanished while a new inode took its place is the same file edited
//! (an editor saving through a temporary file and `rename`), and a hard-linked file (`nlink > 1`)
//! is identified by its path only. Remotely, a node is its link.
//!
//! The pairing order is: remote nodes by link; local entries by inode; then local entries by
//! place, parents first — under the synced name (an editor's save, hard links) and under the
//! remote name with the remote content (a node pdrive was restoring locally when it stopped
//! before recording it); then remote nodes by place, under the local name with the local content
//! (a node pdrive was restoring remotely). "Same content" is two known and equal SHA-1. A
//! folder is recognized by its place only if its row is marked vacant on that side: being two
//! folders proves nothing, the user may have created one there.
//!
//! A different local signature with an unknown SHA-1 is [`UnknownCause::NeedsHash`]: the plan
//! carries a hash request that the observer satisfies before the next reconciliation.

use std::collections::HashMap;

use crate::exclusion::Exclusions;
use crate::model::{
    Completeness, HardLinks, LinkId, LocalEntryKind, LocalFileBinding, LocalFolderBinding,
    LocalName, LocalObservation, NameDefect, NodeKind, RESERVED_ROOT_NAME, RemoteBinding,
    RemoteGone, RemoteIndex, RemoteKind, RemoteName, RemoteObservation, SyncedId, SyncedKind,
    SyncedNode, SyncedParent, SyncedTree,
};

/// Why a node counts as deleted on one side. Never an inference from a mere absence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeletionProof {
    /// Absent from the local folder that held it, whose listing is complete.
    AbsentFromCompleteFolder,
    /// The verdict of a remote read by ID.
    Remote(RemoteGone),
    /// Not observed locally, under a synced folder itself deleted locally (a complete scan sees
    /// whatever left it). Never on the remote side: there, only the mirror knows what left a
    /// folder before its trash, and it proves each node it knew.
    AncestorDeleted,
    /// Remote side only: the node is in a folder the user excluded from the sync (moved into it
    /// by another client). It left the sync as a node moved out of the synced folder does: still
    /// in Proton Drive, it leaves the disk (`DEVELOPER_GUIDE` § Selective sync).
    Excluded,
}

/// Why the engine cannot tell what happened to a node on one side: the node is frozen (no action
/// touches it, its synced row is kept) until the cause goes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnknownCause {
    /// Not observed, without proof of deletion (under an unreadable folder, a mirror not yet
    /// up to date).
    NotObserved,
    /// The local signature changed: only the SHA-1 says whether the content did.
    NeedsHash,
    /// Renamed locally to a name that is not UTF-8.
    LocalNameNotUtf8,
    /// Renamed remotely to a name Linux cannot hold.
    RemoteNameUnsyncable(NameDefect),
    /// `.pdrive` directly under the root.
    ReservedName,
    Undecryptable,
    /// Its remote parent is not in the mirror.
    Orphan,
    /// The node on this side is not of the synced kind (a reused inode).
    KindChanged,
    /// Local side only: absent from where it was, while a local folder cannot be read. Moved
    /// there, it would be taken for deleted: no local absence proves a deletion until every
    /// folder can be read again.
    AbsentWhileAFolderIsUnreadable,
}

/// What happened to a synced node on one side. A sum type: the combinations that cannot exist
/// (a deleted node that moved, a folder edited) cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Delta {
    Unchanged,
    /// Renamed, or moved to another folder, or both.
    Moved,
    /// A file whose content changed (proved by its SHA-1, or by a new remote revision whose
    /// SHA-1 differs or is unknown).
    Edited,
    MovedAndEdited,
    Deleted(DeletionProof),
    /// Absent by pdrive's doing, which is never a deletion: pdrive renamed the local version
    /// away as a conflict copy ([`LocalFileBinding::SetAside`]), or it is putting the node back
    /// on this side, where it was deleted ([`crate::LocalFolderBinding::Vacant`],
    /// [`crate::RemoteBinding::Vacant`]).
    Vacant,
    Unknown(UnknownCause),
}

impl Delta {
    pub(crate) fn moved(self) -> bool {
        matches!(self, Self::Moved | Self::MovedAndEdited)
    }

    pub(crate) fn edited(self) -> bool {
        matches!(self, Self::Edited | Self::MovedAndEdited)
    }

    fn from_changes(moved: bool, edited: bool) -> Self {
        match (moved, edited) {
            (false, false) => Self::Unchanged,
            (true, false) => Self::Moved,
            (false, true) => Self::Edited,
            (true, true) => Self::MovedAndEdited,
        }
    }
}

/// Whether a remote node hangs, through its parents, from the synced root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchoring {
    Rooted,
    Orphan,
    /// An excluded folder, or below one: out of the sync, and never touched.
    Excluded,
}

/// The result of pairing: positions in the synced tree (parents first), local entries and
/// remote nodes, linked both ways, and the delta of each synced node on each side.
#[derive(Debug, Clone)]
pub struct Pairing {
    pub(crate) local_of_synced: Vec<Option<usize>>,
    pub(crate) synced_of_local: Vec<Option<usize>>,
    pub(crate) remote_of_synced: Vec<Option<usize>>,
    pub(crate) synced_of_remote: Vec<Option<usize>>,
    pub(crate) local_delta: Vec<Delta>,
    pub(crate) remote_delta: Vec<Delta>,
    pub(crate) anchoring: Vec<Anchoring>,
    positions: HashMap<SyncedId, usize>,
}

impl Pairing {
    /// The local and remote deltas of a synced node.
    #[must_use]
    pub fn deltas(&self, id: SyncedId) -> Option<(Delta, Delta)> {
        let position = *self.positions.get(&id)?;
        Some((
            *self.local_delta.get(position)?,
            *self.remote_delta.get(position)?,
        ))
    }

    /// Whether a synced node's local version was found again, and where.
    #[must_use]
    pub fn local_entry(&self, id: SyncedId) -> Option<crate::model::LocalEntryId> {
        let position = *self.positions.get(&id)?;
        self.local_of_synced
            .get(position)
            .copied()
            .flatten()
            .map(crate::model::LocalEntryId)
    }

    /// Whether a synced node's remote version was found again, and which (by link, or the node
    /// pdrive was restoring; `DEVELOPER_GUIDE` § Crash recovery).
    #[must_use]
    pub fn remote_index(&self, id: SyncedId) -> Option<RemoteIndex> {
        let position = *self.positions.get(&id)?;
        self.remote_of_synced
            .get(position)
            .copied()
            .flatten()
            .map(RemoteIndex)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gone {
    Proven,
    NotProven,
}

/// Links a synced position and an observed index, both ways.
fn bind(
    position: usize,
    index: usize,
    synced_side: &mut [Option<usize>],
    observed_side: &mut [Option<usize>],
) {
    if let Some(slot) = synced_side.get_mut(position) {
        *slot = Some(index);
    }
    if let Some(slot) = observed_side.get_mut(index) {
        *slot = Some(position);
    }
}

/// Which side of a synced node pdrive was restoring when it stopped before recording it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restoring {
    Local,
    Remote,
}

/// Whether a local entry and a remote node hold the same thing for a synced node that pdrive
/// was restoring on one side: two files whose SHA-1 are known and equal, or two folders where
/// the row says pdrive was putting the folder back on that side — being two folders proves
/// nothing, the user may have made one there.
fn same_node(
    synced: Option<&SyncedNode>,
    local: Option<&LocalEntryKind>,
    remote: Option<&RemoteKind>,
    restoring: Restoring,
) -> bool {
    match (
        synced.map(|node| (&node.kind, node.remote_binding)),
        local,
        remote,
    ) {
        (
            Some((SyncedKind::Folder { local: binding }, remote_binding)),
            Some(LocalEntryKind::Folder(_)),
            Some(RemoteKind::Folder(_)),
        ) => match restoring {
            Restoring::Local => *binding == LocalFolderBinding::Vacant,
            Restoring::Remote => remote_binding == RemoteBinding::Vacant,
        },
        (
            Some((SyncedKind::File(_), _)),
            Some(LocalEntryKind::File(file)),
            Some(RemoteKind::File(remote_file)),
        ) => file.sha1.is_some() && file.sha1 == remote_file.sha1,
        _ => false,
    }
}

fn kind_of_entry(kind: &LocalEntryKind) -> Option<NodeKind> {
    match kind {
        LocalEntryKind::Folder(_) => Some(NodeKind::Folder),
        LocalEntryKind::File(_) => Some(NodeKind::File),
        LocalEntryKind::Unsupported(_) => None,
    }
}

/// Pairs the three states and computes the deltas. Pure and total: whatever cannot be decided
/// is a [`Delta::Unknown`].
///
/// A remote node in an excluded folder (or the folder itself) is paired with nothing: it is out
/// of the sync. A synced node now there was moved into it by another client: remotely, it is
/// gone from the sync ([`DeletionProof::Excluded`]).
#[must_use]
pub fn pair(
    synced: &SyncedTree,
    local: &LocalObservation,
    remote: &RemoteObservation,
    exclusions: &Exclusions,
) -> Pairing {
    let nodes = synced.nodes();
    let entries = local.entries();
    let remote_nodes = remote.nodes();
    let mut local_of_synced: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut synced_of_local: Vec<Option<usize>> = vec![None; entries.len()];
    let mut remote_of_synced: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut synced_of_remote: Vec<Option<usize>> = vec![None; remote_nodes.len()];
    let anchoring = anchor_remote(remote, exclusions);
    let excluded = |index: usize| anchoring.get(index) == Some(&Anchoring::Excluded);

    // 1. Remote, by link.
    for (position, node) in nodes.iter().enumerate() {
        if let Some(index) = remote.position(&node.remote)
            && !excluded(index)
        {
            bind(
                position,
                index,
                &mut remote_of_synced,
                &mut synced_of_remote,
            );
        }
    }
    // Remotely gone for sure: absent and proven so by the mirror, node by node. Never deduced
    // from a gone ancestor: what left the folder before it was trashed, and is missing from the
    // mirror since, would be taken for gone. The mirror cascades the verdict of a folder onto
    // every descendant it knows.
    let remote_gone: Vec<Gone> = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| {
            if remote_of_synced.get(position) == Some(&None) && remote.gone(&node.remote).is_some()
            {
                Gone::Proven
            } else {
                Gone::NotProven
            }
        })
        .collect();

    // 2. Local, by inode, for folders and singly linked files of the synced kind.
    //    An inode two rows share (the links of a hard-linked file, one row each) names neither:
    //    those are paired by place.
    let mut by_identity: HashMap<_, Option<usize>> = HashMap::new();
    for (position, node) in nodes.iter().enumerate() {
        if let Some(identity) = node.local_identity() {
            by_identity
                .entry(identity)
                .and_modify(|shared| *shared = None)
                .or_insert(Some(position));
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        let identifies = match &entry.kind {
            LocalEntryKind::Folder(_) => true,
            LocalEntryKind::File(file) => file.links == HardLinks::Single,
            LocalEntryKind::Unsupported(_) => false,
        };
        if !identifies {
            continue;
        }
        if let Some(&Some(position)) = by_identity.get(&entry.identity)
            && nodes.get(position).map(super::model::SyncedNode::node_kind)
                == kind_of_entry(&entry.kind)
            && local_of_synced.get(position) == Some(&None)
        {
            bind(position, index, &mut local_of_synced, &mut synced_of_local);
        }
    }

    // 3. Local, by place, parents first.
    //    a. Under the synced name: hard-linked files, and the editor's save (a new inode under
    //       the synced name of a file whose inode is gone). Never for a set-aside file: its
    //       place is vacant by pdrive's doing.
    //    b. Under the remote name, with the remote content (same SHA-1; for folders, a row
    //       pdrive marked vacant locally): the node pdrive was restoring locally when it
    //       stopped before recording it (DEVELOPER_GUIDE § Crash recovery).
    let mut synced_children: HashMap<(SyncedParent, &str), usize> = HashMap::new();
    for (position, node) in nodes.iter().enumerate() {
        synced_children.insert((node.parent, node.name.as_str()), position);
    }
    let mut remote_children: HashMap<(&LinkId, &str), usize> = HashMap::new();
    for (index, node) in remote_nodes.iter().enumerate() {
        if let RemoteName::Valid(name) = &node.name {
            remote_children.insert((&node.parent, name.as_str()), index);
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        if synced_of_local.get(index).copied().flatten().is_some() {
            continue;
        }
        let LocalName::Valid(name) = &entry.name else {
            continue;
        };
        let parent_position = match entry.parent {
            None => None,
            Some(parent) => match synced_of_local.get(parent.0).copied().flatten() {
                Some(position) => Some(position),
                None => continue,
            },
        };
        let parent = parent_position
            .and_then(|position| nodes.get(position))
            .map_or(SyncedParent::Root, |node| SyncedParent::Node(node.id));
        if let LocalEntryKind::File(_) = entry.kind
            && let Some(&position) = synced_children.get(&(parent, name.as_str()))
            && matches!(
                nodes.get(position).map(|node| &node.kind),
                Some(SyncedKind::File(file)) if matches!(file.local, LocalFileBinding::Bound(_))
            )
            && local_of_synced.get(position) == Some(&None)
        {
            bind(position, index, &mut local_of_synced, &mut synced_of_local);
            continue;
        }
        let parent_link = match parent_position {
            None => Some(remote.root()),
            Some(position) => remote_of_synced
                .get(position)
                .copied()
                .flatten()
                .and_then(|remote_index| remote_nodes.get(remote_index))
                .map(|node| &node.link),
        };
        let Some(&remote_index) =
            parent_link.and_then(|parent_link| remote_children.get(&(parent_link, name.as_str())))
        else {
            continue;
        };
        let Some(position) = synced_of_remote.get(remote_index).copied().flatten() else {
            continue;
        };
        let same = same_node(
            nodes.get(position),
            Some(&entry.kind),
            remote_nodes.get(remote_index).map(|node| &node.kind),
            Restoring::Local,
        );
        if same && local_of_synced.get(position) == Some(&None) {
            bind(position, index, &mut local_of_synced, &mut synced_of_local);
        }
    }

    // 4. Remote, by place, parents first: under the local name, with the local content (for
    //    folders, a row pdrive marked vacant remotely), a new node where the synced one is gone
    //    for sure is the node pdrive was restoring remotely when it stopped before recording it
    //    (DEVELOPER_GUIDE § Crash recovery).
    let mut entries_by_place: HashMap<(Option<usize>, &str), usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if let LocalName::Valid(name) = &entry.name {
            entries_by_place.insert((entry.parent.map(|parent| parent.0), name.as_str()), index);
        }
    }
    let mut by_parent: HashMap<&LinkId, Vec<usize>> = HashMap::new();
    for (index, node) in remote_nodes.iter().enumerate() {
        by_parent.entry(&node.parent).or_default().push(index);
    }
    let mut frontier: Vec<(&LinkId, Option<usize>)> = vec![(remote.root(), None)];
    while let Some((parent_link, local_parent)) = frontier.pop() {
        for &index in by_parent.get(parent_link).into_iter().flatten() {
            let Some(node) = remote_nodes.get(index) else {
                continue;
            };
            if synced_of_remote.get(index).copied().flatten().is_none()
                && !excluded(index)
                && let RemoteName::Valid(name) = &node.name
                && let Some(&entry_index) = entries_by_place.get(&(local_parent, name.as_str()))
                && let Some(position) = synced_of_local.get(entry_index).copied().flatten()
                && remote_gone.get(position) == Some(&Gone::Proven)
                && remote_of_synced.get(position) == Some(&None)
                && same_node(
                    nodes.get(position),
                    entries.get(entry_index).map(|entry| &entry.kind),
                    Some(&node.kind),
                    Restoring::Remote,
                )
            {
                bind(
                    position,
                    index,
                    &mut remote_of_synced,
                    &mut synced_of_remote,
                );
            }
            if matches!(node.kind, RemoteKind::Folder(_))
                && let Some(local_here) = synced_of_remote
                    .get(index)
                    .copied()
                    .flatten()
                    .and_then(|position| local_of_synced.get(position).copied().flatten())
            {
                frontier.push((&node.link, Some(local_here)));
            }
        }
    }

    // Deltas, parents first (a child's proof of deletion may come from its parent's).
    let unreadable_somewhere = entries
        .iter()
        .any(|entry| matches!(entry.kind, LocalEntryKind::Folder(Completeness::Unknown(_))));
    let mut local_delta: Vec<Delta> = Vec::with_capacity(nodes.len());
    let mut remote_delta: Vec<Delta> = Vec::with_capacity(nodes.len());
    for (position, node) in nodes.iter().enumerate() {
        let parent_position = match node.parent {
            SyncedParent::Root => None,
            SyncedParent::Node(parent) => synced.position(parent),
        };

        let local_change = if let Some(index) = local_of_synced.get(position).copied().flatten() {
            match entries.get(index) {
                None => Delta::Unknown(UnknownCause::NotObserved),
                Some(entry) => match &entry.name {
                    LocalName::NotUtf8 => Delta::Unknown(UnknownCause::LocalNameNotUtf8),
                    LocalName::Valid(name) => {
                        let parent_matches = match (entry.parent, parent_position) {
                            (None, None) => true,
                            (Some(parent), Some(parent_position)) => {
                                synced_of_local.get(parent.0).copied().flatten()
                                    == Some(parent_position)
                            }
                            _ => false,
                        };
                        let moved = !parent_matches || *name != node.name;
                        match (&node.kind, &entry.kind) {
                            (SyncedKind::File(synced_file), LocalEntryKind::File(file)) => {
                                match synced_file.local {
                                    // Only the synced inode vouches for its signature: a new
                                    // inode under the synced name (step 3a) may carry the same
                                    // size and modification time with other bytes (`cp -p`,
                                    // `rsync -t`), and taking it as unchanged would let a remote
                                    // revision overwrite content never uploaded.
                                    LocalFileBinding::Bound(state)
                                        if state.identity == entry.identity
                                            && state.signature == file.signature =>
                                    {
                                        Delta::from_changes(moved, false)
                                    }
                                    LocalFileBinding::Bound(_) | LocalFileBinding::SetAside => {
                                        match file.sha1 {
                                            Some(sha1) => {
                                                Delta::from_changes(moved, sha1 != synced_file.sha1)
                                            }
                                            None => Delta::Unknown(UnknownCause::NeedsHash),
                                        }
                                    }
                                }
                            }
                            (SyncedKind::Folder { .. }, LocalEntryKind::Folder(_)) => {
                                Delta::from_changes(moved, false)
                            }
                            _ => Delta::Unknown(UnknownCause::KindChanged),
                        }
                    }
                },
            }
        } else {
            let vacant = matches!(
                &node.kind,
                SyncedKind::File(file) if file.local == LocalFileBinding::SetAside
            ) || matches!(
                node.kind,
                SyncedKind::Folder {
                    local: LocalFolderBinding::Vacant
                }
            );
            // Absent from a complete folder, the node may still be in a folder that cannot be
            // read, moved there: no proof while one cannot.
            let absent = if unreadable_somewhere {
                Delta::Unknown(UnknownCause::AbsentWhileAFolderIsUnreadable)
            } else {
                Delta::Deleted(DeletionProof::AbsentFromCompleteFolder)
            };
            if vacant {
                Delta::Vacant
            } else {
                match parent_position {
                    None => absent,
                    Some(parent_position) => {
                        match local_of_synced.get(parent_position).copied().flatten() {
                            Some(parent_index) => {
                                match entries.get(parent_index).map(|e| &e.kind) {
                                    Some(LocalEntryKind::Folder(Completeness::Complete)) => absent,
                                    _ => Delta::Unknown(UnknownCause::NotObserved),
                                }
                            }
                            None => match local_delta.get(parent_position) {
                                Some(Delta::Deleted(_)) => {
                                    Delta::Deleted(DeletionProof::AncestorDeleted)
                                }
                                _ => Delta::Unknown(UnknownCause::NotObserved),
                            },
                        }
                    }
                }
            }
        };
        local_delta.push(local_change);

        let remote_change = match remote_of_synced
            .get(position)
            .copied()
            .flatten()
            .and_then(|index| remote_nodes.get(index).map(|found| (index, found)))
        {
            Some((index, found)) => {
                let kind_matches = matches!(
                    (&node.kind, &found.kind),
                    (SyncedKind::File(_), RemoteKind::File(_))
                        | (SyncedKind::Folder { .. }, RemoteKind::Folder(_))
                );
                if !kind_matches {
                    Delta::Unknown(UnknownCause::KindChanged)
                } else if anchoring.get(index) != Some(&Anchoring::Rooted) {
                    Delta::Unknown(UnknownCause::Orphan)
                } else {
                    match &found.name {
                        RemoteName::Undecryptable => Delta::Unknown(UnknownCause::Undecryptable),
                        RemoteName::Unsyncable(invalid) => {
                            Delta::Unknown(UnknownCause::RemoteNameUnsyncable(*invalid))
                        }
                        RemoteName::Valid(name)
                            if found.parent == *remote.root()
                                && name.as_str() == RESERVED_ROOT_NAME =>
                        {
                            Delta::Unknown(UnknownCause::ReservedName)
                        }
                        RemoteName::Valid(name) => {
                            let parent_matches = match parent_position {
                                None => found.parent == *remote.root(),
                                Some(parent_position) => {
                                    remote
                                        .position(&found.parent)
                                        .and_then(|parent| synced_of_remote.get(parent))
                                        .copied()
                                        .flatten()
                                        == Some(parent_position)
                                }
                            };
                            let moved = !parent_matches || *name != node.name;
                            let edited = match (&node.kind, &found.kind) {
                                (SyncedKind::File(synced_file), RemoteKind::File(file)) => {
                                    file.revision != synced_file.revision
                                        && file.sha1 != Some(synced_file.sha1)
                                }
                                _ => false,
                            };
                            Delta::from_changes(moved, edited)
                        }
                    }
                }
            }
            // Each node needs its own verdict (see `remote_gone` above).
            None => match remote.gone(&node.remote) {
                Some(_) if node.remote_binding == RemoteBinding::Vacant => Delta::Vacant,
                Some(gone) => Delta::Deleted(DeletionProof::Remote(gone)),
                None => match remote
                    .position(&node.remote)
                    .filter(|&index| excluded(index))
                {
                    // Moved into an excluded folder: out of the sync, unless what it is now
                    // cannot be known — then it stays frozen, its local copy kept (it may be
                    // the only one that can be read, the community client's bug B212).
                    Some(index) => match remote_nodes
                        .get(index)
                        .map(|found| (&found.name, &found.kind))
                    {
                        Some((RemoteName::Undecryptable, _)) => {
                            Delta::Unknown(UnknownCause::Undecryptable)
                        }
                        Some((RemoteName::Unsyncable(invalid), _)) => {
                            Delta::Unknown(UnknownCause::RemoteNameUnsyncable(*invalid))
                        }
                        Some((RemoteName::Valid(_), RemoteKind::File(_)))
                            if matches!(node.kind, SyncedKind::File(_)) =>
                        {
                            Delta::Deleted(DeletionProof::Excluded)
                        }
                        Some((RemoteName::Valid(_), RemoteKind::Folder(_)))
                            if matches!(node.kind, SyncedKind::Folder { .. }) =>
                        {
                            Delta::Deleted(DeletionProof::Excluded)
                        }
                        _ => Delta::Unknown(UnknownCause::KindChanged),
                    },
                    None => Delta::Unknown(UnknownCause::NotObserved),
                },
            },
        };
        remote_delta.push(remote_change);
    }

    let positions = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.id, position))
        .collect();
    Pairing {
        local_of_synced,
        synced_of_local,
        remote_of_synced,
        synced_of_remote,
        local_delta,
        remote_delta,
        anchoring,
        positions,
    }
}

/// Follows each remote node's parents up to the synced root; a missing parent or a cycle (which
/// a consistent mirror never has) makes the node an orphan; an excluded folder on the way makes
/// it excluded.
fn anchor_remote(remote: &RemoteObservation, exclusions: &Exclusions) -> Vec<Anchoring> {
    let nodes = remote.nodes();
    let mut anchoring: Vec<Option<Anchoring>> = vec![None; nodes.len()];
    for start in 0..nodes.len() {
        let mut chain: Vec<usize> = Vec::new();
        let mut current = start;
        let verdict = loop {
            if let Some(known) = anchoring.get(current).copied().flatten() {
                break known;
            }
            if chain.len() > nodes.len() {
                break Anchoring::Orphan;
            }
            chain.push(current);
            let Some(node) = nodes.get(current) else {
                break Anchoring::Orphan;
            };
            if exclusions.contains(&node.link) {
                break Anchoring::Excluded;
            }
            if node.parent == *remote.root() {
                break Anchoring::Rooted;
            }
            match remote.position(&node.parent) {
                Some(parent)
                    if matches!(
                        nodes.get(parent).map(|parent| &parent.kind),
                        Some(RemoteKind::Folder(_))
                    ) =>
                {
                    current = parent;
                }
                _ => break Anchoring::Orphan,
            }
        };
        for index in chain {
            if let Some(slot) = anchoring.get_mut(index) {
                *slot = Some(verdict);
            }
        }
    }
    anchoring
        .into_iter()
        .map(|verdict| verdict.unwrap_or(Anchoring::Orphan))
        .collect()
}
