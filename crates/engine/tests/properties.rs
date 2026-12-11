//! Seeded property tests of the reconciliation (`DEVELOPER_GUIDE` § Building and testing). The idea
//! comes from "Testing sync at Dropbox" (Dropbox, 2020,
//! <https://dropbox.tech/infrastructure/-testing-our-new-sync-engine>): randomized tests of the
//! planner over the three trees, which shrink a failing input to a minimal one. Here, a synced tree
//! is generated, perturbed on each side independently (in rounds, between which plans run with
//! failing actions, lost answers and crashes), then planned and applied in memory until rest.
//! Whatever the input:
//!
//! - every plan respects the strict executor of `common` (each action's expected state holds),
//!   keeps the `synced` rows unique, and never gives up (`Stalled`, `NoConflictName`);
//! - rest comes within 10 working cycles (termination);
//! - at rest both sides are equal, except what the engine reports as unsyncable (convergence);
//!   without a cause for a report, there is no report and the sides are exactly equal;
//! - every content a perturbation wrote exists somewhere: under a name, as a conflicted copy,
//!   in either trash or in the revision history (no loss);
//! - one more cycle at rest plans nothing, and planning twice gives the same plan
//!   (idempotence);
//! - what an incomplete observation hides (an unreadable local folder, a node missing from the
//!   mirror without proof, an incomplete remote listing), and what pdrive cannot read or hold
//!   (an undecryptable node, a name Linux cannot hold, a symbolic link, a name that is not
//!   UTF-8), is never deleted on either side;
//! - the guards hold every deletion beyond the thresholds, over all the cycles until rest, and
//!   every local deletion while the remote mirror is not settled;
//! - whatever the sequence of exclusions (`pdrive exclude add`, `remove`) and changes, no plan
//!   trashes, moves, downloads or writes into a folder excluded from the sync, nor trashes a
//!   folder that holds one (the community client's bug B197); at rest, the local side equals Proton
//!   Drive outside the excluded folders and what is reported.
//!
//! On failure, the seed and the reduced input are printed. The gate runs a fixed seed (never
//! red at random); a long campaign changes the number of cases and the seed:
//! `PROPTEST_CASES=100000 PROPTEST_RNG_SEED=7 cargo test --release -p pdrive-engine --test
//! properties`.

#![cfg(test)]

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Debug;
use std::panic::{self, AssertUnwindSafe};

use common::{LocalKind, Mishap, ROOT, RemoteContent, RemoteNameState, World};
use pdrive_engine::guards::{
    DeletionAllowance, MASS_DELETION_COUNT, MASS_DELETION_FLOOR, MASS_DELETION_PERCENT, RemoteMode,
    hold_deletions,
};
use pdrive_engine::{
    Action, ActionId, Completeness, LinkId, LocalFileBinding, LocalFolderBinding, LocalInode, Plan,
    PlannedAction, RemoteFolderRef, Subject, SyncedId, SyncedKind, UnsyncableReason, pair,
};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::{Config, RngSeed, TestError, TestRunner};

/// The gate's seed. Any other one is as good; this one is fixed so that the gate is
/// reproducible.
const GATE_SEED: u64 = 0x5eed_0011;

/// Cases per property in the gate: about 15 s in debug for both, so that the crate's tests stay
/// well under a minute.
const GATE_CASES: u32 = 1024;

/// Few names, so that collisions are frequent: two cases of the same letter, an extension, a
/// hidden file, the conflict copy and the parking name pdrive itself would pick, and `.pdrive`
/// (reserved at the root: never created there locally, reported when it appears remotely).
const NAMES: &[&str] = &[
    "a",
    "b",
    "c.txt",
    "A",
    ".hidden",
    "a (conflicted copy laptop 2026-11-28 143005)",
    ".pdrive-swap-1-a",
    ".pdrive",
];

const MAX_DEPTH: usize = 4;

/// Decrypted remote names Linux cannot hold.
fn raw_name(index: Index) -> String {
    match index.index(3) {
        0 => "..".to_owned(),
        1 => "x\0y".to_owned(),
        _ => "n".repeat(256),
    }
}

fn name(index: Index) -> &'static str {
    index.get(NAMES)
}

// =============================================================================================
// Inputs
// =============================================================================================

/// One node of the synced tree, under an earlier folder.
#[derive(Debug, Clone)]
enum Seed {
    Folder { parent: Index, name: Index },
    File { parent: Index, name: Index },
}

#[derive(Debug, Clone, Copy)]
enum LocalEdit {
    InPlace,
    /// An editor's save: a new inode under the same name.
    Replace,
    /// Not hashed yet: the plan asks for its SHA-1.
    Unhashed,
    /// Same bytes, new modification time.
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hashing {
    Hashed,
    /// The plan asks for its SHA-1.
    Unhashed,
}

/// Whether a remote revision carries its SHA-1 (some real ones do not, `DEVELOPER_GUIDE` § Pairing
/// and identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sha1 {
    Known,
    Missing,
}

/// Whether the case made something pdrive cannot sync for good (reported, frozen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syncability {
    Full,
    Partial,
}

#[derive(Debug, Clone, Copy)]
enum RemoteEdit {
    WithSha1,
    WithoutSha1,
    SameContent,
}

#[derive(Debug, Clone, Copy)]
enum Mirror {
    /// The mirror learned the trash of the whole subtree.
    Whole,
    /// The mirror cascades the verdict onto what it knew (the synced nodes), not onto nodes created
    /// below since and never seen (proved gone by their ancestor). Never less: a restored folder
    /// gets a new link, and only the mirror still knows its old descendants (`DEVELOPER_GUIDE` §
    /// Pairing and identity).
    Known,
}

/// A perturbation: the indices pick among the nodes present when it applies; one that does
/// not apply (nothing to pick, name taken, move into itself) is skipped.
#[derive(Debug, Clone)]
enum Op {
    LocalEdit {
        file: Index,
        how: LocalEdit,
    },
    LocalCreate {
        folder: Index,
        name: Index,
        hashing: Hashing,
    },
    LocalMkdir {
        folder: Index,
        name: Index,
    },
    LocalRemove {
        node: Index,
    },
    LocalMove {
        node: Index,
        folder: Index,
        name: Index,
    },
    LocalHardLink {
        file: Index,
    },
    LocalSymlink {
        folder: Index,
        name: Index,
    },
    LocalNotUtf8 {
        folder: Index,
    },
    LocalUnreadable {
        folder: Index,
    },
    RemoteEdit {
        file: Index,
        how: RemoteEdit,
    },
    RemoteCreate {
        folder: Index,
        name: Index,
        sha1: Sha1,
    },
    RemoteMkdir {
        folder: Index,
        name: Index,
    },
    RemoteTrash {
        node: Index,
        mirror: Mirror,
    },
    RemoteMove {
        node: Index,
        folder: Index,
        name: Index,
    },
    RemoteRaw {
        node: Index,
        raw: Index,
    },
    RemoteUndecryptable {
        node: Index,
    },
    RemoteAddUndecryptable {
        folder: Index,
    },
    RemoteVanish {
        node: Index,
    },
    RemoteIncomplete {
        folder: Index,
    },
    /// The same new content written on both sides.
    SameEdit {
        file: Index,
    },
    SameCreate {
        folder: Index,
        name: Index,
    },
    SameMkdir {
        folder: Index,
        name: Index,
    },
    SameMove {
        node: Index,
        folder: Index,
        name: Index,
    },
    /// Folder `a` moved into `b` locally, `b` into `a` remotely: a cycle.
    CrossMoves {
        a: Index,
        b: Index,
    },
    /// `pdrive exclude add` of a folder of Proton Drive, carried out as the orchestrator does if
    /// the engine allows it (skipped otherwise).
    Exclude {
        folder: Index,
    },
    /// `pdrive exclude remove`.
    Include {
        exclusion: Index,
    },
    /// A local folder (with a file, perhaps) where an excluded folder is: a selective sync
    /// conflict.
    LocalAtExcluded {
        exclusion: Index,
        with_file: bool,
    },
}

/// How a cycle's plan runs.
#[derive(Debug, Clone)]
enum Fault {
    Clean,
    /// Stopped (shutdown) after that many actions.
    StopAfter(Index),
    Mishaps(Vec<(Index, Mishap)>),
}

#[derive(Debug, Clone)]
struct Round {
    ops: Vec<Op>,
    /// One cycle per entry.
    cycles: Vec<Fault>,
}

#[derive(Debug, Clone)]
struct Case {
    tree: Vec<Seed>,
    rounds: Vec<Round>,
}

fn seed() -> impl Strategy<Value = Seed> {
    prop_oneof![
        (any::<Index>(), any::<Index>()).prop_map(|(parent, name)| Seed::Folder { parent, name }),
        (any::<Index>(), any::<Index>()).prop_map(|(parent, name)| Seed::File { parent, name }),
    ]
}

/// Ops that leave nothing frozen for good once the incomplete observations are lifted.
fn clean_op() -> impl Strategy<Value = Op> {
    let local_edit = prop_oneof![
        Just(LocalEdit::InPlace),
        Just(LocalEdit::Replace),
        Just(LocalEdit::Unhashed),
        Just(LocalEdit::Touch),
    ];
    let remote_edit = prop_oneof![
        Just(RemoteEdit::WithSha1),
        Just(RemoteEdit::WithoutSha1),
        Just(RemoteEdit::SameContent),
    ];
    let mirror = prop_oneof![Just(Mirror::Whole), Just(Mirror::Known)];
    prop_oneof![
        4 => (any::<Index>(), local_edit).prop_map(|(file, how)| Op::LocalEdit { file, how }),
        3 => (any::<Index>(), any::<Index>(), prop_oneof![Just(Hashing::Hashed), Just(Hashing::Unhashed)])
            .prop_map(|(folder, name, hashing)| Op::LocalCreate { folder, name, hashing }),
        2 => (any::<Index>(), any::<Index>()).prop_map(|(folder, name)| Op::LocalMkdir { folder, name }),
        3 => any::<Index>().prop_map(|node| Op::LocalRemove { node }),
        4 => (any::<Index>(), any::<Index>(), any::<Index>())
            .prop_map(|(node, folder, name)| Op::LocalMove { node, folder, name }),
        1 => any::<Index>().prop_map(|file| Op::LocalHardLink { file }),
        1 => any::<Index>().prop_map(|folder| Op::LocalUnreadable { folder }),
        4 => (any::<Index>(), remote_edit).prop_map(|(file, how)| Op::RemoteEdit { file, how }),
        3 => (any::<Index>(), any::<Index>(), prop_oneof![Just(Sha1::Known), Just(Sha1::Missing)])
            .prop_map(|(folder, name, sha1)| Op::RemoteCreate { folder, name, sha1 }),
        2 => (any::<Index>(), any::<Index>()).prop_map(|(folder, name)| Op::RemoteMkdir { folder, name }),
        3 => (any::<Index>(), mirror).prop_map(|(node, mirror)| Op::RemoteTrash { node, mirror }),
        4 => (any::<Index>(), any::<Index>(), any::<Index>())
            .prop_map(|(node, folder, name)| Op::RemoteMove { node, folder, name }),
        1 => any::<Index>().prop_map(|node| Op::RemoteVanish { node }),
        1 => any::<Index>().prop_map(|folder| Op::RemoteIncomplete { folder }),
        2 => any::<Index>().prop_map(|file| Op::SameEdit { file }),
        1 => (any::<Index>(), any::<Index>()).prop_map(|(folder, name)| Op::SameCreate { folder, name }),
        1 => (any::<Index>(), any::<Index>()).prop_map(|(folder, name)| Op::SameMkdir { folder, name }),
        1 => (any::<Index>(), any::<Index>(), any::<Index>())
            .prop_map(|(node, folder, name)| Op::SameMove { node, folder, name }),
        2 => (any::<Index>(), any::<Index>()).prop_map(|(a, b)| Op::CrossMoves { a, b }),
    ]
}

/// Ops that leave something pdrive cannot sync for good (reported, frozen).
fn unsyncable_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<Index>(), any::<Index>())
            .prop_map(|(folder, name)| Op::LocalSymlink { folder, name }),
        any::<Index>().prop_map(|folder| Op::LocalNotUtf8 { folder }),
        (any::<Index>(), any::<Index>()).prop_map(|(node, raw)| Op::RemoteRaw { node, raw }),
        any::<Index>().prop_map(|node| Op::RemoteUndecryptable { node }),
        any::<Index>().prop_map(|folder| Op::RemoteAddUndecryptable { folder }),
    ]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![40 => clean_op(), 1 => unsyncable_op()]
}

fn exclusion_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => any::<Index>().prop_map(|folder| Op::Exclude { folder }),
        1 => any::<Index>().prop_map(|exclusion| Op::Include { exclusion }),
        1 => (any::<Index>(), any::<bool>())
            .prop_map(|(exclusion, with_file)| Op::LocalAtExcluded { exclusion, with_file }),
    ]
}

/// The ops of [`op`], and exclusions often enough that most cases have some.
fn op_with_exclusions() -> impl Strategy<Value = Op> {
    prop_oneof![40 => clean_op(), 1 => unsyncable_op(), 12 => exclusion_op()]
}

fn mishap() -> impl Strategy<Value = Mishap> {
    prop_oneof![
        Just(Mishap::Fails),
        Just(Mishap::LosesRecord),
        Just(Mishap::Crashes),
    ]
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        3 => Just(Fault::Clean),
        1 => any::<Index>().prop_map(Fault::StopAfter),
        2 => prop::collection::vec((any::<Index>(), mishap()), 1..4).prop_map(Fault::Mishaps),
    ]
}

fn case() -> impl Strategy<Value = Case> {
    case_of(op())
}

fn case_of(op: impl Strategy<Value = Op>) -> impl Strategy<Value = Case> {
    let round = (
        prop::collection::vec(op, 0..8),
        prop::collection::vec(fault(), 1..4),
    )
        .prop_map(|(ops, cycles)| Round { ops, cycles });
    (
        prop::collection::vec(seed(), 0..14),
        prop::collection::vec(round, 1..4),
    )
        .prop_map(|(tree, rounds)| Case { tree, rounds })
}

// =============================================================================================
// The world, as the generators see it
// =============================================================================================

fn join(key: &[String]) -> String {
    key.join("/")
}

fn under(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn child(parent: &[String], name: &str) -> Vec<String> {
    let mut key = parent.to_vec();
    key.push(name.to_owned());
    key
}

/// Whether `key` is `ancestor` or below it.
fn within(key: &[String], ancestor: &[String]) -> bool {
    key.starts_with(ancestor)
}

fn path_within(path: &str, ancestor: &str) -> bool {
    path == ancestor || path.starts_with(&format!("{ancestor}/"))
}

struct Run {
    world: World,
    contents: u64,
    placeholders: u64,
    syncability: Syncability,
    /// The links of every remote trash done, in order.
    /// with the links proved gone when it was planned.
    trashed_remote: Vec<(String, BTreeSet<String>)>,
}

impl Run {
    fn content(&mut self) -> String {
        self.contents += 1;
        format!("v{}", self.contents)
    }

    // --- local ---------------------------------------------------------------------------

    /// The root (empty key) and every local folder.
    fn local_folders(&self) -> Vec<Vec<String>> {
        let mut folders = vec![Vec::new()];
        folders.extend(
            self.world
                .local
                .iter()
                .filter(|(_, node)| matches!(node.kind, LocalKind::Folder(_)))
                .map(|(key, _)| key.clone()),
        );
        folders
    }

    fn local_files(&self) -> Vec<Vec<String>> {
        self.world
            .local
            .iter()
            .filter(|(_, node)| matches!(node.kind, LocalKind::File { .. }) && !node.not_utf8)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Nodes the user can name (a name that is not UTF-8 is left alone).
    fn local_nodes(&self) -> Vec<Vec<String>> {
        self.world
            .local
            .iter()
            .filter(|(_, node)| !node.not_utf8)
            .map(|(key, _)| key.clone())
            .collect()
    }

    fn local_free(&self, key: &[String]) -> bool {
        key.len() <= MAX_DEPTH
            && !self.world.local.contains_key(key)
            && !(key.len() == 1 && key.first().is_some_and(|name| name == ".pdrive"))
    }

    // --- remote --------------------------------------------------------------------------

    /// The path of a remote node whose name and every ancestor's name are valid.
    fn remote_address(&self, link: &str) -> Option<String> {
        let mut names = Vec::new();
        let mut current = link.to_owned();
        while current != ROOT {
            let entry = self.world.remote.get(&current)?;
            let RemoteNameState::Valid(name) = &entry.name else {
                return None;
            };
            names.push(name.clone());
            current = entry.parent.clone();
            assert!(
                names.len() <= self.world.remote.len(),
                "cycle in the remote tree at {link}"
            );
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// `(link, path, is a folder)` of every addressable remote node.
    fn remote_nodes(&self) -> Vec<(String, String, bool)> {
        self.world
            .remote
            .iter()
            .filter_map(|(link, entry)| {
                self.remote_address(link).map(|path| {
                    (
                        link.clone(),
                        path,
                        matches!(entry.content, RemoteContent::Folder(_)),
                    )
                })
            })
            .collect()
    }

    /// `(link, path)` of the root and every addressable remote folder.
    fn remote_folders(&self) -> Vec<(String, String)> {
        let mut folders = vec![(ROOT.to_owned(), String::new())];
        folders.extend(
            self.remote_nodes()
                .into_iter()
                .filter(|(_, _, folder)| *folder)
                .map(|(link, path, _)| (link, path)),
        );
        folders
    }

    fn remote_files(&self) -> Vec<(String, String)> {
        self.remote_nodes()
            .into_iter()
            .filter(|(_, _, folder)| !*folder)
            .map(|(link, path, _)| (link, path))
            .collect()
    }

    /// Proton keeps names unique in a folder (raw names included).
    fn remote_free(&self, parent: &str, name: &str) -> bool {
        !self.world.remote.values().any(|entry| {
            entry.parent == parent
                && matches!(&entry.name,
                    RemoteNameState::Valid(existing) | RemoteNameState::Raw(existing)
                        if existing == name)
        })
    }

    fn remote_depth(path: &str) -> usize {
        if path.is_empty() {
            0
        } else {
            path.split('/').count()
        }
    }

    /// Folders at the same path on both sides.
    fn common_folders(&self) -> Vec<(Vec<String>, String)> {
        let remote: BTreeMap<String, String> = self
            .remote_folders()
            .into_iter()
            .map(|(link, path)| (path, link))
            .collect();
        self.local_folders()
            .into_iter()
            .filter_map(|key| {
                let path = join(&key);
                remote.get(&path).map(|link| (key, link.clone()))
            })
            .collect()
    }

    // --- perturbations -------------------------------------------------------------------

    fn perturb(&mut self, op: &Op) {
        match op {
            Op::LocalEdit { file, how } => {
                let files = self.local_files();
                if files.is_empty() {
                    return;
                }
                let path = join(file.get(&files));
                let content = self.content();
                match how {
                    LocalEdit::InPlace => self.world.local_write(&path, &content),
                    LocalEdit::Replace => self.world.local_replace(&path, &content),
                    LocalEdit::Unhashed => self.world.local_write_unhashed(&path, &content),
                    LocalEdit::Touch => self.world.local_touch(&path),
                }
            }
            Op::LocalCreate {
                folder,
                name: chosen,
                hashing,
            } => {
                let key = child(folder.get(&self.local_folders()), name(*chosen));
                if !self.local_free(&key) {
                    return;
                }
                let content = self.content();
                if *hashing == Hashing::Hashed {
                    self.world.local_write(&join(&key), &content);
                } else {
                    self.world.local_write_unhashed(&join(&key), &content);
                }
            }
            Op::LocalMkdir {
                folder,
                name: chosen,
            } => {
                let key = child(folder.get(&self.local_folders()), name(*chosen));
                if self.local_free(&key) {
                    self.world.local_mkdir(&join(&key));
                }
            }
            Op::LocalRemove { node } => {
                let nodes = self.local_nodes();
                if !nodes.is_empty() {
                    self.world.local_remove(&join(node.get(&nodes)));
                }
            }
            Op::LocalMove {
                node,
                folder,
                name: chosen,
            } => {
                let nodes = self.local_nodes();
                if nodes.is_empty() {
                    return;
                }
                let from = node.get(&nodes).clone();
                let folder = folder.get(&self.local_folders()).clone();
                let to = child(&folder, name(*chosen));
                let depth = self
                    .world
                    .local
                    .keys()
                    .filter(|key| within(key, &from))
                    .map(Vec::len)
                    .max()
                    .unwrap_or(from.len());
                if within(&folder, &from)
                    || !self.local_free(&to)
                    || depth - from.len() + to.len() > MAX_DEPTH
                {
                    return;
                }
                self.world.local_move(&join(&from), &join(&to));
            }
            Op::LocalHardLink { file } => {
                let files = self.local_files();
                if !files.is_empty() {
                    self.world.local_hard_link(&join(file.get(&files)));
                }
            }
            Op::LocalSymlink {
                folder,
                name: chosen,
            } => {
                let key = child(folder.get(&self.local_folders()), name(*chosen));
                if self.local_free(&key) {
                    self.world.local_symlink(&join(&key));
                    self.syncability = Syncability::Partial;
                }
            }
            Op::LocalNotUtf8 { folder } => {
                self.placeholders += 1;
                // Never one of `NAMES`: it stands for bytes no other name can equal.
                let key = child(
                    folder.get(&self.local_folders()),
                    &format!("~not-utf8-{}", self.placeholders),
                );
                if key.len() <= MAX_DEPTH {
                    let content = self.content();
                    self.world.local_not_utf8(&join(&key), &content);
                    self.syncability = Syncability::Partial;
                }
            }
            Op::LocalUnreadable { folder } => {
                let folders = self.local_folders();
                let folder = folder.get(&folders);
                if !folder.is_empty() {
                    self.world.local_unreadable(&join(folder));
                }
            }
            Op::RemoteEdit { file, how } => {
                let files = self.remote_files();
                if files.is_empty() {
                    return;
                }
                let (_, path) = file.get(&files).clone();
                match how {
                    RemoteEdit::WithSha1 => {
                        let content = self.content();
                        self.world.remote_write(&path, &content);
                    }
                    RemoteEdit::WithoutSha1 => {
                        let content = self.content();
                        self.world.remote_write_without_sha1(&path, &content);
                    }
                    RemoteEdit::SameContent => self.world.remote_same_content_revision(&path),
                }
            }
            Op::RemoteCreate {
                folder,
                name: chosen,
                sha1,
            } => {
                let (link, parent) = folder.get(&self.remote_folders()).clone();
                if Self::remote_depth(&parent) >= MAX_DEPTH
                    || !self.remote_free(&link, name(*chosen))
                {
                    return;
                }
                let content = self.content();
                let path = under(&parent, name(*chosen));
                if *sha1 == Sha1::Known {
                    self.world.remote_write(&path, &content);
                } else {
                    self.world.remote_write_without_sha1(&path, &content);
                }
                if parent.is_empty() && name(*chosen) == ".pdrive" {
                    self.syncability = Syncability::Partial;
                }
            }
            Op::RemoteMkdir {
                folder,
                name: chosen,
            } => {
                let (link, parent) = folder.get(&self.remote_folders()).clone();
                if Self::remote_depth(&parent) < MAX_DEPTH && self.remote_free(&link, name(*chosen))
                {
                    self.world.remote_mkdir(&under(&parent, name(*chosen)));
                    if parent.is_empty() && name(*chosen) == ".pdrive" {
                        self.syncability = Syncability::Partial;
                    }
                }
            }
            Op::RemoteTrash { node, mirror } => {
                let nodes = self.remote_nodes();
                if nodes.is_empty() {
                    return;
                }
                let (link, path, _) = node.get(&nodes).clone();
                // The mirror affirms a folder's trash only once it has read again what it believed
                // was inside (DEVELOPER_GUIDE § Pairing and identity): what left it since is seen
                // where it went, and is not taken for gone.
                let believed_inside: Vec<String> = self
                    .world
                    .synced
                    .values()
                    .filter(|row| {
                        self.row_links_up(row.id).contains(&link)
                            && self.world.hidden.contains(&row.remote.0.to_string())
                    })
                    .map(|row| row.remote.0.to_string())
                    .collect();
                self.world
                    .hidden
                    .retain(|hidden| !believed_inside.contains(hidden));
                match mirror {
                    Mirror::Whole => self.world.remote_trash(&path),
                    Mirror::Known => self.world.remote_trash_known(&path),
                }
            }
            Op::RemoteMove {
                node,
                folder,
                name: chosen,
            } => {
                let nodes = self.remote_nodes();
                if nodes.is_empty() {
                    return;
                }
                let (_, from, _) = node.get(&nodes).clone();
                let (link, parent) = folder.get(&self.remote_folders()).clone();
                let depth = nodes
                    .iter()
                    .filter(|(_, path, _)| path_within(path, &from))
                    .map(|(_, path, _)| Self::remote_depth(path))
                    .max()
                    .unwrap_or(0);
                if path_within(&parent, &from)
                    || !self.remote_free(&link, name(*chosen))
                    || depth - Self::remote_depth(&from) + Self::remote_depth(&parent) + 1
                        > MAX_DEPTH
                {
                    return;
                }
                self.world
                    .remote_move(&from, &under(&parent, name(*chosen)));
                if parent.is_empty() && name(*chosen) == ".pdrive" {
                    self.syncability = Syncability::Partial;
                }
            }
            Op::RemoteRaw { node, raw } => {
                let nodes = self.remote_nodes();
                if nodes.is_empty() {
                    return;
                }
                let (link, path, _) = node.get(&nodes).clone();
                let raw = raw_name(*raw);
                let parent = self.world.remote[&link].parent.clone();
                if self.remote_free(&parent, &raw) {
                    self.world.remote_rename_raw(&path, &raw);
                    self.syncability = Syncability::Partial;
                }
            }
            Op::RemoteUndecryptable { node } => {
                let nodes = self.remote_nodes();
                if !nodes.is_empty() {
                    let (_, path, _) = node.get(&nodes).clone();
                    self.world.remote_make_undecryptable(&path);
                    self.syncability = Syncability::Partial;
                }
            }
            Op::RemoteAddUndecryptable { folder } => {
                let (_, parent) = folder.get(&self.remote_folders()).clone();
                self.world.remote_add_undecryptable(&parent);
                self.syncability = Syncability::Partial;
            }
            Op::RemoteVanish { node } => {
                let nodes = self.remote_nodes();
                if !nodes.is_empty() {
                    let (_, path, _) = node.get(&nodes).clone();
                    self.world.remote_vanish(&path);
                }
            }
            Op::RemoteIncomplete { folder } => {
                let (link, path) = folder.get(&self.remote_folders()).clone();
                if link != ROOT {
                    self.world.remote_incomplete(&path);
                }
            }
            Op::SameEdit { file } => {
                let remote: BTreeSet<String> = self
                    .remote_files()
                    .into_iter()
                    .map(|(_, path)| path)
                    .collect();
                let files: Vec<String> = self
                    .local_files()
                    .iter()
                    .map(|key| join(key))
                    .filter(|path| remote.contains(path))
                    .collect();
                if files.is_empty() {
                    return;
                }
                let path = file.get(&files).clone();
                let content = self.content();
                self.world.local_write(&path, &content);
                self.world.remote_write(&path, &content);
            }
            Op::SameCreate {
                folder,
                name: chosen,
            } => {
                let (key, link) = folder.get(&self.common_folders()).clone();
                let key = child(&key, name(*chosen));
                if self.local_free(&key) && self.remote_free(&link, name(*chosen)) {
                    let content = self.content();
                    self.world.local_write(&join(&key), &content);
                    self.world.remote_write(&join(&key), &content);
                }
            }
            Op::SameMkdir {
                folder,
                name: chosen,
            } => {
                let (key, link) = folder.get(&self.common_folders()).clone();
                let key = child(&key, name(*chosen));
                if self.local_free(&key) && self.remote_free(&link, name(*chosen)) {
                    self.world.local_mkdir(&join(&key));
                    self.world.remote_mkdir(&join(&key));
                }
            }
            Op::SameMove {
                node,
                folder,
                name: chosen,
            } => {
                let remote: BTreeMap<String, String> = self
                    .remote_nodes()
                    .into_iter()
                    .map(|(link, path, _)| (path, link))
                    .collect();
                let nodes: Vec<Vec<String>> = self
                    .local_nodes()
                    .into_iter()
                    .filter(|key| remote.contains_key(&join(key)))
                    .collect();
                if nodes.is_empty() {
                    return;
                }
                let from = node.get(&nodes).clone();
                let (folder, link) = folder.get(&self.common_folders()).clone();
                let to = child(&folder, name(*chosen));
                let deepest = self
                    .world
                    .local
                    .keys()
                    .filter(|key| within(key, &from))
                    .map(Vec::len)
                    .max()
                    .unwrap_or(from.len());
                let remote_deepest = remote
                    .keys()
                    .filter(|path| path_within(path, &join(&from)))
                    .map(|path| Self::remote_depth(path))
                    .max()
                    .unwrap_or(from.len());
                if within(&folder, &from)
                    || !self.local_free(&to)
                    || !self.remote_free(&link, name(*chosen))
                    || deepest.max(remote_deepest) - from.len() + to.len() > MAX_DEPTH
                {
                    return;
                }
                self.world.local_move(&join(&from), &join(&to));
                self.world.remote_move(&join(&from), &join(&to));
            }
            Op::CrossMoves { a, b } => {
                let folders: Vec<(Vec<String>, String)> = self
                    .common_folders()
                    .into_iter()
                    .filter(|(key, _)| !key.is_empty())
                    .collect();
                if folders.is_empty() {
                    return;
                }
                let (a, a_link) = a.get(&folders).clone();
                let (b, _) = b.get(&folders).clone();
                if within(&a, &b) || within(&b, &a) {
                    return;
                }
                let (Some(a_name), Some(b_name)) = (a.last(), b.last()) else {
                    return;
                };
                let local_to = child(&b, a_name);
                let remote_to = child(&a, b_name);
                if !self.local_free(&local_to) || !self.remote_free(&a_link, b_name) {
                    return;
                }
                self.world.local_move(&join(&a), &join(&local_to));
                self.world.remote_move(&join(&b), &join(&remote_to));
            }
            Op::Exclude { folder } => {
                let folders: Vec<String> = self
                    .remote_folders()
                    .into_iter()
                    .filter(|(link, _)| link != ROOT && !self.world.is_excluded(link))
                    .map(|(_, path)| path)
                    .collect();
                if folders.is_empty() {
                    return;
                }
                let path = folder.get(&folders).clone();
                // Refused when something below it is not synced: nothing changes then.
                let _ = self.world.exclude(&path);
            }
            Op::Include { exclusion } => {
                let excluded: Vec<String> = self.world.excluded.iter().cloned().collect();
                if excluded.is_empty() {
                    return;
                }
                let link = exclusion.get(&excluded).clone();
                self.world.trace.push(format!("excluded.remove({link:?})"));
                self.world.excluded.remove(&link);
            }
            Op::LocalAtExcluded {
                exclusion,
                with_file,
            } => {
                let places: Vec<Vec<String>> = self
                    .world
                    .excluded
                    .iter()
                    .filter_map(|link| self.remote_address(link))
                    .map(|path| path.split('/').map(str::to_owned).collect::<Vec<_>>())
                    .filter(|key: &Vec<String>| {
                        let parent = &key[..key.len() - 1];
                        (parent.is_empty()
                            || matches!(
                                self.world.local.get(parent).map(|node| &node.kind),
                                Some(LocalKind::Folder(_))
                            ))
                            && self.local_free(key)
                    })
                    .collect();
                if places.is_empty() {
                    return;
                }
                let key = exclusion.get(&places).clone();
                self.world.local_mkdir(&join(&key));
                let file = child(&key, "c.txt");
                if *with_file && self.local_free(&file) {
                    let content = self.content();
                    self.world.local_write(&join(&file), &content);
                }
            }
        }
    }

    /// The links in the excluded folders that the engine can see (the mirror shows them and every
    /// folder above them): no plan may act on them, and each must still be in Proton Drive after
    /// the plan ran (nothing trashed them, nor a folder above them).
    fn visible_excluded(&self) -> BTreeSet<String> {
        self.world
            .remote
            .keys()
            .filter(|link| self.world.is_excluded(link) && !self.unseen(link))
            .cloned()
            .collect()
    }

    /// No action of the plan touches what is excluded.
    fn assert_leaves_excluded_alone(&self, plan: &Plan) {
        if self.world.excluded.is_empty() {
            return;
        }
        let inside = self.visible_excluded();
        let touches = |link: &LinkId| inside.contains(&*link.0);
        let into = |folder: &RemoteFolderRef| matches!(folder, RemoteFolderRef::Link(link) if touches(link));
        for planned in &plan.actions {
            let wrong = match &planned.action {
                Action::MoveRemote { link, to, .. } => touches(link) || into(&to.parent),
                Action::TrashRemote { link, .. }
                | Action::UploadRevision { link, .. }
                | Action::Download { link, .. }
                | Action::DownloadRevision { link, .. }
                | Action::CreateLocalFolder { link, .. } => touches(link),
                Action::Upload { destination, .. }
                | Action::CreateRemoteFolder { destination, .. } => into(&destination.parent),
                Action::Adopt { record, .. } => touches(&record.remote),
                Action::Forget { .. }
                | Action::MoveLocal { .. }
                | Action::TrashLocal { .. }
                | Action::RenameLocalToConflictCopy { .. }
                | Action::ReportUnsyncable { .. } => false,
            };
            assert!(
                !wrong,
                "an action touches an excluded folder: {:?}",
                self.world.describe(&Plan {
                    actions: vec![planned.clone()],
                    hash_requests: Vec::new(),
                })
            );
        }
    }

    // --- cycles --------------------------------------------------------------------------

    /// Plans, holds what the guards hold, satisfies the hash requests, and runs the plan as
    /// `fault` says. Returns whether there was anything to do, and what was done.
    fn cycle(
        &mut self,
        fault: &Fault,
        mode: RemoteMode,
        allowance: DeletionAllowance,
    ) -> (bool, Vec<PlannedAction>) {
        let synced = self.world.synced_tree();
        let plan = self.world.plan();
        for planned in &plan.actions {
            if let Action::ReportUnsyncable { reason, .. } = &planned.action {
                assert!(
                    !matches!(
                        reason,
                        UnsyncableReason::Stalled | UnsyncableReason::NoConflictName
                    ),
                    "the engine gave up: {planned:?}"
                );
            }
        }
        let plan = hold_deletions(plan, &synced, mode, allowance).plan;
        self.assert_leaves_excluded_alone(&plan);
        let excluded_before = self.visible_excluded();
        for request in &plan.hash_requests {
            let key: Vec<String> = request
                .path
                .components()
                .iter()
                .map(|name| name.as_str().to_owned())
                .collect();
            let node = self
                .world
                .local
                .get(&key)
                .unwrap_or_else(|| panic!("hash request for a missing file: {request:?}"));
            match &node.kind {
                LocalKind::File { signature, .. } => {
                    assert_eq!(node.identity, request.expected.identity, "{request:?}");
                    assert_eq!(*signature, request.expected.signature, "{request:?}");
                }
                other @ (LocalKind::Folder(_) | LocalKind::Unsupported(_)) => {
                    panic!("hash request for {other:?}")
                }
            }
            self.world.local_hash(&join(&key));
        }
        let work = !plan.hash_requests.is_empty()
            || plan
                .actions
                .iter()
                .any(|planned| !matches!(planned.action, Action::ReportUnsyncable { .. }));
        let length = plan.actions.len();
        let proven_gone: BTreeSet<String> = self.world.gone.keys().cloned().collect();
        self.world.trace.push(format!(
            "// cycle, {}: {:?}",
            match fault {
                Fault::Clean => "clean".to_owned(),
                Fault::StopAfter(cut) => format!("stopped after {}", cut.index(length + 1)),
                Fault::Mishaps(mishaps) if length > 0 => format!(
                    "{:?}",
                    mishaps
                        .iter()
                        .map(|(index, mishap)| (index.index(length), *mishap))
                        .collect::<Vec<_>>()
                ),
                Fault::Mishaps(_) => "clean (empty)".to_owned(),
            },
            self.world.describe(&plan)
        ));
        let done = match fault {
            Fault::Clean => self.world.apply_with(&plan, &HashMap::new()),
            Fault::StopAfter(cut) => {
                let mut plan = plan;
                plan.actions.truncate(cut.index(length + 1));
                self.world.apply_with(&plan, &HashMap::new())
            }
            Fault::Mishaps(mishaps) => {
                let mishaps: HashMap<ActionId, Mishap> = if length == 0 {
                    HashMap::new()
                } else {
                    mishaps
                        .iter()
                        .map(|(index, mishap)| (ActionId(index.index(length)), *mishap))
                        .collect()
                };
                self.world.apply_with(&plan, &mishaps)
            }
        };
        for planned in &done {
            if let Action::TrashRemote { link, .. } = &planned.action {
                self.trashed_remote
                    .push((link.0.to_string(), proven_gone.clone()));
            }
        }
        // A folder above an excluded one may go to the trash only once the excluded one has
        // left it (moved out earlier in the plan): what matters is that it is still there.
        for link in &excluded_before {
            assert!(
                self.world.remote.contains_key(link),
                "{} (excluded) went to Proton Drive's trash",
                self.world.remote_path(link)
            );
        }
        (work, done)
    }

    /// Clean cycles until one has nothing to do; returns the number of working cycles.
    /// A cycle that must keep what is protected. A node missing from the mirror stops being
    /// protected once proved gone before the cycle plans (taken along by a trash the engine
    /// could not see coming: the mirror learned it).
    fn kept_cycle(&mut self, fault: &Fault, protected: &mut Protected) -> bool {
        let gone = &self.world.gone;
        let lasts = |while_hidden: &Option<String>| {
            while_hidden
                .as_ref()
                .is_none_or(|link| !gone.contains_key(link))
        };
        // So does a frozen row's local version once its remote one is proved gone: the cause of
        // the freeze is gone with it.
        protected
            .local
            .retain(|protection| lasts(&protection.while_hidden) && lasts(&protection.counterpart));
        protected.remote.retain(|protection| {
            lasts(&protection.while_hidden) && !gone.contains_key(&protection.link)
        });
        // Where the engine knows it now, and only this cycle's trashes.
        for protection in &mut protected.remote {
            if let Some(row) = protection.row
                && self.world.synced.contains_key(&row.0)
            {
                protection.ancestors = self.row_links_up(row);
            }
        }
        protected.since = self.trashed_remote.len();
        let (work, _) = self.cycle(fault, RemoteMode::Steady, DeletionAllowance::Confirmed);
        self.assert_kept(protected);
        work
    }

    fn settle(&mut self, mode: RemoteMode, allowance: DeletionAllowance) -> usize {
        for cycles in 0..=10 {
            let (work, _) = self.cycle(&Fault::Clean, mode, allowance);
            if !work {
                return cycles;
            }
        }
        panic!("no rest after 10 working cycles");
    }

    /// Lifts the incomplete observations: listings readable again, the mirror caught up.
    fn heal(&mut self) {
        for node in self.world.local.values_mut() {
            if let LocalKind::Folder(completeness) = &mut node.kind {
                *completeness = Completeness::Complete;
            }
        }
        for entry in self.world.remote.values_mut() {
            if let RemoteContent::Folder(completeness) = &mut entry.content {
                *completeness = Completeness::Complete;
            }
        }
        self.world.hidden.clear();
    }

    // --- invariants ----------------------------------------------------------------------

    fn row_identity(&self, id: SyncedId) -> Option<LocalInode> {
        let row = self.world.synced.get(&id.0)?;
        match &row.kind {
            SyncedKind::Folder {
                local: LocalFolderBinding::Bound(local),
            } => Some(*local),
            SyncedKind::Folder {
                local: LocalFolderBinding::Vacant,
            } => None,
            SyncedKind::File(file) => match file.local {
                LocalFileBinding::Bound(state) => Some(state.identity),
                LocalFileBinding::SetAside => None,
            },
        }
    }

    /// The row and every row below it.
    fn synced_subtree(&self, top: SyncedId) -> Vec<SyncedId> {
        self.world
            .synced
            .keys()
            .map(|&id| SyncedId(id))
            .filter(|&id| {
                let path = self.world.synced_path(id);
                path_within(&path, &self.world.synced_path(top))
            })
            .collect()
    }

    /// What no cycle may delete while the current observation stands: what an incomplete
    /// observation hides, and what pdrive cannot read or hold, with the other side of each.
    fn protected(&self) -> Protected {
        let mut protected = Protected::default();
        let rows_of = |link: &str| {
            self.world
                .synced
                .values()
                .find(|row| *row.remote.0 == *link)
                .map(|row| row.id)
        };
        // With the link whose absence from the mirror is the cause, if it is.
        let mut frozen_rows: Vec<(SyncedId, Option<String>)> = Vec::new();
        // An unreadable folder inside another one is not seen: what it holds counts as gone from
        // where the engine last saw it (a known limit, DEVELOPER_GUIDE § Pairing and identity); the
        // outer one protects it.
        let (_, observed) = self.world.observation();
        let observed: BTreeSet<Vec<String>> = observed.into_iter().collect();
        for (key, node) in &self.world.local {
            let hidden_below = matches!(node.kind, LocalKind::Folder(Completeness::Unknown(_)))
                && observed.contains(key);
            if hidden_below {
                for (below, inner) in &self.world.local {
                    if within(below, key) {
                        protected.local.push(LocalProtection {
                            identity: inner.identity,
                            what: format!("{} (unreadable)", join(below)),
                            while_hidden: None,
                            counterpart: None,
                        });
                    }
                }
                if let Some(row) = self
                    .world
                    .synced
                    .values()
                    .find(|row| matches!(row.kind, SyncedKind::Folder { local: LocalFolderBinding::Bound(local) } if local == node.identity))
                {
                    frozen_rows.push((row.id, None));
                }
            }
            if matches!(node.kind, LocalKind::Unsupported(_)) || node.not_utf8 {
                protected.local.push(LocalProtection {
                    identity: node.identity,
                    what: format!("{} (unsyncable)", join(key)),
                    while_hidden: None,
                    counterpart: None,
                });
            }
        }
        for (link, entry) in &self.world.remote {
            let unreadable = !matches!(entry.name, RemoteNameState::Valid(_));
            let reserved = entry.parent == ROOT
                && matches!(&entry.name, RemoteNameState::Valid(name) if name == ".pdrive");
            // Only a node the engine knows of (a row names it): trashing a folder takes along what
            // the mirror never showed, to Proton's trash (DEVELOPER_GUIDE § Deletions and the
            // trash).
            let hidden = self.world.hidden.contains(link) && rows_of(link).is_some();
            let incomplete = matches!(
                entry.content,
                RemoteContent::Folder(Completeness::Unknown(_))
            );
            let while_hidden =
                (hidden && !(unreadable || reserved || incomplete)).then(|| link.clone());
            if unreadable || reserved || hidden || incomplete {
                protected.remote.push(RemoteProtection {
                    link: link.clone(),
                    what: self.world.remote_path(link),
                    while_hidden: while_hidden.clone(),
                    unseen: self.unseen(link),
                    row: rows_of(link),
                    ancestors: rows_of(link)
                        .map(|row| self.row_links_up(row))
                        .unwrap_or_default(),
                });
            }
            if (unreadable || hidden)
                && let Some(row) = rows_of(link)
            {
                frozen_rows.push((row, (hidden && !unreadable).then(|| link.clone())));
            }
        }
        for (top, while_hidden) in frozen_rows {
            for row in self.synced_subtree(top) {
                let Some(node) = self.world.synced.get(&row.0) else {
                    continue;
                };
                if self.world.gone.contains_key(&*node.remote.0) {
                    continue;
                }
                if self.world.remote.contains_key(&*node.remote.0) {
                    protected.remote.push(RemoteProtection {
                        link: node.remote.0.to_string(),
                        what: self.world.synced_path(row),
                        while_hidden: while_hidden.clone(),
                        unseen: self.unseen(&node.remote.0),
                        row: Some(row),
                        ancestors: self.row_links_up(row),
                    });
                }
                // A hard-linked file has no identity of its own (synced by path).
                if let Some(identity) = self.row_identity(row)
                    && self.world.local.values().any(|local| {
                        local.identity == identity
                            && !matches!(
                                local.kind,
                                LocalKind::File {
                                    links: pdrive_engine::HardLinks::Multiple,
                                    ..
                                }
                            )
                    })
                {
                    protected.local.push(LocalProtection {
                        identity,
                        what: format!("{} (frozen row)", self.world.synced_path(row)),
                        while_hidden: while_hidden.clone(),
                        counterpart: Some(node.remote.0.to_string()),
                    });
                }
            }
        }
        protected.since = self.trashed_remote.len();
        protected
    }

    /// Whether the mirror misses the node or one of the folders that really hold it: the
    /// engine cannot know where it is now.
    fn unseen(&self, link: &str) -> bool {
        let mut current = link.to_owned();
        while current != ROOT {
            if self.world.hidden.contains(&current) {
                return true;
            }
            match self.world.remote.get(&current) {
                Some(entry) => current = entry.parent.clone(),
                None => return false,
            }
        }
        false
    }

    /// The links of a row and of every row above it.
    fn row_links_up(&self, row: SyncedId) -> BTreeSet<String> {
        let mut links = BTreeSet::new();
        let mut current = Some(row);
        while let Some(id) = current {
            let Some(node) = self.world.synced.get(&id.0) else {
                break;
            };
            // Links are unique per row: one seen twice is a cycle among the rows.
            assert!(
                links.insert(node.remote.0.to_string()),
                "cycle among the synced rows at {}",
                id.0
            );
            current = match node.parent {
                pdrive_engine::SyncedParent::Root => None,
                pdrive_engine::SyncedParent::Node(parent) => Some(parent),
            };
        }
        links
    }

    /// A protection due to a node missing from the mirror lasts while it is missing (the
    /// mirror may learn it meanwhile, from a refused write).
    fn assert_kept(&self, protected: &Protected) {
        let holds = |while_hidden: &Option<String>| {
            while_hidden
                .as_ref()
                .is_none_or(|link| self.world.hidden.contains(link))
        };
        for protection in &protected.local {
            if !holds(&protection.while_hidden) {
                continue;
            }
            assert!(
                self.world
                    .local
                    .values()
                    .any(|node| node.identity == protection.identity),
                "local {} was deleted or replaced",
                protection.what
            );
        }
        let trashed = self
            .trashed_remote
            .get(protected.since..)
            .unwrap_or_default();
        for protection in &protected.remote {
            if !holds(&protection.while_hidden) {
                continue;
            }
            if protection.unseen || self.unseen(&protection.link) {
                // Where the mirror does not show it, the engine only knows where it was: it
                // must trash neither it nor a folder it knew it under. (Moved since, by another
                // client, into a folder the engine trashes, it goes to Proton's trash with it,
                // and the mirror learns it: then it is no longer the engine's to keep.)
                assert!(
                    !trashed.iter().any(|(link, proven_gone)| {
                        protection.ancestors.contains(link)
                            && !proven_gone.contains(&protection.link)
                    }),
                    "remote {} (missing from the mirror) was trashed with a folder above it",
                    protection.what
                );
            } else {
                assert!(
                    self.world.remote.contains_key(&protection.link),
                    "remote {} was deleted",
                    protection.what
                );
            }
        }
    }

    /// At rest, after the incomplete observations were lifted.
    fn assert_rest(&mut self) {
        let plan = self.world.plan();
        assert_eq!(plan, self.world.plan(), "planning is deterministic");
        assert!(plan.hash_requests.is_empty(), "nothing left to hash");
        let reported: Vec<(&Subject, UnsyncableReason)> = plan
            .actions
            .iter()
            .map(|planned| match &planned.action {
                Action::ReportUnsyncable { subject, reason } => (subject, *reason),
                other @ (Action::Adopt { .. }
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
                | Action::RenameLocalToConflictCopy { .. }) => {
                    panic!("work left at rest: {other:?}")
                }
            })
            .collect();
        let reports: Vec<&Subject> = reported.iter().map(|(subject, _)| *subject).collect();
        self.world.assert_nothing_lost_anywhere();
        match self.syncability {
            // An excluded folder stays in Proton Drive only; a local folder where it is, and a
            // folder deleted here that holds it, are reported and left as they are.
            _ if !self.world.excluded.is_empty() => {
                if self.syncability == Syncability::Full {
                    for (_, reason) in &reported {
                        assert!(
                            matches!(
                                reason,
                                UnsyncableReason::SelectiveSyncConflict
                                    | UnsyncableReason::DeletionBlocked
                            ),
                            "reports without a cause: {:?}",
                            self.world.describe(&plan)
                        );
                    }
                }
                let (local, remote) = self.excluded(&reports);
                assert_eq!(
                    self.visible_local(&local),
                    self.visible_remote(&remote),
                    "both sides must be equal outside of what is excluded or reported: {:?}",
                    self.world.describe(&plan)
                );
            }
            Syncability::Full => {
                assert!(
                    reports.is_empty(),
                    "reports without a cause: {:?}",
                    self.world.describe(&plan)
                );
                self.world.assert_converged();
            }
            Syncability::Partial => {
                let (local, remote) = self.excluded(&reports);
                assert_eq!(
                    self.visible_local(&local),
                    self.visible_remote(&remote),
                    "both sides must be equal outside of what is reported: {:?}",
                    self.world.describe(&plan)
                );
            }
        }
        // One more cycle (its reports only) changes nothing.
        self.world.apply(&plan);
        assert_eq!(plan, self.world.plan(), "one more cycle does nothing");
    }

    /// What the reports freeze, as the engine freezes it (`DEVELOPER_GUIDE` § Reconciliation): the
    /// reported node, everything that hangs below it in the local, remote or synced tree, and the
    /// other side of each as the engine pairs them, to a fixpoint. Returns local keys and remote
    /// links (each with its subtree).
    fn excluded(&self, reports: &[&Subject]) -> (BTreeSet<Vec<String>>, BTreeSet<String>) {
        let (observation, paths) = self.world.observation();
        let remote_observation = self.world.remote_observation();
        let pairing = pair(
            &self.world.synced_tree(),
            &observation,
            &remote_observation,
            &self.world.exclusions(),
        );
        let paired_link = |id: SyncedId| {
            pairing
                .remote_index(id)
                .and_then(|index| remote_observation.nodes().get(index.0))
                .map(|node| node.link.0.to_string())
        };
        let mut local: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut remote: BTreeSet<String> = self.world.excluded.clone();
        let mut rows: BTreeSet<u64> = BTreeSet::new();
        for subject in reports {
            match subject {
                Subject::Local(entry) => {
                    local.insert(paths[entry.0].clone());
                }
                Subject::Remote(link) => {
                    remote.insert(link.0.to_string());
                }
                Subject::Synced(id) => {
                    rows.insert(id.0);
                }
            }
        }
        let remote_within = |link: &str, tops: &BTreeSet<String>| {
            let mut current = link.to_owned();
            loop {
                if tops.contains(&current) {
                    return true;
                }
                match self.world.remote.get(&current) {
                    Some(entry) if current != ROOT => current = entry.parent.clone(),
                    _ => return false,
                }
            }
        };
        loop {
            let before = (local.len(), remote.len(), rows.len());
            for (index, path) in paths.iter().enumerate() {
                if local.iter().any(|top| within(path, top)) {
                    rows.extend(
                        self.world
                            .synced
                            .keys()
                            .filter(|&&id| {
                                pairing.local_entry(SyncedId(id))
                                    == Some(pdrive_engine::LocalEntryId(index))
                            })
                            .copied(),
                    );
                }
            }
            for row in self.world.synced.values() {
                if remote_within(&row.remote.0, &remote)
                    || paired_link(row.id).is_some_and(|link| remote_within(&link, &remote))
                {
                    rows.insert(row.id.0);
                }
            }
            let frozen: Vec<u64> = rows.iter().copied().collect();
            for id in frozen {
                rows.extend(self.synced_subtree(SyncedId(id)).iter().map(|row| row.0));
                if let Some(row) = self.world.synced.get(&id) {
                    remote.insert(row.remote.0.to_string());
                }
                remote.extend(paired_link(SyncedId(id)));
                if let Some(entry) = pairing.local_entry(SyncedId(id)) {
                    local.insert(paths[entry.0].clone());
                }
            }
            if before == (local.len(), remote.len(), rows.len()) {
                return (local, remote);
            }
        }
    }

    fn visible_local(&self, excluded: &BTreeSet<Vec<String>>) -> BTreeMap<String, Option<String>> {
        self.world
            .local_tree()
            .into_iter()
            .filter(|(path, _)| {
                let key: Vec<String> = path.split('/').map(str::to_owned).collect();
                !excluded.iter().any(|top| within(&key, top))
            })
            .collect()
    }

    fn visible_remote(&self, excluded: &BTreeSet<String>) -> BTreeMap<String, Option<String>> {
        self.world
            .remote
            .iter()
            .filter(|(link, _)| {
                let mut current = (*link).clone();
                while current != ROOT {
                    if excluded.contains(&current) {
                        return false;
                    }
                    let Some(entry) = self.world.remote.get(&current) else {
                        return false;
                    };
                    current = entry.parent.clone();
                }
                self.remote_address(link).is_some()
            })
            .map(|(link, entry)| {
                (
                    self.world.remote_path(link),
                    match &entry.content {
                        RemoteContent::File { content, .. } => Some(content.clone()),
                        RemoteContent::Folder(_) => None,
                    },
                )
            })
            .collect()
    }
}

#[derive(Debug, Default)]
struct Protected {
    /// What must stay, what it is, and the link whose absence from the mirror protects it.
    local: Vec<LocalProtection>,
    remote: Vec<RemoteProtection>,
    /// Remote trashes before the protection started.
    since: usize,
}

#[derive(Debug)]
struct LocalProtection {
    identity: LocalInode,
    what: String,
    /// The link whose absence from the mirror protects it, if that is the cause.
    while_hidden: Option<String>,
    /// The remote version of its frozen row, if that is the cause.
    counterpart: Option<String>,
}

#[derive(Debug)]
struct RemoteProtection {
    link: String,
    what: String,
    /// The link whose absence from the mirror protects it, if that is the cause.
    while_hidden: Option<String>,
    /// The mirror misses it or a folder above it (see [`Run::unseen`]).
    unseen: bool,
    /// Its link and those of the synced folders above it.
    ancestors: BTreeSet<String>,
    /// Its row, whose place the engine may change (and with it, the folders above).
    row: Option<SyncedId>,
}

impl Run {
    fn new() -> Self {
        Self {
            world: World::new(),
            contents: 0,
            placeholders: 0,
            syncability: Syncability::Full,
            trashed_remote: Vec::new(),
        }
    }

    /// The synced tree: each seed under an earlier folder, depth bounded, names unique.
    fn build(&mut self, tree: &[Seed]) {
        for seed in tree {
            let (Seed::Folder {
                parent,
                name: chosen,
            }
            | Seed::File {
                parent,
                name: chosen,
            }) = seed;
            let key = child(parent.get(&self.local_folders()), name(*chosen));
            if key.len() > MAX_DEPTH - 1 || !self.local_free(&key) {
                continue;
            }
            match seed {
                Seed::Folder { .. } => self.world.synced_folder(&join(&key)),
                Seed::File { .. } => {
                    let content = self.content();
                    self.world.synced_file(&join(&key), &content);
                }
            }
        }
    }
}

// =============================================================================================
// Runner
// =============================================================================================

/// Runs a property with the gate's seed and number of cases, unless `PROPTEST_RNG_SEED` or
/// `PROPTEST_CASES` say otherwise; on failure, panics with the seed and the reduced input.
fn check<S>(strategy: S, test: impl Fn(S::Value, &mut Run))
where
    S: Strategy,
    S::Value: Debug,
{
    let mut config = Config::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = GATE_CASES;
    }
    let seed = match config.rng_seed {
        RngSeed::Fixed(seed) => seed,
        RngSeed::Random => GATE_SEED,
    };
    config.rng_seed = RngSeed::Fixed(seed);
    // The seed reproduces a failure; nothing is written next to the sources.
    config.failure_persistence = None;
    // Reduce far, but not for ever: each step replays a whole case.
    config.max_shrink_iters = 1 << 16;
    config.max_shrink_time = 60_000;
    let cases = config.cases;
    let mut runner = TestRunner::new(config);
    let outcome = runner.run(&strategy, |value| {
        let mut run = Run::new();
        let result = panic::catch_unwind(AssertUnwindSafe(|| test(value, &mut run)));
        if let Err(cause) = result {
            let message = cause
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| cause.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_default();
            // The calls that replay the case, for a unit test.
            panic!("{message}\n--- trace ---\n{}", run.world.trace.join("\n"));
        }
        Ok(())
    });
    match outcome {
        Ok(()) => {}
        Err(TestError::Fail(reason, input)) => panic!(
            "seed {seed}, {cases} cases (PROPTEST_RNG_SEED={seed} PROPTEST_CASES={cases}): \
             {reason}\n--- reduced input ---\n{input:?}"
        ),
        Err(TestError::Abort(reason)) => panic!("seed {seed}: aborted: {reason}"),
    }
}

fn mass(count: usize, synced: usize) -> bool {
    count > MASS_DELETION_COUNT
        || (count > MASS_DELETION_FLOOR && count * 100 > synced * MASS_DELETION_PERCENT)
}

fn trashed(done: &[PlannedAction]) -> (usize, usize) {
    let mut local = 0;
    let mut remote = 0;
    for planned in done {
        match &planned.action {
            Action::TrashLocal { forgets, .. } => local += forgets.len().max(1),
            Action::TrashRemote { forgets, .. } => remote += forgets.len().max(1),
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
            | Action::RenameLocalToConflictCopy { .. }
            | Action::ReportUnsyncable { .. } => {}
        }
    }
    (local, remote)
}

// =============================================================================================
// Properties
// =============================================================================================

#[test]
fn reconciliation_converges_terminates_and_loses_nothing() {
    check(case(), |case, run| {
        run.build(&case.tree);
        let rounds = case.rounds.len();
        for (index, round) in case.rounds.iter().enumerate() {
            for op in &round.ops {
                run.perturb(op);
            }
            let mut protected = run.protected();
            for fault in &round.cycles {
                run.kept_cycle(fault, &mut protected);
            }
            if index + 1 == rounds {
                // Frozen as it is, the world still comes to rest, and keeps what it cannot see.
                let mut rested = false;
                for _ in 0..=10 {
                    if !run.kept_cycle(&Fault::Clean, &mut protected) {
                        rested = true;
                        break;
                    }
                }
                assert!(rested, "no rest after 10 working cycles");
            }
        }
        run.heal();
        run.world.trace.push("// healed".to_owned());
        run.settle(RemoteMode::Steady, DeletionAllowance::Confirmed);
        run.assert_rest();
    });
}

#[test]
fn exclusions_never_touch_an_excluded_folder_and_lose_nothing() {
    check(case_of(op_with_exclusions()), |case, run| {
        run.build(&case.tree);
        let rounds = case.rounds.len();
        for (index, round) in case.rounds.iter().enumerate() {
            for op in &round.ops {
                run.perturb(op);
            }
            let mut protected = run.protected();
            for fault in &round.cycles {
                run.kept_cycle(fault, &mut protected);
            }
            if index + 1 == rounds {
                let mut rested = false;
                for _ in 0..=10 {
                    if !run.kept_cycle(&Fault::Clean, &mut protected) {
                        rested = true;
                        break;
                    }
                }
                assert!(rested, "no rest after 10 working cycles");
            }
        }
        run.heal();
        run.world.trace.push("// healed".to_owned());
        run.settle(RemoteMode::Steady, DeletionAllowance::Confirmed);
        run.assert_rest();
    });
}

#[derive(Debug, Clone)]
struct GuardCase {
    /// Files in each folder `d0`, `d1`…
    folders: Vec<usize>,
    root_files: usize,
    /// Whole folders `dN` deleted on one side, first (a random op seldom picks a folder).
    wipes: Vec<Wipe>,
    ops: Vec<Op>,
    mode: RemoteMode,
}

#[derive(Debug, Clone)]
enum Wipe {
    Local(Index),
    Remote(Index, Mirror),
}

fn deletion_op() -> impl Strategy<Value = Op> {
    let mirror = prop_oneof![Just(Mirror::Whole), Just(Mirror::Known)];
    prop_oneof![
        3 => any::<Index>().prop_map(|node| Op::LocalRemove { node }),
        3 => (any::<Index>(), mirror).prop_map(|(node, mirror)| Op::RemoteTrash { node, mirror }),
        2 => clean_op(),
    ]
}

fn guard_case() -> impl Strategy<Value = GuardCase> {
    (
        prop::collection::vec(0..70_usize, 1..4),
        0..12_usize,
        prop::collection::vec(
            prop_oneof![
                any::<Index>().prop_map(Wipe::Local),
                (
                    any::<Index>(),
                    prop_oneof![Just(Mirror::Whole), Just(Mirror::Known)]
                )
                    .prop_map(|(folder, mirror)| Wipe::Remote(folder, mirror)),
            ],
            0..3,
        ),
        prop::collection::vec(deletion_op(), 1..6),
        prop_oneof![
            2 => Just(RemoteMode::Steady),
            1 => Just(RemoteMode::Bootstrap),
            1 => Just(RemoteMode::Resync),
        ],
    )
        .prop_map(|(folders, root_files, wipes, ops, mode)| GuardCase {
            folders,
            root_files,
            wipes,
            ops,
            mode,
        })
}

#[test]
fn guards_hold_deletions_beyond_the_thresholds_until_confirmed() {
    check(guard_case(), |case, run| {
        for (folder, files) in case.folders.iter().enumerate() {
            run.world.synced_folder(&format!("d{folder}"));
            for file in 0..*files {
                let content = run.content();
                run.world
                    .synced_file(&format!("d{folder}/f{file}"), &content);
            }
        }
        for file in 0..case.root_files {
            let content = run.content();
            run.world.synced_file(&format!("r{file}"), &content);
        }
        let initial = run.world.synced.len();
        for wipe in &case.wipes {
            match wipe {
                Wipe::Local(folder) => {
                    let path = format!("d{}", folder.index(case.folders.len()));
                    if run.world.local.contains_key(&vec![path.clone()]) {
                        run.world.local_remove(&path);
                    }
                }
                Wipe::Remote(folder, mirror) => {
                    let path = format!("d{}", folder.index(case.folders.len()));
                    if run.world.remote_link(&path).is_some() {
                        match mirror {
                            Mirror::Whole => run.world.remote_trash(&path),
                            Mirror::Known => run.world.remote_trash_known(&path),
                        }
                    }
                }
            }
        }
        for op in &case.ops {
            run.perturb(op);
        }
        let mut total = (0, 0);
        let mut rested = false;
        for _ in 0..=10 {
            let synced = run.world.synced.len();
            let (work, done) = run.cycle(&Fault::Clean, case.mode, DeletionAllowance::AskFirst);
            let (local, remote) = trashed(&done);
            assert!(
                !mass(local, synced) && !mass(remote, synced),
                "a cycle trashed {local} local and {remote} remote nodes out of {synced}"
            );
            if case.mode != RemoteMode::Steady {
                assert_eq!(local, 0, "local trash while the mirror is {:?}", case.mode);
            }
            total.0 += local;
            total.1 += remote;
            if !work {
                rested = true;
                break;
            }
        }
        assert!(rested, "no rest after 10 working cycles");
        assert!(
            !mass(total.0, initial) && !mass(total.1, initial),
            "{} local and {} remote nodes trashed out of {initial} without confirmation",
            total.0,
            total.1
        );
        run.heal();
        run.world.trace.push("// healed".to_owned());
        run.settle(RemoteMode::Steady, DeletionAllowance::Confirmed);
        run.assert_rest();
    });
}
