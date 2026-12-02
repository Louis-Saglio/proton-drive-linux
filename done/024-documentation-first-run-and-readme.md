# 024 — Documentation: `docs/first-run.md` and `README.md`

Depends on: 020, 021, 023, 023a

## Objective

Let Louis do his first live test on his own connection tomorrow, starting with the risk-free
operations, and then install and use `pdrive` day to day.

## Work

1. `docs/first-run.md` (in French), completed from what the live test tickets
   (004, 009, 016, 023) have already recorded there:
   - prerequisites, build (`cargo build --release`), what goes where (`~/.local/state/pdrive`,
     keyring, `.pdrive/` in the folder);
   - step 1, risk-free: `pdrive login` (SRP + TOTP; what to do on a human verification request,
     on a 2028 block: wait 24 h without retrying), `pdrive whoami`, `pdrive ls /`;
   - step 2, reading: `pdrive get` of a file from the test folder;
   - step 3, test folder: `pdrive init --local ~/ProtonDriveTest --remote
     /proton-drive-linux-tests`, `pdrive sync --once`, guided scenario (create, edit, conflict,
     delete, find it in the Proton trash and in the Nautilus trash) and what to check in the web
     application (`a-verifier-par-louis/` files, SHA-256);
   - step 4, daemon: systemd unit, `pdrive status`, Omarchy bar plugin;
   - step 5 only afterwards: sync of all of "My files" to `~/ProtonDrive` (merge, nothing is
     deleted; what to look at), with the backup `~/Backups/proton-drive/` as a safety
     net;
   - how to stop, go back, report a problem (journal: `journalctl --user -u pdrive`),
     `pdrive reset`.
2. `README.md` (in French): what `pdrive` does and does not do, the "third-party application, not
   supported by Proton" notice, installation, configuration, commands, Omarchy bar plugin,
   security (what is stored where), known limits, links to `ARCHITECTURE.md`, `RESEARCH.md`.
3. Re-read `ARCHITECTURE.md` and bring it in line with what was actually built.

## Acceptance criteria

- Every command cited in the two documents exists and has been run at least once against the
  fake server (an end-to-end test goes through steps 1 to 4 with the fake server).
- `./gate.sh` green.

## Files concerned

`docs/first-run.md`, `README.md`, `ARCHITECTURE.md`, `crates/pdrive/tests/first_run.rs`.

## Inherited from ticket 020

- **First real login procedure** (Louis, in daytime; none of this was tried against the real
  server last night, the brief forbade it):
  1. daemon stopped (`pdrive stop`): `pdrive login` is refused while another process holds the
     session;
  2. `pdrive login` (or `pdrive login --username louis`): "third-party application" warning,
     then `Username:`, `Password:` (no echo), `Two-factor code:` (code from the TOTP application
     or recovery code), `Second password (mailbox password):` only if the account is in
     two-password mode. The keyring (gnome-keyring) may open its dialog if it is locked;
  3. if Proton asks for human verification: pdrive prints a `https://…proton.me/…` URL, open it
     in the browser, solve it, come back and press Enter; a single replay. A second refusal:
     do not retry in a loop, wait (same instruction as for 2028: 24 h);
  4. `Signed in as louis.` then `pdrive whoami` (must say "Keys unlocked" and the signing
     address) and `pdrive ls /`;
  5. check in account.proton.me → Security → sessions that a pdrive session has appeared (its
     name comes from `x-pm-appversion`: `external-drive-pdrive@0.1.0-alpha`);
  6. to end the test: `pdrive logout` revokes the session and erases it from the keyring.
- **What may differ from the fake server** (to be noted in `docs/first-run.md`): the `drive`
  scope is required after login (taken from the Windows client); if the real server does not
  grant it to an `external-drive-*` application, the message "no `drive` scope" appears — that is
  the check to relax, not the account to change. The exact status of a wrong password (422 +
  8002 assumed) and the name of the scope before the second factor are not in `refs/`. pdrive
  does not open an unauthenticated session (`POST auth/v4/sessions`) before `auth/v4/info`: if
  human verification comes back on every attempt, that is the lead (route to add to the
  allowlist).
- A keyring session is **not** confined to the test folder (`Sandbox::Unrestricted`): at step 3,
  it is the `--remote /proton-drive-linux-tests` of the command that limits the test to the test
  folder, no guard any more. The daemon takes the keyring session without `--session-file`.
- The session lock is `~/.local/state/pdrive/session.lock` (empty, 0600). An empty file at this
  location was created by mistake by a test on 28 Nov (fixed: the binary's tests no longer have
  access to the real `HOME`); it is harmless and it is in any case the one pdrive will use.

## Inherited from ticket 021, revised by ticket 023a

- Ticket 023a **removed** `pdrive waybar` and `packaging/waybar-module.jsonc` (Louis does not
  have waybar): the status source is `pdrive status --json --follow`, read by the plugin
  `packaging/omarchy-plugin/louis-saglio.pdrive/`. The README and step 4 point to
  `packaging/omarchy-plugin/README.md` (installation by symbolic link, `omarchy-shell shell
  rescanPlugins`, `omarchy plugin enable`, `omarchy bar move … --section right`, `binary` setting
  if `~/.cargo/bin` is not in the session's `PATH`); waybar is no longer cited.
- Points to look at on screen the first time (never seen: the test loads the plugin off-screen):
  the seven glyphs (Material Design from the bar's font) exist and can be told apart, the
  `urgent` tint for attention/error, the two-line tooltip, the panel (placement, scrolling,
  keyboard actions: arrows then Enter), "Open the folder".

## Update of 1 Dec (Hermes)

- **Louis's bar is not waybar** but the Omarchy bar (Quickshell). Ticket 023a delivers an Omarchy
  plugin (`packaging/omarchy-plugin/`). In both documents, the "status module" step describes this
  plugin (installation by symbolic link in `~/.config/omarchy/plugins/`, `omarchy bar move …`),
  not waybar; waybar is cited only if 023a kept the snippet.
- **Invoke the `documentation` skill (Skill tool)** before writing, and apply it. The two
  deliverables of the ticket (`README.md`, `docs/first-run.md`) remain mandatory: if the skill's
  template (user guide / developer guide, changelog) suggests another organization, make the two
  coincide (e.g. README = user guide, ARCHITECTURE = developer guide) and say so in the notes.
  Style: simple sentences, no filler, no "AI" turns of phrase.
- Louis will do the first real login himself (password + 2FA code): the procedure must be
  followable without help, step by step, with what he should see at each step.
- What remains of the live test (SRP login never done against Proton) is stated clearly in the
  README's known limits.

## Inherited from ticket 023

- Live test of the daemon done and recorded (`docs/first-run.md`, line 023; ARCHITECTURE § 14).
  To be taken up in the "daemon" step: a Proton outage is displayed as `Offline`, a lasting
  refusal (9001, access denied) as `Error: Proton Drive: …`. (The `Syncing N files` ~3 s after a
  download is fixed in ticket 026: no longer mention it as a limit.)
- `pdrive daemon --stats` (and `init --stats`) exist for diagnosis: what the daemon cost Proton,
  logged after each polling and each execution (`journalctl --user -u pdrive`).

## Implementation notes

Done on 2026-12-01.

- **Organization of the documents** (`documentation` skill applied, reconciled with the two
  deliverables of the ticket): `README.md` is the home page (what pdrive does and does not do,
  "third-party application", short installation, security, known limits, links); the usage detail
  goes in `docs/USER_GUIDE.md` (concepts, installation, login, configuration, all the commands
  with their outputs, Omarchy bar, common problems, where the data is); `docs/first-run.md` is
  the step-by-step procedure (steps 1 to 5, stopping and going back, what may differ from the
  fake server, appendix of the live tests already done); `docs/DEVELOPER_GUIDE.md` (repository
  map, gate and tools required by the tests, live tests, deployment, environment variables,
  invariants, where to change what) points to `ARCHITECTURE.md`, which remains the reference for
  decisions; `CHANGELOG.md` (`Unreleased`). The README does not repeat the guide: it summarizes
  and links.
- **Step 5**: pdrive syncs only one folder and `init` refuses a second configuration; the
  procedure sets the old one aside with `mv ~/.local/state/pdrive ~/.local/state/pdrive-essai`
  (daemon stopped, nothing deleted, session kept in the keyring), then `init --remote /`. No
  dedicated command (YAGNI); the test does exactly this `mv`.
- **Test** `crates/pdrive/tests/first_run.rs` (~4 s, in the gate): the procedure in order,
  binary against the fake server and a private keyring: `--version`, `login` (TOTP), `whoami`,
  `ls`, `ls --long`, `get` (354 B, last line "Version 2", nothing written to the Drive), `init`,
  `sync --once` and the guided scenario (create, edit, rename, file coming from the web, conflict
  on both sides, deletion here → Proton trash, deletion on the web → XDG trash, empty run,
  `--allow-deletions`, `--stats`), `start`/`stop` against a fake `systemctl`, `status`,
  `filestatus` (text and JSON, conflicted copy → `conflict`), upload and download by the daemon,
  direct tools refused while it holds the session, `status --follow` and `--json --follow`,
  `pause`/`resume`/`resume --allow-deletions`, `exclude list|add|remove`, `reset` while running,
  `daemon --stats` by hand, step 5, `reset` stopped, `logout`, `login --username`,
  `mkdir`/`put`/`put --replace`/`mv`/`rm`. The web application is played by a second session of
  the account (imported file, confined to the test folder). Then **every `pdrive` command cited**
  in `README.md`, `CHANGELOG.md`, `docs/*.md` and the plugin's README (code blocks, inline code,
  even over several lines) must have been run, with the same subcommand and at least the options
  cited; the only exceptions are named (quoted outputs: `pdrive will sync…`, `pdrive is…`,
  `pdrive isn't…`, `pdrive 0.1.0`, and `pdrive → …` of the crate graph). A unit test fixes the
  extraction.
- Private keyring of `login.rs` moved to `crates/pdrive/tests/common/mod.rs`, shared.
- **ARCHITECTURE.md re-read** and brought in line: list of documents at the top, § 1 (the local
  folder is chosen by `init --local`, it has no default), § 12 (reference to § 17), § 14 (Syncing
  after download fixed in ticket 026), § 15 (4 ter: the new test), § 18 (real login, systemd unit
  and plugin never tried). `packaging/pdrive.service`: comment from before ticket 020 (imported
  session) replaced by the current behavior (keyring).
- Appendix of `docs/first-run.md`: the finding "Syncing ~3 s, to be fixed" from 023 now says
  fixed (026); how to rerun the live tests has moved to the developer guide.

Known limits:

- What the documents say about **the screen** (outputs of the real login, keyring window, human
  verification page, web application, Nautilus, plugin on screen) could only be checked against
  the fake server and off-screen; that is the purpose of Louis's first test. The menu names of
  the web application are described without exact labels.
- The test does not restore a file from the Proton trash (web application action, with no pdrive
  command); it was verified live in ticket 016.
- The non-pdrive commands cited (`systemctl`, `omarchy …`, `journalctl`, `cargo install`) are
  not run by the test (they would touch the machine).

Live tests: none (documentation ticket; no call to Proton).
