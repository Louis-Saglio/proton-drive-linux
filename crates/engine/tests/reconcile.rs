//! The table of named scenarios of `DEVELOPER_GUIDE` § Reconciliation and § First sync and `reset`:
//! every cell of the matrix, every general rule, the first-sync merge, and the real bugs of the
//! community client's registry (`DEVELOPER_GUIDE` § Design sources) that must not come back.
//! Each scenario checks the plan, then runs it in the in-memory world until nothing is left to
//! do, and checks that both sides are equal, that nothing written was lost, and that one more
//! cycle does nothing.

#![cfg(test)]

mod common;

use common::{World, conflicted, lines, sorted, tree};
use pdrive_engine::{Action, Completion};

fn plan(world: &World) -> Vec<String> {
    sorted(world.describe(&world.plan()))
}

/// Syncs to rest; both sides equal, nothing lost, idempotent.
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

// --- matrix: local unchanged -----------------------------------------------------------------

#[test]
fn unchanged_unchanged_plans_nothing() {
    let world = base();
    assert_eq!(plan(&world), Vec::<String>::new());
}

#[test]
fn unchanged_vs_remote_created_file_downloads_it() {
    let mut world = base();
    world.remote_write("docs/new.txt", "n");
    assert_eq!(plan(&world), lines(&["download docs/new.txt"]));
    settle(&mut world);
}

#[test]
fn unchanged_vs_remote_created_folder_creates_it_then_its_content() {
    let mut world = base();
    world.remote_mkdir("photos");
    world.remote_write("photos/p.jpg", "p");
    let described = world.describe(&world.plan());
    assert_eq!(described, ["mkdir-local photos", "download photos/p.jpg"]);
    let plan = world.plan();
    assert_eq!(plan.actions[1].depends_on, [plan.actions[0].id]);
    settle(&mut world);
}

#[test]
fn unchanged_vs_remote_edited_downloads_the_revision() {
    let mut world = base();
    world.remote_write("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["download-revision b.txt"]));
    settle(&mut world);
    assert_eq!(world.local_tree()["b.txt"].as_deref(), Some("b2"));
}

#[test]
fn unchanged_vs_remote_moved_moves_locally() {
    let mut world = base();
    world.remote_move("b.txt", "docs/b-renamed.txt");
    assert_eq!(
        plan(&world),
        lines(&["move-local b.txt -> docs/b-renamed.txt"])
    );
    settle(&mut world);
}

#[test]
fn unchanged_vs_remote_deleted_trashes_locally() {
    let mut world = base();
    world.remote_trash("b.txt");
    assert_eq!(plan(&world), lines(&["trash-local b.txt"]));
    settle(&mut world);
    assert_eq!(
        world.local_trash,
        [("b.txt".to_owned(), Some("b1".to_owned()))]
    );
}

// --- matrix: local created -------------------------------------------------------------------

#[test]
fn created_locally_vs_nothing_uploads() {
    let mut world = base();
    world.local_mkdir("music");
    world.local_write("music/song.ogg", "s");
    let described = world.describe(&world.plan());
    assert_eq!(described, ["mkdir-remote music", "upload music/song.ogg"]);
    settle(&mut world);
}

#[test]
fn created_both_sides_same_folder_name_merges_folders() {
    let mut world = base();
    world.local_mkdir("music");
    world.local_write("music/local.ogg", "l");
    world.remote_mkdir("music");
    world.remote_write("music/remote.ogg", "r");
    assert_eq!(
        plan(&world),
        lines(&[
            "adopt music",
            "download music/remote.ogg",
            "upload music/local.ogg"
        ])
    );
    settle(&mut world);
}

#[test]
fn created_both_sides_same_content_is_adopted_without_copy() {
    let mut world = base();
    world.local_write("same.txt", "identical");
    world.remote_write("same.txt", "identical");
    assert_eq!(plan(&world), lines(&["adopt same.txt"]));
    settle(&mut world);
}

#[test]
fn created_both_sides_different_content_keeps_both() {
    let mut world = base();
    world.local_write("notes.txt", "mine");
    world.remote_write("notes.txt", "theirs");
    let copy = conflicted("notes", ".txt");
    assert_eq!(
        plan(&world),
        lines(&[
            &format!("conflict-copy notes.txt -> {copy}"),
            "download notes.txt",
            &format!("upload {copy}"),
        ])
    );
    settle(&mut world);
    assert_eq!(world.local_tree()["notes.txt"].as_deref(), Some("theirs"));
    assert_eq!(world.local_tree()[&copy].as_deref(), Some("mine"));
}

#[test]
fn created_both_sides_folder_against_file_renames_the_local_folder() {
    let mut world = base();
    world.local_mkdir("thing");
    world.local_write("thing/inside.txt", "i");
    world.remote_write("thing", "a file");
    let copy = conflicted("thing", "");
    assert_eq!(
        plan(&world),
        lines(&[
            &format!("conflict-copy thing -> {copy}"),
            "download thing",
            &format!("mkdir-remote {copy}"),
            &format!("upload {copy}/inside.txt"),
        ])
    );
    settle(&mut world);
}

// --- matrix: local edited --------------------------------------------------------------------

#[test]
fn edited_locally_vs_unchanged_uploads_a_revision() {
    let mut world = base();
    world.local_write("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["upload-revision b.txt"]));
    settle(&mut world);
}

#[test]
fn edited_both_sides_differently_is_an_edit_conflict() {
    let mut world = base();
    world.local_write("b.txt", "mine");
    world.remote_write("b.txt", "theirs");
    let copy = conflicted("b", ".txt");
    assert_eq!(
        plan(&world),
        lines(&[
            &format!("conflict-copy b.txt -> {copy}"),
            "download b.txt",
            &format!("upload {copy}"),
        ])
    );
    let plan = world.plan();
    let rename = plan
        .actions
        .iter()
        .find_map(|planned| match &planned.action {
            Action::RenameLocalToConflictCopy { sets_aside, .. } => Some(*sets_aside),
            Action::Adopt { .. }
            | Action::Forget { .. }
            | Action::Upload { .. }
            | Action::UploadRevision { .. }
            | Action::Download { .. }
            | Action::DownloadRevision { .. }
            | Action::CreateLocalFolder { .. }
            | Action::CreateRemoteFolder { .. }
            | Action::MoveLocal { .. }
            | Action::MoveRemote { .. }
            | Action::TrashLocal { .. }
            | Action::TrashRemote { .. }
            | Action::ReportUnsyncable { .. } => None,
        })
        .unwrap();
    assert_eq!(
        rename,
        Some(world.synced_id("b.txt")),
        "the synced row records the set-aside"
    );
    settle(&mut world);
    assert_eq!(world.local_tree()["b.txt"].as_deref(), Some("theirs"));
    assert_eq!(world.remote_tree()[&copy].as_deref(), Some("mine"));
}

#[test]
fn edited_both_sides_to_the_same_content_is_adopted() {
    let mut world = base();
    world.local_write("b.txt", "same edit");
    world.remote_write("b.txt", "same edit");
    assert_eq!(plan(&world), lines(&["adopt b.txt"]));
    settle(&mut world);
}

#[test]
fn edited_locally_vs_remote_edit_without_sha1_is_a_conflict() {
    let mut world = base();
    world.local_write("b.txt", "same edit");
    world.remote_write_without_sha1("b.txt", "same edit");
    let copy = conflicted("b", ".txt");
    assert!(plan(&world).contains(&format!("conflict-copy b.txt -> {copy}")));
}

#[test]
fn edited_locally_vs_moved_remotely_moves_then_uploads_the_revision() {
    let mut world = base();
    world.local_write("b.txt", "b2");
    world.remote_move("b.txt", "docs/b.txt");
    let described = world.describe(&world.plan());
    assert_eq!(
        described,
        [
            "move-local b.txt -> docs/b.txt",
            "upload-revision docs/b.txt"
        ]
    );
    settle(&mut world);
}

#[test]
fn edited_locally_vs_deleted_remotely_the_edit_wins() {
    let mut world = base();
    world.local_write("b.txt", "b2");
    world.remote_trash("b.txt");
    assert_eq!(plan(&world), lines(&["upload b.txt"]));
    settle(&mut world);
    assert_eq!(world.remote_tree()["b.txt"].as_deref(), Some("b2"));
}

// --- matrix: local moved ---------------------------------------------------------------------

#[test]
fn moved_locally_vs_unchanged_moves_remotely() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    assert_eq!(plan(&world), lines(&["move-remote b.txt -> docs/b.txt"]));
    let plan = world.plan();
    assert!(matches!(
        &plan.actions[0].action,
        Action::MoveRemote {
            completes: Completion::Records(_),
            ..
        }
    ));
    settle(&mut world);
}

#[test]
fn moved_locally_vs_edited_remotely_moves_remotely_and_downloads() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    world.remote_write("b.txt", "b2");
    assert_eq!(
        plan(&world),
        lines(&[
            "move-remote b.txt -> docs/b.txt",
            "download-revision docs/b.txt"
        ])
    );
    settle(&mut world);
}

#[test]
fn moved_both_sides_to_the_same_place_is_adopted() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(plan(&world), lines(&["adopt docs/b.txt"]));
    settle(&mut world);
}

#[test]
fn moved_both_sides_differently_the_remote_wins() {
    let mut world = base();
    world.local_move("b.txt", "docs/local.txt");
    world.remote_move("b.txt", "remote.txt");
    assert_eq!(
        plan(&world),
        lines(&["move-local docs/local.txt -> remote.txt"])
    );
    settle(&mut world);
}

#[test]
fn moved_locally_vs_deleted_remotely_the_move_wins() {
    let mut world = base();
    world.local_move("b.txt", "docs/b.txt");
    world.remote_trash("b.txt");
    assert_eq!(plan(&world), lines(&["upload docs/b.txt"]));
    settle(&mut world);
}

// --- matrix: local deleted -------------------------------------------------------------------

#[test]
fn deleted_locally_vs_unchanged_trashes_remotely() {
    let mut world = base();
    world.local_remove("b.txt");
    assert_eq!(plan(&world), lines(&["trash-remote b.txt"]));
    settle(&mut world);
}

#[test]
fn deleted_locally_vs_edited_remotely_the_edit_wins() {
    let mut world = base();
    world.local_remove("b.txt");
    world.remote_write("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["download b.txt"]));
    settle(&mut world);
}

#[test]
fn deleted_locally_vs_moved_remotely_the_move_wins() {
    let mut world = base();
    world.local_remove("b.txt");
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(plan(&world), lines(&["download docs/b.txt"]));
    settle(&mut world);
}

#[test]
fn deleted_both_sides_forgets_the_row() {
    let mut world = base();
    world.local_remove("b.txt");
    world.remote_trash("b.txt");
    assert_eq!(plan(&world), lines(&["forget b.txt"]));
    settle(&mut world);
}

// --- folder deletions --------------------------------------------------------------------------

#[test]
fn folder_deleted_locally_and_unchanged_remotely_trashes_only_the_folder() {
    let mut world = base();
    world.synced_folder("docs/sub");
    world.synced_file("docs/sub/c.txt", "c");
    world.local_remove("docs");
    assert_eq!(plan(&world), lines(&["trash-remote docs"]));
    let plan = world.plan();
    let Action::TrashRemote { forgets, .. } = &plan.actions[0].action else {
        panic!()
    };
    assert_eq!(
        forgets.len(),
        4,
        "the folder and its three synced descendants"
    );
    settle(&mut world);
}

/// The community client's bug B214: a folder deleted here while a file is added to it there.
#[test]
fn folder_deleted_locally_while_a_file_is_added_remotely_is_salvaged() {
    let mut world = base();
    world.local_remove("docs");
    world.remote_write("docs/new.txt", "added there");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-local docs",
            "download docs/new.txt",
            "trash-remote docs/a.txt"
        ])
    );
    settle(&mut world);
    assert_eq!(
        world.remote_tree(),
        tree(&[
            ("b.txt", Some("b1")),
            ("docs", None),
            ("docs/new.txt", Some("added there"))
        ])
    );
}

/// The community client's bug B211: a folder deleted there holding a local edit.
#[test]
fn folder_deleted_remotely_holding_a_local_edit_is_salvaged() {
    let mut world = base();
    world.synced_file("docs/other.txt", "o");
    world.local_write("docs/a.txt", "edited here");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-remote docs",
            "upload docs/a.txt",
            "trash-local docs/other.txt"
        ])
    );
    settle(&mut world);
    assert_eq!(
        world.local_tree(),
        tree(&[
            ("b.txt", Some("b1")),
            ("docs", None),
            ("docs/a.txt", Some("edited here"))
        ])
    );
}

#[test]
fn folder_deleted_remotely_with_a_new_local_file_is_salvaged() {
    let mut world = base();
    world.local_write("docs/new.txt", "n");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-remote docs",
            "upload docs/new.txt",
            "trash-local docs/a.txt"
        ])
    );
    settle(&mut world);
}

#[test]
fn folder_deleted_locally_and_moved_remotely_comes_back_whole() {
    let mut world = base();
    world.local_remove("docs");
    world.remote_move("docs", "archive");
    assert_eq!(
        plan(&world),
        lines(&["mkdir-local archive", "download archive/a.txt"])
    );
    settle(&mut world);
}

#[test]
fn folder_moved_locally_and_deleted_remotely_comes_back_whole() {
    let mut world = base();
    world.local_move("docs", "archive");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&["mkdir-remote archive", "upload archive/a.txt"])
    );
    settle(&mut world);
}

/// The creation of a folder put back marks, with its intent, its own row and the
/// rows of what comes back with it, on the side where they were deleted; nothing else.
#[test]
fn a_folder_put_back_marks_what_comes_back_with_it_as_vacant() {
    let mut world = base();
    world.synced_folder("docs/sub");
    world.synced_file("docs/sub/c.txt", "c");
    world.local_move("docs", "archive");
    world.remote_trash("docs");
    let vacates: Vec<Vec<String>> = world
        .plan()
        .actions
        .iter()
        .filter_map(|planned| match &planned.action {
            Action::CreateRemoteFolder { vacates, .. } => Some(
                vacates
                    .iter()
                    .map(|&id| world.synced_path(id))
                    .collect::<Vec<_>>(),
            ),
            Action::CreateLocalFolder { .. } => panic!("nothing is created locally"),
            Action::Adopt { .. }
            | Action::Forget { .. }
            | Action::Upload { .. }
            | Action::UploadRevision { .. }
            | Action::Download { .. }
            | Action::DownloadRevision { .. }
            | Action::MoveLocal { .. }
            | Action::MoveRemote { .. }
            | Action::TrashLocal { .. }
            | Action::TrashRemote { .. }
            | Action::RenameLocalToConflictCopy { .. }
            | Action::ReportUnsyncable { .. } => None,
        })
        .map(sorted)
        .collect();
    assert_eq!(
        vacates,
        [
            lines(&["docs", "docs/a.txt", "docs/sub", "docs/sub/c.txt"]),
            lines(&["docs/sub", "docs/sub/c.txt"]),
        ]
    );

    // A folder trashed remotely that only comes back for what was edited in it: its own row.
    let mut world = base();
    world.local_write("docs/a.txt", "a2");
    world.synced_file("docs/b.txt", "b");
    world.remote_trash("docs");
    let vacates: Vec<_> = world
        .plan()
        .actions
        .iter()
        .filter_map(|planned| match &planned.action {
            Action::CreateRemoteFolder { vacates, .. } => Some(vacates.clone()),
            Action::Adopt { .. }
            | Action::Forget { .. }
            | Action::Upload { .. }
            | Action::UploadRevision { .. }
            | Action::Download { .. }
            | Action::DownloadRevision { .. }
            | Action::CreateLocalFolder { .. }
            | Action::MoveLocal { .. }
            | Action::MoveRemote { .. }
            | Action::TrashLocal { .. }
            | Action::TrashRemote { .. }
            | Action::RenameLocalToConflictCopy { .. }
            | Action::ReportUnsyncable { .. } => None,
        })
        .collect();
    assert_eq!(vacates, [vec![world.synced_id("docs")]]);
}

/// What was in the folder may have left it before the trash: until the mirror
/// proves each child gone too, the local folder stays.
#[test]
fn folder_trashed_remotely_known_only_at_its_top_waits_for_its_children_s_verdicts() {
    let mut world = base();
    world.remote_trash_top_only("docs");
    assert_eq!(plan(&world), lines(&["report docs: DeletionBlocked"]));
    let link = world.synced[&world.synced_id("docs/a.txt").0]
        .remote
        .0
        .to_string();
    world.gone.insert(link, pdrive_engine::RemoteGone::Trashed);
    assert_eq!(plan(&world), lines(&["trash-local docs"]));
    settle(&mut world);
}

#[test]
fn a_child_moved_out_before_its_folder_is_deleted_moves_first() {
    let mut world = base();
    world.local_move("docs/a.txt", "a.txt");
    world.local_remove("docs");
    let described = world.describe(&world.plan());
    assert_eq!(
        described,
        ["move-remote docs/a.txt -> a.txt", "trash-remote docs"]
    );
    let plan = world.plan();
    assert_eq!(plan.actions[1].depends_on, [plan.actions[0].id]);
    settle(&mut world);
}

#[test]
fn remote_folder_with_an_incomplete_listing_is_never_trashed() {
    let mut world = base();
    world.remote_incomplete("docs");
    world.local_remove("docs");
    assert_eq!(
        plan(&world),
        lines(&["report docs: DeletionBlocked", "trash-remote docs/a.txt"])
    );
}

#[test]
fn local_folder_holding_an_unsupported_entry_is_never_trashed() {
    let mut world = base();
    world.local_symlink("docs/link");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "report docs/link: LocalUnsupported(Symlink)",
            "report docs: DeletionBlocked",
            "trash-local docs/a.txt",
        ])
    );
}

// --- what cannot be known is never deleted ------------------------------------------------------

#[test]
fn unknown_local_listing_deletes_nothing_below_it() {
    let mut world = base();
    world.synced_file("docs/c.txt", "c");
    world.local_unreadable("docs");
    world.remote_write("docs/a.txt", "a2");
    world.remote_write("docs/new.txt", "n");
    assert_eq!(plan(&world), lines(&["report docs: LocalFolderUnreadable"]));
}

#[test]
fn unknown_local_listing_blocks_the_trash_of_the_folder() {
    let mut world = base();
    world.local_unreadable("docs");
    world.remote_trash("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "report docs: LocalFolderUnreadable",
            "report docs: DeletionBlocked"
        ])
    );
}

/// A file moved into a folder pdrive cannot read is no longer where it
/// was, and nowhere pdrive can see: its absence proves nothing while a folder is unreadable.
#[test]
fn a_file_moved_into_an_unreadable_folder_is_never_trashed_remotely() {
    let mut world = base();
    world.synced_folder("locked");
    world.local_move("docs/a.txt", "locked/a.txt");
    world.local_unreadable("locked");
    assert_eq!(
        plan(&world),
        lines(&[
            "report docs/a.txt: AbsentWhileAFolderIsUnreadable",
            "report locked: LocalFolderUnreadable",
        ])
    );

    let mut world = base();
    world.local_mkdir("private");
    world.local_move("docs", "private/docs");
    world.local_unreadable("private");
    assert_eq!(
        plan(&world),
        lines(&[
            "mkdir-remote private",
            "report docs: AbsentWhileAFolderIsUnreadable",
            "report private: LocalFolderUnreadable",
        ])
    );
}

/// A folder at the place where the remote side moved a folder deleted
/// locally is not that folder because both are folders: the user made it. The move wins over
/// the deletion, so everything the remote folder held comes back.
#[test]
fn a_new_local_folder_where_a_locally_deleted_folder_moved_remotely_is_not_it() {
    let mut world = base();
    world.local_remove("docs");
    world.local_mkdir("archive");
    world.local_write("archive/mine.txt", "mine");
    world.remote_move("docs", "archive");
    settle(&mut world);
    assert!(world.remote_trash.is_empty(), "{:?}", world.remote_trash);
    assert_eq!(
        world.local_tree().get("archive/a.txt"),
        Some(&Some("a1".to_owned()))
    );
}

/// The same on the remote side: a remote folder at the place where the user moved a folder
/// trashed remotely is no proof that pdrive was restoring it there.
#[test]
fn a_new_remote_folder_where_a_remotely_trashed_folder_moved_locally_is_not_it() {
    let mut world = base();
    world.local_move("docs", "archive");
    world.remote_trash("docs");
    world.remote_mkdir("archive");
    world.remote_write("archive/theirs.txt", "theirs");
    settle(&mut world);
    assert!(world.local_trash.is_empty(), "{:?}", world.local_trash);
}

#[test]
fn undecryptable_remote_node_is_never_treated_as_deleted() {
    let mut world = base();
    world.remote_make_undecryptable("b.txt");
    assert_eq!(
        plan(&world),
        lines(&["report <undecryptable>: RemoteUndecryptable"])
    );
}

#[test]
fn undecryptable_remote_child_blocks_the_trash_of_its_folder() {
    let mut world = base();
    world.remote_add_undecryptable("docs");
    world.local_remove("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "report docs/<undecryptable>: RemoteUndecryptable",
            "report docs: DeletionBlocked",
            "trash-remote docs/a.txt",
        ])
    );
}

#[test]
fn remote_node_missing_without_proof_is_left_alone() {
    let mut world = base();
    world.remote_vanish("docs");
    assert_eq!(plan(&world), Vec::<String>::new());
}

#[test]
fn local_signature_change_without_hash_asks_for_the_hash() {
    let mut world = base();
    world.local_write_unhashed("b.txt", "b2");
    let plan = world.plan();
    assert_eq!(world.describe(&plan), Vec::<String>::new());
    assert_eq!(plan.hash_requests.len(), 1);
    assert_eq!(plan.hash_requests[0].path.to_string(), "b.txt");
    world.local_hash("b.txt");
    assert_eq!(self::plan(&world), lines(&["upload-revision b.txt"]));
}

// --- same content, new metadata -----------------------------------------------------------------

#[test]
fn remote_revision_with_the_same_sha1_is_adopted_not_downloaded() {
    let mut world = base();
    world.remote_same_content_revision("b.txt");
    assert_eq!(plan(&world), lines(&["adopt b.txt"]));
    settle(&mut world);
}

#[test]
fn remote_revision_without_sha1_is_downloaded() {
    let mut world = base();
    world.remote_write_without_sha1("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["download-revision b.txt"]));
    settle(&mut world);
}

#[test]
fn local_touch_is_adopted_not_uploaded() {
    let mut world = base();
    world.local_touch("b.txt");
    assert_eq!(plan(&world), lines(&["adopt b.txt"]));
    settle(&mut world);
}

#[test]
fn editor_save_through_a_new_inode_is_an_edit() {
    let mut world = base();
    world.local_replace("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["upload-revision b.txt"]));
    settle(&mut world);
}

#[test]
fn hard_linked_file_is_identified_by_its_path() {
    let mut world = base();
    world.local_hard_link("b.txt");
    world.local_write("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["upload-revision b.txt"]));
}

#[test]
fn set_aside_local_version_is_fetched_again_never_trashed() {
    let mut world = base();
    world.local_write("b.txt", "mine");
    world.remote_write("b.txt", "theirs");
    // The conflict copy was renamed, then the cycle stopped (a crash, a failure).
    let plan = world.plan();
    let rename_only = pdrive_engine::Plan {
        actions: plan
            .actions
            .into_iter()
            .filter(|planned| matches!(planned.action, Action::RenameLocalToConflictCopy { .. }))
            .collect(),
        hash_requests: Vec::new(),
    };
    world.apply(&rename_only);
    let copy = conflicted("b", ".txt");
    assert_eq!(
        plan_of(&world),
        lines(&["download b.txt", &format!("upload {copy}")])
    );
    settle(&mut world);
}

fn plan_of(world: &World) -> Vec<String> {
    plan(world)
}

// --- moves: cycles, swaps, collisions --------------------------------------------------------------

#[test]
fn moves_forming_a_cycle_the_remote_wins() {
    let mut world = World::new();
    world.synced_folder("a");
    world.synced_folder("b");
    world.synced_file("a/x", "x");
    world.local_move("a", "b/a");
    world.remote_move("b", "a/b");
    // The local move of `a` into `b` is undone; `b` then follows the remote move into `a`.
    assert_eq!(
        world.describe(&world.plan()),
        ["move-local b/a -> a", "move-local b -> a/b"]
    );
    settle(&mut world);
    assert_eq!(
        world.local_tree(),
        tree(&[("a", None), ("a/b", None), ("a/x", Some("x"))])
    );
}

#[test]
fn names_swapped_remotely_are_swapped_locally_through_a_parking_name() {
    let mut world = World::new();
    world.synced_file("one", "1");
    world.synced_file("two", "2");
    world.remote_move("one", "tmp");
    world.remote_move("two", "one");
    world.remote_move("tmp", "two");
    let described = world.describe(&world.plan());
    assert_eq!(
        described,
        [
            "move-local one -> .pdrive-swap-1-one",
            "move-local two -> one",
            "move-local .pdrive-swap-1-one -> two"
        ]
    );
    settle(&mut world);
    assert_eq!(
        world.local_tree(),
        tree(&[("one", Some("2")), ("two", Some("1"))])
    );
}

#[test]
fn local_rename_onto_a_name_created_remotely_becomes_a_conflict_copy() {
    let mut world = base();
    world.local_move("b.txt", "c.txt");
    world.remote_write("c.txt", "remote c");
    let copy = conflicted("c", ".txt");
    assert_eq!(
        plan(&world),
        lines(&[
            &format!("move-local c.txt -> {copy}"),
            &format!("move-remote b.txt -> {copy}"),
            "download c.txt",
        ])
    );
    settle(&mut world);
}

#[test]
fn file_moved_remotely_into_a_new_folder_of_its_own_name() {
    let mut world = base();
    world.remote_mkdir("box");
    world.remote_move("b.txt", "box/b.txt");
    world.remote_move("box", "b.txt");
    // Remotely: folder `b.txt` holding the file `b.txt`; locally the file sits on that name.
    assert_eq!(
        world.describe(&world.plan()),
        [
            "move-local b.txt -> .pdrive-swap-1-b.txt",
            "mkdir-local b.txt",
            "move-local .pdrive-swap-1-b.txt -> b.txt/b.txt"
        ]
    );
    settle(&mut world);
}

// --- names ------------------------------------------------------------------------------------

#[test]
fn remote_names_linux_cannot_hold_are_reported_never_applied() {
    let mut world = base();
    world.remote_write("bad", "x");
    world.remote_rename_raw("bad", "a/b");
    world.remote_write("dots", "y");
    world.remote_rename_raw("dots", "..");
    world.remote_write("long", "z");
    world.remote_rename_raw("long", &"é".repeat(128));
    let described = plan(&world);
    assert_eq!(
        described,
        lines(&[
            "report a/b: RemoteNameUnsyncable(ContainsSlash)",
            "report ..: RemoteNameUnsyncable(DotOrDotDot)",
            &format!("report {}: RemoteNameUnsyncable(TooLong)", "é".repeat(128)),
        ])
    );
}

#[test]
fn synced_file_renamed_remotely_to_an_unsyncable_name_is_frozen_not_deleted() {
    let mut world = base();
    world.remote_rename_raw("b.txt", "b/c");
    assert_eq!(
        plan(&world),
        lines(&["report b/c: RemoteNameUnsyncable(ContainsSlash)"])
    );
}

#[test]
fn remote_pdrive_folder_at_the_root_is_reserved() {
    let mut world = base();
    world.remote_mkdir(".pdrive");
    world.remote_mkdir("docs/.pdrive");
    assert_eq!(
        plan(&world),
        lines(&["mkdir-local docs/.pdrive", "report .pdrive: ReservedName"])
    );
}

#[test]
fn local_name_that_is_not_utf8_is_reported_never_uploaded() {
    let mut world = base();
    world.local_not_utf8("weird", "w");
    assert_eq!(plan(&world), lines(&["report weird: LocalNameNotUtf8"]));
}

#[test]
fn local_symlink_is_reported_and_holds_its_name() {
    let mut world = base();
    world.local_symlink("link");
    world.remote_write("link", "remote");
    assert_eq!(
        plan(&world),
        lines(&[
            "report link: LocalUnsupported(Symlink)",
            "report link: NameTaken",
        ])
    );
}

#[test]
fn names_differing_only_by_case_or_normalization_are_two_names() {
    let mut world = base();
    world.remote_write("B.txt", "upper");
    world.remote_write("caf\u{e9}", "nfc");
    world.local_write("cafe\u{301}", "nfd");
    assert_eq!(
        plan(&world),
        lines(&["download B.txt", "download caf\u{e9}", "upload cafe\u{301}"])
    );
    settle(&mut world);
}

// --- first sync merge -----------------------------------------------------------------------

#[test]
fn first_sync_merges_two_trees_and_deletes_nothing() {
    let mut world = World::new();
    world.local_mkdir("docs");
    world.local_write("docs/same.txt", "same");
    world.local_write("docs/differs.txt", "local version");
    world.local_write("docs/only-local.txt", "l");
    world.local_write("docs/no-sha1.txt", "maybe same");
    world.remote_mkdir("docs");
    world.remote_write("docs/same.txt", "same");
    world.remote_write("docs/differs.txt", "remote version");
    world.remote_write("docs/only-remote.txt", "r");
    world.remote_write_without_sha1("docs/no-sha1.txt", "maybe same");
    let differs = conflicted("differs", ".txt");
    let no_sha1 = conflicted("no-sha1", ".txt");
    assert_eq!(
        plan(&world),
        lines(&[
            "adopt docs",
            "adopt docs/same.txt",
            &format!("conflict-copy docs/differs.txt -> docs/{differs}"),
            "download docs/differs.txt",
            &format!("upload docs/{differs}"),
            &format!("conflict-copy docs/no-sha1.txt -> docs/{no_sha1}"),
            "download docs/no-sha1.txt",
            &format!("upload docs/{no_sha1}"),
            "download docs/only-remote.txt",
            "upload docs/only-local.txt",
        ])
    );
    let plan = world.plan();
    assert!(!plan.actions.iter().any(|planned| matches!(
        planned.action,
        Action::TrashLocal { .. } | Action::TrashRemote { .. } | Action::Forget { .. }
    )));
    settle(&mut world);
}

#[test]
fn first_sync_waits_for_the_local_hash_before_comparing() {
    let mut world = World::new();
    world.local_write_unhashed("a.txt", "same");
    world.remote_write("a.txt", "same");
    let plan = world.plan();
    assert_eq!(world.describe(&plan), Vec::<String>::new());
    assert_eq!(plan.hash_requests[0].path.to_string(), "a.txt");
    world.local_hash("a.txt");
    assert_eq!(self::plan(&world), lines(&["adopt a.txt"]));
}

// --- order and dependencies ----------------------------------------------------------------------

#[test]
fn deep_new_trees_are_created_parents_first() {
    let mut world = World::new();
    world.local_mkdir("a");
    world.local_mkdir("a/b");
    world.local_mkdir("a/b/c");
    world.local_write("a/b/c/f.txt", "f");
    world.remote_mkdir("x");
    world.remote_mkdir("x/y");
    world.remote_write("x/y/g.txt", "g");
    let plan = world.plan();
    let described = world.describe(&plan);
    let position = |line: &str| {
        described
            .iter()
            .position(|candidate| candidate == line)
            .unwrap()
    };
    assert!(position("mkdir-remote a") < position("mkdir-remote a/b"));
    assert!(position("mkdir-remote a/b") < position("mkdir-remote a/b/c"));
    assert!(position("mkdir-remote a/b/c") < position("upload a/b/c/f.txt"));
    assert!(position("mkdir-local x") < position("mkdir-local x/y"));
    assert!(position("mkdir-local x/y") < position("download x/y/g.txt"));
    let upload = &plan.actions[position("upload a/b/c/f.txt")];
    assert!(
        upload
            .depends_on
            .contains(&plan.actions[position("mkdir-remote a/b/c")].id)
    );
    settle(&mut world);
}

#[test]
fn a_name_freed_by_a_trash_is_taken_after_it() {
    let mut world = base();
    world.local_remove("b.txt");
    world.local_mkdir("b.txt");
    let described = world.describe(&world.plan());
    assert_eq!(described, ["trash-remote b.txt", "mkdir-remote b.txt"]);
    let plan = world.plan();
    assert_eq!(plan.actions[1].depends_on, [plan.actions[0].id]);
    settle(&mut world);
}

#[test]
fn paths_of_later_actions_follow_earlier_moves() {
    let mut world = base();
    world.remote_move("docs", "papers");
    world.remote_write("papers/a.txt", "a2");
    world.remote_write("papers/new.txt", "n");
    let described = world.describe(&world.plan());
    assert_eq!(
        described,
        [
            "move-local docs -> papers",
            "download papers/new.txt",
            "download-revision papers/a.txt"
        ]
    );
    settle(&mut world);
}
