# 015 — Remote events: cursor, mirror, re-read by ID

Depends on: 014

## Objective

Detect remote changes through the Drive event stream (a Proton requirement), without ever inferring
a deletion from an absence, and while absorbing the echo of our own writes.

## Context

- **Note 10 § 10 in full**: principles, tables `volume_state`/`remote_node`/`remote_dirty`/
  `folder_scan`/`own_op`, ingestion, re-read and decision table, folder examination, bootstrap and
  `Refresh`, cadence, guards, echo, invariants S1–S15, scenarios T1–T24, vectors of appendix A.
- `ARCHITECTURE.md` § 6.6, § 7.2.

## Work

1. `pdrive-proton`: `latest_event_id`, `events_since(cursor) -> EventPage { events, next, more,
   refresh }`, re-read of nodes by batches of IDs (already in 003), codes 2061/2501.
2. `pdrive-engine`: pure function `decide` (table in note 10 § 10.4) and ancestry/scope.
3. `pdrive`: ingestion (marks + cursor in the same transaction), re-read, folder examination,
   bootstrap (`events/latest` before any listing), `Refresh` (mirror never emptied, deletions
   held until rest), absences confirmed twice at ≥ 30 s, quarantine of the undecryptable,
   echo absorbed via `intent`/`own_op`.
4. `sync --once` now uses the mirror maintained by the events (first run: full bootstrap).
5. Fake server: per-volume event journal (opaque unordered IDs, `More`, `Refresh`, empty advance,
   duplicates, disorder, read delay, 2501).

## Acceptance criteria

- Scenarios T1–T24 of note 10 § 10.11 are tests (fake server), and invariants S1–S15 are verified
  by a model test (random remote operations, random failures).
- `./gate.sh` green.

## Inherited from ticket 011 (mirror contract, ARCHITECTURE § 6.2)

- The engine no longer infers on the remote side a deletion from a deleted ancestor: **each**
  synced node that has disappeared must have its own verdict in `RemoteObservation::gone`. The
  mirror therefore cascades the removal of a folder (trash, deletion, leaving the scope) to all
  the descendants it knows, and keeps these verdicts as long as a `synced` row names them (a
  restoration of the folder gives its row a new link: only the mirror still knows the old links of
  the descendants).
- It asserts the removal of a folder only after re-reading what left it (a node moved out of the
  folder before it was trashed has not gone).
- A 2500 refusal (name taken) names the conflicting link: re-read it, so that the next cycle sees
  it.
- A node never seen by the mirror under a folder that pdrive trashes goes with it into the Proton
  trash (unavoidable race, without loss); the model test of the criterion below tolerates it, but
  not a known node being deleted without a verdict.

## Inherited from ticket 012

- `remote_dirty`, `folder_scan` (and `own_op` if `intent` is not enough for the echo) are not yet
  in the schema: add them to `crates/pdrive/src/state.rs` and increment `SCHEMA_VERSION`.
  `remote_node` already carries `presence` (`active` or the `RemoteGone` verdict),
  `seen_generation`, `absent_strikes`, `previous_revision_id`, and `volume_state` carries the
  cursor (`EventCursor`), the mode (`RemoteMode`) and the generation. No `name_hash` in the mirror
  (note 10 § 10.2 has one): add it if the decision needs it.
- The cursor and the "to re-read" marks in the same `StateTransaction`.

## Files concerned

`crates/proton/src/events.rs`, `crates/engine/src/remote_decision.rs`,
`crates/pdrive/src/sync/remote_mirror.rs`, `crates/fake-proton/src/events.rs`.

## Inherited from ticket 014

- The orchestrator exists (`crates/pdrive/src/sync/mod.rs`, `sync_once`): its remote observation
  is `Runner::observe_remote` (full listing by `RemoteDrive::list`, then re-read by ID of the
  absent nodes and their parents, `RemoteDrive::read_states`) followed by `sync/mirror.rs::build`
  (pure) and by `replace_mirror` + `VolumeState { mode: Steady }`. It is **this block** that the
  events replace: ingestion → mirror kept up to date → `remote_observation`. The rest of the cycle
  does not change.
- The `RemoteDrive` port (`crates/pdrive/src/remote.rs`) will need `latest_event`,
  `events_since` and a **decoded** re-read by ID (name, revision, SHA-1: today `read_states` only
  returns parent and state); the Proton adapter keeps the listed nodes (`ListedNode`, folder keys
  included) because each `DriveClient` write takes one: with events, a re-read node must be
  decodable and then kept in the same way (its key goes through that of its parent).
- The result transactions already write the mirror (`Writes::mirror`: uploaded node, revision,
  created folder, move; rows of forgotten nodes erased) and the intent carries the links
  (`intent.remote`): enough to absorb the echo.
- `sync/mirror.rs` gives only one verdict, `Trashed` (the node or an ancestor in the trash);
  `LeftScope` and `ConfirmedAbsent` remain to be set here. A synced node moved out of the synced
  folder is today **frozen** (no verdict), never deleted.
- The `Steady` mode is recorded after each full listing; bootstrap by events must go back through
  `Bootstrap` (no local deletion) until rest.

## Implementation notes

### Done

- **`pdrive-proton`**: `events.rs` (`latest_event`, `events_since` → `EventPage::{Events,
  Refresh}`, `EventKind` including `Unknown(n)`, `CursorRefused` 2061, `VolumeUnavailable` 2501
  except bare 404), `EventId`, two read routes added to the allowlist, `ApiCode::InvalidId`
  (2061). `drive.rs`: `list_children` (IDs, all pages; `list_folder` uses it), `read_nodes` →
  `NodeRead::{Decoded, Locked}` (decrypted only with the parent's key given by the caller),
  `clear_state` shared with `read_link_states`, `ApiBase::target()`.
- **`pdrive-engine`**: `remote_decision.rs` — mirror types (moved from `state.rs`, which
  re-exports them; `MirrorPresence::Pending` added, `absent_strikes` removed in favor of
  `remote_dirty.absent_since`), `ingest`, `mark` (idempotent merge), `ancestry`, `decide` (table
  of note 10 § 10.4), `examine`, `descendants`.
- **`pdrive`**: schema 4 (`remote_dirty`, `folder_scan`, `pending` presence); `RemoteDrive` port
  redone (no more `list`: `observe_root`, `latest_event`, `events_since`, `read_nodes`,
  `read_placements`, `list_children`, `read_delay`); Proton adapter that unlocks on demand the
  chain of parents under the synced root only (nothing is decrypted elsewhere on the volume) and
  loads on demand the nodes that a write touches; `MemoryDrive` turned into a volume with event
  stream and failures; `sync/remote_mirror.rs` (bootstrap, ingestion, examinations, re-reads,
  rest; ARCHITECTURE § 7.2) in place of `sync/mirror.rs`; `sync --once` sets the mirror mode to
  `hold_deletions`; resumption and replanned effects mark their links to re-read (and the link of
  a 2500 refusal); `Problem::RemoteStillChecking`; `SyncError::VolumeUnavailable`;
  `Clock::wait_until`.
- **Fake server**: event journal computed by state difference around each request and each
  `change_drive` (creation, trash, restoration, revision, rename, move, deletion; nothing for a
  draft or for descendants), opaque unordered IDs, pages (`More`), `Refresh`, empty advance,
  duplicates, inversion, 2061, 2501, fabricated events (unknown type, without `Link`), delayed
  re-reads (`serve_stale_links`).

### Tests (acceptance criteria)

- T1–T24: `crates/pdrive/tests/remote_events.rs` (24 scenarios on `MemoryDrive`, real database,
  `sync_once`); T15 and invariants S1–S15: `crates/pdrive/tests/remote_events_model.rs` (model
  test, 40 seeds in the gate, campaign of 8,000 seeds — 100 to 8,099 — passed, 19 min in release
  profile); T17 (bare 404) in `crates/proton/tests/events.rs`. Decision table:
  `crates/engine/tests/remote_decision.rs`. End to end of the binary against the fake server (real
  adapter): six scenarios added to `sync_once.rs` (folder moved out then back in, restoration from
  the trash, `Refresh`, doubled/inverted/paginated events, 2501, events elsewhere on the volume).
  The whole suite of ticket 014 (end to end, crash at each boundary, now also at the mirror
  transactions) passes without change to its expectations.

### Defects found by the model test (fixed, each pinned by the campaign)

1. After a `Refresh`, a known child that stayed in its folder was only "seen": renamed or
   revised, it was never re-read. In a renewal, each listed child is re-read by ID.
2. Retries of links that the mirror does not track (announced creation unreadable, events
   elsewhere) prevented rest, hence `Steady`, hence any local deletion for 15 min: they no longer
   hold anything back.
3. **Read late relative to the event** (I6): a stale re-read identical to the mirror hid the change
   forever. Re-read delay for event marks (`read_delay`, 3 s against Proton), awaited by
   `sync --once` (`Clock::wait_until`).
4. During a renewal, no event corrects a stale read: nothing is re-read before the delay counted
   from the setting of the cursor (new marks as well as old ones).
5. A mark rescheduled by an examination in the same round was read anyway (list of due marks
   computed before the examinations).
6. In a renewal, a folder found moved was not examined: what had been created in it while the
   events were lost remained unknown.
7. A mark in backoff (node waiting for its ancestors) was not advanced when the ancestor arrived:
   `read_after` (floor of the delay, never goes back) separated from `not_before` (backoff, which
   a new mark advances).
8. A node whose name could not be decrypted (its parent had just left the synced folder on the
   server side) was placed "inside" according to the stale mirror and entered the mirror
   undecryptable, frozen forever: an undecryptable node is placed on fresh reads only, in clear
   (`Trust::ReadsOnly`).
9. A node received `LeftScope` based on the late place of an ancestor whose own change was still
   waiting for its re-read delay, and nothing corrected it: a node is not decided while an
   ancestor has a mark not yet due; it waits for it.
10. (Test double) `MemoryDrive` decided on decryption from the current tree instead of the late
    snapshot it served.

### Choices

- Discipline B of the note (§ 6): the cursor advances as soon as the marks are written, in the same
  transaction; a node that fails never blocks the cursor.
- `sync --once` does not keep the `Stopped` state in `volume_state`: 2501 is an error that stops
  the run without writing anything; a changed root trips the existing root guard (read by ID on
  every cycle, before any access to the mirror).
- No `own_op` table: a single sequential writer, the intent carries the links, and the result is
  written to the mirror in the transaction that closes it; the re-read echo gives `Seen`.
- An undecryptable name enters the mirror as such (the engine freezes and reports) rather than going
  into quarantine outside the mirror: the node stays known, nothing is deleted, and the mark does
  not block rest.
- The event hints (`ParentLinkID`, `IsTrashed`) are not stored: only the re-read state decides
  (YAGNI).
- `replace_mirror` (ticket 014) removed: the mirror is never replaced wholesale any more.
- Re-read delay: 3 s against Proton (`[S]` hypothesis of the note), 0 against the fake server
  (no replicas: end-to-end tests do not pay for waiting); the model test simulates replicas lagging
  by up to 3 s.

### Known limits

- A `More` page that does not advance defers the events to the next run; marks left over from a
  previous run are then re-read without delay (a stale read is corrected by these events on the
  next run).
- No optional periodic verification (note 10 § 10.6); no dedicated mass guard for events: the
  engine's guard (§ 6.7) applies (T22).
- A permanent deletion (type 0) takes two runs of `sync --once` at least 30 s apart; `sync --once`
  says so (`still being checked`).
- The cost of a `Refresh` on a large tree (every node re-read by ID) and the memory use of the
  refresh remain to be measured (ticket 022, note added).

### Live test (28 Nov, `live_sync_once.rs`, once)

Succeeded in `proton-drive-linux-tests/sync-20261128T080556Z/` (put back in the trash): event routes
accepted with our `x-pm-appversion` (uncertainty 11 of note 10 resolved), bootstrap, echo of the
four uploads absorbed (second run had no effect, 4.4 s), revision uploaded elsewhere and trashing
seen on the next run (12.5 s, 3 s delays included), local deletion to the Proton trash; 69.6 s, no
CAPTCHA, no token displayed. The scenario now reruns `sync --once` (at most 3 times) as long as a
change from elsewhere has not been seen: it did not need to.

### Tickets updated

`todo/016` (complete live test: latency and delay to measure, event shapes to capture),
`todo/017` (daemon: event timer, non-blocking `wait_until`, `Offline` on stream failure,
`RemoteStillChecking` in `status`), `todo/022` (cost of a `Refresh` and memory use of the refresh).
