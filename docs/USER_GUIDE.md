# `pdrive` user guide

`pdrive` keeps a folder on your computer (usually `~/ProtonDrive`) synchronized in both directions
with a folder in Proton Drive. This guide explains how to install it, configure it and use it. For a careful first run, step by step, start with
[`first-run.md`](first-run.md). Back to the [README](../README.md).

pdrive is a third-party application, not supported by Proton.

## Concepts

- **The synced folder**: an ordinary folder (usually `~/ProtonDrive`), linked to a folder of "My
  files" (usually the root). Only one at a time.
- **The daemon** (`pdrive daemon`, started by systemd) synchronizes continuously: a local change
  is seen immediately (inotify) and uploaded after 2 seconds of quiet; a change made elsewhere
  (web, mobile, another computer) is seen within about 30 seconds. It resumes on its own after a
  network outage, a suspend, a reboot or a hard stop.
- **Conflicts lose nothing.** A file modified on both sides keeps the Proton Drive version under
  its name; the version from this computer becomes
  `name (conflicted copy <machine> <date>).ext`, which is uploaded too.
- **Deletions go to the trash.** A file deleted here goes to the Proton Drive trash; a file
  deleted elsewhere goes to your desktop trash (the one in Nautilus). pdrive never permanently
  deletes anything, and `pdrive log` says what it put in a trash, where, and why.
- **The guards.** If the local folder disappears, is emptied (disk not mounted) or is replaced, or
  if the remote folder is moved or put in the trash, pdrive stops without doing anything
  (`Needs attention`). More than 50 deletions at once (or more than 10% of the files, above 10)
  wait for your confirmation; everything else continues.
- **What is not synchronized**: symbolic links and special files, names that are not valid UTF-8,
  Proton Drive names that are impossible on Linux, the `.pdrive/` folder at the root (pdrive's
  own). `pdrive status` lists them as problems, with the reason.
- **Encryption** is the same as in the Proton applications: files uploaded by pdrive can be read
  in the web application, and vice versa.

## Installation

To build, you need Rust (stable), a C compiler, `pkg-config` and the D-Bus
development files (`libdbus-1-dev` on Debian and Ubuntu, part of `dbus` on Arch). At runtime:
gnome-keyring (or another Secret Service) and systemd.

```sh
cargo install --path crates/pdrive --locked
pdrive --version
```

The binary goes to `~/.cargo/bin/pdrive`, which must be in your `PATH`. Then the systemd unit, so
that the daemon starts at every login:

```sh
mkdir -p ~/.config/systemd/user
cp packaging/pdrive.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable pdrive.service
```

If `pdrive` is installed somewhere other than `~/.cargo/bin`, run `systemctl --user edit
pdrive.service` and redefine `ExecStart`.

## Logging in

```sh
pdrive login
```

pdrive asks for the username (or use `pdrive login --username alice`), the password (no echo), the
two-factor code if the account has one, and the second password if the account is in two-password
mode. The password never leaves pdrive (SRP login) and is never stored. If Proton asks for human
verification, pdrive prints an address to open in the browser, then waits for Enter; it replays the
login only once.

```sh
pdrive whoami
pdrive logout
```

`whoami` shows the account, the space used, the unlocked keys and the signing address. `logout`
revokes the session at Proton and removes it from the keyring.

Security keys alone (FIDO2) and SSO login are not supported: add a TOTP application to the
account.

## Configuring synchronization

```sh
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
```

`init` links a local folder (created if it does not exist) to a folder of "My files" (`/` by
default). A local folder that already contains files is **merged**: nothing is deleted, on either
side, and two different contents under the same name produce a conflicted copy. `sync --once`
synchronizes until both sides agree, then stops, printing one line per effect:

```text
Created folder Documents
Downloaded Documents/invoice.pdf
Uploaded notes.txt
Uploaded a new version of journal.txt
Moved draft.txt to archives/draft.txt in Proton Drive
Moved to Proton Drive's trash: old.txt (deleted here)
Moved to the trash: former.txt (deleted in Proton Drive)
Conflict: plan.txt changed on both sides; this computer's version is now plan (conflicted copy laptop 2026-12-02 093000).txt
Up to date
```

To change folders: `pdrive stop`, set the old configuration aside
(`mv ~/.local/state/pdrive ~/.local/state/pdrive-old`), then run `pdrive init` again. The
session, in the keyring, is not touched.

Then `pdrive start` starts the daemon.

## Commands

Exit codes: 0 success, 1 failure, 2 invalid command line; `status`, `filestatus`, `pause` and
`resume` return 3 if the daemon is not running.

### The daemon

| Command | Effect |
| --- | --- |
| `pdrive start` | Starts the daemon (`systemctl --user start pdrive.service`): `Starting pdrive...` then `Done!`. |
| `pdrive stop` | Stops it (`pdrive daemon stopped.`). A transfer in progress finishes or resumes at restart. |
| `pdrive status` | What the daemon is doing, then what it could not synchronize. |
| `pdrive status --json` | The same state as a single JSON line. |
| `pdrive status --json --follow` | One line at each change, until the reader goes away (the bar reads it). Without `--json`, `pdrive status --follow` reprints the text. |
| `pdrive filestatus [path…]` | The state of files or folders (the current folder by default); `--json` for a JSON array. |
| `pdrive pause` | Nothing is uploaded, downloaded or requested from Proton any more; a transfer in progress finishes first. |
| `pdrive resume` | Resumes. |
| `pdrive resume --allow-deletions` | Resumes and confirms the held deletions (they go to the trash on the other side). |
| `pdrive daemon` | The daemon itself, started by systemd; by hand for diagnosis (`pdrive daemon --stats` logs what it costs Proton). |

States of `pdrive status`:

| State | Meaning |
| --- | --- |
| `Up to date` | Both sides agree. |
| `Syncing N files` | Files or folders are in progress. |
| `Paused` | `pdrive pause`; `pdrive resume` to resume. |
| `Offline` | Proton is not responding (reason below); retried at increasingly long intervals, up to 5 minutes. |
| `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)` | Too many deletions at once; nothing has been deleted. |
| `Synced, except N problems` | Everything is synchronized except the listed paths, with the reason. |
| `Needs attention: …` | pdrive is waiting for an action from you (see [Common problems](#common-problems)). |
| `Error: …` | An error from the local database, the disk, or a refusal by Proton; retried later. |
| `Not running` | The daemon is not running. |

States of `pdrive filestatus`: `up to date`, `syncing`, `conflict` (a conflicted copy),
`excluded`, `unsyncable (reason)`, `unwatched` (outside the synced folder), `doesn't exist`.

```console
$ pdrive filestatus ~/ProtonDrive/notes.txt ~/ProtonDrive/Photos
/home/alice/ProtonDrive/notes.txt: up to date
/home/alice/ProtonDrive/Photos:    syncing
```

### Selective sync

| Command | Effect |
| --- | --- |
| `pdrive exclude list` | The excluded folders (also `pdrive exclude` alone). |
| `pdrive exclude add <folder…>` | The folder stays in Proton Drive and leaves this computer: its local copy goes to the trash. Refused if the folder contains something not yet synchronized. |
| `pdrive exclude remove <folder…>` | The folder is synchronized again (downloaded). |

Folders are given by their local path, even once excluded. An exclusion follows the folder if it is
moved elsewhere. An exclusion never deletes anything in Proton Drive.

### What went to a trash

| Command | Effect |
| --- | --- |
| `pdrive log` | What pdrive moved to a trash or set aside as a conflicted copy in the last 90 days, oldest first: when (local time), the path in the synced folder, where it went, and why. Works whether the daemon runs or not. |

```console
$ pdrive log
2026-12-11 09:14:02  Trashed here: notes.txt, in the trash as /home/alice/.local/share/Trash/files/notes.txt (deleted in Proton Drive)
2026-12-11 09:20:45  Trashed in Proton Drive: Photos/old.jpg (deleted here)
2026-12-11 10:02:13  Set aside as a conflicted copy: report.odt, now report (conflicted copy linux 2026-12-11 100213).odt (changed on both sides)
```

- **Trashed here**: in the desktop trash, at the path shown; restore it from the file manager's
  trash, and pdrive syncs it again. Two causes are different: for "excluded from the sync", the
  folder is still in Proton Drive and `pdrive exclude remove` brings it back; for "left by an
  interrupted download", it is an incomplete download, with nothing to restore.
- **Trashed in Proton Drive**: in the Proton Drive trash; restore it from the web application.
- **Set aside as a conflicted copy**: still in the synced folder, under the new name shown.

Names are shown as they are, except the characters a terminal would act on (control characters,
line breaks, Unicode line and paragraph separators, bidirectional formatting) and bytes that are
not UTF-8, which are escaped (`\n`,
`\u{1b}`, `\xff`); a backslash is shown doubled. Lines older than 90 days are removed.

### Without the daemon

| Command | Effect |
| --- | --- |
| `pdrive sync --once` | One complete synchronization, then stops (daemon stopped). |
| `pdrive sync --once --allow-deletions` | Same, confirming the held deletions. |
| `pdrive reset` | Forgets what was synchronized and re-merges both sides, without deleting anything. See below. |

### Tools for Proton Drive

They act directly on "My files", without the synced folder, and refuse to run while the daemon
holds the session (`pdrive stop` first). Paths start from the root of "My files".

| Command | Effect |
| --- | --- |
| `pdrive ls /Documents` | The names in a folder (folders suffixed with `/`); nothing is downloaded. `pdrive ls --long /` adds type, size, date, SHA-1, revision and signatures. |
| `pdrive get /Documents/invoice.pdf ~/Downloads/` | Downloads a file, verified (signature, size, SHA-1) before it takes its name; never overwrites. |
| `pdrive put report.pdf /Documents/` | Uploads a file; refused if the name is taken. `pdrive put --replace report.pdf /Documents/report.pdf` uploads a new version of it (the old one stays in the history). |
| `pdrive mkdir /Documents/2027` | Creates a folder. |
| `pdrive mv /Documents/a.txt /Archives/` | Moves or renames, like `mv`. |
| `pdrive rm /Documents/a.txt` | Puts it in the Proton Drive trash. |

## The Omarchy bar

The plugin `packaging/omarchy-plugin/louis-saglio.pdrive/` shows the state in the Omarchy bar:
one icon per state, the state in a tooltip, and on click a panel with the files in progress, the
problems, and the actions Pause/Resume, Start, Open the folder, Open Proton Drive. It offers
nothing destructive (`reset` and the confirmation of deletions stay in the CLI).
Installation and setup: [`packaging/omarchy-plugin/README.md`](../packaging/omarchy-plugin/README.md).

## Common problems

| Message | What to do |
| --- | --- |
| `Not signed in: run pdrive login` | `pdrive stop`, `pdrive login`, `pdrive start`. A daemon that is waiting for a session picks it up by itself as soon as `pdrive login` has saved it. |
| `Signed out: the Proton session has expired or was revoked. Sign in again.` | The session was closed (from account.proton.me, or by Proton): `pdrive login`. |
| `another pdrive process (the daemon?) is using the session` | The daemon is running: `pdrive stop`, then the command. |
| `Needs attention` with a locked keyring | Unlock gnome-keyring; the daemon retries every minute, and never opens a window. |
| `Needs attention: the local folder …` (not found, emptied, replaced) | Put the folder back (disk mounted, folder restored): the daemon resumes by itself within the minute. If the change is intended, `pdrive reset`. |
| `Waiting: N deletions need confirmation …` | Check that these deletions are intended, then `pdrive resume --allow-deletions`; otherwise put the files back, or `pdrive reset`. |
| `Offline` | Nothing to do: pdrive resumes when Proton responds, including after an outage in the middle of an upload. |
| `Warning: the refreshed session could not be saved …` | The renewed session could not be saved (keyring locked, disk full): fix the cause, then `pdrive login`. |
| `Error: Proton Drive: …` | Proton refuses (human verification, access denied): do not retry in a loop, read the journal. |
| `Not set up: run pdrive init …` | `pdrive init --local <folder> --remote <path>`. |
| `pdrive is already set up: it syncs … with …` | A configuration already exists; see "To change folders". |
| A file `unsyncable (…)` | The reason is given; most often, renaming the file is enough. |

**`pdrive reset`** forgets what pdrive believed was synced and merges the two sides again: nothing
is deleted, and two different contents give a conflicted copy. It is the way out of a
guard (folder emptied or replaced on purpose, held deletions that you refuse) and
of an unreadable state database, which is moved aside (`state.db.<date>.bak`) and never deleted. It
works with the daemon stopped as well as running.

**The journal** of the daemon (see [Where the data is](#where-the-data-is)): one line per effect,
per new problem and per state change; never any secret.

## Where the data is

| What | Where |
| --- | --- |
| Session (tokens) and key passphrase | The keyring (Secret Service), an item `application = pdrive`. The account password is never kept. |
| State database, settings | `~/.local/state/pdrive/state.db` (0600; `$XDG_STATE_HOME/pdrive/`) |
| Session lock | `~/.local/state/pdrive/session.lock` |
| Daemon socket | `$XDG_RUNTIME_DIR/pdrive/control.sock`, restricted to your user |
| Marker and downloads in progress | `.pdrive/` at the root of the synced folder, never uploaded |
| Files deleted elsewhere | The desktop trash (`~/.local/share/Trash`, or `.Trash-<uid>` on another disk) |
| Files deleted here | The Proton Drive trash |
| Daemon log | `journalctl --user -u pdrive` |
