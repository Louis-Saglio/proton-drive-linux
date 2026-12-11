//! [`LocalFs`] on the disk, straight from the kernel (`rustix`): paths are walked from the
//! root's descriptor, folder by folder, with `O_NOFOLLOW`; every rename is a `renameat2`
//! (`RENAME_NOREPLACE`, or `RENAME_EXCHANGE` for a replacement) followed by an `fsync` of the
//! folders it touched. The one removal, `DiskFs::remove_temporary`, only reaches
//! `.pdrive/tmp/`.
//!
//! Temporaries in `.pdrive/tmp/` are `part-<16 hex>`, created with `O_EXCL`, mode 0666 minus the
//! umask (the published file gets the mode any new file of the user would). A download that was
//! not exchanged already carries its `swap-` name: it is removed, and if that fails it takes a
//! `part-` name again, since the startup cleanup sends a `swap-` to the XDG trash as a user's
//! version.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use pdrive_engine::{
    ConflictLabel, ConflictTime, LocalExpectation, LocalFileState, LocalInode, LocalPath, NodeKind,
    NodeName, RESERVED_ROOT_NAME, conflict_copy_name,
};
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, fchmod, fsync, mkdirat, openat,
    renameat_with, unlinkat,
};
use rustix::io::Errno;

use super::scan::{
    self, DeviceNumber, Facts, HASH_BUFFER_BYTES, HashPolicy, Hashed, LiveIdentity, LocalScan,
    Mount, ScanError,
};
use super::trash::{LocateTrashError, PutError, XdgTrash};
use super::{
    CleanTemporariesError, Cleanup, CreateDirError, CreateTempError, DiskStep, Durability,
    FolderSnapshot, LocalFs, MoveError, OpenSourceError, PARTIAL_PREFIX, PreviousVersion,
    PublishNewError, Published, RESERVED_ROOT_C_NAME, RenameToConflictCopyError, ReplaceError,
    Replaced, SWAP_PREFIX, SnapshotEntry, StuckLeftover, SyncedVersion, TEMPORARY_FOLDER,
    TrashError, TrashExpectation, Trashed, TrashedLeftover, injected_failure, is_reserved,
    swapped_name,
};

/// Attempts at a free conflict-copy name when names keep appearing meanwhile.
const CONFLICT_NAME_ATTEMPTS: usize = 16;

/// A file in `.pdrive/tmp/` being written.
#[derive(Debug)]
pub struct DiskTemp {
    file: File,
    name: CString,
}

impl Write for DiskTemp {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.file.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// What [`DiskSource`] fails with when the file changed while it was read: the one read error
/// that means "send it again once it is stable" (`SourceChanged`), told apart from a real I/O
/// error by its type, which `std::io::Error` carries.
#[derive(Debug, thiserror::Error)]
#[error("the file changed while it was read")]
pub struct TornRead;

/// A file being read for an upload, through the descriptor that was checked.
#[derive(Debug)]
pub struct DiskSource {
    file: File,
    /// The file as it was opened: at the end of the content, it must still be so.
    opened: scan::Facts,
}

impl Read for DiskSource {
    /// At the end of the content (a read of 0 bytes), the file is checked again through the same
    /// descriptor: written to while it was read (size, mtime or ctime moved), what was read may
    /// mix two versions — a "torn" read (the community client's bug B40). The read then fails, the
    /// upload aborts before its commit, and the next cycle sends the file once it is stable.
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(buffer)?;
        if read == 0 && !buffer.is_empty() {
            let now = scan::statx_of(&self.file).map_err(std::io::Error::from)?;
            let unchanged = scan::facts(&now).is_some_and(|facts| {
                facts.identity == self.opened.identity
                    && facts.size == self.opened.size
                    && facts.modified == self.opened.modified
                    && facts.changed == self.opened.changed
            });
            if !unchanged {
                return Err(std::io::Error::other(TornRead));
            }
        }
        Ok(read)
    }
}

/// The synced folder on the disk.
#[derive(Debug)]
pub struct DiskFs {
    root_path: PathBuf,
    /// Without links, for the trash's `Path=`.
    canonical_root: PathBuf,
    root: OwnedFd,
    /// As read when opened: its device is what keeps every effect on the root's file system.
    root_identity: LiveIdentity,
    temporaries: OwnedFd,
    data_home: PathBuf,
    /// Located at the first need: most cycles trash nothing.
    trash: Option<XdgTrash>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenDiskFsError {
    #[error("the local folder {} is not an absolute path", .0.display())]
    RelativeRoot(PathBuf),
    #[error("cannot open the local folder {}: {source}", .path.display())]
    Root {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot prepare pdrive's temporary folder in {}: {source}", .path.display())]
    Temporaries {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn io_error(error: Errno) -> std::io::Error {
    error.into()
}

/// A name as the kernel takes it.
#[expect(
    clippy::expect_used,
    reason = "a NodeName holds no NUL character: NodeName::new, its only constructor, refuses one"
)]
fn c_name(name: &NodeName) -> CString {
    CString::new(name.as_str()).expect("a NodeName holds no NUL")
}

fn statx_facts(folder: &OwnedFd, name: &CStr) -> Result<Option<Facts>, Errno> {
    match scan::statx_at(folder, name) {
        Ok(stat) => Ok(scan::facts(&stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Sixteen random hexadecimal digits, for the names of temporary files: only `0-9a-f`.
struct RandomHex(String);

fn random_hex() -> Result<RandomHex, getrandom::Error> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)?;
    Ok(RandomHex(random.iter().fold(
        String::with_capacity(16),
        |mut text, byte| {
            use std::fmt::Write as _;
            // Writing to a `String` cannot fail.
            let _ = write!(text, "{byte:02x}");
            text
        },
    )))
}

/// `part-<random>`.
#[expect(
    clippy::expect_used,
    reason = "the prefix is ASCII letters and `-`, a RandomHex hexadecimal digits: no NUL"
)]
fn partial_name(random: &RandomHex) -> CString {
    CString::new(format!("{PARTIAL_PREFIX}{}", random.0)).expect("no NUL in a partial name")
}

/// `swap-<random>-<name>`, within 255 bytes.
#[expect(
    clippy::expect_used,
    reason = "the prefix is ASCII letters and `-`, a RandomHex hexadecimal digits, and a \
              NodeName (a prefix of which is taken) holds no NUL: no NUL"
)]
fn swap_name(random: &RandomHex, target: &NodeName) -> CString {
    let prefix = format!("{SWAP_PREFIX}{}-", random.0);
    let budget = 255_usize.saturating_sub(prefix.len());
    let name = target.as_str();
    let end = (0..=budget.min(name.len()))
        .rev()
        .find(|&index| name.is_char_boundary(index))
        .unwrap_or(0);
    CString::new(format!("{prefix}{}", name.get(..end).unwrap_or("")))
        .expect("no NUL in a swap name")
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct LocatedError(#[from] LocateTrashError);

/// The trash, located at its first need. A free function over the fields, so that the
/// descriptors of `DiskFs` stay usable while the trash is borrowed.
fn located<'t>(
    slot: &'t mut Option<XdgTrash>,
    canonical_root: &Path,
    device: DeviceNumber,
    data_home: &Path,
) -> Result<&'t XdgTrash, LocatedError> {
    let trash = match slot.take() {
        Some(trash) => trash,
        None => XdgTrash::locate(canonical_root, device, data_home)?,
    };
    Ok(slot.insert(trash))
}

/// Why a path cannot be reached from the root.
#[derive(Debug)]
enum OpenParentError {
    /// The path is in `.pdrive/`, pdrive's own folder: never the object of an action.
    Reserved,
    /// A folder on the way is missing, a link, not a folder, or on another file system.
    ParentChanged,
    Io(Errno),
}

impl DiskFs {
    /// The folder holding the last component of `path`, walked from the root without following
    /// a link nor leaving the root's file system; and that component.
    fn open_parent<'p>(
        &self,
        path: &'p LocalPath,
    ) -> Result<(OwnedFd, &'p NodeName, CString), OpenParentError> {
        if is_reserved(path) {
            return Err(OpenParentError::Reserved);
        }
        let Some((name, folders)) = path.components().split_last() else {
            return Err(OpenParentError::ParentChanged);
        };
        let mut folder = openat(
            &self.root,
            c".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(OpenParentError::Io)?;
        for component in folders {
            folder = match scan::open_folder(&folder, &c_name(component)) {
                Ok(next) => next,
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
                    return Err(OpenParentError::ParentChanged);
                }
                Err(error) => return Err(OpenParentError::Io(error)),
            };
            let facts = scan::statx_of(&folder).map_err(OpenParentError::Io)?;
            let same_file_system = scan::facts(&facts).is_some_and(|facts| {
                facts.identity.device == self.root_identity.device && facts.mount == Mount::Inside
            });
            if !same_file_system {
                return Err(OpenParentError::ParentChanged);
            }
        }
        Ok((folder, name, c_name(name)))
    }
}

/// How a precondition on a node held.
enum Checked {
    Holds,
    Differs,
}

/// Pure: whether `facts` are what `expected` describes, on the root's file system (whose device
/// this run read: `root_device`). The expectation holds the inode only (a device number is not
/// stable across boots); the device keeps a mount point that has the same inode number in its own
/// file system from passing.
fn matches_expectation(
    facts: &Facts,
    expected: &LocalExpectation,
    root_device: DeviceNumber,
) -> bool {
    let on_root_file_system = facts.identity.device == root_device && facts.mount == Mount::Inside;
    on_root_file_system
        && match expected {
            LocalExpectation::Folder(identity) => {
                facts.file_type == FileType::Directory && facts.identity.inode == *identity
            }
            LocalExpectation::File(state) => {
                facts.file_type == FileType::RegularFile && facts.file_state() == Some(*state)
            }
        }
}

impl DiskFs {
    /// Opens the synced folder `root` (an absolute path; followed if it is itself a link, as the
    /// scan does) and prepares `.pdrive/tmp/` (0700). `data_home` locates the home trash.
    pub fn open(root: &Path, data_home: &Path) -> Result<Self, OpenDiskFsError> {
        if !root.is_absolute() {
            return Err(OpenDiskFsError::RelativeRoot(root.to_path_buf()));
        }
        let root_error = |source: std::io::Error| OpenDiskFsError::Root {
            path: root.to_path_buf(),
            source,
        };
        let temporaries_error = |source: std::io::Error| OpenDiskFsError::Temporaries {
            path: root.to_path_buf(),
            source,
        };
        let root_folder = openat(
            CWD,
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| root_error(error.into()))?;
        let root_facts = scan::statx_of(&root_folder).map_err(|error| root_error(error.into()))?;
        let root_facts = scan::facts(&root_facts)
            .ok_or_else(|| root_error(std::io::Error::other("the kernel did not describe it")))?;
        let canonical_root = std::fs::canonicalize(root).map_err(root_error)?;

        let reserved = RESERVED_ROOT_C_NAME;
        let temporary = CString::new(TEMPORARY_FOLDER)
            .map_err(|_| temporaries_error(std::io::Error::other("NUL in `tmp`")))?;
        let mut created = false;
        match mkdirat(&root_folder, reserved, Mode::from_raw_mode(0o700)) {
            Ok(()) => created = true,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(temporaries_error(error.into())),
        }
        let pdrive = scan::open_folder(&root_folder, reserved)
            .map_err(|error| temporaries_error(error.into()))?;
        match mkdirat(&pdrive, &temporary, Mode::from_raw_mode(0o700)) {
            Ok(()) => created = true,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(temporaries_error(error.into())),
        }
        let temporaries = scan::open_folder(&pdrive, &temporary)
            .map_err(|error| temporaries_error(error.into()))?;
        // Downloads are readable by this user only until they are published.
        fchmod(&temporaries, Mode::from_raw_mode(0o700))
            .map_err(|error| temporaries_error(error.into()))?;
        let temporaries_stat =
            scan::statx_of(&temporaries).map_err(|error| temporaries_error(error.into()))?;
        let temporaries_facts = scan::facts(&temporaries_stat).ok_or_else(|| {
            temporaries_error(std::io::Error::other("the kernel did not describe it"))
        })?;
        if temporaries_facts.identity.device != root_facts.identity.device
            || temporaries_facts.mount == Mount::Root
        {
            return Err(temporaries_error(std::io::Error::other(
                "it is on another file system than the folder",
            )));
        }
        if created {
            fsync(&pdrive)
                .and_then(|()| fsync(&root_folder))
                .map_err(|error| temporaries_error(error.into()))?;
        }
        Ok(Self {
            root_path: root.to_path_buf(),
            canonical_root,
            root: root_folder,
            root_identity: root_facts.identity,
            temporaries,
            data_home: data_home.to_path_buf(),
            trash: None,
        })
    }

    /// Whether `name` in `folder` is still what `expected` describes.
    fn check(
        &self,
        folder: &OwnedFd,
        name: &CStr,
        expected: &LocalExpectation,
    ) -> Result<Checked, Errno> {
        match statx_facts(folder, name)? {
            Some(facts) if matches_expectation(&facts, expected, self.root_identity.device) => {
                Ok(Checked::Holds)
            }
            _ => Ok(Checked::Differs),
        }
    }

    /// The only removal of the implementation: a name in `.pdrive/tmp/`, never a folder
    /// (`unlinkat` without `AT_REMOVEDIR`).
    fn remove_temporary(&self, name: &CStr) -> Result<(), Errno> {
        if let Some(error) = injected_failure(DiskStep::RemoveTemporary) {
            return Err(error);
        }
        unlinkat(&self.temporaries, name, AtFlags::empty())
    }

    /// A download that was not exchanged, still under its `swap-` name, given up. Left there,
    /// the startup cleanup would take it for a version exchanged out and send it to the XDG
    /// trash; if it cannot be removed, it takes a `part-` name back, which the cleanup removes.
    fn discard_swapped_download(&self, swap: &CStr) {
        if self.remove_temporary(swap).is_ok() {
            return;
        }
        if let Ok(random) = random_hex() {
            // Failing this too, the folder refuses every change: the leftover would reach the
            // trash at the next start, a verified copy of a remote version, never a loss.
            let _ = renameat_with(
                &self.temporaries,
                swap,
                &self.temporaries,
                partial_name(&random),
                RenameFlags::NOREPLACE,
            );
        }
    }

    /// The `fsync` of `folder` and of `.pdrive/tmp/` after a rename between them that already
    /// happened: a failure undoes nothing, it is only a doubt about a power cut.
    fn flush_after_rename(&self, folder: &OwnedFd) -> Durability {
        let flushed = match injected_failure(DiskStep::Flush) {
            Some(error) => Err(error),
            None => fsync(folder).and_then(|()| fsync(&self.temporaries)),
        };
        match flushed {
            Ok(()) => Durability::Durable,
            Err(error) => Durability::Unconfirmed {
                reason: io_error(error).to_string(),
            },
        }
    }

    /// The original place of a path below the root, for the trash's `Path=`.
    fn original(&self, path: &LocalPath) -> PathBuf {
        path.components()
            .iter()
            .fold(self.canonical_root.clone(), |original, component| {
                original.join(component.as_str())
            })
    }

    /// What `folder` holds, recursively, as the snapshot of a folder to trash records it.
    /// `None` when it cannot be read or holds what a snapshot cannot hold.
    fn observe_folder(
        &self,
        folder: &OwnedFd,
        prefix: &[NodeName],
        into: &mut BTreeMap<Vec<NodeName>, SnapshotEntry>,
    ) -> Option<()> {
        // Changed while read, or unreadable: either way, not what a snapshot can be compared to.
        let Ok((children, _)) = scan::list_folder(folder) else {
            return None;
        };
        for child in children {
            let name = std::str::from_utf8(child.name.to_bytes()).ok()?;
            let mut path = prefix.to_vec();
            path.push(NodeName::new(name.to_owned()).ok()?);
            let facts = child.facts;
            let same_file_system =
                facts.identity.device == self.root_identity.device && facts.mount == Mount::Inside;
            let entry = match facts.file_type {
                FileType::Directory if same_file_system => {
                    let below = scan::open_folder(folder, &child.name).ok()?;
                    self.observe_folder(&below, &path, into)?;
                    SnapshotEntry::Folder(facts.identity.inode)
                }
                FileType::RegularFile if same_file_system => {
                    SnapshotEntry::File(facts.file_state()?)
                }
                FileType::RegularFile
                | FileType::Directory
                | FileType::Symlink
                | FileType::Fifo
                | FileType::Socket
                | FileType::CharacterDevice
                | FileType::BlockDevice
                | FileType::Unknown => SnapshotEntry::Other(facts.identity.inode),
            };
            into.insert(path, entry);
        }
        Some(())
    }

    /// Whether `name` in `parent` is still the folder `snapshot` describes, content included.
    fn folder_matches(&self, parent: &OwnedFd, name: &CStr, snapshot: &FolderSnapshot) -> bool {
        let Ok(folder) = scan::open_folder(parent, name) else {
            return false;
        };
        let still = scan::statx_of(&folder)
            .ok()
            .and_then(|stat| scan::facts(&stat))
            .is_some_and(|facts| {
                matches_expectation(
                    &facts,
                    &LocalExpectation::Folder(snapshot.identity()),
                    self.root_identity.device,
                )
            });
        if !still {
            return false;
        }
        let mut found = BTreeMap::new();
        self.observe_folder(&folder, &[], &mut found).is_some() && &found == snapshot.entries()
    }
}

#[derive(Debug, thiserror::Error)]
enum NamesInError {
    #[error("cannot list the folder: {0}")]
    Open(#[source] Errno),
    #[error("cannot read the folder's entries: {0}")]
    Read(#[source] Errno),
}

impl DiskFs {
    /// The names a folder holds, as conflict-copy names are compared with.
    fn names_in(folder: &OwnedFd) -> Result<HashSet<NodeName>, NamesInError> {
        let mut names = HashSet::new();
        for entry in Dir::read_from(folder).map_err(NamesInError::Open)? {
            let entry = entry.map_err(NamesInError::Read)?;
            // A name that is not UTF-8 never equals a candidate, which is.
            if let Ok(name) = std::str::from_utf8(entry.file_name().to_bytes())
                && let Ok(name) = NodeName::new(name.to_owned())
            {
                names.insert(name);
            }
        }
        Ok(names)
    }
}

/// Why [`DiskFs::rename_checked`] did not rename.
enum RenameFailure {
    SourceChanged,
    Taken,
    Reserved,
    ParentChanged,
    Io(Errno),
}

impl DiskFs {
    /// Renames `from` (still as expected) to the free name `to`, durably. The shared core of
    /// moves and conflict copies.
    fn rename_checked(
        &self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), RenameFailure> {
        let unreachable = |error: OpenParentError| match error {
            OpenParentError::Reserved => RenameFailure::Reserved,
            OpenParentError::ParentChanged => RenameFailure::ParentChanged,
            OpenParentError::Io(error) => RenameFailure::Io(error),
        };
        let (from_folder, _, from_name) = self.open_parent(from).map_err(unreachable)?;
        let (to_folder, _, to_name) = self.open_parent(to).map_err(unreachable)?;
        match self
            .check(&from_folder, &from_name, expected)
            .map_err(RenameFailure::Io)?
        {
            Checked::Holds => {}
            Checked::Differs => return Err(RenameFailure::SourceChanged),
        }
        match renameat_with(
            &from_folder,
            &from_name,
            &to_folder,
            &to_name,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {}
            Err(Errno::EXIST) => return Err(RenameFailure::Taken),
            Err(Errno::NOENT) => return Err(RenameFailure::SourceChanged),
            Err(error) => return Err(RenameFailure::Io(error)),
        }
        fsync(&to_folder)
            .and_then(|()| fsync(&from_folder))
            .map_err(RenameFailure::Io)
    }
}

impl LocalFs for DiskFs {
    type Temp = DiskTemp;
    type Source = DiskSource;

    fn scan(&self, policy: &HashPolicy) -> Result<LocalScan, ScanError> {
        scan::scan(&self.root_path, policy)
    }

    fn open_source(
        &mut self,
        path: &LocalPath,
        expected: &LocalFileState,
    ) -> Result<DiskSource, OpenSourceError> {
        let io = |source: std::io::Error| OpenSourceError::Io {
            path: path.clone(),
            source,
        };
        let (folder, _, name) = match self.open_parent(path) {
            Ok(parent) => parent,
            Err(OpenParentError::Reserved) => return Err(OpenSourceError::Reserved(path.clone())),
            Err(OpenParentError::ParentChanged) => {
                return Err(OpenSourceError::ParentChanged(path.clone()));
            }
            Err(OpenParentError::Io(error)) => return Err(io(error.into())),
        };
        // `O_NONBLOCK`: a FIFO put at this name meanwhile must not block the read forever.
        let descriptor = match openat(
            &folder,
            &name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        ) {
            Ok(descriptor) => descriptor,
            Err(Errno::NOENT | Errno::LOOP) => {
                return Err(OpenSourceError::SourceChanged(path.clone()));
            }
            Err(error) => return Err(io(error.into())),
        };
        // Checked on the descriptor that will be read: what is sent is the file that was checked.
        let opened = scan::statx_of(&descriptor).map_err(|error| io(error.into()))?;
        let Some(opened) = scan::facts(&opened).filter(|facts| {
            matches_expectation(
                facts,
                &LocalExpectation::File(*expected),
                self.root_identity.device,
            )
        }) else {
            return Err(OpenSourceError::SourceChanged(path.clone()));
        };
        Ok(DiskSource {
            file: File::from(descriptor),
            opened,
        })
    }

    fn create_temp(&mut self) -> Result<DiskTemp, CreateTempError> {
        // A collision of 64 random bits is not expected; a few attempts cover it anyway.
        for _ in 0..4 {
            let random =
                random_hex().map_err(|error| CreateTempError::Io(std::io::Error::other(error)))?;
            let name = partial_name(&random);
            match openat(
                &self.temporaries,
                &name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o666),
            ) {
                Ok(file) => {
                    return Ok(DiskTemp {
                        file: File::from(file),
                        name,
                    });
                }
                Err(Errno::EXIST) => {}
                Err(error) => return Err(CreateTempError::Io(error.into())),
            }
        }
        Err(CreateTempError::Io(std::io::Error::other(
            "no free name in .pdrive/tmp",
        )))
    }

    fn discard_temp(&mut self, temp: DiskTemp) {
        drop(temp.file);
        let _ = self.remove_temporary(&temp.name);
    }

    fn publish_new(
        &mut self,
        temp: DiskTemp,
        target: &LocalPath,
    ) -> Result<Published, PublishNewError> {
        let io = |source: std::io::Error| PublishNewError::Io {
            path: target.clone(),
            source,
        };
        let written = temp.file.sync_all().map_err(&io).and_then(|()| {
            scan::statx_of(&temp.file)
                .map_err(|error| io(error.into()))
                .and_then(|stat| {
                    scan::facts(&stat)
                        .and_then(|facts| facts.file_state())
                        .ok_or_else(|| io(std::io::Error::other("cannot examine it")))
                })
        });
        let state = match written {
            Ok(state) => state,
            Err(error) => {
                self.discard_temp(temp);
                return Err(error);
            }
        };
        let (folder, _, name) = match self.open_parent(target) {
            Ok(parent) => parent,
            Err(unreachable) => {
                self.discard_temp(temp);
                return Err(match unreachable {
                    OpenParentError::Reserved => PublishNewError::Reserved(target.clone()),
                    OpenParentError::ParentChanged => {
                        PublishNewError::ParentChanged(target.clone())
                    }
                    OpenParentError::Io(error) => io(error.into()),
                });
            }
        };
        if let Err(error) = renameat_with(
            &self.temporaries,
            &temp.name,
            &folder,
            &name,
            RenameFlags::NOREPLACE,
        ) {
            self.discard_temp(temp);
            return Err(if error == Errno::EXIST {
                PublishNewError::Taken(target.clone())
            } else {
                io(error.into())
            });
        }
        // Published: from here on, never an error.
        Ok(Published {
            state,
            durability: self.flush_after_rename(&folder),
        })
    }

    fn replace(
        &mut self,
        temp: DiskTemp,
        target: &LocalPath,
        expected: &SyncedVersion,
        label: &ConflictLabel,
    ) -> Result<Replaced, ReplaceError> {
        let io = |source: std::io::Error| ReplaceError::Io {
            path: target.clone(),
            source,
        };
        let written = temp.file.sync_all().map_err(&io).and_then(|()| {
            scan::statx_of(&temp.file)
                .map_err(|error| io(error.into()))
                .and_then(|stat| {
                    scan::facts(&stat)
                        .and_then(|facts| facts.file_state())
                        .ok_or_else(|| io(std::io::Error::other("cannot examine the download")))
                })
        });
        let state = match written {
            Ok(state) => state,
            Err(error) => {
                self.discard_temp(temp);
                return Err(error);
            }
        };
        let (folder, target_name, name) = match self.open_parent(target) {
            Ok(parent) => parent,
            Err(unreachable) => {
                self.discard_temp(temp);
                return Err(match unreachable {
                    OpenParentError::Reserved => ReplaceError::Reserved(target.clone()),
                    OpenParentError::ParentChanged => ReplaceError::ParentChanged(target.clone()),
                    OpenParentError::Io(error) => io(error.into()),
                });
            }
        };
        // Only a file is ever exchanged: a folder or a link in its place is a change the next
        // cycle plans for.
        match statx_facts(&folder, &name) {
            Ok(Some(facts)) if facts.file_type == FileType::RegularFile => {}
            Ok(_) => {
                self.discard_temp(temp);
                return Err(ReplaceError::TargetChanged(target.clone()));
            }
            Err(error) => {
                self.discard_temp(temp);
                return Err(io(error.into()));
            }
        }
        // Renamed first, so that after a crash a version that left by the exchange is never
        // taken for a partial download (`swap-` goes to the trash, `part-` is removed).
        let swap = match random_hex() {
            Ok(random) => swap_name(&random, target_name),
            Err(error) => {
                self.discard_temp(temp);
                return Err(io(std::io::Error::other(error)));
            }
        };
        if let Err(error) = renameat_with(
            &self.temporaries,
            &temp.name,
            &self.temporaries,
            &swap,
            RenameFlags::NOREPLACE,
        ) {
            self.discard_temp(temp);
            return Err(io(error.into()));
        }
        drop(temp.file);
        // From here on the download is named `swap`: given up, it is discarded from there, never
        // left for the startup cleanup to trash as a version exchanged out.
        if let Err(error) = fsync(&self.temporaries) {
            self.discard_swapped_download(&swap);
            return Err(io(error.into()));
        }
        let exchanged = match injected_failure(DiskStep::Exchange) {
            Some(error) => Err(error),
            None => renameat_with(
                &self.temporaries,
                &swap,
                &folder,
                &name,
                RenameFlags::EXCHANGE,
            ),
        };
        if let Err(error) = exchanged {
            // Nothing was exchanged: `swap` still holds the download.
            self.discard_swapped_download(&swap);
            return Err(if error == Errno::NOENT {
                ReplaceError::TargetChanged(target.clone())
            } else {
                io(error.into())
            });
        }
        // Exchanged: the download is in place, and nothing below is an error any more. The
        // version that left is in `.pdrive/tmp/` under `swap`; it is removed only once proved
        // to be the synced one, signature and content: an edit that kept the size and put the
        // mtime back (`cp -p`, `touch -r`) differs only by its content.
        let mut durability = self.flush_after_rename(&folder);
        let previous = match injected_failure(DiskStep::Examine) {
            Some(error) => Err(error),
            None => statx_facts(&self.temporaries, &swap),
        };
        let proved_unchanged = match (&previous, expected.sha1) {
            (Ok(Some(facts)), Some(recorded))
                if matches_expectation(
                    facts,
                    &LocalExpectation::File(expected.state),
                    self.root_identity.device,
                ) =>
            {
                let mut buffer = vec![0_u8; HASH_BUFFER_BYTES];
                matches!(
                    scan::hash_file(&self.temporaries, &swap, facts, &mut buffer),
                    Hashed::Digest(digest) if digest == recorded
                )
            }
            _ => false,
        };
        if proved_unchanged {
            let previous = match self.remove_temporary(&swap) {
                Ok(()) => PreviousVersion::Removed,
                Err(error) => PreviousVersion::UnchangedLeftInTemporaries {
                    reason: io_error(error).to_string(),
                },
            };
            return Ok(Replaced {
                state,
                previous,
                durability,
            });
        }
        // Edited during the download, or not provably unchanged: kept beside, under a
        // conflict-copy name.
        let kind = match previous {
            Ok(Some(facts)) if facts.file_type == FileType::Directory => NodeKind::Folder,
            _ => NodeKind::File,
        };
        // Names unread are not known taken: the rename below never replaces, and moves on.
        let mut taken = Self::names_in(&folder).unwrap_or_default();
        for _ in 0..CONFLICT_NAME_ATTEMPTS {
            let Some(copy_name) = conflict_copy_name(target_name, kind, label, &taken) else {
                break;
            };
            let copy_c = c_name(&copy_name);
            let mut components = target.components().to_vec();
            components.pop();
            components.push(copy_name.clone());
            let Some(copy) = LocalPath::new(components) else {
                break;
            };
            match renameat_with(
                &self.temporaries,
                &swap,
                &folder,
                &copy_c,
                RenameFlags::NOREPLACE,
            ) {
                Ok(()) => {
                    durability = durability.and(self.flush_after_rename(&folder));
                    return Ok(Replaced {
                        state,
                        previous: PreviousVersion::KeptAsConflictCopy { copy },
                        durability,
                    });
                }
                Err(Errno::EXIST) => {
                    taken.insert(copy_name);
                }
                Err(_) => break,
            }
        }
        // No conflict copy: the XDG trash, or else `.pdrive/tmp/` until the next startup.
        let original = self.original(target);
        let previous = match located(
            &mut self.trash,
            &self.canonical_root,
            self.root_identity.device,
            &self.data_home,
        ) {
            Err(error) => PreviousVersion::LeftInTemporaries {
                reason: error.to_string(),
            },
            Ok(trash) => match trash.put(
                &self.temporaries,
                &swap,
                &original,
                target_name.as_str(),
                label.time,
            ) {
                Ok(trashed_as) => PreviousVersion::Trashed(Trashed { trashed_as }),
                Err(error) => PreviousVersion::LeftInTemporaries {
                    reason: error.to_string(),
                },
            },
        };
        Ok(Replaced {
            state,
            previous,
            durability,
        })
    }

    fn rename_to_conflict_copy(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), RenameToConflictCopyError> {
        self.rename_checked(from, to, expected)
            .map_err(|failure| match failure {
                RenameFailure::SourceChanged => {
                    RenameToConflictCopyError::SourceChanged(from.clone())
                }
                RenameFailure::Taken => RenameToConflictCopyError::Taken(to.clone()),
                RenameFailure::Reserved => RenameToConflictCopyError::Reserved(from.clone()),
                RenameFailure::ParentChanged => {
                    RenameToConflictCopyError::ParentChanged(to.clone())
                }
                RenameFailure::Io(error) => RenameToConflictCopyError::Io {
                    path: from.clone(),
                    source: error.into(),
                },
            })
    }

    fn create_dir(&mut self, path: &LocalPath) -> Result<LocalInode, CreateDirError> {
        let io = |source: std::io::Error| CreateDirError::Io {
            path: path.clone(),
            source,
        };
        let (folder, _, name) =
            self.open_parent(path)
                .map_err(|unreachable| match unreachable {
                    OpenParentError::Reserved => CreateDirError::Reserved(path.clone()),
                    OpenParentError::ParentChanged => CreateDirError::ParentChanged(path.clone()),
                    OpenParentError::Io(error) => io(error.into()),
                })?;
        match mkdirat(&folder, &name, Mode::from_raw_mode(0o777)) {
            Ok(()) => {}
            Err(Errno::EXIST) => return Err(CreateDirError::Taken(path.clone())),
            Err(error) => return Err(io(error.into())),
        }
        fsync(&folder).map_err(|error| io(error.into()))?;
        let created = scan::open_folder(&folder, &name).map_err(|error| io(error.into()))?;
        let stat = scan::statx_of(&created).map_err(|error| io(error.into()))?;
        scan::facts(&stat)
            .map(|facts| facts.identity.inode)
            .ok_or_else(|| io(std::io::Error::other("cannot examine the new folder")))
    }

    fn move_node(
        &mut self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), MoveError> {
        self.rename_checked(from, to, expected)
            .map_err(|failure| match failure {
                RenameFailure::SourceChanged => MoveError::SourceChanged(from.clone()),
                RenameFailure::Taken => MoveError::Taken(to.clone()),
                RenameFailure::Reserved => MoveError::Reserved(from.clone()),
                RenameFailure::ParentChanged => MoveError::ParentChanged(to.clone()),
                RenameFailure::Io(error) => MoveError::Io {
                    path: from.clone(),
                    source: error.into(),
                },
            })
    }

    fn trash(
        &mut self,
        path: &LocalPath,
        expected: &TrashExpectation,
        now: ConflictTime,
    ) -> Result<Trashed, TrashError> {
        let io = |source: std::io::Error| TrashError::Io {
            path: path.clone(),
            source,
        };
        let (folder, node_name, name) =
            self.open_parent(path)
                .map_err(|unreachable| match unreachable {
                    OpenParentError::Reserved => TrashError::Reserved(path.clone()),
                    OpenParentError::ParentChanged => TrashError::ParentChanged(path.clone()),
                    OpenParentError::Io(error) => io(error.into()),
                })?;
        let holds = match expected {
            TrashExpectation::File(state) => matches!(
                self.check(&folder, &name, &LocalExpectation::File(*state)),
                Ok(Checked::Holds)
            ),
            TrashExpectation::Folder(snapshot) => self.folder_matches(&folder, &name, snapshot),
        };
        if !holds {
            return Err(TrashError::Changed(path.clone()));
        }
        let original = self.original(path);
        let trash = located(
            &mut self.trash,
            &self.canonical_root,
            self.root_identity.device,
            &self.data_home,
        )
        .map_err(|error| TrashError::NoTrash {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        match trash.put(&folder, &name, &original, node_name.as_str(), now) {
            Ok(trashed_as) => Ok(Trashed { trashed_as }),
            Err(PutError::Move(source) | PutError::Info(source) | PutError::Sync(source)) => {
                Err(io(source))
            }
            Err(PutError::NoFreeName) => Err(TrashError::NoTrash {
                path: path.clone(),
                reason: "the trash holds too many entries of that name".to_owned(),
            }),
        }
    }

    fn clean_temporaries(&mut self, now: ConflictTime) -> Result<Cleanup, CleanTemporariesError> {
        let mut names: Vec<CString> = Vec::new();
        for entry in
            Dir::read_from(&self.temporaries).map_err(|e| CleanTemporariesError::Io(io_error(e)))?
        {
            let entry = entry.map_err(|e| CleanTemporariesError::Io(io_error(e)))?;
            let name = entry.file_name();
            if name != c"." && name != c".." {
                names.push(name.to_owned());
            }
        }
        let mut cleanup = Cleanup::default();
        let temporaries_path = self
            .canonical_root
            .join(RESERVED_ROOT_NAME)
            .join(TEMPORARY_FOLDER);
        for name in names {
            let temporary = OsString::from(OsStr::from_bytes(name.to_bytes()));
            let text = String::from_utf8_lossy(name.to_bytes()).into_owned();
            let stuck = |reason: String| StuckLeftover {
                temporary: temporary.clone(),
                reason,
            };
            let facts = match statx_facts(&self.temporaries, &name) {
                Ok(Some(facts)) => facts,
                Ok(None) => continue,
                Err(error) => {
                    cleanup.stuck.push(stuck(io_error(error).to_string()));
                    continue;
                }
            };
            if text.starts_with(PARTIAL_PREFIX) && facts.file_type == FileType::RegularFile {
                match self.remove_temporary(&name) {
                    Ok(()) => cleanup.removed_partial += 1,
                    Err(error) => cleanup.stuck.push(stuck(io_error(error).to_string())),
                }
                continue;
            }
            let trash_name = swapped_name(&text).unwrap_or(&text).to_owned();
            let original = temporaries_path.join(OsStr::from_bytes(name.to_bytes()));
            // As text: the reason crosses the port (`StuckLeftover`), the adapter's types do not.
            let put = located(
                &mut self.trash,
                &self.canonical_root,
                self.root_identity.device,
                &self.data_home,
            )
            .map_err(|error| error.to_string())
            .and_then(|trash| {
                trash
                    .put(&self.temporaries, &name, &original, &trash_name, now)
                    .map_err(|error| error.to_string())
            });
            match put {
                Ok(trashed_as) => cleanup.trashed.push(TrashedLeftover {
                    temporary,
                    trashed: Trashed { trashed_as },
                }),
                Err(reason) => cleanup.stuck.push(stuck(reason)),
            }
        }
        Ok(cleanup)
    }
}

/// What a full or failing disk does after a rename that already happened, injected
/// ([`super::fail_on_this_thread`]): the effect is reported done, never as a failure, and
/// nothing of the user's is left in `.pdrive/tmp/` without being said.
#[cfg(test)]
mod tests {
    use pdrive_engine::{DeviceName, LocalEntryKind, LocalName};
    use sha1::Digest as _;

    use super::super::fail_on_this_thread;
    use super::*;

    #[test]
    fn an_expectation_holds_on_the_root_file_system_only() {
        // The expectation names an inode; the same number on another file system,
        // or at a mount point of the same one, is another node.
        let instant = scan::Instant {
            seconds: 1_700_000_000,
            nanoseconds: 0,
        };
        let folder = |device, mount| Facts {
            identity: LiveIdentity {
                device: DeviceNumber(device),
                inode: LocalInode(7),
            },
            file_type: FileType::Directory,
            links: 2,
            size: 0,
            modified: instant,
            changed: instant,
            mount,
        };
        let expected = LocalExpectation::Folder(LocalInode(7));
        let root = DeviceNumber(1);
        assert!(matches_expectation(
            &folder(1, Mount::Inside),
            &expected,
            root
        ));
        assert!(!matches_expectation(
            &folder(2, Mount::Inside),
            &expected,
            root
        ));
        assert!(!matches_expectation(
            &folder(1, Mount::Root),
            &expected,
            root
        ));
        assert!(!matches_expectation(
            &folder(1, Mount::Inside),
            &LocalExpectation::Folder(LocalInode(8)),
            root
        ));
    }

    struct World {
        scratch: tempfile::TempDir,
        fs: DiskFs,
    }

    impl World {
        fn new() -> Self {
            let scratch = tempfile::tempdir().unwrap();
            let root = scratch.path().join("root");
            std::fs::create_dir(&root).unwrap();
            let fs = DiskFs::open(&root, &scratch.path().join("data")).unwrap();
            Self { scratch, fs }
        }

        fn root(&self) -> PathBuf {
            self.scratch.path().join("root")
        }

        fn path(name: &str) -> LocalPath {
            LocalPath::new(vec![NodeName::new(name.to_owned()).unwrap()]).unwrap()
        }

        /// The file `name` at the root, as `synced` records it.
        fn synced(&self, name: &str, content: &[u8]) -> SyncedVersion {
            std::fs::write(self.root().join(name), content).unwrap();
            let scan = self.fs.scan(&HashPolicy::default()).unwrap();
            let entry = scan
                .observation
                .entries()
                .iter()
                .find(|entry| matches!(&entry.name, LocalName::Valid(found) if found.as_str() == name))
                .unwrap();
            let LocalEntryKind::File(file) = &entry.kind else {
                panic!("{entry:?}")
            };
            SyncedVersion {
                state: LocalFileState {
                    identity: entry.identity,
                    signature: file.signature,
                },
                sha1: Some(pdrive_engine::Sha1Digest(
                    sha1::Sha1::digest(content).into(),
                )),
            }
        }

        fn download(&mut self, content: &[u8]) -> DiskTemp {
            let mut temp = self.fs.create_temp().unwrap();
            temp.write_all(content).unwrap();
            temp
        }

        fn temporaries(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.root().join(".pdrive/tmp"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn replace(
            &mut self,
            name: &str,
            expected: &SyncedVersion,
        ) -> Result<Replaced, ReplaceError> {
            let temp = self.download(b"new remote version");
            let label = ConflictLabel {
                device: DeviceName::new("laptop".to_owned()).unwrap(),
                time: ConflictTime::new(2026, 11, 28, 14, 30, 5).unwrap(),
            };
            let replaced = self.fs.replace(temp, &Self::path(name), expected, &label);
            fail_on_this_thread(&[]);
            replaced
        }
    }

    #[test]
    fn a_failed_flush_after_the_exchange_is_a_doubt_not_a_failure() {
        let mut world = World::new();
        let expected = world.synced("a.txt", b"synced version");
        fail_on_this_thread(&[DiskStep::Flush]);

        let replaced = world.replace("a.txt", &expected).unwrap();

        assert!(
            matches!(replaced.durability, Durability::Unconfirmed { .. }),
            "{replaced:?}"
        );
        assert_eq!(replaced.previous, PreviousVersion::Removed);
        assert_eq!(
            std::fs::read(world.root().join("a.txt")).unwrap(),
            b"new remote version"
        );
        assert!(world.temporaries().is_empty());
    }

    #[test]
    fn a_version_that_cannot_be_examined_after_the_exchange_is_kept() {
        let mut world = World::new();
        let expected = world.synced("a.txt", b"synced version");
        fail_on_this_thread(&[DiskStep::Examine]);

        let replaced = world.replace("a.txt", &expected).unwrap();

        // Not provably the synced version: kept beside, never removed nor left unsaid.
        assert!(
            matches!(
                replaced.previous,
                PreviousVersion::KeptAsConflictCopy { .. }
            ),
            "{replaced:?}"
        );
        assert_eq!(
            std::fs::read(
                world
                    .root()
                    .join("a (conflicted copy laptop 2026-11-28 143005).txt")
            )
            .unwrap(),
            b"synced version"
        );
        assert!(world.temporaries().is_empty());
    }

    #[test]
    fn an_unchanged_version_that_cannot_be_removed_is_said_to_be_unchanged() {
        let mut world = World::new();
        let expected = world.synced("a.txt", b"synced version");
        fail_on_this_thread(&[DiskStep::RemoveTemporary]);

        let replaced = world.replace("a.txt", &expected).unwrap();

        assert!(
            matches!(
                replaced.previous,
                PreviousVersion::UnchangedLeftInTemporaries { .. }
            ),
            "{replaced:?}"
        );
        let left = world.temporaries();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].starts_with(SWAP_PREFIX), "{left:?}");
    }

    #[test]
    fn a_download_that_was_not_exchanged_is_never_left_for_the_trash() {
        let mut world = World::new();
        let expected = world.synced("a.txt", b"synced version");
        // The exchange fails, and so does the removal of the download it held.
        fail_on_this_thread(&[DiskStep::Exchange, DiskStep::RemoveTemporary]);

        let refused = world.replace("a.txt", &expected);

        assert!(
            matches!(refused, Err(ReplaceError::Io { .. })),
            "{refused:?}"
        );
        assert_eq!(
            std::fs::read(world.root().join("a.txt")).unwrap(),
            b"synced version"
        );
        // A `swap-` would be taken for the user's version at the next start, and trashed.
        let left = world.temporaries();
        assert!(
            left.iter().all(|name| name.starts_with(PARTIAL_PREFIX)),
            "{left:?}"
        );
        let cleanup = world
            .fs
            .clean_temporaries(ConflictTime::new(2026, 11, 28, 14, 30, 5).unwrap())
            .unwrap();
        assert!(cleanup.trashed.is_empty(), "{cleanup:?}");
        assert!(world.temporaries().is_empty());
    }

    #[test]
    fn a_failed_flush_after_a_publication_is_a_doubt_not_a_failure() {
        let mut world = World::new();
        let temp = world.download(b"remote content");
        fail_on_this_thread(&[DiskStep::Flush]);

        let published = world.fs.publish_new(temp, &World::path("b.txt"));
        fail_on_this_thread(&[]);

        assert!(
            matches!(
                published,
                Ok(Published {
                    durability: Durability::Unconfirmed { .. },
                    ..
                })
            ),
            "{published:?}"
        );
        assert_eq!(
            std::fs::read(world.root().join("b.txt")).unwrap(),
            b"remote content"
        );
        assert!(world.temporaries().is_empty());
    }
}
