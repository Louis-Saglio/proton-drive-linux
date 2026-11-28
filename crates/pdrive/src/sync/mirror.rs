//! The remote mirror of a one-shot sync (ticket 014), purely: a complete listing of the synced
//! folder, and for each synced node the listing lacks, what a read by ID says.
//!
//! A node absent from a complete listing is never taken as deleted on that ground alone (note 10:
//! an absence is not a proof). It is read by ID: in the trash, or below a node in the trash (on
//! Proton a trashed folder's children stay active below it), it is gone with the verdict
//! `Trashed` — the engine's proof of a remote deletion. Anything else (moved out of the synced
//! folder, absent from the read, the listing racing a change) gives no verdict: the engine
//! freezes the node, and the remote event stream (ticket 015) will settle it.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use pdrive_engine::{
    Completeness, LinkId, RemoteGone, SyncedFile, SyncedKind, SyncedParent, SyncedTree,
};

use crate::remote::{RemoteEntry, RemoteLinkState, RemoteState};
use crate::state::{
    AbsentStrikes, Generation, MirrorFile, MirrorKind, MirrorName, MirrorNode, MirrorPresence,
};

/// Deepest chain of parents followed from a node absent from the listing; beyond, no verdict.
pub const MAX_PARENT_CHAIN: usize = 256;

/// The synced nodes a complete listing does not show: to be read by ID.
#[must_use]
pub fn missing_from_listing(entries: &[RemoteEntry], synced: &SyncedTree) -> Vec<LinkId> {
    let listed: HashSet<&LinkId> = entries.iter().map(|entry| &entry.link).collect();
    synced
        .nodes()
        .iter()
        .map(|node| &node.remote)
        .filter(|link| !listed.contains(link))
        .cloned()
        .collect()
}

/// The parents still to read to follow every chain from the nodes already read: active nodes
/// whose parent is neither listed, nor the synced root, nor already read.
#[must_use]
pub fn parents_to_read<S: BuildHasher, T: BuildHasher>(
    entries: &[RemoteEntry],
    root: &LinkId,
    states: &HashMap<LinkId, RemoteLinkState, S>,
    asked: &HashSet<LinkId, T>,
) -> Vec<LinkId> {
    let listed: HashSet<&LinkId> = entries.iter().map(|entry| &entry.link).collect();
    let mut wanted: Vec<LinkId> = states
        .values()
        .filter(|state| state.state == RemoteState::Active)
        .filter_map(|state| state.parent.as_ref())
        .filter(|parent| *parent != root && !listed.contains(parent) && !asked.contains(*parent))
        .cloned()
        .collect();
    wanted.sort();
    wanted.dedup();
    wanted
}

/// The verdict on `link`, absent from the listing: `Trashed` if it or an ancestor is in the
/// trash, otherwise none.
fn verdict<S: BuildHasher>(
    link: &LinkId,
    root: &LinkId,
    listed: &HashSet<&LinkId>,
    states: &HashMap<LinkId, RemoteLinkState, S>,
) -> Option<RemoteGone> {
    let mut current = link;
    for _ in 0..MAX_PARENT_CHAIN {
        let state = states.get(current)?;
        match state.state {
            RemoteState::Trashed => return Some(RemoteGone::Trashed),
            RemoteState::Draft => return None,
            RemoteState::Active => {}
        }
        let parent = state.parent.as_ref()?;
        // Back in the tree that was listed (or at the root itself) while absent from the
        // listing: it moved meanwhile. The next cycle sees where.
        if parent == root || listed.contains(parent) {
            return None;
        }
        current = parent;
    }
    None
}

/// The mirror: every listed node, active, and every synced node the listing lacks with its
/// verdict, when the reads by ID give one.
#[must_use]
pub fn build<S: BuildHasher>(
    entries: &[RemoteEntry],
    root: &LinkId,
    synced: &SyncedTree,
    states: &HashMap<LinkId, RemoteLinkState, S>,
    generation: Generation,
) -> Vec<MirrorNode> {
    let listed: HashSet<&LinkId> = entries.iter().map(|entry| &entry.link).collect();
    let mut mirror: Vec<MirrorNode> = entries
        .iter()
        .map(|entry| MirrorNode {
            link: entry.link.clone(),
            parent: entry.parent.clone(),
            name: entry.name.clone(),
            kind: entry.kind.clone(),
            presence: MirrorPresence::Active,
            seen_generation: generation,
            absent_strikes: AbsentStrikes(0),
        })
        .collect();
    for node in synced.nodes() {
        if listed.contains(&node.remote) {
            continue;
        }
        let Some(gone) = verdict(&node.remote, root, &listed, states) else {
            continue;
        };
        // What the mirror last knew of it, from the synced row: the engine only reads the
        // verdict of a gone node.
        let parent = match node.parent {
            SyncedParent::Root => Some(root.clone()),
            SyncedParent::Node(parent) => synced.get(parent).map(|parent| parent.remote.clone()),
        };
        let Some(parent) = parent else {
            continue;
        };
        mirror.push(MirrorNode {
            link: node.remote.clone(),
            parent,
            name: MirrorName::Decrypted(node.name.as_str().to_owned()),
            kind: match &node.kind {
                SyncedKind::Folder { .. } => MirrorKind::Folder(Completeness::Complete),
                SyncedKind::File(SyncedFile { revision, sha1, .. }) => {
                    MirrorKind::File(MirrorFile {
                        revision: revision.clone(),
                        previous_revision: None,
                        size: None,
                        sha1: Some(*sha1),
                    })
                }
            },
            presence: MirrorPresence::Gone(gone),
            seen_generation: generation,
            absent_strikes: AbsentStrikes(0),
        });
    }
    mirror
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdrive_engine::{
        ContentSignature, FileSize, LocalFileBinding, LocalFileState, LocalIdentity,
        ModificationTime, NodeName, RevisionId, Sha1Digest, SyncedId, SyncedNode,
    };

    fn link(name: &str) -> LinkId {
        LinkId(name.to_owned())
    }

    fn folder_row(id: u64, parent: SyncedParent, name: &str, remote: &str) -> SyncedNode {
        SyncedNode {
            id: SyncedId(id),
            parent,
            name: NodeName::new(name.to_owned()).unwrap(),
            remote: link(remote),
            kind: SyncedKind::Folder {
                local: LocalIdentity {
                    device: 1,
                    inode: id + 100,
                },
            },
        }
    }

    fn file_row(id: u64, parent: SyncedParent, name: &str, remote: &str) -> SyncedNode {
        SyncedNode {
            id: SyncedId(id),
            parent,
            name: NodeName::new(name.to_owned()).unwrap(),
            remote: link(remote),
            kind: SyncedKind::File(SyncedFile {
                local: LocalFileBinding::Bound(LocalFileState {
                    identity: LocalIdentity {
                        device: 1,
                        inode: id + 100,
                    },
                    signature: ContentSignature {
                        size: FileSize(1),
                        modified: ModificationTime::new(1, 0).unwrap(),
                    },
                }),
                sha1: Sha1Digest([u8::try_from(id).unwrap(); 20]),
                revision: RevisionId(format!("rev-{id}")),
            }),
        }
    }

    fn state(parent: &str, state: RemoteState) -> RemoteLinkState {
        RemoteLinkState {
            parent: Some(link(parent)),
            state,
        }
    }

    fn verdicts(mirror: &[MirrorNode]) -> Vec<(String, MirrorPresence)> {
        let mut verdicts: Vec<_> = mirror
            .iter()
            .filter(|node| node.presence != MirrorPresence::Active)
            .map(|node| (node.link.0.clone(), node.presence))
            .collect();
        verdicts.sort_by(|left, right| left.0.cmp(&right.0));
        verdicts
    }

    #[test]
    fn a_trashed_folder_takes_a_verdict_to_every_synced_node_still_below_it() {
        // docs/ (trashed) holds sub/ which holds a.txt; b.txt was moved out of docs/ before
        // the trash, out of the synced folder.
        let synced = SyncedTree::new(vec![
            folder_row(1, SyncedParent::Root, "docs", "docs"),
            folder_row(2, SyncedParent::Node(SyncedId(1)), "sub", "sub"),
            file_row(3, SyncedParent::Node(SyncedId(2)), "a.txt", "a"),
            file_row(4, SyncedParent::Node(SyncedId(1)), "b.txt", "b"),
        ])
        .unwrap();
        let root = link("root");
        let missing = missing_from_listing(&[], &synced);
        assert_eq!(missing.len(), 4);
        let states = HashMap::from([
            (link("docs"), state("root", RemoteState::Trashed)),
            (link("sub"), state("docs", RemoteState::Active)),
            (link("a"), state("sub", RemoteState::Active)),
            (link("b"), state("elsewhere", RemoteState::Active)),
        ]);
        let asked: HashSet<LinkId> = missing.into_iter().collect();
        assert_eq!(
            parents_to_read(&[], &root, &states, &asked),
            vec![link("elsewhere")]
        );

        let mirror = build(&[], &root, &synced, &states, Generation(1));

        assert_eq!(
            verdicts(&mirror),
            vec![
                ("a".to_owned(), MirrorPresence::Gone(RemoteGone::Trashed)),
                ("docs".to_owned(), MirrorPresence::Gone(RemoteGone::Trashed)),
                ("sub".to_owned(), MirrorPresence::Gone(RemoteGone::Trashed)),
            ]
        );
    }

    #[test]
    fn a_node_absent_from_the_read_or_back_in_the_listed_tree_gets_no_verdict() {
        let synced = SyncedTree::new(vec![
            file_row(1, SyncedParent::Root, "gone.txt", "gone"),
            file_row(2, SyncedParent::Root, "moved.txt", "moved"),
            file_row(3, SyncedParent::Root, "draft.txt", "draft"),
        ])
        .unwrap();
        let root = link("root");
        let entries = vec![RemoteEntry {
            link: link("listed"),
            parent: root.clone(),
            name: MirrorName::Decrypted("listed".to_owned()),
            kind: MirrorKind::Folder(Completeness::Complete),
        }];
        let states = HashMap::from([
            (link("moved"), state("listed", RemoteState::Active)),
            (link("draft"), state("root", RemoteState::Draft)),
        ]);

        let mirror = build(&entries, &root, &synced, &states, Generation(1));

        assert!(verdicts(&mirror).is_empty());
        assert_eq!(mirror.len(), 1);
    }
}
