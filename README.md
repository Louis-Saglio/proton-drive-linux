# pdrive

A Proton Drive sync client for Linux that does what the Dropbox client does with `~/Dropbox`: a
daemon keeps one local folder (`~/ProtonDrive`) in sync with Proton Drive, both ways,
continuously. A single Rust binary (daemon and CLI), run by systemd.

**pdrive is a third-party application, not supported by Proton.** It uses the Proton Drive API
and the end-to-end encryption of the official applications: what pdrive uploads can be read in
the web app, and the other way round.

> [!WARNING]
> pdrive is alpha software. It has not been audited and has been used on one real account so
> far: keep a backup of what you sync. Proton has announced a new cryptographic model for Drive,
> planned for the end of 2026 or early 2027. Once the service switches to it, pdrive will stop
> working until it implements that model.

## What it does

- Continuous two-way sync of a local folder with a folder of "My files": local changes are seen
  at once (inotify), remote changes within about 30 seconds; it picks up where it left off after
  a network cut, a suspend, a reboot or a crash.
- No data loss: conflicts keep both versions (`name (conflicted copy <machine> <date>).ext`),
  deletions go to the trash of the other side (Proton Drive's trash or the desktop's), local
  writes are atomic, and guards stop everything if the local folder disappears or if too many
  deletions arrive at once.
- A Dropbox-like CLI: `pdrive status`, `pdrive filestatus`, `pdrive exclude` (selective sync),
  `pdrive start`, `pdrive stop`, `pdrive pause`, `pdrive resume`, `pdrive login`.
- Sign-in with password (SRP), TOTP code and two-password accounts; the session is kept in the
  system keyring.
- A plugin for the Omarchy bar, which shows the status and offers pause, resume and opening the
  folder.

## What it does not do

No on-demand files (everything is downloaded), one synced folder and one account, no sharing,
no photos, no devices ("Computers"), no folders shared with me; no sign-in with a security key
alone (FIDO2) or with SSO; no tray icon and no Nautilus emblems; no parallel transfers and no
resuming of a transfer in the middle of a file. Proton Docs documents are not synced.

## Install and start

To build: Rust stable (1.96 or newer), a C compiler, `pkg-config` and the D-Bus development
files (`libdbus-1-dev` on Debian and Ubuntu, part of `dbus` on Arch). To run: a Secret Service
keyring (gnome-keyring is the one pdrive has been used with) and systemd.

```sh
cargo install --path crates/pdrive --locked
pdrive login
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
```

Then the systemd unit (`packaging/pdrive.service`, to copy into `~/.config/systemd/user/`) and
`pdrive start`. The details, the configuration and every command are in the
[user guide](docs/USER_GUIDE.md); a careful first run, step by step, is in
[`docs/first-run.md`](docs/first-run.md). The Omarchy bar plugin is installed as described in
[`packaging/omarchy-plugin/README.md`](packaging/omarchy-plugin/README.md).

## Security: what is stored where

- Your password is never stored and never sent (SRP). The session (tokens) and the passphrase
  that unlocks your keys are in the keyring (Secret Service), never in a file.
- The state database (`~/.local/state/pdrive/state.db`, 0600) holds the names and sizes of the
  synced files, like your disk; no secret.
- The daemon's control socket (`$XDG_RUNTIME_DIR/pdrive/`) only accepts your own user.
- No log, no output and no error message contains a token or a key.
- pdrive only calls the Proton Drive routes it needs (an allowlist); it touches neither mail,
  nor contacts, nor account settings.

## Known limitations

- One real account so far: sign-in with password and TOTP, reading, uploads, downloads, sync,
  the daemon under systemd and the bar plugin have all run on it. Two-password accounts and
  Proton's human-verification challenge have only run against the fake server of the tests.
- Alpha: the state database is not guaranteed to stay compatible from one version to the next.
- One transfer at a time; a large file that is interrupted starts again from zero.
- On a very large tree, if inotify runs out of watches, the unwatched folders are rescanned
  every 5 minutes.

## How it is built

pdrive was written by coding agents (Claude) from a product brief, in 28 tickets between
27 November and 2 December 2026. The human side is the brief, the development rules and using
the result.

- **Research first.** [`RESEARCH.md`](RESEARCH.md) and the notes in
  [`docs/research/`](docs/research/) specify the Proton Drive protocol from the source code of
  the official clients, with references to file and line, and record what went wrong in the
  existing third-party clients.
- **One architecture document.** [`ARCHITECTURE.md`](ARCHITECTURE.md) holds every decision and
  algorithm, and is updated in the same commit as the code that changes one.
- **Tickets.** Each change is a ticket with acceptance criteria; the 28 done ones are in
  [`done/`](done/), with their implementation notes and the results of the tests on the real
  account.
- **A gate.** [`gate.sh`](gate.sh) runs the formatter, clippy with panics, `unwrap` and indexing
  denied in production code, the counters of [`conformity.sh`](conformity.sh) and the tests.
  Nothing is committed while it is red.
- **A fake Proton server.** The tests never talk to Proton: `crates/fake-proton` is an
  in-memory server that builds its accounts with Proton's own cryptography crates, so the client
  is checked against an independent implementation. The sync engine (`crates/engine`) is pure
  and covered by seeded property tests: convergence, termination, no loss.
- **Live tests, by hand.** A few ignored tests run against a real account, confined to one test
  folder by a guard in the client and limited to a request budget
  ([`ARCHITECTURE.md` § 14](ARCHITECTURE.md)).

## Documentation

- [User guide](docs/USER_GUIDE.md): installation, configuration, commands, common problems.
- [First run](docs/first-run.md): a step-by-step procedure on a real account.
- [Developer guide](docs/DEVELOPER_GUIDE.md): map of the code, tests, deployment.
- [Changelog](CHANGELOG.md).
- [`ARCHITECTURE.md`](ARCHITECTURE.md): decisions and algorithms; [`RESEARCH.md`](RESEARCH.md):
  Proton's protocol and the other clients.

## License

[MIT](LICENSE). The test vectors in `crates/proton/tests/fixtures/` come from Proton's
repositories and keep their own MIT licenses. Proton and Proton Drive are trademarks of
Proton AG; this project is not affiliated with Proton.
