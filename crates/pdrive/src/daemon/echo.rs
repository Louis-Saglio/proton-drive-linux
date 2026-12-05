//! pdrive's own local writes, seen again by inotify (ticket 026). A download published, a folder
//! created, a local move, the XDG trash: inotify reports them like the user's changes. A run
//! looking at them would find nothing to do, but would still cost Proton two requests and show
//! `Syncing` meanwhile.
//!
//! A reported path is therefore looked at before it counts: if every component of it, from the
//! root down, is on the disk exactly what the synced state records — the same folders (by
//! identity), the same file (identity, size and modification time, singly linked), or nothing
//! where nothing is recorded — the local side has no change there that a scan would see, and the
//! event is pdrive's own write coming back. Anything else is a change, as before: never is a path
//! set aside without this look at the disk, made after its event was read, so an edit made right
//! after a download (before or after its own event) still differs from what the run recorded.

use pdrive_engine::{HardLinks, LocalFileBinding, LocalInode};

use crate::local::scan::{FoundAlong, FoundLocal};
use crate::state::RecordedLocal;

/// What the disk shows at a reported path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// What the synced state records: nothing for a run to do there.
    AsSynced,
    /// Anything else, or what could not be looked at.
    Changed,
}

/// Pure: compares what the synced state records along a path with what the disk has along it.
/// `root` is the inode recorded for the local folder (another folder at its path is a change,
/// which the run's root guard handles). Inodes only, as recorded (ticket 028): `look_along`
/// already reports what is on another file system as [`FoundLocal::Other`].
#[must_use]
pub fn seen(root: LocalInode, recorded: &[RecordedLocal], along: &FoundAlong) -> Seen {
    if along.root != root {
        return Seen::Changed;
    }
    // Both lists stop where nothing is below: the first component without a synced row, the
    // first absent or non-folder entry. They must agree component by component, and end together.
    let depth = recorded.len().max(along.found.len());
    let agree = (0..depth).all(
        |index| match (recorded.get(index), along.found.get(index)) {
            (Some(RecordedLocal::Folder(recorded)), Some(FoundLocal::Folder(found))) => {
                recorded == found
            }
            (
                Some(RecordedLocal::File(LocalFileBinding::Bound(recorded))),
                Some(FoundLocal::File {
                    state,
                    links: HardLinks::Single,
                }),
            ) => recorded == state,
            // A file set aside or a folder being put back, a hard-linked file, a kind changed, a
            // row with nothing on the disk or an entry with no row: the run decides.
            _ => false,
        },
    );
    if agree { Seen::AsSynced } else { Seen::Changed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdrive_engine::{ContentSignature, FileSize, LocalFileState, ModificationTime};

    const ROOT: LocalInode = LocalInode(1);

    fn folder(inode: u64) -> LocalInode {
        LocalInode(inode)
    }

    fn file(inode: u64, size: u64, nanoseconds: u32) -> LocalFileState {
        LocalFileState {
            identity: folder(inode),
            signature: ContentSignature {
                size: FileSize(size),
                modified: ModificationTime::new(1_700_000_000, nanoseconds).unwrap(),
            },
        }
    }

    fn along(found: Vec<FoundLocal>) -> FoundAlong {
        FoundAlong { root: ROOT, found }
    }

    fn single(state: LocalFileState) -> FoundLocal {
        FoundLocal::File {
            state,
            links: HardLinks::Single,
        }
    }

    fn bound(state: LocalFileState) -> RecordedLocal {
        RecordedLocal::File(LocalFileBinding::Bound(state))
    }

    #[test]
    fn a_download_as_recorded_is_pdrives_own_write() {
        let recorded = [RecordedLocal::Folder(folder(2)), bound(file(3, 10, 5))];
        let found = along(vec![FoundLocal::Folder(folder(2)), single(file(3, 10, 5))]);
        assert_eq!(seen(ROOT, &recorded, &found), Seen::AsSynced);
    }

    #[test]
    fn nothing_where_nothing_is_recorded_is_pdrives_own_write() {
        // The source of a local move, a file moved to the XDG trash: gone, and its row with it.
        assert_eq!(seen(ROOT, &[], &along(vec![])), Seen::AsSynced);
        let recorded = [RecordedLocal::Folder(folder(2))];
        let found = along(vec![FoundLocal::Folder(folder(2))]);
        assert_eq!(seen(ROOT, &recorded, &found), Seen::AsSynced);
    }

    #[test]
    fn an_edit_is_a_change_even_of_the_same_size() {
        let recorded = [bound(file(3, 10, 5))];
        for edited in [file(3, 10, 6), file(3, 11, 5), file(4, 10, 5)] {
            assert_eq!(
                seen(ROOT, &recorded, &along(vec![single(edited)])),
                Seen::Changed,
                "{edited:?}"
            );
        }
    }

    #[test]
    fn what_is_new_gone_moved_or_of_another_kind_is_a_change() {
        let cases: [(&[RecordedLocal], Vec<FoundLocal>); 8] = [
            // New: no row.
            (&[], vec![single(file(3, 10, 5))]),
            (&[], vec![FoundLocal::Folder(folder(2))]),
            // Gone: a row, nothing on the disk.
            (&[bound(file(3, 10, 5))], vec![]),
            (&[RecordedLocal::Folder(folder(2))], vec![]),
            // Another folder under the recorded name (a folder renamed, another put there).
            (
                &[RecordedLocal::Folder(folder(2)), bound(file(3, 10, 5))],
                vec![FoundLocal::Folder(folder(9)), single(file(3, 10, 5))],
            ),
            // Kind changed, a link, a hard link.
            (
                &[bound(file(3, 10, 5))],
                vec![FoundLocal::Folder(folder(3))],
            ),
            (&[RecordedLocal::Folder(folder(2))], vec![FoundLocal::Other]),
            (
                &[bound(file(3, 10, 5))],
                vec![FoundLocal::File {
                    state: file(3, 10, 5),
                    links: HardLinks::Multiple,
                }],
            ),
        ];
        for (recorded, found) in cases {
            assert_eq!(
                seen(ROOT, recorded, &along(found.clone())),
                Seen::Changed,
                "{recorded:?} {found:?}"
            );
        }
    }

    #[test]
    fn a_file_set_aside_or_another_root_is_a_change() {
        let set_aside = [RecordedLocal::File(LocalFileBinding::SetAside)];
        assert_eq!(seen(ROOT, &set_aside, &along(vec![])), Seen::Changed);
        let vacant = [RecordedLocal::VacantFolder];
        assert_eq!(seen(ROOT, &vacant, &along(vec![])), Seen::Changed);
        assert_eq!(
            seen(ROOT, &vacant, &along(vec![FoundLocal::Folder(folder(2))])),
            Seen::Changed
        );
        let other_root = FoundAlong {
            root: folder(99),
            found: vec![],
        };
        assert_eq!(seen(ROOT, &[], &other_root), Seen::Changed);
    }
}
