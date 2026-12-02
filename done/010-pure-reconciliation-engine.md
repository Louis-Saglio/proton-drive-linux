# 010 — Engine: model and pure reconciliation

Depends on: —

## Objective

The core of the product, with no I/O: from the synced state, the local observation and the remote
mirror, compute the plan of actions that makes both sides converge without ever losing data.
Everything in `pdrive-engine`, as pure functions.

## Context

- `ARCHITECTURE.md` § 6 (in full: three states, pairing, deltas, matrix, rules, names, merge,
  exclusions, guards), § 16 (conventions).
- Note 07 § 4, 5, 10 (Windows engine: conflicts, pseudo-conflicts, winner rules, ordering).
- Note 12 § 4.1, 4.2 (real bugs not to reproduce).
- Dropbox, "Testing sync at Dropbox" (RESEARCH § 2.6).

## Work

1. Types: `NodeName` (validated UTF-8 bytes, name rules of § 6.3), `LocalIdentity { dev, ino }`,
   `LinkId`, `RevisionId`, `Sha1Digest`, `ContentSignature { size, mtime_ns }`, `NodeKind`,
   `SyncedNode`, `LocalNode`, `RemoteNode` (with `Undecryptable`), per-folder completeness
   (`Complete` / `Unknown(reason)`), `DeletionProof`, `Delta` (sum type, no flags).
2. Pairing and deltas (§ 6.2), including the editor save pattern (new inode at the same path) and
   files with multiple links.
3. `reconcile(...) -> Plan`: matrix § 6.3, general rules (edit/move beat deletion, folder deletion
   from the bottom up with rescue, pseudo-conflicts, edit conflict with a local copy, concurrent
   moves and cycles, folder merge, unapplicable names frozen), plan ordering, first-sync merge
   (§ 6.4).
4. Naming of conflicted copies (§ 6.3): host, date and time, extension kept, ≤ 255 bytes at a
   character boundary, suffix on collision.
5. Pure guards (§ 6.7): local root gone/replaced/emptied, mass deletions (thresholds), remote mode
   not `Steady`.
6. Plan actions: `Upload`, `UploadRevision`, `Download`, `DownloadRevision`, `CreateLocalFolder`,
   `CreateRemoteFolder`, `MoveLocal`, `MoveRemote`, `TrashLocal`, `TrashRemote`,
   `RenameLocalToConflictCopy`, `Adopt` (update of `synced` with no side effect),
   `ReportUnsyncable`; each carries the expected state (preconditions, § 8.1).

## Acceptance criteria

- A table of named tests covers every cell of the matrix § 6.3, every general rule, every guard,
  the initial merge and the naming of copies (including long names, multibyte names, names without
  an extension, hidden files such as `.bashrc`, collision).
- Cases to cover explicitly: folder deleted here while a file is added there (B214); folder deleted
  there containing a local edit (B211); same file created on both sides with the same content (no
  copy) and with different contents; local observation `Unknown` under a folder (no deletion);
  undecryptable remote node (no deletion); different remote revision with the same SHA-1 (adoption,
  no download).
- No I/O, no production dependency in `pdrive-engine`. Green `./gate.sh`.

## Files involved

`crates/engine/src/{lib.rs,model.rs,delta.rs,reconcile.rs,conflict_name.rs,guards.rs}`.

## Out of scope

Decisions on remote events (015), execution (013–014). Property tests are ticket 011.

## Implementation notes

### Done

Everything in `pdrive-engine`, with no I/O or dependency (checked by `tests/purity.rs`, which reads
the sources and the `Cargo.toml`).

- `model.rs`: `NodeName` (UTF-8, 1–255 bytes, neither `.`/`..`, nor `/` or NUL, exact byte
  comparison), `LocalPath`, `LocalIdentity`, `SyncedId`, `LinkId`, `RevisionId`, `VolumeId`,
  `Sha1Digest`, `FileSize`, `ModificationTime` (validated seconds + nanoseconds),
  `ContentSignature`, `LocalFileState`, and the three states validated at construction:
  `SyncedTree::new` (identifiers, folder parents, cycles, names, unique inodes and links; stored
  parents first), `LocalObservation::new` (preorder, `.pdrive` reserved, inode shared only for
  multiple links), `RemoteObservation::new` (root, nodes, proofs of disappearance).
  `Completeness::{Complete, Unknown(reason)}`, `RemoteName::{Valid, Unsyncable, Undecryptable}`,
  `LocalFileBinding::{Bound, SetAside}`.
- `delta.rs`: pairing (link; inode; by place under the synced name — editor save pattern, multiple
  links —; restorations found again at the place and with the content of the other side) and
  `Delta::{Unchanged, Moved, Edited, MovedAndEdited, Deleted(proof), SetAside, Unknown(cause)}`;
  `DeletionProof::{AbsentFromCompleteFolder, Remote(RemoteGone), AncestorDeleted}`.
- `reconcile.rs`: `reconcile(synced, local, remote, label) -> Plan`, in two steps (target tree,
  then a plan ordered by simulating both sides), described in ARCHITECTURE § 6.3. The ticket's
  actions, plus `Forget` (row forgotten when the node has disappeared from both sides); each
  carries its expected state, its paths as they will be at its turn, the row it writes and
  `depends_on`. Hash requests (`Plan::hash_requests`) instead of guessing a content.
- `conflict_name.rs`: `conflict_copy_name` (host, date, time; extension kept; ≤ 255 bytes cut at a
  character boundary; ` 2`, ` 3`… on collision), `swap_name` (hidden parking names), `DeviceName`,
  `ConflictTime` validated.
- `guards.rs`: `check_roots` and `hold_deletions` (§ 6.7).

### Tests (128, all in the gate, < 1 s in debug)

- `tests/common/mod.rs`: in-memory world and strict executor (panics on any violated precondition:
  identity, signature, expected revision, free name, parent present).
- `tests/reconcile.rs` (63): every cell of the matrix, every general rule, plan guards, initial
  merge, and the required cases: B214
  (`folder_deleted_locally_while_a_file_is_added_remotely_is_salvaged`), B211
  (`folder_deleted_remotely_holding_a_local_edit_is_salvaged`), same file created on both sides
  with the same content (`created_both_sides_same_content_is_adopted_without_copy`) and with
  different contents, `Unknown` observation (`unknown_local_listing_deletes_nothing_below_it`),
  undecryptable node (`undecryptable_remote_node_is_never_treated_as_deleted`,
  `undecryptable_remote_child_blocks_the_trash_of_its_folder`), different revision with the same
  SHA-1 (`remote_revision_with_the_same_sha1_is_adopted_not_downloaded`). Every scenario executed
  runs through to rest: both sides equal, no content lost (trash and revision history included),
  one more cycle does nothing.
- `tests/reconcile_combinations.rs` (12): conflicts after a move, nested rescues, moves into a
  deleted folder, rotations, inverted folders.
- `tests/interruptions.rs` (3 × 15 scenarios × each action): plan stopped after each action; each
  action failing (its dependents skipped); crash between the effect of each action and the writing
  of its row. Everything converges with no loss.
- `tests/conflict_name.rs` (15): extension, `.tar.gz`, no extension, `.bashrc`, trailing dot,
  folder, absurd extension, collisions, long names, multibyte names, maximal host and extension,
  validations.
- `tests/delta.rs` (19), `tests/guards.rs` (13: roots, thresholds, remote mode, held dependents),
  `tests/large.rs` (20,100 nodes planned in ~0.4 s in debug), `tests/purity.rs`.

### Choices

- **Edit conflicted copy**: the remote keeps its name and place, the local version becomes the copy
  in the folder where the user left it (even if the user had moved it), then is uploaded; the row
  goes to "set aside" (`SetAside`) so that the vacant place is never read as a deletion by the
  user.
- **Collision number** inside the parenthesis: `b (conflicted copy laptop 2026-11-28 143005 2).txt`.
- **Mass-deletion threshold**: floor of 10 deletions for the 10% rule (otherwise deleting 2 files
  out of 5 required confirmation); the rows carried along are counted.
- **Row uniqueness after each action** and **parking names** `.pdrive-swap-N-…` (visible for a
  moment on both sides during a name swap, like the Windows client).
- **Restorations found again by pairing** (§ 9) rather than a special case in reconciliation: found
  by the crash suite.
- **Folder deleted on one side and moved on the other**: comes back with all its content (like the
  Windows client), otherwise the "winning" move would have uploaded an empty folder.
- **Remote loser of a collision** against something pdrive does not touch (local symbolic link,
  frozen node): frozen and reported (`NameTaken`), never renamed remotely.
- `.pdrive` at the remote root: reserved and reported.
- `exclusions` parameter of § 6.3 not added (YAGNI until ticket 019), nor separate
  `hostname`/`now`: `ConflictLabel` carries them, supplied by the caller (the engine does not read
  the clock).

### Bugs found along the way (fixed, pinned by tests)

- Swap of two names: a row took the place that another still held (violation of
  `UNIQUE(parent, name)` after a stop in the middle) → tracking of row places in the simulation.
- Creation waiting for the place of a stale row whose own move was waiting for that creation
  (deadlock, found by the crash suite) → the new row waits under a hidden name.
- Collision reports lost between two stabilization rounds.

### Known limitations

- The plan is valid when executed **in order, one action at a time**; `depends_on` is used to prune
  after a failure, not to parallelize. The daemon (017) must run in parallel only transfers
  with no common dependency and no structural action interleaved.
- A file the user moves into an unreadable folder appears deleted (proof = absent from the
  complete folder that contained it): it is moved to the Proton trash, and is recoverable.
- An inode reused by a new file of the same type elsewhere is seen as a move followed by an
  edit (the old version remains in the revision history).
- Crash between a rename to a conflicted copy and the write of the set-aside record: to be closed
  by the executor (014, ARCHITECTURE § 9), otherwise a "copy of the copy" appears (nothing is lost).
- Moving a folder to the local trash carries only its identity: the executor must re-verify
  its contents just before (013).
- A file with multiple links is one node per path (uploaded as many times).
- No property tests yet (011, which starts from the in-memory world of this ticket).

### Live tests

None: the engine does not talk to Proton (no I/O). The live tests of the sync are
ticket 016.

### Updated documents

ARCHITECTURE § 5 (`synced` row set aside, uniqueness), § 6.2 (pairing order, restorations,
hash requests, cascading proofs), § 6.3 (implementation, actions, row uniqueness,
parking, conflicted copies, `.pdrive`), § 6.7 (counting and floor, implementation), § 9 (three
resume rows), § 15 (engine tests). Tickets 011, 012, 013, 014: "Inherited from
ticket 010" sections.
