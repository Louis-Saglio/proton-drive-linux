# 011 — Engine: seeded property tests

Depends on: 010

## Objective

Prove, over millions of reproducible random combinations, that reconciliation converges,
terminates and never loses data, in the manner of CanopyCheck (Dropbox).

## Context

- `ARCHITECTURE.md` § 15 point 2.
- RESEARCH § 2.6 (CanopyCheck: a generated tree, then perturbed, plan executed until rest,
  termination, convergence, shrinking of the failing input).
- Note 07 § 9 (random test ideas from the Windows engine).

## Work

1. `proptest` generators: synced tree (bounded depth and width, with some names invalid on the
   local or remote side), independent local and remote perturbations (create, edit, rename, move —
   including moves that would form a cycle — delete file or folder, identical edits on both
   sides), incomplete observations (`Unknown`), undecryptable nodes.
2. In-memory simulator: applies a plan to two model trees (first assuming every action succeeds,
   then with random action failures), updates the synced state, starts again until rest.
3. Invariants: termination (≤ 10 cycles); convergence (both sides equal apart from items reported
   as inapplicable or frozen); no loss (every content written by a perturbation exists at the end,
   under a name, as a conflicted copy, or in the modeled trash of one side); idempotence (one more
   cycle at rest produces an empty plan); an `Unknown` observation produces no deletion; the
   guards block any deletion beyond the thresholds.
4. On failure, the seed and the shrunk input are printed; an environment variable makes it
   possible to raise the number of cases for a long campaign outside the gate.

## Acceptance criteria

- The properties pass with the default number of cases in the gate (total test time of the
  crate < 60 s in debug mode); a long campaign (≥ 100,000 cases) is run once and its
  result recorded.
- Every bug found is fixed in the engine and pinned by a unit test named in the table of
  ticket 010.
- `./gate.sh` green.

## Files concerned

`crates/engine/Cargo.toml` (proptest as a dev dependency), `crates/engine/tests/properties.rs`,
`crates/engine/src/`.

## Inherited from ticket 010

- The in-memory world already exists: `crates/engine/tests/common/mod.rs` (local and remote trees,
  `synced` rows, perturbations, a **strict** executor that panics on any violated precondition,
  `sync()` until rest, `assert_converged`, `assert_nothing_lost` which counts the trashes and the
  revision history, `apply_crashing` for a crash between an effect and its row). The `proptest`
  generators only have to produce sequences of perturbations of this world; the interruption suites
  (`tests/interruptions.rs`) give the three failure modes to take up again as properties (stop
  after an action, failure of an action, crash before its row is written).
- The harness hashes everything up front (`sync()` refuses a plan with hash requests): also
  generate unhashed files and satisfy `Plan::hash_requests` in the loop.
- Invariants already checked by the harness, to keep: `synced` rows unique by `(parent, name)`
  after each action (`SyncedTree::new` on each plan), no `Stalled` report and no
  `NoConflictName`.
- The harness's perturbation names (`local_*`, `remote_*`) assume existing paths; the generators
  must choose among the paths that are present.

## Implementation notes

### Done

- `crates/engine/tests/properties.rs`: two `proptest` properties, launched by an executor that
  fixes the gate seed (`GATE_SEED`, never red by chance) and 256 cases, unless
  `PROPTEST_RNG_SEED` / `PROPTEST_CASES` say otherwise (passed through
  `cargo --config 'env.PROPTEST_CASES="100000"' …`). On failure: the seed, the command that
  replays it, the shrunk input, and the **trace** of the shrunk case as calls to the harness
  (`synced_file("a", "v1")`, `remote_move(…)`, `// cycle, [(0, LosesRecord)]: [plan]`), directly
  transposable into a unit test. Bounded shrinking (65,536 steps, 60 s).
  - `reconciliation_converges_terminates_and_loses_nothing`: synced tree (depth ≤ 3,
    names from a small set that forces collisions: case, extension, hidden file, conflicted copy
    name, parking name, `.pdrive`); one to three rounds of independent perturbations
    (create, edit in place / by new inode / without hashing / `touch`, rename,
    move, delete, multiple links, symbolic links, non-UTF-8 names, unreadable folder;
    remotely: edit with or without SHA-1, new revision with the same content, create, move,
    trash with full cascade or limited to the known nodes, unapplicable name, undecryptable
    node, incomplete listing, node absent from the mirror; on both sides: same edit,
    same creation, same move, crossed moves forming a cycle), each followed by 1 to
    3 cycles that are clean, stopped, or in which some actions fail / lose their response / crash;
    then rest with what is frozen, lifting of the incomplete observations, rest.
  - `guards_hold_deletions_beyond_the_thresholds_until_confirmed`: folders of 0 to 70 files,
    deletions of whole folders on one side, perturbations, remote mode `Steady`, `Bootstrap`
    or `Resync`, without confirmation until rest, then confirmation.
- Invariants checked: strict executor on every action; `synced` valid after each cycle;
  never `Stalled` or `NoConflictName`; rest in ≤ 10 work cycles (before and after the lifting);
  exact convergence and **no report** when nothing unsyncable was created, otherwise
  equality apart from what the reports freeze (closure across the local, remote and synced
  trees, through the engine's pairing); no loss (every content written exists on one
  side, frozen included, in a trash or in the revision history; a content destroyed by
  the user is forgiven only if it existed nowhere else); deterministic plan and
  identical extra cycle; nothing that an unreadable folder, an incomplete listing, a node
  absent from the mirror, an undecryptable or inapplicable node, `.pdrive`, a symbolic link or a
  non-UTF-8 name protects is deleted (checked after each cycle); guards: no
  deletion beyond the thresholds either per cycle or **cumulatively** until rest, no local trash
  outside `Steady`.
- Harness (`tests/common/mod.rs`): `apply_with` and `Mishap::{Fails, LosesRecord, Crashes}`
  (the dependents of a failing action are skipped, the rest continues; `apply` and
  `apply_crashing` go through it); refusal 2500 when the name is taken by a node that the mirror
  does not show (the mirror learns it); `remote_trash_known` (the mirror cascades the verdict to
  the synced nodes); `remote_trash_top_only` also trashes what is underneath; `MoveRemote`
  refuses a move under itself; stricter loss check
  (`forgive`, `assert_nothing_lost_anywhere`); trace of the perturbations.
- `tests/found_by_properties.rs`: one test named per bug found (below), on its shrunk case;
  `tests/conflict_name.rs`: `parking_names_are_recognized_as_such`.

### Bugs found, fixed in the engine, pinned by a named test

All in `tests/found_by_properties.rs` (the shrunk case of each), unless stated otherwise.

1. **Endless loop**: the row of a new folder, parked while a frozen row held its place,
   changed its parking name on every cycle (`.pdrive-swap-1-A` ↔ `-2-A`). A row already
   parked under a parking name of that name stays there, and an adoption that changes nothing is not
   emitted (`is_swap_name_of`). `a_row_parked_behind_a_frozen_row_stays_parked`.
2. **Violated precondition**: the revision of a file was downloaded before the move of the
   same file (which was waiting for a name freed further on); the move then waited for the old
   inode. A revision waits for the moves of its node.
   `a_downloaded_revision_waits_for_the_move_of_its_file`.
3. **Invalid database**: two rows legitimately share the inode of a file with multiple links
   (synced by path); `SyncedTree::new` refused it. Uniqueness now holds only for
   folders (and between folder and file); a shared inode pairs nothing (pairing by
   place takes over). `two_rows_may_share_the_inode_of_a_hard_linked_file`,
   `only_files_may_share_an_inode_in_the_synced_state`.
4. **Two rows in the same place**: a move recorded a place freed by an earlier `forget` without
   depending on it; the forget failed. Any action that takes a place freed earlier
   depends on the action that frees it. `a_row_never_takes_a_place_whose_release_failed`.
5. **Row cycle**: a row placed under a row that the plan moves earlier did not
   depend on it. `a_row_never_hangs_under_a_row_whose_move_failed`; and the same thing one
   level higher (the move of an **ancestor** of the parent failed: also a cycle, which the
   test first revealed through an endless loop in its own check):
   `a_row_never_hangs_under_a_row_whose_ancestor_s_move_failed`. These are bugs 5 and 12.
6. **Deadlock** (`Stalled`): the trash of a folder waited for the last move of a
   child already parked out of it, which waited for the folder's name. The trash no longer waits for a
   descendant whose row has left. `a_folder_to_trash_makes_way_for_its_child_taking_its_name`.
7. **Deadlock** (`Stalled`): a folder to be discarded occupied the place of a folder to be created, and a
   child had to move from one to the other. The node to be discarded is parked in turn (its row too),
   then discarded from the parking. `a_folder_to_trash_is_parked_when_its_name_is_wanted`.
8. **Deadlock** (`Stalled`): the parking name, free on both sides, was held by a row
   (a user folder named like a parking name, moved). The parking also avoids the places
   of the rows. `a_parking_name_avoids_the_places_rows_hold`.
9. **Orphan row** (`MissingParent`): a row set aside (edit conflict) whose return
   download was done but not recorded was found again but never adopted,
   then the trash of its former folder left it without a parent. It is adopted, and a
   trash waits as long as a descendant row still hangs under its own.
   `a_set_aside_file_found_again_is_bound_and_keeps_its_parent`.
10. **Wrongful deletion**: on the remote side, a node absent from the mirror under a folder put in the
    trash was inferred deleted (`AncestorDeleted`) even though it had left it before; its local
    version went to the trash. On the remote side, each node now requires its own
    verdict (the mirror cascades, contract below).
    `a_node_that_left_a_folder_before_its_trash_is_not_taken_for_gone`; the two 010 tests that
    froze the old inference are rewritten for the new rule
    (`tests/delta.rs::absent_under_a_deleted_folder_is_deleted_locally_but_needs_its_own_proof_remotely`,
    `tests/reconcile.rs::folder_trashed_remotely_known_only_at_its_top_waits_for_its_children_s_verdicts`).
11. **Silent freeze forever** (same cause as 10): a folder trashed remotely
    is restored to keep a local addition while the trash of its files waits for
    a confirmation; the restoration gives its row a new link, and the files, proved gone
    by their ancestor alone, lost their proof. With the cascade contract, they keep theirs.
    `a_salvaged_folder_s_files_stay_proved_gone_while_their_deletion_waits`.

### Choices

- **Mirror contract** (ARCHITECTURE § 6.2, ticket 015 updated): the mirror cascades the verdict of
  a removed folder to every descendant it knows and only asserts it after re-reading what came out
  of it; the engine no longer infers a remote deletion from the ancestor. Only the mirror knows the
  old links (a restore gives the folder's row a new one), so the fix could not live in the engine
  alone. Visible consequence: a remote folder moved to the trash, where a descendant does not yet
  have its verdict, stays in place locally, with `DeletionBlocked` (transient).
- **What the engine cannot protect** (accepted, no loss): a remote node that the mirror does not
  show (created or moved elsewhere by another client, event not read yet) goes to the Proton trash
  along with a folder that pdrive puts there; a local node moved into an unreadable folder appears
  deleted (limit already noted in ticket 010). The protection invariants take this into account
  precisely: the protection of a node absent from the mirror only holds as long as it is absent and
  the engine knows where it is (its ancestors are synced), and it lapses as soon as its departure
  is proven.
- Fixed seed in the gate rather than a random one: the gate stays reproducible; exploration is done
  through campaigns. No `proptest-regressions` file (the seed is enough to replay, and every bug
  found becomes a named test).
- `proptest` without `fork` or `timeout`, with `handle-panics` (panics during shrinking are
  silenced): no more dependencies than necessary.
- The harness applies the **same** strict preconditions as in ticket 010; the only exceptions,
  modeled like the real server: a name taken by a node invisible to the mirror is refused (2500)
  and the mirror learns that node; before asserting the trashing of a folder, the mirror re-reads
  what it believed was inside.

### Known limitations

- The in-memory world remains a model: a single local device (no second file system), no files that
  change during their transfer (ticket 013/014), no latency or ordering of remote events (the
  "absent mirror" models the delay; the stream itself is ticket 015), and multiple links are modeled
  by the single flag `HardLinks::Multiple` (two paths sharing the inode only in named test 3).
- Bounded size (≤ 14 starting nodes, depth ≤ 4, ≤ 3 rounds of ≤ 8 perturbations) for speed and
  shrinking; large volumes remain covered by `tests/large.rs` and ticket 022. The guards property
  goes up to ~200 nodes.
- The limits already noted in ticket 010 remain (file moved into an unreadable folder seen as
  deleted, copy of the copy after a crash during a rename to a conflicted copy, file with multiple
  links uploaded once per path; renaming such a file produces a conflicted copy, with no loss).
- A remote folder moved to the trash with only the folder's own verdict (a mirror that does not
  cascade, outside the contract) stays in place locally as `DeletionBlocked` until the descendants'
  verdicts arrive.
- "An exclusion deletes nothing" waits for exclusions (ticket 019, already planned in its criteria
  with these generators).

### Long campaigns (outside the gate, `--release`)

Command: `cargo --config 'env.PROPTEST_RNG_SEED="<seed>"' --config
'env.PROPTEST_CASES="<cases>"' test --release -p pdrive-engine --test properties <property>`.

- During development, seeds 1 to 8 and the gate's seed (from 256 to 300,000 cases): the gate's seed
  and seeds 1, 2, 3, 4, 5 and 7 found the bugs above, fixed as they came up (6 and 8 found nothing
  more), as well as inaccuracies in the invariants themselves (fixed by distinguishing what the
  engine can know from what it cannot: race with a lagging mirror, ticket 010 limits).
- On the final code: `reconciliation_converges_terminates_and_loses_nothing`, seeds 2 (150,000
  cases, 39 s), 3 (150,000, 39 s), 9 (400,000, 103 s) and 10 (300,000, 79 s), for
  **1,000,000 cases, all green**; `guards_hold_deletions_beyond_the_thresholds_until_confirmed`,
  seed 9, **100,000 cases, green** (189 s; mass deletions held in about 90% of cases).
- In the gate: fixed seed, 1,024 cases per property, ~15 s in debug; crate tests: 144, ~16 s.
- Profile of a 2,000-case sample: 81% of perturbations apply; all kinds of actions are executed
  (adoptions, uploads, downloads, revisions, moves on both sides, trash on both sides, conflicted
  copies, forgets), ~3,400 reports.

### Live tests

None: the engine does no I/O (the live tests of sync are ticket 016).

### Updated documents

ARCHITECTURE § 5 (local identity shared between files), § 6.2 (node-by-node remote proof, mirror
contract), § 6.3 (parking of nodes to discard, parking names and row places, stable parked row, row
dependencies, revision after moves, adoption of a retrieved set-aside row), § 15.2 (implementation
of the properties). Ticket 015: section "Inherited from ticket 011" (mirror contract).
`crates/engine/Cargo.toml`: `proptest` as a dev dependency, justified.
