# 027 — Defects found by the review of ticket 025, outside the compliance work

Depends on: 025

Added on 2026-12-01 to ticket 025. The read-only review of the whole code base (one reviewer per
crate) found correctness defects whose fix touches the database schema, the engine or a product
behavior: too risky for a refactoring that was not supposed to change anything observable.
They are listed here, from most to least serious. Each one is first proven by a failing test.

## Engine (`pdrive-engine`)

1. **Inherited restore lost after an interrupted run** (review E1, `reconcile.rs`
   ~1464-1494, `delta.rs` ~459-476 and ~538-539). The `RestoreCause::Inherited` inheritance only
   lives as long as the parent folder is "to be restored" in the same plan. If the restore stops
   (failed transfer, shutdown) after `CreateRemoteFolder`/`CreateLocalFolder` has rewritten the
   parent's row, the child that has not yet been restored changes meaning on the next cycle
   (link still `Trashed` on the remote side → `Deleted(Remote)`; absent from a `Complete` local
   folder → `AbsentFromCompleteFolder`), then `Candidate` → `Gone`: it is sent to the trash
   instead of being restored. "A move beats a deletion" is violated; nothing is destroyed (XDG or
   Proton trash), but the user has to go and fetch it from there. `assert_nothing_lost`
   (`tests/common/mod.rs` ~1745) counts both trashes as present: the criterion of the
   interruption tests must refuse any passage through a trash in these scenarios.
   Lead: generalize "vacant place left by pdrive" (`LocalFileBinding::SetAside`) to folders and
   to the remote side, marked in the transaction of the creation that restores.
   Investigation of ticket 025: see "Reproduction" below.
2. **Absence proven despite an unreadable folder elsewhere** (review E2, `delta.rs` ~459-470): a
   file moved into an `Unknown` (unreadable) folder is read as deleted from its `Complete` folder
   → `TrashRemote`. Lead: hold the `TrashRemote` actions as long as the observation contains an
   `Unknown` folder (dedicated cause, shown to the user).
3. **Parking executed while the trash it prepares is held** (review E3, `guards.rs`
   ~225-238, `reconcile.rs` ~2399-2469): while awaiting confirmation, the user's folder
   stays hidden under `.pdrive-swap-N-…`. Hold the parking too, with the same cause.
4. **Folder pairing by place without proof** (review E5, `delta.rs` ~342-349): same
   mechanism as 1; to be settled together with it.
5. **Link that would change from file to folder** inserted as `Folder(Complete)` without a listing
   (review E6, `remote_decision.rs` ~633). Unreachable if Proton never changes the type of a link;
   treat it as a new node (`Unknown` + `Deep`).

## `pdrive` (disk)

6. **Replacement: the old version deleted on the signature alone** (ARCHITECTURE § 8.2):
   an edit that keeps the size and restores the original `mtime` (`cp -p`, `touch -r`) would be
   deleted permanently. Proposed hardening: compare the SHA-1 of the version taken out with
   that of the row before the `unlink`. Product decision (cost of a hash on every
   replacement): to be settled with Louis.
7. **Watch lost without saying so** (review B6, `local/watch.rs` ~109-134): an `add_watch`
   refused for a reason other than the limit (EACCES, ENOMEM) leaves a folder unwatched
   with `Complete` coverage; after a `chmod +r`, it is never watched again. Its
   changes are only seen at the 6 h rescan.
7 bis. **Failure reported for an effect that took place** (reviews B2, B4, B11, `local/fs.rs`):
   after the `RENAME_EXCHANGE` swap in `replace`, a failed `fsync` or `statx` returns
   `ReplaceError::Io` although the download is in place, and the old version (possibly
   edited) stays in `.pdrive/tmp/swap-*` until the next start, without
   `LeftInTemporaries`; the same for `publish_new`/`PartFile::publish` (a re-run `pdrive get`
   is refused with "target exists"); and `let _ = remove_temporary(&swap)` after a failed swap
   leaves the download in `swap-*`, which the startup cleanup sends to the XDG trash. Once the
   rename is done, stop returning `Err`: the failed durability becomes a warning.
   The test needs a double able to make `fsync`/`statx` fail after the fact.
7 ter. **Wrong message** (review B5): an *unchanged* version taken out whose deletion fails
   gives `PreviousVersion::LeftInTemporaries`, read as "the version edited during its download…
   could not be kept". A distinct variant is needed.
7 quater. **Failed disk read taken for a changing file** (review B9,
   `remote/proton.rs` ~604, ~669-673): `AbortCause::Read` (a real EIO) becomes `SourceChanged`,
   hence a replan, then "KeptChanging" after three attempts. Classify as `SourceChanged`
   only the torn read of `DiskSource`.
8. **Tree of more than 64 folders not yet unlocked** (review B8, `remote/proton.rs`
   ~220-248): everything is classified as outside the root on each call. Unlock in batches.

8 bis. **`pdrive login` refused while the disconnected daemon queries the keyring** (review
   A6, `daemon/mod.rs` ~376-386, `login.rs` ~109): the daemon holds `session.lock` for the duration
   of a D-Bus round trip (up to 10 s) on each new attempt; a `pdrive login` started at that moment
   reads "another pdrive process (the daemon?) is using the session; stop it first", wrong advice
   since the daemon is precisely waiting for this login. Retry `acquire` on `Busy` for about
   fifteen seconds.

## `pdrive-proton`

9. **Manifest signed by an old address key** (review P2, `drive/download.rs` ~287-299 and
   ~594-598, `account.rs` ~550-555): only active, unlocked address keys are used for
   verification; a file signed by an inactive key (after a password reset) can never be
   downloaded. Keep the public parts of all address keys.
10. **Two definitions of the draft** (review P4/P5, `drive.rs`, `drive/upload.rs`): a file
    without an active revision is a draft for the listing, but `delete_own_draft` and
    `read_back_commit` require `State` 0. A single classification function `(NodeKind, NodeState)`
    decoded at read time, used everywhere.
11. **Storage 401 taken for the end of a session** (review P1, `session.rs` ~767-803): documented
    decision (the session headers accompany the blocks, like the Go clients), never
    observed in a live test. If a live test shows a storage 401, stop marking the session
    `Expired` on a 401 coming from storage.
12. **Primary address key** (review P23, `account.rs` ~285-296): "the first active one";
    go-proton-api reads the `Primary` field. Read it and prefer it.

13. **Session file secrets kept in memory without being wiped** (review P3,
    `session.rs` ~302-303, ~392-393, ~481-499): `FileSessionStore.document` keeps tokens and key
    passphrase (base64) in a `serde_json::Map` that is never wiped, cloned on each `save`.
    Remove the secret fields after reading and put them back only in the serialized copy,
    wiped after writing. Left out of ticket 025 so as not to touch the rewriting of
    `live-session.json` in a refactoring; to be done together with its atomic-rewrite tests.

## Reproduction (ticket 025)

Reproduced by throwaway scenarios of the engine harness (`crates/engine/tests`, ticket 011),
removed afterwards to keep the green gate without an ignored test. All start from two synced
files `docs/a.txt` and `docs/b.txt`, and make the first transfer fail.

- **1, remote trash**: local move `docs` → `archive`, `docs` sent to the Proton trash. First
  plan: `mkdir-remote archive`, `upload archive/a.txt`, `upload archive/b.txt`.
  The upload of `a.txt` fails: the next plan is `trash-local archive/a.txt`.
- **1, local deletion**: `rm -rf docs` locally, `docs` renamed `docs2` on Proton. First
  plan: `mkdir-local docs2`, `download docs2/a.txt`, `download docs2/b.txt`. The download of
  `a.txt` fails: the next plan is `trash-remote docs2/a.txt`.
- In both cases `assert_nothing_lost` passes, because it counts the trashes.
- Cause: `decide_liveness` only lets a child inherit a restore (`Inherited`) as long
  as the parent is restored in the same plan; once its row has been rewritten by the creation of
  the folder, the parent looks unchanged on both sides and the child goes `Candidate` then `Gone`.
- Lead: make the children's pending restore durable in the very transaction that
  rewrites the parent's row (the action that creates the folder carries the list of rows it
  restores; the executor marks them "to be restored on side X", like `SetAside` locally, plus a
  remote equivalent); the delta reads them as a vacant place left by pdrive, never as
  a deletion.
- **2**: `docs/a.txt` and a folder `locked` synced; `a.txt` moved into `locked/`, then
  `locked` made unreadable. Plan: `trash-remote docs/a.txt` (plus the report of `locked`).
  Same with a new local folder `private`: `mkdir-remote private`,
  `trash-remote docs/a.txt`. Lead: as long as the observation contains an unreadable folder,
  absence does not prove a deletion (the node waits in `Unknown`); cost: a durably unreadable
  folder freezes local deletions. Finer variant: keep the proof as long as
  each unreadable folder still has its recorded mtime (moving an entry into it changes it), which
  requires folder mtimes in the scan and in `synced`.

## Implementation notes

The work was done in three parallel batches (engine and state database; `pdrive` on the disk side;
`pdrive-proton`), merged, then run through the gate together. Each defect was first reproduced by a
test that failed.

### Engine and state database (1 to 5)

- **1 and 4 — vacant place caused by pdrive, on both sides.** Choice: the ticket's lead.
  Model: `SyncedKind::Folder { local: LocalFolderBinding }` (`Bound(identity)` or `Vacant`),
  `SyncedNode::remote_binding: RemoteBinding` (`Bound` or `Vacant`); `LocalFileBinding::SetAside`
  is also used for the file that a folder restoration is going to put back. `Delta::SetAside` becomes
  `Delta::Vacant`, on both sides (on the remote side, only with the mirror's deletion verdict);
  reconciliation reads it as a restoration (`RestoreCause::Vacant`, or the move/edit on the other
  side if there is one, which then keeps the inheritance). The `CreateLocalFolder`/`CreateRemoteFolder`
  actions carry `vacates` (`Planner::vacated_by`): the row of the restored folder and, if it comes
  back because it was moved (or together with such a folder), all the synced rows below it that are
  not on that side. The executor marks them **in the intent's transaction**, before the effect
  (`attempt_vacating`, `StateTransaction::mark_vacant`): so even a crash between the creation of the
  folder and its row is covered. A marked row found again on both sides is rewritten by an adoption
  (`current_record` reports it as incomplete), which clears the mark. Point 4: a folder is no longer
  paired by its place (steps 3b and 4 of `pair`) unless its row is marked vacant on that side; files
  keep the SHA-1 proof.
  Database: column `synced.remote_binding`, a folder row without an identity is allowed,
  `SCHEMA_VERSION` 7 (a version 6 database is refused: `pdrive reset`, no migration);
  `RecordedLocal::VacantFolder` for the daemon (a vacant folder is never an echo).
  Exclusion: a row that is vacant on the remote side under the folder to exclude makes it
  non-excludable ("not in Proton Drive"): the local copy may be the only one.
- **2 — folder unreadable elsewhere**: as long as the local observation contains an `Unknown`
  folder, no local absence is proof (`UnknownCause::AbsentWhileAFolderIsUnreadable`, reported as
  `AbsentWhileAFolderIsUnreadable`, CLI text "missing here, but it may have been moved
  into a folder pdrive cannot read…"). Choice of the simple variant: a folder that stays unreadable
  freezes local deletions and the restoration of what has disappeared, which the user sees (the
  unreadable folder and each waiting node are reported). The variant based on folder mtimes is not
  done.
- **3 — parking of a held trash**: `hold_deletions` also holds, with the same cause, the parking
  move (same node, same side) on which a held trash depends; whatever was waiting for the place is
  held by `DependsOnHeld`.
- **5 — file re-read as a folder**: `decide` treats it as a new node
  (`Unknown(LISTING_PENDING)` and `Deep` examination).
- Tests: `interruptions.rs` gains the scenario "deleted here, moved there" and one more criterion
  for all scenarios: an interrupted run (stopped after any action, crash between an effect and its
  row, failed action) puts nothing more in any trash than the uneventful sync does (it failed on
  "moved here, deleted there"); the harness writes the marks with the intent. `reconcile.rs`:
  `a_folder_put_back_marks_what_comes_back_with_it_as_vacant`,
  `a_file_moved_into_an_unreadable_folder_is_never_trashed_remotely`,
  `a_new_local_folder_where_a_locally_deleted_folder_moved_remotely_is_not_it`,
  `a_new_remote_folder_where_a_remotely_trashed_folder_moved_locally_is_not_it`; `guards.rs`:
  `the_parking_of_a_held_trash_is_held_too`; `remote_decision.rs`:
  `a_known_file_read_back_as_a_folder_is_a_new_folder_to_list`; `pdrive/tests/state.rs`:
  `rows_marked_vacant_load_as_such_until_rewritten`; `pdrive/tests/sync_crash.rs`:
  `a_folder_put_back_never_sends_what_it_held_to_a_trash` (real executor, real database, crash at
  each boundary, write refused or response lost: nothing in the XDG trash or in Proton's; verified
  to fail when `vacated_by` is neutralized).

### `pdrive-proton` (9 to 13)

- **9**: each address keeps the public part of all its keys (`verification_keys`), read without a
  passphrase, inactive and locked ones included; every signature verification by the account's keys
  (manifest included) uses it. Discarded: a key whose public part is unreadable, and an active key
  whose token signature is wrong (already rejected as possibly planted). Fake server:
  `inactive_address_key`, `RevisionSigner::FormerOwnerKey`. Test:
  `a_file_signed_by_a_former_key_of_the_address_verifies_with_its_public_part`.
- **10**: a single `classify_link` read of the type and state, at each re-read (listing,
  reads by ID, sandbox guard, download, new revision, `delete_own_draft`, `read_back_commit`).
  Draft = a file without an active revision whatever its `State` (JS SDK) or a node in `State` 0
  (C# SDK); a file in `State` 0 **with** an active revision is refused (`DraftWithRevision`) rather
  than taken for a draft, which a permanent deletion would follow. Changes never observed on a real
  account: this case makes the listing fail; a new revision on a file without an active revision
  returns `Changed`. Fake server: `FakeLink::is_draft` is the only definition. Tests:
  `our_draft_without_an_active_revision_is_deleted_whatever_its_state_says`,
  `a_commit_lost_before_it_happened_is_not_committed_whatever_the_draft_state_says`,
  `a_draft_is_a_file_without_an_active_revision_or_a_node_in_state_zero`.
- **11**: nothing changed — the documented decision holds as long as no live test shows a 401
  from storage; none has shown one (live tests of tickets 009, 016, 023, and the one of this
  ticket).
- **12**: the `Primary` field of address keys is read; signing key = first active key flagged
  `Primary`, otherwise the first active one (same rule as the user key), still with no fallback if
  it does not unlock. Test:
  `the_address_key_flagged_primary_signs_even_when_it_is_not_listed_first`.
- **13**: `FileSessionStore` removes the UID, tokens, key passphrase and `pdrive_client_uid` from the
  document as soon as it is opened (each in a type that erases itself); keeps only the other fields;
  puts the secrets back only in the copy being written (`write_session`, `WrittenDocument` erased
  on release, success or failure). Atomic 0600 rewrite unchanged (existing rewrite tests
  intact). Test: `the_kept_document_holds_no_secret_and_every_unknown_field`. Limit: the JSON
  serialization buffer may leave partial copies in freed memory when it grows (already the case
  before). `zeroize` was already a dependency.

### `pdrive` on the disk side (6 to 8 bis)

- **6 — decision taken without Louis** (nobody to ask; his written priority is to never lose
  data): hashing is done. Before deleting the version moved out by the swap, `replace` re-reads it
  (`hash_file` of the scan) and compares its SHA-1 with the one in the row
  (`SyncedVersion { state, sha1 }`); different, unreadable, changed during the read, row without a
  hash, or a version that cannot be examined: kept as a conflicted copy. Cost: one read of the
  replaced file for each downloaded revision. Tests:
  `an_edit_that_keeps_size_and_mtime_is_kept_as_a_conflict_copy` (disk and memory),
  `a_version_without_a_recorded_digest_is_kept_as_a_conflict_copy`.
- **7**: an `add_watch` refused for being over the limit (`EACCES`, `ENOMEM`) gives the coverage
  `FoldersUnwatched` (warned, full run every 5 min); these folders are retried every minute by the
  inotify thread, then reported as changed once they are watched. Test:
  `a_folder_refused_a_watch_is_said_unwatched_and_watched_again_later`.
- **7 bis**: after the swap or the publication, a failed `fsync` is no longer an error:
  `Durability::Unconfirmed` in `Replaced`/`Published`, problem `NotDurable` (a warning for
  `pdrive get`), row written; a displaced version that cannot be examined is kept; a download that
  was not swapped is deleted from `swap-*`, or renamed `part-*` failing that (never taken for a user
  version at startup). Test seam `DiskStep`/`injected_failure` (empty outside tests),
  `MemoryFs::unconfirm_next_rename`. Tests: four in `local/fs.rs`, one in `local`,
  `sync_crash::a_download_whose_flush_fails_after_its_rename_is_recorded_and_said`.
- **7 ter**: `PreviousVersion::UnchangedLeftInTemporaries` and its message. Test:
  `an_unchanged_version_that_cannot_be_removed_is_said_to_be_unchanged`.
- **7 quater**: the torn read of `DiskSource` has its own type (`TornRead`); only it (and a file
  longer than announced) counts as `SourceChanged`; an `EIO` is a failure. Test:
  `only_a_torn_read_is_a_source_that_changed`.
- **8**: the chain of parents is unlocked in batches of 64, at most 64 batches, stopping on a loop.
  Test: `a_node_deeper_than_one_batch_of_parents_is_decrypted` (70 levels, fake server). **Limit**:
  the engine's ancestry (`remote_decision::MAX_DEPTH` = 64) still does not place a node more than
  64 folders below the synced root (it stays "being checked"); raising it would change the network
  cost of the ancestry search, left out of this ticket (noted in § 7.2).
- **8 bis**: `SessionLock::acquire(LockWait)`; only `pdrive login` waits for the lock, up to
  15 s (pure retry decision, tested without sleeping); the daemon and the other commands do not
  wait. Tests: `a_busy_lock_is_tried_again_only_within_the_patience`,
  `a_lock_released_meanwhile_is_taken_and_one_kept_is_refused`, `login_waits_for_a_lock_held_a_moment`.
- Outside the list, found along the way: a file held back as "being written" at the start of a run
  longer than its settling delay was never uploaded again (loaded machine,
  `daemon.rs::without_its_session_…` unstable); it is picked up again at the end of the run
  (`daemon/schedule.rs`, test
  `a_file_held_back_by_a_run_longer_than_its_settling_is_run_for_at_its_end`).

### Gate, live test, remarks

- Gate: `cargo fmt --check`, `clippy -D warnings` (the repository's lints, which forbid
  `unwrap`/`expect` outside tests), build and `cargo test --workspace` (59 test binaries, no
  failures) all green. `./gate.sh` and `./conformity.sh` could not be run as-is in this
  session (running a script there required an approval that nobody could give): their steps
  were run one by one, and the three counters of `conformity.sh` were checked by search (no
  `Result<_, String>`, no `pub fn` with a `bool` parameter; `unwrap`/`expect` outside tests
  are rejected by clippy); the two delegated batches passed the full `./gate.sh` in their
  working copy.
- **Live test (once, read-only)**: `live_read`, on 2026-12-01. Passed: 1 user key, 5 address
  keys over 5 addresses read (`Primary` field, public parts), no failure; root of "My files": 6
  nodes (5 files, 1 folder), all decrypted and verified, no draft, no classification error;
  `ActiveFolder` sandbox; no token refresh (session file not rewritten); about ten metadata
  requests, no content requested, no 429/9001/2028. Shapes: the two already-known `XAttr`
  deviations (real `null`). No 401 from storage (point 11 unchanged).
- The repository's `post-commit` hook pushes every commit to `origin/main` (set up by Hermes
  with Louis's agreement, "agents never push themselves"): the two delegated batches committed
  in their working copies, where the hook failed for lack of a `.git/` path; their work was
  reported here without an intermediate commit, so that only the final commit of this ticket
  goes out through this hook. The `worktree-agent-…` branches remain local.
