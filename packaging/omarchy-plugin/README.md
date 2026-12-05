# pdrive plugin for the Omarchy bar

`louis-saglio.pdrive/` shows the state of `pdrive` in the Omarchy bar (Quickshell). What it shows
and offers is described in the [user guide](../../docs/USER_GUIDE.md#the-omarchy-bar). It reads
`pdrive status --json --follow`. pdrive is a third-party application, not supported by Proton.

## Installation

1. Install `pdrive` as the [user guide](../../docs/USER_GUIDE.md#installation) describes, with
   `~/.cargo/bin` in the session's `PATH` (otherwise, set the path, see below).
2. Link the plugin (from the repository root):

   ```sh
   ln -s "$PWD/packaging/omarchy-plugin/louis-saglio.pdrive" ~/.config/omarchy/plugins/louis-saglio.pdrive
   omarchy-shell shell rescanPlugins
   omarchy plugin enable louis-saglio.pdrive
   omarchy bar move louis-saglio.pdrive --section right
   ```

   Or add `{ "id": "louis-saglio.pdrive" }` to `bar.layout.right` in
   `~/.config/omarchy/shell.json`.

## Setting

Just one, `binary`: the program to run, `pdrive` by default (looked up in the `PATH`). A full path
or one starting with `~/` is accepted, for example `~/.cargo/bin/pdrive`.

## Tests

`cargo test -p pdrive --test omarchy_plugin` checks the manifest, the translations and that every
text is plain text. With `-- --ignored`, the plugin is also loaded off-screen by Quickshell
against a fake pdrive (`tests/harness.qml`); that needs `qs` and `/usr/share/omarchy/shell`,
shipped by Omarchy.
