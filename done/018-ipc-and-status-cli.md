# 018 — IPC and status CLI: `status`, `filestatus`, `pause`/`resume`, `start`/`stop`, `reset`

Depends on: 017

## Objective

A CLI modeled on `dropbox` that queries the daemon through a Unix socket.

## Context

- `ARCHITECTURE.md` § 11 (commands, outputs, exit codes).
- Note 09 § 7 (exact outputs of `dropbox status`, `filestatus`, `start`, `stop`).

## Work

1. Socket `$XDG_RUNTIME_DIR/pdrive/control.sock` (folder 0700), `SO_PEERCRED` check; one JSON
   message per line; requests `status`, `filestatus{paths}`, `pause`, `resume{allow_deletions}`,
   `reset`, `subscribe`. Requests are served from the state snapshot published by the control
   thread, without blocking on a cycle in progress.
2. State aggregation (pure function in `pdrive-engine`): `Up to date`, `Syncing N files`,
   `Paused`, `Offline`, `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)`,
   `Error: …`, `Not running`.
3. `filestatus`: `up to date`, `syncing`, `unsyncable (reason)`, `excluded`, `conflict`,
   `unwatched` (outside the folder), aligned with Dropbox; a folder is `syncing` if a descendant
   is.
4. `pdrive start` / `stop`: `systemctl --user start|stop pdrive.service` with Dropbox-style
   messages (`Starting pdrive...` / `Done!`, `pdrive is already running!`,
   `pdrive daemon stopped.`).
5. `pdrive reset`: forgets the synced state (guard lifted by a non-destructive merge). It is also
   the way out that the database-opening errors offer (ticket 012: `SchemaMismatch`, `Damaged`):
   `reset` must be able to start over from a database it cannot read, by **moving it aside**
   (`state.db` → `state.db.<date>.bak`, with `-wal`/`-shm`), never by deleting it, then recreating
   the configuration (`settings`) from what remains readable or by asking for `pdrive init`.
6. `--json` for `status` and `filestatus`.

## Acceptance criteria

- End-to-end tests (test daemon + fake server): each state is reached and displayed; `filestatus`
  on a synced file, an in-progress file, an unsyncable file, a path outside the folder, the parent
  folder of an in-progress file; `pause`/`resume`; deletions held then confirmed; another UID
  cannot connect (control test if feasible, otherwise documented review); daemon stopped → `Not
  running`, code 3.
- `./gate.sh` green.

## Files involved

`crates/pdrive/src/{ipc.rs,cli.rs,daemon/}`, `crates/engine/src/status.rs`,
`crates/pdrive/tests/cli_status.rs`.

## Inherited from ticket 014

- Sources of `status` / `filestatus`: `Problem` (`ReportUnsyncable` reports, failures, paths that
  keep changing, unreadable files) and the `Outcome` of `sync_once`, the `retry` table
  (`load_failures`: path, attempts, due time, last error), `GuardedPlan::mass_deletion`
  ("N deletions need confirmation"). `pdrive resume --allow-deletions` corresponds to
  `SyncOptions { deletions: DeletionAllowance::Confirmed }` (the `--allow-deletions` option of
  `sync --once` today).

## Inherited from ticket 017

- The daemon state exists (`daemon/mod.rs`, `enum Status`: `Starting`, `UpToDate`, `Syncing`,
  `Incomplete(n)`, `WaitingForConfirmation(n)`, `Offline(reason)`, `NeedsAttention(reason)`,
  `Error(reason)`), set by `Control::set_status` and today only logged (`Status: …`). The IPC
  thread will read it from a snapshot published by the control thread (`Arc<Mutex<…>>`), with the
  problems of the last run (`Control::reported`, already deduplicated) and the `retry` table.
- `Paused` does not exist yet: `pause`/`resume` are one more message on the control channel
  (`enum Message`), which no longer runs or polls while paused. `resume --allow-deletions`: a run
  with `DeletionAllowance::Confirmed` (the daemon always passes `AskFirst` today; the log points
  to `sync --once --allow-deletions`, with the daemon stopped).
- An IPC request arriving during a long run (transfer) must not wait: the IPC thread answers from
  the snapshot; whatever requires an action (pause, resume) goes through the channel and is seen
  at the next boundary (the daemon's `StopRequested` shows how a run stops cleanly at
  `BeforeIntent`).
- `Offline` today covers any failure that stops a run (`SyncError::Remote`): the distinction
  "no response" / "lasting refusal" (`Error: …`) requires one more variant in the errors of the
  remote port (`EventsError`, `ObserveRootError`, `ReadNodesError`…), with
  `SendError::Transport`/5xx against the rest.
- `Status::Syncing` does not yet say how many (`Syncing N files`): the count is that of the
  skipped or upcoming actions (files being written, pending failures, remote marks).

## Implementation notes

Done:

- **Pure engine** (`crates/engine/src/status.rs`): `headline(Overview) -> Headline` (priorities:
  pause, error, attention, offline, deletions to confirm, work in progress, starting, problems, up
  to date; texts `Up to date`, `Syncing N files`, `Paused`, `Offline`,
  `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)`, `Synced, except N
  problems`, `Needs attention: …`, `Error: …`, `Starting...`, `Not running`) and
  `file_status(PathFacts) -> FileStatus` (`up to date`, `syncing`, `unsyncable (reason)`,
  `excluded`, `conflict`, `unwatched`, `doesn't exist`), `has_pending` (a folder is `syncing` if a
  descendant is: `LocalPath` is now ordered, descendants follow the folder),
  `conflict_name::is_conflict_copy_name`. Facts as an `enum` (`OnDisk`, `WorkLeft`, `NameShape`,
  `SyncedRow`), not booleans.
- **Orchestrator**: `Report::Pending(paths)` at each cycle (local paths of the guarded plan);
  `Problem::about()` (path and reason for `filestatus`).
- **Database**: `StateReader` (read-only connection, `is_synced` through the `synced_place` index);
  `StateTransaction::forget_sync`; `StateDb::set_aside` (unreadable database moved aside with its
  WAL, never deleted, settings recovered read-only if they can be read); lock acquisition taken out
  of `open` (`take_lock`) so it can be shared.
- **IPC** (`crates/pdrive/src/ipc.rs`, `daemon/serve.rs`): 0700 socket, `SO_PEERCRED`, one JSON
  message per line (`serde` types), snapshot published by the control thread, one thread per
  connection, `subscribe` through a `Condvar` (hang-up detected by `poll(RDHUP)` every 5 s).
  Details: ARCHITECTURE § 11 "Posé au ticket 018".
- **CLI** (`crates/pdrive/src/cli.rs`): `status [--json]`, `filestatus [--json] [path…]`,
  `pause`, `resume [--allow-deletions]`, `start`, `stop`, `reset`; `Exit::NotRunning` (code 3).
- **Daemon**: published status (and logged only when the state or the reason changes), pause (also
  while disconnected), confirmation of deletions for the next run only, `reset` between two
  actions; `RootUnwatched` (lost root) requests an immediate run.
- **Tests**: `tests/cli_status.rs` (8 end-to-end scenarios, binary + fake server + temporary
  `XDG_RUNTIME_DIR`): each state reached and displayed (Not running/3, Synced except, Paused,
  Syncing N files, Offline, Error, Needs attention, Waiting, Up to date); `filestatus` on a synced
  file, an in-progress file, an unsyncable file (link), a conflicted copy, the root, the parent
  folder of an in-progress file, outside the folder (`..`, `/etc`), `.pdrive`, a missing file,
  `--json`; pause during a slow upload (immediate response, the upload in progress finishes, the
  other waits, no loop); deletions held then confirmed; `reset` with the daemon running (the files
  come back, no trash) and with the daemon stopped (readable database, schema 99, random bytes);
  `start`/`stop` through a fake `systemctl`; 0700 socket, `SO_PEERCRED` of the same UID,
  `subscribe` receives each change, invalid request → error without closing the connection. Unit
  tests: priorities of the headlines and states, Dropbox alignment, protocol, overly long lines,
  `remove_socket` removes only a socket, `PDRIVE_SYSTEMCTL` guard.

Decisions:

- `filestatus` reads the `synced` row through a **read-only** connection specific to the request
  rather than copying the whole synced tree into the snapshot at each run (memory and time on
  50,000 files); the control thread remains the only writer (WAL: the reader blocks nothing).
  ARCHITECTURE § 10 now says "the only one to write the database".
- A file on disk with no `synced` row and no problem is `syncing`, never `up to date`; a path that
  failed is `unsyncable (error)` and counts as a problem, not as work in progress (otherwise
  "Syncing 1 file" for life on a lasting failure).
- `conflict` = a pdrive conflicted copy name (marker with time), synced or not: what requires the
  user to take a look; the conflicts themselves are resolved on the spot.
- `excluded` = `.pdrive` at the root until the exclusions of ticket 019.
- `Needs attention: …` and `Synced, except N problems` are kept in addition to the states of the
  ticket (they existed in ticket 017 and say what to do); `Offline` puts its reason on the next
  line.
- `reset` also re-registers the local folder found at the path (identity, mark): otherwise the
  "replaced folder / mark" guards would have no way out (`init` refuses an existing
  configuration). It does not touch the registered remote folder.
- `PDRIVE_SYSTEMCTL` (the tests' fake `systemctl`) is accepted only with `PDRIVE_API_URL`, like
  `PDRIVE_DAEMON_TIMINGS`.
- Bug found and fixed along the way: a pause or a reset arriving during a run stopped it, then the
  control thread immediately started another run (requested by `look_again`) before reading the
  channel, itself stopped by the flag that was still raised: a loop of scans. The control thread
  now serves the pending request before any run; the test of pause during an upload fails without
  the fix (verified).

Known limitations:

- Another UID cannot be tried without `sudo`: the decision (`peer_allowed`) is tested, the 0700
  folder and the reading of `SO_PEERCRED` are too; review: every connection goes through
  `serve::spawn`, which closes without answering if the UID differs or is unknown.
- `Offline` still covers any remote failure that stops a run; the distinction from a lasting
  refusal (`Error`) is postponed to ticket 023 (noted in the ticket).
- `Syncing N files` also counts folders (creations, moves) and each pending remote re-read; a path
  of a remote move stays `syncing` until the next cycle if it cannot be re-read as a local path.
- `resume --allow-deletions` confirms the held deletions *at the next run*: if other deletions are
  added in the meantime, they are confirmed along with them (the message gives the number seen at
  the time of the request).
- A non-UTF-8 argument of `filestatus` is declared `unsyncable` by the CLI without asking the
  daemon (even outside the synced folder). No limit on the number of simultaneous connections
  (same user only).
- `subscribe` sends one line at each change of the view, so at each file completed during a large
  sync; to be smoothed out if needed in ticket 021.

Live tests: none. This ticket adds no call to Proton (the socket, the pause and the state are
local; `reset` leads to the first-sync merge, already tried live in ticket 016); the live test of
the daemon and of `status`/`filestatus` is ticket 023.

Tickets updated: 019 (exclusions in `filestatus`, going through the socket), 021 (`subscribe` and
the state view), 023 (`Offline` / `Error` distinction, `XDG_RUNTIME_DIR`).
