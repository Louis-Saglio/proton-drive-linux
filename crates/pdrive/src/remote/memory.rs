//! [`RemoteDrive`] in memory, for the orchestrator's tests (ticket 014): a tree of links with
//! the rules of Proton that matter to the sync — names unique among the active children of a
//! folder, a revision only on top of the active one, a trash that keeps what it receives (a
//! trashed folder's children stay active below it, as on Proton), every revision kept. Two hooks
//! stand for what cannot be made to happen on demand: a write that fails
//! ([`MemoryDrive::fail_next_write`]) and a write whose answer is lost after it was done
//! ([`MemoryDrive::lose_next_answer`]).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};

use pdrive_engine::guards::{RemoteRootObservation, RemoteRootStatus};
use pdrive_engine::{
    Completeness, FileSize, LinkId, ModificationTime, RevisionId, Sha1Digest, VolumeId,
};
use sha1::Digest;

use super::{
    CreateFolderError, DownloadError, Downloaded, ListError, MoveError, ReadStatesError,
    RemoteDrive, RemoteEntry, RemoteLinkState, RemoteListing, RemotePlace, RemoteState, TrashError,
    UploadError, UploadRevisionError, UploadedFile, UploadedRevision,
};
use crate::state::{MirrorFile, MirrorKind, MirrorName};

/// The volume the memory drive pretends to be on.
pub const MEMORY_VOLUME: &str = "memory-volume";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryRemoteKind {
    Folder,
    /// Every revision, oldest first: the last one is active.
    File {
        revisions: Vec<(RevisionId, Vec<u8>)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRemoteNode {
    pub parent: LinkId,
    pub name: String,
    pub trashed: bool,
    pub kind: MemoryRemoteKind,
}

/// What a path holds in [`MemoryDrive::tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteContent {
    Folder,
    File(Vec<u8>),
}

/// A write that does not go as asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mishap {
    /// Refused, nothing done.
    Fail,
    /// Done, but the answer is lost.
    LoseAnswer,
}

/// A synced folder of "My files", in memory.
#[derive(Debug, Clone)]
pub struct MemoryDrive {
    root: LinkId,
    nodes: BTreeMap<LinkId, MemoryRemoteNode>,
    next_id: u64,
    mishap: Option<Mishap>,
}

impl Default for MemoryDrive {
    fn default() -> Self {
        Self::new()
    }
}

fn sha1_of(content: &[u8]) -> Sha1Digest {
    Sha1Digest(sha1::Sha1::digest(content).into())
}

impl MemoryDrive {
    /// An empty synced folder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: LinkId("memory-root".to_owned()),
            nodes: BTreeMap::new(),
            next_id: 1,
            mishap: None,
        }
    }

    #[must_use]
    pub fn root(&self) -> &LinkId {
        &self.root
    }

    fn new_link(&mut self) -> LinkId {
        let link = LinkId(format!("memory-link-{}", self.next_id));
        self.next_id += 1;
        link
    }

    fn new_revision(&mut self) -> RevisionId {
        let revision = RevisionId(format!("memory-revision-{}", self.next_id));
        self.next_id += 1;
        revision
    }

    /// Whether `link` is the root or an active folder.
    fn is_active_folder(&self, link: &LinkId) -> bool {
        *link == self.root
            || self
                .nodes
                .get(link)
                .is_some_and(|node| !node.trashed && matches!(node.kind, MemoryRemoteKind::Folder))
    }

    /// The active child of `parent` named `name`.
    fn child(&self, parent: &LinkId, name: &str) -> Option<LinkId> {
        self.nodes
            .iter()
            .find(|(_, node)| !node.trashed && node.parent == *parent && node.name == name)
            .map(|(link, _)| link.clone())
    }

    /// Whether `link` is the root or reachable from it through active folders.
    fn is_in_tree(&self, link: &LinkId) -> bool {
        let mut current = link.clone();
        for _ in 0..=self.nodes.len() {
            if current == self.root {
                return true;
            }
            match self.nodes.get(&current) {
                Some(node) if !node.trashed => current = node.parent.clone(),
                _ => return false,
            }
        }
        false
    }

    /// The link at `path` from the root, through active nodes.
    #[must_use]
    pub fn link_at(&self, path: &[&str]) -> Option<LinkId> {
        path.iter()
            .try_fold(self.root.clone(), |parent, name| self.child(&parent, name))
    }

    fn split<'p>(path: &'p [&'p str]) -> Option<(&'p [&'p str], &'p str)> {
        let (name, parent) = path.split_last()?;
        Some((parent, name))
    }

    fn take_mishap(&mut self) -> Option<Mishap> {
        self.mishap.take()
    }

    // -----------------------------------------------------------------------------------------
    // What another device does, for the tests
    // -----------------------------------------------------------------------------------------

    /// A new folder at `path`; `None` if its parent is missing or the name taken.
    pub fn create_folder_at(&mut self, path: &[&str]) -> Option<LinkId> {
        let (parent, name) = Self::split(path)?;
        let parent = self.link_at(parent)?;
        if !self.is_active_folder(&parent) || self.child(&parent, name).is_some() {
            return None;
        }
        let link = self.new_link();
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent,
                name: (*name).to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::Folder,
            },
        );
        Some(link)
    }

    /// A new file at `path`, or a new revision of the file there.
    pub fn write_file_at(&mut self, path: &[&str], content: &[u8]) -> Option<LinkId> {
        let (parent_path, name) = Self::split(path)?;
        let parent = self.link_at(parent_path)?;
        let revision = self.new_revision();
        if let Some(link) = self.child(&parent, name) {
            let node = self.nodes.get_mut(&link)?;
            let MemoryRemoteKind::File { revisions } = &mut node.kind else {
                return None;
            };
            revisions.push((revision, content.to_vec()));
            return Some(link);
        }
        if !self.is_active_folder(&parent) {
            return None;
        }
        let link = self.new_link();
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent,
                name: (*name).to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::File {
                    revisions: vec![(revision, content.to_vec())],
                },
            },
        );
        Some(link)
    }

    /// Moves or renames what is at `from` to the free place `to`.
    pub fn move_at(&mut self, from: &[&str], to: &[&str]) -> bool {
        let Some(link) = self.link_at(from) else {
            return false;
        };
        let Some((parent_path, name)) = Self::split(to) else {
            return false;
        };
        let Some(parent) = self.link_at(parent_path) else {
            return false;
        };
        if !self.is_active_folder(&parent)
            || self.child(&parent, name).is_some()
            || self.is_below(&parent, &link)
        {
            return false;
        }
        let Some(node) = self.nodes.get_mut(&link) else {
            return false;
        };
        node.parent = parent;
        name.clone_into(&mut node.name);
        true
    }

    /// To the trash.
    pub fn trash_at(&mut self, path: &[&str]) -> bool {
        let Some(node) = self
            .link_at(path)
            .and_then(|link| self.nodes.get_mut(&link))
        else {
            return false;
        };
        node.trashed = true;
        true
    }

    /// Whether `link` is `ancestor` or below it.
    fn is_below(&self, link: &LinkId, ancestor: &LinkId) -> bool {
        let mut current = link.clone();
        for _ in 0..=self.nodes.len() {
            if current == *ancestor {
                return true;
            }
            match self.nodes.get(&current) {
                Some(node) => current = node.parent.clone(),
                None => return false,
            }
        }
        false
    }

    /// The next write is refused, and does nothing.
    pub fn fail_next_write(&mut self) {
        self.mishap = Some(Mishap::Fail);
    }

    /// The next write is done, but its answer is lost.
    pub fn lose_next_answer(&mut self) {
        self.mishap = Some(Mishap::LoseAnswer);
    }

    /// What the synced folder holds, by path, through active nodes.
    #[must_use]
    pub fn tree(&self) -> BTreeMap<Vec<String>, RemoteContent> {
        let mut tree = BTreeMap::new();
        let mut pending: VecDeque<(LinkId, Vec<String>)> =
            VecDeque::from([(self.root.clone(), Vec::new())]);
        while let Some((folder, path)) = pending.pop_front() {
            for (link, node) in &self.nodes {
                if node.trashed || node.parent != folder {
                    continue;
                }
                let mut child = path.clone();
                child.push(node.name.clone());
                match &node.kind {
                    MemoryRemoteKind::Folder => {
                        tree.insert(child.clone(), RemoteContent::Folder);
                        pending.push_back((link.clone(), child));
                    }
                    MemoryRemoteKind::File { revisions } => {
                        let content = revisions.last().map(|(_, content)| content.clone());
                        tree.insert(child, RemoteContent::File(content.unwrap_or_default()));
                    }
                }
            }
        }
        tree
    }

    /// Every content the drive ever held: every revision of every file, trashed or not.
    #[must_use]
    pub fn every_content(&self) -> Vec<Vec<u8>> {
        self.nodes
            .values()
            .filter_map(|node| match &node.kind {
                MemoryRemoteKind::File { revisions } => Some(revisions),
                MemoryRemoteKind::Folder => None,
            })
            .flatten()
            .map(|(_, content)| content.clone())
            .collect()
    }

    #[must_use]
    pub fn nodes(&self) -> &BTreeMap<LinkId, MemoryRemoteNode> {
        &self.nodes
    }

    /// The active file `link`, still at `place` when one is given.
    fn active_file(&self, link: &LinkId) -> Option<(&MemoryRemoteNode, &RevisionId)> {
        let node = self.nodes.get(link).filter(|_| self.is_in_tree(link))?;
        match &node.kind {
            MemoryRemoteKind::File { revisions } => {
                revisions.last().map(|(revision, _)| (node, revision))
            }
            MemoryRemoteKind::Folder => None,
        }
    }

    fn is_at(&self, link: &LinkId, place: &RemotePlace) -> bool {
        self.is_in_tree(link)
            && self
                .nodes
                .get(link)
                .is_some_and(|node| node.parent == place.parent && node.name == place.name.as_str())
    }
}

impl RemoteDrive for MemoryDrive {
    fn list(&mut self) -> Result<RemoteListing, ListError> {
        let entries = self
            .nodes
            .iter()
            .filter(|(link, _)| self.is_in_tree(link))
            .map(|(link, node)| RemoteEntry {
                link: link.clone(),
                parent: node.parent.clone(),
                name: MirrorName::Decrypted(node.name.clone()),
                kind: match &node.kind {
                    MemoryRemoteKind::Folder => MirrorKind::Folder(Completeness::Complete),
                    MemoryRemoteKind::File { revisions } => {
                        let (revision, content) = revisions.last().map_or(
                            (RevisionId(String::new()), &[][..]),
                            |(revision, content)| (revision.clone(), content.as_slice()),
                        );
                        MirrorKind::File(MirrorFile {
                            revision,
                            previous_revision: None,
                            size: u64::try_from(content.len()).ok().map(FileSize),
                            sha1: Some(sha1_of(content)),
                        })
                    }
                },
            })
            .collect();
        Ok(RemoteListing {
            root: RemoteRootObservation {
                volume: VolumeId(MEMORY_VOLUME.to_owned()),
                link: self.root.clone(),
                status: RemoteRootStatus::Active,
            },
            entries,
        })
    }

    fn read_states(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, RemoteLinkState>, ReadStatesError> {
        Ok(links
            .iter()
            .filter_map(|link| {
                let node = self.nodes.get(link)?;
                Some((
                    link.clone(),
                    RemoteLinkState {
                        parent: Some(node.parent.clone()),
                        state: if node.trashed {
                            RemoteState::Trashed
                        } else {
                            RemoteState::Active
                        },
                    },
                ))
            })
            .collect())
    }

    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError> {
        if !self.is_in_tree(&at.parent) || !self.is_active_folder(&at.parent) {
            return Err(CreateFolderError::Changed);
        }
        if let Some(conflict) = self.child(&at.parent, at.name.as_str()) {
            return Err(CreateFolderError::NameTaken {
                conflict: Some(conflict),
            });
        }
        let mishap = self.take_mishap();
        if mishap == Some(Mishap::Fail) {
            return Err(CreateFolderError::Failed("injected failure".to_owned()));
        }
        let link = self.new_link();
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent: at.parent.clone(),
                name: at.name.as_str().to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::Folder,
            },
        );
        match mishap {
            Some(Mishap::LoseAnswer) => Err(CreateFolderError::Failed("answer lost".to_owned())),
            _ => Ok(link),
        }
    }

    fn upload(
        &mut self,
        at: &RemotePlace,
        source: &mut dyn Read,
        size: FileSize,
        _modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError> {
        if !self.is_in_tree(&at.parent) || !self.is_active_folder(&at.parent) {
            return Err(UploadError::Changed);
        }
        if let Some(conflict) = self.child(&at.parent, at.name.as_str()) {
            return Err(UploadError::NameTaken {
                conflict: Some(conflict),
            });
        }
        let mut content = Vec::new();
        source
            .read_to_end(&mut content)
            .map_err(|error| UploadError::Failed(error.to_string()))?;
        if u64::try_from(content.len()).ok() != Some(size.0) {
            return Err(UploadError::SourceChanged);
        }
        let mishap = self.take_mishap();
        if mishap == Some(Mishap::Fail) {
            return Err(UploadError::Failed("injected failure".to_owned()));
        }
        let link = self.new_link();
        let revision = self.new_revision();
        let sha1 = sha1_of(&content);
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent: at.parent.clone(),
                name: at.name.as_str().to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::File {
                    revisions: vec![(revision.clone(), content)],
                },
            },
        );
        match mishap {
            Some(Mishap::LoseAnswer) => Err(UploadError::Unconfirmed("answer lost".to_owned())),
            _ => Ok(UploadedFile {
                link,
                revision,
                sha1,
            }),
        }
    }

    fn upload_revision(
        &mut self,
        link: &LinkId,
        expected: &RevisionId,
        source: &mut dyn Read,
        size: FileSize,
        _modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError> {
        let Some((_, active)) = self.active_file(link) else {
            return Err(UploadRevisionError::Changed);
        };
        if active != expected {
            return Err(UploadRevisionError::RevisionChanged);
        }
        let mut content = Vec::new();
        source
            .read_to_end(&mut content)
            .map_err(|error| UploadRevisionError::Failed(error.to_string()))?;
        if u64::try_from(content.len()).ok() != Some(size.0) {
            return Err(UploadRevisionError::SourceChanged);
        }
        let mishap = self.take_mishap();
        if mishap == Some(Mishap::Fail) {
            return Err(UploadRevisionError::Failed("injected failure".to_owned()));
        }
        let revision = self.new_revision();
        let sha1 = sha1_of(&content);
        if let Some(MemoryRemoteNode {
            kind: MemoryRemoteKind::File { revisions },
            ..
        }) = self.nodes.get_mut(link)
        {
            revisions.push((revision.clone(), content));
        }
        match mishap {
            Some(Mishap::LoseAnswer) => {
                Err(UploadRevisionError::Unconfirmed("answer lost".to_owned()))
            }
            _ => Ok(UploadedRevision { revision, sha1 }),
        }
    }

    fn download(
        &mut self,
        link: &LinkId,
        revision: &RevisionId,
        destination: &mut dyn Write,
    ) -> Result<Downloaded, DownloadError> {
        let Some((node, active)) = self.active_file(link) else {
            return Err(DownloadError::Changed);
        };
        if active != revision {
            return Err(DownloadError::Changed);
        }
        let MemoryRemoteKind::File { revisions } = &node.kind else {
            return Err(DownloadError::Changed);
        };
        let content = revisions
            .last()
            .map(|(_, content)| content.clone())
            .unwrap_or_default();
        if self.take_mishap().is_some() {
            return Err(DownloadError::Failed("injected failure".to_owned()));
        }
        destination
            .write_all(&content)
            .map_err(|error| DownloadError::Failed(error.to_string()))?;
        Ok(Downloaded {
            sha1: sha1_of(&content),
        })
    }

    fn move_node(
        &mut self,
        link: &LinkId,
        from: &RemotePlace,
        to: &RemotePlace,
    ) -> Result<(), MoveError> {
        if !self.is_at(link, from)
            || !self.is_in_tree(&to.parent)
            || !self.is_active_folder(&to.parent)
        {
            return Err(MoveError::Changed);
        }
        if self.is_below(&to.parent, link) {
            return Err(MoveError::Failed(
                "a folder cannot move below itself".to_owned(),
            ));
        }
        if let Some(conflict) = self.child(&to.parent, to.name.as_str()) {
            return Err(MoveError::NameTaken {
                conflict: Some(conflict),
            });
        }
        let mishap = self.take_mishap();
        if mishap == Some(Mishap::Fail) {
            return Err(MoveError::Failed("injected failure".to_owned()));
        }
        if let Some(node) = self.nodes.get_mut(link) {
            node.parent = to.parent.clone();
            to.name.as_str().clone_into(&mut node.name);
        }
        match mishap {
            Some(Mishap::LoseAnswer) => Err(MoveError::Failed("answer lost".to_owned())),
            _ => Ok(()),
        }
    }

    fn trash(
        &mut self,
        link: &LinkId,
        expected: &RemotePlace,
        expected_revision: Option<&RevisionId>,
    ) -> Result<(), TrashError> {
        if !self.is_at(link, expected) {
            return Err(TrashError::Changed);
        }
        let revision = self.active_file(link).map(|(_, revision)| revision);
        if revision != expected_revision {
            return Err(TrashError::Changed);
        }
        let mishap = self.take_mishap();
        if mishap == Some(Mishap::Fail) {
            return Err(TrashError::Failed("injected failure".to_owned()));
        }
        if let Some(node) = self.nodes.get_mut(link) {
            node.trashed = true;
        }
        match mishap {
            Some(Mishap::LoseAnswer) => Err(TrashError::Unconfirmed("answer lost".to_owned())),
            _ => Ok(()),
        }
    }
}
