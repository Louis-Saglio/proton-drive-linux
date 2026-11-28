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

## Notes d'implémentation

Fait :

- `pdrive waybar` (`crates/pdrive/src/waybar.rs`) : `subscribe` sur le socket du démon, une ligne
  JSON `{"text","alt","tooltip","class"}` à chaque changement de ce qui est montré (jamais deux
  fois la même de suite), bloqué sur le socket entre deux (aucun sondage). Démon absent →
  `stopped` tout de suite, nouvel essai toutes les 5 s ; démon qui raccroche (arrêt, redémarrage)
  → `stopped` aussitôt. Rien d'autre sur stdout, rien sur stderr.
- Fonction pure `waybar::line(&Shown)` : `text` court pour la barre, `tooltip` = ce qu'imprime
  `pdrive status` (`cli::render_status`, réutilisée), `alt` = une des 7 icônes, `class` = `[alt]`
  suivi de l'état précis quand il est plus fin. Correspondance retenue : `starting` → `syncing`
  (classe `starting`) ; `waiting` et `incomplete` → `attention` (classes `waiting`,
  `incomplete`) ; socket injoignable pour une autre raison que l'arrêt (pas de `XDG_RUNTIME_DIR`)
  → `error` (classe `unreachable`, raison dans l'infobulle).
- `packaging/waybar-module.jsonc` : bloc `custom/pdrive` commenté (installation, classes CSS,
  icônes Unicode lisibles sans Nerd Font, clic gauche : `pdrive status` en notification, droit :
  `pause`, milieu : `resume`). Le README n'existe pas encore (ticket 024) : la référence y est
  reportée dans « Hérité du ticket 021 » du ticket 024.
- `ARCHITECTURE.md` § 12 mis à jour (décisions ci-dessous), `missing_tools.md` complété.

Choix :

- **Échappement Pango** de `text` et `tooltip` : waybar les lit comme du balisage ; un problème
  sur un fichier `R&D.txt` ou `<name cannot be decrypted>` aurait sinon cassé tout le module.
- **Waybar parti** : l'attente est un `poll(2)` sur le socket et sur la sortie standard (le noyau
  signale `POLLERR` sur un tube dont le lecteur a fermé). Sans cela, un module orphelin (waybar
  planté, rechargé) restait en vie jusqu'au prochain changement d'état, qui peut ne jamais venir,
  en tenant un fil du démon ; et à l'arrêt du démon il aurait réessayé toutes les 5 s pour
  toujours. Ajouts à `ipc::Client` : `AsFd` (le socket) et `has_buffered` (une ligne déjà dans le
  tampon n'est pas annoncée par `poll`).
- **État typé** : `ipc::StatusState` (enum, mêmes noms `snake_case` sur le fil, test de ces noms)
  remplace la chaîne `StatusView.state` et `Headline::kind()` (supprimé du moteur, ses tests
  comparent maintenant le `Headline` lui-même). La correspondance waybar est un `match`
  exhaustif : un nouvel état ne compile pas sans son icône. Le journal du démon (`headline_key`)
  utilise le même type.
- Ligne construite par `serde_json::json!` puis `Display` : une seule ligne, `\n` échappé, et
  aucune erreur possible (pas d'`expect`).

Tests :

- Unitaires (`waybar.rs`) : chaque état (13 cas, dont `stopped` et `unreachable`) → JSON valide,
  une seule ligne, exactement les quatre champs, `text`/`alt`/`class`/`tooltip` attendus ;
  infobulle de 12 problèmes (titre, 10 problèmes, « … and 2 more ») échappée pour Pango ; raison à
  balisage échappée ; seule une différence de ce qui est montré change la ligne ; l'extrait
  `packaging/waybar-module.jsonc` se lit (commentaires retirés), `exec` finit par `pdrive waybar`,
  `return-type: json`, pas d'`interval`, `restart-interval` > 0, ses `format-icons` sont exactement
  les sept `alt`. `ipc.rs` : noms des états sur le fil.
- Bout en bout (`tests/cli_status.rs`, vrai binaire, faux serveur) :
  `waybar_shows_stopped_then_the_daemon_and_each_change_as_it_happens` (stopped d'abord, pas
  réimprimé après 6 s ; démon démarré → `up_to_date` ; `pause` → ligne `paused` en moins de 2 s ;
  `resume` ; fichier écrit → `Syncing 1 file` puis `up_to_date` ; démon arrêté → `stopped` en
  moins de 2 s ; redémarré → `up_to_date` ; chaque ligne est un objet de quatre champs, jamais deux
  identiques de suite, aucun secret) et `waybar_ends_when_waybar_is_gone_whether_or_not_the_daemon_runs`
  (lecteur fermé en attente d'essai puis abonné sans changement : le processus se termine en moins
  de 3 s).
- `./gate.sh` vert.

Limites :

- Jamais lancé sous un vrai waybar (absent de la machine, `missing_tools.md`) : rendu de
  l'infobulle multiligne, des icônes et le chemin `~/.cargo/bin/pdrive` sont à vérifier par
  Louis (noté au ticket 024).
- Pas d'essai réel : le module ne parle qu'au démon local, jamais à Proton ; l'essai réel du démon
  (ticket 023) pourra lancer `pdrive waybar` à côté.
- Pendant un redémarrage du démon, la barre passe brièvement par `stopped` (c'est l'état vrai) et
  revient dans les 5 s.
