# 031 — No wildcard arm on an enum; the CLI asks the client whether it is signed out

## Problem

**Wildcard arms hide new variants.** A `match` on an enum that ends in `_ =>` decides for every
variant it does not name, including the ones added later: the compiler then says nothing where
a decision is due. The clearest case is the classification of Proton errors in
`crates/pdrive/src/remote/proton.rs` (`abort_failure`, `upload_failure`,
`upload_revision_failure`, `download_failure`, `rename_failure`, `move_failure`, `trash_failure`):
each ends in `_ => FailureKind::Refused`. A variant added later that carries a request without
an answer would be classified "refused" (reported as a failure instead of "offline, try again
later") without anyone deciding it. The current variants are classified correctly; the risk is in
the next change.

`clippy::wildcard_enum_match_arm` finds 121 such arms in the workspace: 84 in production code
(the most in `engine/src/reconcile.rs`, `pdrive/src/remote/proton.rs`, `pdrive/src/lib.rs`,
`pdrive/src/sync/mod.rs`) and 37 in tests.

**The CLI tells an expired session from the error tree, and misses cases.** The daemon's adapter
asks the client (`AuthenticatedClient::is_signed_out`, `remote/proton.rs`), which is right
whatever error carried the expiry. The CLI's `proton_message` (`crates/pdrive/src/lib.rs`) instead
walks each error type looking for `RequestError::SessionExpired`, with `_ => false` arms, and
misses some paths: by reading, a `pdrive put` whose session expires while blocks are sent
(`UploadError::Aborted`) or at the commit prints the technical error instead of the
"signed out" message. Not reproduced.

## Decisions

- `clippy::wildcard_enum_match_arm` is denied in `[workspace.lints.clippy]`, for production code
  and tests alike. No `#[expect]` or `#[allow]` for it anywhere: every arm names its variants.
- Each arm rewritten lists the variants explicitly. Where several variants share a decision,
  they are grouped with `|` in one arm. A variant is never classified by a guess: when the right
  classification of a variant is unclear, say so in the implementation notes and in the PR.
- The CLI decides "signed out" the way the daemon does, by asking the client, not by walking the
  error.
- No other refactoring of the error types: one error type per fallible function stays, and the
  port's errors keep their own `SignedOut` / `Unreachable` / `Failed` variants.

## What to do

1. `Cargo.toml`: add `wildcard_enum_match_arm = "deny"` to `[workspace.lints.clippy]`, with a
   one-line comment giving the reason (a new variant must force a decision at every `match`).
2. Rewrite every arm the lint reports, in production code and tests. In
   `remote/proton.rs`, each classification function names every variant of the error it
   classifies.
3. `lib.rs`: `proton_message` takes whether the client is signed out from
   `AuthenticatedClient::is_signed_out` (as `remote/proton.rs` does) and no longer inspects the
   error for `SessionExpired`; remove what becomes unused.
4. `docs/DEVELOPER_GUIDE.md` § Code conventions: one line stating the rule and its reason, in
   the same commit as the lint.

## Tests

- `./gate.sh` is green with the lint denied; a throwaway `_ =>` on an enum fails the gate
  (checked once, not committed).
- Signed out mid-upload: against the fake server, a `pdrive put` whose session expires while
  blocks are sent prints the same "signed out" message as an expiry at any other step. The same
  for a download (`pdrive get`) and a new revision.
- The behaviour of every rewritten `match` is unchanged: the existing tests pass without being
  modified, except where a test's own `match` is rewritten.

No live test: no request changes.

## Implementation notes

- `Cargo.toml`: `wildcard_enum_match_arm = "deny"`, with its reason. The lint reported the
  ticket's 121 arms. Each was rewritten to the variants clippy listed for it (the variants no
  earlier arm takes), so every rewritten `match` decides exactly as before; arms that bound the
  value (`other =>`, `error =>`) became `other @ (A | B | …)`. `cargo fmt` then reflowed a few
  surrounding lines.
- Foreign `#[non_exhaustive]` enums (`ureq::Error`, `dbus_secret_service::Error`) cannot be
  matched without a `_`: their arms list the known variants and end with `| _` inside the
  or-pattern, which the lint accepts and which is what it suggests. `docs/DEVELOPER_GUIDE.md`
  § Code conventions says so with the rule.
- The lint only looks at the top level of an arm: a nested `_` (`AbortCause::Block(_)` after a
  `Block(Storage { .. })` arm) still swallows a new inner variant. In the failure classifications
  of `remote/proton.rs` (`create_folder_failure`, `abort_failure`, `download_failure`), where the
  ticket asks for every variant to be named, those nested wildcards are expanded too, and in the
  daemon's classification of an `OpenRemoteError` (`daemon::open_target`). Elsewhere a nested `_`
  is left as it is: no tool finds them, and expanding all of them by hand is not what the ticket
  asked.
- `lib.rs`: `proton_message` takes the client and asks `AuthenticatedClient::is_signed_out`, as
  the daemon's adapter does; `ProtonFailure` and the closures that walked each error tree are gone.
  The same goes for the other places of the CLI that looked for `RequestError::SessionExpired`:
  `OpenRemoteError::message`, `unlock_error_message`, `ReachError::message`,
  `FolderAtError::message` (they now take the client) and `pdrive whoami`. Apart from the case
  below, no error text changed.
- Behaviour changes to know about: the client also counts as signed out once Proton answered
  that the account is deleted or disabled (`RequestError::AccountUnavailable`), or once a refresh
  was accepted but its answer could not be read (`RefreshResponseUnreadable`): both end the
  session in `session.rs`. A one-shot command cut by either now prints the "Signed out … Sign in
  again" line instead of their own text, as the daemon's adapter already reported them; so does a
  failure whose draft cleanup then met the expiry. For `RefreshResponseUnreadable` this is what
  the daemon's `ended_by` says too. For `AccountUnavailable` it is not: at connection open, the
  daemon still tells it apart (`Attention`, with the account text), and signing in again cannot
  fix a deleted account. No test covered the old text. Left as an open question for the owner
  (review of this ticket): keep it, or name `AccountUnavailable` in `OpenRemoteError::message`
  and `whoami` as `daemon::open_target` does (which needs a fake-proton answer of 401 with a
  Code to test).
- Classifications whose correctness is unclear (kept as they were, `Refused`, since the ticket
  changes no behaviour): an upload or new revision that stops on `OwnDraftNotCleared { cleanup:
  Kept(reason) }`, in `upload_failure` and `upload_revision_failure`, where `reason` is a request
  (`KeptReason::Request`, `RevisionUnreadable`, or `Unreadable` with a request inside), may have
  had no answer at all. The consequence is not only the message: `Refused` becomes a per-file
  failure with its own retry delay (60 s doubling) while the run goes on, where `NoAnswer` would
  stop the run as `Offline` and count no attempt. Classifying by the reason (`Kept(Request(r) |
  RevisionUnreadable(r)) => r.kind()`, `Kept(Unreadable(read)) => read_links_failure(read)`) is a
  follow-up for its own ticket, with a test. `CommitUnconfirmed` is classified `Refused` in both
  functions, but the adapter takes it out before (`UploadError::Unconfirmed` and
  `UploadRevisionError::Unconfirmed`), so those arms are not reached.
- Tests: `tests/cli.rs` `a_session_that_ends_at_any_step_of_a_command_reads_signed_out` revokes
  the session (the request answers 401, then the refresh too) at the first request of `ls`, at
  the blocks and at the commit of `put` (new file and `--replace`), and at the block fetch of
  `get`; each prints exactly the signed-out line, and the cut download writes nothing. Run
  against the previous `lib.rs`, it failed at the first upload case: the technical error ("the
  upload stopped: block 1 cannot be sent to the storage: the Proton session has expired …")
  instead of the signed-out line. A throwaway `_ =>` on `Delta` failed clippy (checked once, not
  committed). Every other test passes unchanged; only the tests' own `match`es were rewritten.

No live test: no request changes.
