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

## Notes d'implémentation

### Fait

- **`crates/pdrive/tests/live_daemon.rs`** (`#[ignore]`, hors gate ; répétition
  `rehearsal_against_the_fake_server` dans la gate, délais courts, rejouée en tête de l'essai
  réel). Le binaire `pdrive daemon --stats` avec la session importée, `HOME`, `XDG_STATE_HOME`,
  `XDG_DATA_HOME`, `XDG_RUNTIME_DIR` temporaires, délais de production, dans
  `proton-drive-linux-tests/daemon-<heure UTC>/`. Étapes : (1) dossier de l'essai créé par une
  sonde, `pdrive init --stats` ; (2) démarrage, premier envoi (2 fichiers, 1 dossier), `status`
  et `filestatus` ; (3) repos : une fenêtre de 4 sondages sans exécution, chacun doit coûter
  exactement une requête, intervalles ≥ 23 s ; (4) édition, renommage avec déplacement, suppression
  d'un dossier pendant qu'il tourne, latences mesurées ; (5) deux fichiers créés, `SIGTERM` dès le
  premier `Uploaded` (l'envoi en cours finit, sortie 0, `Stopped`) ; (6) démon arrêté, une sonde
  crée, renomme et met à la corbeille ailleurs, et relève ce que l'arrêt a laissé ; (7)
  redémarrage, convergence, latences depuis le redémarrage ; (8) arbres local et distant égaux,
  contenu de la corbeille XDG vérifié, dossier de l'essai à la corbeille Proton. À chaque étape,
  **seuls** les effets attendus (chaque ligne d'effet du journal, d'un bout à l'autre de chaque
  démon, doit être attendue, une fois). L'essai **s'arrête** à la première ligne `<3>`/`<4>` du
  démon (`Offline`, `Error`, `Not synced`, arrêt forcé…), à la première requête rejouée (429
  compris), ou si le total dépasse **200 requêtes** ; aucune sortie ne contient un jeton.
- **`pdrive daemon --stats`** : après chaque sondage et chaque exécution, une ligne `Stats: … ;
  after a poll|run` (coût cumulé du processus, même rendu que `sync --once --stats`).
  **`pdrive init --stats`** : la même ligne une fois configuré. Le test
  `stats_count_what_the_daemon_sent` (`tests/daemon.rs`) vérifie que le compte du démon est
  exactement ce que le faux serveur a reçu ; la répétition vérifie que le total de l'essai
  (sondes + `init` + démons) est exactement ce que le faux a reçu.
- **Hérité du ticket 018 : `Offline` ≠ `Error`.** `SendError::kind()` / `RequestError::kind()`
  (`FailureKind::NoAnswer` : transport, 5xx, 429 après reprises ; `Refused` : tout autre code,
  réponse illisible). Les six erreurs du port distant qui arrêtent une exécution ont une variante
  `Unreachable` à côté de `Failed` ; `SyncError::Unreachable` → `Offline`, `SyncError::Remote` →
  `Error: Proton Drive: …` (`<3>`), avec le **recul du hors-ligne** (5 s → 5 min) plutôt que la
  minute fixe des erreurs locales : un refus redemandé aussitôt serait refusé de nouveau. Idem à
  la connexion (`Ended::Refused`). Test `a_refusal_is_an_error_and_a_server_in_trouble_is_offline`
  (422 → `Error`, 500 → `Offline`, puis retour à `Up to date` et synchronisation normale) et test
  unitaire de la classification. ARCHITECTURE § 10, § 11, § 14 mis à jour.

### Essai réel (01/12, une fois, `daemon-20261201T175240Z/`, remis à la corbeille)

**Réussi du premier coup**, 213 s (218 s avec la répétition). Aucun avertissement du démon,
aucune nouvelle tentative, aucun CAPTCHA, aucun jeton dans une sortie.

| Mesure | Valeur |
| --- | --- |
| Requêtes en tout (budget 200) | **158** : sondes 7 + 24 + 12, `init` 9, démon 1 : 83, démon 2 : 23 (7 transferts de blocs en tout) |
| Par sondage et exécution (démon 1) | `R33 R3 P1 P1 P1 P1 P1 R21 R3 R18` (R exécution, P sondage) |
| Par sondage et exécution (démon 2) | `R11 R10 R2` |
| Premier envoi (2 fichiers, 1 dossier) | 2,3 s après le démarrage, connexion comprise |
| Repos | 4 requêtes en 128 s sur 4 sondages : **1,88 par minute** ; intervalles 31,1 / 27,9 / 35,8 / 33,3 s |
| Local → Proton | 4,2 s (déplacement), 7,4 s (nouvelle version), 9,0 s (dossier à la corbeille) |
| Proton → local, changements faits pendant l'arrêt | 8,6 à 10,2 s après le redémarrage (connexion, flux, délai de relecture de 3 s) |
| `status` après le redémarrage | `Syncing 4 files` pendant 3 s, puis `Up to date` (voir limites) |

Le `R3` qui suit chaque exécution qui écrit est la relecture des marques de l'écho à leur
échéance (délai de relecture de 3 s) ; le `R2` du démon 2, l'exécution provoquée par ses propres
écritures locales. La répétition contre le faux serveur a donné le même total (158).

### Choix

- **Changements « d'ailleurs » démon arrêté**, par une sonde en processus : le démon tient le
  verrou du fichier de session toute sa vie, et un second client vivant sur la même session
  pourrait faire tourner ses jetons (BRIEF : une session perdue ne se remplace pas). Une
  seconde session demanderait une connexion SRP, interdite. La latence Proton → local est donc
  mesurée depuis le redémarrage ; la latence d'un changement fait pendant que le démon sonde se
  déduit du sondage (30 s ±20 %, intervalles mesurés ci-dessus) plus ~3 s de relecture, et la
  présence des événements dans le flux dès la première interrogation est établie au ticket 016.
- **Scénario réduit pour le budget** : la première répétition (3 fichiers, 3 envois avant
  `SIGTERM`, racine listée par chaque sonde) coûtait 184 requêtes contre le faux ; réduite à 158
  (renommage et déplacement en un seul geste, 2 fichiers à l'arrêt, sondes qui trouvent le
  dossier de test par le parent du dossier de l'essai). Le total réel est resté à 158.
- **Exclusion démon en marche non refaite en réel** (permis par le ticket) : elle aurait coûté un
  second passage de sondes et d'envois au-delà du budget ; l'essai réel du ticket 019 l'a faite
  par `sync --once`, et `exclude add|remove` démon en marche est couvert contre le faux
  (`tests/cli_status.rs`, `exclude_while_running_takes_a_folder_off_the_disk_and_never_out_of_proton_drive`).
- `--stats` est une option visible, comme pour `sync` : seulement des nombres et des durées, et
  utile au diagnostic (`journalctl --user -u pdrive`) ; sans elle, rien de plus au journal.
- Un refus durable garde le recul du hors-ligne ; seul l'affichage change (`Error`).

### Limites connues

- **Écritures locales du démon relues comme des changements** (réel et faux) : après un
  téléchargement, un déplacement ou une corbeille locale, inotify les rapporte ; `status` dit
  `Syncing N files` ~3 s et une exécution de plus coûte ~2 requêtes pour rien. Sans risque pour
  les données. Ticket **`todo/026`** ajouté.
- `SIGTERM` : les deux envois ont fini avant l'arrêt (le second était en cours, une action
  commencée finit) ; la reprise d'un envoi laissé par l'arrêt n'a donc pas été exercée en réel
  (elle l'est contre le faux : `sigterm_during_an_upload_then_a_restart_converges_without_duplicates`).
- Les requêtes d'une connexion du démon qui échoue avant d'ouvrir « Mes fichiers » ne sont pas
  comptées par `--stats` (son client est perdu avec elle) ; l'essai s'arrête de toute façon au
  premier `Offline`/`Error`.
- Le nombre de rafraîchissements de session du démon n'est pas reporté dans le rapport (il est
  dans ses lignes `Stats:`) ; `init` n'en a fait aucun.
- Un essai qui s'arrête en cours (`STOP`) laisse son `daemon-…` dans le dossier de test, à mettre
  à la corbeille à la main.

### Tickets mis à jour

`todo/024` (section « Hérité du ticket 023 »), `todo/026` (nouveau).
