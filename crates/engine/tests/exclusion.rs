//! Selective sync (`DEVELOPER_GUIDE` § Selective sync): what may be excluded, and what the engine
//! does with an excluded folder — nothing, on either side, ever, except keeping the local side out
//! of it.

#![cfg(test)]

mod common;

use common::{World, lines, sorted, tree};
use pdrive_engine::exclusion::{
    NotExcludable, NotSynced, Pending, Removal, SyncedNotExcludable, removal,
};
use pdrive_engine::{LinkId, LocalPath, NodeName, UnsupportedKind, UnsyncableReason};

fn plan(world: &World) -> Vec<String> {
    sorted(world.describe(&world.plan()))
}

/// Syncs to rest: the local side equals Proton Drive outside the excluded folders, nothing lost,
/// one more cycle does nothing.
fn settle(world: &mut World) {
    world.sync();
    assert_eq!(world.local_tree(), world.included_remote_tree());
    world.assert_nothing_lost();
    assert_eq!(
        plan(world),
        Vec::<String>::new(),
        "one more cycle does nothing"
    );
}

fn path(text: &str) -> LocalPath {
    LocalPath::new(
        text.split('/')
            .map(|name| NodeName::new(name.to_owned()).unwrap())
            .collect(),
    )
    .unwrap()
}

fn not_synced(at: &str, pending: Pending) -> Result<(), NotExcludable> {
    Err(NotExcludable::NotSynced(NotSynced {
        path: Some(path(at)),
        pending,
    }))
}

fn base() -> World {
    let mut world = World::new();
    world.synced_folder("docs");
    world.synced_file("docs/a.txt", "a1");
    world.synced_folder("docs/sub");
    world.synced_file("docs/sub/c.txt", "c1");
    world.synced_file("b.txt", "b1");
    world
}

// --- exclude add ---------------------------------------------------------------------------

#[test]
fn an_excluded_folder_leaves_the_disk_and_stays_in_proton_drive() {
    let mut world = base();
    let remote_before = world.remote_tree();
    world.exclude("docs").unwrap();
    assert_eq!(world.local_tree(), tree(&[("b.txt", Some("b1"))]));
    assert_eq!(world.remote_tree(), remote_before);
    assert_eq!(world.synced.len(), 1, "the rows of docs are forgotten");
    // Nothing to do on either side: no trash in Proton Drive, no download.
    assert_eq!(plan(&world), Vec::<String>::new());
    settle(&mut world);
    assert_eq!(world.remote_tree(), remote_before);
    let trashed: Vec<&str> = world
        .local_trash
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(trashed, ["docs/a.txt", "docs/sub/c.txt"]);
}

#[test]
fn a_folder_holding_a_file_not_uploaded_yet_is_not_excluded() {
    let mut world = base();
    world.local_write("docs/sub/new.txt", "n");
    let local_before = world.local_tree();
    assert_eq!(
        world.exclude("docs"),
        not_synced("docs/sub/new.txt", Pending::NotInProtonDrive)
    );
    assert_eq!(world.local_tree(), local_before, "nothing removed");
    assert!(world.excluded.is_empty());
    assert_eq!(plan(&world), lines(&["upload docs/sub/new.txt"]));
}

#[test]
fn a_folder_with_changes_not_synced_yet_is_not_excluded() {
    let mut edited = base();
    edited.local_write("docs/a.txt", "a2");
    assert_eq!(
        edited.exclude("docs"),
        not_synced("docs/a.txt", Pending::ChangedHere)
    );

    let mut moved_in = base();
    moved_in.local_move("b.txt", "docs/b.txt");
    assert_eq!(
        moved_in.exclude("docs"),
        not_synced("docs/b.txt", Pending::ChangedHere)
    );

    let mut deleted = base();
    deleted.local_remove("docs/sub/c.txt");
    assert_eq!(
        deleted.exclude("docs"),
        not_synced("docs/sub/c.txt", Pending::DeletedHere)
    );

    let mut link = base();
    link.local_symlink("docs/link");
    assert_eq!(
        link.exclude("docs"),
        not_synced(
            "docs/link",
            Pending::Unsyncable(UnsyncableReason::LocalUnsupported(UnsupportedKind::Symlink))
        )
    );

    let mut unreadable = base();
    unreadable.local_unreadable("docs/sub");
    assert_eq!(
        unreadable.exclude("docs"),
        not_synced(
            "docs/sub",
            Pending::Unsyncable(UnsyncableReason::LocalFolderUnreadable)
        )
    );

    let mut renamed_remotely = base();
    renamed_remotely.remote_move("docs", "papers");
    assert_eq!(
        renamed_remotely.exclude("docs"),
        not_synced("docs", Pending::ChangedInProtonDrive)
    );
    for world in [
        edited,
        moved_in,
        deleted,
        link,
        unreadable,
        renamed_remotely,
    ] {
        assert!(world.excluded.is_empty());
        assert!(world.local_trash.is_empty());
    }
}

#[test]
fn an_edit_in_proton_drive_not_downloaded_yet_does_not_prevent_the_exclusion() {
    // The newer version is in Proton Drive: nothing is lost by taking the older one off the disk.
    let mut world = base();
    world.remote_write("docs/a.txt", "a2");
    world.remote_write("docs/new.txt", "n");
    world.exclude("docs").unwrap();
    assert_eq!(plan(&world), Vec::<String>::new());
    settle(&mut world);
}

#[test]
fn only_folders_that_exist_and_are_not_excluded_yet_can_be_excluded() {
    let mut world = base();
    assert_eq!(world.exclude("b.txt"), Err(NotExcludable::NotAFolder));
    assert_eq!(world.exclude("nowhere"), Err(NotExcludable::NotFound));
    assert_eq!(world.exclude("docs/nowhere"), Err(NotExcludable::NotFound));
    world.exclude("docs").unwrap();
    assert_eq!(world.exclude("docs"), Err(NotExcludable::AlreadyExcluded));
    assert_eq!(
        world.exclude("docs/sub"),
        Err(NotExcludable::AlreadyExcluded)
    );
}

#[test]
fn a_folder_only_in_proton_drive_is_excluded_before_it_is_downloaded() {
    let mut world = base();
    world.remote_mkdir("big");
    world.remote_write("big/huge.iso", "h");
    world.exclude("big").unwrap();
    assert_eq!(plan(&world), Vec::<String>::new());
    settle(&mut world);
    assert!(!world.local_tree().contains_key("big"));
}

#[test]
fn a_synced_folder_moved_elsewhere_is_not_excluded_by_its_new_path() {
    // Found by the long property campaign: taken for a folder only in Proton Drive, it was
    // excluded without the checks of its local copy.
    let mut world = base();
    world.remote_move("docs", "papers");
    assert_eq!(
        world.exclude("papers"),
        not_synced("papers", Pending::ChangedInProtonDrive)
    );
    let mut moved_in = base();
    moved_in.remote_mkdir("new");
    moved_in.remote_move("b.txt", "new/b.txt");
    assert_eq!(
        moved_in.exclude("new"),
        not_synced("new", Pending::ChangedInProtonDrive)
    );
}

#[test]
fn a_folder_whose_parent_moved_on_one_side_is_not_excluded_until_synced() {
    let mut local_side = base();
    local_side.local_move("docs", "papers");
    assert_eq!(
        local_side.exclude("docs/sub"),
        not_synced("docs/sub", Pending::ChangedHere)
    );
    let mut remote_side = base();
    remote_side.remote_move("docs", "papers");
    assert_eq!(
        remote_side.exclude("docs/sub"),
        not_synced("docs/sub", Pending::ChangedInProtonDrive)
    );
    // Once synced, at its new place.
    remote_side.sync();
    remote_side.exclude("papers/sub").unwrap();
    assert!(!remote_side.local_tree().contains_key("papers/sub"));
}

#[test]
fn a_folder_holding_what_cannot_be_read_in_proton_drive_is_not_excluded() {
    let mut world = base();
    world.remote_make_undecryptable("docs/sub/c.txt");
    assert_eq!(
        world.exclude("docs"),
        not_synced("docs/sub/c.txt", Pending::UncheckedInProtonDrive)
    );
    assert!(world.local_tree().contains_key("docs/sub/c.txt"));
}

#[test]
fn a_node_moved_into_an_excluded_folder_that_cannot_be_read_stays_here() {
    // Found by the long property campaign: its local copy may be the only one that can be read.
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_move("b.txt", "docs/b.txt");
    world.remote_make_undecryptable("docs/b.txt");
    assert_eq!(plan(&world), lines(&["report b.txt: RemoteUndecryptable"]));
    assert!(world.local_tree().contains_key("b.txt"));
}

#[test]
fn a_folder_in_proton_drive_and_here_not_merged_yet_is_not_excluded() {
    let mut world = base();
    world.remote_mkdir("big");
    world.local_mkdir("big");
    assert_eq!(
        world.exclude("big"),
        not_synced("big", Pending::NotInProtonDrive)
    );
}

// --- an excluded folder --------------------------------------------------------------------

#[test]
fn changes_in_proton_drive_inside_an_excluded_folder_are_ignored() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_write("docs/a.txt", "a2");
    world.remote_write("docs/new.txt", "n");
    world.remote_mkdir("docs/more");
    world.remote_move("docs/sub/c.txt", "docs/c.txt");
    world.remote_trash("docs/sub");
    assert_eq!(plan(&world), Vec::<String>::new());
}

#[test]
fn a_local_folder_where_an_excluded_one_is_is_neither_uploaded_nor_deleted() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.local_mkdir("docs");
    world.local_write("docs/mine.txt", "m");
    assert_eq!(plan(&world), lines(&["report docs: SelectiveSyncConflict"]));
    world.sync();
    assert_eq!(
        world.local_tree(),
        tree(&[
            ("b.txt", Some("b1")),
            ("docs", None),
            ("docs/mine.txt", Some("m")),
        ])
    );
    assert_eq!(world.reports, ["report docs: SelectiveSyncConflict"]);
    world.assert_nothing_lost();
}

#[test]
fn a_synced_folder_renamed_here_to_an_excluded_name_is_left_alone() {
    let mut world = World::new();
    world.synced_folder("ex");
    world.synced_folder("mine");
    world.synced_file("mine/m.txt", "m1");
    world.exclude("ex").unwrap();
    world.local_move("mine", "ex");
    assert_eq!(plan(&world), lines(&["report ex: SelectiveSyncConflict"]));
    world.sync();
    assert!(world.remote_link("mine/m.txt").is_some(), "never trashed");
}

#[test]
fn a_file_moved_into_an_excluded_folder_by_another_client_leaves_the_disk() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_move("b.txt", "docs/b.txt");
    assert_eq!(plan(&world), lines(&["trash-local b.txt"]));
    settle(&mut world);
    assert!(world.remote_link("docs/b.txt").is_some());
    assert!(world.synced.is_empty());
}

#[test]
fn a_file_edited_here_while_moved_into_an_excluded_folder_is_uploaded_again() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_move("b.txt", "docs/b.txt");
    world.local_write("b.txt", "b2");
    assert_eq!(plan(&world), lines(&["upload b.txt"]));
    settle(&mut world);
    assert_eq!(world.remote_tree()["b.txt"].as_deref(), Some("b2"));
    assert_eq!(world.remote_tree()["docs/b.txt"].as_deref(), Some("b1"));
}

#[test]
fn a_node_moved_out_of_an_excluded_folder_comes_back() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_move("docs/sub", "sub");
    assert_eq!(
        plan(&world),
        lines(&["mkdir-local sub", "download sub/c.txt"])
    );
    settle(&mut world);
}

#[test]
fn an_excluded_folder_moved_by_another_client_stays_excluded() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.remote_move("docs", "papers");
    assert_eq!(plan(&world), Vec::<String>::new());
    // Its old name is free again; its new one is taken.
    world.local_mkdir("docs");
    world.local_mkdir("papers");
    assert_eq!(
        plan(&world),
        lines(&["mkdir-remote docs", "report papers: SelectiveSyncConflict"])
    );
}

#[test]
fn deleting_here_the_folder_that_holds_an_excluded_one_trashes_nothing_of_it() {
    let mut world = World::new();
    world.synced_folder("p");
    world.synced_file("p/f.txt", "f1");
    world.synced_folder("p/e");
    world.synced_file("p/e/x.txt", "x1");
    world.exclude("p/e").unwrap();
    world.local_remove("p");
    assert_eq!(
        plan(&world),
        lines(&["report p: DeletionBlocked", "trash-remote p/f.txt"])
    );
    world.sync();
    assert!(world.remote_link("p/e/x.txt").is_some());
    assert!(world.remote_link("p/f.txt").is_none());
    // Included again, the folder comes back with it.
    world.include("p/e");
    settle(&mut world);
    assert_eq!(world.local_tree()["p/e/x.txt"].as_deref(), Some("x1"));
}

// --- exclude remove ------------------------------------------------------------------------

#[test]
fn an_excluded_folder_included_again_is_downloaded() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.include("docs");
    assert_eq!(
        plan(&world),
        lines(&[
            "download docs/a.txt",
            "download docs/sub/c.txt",
            "mkdir-local docs",
            "mkdir-local docs/sub",
        ])
    );
    settle(&mut world);
}

#[test]
fn included_again_it_merges_with_a_local_folder_of_the_same_name() {
    let mut world = base();
    world.exclude("docs").unwrap();
    world.local_mkdir("docs");
    world.local_write("docs/mine.txt", "m");
    world.local_mkdir("docs/sub");
    world.local_write("docs/sub/c.txt", "c-local");
    world.include("docs");
    settle(&mut world);
    let remote = world.remote_tree();
    assert_eq!(remote["docs/a.txt"].as_deref(), Some("a1"));
    assert_eq!(remote["docs/mine.txt"].as_deref(), Some("m"));
    assert_eq!(remote["docs/sub/c.txt"].as_deref(), Some("c1"));
    assert!(
        remote
            .values()
            .any(|content| content.as_deref() == Some("c-local")),
        "the local version is kept as a conflicted copy: {remote:?}"
    );
}

// --- after a stop between the two steps of `exclude add` -----------------------------------

#[test]
fn an_exclusion_stopped_halfway_is_carried_out_or_given_up() {
    let world = base();
    let link = LinkId(world.remote_link("docs").unwrap().into());
    let decide = |world: &World| {
        let (observation, _) = world.observation();
        removal(
            &world.synced_tree(),
            &observation,
            &world.remote_observation(),
            &world.exclusions(),
            &link,
        )
    };
    // Stopped before the trash: still synced as it was.
    let Removal::Trash {
        path: trashed_path,
        rows,
        ..
    } = decide(&world)
    else {
        panic!("{:?}", decide(&world));
    };
    assert_eq!(trashed_path.to_string(), "docs");
    assert_eq!(rows.len(), 4);

    // Stopped after the trash: gone from the disk.
    let mut trashed = base();
    trashed.local_remove("docs");
    assert!(matches!(decide(&trashed), Removal::Gone { rows } if rows.len() == 4));

    // Changed meanwhile: given up, nothing removed.
    let mut changed = base();
    changed.local_write("docs/new.txt", "n");
    assert_eq!(
        decide(&changed),
        Removal::GiveUp(SyncedNotExcludable::NotSynced(NotSynced {
            path: Some(path("docs/new.txt")),
            pending: Pending::NotInProtonDrive,
        }))
    );
}
