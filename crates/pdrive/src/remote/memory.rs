//! [`RemoteDrive`] in memory, for the orchestrator's tests: a volume with a
//! "My files" root, the synced folder below it, and links elsewhere, with the rules of Proton
//! that matter to the sync — names unique among the active children of a folder, a revision only
//! on top of the active one, a trash that keeps what it receives (a trashed folder's children stay
//! active below it), every revision kept — and the volume's **event stream** as Proton writes it
//! (`docs/protocol/07-events.md`): one light event per link that changed, none for its
//! descendants, opaque unordered IDs, a cursor the client keeps.
//!
//! Hooks stand for what cannot be made to happen on demand: a write that fails
//! ([`MemoryDrive::fail_next_write`]), whose answer is lost ([`MemoryDrive::lose_next_answer`]), or
//! that Proton stops answering ([`MemoryDrive::cut_off_next_write`]); a stream that pages
//! ([`MemoryDrive::set_page_size`]), forgets cursors (`Refresh`), refuses one (2061), is gone
//! (2501), fails, repeats or reverses its events, moves on with no event; reads that fail or lag
//! behind the writes; changes made without their events.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::rc::Rc;

use pdrive_engine::guards::{RemoteRootObservation, RemoteRootStatus};
use pdrive_engine::remote_decision::{
    Authenticity, DelaySeconds, EventKind, MirrorFile, MirrorKind, MirrorName, Placement,
    PlacementState, ReadNode, ReadState, RemoteEvent,
};
use pdrive_engine::{
    Completeness, FileSize, LinkId, ModificationTime, RevisionId, Sha1Digest, VolumeId,
};
use sha1::Digest;

use super::{
    CreateFolderError, DownloadError, Downloaded, EventPage, EventsError, LatestEventError,
    ListChildrenError, MoveError, ObserveRootError, Pagination, ReadNodesError,
    ReadPlacementsError, RemoteDrive, RemotePlace, TrashError, UploadError, UploadRevisionError,
    UploadedFile, UploadedRevision,
};
use crate::state::EventCursor;

/// The volume the memory drive pretends to be on.
pub const MEMORY_VOLUME: &str = "memory-volume";

/// Events per page unless a test says otherwise.
pub const DEFAULT_PAGE_SIZE: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryRemoteKind {
    Folder,
    /// Every revision, oldest first: the last one is active.
    File {
        revisions: Vec<(RevisionId, Vec<u8>)>,
    },
}

/// Whether pdrive can decrypt a node's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readability {
    Readable,
    Undecryptable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRemoteNode {
    pub parent: LinkId,
    pub name: String,
    pub trashed: bool,
    pub kind: MemoryRemoteKind,
    pub readability: Readability,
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
    /// Proton stops answering: a write of one request (a folder, a move, a trash) got there and
    /// was done; an upload stopped during its blocks, before its commit; a download got nothing.
    CutOff,
}

/// What the next request for events does instead of answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFault {
    /// No answer (timeout, 429, 5xx): nothing to learn from it.
    Fail,
    /// Code 2061.
    RefuseCursor,
    /// An empty page that says `More` without moving the cursor.
    StuckMore,
}

/// Whether changes leave events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recording {
    On,
    Off,
}

/// How a page lists its events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOrder {
    AsRecorded,
    Reversed,
}

/// How many times a page gives each event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repetition {
    Once,
    Twice,
}

#[derive(Debug, Clone)]
struct Entry {
    id: String,
    /// `None`: an advance with no event for the user.
    event: Option<RemoteEvent>,
}

/// A volume in memory, with the synced folder in it.
#[derive(Debug, Clone)]
pub struct MemoryDrive {
    volume: VolumeId,
    my_files: LinkId,
    root: LinkId,
    root_status: RemoteRootStatus,
    nodes: BTreeMap<LinkId, MemoryRemoteNode>,
    next_id: u64,
    mishap: Option<Mishap>,
    journal: Vec<Entry>,
    first_kept: usize,
    page_size: usize,
    order: PageOrder,
    repetition: Repetition,
    stream_faults: VecDeque<StreamFault>,
    stream_unavailable: bool,
    recording: Recording,
    read_failures: u32,
    /// The volume as [`MemoryDrive::remember_state`] saw it, and how many more reads by ID
    /// answer from it.
    remembered: BTreeMap<LinkId, MemoryRemoteNode>,
    stale_reads: u32,
    /// The test's clock (Unix seconds), shared, for reads that lag behind the writes by time.
    time: Rc<Cell<i64>>,
    /// Reads by ID see each node as it was so many seconds ago.
    read_lag: i64,
    /// The volume after each change, with the time of the change, while reads lag.
    history: Vec<(i64, BTreeMap<LinkId, MemoryRemoteNode>)>,
    /// What [`RemoteDrive::read_delay`] says.
    read_delay: DelaySeconds,
    /// Requests for events, reads by ID and listings received: what a test counts.
    pub requests: MemoryRequests,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryRequests {
    pub events: u32,
    pub reads: u32,
    pub listings: u32,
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
    /// An empty synced folder, `/sync` of "My files".
    #[must_use]
    pub fn new() -> Self {
        let mut drive = Self {
            volume: VolumeId(MEMORY_VOLUME.to_owned()),
            my_files: LinkId("memory-my-files".into()),
            root: LinkId("memory-root".into()),
            root_status: RemoteRootStatus::Active,
            nodes: BTreeMap::new(),
            next_id: 1,
            mishap: None,
            journal: Vec::new(),
            first_kept: 0,
            page_size: DEFAULT_PAGE_SIZE,
            order: PageOrder::AsRecorded,
            repetition: Repetition::Once,
            stream_faults: VecDeque::new(),
            stream_unavailable: false,
            recording: Recording::On,
            read_failures: 0,
            remembered: BTreeMap::new(),
            stale_reads: 0,
            time: Rc::new(Cell::new(0)),
            read_lag: 0,
            history: Vec::new(),
            read_delay: DelaySeconds(0),
            requests: MemoryRequests::default(),
        };
        drive.push_entry(None);
        drive
    }

    #[must_use]
    pub fn root(&self) -> &LinkId {
        &self.root
    }

    /// The root of "My files", which holds the synced folder.
    #[must_use]
    pub fn my_files(&self) -> &LinkId {
        &self.my_files
    }

    fn new_link(&mut self) -> LinkId {
        let link = LinkId(format!("memory-link-{}", self.next_id).into());
        self.next_id += 1;
        link
    }

    fn new_revision(&mut self) -> RevisionId {
        let revision = RevisionId(format!("memory-revision-{}", self.next_id).into());
        self.next_id += 1;
        revision
    }

    fn push_entry(&mut self, event: Option<RemoteEvent>) {
        // Opaque and unordered, as Proton's: a scrambled counter.
        let mut mixed = (self.journal.len() as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^= mixed >> 31;
        self.journal.push(Entry {
            id: format!("ev{mixed:016x}"),
            event,
        });
    }

    fn record(&mut self, kind: EventKind, link: &LinkId) {
        if self.read_lag > 0 {
            self.history.push((self.time.get(), self.nodes.clone()));
        }
        if self.recording == Recording::On {
            self.push_entry(Some(RemoteEvent {
                kind,
                link: Some(link.clone()),
            }));
        }
    }

    /// Whether `link` is the root or an active folder.
    fn is_active_folder(&self, link: &LinkId) -> bool {
        *link == self.root
            || *link == self.my_files
            || self
                .nodes
                .get(link)
                .is_some_and(|node| !node.trashed && matches!(node.kind, MemoryRemoteKind::Folder))
    }

    /// The active child of `parent` named `name`.
    fn child(&self, parent: &LinkId, name: &str) -> Option<LinkId> {
        if *parent == self.my_files && name == "sync" {
            return Some(self.root.clone());
        }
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

    /// Whether `link` is below the root in `nodes`, whatever the state of the folders between:
    /// what the real adapter can decrypt.
    fn is_below_root_in(&self, nodes: &BTreeMap<LinkId, MemoryRemoteNode>, link: &LinkId) -> bool {
        let mut current = link.clone();
        for _ in 0..=nodes.len() {
            if current == self.root {
                return true;
            }
            match nodes.get(&current) {
                Some(node) => current = node.parent.clone(),
                None => return false,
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

    /// Whether `link` is `ancestor` or below it.
    fn is_below(&self, link: &LinkId, ancestor: &LinkId) -> bool {
        let mut current = link.clone();
        for _ in 0..=self.nodes.len() + 1 {
            if current == *ancestor {
                return true;
            }
            if current == self.root {
                current = self.my_files.clone();
                continue;
            }
            match self.nodes.get(&current) {
                Some(node) => current = node.parent.clone(),
                None => return false,
            }
        }
        false
    }

    // -----------------------------------------------------------------------------------------
    // What another device does, for the tests
    // -----------------------------------------------------------------------------------------

    /// A new folder named `name` in the active folder `parent` (anywhere in the volume).
    pub fn create_folder_in(&mut self, parent: &LinkId, name: &str) -> Option<LinkId> {
        if !self.is_active_folder(parent) || self.child(parent, name).is_some() {
            return None;
        }
        let link = self.new_link();
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent: parent.clone(),
                name: name.to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::Folder,
                readability: Readability::Readable,
            },
        );
        self.record(EventKind::Create, &link);
        Some(link)
    }

    /// A new folder at `path`; `None` if its parent is missing or the name taken.
    pub fn create_folder_at(&mut self, path: &[&str]) -> Option<LinkId> {
        let (parent, name) = Self::split(path)?;
        let parent = self.link_at(parent)?;
        self.create_folder_in(&parent, name)
    }

    /// A new file named `name` in `parent`, or a new revision of the file there.
    pub fn write_file_in(&mut self, parent: &LinkId, name: &str, content: &[u8]) -> Option<LinkId> {
        let revision = self.new_revision();
        if let Some(link) = self.child(parent, name) {
            let node = self.nodes.get_mut(&link)?;
            let MemoryRemoteKind::File { revisions } = &mut node.kind else {
                return None;
            };
            revisions.push((revision, content.to_vec()));
            self.record(EventKind::Update, &link);
            return Some(link);
        }
        if !self.is_active_folder(parent) {
            return None;
        }
        let link = self.new_link();
        self.nodes.insert(
            link.clone(),
            MemoryRemoteNode {
                parent: parent.clone(),
                name: name.to_owned(),
                trashed: false,
                kind: MemoryRemoteKind::File {
                    revisions: vec![(revision, content.to_vec())],
                },
                readability: Readability::Readable,
            },
        );
        self.record(EventKind::Create, &link);
        Some(link)
    }

    /// A new file at `path`, or a new revision of the file there.
    pub fn write_file_at(&mut self, path: &[&str], content: &[u8]) -> Option<LinkId> {
        let (parent_path, name) = Self::split(path)?;
        let parent = self.link_at(parent_path)?;
        self.write_file_in(&parent, name, content)
    }

    /// Moves or renames `link` to `name` in the active folder `parent` (anywhere in the volume).
    pub fn move_link(&mut self, link: &LinkId, parent: &LinkId, name: &str) -> bool {
        if !self.is_active_folder(parent)
            || self.child(parent, name).is_some()
            || self.is_below(parent, link)
        {
            return false;
        }
        let Some(node) = self.nodes.get_mut(link) else {
            return false;
        };
        node.parent = parent.clone();
        name.clone_into(&mut node.name);
        self.record(EventKind::UpdateMetadata, link);
        true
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
        self.move_link(&link, &parent, name)
    }

    /// To the trash.
    pub fn trash_link(&mut self, link: &LinkId) -> bool {
        let Some(node) = self.nodes.get_mut(link) else {
            return false;
        };
        node.trashed = true;
        self.record(EventKind::UpdateMetadata, link);
        true
    }

    /// To the trash.
    pub fn trash_at(&mut self, path: &[&str]) -> bool {
        self.link_at(path)
            .is_some_and(|link| self.trash_link(&link))
    }

    /// Back from the trash, where it was (refused if the name is taken there meanwhile).
    pub fn restore_link(&mut self, link: &LinkId) -> bool {
        let Some(node) = self.nodes.get(link) else {
            return false;
        };
        if !node.trashed
            || self
                .child(&node.parent.clone(), &node.name.clone())
                .is_some()
        {
            return false;
        }
        if let Some(node) = self.nodes.get_mut(link) {
            node.trashed = false;
        }
        // The real server's type for a restore (`docs/protocol/07-events.md § Pitfalls of the
        // service`, I10).
        self.record(EventKind::UpdateMetadata, link);
        true
    }

    /// Deleted for good, with everything below it: one `Delete` event, for `link` alone.
    pub fn delete_link(&mut self, link: &LinkId) -> bool {
        if !self.nodes.contains_key(link) {
            return false;
        }
        let below: Vec<LinkId> = self
            .nodes
            .keys()
            .filter(|candidate| self.is_below(candidate, link))
            .cloned()
            .collect();
        for gone in below {
            self.nodes.remove(&gone);
        }
        self.record(EventKind::Delete, link);
        true
    }

    /// Its name no longer decrypts (an `Update` event, as a rename would give).
    pub fn spoil_name(&mut self, link: &LinkId) -> bool {
        let Some(node) = self.nodes.get_mut(link) else {
            return false;
        };
        node.readability = Readability::Undecryptable;
        self.record(EventKind::UpdateMetadata, link);
        true
    }

    /// The synced folder itself is trashed (or back): what the root guard reads.
    pub fn set_root_status(&mut self, status: RemoteRootStatus) {
        self.root_status = status;
        self.record(EventKind::UpdateMetadata, &self.root.clone());
    }

    /// The volume the drive says it is on.
    pub fn set_volume(&mut self, volume: &str) {
        volume.clone_into(&mut self.volume.0);
    }

    /// Runs `change` without recording its events: a change the stream does not describe.
    pub fn without_events(&mut self, change: impl FnOnce(&mut Self)) {
        self.recording = Recording::Off;
        change(self);
        self.recording = Recording::On;
    }

    /// Whether the changes from now on leave events.
    pub fn set_recording(&mut self, recording: Recording) {
        self.recording = recording;
    }

    /// An event of the test's own making.
    pub fn push_event(&mut self, kind: EventKind, link: Option<LinkId>) {
        self.push_entry(Some(RemoteEvent { kind, link }));
    }

    /// The cursor moves on with no event.
    pub fn advance_silently(&mut self) {
        self.push_entry(None);
    }

    /// Every cursor handed out so far is forgotten: the next request from one gets `Refresh`.
    pub fn forget_cursors(&mut self) {
        self.push_entry(None);
        self.first_kept = self.journal.len().saturating_sub(1);
    }

    pub fn set_page_size(&mut self, size: usize) {
        self.page_size = size.max(1);
    }

    pub fn set_page_order(&mut self, order: PageOrder) {
        self.order = order;
    }

    pub fn set_repetition(&mut self, repetition: Repetition) {
        self.repetition = repetition;
    }

    /// The next request for events does this instead of answering.
    pub fn push_stream_fault(&mut self, fault: StreamFault) {
        self.stream_faults.push_back(fault);
    }

    /// Both event requests answer code 2501 from now on.
    pub fn make_stream_unavailable(&mut self) {
        self.stream_unavailable = true;
    }

    /// Every fault of the stream and of the reads is lifted: pages as recorded, once each.
    pub fn clear_faults(&mut self) {
        self.order = PageOrder::AsRecorded;
        self.repetition = Repetition::Once;
        self.stream_faults.clear();
        self.stream_unavailable = false;
        self.read_failures = 0;
        self.stale_reads = 0;
        self.mishap = None;
    }

    /// The drive reads the time from the test's clock.
    pub fn share_time(&mut self, time: Rc<Cell<i64>>) {
        self.time = time;
    }

    /// Reads by ID see each change only `seconds` after it was made, as Proton's replicas may;
    /// the drive tells the client to wait `delay` before reading what an event marks.
    pub fn set_read_lag(&mut self, seconds: i64, delay: DelaySeconds) {
        self.read_lag = seconds;
        self.read_delay = delay;
        self.history = vec![(i64::MIN, self.nodes.clone())];
    }

    /// The next `count` reads by ID fail.
    pub fn fail_reads(&mut self, count: u32) {
        self.read_failures = count;
    }

    /// Keeps the volume as it is now, for [`MemoryDrive::serve_remembered`].
    pub fn remember_state(&mut self) {
        self.remembered = self.nodes.clone();
    }

    /// The next `count` reads by ID answer from the remembered volume: reads that lag behind
    /// the writes.
    pub fn serve_remembered(&mut self, count: u32) {
        self.stale_reads = count;
    }

    /// The next write is refused, and does nothing.
    pub fn fail_next_write(&mut self) {
        self.mishap = Some(Mishap::Fail);
    }

    /// The next write is done, but its answer is lost.
    pub fn lose_next_answer(&mut self) {
        self.mishap = Some(Mishap::LoseAnswer);
    }

    /// Proton stops answering during the next write (or download): see `Mishap::CutOff`.
    pub fn cut_off_next_write(&mut self) {
        self.mishap = Some(Mishap::CutOff);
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

    /// The active file `link`.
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

    /// The fault the next request for events meets, if any; `Ok(true)`: answer a stuck page.
    fn stream_fault(&mut self) -> Result<bool, EventsError> {
        self.requests.events += 1;
        if self.stream_unavailable {
            return Err(EventsError::VolumeUnavailable);
        }
        match self.stream_faults.pop_front() {
            None => Ok(false),
            Some(StreamFault::Fail) => Err(EventsError::Unreachable("no answer".to_owned())),
            Some(StreamFault::RefuseCursor) => Err(EventsError::CursorRefused),
            Some(StreamFault::StuckMore) => Ok(true),
        }
    }

    /// The nodes reads by ID answer from now (an older copy while they lag).
    fn readable_nodes(&mut self) -> BTreeMap<LinkId, MemoryRemoteNode> {
        if self.stale_reads > 0 {
            self.stale_reads -= 1;
            return self.remembered.clone();
        }
        if self.read_lag > 0 {
            let visible = self.time.get().saturating_sub(self.read_lag);
            if let Some((_, nodes)) = self.history.iter().rev().find(|(at, _)| *at <= visible) {
                return nodes.clone();
            }
        }
        self.nodes.clone()
    }

    fn placement_in(
        &self,
        nodes: &BTreeMap<LinkId, MemoryRemoteNode>,
        link: &LinkId,
    ) -> Option<Placement> {
        if *link == self.my_files {
            return Some(Placement {
                parent: None,
                state: PlacementState::Active,
            });
        }
        if *link == self.root {
            return Some(Placement {
                parent: Some(self.my_files.clone()),
                state: match self.root_status {
                    RemoteRootStatus::Trashed => PlacementState::Trashed,
                    RemoteRootStatus::Active
                    | RemoteRootStatus::OutsideMyFiles
                    | RemoteRootStatus::Missing => PlacementState::Active,
                },
            });
        }
        let node = nodes.get(link)?;
        Some(Placement {
            parent: Some(node.parent.clone()),
            state: if node.trashed {
                PlacementState::Trashed
            } else {
                PlacementState::Active
            },
        })
    }
}

impl RemoteDrive for MemoryDrive {
    fn read_delay(&self) -> DelaySeconds {
        self.read_delay
    }

    fn observe_root(&mut self) -> Result<RemoteRootObservation, ObserveRootError> {
        Ok(RemoteRootObservation {
            volume: self.volume.clone(),
            link: self.root.clone(),
            status: self.root_status,
        })
    }

    fn root_authenticity(&self) -> Authenticity {
        Authenticity::Verified
    }

    fn latest_event(&mut self) -> Result<EventCursor, LatestEventError> {
        self.requests.events += 1;
        if self.stream_unavailable {
            return Err(LatestEventError::VolumeUnavailable);
        }
        self.journal
            .last()
            .map(|entry| EventCursor(entry.id.clone()))
            .ok_or_else(|| LatestEventError::Failed("empty journal".to_owned()))
    }

    fn events_since(&mut self, cursor: &EventCursor) -> Result<EventPage, EventsError> {
        if self.stream_fault()? {
            return Ok(EventPage::Events {
                events: Vec::new(),
                next: cursor.clone(),
                pagination: Pagination::More,
            });
        }
        let kept = self.journal.get(self.first_kept..).unwrap_or_default();
        let Some(position) = kept.iter().position(|entry| entry.id == cursor.0) else {
            return Ok(EventPage::Refresh {
                latest: EventCursor(
                    self.journal
                        .last()
                        .map(|entry| entry.id.clone())
                        .unwrap_or_default(),
                ),
            });
        };
        let after = kept.get(position + 1..).unwrap_or_default();
        let page: Vec<&Entry> = after.iter().take(self.page_size).collect();
        let next = page
            .last()
            .map_or_else(|| cursor.clone(), |entry| EventCursor(entry.id.clone()));
        let mut events: Vec<RemoteEvent> = Vec::new();
        for event in page.iter().filter_map(|entry| entry.event.as_ref()) {
            events.push(event.clone());
            if self.repetition == Repetition::Twice {
                events.push(event.clone());
            }
        }
        if self.order == PageOrder::Reversed {
            events.reverse();
        }
        Ok(EventPage::Events {
            events,
            next,
            pagination: if after.len() > page.len() {
                Pagination::More
            } else {
                Pagination::Last
            },
        })
    }

    fn read_nodes(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, ReadNode>, ReadNodesError> {
        self.requests.reads += 1;
        if self.read_failures > 0 {
            self.read_failures -= 1;
            return Err(ReadNodesError::Unreachable("no answer".to_owned()));
        }
        let nodes = self.readable_nodes();
        Ok(links
            .iter()
            .filter_map(|link| {
                let placement = self.placement_in(&nodes, link)?;
                let state = match placement.state {
                    PlacementState::Trashed => ReadState::Trashed,
                    PlacementState::Draft => ReadState::Draft,
                    PlacementState::Active => {
                        let Some(node) = nodes.get(link) else {
                            return Some((
                                link.clone(),
                                ReadNode {
                                    parent: placement.parent,
                                    state: ReadState::Active {
                                        name: MirrorName::Undecryptable,
                                        kind: MirrorKind::Folder(Completeness::Complete),
                                        authenticity: Authenticity::Verified,
                                    },
                                },
                            ));
                        };
                        // As on Proton: only what is below the synced folder is decrypted.
                        let name = if node.readability == Readability::Readable
                            && self.is_below_root_in(&nodes, link)
                        {
                            MirrorName::Decrypted(node.name.clone())
                        } else {
                            MirrorName::Undecryptable
                        };
                        let kind = match &node.kind {
                            MemoryRemoteKind::Folder => MirrorKind::Folder(Completeness::Complete),
                            MemoryRemoteKind::File { revisions } => {
                                let (revision, content) = revisions.last()?;
                                MirrorKind::File(MirrorFile {
                                    revision: revision.clone(),
                                    previous_revision: None,
                                    size: u64::try_from(content.len()).ok().map(FileSize),
                                    sha1: Some(sha1_of(content)),
                                })
                            }
                        };
                        ReadState::Active {
                            name,
                            kind,
                            authenticity: Authenticity::Verified,
                        }
                    }
                };
                Some((
                    link.clone(),
                    ReadNode {
                        parent: placement.parent,
                        state,
                    },
                ))
            })
            .collect())
    }

    fn read_placements(
        &mut self,
        links: &[LinkId],
    ) -> Result<HashMap<LinkId, Placement>, ReadPlacementsError> {
        self.requests.reads += 1;
        if self.read_failures > 0 {
            self.read_failures -= 1;
            return Err(ReadPlacementsError::Unreachable("no answer".to_owned()));
        }
        let nodes = self.readable_nodes();
        Ok(links
            .iter()
            .filter_map(|link| Some((link.clone(), self.placement_in(&nodes, link)?)))
            .collect())
    }

    fn list_children(&mut self, folder: &LinkId) -> Result<Vec<LinkId>, ListChildrenError> {
        self.requests.listings += 1;
        if !self.is_active_folder(folder) {
            return Err(ListChildrenError::NotFound);
        }
        Ok(self
            .nodes
            .iter()
            .filter(|(_, node)| node.parent == *folder && !node.trashed)
            .map(|(link, _)| link.clone())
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
        let Some(link) = self.create_folder_in(&at.parent, at.name.as_str()) else {
            return Err(CreateFolderError::Changed);
        };
        match mishap {
            Some(Mishap::LoseAnswer) => Err(CreateFolderError::Failed("answer lost".to_owned())),
            Some(Mishap::CutOff) => Err(CreateFolderError::Unreachable("no answer".to_owned())),
            Some(Mishap::Fail) | None => Ok(link),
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
        match mishap {
            Some(Mishap::Fail) => return Err(UploadError::Failed("injected failure".to_owned())),
            Some(Mishap::CutOff) => return Err(UploadError::Unreachable("no answer".to_owned())),
            Some(Mishap::LoseAnswer) | None => {}
        }
        let sha1 = sha1_of(&content);
        let Some(link) = self.write_file_in(&at.parent, at.name.as_str(), &content) else {
            return Err(UploadError::Changed);
        };
        let revision = self
            .active_file(&link)
            .map(|(_, revision)| revision.clone())
            .ok_or_else(|| UploadError::Failed("the file vanished".to_owned()))?;
        match mishap {
            Some(Mishap::LoseAnswer) => Err(UploadError::Unconfirmed("answer lost".to_owned())),
            Some(Mishap::Fail | Mishap::CutOff) | None => Ok(UploadedFile {
                link,
                revision,
                sha1,
            }),
        }
    }

    fn upload_revision(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        expected: &RevisionId,
        source: &mut dyn Read,
        size: FileSize,
        _modified: ModificationTime,
    ) -> Result<UploadedRevision, UploadRevisionError> {
        // Like Proton: a rename does not matter, a move does.
        let Some((_, active)) = self
            .active_file(link)
            .filter(|(node, _)| node.parent == *parent)
        else {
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
        match mishap {
            Some(Mishap::Fail) => {
                return Err(UploadRevisionError::Failed("injected failure".to_owned()));
            }
            Some(Mishap::CutOff) => {
                return Err(UploadRevisionError::Unreachable("no answer".to_owned()));
            }
            Some(Mishap::LoseAnswer) | None => {}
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
        self.record(EventKind::Update, link);
        match mishap {
            Some(Mishap::LoseAnswer) => {
                Err(UploadRevisionError::Unconfirmed("answer lost".to_owned()))
            }
            Some(Mishap::Fail | Mishap::CutOff) | None => Ok(UploadedRevision { revision, sha1 }),
        }
    }

    fn download(
        &mut self,
        link: &LinkId,
        parent: &LinkId,
        revision: &RevisionId,
        destination: &mut dyn Write,
    ) -> Result<Downloaded, DownloadError> {
        // Like Proton: a rename does not matter, a move does.
        let Some((node, active)) = self
            .active_file(link)
            .filter(|(node, _)| node.parent == *parent)
        else {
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
        match self.take_mishap() {
            Some(Mishap::CutOff) => return Err(DownloadError::Unreachable("no answer".to_owned())),
            Some(Mishap::Fail | Mishap::LoseAnswer) => {
                return Err(DownloadError::Failed("injected failure".to_owned()));
            }
            None => {}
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
        self.move_link(link, &to.parent, to.name.as_str());
        match mishap {
            Some(Mishap::LoseAnswer) => Err(MoveError::Failed("answer lost".to_owned())),
            Some(Mishap::CutOff) => Err(MoveError::Unreachable("no answer".to_owned())),
            Some(Mishap::Fail) | None => Ok(()),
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
        self.trash_link(link);
        match mishap {
            Some(Mishap::LoseAnswer) => Err(TrashError::Unconfirmed("answer lost".to_owned())),
            Some(Mishap::CutOff) => Err(TrashError::Unreachable("no answer".to_owned())),
            Some(Mishap::Fail) | None => Ok(()),
        }
    }
}
