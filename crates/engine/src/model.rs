//! The engine's vocabulary: names, identities, and the three states it reconciles
//! (`DEVELOPER_GUIDE` § Three states): the last synced state, the local observation and the remote
//! mirror.
//!
//! Every input is validated once, by its constructor, so that `reconcile` can rely on a few
//! structural facts (parents exist and come first, names are unique per folder) and never fail.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

/// Linux (`NAME_MAX`) and the engine's own limit for a name on either side.
pub const MAX_NAME_BYTES: usize = 255;

/// The folder at the root of the local tree where pdrive keeps its marker and temporary files
/// never scanned locally, so never applicable from the remote side.
pub const RESERVED_ROOT_NAME: &str = ".pdrive";

/// A name both sides can hold: valid UTF-8 (Proton's names are UTF-8), between 1 and 255 bytes,
/// neither `.` nor `..`, without `/` nor NUL. Compared byte for byte: Linux and Proton's name hash
/// are case-sensitive and do not normalize Unicode (NFC and NFD are two names; the community
/// client's bug B36).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeName(String);

/// What keeps a name from being a [`NodeName`]: also what the engine reports of a remote name
/// Linux cannot hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameDefect {
    Empty,
    TooLong,
    DotOrDotDot,
    ContainsSlash,
    ContainsNul,
}

impl fmt::Display for NameDefect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "the name is empty",
            Self::TooLong => "the name is longer than 255 bytes",
            Self::DotOrDotDot => "the name is `.` or `..`",
            Self::ContainsSlash => "the name contains `/`",
            Self::ContainsNul => "the name contains a NUL character",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InvalidName(pub NameDefect);

impl fmt::Display for InvalidName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for InvalidName {}

impl NodeName {
    pub fn new(name: String) -> Result<Self, InvalidName> {
        let defect = if name.is_empty() {
            NameDefect::Empty
        } else if name.len() > MAX_NAME_BYTES {
            NameDefect::TooLong
        } else if name == "." || name == ".." {
            NameDefect::DotOrDotDot
        } else if name.contains('/') {
            NameDefect::ContainsSlash
        } else if name.contains('\0') {
            NameDefect::ContainsNul
        } else {
            return Ok(Self(name));
        };
        Err(InvalidName(defect))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl fmt::Debug for NodeName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}", self.0)
    }
}

/// A path below the local root, as the plan's local actions name their targets. Never empty: the
/// root itself is never the object of an action.
///
/// Ordered component by component: a folder sorts right before everything below it, so that its
/// descendants in an ordered set are the paths that follow it and start with it.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalPath(Vec<NodeName>);

impl LocalPath {
    /// `None` for an empty list of components.
    #[must_use]
    pub fn new(components: Vec<NodeName>) -> Option<Self> {
        if components.is_empty() {
            None
        } else {
            Some(Self(components))
        }
    }

    #[must_use]
    pub fn components(&self) -> &[NodeName] {
        &self.0
    }
}

impl fmt::Display for LocalPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for component in &self.0 {
            write!(formatter, "{separator}{component}")?;
            separator = "/";
        }
        Ok(())
    }
}

impl fmt::Debug for LocalPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "LocalPath({self})")
    }
}

/// What identifies a local file or folder across renames, moves and runs: its inode number
/// (`st_ino`). Everything pdrive syncs is on the root's file system (the observer leaves every
/// other one out), where the inode alone tells nodes apart.
///
/// The device number (`st_dev`) is not part of it: it is not stable across boots
/// (a btrfs subvolume, a device-mapper volume, a USB disk can come back under another number), and
/// an identity that held it would make the root and every synced node look replaced after a
/// reboot. The observer still compares devices within a run, to keep to the root's file system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalInode(pub u64);

/// The key of a row of the `synced` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SyncedId(pub u64);

/// A remote node (file or folder). Opaque: the remote adapter validated it.
///
/// Shared rather than owned: Proton's identifiers are 88 characters, and a run holds each one in
/// the synced state, the mirror, the observation and the plan; a copy is a reference count, not
/// 120 bytes of heap (matters on a tree of 100 000 files).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkId(pub Arc<str>);

/// A revision of a remote file. Shared, like [`LinkId`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RevisionId(pub Arc<str>);

/// A remote volume (for the root guard).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VolumeId(pub String);

/// SHA-1 of a file's plaintext: what Proton's extended attributes carry, and what pdrive computes
/// on every byte it reads or writes. The only content identity the engine trusts.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha1Digest(pub [u8; 20]);

impl fmt::Debug for Sha1Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Sha1Digest(")?;
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        formatter.write_str(")")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileSize(pub u64);

/// A local modification time at the nanosecond: two edits in the same second with the same size
/// are two edits (the community client's bug B25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModificationTime {
    seconds: i64,
    nanoseconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidModificationTime;

impl fmt::Display for InvalidModificationTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("nanoseconds must be below one billion")
    }
}

impl std::error::Error for InvalidModificationTime {}

impl ModificationTime {
    pub fn new(seconds: i64, nanoseconds: u32) -> Result<Self, InvalidModificationTime> {
        if nanoseconds < 1_000_000_000 {
            Ok(Self {
                seconds,
                nanoseconds,
            })
        } else {
            Err(InvalidModificationTime)
        }
    }

    #[must_use]
    pub fn seconds(self) -> i64 {
        self.seconds
    }

    #[must_use]
    pub fn nanoseconds(self) -> u32 {
        self.nanoseconds
    }
}

/// The fast signature of a local file. Equal to the synced one: unchanged, without hashing.
/// Different: the content *may* have changed, and only its SHA-1 says (a `touch` is no edit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentSignature {
    pub size: FileSize,
    pub modified: ModificationTime,
}

/// What a local file was, as an action expects to find it again before acting
/// (`DEVELOPER_GUIDE` § Executing an action safely).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalFileState {
    pub identity: LocalInode,
    pub signature: ContentSignature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    File,
    Folder,
}

// ---------------------------------------------------------------------------------------------
// Synced state
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SyncedParent {
    Root,
    Node(SyncedId),
}

/// The local side of a synced file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFileBinding {
    /// The local file that held the synced content, as it was then.
    Bound(LocalFileState),
    /// The place is vacant by pdrive's doing, which is never a deletion by the user (the
    /// community client's bug B19): pdrive renamed the local version away as a conflict copy, or
    /// it is putting back a folder this file was in. The remote version is fetched again.
    SetAside,
}

/// The local side of a synced folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFolderBinding {
    /// The local folder that was synced.
    Bound(LocalInode),
    /// Deleted locally, and being put back by pdrive (the remote side moved it, or it was in
    /// such a folder): its absence is pdrive's doing, never a deletion. Only a
    /// folder in this state is recognized by its place alone, as the one pdrive created there.
    Vacant,
}

/// The remote side of a synced node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteBinding {
    /// The row's link is the node (or was: its delta says what became of it).
    Bound,
    /// The link was deleted remotely, and pdrive is putting the node back there (the local side
    /// moved it, or it was in such a folder): its absence is pdrive's doing, never a deletion
    /// Only a remote folder at the local place of a row in this state is
    /// recognized by its place alone, as the one pdrive created there.
    Vacant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFile {
    pub local: LocalFileBinding,
    pub sha1: Sha1Digest,
    pub revision: RevisionId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncedKind {
    Folder { local: LocalFolderBinding },
    File(SyncedFile),
}

/// One row of `synced`: what both sides had in common the last time this node was synced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedNode {
    pub id: SyncedId,
    pub parent: SyncedParent,
    pub name: NodeName,
    pub remote: LinkId,
    pub remote_binding: RemoteBinding,
    pub kind: SyncedKind,
}

impl SyncedNode {
    #[must_use]
    pub fn node_kind(&self) -> NodeKind {
        match self.kind {
            SyncedKind::Folder { .. } => NodeKind::Folder,
            SyncedKind::File(_) => NodeKind::File,
        }
    }

    #[must_use]
    pub fn local_identity(&self) -> Option<LocalInode> {
        match &self.kind {
            SyncedKind::Folder {
                local: LocalFolderBinding::Bound(identity),
            } => Some(*identity),
            SyncedKind::File(SyncedFile {
                local: LocalFileBinding::Bound(state),
                ..
            }) => Some(state.identity),
            SyncedKind::Folder {
                local: LocalFolderBinding::Vacant,
            }
            | SyncedKind::File(SyncedFile {
                local: LocalFileBinding::SetAside,
                ..
            }) => None,
        }
    }
}

/// The synced state, parents before children.
#[derive(Debug, Clone, Default)]
pub struct SyncedTree {
    nodes: Vec<SyncedNode>,
    positions: HashMap<SyncedId, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidSyncedTree {
    DuplicateId(SyncedId),
    MissingParent(SyncedId),
    ParentNotFolder(SyncedId),
    /// Some rows never reach the root (a cycle of parents).
    Cycle(SyncedId),
    DuplicateName(SyncedId),
    DuplicateLocalIdentity(SyncedId),
    DuplicateLink(SyncedId),
}

impl fmt::Display for InvalidSyncedTree {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(formatter, "synced row {} appears twice", id.0),
            Self::MissingParent(id) => {
                write!(formatter, "the parent of synced row {} is missing", id.0)
            }
            Self::ParentNotFolder(id) => {
                write!(
                    formatter,
                    "the parent of synced row {} is not a folder",
                    id.0
                )
            }
            Self::Cycle(id) => write!(formatter, "synced row {} never reaches the root", id.0),
            Self::DuplicateName(id) => {
                write!(formatter, "synced row {} has the name of a sibling", id.0)
            }
            Self::DuplicateLocalIdentity(id) => {
                write!(formatter, "synced row {} shares its local identity", id.0)
            }
            Self::DuplicateLink(id) => write!(formatter, "synced row {} shares its link", id.0),
        }
    }
}

impl std::error::Error for InvalidSyncedTree {}

impl SyncedTree {
    /// Accepts the rows in any order; keeps them parents first.
    pub fn new(rows: Vec<SyncedNode>) -> Result<Self, InvalidSyncedTree> {
        let mut by_id: HashMap<SyncedId, usize> = HashMap::with_capacity(rows.len());
        for (position, row) in rows.iter().enumerate() {
            if by_id.insert(row.id, position).is_some() {
                return Err(InvalidSyncedTree::DuplicateId(row.id));
            }
        }
        let mut folder_identities = HashSet::new();
        let mut file_identities = HashSet::new();
        let mut links = HashSet::new();
        let mut names = HashSet::new();
        let mut children: HashMap<SyncedParent, Vec<usize>> = HashMap::new();
        for (position, row) in rows.iter().enumerate() {
            if let SyncedParent::Node(parent) = row.parent {
                let parent_row = by_id
                    .get(&parent)
                    .and_then(|&index| rows.get(index))
                    .ok_or(InvalidSyncedTree::MissingParent(row.id))?;
                if parent_row.node_kind() != NodeKind::Folder {
                    return Err(InvalidSyncedTree::ParentNotFolder(row.id));
                }
            }
            if !names.insert((row.parent, &row.name)) {
                return Err(InvalidSyncedTree::DuplicateName(row.id));
            }
            // Files may share an inode: the links of a hard-linked file are synced by path, one
            // row each (DEVELOPER_GUIDE § Pairing and identity). A folder has a single path.
            if let Some(identity) = row.local_identity() {
                let shared = match row.node_kind() {
                    NodeKind::Folder => {
                        !folder_identities.insert(identity) || file_identities.contains(&identity)
                    }
                    NodeKind::File => {
                        file_identities.insert(identity);
                        folder_identities.contains(&identity)
                    }
                };
                if shared {
                    return Err(InvalidSyncedTree::DuplicateLocalIdentity(row.id));
                }
            }
            if !links.insert(row.remote.clone()) {
                return Err(InvalidSyncedTree::DuplicateLink(row.id));
            }
            children.entry(row.parent).or_default().push(position);
        }
        // Depth-first from the root, each folder's children placed when it is visited (so parents
        // come first): whatever is not reached hangs on a cycle.
        let mut order: Vec<usize> = Vec::with_capacity(rows.len());
        let mut frontier = vec![SyncedParent::Root];
        while let Some(parent) = frontier.pop() {
            for &child in children.get(&parent).map_or(&[][..], Vec::as_slice) {
                order.push(child);
                if let Some(row) = rows.get(child) {
                    frontier.push(SyncedParent::Node(row.id));
                }
            }
        }
        // Each row is reached at most once (it has a single parent): fewer means some are not.
        if order.len() != rows.len() {
            let reached: HashSet<usize> = order.iter().copied().collect();
            if let Some(stranded) = rows
                .iter()
                .enumerate()
                .find(|(position, _)| !reached.contains(position))
                .map(|(_, row)| row.id)
            {
                return Err(InvalidSyncedTree::Cycle(stranded));
            }
        }
        let mut slots: Vec<Option<SyncedNode>> = rows.into_iter().map(Some).collect();
        let nodes: Vec<SyncedNode> = order
            .into_iter()
            .filter_map(|position| slots.get_mut(position).and_then(Option::take))
            .collect();
        let positions = nodes
            .iter()
            .enumerate()
            .map(|(position, node)| (node.id, position))
            .collect();
        Ok(Self { nodes, positions })
    }

    /// Parents before children.
    #[must_use]
    pub fn nodes(&self) -> &[SyncedNode] {
        &self.nodes
    }

    /// The rows, parents before children, without the index.
    #[must_use]
    pub fn into_nodes(self) -> Vec<SyncedNode> {
        self.nodes
    }

    #[must_use]
    pub fn get(&self, id: SyncedId) -> Option<&SyncedNode> {
        self.positions
            .get(&id)
            .and_then(|&position| self.nodes.get(position))
    }

    pub(crate) fn position(&self, id: SyncedId) -> Option<usize> {
        self.positions.get(&id).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

// ---------------------------------------------------------------------------------------------
// Local observation
// ---------------------------------------------------------------------------------------------

/// Whether a folder's listing is entirely known. `Unknown` freezes what is below it: nothing
/// there is deleted, nothing is deduced from an absence (the community client's bugs B55, B196).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Completeness {
    Complete,
    Unknown(UnknownReason),
}

/// Why a listing is unknown, as the observer saw it (an I/O error, a listing not yet done).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownReason(pub String);

/// Index of an entry in its [`LocalObservation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalEntryId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalName {
    Valid(NodeName),
    /// A Linux name that is not UTF-8: Proton cannot hold it.
    NotUtf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardLinks {
    Single,
    /// `nlink > 1`: the inode is not a node's identity, its path is (`DEVELOPER_GUIDE` § Pairing
    /// and identity).
    Multiple,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub signature: ContentSignature,
    pub links: HardLinks,
    /// Hashed by the observer only when needed (the signature differs from the synced one, or
    /// the plan asked for it).
    pub sha1: Option<Sha1Digest>,
}

/// Never followed, never synced, reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsupportedKind {
    Symlink,
    Fifo,
    Socket,
    Device,
    /// A mount point: another file system than the root's.
    OtherFileSystem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEntryKind {
    Folder(Completeness),
    File(LocalFile),
    Unsupported(UnsupportedKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEntry {
    /// `None`: directly under the local root.
    pub parent: Option<LocalEntryId>,
    pub name: LocalName,
    /// For an entry of [`UnsupportedKind::OtherFileSystem`], an inode of that other file
    /// system: it names nothing among the synced nodes, and is never paired nor compared.
    pub identity: LocalInode,
    pub kind: LocalEntryKind,
}

/// The scanned local tree. The root itself is not an entry: the observer fails when the root
/// cannot be read, so it is always complete here.
#[derive(Debug, Clone, Default)]
pub struct LocalObservation {
    entries: Vec<LocalEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidLocalObservation {
    /// Parents must come before their children (a scan in preorder does).
    ParentNotBefore(LocalEntryId),
    ParentNotFolder(LocalEntryId),
    DuplicateName(LocalEntryId),
    /// Only hard-linked files share an inode.
    DuplicateIdentity(LocalEntryId),
    /// `.pdrive` at the root belongs to pdrive and is never observed.
    ReservedName(LocalEntryId),
}

impl fmt::Display for InvalidLocalObservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParentNotBefore(id) => {
                write!(formatter, "local entry {} comes before its parent", id.0)
            }
            Self::ParentNotFolder(id) => {
                write!(
                    formatter,
                    "the parent of local entry {} is not a folder",
                    id.0
                )
            }
            Self::DuplicateName(id) => {
                write!(formatter, "local entry {} has the name of a sibling", id.0)
            }
            Self::DuplicateIdentity(id) => {
                write!(formatter, "local entry {} shares its inode", id.0)
            }
            Self::ReservedName(id) => write!(formatter, "local entry {} is `.pdrive`", id.0),
        }
    }
}

impl std::error::Error for InvalidLocalObservation {}

impl LocalObservation {
    pub fn new(entries: Vec<LocalEntry>) -> Result<Self, InvalidLocalObservation> {
        let mut names = HashSet::new();
        let mut identities: HashMap<LocalInode, HardLinks> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let id = LocalEntryId(index);
            if let Some(parent) = entry.parent {
                if parent.0 >= index {
                    return Err(InvalidLocalObservation::ParentNotBefore(id));
                }
                if !matches!(
                    entries.get(parent.0).map(|parent| &parent.kind),
                    Some(LocalEntryKind::Folder(_))
                ) {
                    return Err(InvalidLocalObservation::ParentNotFolder(id));
                }
            }
            if let LocalName::Valid(name) = &entry.name {
                if entry.parent.is_none() && name.as_str() == RESERVED_ROOT_NAME {
                    return Err(InvalidLocalObservation::ReservedName(id));
                }
                if !names.insert((entry.parent, name.clone())) {
                    return Err(InvalidLocalObservation::DuplicateName(id));
                }
            }
            // The links of one hard-linked file, and only they, share an inode: a folder or a
            // singly linked file with the inode of another entry is no snapshot of a disk. A
            // mount point's inode is numbered by its own file system, and may equal anything's
            // here.
            let links = match &entry.kind {
                LocalEntryKind::Unsupported(UnsupportedKind::OtherFileSystem) => continue,
                LocalEntryKind::File(file) => file.links,
                LocalEntryKind::Folder(_) | LocalEntryKind::Unsupported(_) => HardLinks::Single,
            };
            match (identities.insert(entry.identity, links), links) {
                (None, _) | (Some(HardLinks::Multiple), HardLinks::Multiple) => {}
                (Some(_), _) => return Err(InvalidLocalObservation::DuplicateIdentity(id)),
            }
        }
        Ok(Self { entries })
    }

    #[must_use]
    pub fn entries(&self) -> &[LocalEntry] {
        &self.entries
    }

    #[must_use]
    pub fn get(&self, id: LocalEntryId) -> Option<&LocalEntry> {
        self.entries.get(id.0)
    }

    /// Whether nothing at all was found under the root.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ---------------------------------------------------------------------------------------------
// Remote mirror
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteName {
    Valid(NodeName),
    /// Decrypted, but Linux cannot hold it (`/`, `..`, more than 255 bytes…): the node is
    /// reported and frozen, never deleted (the community client's bug B215).
    Unsyncable(NameDefect),
    /// Never treated as absent (the community client's bug B212).
    Undecryptable,
}

impl RemoteName {
    /// From a decrypted name.
    #[must_use]
    pub fn from_decrypted(name: String) -> Self {
        match NodeName::new(name) {
            Ok(name) => Self::Valid(name),
            Err(InvalidName(defect)) => Self::Unsyncable(defect),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub revision: RevisionId,
    /// From the revision's extended attributes; absent on some real revisions
    /// (`DEVELOPER_GUIDE` § Pairing and identity), and then "same content" is never deduced.
    pub sha1: Option<Sha1Digest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteKind {
    /// Whether the mirror knows every child of this folder: a remote folder is trashed only if
    /// so, since Proton trashes its whole subtree, seen or not (the community client's bug B18).
    Folder(Completeness),
    File(RemoteFile),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteNode {
    pub link: LinkId,
    /// The synced root's link for a node directly under it.
    pub parent: LinkId,
    pub name: RemoteName,
    pub kind: RemoteKind,
}

/// Why a node the mirror knew is no longer in it: the verdict of a read by ID, the only remote
/// proof of a deletion (`DEVELOPER_GUIDE` § Pairing and identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteGone {
    Trashed,
    /// Moved out of the synced folder.
    LeftScope,
    /// Absent from two reads.
    ConfirmedAbsent,
}

/// Index of a node in its [`RemoteObservation`] ([`RemoteObservation::nodes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteIndex(pub usize);

/// The remote mirror of the synced folder.
#[derive(Debug, Clone)]
pub struct RemoteObservation {
    root: LinkId,
    nodes: Vec<RemoteNode>,
    positions: HashMap<LinkId, usize>,
    gone: HashMap<LinkId, RemoteGone>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidRemoteObservation {
    DuplicateLink(LinkId),
    /// The synced root is the frame, not a node.
    RootListed,
    GoneButPresent(LinkId),
}

impl fmt::Display for InvalidRemoteObservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateLink(link) => write!(formatter, "link {} appears twice", link.0),
            Self::RootListed => formatter.write_str("the synced root is listed as a node"),
            Self::GoneButPresent(link) => {
                write!(formatter, "link {} is both present and gone", link.0)
            }
        }
    }
}

impl std::error::Error for InvalidRemoteObservation {}

impl RemoteObservation {
    /// Nodes in any order; a node whose parent is unknown (or that hangs on a cycle) is kept,
    /// and frozen by the engine.
    pub fn new(
        root: LinkId,
        nodes: Vec<RemoteNode>,
        gone: HashMap<LinkId, RemoteGone>,
    ) -> Result<Self, InvalidRemoteObservation> {
        let mut positions = HashMap::with_capacity(nodes.len());
        for (position, node) in nodes.iter().enumerate() {
            if node.link == root {
                return Err(InvalidRemoteObservation::RootListed);
            }
            if positions.insert(node.link.clone(), position).is_some() {
                return Err(InvalidRemoteObservation::DuplicateLink(node.link.clone()));
            }
            if gone.contains_key(&node.link) {
                return Err(InvalidRemoteObservation::GoneButPresent(node.link.clone()));
            }
        }
        Ok(Self {
            root,
            nodes,
            positions,
            gone,
        })
    }

    #[must_use]
    pub fn root(&self) -> &LinkId {
        &self.root
    }

    #[must_use]
    pub fn nodes(&self) -> &[RemoteNode] {
        &self.nodes
    }

    #[must_use]
    pub fn get(&self, link: &LinkId) -> Option<&RemoteNode> {
        self.positions
            .get(link)
            .and_then(|&position| self.nodes.get(position))
    }

    pub(crate) fn position(&self, link: &LinkId) -> Option<usize> {
        self.positions.get(link).copied()
    }

    #[must_use]
    pub fn gone(&self, link: &LinkId) -> Option<RemoteGone> {
        self.gone.get(link).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: LocalEntryKind) -> LocalEntry {
        LocalEntry {
            parent: None,
            name: LocalName::Valid(NodeName::new(name.to_owned()).unwrap()),
            identity: LocalInode(7),
            kind,
        }
    }

    fn file(links: HardLinks) -> LocalEntryKind {
        LocalEntryKind::File(LocalFile {
            signature: ContentSignature {
                size: FileSize(1),
                modified: ModificationTime::new(1, 0).unwrap(),
            },
            links,
            sha1: None,
        })
    }

    #[test]
    fn only_the_links_of_a_hard_linked_file_share_an_inode() {
        assert!(
            LocalObservation::new(vec![
                entry("a", file(HardLinks::Multiple)),
                entry("b", file(HardLinks::Multiple)),
            ])
            .is_ok()
        );
        for first in [
            LocalEntryKind::Folder(Completeness::Complete),
            file(HardLinks::Single),
            LocalEntryKind::Unsupported(UnsupportedKind::Symlink),
        ] {
            for (earlier, later) in [
                (first.clone(), file(HardLinks::Multiple)),
                (file(HardLinks::Multiple), first.clone()),
            ] {
                assert_eq!(
                    LocalObservation::new(vec![entry("a", earlier), entry("b", later)]).err(),
                    Some(InvalidLocalObservation::DuplicateIdentity(LocalEntryId(1))),
                    "{first:?}"
                );
            }
        }
    }

    #[test]
    fn a_mount_point_may_have_the_inode_of_an_entry_of_the_root_file_system() {
        // Its inode is numbered by its own file system (the identity holds no device to
        // tell the two apart, and needs none).
        let mount = || LocalEntryKind::Unsupported(UnsupportedKind::OtherFileSystem);
        for other in [
            LocalEntryKind::Folder(Completeness::Complete),
            file(HardLinks::Single),
            file(HardLinks::Multiple),
            mount(),
        ] {
            for (earlier, later) in [(mount(), other.clone()), (other.clone(), mount())] {
                assert!(
                    LocalObservation::new(vec![entry("a", earlier), entry("b", later)]).is_ok(),
                    "{other:?}"
                );
            }
        }
    }
}
