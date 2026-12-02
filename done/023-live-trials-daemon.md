# 023 — Live tests: daemon on the test folder

Depends on: 016, 018, 022

## Objective

Run the real daemon (not `--once`) against the real account, on a subfolder of
`proton-drive-linux-tests/`, during a scenario of about ten minutes, and check `status`,
`filestatus`, the arrival of events, the stop and the resume.

## Rules

**Louis's instruction of 2026-12-01 (see `BRIEF.md`, takes priority)**: a short, sober test, not
"ten minutes or so" at all costs. A few small files, a single pass, requests counted and logged,
indicative budget of 200 requests, stop at the first 429/9001/2028. Latency measurements are taken
on this single pass, without repetition. If excluding a folder while the daemon is running costs
too many requests, leave it to the ticket 019 test and say so.


Those of tickets 004, 009 and 016 (re-read `BRIEF.md`): imported session, sandbox, temporary local
folder and state database, no access outside the test folder, stop on 9001 / 401 after refresh /
unexpected response, event cadence ≥ 30 s.

## Work

1. Test `crates/pdrive/tests/live_daemon.rs` (`#[ignore]`): starts `pdrive daemon` with the
   imported session and the remote test folder; creates, edits, renames, moves and deletes files
   locally and remotely (second client in a sandbox); checks convergence and the outputs of
   `status`/`filestatus`; sends `SIGTERM` during an upload, restarts, checks convergence.
2. Measurements: local → remote latency, remote → local latency, requests per minute at rest.

## Acceptance criteria

- Live test passed, or failure documented with the decision taken. Measurements logged. Requests at
  rest in line with the cadence (≤ 2 per minute outside transfers). `./gate.sh` green.

## Files concerned

`crates/pdrive/tests/live_daemon.rs`, `crates/pdrive/src/`, `docs/first-run.md`.

## Inherited from ticket 016

- Skeleton: `crates/pdrive/tests/live_sync.rs` (rehearsal against the fake server first; binary
  with `--stats`; changes made "elsewhere" through the diagnostic commands, restoration through a
  sandboxed in-process probe). **The probe is only open for the duration of one step, never while
  the binary is running**: two live clients on the same session file could each rotate the other's
  tokens. With a daemon running continuously, changes made elsewhere will therefore have to go
  through short-lived processes (the diagnostic commands), not through a probe left open in
  parallel.
- The remote folder of each test is a `run-<UTC time>` under `proton-drive-linux-tests/`, put back
  in the trash at the end; `a-verifier-par-louis/` is never touched.

## Inherited from ticket 017

- Launch: `pdrive daemon --session-file <file>` (or `PDRIVE_SESSION_FILE`), after `pdrive init`;
  the log is on stderr (`Status: …`, one line per effect). `PDRIVE_DAEMON_TIMINGS` is refused
  against Proton: the live test runs with the production delays (polling 30 s ±20 %, 2 s of quiet
  before upload, 10 s grace at shutdown).
- Expected cost at rest: **one** request per poll (`events/{id}` with nothing written), that is ≈ 2
  per minute; a run (local change or non-empty page) additionally costs the re-read of the root,
  the re-read of the events page and the re-reads by ID. A pdrive write comes back as an echo at
  the next poll (one more run). To be measured, with `ApiClient::traffic()` to be published in the
  log if needed.
- Against Proton (re-read delay of 3 s), the daemon does not wait inside the refresh: the marks are
  re-read by a run scheduled at their due time (at least 2 s later); `volume_state.renewed_at`
  anchors the floor of a renewal (fixed in ticket 017: it went backwards at every run). To observe:
  the remote → local latency (polling + due time).
- The test `it_runs_as_a_notify_unit_under_systemd_run` (`crates/pdrive/tests/daemon.rs`,
  `#[ignore]`) launches the daemon as a transient `Type=notify` unit against the fake server: see
  the notes of ticket 017 for its result on this machine.

## Inherited from ticket 018

- `status`/`filestatus` go through the socket (`XDG_RUNTIME_DIR` to be provided to the test). No
  additional call to Proton: only `reset` changes the remote behavior (first-sync merge, already
  tried for real in ticket 016).
- To do here: distinguish, in the errors of the remote port (`EventsError`, `ObserveRootError`,
  `ReadNodesError`…), "no answer" (transport, 5xx → `Offline`) from a lasting refusal (unexpected
  4xx → `Error: …`). Today every remote failure that stops a run is `Offline`.

## Inherited from ticket 019

- `pdrive exclude add|remove` goes through the socket when the daemon is running (control between
  two actions, like `reset`); the live test of ticket 019 (`tests/live_exclude.rs`) did it without
  a daemon, through `sync --once`. To be redone here with the daemon running: exclude a folder of
  the `run-…`, make it change "elsewhere" (`put`, `mv` of a synced file inside it), check that
  nothing is downloaded or put in the Proton trash, then include it again.

## Implementation notes

### Done

- **`crates/pdrive/tests/live_daemon.rs`** (`#[ignore]`, outside the gate; rehearsal
  `rehearsal_against_the_fake_server` in the gate, short delays, replayed at the head of the live
  test). The binary `pdrive daemon --stats` with the imported session, temporary `HOME`,
  `XDG_STATE_HOME`, `XDG_DATA_HOME`, `XDG_RUNTIME_DIR`, production delays, in
  `proton-drive-linux-tests/daemon-<UTC time>/`. Steps: (1) test folder created by a probe,
  `pdrive init --stats`; (2) start, first upload (2 files, 1 folder), `status` and `filestatus`;
  (3) rest: a window of 4 polls without a run, each must cost exactly one request, intervals
  ≥ 23 s; (4) edit, rename with move, deletion of a folder while it is running, latencies measured;
  (5) two files created, `SIGTERM` on the first `Uploaded` (the upload in progress finishes, exit
  0, `Stopped`); (6) daemon stopped, a probe creates, renames and trashes elsewhere, and notes what
  the stop left behind; (7) restart, convergence, latencies since the restart; (8) local and remote
  trees equal, contents of the XDG trash checked, test folder put in the Proton trash. At each
  step, **only** the expected effects (every effect line of the log, from one end of each daemon to
  the other, must be expected, once). The test **stops** at the first `<3>`/`<4>` line of the
  daemon (`Offline`, `Error`, `Not synced`, forced stop…), at the first replayed request (429
  included), or if the total exceeds **200 requests**; no output contains a token.
- **`pdrive daemon --stats`**: after each poll and each run, a `Stats: … ; after a poll|run` line
  (cumulative cost of the process, same rendering as `sync --once --stats`). **`pdrive init
  --stats`**: the same line once configured. The test `stats_count_what_the_daemon_sent`
  (`tests/daemon.rs`) checks that the daemon's count is exactly what the fake server received; the
  rehearsal checks that the total of the test (probes + `init` + daemons) is exactly what the fake
  received.
- **Inherited from ticket 018: `Offline` ≠ `Error`.** `SendError::kind()` /
  `RequestError::kind()` (`FailureKind::NoAnswer`: transport, 5xx, 429 after retries; `Refused`:
  any other code, unreadable response). The six errors of the remote port that stop a run have an
  `Unreachable` variant next to `Failed`; `SyncError::Unreachable` → `Offline`,
  `SyncError::Remote` → `Error: Proton Drive: …` (`<3>`), with the **offline backoff** (5 s →
  5 min) rather than the fixed minute of local errors: a refusal asked again immediately would be
  refused again. Same at connection (`Ended::Refused`). Test
  `a_refusal_is_an_error_and_a_server_in_trouble_is_offline` (422 → `Error`, 500 → `Offline`, then
  back to `Up to date` and normal synchronization) and a unit test of the classification.
  ARCHITECTURE § 10, § 11, § 14 updated.

### Live test (1 Dec, once, `daemon-20261201T175240Z/`, put back in the trash)

**Passed on the first try**, 213 s (218 s with the rehearsal). No daemon warning, no retry, no
CAPTCHA, no token in any output.

| Measurement | Value |
| --- | --- |
| Requests in total (budget 200) | **158**: probes 7 + 24 + 12, `init` 9, daemon 1: 83, daemon 2: 23 (7 block transfers in total) |
| Per poll and run (daemon 1) | `R33 R3 P1 P1 P1 P1 P1 R21 R3 R18` (R run, P poll) |
| Per poll and run (daemon 2) | `R11 R10 R2` |
| First upload (2 files, 1 folder) | 2.3 s after the start, connection included |
| Rest | 4 requests in 128 s over 4 polls: **1.88 per minute**; intervals 31.1 / 27.9 / 35.8 / 33.3 s |
| Local → Proton | 4.2 s (move), 7.4 s (new version), 9.0 s (folder to the trash) |
| Proton → local, changes made during the stop | 8.6 to 10.2 s after the restart (connection, stream, re-read delay of 3 s) |
| `status` after the restart | `Syncing 4 files` for 3 s, then `Up to date` (see limits) |

The `R3` that follows each run that writes is the re-read of the echo marks at their due time
(re-read delay of 3 s); the `R2` of daemon 2 is the run triggered by its own local writes. The
rehearsal against the fake server gave the same total (158).

### Choices

- **Changes made "elsewhere" while the daemon is stopped**, by an in-process probe: the daemon holds
  the session file lock for its whole life, and a second live client on the same session
  could rotate its tokens (BRIEF: a lost session cannot be replaced). A second session
  would need an SRP login, which is forbidden. Proton → local latency is therefore
  measured from the restart; the latency of a change made while the daemon is polling is
  inferred from the polling interval (30 s ±20%, intervals measured above) plus ~3 s of re-read, and
  the presence of the events in the feed from the very first poll is established in ticket 016.
- **Scenario reduced for the budget**: the first rehearsal (3 files, 3 uploads before
  `SIGTERM`, root listed by each probe) cost 184 requests against the fake server; reduced to 158
  (rename and move in a single step, 2 files at shutdown, probes that find the test folder
  through the parent of the live-test folder). The real total stayed at 158.
- **Exclusion while the daemon is running not redone for real** (allowed by the ticket): it would have cost a
  second round of probes and uploads beyond the budget; the live test of ticket 019 did it
  through `sync --once`, and `exclude add|remove` while the daemon is running is covered against the fake server
  (`tests/cli_status.rs`, `exclude_while_running_takes_a_folder_off_the_disk_and_never_out_of_proton_drive`).
- `--stats` is a visible option, as for `sync`: only numbers and durations, and
  useful for diagnosis (`journalctl --user -u pdrive`); without it, nothing more in the journal.
- A lasting refusal keeps the offline backoff; only the display changes (`Error`).

### Known limitations

- **Local writes by the daemon re-read as changes** (real and fake): after a
  download, a move or a local trash, inotify reports them; `status` says
  `Syncing N files` for ~3 s and one extra run costs ~2 requests for nothing. No risk to
  the data. Ticket **`todo/026`** added.
- `SIGTERM`: both uploads finished before the shutdown (the second was in progress, an action
  that has started finishes); resuming an upload left behind by the shutdown was therefore not exercised for real
  (it is against the fake server: `sigterm_during_an_upload_then_a_restart_converges_without_duplicates`).
- The requests of a daemon connection that fails before opening "My files" are not
  counted by `--stats` (its client is lost with it); the test stops anyway at the
  first `Offline`/`Error`.
- The number of daemon session refreshes is not reported in the report (it is
  in its `Stats:` lines); `init` made none.
- A test that stops midway (`STOP`) leaves its `daemon-…` in the test folder, to be moved to the
  trash by hand.

### Tickets updated

`todo/024` (section "Inherited from ticket 023"), `todo/026` (new).
