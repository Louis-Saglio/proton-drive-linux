//! The local side: the scan of the synced folder ([`scan`]), and the files written by the
//! commands — a download goes to a part file beside its target, and takes the target's name only
//! once it has verified, never over a file that exists (ARCHITECTURE § 8.2).

pub mod scan;

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use rustix::fs::{CWD, RenameFlags, renameat_with};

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
        let _ = std::fs::remove_file(&self.path);
    }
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
    /// failure the part file is removed.
    pub(crate) fn publish(self) -> Result<(), PublishError> {
        if let Err(error) = self.file.sync_all() {
            self.discard();
            return Err(PublishError::Sync(error));
        }
        drop(self.file);
        if let Err(error) =
            renameat_with(CWD, &self.path, CWD, &self.target, RenameFlags::NOREPLACE)
        {
            let _ = std::fs::remove_file(&self.path);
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
        File::open(&folder)
            .and_then(|folder| folder.sync_all())
            .map_err(PublishError::Sync)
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
}
