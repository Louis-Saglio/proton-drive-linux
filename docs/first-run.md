# A careful first run of `pdrive` on your account

This document takes you, alone and in order, from risk-free operations to everyday use: sign-in,
reading, a test folder, the daemon, then all of "My files". Each step says what to type, what you
should see, and what to do if you don't. The details of each command are in the
[user guide](USER_GUIDE.md).

pdrive is a third-party application, not supported by Proton.

Sign-in (password and TOTP code), reading, upload, download, sync, the daemon, the systemd unit
and the Omarchy bar plugin have been verified on a real account. What has only run against the
fake Proton server of the tests: two-password accounts and Proton's human-verification challenge.
If your account is in one of those cases, read
[What may differ from the fake server](#what-may-differ-from-the-fake-server) first. The checks
against a real account can be rerun by hand: see the [developer guide](DEVELOPER_GUIDE.md).

## Before you start

- **A quiet moment, during the day**, half an hour, your TOTP application within reach (if
  your account uses one), a browser open on drive.proton.me.
- **Do not repeat a command that keeps failing**: Proton may rate-limit or block a client that
  hammers it. On an error this document does not cover, stop, note the message (it never
  contains a secret), open an issue on the repository, and pick it up again another day.
- **The safety net**: before step 5, have a backup of your Drive (a complete copy made with
  Proton's applications). Never place it inside a synced folder, and never sync a folder that
  contains it.
- Nothing is ever permanently deleted by pdrive: a deletion goes to Proton Drive's trash (from
  where the web application restores it), or to your desktop's trash (the one in Nautilus).

### Build and install

Follow [Installation](USER_GUIDE.md#installation) in the user guide, up to `pdrive --version`,
which should print `pdrive 0.1.0`. If `pdrive` is not found, `~/.cargo/bin` is not in your
`PATH`: type `~/.cargo/bin/pdrive` instead, or add it to the `PATH`.

Where pdrive keeps its data (keyring item, state database, socket, `.pdrive/` marker, log) is in
[Where the data is](USER_GUIDE.md#where-the-data-is).

## Step 1 — Sign in (no risk)

Nothing is written to your Drive at this step.

```sh
pdrive login
```

What you should see, in order:

1. `This is a third-party application not officially supported by Proton.`
2. `Username:`: your username or your address.
3. `Password:`: your password (nothing is displayed as you type, this is normal). It never
   leaves pdrive: sign-in uses SRP, as in Proton's applications.
4. `Two-factor code:`: the six-digit code from your TOTP application (or a recovery code).
5. `Second password (mailbox password):` only if your account is a two-password account.
6. If your keyring is locked, gnome-keyring opens its window: unlock it.
7. Finally: `Signed in as <your username>. The session is kept in the system keyring (never your
   password).`

If something else happens:

- **`Proton asks you to prove that you are human…`** followed by an address `https://…proton.me/…`:
  open it in your browser, solve the verification, come back and press Enter. pdrive replays the
  sign-in once. If Proton still refuses, do not retry: wait 24 h.
- **A message citing code 2028** (account or application blocked): do not insist, wait 24 h
  without any new attempt.
- **`Error: wrong username or password`** or **`Error: wrong two-factor code; nothing was kept,
  run pdrive login again`**: nothing was kept, you can try again once, calmly. If you typed
  everything correctly and still get a different message, see
  [What may differ from the fake server](#what-may-differ-from-the-fake-server).
- **`… no access to Drive (no drive scope) …`**: Proton did not grant Drive access to a
  third-party application. It is not your account that needs to change but pdrive (see
  [What may differ from the fake server](#what-may-differ-from-the-fake-server)). This has
  not happened on the account used for verification; open an issue.
- **`another pdrive process (the daemon?) is using the session`**: a daemon is already running.
  Stop it (`pdrive stop`) and start again.

Then:

```sh
pdrive whoami
pdrive ls /
```

`pdrive whoami` should display `Logged in as <your username>`, the space used, `Keys unlocked: N
user key, M address keys` (the numbers depend on your account) and your `Signing address`.
`pdrive ls /` shows the names at the root of "My files"; nothing is downloaded.

Last check: in account.proton.me, under Security, a pdrive session has appeared (its name comes
from `external-drive-pdrive@0.1.0-alpha`).

## Step 2 — Download a file

Still without writing anything to your Drive from pdrive. First, in the web application
(drive.proton.me), create a folder named `proton-drive-linux-tests` at the root of "My files" and
upload into it a small text file named `hello.txt` (a line or two is enough; a few accented
characters make the check more interesting). The name of the folder matters: the rest of this
document confines pdrive to it.

```sh
pdrive get /proton-drive-linux-tests/hello.txt /tmp/
cat /tmp/hello.txt
```

You should see `Downloaded /proton-drive-linux-tests/hello.txt to /tmp/hello.txt (N B)`, then
the text you uploaded. The content is verified (signature, size, SHA-1) before the file takes its
name; `get` never overwrites an existing file.

## Step 3 — A synced test folder

Here pdrive writes for the first time, but only in `proton-drive-linux-tests/`.
Warning: with your real connection, it is the `init` command below that limits the sync to the
test folder; no other guard confines it there.

```sh
pdrive init --local ~/ProtonDriveTest --remote /proton-drive-linux-tests
pdrive sync --once
```

`init` should answer `pdrive will sync /home/<you>/ProtonDriveTest with /proton-drive-linux-tests
in Proton Drive.` The local folder is created if it does not exist. `sync --once` syncs in both
directions then stops: one line per file (`Downloaded hello.txt`), then `Up to date`.
`~/ProtonDriveTest/hello.txt` should now exist.

### Guided scenario

Run `pdrive sync --once` after each point, and look at what it prints.

1. **Create.** `mkdir ~/ProtonDriveTest/trial`, then write two small files in it,
   `notes.txt` and `to-delete.txt` (`echo hello > …`). pdrive prints `Created folder trial in
   Proton Drive`, `Uploaded trial/notes.txt`, `Uploaded trial/to-delete.txt`. They appear
   in the web application.
2. **Edit.** Add a line to `notes.txt`. pdrive prints `Uploaded a new version of
   trial/notes.txt`; the web application shows two versions.
3. **Rename.** `mv ~/ProtonDriveTest/trial/notes.txt ~/ProtonDriveTest/trial/journal.txt`.
   pdrive prints `Moved trial/notes.txt to trial/journal.txt in Proton Drive`: a rename,
   not a new upload. Now do the [check in the web application](#checking-in-the-web-application)
   below, then come back for point 4.
4. **Change on the web side.** In the web application, upload a new file into `trial/`, for
   example `from-web.txt`. pdrive prints `Downloaded trial/from-web.txt`.
5. **Conflict.** Modify `journal.txt` here **and**, before syncing, upload from the web
   application another version of `trial/journal.txt` (same name, replacing the file). pdrive
   prints `Conflict: trial/journal.txt changed on both sides; this computer's
   version is now trial/journal (conflicted copy <your machine> <date>).txt`. Both versions are
   kept: the web one under the original name, yours in the conflicted copy, which is uploaded
   too.
6. **Delete here.** `rm ~/ProtonDriveTest/trial/to-delete.txt`. pdrive prints `Moved to
   Proton Drive's trash: trial/to-delete.txt (deleted here)`. The file is in the web
   application's trash; restore it from there: the next `sync --once` downloads it again
   (`Downloaded trial/to-delete.txt`).
7. **Delete on the web.** Put `trial/from-web.txt` in the trash in the web application.
   pdrive prints `Moved to the trash: trial/from-web.txt (deleted in Proton Drive)`: the local copy
   is in your desktop's trash (in Nautilus, Trash in the left panel), from where you can restore
   it.
8. **Nothing to do.** A final `pdrive sync --once` prints only `Up to date`.

### Checking in the web application

pdrive does re-read what it uploads; what remains is to check that Proton's applications read it
too. Right after point 3 of the scenario, in the web application:

1. **Open** `proton-drive-linux-tests/trial/journal.txt`: the preview should display the two
   lines of the file.
2. **Version history** of that file: two versions (the one from the edit in point 2 and the
   first upload; the rename did not create a new one). The older version has one line less.
3. **Download** it from the web application, then compare it with the local file, for example
   `cmp ~/Downloads/journal.txt ~/ProtonDriveTest/trial/journal.txt` (no output means identical)
   or `sha256sum` on both.

An unreadable file, a signature warning ("signature not verified", unknown author) or a wrong
history would be format bugs: open an issue and stop the test here.

## Step 4 — The daemon

The daemon does the same thing continuously: a change made here goes to Proton within a few
seconds, and a change made elsewhere arrives in about 30 seconds.

Install the systemd unit as described in [Installation](USER_GUIDE.md#installation) (once), then:

```sh
pdrive start
```

`pdrive start` should print `Starting pdrive...` then `Done!`. Then:

```sh
pdrive status
pdrive filestatus ~/ProtonDriveTest/trial
```

`pdrive status` says `Up to date` (or `Syncing N files` during a transfer). `pdrive filestatus`
says, for each path, `up to date`, `syncing`, `conflict`, `excluded` or `unsyncable (why)`.
Create a file in `~/ProtonDriveTest/trial` (for example `echo hello > from-daemon.txt`):
`pdrive status` changes to `Syncing 1 file`, then goes back to `Up to date` within a few seconds;
the file is in the web app. In the other direction, upload `from-web-2.txt` into `trial/` in the
web application: it appears locally in about 30 seconds.

The other states (`Offline`, `Error`, `Needs attention`, `Waiting`) and what to do about each are
in the [user guide](USER_GUIDE.md#commands). If one shows up, read the log and note the message.

While the daemon is running, `pdrive whoami`, `ls`, `get` and `login` are refused (the daemon
holds the session): run `pdrive stop` first.

To suspend and resume: `pdrive pause`, `pdrive resume`.

### The Omarchy bar

Install the plugin as described in
[`packaging/omarchy-plugin/README.md`](../packaging/omarchy-plugin/README.md); the user guide
[describes what it shows](USER_GUIDE.md#the-omarchy-bar). What to look at:

- the seven icons exist and can be told apart (up to date, syncing, paused, offline,
  attention, error, stopped): `pdrive pause` then `pdrive resume`, `pdrive stop` then
  `pdrive start` show four of them;
- attention and error take the theme's "urgent" color;
- the tooltip fits on two lines;
- the panel: placement, scrolling, keyboard actions (arrows then Enter);
- "Open folder" opens `~/ProtonDriveTest` in Nautilus.

## Step 5 — All of "My files" in `~/ProtonDrive`

Only when steps 1 to 4 have gone well. pdrive syncs only one folder at a time: the test
configuration is set aside, then a new one is created.

```sh
pdrive stop
mv ~/.local/state/pdrive ~/.local/state/pdrive-trial
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
pdrive start
```

- `mv` keeps the old database intact (nothing is deleted); pdrive starts again with no
  configuration. Your session stays in the keyring: no need to sign in again.
- `init` answers `pdrive will sync /home/<you>/ProtonDrive with / in Proton Drive.`
- The first sync **merges**: everything in "My files" is downloaded, and everything already in
  `~/ProtonDrive` (if it exists) is uploaded. Nothing is deleted, neither here nor in Proton
  Drive. Two files with the same name and different contents produce a conflicted copy, never an
  overwrite.
- `~/ProtonDrive/proton-drive-linux-tests/` will also contain the test folder.

What to check:

- the output of `pdrive sync --once`: only `Downloaded …` lines (and `Uploaded …` lines for what
  `~/ProtonDrive` contained), then `Up to date`. A `Not synced: …` line says why a file could not
  be synced;
- your files at the root are in `~/ProtonDrive`, and readable. If you want, compare them with
  those in your backup (`cmp` file by file, or `diff -r`; `.pdrive/` exists on one side only);
- the web app has lost nothing (and the Proton Drive trash is unchanged);
- `pdrive status` says `Up to date`.

Once you have seen this, `~/ProtonDriveTest` and `~/.local/state/pdrive-trial` are no longer
needed: you can move them to the trash (what is in the test folder stays in Proton Drive).

## Stop, roll back, report a problem

- **Suspend**: `pdrive pause` (nothing is uploaded or downloaded any more; a transfer in progress
  finishes first). `pdrive resume` to resume.
- **Stop the daemon**: `pdrive stop`. To keep it from restarting at login:
  `systemctl --user disable pdrive.service`.
- **Sign out**: `pdrive logout` revokes the session at Proton and erases it from the keyring.
  Your local files and your Drive are untouched.
- **Recover a file**: deleted here, it is in the Proton Drive trash; deleted on the web, its local
  copy is in the Nautilus trash; modified on both sides, the other version is in the conflicted
  copy; an earlier version is in the web app's version history. As a last resort: your
  backup.
- **`pdrive reset`**: the way out of a guard, of a deletion confirmation that you refuse or of an
  unreadable state database, without deleting anything; see
  [Common problems](USER_GUIDE.md#common-problems).
- **Go back to the test setup**: `pdrive stop`, `mv ~/.local/state/pdrive ~/.local/state/pdrive-all`,
  `mv ~/.local/state/pdrive-trial ~/.local/state/pdrive`, `pdrive start`.
- **Report a problem**: the daemon's log says everything it does, without any secret:

  ```sh
  journalctl --user -u pdrive --since today
  pdrive status --json
  ```

  To also see what the daemon costs Proton (requests, at each polling and each execution), run it
  by hand: `pdrive stop`, then `pdrive daemon --stats` in a terminal (Ctrl-C to stop it), then
  `pdrive start`. Copy the relevant lines into an issue on the repository.

## What may differ from the fake server

The sign-in worked on the real server: the `drive` scope is granted to an `external-drive-*`
application, and the TOTP second factor behaves as the tests' fake server does. Three points have
still not been seen on the real server; if one shows up, stop, do not retry, note the message and
open an issue:

- **The error code for a wrong password** (assumed to be 422 and 8002) and the name of the scope
  before the second factor are not documented: any message other than `wrong username or
  password` on a typo is worth reporting.
- **A human verification at sign-in**: pdrive handles the challenge as the tests' fake server
  presents it (the address to open, then Enter), but Proton has never asked for it on the
  real account used so far. pdrive does not open an anonymous session before signing in (`POST
  auth/v4/sessions`, which the Windows client and the web app do); if Proton asks for human
  verification at every login, this is the lead to follow.
- **A two-password account**: the `Second password (mailbox password):` prompt has only run
  against the fake server.
