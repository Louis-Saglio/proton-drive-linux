//! The event stream of the fake volume (docs/protocol/07-events.md § Endpoints to § Guarantees).
//!
//! The journal is not written by each route: it is the difference between the Drive before and
//! after anything changes it (a request, or a test's `change_drive`), one light (v2) event per
//! link that changed, the way the real server describes changes ([V] `driveTypes.ts:4335-4366`,
//! [O] osirison's capture, docs/protocol/07-events.md § Captured page):
//!
//! - a committed node that appears: `Create` (1) — a draft produces nothing ([V] the event only
//!   exists after the commit, docs/protocol/07-events.md § Semantics);
//! - a node that goes to the trash: `UpdateMetadata` (3) with `IsTrashed`; restored from it:
//!   `UpdateMetadata` (3) too ([V] the real server's type for a restore);
//! - a new revision: `Update` (2); a rename or a move: `UpdateMetadata` (3), `ParentLinkID` the
//!   new parent;
//! - a committed node that disappears (deleted for good): `Delete` (0);
//! - **one event per link**: the descendants of a trashed, restored or moved folder get none
//!   ([O] docs/protocol/07-events.md § Subtrees).
//!
//! Event IDs are opaque and unordered, as the real ones are ([O] docs/protocol/07-events.md §
//! Captured page). What a test can make the stream do: pages of a chosen size (`More`), a forgotten
//! cursor (`Refresh`), an advance with no event, every event twice, the events of a page in reverse
//! order, a cursor refused with 2061, a stream no longer accessible (2501), and raw events (unknown
//! type, no link).

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::drive::{FakeDrive, FakeLink};

/// Events per page unless a test says otherwise. [S] The real page size is not documented.
pub const DEFAULT_EVENTS_PAGE_SIZE: usize = 50;

/// One event as the stream gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeEvent {
    /// 0 delete, 1 create, 2 update, 3 update metadata; anything else for a test.
    pub kind: i64,
    /// `None`: an event without `Link`.
    pub link_id: Option<String>,
    pub parent_link_id: Option<String>,
    pub trashed: bool,
}

struct Entry {
    id: String,
    /// `None`: an advance with nothing the user may see (docs/protocol/07-events.md § Guarantees,
    /// row "Empty advance").
    event: Option<FakeEvent>,
}

/// How a page gives its events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    AsRecorded,
    /// Every event twice.
    Duplicated,
    /// The events of each page in reverse order.
    Reversed,
    Both,
}

/// What the stream answers, faults aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Service {
    Normal,
    /// Code 2061 for every cursor.
    RefusingCursors,
    /// Code 2501 on both routes.
    Unavailable,
}

/// What the stream of the volume holds, and how it misbehaves.
pub(crate) struct Journal {
    /// Each link as the stream last described it.
    seen: HashMap<String, Seen>,
    entries: Vec<Entry>,
    /// Entries before this index are forgotten: a cursor among them gets `Refresh`.
    first_kept: usize,
    next_serial: u64,
    pub(crate) page_size: usize,
    pub(crate) delivery: Delivery,
    pub(crate) service: Service,
}

/// What of a link changes the stream (its key material and timestamps do not).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    parent: Option<String>,
    state: i64,
    name_hash: Option<String>,
    revision: Option<String>,
    /// A file without an active revision: an upload in progress, invisible to the stream.
    draft: bool,
}

fn seen(link: &FakeLink) -> Seen {
    let revision = link
        .file
        .as_ref()
        .and_then(|file| file.active_revision.as_ref())
        .map(|revision| revision.revision_id.clone());
    Seen {
        parent: link.parent_link_id.clone(),
        state: link.state,
        name_hash: link.name_hash.clone(),
        draft: link.is_draft(),
        revision,
    }
}

/// Whether `link` is still what `old` saw, compared without copying anything: the Drive is
/// compared after every write, and a tree of 50 000 links must not be copied each time.
fn unchanged(old: &Seen, link: &FakeLink) -> bool {
    let revision = link
        .file
        .as_ref()
        .and_then(|file| file.active_revision.as_ref())
        .map(|revision| revision.revision_id.as_str());
    old.state == link.state
        && old.parent.as_deref() == link.parent_link_id.as_deref()
        && old.name_hash.as_deref() == link.name_hash.as_deref()
        && old.revision.as_deref() == revision
        && old.draft == link.is_draft()
}

impl Journal {
    /// The stream of `drive` as it is now: its links are the starting point, not events.
    pub(crate) fn new(drive: Option<&FakeDrive>) -> Self {
        let mut journal = Self {
            seen: drive.map_or_else(HashMap::new, |drive| {
                drive
                    .links
                    .iter()
                    .map(|link| (link.link_id.clone(), seen(link)))
                    .collect()
            }),
            entries: Vec::new(),
            first_kept: 0,
            next_serial: 0,
            page_size: DEFAULT_EVENTS_PAGE_SIZE,
            delivery: Delivery::AsRecorded,
            service: Service::Normal,
        };
        // The stream already has a latest event when the client first asks.
        journal.push(None);
        journal
    }

    fn push(&mut self, event: Option<FakeEvent>) {
        self.next_serial += 1;
        let digest = sha2::Sha256::digest(format!("fake-event-{}", self.next_serial));
        let id = URL_SAFE_NO_PAD.encode(digest.get(..16).unwrap_or_default());
        self.entries.push(Entry { id, event });
    }

    pub(crate) fn push_event(&mut self, event: FakeEvent) {
        self.push(Some(event));
    }

    pub(crate) fn advance_silently(&mut self) {
        self.push(None);
    }

    /// Every cursor handed out so far is forgotten.
    pub(crate) fn forget_cursors(&mut self) {
        self.advance_silently();
        self.first_kept = self.entries.len().saturating_sub(1);
    }

    /// The events that turn the Drive as last recorded into what `drive` is now. Called after
    /// anything that may have changed it.
    pub(crate) fn record(&mut self, drive: Option<&FakeDrive>) {
        let links = drive.map_or(&[][..], |drive| drive.links.as_slice());
        let mut events = Vec::new();
        for link in links {
            let old = self.seen.get(&link.link_id);
            if old.is_some_and(|old| unchanged(old, link)) {
                continue;
            }
            let now = seen(link);
            let kind = match old {
                _ if now.draft => None,
                None => (now.state == 1).then_some(1),
                Some(old) if old.draft => (now.state == 1).then_some(1),
                // [V] Trashed and restored alike: `UpdateMetadata` (real account).
                Some(old) if old.state != now.state => Some(3),
                Some(old) if old.revision != now.revision => Some(2),
                Some(old) if old.parent != now.parent || old.name_hash != now.name_hash => Some(3),
                Some(_) => None,
            };
            if let Some(kind) = kind {
                events.push(FakeEvent {
                    kind,
                    link_id: Some(link.link_id.clone()),
                    parent_link_id: link.parent_link_id.clone(),
                    trashed: link.state == 2,
                });
            }
            self.seen.insert(link.link_id.clone(), now);
        }
        // Links deleted for good: rare, so only then is the whole Drive looked up.
        if self.seen.len() > links.len() {
            let present: HashSet<&str> = links.iter().map(|link| link.link_id.as_str()).collect();
            let gone: Vec<String> = self
                .seen
                .keys()
                .filter(|id| !present.contains(id.as_str()))
                .cloned()
                .collect();
            for id in gone {
                if self.seen.remove(&id).is_some_and(|old| !old.draft) {
                    events.push(FakeEvent {
                        kind: 0,
                        link_id: Some(id),
                        parent_link_id: None,
                        trashed: false,
                    });
                }
            }
        }
        for event in events {
            self.push_event(event);
        }
    }

    fn latest(&self) -> &str {
        self.entries.last().map_or("", |entry| entry.id.as_str())
    }
}

/// Why the stream gives no latest event; the route says it in HTTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LatestReplyError {
    /// The volume's events are gone (2501).
    Unavailable,
}

impl Journal {
    /// `GET drive/volumes/{volume}/events/latest`.
    pub(crate) fn latest_reply(&self) -> Result<Value, LatestReplyError> {
        if self.service == Service::Unavailable {
            return Err(LatestReplyError::Unavailable);
        }
        Ok(json!({ "Code": 1000, "EventID": self.latest() }))
    }
}

/// Why the stream gives no page of events; the route says it in HTTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageReplyError {
    /// The volume's events are gone (2501).
    Unavailable,
    /// Every cursor is refused (2061).
    CursorRefused,
}

impl Journal {
    /// `GET drive/v2/volumes/{volume}/events/{cursor}`.
    pub(crate) fn page_reply(&self, cursor: &str) -> Result<Value, PageReplyError> {
        match self.service {
            Service::Unavailable => return Err(PageReplyError::Unavailable),
            Service::RefusingCursors => return Err(PageReplyError::CursorRefused),
            Service::Normal => {}
        }
        let kept = self.entries.get(self.first_kept..).unwrap_or_default();
        let Some(position) = kept.iter().position(|entry| entry.id == cursor) else {
            // [V] "Will be latest/newest-event-id if requested last-event-id does not exist",
            // with `Refresh` (`driveTypes.ts:4352-4357`).
            return Ok(json!({
                "Code": 1000, "EventID": self.latest(), "More": false, "Refresh": true,
                "Events": [], "ConvertibleExternalInvitations": [], "DisableSdkQuotaChecks": false,
            }));
        };
        let after = kept.get(position + 1..).unwrap_or_default();
        let page: Vec<&Entry> = after.iter().take(self.page_size).collect();
        let next = page.last().map_or(cursor, |entry| entry.id.as_str());
        let more = after.len() > page.len();
        let mut events: Vec<Value> = Vec::new();
        for entry in &page {
            let Some(event) = &entry.event else {
                continue;
            };
            let value = match &event.link_id {
                None => json!({ "EventID": entry.id, "EventType": event.kind }),
                Some(link_id) => json!({
                    "EventID": entry.id,
                    "EventType": event.kind,
                    "Link": {
                        "LinkID": link_id,
                        "ParentLinkID": event.parent_link_id,
                        "IsShared": false,
                        "IsTrashed": event.trashed,
                    },
                }),
            };
            events.push(value.clone());
            if matches!(self.delivery, Delivery::Duplicated | Delivery::Both) {
                events.push(value);
            }
        }
        if matches!(self.delivery, Delivery::Reversed | Delivery::Both) {
            events.reverse();
        }
        Ok(json!({
            "Code": 1000, "EventID": next, "More": more, "Refresh": false, "Events": events,
            "ConvertibleExternalInvitations": [], "DisableSdkQuotaChecks": false,
        }))
    }

    /// Every event recorded so far, oldest first (forgotten ones included).
    pub(crate) fn events(&self) -> Vec<FakeEvent> {
        self.entries
            .iter()
            .filter_map(|entry| entry.event.clone())
            .collect()
    }
}
