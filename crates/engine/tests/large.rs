//! Tens of thousands of nodes (BRIEF: "des dizaines de milliers de fichiers"): planning stays
//! fast (no quadratic step) and its result is what the small cases predict.

#![cfg(test)]

mod common;

use std::collections::HashMap;
use std::time::Instant;

use common::{digest, label};
use pdrive_engine::{
    Action, Completeness, ContentSignature, Exclusions, FileSize, HardLinks, LinkId, LocalEntry,
    LocalEntryId, LocalEntryKind, LocalFile, LocalFileBinding, LocalFileState, LocalFolderBinding,
    LocalIdentity, LocalName, LocalObservation, ModificationTime, NodeName, RemoteBinding,
    RemoteFile, RemoteKind, RemoteName, RemoteNode, RemoteObservation, RevisionId, SyncedFile,
    SyncedId, SyncedKind, SyncedNode, SyncedParent, SyncedTree, reconcile,
};

const FOLDERS: u64 = 100;
const FILES_PER_FOLDER: u64 = 200;

fn name(text: String) -> NodeName {
    NodeName::new(text).unwrap()
}

fn signature(seconds: i64) -> ContentSignature {
    ContentSignature {
        size: FileSize(10),
        modified: ModificationTime::new(seconds, 0).unwrap(),
    }
}

#[test]
fn twenty_thousand_nodes_are_planned_quickly() {
    let mut synced = Vec::new();
    let mut entries = Vec::new();
    let mut nodes = Vec::new();
    let root = LinkId("ROOT".into());
    let mut next = 1_u64;
    let mut expected_uploads = 0;
    let mut expected_downloads = 0;
    let mut expected_trashes = 0;
    for folder in 0..FOLDERS {
        let folder_id = next;
        next += 1;
        let folder_link = LinkId(format!("F{folder}").into());
        let folder_identity = LocalIdentity {
            device: 1,
            inode: folder_id,
        };
        synced.push(SyncedNode {
            id: SyncedId(folder_id),
            parent: SyncedParent::Root,
            name: name(format!("folder{folder}")),
            remote: folder_link.clone(),
            remote_binding: RemoteBinding::Bound,
            kind: SyncedKind::Folder {
                local: LocalFolderBinding::Bound(folder_identity),
            },
        });
        let folder_entry = entries.len();
        entries.push(LocalEntry {
            parent: None,
            name: LocalName::Valid(name(format!("folder{folder}"))),
            identity: folder_identity,
            kind: LocalEntryKind::Folder(Completeness::Complete),
        });
        nodes.push(RemoteNode {
            link: folder_link.clone(),
            parent: root.clone(),
            name: RemoteName::Valid(name(format!("folder{folder}"))),
            kind: RemoteKind::Folder(Completeness::Complete),
        });
        for file in 0..FILES_PER_FOLDER {
            let id = next;
            next += 1;
            let content = format!("{folder}-{file}");
            let identity = LocalIdentity {
                device: 1,
                inode: id,
            };
            let file_name = format!("file{file}.txt");
            let link = LinkId(format!("L{folder}-{file}").into());
            let revision = RevisionId(format!("R{folder}-{file}").into());
            synced.push(SyncedNode {
                id: SyncedId(id),
                parent: SyncedParent::Node(SyncedId(folder_id)),
                name: name(file_name.clone()),
                remote: link.clone(),
                remote_binding: RemoteBinding::Bound,
                kind: SyncedKind::File(SyncedFile {
                    local: LocalFileBinding::Bound(LocalFileState {
                        identity,
                        signature: signature(1),
                    }),
                    sha1: digest(&content),
                    revision: revision.clone(),
                }),
            });
            // Every tenth file edited locally, every twentieth deleted locally.
            let deleted = file % 20 == 7;
            let edited = file % 10 == 3;
            if deleted {
                expected_trashes += 1;
            } else {
                let local_content = if edited {
                    expected_uploads += 1;
                    format!("{content} edited")
                } else {
                    content.clone()
                };
                entries.push(LocalEntry {
                    parent: Some(LocalEntryId(folder_entry)),
                    name: LocalName::Valid(name(file_name.clone())),
                    identity,
                    kind: LocalEntryKind::File(LocalFile {
                        signature: signature(if edited { 2 } else { 1 }),
                        links: HardLinks::Single,
                        sha1: Some(digest(&local_content)),
                    }),
                });
            }
            nodes.push(RemoteNode {
                link,
                parent: folder_link.clone(),
                name: RemoteName::Valid(name(file_name)),
                kind: RemoteKind::File(RemoteFile {
                    revision,
                    sha1: Some(digest(&content)),
                }),
            });
        }
        // Remote additions in every folder.
        for added in 0..10 {
            expected_downloads += 1;
            nodes.push(RemoteNode {
                link: LinkId(format!("N{folder}-{added}").into()),
                parent: folder_link.clone(),
                name: RemoteName::Valid(name(format!("new{added}.txt"))),
                kind: RemoteKind::File(RemoteFile {
                    revision: RevisionId(format!("NR{folder}-{added}").into()),
                    sha1: Some(digest(&format!("new {folder} {added}"))),
                }),
            });
        }
    }
    let synced = SyncedTree::new(synced).unwrap();
    let local = LocalObservation::new(entries).unwrap();
    let remote = RemoteObservation::new(root, nodes, HashMap::new()).unwrap();

    let started = Instant::now();
    let plan = reconcile(&synced, &local, &remote, &Exclusions::default(), &label());
    let elapsed = started.elapsed();
    eprintln!(
        "{} synced nodes planned in {elapsed:?} ({} actions)",
        synced.len(),
        plan.actions.len()
    );

    let count = |wanted: fn(&Action) -> bool| {
        plan.actions
            .iter()
            .filter(|planned| wanted(&planned.action))
            .count()
    };
    assert_eq!(
        count(|action| matches!(action, Action::UploadRevision { .. })),
        expected_uploads
    );
    assert_eq!(
        count(|action| matches!(action, Action::Download { .. })),
        expected_downloads
    );
    assert_eq!(
        count(|action| matches!(action, Action::TrashRemote { .. })),
        expected_trashes
    );
    assert_eq!(
        plan.actions.len(),
        expected_uploads + expected_downloads + expected_trashes
    );
    // Generous for an unoptimized build on a loaded machine; a quadratic step would take
    // minutes here.
    assert!(elapsed.as_secs() < 30, "planning took {elapsed:?}");
}
