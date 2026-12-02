# 016 — Live tests: one-shot sync of the test folder

Depends on: 009, 015

## Goal

Run `pdrive sync --once` on the real account, between a temporary local folder and
`proton-drive-linux-tests/run-<timestamp>/`, through a scenario that exercises uploads,
downloads, conflicts, renames, moves, trash and events.

## Rules

Those of tickets 004 and 009 (re-read `BRIEF.md`). The synced remote folder is
**only** a subfolder of `proton-drive-linux-tests/`; the client is in sandbox mode;
the state database and the local folder are temporary (in `target/` or a `tempfile`). Changes
"coming from elsewhere" are simulated by a second `DriveClient` (also sandboxed) in
the same test, not by other devices.

## Work

1. Test `crates/pdrive/tests/live_sync.rs` (`#[ignore]`): init, first upload of a small tree,
   simulated remote change then `sync --once` (download through events), edit on both
   sides (conflicted copy on both sides), rename and move on each side,
   deletion on each side (Proton trash; XDG trash in a temporary `XDG_DATA_HOME`),
   re-run without changes (no action).
2. Measurements: number of requests, duration, events received; latency before the events of
   our own writes appear.
3. Discrepancies → fake server + offline tests.

## Acceptance criteria

- Live test passed, or failure documented (step, code, no secrets) with the decision taken. Results and
  measurements recorded. `./gate.sh` green.

## Files involved

`crates/pdrive/tests/live_sync.rs`, `crates/pdrive/src/`, `crates/fake-proton/src/`,
`docs/first-run.md`.

## Inherited from ticket 009

- Upload and download passed the live test (28 Nov): shapes, codes and storage hosts
  are carried over into the fake server (`[O]`). Skeleton to reuse: `crates/proton/tests/live_transfer.rs`
  (rehearsal against the fake server first, `Notes` with shapes and "facts" compared real/fake,
  `run-<UTC time>` put back in the trash) and `crates/pdrive/tests/live_cli.rs` (binary launched with
  `PDRIVE_SESSION_FILE`, no output may contain a token from the session file).
- `proton-drive-linux-tests/` now contains **`a-verifier-par-louis/`** (files left
  on purpose for Louis to check in the web app): the real sync must target a
  `run-…` subfolder and never touch that folder.
- A stale `CurrentRevisionID` is refused by the server with **409/2511 without `Details`**: the
  engine-side conflicted copy cannot rely on the server to name the revision that won;
  `upload_revision` re-reads the file and returns `RevisionChanged { current }`.
- `DriveClient::list_revisions` exists (history, drafts included with their `ClientUID`; no
  more `ClientUID` once committed): useful to check that a step created no revision.
- Measured pace: ~1.1–1.6 s per small file (5 to 7 requests at the production limiter), 2 to
  4 MiB/s on upload and 4 to 9 MiB/s on download (unoptimized test profile, one block at a
  time): plan the scenario's duration accordingly.

## Inherited from ticket 014

- Commands: `pdrive init --local <folder> --remote /proton-drive-linux-tests/run-<time>` (with an
  imported session, refused outside the test folder) then `pdrive sync --once [--allow-deletions]`,
  with temporary `XDG_STATE_HOME` and `XDG_DATA_HOME` (the state database and the XDG trash must
  not be Louis's) and a temporary `HOME`. Test skeleton: the `World` of
  `crates/pdrive/tests/sync_once.rs` (same helpers, but `PDRIVE_API_URL` absent).
- **The test's remote folder must exist before `init`** (`pdrive mkdir`).
- Against the real server, the limiter is the production one (10 requests/s, bursts of 20):
  a `sync --once` of a small tree costs ~10 bootstrap requests (user, addresses, "My
  files", test folder, path of the synced folder), then per cycle the re-read of the
  root and two requests per folder listed, then ~7 requests per uploaded file (sandbox
  guard included).
- The machine's hostname appears in the conflicted copies created on the real account
  (`… (conflicted copy <host> <date>).txt`): this is intended, it is what Louis will see.

## Inherited from ticket 015

- `sync --once` now observes the remote through the event stream (ARCHITECTURE § 7.2):
  first run = bootstrap (`events/latest` then full examination), afterwards only event
  pages and re-reads by ID. The ticket 015 test (`live_sync_once.rs`) passed on the real
  account: event routes accepted, echo absorbed, changes from elsewhere seen from the next
  run. The scenario re-runs `sync --once` (at most 3 times, 10 s apart)
  until a change from elsewhere is seen: keep this pattern (the stream may lag by a
  few seconds behind the write) and measure this latency ("seen after N run(s)").
- Against Proton, an event mark is not re-read before 3 s (`PROTON_READ_DELAY`,
  `remote/proton.rs`): each run that ingests events waits those seconds. Measure
  whether 3 s is enough (a stale re-read identical to the mirror would hide a change); the delay
  is an `[S]` hypothesis of note 10.
- A run that leaves a check pending (absence to confirm at 30 s, stale
  re-read) ends as `Incomplete` with "N change(s) in Proton Drive are still being checked":
  for a permanent deletion (`Delete`, type 0), two runs at least 30 s apart are needed.
  The trash (type 3 + re-read state `Trashed`) is enough in one.
- To capture: the real shape of a restore event (type 2 or 3?), of a move
  between folders, of a permanent deletion (uncertainties 2 to 4 of note 10); the fake
  server currently derives them from the state difference (`fake-proton/src/events.rs`:
  creation 1, trash 3, restore 2, revision 2, rename/move 3, deletion 0).
- Never empty the trash or permanently delete in a live test: type 0 stays tested
  offline only.

## Implementation notes

### Done

- **`crates/pdrive/tests/live_sync.rs`** (`#[ignore]`, outside the gate; rehearsal
  `rehearsal_against_the_fake_server` in the gate, replayed at the start of the live test): the binary
  with the imported session, temporary `HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`, in
  `proton-drive-linux-tests/run-<UTC time>/`. Steps: (1) `mkdir`, `init`, first upload of a
  tree (6 files, 2 folders); (2) empty run; (3) local edit, revision and
  creation made elsewhere; (4) same file edited on both sides → local conflicted copy
  uploaded, re-read by `get` and compared; (5) rename and move between folders on each
  side, (5b) folder renamed elsewhere; (6) deletion on each side (Proton trash;
  temporary XDG trash, contents checked); (7) restore elsewhere from the Proton
  trash → downloaded again; (8) empty run, exact local tree (contents) and identical
  remote tree; `rm` of the test folder. Each run must display **only** the expected effects
  (no upload in place of a move, etc.); no output contains a token.
- **In-process probe** (in the test): client opened on the same session file **for the
  duration of one step only** (two live clients could make the session be lost by rotating
  each other's tokens). It records the cursor before the change, then measures
  when the node's event is in the stream, its types, and whether a re-read by ID made right away
  is fresh (explicit wait per kind: active, revision changed, name, parent, trash).
  It decrypts nothing outside the test folder (apart from the root's names, which the
  resolution of a path lists), downloads nothing, prints no ID. The restore
  (`DriveClient::restore`, sandbox of the test folder) re-reads the node by its ID noted before
  the deletion, without depending on what a listing shows of nodes in the trash.
- **`pdrive sync --once --stats`**: last line of the error output, `Stats: N requests to
  Proton (R retried), B block transfers, E events in P pages (S resynced), K session refreshes,
  X s waiting for reads to catch up, Y s paced, Z s in all`. Counters `ApiClient::traffic()`
  (`pdrive-proton`, every attempt, API and blocks separate, wait for the limiter and between
  attempts), `ProtonDrive::events_read()`, wait of `SystemClock::wait_until`.
  ARCHITECTURE § 11.
- Offline tests: `the_traffic_counts_every_attempt_and_the_time_waited` (`proton/tests/api.rs`:
  429 then success, count equal to the fake's log), `stats_count_what_the_run_sent_and_read`
  (`pdrive/tests/sync_once.rs`: API requests and block transfers equal to what the fake
  received, events equal to those it logged), `the_stats_line_gives_counts_and_durations`
  (unit test of the rendering).
- `live_sync_once.rs` (tickets 014–015) **deleted**: its scenario is entirely contained in
  `live_sync.rs` (uploads, empty run, revision uploaded and downloaded, deletion elsewhere
  to the XDG trash, local deletion to the Proton trash).

### Live test (28 Nov, once, `run-20261128T093101Z/`, moved back to the trash)

**Succeeded on the first try**, 200 s (219 s with the repeat run). No CAPTCHA, no error code, no
retry, no rate limiter wait, no session refresh, no token in any output. Every change made
elsewhere was seen **on the first run** that followed it (`seen after 1 run(s)` at each step).

| Run | Requests | Blocks | Events | Re-read wait | Duration |
| --- | --- | --- | --- | --- | --- |
| 1. first upload (8 nodes) | 63 | 6 | 8 (echo, in the same run) | 3 s | 29.0 s |
| 2. idle | 11 | 0 | 0 | 0 | 4.4 s |
| 3. 1 revision upload, 2 downloads | 37 | 3 | 3 | 6 s | 13.7 s |
| 4. conflict | 25 | 2 | 2 | 6 s | 11.5 s |
| 5. 4 moves | 31 | 0 | 4 | 6 s | 8.1 s |
| 5b. folder renamed | 17 | 0 | 1 | 3 s | 8.9 s |
| 6. 2 deletions | 20 | 0 | 2 | 6 s | 9.9 s |
| 7. restore | 18 | 1 | 1 | 3 s | 4.6 s |
| 8. idle | 11 | 0 | 0 | 0 | 0.8 s |

Probe (10 changes of 6 kinds): the event was in the stream **on the first poll** every time, 0.9 to
4.8 s after the write finished — including the probe's startup time (identity, keys, "My files",
folder listing): the real latency is shorter, and the resolution of the measurement does not say by
how much. The re-read by ID done right afterwards was **already fresh every time**, and so was the
listing. Types: creation (file or folder, by us or elsewhere) 1; revision 2; rename, move between
folders, move to the trash **and restore** 3; a single event per change, nothing for the parents or
for the children of a renamed folder; 0 foreign events on the volume during the test.

### Real / fake discrepancies (fixed)

- **Restore from the trash: type 3 on the real server**, 2 in the fake server
  (`fake-proton/src/events.rs`) and in `MemoryDrive`: both now emit 3; `proton/tests/events.rs`
  pins the shape. No effect on the engine (types 2 and 3 are handled the same way: only the
  re-read state decides), hence no new behavior test; the existing restore scenarios
  (`sync_once.rs`, `remote_events.rs`, model test) pass with the new type.
- Note 10 updated: table § 3.1 (revision, move, restore observed), uncertainties 2, 3, 8 and 9
  resolved or clarified; number 4 (permanent deletion) stays open, since the brief forbids any
  permanent deletion on the account.

### Choices

- Changes made "elsewhere" through the binary's diagnostic commands (one process each), rather than
  through a second `DriveClient` living for the whole test as the ticket proposed: a client kept
  open while the binary refreshes the session would hold a stale refresh token, and the BRIEF
  forbids risking the session. Only the restore, which no command performs, goes through the probe,
  opened and closed between two runs.
- Re-read delay of 3 s **kept**: no delay was observed, but 10 samples from a quiet night do not
  prove anything under load (note 10 § 8.2). To be revisited with the daemon's measurements.
- `--stats` is a visible option (not a test environment variable): it shows only numbers and
  durations, and will serve for diagnosing the daemon.

### Known limits

- The latency for an event to appear is only known to be bounded by the probe's startup time
  (~1 to 5 s); a finer measurement would require a probe kept open during the write, which the
  session rule above rules out with a writer in another process.
- Not exercised for real (forbidden or off-topic): permanent deletion (type 0), `Refresh` of an
  expired cursor, loss of access; tested against the fake server only.
- A test that stops midway (`STOP`) leaves its `run-…` in the test folder (never anywhere else);
  to be moved to the trash by hand.

### Updated tickets

`todo/017` (measured costs, double wait for the echo, counters to publish), `todo/023` (skeleton,
probe rule, risk of a daemon and concurrent commands on the same session file).
