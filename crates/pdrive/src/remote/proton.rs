//! [`RemoteDrive`] on Proton Drive, through `pdrive-proton`'s [`DriveClient`].
//!
//! Every write takes the node and its parent folder (with its unlocked key) as pdrive last read
//! them, and `DriveClient` re-reads them by ID before writing. The adapter keeps every node it
//! decrypted; a node a write needs and that was not read in this process is read (and its chain
//! of parents unlocked) on demand.
//!
//! **Only what is below the synced folder is decrypted**: a node read by ID is decrypted with
//! its parent's key when that parent is the synced root or a folder below it; anything else on
//! the volume (the stream gives events for all of it: `docs/protocol/07-events.md § Pitfalls of
//! the service`, I1) is only read in clear —
//! where it is, whether it is active — never its name.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

use pdrive_engine::guards::{RemoteRootObservation, RemoteRootStatus};
use pdrive_engine::remote_decision::{
    Authenticity, DelaySeconds, EventKind, MirrorFile, MirrorKind, MirrorName, Placement,
    PlacementState, ReadNode, ReadState, RemoteEvent,
};
use pdrive_engine::{
    Completeness, FileSize, LinkId, ModificationTime, RevisionId, Sha1Digest, UnknownReason,
    VolumeId,
};
use pdrive_proton::account::{AccountKeys, ByteCount};
use pdrive_proton::api::{ApiCode, FailureKind, SendError, Target};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    self as proton_drive, AbortCause, BatchOutcome, BrokenLink, ChainPart, DraftCleanup,
    DriveClient, KeptReason, KeyChain, ListedNode, MyFiles, NewName, NodeKind, NodeRead, NodeState,
    Resolved, SeenFile, SignedPart, UnlockedFolder, read_link_states,
};
use pdrive_proton::events::{self as proton_events, EventsSinceError};
use pdrive_proton::ids;
use pdrive_proton::session::{AuthenticatedClient, RequestError};

use super::{
    CreateFolderError, DownloadError, Downloaded, EventPage, EventsError, LatestEventError,
    ListChildrenError, MoveError, ObserveRootError, Pagination, ReadNodesError,
    ReadPlacementsError, RemoteDrive, RemotePlace, TrashError, UploadError, UploadRevisionError,
    UploadedFile, UploadedRevision,
};
use crate::local::fs::TornRead;
use crate::state::EventCursor;

/// How long a read by ID may lag behind a write on Proton (`docs/protocol/07-events.md § Pitfalls
/// of the service`, I6: the web client waits 500 ms after its own writes, its search indexer 5 s;
/// 3 s is an estimate between the two, not a measurement). The fake server of the tests has no
/// replicas.
const PROTON_READ_DELAY: DelaySeconds = DelaySeconds(3);

/// Parents read by one batch of the walk up from a folder not yet unlocked.
const UNLOCK_BATCH: usize = 64;

/// Batches of the walk at most: 4096 folders, more than a local path can hold (`PATH_MAX`, 4096
/// bytes, is at most 2048 components). Only a server that kept inventing parents reaches it; a
/// chain that loops is stopped as soon as a folder comes back.
const MAX_UNLOCK_BATCHES: usize = 64;

/// Whether a folder is below the synced root, its key now at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Inside,
    /// Not below the synced root, gone, or not a folder whose key opens.
    Outside,
}

/// What a failed read of nodes by ID says about Proton: anything but a request that failed (an
/// unexpected response, a node that does not decrypt) will not change by asking again.
fn read_links_failure(error: &proton_drive::ReadLinksError) -> FailureKind {
    match error {
        proton_drive::ReadLinksError::Request(request) => request.kind(),
        proton_drive::ReadLinksError::Route(_)
        | proton_drive::ReadLinksError::Unexpected { .. }
        | proton_drive::ReadLinksError::Unrequested { .. } => FailureKind::Refused,
    }
}

fn read_nodes_failure(error: &proton_drive::ReadNodesError) -> FailureKind {
    match error {
        proton_drive::ReadNodesError::Read(read) => read_links_failure(read),
        proton_drive::ReadNodesError::NoServerTime
        | proton_drive::ReadNodesError::State(_)
        | proton_drive::ReadNodesError::Link(_) => FailureKind::Refused,
    }
}

fn link_states_failure(error: &proton_drive::ReadLinkStatesError) -> FailureKind {
    match error {
        proton_drive::ReadLinkStatesError::Read(read) => read_links_failure(read),
        proton_drive::ReadLinkStatesError::Link(_) => FailureKind::Refused,
    }
}

// What a failed write says about Proton: only a request that got no answer is `NoAnswer` (the
// network, a server in trouble), whatever step it was; everything else is refused, and the same
// would happen again.

fn sandbox_failure(error: &proton_drive::CheckSandboxError) -> FailureKind {
    match error {
        proton_drive::CheckSandboxError::Read(read) => read_links_failure(read),
        proton_drive::CheckSandboxError::Refused(_) => FailureKind::Refused,
    }
}

fn create_folder_failure(error: &proton_drive::CreateFolderError) -> FailureKind {
    match error {
        proton_drive::CreateFolderError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::CreateFolderError::Create(proton_drive::CreateFolderInError::Request(
            request,
        )) => request.kind(),
        proton_drive::CreateFolderError::Sandbox(_)
        | proton_drive::CreateFolderError::Create(
            proton_drive::CreateFolderInError::Unauthenticated(_)
            | proton_drive::CreateFolderInError::ParentHashKey(_)
            | proton_drive::CreateFolderInError::NoServerTime
            | proton_drive::CreateFolderInError::NoSigningKey
            | proton_drive::CreateFolderInError::NodeKey(_)
            | proton_drive::CreateFolderInError::Randomness(_)
            | proton_drive::CreateFolderInError::Passphrase(_)
            | proton_drive::CreateFolderInError::Name(_)
            | proton_drive::CreateFolderInError::HashKey(_)
            | proton_drive::CreateFolderInError::Route(_)
            | proton_drive::CreateFolderInError::AlreadyExists { .. }
            | proton_drive::CreateFolderInError::ParentNotFound
            | proton_drive::CreateFolderInError::Unexpected { .. }
            | proton_drive::CreateFolderInError::CreatedButUnreadable { .. },
        ) => FailureKind::Refused,
    }
}

fn abort_failure(cause: &AbortCause) -> FailureKind {
    match cause {
        AbortCause::Verification(request)
        | AbortCause::CommitRefused(request)
        | AbortCause::Block(
            proton_drive::UploadBlockError::Storage { error: request, .. }
            | proton_drive::UploadBlockError::Link(proton_drive::UploadLinkError::BlockRequest {
                error: request,
                ..
            }),
        ) => request.kind(),
        AbortCause::Route(_)
        | AbortCause::Unexpected { .. }
        | AbortCause::VerificationCode
        | AbortCause::ServerContentKeyNotBase64
        | AbortCause::ServerContentKey(_)
        | AbortCause::ContentKeyMismatch
        | AbortCause::Read(_)
        | AbortCause::SizeChanged { .. }
        | AbortCause::Block(
            proton_drive::UploadBlockError::Framing(_)
            | proton_drive::UploadBlockError::Encrypt { .. }
            | proton_drive::UploadBlockError::EncryptSignature { .. }
            | proton_drive::UploadBlockError::BlockVerification { .. }
            | proton_drive::UploadBlockError::Link(
                proton_drive::UploadLinkError::Route(_)
                | proton_drive::UploadLinkError::Unexpected { .. }
                | proton_drive::UploadLinkError::MissingUploadLink { .. }
                | proton_drive::UploadLinkError::BlockUrl { .. }
                | proton_drive::UploadLinkError::StorageToken { .. },
            )
            | proton_drive::UploadBlockError::BlockExpired { .. },
        )
        | AbortCause::Manifest(_)
        | AbortCause::Attributes(_) => FailureKind::Refused,
    }
}

/// An own draft left in place: reading it back or deleting it may have got no answer at all.
/// `Deleted` and `AlreadyGone` never stop an upload, but the type allows them.
fn draft_cleanup_failure(cleanup: &DraftCleanup) -> FailureKind {
    match cleanup {
        DraftCleanup::Kept(
            KeptReason::Request(request) | KeptReason::RevisionUnreadable(request),
        ) => request.kind(),
        DraftCleanup::Kept(KeptReason::Unreadable(read)) => read_links_failure(read),
        DraftCleanup::Deleted
        | DraftCleanup::AlreadyGone
        | DraftCleanup::Kept(
            KeptReason::UnexpectedRevision
            | KeptReason::NotADraft
            | KeptReason::Route(_)
            | KeptReason::Query(_)
            | KeptReason::UnexpectedDeletion
            | KeptReason::Refused(_)
            | KeptReason::NotMentioned
            | KeptReason::NodeNotNamed
            | KeptReason::NameHeldAgain
            | KeptReason::OpenAgain,
        ) => FailureKind::Refused,
    }
}

fn upload_failure(error: &proton_drive::UploadError) -> FailureKind {
    match error {
        proton_drive::UploadError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::UploadError::DraftRefused(request)
        | proton_drive::UploadError::DraftUnknown(request) => request.kind(),
        proton_drive::UploadError::Aborted { cause, .. } => abort_failure(cause),
        proton_drive::UploadError::OwnDraftNotCleared { cleanup } => draft_cleanup_failure(cleanup),
        proton_drive::UploadError::Sandbox(_)
        | proton_drive::UploadError::Unauthenticated(_)
        | proton_drive::UploadError::ParentHashKey(_)
        | proton_drive::UploadError::NoServerTime
        | proton_drive::UploadError::NoSigningKey
        | proton_drive::UploadError::FileKey(_)
        | proton_drive::UploadError::Passphrase(_)
        | proton_drive::UploadError::Name(_)
        | proton_drive::UploadError::ContentKey(_)
        | proton_drive::UploadError::Route(_)
        | proton_drive::UploadError::AlreadyExists { .. }
        | proton_drive::UploadError::DraftByOtherClient { .. }
        | proton_drive::UploadError::ParentNotFound
        | proton_drive::UploadError::UnexpectedDraft { .. }
        | proton_drive::UploadError::CommitUnconfirmed { .. } => FailureKind::Refused,
    }
}

fn upload_revision_failure(error: &proton_drive::UploadRevisionSeenError) -> FailureKind {
    match error {
        proton_drive::UploadRevisionSeenError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::UploadRevisionSeenError::Read(read) => read_links_failure(read),
        proton_drive::UploadRevisionSeenError::DraftRefused { error: request, .. }
        | proton_drive::UploadRevisionSeenError::DraftUnknown(request) => request.kind(),
        proton_drive::UploadRevisionSeenError::Aborted { cause, .. } => abort_failure(cause),
        proton_drive::UploadRevisionSeenError::OwnDraftNotCleared { cleanup } => {
            draft_cleanup_failure(cleanup)
        }
        proton_drive::UploadRevisionSeenError::Sandbox(_)
        | proton_drive::UploadRevisionSeenError::NotAFile
        | proton_drive::UploadRevisionSeenError::WrongParent
        | proton_drive::UploadRevisionSeenError::Vanished
        | proton_drive::UploadRevisionSeenError::Changed
        | proton_drive::UploadRevisionSeenError::RevisionChanged { .. }
        | proton_drive::UploadRevisionSeenError::NoServerTime
        | proton_drive::UploadRevisionSeenError::NoSigningKey
        | proton_drive::UploadRevisionSeenError::Link(_)
        | proton_drive::UploadRevisionSeenError::FileKey(_)
        | proton_drive::UploadRevisionSeenError::Unauthenticated(_)
        | proton_drive::UploadRevisionSeenError::NoContentKey
        | proton_drive::UploadRevisionSeenError::ContentKeyNotBase64
        | proton_drive::UploadRevisionSeenError::ContentKey(_)
        | proton_drive::UploadRevisionSeenError::ContentKeySignature(_)
        | proton_drive::UploadRevisionSeenError::Route(_)
        | proton_drive::UploadRevisionSeenError::DraftByOtherClient { .. }
        | proton_drive::UploadRevisionSeenError::UnexpectedDraft { .. }
        | proton_drive::UploadRevisionSeenError::CommitUnconfirmed { .. } => FailureKind::Refused,
    }
}

fn download_failure(error: &proton_drive::DownloadSeenError) -> FailureKind {
    match error {
        proton_drive::DownloadSeenError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::DownloadSeenError::Read(read) => read_links_failure(read),
        proton_drive::DownloadSeenError::Page(proton_drive::RevisionPageError::Request(
            request,
        ))
        | proton_drive::DownloadSeenError::Storage { error: request, .. } => request.kind(),
        proton_drive::DownloadSeenError::Sandbox(_)
        | proton_drive::DownloadSeenError::NotAFile
        | proton_drive::DownloadSeenError::WrongParent
        | proton_drive::DownloadSeenError::Vanished
        | proton_drive::DownloadSeenError::Changed
        | proton_drive::DownloadSeenError::NoServerTime
        | proton_drive::DownloadSeenError::Link(_)
        | proton_drive::DownloadSeenError::FileKey(_)
        | proton_drive::DownloadSeenError::Unauthenticated(_)
        | proton_drive::DownloadSeenError::NoContentKey
        | proton_drive::DownloadSeenError::ContentKeyNotBase64
        | proton_drive::DownloadSeenError::ContentKey(_)
        | proton_drive::DownloadSeenError::ContentKeySignature(_)
        | proton_drive::DownloadSeenError::Page(
            proton_drive::RevisionPageError::Route(_)
            | proton_drive::RevisionPageError::Query(_)
            | proton_drive::RevisionPageError::Unexpected { .. }
            | proton_drive::RevisionPageError::OtherRevision,
        )
        | proton_drive::DownloadSeenError::Blocks(_)
        | proton_drive::DownloadSeenError::TooManyBlocks
        | proton_drive::DownloadSeenError::ThumbnailHashEncoding
        | proton_drive::DownloadSeenError::Manifest(_)
        | proton_drive::DownloadSeenError::BlockHash { .. }
        | proton_drive::DownloadSeenError::BlockDecryption { .. }
        | proton_drive::DownloadSeenError::BlockExpired { .. }
        | proton_drive::DownloadSeenError::BlockRelisted { .. }
        | proton_drive::DownloadSeenError::Write(_)
        | proton_drive::DownloadSeenError::SizeMismatch { .. }
        | proton_drive::DownloadSeenError::Sha1Mismatch { .. } => FailureKind::Refused,
    }
}

fn rename_failure(error: &proton_drive::RenameError) -> FailureKind {
    match error {
        proton_drive::RenameError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::RenameError::Read(read) => read_links_failure(read),
        proton_drive::RenameError::Request(request) => request.kind(),
        proton_drive::RenameError::Sandbox(_)
        | proton_drive::RenameError::Unauthenticated(_)
        | proton_drive::RenameError::WrongParent
        | proton_drive::RenameError::Root
        | proton_drive::RenameError::ParentHashKey(_)
        | proton_drive::RenameError::Vanished
        | proton_drive::RenameError::Changed
        | proton_drive::RenameError::NoServerTime
        | proton_drive::RenameError::NoSigningKey
        | proton_drive::RenameError::NameSessionKey(_)
        | proton_drive::RenameError::Name(_)
        | proton_drive::RenameError::Route(_)
        | proton_drive::RenameError::AlreadyExists { .. }
        | proton_drive::RenameError::OutOfSync
        | proton_drive::RenameError::NotFound
        | proton_drive::RenameError::RenamedButUnreadable { .. } => FailureKind::Refused,
    }
}

fn move_failure(error: &proton_drive::MoveNodeError) -> FailureKind {
    match error {
        proton_drive::MoveNodeError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::MoveNodeError::Read(read) => read_links_failure(read),
        proton_drive::MoveNodeError::Request(request) => request.kind(),
        proton_drive::MoveNodeError::Sandbox(_)
        | proton_drive::MoveNodeError::Unauthenticated(_)
        | proton_drive::MoveNodeError::DestinationSandbox(_)
        | proton_drive::MoveNodeError::WrongParent
        | proton_drive::MoveNodeError::Root
        | proton_drive::MoveNodeError::IntoItself
        | proton_drive::MoveNodeError::DestinationHashKey(_)
        | proton_drive::MoveNodeError::Vanished
        | proton_drive::MoveNodeError::Changed
        | proton_drive::MoveNodeError::NoServerTime
        | proton_drive::MoveNodeError::NoSigningKey
        | proton_drive::MoveNodeError::NameSessionKey(_)
        | proton_drive::MoveNodeError::PassphraseSessionKey(_)
        | proton_drive::MoveNodeError::PassphraseUndecryptable(_)
        | proton_drive::MoveNodeError::Name(_)
        | proton_drive::MoveNodeError::Passphrase(_)
        | proton_drive::MoveNodeError::Route(_)
        | proton_drive::MoveNodeError::AlreadyExists { .. }
        | proton_drive::MoveNodeError::OutOfSync
        | proton_drive::MoveNodeError::DestinationNotFound
        | proton_drive::MoveNodeError::MovedButUnreadable { .. } => FailureKind::Refused,
    }
}

fn trash_failure(error: &proton_drive::TrashError) -> FailureKind {
    match &error.0 {
        proton_drive::ChangeTrashStateError::Ancestry(ancestry) => sandbox_failure(ancestry),
        proton_drive::ChangeTrashStateError::Read(read) => read_links_failure(read),
        proton_drive::ChangeTrashStateError::Request(request) => request.kind(),
        proton_drive::ChangeTrashStateError::Sandbox(_)
        | proton_drive::ChangeTrashStateError::TooMany(_)
        | proton_drive::ChangeTrashStateError::Duplicate(_)
        | proton_drive::ChangeTrashStateError::WrongState(_)
        | proton_drive::ChangeTrashStateError::Route(_)
        | proton_drive::ChangeTrashStateError::Unexpected { .. } => FailureKind::Refused,
    }
}

/// The synced folder of "My files", on Proton.
pub struct ProtonDrive<'a> {
    client: &'a AuthenticatedClient,
    account: &'a AccountKeys,
    my_files: &'a MyFiles,
    drive: DriveClient<'a>,
    /// The synced folder, as `pdrive sync` resolved it from the path recorded at init.
    root: Resolved<'a>,
    /// The folders decrypted so far (all below the synced folder), with their key: unlocking
    /// one costs a key derivation, and every child needs its parent's. Files are not kept: a
    /// download or a new revision names a file by the mirror's view, and a move or a trash reads
    /// it afresh; keeping every file read would hold kilobytes per node of a tree of 100 000.
    listed: HashMap<ids::LinkId, ListedNode>,
    events_read: EventsRead,
}

/// What this adapter read of the volume's event stream (`pdrive sync --stats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventsRead {
    /// Pages of events received (a `Refresh` answer is not one).
    pub pages: u64,
    /// Events in those pages, wherever on the volume they happened.
    pub events: u64,
    /// `Refresh` answers, and cursors the server refused.
    pub resyncs: u64,
}

fn engine_link(link: &ids::LinkId) -> LinkId {
    LinkId(link.as_str().into())
}

fn proton_link(link: &LinkId) -> Option<ids::LinkId> {
    ids::LinkId::new(link.0.to_string()).ok()
}

#[derive(Debug, thiserror::Error)]
#[error("cannot read nodes by ID: {0}")]
struct ProtonLinksError(#[source] ids::InvalidLinkId);

/// The links to read by ID, all of them: a stored link is always valid (the database checks
/// it), and one that is not cannot be left out, as a node absent from the answer does not exist.
fn proton_links(links: &[LinkId]) -> Result<Vec<ids::LinkId>, ProtonLinksError> {
    links
        .iter()
        .map(|link| ids::LinkId::new(link.0.to_string()).map_err(ProtonLinksError))
        .collect()
}

fn proton_revision(revision: &RevisionId) -> Option<ids::RevisionId> {
    ids::RevisionId::new(revision.0.to_string()).ok()
}

fn engine_revision(revision: &ids::RevisionId) -> RevisionId {
    RevisionId(revision.as_str().into())
}

fn engine_sha1(sha1: proton_drive::Sha1Digest) -> Sha1Digest {
    Sha1Digest(*sha1.bytes())
}

fn proton_time(modified: ModificationTime) -> Option<proton_drive::ModificationTime> {
    proton_drive::ModificationTime::from_unix(modified.seconds(), modified.nanoseconds())
}

/// Whether the local file stopped matching what was announced while it was read: more bytes
/// than its size, or the torn read [`DiskSource`](crate::local::fs::DiskSource) detects. Any
/// other read error (`EIO`…) is a failure of its own, not a change to replan for.
fn source_changed(cause: &AbortCause) -> bool {
    match cause {
        AbortCause::SizeChanged { .. } => true,
        AbortCause::Read(error) => error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<TornRead>),
        AbortCause::Route(_)
        | AbortCause::Verification(_)
        | AbortCause::Unexpected { .. }
        | AbortCause::VerificationCode
        | AbortCause::ServerContentKeyNotBase64
        | AbortCause::ServerContentKey(_)
        | AbortCause::ContentKeyMismatch
        | AbortCause::Block(_)
        | AbortCause::Manifest(_)
        | AbortCause::Attributes(_)
        | AbortCause::CommitRefused(_) => false,
    }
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
            events_read: EventsRead::default(),
        }
    }

    /// What was read of the event stream so far.
    #[must_use]
    pub fn events_read(&self) -> EventsRead {
        self.events_read
    }

    fn root_link(&self) -> &ids::LinkId {
        &self.root.node().link_id
    }

    /// A folder decrypted so far (or the synced root), ready to be written in.
    fn folder(&self, link: &LinkId) -> Option<&UnlockedFolder> {
        self.folder_key(&proton_link(link)?)
    }

    fn folder_key(&self, link: &ids::LinkId) -> Option<&UnlockedFolder> {
        if link == self.root_link() {
            return self.root.folder();
        }
        self.listed.get(link).and_then(ListedNode::folder)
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

    #[expect(
        clippy::expect_used,
        reason = "a NodeName is only built by NodeName::new, which refuses what NewName::new \
                  refuses: an empty name, more than 255 bytes, `.` or `..`, `/` and NUL"
    )]
    fn new_name(place: &RemotePlace) -> NewName {
        NewName::new(place.name.as_str().to_owned()).expect("a NodeName is a valid new name")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot read nodes by ID: {0}")]
struct ReadRawError(#[source] proton_drive::ReadNodesError);

impl ProtonDrive<'_> {
    /// Each of `ids` read by ID, decrypted when its parent's key is at hand.
    fn read_raw(
        &self,
        ids: &[ids::LinkId],
    ) -> Result<HashMap<ids::LinkId, NodeRead>, ReadRawError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        proton_drive::read_nodes(self.client, self.account, self.my_files, ids, &|parent| {
            self.folder_key(parent)
        })
        .map_err(ReadRawError)
    }
}

#[derive(Debug, thiserror::Error)]
enum UnlockError {
    #[error("cannot read nodes by ID: {0}")]
    Placement(#[source] proton_drive::ReadLinkStatesError),
    #[error(transparent)]
    Read(ReadRawError),
}

impl UnlockError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Placement(error) => link_states_failure(error),
            Self::Read(ReadRawError(error)) => read_nodes_failure(error),
        }
    }
}

impl ProtonDrive<'_> {
    /// Makes the key of `folder` available if it is below the synced root: reads its chain of
    /// parents up to a folder already unlocked, then decrypts it downwards. `outside` remembers,
    /// for one read, the folders found not to be below it. The chain is read by batches of
    /// [`UNLOCK_BATCH`] until it ends: cut after one batch, a node deeper than that below the
    /// synced root would read as elsewhere on the volume, at every call.
    fn unlock(
        &mut self,
        folder: &ids::LinkId,
        outside: &mut HashSet<ids::LinkId>,
    ) -> Result<Reach, UnlockError> {
        let mut chain: Vec<ids::LinkId> = Vec::new();
        let mut walked: HashSet<ids::LinkId> = HashSet::new();
        let mut current = folder.clone();
        let mut reached = false;
        'walk: for _ in 0..MAX_UNLOCK_BATCHES {
            for _ in 0..UNLOCK_BATCH {
                if self.folder_key(&current).is_some() {
                    reached = true;
                    break 'walk;
                }
                if outside.contains(&current) || !walked.insert(current.clone()) {
                    break 'walk;
                }
                chain.push(current.clone());
                let placement =
                    read_link_states(self.client, self.my_files, std::slice::from_ref(&current))
                        .map_err(UnlockError::Placement)?;
                match placement
                    .get(&current)
                    .and_then(|state| state.parent.clone())
                {
                    Some(parent) => current = parent,
                    None => break 'walk,
                }
            }
        }
        if !reached {
            outside.extend(chain);
            return Ok(Reach::Outside);
        }
        for link in chain.iter().rev() {
            let mut read = self
                .read_raw(std::slice::from_ref(link))
                .map_err(UnlockError::Read)?;
            match read.remove(link) {
                Some(NodeRead::Decoded(listed)) if listed.folder().is_some() => {
                    self.listed.insert(link.clone(), *listed);
                }
                _ => return Ok(Reach::Outside),
            }
        }
        Ok(Reach::Inside)
    }
}

#[derive(Debug, thiserror::Error)]
enum ReadNodeError {
    #[error(transparent)]
    Read(ReadRawError),
    #[error(transparent)]
    Unlock(UnlockError),
}

impl ReadNodeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Read(ReadRawError(error)) => read_nodes_failure(error),
            Self::Unlock(error) => error.kind(),
        }
    }
}

impl ProtonDrive<'_> {
    /// The node `link` as Proton has it now, decrypted; `None` if it is gone or not below the
    /// synced root, or cannot be decrypted.
    fn read_node(&mut self, link: &LinkId) -> Result<Option<ListedNode>, ReadNodeError> {
        let Some(id) = proton_link(link) else {
            return Ok(None);
        };
        let mut read = self
            .read_raw(std::slice::from_ref(&id))
            .map_err(ReadNodeError::Read)?;
        let parent = match read.remove(&id) {
            Some(NodeRead::Decoded(listed)) => return Ok(Some(*listed)),
            Some(NodeRead::Locked(locked)) => locked.parent,
            None => None,
        };
        let Some(parent) = parent else {
            return Ok(None);
        };
        match self
            .unlock(&parent, &mut HashSet::new())
            .map_err(ReadNodeError::Unlock)?
        {
            Reach::Inside => {}
            Reach::Outside => return Ok(None),
        }
        Ok(
            match self
                .read_raw(std::slice::from_ref(&id))
                .map_err(ReadNodeError::Read)?
                .remove(&id)
            {
                Some(NodeRead::Decoded(listed)) => Some(*listed),
                Some(NodeRead::Locked(_)) | None => None,
            },
        )
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct EnsureFolderError(#[from] UnlockError);

impl ProtonDrive<'_> {
    /// The folder `link` (the synced root or below), unlocked now if it is not yet.
    fn ensure_folder(&mut self, link: &LinkId) -> Result<Reach, EnsureFolderError> {
        let Some(id) = proton_link(link) else {
            return Ok(Reach::Outside);
        };
        Ok(self.unlock(&id, &mut HashSet::new())?)
    }
}

impl RemoteDrive for ProtonDrive<'_> {
    fn read_delay(&self) -> DelaySeconds {
        match self.client.api().base().target() {
            Target::Production => PROTON_READ_DELAY,
            Target::Loopback => DelaySeconds(0),
        }
    }

    fn root_authenticity(&self) -> Authenticity {
        let writable = self.root.folder().map_or(Ok(()), UnlockedFolder::writable);
        match self.root.node().chain.check().and(writable) {
            Ok(()) => Authenticity::Verified,
            Err(link) => Authenticity::Unverified(format!("{link}: {}", refused_writes(&link))),
        }
    }

    fn observe_root(&mut self) -> Result<RemoteRootObservation, ObserveRootError> {
        let root_link = self.root_link().clone();
        let state = read_link_states(self.client, self.my_files, std::slice::from_ref(&root_link))
            .map_err(|error| {
                let message = format!("cannot read the synced folder: {error}");
                match link_states_failure(&error) {
                    _ if self.client.is_signed_out() => ObserveRootError::SignedOut,
                    FailureKind::NoAnswer => ObserveRootError::Unreachable(message),
                    FailureKind::Refused => ObserveRootError::Failed(message),
                }
            })?;
        let status = match state.get(&root_link).map(|state| state.state) {
            Some(NodeState::Active) => RemoteRootStatus::Active,
            Some(NodeState::Trashed) => RemoteRootStatus::Trashed,
            Some(NodeState::Draft) | None => RemoteRootStatus::Missing,
        };
        Ok(RemoteRootObservation {
            volume: VolumeId(self.my_files.volume().as_str().to_owned()),
            link: engine_link(&root_link),
            status,
        })
    }

    fn latest_event(&mut self) -> Result<EventCursor, LatestEventError> {
        match proton_events::latest_event(self.client, self.my_files.volume()) {
            Ok(latest) => Ok(EventCursor(latest.as_str().to_owned())),
            Err(proton_events::LatestEventError::VolumeUnavailable) => {
                Err(LatestEventError::VolumeUnavailable)
            }
            Err(_) if self.client.is_signed_out() => Err(LatestEventError::SignedOut),
            Err(error) => {
                let message = format!("cannot read the latest event of the volume: {error}");
                match error {
                    proton_events::LatestEventError::Request(request)
                        if request.kind() == FailureKind::NoAnswer =>
                    {
                        Err(LatestEventError::Unreachable(message))
                    }
                    proton_events::LatestEventError::VolumeUnavailable
                    | proton_events::LatestEventError::Request(_)
                    | proton_events::LatestEventError::Route(_)
                    | proton_events::LatestEventError::Unexpected { .. } => {
                        Err(LatestEventError::Failed(message))
                    }
                }
            }
        }
    }

    fn events_since(&mut self, cursor: &EventCursor) -> Result<EventPage, EventsError> {
        let Ok(cursor) = ids::EventId::new(cursor.0.clone()) else {
            // A cursor pdrive cannot even send: as a cursor the server refuses.
            return Err(EventsError::CursorRefused);
        };
        let page = match proton_events::events_since(self.client, self.my_files.volume(), &cursor) {
            Ok(page) => page,
            Err(EventsSinceError::CursorRefused) => {
                self.events_read.resyncs += 1;
                return Err(EventsError::CursorRefused);
            }
            Err(EventsSinceError::VolumeUnavailable) => return Err(EventsError::VolumeUnavailable),
            Err(_) if self.client.is_signed_out() => return Err(EventsError::SignedOut),
            Err(error) => {
                let message = format!("cannot read the events of the volume: {error}");
                return Err(match error {
                    EventsSinceError::Request(request)
                        if request.kind() == FailureKind::NoAnswer =>
                    {
                        EventsError::Unreachable(message)
                    }
                    EventsSinceError::CursorRefused
                    | EventsSinceError::VolumeUnavailable
                    | EventsSinceError::Request(_)
                    | EventsSinceError::Route(_)
                    | EventsSinceError::Unexpected { .. } => EventsError::Failed(message),
                });
            }
        };
        Ok(match page {
            proton_events::EventPage::Refresh { latest } => {
                self.events_read.resyncs += 1;
                EventPage::Refresh {
                    latest: EventCursor(latest.as_str().to_owned()),
                }
            }
            proton_events::EventPage::Events {
                events,
                next,
                pagination,
            } => {
                self.events_read.pages += 1;
                self.events_read.events = self
                    .events_read
                    .events
                    .saturating_add(u64::try_from(events.len()).unwrap_or(u64::MAX));
                EventPage::Events {
                    events: events
                        .into_iter()
                        .map(|event| RemoteEvent {
                            kind: match event.kind {
                                proton_events::EventKind::Delete => EventKind::Delete,
                                proton_events::EventKind::Create => EventKind::Create,
                                proton_events::EventKind::Update => EventKind::Update,
                                proton_events::EventKind::UpdateMetadata => {
                                    EventKind::UpdateMetadata
                                }
                                proton_events::EventKind::Unknown(_) => EventKind::Unknown,
                            },
                            link: event.link.as_ref().map(engine_link),
                        })
                        .collect(),
                    next: EventCursor(next.as_str().to_owned()),
                    pagination: match pagination {
                        proton_events::Pagination::More => Pagination::More,
                        proton_events::Pagination::Last => Pagination::Last,
                    },
                }
            }
        })
    }

    fn read_nodes(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, ReadNode>, ReadNodesError> {
        let ids = proton_links(links).map_err(|error| ReadNodesError::Failed(error.to_string()))?;
        let failed = |error: &dyn std::fmt::Display, kind: FailureKind, signed_out: bool| match kind
        {
            _ if signed_out => ReadNodesError::SignedOut,
            FailureKind::NoAnswer => ReadNodesError::Unreachable(error.to_string()),
            FailureKind::Refused => ReadNodesError::Failed(error.to_string()),
        };
        // Read once; the parents of those below the synced root unlocked, those read again;
        // every folder decrypted kept.
        let mut reads = self.read_raw(&ids).map_err(|error| {
            failed(
                &error,
                read_nodes_failure(&error.0),
                self.client.is_signed_out(),
            )
        })?;
        let mut outside: HashSet<ids::LinkId> = HashSet::new();
        let mut again: Vec<ids::LinkId> = Vec::new();
        let locked: Vec<(ids::LinkId, ids::LinkId)> = reads
            .iter()
            .filter_map(|(id, read)| match read {
                NodeRead::Locked(locked) => {
                    locked.parent.clone().map(|parent| (id.clone(), parent))
                }
                NodeRead::Decoded(_) => None,
            })
            .collect();
        for (id, parent) in locked {
            match self.unlock(&parent, &mut outside) {
                Ok(Reach::Inside) => again.push(id),
                Ok(Reach::Outside) => {}
                Err(error) => {
                    return Err(failed(&error, error.kind(), self.client.is_signed_out()));
                }
            }
        }
        reads.extend(self.read_raw(&again).map_err(|error| {
            failed(
                &error,
                read_nodes_failure(&error.0),
                self.client.is_signed_out(),
            )
        })?);
        let mut answer = HashMap::with_capacity(reads.len());
        for (id, read) in reads {
            answer.insert(engine_link(&id), engine_read(&read));
            if let NodeRead::Decoded(listed) = read
                && listed.folder().is_some()
            {
                self.listed.insert(id, *listed);
            }
        }
        Ok(answer)
    }

    fn read_placements(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, Placement>, ReadPlacementsError> {
        let ids =
            proton_links(links).map_err(|error| ReadPlacementsError::Failed(error.to_string()))?;
        let states = read_link_states(self.client, self.my_files, &ids).map_err(|error| {
            let message = format!("cannot read nodes by ID: {error}");
            match link_states_failure(&error) {
                _ if self.client.is_signed_out() => ReadPlacementsError::SignedOut,
                FailureKind::NoAnswer => ReadPlacementsError::Unreachable(message),
                FailureKind::Refused => ReadPlacementsError::Failed(message),
            }
        })?;
        Ok(states
            .into_iter()
            .map(|(link, state)| {
                (
                    engine_link(&link),
                    Placement {
                        parent: state.parent.as_ref().map(engine_link),
                        state: placement_state(state.state),
                    },
                )
            })
            .collect())
    }

    fn list_children(&mut self, folder: &LinkId) -> Result<Vec<LinkId>, ListChildrenError> {
        let Some(folder) = proton_link(folder) else {
            return Err(ListChildrenError::NotFound);
        };
        match proton_drive::list_children(self.client, self.my_files.volume(), &folder) {
            Ok(children) => Ok(children.iter().map(engine_link).collect()),
            Err(proton_drive::ListChildrenError::Request(RequestError::Send(SendError::Api {
                failure,
                ..
            }))) if failure.code == Some(ApiCode::NotExists) => Err(ListChildrenError::NotFound),
            Err(_) if self.client.is_signed_out() => Err(ListChildrenError::SignedOut),
            Err(error) => {
                let message = format!("cannot list the remote folder: {error}");
                match error {
                    proton_drive::ListChildrenError::Request(request)
                        if request.kind() == FailureKind::NoAnswer =>
                    {
                        Err(ListChildrenError::Unreachable(message))
                    }
                    proton_drive::ListChildrenError::Request(_)
                    | proton_drive::ListChildrenError::Route(_)
                    | proton_drive::ListChildrenError::Query(_)
                    | proton_drive::ListChildrenError::Unexpected { .. }
                    | proton_drive::ListChildrenError::PaginationLoop { .. }
                    | proton_drive::ListChildrenError::PaginationWithoutAnchor { .. } => {
                        Err(ListChildrenError::Failed(message))
                    }
                }
            }
        }
    }

    fn create_folder(&mut self, at: &RemotePlace) -> Result<LinkId, CreateFolderError> {
        let name = Self::new_name(at);
        match self.ensure_folder(&at.parent) {
            Ok(Reach::Inside) => {}
            Ok(Reach::Outside) => return Err(CreateFolderError::Changed),
            Err(_) if self.client.is_signed_out() => return Err(CreateFolderError::SignedOut),
            Err(error) => {
                return Err(match error.0.kind() {
                    FailureKind::NoAnswer => CreateFolderError::Unreachable(error.to_string()),
                    FailureKind::Refused => CreateFolderError::Failed(error.to_string()),
                });
            }
        }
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
            Err(proton_drive::CreateFolderError::Create(
                proton_drive::CreateFolderInError::AlreadyExists { conflict },
            )) => Err(CreateFolderError::NameTaken {
                conflict: conflict.as_ref().map(engine_link),
            }),
            Err(proton_drive::CreateFolderError::Create(
                proton_drive::CreateFolderInError::ParentNotFound,
            )) => Err(CreateFolderError::Changed),
            Err(error) => Err(match create_folder_failure(&error) {
                FailureKind::NoAnswer => CreateFolderError::Unreachable(error.to_string()),
                FailureKind::Refused => CreateFolderError::Failed(error.to_string()),
            }),
        }
    }

    fn upload(
        &mut self,
        at: &RemotePlace,
        mut source: &mut dyn Read,
        size: FileSize,
        modified: ModificationTime,
    ) -> Result<UploadedFile, UploadError> {
        let name = Self::new_name(at);
        match self.ensure_folder(&at.parent) {
            Ok(Reach::Inside) => {}
            Ok(Reach::Outside) => return Err(UploadError::Changed),
            Err(_) if self.client.is_signed_out() => return Err(UploadError::SignedOut),
            Err(error) => {
                return Err(match error.0.kind() {
                    FailureKind::NoAnswer => UploadError::Unreachable(error.to_string()),
                    FailureKind::Refused => UploadError::Failed(error.to_string()),
                });
            }
        }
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
            Err(error) => Err(match upload_failure(&error) {
                FailureKind::NoAnswer => UploadError::Unreachable(error.to_string()),
                FailureKind::Refused => UploadError::Failed(error.to_string()),
            }),
        }
    }

    fn upload_revision(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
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
        let (Some(file), Some(parent_id)) = (proton_link(link), proton_link(parent)) else {
            return Err(UploadRevisionError::Changed);
        };
        match self.ensure_folder(parent) {
            Ok(Reach::Inside) => {}
            Ok(Reach::Outside) => return Err(UploadRevisionError::Changed),
            Err(_) if self.client.is_signed_out() => return Err(UploadRevisionError::SignedOut),
            Err(error) => {
                return Err(match error.0.kind() {
                    FailureKind::NoAnswer => UploadRevisionError::Unreachable(error.to_string()),
                    FailureKind::Refused => UploadRevisionError::Failed(error.to_string()),
                });
            }
        }
        let Some(folder) = self.folder(parent) else {
            return Err(UploadRevisionError::Changed);
        };
        let result = self.drive.upload_revision_seen(
            &SeenFile {
                link_id: &file,
                parent: &parent_id,
                revision: &expected,
            },
            folder,
            &mut source,
            ByteCount::new(size.0),
            proton_time(modified),
        );
        match result {
            Ok(uploaded) => Ok(UploadedRevision {
                revision: engine_revision(&uploaded.revision_id),
                sha1: engine_sha1(uploaded.sha1),
            }),
            Err(_) if self.client.is_signed_out() => Err(UploadRevisionError::SignedOut),
            Err(proton_drive::UploadRevisionSeenError::RevisionChanged { .. }) => {
                Err(UploadRevisionError::RevisionChanged)
            }
            Err(
                proton_drive::UploadRevisionSeenError::Changed
                | proton_drive::UploadRevisionSeenError::Vanished,
            ) => Err(UploadRevisionError::Changed),
            Err(proton_drive::UploadRevisionSeenError::DraftByOtherClient { .. }) => {
                Err(UploadRevisionError::Busy)
            }
            Err(proton_drive::UploadRevisionSeenError::Aborted { cause, .. })
                if source_changed(&cause) =>
            {
                Err(UploadRevisionError::SourceChanged)
            }
            Err(error @ proton_drive::UploadRevisionSeenError::CommitUnconfirmed { .. }) => {
                Err(UploadRevisionError::Unconfirmed(error.to_string()))
            }
            Err(error) => Err(match upload_revision_failure(&error) {
                FailureKind::NoAnswer => UploadRevisionError::Unreachable(error.to_string()),
                FailureKind::Refused => UploadRevisionError::Failed(error.to_string()),
            }),
        }
    }

    fn download(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        revision: &RevisionId,
        mut destination: &mut dyn Write,
    ) -> Result<Downloaded, DownloadError> {
        let (Some(file), Some(parent_id), Some(revision)) = (
            proton_link(link),
            proton_link(parent),
            proton_revision(revision),
        ) else {
            return Err(DownloadError::Changed);
        };
        match self.ensure_folder(parent) {
            Ok(Reach::Inside) => {}
            Ok(Reach::Outside) => return Err(DownloadError::Changed),
            Err(_) if self.client.is_signed_out() => return Err(DownloadError::SignedOut),
            Err(error) => {
                return Err(match error.0.kind() {
                    FailureKind::NoAnswer => DownloadError::Unreachable(error.to_string()),
                    FailureKind::Refused => DownloadError::Failed(error.to_string()),
                });
            }
        }
        let Some(folder) = self.folder(parent) else {
            return Err(DownloadError::Changed);
        };
        let seen = SeenFile {
            link_id: &file,
            parent: &parent_id,
            revision: &revision,
        };
        match self.drive.download_seen(&seen, folder, &mut destination) {
            Ok(report) => Ok(Downloaded {
                sha1: engine_sha1(report.sha1),
            }),
            Err(_) if self.client.is_signed_out() => Err(DownloadError::SignedOut),
            Err(
                proton_drive::DownloadSeenError::Changed
                | proton_drive::DownloadSeenError::Vanished,
            ) => Err(DownloadError::Changed),
            Err(error) => Err(match download_failure(&error) {
                FailureKind::NoAnswer => DownloadError::Unreachable(error.to_string()),
                FailureKind::Refused => DownloadError::Failed(error.to_string()),
            }),
        }
    }

    fn move_node(
        &mut self,
        link: &LinkId,
        from: &RemotePlace,
        to: &RemotePlace,
    ) -> Result<(), MoveError> {
        let name = Self::new_name(to);
        let failed = |kind: FailureKind, message: String, signed_out: bool| match kind {
            _ if signed_out => MoveError::SignedOut,
            FailureKind::NoAnswer => MoveError::Unreachable(message),
            FailureKind::Refused => MoveError::Failed(message),
        };
        for folder in [&from.parent, &to.parent] {
            match self.ensure_folder(folder) {
                Ok(Reach::Inside) => {}
                Ok(Reach::Outside) => return Err(MoveError::Changed),
                Err(error) => {
                    return Err(failed(
                        error.0.kind(),
                        error.to_string(),
                        self.client.is_signed_out(),
                    ));
                }
            }
        }
        let listed = match self.read_node(link) {
            Ok(Some(listed)) => listed,
            Ok(None) => return Err(MoveError::Changed),
            Err(error) => {
                return Err(failed(
                    error.kind(),
                    error.to_string(),
                    self.client.is_signed_out(),
                ));
            }
        };
        if !Self::is_at(&listed, from) {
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
                    error @ (proton_drive::RenameError::Sandbox(_)
                    | proton_drive::RenameError::Unauthenticated(_)
                    | proton_drive::RenameError::Ancestry(_)
                    | proton_drive::RenameError::Root
                    | proton_drive::RenameError::ParentHashKey(_)
                    | proton_drive::RenameError::Read(_)
                    | proton_drive::RenameError::NoServerTime
                    | proton_drive::RenameError::NoSigningKey
                    | proton_drive::RenameError::NameSessionKey(_)
                    | proton_drive::RenameError::Name(_)
                    | proton_drive::RenameError::Route(_)
                    | proton_drive::RenameError::Request(_)
                    | proton_drive::RenameError::RenamedButUnreadable { .. }) => {
                        failed(rename_failure(&error), error.to_string(), false)
                    }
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
                    error @ (proton_drive::MoveNodeError::Sandbox(_)
                    | proton_drive::MoveNodeError::Unauthenticated(_)
                    | proton_drive::MoveNodeError::DestinationSandbox(_)
                    | proton_drive::MoveNodeError::Ancestry(_)
                    | proton_drive::MoveNodeError::Root
                    | proton_drive::MoveNodeError::IntoItself
                    | proton_drive::MoveNodeError::DestinationHashKey(_)
                    | proton_drive::MoveNodeError::Read(_)
                    | proton_drive::MoveNodeError::NoServerTime
                    | proton_drive::MoveNodeError::NoSigningKey
                    | proton_drive::MoveNodeError::NameSessionKey(_)
                    | proton_drive::MoveNodeError::PassphraseSessionKey(_)
                    | proton_drive::MoveNodeError::PassphraseUndecryptable(_)
                    | proton_drive::MoveNodeError::Name(_)
                    | proton_drive::MoveNodeError::Passphrase(_)
                    | proton_drive::MoveNodeError::Route(_)
                    | proton_drive::MoveNodeError::Request(_)
                    | proton_drive::MoveNodeError::MovedButUnreadable { .. }) => {
                        failed(move_failure(&error), error.to_string(), false)
                    }
                })
        }?;
        // A folder as it is now, its key kept for what is written in it later.
        if moved.folder().is_some() {
            let link = moved.node().link_id.clone();
            self.listed.insert(link, moved);
        }
        Ok(())
    }

    fn trash(
        &mut self,
        link: &LinkId,
        expected: &RemotePlace,
        expected_revision: Option<&RevisionId>,
    ) -> Result<(), TrashError> {
        let listed = match self.read_node(link) {
            Ok(Some(listed)) => listed,
            Ok(None) => return Err(TrashError::Changed),
            Err(_) if self.client.is_signed_out() => return Err(TrashError::SignedOut),
            Err(error) => {
                return Err(match error.kind() {
                    FailureKind::NoAnswer => TrashError::Unreachable(error.to_string()),
                    FailureKind::Refused => TrashError::Failed(error.to_string()),
                });
            }
        };
        if !Self::is_at(&listed, expected)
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
            Err(error) => {
                return Err(match trash_failure(&error) {
                    FailureKind::NoAnswer => TrashError::Unreachable(error.to_string()),
                    FailureKind::Refused => TrashError::Failed(error.to_string()),
                });
            }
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

fn placement_state(state: NodeState) -> PlacementState {
    match state {
        NodeState::Active => PlacementState::Active,
        NodeState::Trashed => PlacementState::Trashed,
        NodeState::Draft => PlacementState::Draft,
    }
}

/// What a broken link keeps pdrive from writing: a key below which nothing is authenticated, or
/// a folder's hash key, which only names created, renamed or moved directly in the folder use
/// (its subfolders have their own, its files' new revisions none).
fn refused_writes(link: &BrokenLink) -> &'static str {
    match link.part {
        ChainPart::HashKey => "pdrive creates, renames and moves nothing in it",
        ChainPart::Share | ChainPart::NodeKey | ChainPart::Name => {
            "pdrive writes nothing in or under it"
        }
    }
}

/// What `pdrive status` says of the node's signatures: the first broken link of its own key
/// chain or of its hash key (an ancestor's is the ancestor's problem, already said there), or
/// else the first part whose signature does not verify.
fn authenticity(listed: &ListedNode) -> Authenticity {
    let node = listed.node();
    let own = |link: &BrokenLink| link.node.as_ref() == Some(&node.link_id);
    if let KeyChain::Broken(link) = &node.chain
        && own(link)
    {
        return Authenticity::Unverified(format!("{link}: {}", refused_writes(link)));
    }
    if let Some(Err(link)) = listed.folder().map(UnlockedFolder::writable)
        && own(&link)
    {
        return Authenticity::Unverified(format!("{link}: {}", refused_writes(&link)));
    }
    match node.signatures.first_problem() {
        None => Authenticity::Verified,
        Some((part, result)) => {
            let result = match (part, result) {
                (_, VerificationResult::Valid) => "verifies",
                (_, VerificationResult::Invalid) => "does not verify",
                (_, VerificationResult::NotSigned) => "is missing",
                // Below the root, only the folder's own key verifies its hash key.
                (SignedPart::HashKey, VerificationResult::NoKey) => {
                    "is not by the folder's own key"
                }
                (_, VerificationResult::NoKey) => "is by a key that is not the account's",
                (_, VerificationResult::UnexpectedContent) => {
                    "covers data that is not what a Proton client writes there"
                }
            };
            let part = match part {
                SignedPart::NodeKey => "key",
                SignedPart::Name => "name",
                SignedPart::HashKey => "hash key",
                SignedPart::Attributes => "attributes",
            };
            Authenticity::Unverified(format!("the signature of its {part} {result}"))
        }
    }
}

/// What the engine needs of a node read by ID.
fn engine_read(read: &NodeRead) -> ReadNode {
    match read {
        NodeRead::Decoded(listed) => {
            let node = listed.node();
            let parent = node.parent.as_ref().map(engine_link);
            let state = match (node.state, node.kind, &node.revision) {
                (NodeState::Trashed, ..) => ReadState::Trashed,
                (NodeState::Draft, ..) | (NodeState::Active, NodeKind::File, None) => {
                    ReadState::Draft
                }
                (NodeState::Active, kind, revision) => ReadState::Active {
                    authenticity: authenticity(listed),
                    name: match (&node.name, &node.node_key) {
                        (Ok(name), Ok(())) => MirrorName::Decrypted(name.as_str().to_owned()),
                        _ => MirrorName::Undecryptable,
                    },
                    kind: match (kind, revision) {
                        (NodeKind::Folder, _) if listed.folder().is_some() => {
                            MirrorKind::Folder(Completeness::Complete)
                        }
                        (NodeKind::Folder, _) | (NodeKind::File, None) => {
                            MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                                "its key cannot be unlocked".to_owned(),
                            )))
                        }
                        (NodeKind::File, Some(revision)) => {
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
                    },
                },
            };
            ReadNode { parent, state }
        }
        NodeRead::Locked(locked) => ReadNode {
            parent: locked.parent.as_ref().map(engine_link),
            state: match (locked.state, locked.kind, &locked.revision) {
                (NodeState::Trashed, ..) => ReadState::Trashed,
                (NodeState::Draft, ..) | (NodeState::Active, NodeKind::File, None) => {
                    ReadState::Draft
                }
                // Outside the synced folder, nothing is decrypted, so nothing is checked either.
                (NodeState::Active, NodeKind::Folder, _) => ReadState::Active {
                    authenticity: Authenticity::Verified,
                    name: MirrorName::Undecryptable,
                    kind: MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                        "it is not below the synced folder".to_owned(),
                    ))),
                },
                (NodeState::Active, NodeKind::File, Some(revision)) => ReadState::Active {
                    authenticity: Authenticity::Verified,
                    name: MirrorName::Undecryptable,
                    kind: MirrorKind::File(MirrorFile {
                        revision: engine_revision(revision),
                        previous_revision: None,
                        size: None,
                        sha1: None,
                    }),
                },
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's hash key names only what is created, renamed or moved directly in it; a key
    /// below which nothing is authenticated keeps pdrive out of the whole subtree.
    #[test]
    fn a_broken_link_says_what_it_keeps_pdrive_from_writing() {
        let link = |part| BrokenLink {
            node: Some(ids::LinkId::new("a".to_owned()).unwrap()),
            part,
            fault: proton_drive::SignatureFault::AddressKeyNotNodeKey,
        };
        assert_eq!(
            refused_writes(&link(ChainPart::HashKey)),
            "pdrive creates, renames and moves nothing in it"
        );
        for part in [ChainPart::Share, ChainPart::NodeKey, ChainPart::Name] {
            assert_eq!(
                refused_writes(&link(part)),
                "pdrive writes nothing in or under it"
            );
        }
        assert!(
            link(ChainPart::HashKey)
                .to_string()
                .contains("by the account's address key instead of the folder's own key")
        );
    }

    /// Left out, an invalid link would be absent from the answer, which says the node does not
    /// exist: a deletion seen where there is none.
    #[test]
    fn an_invalid_link_fails_the_read_instead_of_being_left_out() {
        let valid = LinkId("bG9uZy1lbm91Z2gtaWQ=".into());
        let invalid = LinkId("not an id/".into());
        let read = proton_links(std::slice::from_ref(&valid)).unwrap();
        assert_eq!(read.iter().map(engine_link).collect::<Vec<_>>(), [valid]);
        let both = [engine_link(&read[0]), invalid];
        assert!(proton_links(&both).is_err());
    }

    /// A new process has no folder key below the synced root but the root's: a node read by ID
    /// is decrypted by walking up its parents. Cut after one batch of them, a node deeper than
    /// that read as one elsewhere on the volume, at every call.
    #[test]
    fn a_node_deeper_than_one_batch_of_parents_is_decrypted() {
        use fake_proton::{DriveBuilder, FakeProton, FakeUser, FileSpec};
        use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
        use pdrive_proton::sandbox::Sandbox;
        use pdrive_proton::session::{
            AccessToken, ClientUid, KeyPassphrase, MemorySessionStore, RefreshToken, Session, Uid,
        };

        const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
        let (user, address_key) =
            FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE)
                .unwrap();
        let mut builder =
            DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
        let mut parent = builder.root();
        for _ in 0..UNLOCK_BATCH + 6 {
            parent = builder.folder(&parent, "d").unwrap();
        }
        let file = builder
            .file(
                &parent,
                "f.txt",
                &FileSpec {
                    size: 3,
                    sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
                    modification_time: "2026-11-20T08:00:00.000Z".to_owned(),
                },
            )
            .unwrap();
        let fake = FakeProton::start(FakeUser {
            drive: Some(builder.build()),
            ..user
        })
        .unwrap();
        let tokens = fake.open_session();
        let session = Session::new(
            Uid::new(tokens.uid.clone()),
            AccessToken::new(tokens.access_token.clone()),
            RefreshToken::new(tokens.refresh_token.clone()),
            KeyPassphrase::new(KEY_PASSPHRASE.to_vec()),
            ClientUid::new("pdrive-test-client".to_owned()).unwrap(),
        );
        let policy = NetworkPolicy {
            requests_per_second: std::num::NonZeroU32::new(1_000_000).unwrap(),
            burst: std::num::NonZeroU32::new(1_000).unwrap(),
            ..NetworkPolicy::PRODUCTION
        };
        let client = AuthenticatedClient::new(
            ApiClient::new(ApiBase::loopback(fake.base_url()).unwrap(), policy),
            Box::new(MemorySessionStore::new(session)),
        )
        .unwrap();
        let info = pdrive_proton::account::fetch_user_info(&client).unwrap();
        let account = pdrive_proton::account::unlock_account_keys(&client, &info.keys).unwrap();
        let my_files = proton_drive::open_my_files(&client, &account).unwrap();
        let mut drive = ProtonDrive::new(
            &client,
            &account,
            &my_files,
            DriveClient::new(&client, &account, &my_files, Sandbox::Unrestricted),
            Resolved::Root(&my_files),
        );

        let file = LinkId(file.into());
        let read = drive.read_nodes(std::slice::from_ref(&file)).unwrap();

        assert!(
            matches!(
                &read[&file].state,
                ReadState::Active {
                    name: MirrorName::Decrypted(name),
                    kind: MirrorKind::File(_),
                    authenticity: Authenticity::Verified,
                } if name == "f.txt"
            ),
            "{:?}",
            read[&file]
        );
    }

    /// A disk that fails to read is not a file that keeps changing: replanned three times, it
    /// would end as "it kept changing" instead of the error it is.
    #[test]
    fn only_a_torn_read_is_a_source_that_changed() {
        use std::io::{Read as _, Write as _};

        let failing = AbortCause::Read(std::io::Error::from_raw_os_error(
            rustix::io::Errno::IO.raw_os_error(),
        ));
        assert!(!source_changed(&failing));
        let unrelated =
            AbortCause::Read(std::io::Error::other("the file changed while it was read"));
        assert!(!source_changed(&unrelated));

        // The torn read as `DiskSource` reports it.
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"version one, the whole of it").unwrap();
        let mut disk = crate::local::fs::DiskFs::open(&root, &scratch.path().join("data")).unwrap();
        let scan =
            crate::local::LocalFs::scan(&disk, &crate::local::scan::HashPolicy::default()).unwrap();
        let entry = scan
            .observation
            .entries()
            .iter()
            .find(|entry| {
                matches!(&entry.name, pdrive_engine::LocalName::Valid(name) if name.as_str() == "a.txt")
            })
            .unwrap();
        let pdrive_engine::LocalEntryKind::File(file) = &entry.kind else {
            panic!("{entry:?}")
        };
        let state = pdrive_engine::LocalFileState {
            identity: entry.identity,
            signature: file.signature,
        };
        let path = pdrive_engine::LocalPath::new(vec![
            pdrive_engine::NodeName::new("a.txt".to_owned()).unwrap(),
        ])
        .unwrap();
        let mut source = crate::local::LocalFs::open_source(&mut disk, &path, &state).unwrap();
        let mut start = [0_u8; 4];
        source.read_exact(&mut start).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("a.txt"))
            .unwrap()
            .write_all(b"VERSION TWO")
            .unwrap();
        let torn = source.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(source_changed(&AbortCause::Read(torn)));
        assert!(source_changed(&AbortCause::SizeChanged {
            declared: ByteCount::new(1),
            read: ByteCount::new(2),
        }));
    }
}
