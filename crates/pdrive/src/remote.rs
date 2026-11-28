//! The remote side of the sync (ARCHITECTURE § 3): the [`RemoteDrive`] port the orchestrator
//! acts on, [`proton::ProtonDrive`] on Proton Drive (through `pdrive-proton`), and
//! [`memory::MemoryDrive`] for the orchestrator's tests.
//!
//! What the port guarantees, whatever the implementation:
//! - **nothing is ever overwritten nor deleted**: a name is taken only if free, a new revision
//!   only on top of the expected one, a node goes to the trash only if it is still as expected
//!   (place and revision), and the trash is the only way out;
//! - **writes are sent once**: an answer that does not come leaves the outcome unknown
//!   (`Unconfirmed`), and the next observation says what happened;
//! - **errors say what to do**: `Changed` / `NameTaken` / `RevisionChanged` mean "the plan is
//!   stale, replan from a new observation", `Busy` and `Failed` "try again later", `SignedOut`
//!   "stop everything".

pub mod memory;
pub mod proton;

use std::collections::HashMap;
use std::io::{Read, Write};

use pdrive_engine::guards::RemoteRootObservation;
use pdrive_engine::{FileSize, LinkId, ModificationTime, NodeName, RevisionId, Sha1Digest};

use crate::state::{MirrorKind, MirrorName};

/// A node of the synced folder, as a complete listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub link: LinkId,
    /// The synced root's link for a node directly under it.
    pub parent: LinkId,
    pub name: MirrorName,
    /// A folder is `Complete` when its children are in the same listing.
    pub kind: MirrorKind,
}

/// The synced folder, entirely: every active node below the root, nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteListing {
    pub root: RemoteRootObservation,
    pub entries: Vec<RemoteEntry>,
}

/// Whether a node is in its folder for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteState {
    Active,
    Trashed,
    /// A file whose first revision was never committed.
    Draft,
}

/// A node read by ID: where it is now, whether it is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLinkState {
    /// `None` for the root of "My files".
    pub parent: Option<LinkId>,
    pub state: RemoteState,
}

/// A place in the remote tree: a folder and a name in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePlace {
    pub parent: LinkId,
    pub name: NodeName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedFile {
    pub link: LinkId,
    pub revision: RevisionId,
    /// Of what was read and sent.
    pub sha1: Sha1Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedRevision {
    pub revision: RevisionId,
    pub sha1: Sha1Digest,
}

/// A verified download (ARCHITECTURE § 4.5: nothing is written that did not verify).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Downloaded {
    /// Of what was written.
    pub sha1: Sha1Digest,
}

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadStatesError {
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum CreateFolderError {
    /// Something holds the name already (the link, when the server names it).
    #[error("the name is taken")]
    NameTaken { conflict: Option<LinkId> },
    /// The parent is not as listed any more (moved, trashed, not in the last listing).
    #[error("the folder changed since it was listed")]
    Changed,
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error("the name is taken")]
    NameTaken { conflict: Option<LinkId> },
    /// Another client's unfinished upload holds the name: try again later.
    #[error("another client is uploading a file of this name there")]
    Busy,
    #[error("the folder changed since it was listed")]
    Changed,
    /// The local file changed while it was read: nothing was committed.
    #[error("the file changed while it was read")]
    SourceChanged,
    /// The commit was sent and its answer lost: the next listing says whether it happened.
    #[error("{0}")]
    Unconfirmed(String),
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum UploadRevisionError {
    /// Another revision is active than the one this upload replaces: changed elsewhere.
    #[error("the file has another revision than the one synced")]
    RevisionChanged,
    #[error("another client is uploading a new version of this file")]
    Busy,
    #[error("the file changed since it was listed")]
    Changed,
    #[error("the file changed while it was read")]
    SourceChanged,
    #[error("{0}")]
    Unconfirmed(String),
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// Another revision is active, or the file moved or went to the trash.
    #[error("the file changed since it was listed")]
    Changed,
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("the name is taken")]
    NameTaken { conflict: Option<LinkId> },
    #[error("the node or its destination changed since they were listed")]
    Changed,
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    #[error("the node changed since it was listed")]
    Changed,
    #[error("{0}")]
    Unconfirmed(String),
    #[error("signed out")]
    SignedOut,
    #[error("{0}")]
    Failed(String),
}

/// The remote side of the sync, as the orchestrator acts on it. Every write checks, just before
/// it is sent, that what it acts on is still as the last listing showed it.
pub trait RemoteDrive {
    /// The whole synced folder as it is now (and the state of the folder itself, for the root
    /// guard). All or nothing: never a partial listing, whose gaps would read as deletions.
    fn list(&mut self) -> Result<RemoteListing, ListError>;

    /// Where each of `links` is now, by ID; a node absent from the answer no longer exists.
    fn read_states(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, RemoteLinkState>, ReadStatesError>;

    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError>;

    /// A new file at a free name, `size` bytes read from `source`.
    fn upload(
        &mut self,
        at: &RemotePlace,
        source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError>;

    /// A new revision of `link`, on top of `expected` (never forced).
    fn upload_revision(
        &mut self,
        link: &LinkId,
        expected: &RevisionId,
        source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError>;

    /// `revision` of `link`, which must still be its active one, verified, into `destination`.
    fn download(
        &mut self,
        link: &LinkId,
        revision: &RevisionId,
        destination: &mut dyn Write,
    ) -> Result<Downloaded, DownloadError>;

    /// Moves or renames `link`, still at `from`, to the free place `to`.
    fn move_node(
        &mut self,
        link: &LinkId,
        from: &RemotePlace,
        to: &RemotePlace,
    ) -> Result<(), MoveError>;

    /// To Proton's trash, with everything below it; only if still at `expected` (and, for a
    /// file, still at `expected_revision`).
    fn trash(
        &mut self,
        link: &LinkId,
        expected: &RemotePlace,
        expected_revision: Option<&RevisionId>,
    ) -> Result<(), TrashError>;
}
