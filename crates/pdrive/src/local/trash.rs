//! The XDG trash (freedesktop.org Trash specification 1.0), where pdrive sends what the remote
//! side deleted (ARCHITECTURE § 8.3): restorable from Nautilus, never unlinked.
//!
//! - **Which trash.** The home trash, `$XDG_DATA_HOME/Trash`, when it is on the file system of
//!   the synced folder (a trash entry is a rename: it never crosses file systems, never copies);
//!   otherwise the trash of that file system's top directory: `$topdir/.Trash/$uid` when the
//!   administrator prepared `$topdir/.Trash` (a folder, not a link, sticky), else
//!   `$topdir/.Trash-$uid`, created 0700 and refused unless it is ours.
//! - **One entry.** The `.trashinfo` is created first with `O_EXCL`, which reserves the name in
//!   both `info/` and `files/`, written and flushed; then the node is renamed into `files/` with
//!   `RENAME_NOREPLACE`. A taken name moves on to `name.2`, `name.3`…: nothing in the trash is
//!   ever replaced. A crash in between leaves at most an info file without a file, which
//!   trash browsers ignore — never a file without its info.
//! - `Path=` is the original absolute path (relative to `$topdir` in a top-directory trash),
//!   percent-encoded; `DeletionDate=` the local time, `YYYY-MM-DDThh:mm:ss`.
//!
//! Not written: the optional `directorysizes` cache (trash browsers compute sizes without it).

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use pdrive_engine::ConflictTime;
use rustix::fs::{
    AtFlags, CWD, FileType, Mode, OFlags, RenameFlags, StatxAttributes, StatxFlags, fsync, makedev,
    mkdirat, openat, renameat_with, statx, unlinkat,
};
use rustix::io::Errno;

/// Bytes Linux allows in a name.
const MAX_NAME_BYTES: usize = 255;

const INFO_SUFFIX: &str = ".trashinfo";

/// Names tried for one entry before giving up (a trash holding a thousand entries of the same
/// name is not expected).
const NAME_ATTEMPTS: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot locate the trash: neither XDG_DATA_HOME nor HOME is an absolute path")]
pub struct NoDataHome;

/// `$XDG_DATA_HOME`, or `$HOME/.local/share`. A relative `XDG_DATA_HOME` is ignored, as the XDG
/// base directory specification says.
pub fn data_home(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, NoDataHome> {
    let absolute = |value: Option<&OsStr>| {
        value
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf)
    };
    absolute(xdg_data_home)
        .or_else(|| absolute(home).map(|home| home.join(".local").join("share")))
        .ok_or(NoDataHome)
}

/// Pure: `Path=` as the specification writes it, every byte outside RFC 3986's unreserved set
/// and `/` percent-encoded.
#[must_use]
pub fn encode_trash_path(path: &Path) -> String {
    path.as_os_str()
        .as_bytes()
        .iter()
        .fold(String::new(), |mut encoded, &byte| {
            if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                use std::fmt::Write as _;
                // Writing to a `String` cannot fail.
                let _ = write!(encoded, "%{byte:02X}");
            }
            encoded
        })
}

/// Pure: the content of a `.trashinfo`.
#[must_use]
pub fn trash_info(original: &Path, deleted: ConflictTime) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        encode_trash_path(original),
        deleted.year(),
        deleted.month(),
        deleted.day(),
        deleted.hour(),
        deleted.minute(),
        deleted.second()
    )
}

/// Pure: the `attempt`-th name for an entry called `name`: `name`, then `name.2`, `name.3`…,
/// cut at a character boundary so that `<name>.trashinfo` fits in 255 bytes.
#[must_use]
pub fn trash_candidate(name: &str, attempt: u32) -> String {
    let suffix = if attempt <= 1 {
        String::new()
    } else {
        format!(".{attempt}")
    };
    let budget = MAX_NAME_BYTES.saturating_sub(INFO_SUFFIX.len() + suffix.len());
    let end = (0..=budget.min(name.len()))
        .rev()
        .find(|&index| name.is_char_boundary(index))
        .unwrap_or(0);
    let stem = name.get(..end).unwrap_or("");
    let stem = if stem.is_empty() { "entry" } else { stem };
    format!("{stem}{suffix}")
}

/// How `Path=` names the original place.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InfoPaths {
    Absolute,
    RelativeTo(PathBuf),
}

/// A trash, open: its `files/` and `info/` folders.
#[derive(Debug)]
pub struct XdgTrash {
    directory: PathBuf,
    files: OwnedFd,
    info: OwnedFd,
    paths: InfoPaths,
}

#[derive(Debug, thiserror::Error)]
pub enum LocateTrashError {
    #[error("cannot examine {}: {source}", .path.display())]
    Examine {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "no trash can receive files from {}: the home trash is on another file system, and \
         the trash of {} cannot be used ({reason})",
        .root.display(),
        .top.display()
    )]
    Unusable {
        root: PathBuf,
        top: PathBuf,
        reason: String,
    },
}

/// The device of `path`, or of its nearest existing ancestor (a trash not created yet would be
/// created there).
fn device_of_nearest(path: &Path) -> Result<u64, LocateTrashError> {
    let mut candidate = path;
    loop {
        match std::fs::metadata(candidate) {
            Ok(metadata) => return Ok(metadata.dev()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match candidate.parent() {
                    Some(parent) => candidate = parent,
                    None => {
                        return Err(LocateTrashError::Examine {
                            path: path.to_path_buf(),
                            source: error,
                        });
                    }
                }
            }
            Err(source) => {
                return Err(LocateTrashError::Examine {
                    path: candidate.to_path_buf(),
                    source,
                });
            }
        }
    }
}

/// The top directory of the file system holding `canonical_root` (`$topdir`): the highest
/// ancestor still on `device` that is not itself a mount point's root below it.
fn top_directory(canonical_root: &Path, device: u64) -> Result<PathBuf, LocateTrashError> {
    let examine = |path: &Path| {
        statx(
            CWD,
            path,
            AtFlags::empty(),
            StatxFlags::TYPE | StatxFlags::INO,
        )
        .map_err(|error| LocateTrashError::Examine {
            path: path.to_path_buf(),
            source: error.into(),
        })
    };
    let mut top = canonical_root;
    loop {
        let stat = examine(top)?;
        let mount_root = stat
            .stx_attributes_mask
            .contains(StatxAttributes::MOUNT_ROOT)
            && stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
        if mount_root {
            return Ok(top.to_path_buf());
        }
        let Some(parent) = top.parent() else {
            return Ok(top.to_path_buf());
        };
        let parent_stat = examine(parent)?;
        if makedev(parent_stat.stx_dev_major, parent_stat.stx_dev_minor) != device {
            return Ok(top.to_path_buf());
        }
        top = parent;
    }
}

/// A folder of the trash, created 0700 if needed, opened without following a link.
fn trash_folder(parent: &OwnedFd, name: &CStr) -> Result<OwnedFd, Errno> {
    match mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(error),
    }
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UnusableTopTrash(String);

impl XdgTrash {
    /// Opens `files/` and `info/` in `directory` (open), and checks they are on `device`.
    fn open_in(
        directory: &Path,
        base: &OwnedFd,
        device: u64,
        paths: InfoPaths,
    ) -> Result<Self, String> {
        let files = trash_folder(base, c"files").map_err(|error| error.to_string())?;
        let info = trash_folder(base, c"info").map_err(|error| error.to_string())?;
        for folder in [&files, &info] {
            let stat = statx(folder, c"", AtFlags::EMPTY_PATH, StatxFlags::TYPE)
                .map_err(|error| error.to_string())?;
            if makedev(stat.stx_dev_major, stat.stx_dev_minor) != device {
                return Err("it is on another file system".to_owned());
            }
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            files,
            info,
            paths,
        })
    }

    /// The trash of the top directory `top` for this user, for files on `device`.
    pub fn in_top_directory(top: &Path, device: u64) -> Result<Self, UnusableTopTrash> {
        Self::open_top(top, device).map_err(UnusableTopTrash)
    }

    fn open_top(top: &Path, device: u64) -> Result<Self, String> {
        let uid = rustix::process::getuid().as_raw();
        let top_folder = openat(
            CWD,
            top,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| error.to_string())?;
        let paths = InfoPaths::RelativeTo(top.to_path_buf());
        let user = CString::new(uid.to_string()).map_err(|error| error.to_string())?;
        // Method 1: an administrator's `.Trash`, a real folder with the sticky bit.
        let shared = statx(
            &top_folder,
            c".Trash",
            AtFlags::SYMLINK_NOFOLLOW,
            StatxFlags::TYPE | StatxFlags::MODE,
        )
        .ok()
        .filter(|stat| {
            FileType::from_raw_mode(stat.stx_mode.into()) == FileType::Directory
                && u32::from(stat.stx_mode) & 0o1000 != 0
        });
        if shared.is_some()
            && let Ok(shared) = openat(
                &top_folder,
                c".Trash",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            && let Ok(mine) = trash_folder(&shared, &user)
            && let Ok(trash) = Self::open_in(
                &top.join(".Trash").join(uid.to_string()),
                &mine,
                device,
                paths.clone(),
            )
        {
            return Ok(trash);
        }
        // Method 2: `.Trash-$uid`, which must be ours.
        let name = format!(".Trash-{uid}");
        let name_c = CString::new(name.clone()).map_err(|error| error.to_string())?;
        let mine = trash_folder(&top_folder, &name_c).map_err(|error| error.to_string())?;
        let owner = statx(&mine, c"", AtFlags::EMPTY_PATH, StatxFlags::UID)
            .map_err(|error| error.to_string())?;
        if owner.stx_uid != uid {
            return Err(format!("{name} belongs to another user"));
        }
        Self::open_in(&top.join(&name), &mine, device, paths)
    }

    /// The trash for the files of a synced folder at `canonical_root` (no link in it), on
    /// `device`, with `data_home` the user's `$XDG_DATA_HOME`.
    pub fn locate(
        canonical_root: &Path,
        device: u64,
        data_home: &Path,
    ) -> Result<Self, LocateTrashError> {
        let home_trash = data_home.join("Trash");
        if device_of_nearest(&home_trash)? == device {
            let opened = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&home_trash)
                .map_err(|error| error.to_string())
                .and_then(|()| {
                    openat(
                        CWD,
                        &home_trash,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|error| error.to_string())
                })
                .and_then(|base| Self::open_in(&home_trash, &base, device, InfoPaths::Absolute));
            if let Ok(trash) = opened {
                return Ok(trash);
            }
        }
        let top = top_directory(canonical_root, device)?;
        Self::open_top(&top, device).map_err(|reason| LocateTrashError::Unusable {
            root: canonical_root.to_path_buf(),
            top: top.clone(),
            reason,
        })
    }

    /// The trash folder itself (`…/Trash`, `…/.Trash-1000`).
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The only removal in the trash: the `.trashinfo` this call just created, whose entry did
    /// not take place.
    fn release_reservation(&self, info_name: &CStr) {
        let _ = unlinkat(&self.info, info_name, AtFlags::empty());
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PutError {
    #[error("cannot write the trash information: {0}")]
    Info(#[source] std::io::Error),
    #[error("cannot move it to the trash: {0}")]
    Move(#[source] std::io::Error),
    #[error("the move to the trash may not survive a crash: {0}")]
    Sync(#[source] std::io::Error),
    #[error("the trash holds too many entries of that name")]
    NoFreeName,
}

impl XdgTrash {
    /// Moves `name` of `folder` (the original `original`, an absolute path) to the trash, under
    /// `trash_name` or the first free variant of it. Returns the entry's path in `files/`.
    pub(crate) fn put(
        &self,
        folder: &OwnedFd,
        name: &CStr,
        original: &Path,
        trash_name: &str,
        deleted: ConflictTime,
    ) -> Result<PathBuf, PutError> {
        let recorded = match &self.paths {
            InfoPaths::Absolute => original,
            InfoPaths::RelativeTo(top) => original.strip_prefix(top).unwrap_or(original),
        };
        let content = trash_info(recorded, deleted);
        for attempt in 1..=NAME_ATTEMPTS {
            let candidate = trash_candidate(trash_name, attempt);
            let (Ok(candidate_c), Ok(info_name)) = (
                CString::new(candidate.clone()),
                CString::new(format!("{candidate}{INFO_SUFFIX}")),
            ) else {
                return Err(PutError::NoFreeName);
            };
            let info = match openat(
                &self.info,
                &info_name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            ) {
                Ok(info) => info,
                Err(Errno::EXIST) => continue,
                Err(error) => return Err(PutError::Info(error.into())),
            };
            // The info must be on the disk before the entry it describes.
            let mut info = File::from(info);
            if let Err(error) = info
                .write_all(content.as_bytes())
                .and_then(|()| info.sync_all())
                .and_then(|()| fsync(&self.info).map_err(std::io::Error::from))
            {
                self.release_reservation(&info_name);
                return Err(PutError::Info(error));
            }
            match renameat_with(
                folder,
                name,
                &self.files,
                &candidate_c,
                RenameFlags::NOREPLACE,
            ) {
                Ok(()) => {
                    fsync(&self.files)
                        .and_then(|()| fsync(folder))
                        .map_err(|error| PutError::Sync(error.into()))?;
                    return Ok(self.directory.join("files").join(candidate));
                }
                Err(Errno::EXIST) => self.release_reservation(&info_name),
                Err(error) => {
                    self.release_reservation(&info_name);
                    return Err(PutError::Move(error.into()));
                }
            }
        }
        Err(PutError::NoFreeName)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn time() -> ConflictTime {
        ConflictTime::new(2026, 11, 28, 9, 5, 3).unwrap()
    }

    fn device(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().dev()
    }

    fn folder(path: &Path) -> OwnedFd {
        openat(
            CWD,
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
    }

    #[test]
    fn the_original_path_is_percent_encoded_and_the_date_is_local_civil_time() {
        assert_eq!(
            trash_info(Path::new("/home/alice/Proton Drive/été 100%.txt"), time()),
            "[Trash Info]\nPath=/home/alice/Proton%20Drive/%C3%A9t%C3%A9%20100%25.txt\n\
             DeletionDate=2026-11-28T09:05:03\n"
        );
        assert_eq!(
            encode_trash_path(Path::new(OsStr::from_bytes(b"/a/\xff~b_c-d.e"))),
            "/a/%FF~b_c-d.e"
        );
    }

    #[test]
    fn candidates_number_the_name_and_fit_with_the_info_suffix() {
        assert_eq!(trash_candidate("notes.txt", 1), "notes.txt");
        assert_eq!(trash_candidate("notes.txt", 2), "notes.txt.2");
        let long = "é".repeat(127);
        for attempt in [1, 2, 999] {
            let candidate = trash_candidate(&long, attempt);
            assert!(candidate.len() + INFO_SUFFIX.len() <= MAX_NAME_BYTES);
            assert!(candidate.starts_with("éé"));
        }
    }

    #[test]
    fn the_data_home_follows_the_xdg_rules() {
        assert_eq!(
            data_home(Some(OsStr::new("/x/data")), Some(OsStr::new("/home/u"))),
            Ok(PathBuf::from("/x/data"))
        );
        assert_eq!(
            data_home(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Ok(PathBuf::from("/home/u/.local/share"))
        );
        assert_eq!(
            data_home(None, Some(OsStr::new("relative"))),
            Err(NoDataHome)
        );
    }

    #[test]
    fn the_home_trash_is_used_on_the_same_file_system_and_created_0700() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let data = scratch.path().join("data");
        let trash = XdgTrash::locate(&root, device(&root), &data).unwrap();
        assert_eq!(trash.directory(), data.join("Trash"));
        for sub in ["files", "info"] {
            let mode = std::fs::metadata(data.join("Trash").join(sub))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::write(root.join("a"), b"x").unwrap();
        let entry = trash
            .put(&folder(&root), c"a", &root.join("a"), "a", time())
            .unwrap();
        assert_eq!(entry, data.join("Trash/files/a"));
        let info = std::fs::read_to_string(data.join("Trash/info/a.trashinfo")).unwrap();
        assert!(info.contains(&format!("Path={}\n", encode_trash_path(&root.join("a")))));
    }

    #[test]
    fn a_top_directory_trash_is_per_user_and_records_relative_paths() {
        let top = tempfile::tempdir().unwrap();
        let root = top.path().join("sync");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("b c"), b"x").unwrap();
        let uid = rustix::process::getuid().as_raw();

        let trash = XdgTrash::in_top_directory(top.path(), device(top.path())).unwrap();
        let expected = top.path().join(format!(".Trash-{uid}"));
        assert_eq!(trash.directory(), expected);
        let mode = std::fs::metadata(&expected).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        trash
            .put(&folder(&root), c"b c", &root.join("b c"), "b c", time())
            .unwrap();
        let info = std::fs::read_to_string(expected.join("info/b c.trashinfo")).unwrap();
        assert!(info.contains("\nPath=sync/b%20c\n"), "{info}");
        assert_eq!(std::fs::read(expected.join("files/b c")).unwrap(), b"x");
    }

    #[test]
    fn an_administrators_sticky_trash_is_preferred_and_a_non_sticky_one_ignored() {
        let uid = rustix::process::getuid().as_raw();
        let sticky = tempfile::tempdir().unwrap();
        std::fs::create_dir(sticky.path().join(".Trash")).unwrap();
        std::fs::set_permissions(
            sticky.path().join(".Trash"),
            std::fs::Permissions::from_mode(0o1777),
        )
        .unwrap();
        let trash = XdgTrash::in_top_directory(sticky.path(), device(sticky.path())).unwrap();
        assert_eq!(
            trash.directory(),
            sticky.path().join(".Trash").join(uid.to_string())
        );

        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir(plain.path().join(".Trash")).unwrap();
        let trash = XdgTrash::in_top_directory(plain.path(), device(plain.path())).unwrap();
        assert_eq!(
            trash.directory(),
            plain.path().join(format!(".Trash-{uid}"))
        );
    }

    #[test]
    fn a_link_in_place_of_the_users_trash_is_refused() {
        let top = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        std::os::unix::fs::symlink(elsewhere.path(), top.path().join(format!(".Trash-{uid}")))
            .unwrap();
        assert!(XdgTrash::in_top_directory(top.path(), device(top.path())).is_err());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_top_directory_is_an_ancestor_on_the_same_file_system() {
        let scratch = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(scratch.path()).unwrap();
        let top = top_directory(&canonical, device(&canonical)).unwrap();
        assert!(canonical.starts_with(&top));
        assert_eq!(device(&top), device(&canonical));
    }

    #[test]
    fn a_taken_name_in_the_trash_moves_on_and_leaves_no_stray_info() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let trash = XdgTrash::locate(&root, device(&root), &scratch.path().join("data")).unwrap();
        // A file without info in `files/` (another program's half-done entry).
        std::fs::write(trash.directory().join("files/n"), b"older").unwrap();
        std::fs::write(root.join("n"), b"newer").unwrap();
        let entry = trash
            .put(&folder(&root), c"n", &root.join("n"), "n", time())
            .unwrap();
        assert_eq!(entry, trash.directory().join("files/n.2"));
        assert_eq!(
            std::fs::read(trash.directory().join("files/n")).unwrap(),
            b"older"
        );
        assert_eq!(std::fs::read(&entry).unwrap(), b"newer");
        let infos: Vec<_> = std::fs::read_dir(trash.directory().join("info"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(infos, vec![std::ffi::OsString::from("n.2.trashinfo")]);
    }
}
