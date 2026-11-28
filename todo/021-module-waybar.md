# 021 — Module waybar (`pdrive waybar`)

Depends on: 018

## Objectif

Afficher l'état de la synchronisation dans waybar, sans sondage.

## Contexte

- `ARCHITECTURE.md` § 12.
- Note 09 § 8.1 (`waybar-custom(5)` : `return-type: json`, une ligne JSON par mise à jour,
  `restart-interval`).
- `missing_tools.md` : waybar n'est pas installé sur la machine de développement.

## Travail

1. `pdrive waybar` : `subscribe` sur le socket, une ligne JSON par changement
   (`text`, `alt`, `tooltip`, `class`), état `stopped` et nouvel essai toutes les 5 s si le démon ne
   tourne pas, aucune sortie sur stdout autre que ces lignes.
2. Fonction pure état → ligne JSON (dans `pdrive-engine` ou `pdrive`), testée pour chaque état.
3. Extrait de configuration waybar dans `packaging/waybar-module.jsonc`, référencé par le README.

## Critères d'acceptation

- Tests : sortie de chaque état (JSON valide, sur une seule ligne, champs attendus) ; démon arrêté
  puis démarré → `stopped` puis état réel ; changement d'état → nouvelle ligne sans attendre.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/waybar.rs`, `packaging/waybar-module.jsonc`.

## Hérité du ticket 018

- `subscribe` existe : `{"request":"subscribe"}` sur `$XDG_RUNTIME_DIR/pdrive/control.sock`, puis
  une ligne `{"status":{…}}` tout de suite et à chaque changement de la vue (`ipc::StatusView` :
  `state` = `up_to_date|syncing|paused|offline|waiting|incomplete|attention|error|starting`,
  `text`, `reason`, `syncing`, `held_deletions`, `problems`). Client : `ipc::Client::connect`,
  `send(&Request::Subscribe)`, puis `receive()` en boucle ; `ConnectError::NotRunning` → `stopped`.
- Correspondance `alt` à faire : `incomplete` et `waiting` → `attention` (ou leurs propres icônes),
  `starting` → `syncing`.
