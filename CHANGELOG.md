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
- Dropbox-style status CLI: `pdrive status` (also `--json` and `--follow`), `pdrive filestatus`,
  `pdrive pause`, `pdrive resume`, `pdrive start`, `pdrive stop`.
- Selective sync: `pdrive exclude add`, `pdrive exclude remove`, `pdrive exclude list`.
- Account sign-in: `pdrive login` (SRP, TOTP, two passwords, human verification),
  `pdrive logout`, `pdrive whoami`; session stored in the system keyring.
- Direct tools on Proton Drive: `pdrive ls`, `pdrive get`, `pdrive put`, `pdrive mkdir`,
  `pdrive mv`, `pdrive rm`.
- Omarchy bar plugin (`packaging/omarchy-plugin/`).
- Documentation, in English: README, user guide, developer guide, first-run procedure.
- MIT license.

### Fixed

- Right after a download, `pdrive status` no longer says `Syncing` for a few seconds: the daemon's
  own writes no longer come back to it as changes (ticket 026).
- After a reboot, sync no longer stops with "the local folder was replaced by another folder" when
  the disk comes back under another device number (btrfs subvolumes, LVM, USB disks). The state
  database changes format: an existing one is refused until `pdrive reset`, which moves it aside
  (nothing is deleted) and keeps the settings (ticket 028).
- A network loss during an upload, a download, a move or a move to the trash now gives `Offline`
  and sync resumes as soon as the network is back. Before, each remaining action went to `Error`
  and waited up to an hour before a new attempt (ticket 025).
- `pdrive exclude add` can no longer move the excluded folder to the Proton Drive trash when the
  local trash reports an error after having already received it: the exclusion is carried through
  to the end (ticket 025).
- A file replaced by another of the same size and the same date (`cp -p`, `rsync -t`) is
  recognized by its content: a new version coming from Proton Drive no longer overwrites it
  without it having been uploaded (ticket 025).
- A one-shot command (`ls`, `get`, `put`, `sync`…) whose refreshed session could not be saved
  retries once, then warns (`Warning: the refreshed session could not be
  saved…; sign in again with pdrive login`) instead of silently losing the session (ticket 025).
- A test folder that is missing, duplicated or not a folder now gives `Needs attention` instead of
  `Offline`; `pdrive stop` while the daemon is waiting to be able to save the session stops it
  immediately; `pdrive reset` and `pdrive exclude` work without a daemon even with a relative
  `XDG_RUNTIME_DIR`; an expired session reads the same way in all commands; an oversized response
  from Proton is no longer mistaken for a network loss; conflicted copies from a machine whose name
  contains `)` are recognized by `pdrive filestatus` (ticket 025).

### Security

- The text of an error returned by Proton is filtered (control and bidi characters removed) before
  being displayed: a server can no longer inject escape sequences into the terminal (ticket 025).
