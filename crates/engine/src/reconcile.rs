//! Reconciliation (`DEVELOPER_GUIDE` § Reconciliation, § First sync and `reset`): from the synced
//! state, the local observation and the remote mirror, the plan that makes both sides converge
//! without ever losing data.
//!
//! The plan is computed in two stages.
//!
//! 1. **A target tree.** Every node, synced or new on either side, gets a fate: kept (with the
//!    place and content it must have on both sides), gone (deleted on one side, to trash on the
//!    other), forgotten (deleted on both), pending (a deletion that cannot be carried out
//!    safely), or frozen (something about it cannot be known: no action touches it). The rules
//!    are those of `DEVELOPER_GUIDE` § Reconciliation: an edit or a move beats a deletion, the
//!    remote side wins a move/move conflict and keeps the name in an edit conflict, a folder
//!    deleted on one side is trashed on the other only if everything in it there is unchanged and
//!    known, otherwise what changed is salvaged; creations of the same name are merged (folders,
//!    files with the same SHA-1) or the local one becomes a conflict copy.
//! 2. **An ordered plan.** The difference between each side and the target becomes actions,
//!    ordered by simulating both sides as the actions apply: a parent exists before its
//!    children are created or moved in, a name is freed before it is taken, a folder is trashed
//!    after what leaves it has left. Each action names its paths as they will be when it runs
//!    and lists the earlier actions it depends on: when one fails, the executor skips its
//!    dependents and carries on with the rest (the next cycle replans from the real state).
//!
//! Parking. Two names swapped, a node taking the place of its own folder, or a node to trash that
//! holds a wanted place is first moved to a free hidden name (`swap_name`,
//! `.pdrive-swap-N-<name>`), then to its place. The row of a parked node whose other side is
//! already in place records the parking place, so a stop between the two leaves the next cycle a
//! simple move. A row already parked stays under its parking name while its place is held,
//! instead of changing name every cycle.
//!
//! Row dependencies. An action that gives a row a place freed earlier in the plan depends on the
//! action that frees it; a row placed under a row the plan moves depends on those moves; a
//! revision (downloaded or uploaded) waits for the moves of its own node (a downloaded file is a
//! new inode). A folder's trash waits as long as a descendant row still hangs below it (an
//! orphan row would make `synced` invalid: the node is reported as `Stalled`).
//!
//! The plan is disposable: recomputed at every cycle, never stored.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::conflict_name::{ConflictLabel, conflict_copy_name, is_swap_name_of, swap_name};
use crate::delta::{Anchoring, Delta, Pairing, UnknownCause, pair};
use crate::exclusion::Exclusions;
use crate::model::{
    Completeness, LinkId, LocalEntry, LocalEntryId, LocalEntryKind, LocalFileBinding,
    LocalFileState, LocalFolderBinding, LocalInode, LocalName, LocalObservation, LocalPath,
    NameDefect, NodeKind, NodeName, RESERVED_ROOT_NAME, RemoteBinding, RemoteKind, RemoteName,
    RemoteNode, RemoteObservation, RevisionId, Sha1Digest, SyncedId, SyncedKind, SyncedNode,
    SyncedParent, SyncedTree, UnsupportedKind,
};

// =============================================================================================
// The plan
// =============================================================================================

/// Position of an action in its plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActionId(pub usize);

/// The `synced` row an action writes when it succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowRef {
    /// A new row.
    New,
    /// This row, rewritten (its local or remote side replaced, for a node restored on the side
    /// that had deleted it).
    Existing(SyncedId),
}

/// The parent of a `synced` row an action writes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyncedParentRef {
    Root,
    Node(SyncedId),
    /// The row written by that earlier action of the plan.
    CreatedBy(ActionId),
}

/// A remote folder an action writes into.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RemoteFolderRef {
    /// An existing folder (the synced root included).
    Link(LinkId),
    /// The folder created by that earlier action of the plan.
    CreatedBy(ActionId),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemotePlace {
    pub parent: RemoteFolderRef,
    pub name: NodeName,
}

/// Where a `synced` row places its node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowPlace {
    pub parent: SyncedParentRef,
    pub name: NodeName,
}

/// What a local node must still be, checked just before the action (`DEVELOPER_GUIDE` § Executing
/// an action safely).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalExpectation {
    Folder(LocalInode),
    File(LocalFileState),
}

/// What a move records in its `synced` row once done.
///
/// Rows keep `UNIQUE(parent, name)` after every single action, even halfway through a swap of
/// two names: a row never takes a place another row still holds. When it would, the row is
/// parked under a hidden free name instead; the next cycle then sees both sides moved to the
/// same place and adopts it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Completion {
    /// The row records this place: both sides hold the node there (or there and at the
    /// parking name above). For a node parked while the other side already sits at its target,
    /// the parking place: the next cycle then sees the remaining move as the other side's.
    Records(RowPlace),
    /// The other side moves later in the plan: the row is left alone, so that a failure in
    /// between replans from the truth.
    RecordsNothing,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RecordKind {
    Folder {
        local: LocalInode,
    },
    File {
        local: LocalFileState,
        sha1: Sha1Digest,
        revision: RevisionId,
    },
}

/// A complete `synced` row, for [`Action::Adopt`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyncedRecord {
    pub place: RowPlace,
    pub remote: LinkId,
    pub kind: RecordKind,
}

/// What a report is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Subject {
    Local(LocalEntryId),
    Remote(LinkId),
    Synced(SyncedId),
}

/// Why something is not synced (`filestatus`: « unsyncable », `status`: the list of problems).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsyncableReason {
    LocalNameNotUtf8,
    LocalUnsupported(UnsupportedKind),
    /// A local folder whose listing failed: what is below it is frozen.
    LocalFolderUnreadable,
    RemoteNameUnsyncable(NameDefect),
    RemoteUndecryptable,
    /// `.pdrive` directly under the remote root: the local root keeps pdrive's own files there.
    ReservedName,
    /// The node is not of the synced kind any more on one side.
    KindChanged,
    /// The node cannot take its name: something pdrive leaves alone holds it.
    NameTaken,
    /// Deleted on one side, but the other side holds, below it, what pdrive cannot see or
    /// move: nothing is trashed.
    DeletionBlocked,
    /// Gone from its local folder while a local folder cannot be read: it may have been moved
    /// there, so it is not deleted in Proton Drive until every folder can be read.
    AbsentWhileAFolderIsUnreadable,
    /// No conflict-copy name could be built (not expected to happen).
    NoConflictName,
    /// No order could be found for this node's actions (not expected to happen).
    Stalled,
    /// A local node where a folder excluded from the sync is in Proton Drive (« selective sync
    /// conflict »): neither uploaded nor deleted, until it is renamed or the folder included
    /// again.
    SelectiveSyncConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Action {
    /// Writes a `synced` row without touching either side: both sides already agree (same
    /// SHA-1, same place, a new revision of the same content, folders merged).
    Adopt { row: RowRef, record: SyncedRecord },
    /// Deletes a `synced` row: the node is gone from both sides.
    Forget { node: SyncedId },
    /// Sends a local file as a new remote file. The row records the place, the link and the
    /// revision created, and the local file exactly as it was read.
    Upload {
        row: RowRef,
        source: LocalPath,
        expected: LocalFileState,
        destination: RemotePlace,
        place: RowPlace,
    },
    /// Sends a new revision of a synced file, on top of `expected_revision` (never forced).
    UploadRevision {
        node: SyncedId,
        source: LocalPath,
        expected: LocalFileState,
        link: LinkId,
        expected_revision: RevisionId,
    },
    /// Fetches a remote file to a local name that must be free (never replaces anything).
    Download {
        row: RowRef,
        link: LinkId,
        revision: RevisionId,
        destination: LocalPath,
        place: RowPlace,
    },
    /// Replaces a local file, still as expected, by a remote revision.
    DownloadRevision {
        node: SyncedId,
        link: LinkId,
        revision: RevisionId,
        destination: LocalPath,
        expected: LocalFileState,
    },
    /// With `vacates`, the rows the executor marks vacant locally ([`LocalFolderBinding::Vacant`],
    /// [`LocalFileBinding::SetAside`]) in the transaction that journals the intent, before the
    /// effect: the row of a folder put back where it was deleted, and those of everything below
    /// it that comes back with it. Once this folder exists and its row is rewritten, their
    /// absence stays pdrive's doing until they are put back too, whatever stops the run in
    /// between: never a deletion.
    CreateLocalFolder {
        row: RowRef,
        link: LinkId,
        destination: LocalPath,
        place: RowPlace,
        vacates: Vec<SyncedId>,
    },
    /// With `vacates`, the same on the remote side ([`RemoteBinding::Vacant`]).
    CreateRemoteFolder {
        row: RowRef,
        source: LocalPath,
        identity: LocalInode,
        destination: RemotePlace,
        place: RowPlace,
        vacates: Vec<SyncedId>,
    },
    MoveLocal {
        node: SyncedId,
        from: LocalPath,
        to: LocalPath,
        expected: LocalExpectation,
        completes: Completion,
    },
    MoveRemote {
        node: SyncedId,
        link: LinkId,
        from: RemotePlace,
        to: RemotePlace,
        completes: Completion,
    },
    /// To the XDG trash, with everything below it; `forgets` are the rows that go with it.
    TrashLocal {
        node: SyncedId,
        path: LocalPath,
        expected: LocalExpectation,
        forgets: Vec<SyncedId>,
    },
    /// To Proton's trash, with everything below it; `forgets` are the rows that go with it.
    TrashRemote {
        node: SyncedId,
        link: LinkId,
        expected: RemotePlace,
        expected_revision: Option<RevisionId>,
        forgets: Vec<SyncedId>,
    },
    /// Renames a local version out of the way under a conflict-copy name; a later action of the
    /// plan sends it as a new file. With `sets_aside`, that synced file's row records that its
    /// local place is vacant by pdrive's doing ([`LocalFileBinding::SetAside`]).
    RenameLocalToConflictCopy {
        from: LocalPath,
        to: LocalPath,
        expected: LocalExpectation,
        sets_aside: Option<SyncedId>,
    },
    ReportUnsyncable {
        subject: Subject,
        reason: UnsyncableReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAction {
    pub id: ActionId,
    pub action: Action,
    /// Earlier actions this one needs: if one of them fails, this one is skipped.
    pub depends_on: Vec<ActionId>,
}

/// A local file whose SHA-1 a decision needs: the nodes concerned are left out of this plan;
/// the observer hashes them and the next reconciliation decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashRequest {
    pub entry: LocalEntryId,
    pub path: LocalPath,
    pub expected: LocalFileState,
}

/// Actions in an order that is valid when run one after the other.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub actions: Vec<PlannedAction>,
    pub hash_requests: Vec<HashRequest>,
}

// =============================================================================================
// Planning
// =============================================================================================

/// Computes the plan. Pure and total: what cannot be decided is frozen (and reported when the
/// user can do something about it), never guessed. What `exclusions` hold, and what is below
/// them in the mirror, is out of the sync: never downloaded, never touched, never trashed with a
/// folder above it ([`crate::exclusion`]).
#[must_use]
pub fn reconcile(
    synced: &SyncedTree,
    local: &LocalObservation,
    remote: &RemoteObservation,
    exclusions: &Exclusions,
    label: &ConflictLabel,
) -> Plan {
    let pairing = pair(synced, local, remote, exclusions);
    let mut planner = Planner::new(synced, local, remote, &pairing, label);
    planner.initial_fates();
    planner.propagate_freezes();
    planner.pair_creations();
    planner.freeze_selective_conflicts();
    planner.propagate_freezes();
    planner.decide_placements();
    planner.settle();
    planner.schedule()
}

/// An item of the target tree: a synced node, or a node new on one side, or both merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Ix(usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    Local,
    Remote,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Local => Self::Remote,
            Self::Remote => Self::Local,
        }
    }
}

/// A parent: the root, or an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Up {
    Root,
    Item(Ix),
}

impl Up {
    fn item(self) -> Option<Ix> {
        match self {
            Self::Root => None,
            Self::Item(ix) => Some(ix),
        }
    }
}

/// A place in the target tree (or on one side): parent item (`None` for the root) and name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Place {
    parent: Option<Ix>,
    name: NodeName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// Position in the synced tree.
    Synced(usize),
    LocalNew,
    RemoteNew,
    /// Created on both sides under the same name, and the same (folders, or files with the same
    /// SHA-1): merged into one item.
    Paired,
    /// The local version of a synced file in an edit conflict.
    ConflictCopy(Ix),
    /// The remote half of a pair, absorbed by the local half.
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    File,
    Folder,
    /// An unsupported local entry (always frozen).
    Other,
}

#[derive(Debug, Clone, Copy)]
struct Item {
    origin: Origin,
    kind: ItemKind,
    local: Option<usize>,
    remote: Option<usize>,
}

/// Which side decided where an item ends up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacedBy {
    Local,
    Remote,
    Both,
    Synced,
}

/// Which side's content a file ends up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentFrom {
    Same,
    Local,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreCause {
    Moved,
    Edited,
    /// Absent by pdrive's doing ([`Delta::Vacant`]): a conflict copy renamed away, or a node
    /// pdrive started to put back.
    Vacant,
    /// Inside a folder restored because it moved: restored with it.
    Inherited,
    /// A folder that holds, on the other side, something that changed.
    Salvage,
}

/// A kept item that must be created again on the side that had deleted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Restore {
    on: Side,
    cause: RestoreCause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Naming {
    Original,
    /// A conflict copy: always renamed.
    Forced,
    /// Lost a name collision: renamed to a conflict-copy name.
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Live {
    target: Place,
    placed_by: PlacedBy,
    content: ContentFrom,
    restore: Option<Restore>,
    naming: Naming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Fate {
    Undecided,
    Merged,
    Frozen,
    /// Waits for a local hash.
    Deferred,
    Forgotten,
    Live(Live),
    /// Deleted on one side, unchanged on the other: gone, unless something alive is in it.
    Candidate {
        deleted_on: Side,
        target: Place,
    },
    Gone {
        deleted_on: Side,
    },
    Pending {
        deleted_on: Side,
    },
}

/// Whether the local listing below a folder item is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalContents {
    Known,
    Frozen,
}

struct Planner<'a> {
    synced: &'a SyncedTree,
    local: &'a LocalObservation,
    remote: &'a RemoteObservation,
    pairing: &'a Pairing,
    label: &'a ConflictLabel,
    items: Vec<Item>,
    fates: Vec<Fate>,
    contents: Vec<LocalContents>,
    item_of_local: Vec<Option<Ix>>,
    item_of_remote: Vec<Option<Ix>>,
    /// Local entries by parent entry (`None`: the root).
    local_children: HashMap<Option<usize>, Vec<usize>>,
    /// Remote nodes by parent link.
    remote_children: HashMap<LinkId, Vec<usize>>,
    /// Synced positions by parent position.
    synced_children: HashMap<usize, Vec<usize>>,
    /// Synced file in an edit conflict → its conflict copy.
    copies: HashMap<Ix, Ix>,
    reports: Vec<(Subject, UnsyncableReason)>,
    settle_reports: Vec<(Subject, UnsyncableReason)>,
    /// Kept across settling rounds: the items they are about stay frozen.
    collision_reports: Vec<(Subject, UnsyncableReason)>,
    hash_requests: Vec<usize>,
    /// Where excluded folders are (the topmost of each excluded subtree): their names are
    /// taken, and nothing local there is synced.
    excluded_places: HashSet<Place>,
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, value: T) {
    if !list.contains(&value) {
        list.push(value);
    }
}

impl<'a> Planner<'a> {
    fn new(
        synced: &'a SyncedTree,
        local: &'a LocalObservation,
        remote: &'a RemoteObservation,
        pairing: &'a Pairing,
        label: &'a ConflictLabel,
    ) -> Self {
        let entries = local.entries();
        let nodes = remote.nodes();
        let mut items = Vec::new();
        let mut item_of_local = vec![None; entries.len()];
        let mut item_of_remote = vec![None; nodes.len()];
        for (position, node) in synced.nodes().iter().enumerate() {
            let local_index = pairing.local_of_synced.get(position).copied().flatten();
            let remote_index = pairing.remote_of_synced.get(position).copied().flatten();
            let ix = Ix(items.len());
            if let Some(slot) = local_index.and_then(|index| item_of_local.get_mut(index)) {
                *slot = Some(ix);
            }
            if let Some(slot) = remote_index.and_then(|index| item_of_remote.get_mut(index)) {
                *slot = Some(ix);
            }
            items.push(Item {
                origin: Origin::Synced(position),
                kind: match node.node_kind() {
                    NodeKind::File => ItemKind::File,
                    NodeKind::Folder => ItemKind::Folder,
                },
                local: local_index,
                remote: remote_index,
            });
        }
        for (index, entry) in entries.iter().enumerate() {
            if pairing
                .synced_of_local
                .get(index)
                .copied()
                .flatten()
                .is_some()
            {
                continue;
            }
            let ix = Ix(items.len());
            if let Some(slot) = item_of_local.get_mut(index) {
                *slot = Some(ix);
            }
            items.push(Item {
                origin: Origin::LocalNew,
                kind: match entry.kind {
                    LocalEntryKind::Folder(_) => ItemKind::Folder,
                    LocalEntryKind::File(_) => ItemKind::File,
                    LocalEntryKind::Unsupported(_) => ItemKind::Other,
                },
                local: Some(index),
                remote: None,
            });
        }
        for (index, node) in nodes.iter().enumerate() {
            if pairing
                .synced_of_remote
                .get(index)
                .copied()
                .flatten()
                .is_some()
            {
                continue;
            }
            let ix = Ix(items.len());
            if let Some(slot) = item_of_remote.get_mut(index) {
                *slot = Some(ix);
            }
            items.push(Item {
                origin: Origin::RemoteNew,
                kind: match node.kind {
                    RemoteKind::Folder(_) => ItemKind::Folder,
                    RemoteKind::File(_) => ItemKind::File,
                },
                local: None,
                remote: Some(index),
            });
        }
        let mut local_children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            local_children
                .entry(entry.parent.map(|parent| parent.0))
                .or_default()
                .push(index);
        }
        let mut remote_children: HashMap<LinkId, Vec<usize>> = HashMap::new();
        for (index, node) in nodes.iter().enumerate() {
            remote_children
                .entry(node.parent.clone())
                .or_default()
                .push(index);
        }
        let mut synced_children: HashMap<usize, Vec<usize>> = HashMap::new();
        for (position, node) in synced.nodes().iter().enumerate() {
            if let SyncedParent::Node(parent) = node.parent
                && let Some(parent_position) = synced.position(parent)
            {
                synced_children
                    .entry(parent_position)
                    .or_default()
                    .push(position);
            }
        }
        let count = items.len();
        Self {
            synced,
            local,
            remote,
            pairing,
            label,
            items,
            fates: vec![Fate::Undecided; count],
            contents: vec![LocalContents::Known; count],
            item_of_local,
            item_of_remote,
            local_children,
            remote_children,
            synced_children,
            copies: HashMap::new(),
            reports: Vec::new(),
            settle_reports: Vec::new(),
            collision_reports: Vec::new(),
            hash_requests: Vec::new(),
            excluded_places: HashSet::new(),
        }
    }

    // --- accessors ---------------------------------------------------------------------------

    fn item(&self, ix: Ix) -> Option<&Item> {
        self.items.get(ix.0)
    }

    fn fate(&self, ix: Ix) -> Option<&Fate> {
        self.fates.get(ix.0)
    }

    fn set_fate(&mut self, ix: Ix, fate: Fate) {
        if let Some(slot) = self.fates.get_mut(ix.0) {
            *slot = fate;
        }
    }

    fn entry(&self, ix: Ix) -> Option<&'a LocalEntry> {
        self.local.entries().get(self.item(ix)?.local?)
    }

    fn node(&self, ix: Ix) -> Option<&'a RemoteNode> {
        self.remote.nodes().get(self.item(ix)?.remote?)
    }

    fn synced_node(&self, ix: Ix) -> Option<&'a SyncedNode> {
        match self.item(ix)?.origin {
            Origin::Synced(position) => self.synced.nodes().get(position),
            Origin::LocalNew
            | Origin::RemoteNew
            | Origin::Paired
            | Origin::ConflictCopy(_)
            | Origin::Merged => None,
        }
    }

    fn deltas(&self, ix: Ix) -> Option<(Delta, Delta)> {
        match self.item(ix)?.origin {
            Origin::Synced(position) => Some((
                *self.pairing.local_delta.get(position)?,
                *self.pairing.remote_delta.get(position)?,
            )),
            Origin::LocalNew
            | Origin::RemoteNew
            | Origin::Paired
            | Origin::ConflictCopy(_)
            | Origin::Merged => None,
        }
    }

    fn local_item(&self, index: usize) -> Option<Ix> {
        self.item_of_local.get(index).copied().flatten()
    }

    fn remote_item(&self, index: usize) -> Option<Ix> {
        self.item_of_remote.get(index).copied().flatten()
    }

    fn item_of_synced_id(&self, id: SyncedId) -> Option<Ix> {
        self.synced.position(id).map(Ix)
    }

    /// The local parent, whatever the item's name.
    fn local_parent(&self, ix: Ix) -> Option<Up> {
        let entry = self.entry(ix)?;
        match entry.parent {
            None => Some(Up::Root),
            Some(parent) => self.local_item(parent.0).map(Up::Item),
        }
    }

    /// The remote parent; `None` for an orphan.
    fn remote_parent(&self, ix: Ix) -> Option<Up> {
        let node = self.node(ix)?;
        if node.parent == *self.remote.root() {
            return Some(Up::Root);
        }
        self.remote
            .position(&node.parent)
            .and_then(|index| self.remote_item(index))
            .map(Up::Item)
    }

    fn synced_parent(&self, ix: Ix) -> Option<Up> {
        match self.synced_node(ix)?.parent {
            SyncedParent::Root => Some(Up::Root),
            SyncedParent::Node(parent) => self.item_of_synced_id(parent).map(Up::Item),
        }
    }

    fn local_place(&self, ix: Ix) -> Option<Place> {
        let entry = self.entry(ix)?;
        let LocalName::Valid(name) = &entry.name else {
            return None;
        };
        Some(Place {
            parent: self.local_parent(ix)?.item(),
            name: name.clone(),
        })
    }

    fn remote_place(&self, ix: Ix) -> Option<Place> {
        let item = self.item(ix)?;
        let index = item.remote?;
        if self.pairing.anchoring.get(index) != Some(&Anchoring::Rooted) {
            return None;
        }
        let node = self.remote.nodes().get(index)?;
        let RemoteName::Valid(name) = &node.name else {
            return None;
        };
        if node.parent == *self.remote.root() && name.as_str() == RESERVED_ROOT_NAME {
            return None;
        }
        Some(Place {
            parent: self.remote_parent(ix)?.item(),
            name: name.clone(),
        })
    }

    fn synced_place(&self, ix: Ix) -> Option<Place> {
        Some(Place {
            parent: self.synced_parent(ix)?.item(),
            name: self.synced_node(ix)?.name.clone(),
        })
    }

    fn target(&self, ix: Ix) -> Option<&Place> {
        match self.fate(ix)? {
            Fate::Live(live) => Some(&live.target),
            Fate::Candidate { target, .. } => Some(target),
            Fate::Undecided
            | Fate::Merged
            | Fate::Frozen
            | Fate::Deferred
            | Fate::Forgotten
            | Fate::Gone { .. }
            | Fate::Pending { .. } => None,
        }
    }

    fn live(&self, ix: Ix) -> Option<&Live> {
        match self.fate(ix)? {
            Fate::Live(live) => Some(live),
            Fate::Undecided
            | Fate::Merged
            | Fate::Frozen
            | Fate::Deferred
            | Fate::Forgotten
            | Fate::Candidate { .. }
            | Fate::Gone { .. }
            | Fate::Pending { .. } => None,
        }
    }

    /// Frozen, deferred or pending: stays where it is on each side, holds its names.
    fn is_pinned(&self, ix: Ix) -> bool {
        matches!(
            self.fate(ix),
            Some(Fate::Frozen | Fate::Deferred | Fate::Pending { .. })
        )
    }

    fn report(&mut self, subject: Subject, reason: UnsyncableReason) {
        push_unique(&mut self.reports, (subject, reason));
    }

    fn local_subject(&self, ix: Ix) -> Option<Subject> {
        Some(Subject::Local(LocalEntryId(self.item(ix)?.local?)))
    }

    fn remote_subject(&self, ix: Ix) -> Option<Subject> {
        Some(Subject::Remote(self.node(ix)?.link.clone()))
    }

    fn synced_subject(&self, ix: Ix) -> Option<Subject> {
        Some(Subject::Synced(self.synced_node(ix)?.id))
    }

    fn local_file(&self, ix: Ix) -> Option<&'a crate::model::LocalFile> {
        match &self.entry(ix)?.kind {
            LocalEntryKind::File(file) => Some(file),
            LocalEntryKind::Folder(_) | LocalEntryKind::Unsupported(_) => None,
        }
    }

    fn local_file_state(&self, ix: Ix) -> Option<LocalFileState> {
        let entry = self.entry(ix)?;
        Some(LocalFileState {
            identity: entry.identity,
            signature: self.local_file(ix)?.signature,
        })
    }

    fn local_expectation(&self, ix: Ix) -> Option<LocalExpectation> {
        let entry = self.entry(ix)?;
        match &entry.kind {
            LocalEntryKind::Folder(_) => Some(LocalExpectation::Folder(entry.identity)),
            LocalEntryKind::File(file) => Some(LocalExpectation::File(LocalFileState {
                identity: entry.identity,
                signature: file.signature,
            })),
            LocalEntryKind::Unsupported(_) => None,
        }
    }

    fn remote_file(&self, ix: Ix) -> Option<&'a crate::model::RemoteFile> {
        match &self.node(ix)?.kind {
            RemoteKind::File(file) => Some(file),
            RemoteKind::Folder(_) => None,
        }
    }

    // --- stage 1: fates ----------------------------------------------------------------------

    /// Where the topmost excluded folders are: under the root or a folder in the sync.
    fn find_excluded_places(&mut self) {
        for (index, node) in self.remote.nodes().iter().enumerate() {
            if self.pairing.anchoring.get(index) != Some(&Anchoring::Excluded) {
                continue;
            }
            let RemoteName::Valid(name) = &node.name else {
                continue;
            };
            let parent = if node.parent == *self.remote.root() {
                None
            } else {
                match self.remote.position(&node.parent) {
                    Some(parent)
                        if self.pairing.anchoring.get(parent) == Some(&Anchoring::Rooted) =>
                    {
                        match self.remote_item(parent) {
                            Some(parent) => Some(parent),
                            None => continue,
                        }
                    }
                    _ => continue,
                }
            };
            self.excluded_places.insert(Place {
                parent,
                name: name.clone(),
            });
        }
    }

    /// A local node where an excluded folder is: frozen and reported. After the creations are
    /// paired, so that an excluded folder in a folder that both sides created is found where the
    /// merged folder is.
    fn freeze_selective_conflicts(&mut self) {
        self.find_excluded_places();
        if self.excluded_places.is_empty() {
            return;
        }
        for index in 0..self.items.len() {
            let ix = Ix(index);
            if self
                .local_place(ix)
                .is_some_and(|place| self.excluded_places.contains(&place))
            {
                self.set_fate(ix, Fate::Frozen);
                if let Some(subject) = self.local_subject(ix) {
                    self.report(subject, UnsyncableReason::SelectiveSyncConflict);
                }
            }
        }
    }

    /// What is frozen or deferred before anything is decided, and why.
    fn initial_fates(&mut self) {
        for index in 0..self.items.len() {
            let ix = Ix(index);
            let Some(item) = self.item(ix).copied() else {
                continue;
            };
            if let Some(LocalEntryKind::Folder(Completeness::Unknown(_))) =
                self.entry(ix).map(|entry| &entry.kind)
            {
                if let Some(slot) = self.contents.get_mut(index) {
                    *slot = LocalContents::Frozen;
                }
                if let Some(subject) = self.local_subject(ix) {
                    self.report(subject, UnsyncableReason::LocalFolderUnreadable);
                }
            }
            match item.origin {
                Origin::Synced(_) => {
                    let Some((local_delta, remote_delta)) = self.deltas(ix) else {
                        continue;
                    };
                    if let Delta::Unknown(cause) = local_delta {
                        if cause == UnknownCause::NeedsHash {
                            self.set_fate(ix, Fate::Deferred);
                            if let Some(entry) = item.local {
                                push_unique(&mut self.hash_requests, entry);
                            }
                        } else {
                            self.set_fate(ix, Fate::Frozen);
                        }
                        self.report_cause(ix, cause);
                    }
                    if let Delta::Unknown(cause) = remote_delta {
                        self.set_fate(ix, Fate::Frozen);
                        self.report_cause(ix, cause);
                    }
                }
                Origin::LocalNew => {
                    let Some(entry) = self.entry(ix) else {
                        continue;
                    };
                    let reason = match (&entry.kind, &entry.name) {
                        (LocalEntryKind::Unsupported(kind), _) => {
                            Some(UnsyncableReason::LocalUnsupported(*kind))
                        }
                        (_, LocalName::NotUtf8) => Some(UnsyncableReason::LocalNameNotUtf8),
                        _ => None,
                    };
                    if let Some(reason) = reason {
                        self.set_fate(ix, Fate::Frozen);
                        if let Some(subject) = self.local_subject(ix) {
                            self.report(subject, reason);
                        }
                    }
                }
                Origin::RemoteNew => {
                    let Some(node) = self.node(ix) else {
                        continue;
                    };
                    let rooted = item
                        .remote
                        .and_then(|index| self.pairing.anchoring.get(index))
                        == Some(&Anchoring::Rooted);
                    let reason = match &node.name {
                        _ if !rooted => None,
                        RemoteName::Undecryptable => Some(UnsyncableReason::RemoteUndecryptable),
                        RemoteName::Unsyncable(invalid) => {
                            Some(UnsyncableReason::RemoteNameUnsyncable(*invalid))
                        }
                        RemoteName::Valid(name)
                            if node.parent == *self.remote.root()
                                && name.as_str() == RESERVED_ROOT_NAME =>
                        {
                            Some(UnsyncableReason::ReservedName)
                        }
                        RemoteName::Valid(_) => None,
                    };
                    if !rooted || reason.is_some() {
                        self.set_fate(ix, Fate::Frozen);
                    }
                    if let (Some(reason), Some(subject)) = (reason, self.remote_subject(ix)) {
                        self.report(subject, reason);
                    }
                }
                Origin::Paired | Origin::ConflictCopy(_) | Origin::Merged => {}
            }
        }
    }

    fn report_cause(&mut self, ix: Ix, cause: UnknownCause) {
        let report = match cause {
            UnknownCause::NotObserved | UnknownCause::NeedsHash | UnknownCause::Orphan => None,
            UnknownCause::LocalNameNotUtf8 => self
                .local_subject(ix)
                .map(|subject| (subject, UnsyncableReason::LocalNameNotUtf8)),
            // A node in an excluded folder is paired with nothing: its row is the subject.
            UnknownCause::RemoteNameUnsyncable(invalid) => self
                .remote_subject(ix)
                .or_else(|| self.synced_subject(ix))
                .map(|subject| (subject, UnsyncableReason::RemoteNameUnsyncable(invalid))),
            UnknownCause::ReservedName => self
                .remote_subject(ix)
                .map(|subject| (subject, UnsyncableReason::ReservedName)),
            UnknownCause::Undecryptable => self
                .remote_subject(ix)
                .or_else(|| self.synced_subject(ix))
                .map(|subject| (subject, UnsyncableReason::RemoteUndecryptable)),
            UnknownCause::KindChanged => self
                .synced_subject(ix)
                .map(|subject| (subject, UnsyncableReason::KindChanged)),
            UnknownCause::AbsentWhileAFolderIsUnreadable => self
                .synced_subject(ix)
                .map(|subject| (subject, UnsyncableReason::AbsentWhileAFolderIsUnreadable)),
        };
        if let Some((subject, reason)) = report {
            self.report(subject, reason);
        }
    }

    /// Whatever hangs below a frozen item (on either side, in the synced tree or in the target
    /// tree), and whatever is in a folder whose local listing is unknown, is frozen too; the two
    /// halves of an edit conflict freeze together.
    fn propagate_freezes(&mut self) {
        loop {
            let mut newly = Vec::new();
            for index in 0..self.items.len() {
                let ix = Ix(index);
                if !matches!(
                    self.fate(ix),
                    Some(
                        Fate::Undecided | Fate::Live(_) | Fate::Candidate { .. } | Fate::Forgotten
                    )
                ) {
                    continue;
                }
                let parents = [
                    self.local_parent(ix).and_then(Up::item),
                    self.remote_parent(ix).and_then(Up::item),
                    self.synced_parent(ix).and_then(Up::item),
                    self.target(ix).and_then(|target| target.parent),
                ];
                let under_frozen = parents.into_iter().flatten().any(|parent| {
                    matches!(self.fate(parent), Some(Fate::Frozen | Fate::Deferred))
                        || self.contents.get(parent.0) == Some(&LocalContents::Frozen)
                });
                let partner_frozen = self.partner(ix).is_some_and(|partner| {
                    matches!(self.fate(partner), Some(Fate::Frozen | Fate::Deferred))
                });
                if under_frozen || partner_frozen {
                    newly.push(ix);
                }
            }
            if newly.is_empty() {
                break;
            }
            for ix in newly {
                self.set_fate(ix, Fate::Frozen);
            }
        }
    }

    /// The other half of an edit conflict.
    fn partner(&self, ix: Ix) -> Option<Ix> {
        match self.item(ix)?.origin {
            Origin::ConflictCopy(original) => Some(original),
            Origin::Synced(_)
            | Origin::LocalNew
            | Origin::RemoteNew
            | Origin::Paired
            | Origin::Merged => self.copies.get(&ix).copied(),
        }
    }

    /// Merges creations of the same name on both sides, top-down (first sync merge): folders
    /// always, files when both SHA-1 are known and equal. A remote file without SHA-1 is never
    /// adopted blindly (the community client's bug B248); a local file not yet hashed waits for its
    /// hash.
    fn pair_creations(&mut self) {
        let mut work: Vec<(Option<usize>, LinkId)> = vec![(None, self.remote.root().clone())];
        for index in 0..self.items.len() {
            let ix = Ix(index);
            let open_folder = matches!(self.item(ix), Some(item) if item.kind == ItemKind::Folder
                && matches!(item.origin, Origin::Synced(_)))
                && self.fate(ix) == Some(&Fate::Undecided)
                && self.contents.get(index) == Some(&LocalContents::Known);
            if let (true, Some(local), Some(node)) = (
                open_folder,
                self.item(ix).and_then(|item| item.local),
                self.node(ix),
            ) {
                work.push((Some(local), node.link.clone()));
            }
        }
        while let Some((local_parent, remote_parent)) = work.pop() {
            let locals: Vec<usize> = self
                .local_children
                .get(&local_parent)
                .cloned()
                .unwrap_or_default();
            let mut remotes: HashMap<NodeName, usize> = HashMap::new();
            for index in self
                .remote_children
                .get(&remote_parent)
                .cloned()
                .unwrap_or_default()
            {
                let Some(ix) = self.remote_item(index) else {
                    continue;
                };
                if self.item(ix).map(|item| item.origin) != Some(Origin::RemoteNew)
                    || self.fate(ix) != Some(&Fate::Undecided)
                {
                    continue;
                }
                if let Some(place) = self.remote_place(ix) {
                    remotes.insert(place.name, index);
                }
            }
            for local_index in locals {
                let Some(local_ix) = self.local_item(local_index) else {
                    continue;
                };
                if self.item(local_ix).map(|item| item.origin) != Some(Origin::LocalNew)
                    || self.fate(local_ix) != Some(&Fate::Undecided)
                {
                    continue;
                }
                let Some(place) = self.local_place(local_ix) else {
                    continue;
                };
                let Some(&remote_index) = remotes.get(&place.name) else {
                    continue;
                };
                let Some(remote_ix) = self.remote_item(remote_index) else {
                    continue;
                };
                let (Some(local_item), Some(remote_item)) =
                    (self.item(local_ix).copied(), self.item(remote_ix).copied())
                else {
                    continue;
                };
                let merge = match (local_item.kind, remote_item.kind) {
                    (ItemKind::Folder, ItemKind::Folder) => true,
                    (ItemKind::File, ItemKind::File) => {
                        let local_sha1 = self.local_file(local_ix).and_then(|file| file.sha1);
                        let remote_sha1 = self.remote_file(remote_ix).and_then(|file| file.sha1);
                        match (local_sha1, remote_sha1) {
                            (Some(local_sha1), Some(remote_sha1)) => local_sha1 == remote_sha1,
                            (None, Some(_)) => {
                                self.set_fate(local_ix, Fate::Deferred);
                                self.set_fate(remote_ix, Fate::Deferred);
                                push_unique(&mut self.hash_requests, local_index);
                                false
                            }
                            (_, None) => false,
                        }
                    }
                    _ => false,
                };
                if !merge {
                    continue;
                }
                if let Some(item) = self.items.get_mut(local_ix.0) {
                    item.origin = Origin::Paired;
                    item.remote = Some(remote_index);
                }
                if let Some(item) = self.items.get_mut(remote_ix.0) {
                    item.origin = Origin::Merged;
                    item.remote = None;
                }
                self.set_fate(remote_ix, Fate::Merged);
                if let Some(slot) = self.item_of_remote.get_mut(remote_index) {
                    *slot = Some(local_ix);
                }
                if local_item.kind == ItemKind::Folder
                    && let Some(node) = self.remote.nodes().get(remote_index)
                {
                    work.push((Some(local_index), node.link.clone()));
                }
            }
        }
    }

    /// The matrix of `DEVELOPER_GUIDE` § Reconciliation, node by node.
    fn decide_placements(&mut self) {
        for index in 0..self.items.len() {
            let ix = Ix(index);
            if self.fate(ix) != Some(&Fate::Undecided) {
                continue;
            }
            let Some(item) = self.item(ix).copied() else {
                continue;
            };
            let fate = match item.origin {
                Origin::LocalNew => self.local_place(ix).map(|target| {
                    Fate::Live(Live {
                        target,
                        placed_by: PlacedBy::Local,
                        content: ContentFrom::Local,
                        restore: None,
                        naming: Naming::Original,
                    })
                }),
                Origin::RemoteNew => self.remote_place(ix).map(|target| {
                    Fate::Live(Live {
                        target,
                        placed_by: PlacedBy::Remote,
                        content: ContentFrom::Remote,
                        restore: None,
                        naming: Naming::Original,
                    })
                }),
                Origin::Paired => self.local_place(ix).map(|target| {
                    Fate::Live(Live {
                        target,
                        placed_by: PlacedBy::Both,
                        content: ContentFrom::Same,
                        restore: None,
                        naming: Naming::Original,
                    })
                }),
                Origin::Synced(_) => self.decide_synced(ix),
                Origin::ConflictCopy(_) | Origin::Merged => continue,
            };
            self.set_fate(ix, fate.unwrap_or(Fate::Frozen));
        }
    }

    fn decide_synced(&mut self, ix: Ix) -> Option<Fate> {
        let (local_delta, remote_delta) = self.deltas(ix)?;
        let local_absent = matches!(local_delta, Delta::Deleted(_) | Delta::Vacant);
        let remote_absent = matches!(remote_delta, Delta::Deleted(_) | Delta::Vacant);
        if local_absent && remote_absent {
            return Some(Fate::Forgotten);
        }
        let local_place = self.local_place(ix);
        let remote_place = self.remote_place(ix);
        let synced_place = self.synced_place(ix)?;
        let (target, placed_by) = match (local_delta.moved(), remote_delta.moved()) {
            (true, true) if local_place == remote_place => (local_place.clone()?, PlacedBy::Both),
            (_, true) => (remote_place.clone()?, PlacedBy::Remote),
            (true, false) => (local_place.clone()?, PlacedBy::Local),
            (false, false) => (synced_place.clone(), PlacedBy::Synced),
        };
        let live = |content, restore| {
            Fate::Live(Live {
                target: target.clone(),
                placed_by,
                content,
                restore,
                naming: Naming::Original,
            })
        };
        // What moved or changed on the other side since is still the cause when it is (a folder
        // restored because it moved passes that on to what it held); a vacant place is a cause
        // of its own, never a deletion.
        if local_absent {
            let cause = if remote_delta.moved() {
                Some(RestoreCause::Moved)
            } else if remote_delta.edited() {
                Some(RestoreCause::Edited)
            } else if local_delta == Delta::Vacant {
                Some(RestoreCause::Vacant)
            } else {
                None
            };
            return Some(match cause {
                Some(cause) => live(
                    ContentFrom::Remote,
                    Some(Restore {
                        on: Side::Local,
                        cause,
                    }),
                ),
                None => Fate::Candidate {
                    deleted_on: Side::Local,
                    target: synced_place,
                },
            });
        }
        if remote_absent {
            let cause = if local_delta.moved() {
                Some(RestoreCause::Moved)
            } else if local_delta.edited() {
                Some(RestoreCause::Edited)
            } else if remote_delta == Delta::Vacant {
                Some(RestoreCause::Vacant)
            } else {
                None
            };
            return Some(match cause {
                Some(cause) => live(
                    ContentFrom::Local,
                    Some(Restore {
                        on: Side::Remote,
                        cause,
                    }),
                ),
                None => Fate::Candidate {
                    deleted_on: Side::Remote,
                    target: synced_place,
                },
            });
        }
        let content = match (local_delta.edited(), remote_delta.edited()) {
            (true, true) => {
                let local_sha1 = self.local_file(ix).and_then(|file| file.sha1);
                let remote_sha1 = self.remote_file(ix).and_then(|file| file.sha1);
                if local_sha1.is_some() && local_sha1 == remote_sha1 {
                    ContentFrom::Same
                } else {
                    // Edit conflict: the remote version keeps the name (and its own place), the
                    // local version becomes a conflict copy where the user left it.
                    return self.split_edit_conflict(ix, remote_place?, local_place?);
                }
            }
            (true, false) => ContentFrom::Local,
            (false, true) => ContentFrom::Remote,
            (false, false) => ContentFrom::Same,
        };
        Some(live(content, None))
    }

    fn split_edit_conflict(
        &mut self,
        ix: Ix,
        remote_place: Place,
        local_place: Place,
    ) -> Option<Fate> {
        let entry = self.item(ix)?.local?;
        let copy = Ix(self.items.len());
        self.items.push(Item {
            origin: Origin::ConflictCopy(ix),
            kind: ItemKind::File,
            local: Some(entry),
            remote: None,
        });
        self.fates.push(Fate::Live(Live {
            target: local_place,
            placed_by: PlacedBy::Local,
            content: ContentFrom::Local,
            restore: None,
            naming: Naming::Forced,
        }));
        self.contents.push(LocalContents::Known);
        if let Some(slot) = self.item_of_local.get_mut(entry) {
            *slot = Some(copy);
        }
        if let Some(item) = self.items.get_mut(ix.0) {
            item.local = None;
        }
        self.copies.insert(ix, copy);
        Some(Fate::Live(Live {
            target: remote_place,
            placed_by: PlacedBy::Remote,
            content: ContentFrom::Remote,
            restore: Some(Restore {
                on: Side::Local,
                cause: RestoreCause::Vacant,
            }),
            naming: Naming::Original,
        }))
    }

    /// Cycles, liveness and name collisions, until no collision freezes anything more.
    fn settle(&mut self) {
        let base = self.fates.clone();
        let mut extra_frozen: Vec<Ix> = Vec::new();
        // Each round freezes at least one more item: the loop is bounded.
        for _ in 0..=self.items.len() {
            self.fates.clone_from(&base);
            self.settle_reports.clear();
            for &ix in &extra_frozen {
                self.set_fate(ix, Fate::Frozen);
            }
            self.propagate_freezes();
            if self.resolve_cycles() {
                self.propagate_freezes();
            }
            self.decide_liveness();
            let newly = self.resolve_collisions();
            if newly.is_empty() {
                return;
            }
            extra_frozen.extend(newly);
        }
    }

    /// A target tree with a cycle (moved into each other on the two sides): the remote side
    /// wins, local moves in the cycle are undone. Returns whether something was frozen.
    fn resolve_cycles(&mut self) -> bool {
        let mut froze = false;
        for _ in 0..=self.items.len() {
            let Some(cycle) = self.find_cycle() else {
                return froze;
            };
            let revertible: Vec<(Ix, Place, PlacedBy)> = cycle
                .iter()
                .filter_map(|&ix| {
                    let live = self.live(ix)?;
                    if live.placed_by != PlacedBy::Local {
                        return None;
                    }
                    self.synced_node(ix)?;
                    match self.remote_place(ix) {
                        Some(place) => Some((ix, place, PlacedBy::Remote)),
                        None => Some((ix, self.synced_place(ix)?, PlacedBy::Synced)),
                    }
                })
                .collect();
            if revertible.is_empty() {
                for ix in cycle {
                    self.set_fate(ix, Fate::Frozen);
                }
                froze = true;
                continue;
            }
            for (ix, place, placed_by) in revertible {
                if let Some(Fate::Live(live)) = self.fates.get_mut(ix.0) {
                    live.target = place;
                    live.placed_by = placed_by;
                }
            }
        }
        froze
    }

    fn find_cycle(&self) -> Option<Vec<Ix>> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Visit {
            Unseen,
            OnPath,
            Done,
        }
        let mut visits = vec![Visit::Unseen; self.items.len()];
        for start in 0..self.items.len() {
            if visits.get(start) != Some(&Visit::Unseen) {
                continue;
            }
            let mut path: Vec<Ix> = Vec::new();
            let mut current = Some(Ix(start));
            while let Some(ix) = current {
                match visits.get(ix.0) {
                    Some(Visit::Unseen) => {
                        if let Some(slot) = visits.get_mut(ix.0) {
                            *slot = Visit::OnPath;
                        }
                        path.push(ix);
                        current = self.target(ix).and_then(|target| target.parent);
                    }
                    Some(Visit::OnPath) => {
                        let from = path.iter().position(|&member| member == ix)?;
                        return Some(path.split_off(from));
                    }
                    _ => break,
                }
            }
            for ix in path {
                if let Some(slot) = visits.get_mut(ix.0) {
                    *slot = Visit::Done;
                }
            }
        }
        None
    }

    fn target_depth(&self, ix: Ix) -> usize {
        let mut depth = 0;
        let mut current = self.target(ix).and_then(|target| target.parent);
        while let Some(parent) = current {
            depth += 1;
            if depth > self.items.len() {
                break;
            }
            current = self.target(parent).and_then(|target| target.parent);
        }
        depth
    }

    /// The rows a folder put back on `side` marks vacant there before it is created: its own; and,
    /// when it comes back because it moved (or with a folder that did), those of every synced node
    /// below it that is not on that side — in that folder now, or not known yet. Once the folder's
    /// row is rewritten, nothing else would remember that their absence is no deletion: a run
    /// stopped before they are put back too would trash them on the other side.
    fn vacated_by(&self, ix: Ix, side: Side) -> Vec<SyncedId> {
        let Some(node) = self.synced_node(ix) else {
            return Vec::new();
        };
        let Some(restore) = self
            .live(ix)
            .and_then(|live| live.restore)
            .filter(|restore| restore.on == side)
        else {
            return Vec::new();
        };
        let mut vacated = vec![node.id];
        if !matches!(restore.cause, RestoreCause::Moved | RestoreCause::Inherited) {
            return vacated;
        }
        let paired = match side {
            Side::Local => &self.pairing.local_of_synced,
            Side::Remote => &self.pairing.remote_of_synced,
        };
        let mut below: HashSet<SyncedId> = HashSet::from([node.id]);
        // Parents come first: a row's parent is known to be below before the row is looked at.
        for (position, row) in self.synced.nodes().iter().enumerate() {
            if let SyncedParent::Node(parent) = row.parent
                && below.contains(&parent)
            {
                below.insert(row.id);
                if paired.get(position).copied().flatten().is_none() {
                    vacated.push(row.id);
                }
            }
        }
        vacated
    }

    /// Settles every candidate deletion (`DEVELOPER_GUIDE` § Deletions and the trash; the community
    /// client's bugs B211, B214).
    fn decide_liveness(&mut self) {
        // A row forgotten while a row below it stays would dangle: wait.
        for position in 0..self.synced.len() {
            let ix = Ix(position);
            if self.fate(ix) == Some(&Fate::Forgotten) && self.has_frozen_synced_descendant(ix) {
                self.set_fate(ix, Fate::Frozen);
            }
        }
        // A folder deleted on one side and moved on the other comes back with all it held.
        for position in 0..self.synced.len() {
            let ix = Ix(position);
            let Some(Fate::Candidate { deleted_on, target }) = self.fate(ix).cloned() else {
                continue;
            };
            let inherits = self
                .synced_parent(ix)
                .and_then(Up::item)
                .and_then(|parent| self.live(parent))
                .and_then(|live| live.restore)
                .is_some_and(|restore| {
                    restore.on == deleted_on
                        && matches!(restore.cause, RestoreCause::Moved | RestoreCause::Inherited)
                });
            if inherits {
                self.set_fate(
                    ix,
                    Fate::Live(Live {
                        target,
                        placed_by: PlacedBy::Synced,
                        content: ContentFrom::Same,
                        restore: Some(Restore {
                            on: deleted_on,
                            cause: RestoreCause::Inherited,
                        }),
                        naming: Naming::Original,
                    }),
                );
            }
        }

        // Bottom-up: a deleted folder lives on if something alive ends up in it.
        let mut has_live_child: HashSet<Ix> = HashSet::new();
        for index in 0..self.items.len() {
            if let Some(parent) = self.live(Ix(index)).and_then(|live| live.target.parent) {
                has_live_child.insert(parent);
            }
        }
        let mut candidates: Vec<(usize, Ix)> = (0..self.items.len())
            .map(Ix)
            .filter(|&ix| matches!(self.fate(ix), Some(Fate::Candidate { .. })))
            .map(|ix| (self.target_depth(ix), ix))
            .collect();
        candidates.sort_by(|left, right| right.cmp(left));
        for (_, ix) in candidates {
            let Some(Fate::Candidate { deleted_on, target }) = self.fate(ix).cloned() else {
                continue;
            };
            let folder = self.item(ix).map(|item| item.kind) == Some(ItemKind::Folder);
            let fate = if folder && has_live_child.contains(&ix) {
                if let Some(parent) = target.parent {
                    has_live_child.insert(parent);
                }
                Fate::Live(Live {
                    target,
                    placed_by: PlacedBy::Synced,
                    content: ContentFrom::Same,
                    restore: Some(Restore {
                        on: deleted_on,
                        cause: RestoreCause::Salvage,
                    }),
                    naming: Naming::Original,
                })
            } else if folder && self.deletion_blocked(ix, deleted_on.other()) {
                if let Some(subject) = self.synced_subject(ix) {
                    push_unique(
                        &mut self.settle_reports,
                        (subject, UnsyncableReason::DeletionBlocked),
                    );
                }
                Fate::Pending { deleted_on }
            } else {
                Fate::Gone { deleted_on }
            };
            self.set_fate(ix, fate);
        }
    }

    /// Whether a folder cannot be trashed on `side`: its listing there is unknown, or it holds
    /// something frozen, deferred or itself blocked.
    fn deletion_blocked(&self, ix: Ix, side: Side) -> bool {
        let children: Vec<Option<Ix>> = match side {
            Side::Local => {
                if self.contents.get(ix.0) == Some(&LocalContents::Frozen) {
                    return true;
                }
                let Some(entry) = self.item(ix).and_then(|item| item.local) else {
                    return true;
                };
                self.local_children
                    .get(&Some(entry))
                    .map(|children| {
                        children
                            .iter()
                            .map(|&child| self.local_item(child))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            Side::Remote => {
                let Some(node) = self.node(ix) else {
                    return true;
                };
                if !matches!(node.kind, RemoteKind::Folder(Completeness::Complete)) {
                    return true;
                }
                self.remote_children
                    .get(&node.link)
                    .map(|children| {
                        children
                            .iter()
                            .map(|&child| self.remote_item(child))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        };
        children
            .into_iter()
            .any(|child| child.is_none_or(|child| self.is_pinned(child)))
            || self.has_frozen_synced_descendant(ix)
    }

    /// Whether something that was below `ix` at the last sync is frozen or deferred: its row
    /// still hangs from the row of `ix`, which must stay.
    fn has_frozen_synced_descendant(&self, ix: Ix) -> bool {
        let Some(Origin::Synced(position)) = self.item(ix).map(|item| item.origin) else {
            return false;
        };
        let mut stack: Vec<usize> = self
            .synced_children
            .get(&position)
            .cloned()
            .unwrap_or_default();
        while let Some(child) = stack.pop() {
            if matches!(self.fate(Ix(child)), Some(Fate::Frozen | Fate::Deferred)) {
                return true;
            }
            stack.extend(
                self.synced_children
                    .get(&child)
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        false
    }

    /// Two items cannot end up under the same name. The winner keeps it: one already there on the
    /// remote side, else one already there locally (the official Windows client's name-collision
    /// rule: the remote change wins, `DEVELOPER_GUIDE` § Design sources); the others become
    /// conflict copies. Nothing takes a name held by a pinned item; a remote node that loses its
    /// own name to such an item is frozen. Returns the items to freeze.
    fn resolve_collisions(&mut self) -> Vec<Ix> {
        let mut taken: HashMap<Option<Ix>, HashSet<NodeName>> = HashMap::new();
        let mut pinned: HashSet<Place> = HashSet::new();
        let mut claims: BTreeMap<Place, Vec<Ix>> = BTreeMap::new();
        for place in &self.excluded_places {
            taken
                .entry(place.parent)
                .or_default()
                .insert(place.name.clone());
            pinned.insert(place.clone());
        }
        for index in 0..self.items.len() {
            let ix = Ix(index);
            let current = [self.local_place(ix), self.remote_place(ix)];
            for place in current.iter().flatten() {
                taken
                    .entry(place.parent)
                    .or_default()
                    .insert(place.name.clone());
                if self.is_pinned(ix) {
                    pinned.insert(place.clone());
                }
            }
            if let Some(live) = self.live(ix) {
                taken
                    .entry(live.target.parent)
                    .or_default()
                    .insert(live.target.name.clone());
                claims.entry(live.target.clone()).or_default().push(ix);
            }
        }
        let mut freeze = Vec::new();
        for (place, claimants) in claims {
            let winner = if pinned.contains(&place) {
                None
            } else {
                let eligible: Vec<Ix> = claimants
                    .iter()
                    .copied()
                    .filter(|&ix| self.live(ix).map(|live| live.naming) != Some(Naming::Forced))
                    .collect();
                eligible
                    .iter()
                    .copied()
                    .find(|&ix| self.remote_place(ix).as_ref() == Some(&place))
                    .or_else(|| {
                        eligible
                            .iter()
                            .copied()
                            .find(|&ix| self.local_place(ix).as_ref() == Some(&place))
                    })
                    .or_else(|| eligible.first().copied())
            };
            for ix in claimants {
                if Some(ix) == winner {
                    continue;
                }
                if self.remote_place(ix).as_ref() == Some(&place) {
                    if let Some(subject) = self.remote_subject(ix) {
                        push_unique(
                            &mut self.collision_reports,
                            (subject, UnsyncableReason::NameTaken),
                        );
                    }
                    freeze.push(ix);
                    continue;
                }
                let kind = match self.item(ix).map(|item| item.kind) {
                    Some(ItemKind::Folder) => NodeKind::Folder,
                    _ => NodeKind::File,
                };
                let names = taken.entry(place.parent).or_default();
                if let Some(name) = conflict_copy_name(&place.name, kind, self.label, names) {
                    names.insert(name.clone());
                    if let Some(Fate::Live(live)) = self.fates.get_mut(ix.0) {
                        live.target.name = name;
                        if live.naming == Naming::Original {
                            live.naming = Naming::Renamed;
                        }
                    }
                } else {
                    let subject = self
                        .synced_subject(ix)
                        .or_else(|| self.local_subject(ix))
                        .or_else(|| self.remote_subject(ix));
                    if let Some(subject) = subject {
                        push_unique(
                            &mut self.collision_reports,
                            (subject, UnsyncableReason::NoConflictName),
                        );
                    }
                    freeze.push(ix);
                }
            }
        }
        freeze
    }

    // --- stage 2: the ordered plan -----------------------------------------------------------

    fn schedule(self) -> Plan {
        let mut scheduler = Scheduler::new(self);
        scheduler.run();
        scheduler.finish()
    }
}

// =============================================================================================
// Scheduling
// =============================================================================================

/// One side as the plan transforms it.
#[derive(Default)]
struct Layout {
    places: HashMap<Ix, Place>,
    slots: HashMap<Place, Ix>,
    children: HashMap<Option<Ix>, BTreeSet<Ix>>,
}

impl Layout {
    fn insert(&mut self, ix: Ix, place: Place) {
        self.children.entry(place.parent).or_default().insert(ix);
        self.slots.insert(place.clone(), ix);
        self.places.insert(ix, place);
    }

    fn remove(&mut self, ix: Ix) -> Option<Place> {
        let place = self.places.remove(&ix)?;
        if self.slots.get(&place) == Some(&ix) {
            self.slots.remove(&place);
        }
        if let Some(siblings) = self.children.get_mut(&place.parent) {
            siblings.remove(&ix);
        }
        Some(place)
    }

    fn remove_subtree(&mut self, ix: Ix) {
        let mut stack = vec![ix];
        while let Some(current) = stack.pop() {
            if let Some(children) = self.children.remove(&Some(current)) {
                stack.extend(children);
            }
            self.remove(current);
        }
    }

    fn place(&self, ix: Ix) -> Option<&Place> {
        self.places.get(&ix)
    }

    fn contains_parent(&self, parent: Option<Ix>) -> bool {
        parent.is_none_or(|parent| self.places.contains_key(&parent))
    }

    /// `parent` and its ancestors, nearest first.
    fn ancestors(&self, parent: Option<Ix>) -> Vec<Ix> {
        let mut chain = Vec::new();
        let mut current = parent;
        while let Some(ix) = current {
            if chain.len() > self.places.len() {
                break;
            }
            chain.push(ix);
            current = self.places.get(&ix).and_then(|place| place.parent);
        }
        chain
    }

    /// Whether `ix` is `ancestor` or below it.
    fn is_within(&self, ix: Ix, ancestor: Ix) -> bool {
        ix == ancestor
            || self
                .ancestors(self.places.get(&ix).and_then(|place| place.parent))
                .contains(&ancestor)
    }

    fn path_of(&self, place: &Place) -> Option<LocalPath> {
        let mut names = vec![place.name.clone()];
        for ancestor in self.ancestors(place.parent) {
            names.push(self.places.get(&ancestor)?.name.clone());
        }
        names.reverse();
        LocalPath::new(names)
    }

    fn path(&self, ix: Ix) -> Option<LocalPath> {
        self.path_of(self.places.get(&ix)?)
    }

    fn names_in(&self, parent: Option<Ix>) -> impl Iterator<Item = &NodeName> {
        self.children
            .get(&parent)
            .into_iter()
            .flatten()
            .filter_map(|child| self.places.get(child).map(|place| &place.name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum OpKind {
    Adopt,
    Forget,
    ConflictRename,
    MoveLocal,
    MoveRemote,
    CreateLocal,
    CreateRemote,
    DownloadRevision,
    UploadRevision,
    TrashLocal,
    TrashRemote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Op {
    item: Ix,
    kind: OpKind,
}

struct Scheduler<'a> {
    planner: Planner<'a>,
    hash_requests: Vec<HashRequest>,
    local: Layout,
    remote: Layout,
    remote_handles: HashMap<Ix, RemoteFolderRef>,
    rows: HashMap<Ix, SyncedParentRef>,
    /// Where each `synced` row places its node as the plan runs, and the reverse: no two rows
    /// may hold the same place after any action.
    row_places: HashMap<Ix, RowPlace>,
    row_slots: HashMap<RowPlace, Ix>,
    /// The action that frees each row place this plan frees.
    row_vacated: HashMap<RowPlace, ActionId>,
    /// The last action that gives each row a place in this plan.
    row_written: HashMap<Ix, ActionId>,
    last_structural: HashMap<(Side, Ix), ActionId>,
    vacated: HashMap<(Side, Place), ActionId>,
    moved_out: HashMap<(Side, Ix), Vec<ActionId>>,
    ops_of: HashMap<Ix, Vec<ActionId>>,
    pending: HashMap<Ix, usize>,
    pending_moves: HashMap<Side, HashSet<Ix>>,
    actions: Vec<PlannedAction>,
    parked: HashSet<Ix>,
    stalled: Vec<Ix>,
    ops: Vec<Op>,
}

impl<'a> Scheduler<'a> {
    fn new(planner: Planner<'a>) -> Self {
        let mut local = Layout::default();
        for (index, entry) in planner.local.entries().iter().enumerate() {
            let Some(ix) = planner.local_item(index) else {
                continue;
            };
            let LocalName::Valid(name) = &entry.name else {
                continue;
            };
            let parent = match entry.parent {
                None => None,
                Some(parent) => match planner.local_item(parent.0) {
                    Some(parent) if local.places.contains_key(&parent) => Some(parent),
                    _ => continue,
                },
            };
            local.insert(
                ix,
                Place {
                    parent,
                    name: name.clone(),
                },
            );
        }
        let mut remote = Layout::default();
        let mut remote_handles = HashMap::new();
        let mut frontier: Vec<(LinkId, Option<Ix>)> = vec![(planner.remote.root().clone(), None)];
        while let Some((link, parent)) = frontier.pop() {
            for &index in planner.remote_children.get(&link).into_iter().flatten() {
                let Some(ix) = planner.remote_item(index) else {
                    continue;
                };
                let Some(place) = planner.remote_place(ix) else {
                    continue;
                };
                if place.parent != parent || remote.places.contains_key(&ix) {
                    continue;
                }
                let Some(node) = planner.remote.nodes().get(index) else {
                    continue;
                };
                remote.insert(ix, place);
                remote_handles.insert(ix, RemoteFolderRef::Link(node.link.clone()));
                if matches!(node.kind, RemoteKind::Folder(_)) {
                    frontier.push((node.link.clone(), Some(ix)));
                }
            }
        }
        let mut rows = HashMap::new();
        let mut row_places = HashMap::new();
        let mut row_slots = HashMap::new();
        for (position, node) in planner.synced.nodes().iter().enumerate() {
            rows.insert(Ix(position), SyncedParentRef::Node(node.id));
            let place = RowPlace {
                parent: synced_parent_ref(node.parent),
                name: node.name.clone(),
            };
            row_slots.insert(place.clone(), Ix(position));
            row_places.insert(Ix(position), place);
        }
        let hash_requests = planner
            .hash_requests
            .iter()
            .filter_map(|&entry| {
                let ix = planner.local_item(entry)?;
                Some(HashRequest {
                    entry: LocalEntryId(entry),
                    path: local.path(ix)?,
                    expected: planner.local_file_state(ix)?,
                })
            })
            .collect();
        let mut scheduler = Self {
            hash_requests,
            planner,
            local,
            remote,
            remote_handles,
            rows,
            row_places,
            row_slots,
            row_vacated: HashMap::new(),
            row_written: HashMap::new(),
            last_structural: HashMap::new(),
            vacated: HashMap::new(),
            moved_out: HashMap::new(),
            ops_of: HashMap::new(),
            pending: HashMap::new(),
            pending_moves: HashMap::new(),
            actions: Vec::new(),
            parked: HashSet::new(),
            stalled: Vec::new(),
            ops: Vec::new(),
        };
        scheduler.ops = scheduler.operations();
        for op in &scheduler.ops {
            *scheduler.pending.entry(op.item).or_default() += 1;
            match op.kind {
                OpKind::MoveLocal | OpKind::ConflictRename => {
                    scheduler
                        .pending_moves
                        .entry(Side::Local)
                        .or_default()
                        .insert(op.item);
                }
                OpKind::MoveRemote => {
                    scheduler
                        .pending_moves
                        .entry(Side::Remote)
                        .or_default()
                        .insert(op.item);
                }
                OpKind::Adopt
                | OpKind::Forget
                | OpKind::CreateLocal
                | OpKind::CreateRemote
                | OpKind::DownloadRevision
                | OpKind::UploadRevision
                | OpKind::TrashLocal
                | OpKind::TrashRemote => {}
            }
        }
        scheduler
    }

    fn layout(&self, side: Side) -> &Layout {
        match side {
            Side::Local => &self.local,
            Side::Remote => &self.remote,
        }
    }

    fn layout_mut(&mut self, side: Side) -> &mut Layout {
        match side {
            Side::Local => &mut self.local,
            Side::Remote => &mut self.remote,
        }
    }

    /// The difference between each side and the target, as operations.
    fn operations(&self) -> Vec<Op> {
        let planner = &self.planner;
        let mut ops = Vec::new();
        for index in 0..planner.items.len() {
            let ix = Ix(index);
            let Some(item) = planner.item(ix).copied() else {
                continue;
            };
            let op = |kind| Op { item: ix, kind };
            match planner.fate(ix) {
                Some(Fate::Live(live)) => {
                    let file = item.kind == ItemKind::File;
                    // Decided when the op runs: the row may then hang under a parent this plan
                    // creates first.
                    let may_adopt = matches!(item.origin, Origin::Synced(_))
                        && live.restore.is_none()
                        && item.local.is_some()
                        && item.remote.is_some();
                    if matches!(item.origin, Origin::Paired) || may_adopt {
                        ops.push(op(OpKind::Adopt));
                    }
                    match self.local.place(ix) {
                        Some(place) => {
                            if *place != live.target {
                                ops.push(op(match item.origin {
                                    Origin::Synced(_) => OpKind::MoveLocal,
                                    Origin::LocalNew
                                    | Origin::RemoteNew
                                    | Origin::Paired
                                    | Origin::ConflictCopy(_)
                                    | Origin::Merged => OpKind::ConflictRename,
                                }));
                            }
                            if file && live.content == ContentFrom::Remote && item.remote.is_some()
                            {
                                ops.push(op(OpKind::DownloadRevision));
                            }
                        }
                        None => ops.push(op(OpKind::CreateLocal)),
                    }
                    match self.remote.place(ix) {
                        Some(place) => {
                            if *place != live.target {
                                ops.push(op(OpKind::MoveRemote));
                            }
                            if file && live.content == ContentFrom::Local && item.local.is_some() {
                                ops.push(op(OpKind::UploadRevision));
                            }
                        }
                        None => ops.push(op(OpKind::CreateRemote)),
                    }
                }
                Some(Fate::Gone { deleted_on }) => {
                    let side = deleted_on.other();
                    let topmost = self
                        .layout(side)
                        .place(ix)
                        .and_then(|place| place.parent)
                        .is_none_or(|parent| {
                            planner.fate(parent)
                                != Some(&Fate::Gone {
                                    deleted_on: *deleted_on,
                                })
                        });
                    if topmost && self.layout(side).place(ix).is_some() {
                        ops.push(op(match side {
                            Side::Local => OpKind::TrashLocal,
                            Side::Remote => OpKind::TrashRemote,
                        }));
                    }
                }
                Some(Fate::Forgotten) => ops.push(op(OpKind::Forget)),
                _ => {}
            }
        }
        let depth = |op: &Op| planner.target_depth(op.item);
        ops.sort_by_key(|op| (Self::class(op.kind, planner, op.item), depth(op), op.item));
        ops
    }

    fn class(kind: OpKind, planner: &Planner<'_>, ix: Ix) -> u8 {
        match kind {
            OpKind::Adopt | OpKind::Forget => 0,
            OpKind::ConflictRename | OpKind::MoveLocal | OpKind::MoveRemote => 1,
            OpKind::CreateLocal | OpKind::CreateRemote => {
                if planner.item(ix).map(|item| item.kind) == Some(ItemKind::Folder) {
                    2
                } else {
                    3
                }
            }
            OpKind::DownloadRevision | OpKind::UploadRevision => 4,
            OpKind::TrashLocal | OpKind::TrashRemote => 5,
        }
    }

    /// The row a synced item should have if both sides already agree on something it does not
    /// record yet; `None` if it is up to date, or if another action writes the whole row.
    /// Whether [`Self::adoption`] found nothing only because the row of the place's parent is
    /// not written yet.
    fn adoption_waits_for_parent(&self, ix: Ix) -> bool {
        let planner = &self.planner;
        let parent = match planner.item(ix).map(|item| item.origin) {
            Some(Origin::Paired) => planner.live(ix).and_then(|live| live.target.parent),
            _ => match (planner.local_place(ix), planner.remote_place(ix)) {
                (Some(local), Some(remote)) if local == remote => local.parent,
                _ => None,
            },
        };
        parent.is_some_and(|parent| self.row_of(Some(parent)).is_none())
    }

    fn adoption(&self, ix: Ix) -> Option<SyncedRecord> {
        let planner = &self.planner;
        let live = planner.live(ix)?;
        let item = planner.item(ix)?;
        if let Origin::Paired = item.origin {
            let entry = planner.entry(ix)?;
            let node = planner.node(ix)?;
            let kind = match (&entry.kind, &node.kind) {
                (LocalEntryKind::Folder(_), RemoteKind::Folder(_)) => RecordKind::Folder {
                    local: entry.identity,
                },
                (LocalEntryKind::File(file), RemoteKind::File(remote_file)) => RecordKind::File {
                    local: LocalFileState {
                        identity: entry.identity,
                        signature: file.signature,
                    },
                    sha1: file.sha1?,
                    revision: remote_file.revision.clone(),
                },
                _ => return None,
            };
            return Some(SyncedRecord {
                place: RowPlace {
                    parent: self.row_of(live.target.parent)?,
                    name: live.target.name.clone(),
                },
                remote: node.link.clone(),
                kind,
            });
        }
        if live.restore.is_some() {
            return None;
        }
        let synced = planner.synced_node(ix)?;
        let entry = planner.entry(ix)?;
        let node = planner.node(ix)?;
        let (local_delta, remote_delta) = planner.deltas(ix)?;
        let same_content_both_edited = local_delta.edited() && remote_delta.edited();
        let local_place = planner.local_place(ix);
        let place = match local_place {
            Some(place) if Some(&place) == planner.remote_place(ix).as_ref() => RowPlace {
                parent: self.row_of(place.parent)?,
                name: place.name,
            },
            _ => RowPlace {
                parent: synced_parent_ref(synced.parent),
                name: synced.name.clone(),
            },
        };
        let kind = match (&synced.kind, &entry.kind, &node.kind) {
            (SyncedKind::Folder { .. }, LocalEntryKind::Folder(_), RemoteKind::Folder(_)) => {
                RecordKind::Folder {
                    local: entry.identity,
                }
            }
            (
                SyncedKind::File(synced_file),
                LocalEntryKind::File(file),
                RemoteKind::File(remote),
            ) => {
                let current = LocalFileState {
                    identity: entry.identity,
                    signature: file.signature,
                };
                let LocalFileBinding::Bound(synced_state) = synced_file.local else {
                    // Set aside, and found again with the remote content: the download that put it
                    // back was done but not recorded (DEVELOPER_GUIDE § Crash recovery). Bound to
                    // it now.
                    let sha1 = file.sha1?;
                    return (remote.sha1 == Some(sha1)).then(|| SyncedRecord {
                        place,
                        remote: node.link.clone(),
                        kind: RecordKind::File {
                            local: current,
                            sha1,
                            revision: remote.revision.clone(),
                        },
                    });
                };
                RecordKind::File {
                    local: if !local_delta.edited() || same_content_both_edited {
                        current
                    } else {
                        synced_state
                    },
                    sha1: if same_content_both_edited {
                        file.sha1?
                    } else {
                        synced_file.sha1
                    },
                    revision: if !remote_delta.edited() || same_content_both_edited {
                        remote.revision.clone()
                    } else {
                        synced_file.revision.clone()
                    },
                }
            }
            _ => return None,
        };
        let record = SyncedRecord {
            place,
            remote: node.link.clone(),
            kind,
        };
        (Some(&record) != self.current_record(ix).as_ref()).then_some(record)
    }

    /// The row of a synced item as it is, if it is a complete one (bound on both sides: a row
    /// marked vacant on one side and found there is rewritten, which clears the mark).
    fn current_record(&self, ix: Ix) -> Option<SyncedRecord> {
        let synced = self.planner.synced_node(ix)?;
        if synced.remote_binding == RemoteBinding::Vacant {
            return None;
        }
        Some(SyncedRecord {
            place: RowPlace {
                parent: synced_parent_ref(synced.parent),
                name: synced.name.clone(),
            },
            remote: synced.remote.clone(),
            kind: match &synced.kind {
                SyncedKind::Folder {
                    local: LocalFolderBinding::Bound(local),
                } => RecordKind::Folder { local: *local },
                SyncedKind::Folder {
                    local: LocalFolderBinding::Vacant,
                } => return None,
                SyncedKind::File(file) => match file.local {
                    LocalFileBinding::Bound(state) => RecordKind::File {
                        local: state,
                        sha1: file.sha1,
                        revision: file.revision.clone(),
                    },
                    LocalFileBinding::SetAside => return None,
                },
            },
        })
    }

    fn row_slot_free(&self, ix: Ix, place: &RowPlace) -> bool {
        self.row_slots.get(place).is_none_or(|&holder| holder == ix)
    }

    /// The row of `ix` takes `place` when action `by` succeeds.
    fn record_row(&mut self, ix: Ix, place: RowPlace, by: ActionId) {
        self.release_row(ix, by);
        self.row_written.insert(ix, by);
        self.row_slots.insert(place.clone(), ix);
        self.row_places.insert(ix, place);
    }

    /// The row of `ix` leaves its place (or goes) when action `by` succeeds.
    fn release_row(&mut self, ix: Ix, by: ActionId) {
        if let Some(previous) = self.row_places.remove(&ix)
            && self.row_slots.get(&previous) == Some(&ix)
        {
            self.row_slots.remove(&previous);
            self.row_vacated.insert(previous, by);
        }
    }

    /// `place` if no other row holds it, else a hidden free name beside it: the one the row
    /// already parks under, if it does (another one each cycle would never come to rest while
    /// the place stays held, by a frozen row for instance).
    fn free_row_place(&self, ix: Ix, place: RowPlace) -> Option<RowPlace> {
        if self.row_slot_free(ix, &place) {
            return Some(place);
        }
        if let Some(current) = self.row_places.get(&ix)
            && current.parent == place.parent
            && is_swap_name_of(&current.name, &place.name)
        {
            return Some(current.clone());
        }
        let taken: HashSet<NodeName> = self
            .row_slots
            .keys()
            .filter(|slot| slot.parent == place.parent)
            .map(|slot| slot.name.clone())
            .collect();
        Some(RowPlace {
            name: swap_name(&place.name, &taken)?,
            parent: place.parent,
        })
    }

    fn row_of(&self, parent: Option<Ix>) -> Option<SyncedParentRef> {
        match parent {
            None => Some(SyncedParentRef::Root),
            Some(parent) => self.rows.get(&parent).cloned(),
        }
    }

    fn remote_folder(&self, parent: Option<Ix>) -> Option<RemoteFolderRef> {
        match parent {
            None => Some(RemoteFolderRef::Link(self.planner.remote.root().clone())),
            Some(parent) => self.remote_handles.get(&parent).cloned(),
        }
    }

    fn remote_place_ref(&self, place: &Place) -> Option<RemotePlace> {
        Some(RemotePlace {
            parent: self.remote_folder(place.parent)?,
            name: place.name.clone(),
        })
    }

    fn row_dependency(&self, parent: Option<Ix>) -> Option<ActionId> {
        match self.row_of(parent)? {
            SyncedParentRef::CreatedBy(id) => Some(id),
            SyncedParentRef::Root | SyncedParentRef::Node(_) => None,
        }
    }

    /// The last structural action on each ancestor (from `parent` up) on `side`.
    fn chain(&self, side: Side, parent: Option<Ix>) -> Vec<ActionId> {
        self.layout(side)
            .ancestors(parent)
            .into_iter()
            .filter_map(|ancestor| self.last_structural.get(&(side, ancestor)).copied())
            .collect()
    }

    fn run(&mut self) {
        let mut pending = std::mem::take(&mut self.ops);
        // Every round emits an action or parks a node (at most once each), or stops.
        let bound = pending.len() * 3 + 2;
        for _ in 0..bound {
            let mut blocked: Vec<(Op, Blocked)> = Vec::new();
            let mut progressed = false;
            for op in pending {
                match self.attempt(op) {
                    Ok(()) => progressed = true,
                    Err(reason) => blocked.push((op, reason)),
                }
            }
            if blocked.is_empty() {
                return;
            }
            pending = blocked.iter().map(|(op, _)| *op).collect();
            if !progressed && !self.park_one(&blocked) {
                break;
            }
        }
        for op in pending {
            push_unique(&mut self.stalled, op.item);
        }
    }

    /// Breaks a deadlock among moves (two names swapped, a node moving to the place of the
    /// folder that holds it, a folder created where a node that must move into it sits) by
    /// parking one moving node under a hidden free name. Returns whether it did.
    fn park_one(&mut self, blocked: &[(Op, Blocked)]) -> bool {
        let wanted: HashSet<(Side, Place)> = blocked
            .iter()
            .filter_map(|(op, _)| {
                let side = match op.kind {
                    OpKind::MoveLocal | OpKind::ConflictRename | OpKind::CreateLocal => Side::Local,
                    OpKind::MoveRemote | OpKind::CreateRemote => Side::Remote,
                    OpKind::Adopt
                    | OpKind::Forget
                    | OpKind::DownloadRevision
                    | OpKind::UploadRevision
                    | OpKind::TrashLocal
                    | OpKind::TrashRemote => return None,
                };
                Some((side, self.planner.target(op.item)?.clone()))
            })
            .collect();
        // A node to trash waits for what must leave it first; when it also sits where a node
        // must be created or moved, it is parked too (then trashed from there).
        let moves: Vec<(Op, Side, Blocked)> = blocked
            .iter()
            .filter_map(|&(op, reason)| match op.kind {
                OpKind::MoveLocal | OpKind::TrashLocal => Some((op, Side::Local, reason)),
                OpKind::MoveRemote | OpKind::TrashRemote => Some((op, Side::Remote, reason)),
                OpKind::Adopt
                | OpKind::Forget
                | OpKind::ConflictRename
                | OpKind::CreateLocal
                | OpKind::CreateRemote
                | OpKind::DownloadRevision
                | OpKind::UploadRevision => None,
            })
            .filter(|(op, _, _)| !self.parked.contains(&op.item))
            .collect();
        let sitting_on_wanted = moves.iter().find(|(op, side, _)| {
            self.layout(*side)
                .place(op.item)
                .is_some_and(|place| wanted.contains(&(*side, place.clone())))
        });
        let choice = sitting_on_wanted.or_else(|| {
            moves.iter().find(|(op, _, reason)| {
                *reason == Blocked::NameHeld
                    && matches!(op.kind, OpKind::MoveLocal | OpKind::MoveRemote)
            })
        });
        let Some(&(op, side, _)) = choice else {
            return false;
        };
        self.parked.insert(op.item);
        self.park(op.item, side)
    }

    fn park(&mut self, ix: Ix, side: Side) -> bool {
        // A node to trash has no target: it is parked beside where it is.
        let target = self.planner.target(ix).cloned();
        let to_trash = matches!(self.planner.fate(ix), Some(Fate::Gone { .. }));
        if target.is_none() && !to_trash {
            return false;
        }
        let Some(current) = self.layout(side).place(ix).cloned() else {
            return false;
        };
        let layout = self.layout(side);
        let parent = match &target {
            Some(target)
                if layout.contains_parent(target.parent)
                    && target
                        .parent
                        .is_none_or(|parent| !layout.is_within(parent, ix)) =>
            {
                target.parent
            }
            _ => current.parent,
        };
        let mut names: HashSet<NodeName> = self.local.names_in(parent).cloned().collect();
        names.extend(self.remote.names_in(parent).cloned());
        // Nor a place a row still holds (the row of a node gone from there, a user's folder
        // that happens to bear a parking name): the parked row may have to take it.
        if let Some(row_parent) = self.row_of(parent) {
            names.extend(
                self.row_slots
                    .keys()
                    .filter(|slot| slot.parent == row_parent)
                    .map(|slot| slot.name.clone()),
            );
        }
        for index in 0..self.planner.items.len() {
            if let Some(live) = self.planner.live(Ix(index))
                && live.target.parent == parent
            {
                names.insert(live.target.name.clone());
            }
        }
        let Some(name) = swap_name(&current.name, &names) else {
            return false;
        };
        let parking = Place { parent, name };
        let completes = if to_trash {
            // Its row follows, so that a trash failing after the park leaves a row that says
            // where pdrive put it (else the next cycle would see a move by the user, which
            // beats the deletion).
            let Some(parent) = self.row_of(parking.parent) else {
                return false;
            };
            let place = RowPlace {
                parent,
                name: parking.name.clone(),
            };
            if !self.row_slot_free(ix, &place) {
                return false;
            }
            Completion::Records(place)
        } else if self.layout(side.other()).place(ix) == target.as_ref() {
            match self.row_of(parking.parent) {
                Some(parent) => Completion::Records(RowPlace {
                    parent,
                    name: parking.name.clone(),
                }),
                None => Completion::RecordsNothing,
            }
        } else {
            Completion::RecordsNothing
        };
        let id = ActionId(self.actions.len());
        let mut depends_on = self.chain(side, current.parent);
        depends_on.extend(self.chain(side, parking.parent));
        depends_on.extend(self.ops_of.get(&ix).cloned().unwrap_or_default());
        let action = match side {
            Side::Local => {
                let (Some(from), Some(to), Some(node), Some(expected)) = (
                    self.local.path(ix),
                    self.local.path_of(&parking),
                    self.planner.synced_node(ix),
                    self.planner.local_expectation(ix),
                ) else {
                    return false;
                };
                Action::MoveLocal {
                    node: node.id,
                    from,
                    to,
                    expected,
                    completes: completes.clone(),
                }
            }
            Side::Remote => {
                let (Some(from), Some(to), Some(node), Some(remote_node)) = (
                    self.remote_place_ref(&current),
                    self.remote_place_ref(&parking),
                    self.planner.synced_node(ix),
                    self.planner.node(ix),
                ) else {
                    return false;
                };
                Action::MoveRemote {
                    node: node.id,
                    link: remote_node.link.clone(),
                    from,
                    to,
                    completes: completes.clone(),
                }
            }
        };
        self.emit(id, action, depends_on, ix);
        self.apply_move(side, ix, &current, parking, id);
        if let Completion::Records(place) = completes {
            self.record_row(ix, place, id);
        }
        true
    }

    fn emit(&mut self, id: ActionId, action: Action, mut depends_on: Vec<ActionId>, ix: Ix) {
        // A row may only take a place the action that freed it did free: if that one fails,
        // the place is still held (`UNIQUE(parent, name)`).
        let recorded = match &action {
            Action::Adopt { record, .. } => Some(&record.place),
            Action::MoveLocal {
                completes: Completion::Records(place),
                ..
            }
            | Action::MoveRemote {
                completes: Completion::Records(place),
                ..
            }
            | Action::Upload { place, .. }
            | Action::Download { place, .. }
            | Action::CreateLocalFolder { place, .. }
            | Action::CreateRemoteFolder { place, .. } => Some(place),
            Action::Forget { .. }
            | Action::UploadRevision { .. }
            | Action::DownloadRevision { .. }
            | Action::MoveLocal { .. }
            | Action::MoveRemote { .. }
            | Action::TrashLocal { .. }
            | Action::TrashRemote { .. }
            | Action::RenameLocalToConflictCopy { .. }
            | Action::ReportUnsyncable { .. } => None,
        };
        depends_on.extend(
            recorded
                .and_then(|place| self.row_vacated.get(place))
                .copied(),
        );
        // Nor hang under rows this plan places elsewhere (the parent's, or any above it) before
        // that is done: if one fails, the rows could form a cycle (a folder put under its former
        // child).
        if let Some(RowPlace {
            parent: SyncedParentRef::Node(parent),
            ..
        }) = recorded
            && let Some(position) = self.planner.synced.position(*parent)
        {
            let mut current = Ix(position);
            for _ in 0..=self.row_places.len() {
                depends_on.extend(self.row_written.get(&current).copied());
                current = match self.row_places.get(&current).map(|place| &place.parent) {
                    Some(SyncedParentRef::Node(id)) => match self.planner.synced.position(*id) {
                        Some(position) => Ix(position),
                        None => break,
                    },
                    Some(SyncedParentRef::CreatedBy(action)) => {
                        depends_on.push(*action);
                        break;
                    }
                    _ => break,
                };
            }
        }
        depends_on.sort();
        depends_on.dedup();
        depends_on.retain(|&dependency| dependency != id);
        self.actions.push(PlannedAction {
            id,
            action,
            depends_on,
        });
        self.ops_of.entry(ix).or_default().push(id);
    }

    fn apply_move(&mut self, side: Side, ix: Ix, from: &Place, to: Place, id: ActionId) {
        let ancestors = self.layout(side).ancestors(from.parent);
        for ancestor in ancestors {
            self.moved_out.entry((side, ancestor)).or_default().push(id);
        }
        let layout = self.layout_mut(side);
        layout.remove(ix);
        layout.insert(ix, to);
        self.vacated.insert((side, from.clone()), id);
        self.last_structural.insert((side, ix), id);
    }

    fn done_with(&mut self, op: Op) {
        if let Some(count) = self.pending.get_mut(&op.item) {
            *count = count.saturating_sub(1);
        }
        let side = match op.kind {
            OpKind::MoveLocal | OpKind::ConflictRename => Side::Local,
            OpKind::MoveRemote => Side::Remote,
            OpKind::Adopt
            | OpKind::Forget
            | OpKind::CreateLocal
            | OpKind::CreateRemote
            | OpKind::DownloadRevision
            | OpKind::UploadRevision
            | OpKind::TrashLocal
            | OpKind::TrashRemote => return,
        };
        if let Some(moves) = self.pending_moves.get_mut(&side) {
            moves.remove(&op.item);
        }
    }

    /// Whether the row of `child`, where this plan has put it so far, still hangs below the
    /// row of `ancestor`: one parked or moved out already no longer holds it back (its later
    /// moves may need the name `ancestor` frees).
    fn row_hangs_under(&self, child: Ix, ancestor: Ix) -> bool {
        let mut current = child;
        for _ in 0..=self.row_places.len() {
            let parent = match self.row_places.get(&current).map(|place| &place.parent) {
                None | Some(SyncedParentRef::Root) => return false,
                Some(SyncedParentRef::Node(id)) => match self.planner.synced.position(*id) {
                    Some(position) => Ix(position),
                    None => return false,
                },
                Some(SyncedParentRef::CreatedBy(action)) => {
                    let created = SyncedParentRef::CreatedBy(*action);
                    match self.rows.iter().find(|(_, row)| **row == created) {
                        Some((&ix, _)) => ix,
                        None => return false,
                    }
                }
            };
            if parent == ancestor {
                return true;
            }
            current = parent;
        }
        // A cycle among the planned rows: keep waiting rather than guess.
        true
    }

    /// Synced descendants (in the synced tree) whose own actions must come first: they leave
    /// the row of `ix`, or are forgotten before it.
    fn rehomed_descendants(&self, ix: Ix, forgets: &HashSet<Ix>) -> Vec<Ix> {
        let planner = &self.planner;
        let Origin::Synced(position) = planner.item(ix).map_or(Origin::Merged, |item| item.origin)
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut stack: Vec<usize> = planner
            .synced_children
            .get(&position)
            .cloned()
            .unwrap_or_default();
        while let Some(child) = stack.pop() {
            if !forgets.contains(&Ix(child)) {
                found.push(Ix(child));
            }
            stack.extend(
                planner
                    .synced_children
                    .get(&child)
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        found
    }
}

/// Why an operation cannot be emitted yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Blocked {
    /// The name it needs is held.
    NameHeld,
    /// Anything else (a parent not there yet, something still to leave a folder).
    Waiting,
}

impl Scheduler<'_> {
    /// Emits `op` if it can run now (and updates the simulated sides), or says why not.
    fn attempt(&mut self, op: Op) -> Result<(), Blocked> {
        let ix = op.item;
        let id = ActionId(self.actions.len());
        let previous = self.ops_of.get(&ix).cloned().unwrap_or_default();
        match op.kind {
            OpKind::Adopt => {
                let Some(mut record) = self.adoption(ix) else {
                    if self.adoption_waits_for_parent(ix) {
                        return Err(Blocked::Waiting);
                    }
                    // The row is up to date: nothing to write.
                    self.done_with(op);
                    return Ok(());
                };
                record.place = self
                    .free_row_place(ix, record.place)
                    .ok_or(Blocked::Waiting)?;
                if Some(&record) == self.current_record(ix).as_ref() {
                    // Its place is held: the row stays parked where it is.
                    self.done_with(op);
                    return Ok(());
                }
                let row = self.row_ref(ix);
                let mut depends_on = previous;
                depends_on
                    .extend(self.row_dependency(self.planner.target(ix).and_then(|t| t.parent)));
                if let SyncedParentRef::CreatedBy(parent) = &record.place.parent {
                    depends_on.push(*parent);
                }
                let place = record.place.clone();
                self.emit(id, Action::Adopt { row, record }, depends_on, ix);
                if row == RowRef::New {
                    self.rows.insert(ix, SyncedParentRef::CreatedBy(id));
                }
                self.record_row(ix, place, id);
            }
            OpKind::Forget => {
                let node = self.planner.synced_node(ix).ok_or(Blocked::Waiting)?;
                let waits = self.rehomed_descendants(ix, &HashSet::new());
                // Every row below must have left it (or go with it): one left hanging, with
                // nothing planned to move it, would lose its parent. Better stalled (and
                // reported) than an invalid `synced`.
                if waits.iter().any(|&child| self.row_hangs_under(child, ix)) {
                    return Err(Blocked::Waiting);
                }
                let mut depends_on = previous;
                for child in waits {
                    depends_on.extend(self.ops_of.get(&child).cloned().unwrap_or_default());
                }
                self.emit(id, Action::Forget { node: node.id }, depends_on, ix);
                self.release_row(ix, id);
            }
            OpKind::MoveLocal | OpKind::ConflictRename | OpKind::MoveRemote => {
                let side = if op.kind == OpKind::MoveRemote {
                    Side::Remote
                } else {
                    Side::Local
                };
                let target = self.planner.target(ix).cloned().ok_or(Blocked::Waiting)?;
                let current = self
                    .layout(side)
                    .place(ix)
                    .cloned()
                    .ok_or(Blocked::Waiting)?;
                let layout = self.layout(side);
                if !layout.contains_parent(target.parent)
                    || target
                        .parent
                        .is_some_and(|parent| layout.is_within(parent, ix))
                {
                    return Err(Blocked::Waiting);
                }
                if layout
                    .slots
                    .get(&target)
                    .is_some_and(|&holder| holder != ix)
                {
                    return Err(Blocked::NameHeld);
                }
                let completes = if self.layout(side.other()).place(ix) == Some(&target) {
                    let place = RowPlace {
                        parent: self.row_of(target.parent).ok_or(Blocked::Waiting)?,
                        name: target.name.clone(),
                    };
                    Completion::Records(self.free_row_place(ix, place).ok_or(Blocked::Waiting)?)
                } else {
                    Completion::RecordsNothing
                };
                let mut depends_on = previous;
                depends_on.extend(self.chain(side, current.parent));
                depends_on.extend(self.chain(side, target.parent));
                depends_on.extend(self.vacated.get(&(side, target.clone())).copied());
                if let Completion::Records(place) = &completes
                    && let SyncedParentRef::CreatedBy(parent) = place.parent
                {
                    depends_on.push(parent);
                }
                let action = match op.kind {
                    OpKind::MoveRemote => {
                        let node = self.planner.synced_node(ix).ok_or(Blocked::Waiting)?;
                        let link = self.planner.node(ix).ok_or(Blocked::Waiting)?.link.clone();
                        Action::MoveRemote {
                            node: node.id,
                            link,
                            from: self.remote_place_ref(&current).ok_or(Blocked::Waiting)?,
                            to: self.remote_place_ref(&target).ok_or(Blocked::Waiting)?,
                            completes: completes.clone(),
                        }
                    }
                    OpKind::MoveLocal => Action::MoveLocal {
                        node: self.planner.synced_node(ix).ok_or(Blocked::Waiting)?.id,
                        from: self.local.path(ix).ok_or(Blocked::Waiting)?,
                        to: self.local.path_of(&target).ok_or(Blocked::Waiting)?,
                        expected: self.planner.local_expectation(ix).ok_or(Blocked::Waiting)?,
                        completes: completes.clone(),
                    },
                    OpKind::Adopt
                    | OpKind::Forget
                    | OpKind::ConflictRename
                    | OpKind::CreateLocal
                    | OpKind::CreateRemote
                    | OpKind::DownloadRevision
                    | OpKind::UploadRevision
                    | OpKind::TrashLocal
                    | OpKind::TrashRemote => Action::RenameLocalToConflictCopy {
                        from: self.local.path(ix).ok_or(Blocked::Waiting)?,
                        to: self.local.path_of(&target).ok_or(Blocked::Waiting)?,
                        expected: self.planner.local_expectation(ix).ok_or(Blocked::Waiting)?,
                        sets_aside: match self.planner.item(ix).map(|item| item.origin) {
                            Some(Origin::ConflictCopy(original)) => {
                                self.planner.synced_node(original).map(|node| node.id)
                            }
                            _ => None,
                        },
                    },
                };
                self.emit(id, action, depends_on, ix);
                self.apply_move(side, ix, &current, target, id);
                if let Completion::Records(place) = completes {
                    self.record_row(ix, place, id);
                }
            }
            OpKind::CreateLocal | OpKind::CreateRemote => {
                let side = if op.kind == OpKind::CreateLocal {
                    Side::Local
                } else {
                    Side::Remote
                };
                let target = self.planner.target(ix).cloned().ok_or(Blocked::Waiting)?;
                let layout = self.layout(side);
                if !layout.contains_parent(target.parent) {
                    return Err(Blocked::Waiting);
                }
                if layout.slots.contains_key(&target) {
                    return Err(Blocked::NameHeld);
                }
                if self.layout(side.other()).place(ix) != Some(&target) {
                    return Err(Blocked::Waiting);
                }
                let place = RowPlace {
                    parent: self.row_of(target.parent).ok_or(Blocked::Waiting)?,
                    name: target.name.clone(),
                };
                // A stale row may still hold this place (a node moving away later in the plan,
                // after this creation): the new row waits under a hidden name, adopted later.
                let place = self.free_row_place(ix, place).ok_or(Blocked::Waiting)?;
                let row = self.row_ref(ix);
                let mut depends_on = previous;
                depends_on.extend(self.chain(side, target.parent));
                depends_on.extend(self.vacated.get(&(side, target.clone())).copied());
                depends_on.extend(self.chain(side.other(), target.parent));
                depends_on.extend(self.last_structural.get(&(side.other(), ix)).copied());
                depends_on.extend(self.row_dependency(target.parent));
                let folder = self.planner.item(ix).map(|item| item.kind) == Some(ItemKind::Folder);
                let place_record = place.clone();
                let action = match (side, folder) {
                    (Side::Local, true) => Action::CreateLocalFolder {
                        row,
                        link: self.planner.node(ix).ok_or(Blocked::Waiting)?.link.clone(),
                        destination: self.local.path_of(&target).ok_or(Blocked::Waiting)?,
                        place,
                        vacates: self.planner.vacated_by(ix, side),
                    },
                    (Side::Local, false) => Action::Download {
                        row,
                        link: self.planner.node(ix).ok_or(Blocked::Waiting)?.link.clone(),
                        revision: self
                            .planner
                            .remote_file(ix)
                            .ok_or(Blocked::Waiting)?
                            .revision
                            .clone(),
                        destination: self.local.path_of(&target).ok_or(Blocked::Waiting)?,
                        place,
                    },
                    (Side::Remote, true) => Action::CreateRemoteFolder {
                        row,
                        source: self.local.path(ix).ok_or(Blocked::Waiting)?,
                        identity: self.planner.entry(ix).ok_or(Blocked::Waiting)?.identity,
                        destination: self.remote_place_ref(&target).ok_or(Blocked::Waiting)?,
                        place,
                        vacates: self.planner.vacated_by(ix, side),
                    },
                    (Side::Remote, false) => Action::Upload {
                        row,
                        source: self.local.path(ix).ok_or(Blocked::Waiting)?,
                        expected: self.planner.local_file_state(ix).ok_or(Blocked::Waiting)?,
                        destination: self.remote_place_ref(&target).ok_or(Blocked::Waiting)?,
                        place,
                    },
                };
                self.emit(id, action, depends_on, ix);
                self.layout_mut(side).insert(ix, target);
                self.last_structural.insert((side, ix), id);
                if side == Side::Remote {
                    self.remote_handles
                        .insert(ix, RemoteFolderRef::CreatedBy(id));
                }
                if row == RowRef::New {
                    self.rows.insert(ix, SyncedParentRef::CreatedBy(id));
                }
                self.record_row(ix, place_record, id);
            }
            OpKind::DownloadRevision | OpKind::UploadRevision => {
                // After the node's own moves, even when one of them waits for a name freed later
                // in the plan: a downloaded revision is a new local file, and a move emitted
                // after it would expect the old one.
                if self
                    .pending_moves
                    .values()
                    .any(|moving| moving.contains(&ix))
                {
                    return Err(Blocked::Waiting);
                }
                let node = self.planner.synced_node(ix).ok_or(Blocked::Waiting)?;
                let link = self.planner.node(ix).ok_or(Blocked::Waiting)?.link.clone();
                let path = self.local.path(ix).ok_or(Blocked::Waiting)?;
                let expected = self.planner.local_file_state(ix).ok_or(Blocked::Waiting)?;
                let revision = self
                    .planner
                    .remote_file(ix)
                    .ok_or(Blocked::Waiting)?
                    .revision
                    .clone();
                let mut depends_on = previous;
                depends_on.extend(self.chain(
                    Side::Local,
                    self.local.place(ix).and_then(|place| place.parent),
                ));
                let action = if op.kind == OpKind::DownloadRevision {
                    Action::DownloadRevision {
                        node: node.id,
                        link,
                        revision,
                        destination: path,
                        expected,
                    }
                } else {
                    Action::UploadRevision {
                        node: node.id,
                        source: path,
                        expected,
                        link,
                        expected_revision: revision,
                    }
                };
                self.emit(id, action, depends_on, ix);
            }
            OpKind::TrashLocal | OpKind::TrashRemote => {
                let side = if op.kind == OpKind::TrashLocal {
                    Side::Local
                } else {
                    Side::Remote
                };
                let place = self
                    .layout(side)
                    .place(ix)
                    .cloned()
                    .ok_or(Blocked::Waiting)?;
                let moving_out = self.pending_moves.get(&side).is_some_and(|moves| {
                    moves
                        .iter()
                        .any(|&moving| moving != ix && self.layout(side).is_within(moving, ix))
                });
                if moving_out {
                    return Err(Blocked::Waiting);
                }
                let forgets_items = self.forgotten_with(ix, side);
                let waits = self.rehomed_descendants(ix, &forgets_items);
                // Every row below must have left it (or go with it): one left hanging, with
                // nothing planned to move it, would lose its parent. Better stalled (and
                // reported) than an invalid `synced`.
                if waits.iter().any(|&child| self.row_hangs_under(child, ix)) {
                    return Err(Blocked::Waiting);
                }
                let node = self.planner.synced_node(ix).ok_or(Blocked::Waiting)?;
                let mut forgets: Vec<SyncedId> = forgets_items
                    .iter()
                    .filter_map(|&gone| self.planner.synced_node(gone).map(|node| node.id))
                    .collect();
                forgets.sort();
                let mut depends_on = previous;
                depends_on.extend(self.chain(side, place.parent));
                depends_on.extend(self.moved_out.get(&(side, ix)).cloned().unwrap_or_default());
                for child in waits {
                    depends_on.extend(self.ops_of.get(&child).cloned().unwrap_or_default());
                }
                let action = match side {
                    Side::Local => Action::TrashLocal {
                        node: node.id,
                        path: self.local.path(ix).ok_or(Blocked::Waiting)?,
                        expected: self.planner.local_expectation(ix).ok_or(Blocked::Waiting)?,
                        forgets,
                    },
                    Side::Remote => Action::TrashRemote {
                        node: node.id,
                        link: self.planner.node(ix).ok_or(Blocked::Waiting)?.link.clone(),
                        expected: self.remote_place_ref(&place).ok_or(Blocked::Waiting)?,
                        expected_revision: self
                            .planner
                            .remote_file(ix)
                            .map(|file| file.revision.clone()),
                        forgets,
                    },
                };
                self.emit(id, action, depends_on, ix);
                for gone in forgets_items {
                    self.release_row(gone, id);
                }
                self.layout_mut(side).remove_subtree(ix);
                self.vacated.insert((side, place), id);
                self.last_structural.insert((side, ix), id);
            }
        }
        self.done_with(op);
        Ok(())
    }

    fn row_ref(&self, ix: Ix) -> RowRef {
        match self.planner.synced_node(ix) {
            Some(node) => RowRef::Existing(node.id),
            None => RowRef::New,
        }
    }

    /// The gone items below (and including) `ix` on `side`: their rows go with its trash.
    fn forgotten_with(&self, ix: Ix, side: Side) -> HashSet<Ix> {
        let mut found = HashSet::new();
        let mut stack = vec![ix];
        while let Some(current) = stack.pop() {
            if !matches!(self.planner.fate(current), Some(Fate::Gone { .. })) {
                continue;
            }
            found.insert(current);
            stack.extend(
                self.layout(side)
                    .children
                    .get(&Some(current))
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        found
    }

    fn finish(self) -> Plan {
        let Self {
            planner,
            mut actions,
            stalled,
            hash_requests,
            ..
        } = self;
        let mut reports = planner.reports.clone();
        for report in planner
            .settle_reports
            .iter()
            .chain(&planner.collision_reports)
        {
            push_unique(&mut reports, report.clone());
        }
        for ix in stalled {
            let subject = planner
                .synced_subject(ix)
                .or_else(|| planner.local_subject(ix))
                .or_else(|| planner.remote_subject(ix));
            if let Some(subject) = subject {
                push_unique(&mut reports, (subject, UnsyncableReason::Stalled));
            }
        }
        for (subject, reason) in reports {
            actions.push(PlannedAction {
                id: ActionId(actions.len()),
                action: Action::ReportUnsyncable { subject, reason },
                depends_on: Vec::new(),
            });
        }
        Plan {
            actions,
            hash_requests,
        }
    }
}

fn synced_parent_ref(parent: SyncedParent) -> SyncedParentRef {
    match parent {
        SyncedParent::Root => SyncedParentRef::Root,
        SyncedParent::Node(id) => SyncedParentRef::Node(id),
    }
}
