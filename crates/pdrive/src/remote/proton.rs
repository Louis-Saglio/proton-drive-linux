//! [`RemoteDrive`] on Proton Drive, through `pdrive-proton`'s [`DriveClient`].
//!
//! The client acts on the nodes as it listed them: every write takes the node and its parent
//! folder (with its unlocked key) from the last [`RemoteDrive::list`], and `DriveClient`
//! re-reads them by ID before writing. A node that is not in the last listing (created by an
//! upload earlier in the same plan, for instance) cannot be acted on: `Changed`, and the next
//! cycle lists it.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};

use pdrive_engine::guards::{RemoteRootObservation, RemoteRootStatus};
use pdrive_engine::{
    Completeness, FileSize, LinkId, ModificationTime, RevisionId, Sha1Digest, UnknownReason,
    VolumeId,
};
use pdrive_proton::account::{AccountKeys, ByteCount};
use pdrive_proton::drive::{
    self as proton_drive, AbortCause, BatchOutcome, DriveClient, ListedNode, MyFiles, NewName,
    NodeKind, NodeState, Resolved, UnlockedFolder, list_folder, read_link_states,
};
use pdrive_proton::ids;
use pdrive_proton::session::AuthenticatedClient;

use super::{
    CreateFolderError, DownloadError, Downloaded, ListError, MoveError, ReadStatesError,
    RemoteDrive, RemoteEntry, RemoteLinkState, RemoteListing, RemotePlace, RemoteState, TrashError,
    UploadError, UploadRevisionError, UploadedFile, UploadedRevision,
};
use crate::state::{MirrorFile, MirrorKind, MirrorName};

/// The synced folder of "My files", on Proton.
pub struct ProtonDrive<'a> {
    client: &'a AuthenticatedClient,
    account: &'a AccountKeys,
    my_files: &'a MyFiles,
    drive: DriveClient<'a>,
    /// The synced folder, as `pdrive sync` resolved it from the path recorded at init.
    root: Resolved<'a>,
    /// Every node of the last listing, folders with their unlocked key.
    listed: HashMap<ids::LinkId, ListedNode>,
}

fn engine_link(link: &ids::LinkId) -> LinkId {
    LinkId(link.as_str().to_owned())
}

fn proton_link(link: &LinkId) -> Option<ids::LinkId> {
    ids::LinkId::new(link.0.clone()).ok()
}

fn proton_revision(revision: &RevisionId) -> Option<ids::RevisionId> {
    ids::RevisionId::new(revision.0.clone()).ok()
}

fn engine_revision(revision: &ids::RevisionId) -> RevisionId {
    RevisionId(revision.as_str().to_owned())
}

fn engine_sha1(sha1: proton_drive::Sha1Digest) -> Sha1Digest {
    Sha1Digest(*sha1.bytes())
}

fn proton_time(modified: ModificationTime) -> Option<proton_drive::ModificationTime> {
    proton_drive::ModificationTime::from_unix(modified.seconds(), modified.nanoseconds())
}

/// Whether the local file stopped matching what was announced while it was read.
fn source_changed(cause: &AbortCause) -> bool {
    matches!(cause, AbortCause::SizeChanged { .. } | AbortCause::Read(_))
}

impl<'a> ProtonDrive<'a> {
    #[must_use]
    pub fn new(
        client: &'a AuthenticatedClient,
        account: &'a AccountKeys,
        my_files: &'a MyFiles,
        drive: DriveClient<'a>,
        root: Resolved<'a>,
    ) -> Self {
        Self {
            client,
            account,
            my_files,
            drive,
            root,
            listed: HashMap::new(),
        }
    }

    fn root_link(&self) -> &ids::LinkId {
        &self.root.node().link_id
    }

    /// A folder of the last listing (or the synced root), ready to be written in.
    fn folder(&self, link: &LinkId) -> Option<&UnlockedFolder> {
        if link.0 == self.root_link().as_str() {
            return self.root.folder();
        }
        self.listed
            .get(&proton_link(link)?)
            .and_then(ListedNode::folder)
    }

    fn node(&self, link: &LinkId) -> Option<&ListedNode> {
        self.listed.get(&proton_link(link)?)
    }

    /// Whether the node of the last listing is still where the plan expects it.
    fn is_at(listed: &ListedNode, place: &RemotePlace) -> bool {
        let node = listed.node();
        node.parent.as_ref().map(engine_link).as_ref() == Some(&place.parent)
            && node
                .name
                .as_ref()
                .is_ok_and(|name| name.as_str() == place.name.as_str())
    }

    fn new_name(place: &RemotePlace) -> Result<NewName, String> {
        NewName::new(place.name.as_str().to_owned()).map_err(|error| error.to_string())
    }
}

impl RemoteDrive for ProtonDrive<'_> {
    fn list(&mut self) -> Result<RemoteListing, ListError> {
        let failed = |client: &AuthenticatedClient, message: String| {
            if client.is_signed_out() {
                ListError::SignedOut
            } else {
                ListError::Failed(message)
            }
        };
        let root_link = self.root_link().clone();
        let root_state =
            read_link_states(self.client, self.my_files, std::slice::from_ref(&root_link))
                .map_err(|error| {
                    failed(
                        self.client,
                        format!("cannot read the synced folder: {error}"),
                    )
                })?;
        let status = match root_state.get(&root_link).map(|state| state.state) {
            Some(NodeState::Active) => RemoteRootStatus::Active,
            Some(NodeState::Trashed) => RemoteRootStatus::Trashed,
            Some(NodeState::Draft) | None => RemoteRootStatus::Missing,
        };
        let root = RemoteRootObservation {
            volume: VolumeId(self.my_files.volume().as_str().to_owned()),
            link: engine_link(&root_link),
            status,
        };
        self.listed.clear();
        let mut entries = Vec::new();
        if status != RemoteRootStatus::Active {
            return Ok(RemoteListing { root, entries });
        }
        let mut pending: VecDeque<ids::LinkId> = VecDeque::from([root_link.clone()]);
        while let Some(folder_link) = pending.pop_front() {
            let children = {
                let folder = if folder_link == root_link {
                    self.root.folder()
                } else {
                    self.listed.get(&folder_link).and_then(ListedNode::folder)
                };
                let Some(folder) = folder else {
                    continue;
                };
                list_folder(self.client, self.account, self.my_files, folder).map_err(|error| {
                    failed(
                        self.client,
                        format!("cannot list the remote folder: {error}"),
                    )
                })?
            };
            for child in children {
                let node = child.node();
                // Trashed children are not in the folder for the user; a draft has no content
                // yet (an upload in progress, ours or another client's).
                if node.state != NodeState::Active {
                    continue;
                }
                let name = match (&node.name, &node.node_key) {
                    (Ok(name), Ok(())) => MirrorName::Decrypted(name.as_str().to_owned()),
                    _ => MirrorName::Undecryptable,
                };
                let kind = match node.kind {
                    NodeKind::Folder if child.folder().is_some() => {
                        pending.push_back(node.link_id.clone());
                        MirrorKind::Folder(Completeness::Complete)
                    }
                    NodeKind::Folder => MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                        "its key cannot be unlocked".to_owned(),
                    ))),
                    NodeKind::File => {
                        let Some(revision) = &node.revision else {
                            continue;
                        };
                        let attributes = node.attributes.as_ref().ok();
                        MirrorKind::File(MirrorFile {
                            revision: engine_revision(revision),
                            previous_revision: None,
                            size: attributes
                                .and_then(|attributes| attributes.size)
                                .map(|size| FileSize(size.get())),
                            sha1: attributes
                                .and_then(|attributes| attributes.sha1)
                                .map(engine_sha1),
                        })
                    }
                };
                entries.push(RemoteEntry {
                    link: engine_link(&node.link_id),
                    parent: engine_link(&folder_link),
                    name,
                    kind,
                });
                self.listed.insert(node.link_id.clone(), child);
            }
        }
        Ok(RemoteListing { root, entries })
    }

    fn read_states(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, RemoteLinkState>, ReadStatesError> {
        // A stored link is always valid (the database checks it); skip one that is not.
        let asked: Vec<ids::LinkId> = links.iter().filter_map(proton_link).collect();
        let states = read_link_states(self.client, self.my_files, &asked).map_err(|error| {
            if self.client.is_signed_out() {
                ReadStatesError::SignedOut
            } else {
                ReadStatesError::Failed(format!("cannot read nodes by ID: {error}"))
            }
        })?;
        Ok(states
            .into_iter()
            .map(|(link, state)| {
                (
                    engine_link(&link),
                    RemoteLinkState {
                        parent: state.parent.as_ref().map(engine_link),
                        state: match state.state {
                            NodeState::Active => RemoteState::Active,
                            NodeState::Trashed => RemoteState::Trashed,
                            NodeState::Draft => RemoteState::Draft,
                        },
                    },
                )
            })
            .collect())
    }

    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError> {
        let name = Self::new_name(at).map_err(CreateFolderError::Failed)?;
        let Some(parent) = self.folder(&at.parent) else {
            return Err(CreateFolderError::Changed);
        };
        match self.drive.create_folder(parent, &name) {
            Ok(created) => {
                let link = created.node().link_id.clone();
                self.listed.insert(link.clone(), created);
                Ok(engine_link(&link))
            }
            Err(_) if self.client.is_signed_out() => Err(CreateFolderError::SignedOut),
            Err(proton_drive::CreateFolderError::AlreadyExists { conflict }) => {
                Err(CreateFolderError::NameTaken {
                    conflict: conflict.as_ref().map(engine_link),
                })
            }
            Err(proton_drive::CreateFolderError::ParentNotFound) => Err(CreateFolderError::Changed),
            Err(error) => Err(CreateFolderError::Failed(error.to_string())),
        }
    }

    fn upload(
        &mut self,
        at: &RemotePlace,
        mut source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError> {
        let name = Self::new_name(at).map_err(UploadError::Failed)?;
        let Some(parent) = self.folder(&at.parent) else {
            return Err(UploadError::Changed);
        };
        match self.drive.upload_new(
            parent,
            &name,
            &mut source,
            ByteCount::new(size.0),
            proton_time(modified),
        ) {
            Ok(uploaded) => Ok(UploadedFile {
                link: engine_link(&uploaded.link_id),
                revision: engine_revision(&uploaded.revision_id),
                sha1: engine_sha1(uploaded.sha1),
            }),
            Err(_) if self.client.is_signed_out() => Err(UploadError::SignedOut),
            Err(proton_drive::UploadError::AlreadyExists { conflict }) => {
                Err(UploadError::NameTaken {
                    conflict: conflict.as_ref().map(engine_link),
                })
            }
            Err(proton_drive::UploadError::DraftByOtherClient { .. }) => Err(UploadError::Busy),
            Err(proton_drive::UploadError::ParentNotFound) => Err(UploadError::Changed),
            Err(proton_drive::UploadError::Aborted { cause, .. }) if source_changed(&cause) => {
                Err(UploadError::SourceChanged)
            }
            Err(error @ proton_drive::UploadError::CommitUnconfirmed { .. }) => {
                Err(UploadError::Unconfirmed(error.to_string()))
            }
            Err(error) => Err(UploadError::Failed(error.to_string())),
        }
    }

    fn upload_revision(
        &mut self,
        link: &LinkId,
        expected: &RevisionId,
        mut source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError> {
        let Some(expected) = proton_revision(expected) else {
            return Err(UploadRevisionError::Failed(
                "the synced revision is not a valid identifier".to_owned(),
            ));
        };
        let Some(listed) = self.node(link) else {
            return Err(UploadRevisionError::Changed);
        };
        let Some(parent) = listed
            .node()
            .parent
            .as_ref()
            .and_then(|parent| self.folder(&engine_link(parent)))
        else {
            return Err(UploadRevisionError::Changed);
        };
        let result = self.drive.upload_revision(
            listed.node(),
            parent,
            &expected,
            &mut source,
            ByteCount::new(size.0),
            proton_time(modified),
        );
        match result {
            Ok(uploaded) => {
                // The listed node now has this revision: a trash later in the plan checks it.
                if let Some(listed) = proton_link(link).and_then(|link| self.listed.get_mut(&link))
                {
                    listed.set_revision(uploaded.revision_id.clone());
                }
                Ok(UploadedRevision {
                    revision: engine_revision(&uploaded.revision_id),
                    sha1: engine_sha1(uploaded.sha1),
                })
            }
            Err(_) if self.client.is_signed_out() => Err(UploadRevisionError::SignedOut),
            Err(proton_drive::UploadRevisionError::RevisionChanged { .. }) => {
                Err(UploadRevisionError::RevisionChanged)
            }
            Err(
                proton_drive::UploadRevisionError::Changed
                | proton_drive::UploadRevisionError::Vanished,
            ) => Err(UploadRevisionError::Changed),
            Err(proton_drive::UploadRevisionError::DraftByOtherClient { .. }) => {
                Err(UploadRevisionError::Busy)
            }
            Err(proton_drive::UploadRevisionError::Aborted { cause, .. })
                if source_changed(&cause) =>
            {
                Err(UploadRevisionError::SourceChanged)
            }
            Err(error @ proton_drive::UploadRevisionError::CommitUnconfirmed { .. }) => {
                Err(UploadRevisionError::Unconfirmed(error.to_string()))
            }
            Err(error) => Err(UploadRevisionError::Failed(error.to_string())),
        }
    }

    fn download(
        &mut self,
        link: &LinkId,
        revision: &RevisionId,
        mut destination: &mut dyn Write,
    ) -> Result<Downloaded, DownloadError> {
        let Some(listed) = self.node(link) else {
            return Err(DownloadError::Changed);
        };
        if listed
            .node()
            .revision
            .as_ref()
            .map(engine_revision)
            .as_ref()
            != Some(revision)
        {
            return Err(DownloadError::Changed);
        }
        let Some(parent) = listed
            .node()
            .parent
            .as_ref()
            .and_then(|parent| self.folder(&engine_link(parent)))
        else {
            return Err(DownloadError::Changed);
        };
        match self.drive.download(listed.node(), parent, &mut destination) {
            Ok(report) => Ok(Downloaded {
                sha1: engine_sha1(report.sha1),
            }),
            Err(_) if self.client.is_signed_out() => Err(DownloadError::SignedOut),
            Err(
                proton_drive::DownloadError::Changed
                | proton_drive::DownloadError::Vanished
                | proton_drive::DownloadError::Draft,
            ) => Err(DownloadError::Changed),
            Err(error) => Err(DownloadError::Failed(error.to_string())),
        }
    }

    fn move_node(
        &mut self,
        link: &LinkId,
        from: &RemotePlace,
        to: &RemotePlace,
    ) -> Result<(), MoveError> {
        let name = Self::new_name(to).map_err(MoveError::Failed)?;
        let Some(listed) = self.node(link) else {
            return Err(MoveError::Changed);
        };
        if !Self::is_at(listed, from) {
            return Err(MoveError::Changed);
        }
        let (Some(source), Some(destination)) =
            (self.folder(&from.parent), self.folder(&to.parent))
        else {
            return Err(MoveError::Changed);
        };
        let moved = if from.parent == to.parent {
            self.drive
                .rename(listed.node(), source, &name)
                .map_err(|error| match error {
                    _ if self.client.is_signed_out() => MoveError::SignedOut,
                    proton_drive::RenameError::AlreadyExists { conflict } => MoveError::NameTaken {
                        conflict: conflict.as_ref().map(engine_link),
                    },
                    proton_drive::RenameError::Vanished
                    | proton_drive::RenameError::Changed
                    | proton_drive::RenameError::OutOfSync
                    | proton_drive::RenameError::NotFound
                    | proton_drive::RenameError::WrongParent => MoveError::Changed,
                    error => MoveError::Failed(error.to_string()),
                })
        } else {
            self.drive
                .move_node(listed.node(), source, destination, &name)
                .map_err(|error| match error {
                    _ if self.client.is_signed_out() => MoveError::SignedOut,
                    proton_drive::MoveNodeError::AlreadyExists { conflict } => {
                        MoveError::NameTaken {
                            conflict: conflict.as_ref().map(engine_link),
                        }
                    }
                    proton_drive::MoveNodeError::Vanished
                    | proton_drive::MoveNodeError::Changed
                    | proton_drive::MoveNodeError::OutOfSync
                    | proton_drive::MoveNodeError::DestinationNotFound
                    | proton_drive::MoveNodeError::WrongParent => MoveError::Changed,
                    error => MoveError::Failed(error.to_string()),
                })
        }?;
        // The node as it is now: a later action of the plan (a parked node moved again, then
        // trashed) acts on its new place.
        let link = moved.node().link_id.clone();
        self.listed.insert(link, moved);
        Ok(())
    }

    fn trash(
        &mut self,
        link: &LinkId,
        expected: &RemotePlace,
        expected_revision: Option<&RevisionId>,
    ) -> Result<(), TrashError> {
        let Some(listed) = self.node(link) else {
            return Err(TrashError::Changed);
        };
        if !Self::is_at(listed, expected)
            || listed
                .node()
                .revision
                .as_ref()
                .map(engine_revision)
                .as_ref()
                != expected_revision
        {
            return Err(TrashError::Changed);
        }
        let outcomes = match self.drive.trash(&[listed.node()]) {
            Ok(outcomes) => outcomes,
            Err(_) if self.client.is_signed_out() => return Err(TrashError::SignedOut),
            Err(error) => return Err(TrashError::Failed(error.to_string())),
        };
        match outcomes.into_iter().next().map(|(_, outcome)| outcome) {
            Some(BatchOutcome::Done) => {
                if let Some(link) = proton_link(link) {
                    self.listed.remove(&link);
                }
                Ok(())
            }
            Some(BatchOutcome::Vanished | BatchOutcome::Changed) => Err(TrashError::Changed),
            Some(BatchOutcome::Refused(failure)) => {
                Err(TrashError::Failed(format!("Proton refused: {failure}")))
            }
            Some(BatchOutcome::Unknown) | None => Err(TrashError::Unconfirmed(
                "no answer for it from Proton".to_owned(),
            )),
        }
    }
}
