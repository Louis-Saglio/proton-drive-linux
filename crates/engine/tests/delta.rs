//! Pairing and deltas (`DEVELOPER_GUIDE` § Pairing and identity).

#![cfg(test)]

mod common;

use common::{LocalKind, World};
use pdrive_engine::{DeletionProof, Delta, RemoteGone, UnknownCause, pair};

fn deltas(world: &World, path: &str) -> (Delta, Delta) {
    let (observation, _) = world.observation();
    let pairing = pair(
        &world.synced_tree(),
        &observation,
        &world.remote_observation(),
        &world.exclusions(),
    );
    pairing.deltas(world.synced_id(path)).unwrap()
}

fn base() -> World {
    let mut world = World::new();
    world.synced_folder("docs");
    world.synced_file("docs/a.txt", "a1");
    world.synced_file("b.txt", "b1");
    world
}

#[test]
fn a_renamed_file_keeps_its_inode() {
    let mut world = base();
    world.local_move("b.txt", "docs/c.txt");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Moved, Delta::Unchanged));
}

#[test]
fn a_new_inode_under_the_synced_name_is_an_edit() {
    let mut world = base();
    world.local_replace("b.txt", "b2");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Edited, Delta::Unchanged));
}

/// `cp -p` or `rsync -t` over a synced file: a new inode under the synced name, with the synced
/// size and modification time, and other bytes. Only the SHA-1 can tell: taken as unchanged, a
/// remote edit would be downloaded over content never uploaded.
#[test]
fn a_new_inode_with_the_synced_signature_is_checked_by_its_sha1() {
    let mut world = base();
    let LocalKind::File { signature, .. } = world.local[&vec!["b.txt".to_owned()]].kind else {
        panic!("b.txt is a file");
    };
    world.local_replace("b.txt", "b2");
    let LocalKind::File {
        signature: copied,
        hashed,
        ..
    } = &mut world.local.get_mut(&vec!["b.txt".to_owned()]).unwrap().kind
    else {
        panic!("b.txt is a file");
    };
    *copied = signature;
    *hashed = false;
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unknown(UnknownCause::NeedsHash), Delta::Unchanged)
    );

    world.local_hash("b.txt");
    world.remote_write("b.txt", "b3");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Edited, Delta::Edited));
    assert!(
        !world
            .describe(&world.plan())
            .iter()
            .any(|line| line.starts_with("download-revision")),
        "the local edit is never overwritten"
    );
}

#[test]
fn the_old_inode_found_elsewhere_wins_over_the_path() {
    let mut world = base();
    world.local_move("b.txt", "old.txt");
    world.local_write("b.txt", "new file");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Moved, Delta::Unchanged));
}

#[test]
fn a_hard_linked_file_is_paired_by_path_only() {
    let mut world = base();
    world.local_hard_link("b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unchanged, Delta::Unchanged)
    );
    world.local_move("b.txt", "elsewhere.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (
            Delta::Deleted(DeletionProof::AbsentFromCompleteFolder),
            Delta::Unchanged
        )
    );
}

#[test]
fn an_inode_reused_by_another_kind_is_not_the_node() {
    let mut world = base();
    let identity = world.local[&vec!["b.txt".to_owned()]].identity;
    world.local_remove("b.txt");
    world.local_mkdir("folder");
    world
        .local
        .get_mut(&vec!["folder".to_owned()])
        .unwrap()
        .identity = identity;
    assert_eq!(
        deltas(&world, "b.txt"),
        (
            Delta::Deleted(DeletionProof::AbsentFromCompleteFolder),
            Delta::Unchanged
        )
    );
}

#[test]
fn a_new_signature_with_the_same_sha1_is_no_edit() {
    let mut world = base();
    world.local_touch("b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unchanged, Delta::Unchanged)
    );
}

#[test]
fn a_new_signature_without_sha1_needs_a_hash() {
    let mut world = base();
    world.local_write_unhashed("b.txt", "b2");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unknown(UnknownCause::NeedsHash), Delta::Unchanged)
    );
}

#[test]
fn absent_under_an_unreadable_folder_is_unknown() {
    let mut world = base();
    world.local_unreadable("docs");
    assert_eq!(
        deltas(&world, "docs/a.txt"),
        (Delta::Unknown(UnknownCause::NotObserved), Delta::Unchanged)
    );
    assert_eq!(deltas(&world, "docs"), (Delta::Unchanged, Delta::Unchanged));
}

/// Locally, a complete scan sees whatever left a deleted folder (by inode): what is absent
/// below it is deleted with it. Remotely, a node may have left the folder before its trash and
/// be missing from the mirror since: each node needs its own verdict, which the mirror gives by
/// cascading the folder's onto what it knew.
#[test]
fn absent_under_a_deleted_folder_is_deleted_locally_but_needs_its_own_proof_remotely() {
    let mut world = base();
    world.local_remove("docs");
    world.remote_trash_top_only("docs");
    assert_eq!(
        deltas(&world, "docs"),
        (
            Delta::Deleted(DeletionProof::AbsentFromCompleteFolder),
            Delta::Deleted(DeletionProof::Remote(RemoteGone::Trashed))
        )
    );
    assert_eq!(
        deltas(&world, "docs/a.txt"),
        (
            Delta::Deleted(DeletionProof::AncestorDeleted),
            Delta::Unknown(UnknownCause::NotObserved)
        )
    );
    let link = world.synced[&world.synced_id("docs/a.txt").0]
        .remote
        .0
        .to_string();
    world.gone.insert(link, RemoteGone::Trashed);
    assert_eq!(
        deltas(&world, "docs/a.txt"),
        (
            Delta::Deleted(DeletionProof::AncestorDeleted),
            Delta::Deleted(DeletionProof::Remote(RemoteGone::Trashed))
        )
    );
}

#[test]
fn remote_absence_without_proof_is_unknown() {
    let mut world = base();
    world.remote_vanish("b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unchanged, Delta::Unknown(UnknownCause::NotObserved))
    );
}

#[test]
fn a_remote_node_whose_parent_is_unknown_is_an_orphan() {
    let mut world = base();
    world.remote_vanish("docs");
    assert_eq!(
        deltas(&world, "docs/a.txt"),
        (Delta::Unchanged, Delta::Unknown(UnknownCause::Orphan))
    );
}

#[test]
fn remote_edit_and_move_together() {
    let mut world = base();
    world.remote_write("b.txt", "b2");
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unchanged, Delta::MovedAndEdited)
    );
}

#[test]
fn a_remote_revision_with_the_synced_sha1_is_no_edit() {
    let mut world = base();
    world.remote_same_content_revision("b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Unchanged, Delta::Unchanged)
    );
}

#[test]
fn a_remote_revision_without_sha1_is_an_edit() {
    let mut world = base();
    world.remote_write_without_sha1("b.txt", "b1");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Unchanged, Delta::Edited));
}

/// Crash recovery: pdrive downloaded a node it was restoring and stopped before recording it.
#[test]
fn a_local_restore_is_found_again_at_the_remote_place() {
    let mut world = base();
    world.local_remove("b.txt");
    world.remote_move("b.txt", "docs/b.txt");
    world.local_write("docs/b.txt", "b1");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Moved, Delta::Moved));
}

#[test]
fn a_different_content_at_the_remote_place_is_not_the_restore() {
    let mut world = base();
    world.local_remove("b.txt");
    world.remote_move("b.txt", "docs/b.txt");
    world.local_write("docs/b.txt", "something else");
    assert_eq!(
        deltas(&world, "b.txt"),
        (
            Delta::Deleted(DeletionProof::AbsentFromCompleteFolder),
            Delta::Moved
        )
    );
}

/// Crash recovery: pdrive uploaded a node it was restoring and stopped before recording it.
#[test]
fn a_remote_restore_is_found_again_at_the_local_place() {
    let mut world = base();
    world.remote_trash("b.txt");
    world.local_write("b.txt", "b2");
    world.remote_write("b.txt", "b2");
    assert_eq!(deltas(&world, "b.txt"), (Delta::Edited, Delta::Edited));
}

#[test]
fn a_remote_node_is_never_rebound_without_proof_the_synced_one_is_gone() {
    let mut world = base();
    world.remote_vanish("b.txt");
    world.local_write("b.txt", "b2");
    world.remote_write("docs/b.txt", "b2");
    world.remote_move("docs/b.txt", "b.txt");
    assert_eq!(
        deltas(&world, "b.txt"),
        (Delta::Edited, Delta::Unknown(UnknownCause::NotObserved))
    );
}

#[test]
fn undecryptable_and_unsyncable_remote_names_are_unknown() {
    let mut world = base();
    world.remote_make_undecryptable("b.txt");
    world.remote_rename_raw("docs/a.txt", "..");
    assert_eq!(
        deltas(&world, "b.txt"),
        (
            Delta::Unchanged,
            Delta::Unknown(UnknownCause::Undecryptable)
        )
    );
    assert_eq!(
        deltas(&world, "docs/a.txt").1,
        Delta::Unknown(UnknownCause::RemoteNameUnsyncable(
            pdrive_engine::NameDefect::DotOrDotDot
        ))
    );
}
