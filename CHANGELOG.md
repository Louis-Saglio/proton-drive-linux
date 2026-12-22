# Changelog

What changes for pdrive users, version by version. Nothing has been released yet.

## Unreleased

### Added

- Continuous two-way sync of a local folder with a folder in "My files" (`pdrive daemon`, systemd
  unit `packaging/pdrive.service`): inotify for local changes, the Proton Drive event stream for
  the others, with recovery after network loss, suspend and abrupt shutdown.
- One-shot sync (`pdrive sync --once`) and configuration (`pdrive init`).
- Lossless conflicts ("conflicted copy" copies), deletions sent to the trashes (Proton Drive and
  desktop), guards (local folder missing or emptied, mass deletions to be confirmed with
  `pdrive resume --allow-deletions`), `pdrive reset` to merge again without deleting anything.
- Status and daemon control CLI: `pdrive status` (also `--json` and `--follow`), `pdrive filestatus`,
  `pdrive pause`, `pdrive resume`, `pdrive start`, `pdrive stop`.
- Selective sync: `pdrive exclude add`, `pdrive exclude remove`, `pdrive exclude list`.
- `pdrive log`: what pdrive moved to a trash (here or in Proton Drive) or set aside as a
  conflicted copy in the last 90 days, with where it went and why.
- Account sign-in: `pdrive login` (SRP, TOTP, two passwords, human verification),
  `pdrive logout`, `pdrive whoami`; session stored in the system keyring.
- Direct tools on Proton Drive: `pdrive ls`, `pdrive get`, `pdrive put`, `pdrive mkdir`,
  `pdrive mv`, `pdrive rm`.
- Omarchy bar plugin (`packaging/omarchy-plugin/`).
- Documentation, in English: README, user guide, developer guide, first-run procedure.
- MIT license.

### Fixed

- Deletions wait for a confirmation only beyond 1000 at once, instead of 50, or 10% of the synced
  files from 11 deletions: in a small folder, everyday changes (a git repository tidying its own
  files) kept asking for `pdrive resume --allow-deletions`. Held deletions are also no longer
  carried out without confirmation because files were added meanwhile.
- A file whose earlier upload was left unfinished no longer waits up to an hour after a network
  outage: when its leftover draft cannot be deleted because Proton does not answer, the sync goes
  offline and resumes as soon as Proton answers again, instead of reporting a failure of that
  file.
- A one-shot command (`pdrive put`, `pdrive get`, …) whose session ends while blocks are sent or
  fetched, or at the commit, now says "Signed out … Sign in again" like at any other step, instead
  of a technical error.

- Right after a download, `pdrive status` no longer says `Syncing` for a few seconds: the daemon's
  own writes no longer come back to it as changes.
- After a reboot, sync no longer stops with "the local folder was replaced by another folder" when
  the disk comes back under another device number (btrfs subvolumes, LVM, USB disks). The state
  database changes format: an existing one is refused until `pdrive reset`, which moves it aside
  (nothing is deleted) and keeps the settings.
- A network loss during an upload, a download, a move or a move to the trash now gives `Offline`
  and sync resumes as soon as the network is back. Before, each remaining action went to `Error`
  and waited up to an hour before a new attempt.
- `pdrive exclude add` can no longer move the excluded folder to the Proton Drive trash when the
  local trash reports an error after having already received it: the exclusion is carried through
  to the end.
- A file replaced by another of the same size and the same date (`cp -p`, `rsync -t`) is
  recognized by its content: a new version coming from Proton Drive no longer overwrites it
  without it having been uploaded.
- A one-shot command (`ls`, `get`, `put`, `sync`…) whose refreshed session could not be saved
  retries once, then warns (`Warning: the refreshed session could not be
  saved…; sign in again with pdrive login`) instead of silently losing the session.
- A test folder that is missing, duplicated or not a folder now gives `Needs attention` instead of
  `Offline`; `pdrive stop` while the daemon is waiting to be able to save the session stops it
  immediately; `pdrive reset` and `pdrive exclude` work without a daemon even with a relative
  `XDG_RUNTIME_DIR`; an expired session reads the same way in all commands; an oversized response
  from Proton is no longer mistaken for a network loss; conflicted copies from a machine whose name
  contains `)` are recognized by `pdrive filestatus`.

### Security

- The text of an error returned by Proton is filtered (control and bidi characters removed) before
  being displayed: a server can no longer inject escape sequences into the terminal.
