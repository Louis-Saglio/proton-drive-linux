# `pdrive` Developer Guide

For anyone who maintains pdrive (human or agent). The decisions, their reasons and the details of
the algorithms are in [`ARCHITECTURE.md`](../ARCHITECTURE.md), the reference; the Proton protocol
and the lessons from other clients are in [`RESEARCH.md`](../RESEARCH.md) and
[`research/`](research/). This guide says where things are and how to change them without
breaking anything. Back to the [README](../README.md).

## Repository map

| Path | Role |
| --- | --- |
| `crates/engine/` (`pdrive-engine`) | The domain, pure: reconciliation of the three states (synced, local, remote), conflicts, decisions on remote events, guards, aggregation of the displayed state. No I/O, no production dependency. |
| `crates/proton/` (`pdrive-proton`) | The only crate that talks to Proton: HTTP (route allowlist, rate limiting, retries), session, crypto (the only module that imports `proton_rpgp`/`proton_srp`), account and SRP login, Drive (nodes, upload, download, events), "sandbox" guard. |
| `crates/fake-proton/` | In-memory fake Proton server (HTTP on the loopback interface) and account factory, for tests only. Stricter than the real server; every discrepancy found against the real one becomes a rule there. |
| `crates/pdrive/` | The binary: CLI (`lib.rs`, `cli.rs`, `login.rs`), daemon (`daemon/`), SQLite state database (`state.rs`), local disk (`local/`: scan, inotify, atomic writes, XDG trash), orchestrator (`sync/`), `LocalFs`/`RemoteDrive` ports and their in-memory doubles, IPC (`ipc.rs`), Secret Service (`secret_store.rs`), `status --follow` (`follow.rs`). |
| `packaging/pdrive.service` | The systemd user unit. |
| `packaging/omarchy-plugin/` | The Omarchy bar plugin (QML) and its test bench. |
| `docs/` | [User guide](USER_GUIDE.md), [first run](first-run.md), this guide, research notes. |
| `todo/`, `done/` | Tickets to do and done; each finished ticket ends with its implementation notes. |
| `refs/` | Third-party clones (official SDKs and clients…) read-only: untrusted code, to be read, never run or compiled. |

Dependencies between crates: `pdrive → pdrive-engine, pdrive-proton`; `fake-proton` is only a
test dependency. Each external dependency is justified by a comment in the `Cargo.toml` that
introduces it (table in ARCHITECTURE § 2).

## Building and testing

```sh
cargo build --release      # target/release/pdrive
./gate.sh                  # formatting, conformity, clippy -D warnings, build, all the tests
```

`./gate.sh` must be green before any commit; you never weaken a test, a lint rule or a counter to
get there. The workspace lints (`Cargo.toml`) forbid `unsafe`, `unwrap`, `expect`, `panic` and
indexing in production; `clippy.toml` allows them in tests. `./conformity.sh` (run by the gate)
counts, in production code, the `Result<…, String>`, the `unwrap`/`expect` without
`#[expect(…, reason = …)]` and the public functions that take a `bool`: all must stay at zero. The
code follows the [`rust-developer` skill](https://github.com/Louis-Saglio/rust-developer-skill):
one dedicated error per fallible function, defined just above it, with only the exceptions in
ARCHITECTURE § 16.

Nothing in the gate touches the network, the real keyring or the home folder: temporary folders,
fake server, in-memory stores. Some tests launch programs from the machine:

- `crates/pdrive/tests/login.rs` and `first_run.rs`: `dbus-daemon`, `gnome-keyring-daemon`,
  `busctl` and `secret-tool`, for a private keyring on a private bus (`tests/common/mod.rs`);
- `crates/pdrive/tests/omarchy_plugin.rs`: `qs` and `/usr/share/omarchy/shell`, shipped by
  Omarchy, for its last two tests. They are ignored by default; `./gate.sh` runs them where
  Omarchy is installed and says that it skips them elsewhere.

The binary accepts no server other than Proton except on `127.0.0.1` (`PDRIVE_API_URL`), and
then opens the keyring only on the private bus that the test has named.

`crates/pdrive/tests/first_run.rs` walks through steps 1 to 5 of [`first-run.md`](first-run.md)
against the fake server, and checks that **every `pdrive` command cited** in `README.md`,
`CHANGELOG.md` and `docs/*.md` has been run (with the same options). A command added to a
document without being added to the test makes the gate fail.

## Tests on a real account

Outside the gate, by hand, never in parallel, **only once per ticket**, following the rules of
ARCHITECTURE § 14: an imported session, writes limited to `proton-drive-linux-tests/`, a few
small files, an indicative budget of 200 requests, a stop at the first 429, 9001, 2028 or
unexpected response and no retry the same day. Never a load test against Proton: a client that
hammers the service gets its account rate-limited or blocked.

```sh
cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
    test -p pdrive --test live_daemon -- --ignored --test-threads=1 --nocapture
```

| Test | What it tries |
| --- | --- |
| `pdrive-proton` `live_whoami`, `live_keys`, `live_read` | Session, keys, reading the root (names and metadata only). |
| `pdrive-proton` `live_metadata` | Folders: creation, renaming, moving, trash, restoration. |
| `pdrive-proton` `live_transfer` | Upload and download (~50 MiB in each direction). |
| `pdrive` `live_cli` | The binary's `mkdir`, `put`, `get`, `ls`, `rm` tools. |
| `pdrive` `live_sync` | `pdrive sync --once`, full scenario (~4 min). |
| `pdrive` `live_exclude` | Selective sync. |
| `pdrive` `live_daemon` | The daemon at production delays (~4 min, < 200 requests). |

Each one works in a timestamped folder of `proton-drive-linux-tests/` and puts it back in the
trash; it prints only counts, types and response shapes, never a token or a file name of
the account.
To look at the test folder with the imported session:
`pdrive ls --long --session-file <file> /proton-drive-linux-tests`. Results are recorded in
the ticket, in ARCHITECTURE § 14 and in the appendix of [`first-run.md`](first-run.md).

## Deploying

From a clone: `cargo install --path crates/pdrive --locked`, the `packaging/pdrive.service`
unit in `~/.config/systemd/user/`, the linked plugin in `~/.config/omarchy/plugins/` (procedure in
the [user guide](USER_GUIDE.md#installation) and in `packaging/omarchy-plugin/README.md`). No
package for now.

The unit: `Type=notify` (`READY=1` when the database is open), `Restart=on-failure` except on
code 2 (not configured, invalid command line), `TimeoutStopSec=30` (10 s of grace after
`SIGTERM`, then stop wherever it is: recovery restarts from the intent journal),
`WantedBy=default.target`.

Environment variables read by the binary:

| Variable | Usage |
| --- | --- |
| `XDG_STATE_HOME` | State database and session lock (`$XDG_STATE_HOME/pdrive/`, otherwise `~/.local/state/pdrive/`). |
| `XDG_DATA_HOME` | The desktop trash (`$XDG_DATA_HOME/Trash`, otherwise `~/.local/share/Trash`). |
| `XDG_RUNTIME_DIR` | The daemon socket (`$XDG_RUNTIME_DIR/pdrive/control.sock`). |
| `NOTIFY_SOCKET` | Provided by systemd (`Type=notify`). |
| `PDRIVE_SESSION_FILE` | Imported session (rclone format) instead of the keyring: live tests; writes confined to the test folder. |
| `PDRIVE_API_URL` | Tests: the fake server, accepted only on `http://127.0.0.1:<port>/`. |
| `PDRIVE_DAEMON_TIMINGS` | Tests: shortened daemon delays, only with `PDRIVE_API_URL`. |
| `PDRIVE_SYSTEMCTL` | Tests: replaces `systemctl` for `start`/`stop`, only with `PDRIVE_API_URL`. |
| `PDRIVE_TEST_KEYRING_BUS` | Tests: the private bus on which the keyring is allowed against the fake server. |

## Changing the code without breaking anything

- **Conventions**: those of `CLAUDE.md` and of the `rust-developer` skill (one dedicated error per
  fallible function, defined just above it; no panic in production; wrapper types; `enum` rather
  than booleans or strings; I/O at the boundaries). Comments: the why. Everything
  is in English; the CLI's output is Dropbox-style.
- **Invariants that are not visible in the code**: nothing is ever deleted outside
  `.pdrive/tmp/`, except the daemon socket (checked on the sources by `tests/no_deletion.rs`); every local write is
  atomic; every deletion goes to a trash; an intent is journaled before each
  effect and the daemon can be killed anywhere; the daemon's control thread is the only writer
  of the database; no secret in an output, a log or an error; no load test
  against Proton and no parallel transfer to Proton.
- **One more Proton route**: the allowlist in `crates/proton/src/api.rs`, the fake server,
  and the research note that justifies it.
- **A sync decision**: in `pdrive-engine` (pure), with a scenario and the property tests
  (`crates/engine/tests/properties.rs`); the orchestrator (`crates/pdrive/src/sync/`)
  only executes the plan.
- **A CLI command or output**: `Command` in `crates/pdrive/src/lib.rs`, its end-to-end test, the
  [user guide](USER_GUIDE.md) and, if it is cited there, `tests/first_run.rs`.
- **An architecture decision**: `ARCHITECTURE.md` in the same commit; a change visible to the
  user: [`CHANGELOG.md`](../CHANGELOG.md).
- **A ticket**: read from `todo/`, closed by a `## Implementation notes` section, moved to
  `done/` with `git mv`, one commit `NNN: …`.
