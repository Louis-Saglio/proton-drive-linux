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
