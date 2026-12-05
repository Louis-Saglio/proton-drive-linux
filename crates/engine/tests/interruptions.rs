//! A plan may stop after any action (a crash, a shutdown) or any action may fail (its
//! dependents are then skipped): the next cycles must still converge, without losing anything
//! and without a single violated precondition (the world's executor panics on those).

#![cfg(test)]

mod common;

use std::collections::HashSet;

use common::World;
use pdrive_engine::{ActionId, Plan};

fn base() -> World {
    let mut world = World::new();
    world.synced_folder("docs");
    world.synced_folder("docs/sub");
    world.synced_file("docs/a.txt", "a1");
    world.synced_file("docs/sub/c.txt", "c1");
    world.synced_file("b.txt", "b1");
    world
}

type Perturbation = fn(&mut World);

/// Each scenario perturbs a fresh base world.
fn scenarios() -> Vec<(&'static str, Perturbation)> {
    vec![
        ("edit conflict", |world| {
            world.local_write("b.txt", "mine");
            world.remote_write("b.txt", "theirs");
        }),
        ("creation conflict", |world| {
            world.local_write("n.txt", "mine");
            world.remote_write("n.txt", "theirs");
        }),
        ("B214", |world| {
            world.local_remove("docs");
            world.remote_write("docs/sub/new.txt", "added");
        }),
        ("B211", |world| {
            world.local_write("docs/sub/c.txt", "edited");
            world.remote_trash("docs");
        }),
        ("swap", |world| {
            world.remote_move("b.txt", "tmp");
            world.remote_move("docs/a.txt", "b.txt");
            world.remote_move("tmp", "docs/a.txt");
        }),
        ("cycle", |world| {
            world.synced_folder("x");
            world.local_move("docs", "x/docs");
            world.remote_move("x", "docs/x");
        }),
        ("new trees on both sides", |world| {
            world.local_mkdir("l");
            world.local_mkdir("l/m");
            world.local_write("l/m/f", "lf");
            world.remote_mkdir("r");
            world.remote_mkdir("r/s");
            world.remote_write("r/s/g", "rg");
            world.local_mkdir("both");
            world.local_write("both/x", "same");
            world.remote_mkdir("both");
            world.remote_write("both/x", "same");
        }),
        ("moved out, then deleted", |world| {
            world.local_move("docs/sub/c.txt", "c.txt");
            world.local_remove("docs");
        }),
        ("rename onto a remote creation", |world| {
            world.local_move("b.txt", "z.txt");
            world.remote_write("z.txt", "remote z");
        }),
        ("folder against file", |world| {
            world.local_mkdir("thing");
            world.local_write("thing/inside", "i");
            world.remote_write("thing", "file");
        }),
        ("moved here, deleted there", |world| {
            world.local_move("docs", "archive");
            world.remote_trash("docs");
        }),
        ("deleted here, moved there", |world| {
            world.local_remove("docs");
            world.remote_move("docs", "docs2");
        }),
        ("moved into a new local folder", |world| {
            world.local_mkdir("new");
            world.local_move("b.txt", "new/b.txt");
            world.local_move("docs/sub", "new/sub");
        }),
        ("moved into a new remote folder", |world| {
            world.remote_mkdir("new");
            world.remote_move("b.txt", "new/b.txt");
            world.remote_move("docs/sub", "new/sub");
        }),
        ("same reorganization on both sides", |world| {
            world.local_mkdir("new");
            world.local_move("b.txt", "new/b.txt");
            world.remote_mkdir("new");
            world.remote_move("b.txt", "new/b.txt");
        }),
        ("file into a folder of its name", |world| {
            world.remote_mkdir("box");
            world.remote_move("b.txt", "box/b.txt");
            world.remote_move("box", "b.txt");
        }),
    ]
}

/// The plan as the executor runs it when `failed` fails: its dependents are skipped.
fn without(plan: &Plan, failed: ActionId) -> Plan {
    let mut skipped: HashSet<ActionId> = HashSet::from([failed]);
    let actions = plan
        .actions
        .iter()
        .filter(|planned| {
            let skip = planned.id == failed
                || planned
                    .depends_on
                    .iter()
                    .any(|dependency| skipped.contains(dependency));
            if skip {
                skipped.insert(planned.id);
            }
            !skip
        })
        .cloned()
        .collect();
    Plan {
        actions,
        hash_requests: Vec::new(),
    }
}

/// What each trash holds (file contents, sorted) once the scenario syncs without a hitch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Trashed {
    local: Vec<String>,
    remote: Vec<String>,
}

fn trashed(world: &World) -> Trashed {
    let contents = |trash: &[(String, Option<String>)]| {
        let mut contents: Vec<String> = trash
            .iter()
            .filter_map(|(_, content)| content.clone())
            .collect();
        contents.sort();
        contents
    };
    Trashed {
        local: contents(&world.local_trash),
        remote: contents(&world.remote_trash),
    }
}

fn uninterrupted(perturb: Perturbation) -> Trashed {
    let mut world = base();
    perturb(&mut world);
    world.sync();
    trashed(&world)
}

/// Whether every element of `part` is in `whole`, as many times.
fn contained(part: &[String], whole: &[String]) -> bool {
    let mut left = whole.to_vec();
    part.iter().all(|content| {
        left.iter()
            .position(|candidate| candidate == content)
            .map(|found| left.remove(found))
            .is_some()
    })
}

/// Converged, nothing lost, at rest; and nothing sent to a trash that the uninterrupted sync
/// keeps: an interruption never turns a move into a deletion, even one the trash would undo.
fn finish(world: &mut World, what: &str, reference: &Trashed) {
    eprintln!("SCENARIO {what}");
    world.sync();
    world.assert_converged();
    world.assert_nothing_lost();
    assert!(
        world.describe(&world.plan()).is_empty(),
        "{what}: one more cycle does nothing"
    );
    let got = trashed(world);
    assert!(
        contained(&got.local, &reference.local) && contained(&got.remote, &reference.remote),
        "{what}: trashed {got:?}, the uninterrupted sync only {reference:?}"
    );
}

#[test]
fn a_plan_stopped_after_any_action_converges() {
    for (name, perturb) in scenarios() {
        let reference = uninterrupted(perturb);
        let mut probe = base();
        perturb(&mut probe);
        let length = probe.plan().actions.len();
        for cut in 0..=length {
            let mut world = base();
            perturb(&mut world);
            let mut plan = world.plan();
            plan.actions.truncate(cut);
            world.apply(&plan);
            finish(
                &mut world,
                &format!("{name}, stopped after {cut}"),
                &reference,
            );
        }
    }
}

/// The durability order (`DEVELOPER_GUIDE` § Crash recovery) — effect, then the transaction that
/// records it — leaves a window where the effect is done and the row not written. Whatever the
/// action, the next cycles recognize what was done (same content, same place) instead of
/// duplicating or losing it.
#[test]
fn a_crash_between_an_effect_and_its_record_converges() {
    for (name, perturb) in scenarios() {
        let reference = uninterrupted(perturb);
        let mut probe = base();
        perturb(&mut probe);
        let length = probe.plan().actions.len();
        for crash in 0..length {
            let mut world = base();
            perturb(&mut world);
            let plan = world.plan();
            world.apply_crashing(&plan, ActionId(crash));
            finish(
                &mut world,
                &format!("{name}, crash after the effect of {crash}"),
                &reference,
            );
        }
    }
}

#[test]
fn a_plan_with_any_failed_action_converges() {
    for (name, perturb) in scenarios() {
        let reference = uninterrupted(perturb);
        let mut probe = base();
        perturb(&mut probe);
        let length = probe.plan().actions.len();
        for failed in 0..length {
            let mut world = base();
            perturb(&mut world);
            let plan = without(&world.plan(), ActionId(failed));
            world.apply(&plan);
            finish(
                &mut world,
                &format!("{name}, action {failed} failed"),
                &reference,
            );
        }
    }
}
