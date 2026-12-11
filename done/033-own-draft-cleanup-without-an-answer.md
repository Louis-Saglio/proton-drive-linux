# 033 — An own draft that cannot be deleted for lack of an answer is offline, not a failure

Depends on 031 (PR #49), which lists the variants of the failure classifications this ticket
changes.

## Problem

Before an upload (a new file or a new revision), pdrive deletes a draft it left itself, from an
upload that stopped halfway (`pdrive_proton::drive::upload`, `delete_own_draft`). When that
deletion does not succeed, the upload stops with `OwnDraftNotCleared { cleanup: Kept(reason) }`
(`UploadError` and `UploadRevisionSeenError`).

The daemon's adapter classifies every `OwnDraftNotCleared` as refused
(`crates/pdrive/src/remote/proton.rs`, `upload_failure` and `upload_revision_failure`), whatever
the reason. Three reasons are a request, which may have had no answer at all (network cut, 5xx,
429):

- `KeptReason::Request(RequestError)`: the deletion itself;
- `KeptReason::RevisionUnreadable(RequestError)`: reading the draft revision back;
- `KeptReason::Unreadable(ReadLinksError)`, when the `ReadLinksError` is a `Request`: reading the
  draft node back.

The rule stated above those functions is that only a request that got no answer is `NoAnswer`,
whatever the step. Here it is not applied, and the consequence is not only the message:

- `Refused` becomes `UploadError::Failed`, then `Effecting::Failed` in the orchestrator: a
  per-file failure, recorded in `retry` with its delay (60 s, doubling up to an hour), shown as a
  problem of that file, while the run goes on with the other actions, which hit the same outage.
- `NoAnswer` would become `UploadError::Unreachable`, then `Effecting::Unreachable`: the run stops
  as `Offline`, no attempt is counted, and everything resumes when Proton answers again, as for
  any other request without an answer.

So during an outage, a file whose own draft is left over is reported as failing and waits up to
an hour after the network is back, instead of resuming at once with the rest.

This was found by the review of 031, which kept the classification as it was (that ticket changed
no behaviour). Not observed on a real account.

## Decisions

- Classify `OwnDraftNotCleared` by its reason, in both functions:
  `Kept(Request(request) | RevisionUnreadable(request))` gives `request.kind()`,
  `Kept(Unreadable(read))` gives `read_links_failure(read)`; every other reason stays `Refused`,
  each named (no wildcard, as 031 requires), including `DraftCleanup::Deleted` and `AlreadyGone`,
  which `OwnDraftNotCleared` never carries but the type allows.
- An expired session is unchanged: the adapter asks the client first (`is_signed_out`).
- No change to `pdrive-proton`: the information is already in the error.
- Nothing else in the classifications changes.

## What to do

1. `crates/pdrive/src/remote/proton.rs`: the two arms above, in `upload_failure` and
   `upload_revision_failure`. A small shared function for `DraftCleanup` is fine if both use it
   (one classification, not two copies that can drift).
2. `docs/DEVELOPER_GUIDE.md`: only if a statement about failure kinds needs it (check § Daemon
   behavior and § Talking to Proton).
3. `CHANGELOG.md` (Fixed): a file whose unfinished upload is left over no longer waits up to an
   hour after a network outage.

## Tests

- End to end, against the fake server: a file whose own draft is left over (a draft of a new file
  with this installation's client UID, as `tests/revision.rs`
  `our_draft_that_cannot_be_deleted_is_reported_and_nothing_else_happens` builds it), and the
  draft deletion (`delete_multiple`) answering 503. `pdrive sync --once` stops as offline, with no
  per-file problem and no `retry` row; once the deletion answers again, the next run deletes the
  draft and uploads the file. The same for a new revision whose own draft revision is left over.
- A deletion refused for good (a 4xx with a Proton code) is still a per-file failure, as today.
- Every other test passes unchanged.

No live test: no request changes, and an outage cannot be produced on purpose against the real
server.

## Implementation notes

- `crates/pdrive/src/remote/proton.rs`: `draft_cleanup_failure` classifies a `DraftCleanup` once,
  and both `upload_failure` and `upload_revision_failure` give it the `cleanup` of
  `OwnDraftNotCleared`. `Kept(Request(r) | RevisionUnreadable(r))` is `r.kind()`,
  `Kept(Unreadable(read))` is `read_links_failure(read)`; every other `KeptReason`, and
  `Deleted` and `AlreadyGone`, is `Refused`, each named inside `Kept(…)` (no nested wildcard).
  The signed-out check before it is unchanged, nothing changed in `pdrive-proton` or in the other
  classifications.
- `docs/DEVELOPER_GUIDE.md` unchanged: § Daemon behavior already says that Proton not answering
  stops the run as `Offline` and that a refusal is an `Error`; this change makes the code follow
  it. `CHANGELOG.md` (Fixed): one line.
- Tests, `crates/pdrive/tests/sync_once.rs`, end to end (the binary against the fake server):
  - `an_own_draft_that_cannot_be_deleted_for_lack_of_an_answer_stops_the_run_offline`: four
    cases, a draft file of a new `a.txt` and a draft revision of an edited `a.txt`, each with its
    deletion (`delete_multiple`, `DELETE …/revisions/{id}`) or its read-back (the node by ID, the
    revision) answering 503. `pdrive sync --once` fails with the single line `Error: Proton
    Drive: …`, which shows the run halted (`SyncError::Unreachable` and `SyncError::Remote` print
    the same line; on this path only an upload error classified `NoAnswer` halts it), and the line
    must carry the cleanup's own message ("an unfinished upload of this installation …: its
    unfinished draft could not be deleted (", then "it cannot be read back: " for a read-back,
    then "Proton answered HTTP 503"), so the halt is the cleanup's request without an answer and
    not another one. Nothing on stdout, no `Not synced` line, no `retry` row, the draft still
    there; once the server answers,
    the next run prints `Uploaded a.txt` (or `Uploaded a new version of a.txt`) then `Up to date`,
    both trees hold the new content and no draft is left.
  - `an_own_draft_whose_cleanup_is_refused_is_a_failure_of_that_file`: the same four cases, the
    request answering 422 with Proton code 422: `Not synced: a.txt: …` with the cleanup's message
    and `HTTP 422`, `Synced, except what is listed above (1 problem)`, one `retry` row for `a.txt`
    with one attempt, the draft still there, and the run goes on (`b.txt` uploaded).
  - The draft is made as the ticket says, with this installation's `ClientUID` (read from the
    session file, where pdrive writes it on first use): for a new file, a file uploaded with
    `pdrive put` and turned on the fake into what `DriveBuilder::draft` makes (state 0, no active
    revision, an open draft); for a revision, a draft opened on the synced file, as
    `tests/revision.rs`'s `open_draft` does. `World::new` builds its folders through the binary,
    so `DriveBuilder::draft` could not be used directly.
  - Fake-server fault injection was enough (`fail_matching`, `fault_matching`); nothing was
    added to `fake-proton`. The read-backs are reads, which are tried again: they answer 503 with
    `Retry-After: 0` so the test does not wait. The new-file read-back is the links batch naming
    the draft sent after the `POST …/files` it blocks, since the mirror may read that link by ID
    earlier.
- Beyond the ticket's test list: the read-back cases, without an answer and refused, so that each
  of the three arms that depend on the request is pinned in both directions.
- Mutations, each run once against these tests (not committed): the previous `proton.rs` made the
  offline test fail at its first case, and only it (`cargo test -p pdrive`: 320 passed, 1
  failed); `OwnDraftNotCleared` back to `Refused` in `upload_failure` only, or in
  `upload_revision_failure` only, and each of `Request`, `RevisionUnreadable`, `Unreadable` alone
  back to `Refused`, each made the offline test fail (at its own case); each of `Request`,
  `RevisionUnreadable`, `Unreadable` alone always `NoAnswer` made the refused test fail (at
  `NewFile, Deletion`, `NewRevision, ReadBack`, `NewFile, ReadBack` respectively).

No live test: no request changes (the ticket says so).
