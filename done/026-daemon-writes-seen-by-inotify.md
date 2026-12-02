# 026 — The daemon's local writes must not be re-read as changes

Depends on: 023

Added on 1 Dec to ticket 023, after the daemon's live test (also seen against the fake server).

## Finding

When a run writes into the local folder (download published from `.pdrive/tmp`, local move, XDG
trash, folder created), inotify reports these writes to the control thread like any other user
change. Measured consequences (`crates/pdrive/tests/live_daemon.rs`, step 7):

- `pdrive status` goes from `Up to date` to `Syncing N files` for ~3 s (2 s of quiet, then a run)
  although there is nothing to do; the bar module blinks likewise;
- one extra run that finds nothing: 2 requests to Proton (events page, re-read of the root) after
  each group of local writes.

Harmless for the data (the next run compares against the scan, nothing is deduced from inotify
events), but noise for Louis and requests for nothing.

## Options (to be decided)

1. The control thread holds, for each local effect of a run, the path and the identity written
   (`dev`/`ino`, size, `mtime`); an inotify event that arrives afterwards on this path is only
   "noticed" if `statx` shows something different. Never ignore a path without this check: the
   user may edit the file right after its download.
2. Or: a run triggered only by local paths starts with the scan and only goes to Proton if the
   scan differs from `synced` (local-only plan). Simpler for the requests, does not fix the
   transient `Syncing`.

## Acceptance criteria

- Against the fake server: after a download, no extra run and no `Syncing` published; an edit made
  right after the download is still uploaded (race test).
- `./gate.sh` green. No live test needed (the request count is verified against the fake).

## Implementation notes

Done (option 1, with the `synced` database as the memory of "the identity written"):

- `daemon/echo.rs`: pure function `seen(root, recorded, found) -> Seen::{AsSynced, Changed}`.
  A path reported by inotify is ignored only if, component by component from the root, the disk
  is exactly what `synced` records: same folder (identity), same file (identity, size, `mtime` to
  the nanosecond, a single link), or nothing where no row exists; and the root is the guard's.
  Everything else is a change, as before.
- `StateDb::recorded_along` (local side of the `synced` rows along the path, up to the first
  missing one) and `scan::look_along` (each component by descriptor, `O_NOFOLLOW`, classified like
  the scan: link, other file system → `Other`); the control thread calls them in `handle` on
  receiving `WatchSignal::Changed`, after reading the event. A batch entirely ignored: no
  `noticed` (so no `Syncing`), no `local_changes` (so no run), a line `<7>N local event(s) showed
  only pdrive's own writes`.
- Database or disk error, `.pdrive/`, unsyncable name, file set aside (`SetAside`), file with
  multiple links: change (the earlier caution).

Choices:

- Compare to `synced` rather than keep a list of the run's recent effects: the state recorded by
  the run is already "the identity written" (taken from the temporary file before publication, so
  an edit after publication differs from it), there is no expiry delay to choose and no forgotten
  effect (trash, conflict), and the criterion is the engine's (§ 6.2), only stricter. Intended
  consequence: a user edit already uploaded by the run during which its event was waiting no
  longer triggers a further run either.
- Option 2 (scan first, Proton only if the scan differs) rejected: it did not fix the transient
  `Syncing`.
- `prepare` (not `prepare_cached`): rusqlite's statement cache is not enabled, and one
  preparation per reported path does not justify one more feature.

Tests:

- `daemon.rs::pdrives_own_local_writes_make_no_run_and_no_syncing` (fake server, `--stats`):
  folder created + download, new version, local move into a created folder, folder moved to the
  XDG trash; after the run of each effect: exactly one run, no `Status: Syncing`, the "own writes"
  line present (the events did come back), at most one request per polling over 10 pollings.
  Failed before the fix (`Syncing 1 file` then one extra run, 2 requests).
- `daemon.rs::an_edit_right_after_a_download_is_still_uploaded`: five rounds, edit of the **same
  size** 0, 0, 30, 150 and 600 ms after the downloaded file appears; each edit arrives in Proton
  Drive, no conflicted copy, trees equal.
- `echo.rs` (5 unit tests of the comparison), `scan.rs::a_path_is_looked_at_…` (link not followed,
  missing, file in the middle, multiple links), `state.rs::the_local_side_is_read_along_…`.

Limits:

- An edit that keeps the size **and** the `mtime` to the nanosecond (deliberate reset of the time)
  is not seen: this is already the engine's limit (§ 6.2), not a new one.
- `live_daemon.rs` still tolerates a `Syncing` while the run of a step finishes; its comment is
  updated, the live test is not replayed (the ticket does not ask for it: request count verified
  against the fake). Ticket 024 updated (the limit no longer needs to be documented).
