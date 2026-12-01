//! [`LocalFs`] in memory, for the orchestrator's tests (ticket 014): the same contract as
//! [`super::fs::DiskFs`] — checked by the same scenarios (`tests/local_fs.rs`) — on a tree of
//! nodes, with an XDG trash that keeps what it receives. Hooks reproduce what the disk cannot be
//! made to do on demand: something changing between an effect's precondition and the effect
//! itself ([`MemoryFs::interfere_before_next_effect`]), an effect that fails
//! ([`MemoryFs::fail_next_effect`]), a trash that fails after its move
//! ([`MemoryFs::fail_after_next_trash`]), and a rename whose `fsync` fails after it
//! ([`MemoryFs::unconfirm_next_rename`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;

use pdrive_engine::guards::RootMarker;
use pdrive_engine::{
    Completeness, ConflictLabel, ConflictTime, ContentSignature, FileSize, HardLinks, LocalEntry,
    LocalEntryId, LocalEntryKind, LocalExpectation, LocalFile, LocalFileState, LocalIdentity,
    LocalName, LocalObservation, LocalPath, ModificationTime, NodeKind, NodeName,
    RESERVED_ROOT_NAME, Sha1Digest, UnsupportedKind, conflict_copy_name,
};
use sha1::Digest;

use super::scan::{HashPolicy, LocalScan, ScanError};
use super::trash::trash_candidate;
use super::{
    CleanTemporariesError, Cleanup, CreateDirError, CreateTempError, Durability, FolderSnapshot,
    LocalFs, MoveError, OpenSourceError, PARTIAL_PREFIX, PreviousVersion, PublishNewError,
    Published, RenameToConflictCopyError, ReplaceError, Replaced, SnapshotEntry, SyncedVersion,
    TEMPORARY_FOLDER, TrashError, TrashExpectation, Trashed, TrashedLeftover, is_reserved,
    swapped_name,
};

/// Every node of the memory tree is on this device, as the root.
const DEVICE: u64 = 1;

/// Where the memory trash pretends to be.
const TRASH_FILES: &str = "/memory/Trash/files";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryNode {
    Folder {
        identity: LocalIdentity,
    },
    File {
        identity: LocalIdentity,
        content: Vec<u8>,
        modified: ModificationTime,
    },
    /// Never followed: the stand-in for everything the sync leaves alone.
    Symlink {
        identity: LocalIdentity,
    },
}

impl MemoryNode {
    fn identity(&self) -> LocalIdentity {
        match self {
            Self::Folder { identity }
            | Self::File { identity, .. }
            | Self::Symlink { identity } => *identity,
        }
    }

    fn file_state(&self) -> Option<LocalFileState> {
        match self {
            Self::File {
                identity,
                content,
                modified,
            } => Some(LocalFileState {
                identity: *identity,
                signature: ContentSignature {
                    size: FileSize(u64::try_from(content.len()).ok()?),
                    modified: *modified,
                },
            }),
            Self::Folder { .. } | Self::Symlink { .. } => None,
        }
    }

    fn matches(&self, expected: &LocalExpectation) -> bool {
        match (self, expected) {
            (Self::Folder { identity }, LocalExpectation::Folder(expected)) => identity == expected,
            (Self::File { .. }, LocalExpectation::File(expected)) => {
                self.file_state() == Some(*expected)
            }
            _ => false,
        }
    }
}

/// What the memory trash received: a node and everything below it (the node itself at the
/// empty relative path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryTrashed {
    pub original: LocalPath,
    pub trashed_as: PathBuf,
    pub deleted: ConflictTime,
    pub nodes: BTreeMap<Vec<NodeName>, MemoryNode>,
}

/// A download being written, in memory.
#[derive(Debug)]
pub struct MemoryTemp {
    name: NodeName,
    content: Vec<u8>,
}

impl Write for MemoryTemp {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.content.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A file being read for an upload: its content when it was opened (an edit made while it is
/// read is not in it, as on the disk it may or may not be).
#[derive(Debug)]
pub struct MemorySource {
    content: std::io::Cursor<Vec<u8>>,
}

impl Read for MemorySource {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.content.read(buffer)
    }
}

type Interference = Box<dyn FnOnce(&mut MemoryFs)>;

/// The synced folder in memory.
pub struct MemoryFs {
    root: LocalIdentity,
    marker: Option<RootMarker>,
    /// Parents before children (a path sorts before its extensions), every parent a folder.
    nodes: BTreeMap<Vec<NodeName>, MemoryNode>,
    temporaries: BTreeMap<NodeName, MemoryNode>,
    trashed: Vec<MemoryTrashed>,
    next_inode: u64,
    /// Seconds of the next modification time: every write is a distinct instant.
    clock: i64,
    next_temporary: u64,
    interference: Option<Interference>,
    fail_next: bool,
    fail_after_next_trash: bool,
    unconfirm_next_rename: bool,
}

impl Default for MemoryFs {
    fn default() -> Self {
        Self::new()
    }
}

/// Every path in `nodes` that is `path` or below it.
fn subtree_keys(
    nodes: &BTreeMap<Vec<NodeName>, MemoryNode>,
    path: &[NodeName],
) -> Vec<Vec<NodeName>> {
    nodes
        .range(path.to_vec()..)
        .take_while(|(key, _)| key.starts_with(path))
        .map(|(key, _)| key.clone())
        .collect()
}

impl MemoryFs {
    /// An empty synced folder, with a marker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: LocalIdentity {
                device: DEVICE,
                inode: 1,
            },
            marker: Some(RootMarker("memory".to_owned())),
            nodes: BTreeMap::new(),
            temporaries: BTreeMap::new(),
            trashed: Vec::new(),
            next_inode: 2,
            clock: 1_800_000_000,
            next_temporary: 1,
            interference: None,
            fail_next: false,
            fail_after_next_trash: false,
            unconfirm_next_rename: false,
        }
    }

    pub fn set_marker(&mut self, marker: Option<RootMarker>) {
        self.marker = marker;
    }

    #[must_use]
    pub fn root_identity(&self) -> LocalIdentity {
        self.root
    }

    fn new_identity(&mut self) -> LocalIdentity {
        let inode = self.next_inode;
        self.next_inode += 1;
        LocalIdentity {
            device: DEVICE,
            inode,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "ModificationTime::new only refuses nanoseconds of one billion or more; 0 is below"
    )]
    fn tick(&mut self) -> ModificationTime {
        self.clock += 1;
        ModificationTime::new(self.clock, 0).expect("0 nanoseconds is valid")
    }

    /// Whether every folder above `path` exists (and is a folder).
    fn parent_exists(&self, path: &[NodeName]) -> bool {
        (1..path.len()).all(|length| {
            matches!(
                path.get(..length).and_then(|parent| self.nodes.get(parent)),
                Some(MemoryNode::Folder { .. })
            )
        })
    }
}

/// Why a path cannot be reached from the root.
enum ReachableError {
    /// The path is in `.pdrive/`, pdrive's own folder: never the object of an action.
    Reserved,
    /// A folder on the way is missing, or not a folder.
    ParentChanged,
}

impl MemoryFs {
    fn reachable(&self, path: &LocalPath) -> Result<(), ReachableError> {
        if is_reserved(path) {
            Err(ReachableError::Reserved)
        } else if self.parent_exists(path.components()) {
            Ok(())
        } else {
            Err(ReachableError::ParentChanged)
        }
    }

    /// Runs what was set to happen just before the next effect, then the injected failure.
    fn begin_effect(&mut self) -> Result<(), std::io::Error> {
        if let Some(interference) = self.interference.take() {
            interference(self);
        }
        if std::mem::take(&mut self.fail_next) {
            return Err(std::io::Error::other("injected failure"));
        }
        Ok(())
    }

    /// Moves the subtree at `from` to `to`.
    fn move_subtree(&mut self, from: &[NodeName], to: &[NodeName]) {
        for key in subtree_keys(&self.nodes, from) {
            if let Some(node) = self.nodes.remove(&key) {
                let mut moved = to.to_vec();
                moved.extend(key.get(from.len()..).unwrap_or(&[]).iter().cloned());
                self.nodes.insert(moved, node);
            }
        }
    }

    /// Takes the subtree at `path` out of the tree, by relative path.
    fn take_subtree(&mut self, path: &[NodeName]) -> BTreeMap<Vec<NodeName>, MemoryNode> {
        subtree_keys(&self.nodes, path)
            .into_iter()
            .filter_map(|key| {
                let node = self.nodes.remove(&key)?;
                Some((key.get(path.len()..).unwrap_or(&[]).to_vec(), node))
            })
            .collect()
    }

    /// Puts nodes in the trash under the first free variant of `name`.
    fn put_in_trash(
        &mut self,
        original: LocalPath,
        name: &str,
        nodes: BTreeMap<Vec<NodeName>, MemoryNode>,
        deleted: ConflictTime,
    ) -> Trashed {
        let taken: HashSet<PathBuf> = self
            .trashed
            .iter()
            .map(|entry| entry.trashed_as.clone())
            .collect();
        // Pigeonhole: among `taken.len() + 1` distinct candidates, one is free.
        let attempts = u32::try_from(taken.len() + 1).unwrap_or(u32::MAX);
        let trashed_as = (1..=attempts)
            .map(|attempt| PathBuf::from(TRASH_FILES).join(trash_candidate(name, attempt)))
            .find(|candidate| !taken.contains(candidate))
            .unwrap_or_else(|| PathBuf::from(TRASH_FILES));
        self.trashed.push(MemoryTrashed {
            original,
            trashed_as: trashed_as.clone(),
            deleted,
            nodes,
        });
        Trashed { trashed_as }
    }

    /// The snapshot of the folder at `path` as it is now.
    fn snapshot_of(&self, path: &[NodeName]) -> Option<FolderSnapshot> {
        let Some(MemoryNode::Folder { identity }) = self.nodes.get(path) else {
            return None;
        };
        let entries = subtree_keys(&self.nodes, path)
            .into_iter()
            .filter(|key| key.len() > path.len())
            .filter_map(|key| {
                let node = self.nodes.get(&key)?;
                let entry = match node {
                    MemoryNode::Folder { identity } => SnapshotEntry::Folder(*identity),
                    MemoryNode::File { .. } => SnapshotEntry::File(node.file_state()?),
                    MemoryNode::Symlink { identity } => SnapshotEntry::Other(*identity),
                };
                Some((key.get(path.len()..)?.to_vec(), entry))
            })
            .collect();
        Some(FolderSnapshot::new(*identity, entries))
    }

    // -----------------------------------------------------------------------------------------
    // What the user (or another program) does, for the tests
    // -----------------------------------------------------------------------------------------

    /// `mkdir`: `None` if the name is taken or the parent missing.
    pub fn create_folder(&mut self, path: &LocalPath) -> Option<LocalIdentity> {
        let key = path.components().to_vec();
        if is_reserved(path) || !self.parent_exists(&key) || self.nodes.contains_key(&key) {
            return None;
        }
        let identity = self.new_identity();
        self.nodes.insert(key, MemoryNode::Folder { identity });
        Some(identity)
    }

    /// Writes a file in place (same inode if it exists, as an editor that writes over it).
    pub fn write_file(&mut self, path: &LocalPath, content: &[u8]) -> Option<LocalFileState> {
        let key = path.components().to_vec();
        if is_reserved(path) || !self.parent_exists(&key) {
            return None;
        }
        let identity = match self.nodes.get(&key) {
            Some(MemoryNode::File { identity, .. }) => *identity,
            Some(_) => return None,
            None => self.new_identity(),
        };
        let modified = self.tick();
        let node = MemoryNode::File {
            identity,
            content: content.to_vec(),
            modified,
        };
        let state = node.file_state();
        self.nodes.insert(key, node);
        state
    }

    /// Writes over a file the same number of bytes and puts its modification time back, as
    /// `cp -p` or `touch -r` would: the signature does not change, only the content. `None` if
    /// it is not a file of that size.
    pub fn overwrite_keeping_signature(
        &mut self,
        path: &LocalPath,
        content: &[u8],
    ) -> Option<LocalFileState> {
        let Some(MemoryNode::File {
            content: current, ..
        }) = self.nodes.get_mut(path.components())
        else {
            return None;
        };
        if current.len() != content.len() {
            return None;
        }
        content.clone_into(current);
        self.file_state(path)
    }

    /// Saves a file the atomic way (a new inode renamed over the old one), as many editors do.
    pub fn save_file_atomically(
        &mut self,
        path: &LocalPath,
        content: &[u8],
    ) -> Option<LocalFileState> {
        let key = path.components().to_vec();
        if !matches!(self.nodes.get(&key), Some(MemoryNode::File { .. })) {
            return None;
        }
        let identity = self.new_identity();
        let modified = self.tick();
        let node = MemoryNode::File {
            identity,
            content: content.to_vec(),
            modified,
        };
        let state = node.file_state();
        self.nodes.insert(key, node);
        state
    }

    /// `ln -s`.
    pub fn create_symlink(&mut self, path: &LocalPath) -> Option<LocalIdentity> {
        let key = path.components().to_vec();
        if is_reserved(path) || !self.parent_exists(&key) || self.nodes.contains_key(&key) {
            return None;
        }
        let identity = self.new_identity();
        self.nodes.insert(key, MemoryNode::Symlink { identity });
        Some(identity)
    }

    /// `rm -r`: whether something was there.
    pub fn remove(&mut self, path: &LocalPath) -> bool {
        !self.take_subtree(path.components()).is_empty()
    }

    /// `mv -n`: whether it moved.
    pub fn rename(&mut self, from: &LocalPath, to: &LocalPath) -> bool {
        let (from, to) = (from.components(), to.components());
        if !self.nodes.contains_key(from)
            || self.nodes.contains_key(to)
            || !self.parent_exists(to)
            || to.starts_with(from)
        {
            return false;
        }
        self.move_subtree(from, to);
        true
    }

    #[must_use]
    pub fn read(&self, path: &LocalPath) -> Option<&[u8]> {
        match self.nodes.get(path.components()) {
            Some(MemoryNode::File { content, .. }) => Some(content),
            _ => None,
        }
    }

    #[must_use]
    pub fn file_state(&self, path: &LocalPath) -> Option<LocalFileState> {
        self.nodes
            .get(path.components())
            .and_then(MemoryNode::file_state)
    }

    #[must_use]
    pub fn identity(&self, path: &LocalPath) -> Option<LocalIdentity> {
        self.nodes.get(path.components()).map(MemoryNode::identity)
    }

    /// Every node, by path.
    #[must_use]
    pub fn tree(&self) -> &BTreeMap<Vec<NodeName>, MemoryNode> {
        &self.nodes
    }

    /// What the trash received, in order.
    #[must_use]
    pub fn trashed(&self) -> &[MemoryTrashed] {
        &self.trashed
    }

    /// The names in `.pdrive/tmp/`.
    #[must_use]
    pub fn temporaries(&self) -> Vec<NodeName> {
        self.temporaries.keys().cloned().collect()
    }

    /// Leaves a file in `.pdrive/tmp/`, as a crashed process would.
    pub fn put_temporary(&mut self, name: NodeName, content: &[u8]) {
        let identity = self.new_identity();
        let modified = self.tick();
        self.temporaries.insert(
            name,
            MemoryNode::File {
                identity,
                content: content.to_vec(),
                modified,
            },
        );
    }

    /// `change` runs once, just before the next effect, after its precondition was checked: the
    /// race the preconditions cannot close on the disk either.
    pub fn interfere_before_next_effect(&mut self, change: impl FnOnce(&mut Self) + 'static) {
        self.interference = Some(Box::new(change));
    }

    /// The next effect fails with an I/O error (after its interference, if any).
    pub fn fail_next_effect(&mut self) {
        self.fail_next = true;
    }

    /// The next trash moves its node, then fails with an I/O error: what the disk does when an
    /// `fsync` fails after the rename into the trash.
    pub fn fail_after_next_trash(&mut self) {
        self.fail_after_next_trash = true;
    }

    /// The next publication or replacement takes place, then its `fsync` fails: what the disk
    /// does when it fills up or errs right after the rename.
    pub fn unconfirm_next_rename(&mut self) {
        self.unconfirm_next_rename = true;
    }

    fn durability_after_effect(&mut self) -> Durability {
        if std::mem::take(&mut self.unconfirm_next_rename) {
            Durability::Unconfirmed {
                reason: "injected failure after the rename".to_owned(),
            }
        } else {
            Durability::Durable
        }
    }
}

impl LocalFs for MemoryFs {
    type Temp = MemoryTemp;
    type Source = MemorySource;

    fn open_source(
        &mut self,
        path: &LocalPath,
        expected: &LocalFileState,
    ) -> Result<MemorySource, OpenSourceError> {
        match self.reachable(path) {
            Ok(()) => {}
            Err(ReachableError::Reserved) => return Err(OpenSourceError::Reserved(path.clone())),
            Err(ReachableError::ParentChanged) => {
                return Err(OpenSourceError::ParentChanged(path.clone()));
            }
        }
        let content = match self.nodes.get(path.components()) {
            Some(node @ MemoryNode::File { content, .. })
                if node.matches(&LocalExpectation::File(*expected)) =>
            {
                content.clone()
            }
            _ => return Err(OpenSourceError::SourceChanged(path.clone())),
        };
        // After the copy: an interference is an edit made while the file is read.
        self.begin_effect().map_err(|source| OpenSourceError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(MemorySource {
            content: std::io::Cursor::new(content),
        })
    }

    fn scan(&self, policy: &HashPolicy) -> Result<LocalScan, ScanError> {
        let mut ids: HashMap<&[NodeName], LocalEntryId> = HashMap::new();
        let mut entries = Vec::with_capacity(self.nodes.len());
        for (path, node) in &self.nodes {
            let Some((name, parent_path)) = path.split_last() else {
                continue;
            };
            let parent = if parent_path.is_empty() {
                None
            } else {
                ids.get(parent_path).copied()
            };
            let kind = match node {
                MemoryNode::Folder { .. } => LocalEntryKind::Folder(Completeness::Complete),
                MemoryNode::Symlink { .. } => LocalEntryKind::Unsupported(UnsupportedKind::Symlink),
                MemoryNode::File { content, .. } => {
                    let Some(state) = node.file_state() else {
                        continue;
                    };
                    let wanted = policy.wants(state.identity, state.signature, || {
                        LocalPath::new(path.clone())
                    });
                    LocalEntryKind::File(LocalFile {
                        signature: state.signature,
                        links: HardLinks::Single,
                        sha1: wanted.then(|| Sha1Digest(sha1::Sha1::digest(content).into())),
                    })
                }
            };
            ids.insert(path, LocalEntryId(entries.len()));
            entries.push(LocalEntry {
                parent,
                name: LocalName::Valid(name.clone()),
                identity: node.identity(),
                kind,
            });
        }
        let observation =
            LocalObservation::new(entries).map_err(|source| ScanError::Inconsistent {
                path: PathBuf::from("memory"),
                source,
            })?;
        Ok(LocalScan {
            root: self.root,
            marker: self.marker.clone(),
            observation,
            hash_failures: Vec::new(),
        })
    }

    fn create_temp(&mut self) -> Result<MemoryTemp, CreateTempError> {
        let name = NodeName::new(format!("{PARTIAL_PREFIX}{:016x}", self.next_temporary))
            .map_err(|error| CreateTempError::Io(std::io::Error::other(error)))?;
        self.next_temporary += 1;
        let identity = self.new_identity();
        let modified = self.tick();
        self.temporaries.insert(
            name.clone(),
            MemoryNode::File {
                identity,
                content: Vec::new(),
                modified,
            },
        );
        Ok(MemoryTemp {
            name,
            content: Vec::new(),
        })
    }

    fn discard_temp(&mut self, temp: MemoryTemp) {
        self.temporaries.remove(&temp.name);
    }

    fn publish_new(
        &mut self,
        temp: MemoryTemp,
        target: &LocalPath,
    ) -> Result<Published, PublishNewError> {
        let io = |source: std::io::Error| PublishNewError::Io {
            path: target.clone(),
            source,
        };
        let Some(MemoryNode::File { identity, .. }) = self.temporaries.remove(&temp.name) else {
            return Err(io(std::io::Error::other("the temporary file vanished")));
        };
        let modified = self.tick();
        let node = MemoryNode::File {
            identity,
            content: temp.content,
            modified,
        };
        let state = node
            .file_state()
            .ok_or_else(|| io(std::io::Error::other("cannot examine it")))?;
        match self.reachable(target) {
            Ok(()) => {}
            Err(ReachableError::Reserved) => return Err(PublishNewError::Reserved(target.clone())),
            Err(ReachableError::ParentChanged) => {
                return Err(PublishNewError::ParentChanged(target.clone()));
            }
        }
        self.begin_effect().map_err(&io)?;
        let key = target.components().to_vec();
        if !self.parent_exists(&key) {
            return Err(PublishNewError::ParentChanged(target.clone()));
        }
        if self.nodes.contains_key(&key) {
            return Err(PublishNewError::Taken(target.clone()));
        }
        self.nodes.insert(key, node);
        Ok(Published {
            state,
            durability: self.durability_after_effect(),
        })
    }

    fn replace(
        &mut self,
        temp: MemoryTemp,
        target: &LocalPath,
        expected: &SyncedVersion,
        label: &ConflictLabel,
    ) -> Result<Replaced, ReplaceError> {
        let io = |source: std::io::Error| ReplaceError::Io {
            path: target.clone(),
            source,
        };
        let Some(MemoryNode::File { identity, .. }) = self.temporaries.remove(&temp.name) else {
            return Err(io(std::io::Error::other("the temporary file vanished")));
        };
        let modified = self.tick();
        let new = MemoryNode::File {
            identity,
            content: temp.content,
            modified,
        };
        let state = new
            .file_state()
            .ok_or_else(|| io(std::io::Error::other("cannot examine the download")))?;
        match self.reachable(target) {
            Ok(()) => {}
            Err(ReachableError::Reserved) => return Err(ReplaceError::Reserved(target.clone())),
            Err(ReachableError::ParentChanged) => {
                return Err(ReplaceError::ParentChanged(target.clone()));
            }
        }
        let key = target.components().to_vec();
        if !matches!(self.nodes.get(&key), Some(MemoryNode::File { .. })) {
            return Err(ReplaceError::TargetChanged(target.clone()));
        }
        self.begin_effect().map_err(&io)?;
        if !self.nodes.contains_key(&key) {
            return Err(ReplaceError::TargetChanged(target.clone()));
        }
        // The exchange: whatever holds the name now leaves, with what is below it.
        let previous = self.take_subtree(&key);
        self.nodes.insert(key.clone(), new);
        let durability = self.durability_after_effect();
        // As on the disk: removed only if signature and content are the synced ones.
        let unchanged = previous.len() == 1
            && previous.get(&Vec::new()).is_some_and(|node| {
                node.matches(&LocalExpectation::File(expected.state))
                    && matches!(
                        (node, expected.sha1),
                        (MemoryNode::File { content, .. }, Some(recorded))
                            if Sha1Digest(sha1::Sha1::digest(content).into()) == recorded
                    )
            });
        if unchanged {
            return Ok(Replaced {
                state,
                previous: PreviousVersion::Removed,
                durability,
            });
        }
        let kind = match previous.get(&Vec::new()) {
            Some(MemoryNode::Folder { .. }) => NodeKind::Folder,
            _ => NodeKind::File,
        };
        let Some((name, parent)) = key.split_last() else {
            return Err(ReplaceError::TargetChanged(target.clone()));
        };
        let taken: HashSet<NodeName> = self
            .nodes
            .keys()
            .filter(|path| path.len() == key.len() && path.starts_with(parent))
            .filter_map(|path| path.last().cloned())
            .collect();
        let Some(copy_name) = conflict_copy_name(name, kind, label, &taken) else {
            let trashed = self.put_in_trash(target.clone(), name.as_str(), previous, label.time);
            return Ok(Replaced {
                state,
                previous: PreviousVersion::Trashed(trashed),
                durability,
            });
        };
        let mut copy_key = parent.to_vec();
        copy_key.push(copy_name);
        let Some(copy) = LocalPath::new(copy_key.clone()) else {
            let trashed = self.put_in_trash(target.clone(), name.as_str(), previous, label.time);
            return Ok(Replaced {
                state,
                previous: PreviousVersion::Trashed(trashed),
                durability,
            });
        };
        for (relative, node) in previous {
            let mut placed = copy_key.clone();
            placed.extend(relative);
            self.nodes.insert(placed, node);
        }
        Ok(Replaced {
            state,
            previous: PreviousVersion::KeptAsConflictCopy { copy },
            durability,
        })
    }

    fn rename_to_conflict_copy(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), RenameToConflictCopyError> {
        match self.move_checked(from, to, expected) {
            Ok(()) => Ok(()),
            Err(MoveFailure::SourceChanged) => {
                Err(RenameToConflictCopyError::SourceChanged(from.clone()))
            }
            Err(MoveFailure::Taken) => Err(RenameToConflictCopyError::Taken(to.clone())),
            Err(MoveFailure::Reserved) => Err(RenameToConflictCopyError::Reserved(from.clone())),
            Err(MoveFailure::ParentChanged) => {
                Err(RenameToConflictCopyError::ParentChanged(to.clone()))
            }
            Err(MoveFailure::Io(source)) => Err(RenameToConflictCopyError::Io {
                path: from.clone(),
                source,
            }),
        }
    }

    fn create_dir(&mut self, path: &LocalPath) -> Result<LocalIdentity, CreateDirError> {
        match self.reachable(path) {
            Ok(()) => {}
            Err(ReachableError::Reserved) => return Err(CreateDirError::Reserved(path.clone())),
            Err(ReachableError::ParentChanged) => {
                return Err(CreateDirError::ParentChanged(path.clone()));
            }
        }
        self.begin_effect().map_err(|source| CreateDirError::Io {
            path: path.clone(),
            source,
        })?;
        let key = path.components().to_vec();
        if !self.parent_exists(&key) {
            return Err(CreateDirError::ParentChanged(path.clone()));
        }
        if self.nodes.contains_key(&key) {
            return Err(CreateDirError::Taken(path.clone()));
        }
        let identity = self.new_identity();
        self.nodes.insert(key, MemoryNode::Folder { identity });
        Ok(identity)
    }

    fn move_node(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), MoveError> {
        match self.move_checked(from, to, expected) {
            Ok(()) => Ok(()),
            Err(MoveFailure::SourceChanged) => Err(MoveError::SourceChanged(from.clone())),
            Err(MoveFailure::Taken) => Err(MoveError::Taken(to.clone())),
            Err(MoveFailure::Reserved) => Err(MoveError::Reserved(from.clone())),
            Err(MoveFailure::ParentChanged) => Err(MoveError::ParentChanged(to.clone())),
            Err(MoveFailure::Io(source)) => Err(MoveError::Io {
                path: from.clone(),
                source,
            }),
        }
    }

    fn trash(
        &mut self,
        path: &LocalPath,
        expected: &TrashExpectation,
        now: ConflictTime,
    ) -> Result<Trashed, TrashError> {
        match self.reachable(path) {
            Ok(()) => {}
            Err(ReachableError::Reserved) => return Err(TrashError::Reserved(path.clone())),
            Err(ReachableError::ParentChanged) => {
                return Err(TrashError::ParentChanged(path.clone()));
            }
        }
        let key = path.components();
        let holds = match expected {
            TrashExpectation::File(state) => self
                .nodes
                .get(key)
                .is_some_and(|node| node.matches(&LocalExpectation::File(*state))),
            TrashExpectation::Folder(snapshot) => self.snapshot_of(key).as_ref() == Some(snapshot),
        };
        if !holds {
            return Err(TrashError::Changed(path.clone()));
        }
        self.begin_effect().map_err(|source| TrashError::Io {
            path: path.clone(),
            source,
        })?;
        let nodes = self.take_subtree(key);
        let Some(name) = key.last() else {
            return Err(TrashError::Changed(path.clone()));
        };
        if nodes.is_empty() {
            return Err(TrashError::Changed(path.clone()));
        }
        let name = name.as_str().to_owned();
        let trashed = self.put_in_trash(path.clone(), &name, nodes, now);
        if std::mem::take(&mut self.fail_after_next_trash) {
            return Err(TrashError::Io {
                path: path.clone(),
                source: std::io::Error::other("injected failure after the move"),
            });
        }
        Ok(trashed)
    }

    fn clean_temporaries(&mut self, now: ConflictTime) -> Result<Cleanup, CleanTemporariesError> {
        let mut cleanup = Cleanup::default();
        for (name, node) in std::mem::take(&mut self.temporaries) {
            if name.as_str().starts_with(PARTIAL_PREFIX) && matches!(node, MemoryNode::File { .. })
            {
                cleanup.removed_partial += 1;
                continue;
            }
            let trash_name = swapped_name(name.as_str())
                .unwrap_or(name.as_str())
                .to_owned();
            let original = [RESERVED_ROOT_NAME, TEMPORARY_FOLDER]
                .into_iter()
                .map(|component| NodeName::new(component.to_owned()).ok())
                .chain(std::iter::once(Some(name.clone())))
                .collect::<Option<Vec<_>>>()
                .and_then(LocalPath::new);
            let Some(original) = original else {
                continue;
            };
            let trashed = self.put_in_trash(
                original,
                &trash_name,
                BTreeMap::from([(Vec::new(), node)]),
                now,
            );
            cleanup.trashed.push(TrashedLeftover {
                temporary: name.as_str().into(),
                trashed,
            });
        }
        Ok(cleanup)
    }
}

/// Why [`MemoryFs::move_checked`] did not move.
enum MoveFailure {
    SourceChanged,
    Taken,
    Reserved,
    ParentChanged,
    Io(std::io::Error),
}

impl MemoryFs {
    fn move_checked(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), MoveFailure> {
        let unreachable = |error: ReachableError| match error {
            ReachableError::Reserved => MoveFailure::Reserved,
            ReachableError::ParentChanged => MoveFailure::ParentChanged,
        };
        self.reachable(from).map_err(unreachable)?;
        self.reachable(to).map_err(unreachable)?;
        if !self
            .nodes
            .get(from.components())
            .is_some_and(|node| node.matches(expected))
        {
            return Err(MoveFailure::SourceChanged);
        }
        self.begin_effect().map_err(MoveFailure::Io)?;
        let (from, to) = (from.components(), to.components());
        if !self.nodes.contains_key(from) {
            return Err(MoveFailure::SourceChanged);
        }
        if !self.parent_exists(to) {
            return Err(MoveFailure::ParentChanged);
        }
        if self.nodes.contains_key(to) {
            return Err(MoveFailure::Taken);
        }
        if to.starts_with(from) {
            return Err(MoveFailure::Io(std::io::Error::other(
                "a folder cannot move below itself",
            )));
        }
        self.move_subtree(from, to);
        Ok(())
    }
}
