# 023 — Essais réels : démon sur le dossier de test

Depends on: 016, 018, 022

## Objectif

Faire tourner le vrai démon (pas `--once`) contre le vrai compte, sur un sous-dossier de
`proton-drive-linux-tests/`, pendant un scénario d'une dizaine de minutes, et vérifier `status`,
`filestatus`, l'arrivée des événements, l'arrêt et la reprise.

## Règles

**Consigne de Louis du 01/12 (voir `BRIEF.md`, prioritaire)** : essai court et sobre, pas
« une dizaine de minutes » à tout prix. Quelques petits fichiers, un seul passage, requêtes
comptées et consignées, budget indicatif 200 requêtes, arrêt au moindre 429/9001/2028. Les mesures
de latence se font sur ce seul passage, sans répétition. Si l'exclusion démon en marche coûte trop
de requêtes, la laisser à l'essai du ticket 019 et le dire.


Celles des tickets 004, 009 et 016 (relire `BRIEF.md`) : session importée, bac à sable, dossier
local et base d'état temporaires, aucun accès hors du dossier de test, arrêt sur 9001 / 401 après
rafraîchissement / réponse inattendue, cadence d'événements ≥ 30 s.

## Travail

1. Test `crates/pdrive/tests/live_daemon.rs` (`#[ignore]`) : démarre `pdrive daemon` avec la
   session importée et le dossier distant de test ; crée, édite, renomme, déplace et supprime des
   fichiers localement et à distance (second client en bac à sable) ; vérifie la convergence et les
   sorties de `status`/`filestatus` ; envoie `SIGTERM` pendant un envoi, relance, vérifie la
   convergence.
2. Mesures : latence locale → distante, distante → locale, requêtes par minute au repos.

## Critères d'acceptation

- Essai réel passé, ou échec documenté avec la décision prise. Mesures consignées. Requêtes au repos
  conformes à la cadence (≤ 2 par minute hors transferts). `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/tests/live_daemon.rs`, `crates/pdrive/src/`, `docs/premier-essai.md`.

## Hérité du ticket 016

- Squelette : `crates/pdrive/tests/live_sync.rs` (répétition contre le faux d'abord ; binaire avec
  `--stats` ; changements « d'ailleurs » par les commandes de diagnostic, restauration par une
  sonde en processus sandboxée). **La sonde n'est ouverte que le temps d'une étape, jamais
  pendant que le binaire tourne** : deux clients vivants sur le même fichier de session
  pourraient chacun faire tourner les jetons de l'autre. Avec un démon qui tourne en continu,
  les changements d'ailleurs devront donc passer par des processus courts (les commandes de
  diagnostic), pas par une sonde ouverte en parallèle.
- Le dossier distant de chaque essai est un `run-<heure UTC>` sous `proton-drive-linux-tests/`,
  remis à la corbeille à la fin ; `a-verifier-par-louis/` n'est jamais touché.

## Hérité du ticket 017

- Lancement : `pdrive daemon --session-file <fichier>` (ou `PDRIVE_SESSION_FILE`), après `pdrive
  init` ; le journal est sur stderr (`Status: …`, une ligne par effet). `PDRIVE_DAEMON_TIMINGS` est
  refusé contre Proton : l'essai réel tourne avec les délais de production (sondage 30 s ±20 %,
  2 s de calme avant envoi, grâce de 10 s à l'arrêt).
- Coût au repos attendu : **une** requête par sondage (`events/{id}` sans rien écrire), soit ≈ 2
  par minute ; une exécution (changement local ou page non vide) coûte en plus la relecture de la
  racine, la page d'événements relue et les relectures par ID. Une écriture de pdrive revient en
  écho au sondage suivant (une exécution de plus). À mesurer, avec `ApiClient::traffic()` à
  publier dans le journal si besoin.
- Contre Proton (délai de relecture 3 s), le démon n'attend pas dans le rafraîchissement : les
  marques sont relues par une exécution programmée à leur échéance (au moins 2 s plus tard) ;
  `volume_state.renewed_at` ancre le plancher d'un renouvellement (corrigé au ticket 017 : il
  reculait à chaque exécution). À observer : la latence distante → locale (sondage + échéance).
- Le test `it_runs_as_a_notify_unit_under_systemd_run` (`crates/pdrive/tests/daemon.rs`,
  `#[ignore]`) lance le démon en unité transitoire `Type=notify` contre le faux serveur : voir les
  notes du ticket 017 pour son résultat sur cette machine.

## Hérité du ticket 018

- `status`/`filestatus` passent par le socket (`XDG_RUNTIME_DIR` à fournir au test). Aucun appel à
  Proton de plus : seul `reset` change le comportement distant (fusion de première synchronisation,
  déjà essayée en réel au ticket 016).
- À faire ici : distinguer, dans les erreurs du port distant (`EventsError`, `ObserveRootError`,
  `ReadNodesError`…), « sans réponse » (transport, 5xx → `Offline`) d'un refus durable (4xx
  inattendu → `Error: …`). Aujourd'hui toute panne distante qui arrête une exécution est `Offline`.

## Hérité du ticket 019

- `pdrive exclude add|remove` passe par le socket quand le démon tourne (contrôle entre deux
  actions, comme `reset`) ; l'essai réel du ticket 019 (`tests/live_exclude.rs`) l'a fait sans
  démon, par `sync --once`. À refaire ici démon en marche : exclure un dossier du `run-…`, le faire
  changer « ailleurs » (`put`, `mv` d'un fichier synchronisé dedans), vérifier que rien n'est
  téléchargé ni mis à la corbeille Proton, puis l'inclure de nouveau.
