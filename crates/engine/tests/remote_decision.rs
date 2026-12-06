//! The decisions on remote events, one row of the table of `decide` at a time, and the pure
//! steps around them: ingestion, merge of marks, ancestry, a folder's examination, descendants.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::collections::HashMap;

use pdrive_engine::remote_decision::{
    ABSENCE_INTERVAL_SECONDS, Ancestry, Attribution, Authenticity, Decision, DelaySeconds,
    DirtyLine, DirtyReason, EventKind, Generation, LISTING_PENDING, MirrorFile, MirrorKind,
    MirrorName, MirrorNode, MirrorPresence, PATIENCE_SECONDS, Placement, PlacementState, ReadNode,
    ReadState, RemoteEvent, ScanDepth, Scope, Trust, UnixSeconds, ancestry, decide, descendants,
    examine, ingest, mark,
};
use pdrive_engine::{Completeness, LinkId, RemoteGone, RevisionId, Sha1Digest, UnknownReason};

const NOW: UnixSeconds = UnixSeconds(1_000_000);
const GENERATION: Generation = Generation(3);

fn link(name: &str) -> LinkId {
    LinkId(name.into())
}

fn line(name: &str, reason: DirtyReason) -> DirtyLine {
    mark(None, &link(name), reason, NOW, NOW)
}

fn file_kind(revision: &str, previous: Option<&str>) -> MirrorKind {
    MirrorKind::File(MirrorFile {
        revision: RevisionId(revision.into()),
        previous_revision: previous.map(|previous| RevisionId(previous.into())),
        size: None,
        sha1: Some(Sha1Digest([revision.len().try_into().unwrap(); 20])),
    })
}

fn folder_kind() -> MirrorKind {
    MirrorKind::Folder(Completeness::Complete)
}

fn known(name: &str, parent: &str, kind: MirrorKind, presence: MirrorPresence) -> MirrorNode {
    MirrorNode {
        link: link(name),
        parent: link(parent),
        name: MirrorName::Decrypted(name.to_owned()),
        kind,
        presence,
        seen_generation: Generation(1),
        authenticity: Authenticity::Verified,
    }
}

fn active(parent: &str, name: &str, kind: MirrorKind) -> ReadNode {
    ReadNode {
        parent: Some(link(parent)),
        state: ReadState::Active {
            name: MirrorName::Decrypted(name.to_owned()),
            kind,
            authenticity: Authenticity::Verified,
        },
    }
}

fn trashed(parent: &str) -> ReadNode {
    ReadNode {
        parent: Some(link(parent)),
        state: ReadState::Trashed,
    }
}

fn draft(parent: &str) -> ReadNode {
    ReadNode {
        parent: Some(link(parent)),
        state: ReadState::Draft,
    }
}

fn run(
    line: &DirtyLine,
    known: Option<&MirrorNode>,
    read: Option<&ReadNode>,
    scope: &Scope,
) -> Decision {
    decide(line, known, read, scope, NOW, GENERATION)
}

// ----- Absent from the answer -----

#[test]
fn an_unknown_node_announced_but_absent_is_read_again_then_given_up() {
    for reason in [
        DirtyReason::Created,
        DirtyReason::Updated,
        DirtyReason::Enumerated,
    ] {
        let mut line = line("n", reason);
        assert_eq!(
            run(&line, None, None, &Scope::Unsettled),
            Decision::Retry {
                at: NOW.plus(DelaySeconds(30))
            }
        );
        line.attempts = 2;
        assert_eq!(
            run(&line, None, None, &Scope::Unsettled),
            Decision::Retry {
                at: NOW.plus(DelaySeconds(120))
            }
        );
        line.first_seen = UnixSeconds(NOW.0 - PATIENCE_SECONDS.0);
        assert_eq!(run(&line, None, None, &Scope::Unsettled), Decision::GiveUp);
    }
}

#[test]
fn an_unknown_node_deleted_or_to_verify_and_absent_needs_nothing() {
    for reason in [DirtyReason::Deleted, DirtyReason::Verify] {
        assert_eq!(
            run(&line("n", reason), None, None, &Scope::Unsettled),
            Decision::Drop
        );
    }
    let gone = known(
        "n",
        "root",
        folder_kind(),
        MirrorPresence::Gone(RemoteGone::Trashed),
    );
    assert_eq!(
        run(
            &line("n", DirtyReason::Deleted),
            Some(&gone),
            None,
            &Scope::Unsettled
        ),
        Decision::Drop
    );
}

#[test]
fn a_known_node_is_gone_only_after_two_absences_at_least_thirty_seconds_apart() {
    for presence in [MirrorPresence::Active, MirrorPresence::Pending] {
        let node = known("n", "root", file_kind("r1", None), presence);
        let mut line = line("n", DirtyReason::Deleted);
        assert_eq!(
            run(&line, Some(&node), None, &Scope::Unsettled),
            Decision::AbsentOnce {
                at: NOW.plus(ABSENCE_INTERVAL_SECONDS)
            }
        );
        line.absent_since = Some(UnixSeconds(NOW.0 - 10));
        assert_eq!(
            run(&line, Some(&node), None, &Scope::Unsettled),
            Decision::Retry {
                at: UnixSeconds(NOW.0 + 20)
            }
        );
        line.absent_since = Some(UnixSeconds(NOW.0 - ABSENCE_INTERVAL_SECONDS.0));
        assert_eq!(
            run(&line, Some(&node), None, &Scope::Unsettled),
            Decision::Gone(RemoteGone::ConfirmedAbsent)
        );
    }
}

// ----- Drafts and the trash -----

#[test]
fn a_draft_is_a_read_that_lags_behind_the_commit() {
    let node = known("n", "root", file_kind("r1", None), MirrorPresence::Active);
    assert_eq!(
        run(
            &line("n", DirtyReason::Created),
            None,
            Some(&draft("root")),
            &Scope::Unsettled
        ),
        Decision::Retry {
            at: NOW.plus(DelaySeconds(30))
        }
    );
    assert_eq!(
        run(
            &line("n", DirtyReason::Verify),
            Some(&node),
            Some(&draft("root")),
            &Scope::Unsettled
        ),
        Decision::Retry {
            at: NOW.plus(DelaySeconds(30))
        }
    );
    assert_eq!(
        run(
            &line("n", DirtyReason::Verify),
            None,
            Some(&draft("root")),
            &Scope::Unsettled
        ),
        Decision::Drop
    );
}

#[test]
fn the_trash_is_a_verdict_for_a_known_node_and_nothing_for_another() {
    let node = known("n", "root", folder_kind(), MirrorPresence::Active);
    assert_eq!(
        run(
            &line("n", DirtyReason::Updated),
            Some(&node),
            Some(&trashed("root")),
            &Scope::Unsettled
        ),
        Decision::Gone(RemoteGone::Trashed)
    );
    assert_eq!(
        run(
            &line("n", DirtyReason::Updated),
            None,
            Some(&trashed("root")),
            &Scope::Unsettled
        ),
        Decision::Drop
    );
    let read = active("dir", "n", folder_kind());
    assert_eq!(
        run(
            &line("n", DirtyReason::Verify),
            Some(&node),
            Some(&read),
            &Scope::UnderTrash
        ),
        Decision::Gone(RemoteGone::Trashed)
    );
}

// ----- Scope -----

#[test]
fn a_node_out_of_the_synced_folder_left_it_if_known_and_is_foreign_otherwise() {
    let node = known("n", "root", folder_kind(), MirrorPresence::Active);
    let read = active("elsewhere", "n", folder_kind());
    assert_eq!(
        run(
            &line("n", DirtyReason::Updated),
            Some(&node),
            Some(&read),
            &Scope::Outside
        ),
        Decision::Gone(RemoteGone::LeftScope)
    );
    assert_eq!(
        run(
            &line("n", DirtyReason::Created),
            None,
            Some(&read),
            &Scope::Outside
        ),
        Decision::Drop
    );
}

#[test]
fn a_node_below_folders_the_mirror_lacks_waits_for_them() {
    let read = active("new-dir", "n", file_kind("r1", None));
    let scope = Scope::MissingAncestors(vec![link("new-dir")]);
    let mut line = line("n", DirtyReason::Created);
    assert_eq!(
        run(&line, None, Some(&read), &scope),
        Decision::AwaitAncestors {
            ancestors: vec![link("new-dir")],
            at: NOW
        }
    );
    line.attempts = 3;
    assert_eq!(
        run(&line, None, Some(&read), &scope),
        Decision::AwaitAncestors {
            ancestors: vec![link("new-dir")],
            at: NOW.plus(DelaySeconds(30))
        }
    );
    assert_eq!(
        run(&line, None, Some(&read), &Scope::Unsettled),
        Decision::Retry {
            at: NOW.plus(DelaySeconds(240))
        }
    );
}

// ----- Inside -----

#[test]
fn a_new_or_restored_node_inside_is_inserted_a_folder_with_its_content_still_to_list() {
    let read = active("root", "docs", folder_kind());
    let expected = MirrorNode {
        link: link("docs"),
        parent: link("root"),
        name: MirrorName::Decrypted("docs".to_owned()),
        kind: MirrorKind::Folder(Completeness::Unknown(UnknownReason(
            LISTING_PENDING.to_owned(),
        ))),
        presence: MirrorPresence::Active,
        seen_generation: GENERATION,
        authenticity: Authenticity::Verified,
    };
    assert_eq!(
        run(
            &line("docs", DirtyReason::Created),
            None,
            Some(&read),
            &Scope::Inside
        ),
        Decision::Upsert {
            node: expected.clone(),
            scan: Some(ScanDepth::Deep)
        }
    );
    let gone = known(
        "docs",
        "root",
        folder_kind(),
        MirrorPresence::Gone(RemoteGone::Trashed),
    );
    assert_eq!(
        run(
            &line("docs", DirtyReason::Updated),
            Some(&gone),
            Some(&read),
            &Scope::Inside
        ),
        Decision::Upsert {
            node: expected,
            scan: Some(ScanDepth::Deep)
        }
    );
    let file = active("root", "a.txt", file_kind("r1", Some("ignored")));
    let Decision::Upsert { node, scan: None } = run(
        &line("a.txt", DirtyReason::Created),
        None,
        Some(&file),
        &Scope::Inside,
    ) else {
        panic!("a new file is inserted");
    };
    assert_eq!(node.kind, file_kind("r1", None));
}

/// Proton is not expected to turn a file's link into a folder; if it
/// did, the folder is a new node whose children nobody listed, never a complete empty one.
#[test]
fn a_known_file_read_back_as_a_folder_is_a_new_folder_to_list() {
    let file = known(
        "thing",
        "root",
        file_kind("r1", None),
        MirrorPresence::Active,
    );
    assert_eq!(
        run(
            &line("thing", DirtyReason::Updated),
            Some(&file),
            Some(&active("root", "thing", folder_kind())),
            &Scope::Inside
        ),
        Decision::Upsert {
            node: MirrorNode {
                link: link("thing"),
                parent: link("root"),
                name: MirrorName::Decrypted("thing".to_owned()),
                kind: MirrorKind::Folder(Completeness::Unknown(UnknownReason(
                    LISTING_PENDING.to_owned(),
                ))),
                presence: MirrorPresence::Active,
                seen_generation: GENERATION,
                authenticity: Authenticity::Verified,
            },
            scan: Some(ScanDepth::Deep)
        }
    );
}

#[test]
fn a_known_node_as_the_mirror_has_it_is_only_seen_which_is_how_the_echo_is_absorbed() {
    let node = known(
        "a",
        "root",
        file_kind("r2", Some("r1")),
        MirrorPresence::Active,
    );
    let read = active("root", "a", file_kind("r2", None));
    assert_eq!(
        run(
            &line("a", DirtyReason::Updated),
            Some(&node),
            Some(&read),
            &Scope::Inside
        ),
        Decision::Seen { scan: None }
    );
    let folder = known("d", "root", folder_kind(), MirrorPresence::Active);
    let read = active("root", "d", folder_kind());
    assert_eq!(
        run(
            &line("d", DirtyReason::Updated),
            Some(&folder),
            Some(&read),
            &Scope::Inside
        ),
        Decision::Seen {
            scan: Some(ScanDepth::Shallow)
        }
    );
    assert_eq!(
        run(
            &line("d", DirtyReason::Verify),
            Some(&folder),
            Some(&read),
            &Scope::Inside
        ),
        Decision::Seen { scan: None }
    );
}

#[test]
fn a_move_a_rename_and_a_new_revision_update_the_mirror() {
    let node = known("a", "root", file_kind("r1", None), MirrorPresence::Active);
    let moved = active("dir", "b", file_kind("r1", None));
    let Decision::Upsert {
        node: updated,
        scan: None,
    } = run(
        &line("a", DirtyReason::Updated),
        Some(&node),
        Some(&moved),
        &Scope::Inside,
    )
    else {
        panic!("a move updates the mirror");
    };
    assert_eq!(updated.parent, link("dir"));
    assert_eq!(updated.name, MirrorName::Decrypted("b".to_owned()));
    let revised = active("root", "a", file_kind("r2", None));
    let Decision::Upsert { node: updated, .. } = run(
        &line("a", DirtyReason::Updated),
        Some(&node),
        Some(&revised),
        &Scope::Inside,
    ) else {
        panic!("a new revision updates the mirror");
    };
    assert_eq!(updated.kind, file_kind("r2", Some("r1")));
    let pending = known("a", "root", file_kind("r1", None), MirrorPresence::Pending);
    let same = active("root", "a", file_kind("r1", None));
    assert!(matches!(
        run(&line("a", DirtyReason::Verify), Some(&pending), Some(&same), &Scope::Inside),
        Decision::Upsert { node, .. } if node.presence == MirrorPresence::Active
    ));
}

#[test]
fn a_read_that_gives_back_the_previous_revision_is_stale_until_patience_runs_out() {
    let node = known(
        "a",
        "root",
        file_kind("r2", Some("r1")),
        MirrorPresence::Active,
    );
    let stale = active("root", "a", file_kind("r1", None));
    let mut line = line("a", DirtyReason::Updated);
    assert_eq!(
        run(&line, Some(&node), Some(&stale), &Scope::Inside),
        Decision::Retry {
            at: NOW.plus(DelaySeconds(30))
        }
    );
    line.first_seen = UnixSeconds(NOW.0 - PATIENCE_SECONDS.0);
    assert!(matches!(
        run(&line, Some(&node), Some(&stale), &Scope::Inside),
        Decision::Upsert { .. }
    ));
}

#[test]
fn an_undecryptable_name_is_kept_as_such_never_read_as_absent() {
    let node = known("a", "root", file_kind("r1", None), MirrorPresence::Active);
    let read = ReadNode {
        parent: Some(link("root")),
        state: ReadState::Active {
            name: MirrorName::Undecryptable,
            kind: file_kind("r1", None),
            authenticity: Authenticity::Verified,
        },
    };
    let Decision::Upsert { node: updated, .. } = run(
        &line("a", DirtyReason::Updated),
        Some(&node),
        Some(&read),
        &Scope::Inside,
    ) else {
        panic!("the mirror records the undecryptable name");
    };
    assert_eq!(updated.name, MirrorName::Undecryptable);
    assert_eq!(updated.presence, MirrorPresence::Active);
}

#[test]
fn a_folder_keeps_what_the_mirror_knows_of_its_children_unless_its_key_no_longer_opens() {
    let pending_listing = MirrorKind::Folder(Completeness::Unknown(UnknownReason(
        LISTING_PENDING.to_owned(),
    )));
    let node = known("d", "root", pending_listing.clone(), MirrorPresence::Active);
    let renamed = active("root", "e", folder_kind());
    let Decision::Upsert { node: updated, .. } = run(
        &line("d", DirtyReason::Updated),
        Some(&node),
        Some(&renamed),
        &Scope::Inside,
    ) else {
        panic!("a rename updates the mirror");
    };
    assert_eq!(updated.kind, pending_listing);
    let locked = MirrorKind::Folder(Completeness::Unknown(UnknownReason("key".to_owned())));
    let Decision::Upsert { node: updated, .. } = run(
        &line("d", DirtyReason::Updated),
        Some(&node),
        Some(&active("root", "d", locked.clone())),
        &Scope::Inside,
    ) else {
        panic!("a folder whose key fails says so");
    };
    assert_eq!(updated.kind, locked);
}

// ----- Ingestion and marks -----

#[test]
fn a_page_becomes_one_mark_per_link_and_a_change_without_a_link_loses_the_attribution() {
    let event = |kind, name: Option<&str>| RemoteEvent {
        kind,
        link: name.map(link),
    };
    let ingestion = ingest(&[
        event(EventKind::Create, Some("a")),
        event(EventKind::Delete, Some("b")),
        event(EventKind::UpdateMetadata, Some("a")),
        event(EventKind::Unknown, Some("c")),
        event(EventKind::Unknown, None),
        event(EventKind::Create, Some("a")),
    ]);
    assert_eq!(
        ingestion.marks,
        vec![
            (link("a"), DirtyReason::Updated),
            (link("b"), DirtyReason::Deleted),
            (link("c"), DirtyReason::Updated),
        ]
    );
    assert_eq!(ingestion.attribution, Attribution::Complete);
    assert_eq!(
        ingest(&[event(EventKind::Create, None)]).attribution,
        Attribution::Lost
    );
}

#[test]
fn marking_again_keeps_the_first_absence_the_strongest_reason_and_the_read_delay() {
    let mut first = line("a", DirtyReason::Verify);
    first.absent_since = Some(UnixSeconds(NOW.0 - 5));
    first.not_before = NOW.plus(DelaySeconds(25));
    first.attempts = 1;
    let later = UnixSeconds(NOW.0 + 3);
    // An event: its read waits for the read delay, the backoff starts again.
    let merged = mark(
        Some(&first),
        &link("a"),
        DirtyReason::Created,
        later,
        later.plus(DelaySeconds(3)),
    );
    assert_eq!(merged.reason, DirtyReason::Created);
    assert_eq!(merged.absent_since, first.absent_since);
    assert_eq!(merged.first_seen, first.first_seen);
    assert_eq!(merged.not_before, later);
    assert_eq!(merged.read_after, later.plus(DelaySeconds(3)));
    assert_eq!(merged.due_at(), later.plus(DelaySeconds(3)));
    assert_eq!(merged.attempts, 0);
    assert_eq!(
        mark(
            Some(&merged),
            &link("a"),
            DirtyReason::Created,
            later,
            later.plus(DelaySeconds(3))
        ),
        merged
    );
    // A verification brings a backoff forward, never the read delay of an event.
    let verified = mark(Some(&merged), &link("a"), DirtyReason::Verify, later, later);
    assert_eq!(verified.reason, DirtyReason::Created);
    assert_eq!(verified.due_at(), later.plus(DelaySeconds(3)));
    let mut waiting = line("b", DirtyReason::Created);
    waiting.not_before = NOW.plus(DelaySeconds(600));
    waiting.attempts = 4;
    let found = mark(
        Some(&waiting),
        &link("b"),
        DirtyReason::Enumerated,
        later,
        later,
    );
    assert_eq!(found.due_at(), later);
    assert_eq!(found.attempts, 4);
}

/// The line of another link is no line of this one: the mark starts afresh, for this link.
#[test]
fn marking_with_the_line_of_another_link_starts_afresh() {
    let mut other = line("a", DirtyReason::Updated);
    other.absent_since = Some(NOW);
    other.attempts = 2;
    let later = UnixSeconds(NOW.0 + 3);
    assert_eq!(
        mark(Some(&other), &link("b"), DirtyReason::Verify, later, later),
        mark(None, &link("b"), DirtyReason::Verify, later, later)
    );
}

// ----- Ancestry -----

fn mirror(nodes: Vec<MirrorNode>) -> HashMap<LinkId, MirrorNode> {
    nodes
        .into_iter()
        .map(|node| (node.link.clone(), node))
        .collect()
}

fn placement(parent: Option<&str>, state: PlacementState) -> Placement {
    Placement {
        parent: parent.map(link),
        state,
    }
}

#[test]
fn ancestry_climbs_the_mirror_then_the_fresh_reads_and_asks_for_what_neither_knows() {
    let root = link("root");
    let tree = mirror(vec![
        known("a", "root", folder_kind(), MirrorPresence::Active),
        known("b", "a", folder_kind(), MirrorPresence::Active),
        known(
            "t",
            "root",
            folder_kind(),
            MirrorPresence::Gone(RemoteGone::Trashed),
        ),
    ]);
    let none = HashMap::new();
    assert_eq!(
        ancestry(Some(&link("b")), &root, &tree, &none, Trust::MirrorAndReads),
        Ancestry::Known(Scope::Inside)
    );
    assert_eq!(
        ancestry(
            Some(&link("root")),
            &root,
            &tree,
            &none,
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::Inside)
    );
    assert_eq!(
        ancestry(Some(&link("t")), &root, &tree, &none, Trust::MirrorAndReads),
        Ancestry::Known(Scope::UnderTrash)
    );
    assert_eq!(
        ancestry(Some(&link("x")), &root, &tree, &none, Trust::MirrorAndReads),
        Ancestry::NeedsPlacement(link("x"))
    );
    assert_eq!(
        ancestry(None, &root, &tree, &none, Trust::MirrorAndReads),
        Ancestry::Known(Scope::Outside)
    );

    // Fresh reads come first: a folder the mirror has active may have gone to the trash.
    let fresh = HashMap::from([
        (
            link("x"),
            Some(placement(Some("my-files"), PlacementState::Active)),
        ),
        (
            link("my-files"),
            Some(placement(None, PlacementState::Active)),
        ),
        (
            link("a"),
            Some(placement(Some("root"), PlacementState::Trashed)),
        ),
        (
            link("y"),
            Some(placement(Some("a"), PlacementState::Active)),
        ),
        (
            link("moved-in"),
            Some(placement(Some("b"), PlacementState::Active)),
        ),
        (link("ghost"), None),
    ]);
    assert_eq!(
        ancestry(
            Some(&link("x")),
            &root,
            &tree,
            &fresh,
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::Outside)
    );
    assert_eq!(
        ancestry(
            Some(&link("b")),
            &root,
            &tree,
            &fresh,
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::UnderTrash)
    );
    assert_eq!(
        ancestry(
            Some(&link("ghost")),
            &root,
            &tree,
            &fresh,
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::Unsettled)
    );
    let fresh = HashMap::from([(
        link("moved-in"),
        Some(placement(Some("b"), PlacementState::Active)),
    )]);
    assert_eq!(
        ancestry(
            Some(&link("moved-in")),
            &root,
            &tree,
            &fresh,
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::MissingAncestors(vec![link("moved-in")]))
    );
}

#[test]
fn ancestry_gives_up_on_a_cycle_without_looping() {
    let root = link("root");
    let tree = mirror(vec![
        known("a", "b", folder_kind(), MirrorPresence::Active),
        known("b", "a", folder_kind(), MirrorPresence::Active),
    ]);
    assert_eq!(
        ancestry(
            Some(&link("a")),
            &root,
            &tree,
            &HashMap::new(),
            Trust::MirrorAndReads
        ),
        Ancestry::Known(Scope::Unsettled)
    );
}

// ----- Folders -----

#[test]
fn an_examination_reads_what_is_new_and_verifies_what_is_missing_never_removing_it() {
    let tree = mirror(vec![
        known("kept", "d", file_kind("r1", None), MirrorPresence::Active),
        known("sub", "d", folder_kind(), MirrorPresence::Active),
        known(
            "missing",
            "d",
            file_kind("r1", None),
            MirrorPresence::Active,
        ),
        known(
            "pending",
            "d",
            file_kind("r1", None),
            MirrorPresence::Pending,
        ),
        known(
            "elsewhere",
            "e",
            file_kind("r1", None),
            MirrorPresence::Active,
        ),
    ]);
    let examination = examine(
        &link("d"),
        &[link("kept"), link("new"), link("sub"), link("pending")],
        &tree,
    );
    assert_eq!(examination.new, vec![link("new"), link("pending")]);
    assert_eq!(examination.missing, vec![link("missing")]);
    assert_eq!(examination.seen, vec![link("kept"), link("sub")]);
    assert_eq!(examination.subfolders, vec![link("sub")]);
}

#[test]
fn a_verdict_on_a_folder_reaches_every_tracked_descendant() {
    let tree = mirror(vec![
        known("d", "root", folder_kind(), MirrorPresence::Active),
        known("s", "d", folder_kind(), MirrorPresence::Active),
        known("f", "s", file_kind("r1", None), MirrorPresence::Pending),
        known(
            "old",
            "d",
            file_kind("r1", None),
            MirrorPresence::Gone(RemoteGone::Trashed),
        ),
        known(
            "other",
            "root",
            file_kind("r1", None),
            MirrorPresence::Active,
        ),
    ]);
    assert_eq!(descendants(&link("d"), &tree), vec![link("f"), link("s")]);
    assert!(descendants(&link("other"), &tree).is_empty());
}

#[test]
fn an_undecryptable_node_is_placed_on_fresh_reads_alone() {
    let root = link("root");
    // The mirror still has `f` inside; on the server it has left for `away`.
    let tree = mirror(vec![known(
        "f",
        "root",
        folder_kind(),
        MirrorPresence::Active,
    )]);
    let mut fresh = HashMap::new();
    assert_eq!(
        ancestry(Some(&link("f")), &root, &tree, &fresh, Trust::ReadsOnly),
        Ancestry::NeedsPlacement(link("f"))
    );
    fresh.insert(
        link("f"),
        Some(placement(Some("away"), PlacementState::Active)),
    );
    fresh.insert(link("away"), Some(placement(None, PlacementState::Active)));
    assert_eq!(
        ancestry(Some(&link("f")), &root, &tree, &fresh, Trust::ReadsOnly),
        Ancestry::Known(Scope::Outside)
    );
    fresh.insert(
        link("f"),
        Some(placement(Some("root"), PlacementState::Active)),
    );
    assert_eq!(
        ancestry(Some(&link("f")), &root, &tree, &fresh, Trust::ReadsOnly),
        Ancestry::Known(Scope::Inside)
    );
}
