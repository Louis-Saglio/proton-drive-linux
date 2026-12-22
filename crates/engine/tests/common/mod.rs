//! A small in-memory world for the engine's scenario tests: a local tree, a remote tree and the
//! synced rows, kept consistent by the builders; perturbations on each side; and a strict
//! executor that applies a plan and panics on any action whose expected state does not hold (an
//! engine bug, since nothing else changes the world while a plan runs).

#![allow(dead_code, reason = "each test file uses part of the harness")]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use pdrive_engine::Exclusions;
use pdrive_engine::LocalPath;
use pdrive_engine::exclusion::{Excludable, NotExcludable, excludable};
use pdrive_engine::guards::{DeletionAllowance, MASS_DELETION_LIMIT, RemoteMode, hold_deletions};
use pdrive_engine::{
    Action, ActionId, Completeness, ConflictLabel, ConflictTime, ContentSignature, DeviceName,
    FileSize, HardLinks, LinkId, LocalEntry, LocalEntryId, LocalEntryKind, LocalExpectation,
    LocalFile, LocalFileBinding, LocalFileState, LocalFolderBinding, LocalInode, LocalName,
    LocalObservation, ModificationTime, NodeName, Plan, RecordKind, RemoteBinding, RemoteFile,
    RemoteFolderRef, RemoteGone, RemoteKind, RemoteName, RemoteNode, RemoteObservation, RevisionId,
    RowRef, Sha1Digest, Subject, SyncedFile, SyncedId, SyncedKind, SyncedNode, SyncedParent,
    SyncedParentRef, SyncedTree, UnknownReason, UnsupportedKind, reconcile,
};

pub const ROOT: &str = "ROOT";

pub fn label() -> ConflictLabel {
    ConflictLabel {
        device: DeviceName::new("laptop".to_owned()).unwrap(),
        time: ConflictTime::new(2026, 11, 28, 14, 30, 5).unwrap(),
    }
}

/// The conflict-copy name the default label gives.
pub fn conflicted(stem: &str, extension: &str) -> String {
    format!("{stem} (conflicted copy laptop 2026-11-28 143005){extension}")
}

pub fn digest(content: &str) -> Sha1Digest {
    // FNV-1a, spread over 20 bytes: distinct test contents get distinct digests.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let mut bytes = [0_u8; 20];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = hash
            .rotate_left(u32::try_from(index).unwrap() * 8)
            .to_le_bytes()[0]
            ^ u8::try_from(index).unwrap();
    }
    Sha1Digest(bytes)
}

fn name(text: &str) -> NodeName {
    NodeName::new(text.to_owned()).unwrap()
}

fn split(path: &str) -> Vec<String> {
    path.split('/').map(str::to_owned).collect()
}

fn join(path: &[String]) -> String {
    path.join("/")
}

#[derive(Debug, Clone)]
pub enum LocalKind {
    Folder(Completeness),
    File {
        content: String,
        signature: ContentSignature,
        hashed: bool,
        links: HardLinks,
    },
    Unsupported(UnsupportedKind),
}

#[derive(Debug, Clone)]
pub struct LocalNode {
    pub identity: LocalInode,
    pub kind: LocalKind,
    /// A name that is not UTF-8 (its key in the map is a placeholder).
    pub not_utf8: bool,
}

#[derive(Debug, Clone)]
pub enum RemoteNameState {
    Valid(String),
    Raw(String),
    Undecryptable,
}

#[derive(Debug, Clone)]
pub enum RemoteContent {
    Folder(Completeness),
    File {
        content: String,
        revision: String,
        sha1_known: bool,
    },
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub parent: String,
    pub name: RemoteNameState,
    pub content: RemoteContent,
}

#[derive(Default)]
pub struct World {
    pub local: BTreeMap<Vec<String>, LocalNode>,
    pub remote: BTreeMap<String, RemoteEntry>,
    /// Links known to be gone, with why (what reads by ID told the mirror).
    pub gone: HashMap<String, RemoteGone>,
    /// Links missing from the mirror without proof.
    pub hidden: Vec<String>,
    pub synced: BTreeMap<u64, SyncedNode>,
    pub local_trash: Vec<(String, Option<String>)>,
    pub remote_trash: Vec<(String, Option<String>)>,
    /// Earlier revisions of remote files (Proton keeps them).
    pub remote_history: Vec<String>,
    /// Contents written by the user (a later edit of the same local file replaces its entry).
    pub written: Vec<String>,
    pub reports: Vec<String>,
    /// Links of the folders excluded from the sync (`pdrive exclude add`).
    pub excluded: BTreeSet<String>,
    /// Every setup step and perturbation, as the calls that replay it (for a failing case).
    pub trace: Vec<String>,
    counter: u64,
}

impl World {
    pub fn new() -> Self {
        Self::default()
    }

    fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    fn identity(&mut self) -> LocalInode {
        LocalInode(self.next())
    }

    fn signature(&mut self, content: &str) -> ContentSignature {
        ContentSignature {
            size: FileSize(content.len() as u64),
            modified: ModificationTime::new(i64::try_from(self.next()).unwrap(), 0).unwrap(),
        }
    }

    // --- synced setup ----------------------------------------------------------------------

    fn synced_parent(&self, path: &[String]) -> SyncedParent {
        if path.len() == 1 {
            return SyncedParent::Root;
        }
        let parent = &path[..path.len() - 1];
        let id = self
            .synced
            .values()
            .find(|node| self.synced_path(node.id) == join(parent))
            .unwrap_or_else(|| panic!("no synced parent for {}", join(path)))
            .id;
        SyncedParent::Node(id)
    }

    pub fn synced_path(&self, id: SyncedId) -> String {
        let mut names = Vec::new();
        let mut current = Some(id);
        while let Some(id) = current {
            let node = &self.synced[&id.0];
            names.push(node.name.as_str().to_owned());
            current = match node.parent {
                SyncedParent::Root => None,
                SyncedParent::Node(parent) => Some(parent),
            };
            assert!(
                names.len() <= self.synced.len(),
                "cycle among the synced rows at {}",
                id.0
            );
        }
        names.reverse();
        names.join("/")
    }

    fn remote_parent_link(&self, path: &[String]) -> String {
        if path.len() == 1 {
            ROOT.to_owned()
        } else {
            self.remote_link(&join(&path[..path.len() - 1]))
                .unwrap_or_else(|| panic!("no remote parent for {}", join(path)))
        }
    }

    pub fn synced_folder(&mut self, path: &str) {
        self.trace.push(format!("synced_folder({path:?})"));
        let path = split(path);
        let identity = self.identity();
        let link = format!("L{}", self.next());
        let parent = self.synced_parent(&path);
        let remote_parent = self.remote_parent_link(&path);
        let leaf = path.last().unwrap().clone();
        self.local.insert(
            path.clone(),
            LocalNode {
                identity,
                kind: LocalKind::Folder(Completeness::Complete),
                not_utf8: false,
            },
        );
        self.remote.insert(
            link.clone(),
            RemoteEntry {
                parent: remote_parent,
                name: RemoteNameState::Valid(leaf.clone()),
                content: RemoteContent::Folder(Completeness::Complete),
            },
        );
        let id = self.next();
        self.synced.insert(
            id,
            SyncedNode {
                id: SyncedId(id),
                parent,
                name: name(&leaf),
                remote: LinkId(link.into()),
                remote_binding: RemoteBinding::Bound,
                kind: SyncedKind::Folder {
                    local: LocalFolderBinding::Bound(identity),
                },
            },
        );
    }

    pub fn synced_file(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("synced_file({path:?}, {content:?})"));
        let path = split(path);
        let identity = self.identity();
        let signature = self.signature(content);
        let link = format!("L{}", self.next());
        let revision = format!("R{}", self.next());
        let parent = self.synced_parent(&path);
        let remote_parent = self.remote_parent_link(&path);
        let leaf = path.last().unwrap().clone();
        self.written.push(content.to_owned());
        self.local.insert(
            path.clone(),
            LocalNode {
                identity,
                kind: LocalKind::File {
                    content: content.to_owned(),
                    signature,
                    hashed: true,
                    links: HardLinks::Single,
                },
                not_utf8: false,
            },
        );
        self.remote.insert(
            link.clone(),
            RemoteEntry {
                parent: remote_parent,
                name: RemoteNameState::Valid(leaf.clone()),
                content: RemoteContent::File {
                    content: content.to_owned(),
                    revision: revision.clone(),
                    sha1_known: true,
                },
            },
        );
        let id = self.next();
        self.synced.insert(
            id,
            SyncedNode {
                id: SyncedId(id),
                parent,
                name: name(&leaf),
                remote: LinkId(link.into()),
                remote_binding: RemoteBinding::Bound,
                kind: SyncedKind::File(SyncedFile {
                    local: LocalFileBinding::Bound(LocalFileState {
                        identity,
                        signature,
                    }),
                    sha1: digest(content),
                    revision: RevisionId(revision.into()),
                }),
            },
        );
    }

    pub fn synced_id(&self, path: &str) -> SyncedId {
        self.synced
            .values()
            .find(|node| self.synced_path(node.id) == path)
            .unwrap_or_else(|| panic!("no synced row {path}"))
            .id
    }

    // --- local perturbations ---------------------------------------------------------------

    fn local_file_write(&mut self, path: &str, content: &str, hashed: bool, new_inode: bool) {
        let key = split(path);
        let signature = self.signature(content);
        let identity = match self.local.get(&key) {
            Some(node) if !new_inode => node.identity,
            _ => self.identity(),
        };
        let previous = match self.local.get(&key) {
            Some(LocalNode {
                kind: LocalKind::File { content, .. },
                ..
            }) => Some(content.clone()),
            _ => None,
        };
        self.written.push(content.to_owned());
        self.local.insert(
            key,
            LocalNode {
                identity,
                kind: LocalKind::File {
                    content: content.to_owned(),
                    signature,
                    hashed,
                    links: HardLinks::Single,
                },
                not_utf8: false,
            },
        );
        if let Some(previous) = previous {
            self.forgive(&previous);
        }
    }

    /// The user destroyed a version of their own: if no copy of it exists anywhere (it was
    /// never synced), it is not pdrive's to keep. A version pdrive had already copied stays
    /// owed: that copy must survive (in a trash or the revision history).
    fn forgive(&mut self, content: &str) {
        if !self
            .present_contents()
            .iter()
            .any(|present| present == content)
            && let Some(position) = self.written.iter().position(|written| written == content)
        {
            self.written.remove(position);
        }
    }

    /// Creates or edits in place (same inode).
    pub fn local_write(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("local_write({path:?}, {content:?})"));
        self.local_file_write(path, content, true, false);
    }

    pub fn local_write_unhashed(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("local_write_unhashed({path:?}, {content:?})"));
        self.local_file_write(path, content, false, false);
    }

    /// An editor's save: a new inode under the same name.
    pub fn local_replace(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("local_replace({path:?}, {content:?})"));
        self.local_file_write(path, content, true, true);
    }

    /// The observer hashes a file the plan asked about.
    pub fn local_hash(&mut self, path: &str) {
        self.trace.push(format!("local_hash({path:?})"));
        if let Some(LocalNode {
            kind: LocalKind::File { hashed, .. },
            ..
        }) = self.local.get_mut(&split(path))
        {
            *hashed = true;
        }
    }

    /// New modification time, same bytes.
    pub fn local_touch(&mut self, path: &str) {
        self.trace.push(format!("local_touch({path:?})"));
        let key = split(path);
        let content = match &self.local[&key].kind {
            LocalKind::File { content, .. } => content.clone(),
            LocalKind::Folder(_) | LocalKind::Unsupported(_) => panic!("not a file"),
        };
        let signature = self.signature(&content);
        if let LocalKind::File {
            signature: slot,
            hashed,
            ..
        } = &mut self.local.get_mut(&key).unwrap().kind
        {
            *slot = signature;
            *hashed = true;
        }
    }

    pub fn local_hard_link(&mut self, path: &str) {
        self.trace.push(format!("local_hard_link({path:?})"));
        if let LocalKind::File { links, .. } = &mut self.local.get_mut(&split(path)).unwrap().kind {
            *links = HardLinks::Multiple;
        }
    }

    pub fn local_mkdir(&mut self, path: &str) {
        self.trace.push(format!("local_mkdir({path:?})"));
        let identity = self.identity();
        self.local.insert(
            split(path),
            LocalNode {
                identity,
                kind: LocalKind::Folder(Completeness::Complete),
                not_utf8: false,
            },
        );
    }

    pub fn local_symlink(&mut self, path: &str) {
        self.trace.push(format!("local_symlink({path:?})"));
        let identity = self.identity();
        self.local.insert(
            split(path),
            LocalNode {
                identity,
                kind: LocalKind::Unsupported(UnsupportedKind::Symlink),
                not_utf8: false,
            },
        );
    }

    /// A file whose real name is not UTF-8 (`placeholder` stands for it in the test).
    pub fn local_not_utf8(&mut self, placeholder: &str, content: &str) {
        self.local_write(placeholder, content);
        self.trace.pop();
        self.trace
            .push(format!("local_not_utf8({placeholder:?}, {content:?})"));
        self.local.get_mut(&split(placeholder)).unwrap().not_utf8 = true;
    }

    pub fn local_remove(&mut self, path: &str) {
        self.trace.push(format!("local_remove({path:?})"));
        let key = split(path);
        let removed: Vec<String> = self
            .local
            .iter()
            .filter(|(candidate, _)| candidate.starts_with(&key))
            .filter_map(|(_, node)| match &node.kind {
                LocalKind::File { content, .. } => Some(content.clone()),
                LocalKind::Folder(_) | LocalKind::Unsupported(_) => None,
            })
            .collect();
        self.local
            .retain(|candidate, _| !candidate.starts_with(&key));
        for content in removed {
            self.forgive(&content);
        }
    }

    pub fn local_move(&mut self, from: &str, to: &str) {
        self.trace.push(format!("local_move({from:?}, {to:?})"));
        let from = split(from);
        let to = split(to);
        let moved: Vec<(Vec<String>, LocalNode)> = self
            .local
            .iter()
            .filter(|(path, _)| path.starts_with(&from))
            .map(|(path, node)| (path.clone(), node.clone()))
            .collect();
        assert!(!moved.is_empty(), "nothing to move at {}", join(&from));
        for (path, node) in moved {
            self.local.remove(&path);
            let mut destination = to.clone();
            destination.extend_from_slice(&path[from.len()..]);
            self.local.insert(destination, node);
        }
    }

    /// The folder's listing fails: its content is not observed.
    pub fn local_unreadable(&mut self, path: &str) {
        self.trace.push(format!("local_unreadable({path:?})"));
        self.local.get_mut(&split(path)).unwrap().kind = LocalKind::Folder(Completeness::Unknown(
            UnknownReason("permission denied".to_owned()),
        ));
    }

    // --- remote perturbations --------------------------------------------------------------

    pub fn remote_path(&self, link: &str) -> String {
        let mut names = Vec::new();
        let mut current = link.to_owned();
        while current != ROOT {
            let Some(entry) = self.remote.get(&current) else {
                return format!("<gone {link}>");
            };
            names.push(match &entry.name {
                RemoteNameState::Valid(name) | RemoteNameState::Raw(name) => name.clone(),
                RemoteNameState::Undecryptable => "<undecryptable>".to_owned(),
            });
            current = entry.parent.clone();
            assert!(
                names.len() <= self.remote.len(),
                "cycle in the remote tree at {link}"
            );
        }
        names.reverse();
        names.join("/")
    }

    pub fn remote_link(&self, path: &str) -> Option<String> {
        self.remote
            .keys()
            .find(|link| self.remote_path(link) == path)
            .cloned()
    }

    fn link(&self, path: &str) -> String {
        self.remote_link(path)
            .unwrap_or_else(|| panic!("no remote node at {path}"))
    }

    fn remote_file_write(&mut self, path: &str, content: &str, sha1_known: bool) {
        let revision = format!("R{}", self.next());
        self.written.push(content.to_owned());
        if let Some(link) = self.remote_link(path) {
            let entry = self.remote.get_mut(&link).unwrap();
            if let RemoteContent::File { content, .. } = &entry.content {
                self.remote_history.push(content.clone());
            }
            entry.content = RemoteContent::File {
                content: content.to_owned(),
                revision,
                sha1_known,
            };
        } else {
            let key = split(path);
            let parent = self.remote_parent_link(&key);
            let link = format!("L{}", self.next());
            self.remote.insert(
                link,
                RemoteEntry {
                    parent,
                    name: RemoteNameState::Valid(key.last().unwrap().clone()),
                    content: RemoteContent::File {
                        content: content.to_owned(),
                        revision,
                        sha1_known,
                    },
                },
            );
        }
    }

    pub fn remote_write(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("remote_write({path:?}, {content:?})"));
        self.remote_file_write(path, content, true);
    }

    pub fn remote_write_without_sha1(&mut self, path: &str, content: &str) {
        self.trace
            .push(format!("remote_write_without_sha1({path:?}, {content:?})"));
        self.remote_file_write(path, content, false);
    }

    /// A new revision whose content is the same (a client re-uploaded it).
    pub fn remote_same_content_revision(&mut self, path: &str) {
        self.trace
            .push(format!("remote_same_content_revision({path:?})"));
        let link = self.link(path);
        let revision = format!("R{}", self.next());
        if let RemoteContent::File { revision: slot, .. } =
            &mut self.remote.get_mut(&link).unwrap().content
        {
            *slot = revision;
        }
    }

    pub fn remote_mkdir(&mut self, path: &str) {
        self.trace.push(format!("remote_mkdir({path:?})"));
        let key = split(path);
        let parent = self.remote_parent_link(&key);
        let link = format!("L{}", self.next());
        self.remote.insert(
            link,
            RemoteEntry {
                parent,
                name: RemoteNameState::Valid(key.last().unwrap().clone()),
                content: RemoteContent::Folder(Completeness::Complete),
            },
        );
    }

    fn remote_subtree(&self, link: &str) -> Vec<String> {
        let mut found = vec![link.to_owned()];
        let mut index = 0;
        while index < found.len() {
            let parent = found[index].clone();
            found.extend(
                self.remote
                    .iter()
                    .filter(|(_, entry)| entry.parent == parent)
                    .map(|(child, _)| child.clone()),
            );
            index += 1;
        }
        found
    }

    /// Trashed by another client; the mirror learned it for the whole subtree.
    pub fn remote_trash(&mut self, path: &str) {
        self.trace.push(format!("remote_trash({path:?})"));
        let link = self.link(path);
        for gone in self.remote_subtree(&link) {
            let entry = self.remote.remove(&gone).unwrap();
            if let RemoteContent::File { content, .. } = entry.content {
                self.remote_trash.push((gone.clone(), Some(content)));
            }
            self.gone.insert(gone, RemoteGone::Trashed);
        }
    }

    /// Trashed, but the mirror only knows about the folder itself (what was below it is in
    /// Proton's trash all the same).
    pub fn remote_trash_top_only(&mut self, path: &str) {
        self.trace.push(format!("remote_trash_top_only({path:?})"));
        let link = self.link(path);
        for gone in self.remote_subtree(&link) {
            let entry = self.remote.remove(&gone).unwrap();
            if let RemoteContent::File { content, .. } = entry.content {
                self.remote_trash.push((gone, Some(content)));
            }
        }
        self.gone.insert(link, RemoteGone::Trashed);
    }

    /// Trashed, as the real mirror learns it (Proton sends a single event per subtree): it cascades
    /// the verdict onto every descendant it knew (each synced node), not onto what it never saw.
    pub fn remote_trash_known(&mut self, path: &str) {
        self.trace.push(format!("remote_trash_known({path:?})"));
        let link = self.link(path);
        let known: HashSet<String> = self
            .synced
            .values()
            .map(|row| row.remote.0.to_string())
            .collect();
        for gone in self.remote_subtree(&link) {
            let entry = self.remote.remove(&gone).unwrap();
            if let RemoteContent::File { content, .. } = entry.content {
                self.remote_trash.push((gone.clone(), Some(content)));
            }
            if known.contains(&gone) {
                self.gone.insert(gone, RemoteGone::Trashed);
            }
        }
        self.gone.insert(link, RemoteGone::Trashed);
    }

    pub fn remote_move(&mut self, from: &str, to: &str) {
        self.trace.push(format!("remote_move({from:?}, {to:?})"));
        let link = self.link(from);
        let key = split(to);
        let parent = self.remote_parent_link(&key);
        let entry = self.remote.get_mut(&link).unwrap();
        entry.parent = parent;
        entry.name = RemoteNameState::Valid(key.last().unwrap().clone());
    }

    pub fn remote_rename_raw(&mut self, path: &str, raw: &str) {
        self.trace
            .push(format!("remote_rename_raw({path:?}, {raw:?})"));
        let link = self.link(path);
        self.remote.get_mut(&link).unwrap().name = RemoteNameState::Raw(raw.to_owned());
    }

    pub fn remote_make_undecryptable(&mut self, path: &str) {
        self.trace
            .push(format!("remote_make_undecryptable({path:?})"));
        let link = self.link(path);
        self.remote.get_mut(&link).unwrap().name = RemoteNameState::Undecryptable;
    }

    pub fn remote_add_undecryptable(&mut self, parent: &str) -> String {
        self.trace
            .push(format!("remote_add_undecryptable({parent:?})"));
        let parent = if parent.is_empty() {
            ROOT.to_owned()
        } else {
            self.link(parent)
        };
        let link = format!("L{}", self.next());
        self.remote.insert(
            link.clone(),
            RemoteEntry {
                parent,
                name: RemoteNameState::Undecryptable,
                content: RemoteContent::File {
                    content: "secret".to_owned(),
                    revision: "R0".to_owned(),
                    sha1_known: false,
                },
            },
        );
        link
    }

    /// Missing from the mirror without any proof of deletion.
    pub fn remote_vanish(&mut self, path: &str) {
        self.trace.push(format!("remote_vanish({path:?})"));
        let link = self.link(path);
        self.hidden.push(link);
    }

    pub fn remote_incomplete(&mut self, path: &str) {
        self.trace.push(format!("remote_incomplete({path:?})"));
        let link = self.link(path);
        self.remote.get_mut(&link).unwrap().content = RemoteContent::Folder(Completeness::Unknown(
            UnknownReason("not listed".to_owned()),
        ));
    }

    // --- selective sync --------------------------------------------------------------------

    /// `pdrive exclude add`, as the orchestrator carries it out: refused unless the engine allows
    /// it; otherwise the folder's rows forgotten, its local copy (with what it holds) to the
    /// trash, its link excluded.
    pub fn exclude(&mut self, path: &str) -> Result<(), NotExcludable> {
        self.trace.push(format!("exclude({path:?})"));
        let (observation, paths) = self.observation();
        let target = LocalPath::new(split(path).iter().map(|part| name(part)).collect()).unwrap();
        let excludable = excludable(
            &self.synced_tree(),
            &observation,
            &self.remote_observation(),
            &self.exclusions(),
            &target,
        )?;
        let link = match excludable {
            Excludable::Synced {
                link, folder, rows, ..
            } => {
                for row in rows {
                    self.synced.remove(&row.0);
                }
                let top = paths[folder.0].clone();
                let trashed: Vec<Vec<String>> = self
                    .local
                    .keys()
                    .filter(|key| key.starts_with(&top))
                    .cloned()
                    .collect();
                for key in trashed {
                    let node = self.local.remove(&key).unwrap();
                    if let LocalKind::File { content, .. } = node.kind {
                        self.local_trash.push((join(&key), Some(content)));
                    }
                }
                link
            }
            Excludable::RemoteOnly { link } => link,
        };
        self.excluded.insert(link.0.to_string());
        Ok(())
    }

    /// `pdrive exclude remove`: the excluded folder at `path` (in Proton Drive) is synced again.
    pub fn include(&mut self, path: &str) {
        self.trace.push(format!("include({path:?})"));
        let link = self
            .excluded
            .iter()
            .find(|link| self.remote_path(link) == path)
            .unwrap_or_else(|| panic!("{path} is not excluded"))
            .clone();
        self.excluded.remove(&link);
    }

    /// Whether a remote node is an excluded folder or below one.
    pub fn is_excluded(&self, link: &str) -> bool {
        let mut current = link.to_owned();
        for _ in 0..=self.remote.len() {
            if self.excluded.contains(&current) {
                return true;
            }
            match self.remote.get(&current) {
                Some(entry) => current = entry.parent.clone(),
                None => return false,
            }
        }
        false
    }

    /// The remote tree outside the excluded folders: what the local side must equal.
    pub fn included_remote_tree(&self) -> BTreeMap<String, Option<String>> {
        self.remote
            .iter()
            .filter(|(link, entry)| {
                matches!(entry.name, RemoteNameState::Valid(_)) && !self.is_excluded(link)
            })
            .map(|(link, entry)| {
                (
                    self.remote_path(link),
                    match &entry.content {
                        RemoteContent::File { content, .. } => Some(content.clone()),
                        RemoteContent::Folder(_) => None,
                    },
                )
            })
            .collect()
    }

    // --- observation and planning ----------------------------------------------------------

    pub fn synced_tree(&self) -> SyncedTree {
        SyncedTree::new(self.synced.values().cloned().collect()).unwrap()
    }

    /// The entries in preorder, with the path of each (`None` past an unreadable folder).
    pub fn observation(&self) -> (LocalObservation, Vec<Vec<String>>) {
        let mut entries = Vec::new();
        let mut paths: Vec<Vec<String>> = Vec::new();
        let mut ids: HashMap<Vec<String>, usize> = HashMap::new();
        for (path, node) in &self.local {
            let parent = if path.len() == 1 {
                None
            } else {
                match ids.get(&path[..path.len() - 1]) {
                    Some(&parent) => Some(parent),
                    None => continue,
                }
            };
            if let Some(parent) = parent
                && matches!(
                    self.local[&paths[parent]].kind,
                    LocalKind::Folder(Completeness::Unknown(_))
                )
            {
                continue;
            }
            let kind = match &node.kind {
                LocalKind::Folder(completeness) => LocalEntryKind::Folder(completeness.clone()),
                LocalKind::File {
                    content,
                    signature,
                    hashed,
                    links,
                } => LocalEntryKind::File(LocalFile {
                    signature: *signature,
                    links: *links,
                    sha1: hashed.then(|| digest(content)),
                }),
                LocalKind::Unsupported(kind) => LocalEntryKind::Unsupported(*kind),
            };
            ids.insert(path.clone(), entries.len());
            paths.push(path.clone());
            entries.push(LocalEntry {
                parent: parent.map(LocalEntryId),
                name: if node.not_utf8 {
                    LocalName::NotUtf8
                } else {
                    LocalName::Valid(name(path.last().unwrap()))
                },
                identity: node.identity,
                kind,
            });
        }
        (LocalObservation::new(entries).unwrap(), paths)
    }

    pub fn remote_observation(&self) -> RemoteObservation {
        let nodes = self
            .remote
            .iter()
            .filter(|(link, _)| !self.hidden.contains(link))
            .map(|(link, entry)| RemoteNode {
                link: LinkId(link.clone().into()),
                parent: LinkId(entry.parent.clone().into()),
                name: match &entry.name {
                    RemoteNameState::Valid(name) | RemoteNameState::Raw(name) => {
                        RemoteName::from_decrypted(name.clone())
                    }
                    RemoteNameState::Undecryptable => RemoteName::Undecryptable,
                },
                kind: match &entry.content {
                    RemoteContent::Folder(completeness) => RemoteKind::Folder(completeness.clone()),
                    RemoteContent::File {
                        content,
                        revision,
                        sha1_known,
                    } => RemoteKind::File(RemoteFile {
                        revision: RevisionId(revision.clone().into()),
                        sha1: sha1_known.then(|| digest(content)),
                    }),
                },
            })
            .collect();
        let gone = self
            .gone
            .iter()
            .map(|(link, gone)| (LinkId(link.clone().into()), *gone))
            .collect();
        RemoteObservation::new(LinkId(ROOT.into()), nodes, gone).unwrap()
    }

    pub fn exclusions(&self) -> Exclusions {
        Exclusions::new(self.excluded.iter().map(|link| LinkId(link.clone().into())))
    }

    pub fn plan(&self) -> Plan {
        let (observation, _) = self.observation();
        reconcile(
            &self.synced_tree(),
            &observation,
            &self.remote_observation(),
            &self.exclusions(),
            &label(),
        )
    }

    /// The plan, as one line per action, against the world as it is before the plan runs.
    pub fn describe(&self, plan: &Plan) -> Vec<String> {
        let (_, paths) = self.observation();
        let mut created: HashMap<ActionId, String> = HashMap::new();
        let folder =
            |reference: &RemoteFolderRef, created: &HashMap<ActionId, String>| match reference {
                RemoteFolderRef::Link(link) => self.remote_path(&link.0),
                RemoteFolderRef::CreatedBy(id) => created[id].clone(),
            };
        let within = |parent: String, name: &NodeName| {
            if parent.is_empty() {
                name.as_str().to_owned()
            } else {
                format!("{parent}/{name}")
            }
        };
        let row_parent =
            |reference: &SyncedParentRef, created: &HashMap<ActionId, String>| match reference {
                SyncedParentRef::Root => String::new(),
                SyncedParentRef::Node(id) => self.synced_path(*id),
                SyncedParentRef::CreatedBy(id) => created[id].clone(),
            };
        let mut lines = Vec::new();
        for planned in &plan.actions {
            let (line, path) = match &planned.action {
                Action::Adopt { record, .. } => {
                    let path = within(
                        row_parent(&record.place.parent, &created),
                        &record.place.name,
                    );
                    (format!("adopt {path}"), Some(path))
                }
                Action::Forget { node } => (format!("forget {}", self.synced_path(*node)), None),
                Action::Upload { source, .. } => {
                    (format!("upload {source}"), Some(source.to_string()))
                }
                Action::UploadRevision { source, .. } => {
                    (format!("upload-revision {source}"), None)
                }
                Action::Download { destination, .. } => (
                    format!("download {destination}"),
                    Some(destination.to_string()),
                ),
                Action::DownloadRevision { destination, .. } => {
                    (format!("download-revision {destination}"), None)
                }
                Action::CreateLocalFolder { destination, .. } => (
                    format!("mkdir-local {destination}"),
                    Some(destination.to_string()),
                ),
                Action::CreateRemoteFolder { source, .. } => {
                    (format!("mkdir-remote {source}"), Some(source.to_string()))
                }
                Action::MoveLocal { from, to, .. } => (format!("move-local {from} -> {to}"), None),
                Action::MoveRemote { link, to, .. } => (
                    format!(
                        "move-remote {} -> {}",
                        self.remote_path(&link.0),
                        within(folder(&to.parent, &created), &to.name)
                    ),
                    None,
                ),
                Action::TrashLocal { path, .. } => (format!("trash-local {path}"), None),
                Action::TrashRemote { link, .. } => {
                    (format!("trash-remote {}", self.remote_path(&link.0)), None)
                }
                Action::RenameLocalToConflictCopy { from, to, .. } => {
                    (format!("conflict-copy {from} -> {to}"), None)
                }
                Action::ReportUnsyncable { subject, reason } => {
                    let what = match subject {
                        Subject::Local(entry) => join(&paths[entry.0]),
                        Subject::Remote(link) => self.remote_path(&link.0),
                        Subject::Synced(id) => self.synced_path(*id),
                    };
                    (format!("report {what}: {reason:?}"), None)
                }
            };
            if let Some(path) = path {
                created.insert(planned.id, path);
            }
            lines.push(line);
        }
        lines
    }

    // --- execution -------------------------------------------------------------------------

    fn local_key(path: &pdrive_engine::LocalPath) -> Vec<String> {
        path.components()
            .iter()
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    fn check_local(&self, key: &[String], expected: &LocalExpectation) {
        let node = self
            .local
            .get(key)
            .unwrap_or_else(|| panic!("expected a local node at {}", join(key)));
        match (expected, &node.kind) {
            (LocalExpectation::Folder(identity), LocalKind::Folder(_)) => {
                assert_eq!(*identity, node.identity, "identity of {}", join(key));
            }
            (LocalExpectation::File(state), LocalKind::File { signature, .. }) => {
                assert_eq!(state.identity, node.identity, "identity of {}", join(key));
                assert_eq!(state.signature, *signature, "signature of {}", join(key));
            }
            _ => panic!("kind of {}", join(key)),
        }
    }

    fn assert_local_parent(&self, key: &[String]) {
        if key.len() > 1 {
            assert!(
                matches!(
                    self.local.get(&key[..key.len() - 1]).map(|node| &node.kind),
                    Some(LocalKind::Folder(_))
                ),
                "no local parent folder for {}",
                join(key)
            );
        }
        assert!(
            !self.local.contains_key(key),
            "{} already exists locally",
            join(key)
        );
    }

    /// A node the mirror does not show yet (created elsewhere, its event not read) holds the
    /// name: Proton refuses the write (2500) and the action fails. The engine could not know;
    /// a holder it could see is an engine bug ([`Self::assert_remote_free`]).
    /// The error names the node (`ConflictLinkID`): the mirror reads it and shows it from now on.
    fn remote_name_held_unseen(&mut self, parent: &str, name: &NodeName) -> bool {
        let holder = self
            .remote
            .iter()
            .find(|(link, entry)| {
                entry.parent == parent
                    && self.hidden.contains(link)
                    && matches!(&entry.name, RemoteNameState::Valid(existing) if existing == name.as_str())
            })
            .map(|(link, _)| link.clone());
        match holder {
            Some(holder) => {
                self.hidden.retain(|link| *link != holder);
                true
            }
            None => false,
        }
    }

    fn assert_remote_free(&self, parent: &str, name: &NodeName) {
        assert!(
            parent == ROOT
                || matches!(
                    self.remote.get(parent).map(|entry| &entry.content),
                    Some(RemoteContent::Folder(_))
                ),
            "remote parent {parent} is not a folder"
        );
        let taken = self.remote.values().any(|entry| {
            entry.parent == parent
                && matches!(&entry.name, RemoteNameState::Valid(existing) if existing == name.as_str())
        });
        assert!(!taken, "{name} is taken under {parent}");
    }

    fn move_local_subtree(&mut self, from: &[String], to: &[String]) {
        let moved: Vec<(Vec<String>, LocalNode)> = self
            .local
            .iter()
            .filter(|(path, _)| path.starts_with(from))
            .map(|(path, node)| (path.clone(), node.clone()))
            .collect();
        for (path, node) in moved {
            self.local.remove(&path);
            let mut destination = to.to_vec();
            destination.extend_from_slice(&path[from.len()..]);
            self.local.insert(destination, node);
        }
    }

    /// Applies every action in order.
    pub fn apply(&mut self, plan: &Plan) {
        self.apply_with(plan, &HashMap::new());
    }

    /// Applies the actions up to `crash`, whose side effect happens but whose `synced` write is
    /// lost (the process dies in between, `DEVELOPER_GUIDE` § Crash recovery); the rest never runs.
    pub fn apply_crashing(&mut self, plan: &Plan, crash: ActionId) {
        self.apply_with(plan, &HashMap::from([(crash, Mishap::Crashes)]));
    }

    /// Applies the plan as the executor does when some actions go wrong: the dependents of an
    /// action that failed (or whose answer was lost) are skipped, the rest goes on. Returns the
    /// actions whose effect happened.
    pub fn apply_with(
        &mut self,
        plan: &Plan,
        mishaps: &HashMap<ActionId, Mishap>,
    ) -> Vec<pdrive_engine::PlannedAction> {
        let mut rows: HashMap<ActionId, u64> = HashMap::new();
        let mut links: HashMap<ActionId, String> = HashMap::new();
        let mut skipped: HashSet<ActionId> = HashSet::new();
        let mut done = Vec::new();
        for planned in &plan.actions {
            if planned
                .depends_on
                .iter()
                .any(|dependency| skipped.contains(dependency))
            {
                skipped.insert(planned.id);
                continue;
            }
            // Written with the intent, before the effect: whatever becomes of the effect.
            self.mark_vacant(&planned.action);
            match mishaps.get(&planned.id) {
                None => {
                    if self.run_one(planned, &mut rows, &mut links) == Effect::Refused {
                        skipped.insert(planned.id);
                        continue;
                    }
                }
                Some(Mishap::Fails) => {
                    skipped.insert(planned.id);
                    continue;
                }
                Some(mishap @ (Mishap::LosesRecord | Mishap::Crashes)) => {
                    let rows_before = self.synced.clone();
                    let effect = self.run_one(planned, &mut rows, &mut links);
                    self.synced = rows_before;
                    // Nothing later may name what this action created: its row was never
                    // written, and the executor only knows of a failure.
                    rows.remove(&planned.id);
                    links.remove(&planned.id);
                    skipped.insert(planned.id);
                    if effect == Effect::Done {
                        done.push(planned.clone());
                    }
                    if *mishap == Mishap::Crashes {
                        return done;
                    }
                    continue;
                }
            }
            done.push(planned.clone());
        }
        done
    }

    /// What the executor writes with the intent of a folder creation (`DEVELOPER_GUIDE` § Crash
    /// recovery): the rows it puts back, marked vacant on that side.
    fn mark_vacant(&mut self, action: &Action) {
        let (vacates, local) = match action {
            Action::CreateLocalFolder { vacates, .. } => (vacates, true),
            Action::CreateRemoteFolder { vacates, .. } => (vacates, false),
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
            | Action::ReportUnsyncable { .. } => return,
        };
        for id in vacates {
            let Some(row) = self.synced.get_mut(&id.0) else {
                continue;
            };
            if local {
                match &mut row.kind {
                    SyncedKind::Folder { local } => *local = LocalFolderBinding::Vacant,
                    SyncedKind::File(file) => file.local = LocalFileBinding::SetAside,
                }
            } else {
                row.remote_binding = RemoteBinding::Vacant;
            }
        }
    }

    fn run_one(
        &mut self,
        planned: &pdrive_engine::PlannedAction,
        rows: &mut HashMap<ActionId, u64>,
        links: &mut HashMap<ActionId, String>,
    ) -> Effect {
        {
            let resolve_folder = |reference: &RemoteFolderRef| match reference {
                RemoteFolderRef::Link(link) => link.0.to_string(),
                RemoteFolderRef::CreatedBy(id) => links[id].clone(),
            };
            let resolve_parent = |reference: &SyncedParentRef| match reference {
                SyncedParentRef::Root => SyncedParent::Root,
                SyncedParentRef::Node(id) => SyncedParent::Node(*id),
                SyncedParentRef::CreatedBy(id) => SyncedParent::Node(SyncedId(rows[id])),
            };
            match &planned.action {
                Action::Adopt { row, record } => {
                    let id = match row {
                        RowRef::New => self.next(),
                        RowRef::Existing(id) => id.0,
                    };
                    let kind = match &record.kind {
                        RecordKind::Folder { local } => SyncedKind::Folder {
                            local: LocalFolderBinding::Bound(*local),
                        },
                        RecordKind::File {
                            local,
                            sha1,
                            revision,
                        } => SyncedKind::File(SyncedFile {
                            local: LocalFileBinding::Bound(*local),
                            sha1: *sha1,
                            revision: revision.clone(),
                        }),
                    };
                    let parent = resolve_parent(&record.place.parent);
                    self.synced.insert(
                        id,
                        SyncedNode {
                            id: SyncedId(id),
                            parent,
                            name: record.place.name.clone(),
                            remote: record.remote.clone(),
                            remote_binding: RemoteBinding::Bound,
                            kind,
                        },
                    );
                    rows.insert(planned.id, id);
                }
                Action::Forget { node } => {
                    self.synced.remove(&node.0).expect("forgotten row exists");
                }
                Action::Upload {
                    row,
                    source,
                    expected,
                    destination,
                    place,
                } => {
                    let key = Self::local_key(source);
                    self.check_local(&key, &LocalExpectation::File(*expected));
                    let LocalKind::File { content, .. } = self.local[&key].kind.clone() else {
                        panic!("not a local file")
                    };
                    let parent = resolve_folder(&destination.parent);
                    if self.remote_name_held_unseen(&parent, &destination.name) {
                        return Effect::Refused;
                    }
                    self.assert_remote_free(&parent, &destination.name);
                    let link = format!("L{}", self.next());
                    let revision = format!("R{}", self.next());
                    self.remote.insert(
                        link.clone(),
                        RemoteEntry {
                            parent,
                            name: RemoteNameState::Valid(destination.name.as_str().to_owned()),
                            content: RemoteContent::File {
                                content: content.clone(),
                                revision: revision.clone(),
                                sha1_known: true,
                            },
                        },
                    );
                    let id = match row {
                        RowRef::New => self.next(),
                        RowRef::Existing(id) => id.0,
                    };
                    let parent = resolve_parent(&place.parent);
                    self.synced.insert(
                        id,
                        SyncedNode {
                            id: SyncedId(id),
                            parent,
                            name: place.name.clone(),
                            remote: LinkId(link.clone().into()),
                            remote_binding: RemoteBinding::Bound,
                            kind: SyncedKind::File(SyncedFile {
                                local: LocalFileBinding::Bound(*expected),
                                sha1: digest(&content),
                                revision: RevisionId(revision.into()),
                            }),
                        },
                    );
                    rows.insert(planned.id, id);
                    links.insert(planned.id, link);
                }
                Action::UploadRevision {
                    node,
                    source,
                    expected,
                    link,
                    expected_revision,
                } => {
                    let key = Self::local_key(source);
                    self.check_local(&key, &LocalExpectation::File(*expected));
                    let LocalKind::File { content, .. } = self.local[&key].kind.clone() else {
                        panic!("not a local file")
                    };
                    let revision = format!("R{}", self.next());
                    let entry = self.remote.get_mut(&*link.0).expect("remote file exists");
                    let RemoteContent::File {
                        revision: current, ..
                    } = &entry.content
                    else {
                        panic!("not a remote file")
                    };
                    assert_eq!(*current, &*expected_revision.0, "revision of {}", link.0);
                    if let RemoteContent::File { content, .. } = &entry.content {
                        self.remote_history.push(content.clone());
                    }
                    entry.content = RemoteContent::File {
                        content: content.clone(),
                        revision: revision.clone(),
                        sha1_known: true,
                    };
                    let row = self.synced.get_mut(&node.0).expect("row exists");
                    row.kind = SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(*expected),
                        sha1: digest(&content),
                        revision: RevisionId(revision.into()),
                    });
                }
                Action::Download {
                    row,
                    link,
                    revision,
                    destination,
                    place,
                } => {
                    let key = Self::local_key(destination);
                    self.assert_local_parent(&key);
                    let RemoteContent::File {
                        content,
                        revision: current,
                        ..
                    } = self.remote[&*link.0].content.clone()
                    else {
                        panic!("not a remote file")
                    };
                    assert_eq!(current, &*revision.0);
                    let identity = self.identity();
                    let signature = self.signature(&content);
                    self.local.insert(
                        key,
                        LocalNode {
                            identity,
                            kind: LocalKind::File {
                                content: content.clone(),
                                signature,
                                hashed: true,
                                links: HardLinks::Single,
                            },
                            not_utf8: false,
                        },
                    );
                    let id = match row {
                        RowRef::New => self.next(),
                        RowRef::Existing(id) => id.0,
                    };
                    let parent = resolve_parent(&place.parent);
                    self.synced.insert(
                        id,
                        SyncedNode {
                            id: SyncedId(id),
                            parent,
                            name: place.name.clone(),
                            remote: link.clone(),
                            remote_binding: RemoteBinding::Bound,
                            kind: SyncedKind::File(SyncedFile {
                                local: LocalFileBinding::Bound(LocalFileState {
                                    identity,
                                    signature,
                                }),
                                sha1: digest(&content),
                                revision: revision.clone(),
                            }),
                        },
                    );
                    rows.insert(planned.id, id);
                }
                Action::DownloadRevision {
                    node,
                    link,
                    revision,
                    destination,
                    expected,
                } => {
                    let key = Self::local_key(destination);
                    self.check_local(&key, &LocalExpectation::File(*expected));
                    let RemoteContent::File {
                        content,
                        revision: current,
                        ..
                    } = self.remote[&*link.0].content.clone()
                    else {
                        panic!("not a remote file")
                    };
                    assert_eq!(current, &*revision.0);
                    let identity = self.identity();
                    let signature = self.signature(&content);
                    self.local.insert(
                        key,
                        LocalNode {
                            identity,
                            kind: LocalKind::File {
                                content: content.clone(),
                                signature,
                                hashed: true,
                                links: HardLinks::Single,
                            },
                            not_utf8: false,
                        },
                    );
                    let row = self.synced.get_mut(&node.0).expect("row exists");
                    row.kind = SyncedKind::File(SyncedFile {
                        local: LocalFileBinding::Bound(LocalFileState {
                            identity,
                            signature,
                        }),
                        sha1: digest(&content),
                        revision: revision.clone(),
                    });
                }
                Action::CreateLocalFolder {
                    row,
                    link,
                    destination,
                    place,
                    vacates: _,
                } => {
                    let key = Self::local_key(destination);
                    self.assert_local_parent(&key);
                    let identity = self.identity();
                    self.local.insert(
                        key,
                        LocalNode {
                            identity,
                            kind: LocalKind::Folder(Completeness::Complete),
                            not_utf8: false,
                        },
                    );
                    let id = match row {
                        RowRef::New => self.next(),
                        RowRef::Existing(id) => id.0,
                    };
                    let parent = resolve_parent(&place.parent);
                    self.synced.insert(
                        id,
                        SyncedNode {
                            id: SyncedId(id),
                            parent,
                            name: place.name.clone(),
                            remote: link.clone(),
                            remote_binding: RemoteBinding::Bound,
                            kind: SyncedKind::Folder {
                                local: LocalFolderBinding::Bound(identity),
                            },
                        },
                    );
                    rows.insert(planned.id, id);
                }
                Action::CreateRemoteFolder {
                    row,
                    source,
                    identity,
                    destination,
                    place,
                    vacates: _,
                } => {
                    let key = Self::local_key(source);
                    self.check_local(&key, &LocalExpectation::Folder(*identity));
                    let parent = resolve_folder(&destination.parent);
                    if self.remote_name_held_unseen(&parent, &destination.name) {
                        return Effect::Refused;
                    }
                    self.assert_remote_free(&parent, &destination.name);
                    let link = format!("L{}", self.next());
                    self.remote.insert(
                        link.clone(),
                        RemoteEntry {
                            parent,
                            name: RemoteNameState::Valid(destination.name.as_str().to_owned()),
                            content: RemoteContent::Folder(Completeness::Complete),
                        },
                    );
                    let id = match row {
                        RowRef::New => self.next(),
                        RowRef::Existing(id) => id.0,
                    };
                    let parent = resolve_parent(&place.parent);
                    self.synced.insert(
                        id,
                        SyncedNode {
                            id: SyncedId(id),
                            parent,
                            name: place.name.clone(),
                            remote: LinkId(link.clone().into()),
                            remote_binding: RemoteBinding::Bound,
                            kind: SyncedKind::Folder {
                                local: LocalFolderBinding::Bound(*identity),
                            },
                        },
                    );
                    rows.insert(planned.id, id);
                    links.insert(planned.id, link);
                }
                Action::MoveLocal {
                    node,
                    from,
                    to,
                    expected,
                    completes,
                } => {
                    let from = Self::local_key(from);
                    let to = Self::local_key(to);
                    self.check_local(&from, expected);
                    self.assert_local_parent(&to);
                    self.move_local_subtree(&from, &to);
                    if let pdrive_engine::Completion::Records(place) = completes {
                        let parent = resolve_parent(&place.parent);
                        let row = self.synced.get_mut(&node.0).expect("row exists");
                        row.parent = parent;
                        row.name = place.name.clone();
                    }
                }
                Action::MoveRemote {
                    node,
                    link,
                    from,
                    to,
                    completes,
                } => {
                    let entry = &self.remote[&*link.0];
                    assert_eq!(
                        entry.parent,
                        resolve_folder(&from.parent),
                        "parent of {}",
                        link.0
                    );
                    assert!(
                        matches!(&entry.name, RemoteNameState::Valid(name) if name == from.name.as_str()),
                        "name of {}",
                        link.0
                    );
                    let parent = resolve_folder(&to.parent);
                    if self.remote_name_held_unseen(&parent, &to.name) {
                        return Effect::Refused;
                    }
                    self.assert_remote_free(&parent, &to.name);
                    // Proton refuses a move under itself; the engine must never ask for one.
                    assert!(
                        !self.remote_subtree(&link.0).contains(&parent),
                        "{} moved under itself",
                        link.0
                    );
                    let entry = self.remote.get_mut(&*link.0).unwrap();
                    entry.parent = parent;
                    entry.name = RemoteNameState::Valid(to.name.as_str().to_owned());
                    if let pdrive_engine::Completion::Records(place) = completes {
                        let parent = resolve_parent(&place.parent);
                        let row = self.synced.get_mut(&node.0).expect("row exists");
                        row.parent = parent;
                        row.name = place.name.clone();
                    }
                }
                Action::TrashLocal {
                    path,
                    expected,
                    forgets,
                    ..
                } => {
                    let key = Self::local_key(path);
                    self.check_local(&key, expected);
                    let trashed: Vec<Vec<String>> = self
                        .local
                        .keys()
                        .filter(|candidate| candidate.starts_with(&key))
                        .cloned()
                        .collect();
                    for trashed in trashed {
                        let node = self.local.remove(&trashed).unwrap();
                        let content = match node.kind {
                            LocalKind::File { content, .. } => Some(content),
                            LocalKind::Folder(_) | LocalKind::Unsupported(_) => None,
                        };
                        self.local_trash.push((join(&trashed), content));
                    }
                    for forget in forgets {
                        self.synced.remove(&forget.0).expect("forgotten row exists");
                    }
                }
                Action::TrashRemote {
                    link,
                    expected,
                    expected_revision,
                    forgets,
                    ..
                } => {
                    let entry = &self.remote[&*link.0];
                    assert_eq!(entry.parent, resolve_folder(&expected.parent));
                    if let (Some(expected_revision), RemoteContent::File { revision, .. }) =
                        (expected_revision, &entry.content)
                    {
                        assert_eq!(*revision, &*expected_revision.0);
                    }
                    for gone in self.remote_subtree(&link.0) {
                        let entry = self.remote.remove(&gone).unwrap();
                        if let RemoteContent::File { content, .. } = entry.content {
                            self.remote_trash.push((gone.clone(), Some(content)));
                        }
                        self.gone.insert(gone, RemoteGone::Trashed);
                    }
                    for forget in forgets {
                        self.synced.remove(&forget.0).expect("forgotten row exists");
                    }
                }
                Action::RenameLocalToConflictCopy {
                    from,
                    to,
                    expected,
                    sets_aside,
                } => {
                    let from = Self::local_key(from);
                    let to = Self::local_key(to);
                    self.check_local(&from, expected);
                    self.assert_local_parent(&to);
                    self.move_local_subtree(&from, &to);
                    if let Some(node) = sets_aside
                        && let SyncedKind::File(file) =
                            &mut self.synced.get_mut(&node.0).expect("row exists").kind
                    {
                        file.local = LocalFileBinding::SetAside;
                    }
                }
                Action::ReportUnsyncable { .. } => {}
            }
        }
        Effect::Done
    }

    /// Plans and applies until a plan has nothing left to do; returns the number of cycles
    /// that did something.
    pub fn sync(&mut self) -> usize {
        for cycle in 0..10 {
            let plan = self.plan();
            let guarded = hold_deletions(
                plan,
                RemoteMode::Steady,
                DeletionAllowance::Confirmed,
                MASS_DELETION_LIMIT,
            );
            let plan = guarded.plan;
            self.reports = self
                .describe(&plan)
                .into_iter()
                .filter(|line| line.starts_with("report "))
                .collect();
            for report in &self.reports {
                assert!(
                    !report.ends_with("Stalled") && !report.ends_with("NoConflictName"),
                    "the engine gave up: {report}"
                );
            }
            let work = plan
                .actions
                .iter()
                .any(|planned| !matches!(planned.action, Action::ReportUnsyncable { .. }));
            if !work && plan.hash_requests.is_empty() {
                return cycle;
            }
            assert!(
                plan.hash_requests.is_empty(),
                "the harness hashes everything up front"
            );
            self.apply(&plan);
        }
        panic!("no convergence in 10 cycles");
    }

    /// The local tree: path → content (`None` for a folder).
    pub fn local_tree(&self) -> BTreeMap<String, Option<String>> {
        self.local
            .iter()
            .filter(|(_, node)| !matches!(node.kind, LocalKind::Unsupported(_)) && !node.not_utf8)
            .map(|(path, node)| {
                (
                    join(path),
                    match &node.kind {
                        LocalKind::File { content, .. } => Some(content.clone()),
                        LocalKind::Folder(_) | LocalKind::Unsupported(_) => None,
                    },
                )
            })
            .collect()
    }

    pub fn remote_tree(&self) -> BTreeMap<String, Option<String>> {
        self.remote
            .iter()
            .filter(|(_, entry)| matches!(entry.name, RemoteNameState::Valid(_)))
            .map(|(link, entry)| {
                (
                    self.remote_path(link),
                    match &entry.content {
                        RemoteContent::File { content, .. } => Some(content.clone()),
                        RemoteContent::Folder(_) => None,
                    },
                )
            })
            .collect()
    }

    pub fn assert_converged(&self) {
        assert_eq!(
            self.local_tree(),
            self.remote_tree(),
            "both sides must be equal"
        );
    }

    /// Every content that exists anywhere: on either side (frozen nodes included), in either
    /// trash, in the revision history.
    pub fn present_contents(&self) -> Vec<String> {
        let mut present: Vec<String> = self
            .local
            .values()
            .filter_map(|node| match &node.kind {
                LocalKind::File { content, .. } => Some(content.clone()),
                LocalKind::Folder(_) | LocalKind::Unsupported(_) => None,
            })
            .collect();
        present.extend(
            self.remote
                .values()
                .filter_map(|entry| match &entry.content {
                    RemoteContent::File { content, .. } => Some(content.clone()),
                    RemoteContent::Folder(_) => None,
                }),
        );
        present.extend(
            self.local_trash
                .iter()
                .chain(&self.remote_trash)
                .filter_map(|(_, content)| content.clone()),
        );
        present.extend(self.remote_history.iter().cloned());
        present
    }

    /// Like [`Self::assert_nothing_lost`], also counting what sits frozen on either side (a
    /// file under a name Linux cannot hold, an undecryptable node).
    pub fn assert_nothing_lost_anywhere(&self) {
        let present = self.present_contents();
        for content in &self.written {
            assert!(present.contains(content), "content {content:?} was lost");
        }
    }

    /// Every content ever written by a perturbation is somewhere: a file on either side, or in
    /// either trash.
    pub fn assert_nothing_lost(&self) {
        let mut present: Vec<String> = self.local_tree().into_values().flatten().collect();
        present.extend(self.remote_tree().into_values().flatten());
        present.extend(
            self.local_trash
                .iter()
                .filter_map(|(_, content)| content.clone()),
        );
        present.extend(
            self.remote_trash
                .iter()
                .filter_map(|(_, content)| content.clone()),
        );
        present.extend(self.remote_history.iter().cloned());
        for content in &self.written {
            assert!(present.contains(content), "content {content:?} was lost");
        }
    }
}

/// Whether an action's effect happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Done,
    /// The world refused it for a reason the engine could not see (the action fails).
    Refused,
}

/// How one action of a plan goes wrong (`DEVELOPER_GUIDE` § Executing an action safely, § Crash
/// recovery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mishap {
    /// No effect (refused, network down): its dependents are skipped, the rest goes on.
    Fails,
    /// The effect happens but its answer is lost (a timeout after the server did it): its row
    /// is not written, its dependents are skipped, the rest goes on.
    LosesRecord,
    /// The effect happens and the process dies before writing its row: nothing else runs.
    Crashes,
}

/// Sorted, for comparisons that do not depend on order.
pub fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

pub fn lines(expected: &[&str]) -> Vec<String> {
    sorted(expected.iter().map(|line| (*line).to_owned()).collect())
}

pub fn tree(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
    entries
        .iter()
        .map(|(path, content)| ((*path).to_owned(), content.map(str::to_owned)))
        .collect()
}
