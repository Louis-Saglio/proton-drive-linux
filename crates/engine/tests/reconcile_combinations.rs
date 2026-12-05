//! Harder combinations of the rules of `DEVELOPER_GUIDE` § Reconciliation: conflicts after moves,
//! nested salvages, moves into deleted folders, rotations and swaps of folders.

#![cfg(test)]

mod common;

use common::{World, conflicted, lines, sorted, tree};

fn plan(world: &World) -> Vec<String> {
    sorted(world.describe(&world.plan()))
}

fn settle(world: &mut World) {
    world.sync();
    world.assert_converged();
    world.assert_nothing_lost();
    assert_eq!(
        plan(world),
        Vec::<String>::new(),
        "one more cycle does nothing"
    );
}

fn base() -> World {
    let mut world = World::new();
    world.synced_folder("docs");
    world.synced_file("docs/a.txt", "a1");
    world.synced_file("b.txt", "b1");
    world
}

#[test]
fn edit_conflict_after_a_local_move_keeps_the_copy_where_the_user_put_it() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    world.local_write("docs/b.txt", "mine");
    world.remote_write("b.txt", "theirs");
    let copy = conflicted("b", ".txt");
    assert_eq!(
        plan(&world),
        lines(&[
            &format!("conflict-copy docs/b.txt -> docs/{copy}"),
            "download b.txt",
            &format!("upload docs/{copy}"),
        ])
    );
    settle(&mut world);
}

#[test]
fn a_second_conflict_the_same_second_gets_a_number() {
    let mut world = base();
    let first = conflicted("b", ".txt");
    world.synced_file(&first, "earlier conflict");
    world.local_write("b.txt", "mine");
    world.remote_write("b.txt", "theirs");
    let second = "b (conflicted copy laptop 2026-11-28 143005 2).txt";
    assert!(plan(&world).contains(&format!("conflict-copy b.txt -> {second}")));
    settle(&mut world);
}

#[test]
fn nested_folders_deleted_locally_are_salvaged_down_to_the_remote_addition() {
    let mut world = base();
    world.synced_folder("docs/sub");
    world.synced_file("docs/sub/c.txt", "c");
    world.local_remove("docs");
    world.remote_write("docs/sub/new.txt", "n");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-local docs",
            "mkdir-local docs/sub",
            "download docs/sub/new.txt",
            "trash-remote docs/a.txt",
            "trash-remote docs/sub/c.txt",
        ])
    );
    settle(&mut world);
}

#[test]
fn a_file_moved_remotely_into_a_folder_deleted_locally_saves_the_folder() {
    let mut world = base();
    world.local_remove("docs");
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-local docs",
            "move-local b.txt -> docs/b.txt",
            "trash-remote docs/a.txt",
        ])
    );
    settle(&mut world);
}

#[test]
fn a_file_moved_locally_into_a_folder_deleted_remotely_saves_the_folder() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-remote docs",
            "move-remote b.txt -> docs/b.txt",
            "trash-local docs/a.txt",
        ])
    );
    settle(&mut world);
}

#[test]
fn a_child_moved_out_of_a_folder_deleted_on_both_sides_comes_back_before_the_row_goes() {
    let mut world = base();
    world.local_move("docs/a.txt", "a.txt");
    world.local_remove("docs");
    world.remote_trash("docs");
    let plan = world.plan();
    let described = world.describe(&plan);
    assert_eq!(described, ["upload a.txt", "forget docs"]);
    assert_eq!(plan.actions[1].depends_on, [plan.actions[0].id]);
    settle(&mut world);
}

#[test]
fn first_sync_merges_nested_folders() {
    let mut world = World::new();
    world.local_mkdir("a");
    world.local_mkdir("a/b");
    world.local_write("a/b/l.txt", "l");
    world.remote_mkdir("a");
    world.remote_mkdir("a/b");
    world.remote_write("a/b/r.txt", "r");
    assert_eq!(
        plan(&world),
        lines(&[
            "adopt a",
            "adopt a/b",
            "download a/b/r.txt",
            "upload a/b/l.txt"
        ])
    );
    settle(&mut world);
}

#[test]
fn three_names_rotated_remotely() {
    let mut world = World::new();
    world.synced_file("a", "1");
    world.synced_file("b", "2");
    world.synced_file("c", "3");
    world.remote_move("a", "tmp");
    world.remote_move("c", "a");
    world.remote_move("b", "c");
    world.remote_move("tmp", "b");
    settle(&mut world);
    assert_eq!(
        world.local_tree(),
        tree(&[("a", Some("3")), ("b", Some("1")), ("c", Some("2"))])
    );
}

#[test]
fn a_remote_addition_lands_in_the_folder_renamed_locally() {
    let mut world = base();
    world.local_move("docs", "papers");
    world.remote_write("docs/new.txt", "n");
    let described = world.describe(&world.plan());
    assert_eq!(
        described,
        ["move-remote docs -> papers", "download papers/new.txt"]
    );
    settle(&mut world);
}

#[test]
fn folders_inverted_on_one_side() {
    let mut world = World::new();
    world.synced_folder("a");
    world.synced_folder("a/b");
    world.synced_file("a/b/f", "f");
    world.remote_move("a/b", "b");
    world.remote_move("a", "b/a");
    settle(&mut world);
    assert_eq!(
        world.local_tree(),
        tree(&[("b", None), ("b/a", None), ("b/f", Some("f"))])
    );
}

#[test]
fn a_folder_deleted_and_rebuilt_on_one_side_loses_nothing() {
    let mut world = base();
    world.synced_folder("docs/sub");
    world.synced_file("docs/sub/c.txt", "c");
    world.local_remove("docs");
    world.local_mkdir("docs");
    world.local_write("docs/a.txt", "rewritten");
    world.remote_write("docs/sub/c.txt", "c2");
    settle(&mut world);
}

#[test]
fn a_new_remote_file_in_an_unreadable_local_folder_waits() {
    let mut world = base();
    world.local_unreadable("docs");
    world.remote_write("docs/new.txt", "n");
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(plan(&world), lines(&["report docs: LocalFolderUnreadable"]));
}
