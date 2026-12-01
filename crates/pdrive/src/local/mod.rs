//! The local side: the scan of the synced folder ([`scan`]), the effects of the plan's local
//! actions behind the [`LocalFs`] port ([`fs::DiskFs`] on the disk, [`memory::MemoryFs`] for the
//! orchestrator's tests), the XDG trash ([`trash`]), and the part file of `pdrive get`.
//!
//! What the port guarantees, whatever the implementation (ARCHITECTURE § 8):
//! - **nothing is ever replaced nor deleted**: a name is taken only if free
//!   (`renameat2(RENAME_NOREPLACE)`, `mkdirat`), a file is replaced only by an exchange
//!   (`RENAME_EXCHANGE`) whose outgoing version is checked afterwards, what goes away goes to the
//!   XDG trash. The only removals are of pdrive's own files in `.pdrive/tmp/`: a download not
//!   published, or a version that left by exchange and was exactly the synced one, signature and
//!   SHA-1 (which Proton keeps in the file's history);
//! - **preconditions checked just before the effect**: identity and signature of what an action
//!   moves or trashes, whole content of a folder sent to the trash;
//! - **paths resolved by descriptors**, from the root, never through a symbolic link nor into
//!   another file system;
//! - **durable**: the content of a file before its name, every folder touched by a rename
//!   (`fsync`).

pub mod fs;
pub mod memory;
pub mod scan;
pub mod trash;
pub mod watch;

use std::collections::BTreeMap;
use std::ffi::{CStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use pdrive_engine::{
    ConflictLabel, ConflictTime, LocalEntryKind, LocalExpectation, LocalFileState, LocalIdentity,
    LocalName, LocalObservation, LocalPath, NodeName, RESERVED_ROOT_NAME, Sha1Digest,
};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;

use scan::{HashPolicy, LocalScan, ScanError};

// =============================================================================================
// Test seam: the disk failing after the fact
// =============================================================================================

/// A step of an effect on the disk that the unit tests make fail, as a full or failing disk
/// would: what goes wrong after a rename that already happened cannot be provoked on a healthy
/// disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiskStep {
    /// The `fsync` of the folders a rename touched.
    Flush,
    /// The `statx` of the version a replacement exchanged out.
    Examine,
    /// The `RENAME_EXCHANGE` of a replacement.
    Exchange,
    /// The removal of a file of `.pdrive/tmp/`.
    RemoveTemporary,
}

/// Outside the unit tests, nothing is injected.
#[cfg(not(test))]
pub(crate) fn injected_failure(_step: DiskStep) -> Option<Errno> {
    None
}

#[cfg(test)]
thread_local! {
    /// Per test thread: the tests run in parallel.
    static FAILING: std::cell::RefCell<Vec<DiskStep>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn injected_failure(step: DiskStep) -> Option<Errno> {
    FAILING
        .with(|failing| failing.borrow().contains(&step))
        .then_some(Errno::IO)
}

/// From now on, on this thread, these steps fail with `EIO`.
#[cfg(test)]
pub(crate) fn fail_on_this_thread(steps: &[DiskStep]) {
    FAILING.with(|failing| *failing.borrow_mut() = steps.to_vec());
}

// =============================================================================================
// The port
// =============================================================================================

/// pdrive's temporary folder, `.pdrive/tmp/`: on the root's file system, so that a download
/// takes its name by a rename; 0700.
pub const TEMPORARY_FOLDER: &str = "tmp";

/// A download being written: removed by the startup cleanup (the remote still has it).
pub(crate) const PARTIAL_PREFIX: &str = "part-";

/// A download about to be exchanged with its target; after the exchange, the version that left.
/// Never removed by the startup cleanup: it goes to the XDG trash. Followed by 16 hexadecimal
/// digits, `-` and the target's name, which the trash entry takes.
pub(crate) const SWAP_PREFIX: &str = "swap-";

/// The target's name in a swap file's name, for its trash entry.
pub(crate) fn swapped_name(temporary: &str) -> Option<&str> {
    let rest = temporary.strip_prefix(SWAP_PREFIX)?;
    let (random, name) = rest.split_at_checked(16)?;
    let name = name.strip_prefix('-')?;
    (random.bytes().all(|byte| byte.is_ascii_hexdigit()) && !name.is_empty()).then_some(name)
}

/// An entry below a folder about to be trashed, as the scan saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotEntry {
    Folder(LocalIdentity),
    File(LocalFileState),
    /// A link, a FIFO, a mount point…: never followed, its identity suffices.
    Other(LocalIdentity),
}

/// What a folder held when it was scanned: the engine only carries the folder's identity, and
/// a folder that received or changed anything since must not go to the trash on the strength of
/// an older observation (ticket 010).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSnapshot {
    identity: LocalIdentity,
    /// By path relative to the folder.
    entries: BTreeMap<Vec<NodeName>, SnapshotEntry>,
}

impl FolderSnapshot {
    pub(crate) fn new(
        identity: LocalIdentity,
        entries: BTreeMap<Vec<NodeName>, SnapshotEntry>,
    ) -> Self {
        Self { identity, entries }
    }

    #[must_use]
    pub fn identity(&self) -> LocalIdentity {
        self.identity
    }

    #[must_use]
    pub fn entries(&self) -> &BTreeMap<Vec<NodeName>, SnapshotEntry> {
        &self.entries
    }
}

/// What a node must still be, just before it goes to the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashExpectation {
    File(LocalFileState),
    Folder(FolderSnapshot),
}

impl TrashExpectation {
    /// Pure: from a `TrashLocal` action's expectation and the observation the plan came from.
    /// `None` when the observation does not show that node, or holds below it something a
    /// snapshot cannot pin down (a name that is not UTF-8, a folder that could not be read): the
    /// trash is then refused, never done on a guess.
    #[must_use]
    pub fn for_action(
        expected: &LocalExpectation,
        path: &LocalPath,
        observation: &LocalObservation,
    ) -> Option<Self> {
        let identity = match expected {
            LocalExpectation::File(state) => return Some(Self::File(*state)),
            LocalExpectation::Folder(identity) => *identity,
        };
        // Paths of every entry, parents first (the observation's order).
        let entries = observation.entries();
        let mut paths: Vec<Option<Vec<NodeName>>> = Vec::with_capacity(entries.len());
        for entry in entries {
            let parent = match entry.parent {
                None => Some(Vec::new()),
                Some(parent) => paths.get(parent.0).cloned().flatten(),
            };
            let path = match (&entry.name, parent) {
                (LocalName::Valid(name), Some(mut parent)) => {
                    parent.push(name.clone());
                    Some(parent)
                }
                _ => None,
            };
            paths.push(path);
        }
        let wanted = path.components();
        let (folder, _) = entries.iter().zip(&paths).find(|(entry, entry_path)| {
            entry_path.as_deref() == Some(wanted) && matches!(entry.kind, LocalEntryKind::Folder(_))
        })?;
        if folder.identity != identity
            || folder.kind != LocalEntryKind::Folder(pdrive_engine::Completeness::Complete)
        {
            return None;
        }
        // Below the folder: every entry whose ancestors lead to it. An entry without a path
        // (below a name that is not UTF-8) is found through its parent chain.
        let mut below = vec![false; entries.len()];
        let mut snapshot = BTreeMap::new();
        for (index, (entry, entry_path)) in entries.iter().zip(&paths).enumerate() {
            let inside = match entry.parent {
                None => false,
                Some(parent) => {
                    below.get(parent.0).copied().unwrap_or(false)
                        || paths.get(parent.0).and_then(Option::as_deref) == Some(wanted)
                }
            };
            if !inside {
                continue;
            }
            if let Some(flag) = below.get_mut(index) {
                *flag = true;
            }
            let relative = entry_path.as_ref()?.get(wanted.len()..)?.to_vec();
            let recorded = match &entry.kind {
                LocalEntryKind::Folder(pdrive_engine::Completeness::Complete) => {
                    SnapshotEntry::Folder(entry.identity)
                }
                LocalEntryKind::Folder(pdrive_engine::Completeness::Unknown(_)) => return None,
                LocalEntryKind::File(file) => SnapshotEntry::File(LocalFileState {
                    identity: entry.identity,
                    signature: file.signature,
                }),
                LocalEntryKind::Unsupported(_) => SnapshotEntry::Other(entry.identity),
            };
            snapshot.insert(relative, recorded);
        }
        Some(Self::Folder(FolderSnapshot::new(identity, snapshot)))
    }
}

/// Where a node went in the XDG trash: `…/Trash/files/<name>` (its `.trashinfo` beside, in
/// `info/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    pub trashed_as: PathBuf,
}

/// The synced version a replacement expects to exchange out: only that version, proved by its
/// content, is removed (ARCHITECTURE § 8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncedVersion {
    pub state: LocalFileState,
    /// Its content as `synced` records it. `None`: nothing proves the version that leaves
    /// unchanged, and it is kept like an edited one.
    pub sha1: Option<Sha1Digest>,
}

/// What became of the version a replacement exchanged out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviousVersion {
    /// It was exactly the synced version (signature and SHA-1), which Proton keeps in the
    /// file's history: removed.
    Removed,
    /// It was exactly the synced version, but its removal failed, for this reason: left in
    /// `.pdrive/tmp/`, where the next startup cleanup sends it to the XDG trash.
    UnchangedLeftInTemporaries { reason: String },
    /// It was edited meanwhile (or could not be proved unchanged): kept beside the file under a
    /// conflict-copy name.
    KeptAsConflictCopy { copy: LocalPath },
    /// It was edited meanwhile and no conflict copy could be made: in the XDG trash.
    Trashed(Trashed),
    /// It was edited meanwhile and neither could be done, for this reason: left in
    /// `.pdrive/tmp/`, where the next startup cleanup sends it to the XDG trash.
    LeftInTemporaries { reason: String },
}

/// Whether an effect that happened is known to survive a power cut. Once a rename has taken
/// place, a failed `fsync` no longer undoes anything: the effect is reported done, with this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Durability {
    Durable,
    /// The `fsync` of a folder it touched failed, for this reason: a power cut could still undo
    /// the rename.
    Unconfirmed {
        reason: String,
    },
}

impl Durability {
    /// The first doubt of the two.
    #[must_use]
    pub fn and(self, then: Self) -> Self {
        match self {
            Self::Durable => then,
            Self::Unconfirmed { .. } => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The file as written, before it took its name: an edit made right after the publication
    /// differs from it, and is seen as an edit.
    pub state: LocalFileState,
    pub durability: Durability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// The new file as written, before it took the name: an edit made right after the exchange
    /// differs from it, and is seen as an edit.
    pub state: LocalFileState,
    pub previous: PreviousVersion,
    pub durability: Durability,
}

/// A leftover of `.pdrive/tmp/` sent to the XDG trash at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedLeftover {
    pub temporary: OsString,
    pub trashed: Trashed,
}

/// A leftover that stays in `.pdrive/tmp/` (tried again at the next startup).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckLeftover {
    pub temporary: OsString,
    pub reason: String,
}

/// What the startup cleanup of `.pdrive/tmp/` did (ARCHITECTURE § 9).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cleanup {
    /// Downloads that were never published: removed.
    pub removed_partial: usize,
    /// Versions exchanged out by an interrupted replacement, and anything pdrive does not know.
    pub trashed: Vec<TrashedLeftover>,
    pub stuck: Vec<StuckLeftover>,
}

/// [`RESERVED_ROOT_NAME`] as the kernel takes it.
pub(crate) const RESERVED_ROOT_C_NAME: &CStr = c".pdrive";

/// Whether two byte strings are equal, when compiling.
const fn same_bytes(mut left: &[u8], mut right: &[u8]) -> bool {
    loop {
        match (left, right) {
            ([], []) => return true,
            ([first, left_rest @ ..], [second, right_rest @ ..]) if *first == *second => {
                left = left_rest;
                right = right_rest;
            }
            _ => return false,
        }
    }
}

// One name: a `&CStr` cannot be built from a `&str` constant, so it is written again and checked
// equal when compiling.
const _: () = assert!(same_bytes(
    RESERVED_ROOT_C_NAME.to_bytes(),
    RESERVED_ROOT_NAME.as_bytes()
));

/// Whether `path` is in `.pdrive/` at the root.
pub(crate) fn is_reserved(path: &LocalPath) -> bool {
    path.components()
        .first()
        .is_some_and(|first| first.as_str() == RESERVED_ROOT_NAME)
}

#[derive(Debug, thiserror::Error)]
pub enum CreateTempError {
    #[error("cannot create a temporary file in .pdrive/tmp: {0}")]
    Io(#[source] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum PublishNewError {
    /// Something took the name meanwhile: left untouched (the next cycle sees a conflict).
    #[error("{0} appeared meanwhile; it was left untouched")]
    Taken(LocalPath),
    #[error("the folder of {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot write {path}: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    /// Gone, or no longer a file: nothing was exchanged.
    #[error("{0} is no longer the file to replace")]
    TargetChanged(LocalPath),
    #[error("the folder of {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot replace {path}: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum RenameToConflictCopyError {
    #[error("{0} is no longer as it was scanned")]
    SourceChanged(LocalPath),
    #[error("{0} appeared meanwhile; it was left untouched")]
    Taken(LocalPath),
    #[error("a folder on the way to {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot rename {path} to a conflict copy: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum CreateDirError {
    #[error("{0} appeared meanwhile; it was left untouched")]
    Taken(LocalPath),
    #[error("the folder of {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot create the folder {path}: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("{0} is no longer as it was scanned")]
    SourceChanged(LocalPath),
    #[error("{0} appeared meanwhile; it was left untouched")]
    Taken(LocalPath),
    #[error("a folder on the way to {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot move {path}: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    /// Not as scanned (for a folder: its content either): left where it is.
    #[error("{0} changed since it was scanned; it was left where it is")]
    Changed(LocalPath),
    #[error("the folder of {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    /// No trash can receive it: it stays where it is (never deleted instead).
    #[error("no trash can receive {path}: {reason}")]
    NoTrash { path: LocalPath, reason: String },
    #[error("cannot move {path} to the trash: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum OpenSourceError {
    #[error("{0} is no longer as it was scanned")]
    SourceChanged(LocalPath),
    #[error("the folder of {0} is not as planned (missing, moved or a link)")]
    ParentChanged(LocalPath),
    #[error("{0} is in pdrive's own folder")]
    Reserved(LocalPath),
    #[error("cannot read {path}: {source}")]
    Io {
        path: LocalPath,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum CleanTemporariesError {
    #[error("cannot list .pdrive/tmp: {0}")]
    Io(#[source] std::io::Error),
}

/// The local side of the sync, as the orchestrator acts on it (ARCHITECTURE § 3, § 8). Each
/// effect checks its precondition just before acting; a failed precondition is an error the
/// orchestrator treats as "replan", never as a reason to force.
pub trait LocalFs {
    /// A file in `.pdrive/tmp/` that a download is written to.
    type Temp: Write;

    /// A file being read for an upload, from the descriptor opened when it was checked.
    type Source: Read;

    /// The local folder as it is now.
    fn scan(&self, policy: &HashPolicy) -> Result<LocalScan, ScanError>;

    /// Opens a file, still as expected, for an upload: what is read comes from the file that was
    /// checked, whatever happens to its name meanwhile.
    fn open_source(
        &mut self,
        path: &LocalPath,
        expected: &LocalFileState,
    ) -> Result<Self::Source, OpenSourceError>;

    /// A new, empty file in `.pdrive/tmp/`.
    fn create_temp(&mut self) -> Result<Self::Temp, CreateTempError>;

    /// Removes a temporary file that will not be published (a download that failed to
    /// verify). Best effort: a leftover is removed by the next startup cleanup.
    fn discard_temp(&mut self, temp: Self::Temp);

    /// Gives a verified download its name, which must be free: a file that took it meanwhile is
    /// never replaced. Consumes the temporary file, published or removed. Once published, it is
    /// never an error: a failed `fsync` is said in [`Published::durability`].
    fn publish_new(
        &mut self,
        temp: Self::Temp,
        target: &LocalPath,
    ) -> Result<Published, PublishNewError>;

    /// Replaces the file at `target` by a verified download, by an exchange of the two names;
    /// the version that left is then compared with `expected` (the synced one): the same
    /// signature and the same SHA-1, it is removed; otherwise (edited during the download, or
    /// not provably unchanged), it is kept as a conflict copy named with `label`. Consumes the
    /// temporary file. Once exchanged, it is never an error: a failed `fsync` is said in
    /// [`Replaced::durability`].
    fn replace(
        &mut self,
        temp: Self::Temp,
        target: &LocalPath,
        expected: &SyncedVersion,
        label: &ConflictLabel,
    ) -> Result<Replaced, ReplaceError>;

    /// Renames a local version out of the way, to the conflict-copy name the plan chose, which
    /// must be free.
    fn rename_to_conflict_copy(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), RenameToConflictCopyError>;

    /// Creates a folder at a free name.
    fn create_dir(&mut self, path: &LocalPath) -> Result<LocalIdentity, CreateDirError>;

    /// Moves or renames a node, still as expected, to a free name.
    fn move_node(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), MoveError>;

    /// Sends a node, still as expected (a folder with all its content), to the XDG trash,
    /// dated `now` (local time).
    fn trash(
        &mut self,
        path: &LocalPath,
        expected: &TrashExpectation,
        now: ConflictTime,
    ) -> Result<Trashed, TrashError>;

    /// At startup, before any sync: empties `.pdrive/tmp/`. Unpublished downloads are removed;
    /// everything else (a version exchanged out by an interrupted replacement) goes to the XDG
    /// trash, dated `now`.
    fn clean_temporaries(&mut self, now: ConflictTime) -> Result<Cleanup, CleanTemporariesError>;
}

// =============================================================================================
// `pdrive get`: the part file beside its target
// =============================================================================================

/// Suffix of the file a download is written to before it is verified.
pub(crate) const PART_SUFFIX: &str = ".pdrive-part";

/// A download in progress: `<target>.pdrive-part`, created by us, removed unless published.
pub(crate) struct PartFile {
    target: PathBuf,
    path: PathBuf,
    file: File,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CreatePartError {
    #[error("{} has no file name", .0.display())]
    NoFileName(PathBuf),
    #[error(
        "{} already exists (left by an interrupted download?); remove it and try again",
        .0.display()
    )]
    Exists(PathBuf),
    #[error("cannot create {}: {source}", .path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl PartFile {
    /// Creates `<target>.pdrive-part`, which must not exist: it may be another download's.
    pub(crate) fn create(target: &Path) -> Result<Self, CreatePartError> {
        let Some(name) = target.file_name() else {
            return Err(CreatePartError::NoFileName(target.to_path_buf()));
        };
        let mut part_name = OsString::from(name);
        part_name.push(PART_SUFFIX);
        let path = target.with_file_name(part_name);
        let file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(CreatePartError::Exists(path));
            }
            Err(source) => return Err(CreatePartError::Create { path, source }),
        };
        Ok(Self {
            target: target.to_path_buf(),
            path,
            file,
        })
    }

    pub(crate) fn writer(&mut self) -> &mut impl Write {
        &mut self.file
    }

    /// Removes the part file: what it holds did not verify. Best effort: a part file left by a
    /// failed removal is refused by the next download, never published.
    pub(crate) fn discard(self) {
        drop(self.file);
        remove_part(&self.path);
    }
}

/// The only removal outside `.pdrive/tmp/`: the part file this process created (`O_EXCL`) and
/// that holds an unverified or unpublished download, never anything of the user's.
fn remove_part(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PublishError {
    #[error("{} appeared meanwhile; it was left untouched", .0.display())]
    TargetExists(PathBuf),
    #[error("cannot flush the download to disk: {0}")]
    Sync(#[source] std::io::Error),
    #[error("cannot rename the download to {}: {source}", .target.display())]
    Rename {
        target: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl PartFile {
    /// Gives the part file its target's name, durably: `fsync` of the content, then
    /// `renameat2(RENAME_NOREPLACE)`, which fails rather than replace a file that took the name
    /// meanwhile, then `fsync` of the folder so that the rename itself survives a crash. On any
    /// failure before the rename the part file is removed; after it, the download is in place
    /// and a failed `fsync` of the folder is only a doubt, returned.
    pub(crate) fn publish(self) -> Result<Durability, PublishError> {
        if let Err(error) = self.file.sync_all() {
            self.discard();
            return Err(PublishError::Sync(error));
        }
        drop(self.file);
        if let Err(error) =
            renameat_with(CWD, &self.path, CWD, &self.target, RenameFlags::NOREPLACE)
        {
            remove_part(&self.path);
            return Err(if error == rustix::io::Errno::EXIST {
                PublishError::TargetExists(self.target)
            } else {
                PublishError::Rename {
                    target: self.target,
                    source: error.into(),
                }
            });
        }
        let folder = match self.target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        // The content is already under its name; only a crash right now could lose the rename.
        let flushed = match injected_failure(DiskStep::Flush) {
            Some(error) => Err(std::io::Error::from(error)),
            None => File::open(&folder).and_then(|folder| folder.sync_all()),
        };
        Ok(match flushed {
            Ok(()) => Durability::Durable,
            Err(error) => Durability::Unconfirmed {
                reason: error.to_string(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_download_takes_its_name_and_leaves_no_part_file() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("report.pdf");
        let mut part = PartFile::create(&target).unwrap();
        part.writer().write_all(b"verified").unwrap();
        assert!(directory.path().join("report.pdf.pdrive-part").exists());

        part.publish().unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"verified");
        assert!(!directory.path().join("report.pdf.pdrive-part").exists());
    }

    #[test]
    fn a_failed_flush_after_the_rename_is_a_doubt_not_a_failure() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("report.pdf");
        let mut part = PartFile::create(&target).unwrap();
        part.writer().write_all(b"verified").unwrap();
        fail_on_this_thread(&[DiskStep::Flush]);

        let published = part.publish();
        fail_on_this_thread(&[]);

        // In place, under its name: an error would make a second `pdrive get` refuse a target
        // that exists.
        assert!(
            matches!(published, Ok(Durability::Unconfirmed { .. })),
            "{published:?}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"verified");
        assert!(!directory.path().join("report.pdf.pdrive-part").exists());
    }

    #[test]
    fn a_file_that_takes_the_name_meanwhile_is_never_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("notes.txt");
        let mut part = PartFile::create(&target).unwrap();
        part.writer().write_all(b"downloaded").unwrap();
        std::fs::write(&target, b"written by the user meanwhile").unwrap();

        assert!(matches!(part.publish(), Err(PublishError::TargetExists(_))));

        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"written by the user meanwhile"
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_discarded_download_leaves_nothing_and_a_leftover_part_file_is_not_reused() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("a.bin");
        let mut part = PartFile::create(&target).unwrap();
        part.writer().write_all(b"unverified").unwrap();

        part.discard();

        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        std::fs::write(directory.path().join("a.bin.pdrive-part"), b"leftover").unwrap();
        assert!(matches!(
            PartFile::create(&target),
            Err(CreatePartError::Exists(_))
        ));
        assert_eq!(
            std::fs::read(directory.path().join("a.bin.pdrive-part")).unwrap(),
            b"leftover"
        );
    }

    #[test]
    fn the_target_name_is_read_back_from_a_swap_file_name() {
        assert_eq!(
            swapped_name("swap-0123456789abcdef-report.pdf"),
            Some("report.pdf")
        );
        assert_eq!(swapped_name("swap-0123456789abcdef-"), None);
        assert_eq!(swapped_name("swap-0123456789abcdeg-report.pdf"), None);
        assert_eq!(swapped_name("swap-0123-report.pdf"), None);
        assert_eq!(swapped_name("part-0123456789abcdef"), None);
    }
}
