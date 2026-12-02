# 12 — The community client "Proton Drive for Linux" (narrrl, binary `pdfs`)

- **Subject**: (1) does this client already meet Louis's need, and if not, what are the gaps? (2) what do its sync engine and its record of real bugs teach us?
- **Date**: 2026-11-27 (writing finished during the night of 27 to 28 Nov).
- **Commit studied**: `refs/narrrl-proton-drive-linux` 9b541899 (`9b541899eff303029acf423d061cc2cf222ae1a1`, read in `.git/packed-refs` and `.git/shallow`), branch `main` of 2026-11-27. This is version 3.10.0 (2026-11-22) **plus** a substantial `[Unreleased]` section (`docs/CHANGELOG.md` L12–97).
- **Method**: read-only; nothing was executed, no network calls. The documentation (`README.md`, `docs/*.md` apart from the register and the release log) was read in full. `docs/BUGS.md` (10,461 lines, 302 entries) was read in full, in five slices given to parallel readers, then cross-checked by polling about a dozen entries. The code was checked by two dedicated readers and by targeted reads of my own (`attach.rs`, `planner.rs`, `mirror/local.rs`, `mirror/apply.rs`, `syncroot.rs`, systemd unit, PKGBUILD, `Cargo.toml`).
- **Conventions**: paths are relative to `refs/narrrl-proton-drive-linux/`. A bare `Lnnn` refers to `docs/BUGS.md`.
  - **[code]**: read in the source code.
  - **[doc]**: asserted by the project documentation, not verified in the code.
  - **[register]**: asserted by `docs/BUGS.md`, which is declarative (the author describes his own bugs and fixes).
  - **[assumed]**: my own inference.

<!--S0-->

## 1. Product model

### 1.1 Three kinds of location, only one of which matches the need

The code distinguishes three kinds of local location: `MyFiles`, `Device` and `Attached` [code, `crates/pdfs-core/src/mounts.rs:77-88`].

| Location | Command | Drive side | Disk side | Since |
|---|---|---|---|---|
| **My files** | automatic | all of "My files" | **on-demand FUSE mount** on `~/ProtonDrive` (default): files are downloaded in blocks when opened, 5 GiB LRU cache, "Available offline" pinning [doc, `README.md` L34–38, `docs/FILES.md` L17–53; code, `crates/pdfs-core/src/config.rs:746-763`] | 1.0.0 |
| **Device folder** | `pdfs sync add PATH` | a folder of the same name under **Computers / this device** (not in My files) [code, `crates/pdfs-fuse/src/devices.rs:592-679`; doc, `docs/SYNCED_FOLDERS.md` L19–25] | ordinary folder (`mirror` mode) or FUSE session (`ondemand` mode) | already there in 1.0.0 [registre, B19, L9165–9186] |
| **Attached folder** | `pdfs sync attach PATH --to FOLDER` | an **existing subfolder of My files** | **ordinary folder, bidirectional mirror**, never "online only" [code, `crates/pdfs-fuse/src/attach.rs:1-4`, `53-149`; `devices.rs:876-880`] | 3.8.0, 2026-11-14 [doc, `docs/CHANGELOG.md` L209–258] |

Answers to the questions asked:

- **Is My files exposed only through FUSE?** The *root* of My files, yes: it exists locally only as an on-demand FUSE mount (with offline pinning). However, a **subfolder** of My files can be attached to an ordinary local folder and synced in both directions (`sync attach`).
- **The root of My files cannot be attached**: "choose an owned folder below My files, not its root or a shared folder" [code, verified by me, `crates/pdfs-fuse/src/attach.rs:105-109`]. Files placed at the root of My files (Louis has five) therefore cannot be mirrored.
- **Do "synced folders" live only under Computers?** Those created by `sync add`, yes (a file in such a folder is "a separate node under Computers", distinct from My files [registre, L1204–1206]). Those created by `sync attach` live in My files, are listed separately, are not part of the device profile and refuse `--delete-remote` [doc, `docs/SYNCED_FOLDERS.md` L205–228; code, `devices.rs:788-792`].
- **Constraints of `sync attach`** [code, verified by me, `attach.rs:53-149`]: the daemon must be running with the primary mount (`self.session.primary`, L60–62); the remote folder must already exist and is resolved in the mount's tree (L95–103); ancestry is verified on the server side (L16–51); two attached roots cannot overlap (L110–128); the first pass starts from an empty database, so nothing is read as a deletion (L141–144). On the local side, the following are refused: `/`, `$HOME` itself and its parents, the mount point and everything it contains, the state/cache/config directories, a root that is already synced or nested [code, `crates/pdfs-core/src/syncroot.rs:82-121`, tests L151–181].
- **Practical consequence for `~/ProtonDrive`**: by default this path *is* the FUSE mount, and a synced folder cannot be located there (`syncroot.rs:165-166`). To get "an ordinary `~/ProtonDrive` folder", you would have to move the mount elsewhere (`mountpoint` in `config.json`, which must remain an empty folder [doc, `docs/CONFIGURATION.md` L83]) and then attach `~/ProtonDrive` to *one* subfolder of My files — or one attachment per top-level folder.
- Attaching is only done from the command line for now [doc, `docs/CHANGELOG.md` L258], and the feature is thirteen days old at the commit studied.

### 1.2 File access when the daemon is stopped

- **My files mount**: unmounted; `~/ProtonDrive` becomes an empty folder again and the files are inaccessible [doc, `docs/FAQ.md` L30–33; code, `crates/pdfs-fuse/src/mount.rs:400-410`]. A file saved there during the stop stays local and then prevents mounting (non-empty folder refused) [doc, `docs/TROUBLESHOOTING.md` L144–156; code, `mount.rs:214-235`; registre B277].
- **Mirror folders** (`add` in `mirror` mode, or `attach`): these are ordinary directories without a FUSE session [doc, `docs/ARCHITECTURE.md` L123–124; code, `attach.rs:3`], so they are readable and modifiable at any time. Changes made during the stop are picked up at startup by a full walk of the disk ("Restart" doubt of the root reducer [doc, `docs/SYNC_ENGINE.md` L226]).
- If the daemon freezes, every program touching the FUSE mount freezes too, including `ls` and the shell prompt [doc, `docs/TROUBLESHOOTING.md` L131–133]. This risk does not exist for a mirror folder.

### 1.3 Runtime dependencies

- **FUSE is mandatory, even to use only mirrors.** `pdfs daemon` always prepares the mount point and then calls `pdfs_fuse::mount` [code, `crates/pdfs-daemon/src/lib.rs:211-266`]; the sync engine is a service started *inside* the mount [code, `crates/pdfs-fuse/src/mount.rs:620-624`]; if the FUSE session fails, everything is abandoned (`mount.rs:683-689`); no "no mount" option exists in `AppConfig` [code, `crates/pdfs-core/src/config.rs:175-299`]. `crates/pdfs-vfs/src/headless.rs` is a test adapter, not a production mode [code, `headless.rs:1-13`].
- **AUR package**: `depends=('fuse3' 'polkit' 'gtk4' 'libadwaita' 'webkitgtk-6.0' 'dbus' …)`, `gnome-keyring`/`kwallet` in `optdepends`; the four binaries (`pdfs`, `pdfs-app`, `pdfs-tray`, `pdfs-prompt`) are always built [code, `packaging/aur/proton-drive-for-linux/PKGBUILD` L11–21, L45–49]. GTK, libadwaita, WebKitGTK and `ksni` are dependencies only of the `pdfs-gui` crate [code, `crates/pdfs-gui/Cargo.toml:36-41`], but no cargo feature or split package makes it possible to install the CLI and the daemon alone.
- **Secret Service mandatory**, with no file fallback: if the keyring is absent or locked, `load()` fails and the daemon waits [code, `crates/pdfs-core/src/auth.rs:451-457`; `crates/pdfs-daemon/src/lib.rs:34-82`; doc, `docs/INSTALL.md` L331–332].
- **Side activity**: the daemon also indexes `$HOME` (up to 400,000 entries) for its search launcher [code, `crates/pdfs-core/src/localindex.rs:1-13`, `45`; `mount.rs:635-643`] and starts 16 upload queue threads and 11 FUSE threads [code, `crates/pdfs-fuse/src/lib.rs:244`, `workers.rs:39`].

### 1.4 Use without a graphical interface

- Possible: `pdfs login` (password typed at the terminal, TOTP code if the account has one, mailbox password for two-password mode with three attempts), then `systemctl --user enable --now proton-drive.service` [code, `crates/pdfs-cli/src/account.rs:14-65`; `crates/pdfs-core/src/auth.rs:305-317`; doc, `README.md` L106–113]. `pdfs login` does not enable the unit itself (`account.rs:53-60`).
- CAPTCHA: the CLI prints the address `https://verify.proton.me/…`, waits for Enter, then replays the login with the challenge token [code, `account.rs:29-41`, `auth.rs:242-271`]. Never validated against a real challenge [registre, L101, B8 and B195].
- FIDO2 security key alone: not handled, error `SecurityKeyOnly` [code, `crates/pdfs-core/src/error.rs:45-50`].
- There is no `pdfs start` / `pdfs stop`: everything goes through `systemctl --user` [code, `crates/pdfs-core/src/service.rs:15`, `71-132`].

### 1.5 Scriptable status, `filestatus`, selective sync

- **`pdfs --json status`** returns `{logged_in, username, user_id, scopes, keys, mount}`; `mount` is `null` if the daemon does not respond, otherwise: `username`, `mountpoint`, `pinned`, `used`, `budget`, `pins[]`, `online`, `pending_uploads`, `pending_changes`, `parked_uploads`, `failing_ops`, `failing_error`, `staged_bytes`, `staged_oldest_secs`, `paused`, `paused_until`, `session_expired`, `tokens_unsaved`, `version` [code, `crates/pdfs-cli/src/status.rs:92-112`; `crates/pdfs-core/src/control.rs:2567-2636`]. **There is no aggregated status field**: the tray derives its eight phases itself [code, `crates/pdfs-gui/src/main.rs:39-54`]; a waybar module would have to redo that computation.
- **`pdfs --json sync list`** returns, per folder: `id`, `kind` (`device`|`attached`), `local_path`, `remote_uid`, `mode`, `pending_mode`, `state` (`idle`|`syncing`|`error`|`conflict`), `last_sync`, `progress {phase, done, total, current}`, `paused` [code, `control.rs:1229-1258`, `1296-1323`]. This is the useful information for a mirror, and it is not in `status`.
- **Pushed stream**: the `Subscribe` request on `control.sock` broadcasts `Status`, `Transfers`, `Changed{topics}` and a `Heartbeat` every 10 s, one JSON line per event [code, `control.rs:962-964`, `1027-1046`]. No CLI command exposes it (`pdfs status` has no follow option); you would have to talk to the socket directly.
- **Waybar module**: none is provided. There is an SNI icon (`pdfs-tray`, via `ksni`, started by XDG autostart) [code, `crates/pdfs-gui/src/main.rs:1-21`]. The integrations with file managers (emblems) have not been started [doc, `docs/ROADMAP.md` L57].
- **Equivalent of `filestatus <path>`: absent.** No per-path status request exists in the protocol [code, `control.rs:70-965`]. Partial substitutes: `pdfs sync ignore check PATH` (only says whether the path is excluded and by which pattern, computed on the client side [code, `crates/pdfs-cli/src/sync.rs:648-675`]), `pdfs sync queue`, `pdfs sync issues`, `pdfs conflicts`, and `pdfs --json ls` for paths in the FUSE mount.
- **Selective sync**: only gitignore-style **exclusion patterns**, either global (`ignore_patterns`) or per folder (`.pdfsignore`), with `pdfs sync ignore list|add|remove|reset|check` [doc, `docs/SYNCED_FOLDERS.md` L89–142; code, `crates/pdfs-core/src/syncignore.rs:8-68`]. "Ignoring is not deleting": a path that becomes ignored is no longer synced, its remote copy stays (and its local copy too) [code, `syncignore.rs:17-23`]. This is not the Dropbox `exclude` semantics (removing a folder from the disk while keeping it in the cloud).

## 2. Gaps against Louis's need

Legend: **Yes** = covered; **Partial** = covered with a reservation that matters to Louis; **No** = absent.

| Need (BRIEF.md) | Verdict | What `pdfs` does | Reference |
|---|---|---|---|
| Daemon started at login, systemd user unit | **Yes**, with a reservation | `proton-drive.service`: `Type=simple`, `NotifyAccess=main`, `Restart=always`, `WatchdogSec=120`, `MemoryHigh=2G`, `MemoryMax=6G`, `WantedBy=graphical-session.target`. Reservation [assumed]: on a Hyprland session that does not activate `graphical-session.target`, the unit does not start by itself | [code] `packaging/proton-drive.service` L5–48 |
| **One** ordinary local folder `~/ProtonDrive` ↔ "My files", in both directions | **Partial** | `sync attach` syncs an ordinary folder with a **subfolder** of My files, never with its root; by default `~/ProtonDrive` is the FUSE mount; thirteen-day-old feature, CLI only | [code] `attach.rs:105-109`, `syncroot.rs:82-121`; §1.1 |
| No on-demand files (no FUSE) | **No** (imposed) | the daemon always mounts My files through FUSE; the mirror engine only starts inside the mount; `fuse3` is a hard dependency | [code] `pdfs-daemon/src/lib.rs:211-266`, `pdfs-fuse/src/mount.rs:620-624` |
| Local changes detected live (inotify) | **Yes** | `notify` 8 crate (inotify), recursive, 2 s debounce, 30 s at most; a file still open for writing waits for its close | [code] `pdfs-sync/src/mirror/engine.rs:25-31`, `295-296`; [doc] `SYNCED_FOLDERS.md` L29–30 |
| Remote changes picked up quickly | **Partial** | in the published 3.10.0: polling every 120 s ("within about two minutes"); in the unpublished code: the event stream, read every 10 s, marks the folders to re-list and triggers a pass | [doc] `ARCHITECTURE.md` L318, L382, `COMPUTERS.md` L49, `SYNC_ENGINE.md` L181–182; [code] `pdfs-sync/src/lib.rs:39`, `engine.rs:31` |
| Recovery after network loss, sleep, reboot | **Partial** | designed for it (link state, backoff, full walk of the disk after a reboot), but real recent bugs: resume from sleep → four failed passes and first sync restarted from zero (B271); a folder of ~500,000 files never synced for a month (B294). Fixes not verified on a real account | [register] L1517–1544, L719–802 |
| Lossless conflicts, "(conflicted copy)" copy | **Yes** | the remote version keeps the name, the local version becomes `name (sync-conflict <host> <epoch>).ext` and is uploaded too; `pdfs conflicts` and `conflicts resolve --keep original\|copy\|both` (the loser goes to the trash) | [code] `pdfs-sync/src/naming.rs:11-24`, `planner.rs:663-664`; [doc] `SYNCED_FOLDERS.md` L175–195 |
| Deletions → Proton trash | **Yes** on the remote side, **reservation** on the local side | local deletion → moved to the trash on Drive; remote deletion → **permanent** deletion of the local copy (`remove_dir_all` for a folder), without going through a local trash. Recovery goes through the Drive trash | [doc] `ARCHITECTURE.md` L335–336; [code] `pdfs-sync/src/mirror/local.rs:143-163`; §3.7 |
| `status` (up to date / N files / offline / error) | **Partial** | `pdfs status` and `pdfs --json status` give raw counters but no aggregated status, and the state of the mirrors is in `sync list`, not in `status` | [code] `control.rs:2567-2636`, `1229-1258`; §1.5 |
| `filestatus <path>` | **No** | no per-path status request in the protocol | [code] `control.rs:70-965` |
| `exclude add\|remove\|list` | **Partial** | `pdfs sync ignore add\|remove\|list\|reset\|check`: gitignore patterns that *stop syncing* a path without removing anything from the disk or the cloud; this is not Dropbox's selective sync | [code] `syncignore.rs:17-23`; [doc] `SYNCED_FOLDERS.md` L134–139 |
| `start` / `stop` | **No** (equivalent) | `systemctl --user start\|stop proton-drive.service`; there is `pdfs sync pause [--for 1h]` / `resume` | [code] `service.rs:71-132`; [doc] `CLI.md` L120–121 |
| Account login from the CLI | **Yes** | `pdfs login`, `unlock`, `lock`, `logout` (revokes the session on the server side since B233) | [code] `account.rs:14-65`, `auth.rs:540-617` |
| Waybar module | **No** | no module; `pdfs --json status` + `pdfs --json sync list` to combine in a script, or reading the `Subscribe` stream on the socket. SNI icon `pdfs-tray` available (depends on GTK) | [code] `control.rs:962-964`; `pdfs-gui/src/main.rs:1-21` |
| Nautilus emblems (optional) | **No** | "File-manager integration : Not started" | [doc] `ROADMAP.md` L57 |
| Large files (several GB) | **Partial** | streamed upload from the open descriptor (no whole file in RAM), but **no resumption of a partial upload**: an exceeded deadline resends the file from the first byte (B231); the conflicted copy is a *copy* followed by a deletion, hence double disk space | [code] `mirror/apply.rs:426-446`, `mirror/local.rs:680-709`; [register] L2612–2631 |
| Large volumes (tens of thousands of files) | **Partial** | in 3.10.0, each pass walks both trees in full; the incremental engine (resumed walk, "dirty" folders) is in the unpublished code and "not yet checked on the reporter's folders". First upload of a mirror: "about one small file every four seconds" on a real account | [register] L759–762, L801–802; [doc] `TESTING.md` L310–311, `SYNC_ENGINE.md` L6–18 |
| Two-factor authentication (TOTP) | **Yes** | code requested only if the account requires it | [code] `account.rs:14-65` |
| Two-password account | **Yes** | `pdfs unlock`; by default the passphrases live only in the kernel keyring until the end of the session, `--remember` puts them in the keyring | [code] `auth.rs:12-21`, `363-383`, `kernelkey.rs:35-37` |
| Session and keys in the keyring, nothing in clear text | **Yes** for secrets, **No** for metadata | session in Secret Service only, no file fallback; but `cache.db` contains the names and tree of the **whole Drive** in clear text, and the content cache is in clear text | [code] `auth.rs:59-94`, `451-457`; [doc] `ARCHITECTURE.md` L534–570; §6 |
| Encryption compatible with the official clients | **Yes** [doc] | delegated to `proton-drive-rs` / `proton-sdk` 0.12.6, a Rust port of the official C# SDK, OpenPGP through rPGP. Not verified by me | [doc] `SECURITY_MODEL.md` L19–23; [code] `Cargo.toml` L18–19 |
| Correct identification headers, rate limits | **Yes**, with a history | `x-pm-appversion: external-drive-linux@3.10.0-stable`, `User-Agent: proton-drive-linux/3.10.0`; SDK retries on 408/429/502/503/504 with capped `Retry-After`. History: loop of 17,000 attempts per day (B263), 2028 blocks (B209) | [code] `config.rs:13-22`; [register] L1754–1764, L3172–3197 |

Overall reading: the client covers the core of the need (two-way mirror of an ordinary folder, lossless conflicts, remote trash, CLI, keyring, 2FA), but in a form different from the one requested: My files remains first of all a FUSE mount, the mirror to My files is a recent addition limited to subfolders, and the status tooling (aggregated `status`, `filestatus`, waybar, Dropbox-style exclusion) does not exist.

<!--S3-->

## 4. Bug registry: what actually broke, and what to learn from it

Everything below is **[register]**: it is `docs/BUGS.md` speaking, not the code. Abbreviated statuses:
**C** = fixed and verified ("Fixed"); **CNV** = fixed, not verified on a real account ("Fixed
(unverified)"); **P** = partially fixed; **O** = open; **NC** = deliberately not fixed. The line
number is that of the start of the entry. The registry's "Where" fields often cite old paths
(`crates/pdfs-fuse/src/sync*.rs`, `pdfs-core/src/db`): that code now lives in `crates/pdfs-sync` and
`crates/pdfs-store`.

### 4.0 Overview

- **302 entries** (B1 to B304, with B76 and B77 never assigned) plus four findings on the test bench
  (T1–T4): 9 open, 18 partially fixed, **193 "fixed, not verified on a real account"**, 77 fixed and
  verified, 5 closed or rejected (index, L67–395).
- **Chronology**: B1 found on 2026-07-19, three days before 1.0.0; "multi-agent audit" of 21 and 22
  July (B18 to B67, labelled CRIT/HIGH/MED); simulation burst of 3 and 4 October (about 80 entries,
  B113 to B193) just before 3.0.0 on 5 October; "architecture audit" of 16 October (`FINDINGS.md`, 39
  entries B211–B249, including **five mirror engine data losses found by re-reading and not by the
  tests**); user reports in October and November (issues #40, #46, #53, #78); B304 dated 2026-11-27,
  the day of the commit studied.
- **How bugs are found**: seeded simulation against a fake Drive; code re-reads and audits; live
  tests on a real account with journal checking (`--journal-check`); user reports. Several
  first-wave remedies were themselves destructive and were redone the next day (B19, L9172–9175;
  B33, L8848–8852), and several fixes created regressions (B153 → B154, B141 → B158, B104 → B106,
  B105 → B133, B186 → B188).
- **Distribution**: the vast majority of entries concern the write queue of the FUSE mount (the
  B98–B207 range almost entirely). The mirror engine, the one that interests us, accounts for fewer
  entries but the most serious ones.

### 4.1 Data losses and wrongful deletions

**Absence mistaken for a deletion** (the most dangerous class):

- **B55** (C; L8137) — an incomplete local scan (error from `read_dir`, from `stat`, non-UTF-8 name)
  omitted paths; reconciliation read them as locally deleted and **moved them to the trash on
  Drive**. Fix: any scan error becomes fatal to the pass. *Lesson: scan completeness is an input of
  the planner.*
- **B196** (CNV; L3550) — fallout from B55: a single unreadable subfolder (cache created by Docker
  as root) made every pass fail. Fix: the path is set aside ("unscanned"), excluded from
  classification, guards and deletions; only an unreadable root remains fatal. *Lesson: three
  answers per path — present, proven absent, unknown; "unknown" freezes its subtree without blocking
  the rest.*
- **B212** (CNV; L3088) — the SDK **omits the nodes it cannot decrypt** (seen on real accounts,
  B112); absence was read as "deleted on Drive" and the local copy was deleted (`remove_dir_all` for
  a folder). Fix: a listing that returns fewer nodes than announced marks the folder "short",
  `RemoteGaps::hides` removes from the pass any path a gap can explain, and `guard_remote_wipe` is
  added. *Test to write: fake server with undecryptable nodes.*
- **B271** (CNV; L1517) — a single failed listing (`RequestTimeout 408` after waking from sleep)
  killed the whole traversal; nothing was applied, and a first sync of ~19,900 items started over
  from zero. Fix: the folder becomes a gap; "The planner deletes nothing under a gap" (L1538–1542).
- **B217** (CNV; L2965) and **B221** (CNV; L2869) — same pattern elsewhere: a scan stopped at its
  ceiling pruned everything it had not reached; a folder was marked "listed" before its children
  were written, so that a crash left a "complete and empty" folder. **B1** (C; L10320) and **B4** (C;
  L10166): a cache wrongly asserting "listed, child absent" survives a restart.

**Guards against mass deletion**:

- **B54** (C; L8175) — the total-wipe guard only triggered from two paths in the database; an empty
  directory in place of a mount point raises no error. Fix: any non-empty database.
- **B270** (**P**; 2026-10-31; L1548) — **a single surviving file lifted the guard**: half-mounted
  disk, restored backup, script that empties and rewrites a file; everything else went to the trash,
  and the other computer deleted its copies. Fix: also refuse when nine tenths of the paths of a
  folder of at least 20 are missing. Still open: a loss under nine tenths still goes through, and no
  choice is offered (L1570–1572).
- **B255** (C, verified live on 2026-10-27; L2003) — the guard blocked every pass with no way out.
  Fix: `pdfs sync reset ID` erases the database and re-merges as at the first sync, deleting
  nothing. *Lesson: every safety stop must have a non-destructive way out.*
- **B19** (C; L9165) — on a mode change, the cleanup done *by the client itself* was read as a user
  deletion and "could trash the entire remote folder" (L9172–9175). **B198** (CNV; L3495): switching
  a folder to "online only" deleted from disk files that had never been uploaded (ignored `.git/`,
  symbolic links, unreadable folders, open files), because eviction relied on the `idle` state.
  **B197** (CNV; L3526): **adding an exclusion pattern moved the remote copy to the trash** ("in the
  database, absent from the traversal" read as a deletion, whereas the traversal skips ignored
  paths). **B38** (L8756): a panicked task was not counted as an error, the pass was recorded as
  successful, which allowed the destructive switch. *Lessons: "up to date" does not prove
  "everything is on Drive"; the same exclusion filter must apply to the database, the scan and the
  remote; changing an exclusion must never produce a deletion (property to test); any deletion done
  by the client must be made impossible to interpret as a user deletion before it is executed.*

**Folder deletions**:

- **B211** (CNV; L3117) — a subfolder deleted on Drive was removed locally by `remove_dir_all`,
  taking with it new files, unuploaded edits, open files and ignored content. Fix:
  `mirror_subtree_unsynced`; a folder that contains anything at all that Drive does not have stays
  in place.
- **B214** (CNV; L3043) — a folder deleted here while another device adds a file to it: the pass
  downloads the file, then moves the remote folder to the trash *along with it*. Fix:
  `remote_subtree_changed`; only unchanged files go, one by one.
- **B18** (C; L9188) — "Proton's recursive trash operation could erase unseen children": trashing a
  folder takes its whole subtree with it, including what the client has never seen.

**Stale plan at the moment of acting** (a pass lasts minutes):

- **B39** (C, verified live on 2026-08-16; L8706) — a download planned on an old scan replaced, via
  `rename`, a local modification that had arrived in the meantime. Fix: `keep_racing_local_edit`
  right before the `rename`, conflicted copy in case of mismatch. The deterministic "pause during
  download" test does not exist (L8749–8752).
- **B213** (CNV; L3067) — same defect for deletions: file deleted elsewhere and edited here during
  the pass, edit lost with no copy. Fix: `changed_since_scan` before deleting.
- **B249** (CNV; L2163) — an upload launched from a plan several minutes old became the current
  revision on top of the one that another computer had just saved, with no conflicted copy. Fix: the
  database records the revision identifier (schema 44) and `upload_revision` re-reads the node before
  uploading. Acknowledged residual window: a revision committed between this check and the SDK draft
  is not detected (L2178–2183).
- **B40** (C, verified live; L8652) — the upload read a file being written (a "torn" revision), then
  the database took a later `stat` and declared as synced bytes that had never been uploaded. Fix:
  the local signature is taken on the descriptor that was read. The torn revision still lands on
  Drive before being replaced at the next pass.
- **B49** (C; L8334) — preserving the conflicted copy must be a blocking precondition of the
  replacement (names created with `O_EXCL`). **B42** (CNV; L8584) — a failed local deletion still
  removed the database row: the surviving file became "new" again and came back to life; conversely,
  `ENOENT` was retried endlessly. **B108** (CNV; L5889) — a file that disappeared between the scan
  and the action put the whole folder in error.
- **B25** (C, verified live; L9028) — two modifications in the same second and of the same size
  passed for identical: silent overwrite. Fix: local mtime to the nanosecond, remote revision
  identifier.

**Local durability and error paths**:

- **B229** (CNV; L2663) — power cut after `close()`: with `synchronous=NORMAL` in WAL, the queue row
  was lost and then the blob deleted as an orphan. Fix: `synchronous=FULL` for the commits that
  accept a change.
- **B216** (CNV; L2992) — a damaged database was recreated empty ("no user data is stored here")
  whereas it contained the upload queue and the mirror databases.
- **B50–B53, B23, B20** (C, audit of 2026-07-22; L8301, L8271, L8240, L8213, L9094, L9151) —
  replacement of an operation outside a transaction, publication without `fsync`, source deleted
  before the copy was durable, startup cleanup deleting writes that had no sidecar. **B33** (C;
  L8842): a first remedy deleted an operation after five failures or on 402/403/413 — "Never delete
  an accepted write on a retry path".
- **B71** (P; L7637) — a background sweep moved to the trash conflicted copies judged identical based
  on a stale snapshot. Fix: `off`/`report`/`enforce` modes, `report` by default, full revalidation
  right before the destructive act.
- **B215** (CNV; L3018) — **a remote name containing `/` or `..` became a path outside the synced
  folder** (creation, replacement or deletion outside the root); Drive only checks names at creation
  or renaming, "and only for length" (L3025–3026). Fix: `remote_name_is_safe`.
- **B234** (CNV; L2532) — `pdfs sync add ~` or `/` were accepted (upload of `~/.ssh`, of the
  decrypted cache, of `cache.db`). **B88** (P; L6581) — `pdfs rm` on the root of a synced folder
  would have moved all of it to the trash.
- **B302** (CNV, 2026-11-27, found by re-reading; L467) — a stop during a replacing rename leaves the
  original in the trash and the new content under its temporary name. **B128, B162** (C; L5270,
  L4405), **B193** (CNV; L3647), **B176** (CNV; L4029), **B101** (CNV; L6070) — real losses in the
  FUSE queue through heuristic adoption of a "twin" or through a race at the landing of a creation
  (see 4.4).
- **B66** (CNV; L7924) — unuploaded writes exist only on one machine: logind shutdown inhibitor as
  long as the queue is non-empty, `pdfs sync flush`, warning on logout.
- **B2** (P; L10227) — a 1.77 GB `.mkv` found in the trash, origin never attributed: the only
  deletion path without a journal. *Lesson: every destructive action writes an audit line with its
  cause.*

### 4.2 False conflicts, duplicates and silent divergences

- **B69** (C, validated on a real account on 2026-07-26; L7849) — **about 156 `(sync-conflict)` copies, 151 of them byte-for-byte identical to their original**, in about forty seconds. Two causes: the server dates the sealed revision with its commit time, a few seconds away from the local mtime; and a first sync with no database classed every file present on both sides as a conflict. Fix: identity becomes the revision identifier; the SDK exposes `active_revision_id` and `content_sha1` (SHA-1 of the plaintext, taken from the decrypted extended attribute); `FilePlan::AdoptBaseline`.
- **B16** (C; L9231) — "mtime is not a revision identity": the `(mtime, size)` database drifts when the server re-timestamps the same revision (1784897777 versus 1784897780, with no other device).
- **B113** (C, verified on a real account on 2026-10-02; L5752) — 45 files out of 48 turned into conflicted copies next to a 0-byte original: **a node's mtime is that of the link, which the server advances on a move or a rename** (measured: 1790962386 → 1790962408).
- **B248** (CNV; L2191) — when joining an already populated folder, a file with the same name and same size but different content was marked "in sync". Fix: adopt only if Drive's SHA-1 equals the local hash; with no remote digest, treat it as a conflict.
- **B298** (CNV, 2026-11-26; L589) — an edit whose upload response was lost became a conflicted copy of itself, followed by a re-download of the same bytes. Fix: when both sides have changed, with equal sizes and a remote digest, compare the hashes before concluding.
- **B254** (CNV; L2040) — after an upload, the node is not yet listed; the baseline therefore has no revision identifier, and a row without an identifier never counted as "moved": a remote revision made in the same second never arrived. **B250** (CNV; L2139) — after a download, the database recorded a re-read of the node; a revision committed during the transfer passed as synced. *Common lesson: the database records exactly what was transferred, never a re-read; "no identifier" means "to be checked".*
- **B251** (CNV; L2116) — two computers produced the same conflicted-copy name (only the time appeared in it): the hostname was added. **B273** (O; L1478): two machines with the same hostname (`archlinux` by default) are still confused.
- **B70** (C, validated on a real account; L7759) — browser downloads: the complete file banished to `(sync-conflict)` and the partial one under the canonical name (30 MB versus 3.77 GB). **B98** (CNV; L6192) — a growing `.crdownload`: upload cancelled via `ErrorKind::Interrupted`, which all read loops retry, hence a thread at 100% CPU. **B95** (CNV; L6281) — real `index.tmp` files treated as temporary and parked forever. *Lesson: upload only a stable file; a "temporary file" heuristic must never permanently exclude a real file.*
- **B36** (NC; L8787) — NFC and NFD remain two distinct names, on purpose: "a collision in the sync engine is a deletion or an overwrite, not a warning" (L8800–8805). The same applies to case.
- **B275** (**O**; L1423) — on a slow link, the last write of a file lands only in a conflicted copy; cause "Not known". **B304** (CNV, 2026-11-27; L410) — same family, found in continuous integration on the day of the commit. **B15** (O; L9253) — two folders exist under two identifiers, cause not attributed. **B99** (CNV; L6156) — conflicted copies reported again at every startup.

### 4.3 API and SDK behaviors to know before writing a line

- **The listing is not consistent right after a write.** "Drive can answer the create before its listing returns the new node" (B118, CNV; L5605): re-read after 250 ms, then 1 s. Drive can also list the node before its revision is committed, "as a file with no active revision", of size 0 (B163, C; L4384–4385; cause "inferred, not observed", L4390). A child that was just moved to the trash can still be listed (B48, CNV; L8370–8374): tombstones by identifier. An upload returns only the node identifier, not that of its revision (B294, L795–797). **B166, B164, B132** (C; L4280, L4345, L5132): a remote listing must be merged with the pending operations, sampled before and after.
- **Rename and move require the current state of the name.** After a move, an immediate rename fails with `InvalidRequirements` (HTTP 422, "out of date") (B46; L8428–8435); the SDK's entity cache is not updated by its own mutations and is purged only by the echo from the event feed, polled every 10 s: 13 `PUT 422` in 8.2 s (B121, B111; L5498–5503). Fix: a single `move-multiple` request carrying the target name, and the operation expressed as a final state re-read at each attempt.
- **No atomic replace.** `rename_node` onto an existing name is refused (`AlreadyExists`, 422) (B13; L9539–9551); replacing amounts to moving the target to the trash and then renaming (B124, B122, B302). *Lesson: translate an editor's save (temporary file + `rename`) into a new revision of the existing node.*
- **Trashing a folder is recursive** (B13, L9553–9572; B18).
- **The size in a light listing is the encrypted size.** Without unlocking the node's key, only `total_size_on_storage` is available: 6 bytes shown as 57, 4,097 shown as 4,150 (B115; L5698), a non-constant gap, +51 B on 16 bytes and +564 B on 39 MB (B14; L9503–9507). The real size costs one S2K unlock per file: a cold `ls -l` of 793 entries goes from ~4.5 s to 85.8 s (B14; L9382–9388); 74% of enumeration time goes to the SHA-256 of the S2K (B12; L9665–9678). Batches of at most 150 nodes (`MAX_BATCH_COUNT`, L9761).
- **Blocks are not always 4 MiB** (B85; L6758–6762), and **a short block read silently truncates the file** (B84, C, verified on a real account; L6876–6900). *Lesson: check the length and digest of every download before publishing it.*
- **The event feed replays, duplicates and reorders.** "The feed can also deliver an event twice, or replay one after a batch out of order" (B123; L5432–5433); "a `NodeUpdated` carries nothing that says what changed" (B92; L6387–6406); `ContinuityLost` and `ScopeAccessLost` force a full re-read; a burst of our own uploads produces one event per file naming the same folder (B74; L7468–7482). **B57** (P; L8102): the cursor advanced past events that had not been applied.
- **Drafts.** A draft left by an interrupted upload blocks its name (error 2500) after a reconnection, because the `ClientUID` has changed (B287, CNV; L1017–1019); delete nothing after an ambiguous seal, "because a seal lost in transit may have been applied" (L1022–1023). The API returns `ContentHash` as `null` for a draft (B286; L1040–1043).
- **Pagination and asynchronous responses.** The Rust SDK sent the pagination parameters in lowercase: trash frozen at 64 items; the trash `DELETE` answers `202 Accepted` (B293, C, verified on a real account on 2026-11-22; L818–832).
- **Clock.** A local clock that was ahead made Proton reject the upload of new files; fixed in SDK 0.12.1 [doc, `docs/CHANGELOG.md` L206–207].
- **Error codes encountered.** 9001: human verification (B8; L9911–9917). **2028: login block, with a misleading server text "version no longer supported"; worked again after a day without attempts** (B209; L3175–3186). 5003: application version refused [doc, `docs/TROUBLESHOOTING.md` L110]. 422 `Cannot create file at the root of a device`: a rule that the API "has started enforcing" (B78; L7247–7249). 408 on a listing after waking from sleep (B271). SDK retry policy: 4xx final except 404, 408 and 429; `Retry-After` capped at 120 s [doc, `docs/CHANGELOG.md` L1843–1849].
- **Keys.** Address key tokens encrypted for an *inactive* account key made My files unfindable on old accounts (B265, CNV, "Not reproduced"; L1694–1698). Parent key cache bug in SDK 0.7.1 (B112; L5791). After a password reset, the volume is locked and `v2/shares/my-files` still returns the old share (B210; L3156–3160).
- **Miscellaneous.** A `parent_uid` cycle makes a recursive query loop (B82; L7056–7066). The SDK bounds each request (30 s for the API, 300 s for a block) but not the whole operation: one read lasted 34 minutes (B107; L5910). Refresh tokens are single-use (B201, L3426; B12, L9774–9776).

<!--S4b-->

<!--S5-->

<!--S6-->

<!--S7-->

<!--S8-->

<!--S9-->
