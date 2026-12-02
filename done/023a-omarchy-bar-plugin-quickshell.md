# 023a — Status module for the Omarchy bar (Quickshell)

Depends on: 018, 021

Added on 1 Dec 2026 by Hermes, at Louis's request ("finish it completely").

## Objective

Show the state of `pdrive` in Louis's real bar. His bar is **not waybar** (absent from the
machine, see `missing_tools.md`): it is the Omarchy bar, a **Quickshell** process
(`quickshell -p /usr/share/omarchy/shell`) that loads QML plugins. Ticket 021 built
`pdrive waybar` (one JSON line per state change): this ticket hooks it up to an Omarchy plugin of
type `bar-widget`, the equivalent of the Dropbox icon in the notification area.

## Context to read

- Omarchy documentation, read-only (never write anything there, never run anything there):
  `/usr/share/omarchy/shell/README.md`, `/usr/share/omarchy/shell/plugins/README.md`,
  `/usr/share/omarchy/shell/plugins/bar/README.md`, and the plugins shipped under
  `/usr/share/omarchy/shell/plugins/` (e.g. `panels/tailscale/`, `agents/`) for the shape of a
  `manifest.json`, of a `Panel.qml`/`BarWidget.qml`, of the `qs.Ui` components (`KeyboardPanel`,
  `PopupCard`, `Button`), of `qs.Commons` (`Style`, `Translations`, `I18n`) and of the way a
  plugin launches a process (`Quickshell.Io`: `Process`, `SplitParser`).
- Examples of third-party plugins installed on Louis's machine (read-only):
  `~/.config/omarchy/plugins/josh2c.protonpass/` (with `tests/`),
  `~/.config/omarchy/plugins/superwhisper-panel/`, `~/.config/omarchy/plugins/io.github.grichard99.omaproton-vpn/`.
- The Omarchy plugin guide, summarized here because it is authoritative:
  - **security**: a plugin runs inside the shell, with no sandbox. Any text coming from `pdrive`
    (file names, error messages) is untrusted: every `Text` that displays it has
    `textFormat: Text.PlainText`; never a value interpolated into a shell command (arguments
    passed as a list to `Process.command`); string length bounded before display;
  - **animations**: durations in `Style.duration(ms)` (0 when the user turns animations off),
    `Style.easeOut`/`Easing.OutCubic`, < 300 ms, never scaling from 0; rely on
    `KeyboardPanel`/`PopupCard` rather than animating yourself;
  - **translations**: catalogs `i18n/en.json` (mandatory) and `i18n/fr.json` read by
    `Commons.Translations`; plurals through `strings.tn(key, n)`; numbers through
    `Commons.I18n.formatNumber`; whole strings with `%1`, never glued-together fragments.
- `crates/pdrive/src/waybar.rs`, `packaging/waybar-module.jsonc`, notes of tickets 018 and 021.

## Work

1. **State source**: the plugin reads a single long-running command, like waybar
   (`pdrive waybar` or a neutral name if you judge that `waybar` is misleading for a
   Quickshell use: decide, keep a single command, YAGNI, and bring the CLI, the tests and
   `ARCHITECTURE.md` into agreement). It restarts the command if it stops (backoff of a few
   seconds, no tight loop) and shows "stopped" if `pdrive` cannot be found. The path of the
   binary is a widget setting (`schema` of the manifest), `pdrive` by default (looked up in the
   `PATH`); Louis will install it with `cargo install --path crates/pdrive` (`~/.cargo/bin`).
2. **Bar widget** (`packaging/omarchy-plugin/<id>/`, id of the form `louis-saglio.pdrive`):
   - one icon (a glyph from the bar font, like the other Omarchy widgets) per state:
     up to date, sync in progress (discreet animation only if it respects the rules
     above), paused, offline, attention (confirmation of pending deletions,
     problems), error, stopped; classes/colors taken from the Omarchy theme (`qs.Commons`), never
     hard-coded;
   - tooltip: the state sentence (`Up to date`, `Syncing 3 files`…);
   - click: a panel (`KeyboardPanel` or `PopupCard`, like the shipped panels) with the
     detailed state (what `pdrive status` shows: header, problems, files in progress), and
     actions: **Pause/Resume** (`pdrive pause` / `pdrive resume`), **Open the folder**
     (`xdg-open` on the local root, read from the status command, not guessed),
     **Open Proton Drive in the browser** (`https://drive.proton.me`), **Start** when the
     daemon is stopped (`pdrive start`). No destructive action in the panel (no `reset`,
     no `resume --allow-deletions`): those stay in the CLI;
   - if the state published by the daemon does not contain what the panel needs (local root,
     list of problems), add it to the JSON protocol on the Rust side, with its tests.
3. **Tests**:
   - Rust side: the JSON output consumed by the plugin (fields, escaping, each state);
   - QML side: at minimum, the plugin's pure logic (state → icon/text mapping, bounding
     of strings, rejection of markup) isolated in a `.js` file or a testable component, and a
     test that exercises it without showing a window on Louis's screen (`QT_QPA_PLATFORM=offscreen`,
     `qs`/`quickshell` on a test harness in the repository, in the manner of
     `josh2c.protonpass/tests/`). If no way of loading the QML off-screen works, note it
     in `missing_tools.md` and test at least the `.js` with `node`/`qs` if present;
   - a test checks that `manifest.json` can be read and that every translation key used exists
     in `en.json` and `fr.json`.
4. A short `packaging/omarchy-plugin/README.md` (in French): installation by symbolic link
   `ln -s <repo>/packaging/omarchy-plugin/<id> ~/.config/omarchy/plugins/<id>`, then
   `omarchy bar move <id> --section right` (or adding it to `bar.layout` of
   `~/.config/omarchy/shell.json`). **Do not do the installation yourself**: writing outside the
   repository is forbidden; Hermes will install it and check it on screen after the loop.
5. Decide the fate of `packaging/waybar-module.jsonc` (Louis does not have waybar): keep it if it
   costs nothing and stays tested, otherwise remove it; say so in the notes.

## Acceptance criteria

- The plugin exists in the repository, loads off-screen without a QML error in the test (or the
  gap is documented), its logic is tested, its manifest and its translations are checked by a test.
- No `Text` of the plugin displays text coming from `pdrive` without `Text.PlainText`.
- `./gate.sh` green (the QML test goes into the gate if it is fast and has no dependency on the
  screen; otherwise `#[ignore]`/separate script, documented).

## Files concerned

`packaging/omarchy-plugin/`, `crates/pdrive/src/waybar.rs` (or its successor), `crates/pdrive/src/ipc.rs`,
`crates/pdrive/tests/`, `ARCHITECTURE.md` § 12, `missing_tools.md`.

## Implementation notes

Done:

- **State source: `pdrive status --json --follow`** (`crates/pdrive/src/follow.rs`, successor of
  `waybar.rs`). `pdrive waybar` was misleading and its format (`{text, alt, tooltip, class}`
  escaped for Pango) did not carry what the panel needs: the neutral command prints the very
  line of `pdrive status --json` on each change (without `--json`, the text of
  `pdrive status`). Unchanged from 021: subscription without polling, `not_running` then a new try
  every 5 s without a daemon, `poll(2)` on the socket and on standard output (ends as soon as the
  reader leaves). Socket unreachable for another reason: an `error` state whose reason is the
  message. `cli::Rendering` (enum `Text`/`Json`) replaces the boolean of `cli::status`.
- **Protocol** (`ipc::StatusView`): `local_root` (synced folder, absolute, if it is UTF-8;
  `null` without a daemon: the folder to open is told by the daemon, not guessed) and `in_progress`
  (`IN_PROGRESS_SHOWN` = first 10 paths with remaining work, sorted union of `noticed` and
  `planned`; bounded because a subscriber receives the whole state on each change). `Snapshot::view`
  takes the root. `StatusState::ALL`, kept complete by an exhaustive `match` in a test.
- **Plugin** `packaging/omarchy-plugin/louis-saglio.pdrive/`: `manifest.json` (`bar-widget`, one
  `binary` setting, `pdrive` by default), `Model.js` (pure logic), `Panel.qml` (`Panel` +
  `BarIconButton` + `KeyboardPanel` with lazy content), `i18n/en.json` and `fr.json`.
  Seven icons (Material Design glyphs of the bar font), theme `urgent` tint for
  attention/error (`active`), dimmed (`dimmed`) for stopped/paused/offline; tooltip = translated
  header (+ reason); panel: header, reason, files in progress, problems (10 + "… and
  N more"), actions Pause/Resume, Start (daemon stopped), Open the synced folder
  (`xdg-open <local_root>`), Open Proton Drive in the browser, by keyboard (arrows, Enter,
  Esc, Tab to the neighboring panel) and by mouse; "third-party application" notice.
  No destructive action. Followed command restarted after 2, 5, 10 then 30 s; never started
  → "pdrive not found (path)". `packaging/omarchy-plugin/README.md`: installation by symbolic
  link, `rescanPlugins`, `plugin enable`, `bar move … --section right`. Nothing was installed
  outside the repository.
- **Waybar removed**: `packaging/waybar-module.jsonc` and `pdrive waybar` deleted (Louis does not
  have waybar; keeping the snippet would have required maintaining and testing a second format).
  Ticket 024 updated accordingly (README and step 4 point to the plugin, points to check on
  screen), `docs/first-run.md` and `missing_tools.md` too; `ARCHITECTURE.md` § 12 rewritten ("State in
  the bar"), § 1, § 3 and the commands table adjusted.

Choices:

- Text coming from pdrive: `Model.parse` checks each field and rejects any line that is not
  a state (invalid JSON, unknown state, negative or fractional counter, field of the wrong type,
  line > 1 MiB); `Model.plain` removes control and bidirectional characters (a
  name `‮…` would reverse what follows), replaces line breaks, bounds to 240 characters; markup is
  neither interpreted nor removed: shown as is, each `Text` being
  `Text.PlainText` (the bar's shared tooltip is too). Only an absolute root is
  opened (`--help` would be an option for xdg-open). Every command is a list of arguments.
- **Defect found by the test**: Qt's JavaScript engine (V4) splits `Array.from(string)` by
  UTF-16 unit; the bounding cut an emoji in two. `Model.codePoints` keeps surrogate
  pairs together.
- Headers translated from the state and counters (`strings.tn`, `I18n.formatNumber`); reasons and
  problems stay in English (they come from pdrive).
- No sync animation: a permanent pulse in the bar is distracting, and Omarchy's
  rule (< 300 ms) does not suit it; the `syncing` icon is enough.
- Click (all buttons): opens/closes the panel; no pause shortcut on right click (not requested).
- `license` of the manifest: `UNLICENSED` (the project does not have a license yet; to be set by Louis).

Tests:

- `follow.rs` (4): each state → one JSON line that re-reads the same `StatusView` with exactly its
  eight fields; `not_running` and unreachable; texts carried through as they are (markup, line
  break escaped by JSON, bidi), text form = `pdrive status`; only a difference changes the
  line. `serve.rs`: root (absent if not UTF-8), `in_progress` sorted, without duplicates, bounded.
  `ipc.rs`: `StatusState::ALL` complete.
- `tests/cli_status.rs` (end to end, real binary, fake server): the two waybar tests, now named
  `follow_…`: `not_running` identical to `pdrive status --json`, then `up_to_date` with
  `local_root`, pause in < 2 s, `syncing` naming the file written, `not_running` in < 2 s on
  shutdown; ends when the reader leaves, with or without a daemon.
- `tests/omarchy_plugin.rs` (in the gate, ~9 s): manifest and plugin files (no link); keys used =
  keys of `en.json` = keys of `fr.json`, plurals `one`/`other`, `%1` where needed; each `Text`
  block in `PlainText`, no `RichText`, no shell, no `bar.run`; states of `Model.js` =
  `StatusState::ALL`; the `KeyboardPanel` double has only members of the real one; and
  **offscreen Quickshell** (`qs`, `QT_QPA_PLATFORM=offscreen`, emptied environment: no Wayland, no
  Hyprland, no session D-Bus, temporary folders) loads the real `Panel.qml` in a copy of
  Omarchy's `Commons`/`Ui`: `harness.qml` runs `model-checks.js` (≈ 90 checks of `Model.js`,
  including the first line of the **real** `pdrive status --json --follow`), then pdrive not found
  (no more than 2 attempts in 3 s), a fake pdrive (rejected lines, hostile names and root), its
  exit and its restart after ≥ 1.5 s, Pause and Open folder (the root
  `… $(touch pwned); rm -rf ~` arrives as a single argument to the fake xdg-open, nothing is
  executed), panel open: every text coming from pdrive is in `PlainText` at runtime, counters
  "… and 2 more". No QML warning other than the two expected ones (Hyprland absent, pdrive not
  found). Verified by mutation: a `Text` without `PlainText` makes both the static test and the
  harness fail.
- `./gate.sh` green.

Limits:

- `KeyboardPanel` is a layer-shell `PanelWindow`, impossible offscreen ("No PanelWindow backend
  loaded"): in the test's private copy only, it is replaced by a windowless double with the same
  contract (`packaging/omarchy-plugin/tests/KeyboardPanel.qml`, members checked against the real
  one). The panel content is built and inspected, never drawn; noted in `missing_tools.md`.
- Never seen on screen: glyphs (existence in the font, distinguishability), colors, placement and
  scrolling of the panel are to be checked after installation (Hermes, list in ticket 024).
- The plugin test requires `qs` and `/usr/share/omarchy/shell` (shipped by Omarchy): on a machine
  without Omarchy it fails and says so, it is not skipped.
- No live test: neither the plugin nor `status --follow` talks to Proton (only to the local
  daemon).
