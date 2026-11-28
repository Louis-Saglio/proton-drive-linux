//! Pairing and deltas (ARCHITECTURE § 6.2).

#![cfg(test)]

mod common;

use common::World;
use pdrive_engine::{DeletionProof, Delta, RemoteGone, UnknownCause, pair};

fn deltas(world: &World, path: &str) -> (Delta, Delta) {
    let (observation, _) = world.observation();
    let pairing = pair(
        &world.synced_tree(),
        &observation,
        &world.remote_observation(),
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

#[test]
fn absent_under_a_deleted_folder_is_deleted_on_both_sides() {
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
            Delta::Deleted(DeletionProof::AncestorDeleted)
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

/// § 9: pdrive downloaded a node it was restoring and stopped before recording it.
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

/// § 9: pdrive uploaded a node it was restoring and stopped before recording it.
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
            pdrive_engine::InvalidName::DotOrDotDot
        ))
    );
}
