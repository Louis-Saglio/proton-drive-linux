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
