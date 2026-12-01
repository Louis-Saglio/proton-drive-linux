//! The event stream of the volume, the children IDs of a folder and the reads by ID, against the
//! fake server (ticket 015, note 10).

#![cfg(test)]

mod common;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{FakeEvent, FakeProton, Fault, FileSpec};
use pdrive_proton::account::{AccountKeys, fetch_user_info, unlock_account_keys};
use pdrive_proton::drive::{
    DriveClient, MyFiles, NewName, NodeKind, NodeRead, NodeState, UnlockedFolder, list_children,
    open_my_files, read_nodes,
};
use pdrive_proton::events::{
    EventKind, EventPage, EventsSinceError, LatestEventError, Pagination, VolumeEvent,
    events_since, latest_event,
};
use pdrive_proton::ids::{EventId, LinkId};
use pdrive_proton::sandbox::Sandbox;
use pdrive_proton::session::AuthenticatedClient;

struct Opened {
    fake: FakeProton,
    client: AuthenticatedClient,
    account: AccountKeys,
    my_files: MyFiles,
}

fn open(build: impl FnOnce(&mut fake_proton::DriveBuilder)) -> Opened {
    let (user, _) = alice_with_drive_and_key(build);
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();
    let my_files = open_my_files(&client, &account).unwrap();
    Opened {
        fake,
        client,
        account,
        my_files,
    }
}

fn name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

impl Opened {
    fn drive(&self) -> DriveClient<'_> {
        DriveClient::new(
            &self.client,
            &self.account,
            &self.my_files,
            Sandbox::Unrestricted,
        )
    }

    fn root(&self) -> &UnlockedFolder {
        self.my_files.root()
    }

    fn latest(&self) -> EventId {
        latest_event(&self.client, self.my_files.volume()).unwrap()
    }

    fn page(&self, cursor: &EventId) -> EventPage {
        events_since(&self.client, self.my_files.volume(), cursor).unwrap()
    }

    /// Every event after `cursor`, page after page, and the last cursor.
    fn drain(&self, cursor: &EventId) -> (Vec<VolumeEvent>, EventId, usize) {
        let mut cursor = cursor.clone();
        let mut events = Vec::new();
        let mut pages = 0;
        loop {
            pages += 1;
            match self.page(&cursor) {
                EventPage::Events {
                    events: page,
                    next,
                    pagination,
                } => {
                    events.extend(page);
                    let same = next == cursor;
                    cursor = next;
                    if pagination == Pagination::Last || same {
                        return (events, cursor, pages);
                    }
                }
                EventPage::Refresh { .. } => panic!("unexpected refresh"),
            }
        }
    }
}

fn event(kind: EventKind, link: &LinkId) -> VolumeEvent {
    VolumeEvent {
        kind,
        link: Some(link.clone()),
    }
}

#[test]
fn each_change_comes_as_one_light_event_naming_its_link_and_nothing_more() {
    let opened = open(|_| {});
    let start = opened.latest();
    assert_eq!(
        opened.page(&start),
        EventPage::Events {
            events: Vec::new(),
            next: start.clone(),
            pagination: Pagination::Last
        }
    );
    let drive = opened.drive();
    let folder = drive.create_folder(opened.root(), &name("docs")).unwrap();
    let inner = drive
        .create_folder(folder.folder().unwrap(), &name("inner"))
        .unwrap();
    let renamed = drive
        .rename(folder.node(), opened.root(), &name("papers"))
        .unwrap();
    drive.trash(&[renamed.node()]).unwrap();
    let trashed = read_nodes(
        &opened.client,
        &opened.account,
        &opened.my_files,
        std::slice::from_ref(&renamed.node().link_id),
        &|_| Some(opened.root()),
    )
    .unwrap();
    let Some(NodeRead::Decoded(trashed)) = trashed.get(&renamed.node().link_id) else {
        panic!("the trashed folder is read");
    };
    assert_eq!(trashed.node().state, NodeState::Trashed);
    drive.restore(&[trashed.node()]).unwrap();

    let (events, last, _) = opened.drain(&start);

    let docs = &folder.node().link_id;
    // One event per change of the folder's own link; the folder inside it gets one for its
    // creation only, never for what happens to its parent (note 10 § 3.3). Rename, trash and
    // restore are all `UpdateMetadata`, as the real server sent them (ticket 016).
    assert_eq!(
        events,
        vec![
            event(EventKind::Create, docs),
            event(EventKind::Create, &inner.node().link_id),
            event(EventKind::UpdateMetadata, docs),
            event(EventKind::UpdateMetadata, docs),
            event(EventKind::UpdateMetadata, docs),
        ]
    );
    assert_eq!(opened.latest(), last);
    let (after, again, _) = opened.drain(&last);
    assert!(after.is_empty());
    assert_eq!(again, last);
}

#[test]
fn pages_follow_more_and_an_empty_advance_still_moves_the_cursor() {
    let opened = open(|_| {});
    opened.fake.set_events_page_size(2);
    let start = opened.latest();
    let drive = opened.drive();
    for index in 0..5 {
        drive
            .create_folder(opened.root(), &name(&format!("f{index}")))
            .unwrap();
    }
    let (events, last, pages) = opened.drain(&start);
    assert_eq!(events.len(), 5);
    assert_eq!(pages, 3);

    opened.fake.advance_events_silently();
    match opened.page(&last) {
        EventPage::Events {
            events,
            next,
            pagination,
        } => {
            assert!(events.is_empty());
            assert_ne!(next, last);
            assert_eq!(pagination, Pagination::Last);
            assert_eq!(next, opened.latest());
        }
        EventPage::Refresh { .. } => panic!("unexpected refresh"),
    }
}

#[test]
fn a_forgotten_cursor_asks_for_a_refresh_from_the_latest_event() {
    let opened = open(|_| {});
    let start = opened.latest();
    opened
        .drive()
        .create_folder(opened.root(), &name("a"))
        .unwrap();
    opened.fake.forget_event_cursors();
    assert_eq!(
        opened.page(&start),
        EventPage::Refresh {
            latest: opened.latest()
        }
    );
}

#[test]
fn refused_cursors_and_an_inaccessible_stream_are_told_apart_from_other_failures() {
    let opened = open(|_| {});
    let start = opened.latest();
    opened.fake.refuse_event_cursors();
    assert!(matches!(
        events_since(&opened.client, opened.my_files.volume(), &start),
        Err(EventsSinceError::CursorRefused)
    ));
    opened.fake.serve_events_normally();
    opened.fake.make_events_unavailable();
    assert!(matches!(
        events_since(&opened.client, opened.my_files.volume(), &start),
        Err(EventsSinceError::VolumeUnavailable)
    ));
    assert!(matches!(
        latest_event(&opened.client, opened.my_files.volume()),
        Err(LatestEventError::VolumeUnavailable)
    ));
}

#[test]
fn unknown_types_and_events_without_a_link_are_kept_for_the_caller_to_judge() {
    let opened = open(|_| {});
    let start = opened.latest();
    opened.fake.push_event(FakeEvent {
        kind: 99,
        link_id: Some("some-link".to_owned()),
        parent_link_id: None,
        trashed: false,
    });
    opened.fake.push_event(FakeEvent {
        kind: 1,
        link_id: None,
        parent_link_id: None,
        trashed: false,
    });
    let (events, _, _) = opened.drain(&start);
    assert_eq!(
        events,
        vec![
            event(
                EventKind::Unknown(99),
                &LinkId::new("some-link".to_owned()).unwrap()
            ),
            VolumeEvent {
                kind: EventKind::Create,
                link: None
            },
        ]
    );
}

#[test]
fn duplicated_and_reversed_pages_come_as_the_server_sends_them() {
    let opened = open(|_| {});
    let start = opened.latest();
    let drive = opened.drive();
    let a = drive.create_folder(opened.root(), &name("a")).unwrap();
    let b = drive.create_folder(opened.root(), &name("b")).unwrap();
    opened.fake.duplicate_events();
    opened.fake.reverse_event_pages();
    let (events, _, _) = opened.drain(&start);
    let b = &b.node().link_id;
    let a = &a.node().link_id;
    assert_eq!(
        events,
        vec![
            event(EventKind::Create, b),
            event(EventKind::Create, b),
            event(EventKind::Create, a),
            event(EventKind::Create, a),
        ]
    );
}

#[test]
fn children_ids_and_reads_by_id_decrypt_only_under_the_folders_given() {
    let mut file = String::new();
    let mut folder = String::new();
    let opened = open(|builder| {
        let root = builder.root();
        folder = builder.folder(&root, "docs").unwrap();
        file = builder
            .file(
                &folder,
                "a.txt",
                &FileSpec {
                    size: 3,
                    sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
                    modification_time: "2026-11-20T08:00:00.000Z".to_owned(),
                },
            )
            .unwrap();
    });
    let folder = LinkId::new(folder).unwrap();
    let file = LinkId::new(file).unwrap();
    let root = opened.root().link_id().clone();
    assert_eq!(
        list_children(&opened.client, opened.my_files.volume(), &root).unwrap(),
        vec![folder.clone()]
    );
    assert_eq!(
        list_children(&opened.client, opened.my_files.volume(), &folder).unwrap(),
        vec![file.clone()]
    );

    let gone = LinkId::new("never-existed".to_owned()).unwrap();
    let reads = read_nodes(
        &opened.client,
        &opened.account,
        &opened.my_files,
        &[folder.clone(), file.clone(), gone.clone()],
        &|parent| (*parent == root).then(|| opened.root()),
    )
    .unwrap();
    assert!(!reads.contains_key(&gone));
    let Some(NodeRead::Decoded(docs)) = reads.get(&folder) else {
        panic!("the folder under the given root is decrypted");
    };
    assert_eq!(docs.node().name.as_ref().unwrap().as_str(), "docs");
    assert!(docs.folder().is_some());
    let Some(NodeRead::Locked(locked)) = reads.get(&file) else {
        panic!("the file under a folder not given is only read");
    };
    assert_eq!(locked.parent.as_ref(), Some(&folder));
    assert_eq!(locked.kind, NodeKind::File);
    assert_eq!(locked.state, NodeState::Active);
    assert!(locked.revision.is_some());
}

#[test]
fn a_bare_404_is_a_plain_failure_not_an_inaccessible_volume() {
    let opened = open(|_| {});
    let start = opened.latest();
    opened
        .fake
        .push_fault(Fault::Status {
            status: 404,
            retry_after: None,
        })
        .unwrap();
    assert!(matches!(
        events_since(&opened.client, opened.my_files.volume(), &start),
        Err(EventsSinceError::Request(_))
    ));
    assert!(matches!(opened.page(&start), EventPage::Events { .. }));
}
