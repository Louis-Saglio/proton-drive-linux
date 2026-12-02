# 021 — Waybar module (`pdrive waybar`)

Depends on: 018

## Objective

Show the sync state in waybar, without polling.

## Context

- `ARCHITECTURE.md` § 12.
- Note 09 § 8.1 (`waybar-custom(5)`: `return-type: json`, one JSON line per update,
  `restart-interval`).
- `missing_tools.md`: waybar is not installed on the development machine.

## Work

1. `pdrive waybar`: `subscribe` on the socket, one JSON line per change
   (`text`, `alt`, `tooltip`, `class`), `stopped` state and a new attempt every 5 s if the daemon is
   not running, no output on stdout other than these lines.
2. Pure function state → JSON line (in `pdrive-engine` or `pdrive`), tested for each state.
3. Waybar configuration snippet in `packaging/waybar-module.jsonc`, referenced by the README.

## Acceptance criteria

- Tests: output for each state (valid JSON, on a single line, expected fields); daemon stopped
  then started → `stopped` then the real state; state change → new line without waiting.
- `./gate.sh` green.

## Files involved

`crates/pdrive/src/waybar.rs`, `packaging/waybar-module.jsonc`.

## Inherited from ticket 018

- `subscribe` exists: `{"request":"subscribe"}` on `$XDG_RUNTIME_DIR/pdrive/control.sock`, then
  a `{"status":{…}}` line right away and on every change of the view (`ipc::StatusView`:
  `state` = `up_to_date|syncing|paused|offline|waiting|incomplete|attention|error|starting`,
  `text`, `reason`, `syncing`, `held_deletions`, `problems`). Client: `ipc::Client::connect`,
  `send(&Request::Subscribe)`, then `receive()` in a loop; `ConnectError::NotRunning` → `stopped`.
- `alt` mapping to do: `incomplete` and `waiting` → `attention` (or their own icons),
  `starting` → `syncing`.

## Implementation notes

Done:

- `pdrive waybar` (`crates/pdrive/src/waybar.rs`): `subscribe` on the daemon's socket, one JSON
  line `{"text","alt","tooltip","class"}` on every change of what is shown (never the same line
  twice in a row), blocked on the socket in between (no polling). Daemon absent → `stopped`
  right away, new attempt every 5 s; daemon that hangs up (stop, restart) → `stopped` immediately.
  Nothing else on stdout, nothing on stderr.
- Pure function `waybar::line(&Shown)`: short `text` for the bar, `tooltip` = what `pdrive status`
  prints (`cli::render_status`, reused), `alt` = one of the 7 icons, `class` = `[alt]` followed by
  the precise state when it is finer. Mapping held: `starting` → `syncing` (class `starting`);
  `waiting` and `incomplete` → `attention` (classes `waiting`, `incomplete`); socket unreachable
  for a reason other than the daemon being stopped (no `XDG_RUNTIME_DIR`) → `error` (class
  `unreachable`, reason in the tooltip).
- `packaging/waybar-module.jsonc`: commented `custom/pdrive` block (installation, CSS classes,
  Unicode icons readable without a Nerd Font, left click: `pdrive status` as a notification,
  right click: `pause`, middle click: `resume`). The README does not exist yet (ticket 024): the
  reference to it is deferred to "Inherited from ticket 021" in ticket 024.
- `ARCHITECTURE.md` § 12 updated (decisions below), `missing_tools.md` completed.

Choices:

- **Pango escaping** of `text` and `tooltip`: waybar reads them as markup; a problem on a file
  `R&D.txt` or `<name cannot be decrypted>` would otherwise have broken the whole module.
- **Waybar gone**: the wait is a `poll(2)` on the socket and on standard output (the kernel
  reports `POLLERR` on a pipe whose reader has closed). Without this, an orphaned module (waybar
  crashed, reloaded) stayed alive until the next state change, which may never come, holding a
  daemon thread; and when the daemon stopped it would have retried every 5 s forever. Additions
  to `ipc::Client`: `AsFd` (the socket) and `has_buffered` (a line already in the buffer is not
  announced by `poll`).
- **Typed state**: `ipc::StatusState` (enum, same `snake_case` names on the wire, test of these
  names) replaces the string `StatusView.state` and `Headline::kind()` (removed from the engine,
  its tests now compare the `Headline` itself). The waybar mapping is an exhaustive `match`: a
  new state does not compile without its icon. The daemon's journal (`headline_key`) uses the
  same type.
- Line built by `serde_json::json!` then `Display`: a single line, `\n` escaped, and no possible
  error (no `expect`).

Tests:

- Unit (`waybar.rs`): each state (13 cases, including `stopped` and `unreachable`) → valid JSON,
  a single line, exactly the four fields, expected `text`/`alt`/`class`/`tooltip`; tooltip with 12
  problems (title, 10 problems, "… and 2 more") escaped for Pango; reason with markup escaped;
  only a difference in what is shown changes the line; the `packaging/waybar-module.jsonc` snippet
  can be read (comments removed), `exec` ends with `pdrive waybar`, `return-type: json`, no
  `interval`, `restart-interval` > 0, its `format-icons` are exactly the seven `alt` values.
  `ipc.rs`: state names on the wire.
- End to end (`tests/cli_status.rs`, real binary, fake server):
  `waybar_shows_stopped_then_the_daemon_and_each_change_as_it_happens` (stopped first, not
  printed again after 6 s; daemon started → `up_to_date`; `pause` → `paused` line in under 2 s;
  `resume`; file written → `Syncing 1 file` then `up_to_date`; daemon stopped → `stopped` in under
  2 s; restarted → `up_to_date`; each line is an object with four fields, never two identical in a
  row, no secret) and `waybar_ends_when_waybar_is_gone_whether_or_not_the_daemon_runs` (reader
  closed while waiting for a retry, then subscribed with no change: the process ends in under
  3 s).
- `./gate.sh` green.

Limits:

- Never run under a real waybar (absent from the machine, `missing_tools.md`): the rendering of
  the multiline tooltip, of the icons and the `~/.cargo/bin/pdrive` path are for Louis to verify
  (noted in ticket 024).
- No live test: the module only talks to the local daemon, never to Proton; the daemon's live
  test (ticket 023) will be able to run `pdrive waybar` alongside.
- During a daemon restart, the bar briefly goes through `stopped` (that is the true state) and
  comes back within 5 s.
