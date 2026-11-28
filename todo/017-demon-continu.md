# 017 — Démon continu (`pdrive daemon`) et unité systemd

Depends on: 015

## Objectif

Synchroniser en continu : changements locaux détectés par inotify, distants par les événements,
reprise propre après coupure réseau, veille, arrêt et redémarrage ; lancé par `systemd --user`.

## Contexte

- `ARCHITECTURE.md` § 7.1, § 10.
- Note 12 § 4.1 (B271 : sortie de veille), § 4.2 (B70, B98 : fichiers en cours d'écriture).
- Note 07 § 7.6–7.7 (backoff par nœud, hors-ligne, pause).

## Travail

1. Threads (§ 10) : contrôle (seul écrivain de la base, boucle déterministe pilotée par messages et
   minuteries), inotify, événements, travailleurs (4), canal `std::sync::mpsc`.
2. inotify : surveillance par dossier, ajout à la création, `IN_Q_OVERFLOW` → rescan complet ;
   limite `max_user_watches` atteinte → scans périodiques + avertissement ; rescan complet au
   démarrage et toutes les 6 h.
3. Stabilité avant envoi (2 s sans événement, deux `stat` concordants) ; détection de lecture
   « déchirée » après envoi.
4. Hors-ligne : passage à `Offline` sur absence de réponse, sondage 5 s → 5 min ; sortie de veille
   (saut entre horloges monotone et murale) → interrogation immédiate et rescan ; aucune déduction
   sur une panne. Backoff par élément en échec.
5. systemd : `packaging/pdrive.service` (`Type=notify`, `Restart=on-failure`,
   `WantedBy=default.target`), `READY=1`/`STOPPING=1` par `$NOTIFY_SOCKET`, arrêt propre sur
   `SIGTERM` (intentions conservées). Trousseau verrouillé ou session absente : attente et nouvel
   essai, état `NeedsAttention`.
6. Journalisation sur stderr avec préfixes de niveau `sd-daemon`, sans aucun secret.

## Critères d'acceptation

- Tests du démon (binaire, faux serveur, dossiers temporaires, horloges et délais réduits par
  configuration de test) : un fichier créé localement apparaît à distance ; un fichier créé à
  distance apparaît localement ; un fichier écrit en plusieurs fois n'est envoyé qu'une fois stable ;
  faux serveur arrêté puis relancé → `Offline` puis reprise sans perte ; `SIGTERM` pendant un envoi
  → redémarrage et convergence ; débordement inotify simulé → rescan.
- Le démon démarre sous `systemd-run --user --wait` dans un test `#[ignore]` (si disponible),
  sinon documenté.
- `./gate.sh` vert.

## Hérité du ticket 012

- Le scan complet (`local::scan::scan`) ne rend qu'un **instantané** : chaque dossier relu à la fin
  doit être tel qu'il a été lu, sinon l'arbre est reparcouru (3 fois) puis `KeptChanging`. Sur un
  arbre où l'utilisateur travaille sans cesse, le démon doit réessayer avec un délai (et le dire
  dans `status`), jamais se contenter d'une observation déchirée.
- Un **rescan partiel** (les dossiers marqués sales par inotify) n'a pas cette garantie d'office :
  un fichier qui sort d'un dossier rescanné vers un dossier non rescanné disparaît de la vue.
  Règle à tenir : tout dossier source **et** destination d'un `IN_MOVED_FROM`/`IN_MOVED_TO` est
  rescanné dans le même passage, avec le même contrôle final (réexamen de chaque dossier lu), et un
  événement reçu pendant le passage le recommence ; à défaut, scan complet.
- Le démon tient la base ouverte (`StateDb`, verrou d'instance) pendant toute sa vie : les
  commandes de diagnostic qui l'ouvrent échouent alors sur `Locked`, ce qui est voulu.

## Fichiers concernés

`crates/pdrive/src/daemon/`, `crates/pdrive/src/local/watch.rs`, `packaging/pdrive.service`,
`crates/pdrive/tests/daemon.rs`.

## Hérité du ticket 014

- Le cycle existe (`sync::sync_once` : observer → gardes → réconcilier → exécuter, jusqu'au
  repos) ; le démon le rappelle sur événement au lieu de s'arrêter. `sync::recover` (nettoyage de
  `.pdrive/tmp/`, journal d'intentions, chemins à hacher au premier scan : `Recovery::verify`) se
  fait **une fois** au démarrage du processus, avant tout cycle.
- La table `retry` est remplie (`record_failure` avec `next_attempt_at`, effacée au succès) mais
  `sync --once` ne lit pas l'échéance (il réessaie à chaque exécution, jamais deux fois dans la
  même) : le démon doit sauter une action dont le sujet (`retry_subject`) a une échéance future,
  et ses dépendantes.
- Un sujet replanifié 3 fois dans une exécution est abandonné jusqu'à la suivante
  (`MAX_REPLANS`) : pour le démon, « jusqu'au prochain événement sur ce chemin ».
- `Report` (`Effect`, `Problem`) est le flux à publier dans l'instantané d'état ; `Outcome`
  (`UpToDate`, `Incomplete`, `WaitingForConfirmation`, `Stopped(RootProblem)`) donne l'état
  publié. `SyncError::SignedOut` → `NeedsAttention` (session).
- Les transferts sont faits dans le fil du cycle, un à la fois ; les travailleurs (§ 10) sont à
  introduire ici ou au ticket 022.

## Hérité du ticket 015

- Le rafraîchissement du miroir (`sync/remote_mirror.rs::refresh`) est appelé au début de chaque
  cycle ; il lit toutes les pages disponibles puis tout ce qui est dû. Le démon l'appellera sur
  sa minuterie d'événements (30 s ±20 %, note 10 § 10.7 ; tirage immédiat au réveil ou au retour
  du réseau) au lieu de la seule entrée de cycle, et reprendra les marques dont l'échéance arrive
  (`DirtyLine::due_at`, absences à confirmer à 30 s, patience de 15 min) sans attendre un
  événement.
- `Clock::wait_until` : `sync --once` attend le délai de relecture (3 s contre Proton) dans le
  rafraîchissement. Le démon ne doit pas bloquer son fil de contrôle : programmer une minuterie
  à `due_at` à la place.
- Une panne du flux (délai, 429, 5xx) ou d'une relecture arrête aujourd'hui l'exécution
  (`SyncError::Remote`), rien n'étant écrit : le démon en fera un état `Offline` avec le recul du
  § 10 (× {1, 1, 2, 3, 5, 8, 13}, `Retry-After`), sans resynchronisation sur simple silence.
  `SyncError::VolumeUnavailable` (2501) → `NeedsAttention`, rien supprimé.
- Une page `More` qui ne fait pas avancer le curseur arrête la lecture des pages pour ce cycle
  (pas de boucle) : le démon réessaie au tirage suivant.
- `Problem::RemoteStillChecking(n)` dit qu'il reste des changements distants à confirmer : à
  publier dans `status` (« Syncing » plutôt que « Up to date »).

## Hérité du ticket 016

- Mesures réelles (`pdrive sync --once --stats`) : un cycle sans changement coûte 11 requêtes
  (identité, clés, « Mes fichiers », dossier de test, chemin du dossier synchronisé, relecture de
  la racine, une page d'événements) ; le démon, qui garde sa session et ses clés ouvertes, ne
  paiera que la relecture de la racine et la page d'événements par tirage.
- Une exécution qui écrit attend deux fois le délai de relecture (6 s) : l'écho de ses propres
  écritures arrive au cycle suivant et ses marques attendent 3 s de plus. Le démon ne doit pas
  bloquer pour cela : minuterie à `due_at` (déjà noté au ticket 015).
- Sur le vrai serveur, tous les événements étaient dans le flux en moins d'une seconde environ
  et toute relecture par ID immédiatement fraîche : la cadence de 30 s ±20 % du flux domine la
  latence perçue, pas le délai de relecture.
- `ApiClient::traffic()`, `ProtonDrive::events_read()` et l'attente de l'horloge sont les
  compteurs à publier dans l'instantané d'état (diagnostic, `pdrive status --verbose` si besoin).
