//! The remote side of the sync (`docs/DEVELOPER_GUIDE.md § Crates and repository map`): the
//! [`RemoteDrive`] port the orchestrator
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
//!   "stop everything", `Unreachable` "stop the run, offline".
//!
//! What the port reads: the remote side is observed through the volume's event stream and reads
//! by ID ([`crate::sync::remote_mirror`] holds the design), never through a listing whose gaps
//! would read as deletions — a folder's children listing only says what to read again.

pub mod memory;
pub mod proton;

use std::collections::HashMap;
use std::io::{Read, Write};

use pdrive_engine::guards::RemoteRootObservation;
use pdrive_engine::remote_decision::{
    Authenticity, DelaySeconds, Placement, ReadNode, RemoteEvent,
};
use pdrive_engine::{FileSize, LinkId, ModificationTime, NodeName, RevisionId, Sha1Digest};

use crate::state::EventCursor;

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

/// A verified download: nothing is written that did not verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Downloaded {
    /// Of what was written.
    pub sha1: Sha1Digest,
}

/// Whether the server has more events after a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pagination {
    More,
    Last,
}

/// One page of the volume's event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventPage {
    /// The events after the cursor asked from, and the cursor to ask from next (which moves on
    /// even when `events` is empty).
    Events {
        events: Vec<RemoteEvent>,
        next: EventCursor,
        pagination: Pagination,
    },
    /// The cursor is no longer known to the server: everything is to be checked again, from
    /// `latest` on.
    Refresh { latest: EventCursor },
}

#[derive(Debug, thiserror::Error)]
pub enum ObserveRootError {
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum LatestEventError {
    /// The volume's events are no longer accessible (code 2501): nothing is to be done.
    #[error("the events of the Proton Drive volume are no longer accessible")]
    VolumeUnavailable,
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum EventsError {
    /// The server cannot read the cursor (code 2061): as a `Refresh`, from the latest event.
    #[error("Proton does not recognize the event cursor")]
    CursorRefused,
    #[error("the events of the Proton Drive volume are no longer accessible")]
    VolumeUnavailable,
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadNodesError {
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadPlacementsError {
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ListChildrenError {
    /// The folder does not exist, or is not an active folder: its own read by ID says more.
    #[error("the folder is not in Proton Drive any more")]
    NotFound,
    #[error("signed out")]
    SignedOut,
    /// Proton did not answer (the network, a server in trouble): `Offline`, tried again later.
    #[error("{0}")]
    Unreachable(String),
    /// Proton refused, or answered something unexpected: an `Error` until it changes.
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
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
    /// Proton did not answer (the network, a server in trouble): `Offline`, the run stops. A
    /// write may have reached Proton all the same: the next observation says what happened.
    #[error("{0}")]
    Unreachable(String),
    #[error("{0}")]
    Failed(String),
}

/// The remote side of the sync, as the orchestrator reads and acts on it. Every write checks,
/// just before it is sent, that what it acts on is still as the mirror showed it.
pub trait RemoteDrive {
    /// How long a read by ID may lag behind a write the stream already describes: a node an
    /// event marks is not read sooner.
    fn read_delay(&self) -> DelaySeconds;

    /// The synced folder itself, read by ID now: for the root guard.
    fn observe_root(&mut self) -> Result<RemoteRootObservation, ObserveRootError>;

    /// Whether the key chain from the account's own keys down to the synced folder holds, and
    /// the folder can be written in: a break above the folder (the share, an ancestor) is in no
    /// node of the mirror, and would otherwise be said only when a write is refused.
    fn root_authenticity(&self) -> Authenticity;

    /// The latest event of the volume: the cursor to keep **before** anything is listed.
    fn latest_event(&mut self) -> Result<EventCursor, LatestEventError>;

    /// One page of the events after `cursor`.
    fn events_since(&mut self, cursor: &EventCursor) -> Result<EventPage, EventsError>;

    /// Each of `links` as it is now, by ID, decrypted when it is below the synced folder; a node
    /// absent from the answer does not exist (any more) or is no longer visible.
    fn read_nodes(&mut self, links: &[LinkId])
    -> Result<HashMap<LinkId, ReadNode>, ReadNodesError>;

    /// Where each of `links` is now, by ID, nothing decrypted: to place a node among the
    /// ancestors of the synced folder.
    fn read_placements(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, Placement>, ReadPlacementsError>;

    /// The links of every child of `folder` (all or nothing).
    fn list_children(&mut self, folder: &LinkId) -> Result<Vec<LinkId>, ListChildrenError>;

    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError>;

    /// A new file at a free name, `size` bytes read from `source`.
    fn upload(
        &mut self,
        at: &RemotePlace,
        source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError>;

    /// A new revision of `link`, still in the folder `parent`, on top of `expected` (never
    /// forced).
    fn upload_revision(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        expected: &RevisionId,
        source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError>;

    /// `revision` of `link`, which must still be its active one and still in the folder
    /// `parent`, verified, into `destination`.
    fn download(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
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
