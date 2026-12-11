//! The event stream of a Drive volume (docs/protocol/07-events.md § Endpoints to § Guarantees): its
//! latest event, and the light (v2) events after a cursor.
//!
//! An event only says "this link changed" (no name, no revision, no author): the caller reads the
//! node by ID to know what became of it. The cursor is the client's, so a page may be read again
//! from the same cursor (at least once by construction). Event IDs are opaque and unordered: they
//! are only ever stored and sent back.

use serde::Deserialize;
use serde::de::Deserializer;

use crate::api::{ApiCode, Method, Route, RouteRefused, SendError};
use crate::ids::{EventId, LinkId, VolumeId};
use crate::session::{AuthenticatedClient, RequestError};

/// What an event says happened to its link (`EventType`, docs/protocol/07-events.md § Event types).
/// The official clients draw almost nothing from it: the state read by ID decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// 0: deleted for good, **or** no longer visible to the user.
    Delete,
    /// 1: created (committed), or moved in.
    Create,
    /// 2: content (new revision) or restore.
    Update,
    /// 3: renamed, moved, trashed, restored.
    UpdateMetadata,
    /// A type this version of pdrive does not know.
    Unknown(i64),
}

impl EventKind {
    fn from_number(number: i64) -> Self {
        match number {
            0 => Self::Delete,
            1 => Self::Create,
            2 => Self::Update,
            3 => Self::UpdateMetadata,
            other => Self::Unknown(other),
        }
    }
}

/// One event of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeEvent {
    pub kind: EventKind,
    /// `None` when the event names no link pdrive can read: a change it cannot attribute.
    pub link: Option<LinkId>,
}

/// Whether the server has more events after this page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pagination {
    More,
    Last,
}

/// What `events/{cursor}` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventPage {
    /// The events after the cursor, and the cursor to ask from next (which may differ from the one
    /// asked even when `events` is empty: an advance to remember, docs/protocol/07-events.md §
    /// Guarantees).
    Events {
        events: Vec<VolumeEvent>,
        next: EventId,
        pagination: Pagination,
    },
    /// The cursor no longer exists on the server (`Refresh`): everything is to be checked
    /// again, from `latest` on.
    Refresh { latest: EventId },
}

// ----- Wire format (`driveTypes.ts:4335-4366`, `:3959-3967`) -----

/// `More` and `Refresh` are booleans in v2 and `0`/`1` in v1: either is read.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Boolean(bool),
        Number(i64),
    }
    Ok(match Flag::deserialize(deserializer)? {
        Flag::Boolean(value) => value,
        Flag::Number(value) => value != 0,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawLatest {
    #[serde(rename = "EventID")]
    event_id: EventId,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPage {
    #[serde(default)]
    events: Vec<RawEvent>,
    #[serde(rename = "EventID")]
    event_id: EventId,
    #[serde(default, deserialize_with = "flag")]
    more: bool,
    #[serde(default, deserialize_with = "flag")]
    refresh: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawEvent {
    event_type: i64,
    #[serde(default)]
    link: Option<RawEventLink>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawEventLink {
    /// Read as text first: a malformed ID must make the event unattributable, not the page
    /// unreadable (a page refused whole would hold the cursor back forever).
    #[serde(rename = "LinkID", default)]
    link_id: Option<String>,
}

fn sent_failure(error: &RequestError) -> Option<&crate::api::ApiFailure> {
    match error {
        RequestError::Send(SendError::Api { failure, .. }) => Some(failure),
        RequestError::SessionExpired
        | RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_)
        | RequestError::Send(_) => None,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LatestEventError {
    /// `Code: 2501` (not a bare HTTP 404): the volume's events are no longer accessible.
    #[error("the volume's events are no longer accessible (Proton code 2501)")]
    VolumeUnavailable,
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Route(RouteRefused),
    // Deliberately without the parser's message: it may quote values of the response.
    #[error("unexpected response from events/latest (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
}

/// `GET drive/volumes/{volume}/events/latest`: the ID of the volume's latest event, the cursor
/// to keep **before** anything of the volume is listed (docs/protocol/07-events.md § Bootstrap).
pub fn latest_event(
    client: &AuthenticatedClient,
    volume: &VolumeId,
) -> Result<EventId, LatestEventError> {
    let route = Route::new(
        Method::Get,
        &format!("drive/volumes/{volume}/events/latest"),
    )
    .map_err(LatestEventError::Route)?;
    let body = client
        .request(&route, None)
        .map_err(|error| match sent_failure(&error) {
            Some(failure) if failure.code == Some(ApiCode::NotExists) && failure.status != 404 => {
                LatestEventError::VolumeUnavailable
            }
            _ => LatestEventError::Request(error),
        })?;
    let latest: RawLatest =
        serde_json::from_slice(&body).map_err(|error| LatestEventError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    Ok(latest.event_id)
}

#[derive(Debug, thiserror::Error)]
pub enum EventsSinceError {
    /// `Code: 2061`: the server cannot read this cursor. Like a `Refresh`, after reading the
    /// latest event again (docs/protocol/07-events.md § Errors).
    #[error("Proton does not recognize the event cursor (code 2061)")]
    CursorRefused,
    #[error("the volume's events are no longer accessible (Proton code 2501)")]
    VolumeUnavailable,
    #[error(transparent)]
    Request(RequestError),
    #[error(transparent)]
    Route(RouteRefused),
    #[error("unexpected response from events/{{id}} (line {line}, column {column})")]
    Unexpected { line: usize, column: usize },
}

/// `GET drive/v2/volumes/{volume}/events/{cursor}`: one page of events after `cursor`.
pub fn events_since(
    client: &AuthenticatedClient,
    volume: &VolumeId,
    cursor: &EventId,
) -> Result<EventPage, EventsSinceError> {
    let route = Route::new(
        Method::Get,
        &format!("drive/v2/volumes/{volume}/events/{cursor}"),
    )
    .map_err(EventsSinceError::Route)?;
    let body = client
        .request(&route, None)
        .map_err(|error| match sent_failure(&error) {
            Some(failure) if failure.code == Some(ApiCode::InvalidId) => {
                EventsSinceError::CursorRefused
            }
            Some(failure) if failure.code == Some(ApiCode::NotExists) && failure.status != 404 => {
                EventsSinceError::VolumeUnavailable
            }
            _ => EventsSinceError::Request(error),
        })?;
    let page: RawPage =
        serde_json::from_slice(&body).map_err(|error| EventsSinceError::Unexpected {
            line: error.line(),
            column: error.column(),
        })?;
    if page.refresh {
        return Ok(EventPage::Refresh {
            latest: page.event_id,
        });
    }
    Ok(EventPage::Events {
        events: page
            .events
            .into_iter()
            .map(|event| VolumeEvent {
                kind: EventKind::from_number(event.event_type),
                link: event
                    .link
                    .and_then(|link| link.link_id)
                    .and_then(|id| LinkId::new(id).ok()),
            })
            .collect(),
        next: page.event_id,
        pagination: if page.more {
            Pagination::More
        } else {
            Pagination::Last
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_captured_from_a_real_account_is_read() {
        // A page captured by a third-party client (osirison, 2026-11-02, Apache-2.0):
        // docs/protocol/07-events.md § Captured page.
        let body = br#"{
          "Events": [
            { "EventID": "XjBkEFPgSWACqmqo2P1hbg", "EventType": 1,
              "Link": { "LinkID": "LlqrJsuOCxEzl0CAAroquYT2", "ParentLinkID": "GOFEby1gEiSABeGbi4Bcm_hd", "IsShared": false, "IsTrashed": false } },
            { "EventID": "LzxZxDE7CX5WqFj_pEChUA", "EventType": 1,
              "Link": { "LinkID": "WGk_tSUvJBJnMGw8R_POz5aZ", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } }
          ],
          "ConvertibleExternalInvitations": [],
          "EventID": "LzxZxDE7CX5WqFj_pEChUA",
          "More": false, "Refresh": false, "DisableSdkQuotaChecks": false, "Code": 1000
        }"#;
        let page: RawPage = serde_json::from_slice(body).unwrap();
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.event_id.as_str(), "LzxZxDE7CX5WqFj_pEChUA");
        assert!(!page.more && !page.refresh);
    }

    #[test]
    fn version_1_flags_and_minimal_pages_are_read() {
        let page: RawPage = serde_json::from_slice(
            br#"{ "Code": 1000, "EventID": "dernier", "More": 1, "Refresh": 0 }"#,
        )
        .unwrap();
        assert!(page.more && !page.refresh && page.events.is_empty());
        let page: RawPage =
            serde_json::from_slice(br#"{ "Code": 1000, "EventID": "dernier" }"#).unwrap();
        assert!(!page.more && !page.refresh);
    }

    #[test]
    fn an_event_without_a_readable_link_is_kept_unattributed() {
        let page: RawPage = serde_json::from_slice(
            br#"{ "EventID": "c", "Events": [
                { "EventType": 1 },
                { "EventType": 3, "Link": { "LinkID": "../x" } },
                { "EventType": 99, "Link": { "LinkID": "n1" } } ] }"#,
        )
        .unwrap();
        let links: Vec<Option<LinkId>> = page
            .events
            .into_iter()
            .map(|event| {
                event
                    .link
                    .and_then(|link| link.link_id)
                    .and_then(|id| LinkId::new(id).ok())
            })
            .collect();
        assert_eq!(
            links,
            vec![None, None, Some(LinkId::new("n1".to_owned()).unwrap())]
        );
        assert_eq!(EventKind::from_number(99), EventKind::Unknown(99));
    }
}
