//! What the remote events make of the mirror (`DEVELOPER_GUIDE` § Change detection, remote),
//! purely.
//!
//! The design (reading, ingestion, bootstrap, guards) and the safety invariants S1–S15 live in
//! the module doc of `crates/pdrive/src/sync/remote_mirror.rs`; protocol facts are in
//! `docs/protocol/07-events.md`. This module holds the decisions, which need no I/O.
//!
//! An event is a hint, not an instruction: "this link is to be read again". What it becomes is
//! decided on the node **read by ID**, never on the event (whose order, duplicates and grouping
//! then do not matter), and never on an absence from a folder's listing. A node leaves the
//! mirror only with a verdict read by ID — in the trash, out of the synced folder, or absent from
//! two reads at least [`ABSENCE_INTERVAL_SECONDS`] apart — and the verdict of a folder reaches
//! its descendants only once each of them was read again (a node moved out of the folder before
//! it went to the trash did not go with it).
//!
//! - the mirror's own types ([`MirrorNode`] and its parts), which the state database stores;
//! - [`ingest`]: a page of events to "to read" marks ([`DirtyReason`]);
//! - [`ancestry`]: whether a node read by ID is inside the synced folder;
//! - [`decide`]: the table of decisions, one marked node at a time;
//! - [`examine`]: what a folder's children listing says to read again;
//! - [`descendants`]: what a verdict on a folder reaches.

use std::collections::{HashMap, HashSet};

use crate::model::{
    Completeness, FileSize, LinkId, RemoteGone, RevisionId, Sha1Digest, UnknownReason,
};

/// A length of time, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DelaySeconds(pub i64);

/// A point in time, in seconds since the Unix epoch (the caller reads the clock).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixSeconds(pub i64);

impl UnixSeconds {
    #[must_use]
    pub fn plus(self, delay: DelaySeconds) -> Self {
        Self(self.0.saturating_add(delay.0))
    }
}

/// How many times the mirror's view was renewed from scratch (bootstrap, `Refresh`): a node not
/// seen in the current generation is to be verified by ID before the mirror is trusted again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(pub u64);

/// A decrypted remote name, kept as the server gave it even when Linux cannot hold it (to
/// report it), or the fact that it could not be decrypted (never treated as absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorName {
    Decrypted(String),
    Undecryptable,
}

/// What the node's own signatures say, checked against the account's own keys only. The node is
/// read either way; what is not verified is reported, and the remote adapter writes nothing
/// under a key whose chain is not authenticated (`DEVELOPER_GUIDE` § Talking to Proton).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authenticity {
    Verified,
    /// The first problem, as shown to the user.
    Unverified(String),
}

/// Whether the node is in the synced folder, or the verdict that says why it is not anymore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorPresence {
    Active,
    /// Below a folder that got a verdict, and not read again since: neither present nor gone
    /// (the engine freezes it) until its own read says.
    Pending,
    /// A gone node stays in the mirror while a `synced` row names it: its verdict is the
    /// engine's proof of a remote deletion (`DEVELOPER_GUIDE` § Pairing and identity).
    Gone(RemoteGone),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorFile {
    pub revision: RevisionId,
    /// The active revision before the current one: a read that gives it back is stale (invariant
    /// S9, `sync/remote_mirror.rs`), never a change.
    pub previous_revision: Option<RevisionId>,
    /// Declared in the revision's extended attributes; unknown without them.
    pub size: Option<FileSize>,
    pub sha1: Option<Sha1Digest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorKind {
    /// Whether the mirror knows every child of the folder.
    Folder(Completeness),
    File(MirrorFile),
}

/// One node of the remote mirror. No path: the parent link is the reference, so that a renamed
/// folder leaves no stale path below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorNode {
    pub link: LinkId,
    /// The synced root's link for a node directly under it.
    pub parent: LinkId,
    pub name: MirrorName,
    pub kind: MirrorKind,
    pub presence: MirrorPresence,
    pub seen_generation: Generation,
    pub authenticity: Authenticity,
}

/// The completeness of a folder the mirror has just learnt of, until its children are listed.
pub const LISTING_PENDING: &str = "its content is still being read from Proton Drive";

/// Seconds at least between the two reads that confirm an absence: the guard before any local
/// deletion rests on a node absent from two reads this far apart.
pub const ABSENCE_INTERVAL_SECONDS: DelaySeconds = DelaySeconds(30);

/// How long a node is read again when what the server says contradicts the event that marked
/// it (announced but absent, still a draft, an older revision, parent not readable): a read that
/// lags behind the write (Proton's replicas, `docs/protocol/07-events.md` § Pitfalls of the
/// service, I6). Then the mark is given up.
pub const PATIENCE_SECONDS: DelaySeconds = DelaySeconds(15 * 60);

/// Deepest chain of parents followed to place a node; beyond, it is not placed (read again).
pub const MAX_DEPTH: usize = 64;

/// Why a node is to be read again. Ordered: two marks of the same node merge into the larger,
/// which keeps what each of them asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DirtyReason {
    /// Its presence is in doubt (absent from its folder's listing, below a folder that got a
    /// verdict, left by an interrupted run, not seen since a `Refresh`).
    Verify,
    /// A `Delete` event.
    Deleted,
    /// Listed in a folder the mirror did not know it in.
    Enumerated,
    /// A `Create` event.
    Created,
    /// An `Update`, `UpdateMetadata`, or unknown event: a folder's own children may have changed
    /// without events of theirs (`docs/protocol/07-events.md` § Subtrees, rule 3).
    Updated,
}

impl DirtyReason {
    /// Whether the node was said to exist: an absence then is a read that lags, retried.
    #[must_use]
    pub fn expects_presence(self) -> bool {
        self >= Self::Enumerated
    }

    /// Whether the mark comes from an event of the stream.
    #[must_use]
    pub fn is_event(self) -> bool {
        matches!(self, Self::Deleted | Self::Created | Self::Updated)
    }
}

/// A node to read again, as the state database keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyLine {
    pub link: LinkId,
    pub reason: DirtyReason,
    /// When it was first marked; [`PATIENCE_SECONDS`] count from here.
    pub first_seen: UnixSeconds,
    /// When to read it next (after a contradictory read: its backoff). A new mark brings it
    /// forward.
    pub not_before: UnixSeconds,
    /// Never read before: what a read may lag behind (an event's read delay, a renewal's). A
    /// new mark never brings it forward.
    pub read_after: UnixSeconds,
    pub attempts: u32,
    /// When a read first did not find it, the node being known: the first of the two reads that
    /// confirm an absence.
    pub absent_since: Option<UnixSeconds>,
}

impl DirtyLine {
    /// When it may be read.
    #[must_use]
    pub fn due_at(&self) -> UnixSeconds {
        self.not_before.max(self.read_after)
    }
}

/// The line of `link` after a new mark: a merge with the line it may already have, so that
/// marking twice is the same as marking once (invariant S6, `sync/remote_mirror.rs`) and a
/// pending absence keeps its first read. The strongest reason wins (the order of
/// [`DirtyReason`]); `first_seen`, which starts the patience, and `absent_since` are kept.
///
/// `read_after` is the earliest the caller allows the read: a read by ID may lag behind the
/// write an event describes (Proton's replicas, `docs/protocol/07-events.md` § Pitfalls of the
/// service, I6), and a stale read identical
/// to the mirror would hide the change for good, so a node an event marks is not read before
/// the read delay is over. That floor only ever rises; the backoff of a line, on the contrary,
/// is cut short by a new mark (it may be news: a folder that appeared, a node that moved), and
/// an event restarts it.
#[must_use]
pub fn mark(
    existing: Option<&DirtyLine>,
    link: &LinkId,
    reason: DirtyReason,
    now: UnixSeconds,
    read_after: UnixSeconds,
) -> DirtyLine {
    // Another link's line says nothing of this one: merging would mark the wrong link.
    match existing.filter(|previous| previous.link == *link) {
        None => DirtyLine {
            link: link.clone(),
            reason,
            first_seen: now,
            not_before: now,
            read_after,
            attempts: 0,
            absent_since: None,
        },
        Some(previous) => DirtyLine {
            reason: previous.reason.max(reason),
            not_before: previous.not_before.min(now),
            read_after: previous.read_after.max(read_after),
            attempts: if reason.is_event() {
                0
            } else {
                previous.attempts
            },
            ..previous.clone()
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Ingestion
// ---------------------------------------------------------------------------------------------

/// The type of a remote event (`docs/protocol/07-events.md` § Event types).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Delete,
    Create,
    Update,
    UpdateMetadata,
    /// A type this version does not know.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEvent {
    pub kind: EventKind,
    /// `None`: the event names no readable link.
    pub link: Option<LinkId>,
}

/// Whether a page holds a change that cannot be attributed to a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribution {
    Complete,
    /// A known type without a link: something changed, nobody knows what. Everything is to be
    /// checked again.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ingestion {
    /// One per link, merged, in the order of their first event.
    pub marks: Vec<(LinkId, DirtyReason)>,
    pub attribution: Attribution,
}

/// The marks a page of events leaves: every named link is to be read again,
/// whatever the type (an unknown type too: reading is always safe); a known type without a link
/// loses the attribution; an unknown type without a link is a future event of no concern.
#[must_use]
pub fn ingest(events: &[RemoteEvent]) -> Ingestion {
    let mut marks: Vec<(LinkId, DirtyReason)> = Vec::new();
    let mut positions: HashMap<LinkId, usize> = HashMap::new();
    let mut attribution = Attribution::Complete;
    for event in events {
        let reason = match event.kind {
            EventKind::Delete => DirtyReason::Deleted,
            EventKind::Create => DirtyReason::Created,
            EventKind::Update | EventKind::UpdateMetadata | EventKind::Unknown => {
                DirtyReason::Updated
            }
        };
        match &event.link {
            Some(link) => {
                if let Some(&position) = positions.get(link) {
                    if let Some((_, merged)) = marks.get_mut(position) {
                        *merged = (*merged).max(reason);
                    }
                } else {
                    positions.insert(link.clone(), marks.len());
                    marks.push((link.clone(), reason));
                }
            }
            None if event.kind == EventKind::Unknown => {}
            None => attribution = Attribution::Lost,
        }
    }
    Ingestion { marks, attribution }
}

// ---------------------------------------------------------------------------------------------
// Reads and ancestry
// ---------------------------------------------------------------------------------------------

/// Whether a node read by ID is in its folder for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementState {
    Active,
    Trashed,
    /// A file whose first revision was never committed.
    Draft,
}

/// Where a node is now, as a read by ID gives it in clear (nothing decrypted): what placing a
/// node needs of its ancestors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// `None` for a root (of "My files", or of a device).
    pub parent: Option<LinkId>,
    pub state: PlacementState,
}

/// What a read by ID says of an active node, decrypted as far as possible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadState {
    Active {
        name: MirrorName,
        kind: MirrorKind,
        authenticity: Authenticity,
    },
    Trashed,
    Draft,
}

/// A node read by ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadNode {
    pub parent: Option<LinkId>,
    pub state: ReadState,
}

impl ReadNode {
    #[must_use]
    pub fn placement(&self) -> Placement {
        Placement {
            parent: self.parent.clone(),
            state: match self.state {
                ReadState::Active { .. } => PlacementState::Active,
                ReadState::Trashed => PlacementState::Trashed,
                ReadState::Draft => PlacementState::Draft,
            },
        }
    }
}

/// Where a node read by ID stands with respect to the synced folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Below the synced root, through active folders the mirror knows.
    Inside,
    /// Below a folder in the trash (on Proton, the children of a trashed folder stay active).
    UnderTrash,
    /// Not below the synced root.
    Outside,
    /// Below the synced root through active folders the mirror does not know yet (moved in, or
    /// not read yet): they are to be read first, so that no node hangs without its parent.
    MissingAncestors(Vec<LinkId>),
    /// Contradictory or too deep: read again later.
    Unsettled,
}

/// What [`ancestry`] may climb through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The fresh reads, then the mirror for what they do not cover.
    MirrorAndReads,
    /// The fresh reads alone: for a node whose name did not decrypt, which may mean that an
    /// ancestor the mirror still has inside has left the synced folder on the server.
    ReadsOnly,
}

/// The answer of [`ancestry`]: a scope, or the link whose placement is needed to go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ancestry {
    Known(Scope),
    NeedsPlacement(LinkId),
}

/// Where the node whose parent is `parent` stands, up the
/// chain of parents: the fresh `placements` of this round of reads first (an absent ancestor is
/// `None`), else the mirror for its active folders and its trashed ones. An ancestor known
/// neither way is asked for ([`Ancestry::NeedsPlacement`]).
#[must_use]
pub fn ancestry<S: std::hash::BuildHasher, T: std::hash::BuildHasher>(
    parent: Option<&LinkId>,
    root: &LinkId,
    mirror: &HashMap<LinkId, MirrorNode, S>,
    placements: &HashMap<LinkId, Option<Placement>, T>,
    trust: Trust,
) -> Ancestry {
    let mut current = parent.cloned();
    let mut missing: Vec<LinkId> = Vec::new();
    for _ in 0..MAX_DEPTH {
        let Some(link) = current.take() else {
            return Ancestry::Known(Scope::Outside);
        };
        if link == *root {
            return Ancestry::Known(if missing.is_empty() {
                Scope::Inside
            } else {
                Scope::MissingAncestors(missing)
            });
        }
        let known = mirror.get(&link);
        if let Some(fresh) = placements.get(&link) {
            let Some(placement) = fresh else {
                // An ancestor that does not exist above a node that does: a read that lags.
                return Ancestry::Known(Scope::Unsettled);
            };
            match placement.state {
                PlacementState::Trashed => return Ancestry::Known(Scope::UnderTrash),
                PlacementState::Draft => return Ancestry::Known(Scope::Unsettled),
                PlacementState::Active => {}
            }
            let in_mirror = known.is_some_and(|node| {
                node.presence == MirrorPresence::Active
                    && matches!(node.kind, MirrorKind::Folder(_))
                    && Some(&node.parent) == placement.parent.as_ref()
            });
            if !in_mirror {
                missing.push(link.clone());
            }
            current.clone_from(&placement.parent);
            continue;
        }
        match known {
            _ if trust == Trust::ReadsOnly => return Ancestry::NeedsPlacement(link),
            Some(node) if node.presence == MirrorPresence::Active => {
                current = Some(node.parent.clone());
            }
            Some(node) if node.presence == MirrorPresence::Gone(RemoteGone::Trashed) => {
                return Ancestry::Known(Scope::UnderTrash);
            }
            _ => return Ancestry::NeedsPlacement(link),
        }
    }
    Ancestry::Known(Scope::Unsettled)
}

// ---------------------------------------------------------------------------------------------
// Decision
// ---------------------------------------------------------------------------------------------

/// How deep a folder's examination goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScanDepth {
    /// Its children only.
    Shallow,
    /// Its children, and the same for every subfolder.
    Deep,
}

/// What becomes of one marked node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to change: the mark is done.
    Drop,
    /// What the server says still contradicts the mark after [`PATIENCE_SECONDS`]: the mark is
    /// abandoned, the mirror unchanged.
    GiveUp,
    /// Read again at `at`; the mirror unchanged.
    Retry { at: UnixSeconds },
    /// A known node a read did not find, for the first time: read again at `at`.
    AbsentOnce { at: UnixSeconds },
    /// The node is gone, with this verdict; its descendants are to be read again.
    Gone(RemoteGone),
    /// As the mirror has it: seen in this generation (and its children examined, maybe).
    Seen { scan: Option<ScanDepth> },
    /// New, back, or changed: the mirror takes `node` (and its children are examined, maybe).
    Upsert {
        node: MirrorNode,
        scan: Option<ScanDepth>,
    },
    /// Inside, below folders the mirror does not know: these are read first, the node again at
    /// `at`.
    AwaitAncestors {
        ancestors: Vec<LinkId>,
        at: UnixSeconds,
    },
}

/// Delay before reading again a node whose read contradicts its mark: 30 s, then doubled.
fn patience_delay(attempts: u32) -> DelaySeconds {
    DelaySeconds(30_i64.saturating_mul(1_i64 << attempts.min(5)))
}

/// Delay before reading again a node waiting for its ancestors: at once the first times (they
/// are read in the same round), then as [`patience_delay`].
fn ancestors_delay(attempts: u32) -> DelaySeconds {
    if attempts < 3 {
        DelaySeconds(0)
    } else {
        patience_delay(attempts - 3)
    }
}

/// The table of decisions for one marked node: `known` is what the mirror says of it,
/// `read` what the server says now (`None`: absent from the answer), `scope` where the read
/// places it (meaningful for an active read only). Pure.
#[must_use]
pub fn decide(
    line: &DirtyLine,
    known: Option<&MirrorNode>,
    read: Option<&ReadNode>,
    scope: &Scope,
    now: UnixSeconds,
    generation: Generation,
) -> Decision {
    let tracked = known.filter(|node| {
        matches!(
            node.presence,
            MirrorPresence::Active | MirrorPresence::Pending
        )
    });
    let patient = now.0.saturating_sub(line.first_seen.0) < PATIENCE_SECONDS.0;
    let retry = || {
        if patient {
            Decision::Retry {
                at: now.plus(patience_delay(line.attempts)),
            }
        } else {
            Decision::GiveUp
        }
    };
    let Some(read) = read else {
        if tracked.is_some() {
            return match line.absent_since {
                None => Decision::AbsentOnce {
                    at: now.plus(ABSENCE_INTERVAL_SECONDS),
                },
                Some(since) if now.0.saturating_sub(since.0) >= ABSENCE_INTERVAL_SECONDS.0 => {
                    Decision::Gone(RemoteGone::ConfirmedAbsent)
                }
                Some(since) => Decision::Retry {
                    at: since.plus(ABSENCE_INTERVAL_SECONDS),
                },
            };
        }
        return if line.reason.expects_presence() {
            retry()
        } else {
            Decision::Drop
        };
    };
    let (name, kind, authenticity) = match &read.state {
        ReadState::Draft => {
            // An event exists only once a file is committed: a draft is a read that lags.
            return if line.reason.expects_presence() || tracked.is_some() {
                retry()
            } else {
                Decision::Drop
            };
        }
        ReadState::Trashed => {
            return if tracked.is_some() {
                Decision::Gone(RemoteGone::Trashed)
            } else {
                Decision::Drop
            };
        }
        ReadState::Active {
            name,
            kind,
            authenticity,
        } => (name, kind, authenticity),
    };
    let parent = match (scope, &read.parent) {
        (Scope::Unsettled, _) => return retry(),
        (Scope::MissingAncestors(ancestors), _) => {
            return Decision::AwaitAncestors {
                ancestors: ancestors.clone(),
                at: now.plus(ancestors_delay(line.attempts)),
            };
        }
        (Scope::Outside, _) | (Scope::Inside, None) => {
            return if tracked.is_some() {
                Decision::Gone(RemoteGone::LeftScope)
            } else {
                Decision::Drop
            };
        }
        (Scope::UnderTrash, _) => {
            return if tracked.is_some() {
                Decision::Gone(RemoteGone::Trashed)
            } else {
                Decision::Drop
            };
        }
        (Scope::Inside, Some(parent)) => parent,
    };
    // A file read back as a folder is a new node too: Proton is not expected to change the kind
    // of a link, but if it did, nobody listed the folder's children.
    let tracked = tracked.filter(|known| {
        !matches!(
            (kind, &known.kind),
            (MirrorKind::Folder(_), MirrorKind::File(_))
        )
    });
    let Some(known) = tracked else {
        // New, or back from a verdict (restored, moved in): its children, if any, are listed.
        let (kind, scan) = match kind {
            MirrorKind::Folder(Completeness::Complete) => (
                MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                    LISTING_PENDING.to_owned(),
                ))),
                Some(ScanDepth::Deep),
            ),
            MirrorKind::Folder(unknown) => {
                (MirrorKind::Folder(unknown.clone()), Some(ScanDepth::Deep))
            }
            MirrorKind::File(file) => (
                MirrorKind::File(MirrorFile {
                    previous_revision: None,
                    ..file.clone()
                }),
                None,
            ),
        };
        return Decision::Upsert {
            node: MirrorNode {
                link: line.link.clone(),
                parent: parent.clone(),
                name: name.clone(),
                kind,
                presence: MirrorPresence::Active,
                seen_generation: generation,
                authenticity: authenticity.clone(),
            },
            scan,
        };
    };
    let kind = match (kind, &known.kind) {
        (MirrorKind::File(read), MirrorKind::File(mirrored)) => {
            if read.revision != mirrored.revision
                && mirrored.previous_revision.as_ref() == Some(&read.revision)
                && patient
            {
                // The revision the mirror had before: an older state, not a change (invariant
                // S9, `sync/remote_mirror.rs`).
                return Decision::Retry {
                    at: now.plus(patience_delay(line.attempts)),
                };
            }
            MirrorKind::File(MirrorFile {
                previous_revision: if read.revision == mirrored.revision {
                    mirrored.previous_revision.clone()
                } else {
                    Some(mirrored.revision.clone())
                },
                ..read.clone()
            })
        }
        // The key of a folder that does not open says so; otherwise the mirror's knowledge of
        // its children stands.
        (MirrorKind::Folder(unknown @ Completeness::Unknown(_)), _) => {
            MirrorKind::Folder(unknown.clone())
        }
        (MirrorKind::Folder(Completeness::Complete), MirrorKind::Folder(mirrored)) => {
            MirrorKind::Folder(mirrored.clone())
        }
        (read, MirrorKind::Folder(_) | MirrorKind::File(_)) => read.clone(),
    };
    let node = MirrorNode {
        link: line.link.clone(),
        parent: parent.clone(),
        name: name.clone(),
        kind,
        presence: MirrorPresence::Active,
        seen_generation: generation,
        authenticity: authenticity.clone(),
    };
    let same = node.parent == known.parent
        && node.name == known.name
        && node.kind == known.kind
        && node.authenticity == known.authenticity
        && known.presence == MirrorPresence::Active;
    if same {
        // How the echo of pdrive's own writes is absorbed (invariant S8,
        // `sync/remote_mirror.rs`).
        let scan = (matches!(node.kind, MirrorKind::Folder(_))
            && line.reason == DirtyReason::Updated)
            .then_some(ScanDepth::Shallow);
        return Decision::Seen { scan };
    }
    Decision::Upsert { node, scan: None }
}

// ---------------------------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------------------------

/// What a folder's children listing says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Examination {
    /// Listed, but not known in this folder: to read (and insert).
    pub new: Vec<LinkId>,
    /// Known in this folder, but not listed: to verify by ID — **never** removed here
    /// (invariant S3, `sync/remote_mirror.rs`).
    pub missing: Vec<LinkId>,
    /// Listed and known here: seen in this generation.
    pub seen: Vec<LinkId>,
    /// The known subfolders among the seen ones, for a deep examination.
    pub subfolders: Vec<LinkId>,
}

/// The children of `folder` as listed (`listed`) against the active children the mirror knows.
#[must_use]
pub fn examine<S: std::hash::BuildHasher>(
    folder: &LinkId,
    listed: &[LinkId],
    mirror: &HashMap<LinkId, MirrorNode, S>,
) -> Examination {
    let known: HashSet<&LinkId> = mirror
        .values()
        .filter(|node| node.parent == *folder && node.presence == MirrorPresence::Active)
        .map(|node| &node.link)
        .collect();
    let listed_set: HashSet<&LinkId> = listed.iter().collect();
    let mut examination = Examination::default();
    for link in listed {
        if known.contains(link) {
            examination.seen.push(link.clone());
            if mirror
                .get(link)
                .is_some_and(|node| matches!(node.kind, MirrorKind::Folder(_)))
            {
                examination.subfolders.push(link.clone());
            }
        } else {
            examination.new.push(link.clone());
        }
    }
    let mut missing: Vec<LinkId> = known
        .into_iter()
        .filter(|link| !listed_set.contains(link))
        .cloned()
        .collect();
    missing.sort();
    examination.missing = missing;
    examination
}

/// Every node of the mirror below `folder` that is still active or pending, at any depth: what
/// a verdict on the folder reaches.
#[must_use]
pub fn descendants<S: std::hash::BuildHasher>(
    folder: &LinkId,
    mirror: &HashMap<LinkId, MirrorNode, S>,
) -> Vec<LinkId> {
    let mut children: HashMap<&LinkId, Vec<&LinkId>> = HashMap::new();
    for node in mirror.values() {
        if matches!(
            node.presence,
            MirrorPresence::Active | MirrorPresence::Pending
        ) {
            children.entry(&node.parent).or_default().push(&node.link);
        }
    }
    let mut found: Vec<LinkId> = Vec::new();
    let mut visited: HashSet<&LinkId> = HashSet::from([folder]);
    let mut pending: Vec<&LinkId> = vec![folder];
    while let Some(current) = pending.pop() {
        for child in children.get(current).into_iter().flatten() {
            if visited.insert(child) {
                found.push((*child).clone());
                pending.push(child);
            }
        }
    }
    found.sort();
    found
}
