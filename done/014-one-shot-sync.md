# 014 — One-shot sync (`pdrive init`, `pdrive sync --once`)

Depends on: 008, 011, 013

## Objective

First usable product: `pdrive sync --once` makes the local folder and the configured remote folder
converge, in both directions, with conflicts, trash, guards and recovery after a crash.

## Context

- `ARCHITECTURE.md` § 3 (ports), § 6, § 8, § 9, § 11 (`init`).
- Note 10 § 10.10 (invariants S3–S5, S11).
- Note 12 § 4.1–4.3.

## Work

1. `pdrive init --local <folder> [--remote </path>]`: records the configuration (local root
   created if absent, `.pdrive/root-id` marker, remote folder resolved by `link_id`,
   `ClientUID` of this machine).
2. `RemoteDrive` port (in `pdrive`) and its adapter on `pdrive-proton`; in-memory implementation
   for the tests.
3. Remote mirror for this ticket: full listing of the synced folder (acceptable for a one-shot
   command); a node of `synced` missing from the listing is **re-read by ID**: explicit trash →
   proof of deletion; missing from the re-read → `Unknown` (no deletion in this ticket; confirmed
   absences will arrive with events, 015).
4. Orchestrator: observe → reconcile → execute action by action with preconditions, intent journal
   (§ 9: intent → effect → transaction that updates `synced`/the mirror and closes the intent),
   per-item failures (`retry`), guards (waiting for confirmation, nothing deleted).
5. Recovery: at startup, remaining intents → nodes to re-check, cleanup of `.pdrive/tmp/`.
6. Crash injection: the orchestrator tested with in-memory `LocalFs` and `RemoteDrive`, interrupted
   at each boundary (before/after effect, before/after transaction), reloaded from the database,
   restarted.

## Acceptance criteria

- End-to-end scenarios (binary + fake server + temporary folder): first upload of a tree;
  first download of a tree; merge of two non-empty trees (no deletion); local edit; remote edit;
  edit conflict (copy created and uploaded, remote name kept); rename and move on each side;
  deletion on each side (Proton trash / XDG); edit against deletion; local root emptied → stop
  without deleting anything; 100 local deletions → waiting for confirmation.
- Property with crash injection: after recovery, same invariants as in ticket 011 (convergence,
  no loss, no duplicate).
- `./gate.sh` green.

## Files involved

`crates/pdrive/src/{sync/,remote.rs,cli.rs,config.rs}`, `crates/pdrive/tests/sync_once.rs`.

## Inherited from ticket 008

- The `ClientUID` is no longer in the configuration (`settings`): it lives with the session
  (`AuthenticatedClient::client_uid`, ARCHITECTURE § 4.2); do not create a second one.
- Uploading a local edit: `DriveClient::upload_revision(file, parent, synced.revision_id,
  …)`, with the revision **from `synced`**, never one from a recent listing. Results to translate
  into decisions: `RevisionChanged` → both sides changed (edit conflict, or pseudo-conflict
  if the remote SHA-1 equals the local one, B298); `DraftByOtherClient` → retry later
  (`retry`), nothing else; `Changed` (moved, trashed) → replan; `CommitUnconfirmed` → re-read at
  the next cycle, never resend blindly; `UploadedRevision` → `synced` receives **what was
  uploaded** (`revision_id`, `sha1`, `size`), never a re-read (B250/B254).
- Remote creation: `UploadError::DraftByOtherClient` (another client is uploading the same name) →
  retry later; `AlreadyExists` → merge or conflict according to § 6.4.

## Inherited from ticket 010

- One cycle: `guards::check_roots` → observation (with the hashes requested in the previous cycle)
  → `reconcile` → `guards::hold_deletions(plan, synced, mode, authorization)` → execution **in
  order**, skipping any action whose dependency (`depends_on`) failed or was held.
  A plan with `hash_requests`: hash, then reconcile again before executing (the nodes concerned
  are absent from the plan).
- `UploadRevision.expected_revision` is the revision from `synced`, or the current revision when
  the engine has proven (same SHA-1) that it carries the synced content — never any other.
- `ConflictLabel`: host name (`DeviceName`, ≤ 64 bytes, no `/`) and **local** date-time
  (`ConflictTime`) supplied by the orchestrator; without a date library: read the time zone
  (`/etc/localtime`, TZif format) or write the UTC time — a decision to make and record here.
- "Set aside" rows and rows with a hidden name `.pdrive-swap-N-…`: normal transient states of
  `synced`, which the next cycle resolves; do not "repair" them.
- `ReportUnsyncable` feeds `status` / `filestatus` ("unsyncable", "deletion blocked",
  "name taken"); `GuardedPlan::mass_deletion` feeds "N deletions pending".
- The engine's interruption suites (`crates/engine/tests/interruptions.rs`) are the model for the
  crash injection requested here: same scenarios, with the real database and the in-memory ports.

## Inherited from ticket 012

- Database: `StateDb::open(&state::state_directory(XDG_STATE_HOME, HOME)?)` (to be read in
  `main.rs` and passed through `Environment`, like the other variables); `OpenStateError::Locked`
  → "another pdrive is already using …"; `SchemaMismatch`/`Damaged`/`NotPdrive` → display the
  error as is and stop (never recreate).
- `pdrive init`: `local::scan::create_root_marker(root)` then `save_settings` with the identity
  of the root (`dev`, `ino` read after the marker is created), the marker, the volume, the share,
  the link and the display path of the remote folder, and the `DeviceName`.
- Local observation: `scan(root, &HashPolicy::new(&synced, &plan.hash_requests))`;
  `ScanError::RootMissing` → `LocalRootState::Missing` for `check_roots`; otherwise
  `LocalScan::root_state()`. `ScanError::KeptChanging` (entries were moving during each
  traversal): do nothing this cycle, retry later (message "… kept changing …"), never a partial
  observation. `LocalScan::hash_failures`: unreadable files, to be reported.
- Mirror: `save_mirror_node` / `load_mirror`, then `state::remote_observation(root, &mirror)`.
  A node re-read by ID and found in the trash stays in the mirror with
  `MirrorPresence::Gone(RemoteGone::Trashed)` as long as a `synced` row names it (this is the
  engine's proof of deletion); its mirror row is erased when the `synced` row is forgotten.
- The `retry` table does not exist yet: add it (and increment `SCHEMA_VERSION`, to 3: version 2
  added `audit`).

## Inherited from ticket 013

- Local port: `pdrive::local::LocalFs`; disk `local::fs::DiskFs::open(absolute root,
  data_home)` with `data_home = local::trash::data_home(XDG_DATA_HOME, HOME)?` (to be read in
  `main.rs` and passed through `Environment`, like `XDG_STATE_HOME`); memory
  `local::memory::MemoryFs::new()` (helpers: `create_folder`, `write_file`,
  `save_file_atomically`, `create_symlink`, `remove`, `rename`, `read`, `file_state`, `tree`,
  `trashed`, `temporaries`, `put_temporary`, `interfere_before_next_effect`, `fail_next_effect`).
  Local observation goes through the port: `fs.scan(&HashPolicy::new(&synced, &requests))`
  (`DiskFs` calls `local::scan::scan`).
- Mapping of the plan's actions:
  - `Download`: `create_temp` → verified download into the temporary (`Temp: Write`) →
    `publish_new(temp, destination)` → the row receives **the returned state** (read before the
    rename), never a `stat` afterwards. Failed download: `discard_temp`. `Taken` → replan
    (the next cycle sees a creation conflict).
  - `DownloadRevision`: `replace(temp, destination, &expected, &label)` → row with
    `Replaced::state`; `PreviousVersion::KeptAsConflictCopy` → `audit` row (`ConflictCopy`,
    `EditedDuringDownload`) — the copy is a new local file that the next cycle uploads;
    `Trashed` → `audit` (`TrashedLocally`, `EditedDuringDownload`); `LeftInTemporaries` → report
    it (the startup cleanup will move it to the trash). `TargetChanged` → replan.
  - `CreateLocalFolder`: `create_dir` → identity for the row.
  - `MoveLocal`: `move_node(from, to, &expected)`.
  - `RenameLocalToConflictCopy`: `rename_to_conflict_copy(from, to, &expected)` (the name chosen
    by the plan; `Taken` → replan, never another name: the intent recorded that one) then
    `audit` (`ConflictCopy`, `EditConflict`).
  - `TrashLocal`: `TrashExpectation::for_action(&expected, &path, &plan_observation)`;
    `None` → do not trash (replan); otherwise `trash(path, &expectation, now)`
    → `audit` (`TrashedLocally { trashed_as }`, `DeletedRemotely`) then forgetting the `forgets`
    rows, same transaction as the closing of the intent. `NoTrash` → the item stays, error
    reported (`status`), never a deletion.
  - `TrashRemote` succeeded → `audit` (`TrashedRemotely`, `DeletedLocally`).
- Startup: `clean_temporaries(now)` **before** any cycle; each `TrashedLeftover` →
  `audit` (`TrashedLocally`, `LeftByInterruptedReplacement`, subject `.pdrive/tmp/<name>`); the
  `stuck` ones are reported. Purge `prune_audit(now − AUDIT_RETENTION_SECONDS)` at startup.
- Local time: the port takes a `ConflictTime` (local civil date) for `DeletionDate` and for the
  label of the copies; the TZif or UTC decision (inherited from ticket 010) applies to both.
  The `audit` is dated in Unix seconds (`state::UnixSeconds`).

## Implementation notes

### Done

- **`pdrive init --local <folder> [--remote </path>]`** and **`pdrive sync --once
  [--allow-deletions]`** (`crates/pdrive/src/lib.rs`), described in ARCHITECTURE § 11. In an
  imported session (the only possible login before 020), `init` rejects any remote folder outside
  `/proton-drive-linux-tests` (usage error, nothing created); `sync` compares the folder resolved
  by its path with the registered link before acting. `Environment` now carries `XDG_STATE_HOME`,
  `XDG_DATA_HOME` and `HOME` (read in `main.rs`).
- **`RemoteDrive` port** (`remote.rs`), **`ProtonDrive`** adapter on `DriveClient`
  (`remote/proton.rs`, nodes from the last listing kept with their folder keys, each write
  checking that the node is still in the expected place before calling `DriveClient`, which
  re-reads by ID) and **`MemoryDrive`** (`remote/memory.rs`). On the `pdrive-proton` side:
  `read_link_states`, `ListedNode::set_revision`, `AuthenticatedClient::is_signed_out`.
- **This ticket's mirror** (`sync/mirror.rs`, pure): full listing, nodes absent from `synced`
  re-read by ID with their parents; in the trash or under a node in the trash → `Trashed`;
  otherwise no verdict (frozen). ARCHITECTURE § 7.2.
- **Orchestrator** (`sync/mod.rs`): `recover` then `sync_once`, ARCHITECTURE § 9; each action of
  the plan translated according to the correspondence inherited from ticket 013 (download into a
  temporary file then `publish_new`/`replace`, row with the returned state; local trash through
  `TrashExpectation::for_action`; conflicted copy under the name chosen by the plan, row set
  aside and `audit`; upload with the revision from `synced`, row = what was uploaded).
  `LocalFs::open_source` added to the port (upload read from the verified descriptor).
- **`retry` table** (`SCHEMA_VERSION` 3), **`replace_mirror`**.
- **Local time**: `local_time.rs` (TZif + POSIX rule, UTC fallback) — decision inherited from
  tickets 010 and 013: local time, not UTC.
- **Tests**: `tests/sync_once.rs` (11 end-to-end scenarios: binary + fake server + temporary
  folder, all the acceptance criteria; remote tree re-read by `proton-rpgp` alone),
  `tests/sync_crash.rs` (crash at **every** boundary of every scenario of the engine's
  interruption suites and of 12 random seeded perturbations, real database reopened; remote write
  failing or response lost; interrupted conflicted copy), `open_source` contract on disk and in
  memory (`tests/local_fs.rs`), `retry` and `replace_mirror` (`tests/state.rs`), unit tests for
  the mirror, the local time and the device name.

Long crash-injection campaign: seeds 100 to 249 (150 cases, every boundary of every run), green
in 292 s (`cargo --config 'env.PDRIVE_CRASH_CASES="150"' --config
'env.PDRIVE_CRASH_SEED="100"' test -p pdrive --test sync_crash random`). Gate: green.

### Bug found by crash injection (fixed)

Crash between the publication of a download and its transaction (edit conflict: copy made, remote
version published, row not written): on restart, the published file was a "new file" with an
unknown SHA-1 (nothing asked for it to be hashed), so the engine could not recognize it as the
remote content and made a second conflicted copy of it — the remote version twice. Fix: `recover`
returns the local paths of the remaining intents (`Recovery::verify`), hashed by the first scan
(`HashPolicy::and_paths`) — this is the "re-verification" of an intent's nodes that § 9 calls
for. The engine could also request this hash itself (pairing 3b in `delta.rs`, as the
create/create merge does): not done, the engine did not change in this ticket.

### Live test (28 Nov, `tests/live_sync_once.rs`, once, after the rehearsal against the fake)

Succeeded on the first try, in `proton-drive-linux-tests/sync-20261128T065047Z/` (put back in the
trash at the end), with temporary `HOME`, `XDG_STATE_HOME` and `XDG_DATA_HOME`: `init`, first
`sync --once` (folder `docs` created, 3 files uploaded, 3.1 s), second (`Up to date`, 5.3 s),
local edit + `put --replace` + `rm` of a file, `sync --once` (revision uploaded, revision
**downloaded** — a file created by the test —, file deleted elsewhere sent to the temporary XDG
trash: re-reading a node in the trash by ID works on the real server, 6.8 s), local deletion +
`sync --once` (Proton trash, 4.3 s). 37 s in all, no output contained a token, no error code, no
CAPTCHA. The durations are those of the production limiter (10 requests/s); the state of the
session file was not re-read by the agent (reading outside the repository was refused by the
environment), the binary rewrites it itself as in tickets 001–009.

### Choices

- The mirror is a full listing at every cycle (costly but true); the mode is recorded as `Steady`,
  hence local deletions are allowed (XDG trash). A node that left the synced folder is frozen,
  never deleted (no `LeftScope` verdict before 015).
- Within one run: a failure (`Failed`) is not retried, a "reschedule" at most 3 times per
  subject; `sync --once` does not read the `retry` deadline (the next run retries). Intents are
  also closed after a failure: every cycle re-observes everything.
- The row of an upload records the file as opened (a change during the read is seen at the next
  scan and uploaded again); `source_stability` was considered then removed (YAGNI).
- Against the fake server (`127.0.0.1` override only), limiter at 1,000 requests/s.
- The CLI stays in `lib.rs` (no separate `cli.rs`/`config.rs`: the settings are the `settings`
  table from ticket 012).
- The `Runner`'s internal errors share a private `Halt` type (the steps of a same executor stop
  for the same reasons); each public function has its own.

### Known limitations

- File modified during the upload then put back to its original date and size: not uploaded again.
- `CreateRemoteFolder` does not re-verify the identity of the local folder before the effect (the
  port has no isolated `stat`): a folder replaced during these moments would be seen at the next
  cycle as deleted (Proton trash, hence recoverable) and recreated.
- A download interrupted after publication is recognized thanks to the journal; if the database
  were lost in the meantime, the merge would make a conflicted copy (no loss).
- Sequential transfers, one at a time (workers: 017/022).
