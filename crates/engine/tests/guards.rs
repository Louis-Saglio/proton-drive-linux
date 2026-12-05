//! Safety guards (ARCHITECTURE § 6.7).

#![cfg(test)]

mod common;

use common::{World, lines, sorted};
use pdrive_engine::guards::{
    DeletionAllowance, HoldCause, LocalRootRecord, LocalRootState, MassDeletion, RemoteMode,
    RemoteRootObservation, RemoteRootRecord, RemoteRootStatus, RootMarker, RootProblem,
    check_roots, hold_deletions,
};
use pdrive_engine::{ActionId, LinkId, LocalInode, LocalObservation, SyncedTree, VolumeId};

const ROOT_IDENTITY: LocalInode = LocalInode(2);

fn local_record() -> LocalRootRecord {
    LocalRootRecord {
        identity: ROOT_IDENTITY,
        marker: RootMarker("marker".to_owned()),
    }
}

fn remote_record() -> RemoteRootRecord {
    RemoteRootRecord {
        volume: VolumeId("V".to_owned()),
        link: LinkId("ROOT".into()),
    }
}

fn healthy_local() -> LocalRootState {
    LocalRootState::Present {
        identity: ROOT_IDENTITY,
        marker: Some(RootMarker("marker".to_owned())),
    }
}

fn healthy_remote() -> RemoteRootObservation {
    RemoteRootObservation {
        volume: VolumeId("V".to_owned()),
        link: LinkId("ROOT".into()),
        status: RemoteRootStatus::Active,
    }
}

fn check(
    local: &LocalRootState,
    observation: &LocalObservation,
    remote: &RemoteRootObservation,
    synced: &SyncedTree,
) -> Result<(), RootProblem> {
    check_roots(
        &local_record(),
        local,
        observation,
        &remote_record(),
        remote,
        synced,
    )
}

fn synced_world() -> World {
    let mut world = World::new();
    world.synced_file("a.txt", "a");
    world
}

#[test]
fn healthy_roots_pass() {
    let world = synced_world();
    let (observation, _) = world.observation();
    assert_eq!(
        check(
            &healthy_local(),
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Ok(())
    );
}

#[test]
fn a_missing_local_root_stops_everything() {
    let world = synced_world();
    let (observation, _) = world.observation();
    assert_eq!(
        check(
            &LocalRootState::Missing,
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Err(RootProblem::LocalRootMissing)
    );
}

#[test]
fn a_replaced_local_root_stops_everything() {
    let world = synced_world();
    let (observation, _) = world.observation();
    let replaced = LocalRootState::Present {
        identity: LocalInode(99),
        marker: Some(RootMarker("marker".to_owned())),
    };
    assert_eq!(
        check(
            &replaced,
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Err(RootProblem::LocalRootReplaced)
    );
}

#[test]
fn a_missing_or_foreign_marker_stops_everything() {
    let world = synced_world();
    let (observation, _) = world.observation();
    let without = LocalRootState::Present {
        identity: ROOT_IDENTITY,
        marker: None,
    };
    let foreign = LocalRootState::Present {
        identity: ROOT_IDENTITY,
        marker: Some(RootMarker("other".to_owned())),
    };
    assert_eq!(
        check(
            &without,
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Err(RootProblem::LocalMarkerMissing)
    );
    assert_eq!(
        check(
            &foreign,
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Err(RootProblem::LocalMarkerDifferent)
    );
}

/// Ticket 028: after a reboot, the root's file system may come back under another device number;
/// the root is the same inode with the same marker, and nothing else is asked of it. Another
/// inode, a missing or foreign marker, an emptied root are still refused.
#[test]
fn the_root_is_its_inode_and_its_marker_whatever_the_device() {
    let world = synced_world();
    let (observation, _) = world.observation();
    let synced = world.synced_tree();
    let after_reboot = LocalRootState::Present {
        identity: LocalInode(ROOT_IDENTITY.0),
        marker: Some(RootMarker("marker".to_owned())),
    };
    assert_eq!(
        check(&after_reboot, &observation, &healthy_remote(), &synced),
        Ok(())
    );
    let refused = [
        (
            LocalRootState::Present {
                identity: LocalInode(ROOT_IDENTITY.0 + 1),
                marker: Some(RootMarker("marker".to_owned())),
            },
            RootProblem::LocalRootReplaced,
        ),
        (
            LocalRootState::Present {
                identity: ROOT_IDENTITY,
                marker: None,
            },
            RootProblem::LocalMarkerMissing,
        ),
        (
            LocalRootState::Present {
                identity: ROOT_IDENTITY,
                marker: Some(RootMarker("another setup".to_owned())),
            },
            RootProblem::LocalMarkerDifferent,
        ),
    ];
    for (state, problem) in refused {
        assert_eq!(
            check(&state, &observation, &healthy_remote(), &synced),
            Err(problem)
        );
    }
    let mut emptied = synced_world();
    emptied.local_remove("a.txt");
    let (empty, _) = emptied.observation();
    assert_eq!(
        check(
            &after_reboot,
            &empty,
            &healthy_remote(),
            &emptied.synced_tree()
        ),
        Err(RootProblem::LocalRootEmptied)
    );
}

/// Note 12 B54: an empty folder where a mount point was.
#[test]
fn an_emptied_local_root_stops_everything() {
    let mut world = synced_world();
    world.local_remove("a.txt");
    let (observation, _) = world.observation();
    assert_eq!(
        check(
            &healthy_local(),
            &observation,
            &healthy_remote(),
            &world.synced_tree()
        ),
        Err(RootProblem::LocalRootEmptied)
    );
    // Nothing synced yet: an empty folder is just a new setup.
    assert_eq!(
        check(
            &healthy_local(),
            &observation,
            &healthy_remote(),
            &SyncedTree::default()
        ),
        Ok(())
    );
}

#[test]
fn a_changed_remote_root_stops_everything() {
    let world = synced_world();
    let (observation, _) = world.observation();
    let synced = world.synced_tree();
    let cases = [
        (
            RemoteRootObservation {
                link: LinkId("OTHER".into()),
                ..healthy_remote()
            },
            RootProblem::RemoteRootChanged,
        ),
        (
            RemoteRootObservation {
                volume: VolumeId("W".to_owned()),
                ..healthy_remote()
            },
            RootProblem::RemoteVolumeChanged,
        ),
        (
            RemoteRootObservation {
                status: RemoteRootStatus::Trashed,
                ..healthy_remote()
            },
            RootProblem::RemoteRootTrashed,
        ),
        (
            RemoteRootObservation {
                status: RemoteRootStatus::OutsideMyFiles,
                ..healthy_remote()
            },
            RootProblem::RemoteRootOutsideMyFiles,
        ),
        (
            RemoteRootObservation {
                status: RemoteRootStatus::Missing,
                ..healthy_remote()
            },
            RootProblem::RemoteRootMissing,
        ),
    ];
    for (remote, problem) in cases {
        assert_eq!(
            check(&healthy_local(), &observation, &remote, &synced),
            Err(problem)
        );
    }
}

fn many_files(count: usize) -> World {
    let mut world = World::new();
    for index in 0..count {
        world.synced_file(&format!("f{index:03}"), &format!("c{index}"));
    }
    world
}

fn guarded(
    world: &World,
    mode: RemoteMode,
    allowance: DeletionAllowance,
) -> (Vec<String>, Vec<HoldCause>, Option<MassDeletion>) {
    let guarded = hold_deletions(world.plan(), &world.synced_tree(), mode, allowance);
    let kept = sorted(world.describe(&guarded.plan));
    let causes = guarded.held.iter().map(|held| held.cause).collect();
    (kept, causes, guarded.mass_deletion)
}

#[test]
fn more_than_fifty_deletions_wait_for_confirmation_while_the_rest_goes_on() {
    let mut world = many_files(1000);
    for index in 0..51 {
        world.local_remove(&format!("f{index:03}"));
    }
    world.local_write("new.txt", "n");
    let (kept, causes, mass) = guarded(&world, RemoteMode::Steady, DeletionAllowance::AskFirst);
    assert_eq!(kept, lines(&["upload new.txt"]));
    assert_eq!(causes.len(), 51);
    assert!(causes.iter().all(|cause| *cause == HoldCause::MassDeletion));
    assert_eq!(
        mass,
        Some(MassDeletion {
            local: 0,
            remote: 51
        })
    );

    let (kept, causes, mass) = guarded(&world, RemoteMode::Steady, DeletionAllowance::Confirmed);
    assert_eq!(kept.len(), 52);
    assert!(causes.is_empty());
    assert_eq!(mass, None);
}

#[test]
fn fifty_deletions_out_of_a_thousand_go_through() {
    let mut world = many_files(1000);
    for index in 0..50 {
        world.local_remove(&format!("f{index:03}"));
    }
    let (kept, causes, _) = guarded(&world, RemoteMode::Steady, DeletionAllowance::AskFirst);
    assert_eq!(kept.len(), 50);
    assert!(causes.is_empty());
}

#[test]
fn more_than_ten_percent_is_a_mass_deletion() {
    let mut world = many_files(100);
    for index in 0..11 {
        world.remote_trash(&format!("f{index:03}"));
    }
    let (kept, causes, mass) = guarded(&world, RemoteMode::Steady, DeletionAllowance::AskFirst);
    assert!(kept.is_empty());
    assert_eq!(causes.len(), 11);
    assert_eq!(
        mass,
        Some(MassDeletion {
            local: 11,
            remote: 0
        })
    );
}

#[test]
fn a_few_deletions_in_a_small_tree_are_not_a_mass_deletion() {
    let mut world = many_files(20);
    for index in 0..10 {
        world.local_remove(&format!("f{index:03}"));
    }
    let (kept, causes, _) = guarded(&world, RemoteMode::Steady, DeletionAllowance::AskFirst);
    assert_eq!(kept.len(), 10);
    assert!(causes.is_empty());
}

#[test]
fn one_trashed_folder_counts_everything_in_it() {
    let mut world = World::new();
    world.synced_folder("big");
    for index in 0..60 {
        world.synced_file(&format!("big/f{index:02}"), &format!("c{index}"));
    }
    for index in 0..500 {
        world.synced_file(&format!("other{index:03}"), &format!("o{index}"));
    }
    world.local_remove("big");
    let (kept, causes, mass) = guarded(&world, RemoteMode::Steady, DeletionAllowance::AskFirst);
    assert!(kept.is_empty());
    assert_eq!(causes, [HoldCause::MassDeletion]);
    assert_eq!(
        mass,
        Some(MassDeletion {
            local: 0,
            remote: 61
        })
    );
}

#[test]
fn no_local_deletion_until_the_remote_mirror_is_steady() {
    let mut world = many_files(20);
    world.remote_trash("f000");
    world.local_remove("f001");
    for mode in [RemoteMode::Bootstrap, RemoteMode::Resync] {
        let (kept, causes, _) = guarded(&world, mode, DeletionAllowance::Confirmed);
        assert_eq!(kept, lines(&["trash-remote f001"]));
        assert_eq!(causes, [HoldCause::RemoteNotSteady]);
    }
}

#[test]
fn what_needs_a_held_deletion_is_held_too() {
    let mut world = many_files(1000);
    for index in 0..60 {
        world.local_remove(&format!("f{index:03}"));
    }
    // A folder takes the name of a file whose trash is held.
    world.local_mkdir("f000");
    let guarded = hold_deletions(
        world.plan(),
        &world.synced_tree(),
        RemoteMode::Steady,
        DeletionAllowance::AskFirst,
    );
    assert!(guarded.plan.actions.is_empty());
    assert!(
        guarded
            .held
            .iter()
            .any(|held| matches!(held.cause, HoldCause::DependsOnHeld(_)))
    );
}

/// Ticket 027 (review E3): a node to trash that sits where another must go is parked under a
/// hidden name first; while its trash waits, so does the parking, or the user's folder would
/// stay hidden under `.pdrive-swap-…` for as long as the deletion waits.
#[test]
fn the_parking_of_a_held_trash_is_held_too() {
    let mut world = many_files(20);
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
    for mode in [RemoteMode::Bootstrap, RemoteMode::Resync] {
        let (kept, causes, _) = guarded(&world, mode, DeletionAllowance::Confirmed);
        assert_eq!(kept, Vec::<String>::new(), "{mode:?}");
        assert_eq!(
            causes,
            [
                HoldCause::RemoteNotSteady,
                HoldCause::RemoteNotSteady,
                HoldCause::DependsOnHeld(ActionId(1)),
                HoldCause::RemoteNotSteady,
            ],
            "{mode:?}"
        );
    }
}
