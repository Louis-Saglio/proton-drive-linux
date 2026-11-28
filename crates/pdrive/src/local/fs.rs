//! [`LocalFs`] on the disk, straight from the kernel (`rustix`): paths are walked from the
//! root's descriptor, folder by folder, with `O_NOFOLLOW`; every rename is a `renameat2`
//! (`RENAME_NOREPLACE`, or `RENAME_EXCHANGE` for a replacement) followed by an `fsync` of the
//! folders it touched. The one removal, [`DiskFs::remove_temporary`], only reaches
//! `.pdrive/tmp/`.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use pdrive_engine::{
    ConflictLabel, ConflictTime, LocalExpectation, LocalFileState, LocalIdentity, LocalPath,
    NodeKind, NodeName, RESERVED_ROOT_NAME, conflict_copy_name,
};
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, fchmod, fsync, mkdirat, openat,
    renameat_with, unlinkat,
};
use rustix::io::Errno;

use super::scan::{self, Facts, HashPolicy, ListingFailure, LocalScan, ScanError};
use super::trash::{LocateTrashError, PutError, XdgTrash};
use super::{
    CleanTemporariesError, Cleanup, CreateDirError, CreateTempError, FolderSnapshot, LocalFs,
    MoveError, OpenSourceError, PARTIAL_PREFIX, PreviousVersion, PublishNewError,
    RenameToConflictCopyError, ReplaceError, Replaced, SWAP_PREFIX, SnapshotEntry, StuckLeftover,
    TEMPORARY_FOLDER, TrashError, TrashExpectation, Trashed, TrashedLeftover, Unreachable,
    is_reserved, swapped_name,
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
    /// mix two versions — a "torn" read (ARCHITECTURE § 7.1, B40). The read then fails, the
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
                return Err(std::io::Error::other("the file changed while it was read"));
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
    root_identity: LocalIdentity,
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

/// A name as the kernel takes it. Names hold no NUL ([`NodeName`]'s invariant).
fn c_name(name: &NodeName) -> Result<CString, Unreachable> {
    CString::new(name.as_str()).map_err(|_| {
        Unreachable::Io(std::io::Error::other(
            "a name holds a NUL character, which NodeName rules out",
        ))
    })
}

fn statx_facts(folder: &OwnedFd, name: &CStr) -> Result<Option<Facts>, Errno> {
    match scan::statx_at(folder, name) {
        Ok(stat) => Ok(scan::facts(&stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Sixteen random hexadecimal digits, for the names of temporary files.
fn random_hex() -> Result<String, std::io::Error> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(random
        .iter()
        .fold(String::with_capacity(16), |mut text, byte| {
            use std::fmt::Write as _;
            // Writing to a `String` cannot fail.
            let _ = write!(text, "{byte:02x}");
            text
        }))
}

/// `swap-<random>-<name>`, within 255 bytes.
fn swap_name(random: &str, target: &NodeName) -> Result<CString, Unreachable> {
    let prefix = format!("{SWAP_PREFIX}{random}-");
    let budget = 255_usize.saturating_sub(prefix.len());
    let name = target.as_str();
    let end = (0..=budget.min(name.len()))
        .rev()
        .find(|&index| name.is_char_boundary(index))
        .unwrap_or(0);
    CString::new(format!("{prefix}{}", name.get(..end).unwrap_or("")))
        .map_err(|_| Unreachable::Io(std::io::Error::other("a swap name holds a NUL character")))
}

/// The trash, located at its first need. A free function over the fields, so that the
/// descriptors of `DiskFs` stay usable while the trash is borrowed.
fn located<'t>(
    slot: &'t mut Option<XdgTrash>,
    canonical_root: &Path,
    device: u64,
    data_home: &Path,
) -> Result<&'t XdgTrash, LocateTrashError> {
    let trash = match slot.take() {
        Some(trash) => trash,
        None => XdgTrash::locate(canonical_root, device, data_home)?,
    };
    Ok(slot.insert(trash))
}

/// How a precondition on a node held.
enum Checked {
    Holds,
    Differs,
}

/// Pure: whether `facts` are what `expected` describes.
fn matches_expectation(facts: &Facts, expected: &LocalExpectation) -> bool {
    match expected {
        LocalExpectation::Folder(identity) => {
            facts.file_type == FileType::Directory && facts.identity == *identity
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

        let reserved = CString::new(RESERVED_ROOT_NAME)
            .map_err(|_| temporaries_error(std::io::Error::other("NUL in `.pdrive`")))?;
        let temporary = CString::new(TEMPORARY_FOLDER)
            .map_err(|_| temporaries_error(std::io::Error::other("NUL in `tmp`")))?;
        let mut created = false;
        match mkdirat(&root_folder, &reserved, Mode::from_raw_mode(0o700)) {
            Ok(()) => created = true,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(temporaries_error(error.into())),
        }
        let pdrive = scan::open_folder(&root_folder, &reserved)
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
        let temporaries_facts = scan::statx_of(&temporaries)
            .ok()
            .and_then(|stat| scan::facts(&stat))
            .ok_or_else(|| temporaries_error(std::io::Error::other("cannot examine it")))?;
        if temporaries_facts.identity.device != root_facts.identity.device
            || temporaries_facts.mount_root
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

    /// The folder holding the last component of `path`, walked from the root without following
    /// a link nor leaving the root's file system; and that component.
    fn open_parent<'p>(
        &self,
        path: &'p LocalPath,
    ) -> Result<(OwnedFd, &'p NodeName, CString), Unreachable> {
        if is_reserved(path) {
            return Err(Unreachable::Reserved);
        }
        let Some((name, folders)) = path.components().split_last() else {
            return Err(Unreachable::ParentChanged);
        };
        let mut folder = openat(
            &self.root,
            c".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| Unreachable::Io(error.into()))?;
        for component in folders {
            folder = match scan::open_folder(&folder, &c_name(component)?) {
                Ok(next) => next,
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
                    return Err(Unreachable::ParentChanged);
                }
                Err(error) => return Err(Unreachable::Io(error.into())),
            };
            let facts = scan::statx_of(&folder).map_err(|error| Unreachable::Io(error.into()))?;
            let same_file_system = scan::facts(&facts).is_some_and(|facts| {
                facts.identity.device == self.root_identity.device && !facts.mount_root
            });
            if !same_file_system {
                return Err(Unreachable::ParentChanged);
            }
        }
        Ok((folder, name, c_name(name)?))
    }

    /// Whether `name` in `folder` is still what `expected` describes.
    fn check(
        folder: &OwnedFd,
        name: &CStr,
        expected: &LocalExpectation,
    ) -> Result<Checked, Unreachable> {
        match statx_facts(folder, name).map_err(|error| Unreachable::Io(error.into()))? {
            Some(facts) if matches_expectation(&facts, expected) => Ok(Checked::Holds),
            _ => Ok(Checked::Differs),
        }
    }

    /// The only removal of the implementation: a name in `.pdrive/tmp/`, never a folder
    /// (`unlinkat` without `AT_REMOVEDIR`).
    fn remove_temporary(&self, name: &CStr) -> Result<(), Errno> {
        unlinkat(&self.temporaries, name, AtFlags::empty())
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
        let children = match scan::list_folder(folder) {
            Ok((children, _)) => children,
            Err(ListingFailure::Changed | ListingFailure::Unreadable(_)) => return None,
        };
        for child in children {
            let name = std::str::from_utf8(child.name.to_bytes()).ok()?;
            let mut path = prefix.to_vec();
            path.push(NodeName::new(name.to_owned()).ok()?);
            let facts = child.facts;
            let same_file_system =
                facts.identity.device == self.root_identity.device && !facts.mount_root;
            let entry = match facts.file_type {
                FileType::Directory if same_file_system => {
                    let below = scan::open_folder(folder, &child.name).ok()?;
                    self.observe_folder(&below, &path, into)?;
                    SnapshotEntry::Folder(facts.identity)
                }
                FileType::RegularFile if same_file_system => {
                    SnapshotEntry::File(facts.file_state()?)
                }
                _ => SnapshotEntry::Other(facts.identity),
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
        let identity = scan::statx_of(&folder)
            .ok()
            .and_then(|stat| scan::facts(&stat))
            .map(|facts| facts.identity);
        if identity != Some(snapshot.identity()) {
            return false;
        }
        let mut found = BTreeMap::new();
        self.observe_folder(&folder, &[], &mut found).is_some() && &found == snapshot.entries()
    }

    /// The names a folder holds, as conflict-copy names are compared with.
    fn names_in(folder: &OwnedFd) -> Result<HashSet<NodeName>, Errno> {
        let mut names = HashSet::new();
        for entry in Dir::read_from(folder)? {
            let entry = entry?;
            // A name that is not UTF-8 never equals a candidate, which is.
            if let Ok(name) = std::str::from_utf8(entry.file_name().to_bytes())
                && let Ok(name) = NodeName::new(name.to_owned())
            {
                names.insert(name);
            }
        }
        Ok(names)
    }

    /// Renames `from` (still as expected) to the free name `to`, durably. The shared core of
    /// moves and conflict copies.
    fn rename_checked(
        &self,
        from: &LocalPath,
        to: &LocalPath,
        expected: &LocalExpectation,
    ) -> Result<(), RenameFailure> {
        let (from_folder, _, from_name) = self.open_parent(from).map_err(RenameFailure::Path)?;
        let (to_folder, _, to_name) = self.open_parent(to).map_err(RenameFailure::Path)?;
        match Self::check(&from_folder, &from_name, expected).map_err(RenameFailure::Path)? {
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
            Err(error) => return Err(RenameFailure::Path(Unreachable::Io(error.into()))),
        }
        fsync(&to_folder)
            .and_then(|()| fsync(&from_folder))
            .map_err(|error| RenameFailure::Path(Unreachable::Io(error.into())))
    }
}

/// Why [`DiskFs::rename_checked`] did not rename.
enum RenameFailure {
    SourceChanged,
    Taken,
    Path(Unreachable),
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
            Err(Unreachable::Reserved) => return Err(OpenSourceError::Reserved(path.clone())),
            Err(Unreachable::ParentChanged) => {
                return Err(OpenSourceError::ParentChanged(path.clone()));
            }
            Err(Unreachable::Io(source)) => return Err(io(source)),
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
        let Some(opened) = scan::facts(&opened)
            .filter(|facts| matches_expectation(facts, &LocalExpectation::File(*expected)))
        else {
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
            let random = random_hex().map_err(CreateTempError::Io)?;
            let name = CString::new(format!("{PARTIAL_PREFIX}{random}"))
                .map_err(|_| CreateTempError::Io(std::io::Error::other("NUL in a name")))?;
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
    ) -> Result<LocalFileState, PublishNewError> {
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
                    Unreachable::Reserved => PublishNewError::Reserved(target.clone()),
                    Unreachable::ParentChanged => PublishNewError::ParentChanged(target.clone()),
                    Unreachable::Io(source) => io(source),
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
        fsync(&folder)
            .and_then(|()| fsync(&self.temporaries))
            .map_err(|error| io(error.into()))?;
        Ok(state)
    }

    fn replace(
        &mut self,
        temp: DiskTemp,
        target: &LocalPath,
        expected: &LocalFileState,
        label: &ConflictLabel,
    ) -> Result<Replaced, ReplaceError> {
        let io = |source: std::io::Error| ReplaceError::Io {
            path: target.clone(),
            source,
        };
        let written = temp.file.sync_all().map_err(&io).and_then(|()| {
            scan::statx_of(&temp.file)
                .ok()
                .and_then(|stat| scan::facts(&stat))
                .and_then(|facts| facts.file_state())
                .ok_or_else(|| io(std::io::Error::other("cannot examine the download")))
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
                    Unreachable::Reserved => ReplaceError::Reserved(target.clone()),
                    Unreachable::ParentChanged => ReplaceError::ParentChanged(target.clone()),
                    Unreachable::Io(source) => io(source),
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
        let swap = match random_hex()
            .map_err(Unreachable::Io)
            .and_then(|random| swap_name(&random, target_name))
        {
            Ok(swap) => swap,
            Err(Unreachable::Io(source)) => {
                self.discard_temp(temp);
                return Err(io(source));
            }
            Err(Unreachable::Reserved | Unreachable::ParentChanged) => {
                self.discard_temp(temp);
                return Err(ReplaceError::TargetChanged(target.clone()));
            }
        };
        if let Err(error) = renameat_with(
            &self.temporaries,
            &temp.name,
            &self.temporaries,
            &swap,
            RenameFlags::NOREPLACE,
        )
        .and_then(|()| fsync(&self.temporaries))
        {
            self.discard_temp(temp);
            return Err(io(error.into()));
        }
        drop(temp.file);
        match renameat_with(
            &self.temporaries,
            &swap,
            &folder,
            &name,
            RenameFlags::EXCHANGE,
        ) {
            Ok(()) => {}
            Err(error) => {
                // Nothing was exchanged: `swap` still holds the download.
                let _ = self.remove_temporary(&swap);
                return Err(if error == Errno::NOENT {
                    ReplaceError::TargetChanged(target.clone())
                } else {
                    io(error.into())
                });
            }
        }
        // From here on the version that left is in `.pdrive/tmp/` under `swap`: an error leaves
        // it there, for the startup cleanup to trash, never to remove.
        fsync(&folder)
            .and_then(|()| fsync(&self.temporaries))
            .map_err(|error| io(error.into()))?;
        let previous = statx_facts(&self.temporaries, &swap).map_err(|error| io(error.into()))?;
        let unchanged = previous
            .as_ref()
            .is_some_and(|facts| matches_expectation(facts, &LocalExpectation::File(*expected)));
        if unchanged {
            let previous = match self.remove_temporary(&swap) {
                Ok(()) => PreviousVersion::Removed,
                Err(_) => PreviousVersion::LeftInTemporaries,
            };
            return Ok(Replaced { state, previous });
        }
        // Edited during the download: kept beside, under a conflict-copy name.
        let kind = match previous.map(|facts| facts.file_type) {
            Some(FileType::Directory) => NodeKind::Folder,
            _ => NodeKind::File,
        };
        let mut taken = Self::names_in(&folder).unwrap_or_default();
        for _ in 0..CONFLICT_NAME_ATTEMPTS {
            let Some(copy_name) = conflict_copy_name(target_name, kind, label, &taken) else {
                break;
            };
            let Ok(copy_c) = c_name(&copy_name) else {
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
                    fsync(&folder)
                        .and_then(|()| fsync(&self.temporaries))
                        .map_err(|error| io(error.into()))?;
                    let identity = statx_facts(&folder, &copy_c)
                        .ok()
                        .flatten()
                        .map(|facts| facts.identity)
                        .ok_or_else(|| io(std::io::Error::other("the copy vanished")))?;
                    let mut components = target.components().to_vec();
                    components.pop();
                    components.push(copy_name);
                    let copy = LocalPath::new(components)
                        .ok_or_else(|| io(std::io::Error::other("an empty path")))?;
                    return Ok(Replaced {
                        state,
                        previous: PreviousVersion::KeptAsConflictCopy { copy, identity },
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
        let previous = located(
            &mut self.trash,
            &self.canonical_root,
            self.root_identity.device,
            &self.data_home,
        )
        .ok()
        .and_then(|trash| {
            trash
                .put(
                    &self.temporaries,
                    &swap,
                    &original,
                    target_name.as_str(),
                    label.time,
                )
                .ok()
        })
        .map_or(PreviousVersion::LeftInTemporaries, |trashed_as| {
            PreviousVersion::Trashed(Trashed { trashed_as })
        });
        Ok(Replaced { state, previous })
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
                RenameFailure::Path(Unreachable::Reserved) => {
                    RenameToConflictCopyError::Reserved(from.clone())
                }
                RenameFailure::Path(Unreachable::ParentChanged) => {
                    RenameToConflictCopyError::ParentChanged(to.clone())
                }
                RenameFailure::Path(Unreachable::Io(source)) => RenameToConflictCopyError::Io {
                    path: from.clone(),
                    source,
                },
            })
    }

    fn create_dir(&mut self, path: &LocalPath) -> Result<LocalIdentity, CreateDirError> {
        let io = |source: std::io::Error| CreateDirError::Io {
            path: path.clone(),
            source,
        };
        let (folder, _, name) =
            self.open_parent(path)
                .map_err(|unreachable| match unreachable {
                    Unreachable::Reserved => CreateDirError::Reserved(path.clone()),
                    Unreachable::ParentChanged => CreateDirError::ParentChanged(path.clone()),
                    Unreachable::Io(source) => io(source),
                })?;
        match mkdirat(&folder, &name, Mode::from_raw_mode(0o777)) {
            Ok(()) => {}
            Err(Errno::EXIST) => return Err(CreateDirError::Taken(path.clone())),
            Err(error) => return Err(io(error.into())),
        }
        fsync(&folder).map_err(|error| io(error.into()))?;
        let created = scan::open_folder(&folder, &name).map_err(|error| io(error.into()))?;
        scan::statx_of(&created)
            .ok()
            .and_then(|stat| scan::facts(&stat))
            .map(|facts| facts.identity)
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
                RenameFailure::Path(Unreachable::Reserved) => MoveError::Reserved(from.clone()),
                RenameFailure::Path(Unreachable::ParentChanged) => {
                    MoveError::ParentChanged(to.clone())
                }
                RenameFailure::Path(Unreachable::Io(source)) => MoveError::Io {
                    path: from.clone(),
                    source,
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
                    Unreachable::Reserved => TrashError::Reserved(path.clone()),
                    Unreachable::ParentChanged => TrashError::ParentChanged(path.clone()),
                    Unreachable::Io(source) => io(source),
                })?;
        let holds = match expected {
            TrashExpectation::File(state) => matches!(
                Self::check(&folder, &name, &LocalExpectation::File(*state)),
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
