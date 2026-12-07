# 032 — `pdrive log`: what pdrive trashed or set aside, and why

## Problem

Every move to a trash (local XDG trash or Proton Drive's trash) and every conflicted copy writes
a line in the `audit` table of the state database: when, which path, where it went, and why
(deleted on the other side, edit conflict, edited during a download, leftover of an interrupted
replacement, exclusion). Lines are kept 90 days.

Nothing reads this table: `StateDb::load_audit` is called only by tests. When a file disappears
from the synced folder, the user cannot find out from pdrive that it is in the trash, which
trash, and why. The audit exists to answer exactly that question.

## Decisions

- New command `pdrive log`: prints the audit lines, oldest first, one per line. It takes no
  option.
- It works whether or not the daemon runs: it reads the database read-only, as `StateReader`
  already does for the daemon's socket thread, and never takes the writer's `flock`.
- Each line shows:
  - the date and time in local time (`local_time`);
  - what happened, in words: trashed here, trashed in Proton Drive, set aside as a conflicted copy;
  - the path relative to the synced folder;
  - where it went: the path in the XDG trash, or the conflicted copy's name;
  - the cause, in words.
- Names come from the disk and from other devices: they are printed with control characters
  escaped, never raw (terminal escape sequences, forged lines; see #7). If #7 is fixed first,
  use its function.
- An empty audit prints one line saying that nothing was trashed or set aside in the last 90
  days.
- No `--json`, no filtering, no paging: add them when a need appears.

## What to do

1. `cli.rs`: parse `pdrive log` (extra arguments are a usage error, exit 2, like the other
   commands).
2. `state.rs`: a read-only way to load the audit (on `StateReader`, or a function shared with
   `StateDb::load_audit`), without changing what `load_audit` returns.
3. `lib.rs`: open the state folder read-only, load, render, print. A missing state folder (pdrive
   not initialized) gives the same message as the other commands that need it.
4. Documentation in the same commit: `docs/USER_GUIDE.md` (what the command shows and where the
   trashed files are), `README.md` if it lists commands, `CHANGELOG.md`. The commands cited in the
   documents are checked by `tests/first_run.rs`: add `pdrive log` to its walk-through.

## Tests

- End to end, binary against the fake server: a remote deletion, a local deletion and an edit
  conflict, then `pdrive log` shows the three lines with their cause and destination, in order.
- `pdrive log` while the daemon runs, and after it stopped, gives the same output; it never
  blocks the daemon (it does not take the `flock`).
- A file name holding an escape sequence (`\x1b[2J`) and a newline is printed escaped, on one
  line.
- Empty audit; state folder missing; extra argument (exit 2).

No live test: nothing new is sent to Proton.
