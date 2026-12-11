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

## Implementation notes

- `lib.rs`: `Command::Log` (clap refuses extra arguments with exit 2, like the other commands),
  dispatched to `cli::log`. The command lives in `cli.rs` with the other commands that read the
  state without a session.
- `state.rs`: the audit is read by `StateReader::load_audit` (same query, same result, same
  `LoadAuditError`), and `StateDb::load_audit` is gone: only tests called it, and sharing its error
  type with a second function broke the one-error-per-function rule (review). The tests
  (`tests/state.rs`, `tests/exclude.rs`) read the audit through a `StateReader`, as `pdrive log`
  does. `StateReader::load_settings` (its own `ReaderSettingsError`, around the existing
  `read_settings`, like `StateDb::load_settings`) tells a set-up database from one a command made
  before `init`. `StateReader::open` now says `Missing` when there is no database file at all,
  told apart before SQLite, which reports a missing file and an unreadable one alike. With no
  writer open, SQLite creates the WAL side files for the reader: a read-only state folder makes
  `pdrive log` fail (known limit, said in `StateReader`'s doc).
- `cli::log`: `StateReader::open` on the state folder (read-only, no `flock`), `load_audit`, then
  one line per entry: `YYYY-MM-DD HH:MM:SS  <what>: <path>[, <where>] (<cause>)`, in the zone of
  `/etc/localtime` (`system_zone`, UTC if it cannot be read; `unix time N` if the date leaves the
  calendar). The words: "Trashed here … in the trash as <path in the XDG trash>", "Trashed in
  Proton Drive", "Set aside as a conflicted copy … now <copy>"; causes "deleted in Proton Drive",
  "deleted here", "changed on both sides", "edited here while its new version downloaded", "left
  by an interrupted download", "excluded from the sync; it stays in Proton Drive".
- No database, or a database without settings (a command run before `init` creates one): the
  "Not set up: run `pdrive init …`" message, exit 1, like `exclude list`. That text was written
  out three times (`sync --once`, the daemon, `exclude` without a daemon); it is now one constant,
  `NOT_SET_UP`, used by the four, so that the message stays the same.
- Names are escaped by `cli::printable`, since #7 is still open: control characters with
  `char::escape_debug` (`\n`, `\u{1b}`), the bidirectional formatting characters of
  `api::displayable` and the line and paragraph separators U+2028/U+2029 with
  `char::escape_unicode`, bytes that are not UTF-8 as `\xNN`, and a
  backslash doubled so that a name cannot spell a fake escape. Applied to the subject, the
  path in the trash and the copy's name. #7 can move it to a shared place when it fixes the other
  outputs.
- Documentation: `docs/USER_GUIDE.md` (a section with an example and where each kind of entry is
  restored from, and the sentence on deletions in Concepts), `README.md`, `CHANGELOG.md`,
  `docs/DEVELOPER_GUIDE.md` (the readers of the database, the audit).
- Tests:
  - `cli.rs` unit tests: `printable` on an escape sequence, a line break, a bidirectional override,
    invalid UTF-8, U+2028/U+2029 and a name that spells an escape; `audit_line` for each event and
    cause (UTC), and with hostile names in the path in the trash and in the copy's name.
  - `tests/sync_once.rs` `log_shows_what_went_to_a_trash_or_was_set_aside_where_and_why`, end to
    end: before `init` (not set up, exit 1), an extra argument (exit 2), a database made by
    `exclude list` before `init` (not set up), right after `init` (the empty message), then a
    remote deletion, a local deletion, an edit conflict and the remote deletion of a file named
    `evil\x1b[2J\nUp to date\u{202E}.txt`, each in its own sync: four lines in that order with
    their destination and cause, the hostile name escaped on one line, in the subject and in the
    path in the trash (printing that path raw fails the test).
    The date is checked for its shape only: pdrive reads `/etc/localtime`, which a test cannot
    choose.
  - `tests/daemon.rs` `log_reads_the_same_lines_while_the_daemon_runs_and_after_it_stopped`: a
    remote deletion the daemon carries out, `pdrive log` while it runs (the daemon still holds the
    lock: `sync --once` is refused, and it goes on uploading a new file), then after it stopped:
    the same output.
  - `tests/first_run.rs` runs `pdrive log` after the exclusion step (the line of the excluded
    folder), so the command cited in the documents is covered.

No live test: nothing new is sent to Proton.
