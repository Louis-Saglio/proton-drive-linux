# 017 — Continuous daemon (`pdrive daemon`) and systemd unit

Depends on: 015

## Objective

Synchronize continuously: local changes detected by inotify, remote ones by events, clean recovery
after a network outage, suspend, shutdown and restart; launched by `systemd --user`.

## Context

- `ARCHITECTURE.md` § 7.1, § 10.
- Note 12 § 4.1 (B271: wake from suspend), § 4.2 (B70, B98: files being written).
- Note 07 § 7.6–7.7 (per-node backoff, offline, pause).

## Work

1. Threads (§ 10): control (the only writer of the database, a deterministic loop driven by messages
   and timers), inotify, events, workers (4), `std::sync::mpsc` channel.
2. inotify: one watch per folder, added on creation, `IN_Q_OVERFLOW` → full rescan;
   `max_user_watches` limit reached → periodic scans + warning; full rescan at startup and every
   6 h.
3. Stability before upload (2 s without an event, two matching `stat` calls); detection of a "torn"
   read after upload.
4. Offline: switch to `Offline` when there is no response, polling 5 s → 5 min; wake from suspend
   (jump between the monotonic and wall clocks) → immediate poll and rescan; no inference about
   an outage. Backoff per failing item.
5. systemd: `packaging/pdrive.service` (`Type=notify`, `Restart=on-failure`,
   `WantedBy=default.target`), `READY=1`/`STOPPING=1` through `$NOTIFY_SOCKET`, clean shutdown on
   `SIGTERM` (intents kept). Locked keyring or missing session: wait and retry, state
   `NeedsAttention`.
6. Logging on stderr with `sd-daemon` level prefixes, without any secret.

## Acceptance criteria

- Daemon tests (binary, fake server, temporary folders, clocks and delays reduced by test
  configuration): a file created locally appears remotely; a file created remotely appears
  locally; a file written in several passes is uploaded only once it is stable; fake server stopped
  then restarted → `Offline` then recovery without loss; `SIGTERM` during an upload → restart and
  convergence; simulated inotify overflow → rescan.
- The daemon starts under `systemd-run --user --wait` in an `#[ignore]` test (if available),
  otherwise documented.
- `./gate.sh` green.

## Inherited from ticket 012

- The full scan (`local::scan::scan`) returns only a **snapshot**: each folder re-read at the end
  must be as it was read, otherwise the tree is walked again (3 times) and then `KeptChanging`. On
  a tree where the user is constantly working, the daemon must retry after a delay (and say so in
  `status`), and never settle for a torn observation.
- A **partial rescan** (the folders marked dirty by inotify) does not have this guarantee by
  default: a file that moves out of a rescanned folder into a folder that is not rescanned
  disappears from view. Rule to follow: every source **and** destination folder of an
  `IN_MOVED_FROM`/`IN_MOVED_TO` is rescanned in the same pass, with the same final check
  (re-examination of each folder read), and an event received during the pass restarts it;
  failing that, a full scan.
- The daemon keeps the database open (`StateDb`, instance lock) for its whole life: the diagnostic
  commands that open it then fail with `Locked`, which is intended.

## Files concerned

`crates/pdrive/src/daemon/`, `crates/pdrive/src/local/watch.rs`, `packaging/pdrive.service`,
`crates/pdrive/tests/daemon.rs`.

## Inherited from ticket 014

- The cycle exists (`sync::sync_once`: observe → guards → reconcile → execute, until
  rest); the daemon calls it again on an event instead of stopping. `sync::recover` (cleanup of
  `.pdrive/tmp/`, intent journal, paths to hash at the first scan: `Recovery::verify`) is done
  **once** at process startup, before any cycle.
- The `retry` table is filled (`record_failure` with `next_attempt_at`, cleared on success) but
  `sync --once` does not read the due time (it retries on every run, never twice within the
  same one): the daemon must skip an action whose subject (`retry_subject`) has a future due
  time, and its dependents.
- A subject replanned 3 times in one run is abandoned until the next one (`MAX_REPLANS`): for the
  daemon, "until the next event on this path".
- `Report` (`Effect`, `Problem`) is the stream to publish in the state snapshot; `Outcome`
  (`UpToDate`, `Incomplete`, `WaitingForConfirmation`, `Stopped(RootProblem)`) gives the published
  state. `SyncError::SignedOut` → `NeedsAttention` (session).
- Transfers are done in the cycle thread, one at a time; the workers (§ 10) are to be introduced
  here or in ticket 022.

## Inherited from ticket 015

- The mirror refresh (`sync/remote_mirror.rs::refresh`) is called at the start of each cycle; it
  reads all available pages and then everything that is due. The daemon will call it on its events
  timer (30 s ±20%, note 10 § 10.7; immediate draw on wake or when the network returns) instead of
  only at cycle entry, and will resume the marks whose due time arrives (`DirtyLine::due_at`,
  absences to confirm at 30 s, patience of 15 min) without waiting for an event.
- `Clock::wait_until`: `sync --once` waits for the re-read delay (3 s against Proton) in the
  refresh. The daemon must not block its control thread: schedule a timer at `due_at` instead.
- A failure of the stream (timeout, 429, 5xx) or of a re-read currently stops the run
  (`SyncError::Remote`), nothing being written: the daemon will turn it into an `Offline` state
  with the backoff of § 10 (× {1, 1, 2, 3, 5, 8, 13}, `Retry-After`), without resynchronizing on
  mere silence. `SyncError::VolumeUnavailable` (2501) → `NeedsAttention`, nothing deleted.
- A `More` page that does not advance the cursor stops the reading of pages for this cycle (no
  loop): the daemon retries at the next draw.
- `Problem::RemoteStillChecking(n)` says that remote changes remain to be confirmed: to be
  published in `status` ("Syncing" rather than "Up to date").

## Inherited from ticket 016

- Real measurements (`pdrive sync --once --stats`): a cycle without changes costs 11 requests
  (identity, keys, "My files", test folder, path of the synced folder, re-read of the root, one
  events page); the daemon, which keeps its session and keys open, will pay only for the re-read
  of the root and the events page per draw.
- A run that writes waits twice for the re-read delay (6 s): the echo of its own writes arrives
  in the next cycle and its marks wait 3 s more. The daemon must not block for this: timer at
  `due_at` (already noted in ticket 015).
- On the real server, all events were in the stream in less than about one second and every
  re-read by ID was immediately fresh: the 30 s ±20% cadence of the stream dominates the
  perceived latency, not the re-read delay.
- `ApiClient::traffic()`, `ProtonDrive::events_read()` and the clock wait are the counters to
  publish in the state snapshot (diagnostics, `pdrive status --verbose` if needed).

## Implementation notes

### Done

- **`pdrive daemon [--session-file]`** (`crates/pdrive/src/daemon/mod.rs`): a **control** thread
  (the only one touching the database and the ports), an **inotify** thread and a **signals**
  thread, linked by an `mpsc` channel. Database open (instance lock) for the whole life of the
  daemon: `sync --once` then fails with `another pdrive is already using…` (tested).
  `sync::recover` once at startup.
- **Pure scheduling** (`daemon/schedule.rs`, 9 unit tests): run (`sync_once`) at startup, after 2 s
  of local quiet (at most 10 s after a first change), at the due time of what a run left behind
  (`remote_dirty.due_at`, `retry.next_attempt_at`, never less than 2 s), 10 s after a scan that
  "kept changing", every 6 h (5 min without complete watching); in between, a **poll** of one
  events page without writing anything every 30 s ±20%, which triggers a run only if the page is
  not empty. Offline: only polls, 5 s × {1, 1, 2, 3, 5, 8, 13, 21…} capped at 5 min, then a run on
  return. Suspend: a gap of more than 30 s between the advance of the wall clock and that of the
  monotonic clock → immediate poll and run.
- **Runner** (`sync/mod.rs`): `SyncOptions { deletions, retries, settling }`. `Retries::WhenDue`
  (daemon) skips an action whose subject has a future `retry` due time, and its dependents;
  `Retries::EveryRun` (`sync --once`, `SyncOptions::once`) keeps the old behavior. `settling`:
  paths that have had an inotify event less than 2 s ago are not uploaded (`Upload`,
  `UploadRevision`).
- **Torn read** (`local/fs.rs`, `DiskSource`): at the end of the content, `statx` on the same
  descriptor; identity, size, `mtime` or `ctime` changed → the read fails, the upload is
  abandoned **before** its commit (`SourceChanged` → replan). Before, an in-place write during
  the read produced a remote revision mixing two versions (caught up only in the next cycle).
- **inotify** (`local/watch.rs`, `rustix::fs::inotify` + `poll`, no new crate): one watch per
  folder, subtree of the folders created or arrived, full re-watch after a folder move, an
  overflow or the return of the root; coverage published (`Complete`, `LimitReached`,
  `RootUnwatched`, `Unavailable`).
- **systemd**: `packaging/pdrive.service` (`Type=notify`, `Restart=on-failure`,
  `RestartPreventExitStatus=2`, `TimeoutStopSec=30`, `WantedBy=default.target`);
  `READY=1` / `STOPPING=1` through a datagram from the standard library (`daemon/systemd.rs`,
  path or abstract namespace `@`). `SIGTERM`/`SIGINT` through `signal-hook` (the only dependency
  added: a signal handler requires `unsafe`, forbidden in the workspace).
- **Log** on stderr, prefixes `<3>`/`<4>`/`<6>`/`<7>` (checked on every line by a test), effects,
  new problems, state changes (`Status: …`); no secret (verified: tokens of both sessions and key
  passphrase absent from the log).
- **Fake server**: `FakeProton::stop` / `restart` (same port, same state; a request that was read
  and not yet served receives 503).

### Defect found and fixed

- **The re-read floor of a renewal moved back on every run** (`now + 3 s`, recomputed at the start
  of each refresh): `sync --once` did not see it (it sleeps 3 s within the same refresh), but a
  daemon that does not wait would **never** have finished a `Refresh` against Proton (mirror stuck
  in `Resync`, held deletions forever; the fake server, which has no re-read delay, did not show
  it). The floor is now anchored to the moment the cursor was set (`volume_state.renewed_at`,
  schema 5, without a migration, as the project requires). Test
  `a_daemon_that_never_waits_still_ends_a_renewal_once_the_read_delay_is_over`
  (`remote_events.rs`), which fails with the old computation ("the renewal never ends").

### Tests

- `crates/pdrive/tests/daemon.rs` (the binary, the fake server, `PDRIVE_DAEMON_TIMINGS`), 8 tests
  in ≈ 8 s, repeated 4 times without failure: local → remote and remote → local creation,
  modification and rename from elsewhere, `READY=1`/`STOPPING=1`, clean stop; file written in
  12 or more steps while other runs take place → uploaded only once, a single revision, the quiet
  file next to it uploaded in the meantime (the test fails if the hold is disabled); fake server
  stopped → `Status: Offline`, local changes during the outage, restart → everything uploaded,
  nothing deleted or sent to the trash; `SIGTERM` during the upload of a file of 3 slowed-down
  blocks → forced stop after the grace period, restart → a single revision, no duplicate; **real
  inotify overflow** (daemon frozen by `SIGSTOP`, more than `max_queued_events` events, `SIGCONT`)
  → "Local events were lost", the file created after the overflow uploaded, and the folder created
  during the overflow watched afterwards (only inotify can trigger in this test); simulated watch
  limit (`max_watches=1`) → warning and periodic scans; missing session → `Needs attention`, then
  connection as soon as it arrives; test timings refused without `PDRIVE_API_URL`.
- `it_runs_as_a_notify_unit_under_systemd_run` (`#[ignore]`): run once on this machine under
  `systemd-run --user --wait -p Type=notify` against the fake server: **passed** (startup waits for
  `READY=1`, the file is uploaded, `systemctl --user stop` ends the unit successfully).
- `remote_events.rs`: `Retries::WhenDue` (failure retried only when due, `sync --once` right
  away), `settling` (file being written held, the rest uploaded); `local_fs.rs`: torn read
  detected at the end of the content.
- No live test: the ticket does not ask for one (the daemon against the real account is ticket
  023).

### Choices

- **Full rescan** on every run instead of a partial rescan of dirty folders: the snapshot guarantee
  of ticket 012 (source and destination of a move, final re-examination) is met by construction,
  for 0.2 s per 50,000 files. inotify says *when* to look and *which* files are being written,
  never *what* changed. Partial rescan in ticket 022 if measurement calls for it.
- **No workers and no event thread** (ARCHITECTURE § 10 revised): transfers go one by one through
  the control thread (as ticket 014 allowed); an event thread would be useless as long as the
  control thread, the only writer, is busy with the transfer. Deferred to ticket 022 (noted).
- **Polling without writes**: at rest, one request per poll (≈ 2 per minute), against 2 or more if
  each poll were a run (re-read of the root in addition).
- **Stop**: stop at the next `BeforeIntent`/`BeforeMirrorWrite` boundary (the action in progress
  finishes and is recorded), then forced end after a 10 s grace period or at the second signal;
  safe because each step survives a crash (§ 9), which the `SIGTERM` test exercises.
- **`READY=1` as soon as the database is open**, before connecting: a missing session or an
  unmounted folder is a state (`Needs attention`) that the daemon waits out, not a failed startup
  that systemd would restart in a loop.
- **Lost session**: wait for the session file to change (re-read every minute), never a repeated
  refresh with a revoked token.
- **Test timings** (`PDRIVE_DAEMON_TIMINGS`, including the request timeout and the HTTP client
  backoff) accepted only with `PDRIVE_API_URL`: the stopped fake server leaves a kept-alive
  connection open without a response (tiny_http keeps reading it and ignores `Connection: close`),
  so the client would otherwise wait for its 60 s production timeout.

### Known limits

- Any outage that stops a run is shown as `Offline`; the distinction between network and durable
  refusal is noted in ticket 018. A refused key passphrase is classified as "session to replace"
  (waiting for the file).
- `Status` is only logged; the snapshot for IPC, `Paused`, `resume --allow-deletions` are in
  ticket 018. The daemon always passes `DeletionAllowance::AskFirst`: a mass deletion waits for
  `sync --once --allow-deletions`, with the daemon stopped.
- Link marks that the mirror does not follow yet (a remote creation announced, not yet re-read
  after the re-read delay) do not hold back `Up to date`: against Proton, the status may say
  "up to date" a few seconds before the download, which the run scheduled at the due time performs.
- Every local write by pdrive (published download) produces an inotify event and one more run,
  with no effect (two requests against Proton per burst).
- The unix times in the database (`due_at`, `next_attempt_at`) follow the wall clock: a clock that
  goes back by an hour delays these due times by as much (the wake-up, however, is detected).
- Waking from sleep is tested only through its pure function (`woke_up`): a suspend cannot be
  simulated in a test.
