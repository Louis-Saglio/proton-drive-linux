# 019 — Selective sync: `pdrive exclude add|remove|list`

Depends on: 018

## Objective

Exclude folders the way Dropbox does: an excluded folder stays in the cloud and leaves the disk; an
exclusion never produces a remote deletion.

## Context

- `ARCHITECTURE.md` § 6.5.
- Note 12 § 4.1 (B197: adding an exclusion pattern put the remote copy in the trash).
- Note 09 § 7 (outputs of `dropbox exclude`).

## Work

1. `exclusion` table, states `RemovingLocal` → `Active`; resume after a crash between the steps.
2. `exclude add`: refused if the local subtree is not fully synced (clear message); otherwise a
   transaction (exclusion + forgetting the `synced` rows of the subtree), then the local folder goes
   to the XDG trash.
3. Excluded nodes: neither scanned nor downloaded, events ignored; a local folder recreated under an
   excluded name → "selective sync conflict", neither uploaded nor deleted.
4. `exclude remove`: download of the subtree, merge if a local folder with the same name exists.
5. Outputs: `Excluded:` + sorted paths, `No directories are being excluded.`,
   `No longer excluded:`; paths relative to the root, folders only.

## Acceptance criteria

- Tests: add/list/remove; add on a subtree with a file not uploaded → refused, nothing
  deleted; crash between the two steps of add → resume; property (generators of ticket 011
  extended): no sequence of exclusions and changes produces a remote trashing in an excluded
  subtree.
- `filestatus` of an excluded path → `excluded`. `./gate.sh` green.

## Files involved

`crates/engine/src/`, `crates/pdrive/src/{sync/,cli.rs,ipc.rs,state.rs}`.

## Inherited from ticket 018

- `filestatus` is decided by `pdrive_engine::status::file_status` on `PathFacts`;
  today only `.pdrive` at the root gives `Place::Reserved` → `excluded`
  (`daemon/serve.rs::place_of`). An active exclusion must lead there too (a path under an
  excluded folder), and `FileStatus::Excluded` already exists. The snapshot (`serve::Snapshot`) is
  the place for exclusions if `filestatus` must see them without reading the database; otherwise
  `StateReader` (read-only) can read the `exclusion` table.
- `exclude add|remove` will go through the socket like `reset`: `hold` flag, then a message to the
  control, served before any execution (`Control::hold_while_paused`), reply to the client once
  done; daemon stopped: directly on the database (see `cli::reset`).

## Implementation notes

Done:

- **Engine** (`crates/engine/src/exclusion.rs`, `delta.rs`, `reconcile.rs`, `status.rs`):
  `Exclusions` (excluded links) passed to `pair` and `reconcile`. A remote node that is excluded or
  under an excluded folder (`Anchoring::Excluded`) is paired with nothing, stays frozen and holds
  its place: never downloaded or touched, and a folder that contains it is never put in the Proton
  trash (`DeletionBlocked`). A synced node moved into an excluded folder by another client leaves
  the sync (`DeletionProof::Excluded`: local copy to the XDG trash if unchanged, otherwise the edit
  is sent back), unless what it has become is unknown (undecryptable or inapplicable name: frozen
  and reported, local copy kept). A local entry in the place of an excluded folder:
  `SelectiveSyncConflict`, frozen, neither uploaded nor deleted. Pure decisions `excludable` (what
  `exclude add` can do, detailed `Pending` refusals) and `removal` (what remains of an exclusion
  stopped halfway), `remote_path` (current path of an excluded folder), `Place::Excluded` for
  `filestatus`.
- **Database**: schema 6, `exclusion` table (`link_id`, `path`, `stage` `removing_local`/`active`),
  audit cause `excluded`; `reset` keeps the exclusions.
- **Orchestrator** (`crates/pdrive/src/sync/exclusion.rs`): `add` in two durable steps (exclusion
  `removing_local`; then local folder to the XDG trash, re-checked contents included, and a
  transaction that forgets the rows, activates the exclusion and writes the audit), `remove`,
  `list`, `resume` (at the end of `recover`); `sync_once` passes the active exclusions to the
  engine; a local copy put in the trash because its node entered an excluded folder has its own
  message (`moved in Proton Drive into a folder excluded from the sync, where it stays`) and the
  audit cause `excluded`.
- **IPC, daemon, CLI** (`ipc.rs`, `daemon/{mod,serve}.rs`, `exclude.rs`, `cli.rs`, `lib.rs`):
  `pdrive exclude [list]|add|remove <folder…>`; requests `exclude_list` (served from the
  snapshot), `exclude_add`, `exclude_remove` (`hold` flag then control, like `reset`); daemon
  stopped: directly on the database. Dropbox-style outputs (`Excluded:`, `No directories are
  being excluded.`, `No longer excluded:`), paths relative to the root, refusals on the error
  output and exit code 1. `filestatus` of an excluded folder or of a path below it: `excluded`.
- **Tests**: 22 engine scenarios (`crates/engine/tests/exclusion.rs`); a third seeded property
  (`exclusions_never_touch_an_excluded_folder_and_lose_nothing`, generators of ticket 011 extended
  with `Exclude`, `Include`, `LocalAtExcluded`): no plan acts on a visible excluded node, each one
  is still in Proton Drive after every cycle (neither it nor a folder above it was put in the
  trash), and at rest both sides are equal apart from exclusions and reports; 11 orchestrator tests
  (`crates/pdrive/tests/exclude.rs`: add/list/remove, refusal of a folder with a file not uploaded
  without removing anything, stop before the trash, after the trash, after the transaction, stop
  then change → abandon, folder only remote, selective sync conflict then merge, file moved into an
  excluded folder then back to inclusion, `reset`); 2 end-to-end scenarios of the binary
  (`tests/cli_status.rs`: daemon running — refusal while paused, exclusion, `filestatus`, remote
  changes ignored, conflict, inclusion and merge, nothing in the Proton trash; daemon stopped —
  refusal of a file and of a path outside the folder, `sync --once` touches nothing, inclusion);
  live test `tests/live_exclude.rs`, whose rehearsal against the fake server is in the gate. Gate:
  1,024 cases per property; long campaigns in release after the fixes below, green: seed 19 × 30,000
  cases and seed 2019 × 60,000 cases, all three properties
  (`cargo --config 'env.PROPTEST_CASES="60000"' --config 'env.PROPTEST_RNG_SEED="2019"' test
  --release -p pdrive-engine --test properties`).

Choices:

- **By link, not by path**: the exclusion follows the folder moved by another client and survives
  trash + restore; the recorded path is only used for display when the mirror no longer places the
  folder.
- **Order of the steps reversed** compared with the ARCHITECTURE plan (which forgot the rows in the
  very first transaction): the `synced` rows are kept until the local copy is in the trash. A
  resume can thus re-check the local copy, and an abandon (copy changed in the meantime, trash
  refused) leaves the sync exactly as before; the engine only sees an exclusion once it is active.
  ARCHITECTURE § 6.5 is rewritten accordingly.
- **The mirror also follows excluded folders** (refresh unchanged): the "ignored events" are
  ignored by the engine. `exclude remove` is thus immediate; the cost is to be measured in
  ticket 022 (noted in that ticket).
- **Strict refusal**: any local change not yet propagated, anything pdrive does not sync (link,
  non-UTF-8 name, unreadable folder), any node below that pdrive cannot verify in Proton Drive, a
  folder (or an ancestor) moved on one side and not yet synced: the local copy leaves the disk only
  if Proton Drive has the same. A remote modification not yet downloaded does not prevent it (the
  most recent version is in the cloud).
- A folder that is already excluded (or below one) is not an error (`AlreadyExcluded`, the list is
  printed); nested exclusions are kept as they are.
- A local folder with the same name as an excluded folder is frozen and reported (not renamed as
  Maestral does): nothing is touched there, `exclude remove` merges it.
- Daemon: `exclude add|remove` opens a `DiskFs` for the occasion and first does the startup resume
  if it has not been done; without a daemon, the CLI only does the resume of the exclusions (the
  rest of the journal comes back at the next sync, which hashes what it touched).

Defects found and fixed along the way:

1. **By the rehearsal of the live test** (against the fake server): a file moved by another client
   into an excluded folder left the disk, then never came back on inclusion: the transaction that
   forgets a `synced` row also erased the mirror row of its node, which was still active. Only the
   verdicts now leave with a forgotten row (and what pdrive itself puts in the Proton trash). An
   in-memory test was added, which fails without the fix.
2. **By a long campaign of the property** (seed 19, 30,000 cases, release): a synced folder moved by
   another client and designated by its new path was taken for a folder "only in Proton Drive" and
   excluded without the checks of its local copy. Now refused (`changed in Proton Drive`), like a
   remote folder that contains a synced node; likewise a folder one of whose ancestors moved on one
   side.
3. **Same campaign**: a synced node with an undecryptable name under an excluded folder left the
   disk; it now stays frozen (its local copy is perhaps the only readable one, B212) and reported on
   its line; `exclude add` of a folder that contains one is refused (`cannot be checked in Proton
   Drive`).
4. The message `Moved to the trash: x (deleted in Proton Drive)` was wrong for a node that entered
   an excluded folder: dedicated message and audit cause.
5. In the harness: the invariant "nothing above an excluded folder is put in the trash" judged on
   the state before the plan, whereas the engine may legitimately first move the excluded folder out
   of a folder and then put the latter in the trash (the action depends on the move): it now
   checks, after every cycle, that each visible excluded node is still in Proton Drive. Mutants
   verified: exclusion ignored by the pairing, excluded folder that does not block the trashing of
   its parent (property); selective sync conflict not frozen (scenarios); startup resume absent,
   mirror row erased (orchestrator tests).

Known limits (also in ARCHITECTURE § 6.5):

- The scan walks an entry in selective sync conflict (without syncing it), and the mirror follows
  the excluded subtrees (cost to be measured, ticket 022).
- An excluded folder whose ancestor is missing from the mirror without proof is seen as orphaned
  (frozen, never deleted): its local place is no longer reserved while the mirror finds it again; a
  local folder created there would be uploaded and then refused by Proton (2500), which reschedules.
- Excluding while an ancestor is being moved on one side requires waiting for the sync (explicit
  refusal).
- Deviation from the prohibitions, to be reported: an editing script (text, no secret) was written
  by mistake to `/tmp/pdrive-edits/edit_props.py`, outside the repository; its deletion was refused
  by the environment. All the other working files are in `target/scratch/` (ignored by git). To be
  erased: `rm -r /tmp/pdrive-edits`.

Live tests (`tests/live_exclude.rs`, once, imported session, folder
`/proton-drive-linux-tests/exclude-20261128T121343Z`, put in the Proton trash at the end):
**succeeded on the first try**, 87 s, 0 session refreshes, no unexpected response. Upload of
`keep.txt`, `big/x.txt`, `big/sub/y.txt`; `exclude add big` refused as long as `big/pending.txt`
was not uploaded (nothing removed), then accepted: `big` in the temporary XDG trash,
`sync --once` "Up to date", remote `ls` intact; `put` "elsewhere" of `big/z.txt` and `other.txt`:
only `other.txt` downloaded; `mv` "elsewhere" of `keep.txt` into `big`: `Moved to the trash:
keep.txt (moved in Proton Drive into a folder excluded from the sync, where it stays)`, remote `ls`
shows `keep.txt` in `big`; `exclude remove big`: `big` recreated and its 5 files downloaded, final
local tree exact. Costs: 17 to 50 requests per run, 3 s of re-read waiting per run that follows a
write. The test ran before fixes 2 and 3 (edge cases it does not go through); its rehearsal against
the fake server, in the gate, passes on the final code.
