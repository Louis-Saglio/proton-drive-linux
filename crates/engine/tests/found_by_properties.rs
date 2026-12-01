//! What the seeded property tests (`tests/properties.rs`, ticket 011) found, each fixed in the
//! engine and pinned here by its reduced case.

#![cfg(test)]

mod common;

use std::collections::HashMap;

use common::{LocalKind, Mishap, World, lines, sorted, tree};
use pdrive_engine::guards::{DeletionAllowance, RemoteMode, hold_deletions};
use pdrive_engine::{
    Action, ActionId, ContentSignature, FileSize, LinkId, LocalFileBinding, LocalFileState,
    LocalFolderBinding, LocalIdentity, ModificationTime, NodeName, Plan, RemoteBinding, RevisionId,
    Sha1Digest, SyncedFile, SyncedId, SyncedKind, SyncedNode, SyncedParent, SyncedTree,
};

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

/// The id of the action described as `line` in `plan`.
fn action(world: &World, plan: &Plan, line: &str) -> ActionId {
    let described = world.describe(plan);
    let index = described
        .iter()
        .position(|candidate| candidate == line)
        .unwrap_or_else(|| panic!("no {line:?} in {described:?}"));
    plan.actions[index].id
}

fn depends(plan: &Plan, action: ActionId, on: ActionId) -> bool {
    plan.actions
        .iter()
        .find(|planned| planned.id == action)
        .is_some_and(|planned| planned.depends_on.contains(&on))
}

/// Livelock: the row of a new folder, parked while a frozen row held its place, took the
/// other parking name each cycle (`.pdrive-swap-1-A`, `.pdrive-swap-2-A`, …) and never rested.
#[test]
fn a_row_parked_behind_a_frozen_row_stays_parked() {
    let mut world = World::new();
    world.synced_folder("A");
    world.local_remove("A");
    world.remote_move("A", ".pdrive");
    world.sync();
    world.remote_mkdir("A");
    world.sync();
    assert_eq!(plan(&world), lines(&["report .pdrive: ReservedName"]));
    assert!(world.local.contains_key(["A".to_owned()].as_slice()));
}

/// The new revision of a file was downloaded before the file's own move (which waited for a
/// name freed later in the plan): the move then expected the file as it was before.
#[test]
fn a_downloaded_revision_waits_for_the_move_of_its_file() {
    let mut world = World::new();
    world.synced_file("a", "v1");
    world.remote_move("a", "b");
    world.remote_write("b", "v2");
    world.local_write("b", "v3");
    let planned = world.plan();
    let described = world.describe(&planned);
    let moved = described
        .iter()
        .position(|line| line == "move-local a -> b")
        .unwrap();
    let downloaded = described
        .iter()
        .position(|line| line.starts_with("download-revision"))
        .unwrap();
    assert!(moved < downloaded, "{described:?}");
    settle(&mut world);
}

/// The links of a hard-linked file are synced by path, one row each: two rows share the inode,
/// which `SyncedTree::new` refused (the whole state became unreadable).
#[test]
fn two_rows_may_share_the_inode_of_a_hard_linked_file() {
    let mut world = World::new();
    world.local_write("x", "c");
    world.local_hard_link("x");
    let link = world.local[["x".to_owned()].as_slice()].clone();
    world.local.insert(vec!["y".to_owned()], link);
    settle(&mut world);
    assert_eq!(
        world.remote_tree(),
        tree(&[("x", Some("c")), ("y", Some("c"))])
    );
}

#[test]
fn only_files_may_share_an_inode_in_the_synced_state() {
    let identity = LocalIdentity {
        device: 1,
        inode: 7,
    };
    let file = |id: u64, name: &str| SyncedNode {
        id: SyncedId(id),
        parent: SyncedParent::Root,
        name: NodeName::new(name.to_owned()).unwrap(),
        remote: LinkId(format!("L{id}").into()),
        remote_binding: RemoteBinding::Bound,
        kind: SyncedKind::File(SyncedFile {
            local: LocalFileBinding::Bound(LocalFileState {
                identity,
                signature: ContentSignature {
                    size: FileSize(1),
                    modified: ModificationTime::new(1, 0).unwrap(),
                },
            }),
            sha1: Sha1Digest([0; 20]),
            revision: RevisionId("R".into()),
        }),
    };
    let folder = |id: u64, name: &str| SyncedNode {
        id: SyncedId(id),
        parent: SyncedParent::Root,
        name: NodeName::new(name.to_owned()).unwrap(),
        remote: LinkId(format!("L{id}").into()),
        remote_binding: RemoteBinding::Bound,
        kind: SyncedKind::Folder {
            local: LocalFolderBinding::Bound(identity),
        },
    };
    assert!(SyncedTree::new(vec![file(1, "x"), file(2, "y")]).is_ok());
    assert!(SyncedTree::new(vec![folder(1, "x"), folder(2, "y")]).is_err());
    assert!(SyncedTree::new(vec![folder(1, "x"), file(2, "y")]).is_err());
}

/// A move recorded the place a `forget` freed earlier in the plan without depending on it:
/// the forget failed, and two rows held the same place.
#[test]
fn a_row_never_takes_a_place_whose_release_failed() {
    let mut world = World::new();
    world.synced_folder("A");
    world.synced_file("A/b", "v2");
    world.synced_file("A/a", "v4");
    world.remote_trash("A/a");
    world.remote_move("A/b", "A/a");
    let first = world.plan();
    let trash = action(&world, &first, "trash-local A/a");
    world.apply_with(&first, &HashMap::from([(trash, Mishap::LosesRecord)]));
    let second = world.plan();
    let forget = action(&world, &second, "forget A/a");
    let moved = action(&world, &second, "move-local A/b -> A/a");
    assert!(depends(&second, moved, forget));
    world.apply_with(&second, &HashMap::from([(forget, Mishap::Fails)]));
    world.synced_tree();
    settle(&mut world);
}

/// A row was put under a row this plan moved earlier, without depending on that move: the
/// move failed, and the rows formed a cycle (a folder under its former child).
#[test]
fn a_row_never_hangs_under_a_row_whose_move_failed() {
    let mut world = World::new();
    world.synced_folder("a");
    world.synced_folder("a/a");
    world.local_move("a/a", "b");
    world.remote_move("a/a", "b");
    world.remote_move("a", "b/a");
    let planned = world.plan();
    let adopt = action(&world, &planned, "adopt b");
    let moved = action(&world, &planned, "move-local a -> b/a");
    assert!(depends(&planned, moved, adopt));
    world.apply_with(&planned, &HashMap::from([(adopt, Mishap::Fails)]));
    world.synced_tree();
    settle(&mut world);
}

/// The same, one level up: the row went under a row whose own place stayed, but one of whose
/// ancestors this plan moved; that move failed, and the rows formed a cycle.
#[test]
fn a_row_never_hangs_under_a_row_whose_ancestor_s_move_failed() {
    let mut world = World::new();
    world.synced_folder("c.txt");
    world.synced_folder("c.txt/a");
    world.synced_file("a", "v1");
    world.synced_folder("c.txt/a/a");
    world.remote_mkdir("c.txt/a/b");
    world.sync();
    world.remote_write("a", "v2");
    world.local_move("c.txt/a", ".hidden");
    world.remote_move("c.txt/a", ".hidden");
    world.remote_mkdir(".hidden/a/a");
    world.remote_move("c.txt", ".hidden/a/b");
    let planned = world.plan();
    let adopt = action(&world, &planned, "adopt .hidden");
    let moved = action(&world, &planned, "move-local c.txt -> .hidden/a/b");
    assert!(depends(&planned, moved, adopt));
    world.apply_with(&planned, &HashMap::from([(adopt, Mishap::Fails)]));
    world.synced_tree();
    settle(&mut world);
}

/// Deadlock (`Stalled`): a child parked out of a folder to trash, to take that folder's name;
/// the trash still waited for the child's last move, which waited for the name. (Since the
/// folder to trash is parked itself, out of the child's way.)
#[test]
fn a_folder_to_trash_makes_way_for_its_child_taking_its_name() {
    let mut world = World::new();
    world.synced_folder("A");
    world.synced_file("A/A", "v3");
    world.synced_folder("c");
    world.remote_move("A", "c/a");
    world.remote_move("c/a/A", "A");
    world.remote_trash("c");
    assert_eq!(
        world.describe(&world.plan()),
        [
            "trash-local c",
            "move-local A -> .pdrive-swap-1-A",
            "move-local .pdrive-swap-1-A/A -> A",
            "trash-local .pdrive-swap-1-A",
        ]
    );
    settle(&mut world);
}

/// Deadlock (`Stalled`): a folder to trash sat where another folder had to be created, and a
/// child had to go from the first to the second. The folder to trash is now parked too.
#[test]
fn a_folder_to_trash_is_parked_when_its_name_is_wanted() {
    let mut world = World::new();
    world.synced_folder("b");
    world.synced_folder("h");
    world.synced_folder("h/a");
    world.synced_folder("h/A");
    world.remote_trash("h/A");
    world.remote_move("b", "h/A");
    world.local_remove("b");
    world.local_move("h/a", "h/A/a");
    world.remote_move("h/a", "h/A/a");
    assert_eq!(
        world.describe(&world.plan()),
        [
            "move-local h/A -> h/.pdrive-swap-1-A",
            "mkdir-local h/A",
            "move-local h/.pdrive-swap-1-A/a -> h/A/a",
            "trash-local h/.pdrive-swap-1-A",
        ]
    );
    settle(&mut world);
}

/// Deadlock (`Stalled`): the parking name was free on both sides but a row held it (a user's
/// folder that bears that very name, moved away).
#[test]
fn a_parking_name_avoids_the_places_rows_hold() {
    let mut world = World::new();
    world.synced_folder("h");
    world.synced_folder("h/.pdrive-swap-1-a");
    world.synced_folder("h/a");
    world.remote_trash("h/a");
    world.local_move("h/.pdrive-swap-1-a", "h/a/a");
    world.remote_move("h/.pdrive-swap-1-a", "h/a");
    assert_eq!(
        world.describe(&world.plan()),
        [
            "move-local h/a -> h/.pdrive-swap-2-a",
            "move-local h/.pdrive-swap-2-a/a -> h/a",
            "trash-local h/.pdrive-swap-2-a",
        ]
    );
    settle(&mut world);
}

/// A file set aside by an edit conflict, whose download back was done but not recorded, was
/// found again yet never bound (`adoption` ignored set-aside rows); its old folder's trash
/// then left its row without a parent.
#[test]
fn a_set_aside_file_found_again_is_bound_and_keeps_its_parent() {
    let mut world = World::new();
    world.synced_folder("h");
    world.synced_file("h/f", "v1");
    world.local_move("h", "b");
    world.remote_move("h", "b");
    world.remote_write("b/f", "v3");
    world.remote_move("b/f", "f");
    world.local_write("b/f", "v2");
    let conflict = world.plan();
    let download = action(&world, &conflict, "download f");
    world.apply_with(&conflict, &HashMap::from([(download, Mishap::LosesRecord)]));
    assert_eq!(plan(&world), lines(&["adopt f"]));
    world.local_remove("b");
    settle(&mut world);
}

/// A remote node absent from the mirror, under a trashed folder, was taken for gone with it;
/// but it had left the folder before (moved by another client, the mirror not up to date):
/// its local version was trashed. Each remote node now needs its own verdict.
#[test]
fn a_node_that_left_a_folder_before_its_trash_is_not_taken_for_gone() {
    let mut world = World::new();
    world.synced_folder("a");
    world.synced_folder("a/a");
    world.synced_file("a/a/a", "v1");
    world.remote_move("a/a/a", "b");
    world.remote_trash("a");
    world.remote_vanish("b");
    assert!(
        !plan(&world)
            .iter()
            .any(|line| line.starts_with("trash-local")),
        "{:?}",
        plan(&world)
    );
    world.hidden.clear();
    settle(&mut world);
    assert_eq!(world.local_tree(), tree(&[("b", Some("v1"))]));
}

/// A folder trashed remotely is restored to keep a local addition, while the trash of its
/// files waits for confirmation (mass deletion). The restore gives the folder's row a new link:
/// the files stay proved gone only because the mirror proves each of them (it cascades a
/// folder's verdict onto what it knew, ARCHITECTURE § 6.2); with the folder's verdict alone
/// they were frozen for good, silently.
#[test]
fn a_salvaged_folder_s_files_stay_proved_gone_while_their_deletion_waits() {
    let mut world = World::new();
    world.synced_folder("d");
    for file in 0..37 {
        world.synced_file(&format!("d/f{file}"), &format!("v{file}"));
    }
    world.synced_file("r", "r");
    world.local_mkdir("d/a");
    world.remote_mkdir("d/a");
    world.remote_trash_known("d");
    for _ in 0..10 {
        let guarded = hold_deletions(
            world.plan(),
            &world.synced_tree(),
            RemoteMode::Steady,
            DeletionAllowance::AskFirst,
        );
        assert!(guarded.mass_deletion.is_some());
        if !guarded
            .plan
            .actions
            .iter()
            .any(|planned| !matches!(planned.action, Action::ReportUnsyncable { .. }))
        {
            break;
        }
        world.apply(&guarded.plan);
    }
    assert!(world.local_trash.is_empty());
    assert_eq!(
        world.remote_tree(),
        tree(&[("d", None), ("d/a", None), ("r", Some("r"))])
    );
    settle(&mut world);
    assert_eq!(world.local_tree(), world.remote_tree());
    assert!(world.local.values().all(
        |node| !matches!(&node.kind, LocalKind::File { content, .. } if content.starts_with('v'))
    ));
}
