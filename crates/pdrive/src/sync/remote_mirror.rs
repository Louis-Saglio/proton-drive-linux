//! The remote mirror, kept up to date by the volume's event stream (ticket 015, note 10 § 10,
//! ARCHITECTURE § 7.2). The decisions are the engine's ([`pdrive_engine::remote_decision`]);
//! this module does the reading and the writing, in this order:
//!
//! 1. **Bootstrap**: without a cursor, the latest event is read and stored, with a deep
//!    examination of the synced root, **before** anything is listed (S2): a change during the
//!    examination is either seen by it or given again by the stream.
//! 2. **Ingestion**: each page of events becomes "to read" marks, **in the same transaction** as
//!    the cursor that follows it (S1); a `Refresh` (or a cursor refused with 2061) moves the cursor
//!    to the latest event, starts a new generation and examines the whole tree again — the
//!    mirror is never emptied (S13).
//! 3. **Work**: folders to examine (their children listed: what is new is read, what is missing
//!    is verified by ID, never removed, S3) and marked nodes due now, read by ID by batches; the
//!    engine decides for each; the results are written in one transaction per batch.
//! 4. **Rest**: once nothing is left to examine nor to read about the nodes it tracks, a mirror
//!    not yet trusted (`Bootstrap`, `Resync`) verifies by ID every node not seen in this
//!    generation, then becomes `Steady`. Until then no local deletion is carried out (the
//!    engine's guard). Marks of links it does not track (a creation announced but not readable
//!    yet, an event elsewhere on the volume) are read again for a while, and hold nothing.
//!
//! Any error (network, refusal, 2501) stops the run with nothing more written: no cursor moved
//! past what was not recorded, no verdict drawn from a failure (S5).

use std::collections::HashMap;

use pdrive_engine::guards::RemoteMode;
use pdrive_engine::remote_decision::{
    Ancestry, Attribution, Decision, DirtyLine, DirtyReason, Generation, LISTING_PENDING,
    MAX_DEPTH, MirrorKind, MirrorName, MirrorNode, MirrorPresence, Placement, ReadNode, ReadState,
    ScanDepth, Scope, Trust, UnixSeconds, ancestry, decide, descendants, examine, ingest, mark,
};

use pdrive_engine::{Completeness, LinkId, UnknownReason};

use super::{Boundary, Clock, Halt, Interrupt, Proceed, state};
use crate::remote::{
    EventPage, EventsError, LatestEventError, ListChildrenError, Pagination, ReadNodesError,
    ReadPlacementsError, RemoteDrive,
};
use crate::state::{EventCursor, SharedIds, StateDb, StateTransaction, VolumeState};

/// Nodes read by ID per request (the batch the official clients send).
pub const READ_BATCH: usize = 100;

/// Pages of events read in one refresh at most; the rest waits for the next one.
const MAX_PAGES: usize = 10_000;

/// Rounds of work (examinations, then reads) in one refresh at most. A round takes every folder
/// to examine and every node due; the depth of the tree bounds what follows from it.
const MAX_ROUNDS: usize = 1_000;

/// What the refresh leaves for the cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refreshed {
    /// `Steady` once the mirror can be trusted with local deletions.
    pub mode: RemoteMode,
    pub generation: Generation,
    /// Nodes of the mirror marked and left for later (not due yet): changes still being checked
    /// (an absence to confirm, a read that lags). Marks of nodes the mirror does not know (an
    /// event elsewhere on the volume, a creation not readable yet) are not counted.
    pub pending: usize,
}

/// One transaction of the refresh, between the two boundaries a crash test may stop at.
fn write(
    db: &mut StateDb,
    interrupt: &mut dyn Interrupt,
    body: impl FnOnce(&StateTransaction<'_>) -> Result<(), Halt>,
) -> Result<(), Halt> {
    if interrupt.at(Boundary::BeforeMirrorWrite) == Proceed::Crash {
        return Err(Halt::Interrupted);
    }
    let transaction = db.begin().map_err(state)?;
    body(&transaction)?;
    transaction.commit().map_err(state)?;
    if interrupt.at(Boundary::AfterMirrorWrite) == Proceed::Crash {
        return Err(Halt::Interrupted);
    }
    Ok(())
}

fn latest<R: RemoteDrive>(remote: &mut R) -> Result<EventCursor, Halt> {
    remote.latest_event().map_err(|error| match error {
        LatestEventError::VolumeUnavailable => Halt::VolumeUnavailable,
        LatestEventError::SignedOut => Halt::SignedOut,
        LatestEventError::Unreachable(message) => Halt::Unreachable(message),
        LatestEventError::Failed(message) => Halt::Remote(message),
    })
}

/// The state after a `Refresh`: the cursor at `latest`, a new generation, and a mirror no longer
/// trusted with deletions until it is verified again (still `Bootstrap` if it never was).
fn resynced(volume: &VolumeState, latest: EventCursor, now: UnixSeconds) -> VolumeState {
    VolumeState {
        renewed_at: now,
        cursor: Some(latest),
        mode: match volume.mode {
            RemoteMode::Bootstrap => RemoteMode::Bootstrap,
            RemoteMode::Steady | RemoteMode::Resync => RemoteMode::Resync,
        },
        generation: Generation(volume.generation.0.saturating_add(1)),
    }
}

/// Reads the stream, then everything it and the examinations mark, until nothing is left that is
/// due now; returns the mode the mirror is in.
#[expect(
    clippy::too_many_lines,
    reason = "the four steps of the refresh, in order, each with its transaction"
)]
pub(super) fn refresh<R: RemoteDrive>(
    db: &mut StateDb,
    remote: &mut R,
    root: &LinkId,
    interrupt: &mut dyn Interrupt,
    clock: &mut dyn Clock,
) -> Result<Refreshed, Halt> {
    let mut now = clock.now().unix;
    let delay = remote.read_delay();
    let mut dirty: HashMap<LinkId, DirtyLine> = db
        .load_dirty()
        .map_err(state)?
        .into_iter()
        .map(|line| (line.link.clone(), line))
        .collect();

    // 1. Bootstrap: the cursor before any listing.
    let mut volume = match db.load_volume_state().map_err(state)? {
        Some(volume) if volume.cursor.is_some() => volume,
        previous => {
            let cursor = latest(remote)?;
            let volume = VolumeState {
                cursor: Some(cursor),
                mode: RemoteMode::Bootstrap,
                generation: Generation(
                    previous.map_or(0, |volume| volume.generation.0.saturating_add(1)),
                ),
                renewed_at: now,
            };
            write(db, interrupt, |transaction| {
                transaction.save_volume_state(&volume).map_err(state)?;
                transaction.save_scan(root, ScanDepth::Deep).map_err(state)
            })?;
            volume
        }
    };

    // 2. Ingestion: marks and cursor together.
    for _ in 0..MAX_PAGES {
        let Some(cursor) = volume.cursor.clone() else {
            break;
        };
        let page = match remote.events_since(&cursor) {
            Ok(page) => page,
            Err(EventsError::CursorRefused) => EventPage::Refresh {
                latest: latest(remote)?,
            },
            Err(EventsError::VolumeUnavailable) => return Err(Halt::VolumeUnavailable),
            Err(EventsError::SignedOut) => return Err(Halt::SignedOut),
            Err(EventsError::Unreachable(message)) => return Err(Halt::Unreachable(message)),
            Err(EventsError::Failed(message)) => return Err(Halt::Remote(message)),
        };
        match page {
            EventPage::Refresh { latest } => {
                let next = resynced(&volume, latest, now);
                write(db, interrupt, |transaction| {
                    transaction.save_volume_state(&next).map_err(state)?;
                    transaction.save_scan(root, ScanDepth::Deep).map_err(state)
                })?;
                volume = next;
                break;
            }
            EventPage::Events {
                events,
                next,
                pagination,
            } => {
                let ingestion = ingest(&events);
                let lines: Vec<DirtyLine> = ingestion
                    .marks
                    .iter()
                    .map(|(link, reason)| {
                        mark(dirty.get(link), link, *reason, now, now.plus(delay.0))
                    })
                    .collect();
                let lost = ingestion.attribution == Attribution::Lost;
                let next_volume = if lost {
                    resynced(&volume, next.clone(), now)
                } else {
                    VolumeState {
                        cursor: Some(next.clone()),
                        ..volume.clone()
                    }
                };
                write(db, interrupt, |transaction| {
                    for line in &lines {
                        transaction.save_dirty(line).map_err(state)?;
                    }
                    if lost {
                        transaction
                            .save_scan(root, ScanDepth::Deep)
                            .map_err(state)?;
                    }
                    transaction.save_volume_state(&next_volume).map_err(state)
                })?;
                for line in lines {
                    dirty.insert(line.link.clone(), line);
                }
                volume = next_volume;
                // An unchanged cursor with `More` would ask the same page forever.
                if pagination == Pagination::Last || next == cursor {
                    break;
                }
            }
        }
    }

    // 3. Work, then 4. rest.
    let generation = volume.generation;
    // While the mirror is renewed, no event will ever correct a read that lagged behind a
    // change made before the cursor moved: nothing is read until the read delay, counted from
    // when the cursor was put in place, is over — what the examinations mark, and what an
    // earlier run left marked alike. Anchored there, not at this run: the daemon, which does
    // not wait, runs again later and must find the floor behind it (ticket 017).
    let renewal_floor = volume.renewed_at.plus(delay.0);
    let read_after = |now: UnixSeconds, mode: RemoteMode| match mode {
        RemoteMode::Steady => now,
        RemoteMode::Bootstrap | RemoteMode::Resync => now.max(renewal_floor),
    };
    let due_at = |line: &DirtyLine, mode: RemoteMode| match mode {
        RemoteMode::Steady => line.due_at(),
        RemoteMode::Bootstrap | RemoteMode::Resync => line.due_at().max(renewal_floor),
    };
    // A folder's identifier held once for all its children.
    let mut mirror: HashMap<LinkId, MirrorNode> = db
        .load_mirror_sharing(&mut SharedIds::default())
        .map_err(state)?
        .into_iter()
        .map(|node| (node.link.clone(), node))
        .collect();
    for _ in 0..MAX_ROUNDS {
        let scans = db.load_scans().map_err(state)?;
        let due_now = |dirty: &HashMap<LinkId, DirtyLine>, now: UnixSeconds, mode: RemoteMode| {
            let mut due: Vec<LinkId> = dirty
                .values()
                .filter(|line| due_at(line, mode) <= now)
                .map(|line| line.link.clone())
                .collect();
            due.sort();
            due
        };
        if scans.is_empty() && due_now(&dirty, now, volume.mode).is_empty() {
            // What an event marked a moment ago is read once the read delay is over: wait for
            // it rather than leave it to the next run.
            let soonest = dirty.values().map(|line| due_at(line, volume.mode)).min();
            if let Some(soonest) = soonest
                && soonest > now
                && soonest <= now.plus(delay.0)
            {
                clock.wait_until(soonest);
                let later = clock.now().unix;
                if later > now {
                    now = later;
                    continue;
                }
            }
            // Marks of links the mirror does not track (an announced creation not readable
            // yet, an event elsewhere) concern no synced node: they do not hold the rest.
            if volume.mode == RemoteMode::Steady || tracked_marks(&dirty, &mirror) > 0 {
                break;
            }
            let mut unseen: Vec<LinkId> = mirror
                .values()
                .filter(|node| {
                    node.presence == MirrorPresence::Active && node.seen_generation < generation
                })
                .map(|node| node.link.clone())
                .collect();
            unseen.sort();
            if unseen.is_empty() {
                let steady = VolumeState {
                    mode: RemoteMode::Steady,
                    ..volume.clone()
                };
                write(db, interrupt, |transaction| {
                    transaction.save_volume_state(&steady).map_err(state)
                })?;
                volume = steady;
                break;
            }
            let lines: Vec<DirtyLine> = unseen
                .iter()
                .map(|link| {
                    mark(
                        dirty.get(link),
                        link,
                        DirtyReason::Verify,
                        now,
                        read_after(now, volume.mode),
                    )
                })
                .collect();
            write(db, interrupt, |transaction| {
                lines
                    .iter()
                    .try_for_each(|line| transaction.save_dirty(line).map_err(state))
            })?;
            for line in lines {
                dirty.insert(line.link.clone(), line);
            }
            continue;
        }
        for (folder, depth) in scans {
            examine_folder(
                db,
                remote,
                interrupt,
                root,
                (&folder, depth),
                (&mut mirror, &mut dirty),
                (now, read_after(now, volume.mode)),
                (generation, volume.mode),
            )?;
        }
        // After the examinations: what they marked may have to wait.
        let due = due_now(&dirty, now, volume.mode);
        for batch in due.chunks(READ_BATCH) {
            read_batch(
                db,
                remote,
                interrupt,
                root,
                batch,
                (&mut mirror, &mut dirty),
                (now, read_after(now, volume.mode)),
                (generation, volume.mode),
            )?;
        }
    }

    write(db, interrupt, |transaction| {
        transaction
            .prune_gone_mirror_nodes()
            .map(|_| ())
            .map_err(state)
    })?;
    Ok(Refreshed {
        mode: volume.mode,
        generation,
        pending: tracked_marks(&dirty, &mirror),
    })
}

/// When the first ancestor of a node (from `parent` up, by the fresh placements, then the
/// mirror) that has a mark not due yet becomes due; `None` if none has.
fn ancestor_due_later(
    parent: Option<&LinkId>,
    root: &LinkId,
    mirror: &HashMap<LinkId, MirrorNode>,
    placements: &HashMap<LinkId, Option<Placement>>,
    dirty: &HashMap<LinkId, DirtyLine>,
    now: UnixSeconds,
) -> Option<UnixSeconds> {
    let mut current = parent.cloned();
    for _ in 0..MAX_DEPTH {
        let link = current.take()?;
        if link == *root {
            return None;
        }
        if let Some(line) = dirty.get(&link)
            && line.due_at() > now
        {
            return Some(line.due_at());
        }
        current = match placements.get(&link) {
            Some(Some(placement)) => placement.parent.clone(),
            Some(None) => None,
            None => mirror.get(&link).map(|node| node.parent.clone()),
        };
    }
    None
}

/// How many of the marked nodes the mirror tracks (active, or pending a verdict).
fn tracked_marks(
    dirty: &HashMap<LinkId, DirtyLine>,
    mirror: &HashMap<LinkId, MirrorNode>,
) -> usize {
    dirty
        .keys()
        .filter(|link| {
            mirror.get(*link).is_some_and(|node| {
                matches!(
                    node.presence,
                    MirrorPresence::Active | MirrorPresence::Pending
                )
            })
        })
        .count()
}

/// Lists the children of `folder` (note 10 § 10.5): the new ones are read, the missing ones
/// verified by ID, the seen ones marked seen — and read again too while the mirror is renewed
/// (`Bootstrap`, `Resync`): the events that would have told their renames and revisions are
/// lost. For a deep examination, the known subfolders are examined in turn. A folder whose
/// content was still unknown is complete from now on.
#[expect(
    clippy::too_many_arguments,
    reason = "the database, the port and the in-memory copies, passed explicitly"
)]
fn examine_folder<R: RemoteDrive>(
    db: &mut StateDb,
    remote: &mut R,
    interrupt: &mut dyn Interrupt,
    root: &LinkId,
    (folder, depth): (&LinkId, ScanDepth),
    (mirror, dirty): (
        &mut HashMap<LinkId, MirrorNode>,
        &mut HashMap<LinkId, DirtyLine>,
    ),
    (now, read_after): (UnixSeconds, UnixSeconds),
    (generation, mode): (Generation, RemoteMode),
) -> Result<(), Halt> {
    let active = folder == root
        || mirror.get(folder).is_some_and(|node| {
            node.presence == MirrorPresence::Active && matches!(node.kind, MirrorKind::Folder(_))
        });
    let listed = if active {
        match remote.list_children(folder) {
            Ok(listed) => Some(listed),
            Err(ListChildrenError::NotFound) => None,
            Err(ListChildrenError::SignedOut) => return Err(Halt::SignedOut),
            Err(ListChildrenError::Unreachable(message)) => {
                return Err(Halt::Unreachable(message));
            }
            Err(ListChildrenError::Failed(message)) => return Err(Halt::Remote(message)),
        }
    } else {
        None
    };
    let Some(listed) = listed else {
        // Gone meanwhile, or no longer a folder of the mirror: its own read by ID settles it.
        let line = (active && folder != root).then(|| {
            mark(
                dirty.get(folder),
                folder,
                DirtyReason::Verify,
                now,
                read_after,
            )
        });
        write(db, interrupt, |transaction| {
            transaction.delete_scan(folder).map_err(state)?;
            line.as_ref()
                .map_or(Ok(()), |line| transaction.save_dirty(line).map_err(state))
        })?;
        if let Some(line) = line {
            dirty.insert(line.link.clone(), line);
        }
        return Ok(());
    };
    let examination = examine(folder, &listed, mirror);
    let lines: Vec<DirtyLine> = examination
        .new
        .iter()
        .map(|link| (link, DirtyReason::Enumerated))
        .chain(
            examination
                .missing
                .iter()
                .map(|link| (link, DirtyReason::Verify)),
        )
        .chain(
            examination
                .seen
                .iter()
                .filter(|_| mode != RemoteMode::Steady)
                .map(|link| (link, DirtyReason::Verify)),
        )
        .map(|(link, reason)| mark(dirty.get(link), link, reason, now, read_after))
        .collect();
    let mut nodes: Vec<MirrorNode> = examination
        .seen
        .iter()
        .filter_map(|link| mirror.get(link))
        .filter(|node| node.seen_generation != generation)
        .map(|node| MirrorNode {
            seen_generation: generation,
            ..node.clone()
        })
        .collect();
    if let Some(node) = mirror.get(folder)
        && node.kind
            == MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                LISTING_PENDING.to_owned(),
            )))
    {
        nodes.push(MirrorNode {
            kind: MirrorKind::Folder(Completeness::Complete),
            seen_generation: generation,
            ..node.clone()
        });
    }
    let subfolders: &[LinkId] = match depth {
        ScanDepth::Deep => &examination.subfolders,
        ScanDepth::Shallow => &[],
    };
    write(db, interrupt, |transaction| {
        transaction.delete_scan(folder).map_err(state)?;
        for line in &lines {
            transaction.save_dirty(line).map_err(state)?;
        }
        for node in &nodes {
            transaction.save_mirror_node(node).map_err(state)?;
        }
        for subfolder in subfolders {
            transaction
                .save_scan(subfolder, ScanDepth::Deep)
                .map_err(state)?;
        }
        Ok(())
    })?;
    for line in lines {
        dirty.insert(line.link.clone(), line);
    }
    for node in nodes {
        mirror.insert(node.link.clone(), node);
    }
    Ok(())
}

/// What one batch of decisions touched: written as the in-memory copies end up.
#[derive(Default)]
struct Touched {
    nodes: Vec<LinkId>,
    lines: Vec<LinkId>,
    scans: Vec<(LinkId, ScanDepth)>,
}

/// Reads `batch` by ID (and, to place them, the ancestors the mirror does not settle), decides
/// for each node in turn against the mirror as the earlier decisions left it, and writes the
/// whole batch in one transaction.
#[expect(
    clippy::too_many_arguments,
    reason = "the database, the port and the in-memory copies, passed explicitly"
)]
fn read_batch<R: RemoteDrive>(
    db: &mut StateDb,
    remote: &mut R,
    interrupt: &mut dyn Interrupt,
    root: &LinkId,
    batch: &[LinkId],
    (mirror, dirty): (
        &mut HashMap<LinkId, MirrorNode>,
        &mut HashMap<LinkId, DirtyLine>,
    ),
    (now, read_after): (UnixSeconds, UnixSeconds),
    (generation, mode): (Generation, RemoteMode),
) -> Result<(), Halt> {
    let mut touched = Touched::default();
    // The synced folder itself is not in the mirror: the root guard reads it at every cycle.
    let (root_lines, links): (Vec<LinkId>, Vec<LinkId>) = batch
        .iter()
        .filter(|link| dirty.get(*link).is_some_and(|line| line.due_at() <= now))
        .cloned()
        .partition(|link| link == root);
    for link in root_lines {
        dirty.remove(&link);
        touched.lines.push(link);
    }
    let reads: HashMap<LinkId, ReadNode> = if links.is_empty() {
        HashMap::new()
    } else {
        remote.read_nodes(&links).map_err(|error| match error {
            ReadNodesError::SignedOut => Halt::SignedOut,
            ReadNodesError::Unreachable(message) => Halt::Unreachable(message),
            ReadNodesError::Failed(message) => Halt::Remote(message),
        })?
    };
    let trust = |read: &ReadNode| match &read.state {
        ReadState::Active {
            name: MirrorName::Undecryptable,
            ..
        } => Trust::ReadsOnly,
        ReadState::Active { .. } | ReadState::Trashed | ReadState::Draft => Trust::MirrorAndReads,
    };
    let mut placements: HashMap<LinkId, Option<Placement>> = links
        .iter()
        .map(|link| (link.clone(), reads.get(link).map(ReadNode::placement)))
        .collect();
    for _ in 0..MAX_DEPTH {
        let mut needed: Vec<LinkId> = links
            .iter()
            .filter_map(|link| reads.get(link))
            .filter(|read| matches!(read.state, ReadState::Active { .. }))
            .filter_map(|read| {
                match ancestry(read.parent.as_ref(), root, mirror, &placements, trust(read)) {
                    Ancestry::NeedsPlacement(link) if !placements.contains_key(&link) => Some(link),
                    Ancestry::Known(_) | Ancestry::NeedsPlacement(_) => None,
                }
            })
            .collect();
        needed.sort();
        needed.dedup();
        if needed.is_empty() {
            break;
        }
        for chunk in needed.chunks(READ_BATCH) {
            let found = remote.read_placements(chunk).map_err(|error| match error {
                ReadPlacementsError::SignedOut => Halt::SignedOut,
                ReadPlacementsError::Unreachable(message) => Halt::Unreachable(message),
                ReadPlacementsError::Failed(message) => Halt::Remote(message),
            })?;
            for link in chunk {
                placements.insert(link.clone(), found.get(link).cloned());
            }
        }
    }
    for link in &links {
        let Some(line) = dirty.get(link).cloned() else {
            continue;
        };
        let read = reads.get(link);
        // An ancestor whose own change is still waiting for its read decides where this node
        // is: what the reads say of the chain now may lag behind that change. Decided after it.
        if let Some(read) = read
            && matches!(read.state, ReadState::Active { .. })
            && let Some(due) =
                ancestor_due_later(read.parent.as_ref(), root, mirror, &placements, dirty, now)
        {
            let waiting = DirtyLine {
                not_before: line.not_before.max(due),
                ..line.clone()
            };
            dirty.insert(link.clone(), waiting);
            touched.lines.push(link.clone());
            continue;
        }
        let scope = match read {
            Some(read) if matches!(read.state, ReadState::Active { .. }) => {
                match ancestry(read.parent.as_ref(), root, mirror, &placements, trust(read)) {
                    Ancestry::Known(scope) => scope,
                    Ancestry::NeedsPlacement(_) => Scope::Unsettled,
                }
            }
            _ => Scope::Unsettled,
        };
        let decision = decide(&line, mirror.get(link), read, &scope, now, generation);
        let again = |at: UnixSeconds| DirtyLine {
            not_before: at,
            attempts: line.attempts.saturating_add(1),
            ..line.clone()
        };
        touched.lines.push(link.clone());
        match decision {
            Decision::Drop | Decision::GiveUp => {
                dirty.remove(link);
            }
            Decision::Retry { at } => {
                dirty.insert(link.clone(), again(at));
            }
            Decision::AbsentOnce { at } => {
                dirty.insert(
                    link.clone(),
                    DirtyLine {
                        absent_since: Some(now),
                        ..again(at)
                    },
                );
            }
            Decision::Gone(verdict) => {
                dirty.remove(link);
                if let Some(node) = mirror.get_mut(link) {
                    node.presence = MirrorPresence::Gone(verdict);
                    touched.nodes.push(link.clone());
                }
                // The verdict of a folder reaches each descendant only through its own read.
                for below in descendants(link, mirror) {
                    if let Some(node) = mirror.get_mut(&below)
                        && node.presence == MirrorPresence::Active
                    {
                        node.presence = MirrorPresence::Pending;
                        touched.nodes.push(below.clone());
                    }
                    let line = mark(
                        dirty.get(&below),
                        &below,
                        DirtyReason::Verify,
                        now,
                        read_after,
                    );
                    dirty.insert(below.clone(), line);
                    touched.lines.push(below);
                }
            }
            Decision::Seen { scan } => {
                dirty.remove(link);
                if let Some(node) = mirror.get_mut(link)
                    && node.seen_generation != generation
                {
                    node.seen_generation = generation;
                    touched.nodes.push(link.clone());
                }
                touched
                    .scans
                    .extend(scan.map(|depth| (link.clone(), depth)));
            }
            Decision::Upsert { node, scan } => {
                dirty.remove(link);
                // While the mirror is renewed, a folder found elsewhere (moved meanwhile) is not
                // below the folders the renewal examines: its content is examined from here.
                let scan = match (mode, &node.kind) {
                    (RemoteMode::Bootstrap | RemoteMode::Resync, MirrorKind::Folder(_)) => {
                        Some(ScanDepth::Deep)
                    }
                    _ => scan,
                };
                mirror.insert(link.clone(), node);
                touched.nodes.push(link.clone());
                touched
                    .scans
                    .extend(scan.map(|depth| (link.clone(), depth)));
            }
            Decision::AwaitAncestors { ancestors, at } => {
                for ancestor in ancestors {
                    let line = mark(
                        dirty.get(&ancestor),
                        &ancestor,
                        DirtyReason::Enumerated,
                        now,
                        read_after,
                    );
                    dirty.insert(ancestor.clone(), line);
                    touched.lines.push(ancestor);
                }
                dirty.insert(link.clone(), again(at));
            }
        }
    }
    touched.nodes.sort();
    touched.nodes.dedup();
    touched.lines.sort();
    touched.lines.dedup();
    write(db, interrupt, |transaction| {
        for link in &touched.nodes {
            if let Some(node) = mirror.get(link) {
                transaction.save_mirror_node(node).map_err(state)?;
            }
        }
        for link in &touched.lines {
            match dirty.get(link) {
                Some(line) => transaction.save_dirty(line).map_err(state)?,
                None => transaction.delete_dirty(link).map_err(state)?,
            }
        }
        for (folder, depth) in &touched.scans {
            transaction.save_scan(folder, *depth).map_err(state)?;
        }
        Ok(())
    })
}
