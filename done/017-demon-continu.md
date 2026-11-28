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

## Notes d'implémentation

### Fait

- **`pdrive daemon [--session-file]`** (`crates/pdrive/src/daemon/mod.rs`) : un fil de **contrôle**
  (seul à toucher la base et les ports), un fil **inotify** et un fil **signaux**, reliés par un
  canal `mpsc`. Base ouverte (verrou d'instance) pour toute la vie du démon : `sync --once` échoue
  alors sur `another pdrive is already using…` (testé). `sync::recover` une fois au démarrage.
- **Ordonnancement pur** (`daemon/schedule.rs`, 9 tests unitaires) : exécution (`sync_once`) au
  démarrage, après 2 s de calme local (au plus 10 s après un premier changement), à l'échéance de
  ce qu'une exécution a laissé (`remote_dirty.due_at`, `retry.next_attempt_at`, jamais moins de
  2 s), 10 s après un scan qui « ne cessait de changer », toutes les 6 h (5 min sans surveillance
  complète) ; entre-temps, un **sondage** d'une page d'événements sans rien écrire toutes les
  30 s ±20 %, qui ne déclenche une exécution que si la page n'est pas vide. Hors ligne : seulement
  des sondages, 5 s × {1, 1, 2, 3, 5, 8, 13, 21…} plafonnés à 5 min, puis une exécution au retour.
  Veille : écart de plus de 30 s entre l'avance de l'horloge murale et celle de l'horloge
  monotone → sondage et exécution immédiats.
- **Runner** (`sync/mod.rs`) : `SyncOptions { deletions, retries, settling }`. `Retries::WhenDue`
  (démon) saute une action dont le sujet a une échéance `retry` future, et ses dépendantes ;
  `Retries::EveryRun` (`sync --once`, `SyncOptions::once`) garde l'ancien comportement.
  `settling` : les chemins qui ont eu un événement inotify depuis moins de 2 s ne sont pas
  envoyés (`Upload`, `UploadRevision`).
- **Lecture déchirée** (`local/fs.rs`, `DiskSource`) : à la fin du contenu, `statx` sur le même
  descripteur ; identité, taille, `mtime` ou `ctime` changés → la lecture échoue, l'envoi est
  abandonné **avant** sa validation (`SourceChanged` → replanifier). Avant, une écriture en place
  pendant la lecture donnait une révision distante mêlant deux versions (rattrapée au cycle
  suivant seulement).
- **inotify** (`local/watch.rs`, `rustix::fs::inotify` + `poll`, pas de nouveau crate) : une
  surveillance par dossier, sous-arbre des dossiers créés ou arrivés, resurveillance complète
  après un déplacement de dossier, un débordement ou le retour de la racine ; couverture publiée
  (`Complete`, `LimitReached`, `RootUnwatched`, `Unavailable`).
- **systemd** : `packaging/pdrive.service` (`Type=notify`, `Restart=on-failure`,
  `RestartPreventExitStatus=2`, `TimeoutStopSec=30`, `WantedBy=default.target`) ;
  `READY=1` / `STOPPING=1` par un datagramme de la bibliothèque standard (`daemon/systemd.rs`,
  chemin ou espace abstrait `@`). `SIGTERM`/`SIGINT` par `signal-hook` (seule dépendance
  ajoutée : un gestionnaire de signal demande de l'`unsafe`, interdit dans le workspace).
- **Journal** sur stderr, préfixes `<3>`/`<4>`/`<6>`/`<7>` (vérifié sur chaque ligne par un
  test), effets, problèmes nouveaux, changements d'état (`Status: …`) ; aucun secret (vérifié :
  jetons des deux sessions et mot de passe de clés absents du journal).
- **Faux serveur** : `FakeProton::stop` / `restart` (même port, même état ; une requête lue et
  pas encore servie reçoit 503).

### Défaut trouvé et corrigé

- **Le plancher de relecture d'un renouvellement reculait à chaque exécution** (`now + 3 s`,
  recalculé au début de chaque rafraîchissement) : `sync --once` ne le voyait pas (il dort 3 s
  dans le même rafraîchissement), mais un démon qui n'attend pas n'aurait **jamais** fini un
  `Refresh` contre Proton (miroir bloqué en `Resync`, suppressions retenues pour toujours ; le
  faux serveur, sans délai de relecture, ne le montrait pas). Le plancher est désormais ancré au
  moment où le curseur a été posé (`volume_state.renewed_at`, schéma 5, sans migration comme le
  veut le projet). Test `a_daemon_that_never_waits_still_ends_a_renewal_once_the_read_delay_is_over`
  (`remote_events.rs`), qui échoue avec l'ancien calcul (« the renewal never ends »).

### Tests

- `crates/pdrive/tests/daemon.rs` (le binaire, le faux serveur, `PDRIVE_DAEMON_TIMINGS`), 8 tests
  en ≈ 8 s, répétés 4 fois sans échec : création locale → distante et distante → locale,
  modification et renommage d'ailleurs, `READY=1`/`STOPPING=1`, arrêt propre ; fichier écrit en
  12 fois ou plus pendant que d'autres exécutions ont lieu → envoyé une seule fois, une seule
  révision, le fichier calme à côté envoyé entre-temps (le test échoue si la retenue est
  désactivée) ; faux serveur arrêté → `Status: Offline`, changements locaux pendant la panne,
  redémarrage → tout envoyé, rien supprimé ni mis à la corbeille ; `SIGTERM` pendant l'envoi d'un
  fichier de 3 blocs ralentis → arrêt forcé après la grâce, redémarrage → une seule révision,
  aucun doublon ; **débordement inotify réel** (démon gelé par `SIGSTOP`, plus de
  `max_queued_events` événements, `SIGCONT`) → « Local events were lost », le fichier créé après
  le débordement envoyé, et le dossier né pendant le débordement surveillé ensuite (seul inotify
  peut déclencher dans ce test) ; limite de surveillances simulée (`max_watches=1`) → avertissement
  et scans périodiques ; session absente → `Needs attention`, puis connexion dès qu'elle arrive ;
  délais de test refusés sans `PDRIVE_API_URL`.
- `it_runs_as_a_notify_unit_under_systemd_run` (`#[ignore]`) : lancé une fois sur cette machine
  sous `systemd-run --user --wait -p Type=notify` contre le faux serveur : **réussi** (le démarrage
  attend `READY=1`, le fichier est envoyé, `systemctl --user stop` termine l'unité avec succès).
- `remote_events.rs` : `Retries::WhenDue` (échec retenté seulement à son échéance, `sync --once`
  tout de suite), `settling` (fichier en cours d'écriture retenu, le reste envoyé) ;
  `local_fs.rs` : lecture déchirée détectée en fin de contenu.
- Aucun essai réel : le ticket n'en demande pas (le démon contre le vrai compte est le ticket 023).

### Choix

- **Rescan complet** à chaque exécution au lieu d'un rescan partiel des dossiers sales : la
  garantie d'instantané du ticket 012 (source et destination d'un déplacement, réexamen final) est
  tenue d'office, pour 0,2 s par 50 000 fichiers. inotify dit *quand* regarder et *quels* fichiers
  sont en cours d'écriture, jamais *ce qui* a changé. Rescan partiel au ticket 022 si la mesure le
  demande.
- **Pas de travailleurs ni de fil d'événements** (ARCHITECTURE § 10 revu) : les transferts passent
  un à un par le fil de contrôle (comme l'autorisait le ticket 014) ; un fil d'événements ne
  servirait à rien tant que le contrôle, seul écrivain, est occupé par le transfert. Repoussé au
  ticket 022 (noté).
- **Sondage sans écriture** : au repos, une requête par sondage (≈ 2 par minute), contre 2 et plus
  si chaque sondage était une exécution (relecture de la racine en plus).
- **Arrêt** : arrêt à la prochaine frontière `BeforeIntent`/`BeforeMirrorWrite` (l'action commencée
  finit et s'enregistre), puis fin forcée après 10 s de grâce ou au second signal ; sûr parce que
  chaque étape survit à un crash (§ 9), ce que le test `SIGTERM` exerce.
- **`READY=1` dès la base ouverte**, avant la connexion : une session absente ou un dossier
  démonté sont un état (`Needs attention`) que le démon attend, pas un démarrage raté que systemd
  relancerait en boucle.
- **Session perdue** : attente que le fichier de session change (relu toutes les minutes), jamais
  de rafraîchissement répété avec un jeton révoqué.
- **Délais de test** (`PDRIVE_DAEMON_TIMINGS`, y compris le délai de requête et le recul du client
  HTTP) acceptés seulement avec `PDRIVE_API_URL` : le faux serveur arrêté laisse une connexion
  gardée ouverte sans réponse (tiny_http continue de la lire et ignore `Connection: close`), le
  client attendrait sinon ses 60 s de délai de production.

### Limites connues

- Toute panne qui arrête une exécution est montrée `Offline` ; la distinction réseau / refus
  durable est notée au ticket 018. Un mot de passe de clés refusé est classé « session à
  remplacer » (attente du fichier).
- `Status` n'est que journalisé ; l'instantané pour l'IPC, `Paused`, `resume --allow-deletions`
  sont au ticket 018. Le démon passe toujours `DeletionAllowance::AskFirst` : une suppression de
  masse attend `sync --once --allow-deletions`, démon arrêté.
- Les marques de liens que le miroir ne suit pas encore (une création distante annoncée, pas encore
  relue après le délai de relecture) ne retiennent pas `Up to date` : contre Proton, le statut peut
  dire « à jour » quelques secondes avant le téléchargement, que l'exécution programmée à
  l'échéance fait.
- Chaque écriture locale de pdrive (téléchargement publié) produit un événement inotify et une
  exécution de plus, sans effet (deux requêtes contre Proton par rafale).
- Les horaires unix de la base (`due_at`, `next_attempt_at`) suivent l'horloge murale : une horloge
  qui recule d'une heure retarde d'autant ces échéances (le réveil, lui, est détecté).
- La sortie de veille n'est testée que par sa fonction pure (`woke_up`) : une suspension ne se
  simule pas dans un test.
