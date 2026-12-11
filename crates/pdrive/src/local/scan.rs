//! The scan of the local folder, the local state of the three states (`docs/DEVELOPER_GUIDE.md §
//! Three states`): a complete and honest observation, where every folder is either entirely listed
//! or `Unknown` with its reason — never a partial listing that would read as deletions (the
//! community client's bugs B55, B196, B217, B221).
//!
//! - Straight from the kernel through file descriptors: each folder is opened relative to its
//!   parent with `O_NOFOLLOW`, each entry examined by `statx` without following links. A symbolic
//!   link is never followed, a mount point (another device, or `STATX_ATTR_MOUNT_ROOT`: bind
//!   mounts of the same file system) never crossed.
//! - **A snapshot or nothing.** A folder's listing counts only if the folder did not change while
//!   it was read (same identity, modification and change times before and after, no entry gone
//!   between `getdents` and `statx`; read again up to three times otherwise). When the whole tree
//!   has been read, every folder is examined again: each must still be as it was when it was
//!   listed. Then there is an instant (that one) when the whole tree was exactly the
//!   observation. Without this, a file moved during the scan from a folder not yet read into one
//!   already read would be in neither listing, and would read as deleted. An inode met twice
//!   (moved the other way), a folder gone or replaced before it was opened, end the walk the same
//!   way. The tree is then walked again, up to three times, and the scan fails rather than give a
//!   torn observation (`ScanError::KeptChanging`: the caller tries again later).
//! - A folder that cannot be read (permissions, I/O) is `Unknown` for its own subtree only; the
//!   root that cannot be read is an error: the observation never claims a complete root it has
//!   not seen.
//! - `.pdrive` at the root belongs to pdrive and is never listed.
//! - SHA-1 only on demand ([`HashPolicy`]), streamed, and only if the file did not change while
//!   it was read (identity, size, modification and change times equal before and after).

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use pdrive_engine::guards::{LocalRootState, RootMarker};
use pdrive_engine::{
    Completeness, ContentSignature, FileSize, HardLinks, HashRequest, InvalidLocalObservation,
    LocalEntry, LocalEntryId, LocalEntryKind, LocalFile, LocalFileBinding, LocalFileState,
    LocalInode, LocalName, LocalObservation, LocalPath, ModificationTime, NodeName,
    RESERVED_ROOT_NAME, Sha1Digest, SyncedFile, SyncedKind, SyncedTree, UnknownReason,
    UnsupportedKind,
};
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, Statx, StatxAttributes, StatxFlags, makedev,
    mkdirat, openat, statx,
};
use rustix::io::Errno;
use sha1::Digest;

use super::RESERVED_ROOT_C_NAME;

/// How many times a folder that changes while it is read is read again.
const LISTING_ATTEMPTS: usize = 3;

/// How many times the whole tree is walked when something moved during a walk.
const WALK_ATTEMPTS: usize = 3;

/// Bytes read at a time while hashing.
pub(crate) const HASH_BUFFER_BYTES: usize = 1024 * 1024;

/// What a scan needs from `statx`; anything less makes the entry's folder `Unknown`.
const REQUIRED_STATX: StatxFlags = StatxFlags::TYPE
    .union(StatxFlags::NLINK)
    .union(StatxFlags::INO)
    .union(StatxFlags::SIZE)
    .union(StatxFlags::MTIME)
    .union(StatxFlags::CTIME);

/// A timestamp of `statx`, to the nanosecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Instant {
    pub(crate) seconds: i64,
    pub(crate) nanoseconds: u32,
}

/// Where an entry stands with respect to the mounts: a mount's root is another file system to
/// the scan, even a bind mount of the same one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mount {
    Root,
    Inside,
}

/// A device number (`st_dev`) as read during this run. Compared within the run only, to keep to
/// the root's file system; never recorded: it is not stable across boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DeviceNumber(pub(crate) u64);

/// Outside the unit tests, the device number the kernel reports.
#[cfg(not(test))]
pub(crate) fn device_number(raw: u64) -> DeviceNumber {
    DeviceNumber(raw)
}

#[cfg(test)]
thread_local! {
    /// Per test thread: added to every device number read, as a reboot can renumber a file
    /// system.
    static DEVICE_SHIFT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn device_number(raw: u64) -> DeviceNumber {
    DeviceNumber(raw.wrapping_add(DEVICE_SHIFT.with(std::cell::Cell::get)))
}

/// From now on, on this thread, every device number read is the kernel's plus `shift`.
#[cfg(test)]
pub(crate) fn shift_devices_on_this_thread(shift: u64) {
    DEVICE_SHIFT.with(|current| current.set(shift));
}

/// A node as the kernel names it during this run: what the scan and the effects compare while
/// they work (the same folder before and after its listing, a file not replaced while it was
/// hashed, a node on the root's file system). Only its inode is recorded or handed to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LiveIdentity {
    pub(crate) device: DeviceNumber,
    pub(crate) inode: LocalInode,
}

/// What the scan learns about one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) identity: LiveIdentity,
    pub(crate) file_type: FileType,
    pub(crate) links: u32,
    pub(crate) size: u64,
    pub(crate) modified: Instant,
    pub(crate) changed: Instant,
    pub(crate) mount: Mount,
}

impl Facts {
    /// What a file is, as the engine and the actions' preconditions compare it.
    pub(crate) fn file_state(&self) -> Option<LocalFileState> {
        ModificationTime::new(self.modified.seconds, self.modified.nanoseconds)
            .ok()
            .map(|modified| LocalFileState {
                identity: self.identity.inode,
                signature: ContentSignature {
                    size: FileSize(self.size),
                    modified,
                },
            })
    }
}

pub(crate) fn facts(stat: &Statx) -> Option<Facts> {
    if !StatxFlags::from_bits_retain(stat.stx_mask).contains(REQUIRED_STATX) {
        return None;
    }
    // A file system that does not report the attribute has no bind mount to hide: the device
    // check still catches the other mounts.
    let mount = if stat
        .stx_attributes_mask
        .contains(StatxAttributes::MOUNT_ROOT)
        && stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT)
    {
        Mount::Root
    } else {
        Mount::Inside
    };
    Some(Facts {
        identity: LiveIdentity {
            device: device_number(makedev(stat.stx_dev_major, stat.stx_dev_minor)),
            inode: LocalInode(stat.stx_ino),
        },
        file_type: FileType::from_raw_mode(stat.stx_mode.into()),
        links: stat.stx_nlink,
        size: stat.stx_size,
        modified: Instant {
            seconds: stat.stx_mtime.tv_sec,
            nanoseconds: stat.stx_mtime.tv_nsec,
        },
        changed: Instant {
            seconds: stat.stx_ctime.tv_sec,
            nanoseconds: stat.stx_ctime.tv_nsec,
        },
        mount,
    })
}

pub(crate) fn statx_at(folder: &OwnedFd, name: &CStr) -> Result<Statx, Errno> {
    statx(folder, name, AtFlags::SYMLINK_NOFOLLOW, REQUIRED_STATX)
}

pub(crate) fn statx_of(descriptor: impl AsFd) -> Result<Statx, Errno> {
    statx(descriptor, c"", AtFlags::EMPTY_PATH, REQUIRED_STATX)
}

/// What an entry is to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Classified {
    Folder,
    File,
    Unsupported(UnsupportedKind),
}

/// Pure: the kind of an entry, given the root's device. `None` for a type the kernel did not
/// tell.
fn classify(facts: &Facts, root_device: DeviceNumber) -> Option<Classified> {
    if facts.identity.device != root_device || facts.mount == Mount::Root {
        return Some(Classified::Unsupported(UnsupportedKind::OtherFileSystem));
    }
    match facts.file_type {
        FileType::Directory => Some(Classified::Folder),
        FileType::RegularFile => Some(Classified::File),
        FileType::Symlink => Some(Classified::Unsupported(UnsupportedKind::Symlink)),
        FileType::Fifo => Some(Classified::Unsupported(UnsupportedKind::Fifo)),
        FileType::Socket => Some(Classified::Unsupported(UnsupportedKind::Socket)),
        FileType::CharacterDevice | FileType::BlockDevice => {
            Some(Classified::Unsupported(UnsupportedKind::Device))
        }
        FileType::Unknown => None,
    }
}

// =============================================================================================
// Listing a folder
// =============================================================================================

/// One entry of a folder, as listed.
pub(crate) struct Child {
    pub(crate) name: CString,
    pub(crate) facts: Facts,
}

/// A folder as it was when listed: if it is still so when the whole scan is done, its listing
/// held all along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    identity: LiveIdentity,
    modified: Instant,
    changed: Instant,
}

impl Stamp {
    fn of(facts: &Facts) -> Self {
        Self {
            identity: facts.identity,
            modified: facts.modified,
            changed: facts.changed,
        }
    }
}

/// Why a folder has no listing.
pub(crate) enum ListFolderError {
    /// It cannot be read (permissions, I/O): a lasting state, reported as `Unknown`.
    Unreadable(UnknownReason),
    /// It changed while it was read: this walk is not a snapshot.
    Changed,
}

/// Reads a whole folder, consistently: see the module's documentation.
pub(crate) fn list_folder(folder: &OwnedFd) -> Result<(Vec<Child>, Stamp), ListFolderError> {
    let unreadable = |what: &str, error: Errno| {
        ListFolderError::Unreadable(UnknownReason(format!(
            "{what}: {}",
            std::io::Error::from(error)
        )))
    };
    let stamp = |folder: &OwnedFd| match statx_of(folder) {
        Ok(stat) => facts(&stat).map(|facts| Stamp::of(&facts)).ok_or_else(|| {
            ListFolderError::Unreadable(UnknownReason(
                "the kernel did not describe the folder".to_owned(),
            ))
        }),
        Err(error) => Err(unreadable("cannot examine the folder", error)),
    };
    for _ in 0..LISTING_ATTEMPTS {
        let before = stamp(folder)?;
        let directory = Dir::read_from(folder).map_err(|error| unreadable("cannot list", error))?;
        let mut children = Vec::new();
        let mut vanished = false;
        for entry in directory {
            let entry = entry.map_err(|error| unreadable("cannot list", error))?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            match statx_at(folder, name) {
                Ok(stat) => {
                    let Some(facts) = facts(&stat) else {
                        return Err(ListFolderError::Unreadable(UnknownReason(format!(
                            "the kernel did not describe {}",
                            OsStr::from_bytes(name.to_bytes()).display()
                        ))));
                    };
                    children.push(Child {
                        name: name.to_owned(),
                        facts,
                    });
                }
                Err(Errno::NOENT) => {
                    vanished = true;
                    break;
                }
                Err(error) => return Err(unreadable("cannot examine an entry", error)),
            }
        }
        let after = stamp(folder)?;
        if !vanished && before == after {
            return Ok((children, after));
        }
    }
    Err(ListFolderError::Changed)
}

// =============================================================================================
// Hashing
// =============================================================================================

/// Which files to hash: a file whose fast signature differs from
/// the one synced for the same inode, or one the previous plan asked for. Hashing anything else
/// would only cost: the engine asks for what it is missing.
#[derive(Debug, Clone, Default)]
pub struct HashPolicy {
    synced: HashSet<(LocalInode, ContentSignature)>,
    synced_identities: HashSet<LocalInode>,
    requested: HashSet<LocalPath>,
}

impl HashPolicy {
    #[must_use]
    pub fn new(synced: &SyncedTree, requests: &[HashRequest]) -> Self {
        let synced: HashSet<_> = synced
            .nodes()
            .iter()
            .filter_map(|node| match &node.kind {
                SyncedKind::File(SyncedFile {
                    local: LocalFileBinding::Bound(state),
                    ..
                }) => Some((state.identity, state.signature)),
                SyncedKind::Folder { .. } | SyncedKind::File(_) => None,
            })
            .collect();
        Self {
            synced_identities: synced.iter().map(|(identity, _)| *identity).collect(),
            synced,
            requested: requests
                .iter()
                .map(|request| request.path.clone())
                .collect(),
        }
    }

    /// Also hashes the files at `paths`: what an interrupted run touched, to verify again — a
    /// download published but not recorded is recognized by its content.
    #[must_use]
    pub fn and_paths(mut self, paths: &[LocalPath]) -> Self {
        self.requested.extend(paths.iter().cloned());
        self
    }

    pub(crate) fn wants(
        &self,
        identity: LocalInode,
        signature: ContentSignature,
        path: impl FnOnce() -> Option<LocalPath>,
    ) -> bool {
        (self.synced_identities.contains(&identity)
            && !self.synced.contains(&(identity, signature)))
            || (!self.requested.is_empty()
                && path().is_some_and(|path| self.requested.contains(&path)))
    }
}

pub(crate) enum Hashed {
    Digest(Sha1Digest),
    /// The file changed (or vanished) between its listing and the end of its reading: no
    /// digest, the next scan sees the new state.
    Changed,
    Failed(UnknownReason),
}

pub(crate) fn hash_file(
    folder: &OwnedFd,
    name: &CStr,
    listed: &Facts,
    buffer: &mut [u8],
) -> Hashed {
    let failed = |what: &str, error: std::io::Error| {
        Hashed::Failed(UnknownReason(format!("{what}: {error}")))
    };
    // `O_NONBLOCK`: had the file been replaced by a FIFO meanwhile, opening it would wait for a
    // writer forever. It changes nothing for a regular file.
    let descriptor = match openat(
        folder,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) {
        Ok(descriptor) => descriptor,
        Err(Errno::NOENT | Errno::LOOP) => return Hashed::Changed,
        Err(error) => return failed("cannot open", error.into()),
    };
    let unchanged = |descriptor: &OwnedFd| {
        statx_of(descriptor)
            .ok()
            .and_then(|stat| facts(&stat))
            .is_some_and(|now| {
                now.identity == listed.identity
                    && now.file_type == FileType::RegularFile
                    && now.size == listed.size
                    && now.modified == listed.modified
                    && now.changed == listed.changed
            })
    };
    if !unchanged(&descriptor) {
        return Hashed::Changed;
    }
    let mut file = File::from(descriptor);
    let mut hasher = sha1::Sha1::new();
    let mut total: u64 = 0;
    loop {
        match file.read(buffer) {
            Ok(0) => break,
            Ok(read) => {
                let Some(bytes) = buffer.get(..read) else {
                    return Hashed::Changed;
                };
                hasher.update(bytes);
                total = total.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return failed("cannot read", error),
        }
    }
    let descriptor = OwnedFd::from(file);
    if total != listed.size || !unchanged(&descriptor) {
        return Hashed::Changed;
    }
    Hashed::Digest(Sha1Digest(hasher.finalize().into()))
}

// =============================================================================================
// The scan
// =============================================================================================

/// A file whose content could not be read: its SHA-1 is unknown, and stays so until it can be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashFailure {
    pub entry: LocalEntryId,
    pub reason: UnknownReason,
}

/// The local folder as it is now.
#[derive(Debug, Clone)]
pub struct LocalScan {
    /// The root that was scanned: the folder's identity and marker were read through the same
    /// descriptor as its content.
    pub root: LocalInode,
    pub marker: Option<RootMarker>,
    pub observation: LocalObservation,
    pub hash_failures: Vec<HashFailure>,
}

impl LocalScan {
    /// For the root guard (`pdrive_engine::guards::check_roots`).
    #[must_use]
    pub fn root_state(&self) -> LocalRootState {
        LocalRootState::Present {
            identity: self.root,
            marker: self.marker.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The guard's `LocalRootState::Missing`.
    #[error("the local folder {} does not exist", .0.display())]
    RootMissing(PathBuf),
    #[error("{} is not a folder", .0.display())]
    RootNotFolder(PathBuf),
    #[error("cannot read the local folder {}: {}", .path.display(), .reason.0)]
    RootUnreadable {
        path: PathBuf,
        reason: UnknownReason,
    },
    #[error("cannot read the marker of the local folder {}: {source}", .path.display())]
    Marker {
        path: PathBuf,
        #[source]
        source: ReadMarkerError,
    },
    /// Entries kept moving during every walk: no snapshot could be taken (try again later).
    #[error(
        "the local folder {} kept changing while it was scanned (last at `{moving}`)",
        .path.display()
    )]
    KeptChanging { path: PathBuf, moving: String },
    /// A bug of the scan: what it built breaks the engine's contract.
    #[error("the scan of {} is inconsistent: {source}", .path.display())]
    Inconsistent {
        path: PathBuf,
        #[source]
        source: pdrive_engine::InvalidLocalObservation,
    },
}

/// A folder whose children are still to be read.
struct PendingFolder {
    entry: LocalEntryId,
    name: CString,
    identity: LiveIdentity,
    /// From the root, for the final check.
    relative: Vec<u8>,
    /// `None` below a name that is not UTF-8: no `LocalPath` reaches it.
    path: Option<Vec<NodeName>>,
}

/// An open folder and its subfolders still to visit.
struct Frame {
    descriptor: OwnedFd,
    pending: std::vec::IntoIter<PendingFolder>,
}

/// A listed folder's children: their entries, the folders to visit, the files to maybe hash.
struct Listed {
    entries: Vec<LocalEntry>,
    folders: Vec<PendingFolder>,
    files: Vec<(LocalEntryId, CString, Facts)>,
}

fn child_path(parent: Option<&Vec<NodeName>>, name: &LocalName) -> Option<Vec<NodeName>> {
    match (name, parent) {
        (LocalName::Valid(name), Some(parent)) => {
            let mut path = parent.clone();
            path.push(name.clone());
            Some(path)
        }
        _ => None,
    }
}

fn child_relative(parent: &[u8], name: &CStr) -> Vec<u8> {
    let mut relative = Vec::with_capacity(parent.len() + 1 + name.to_bytes().len());
    if !parent.is_empty() {
        relative.extend_from_slice(parent);
        relative.push(b'/');
    }
    relative.extend_from_slice(name.to_bytes());
    relative
}

/// Where a folder's children go in the observation.
struct Placement<'a> {
    parent: Option<LocalEntryId>,
    relative: &'a [u8],
    path: Option<&'a Vec<NodeName>>,
    first_id: usize,
}

/// Why a folder's listing gives no entries.
enum EntriesOfError {
    /// An entry the engine cannot hold: a lasting state, reported as `Unknown`.
    Unreadable(UnknownReason),
    /// An inode met twice: something moved during the walk, which is not a snapshot.
    Changed,
}

/// Turns a folder's listing into entries. Pure apart from `seen`, the identities already met.
fn entries_of(
    children: Vec<Child>,
    placement: &Placement<'_>,
    root_device: DeviceNumber,
    seen: &mut HashSet<LocalInode>,
) -> Result<Listed, EntriesOfError> {
    let unreadable = |reason: &str| EntriesOfError::Unreadable(UnknownReason(reason.to_owned()));
    let mut listed = Listed {
        entries: Vec::with_capacity(children.len()),
        folders: Vec::new(),
        files: Vec::new(),
    };
    let mut met = Vec::with_capacity(children.len());
    for child in children {
        if placement.parent.is_none() && child.name.to_bytes() == RESERVED_ROOT_NAME.as_bytes() {
            continue;
        }
        let name = match String::from_utf8(child.name.to_bytes().to_vec()) {
            Err(_) => LocalName::NotUtf8,
            // Linux names are 1 to 255 bytes, without `/` nor NUL, `.` and `..` skipped: a
            // refusal here means something unexpected, and nothing in the folder is deduced.
            Ok(text) => LocalName::Valid(
                NodeName::new(text).map_err(|_| unreadable("an entry has an unexpected name"))?,
            ),
        };
        let Some(classified) = classify(&child.facts, root_device) else {
            return Err(unreadable("an entry is of a type the kernel did not tell"));
        };
        let id = LocalEntryId(placement.first_id + listed.entries.len());
        let kind = match classified {
            Classified::Folder => {
                listed.folders.push(PendingFolder {
                    entry: id,
                    relative: child_relative(placement.relative, &child.name),
                    name: child.name,
                    identity: child.facts.identity,
                    path: child_path(placement.path, &name),
                });
                LocalEntryKind::Folder(Completeness::Complete)
            }
            Classified::File => {
                let modified = ModificationTime::new(
                    child.facts.modified.seconds,
                    child.facts.modified.nanoseconds,
                )
                .map_err(|_| unreadable("an entry has an invalid modification time"))?;
                let links = if child.facts.links > 1 {
                    HardLinks::Multiple
                } else {
                    HardLinks::Single
                };
                listed.files.push((id, child.name, child.facts));
                LocalEntryKind::File(LocalFile {
                    signature: ContentSignature {
                        size: FileSize(child.facts.size),
                        modified,
                    },
                    links,
                    sha1: None,
                })
            }
            Classified::Unsupported(kind) => LocalEntryKind::Unsupported(kind),
        };
        // Everything but a mount point is on the root's file system, where the inode alone names
        // a node; a mount point's inode is numbered by its own file system.
        let shared = matches!(
            kind,
            LocalEntryKind::File(LocalFile {
                links: HardLinks::Multiple,
                ..
            }) | LocalEntryKind::Unsupported(UnsupportedKind::OtherFileSystem)
        );
        if !shared {
            met.push(child.facts.identity.inode);
        }
        listed.entries.push(LocalEntry {
            parent: placement.parent,
            name,
            identity: child.facts.identity.inode,
            kind,
        });
    }
    // An inode already met (or met twice here) was moved during the walk from a folder already
    // read: this walk is not a snapshot.
    let mut fresh = HashSet::with_capacity(met.len());
    if met
        .iter()
        .any(|identity| seen.contains(identity) || !fresh.insert(*identity))
    {
        return Err(EntriesOfError::Changed);
    }
    seen.extend(fresh);
    Ok(listed)
}

pub(crate) fn open_folder(parent: &OwnedFd, name: &CStr) -> Result<OwnedFd, Errno> {
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

#[derive(Debug, thiserror::Error)]
pub enum ReadMarkerError {
    #[error(transparent)]
    OpenFolder(std::io::Error),
    #[error(transparent)]
    OpenMarker(std::io::Error),
    #[error(transparent)]
    Read(std::io::Error),
}

/// `.pdrive/root-id` read through the root's descriptor; `None` if absent, or if `.pdrive` or the
/// marker is not what pdrive writes (a link, a folder).
fn read_marker(root: &OwnedFd) -> Result<Option<RootMarker>, ReadMarkerError> {
    let pdrive = match open_folder(root, RESERVED_ROOT_C_NAME) {
        Ok(folder) => folder,
        Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => return Ok(None),
        Err(error) => return Err(ReadMarkerError::OpenFolder(error.into())),
    };
    let marker = match openat(
        &pdrive,
        c"root-id",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) {
        Ok(marker) => marker,
        Err(Errno::NOENT | Errno::LOOP) => return Ok(None),
        Err(error) => return Err(ReadMarkerError::OpenMarker(error.into())),
    };
    let mut content = Vec::new();
    // A marker is 33 bytes; whatever is larger is not ours, and is not read whole.
    File::from(marker)
        .take(256)
        .read_to_end(&mut content)
        .map_err(ReadMarkerError::Read)?;
    let text = String::from_utf8_lossy(&content);
    Ok(Some(RootMarker(
        text.strip_suffix('\n').unwrap_or(&text).to_owned(),
    )))
}

/// The digests already computed, by file state: a walk done again does not read again a file
/// that did not change.
type DigestCache = HashMap<(LiveIdentity, u64, Instant, Instant), Sha1Digest>;

/// What one walk of the tree gave.
enum Walk {
    /// Every folder was as listed until the end: the observation is a snapshot.
    Snapshot {
        entries: Vec<LocalEntry>,
        hash_failures: Vec<HashFailure>,
    },
    /// Something moved meanwhile, here (relative to the root, lossy, for the message).
    Moving(String),
}

/// Why the root itself cannot be read.
enum WalkError {
    /// Its listing, or an entry in it the engine cannot hold.
    Unreadable(UnknownReason),
    /// Its descriptor cannot be duplicated for the walk.
    Duplicate(Errno),
}

/// One walk of the tree from the open root.
fn walk(
    root: &OwnedFd,
    root_facts: &Facts,
    policy: &HashPolicy,
    digests: &mut DigestCache,
    buffer: &mut [u8],
) -> Result<Walk, WalkError> {
    let moving = |relative: &[u8]| Walk::Moving(String::from_utf8_lossy(relative).into_owned());
    let root_device = root_facts.identity.device;
    let mut seen = HashSet::from([root_facts.identity.inode]);
    let mut entries: Vec<LocalEntry> = Vec::new();
    let mut hash_failures = Vec::new();
    // Every folder listed, with its state then, for the final check.
    let mut stamps: Vec<(Vec<u8>, Stamp)> = Vec::new();
    let mut hash_files = |descriptor: &OwnedFd,
                          folder_path: Option<&Vec<NodeName>>,
                          files: Vec<(LocalEntryId, CString, Facts)>,
                          entries: &mut Vec<LocalEntry>| {
        for (id, name, facts) in files {
            let Some(LocalEntry {
                name: entry_name,
                kind: LocalEntryKind::File(file),
                ..
            }) = entries.get_mut(id.0)
            else {
                continue;
            };
            if !policy.wants(facts.identity.inode, file.signature, || {
                child_path(folder_path, entry_name).and_then(LocalPath::new)
            }) {
                continue;
            }
            let key = (facts.identity, facts.size, facts.modified, facts.changed);
            if let Some(digest) = digests.get(&key) {
                file.sha1 = Some(*digest);
                continue;
            }
            match hash_file(descriptor, &name, &facts, buffer) {
                Hashed::Digest(digest) => {
                    digests.insert(key, digest);
                    file.sha1 = Some(digest);
                }
                Hashed::Changed => {}
                Hashed::Failed(reason) => hash_failures.push(HashFailure { entry: id, reason }),
            }
        }
    };

    let (children, stamp) = match list_folder(root) {
        Ok(listing) => listing,
        Err(ListFolderError::Unreadable(reason)) => return Err(WalkError::Unreadable(reason)),
        Err(ListFolderError::Changed) => return Ok(moving(b"")),
    };
    if stamp.identity != root_facts.identity {
        return Ok(moving(b""));
    }
    stamps.push((Vec::new(), stamp));
    let root_path = Vec::new();
    let placement = Placement {
        parent: None,
        relative: b"",
        path: Some(&root_path),
        first_id: 0,
    };
    let listed = match entries_of(children, &placement, root_device, &mut seen) {
        Ok(listed) => listed,
        Err(EntriesOfError::Unreadable(reason)) => return Err(WalkError::Unreadable(reason)),
        Err(EntriesOfError::Changed) => return Ok(moving(b"")),
    };
    entries.extend(listed.entries);
    hash_files(root, Some(&root_path), listed.files, &mut entries);
    // The root's descriptor is the caller's: the first frame holds a duplicate.
    let root_copy = rustix::io::dup(root).map_err(WalkError::Duplicate)?;
    let mut stack = vec![Frame {
        descriptor: root_copy,
        pending: listed.folders.into_iter(),
    }];

    while let Some(frame) = stack.last_mut() {
        let Some(folder) = frame.pending.next() else {
            stack.pop();
            continue;
        };
        let descriptor = match open_folder(&frame.descriptor, &folder.name) {
            Ok(descriptor) => descriptor,
            // Gone, or replaced by a link or a file, since its parent was listed.
            Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => {
                return Ok(moving(&folder.relative));
            }
            Err(error) => {
                if let Some(entry) = entries.get_mut(folder.entry.0) {
                    entry.kind = LocalEntryKind::Folder(Completeness::Unknown(UnknownReason(
                        format!("cannot open: {}", std::io::Error::from(error)),
                    )));
                }
                continue;
            }
        };
        let unreadable = match list_folder(&descriptor) {
            Ok((children, stamp)) => {
                if stamp.identity != folder.identity {
                    return Ok(moving(&folder.relative));
                }
                let placement = Placement {
                    parent: Some(folder.entry),
                    relative: &folder.relative,
                    path: folder.path.as_ref(),
                    first_id: entries.len(),
                };
                match entries_of(children, &placement, root_device, &mut seen) {
                    Ok(listed) => {
                        entries.extend(listed.entries);
                        hash_files(
                            &descriptor,
                            folder.path.as_ref(),
                            listed.files,
                            &mut entries,
                        );
                        stamps.push((folder.relative, stamp));
                        stack.push(Frame {
                            descriptor,
                            pending: listed.folders.into_iter(),
                        });
                        continue;
                    }
                    Err(EntriesOfError::Changed) => return Ok(moving(&folder.relative)),
                    Err(EntriesOfError::Unreadable(reason)) => reason,
                }
            }
            Err(ListFolderError::Changed) => return Ok(moving(&folder.relative)),
            Err(ListFolderError::Unreadable(reason)) => reason,
        };
        if let Some(entry) = entries.get_mut(folder.entry.0) {
            entry.kind = LocalEntryKind::Folder(Completeness::Unknown(unreadable));
        }
    }

    // The final check (module documentation): each folder still as it was when listed.
    for (relative, stamp) in &stamps {
        let now = if relative.is_empty() {
            statx_of(root)
        } else {
            match CString::new(relative.as_slice()) {
                Ok(relative) => statx_at(root, &relative),
                Err(_) => return Ok(moving(relative)),
            }
        };
        let unchanged = now
            .ok()
            .and_then(|stat| facts(&stat))
            .is_some_and(|now| Stamp::of(&now) == *stamp);
        if !unchanged {
            return Ok(moving(relative));
        }
    }
    Ok(Walk::Snapshot {
        entries,
        hash_failures,
    })
}

/// Scans the local folder `root` (followed if it is itself a symbolic link: the guard checks its
/// identity), hashing what `policy` asks for.
pub fn scan(root: &Path, policy: &HashPolicy) -> Result<LocalScan, ScanError> {
    let unreadable = |reason: UnknownReason| ScanError::RootUnreadable {
        path: root.to_path_buf(),
        reason,
    };
    let root_descriptor = match openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(descriptor) => descriptor,
        Err(Errno::NOENT) => return Err(ScanError::RootMissing(root.to_path_buf())),
        Err(Errno::NOTDIR) => return Err(ScanError::RootNotFolder(root.to_path_buf())),
        Err(error) => {
            return Err(unreadable(UnknownReason(
                std::io::Error::from(error).to_string(),
            )));
        }
    };
    let root_stat = statx_of(&root_descriptor).map_err(|error| {
        unreadable(UnknownReason(format!(
            "cannot examine it: {}",
            std::io::Error::from(error)
        )))
    })?;
    let root_facts = facts(&root_stat)
        .ok_or_else(|| unreadable(UnknownReason("cannot examine it".to_owned())))?;
    let marker = read_marker(&root_descriptor).map_err(|source| ScanError::Marker {
        path: root.to_path_buf(),
        source,
    })?;

    let mut digests = DigestCache::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_BYTES];
    let mut moving = String::new();
    for _ in 0..WALK_ATTEMPTS {
        let walked = walk(
            &root_descriptor,
            &root_facts,
            policy,
            &mut digests,
            &mut buffer,
        )
        .map_err(|error| match error {
            WalkError::Unreadable(reason) => unreadable(reason),
            WalkError::Duplicate(error) => unreadable(UnknownReason(format!(
                "cannot read it: {}",
                std::io::Error::from(error)
            ))),
        })?;
        match walked {
            Walk::Snapshot {
                entries,
                hash_failures,
            } => match LocalObservation::new(entries) {
                Ok(observation) => {
                    return Ok(LocalScan {
                        root: root_facts.identity.inode,
                        marker,
                        observation,
                        hash_failures,
                    });
                }
                // The walk lets an inode met again pass when the second entry is hard-linked;
                // if the first was met with a single link, a hard link was made during the walk
                // (the folders' final check does not see a file's link count change). Walked
                // again, like any other change caught during the walk.
                Err(InvalidLocalObservation::DuplicateIdentity(_)) => {
                    "a hard link made during the scan".clone_into(&mut moving);
                }
                Err(source) => {
                    return Err(ScanError::Inconsistent {
                        path: root.to_path_buf(),
                        source,
                    });
                }
            },
            Walk::Moving(relative) => moving = relative,
        }
    }
    Err(ScanError::KeptChanging {
        path: root.to_path_buf(),
        moving,
    })
}

// =============================================================================================
// The root marker
// =============================================================================================

#[derive(Debug, thiserror::Error)]
pub enum CreateRootMarkerError {
    #[error("cannot open the local folder {}: {source}", .path.display())]
    OpenRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is already set up for pdrive (it has a .pdrive/root-id marker)", .0.display())]
    AlreadyMarked(PathBuf),
    #[error("cannot draw a random identifier: {0}")]
    Random(#[source] getrandom::Error),
    #[error("cannot write the marker of {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Writes `.pdrive/root-id` (128 random bits in hexadecimal), durably, never over an existing
/// marker; `.pdrive/` is created 0700 if needed. At `pdrive init`: the marker is then recorded
/// in the settings.
pub fn create_root_marker(root: &Path) -> Result<RootMarker, CreateRootMarkerError> {
    let write = |source: std::io::Error| CreateRootMarkerError::Write {
        path: root.to_path_buf(),
        source,
    };
    let root_descriptor = openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| CreateRootMarkerError::OpenRoot {
        path: root.to_path_buf(),
        source: error.into(),
    })?;
    match mkdirat(
        &root_descriptor,
        RESERVED_ROOT_C_NAME,
        Mode::from_raw_mode(0o700),
    ) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(write(error.into())),
    }
    // Refuses a `.pdrive` that is a link or not a folder.
    let pdrive =
        open_folder(&root_descriptor, RESERVED_ROOT_C_NAME).map_err(|error| write(error.into()))?;
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(CreateRootMarkerError::Random)?;
    let marker = random
        .iter()
        .fold(String::with_capacity(32), |mut marker, byte| {
            use std::fmt::Write as _;
            // Writing to a `String` cannot fail.
            let _ = write!(marker, "{byte:02x}");
            marker
        });
    let file = match openat(
        &pdrive,
        c"root-id",
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    ) {
        Ok(file) => file,
        Err(Errno::EXIST) => {
            return Err(CreateRootMarkerError::AlreadyMarked(root.to_path_buf()));
        }
        Err(error) => return Err(write(error.into())),
    };
    let mut file = File::from(file);
    file.write_all(format!("{marker}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(write)?;
    // The marker's name, then `.pdrive`'s, must survive a crash too.
    File::from(pdrive)
        .sync_all()
        .and_then(|()| File::from(root_descriptor).sync_all())
        .map_err(write)?;
    Ok(RootMarker(marker))
}

/// What one component of a path is now, classified as the scan classifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundLocal {
    Folder(LocalInode),
    File {
        state: LocalFileState,
        links: HardLinks,
    },
    /// What the sync holds neither as a file nor as a folder: a link, a device, another file
    /// system.
    Other,
}

/// A path as it is now on the disk: the root's inode, then each component from the root
/// down, up to the first one that is absent (not listed) or not a folder (listed, last).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAlong {
    pub root: LocalInode,
    pub found: Vec<FoundLocal>,
}

#[derive(Debug, thiserror::Error)]
pub enum LookAlongError {
    #[error("cannot open the local folder: {0}")]
    Root(#[source] std::io::Error),
    #[error("cannot examine the path: {0}")]
    Examine(#[source] std::io::Error),
    #[error("the kernel did not tell what an entry of the path is")]
    Untold,
}

/// Looks at each component of `path` below `root`, through descriptors and without following
/// links, as the scan does (the root itself is followed, as the scan does). Only an absent
/// entry ends the walk quietly; anything else that fails is an error, which the caller takes for
/// a change.
pub fn look_along(root: &Path, path: &LocalPath) -> Result<FoundAlong, LookAlongError> {
    let mut folder = openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| LookAlongError::Root(error.into()))?;
    let root_facts = statx_of(&folder)
        .map_err(|error| LookAlongError::Root(error.into()))
        .and_then(|stat| facts(&stat).ok_or(LookAlongError::Untold))?;
    let root_device = root_facts.identity.device;
    let mut found = Vec::new();
    for name in path.components() {
        let name = CString::new(name.as_str()).map_err(|_| LookAlongError::Untold)?;
        let entry = match statx_at(&folder, &name) {
            Ok(stat) => facts(&stat).ok_or(LookAlongError::Untold)?,
            Err(Errno::NOENT) => break,
            Err(error) => return Err(LookAlongError::Examine(error.into())),
        };
        match classify(&entry, root_device).ok_or(LookAlongError::Untold)? {
            Classified::Folder => {
                // What is below is read through this very folder, whatever replaces its name
                // meanwhile: the identity is the opened folder's.
                let opened = open_folder(&folder, &name)
                    .map_err(|error| LookAlongError::Examine(error.into()))?;
                let opened_facts = statx_of(&opened)
                    .map_err(|error| LookAlongError::Examine(error.into()))
                    .and_then(|stat| facts(&stat).ok_or(LookAlongError::Untold))?;
                if classify(&opened_facts, root_device) != Some(Classified::Folder) {
                    found.push(FoundLocal::Other);
                    break;
                }
                found.push(FoundLocal::Folder(opened_facts.identity.inode));
                folder = opened;
            }
            Classified::File => {
                let state = entry.file_state().ok_or(LookAlongError::Untold)?;
                let links = if entry.links > 1 {
                    HardLinks::Multiple
                } else {
                    HardLinks::Single
                };
                found.push(FoundLocal::File { state, links });
                break;
            }
            Classified::Unsupported(_) => {
                found.push(FoundLocal::Other);
                break;
            }
        }
    }
    Ok(FoundAlong {
        root: root_facts.identity.inode,
        found,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RootIdentityError {
    #[error(transparent)]
    Open(std::io::Error),
    #[error(transparent)]
    Examine(std::io::Error),
    #[error("cannot examine it")]
    Untold,
}

/// The inode of the folder `root` (followed if it is a link, as the scan does), as the scan
/// reports it: what `pdrive init` records for the root guard (with the marker; its device is not
/// recorded, being renumbered at will across boots).
pub fn root_identity(root: &Path) -> Result<LocalInode, RootIdentityError> {
    let descriptor = openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| RootIdentityError::Open(error.into()))?;
    let stat = statx_of(&descriptor).map_err(|error| RootIdentityError::Examine(error.into()))?;
    facts(&stat)
        .map(|facts| facts.identity.inode)
        .ok_or(RootIdentityError::Untold)
}

#[derive(Debug, thiserror::Error)]
pub enum RootMarkerError {
    #[error(transparent)]
    Open(std::io::Error),
    #[error(transparent)]
    Read(ReadMarkerError),
}

/// The marker `.pdrive/root-id` of the folder `root`, as the scan reads it; `None` if there is
/// none. For `pdrive reset`, which records again the folder found at the synced path.
pub fn root_marker(root: &Path) -> Result<Option<RootMarker>, RootMarkerError> {
    let descriptor = openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| RootMarkerError::Open(error.into()))?;
    read_marker(&descriptor).map_err(RootMarkerError::Read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts_of(file_type: FileType, device: u64, inode: u64, links: u32) -> Facts {
        let instant = Instant {
            seconds: 0,
            nanoseconds: 0,
        };
        Facts {
            identity: LiveIdentity {
                device: DeviceNumber(device),
                inode: LocalInode(inode),
            },
            file_type,
            links,
            size: 0,
            modified: instant,
            changed: instant,
            mount: Mount::Inside,
        }
    }

    #[test]
    fn every_kind_of_entry_is_classified_and_mounts_are_never_crossed() {
        let root = 42;
        let classify = |facts: &Facts, root: u64| classify(facts, DeviceNumber(root));
        for (file_type, expected) in [
            (FileType::Directory, Classified::Folder),
            (FileType::RegularFile, Classified::File),
            (
                FileType::Symlink,
                Classified::Unsupported(UnsupportedKind::Symlink),
            ),
            (
                FileType::Fifo,
                Classified::Unsupported(UnsupportedKind::Fifo),
            ),
            (
                FileType::Socket,
                Classified::Unsupported(UnsupportedKind::Socket),
            ),
            (
                FileType::CharacterDevice,
                Classified::Unsupported(UnsupportedKind::Device),
            ),
            (
                FileType::BlockDevice,
                Classified::Unsupported(UnsupportedKind::Device),
            ),
        ] {
            assert_eq!(
                classify(&facts_of(file_type, root, 7, 1), root),
                Some(expected)
            );
            // Another device, or a bind mount of the same one: never entered, never synced.
            assert_eq!(
                classify(&facts_of(file_type, root + 1, 7, 1), root),
                Some(Classified::Unsupported(UnsupportedKind::OtherFileSystem))
            );
            let bind_mount = Facts {
                mount: Mount::Root,
                ..facts_of(file_type, root, 7, 1)
            };
            assert_eq!(
                classify(&bind_mount, root),
                Some(Classified::Unsupported(UnsupportedKind::OtherFileSystem))
            );
        }
        assert_eq!(
            classify(&facts_of(FileType::Unknown, root, 7, 1), root),
            None
        );
    }

    fn child(name: &CStr, facts: Facts) -> Child {
        Child {
            name: name.to_owned(),
            facts,
        }
    }

    fn at_root() -> Placement<'static> {
        Placement {
            parent: None,
            relative: b"",
            path: None,
            first_id: 0,
        }
    }

    #[test]
    fn an_inode_met_twice_means_something_moved_during_the_walk() {
        let file = |inode, links| facts_of(FileType::RegularFile, 1, inode, links);
        // Already met elsewhere in this walk.
        let mut seen = HashSet::from([LocalInode(5)]);
        assert!(matches!(
            entries_of(
                vec![child(c"a", file(5, 1))],
                &at_root(),
                DeviceNumber(1),
                &mut seen
            ),
            Err(EntriesOfError::Changed)
        ));
        // Twice in the same listing.
        assert!(matches!(
            entries_of(
                vec![child(c"a", file(6, 1)), child(c"b", file(6, 1))],
                &at_root(),
                DeviceNumber(1),
                &mut seen
            ),
            Err(EntriesOfError::Changed)
        ));
        // Nothing was recorded by a refused listing.
        assert_eq!(seen.len(), 1);
        // The links of a hard-linked file share their inode by nature.
        let listed = entries_of(
            vec![child(c"a", file(5, 2)), child(c"b", file(5, 2))],
            &at_root(),
            DeviceNumber(1),
            &mut seen,
        )
        .ok()
        .unwrap();
        assert_eq!(listed.entries.len(), 2);
    }

    #[test]
    fn a_mount_point_is_never_taken_for_an_inode_met_twice() {
        // Its inode is numbered by its own file system: equal to a node's here by chance, it
        // says nothing about a move (and the engine never pairs it).
        let mut seen = HashSet::from([LocalInode(5)]);
        let mounted = facts_of(FileType::Directory, 2, 5, 2);
        let bind_mount = Facts {
            mount: Mount::Root,
            ..facts_of(FileType::Directory, 1, 6, 2)
        };
        let listed = entries_of(
            vec![
                child(c"mounted", mounted),
                child(c"bound", bind_mount),
                child(c"folder", facts_of(FileType::Directory, 1, 6, 2)),
            ],
            &at_root(),
            DeviceNumber(1),
            &mut seen,
        )
        .ok()
        .unwrap();
        let kinds: Vec<_> = listed.entries.iter().map(|entry| &entry.kind).collect();
        assert_eq!(
            kinds,
            [
                &LocalEntryKind::Unsupported(UnsupportedKind::OtherFileSystem),
                &LocalEntryKind::Unsupported(UnsupportedKind::OtherFileSystem),
                &LocalEntryKind::Folder(Completeness::Complete),
            ]
        );
        assert_eq!(listed.folders.len(), 1);
        assert_eq!(seen, HashSet::from([LocalInode(5), LocalInode(6)]));
    }

    #[test]
    fn the_reserved_folder_is_skipped_at_the_root_only() {
        let folder = |inode| facts_of(FileType::Directory, 1, inode, 2);
        let mut seen = HashSet::new();
        let at_root = entries_of(
            vec![child(c".pdrive", folder(1)), child(c"a", folder(2))],
            &at_root(),
            DeviceNumber(1),
            &mut seen,
        )
        .ok()
        .unwrap();
        assert_eq!(at_root.entries.len(), 1);
        let below = entries_of(
            vec![child(c".pdrive", folder(3))],
            &Placement {
                parent: Some(LocalEntryId(0)),
                relative: b"a",
                path: None,
                first_id: 1,
            },
            DeviceNumber(1),
            &mut seen,
        )
        .ok()
        .unwrap();
        assert_eq!(below.entries.len(), 1);
        assert_eq!(below.folders[0].relative, b"a/.pdrive");
    }
}
