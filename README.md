# pdrive

A Proton Drive sync client for Linux: a daemon keeps one local folder (`~/ProtonDrive`) in sync
with Proton Drive, both ways, continuously. A single Rust binary (daemon and CLI), run by systemd.

**pdrive is a third-party application, not supported by Proton.** It uses the Proton Drive API
and the end-to-end encryption of the official applications: what pdrive uploads can be read in
the web app, and the other way round. Proton's SDK forbids third-party applications to use its
logos and trademarks and requires them to say they are unofficial
([SDK README](https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L70-L71)).

> [!WARNING]
> pdrive is alpha software. It has not been audited and has been used on one real account so
> far: keep a backup of what you sync. Proton has announced a new cryptographic model for Drive,
> planned for the end of 2026 or early 2027. Once the service switches to it, pdrive will stop
> working until it implements that model.

## What it does

- Continuous two-way sync of a local folder with a folder of "My files": local changes are seen
  at once (inotify), remote changes within about 30 seconds; it picks up where it left off after
  a network cut, a suspend, a reboot or a crash.
- No data loss: conflicts keep both versions, deletions go to the trash of the other side
  (Proton Drive's or the desktop's), local writes are atomic, and guards stop everything if the
  local folder disappears or if too many deletions arrive at once.
- A status CLI (`pdrive status`, `pdrive filestatus`), what went to a trash and why
  (`pdrive log`), selective sync (`pdrive exclude`) and daemon control (`pdrive start`,
  `pdrive stop`, `pdrive pause`, `pdrive resume`).
- Sign-in with password (SRP), TOTP code and two-password accounts; the session is kept in the
  system keyring.
- A plugin for the Omarchy bar, which shows the status and offers pause, resume and opening the
  folder.

## What it does not do

No on-demand files (everything is downloaded), one synced folder and one account, no sharing,
no photos, no devices ("Computers"), no folders shared with me; no sign-in with a security key
alone (FIDO2) or with SSO; no tray icon and no Nautilus emblems; no parallel transfers (so as not
to load Proton's servers) and no resuming of a transfer in the middle of a file. Proton Docs
documents are not synced.

## Install and start

Needs Rust (stable), a C compiler, `pkg-config`, the D-Bus development files, a Secret Service
keyring and systemd: see the [user guide](docs/USER_GUIDE.md#installation).

```sh
cargo install --path crates/pdrive --locked
pdrive login
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
```

Then install the systemd unit (`packaging/pdrive.service`) and run `pdrive start`, as the user
guide describes. A careful first run, step by step, is in [`docs/first-run.md`](docs/first-run.md);
the Omarchy bar plugin is installed as described in
[`packaging/omarchy-plugin/README.md`](packaging/omarchy-plugin/README.md).

## Security

- Your password is never stored and never sent (SRP). The session (tokens) and the passphrase
  that unlocks your keys are in the keyring (Secret Service), never in a file.
- The state database holds the names and sizes of the synced files, like your disk; no secret.
- The daemon's control socket only accepts your own user.
- No log, no output and no error message contains a token or a key.
- pdrive only calls the Proton Drive routes it needs (an allowlist); it touches neither mail,
  nor contacts, nor account settings.

Where each piece of data lives is in the [user guide](docs/USER_GUIDE.md#where-the-data-is).

## Known limitations

- One real account so far. Two-password accounts and Proton's human-verification challenge have
  only run against the fake server of the tests (see [first run](docs/first-run.md#what-may-differ-from-the-fake-server)).
- Alpha: the state database is not guaranteed to stay compatible from one version to the next.
- One transfer at a time; a large file that is interrupted starts again from zero.
- On a very large tree, if inotify runs out of watches, the unwatched folders are rescanned
  every 5 minutes.

## Documentation

- [User guide](docs/USER_GUIDE.md): installation, configuration, commands, common problems.
- [First run](docs/first-run.md): a step-by-step procedure on a real account.
- [Developer guide](docs/DEVELOPER_GUIDE.md): design, code map, tests, how the project is built
  and checked.
- [Protocol notes](docs/protocol/): the Proton Drive protocol as pdrive implements it.
- [Changelog](CHANGELOG.md).

## License

[MIT](LICENSE). The test vectors in `crates/proton/tests/fixtures/` come from Proton's
repositories and keep their own MIT licenses. Proton and Proton Drive are trademarks of
Proton AG; this project is not affiliated with Proton.
