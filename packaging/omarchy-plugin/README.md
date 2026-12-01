# Greffon pdrive pour la barre Omarchy

`louis-saglio.pdrive/` montre l'état de `pdrive` dans la barre d'Omarchy (Quickshell) : une icône
par état (à jour, synchronisation, en pause, hors ligne, attention, erreur, arrêté), l'état en
infobulle, et au clic un panneau avec le détail (fichiers en cours, problèmes) et les actions
Pause/Reprendre, Démarrer, Ouvrir le dossier, Ouvrir Proton Drive dans le navigateur. Il lit
`pdrive status --json --follow`. pdrive est une application tierce, non prise en charge par Proton.

## Installation

1. Installer `pdrive` : `cargo install --path crates/pdrive` (dans `~/.cargo/bin`, qui doit être
   dans le `PATH` de la session ; sinon, régler le chemin, voir plus bas).
2. Lier le greffon (depuis la racine du dépôt) :

   ```sh
   ln -s "$PWD/packaging/omarchy-plugin/louis-saglio.pdrive" ~/.config/omarchy/plugins/louis-saglio.pdrive
   omarchy-shell shell rescanPlugins
   omarchy plugin enable louis-saglio.pdrive
   omarchy bar move louis-saglio.pdrive --section right
   ```

   Ou ajouter `{ "id": "louis-saglio.pdrive" }` à `bar.layout.right` de
   `~/.config/omarchy/shell.json`.

## Réglage

Un seul, `binary` : le programme lancé, `pdrive` par défaut (cherché dans le `PATH`). Un chemin
complet ou commençant par `~/` est accepté, par exemple `~/.cargo/bin/pdrive`.

## Tests

`cargo test -p pdrive --test omarchy_plugin` (dans `./gate.sh`) : manifeste, traductions, texte
brut partout, et le greffon chargé hors écran par Quickshell contre un faux pdrive
(`tests/harness.qml`). Il faut `qs` et `/usr/share/omarchy/shell`, livrés par Omarchy.
