# 018 — IPC et CLI d'état : `status`, `filestatus`, `pause`/`resume`, `start`/`stop`, `reset`

Depends on: 017

## Objectif

Une CLI calquée sur `dropbox` qui interroge le démon par un socket Unix.

## Contexte

- `ARCHITECTURE.md` § 11 (commandes, sorties, codes de sortie).
- Note 09 § 7 (sorties exactes de `dropbox status`, `filestatus`, `start`, `stop`).

## Travail

1. Socket `$XDG_RUNTIME_DIR/pdrive/control.sock` (dossier 0700), contrôle `SO_PEERCRED` ; JSON par
   ligne ; requêtes `status`, `filestatus{paths}`, `pause`, `resume{allow_deletions}`, `reset`,
   `subscribe`. Les requêtes sont servies depuis l'instantané d'état publié par le fil de contrôle,
   sans bloquer sur un cycle en cours.
2. Agrégation d'état (fonction pure dans `pdrive-engine`) : `Up to date`, `Syncing N files`,
   `Paused`, `Offline`, `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)`,
   `Error: …`, `Not running`.
3. `filestatus` : `up to date`, `syncing`, `unsyncable (raison)`, `excluded`, `conflict`,
   `unwatched` (hors du dossier), alignement à la Dropbox ; un dossier est `syncing` si un
   descendant l'est.
4. `pdrive start` / `stop` : `systemctl --user start|stop pdrive.service` avec messages à la Dropbox
   (`Starting pdrive...` / `Done!`, `pdrive is already running!`, `pdrive daemon stopped.`).
5. `pdrive reset` : oublie l'état synchronisé (garde-fou levé par fusion non destructive). C'est
   aussi la sortie que proposent les erreurs d'ouverture de la base (ticket 012 :
   `SchemaMismatch`, `Damaged`) : `reset` doit savoir repartir d'une base qu'il ne peut pas lire,
   en la **déplaçant de côté** (`state.db` → `state.db.<date>.bak`, avec `-wal`/`-shm`), jamais en
   la supprimant, puis en recréant la configuration (`settings`) depuis ce qui reste lisible ou en
   demandant `pdrive init`.
6. `--json` pour `status` et `filestatus`.

## Critères d'acceptation

- Tests de bout en bout (démon de test + faux serveur) : chaque état est atteint et affiché ;
  `filestatus` sur fichier synchronisé, en cours, inapplicable, hors dossier, dossier parent d'un
  fichier en cours ; `pause`/`resume` ; suppressions retenues puis confirmées ; un autre UID ne peut
  pas se connecter (test du contrôle si faisable, sinon revue documentée) ; démon arrêté → `Not
  running`, code 3.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/{ipc.rs,cli.rs,daemon/}`, `crates/engine/src/status.rs`,
`crates/pdrive/tests/cli_status.rs`.

## Hérité du ticket 014

- Sources de `status` / `filestatus` : `Problem` (rapports `ReportUnsyncable`, échecs, chemins
  qui ne cessent de changer, fichiers illisibles) et `Outcome` de `sync_once`, la table `retry`
  (`load_failures` : chemin, tentatives, échéance, dernière erreur), `GuardedPlan::mass_deletion`
  (« N deletions need confirmation »). `pdrive resume --allow-deletions` correspond à
  `SyncOptions { deletions: DeletionAllowance::Confirmed }` (option `--allow-deletions` de
  `sync --once` aujourd'hui).

## Hérité du ticket 017

- L'état du démon existe (`daemon/mod.rs`, `enum Status` : `Starting`, `UpToDate`, `Syncing`,
  `Incomplete(n)`, `WaitingForConfirmation(n)`, `Offline(raison)`, `NeedsAttention(raison)`,
  `Error(raison)`), posé par `Control::set_status` et aujourd'hui seulement journalisé
  (`Status: …`). Le fil IPC le lira dans un instantané publié par le fil de contrôle
  (`Arc<Mutex<…>>`), avec les problèmes de la dernière exécution (`Control::reported`, déjà
  dédoublonnés) et la table `retry`.
- `Paused` n'existe pas encore : `pause`/`resume` sont un message de plus sur le canal du
  contrôle (`enum Message`), qui ne fait plus ni exécution ni sondage tant qu'il est en pause.
  `resume --allow-deletions` : une exécution avec `DeletionAllowance::Confirmed` (le démon passe
  toujours `AskFirst` aujourd'hui ; le journal renvoie à `sync --once --allow-deletions`, démon
  arrêté).
- Une requête IPC arrivant pendant une exécution longue (transfert) ne doit pas attendre : le
  fil IPC répond depuis l'instantané ; ce qui demande une action (pause, reprise) passe par le
  canal et est vu à la prochaine frontière (le `StopRequested` du démon montre comment une
  exécution s'arrête proprement à `BeforeIntent`).
- `Offline` couvre aujourd'hui toute panne qui arrête une exécution (`SyncError::Remote`) : la
  distinction « sans réponse » / « refus durable » (`Error: …`) demande une variante de plus dans
  les erreurs du port distant (`EventsError`, `ObserveRootError`, `ReadNodesError`…), le
  `SendError::Transport`/5xx contre le reste.
- `Status::Syncing` ne dit pas encore combien (`Syncing N files`) : le compte est celui des
  actions sautées ou à venir (fichiers en cours d'écriture, échecs en attente, marques distantes).

## Notes d'implémentation

Fait :

- **Moteur pur** (`crates/engine/src/status.rs`) : `headline(Overview) -> Headline` (priorités :
  pause, erreur, attention, hors ligne, suppressions à confirmer, travail en cours, démarrage,
  problèmes, à jour ; textes `Up to date`, `Syncing N files`, `Paused`, `Offline`,
  `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)`, `Synced, except N
  problems`, `Needs attention: …`, `Error: …`, `Starting...`, `Not running`) et
  `file_status(PathFacts) -> FileStatus` (`up to date`, `syncing`, `unsyncable (raison)`,
  `excluded`, `conflict`, `unwatched`, `doesn't exist`), `has_pending` (un dossier est `syncing`
  si un descendant l'est : `LocalPath` est désormais ordonné, les descendants suivent le dossier),
  `conflict_name::is_conflict_copy_name`. Faits en `enum` (`OnDisk`, `WorkLeft`, `NameShape`,
  `SyncedRow`), pas en booléens.
- **Orchestrateur** : `Report::Pending(paths)` à chaque cycle (chemins locaux du plan gardé) ;
  `Problem::about()` (chemin et raison pour `filestatus`).
- **Base** : `StateReader` (connexion en lecture seule, `is_synced` par l'index `synced_place`) ;
  `StateTransaction::forget_sync` ; `StateDb::set_aside` (base illisible déplacée de côté avec son
  WAL, jamais supprimée, réglages récupérés en lecture seule s'ils se lisent) ; prise du verrou
  sortie de `open` (`take_lock`) pour la partager.
- **IPC** (`crates/pdrive/src/ipc.rs`, `daemon/serve.rs`) : socket 0700, `SO_PEERCRED`, JSON par
  ligne (types `serde`), instantané publié par le contrôle, un fil par connexion, `subscribe` par
  `Condvar` (raccrochage détecté par `poll(RDHUP)` toutes les 5 s). Détails : ARCHITECTURE § 11
  « Posé au ticket 018 ».
- **CLI** (`crates/pdrive/src/cli.rs`) : `status [--json]`, `filestatus [--json] [chemin…]`,
  `pause`, `resume [--allow-deletions]`, `start`, `stop`, `reset` ; `Exit::NotRunning` (code 3).
- **Démon** : statut publié (et journalisé seulement quand l'état ou la raison change), pause
  (aussi hors connexion), confirmation des suppressions pour la seule exécution suivante, `reset`
  entre deux actions ; `RootUnwatched` (racine perdue) demande une exécution immédiate.
- **Tests** : `tests/cli_status.rs` (8 scénarios bout en bout, binaire + faux serveur +
  `XDG_RUNTIME_DIR` temporaire) : chaque état atteint et affiché (Not running/3, Synced except,
  Paused, Syncing N files, Offline, Error, Needs attention, Waiting, Up to date) ; `filestatus`
  sur fichier synchronisé, en cours, inapplicable (lien), copie de conflit, racine, dossier parent
  d'un fichier en cours, hors dossier (`..`, `/etc`), `.pdrive`, absent, `--json` ; pause pendant
  un envoi lent (réponse immédiate, l'envoi en cours finit, l'autre attend, pas de boucle) ;
  suppressions retenues puis confirmées ; `reset` démon en marche (les fichiers reviennent, aucune
  corbeille) et démon arrêté (base lisible, schéma 99, octets aléatoires) ; `start`/`stop` par un
  faux `systemctl` ; socket 0700, `SO_PEERCRED` du même UID, `subscribe` reçoit chaque changement,
  requête invalide → erreur sans couper la connexion. Unitaires : priorités des titres et des
  états, alignement à la Dropbox, protocole, lignes trop longues, `remove_socket` ne supprime qu'un
  socket, garde `PDRIVE_SYSTEMCTL`.

Choix :

- `filestatus` lit la ligne `synced` par une connexion **en lecture seule** propre à la requête
  plutôt que de copier tout l'arbre synchronisé dans l'instantané à chaque exécution (mémoire et
  temps sur 50 000 fichiers) ; le contrôle reste le seul écrivain (WAL : le lecteur ne bloque
  rien). ARCHITECTURE § 10 dit désormais « seul à écrire la base ».
- Un fichier sur le disque sans ligne `synced` et sans problème est `syncing`, jamais `up to
  date` ; un chemin en échec est `unsyncable (erreur)` et compte comme problème, pas comme travail
  en cours (sinon « Syncing 1 file » à vie pour un échec durable).
- `conflict` = nom de copie de conflit de pdrive (marqueur avec heure), synchronisée ou non : ce
  qui demande à l'utilisateur de regarder ; les conflits eux-mêmes sont résolus sur-le-champ.
- `excluded` = `.pdrive` à la racine en attendant les exclusions du ticket 019.
- `Needs attention: …` et `Synced, except N problems` sont gardés en plus des états du ticket (ils
  existaient au ticket 017 et disent quoi faire) ; `Offline` met sa raison sur la ligne suivante.
- `reset` réenregistre aussi le dossier local trouvé au chemin (identité, marqueur) : sinon les
  gardes « dossier remplacé / marqueur » n'auraient aucune sortie (`init` refuse une configuration
  existante). Il ne touche pas au dossier distant enregistré.
- `PDRIVE_SYSTEMCTL` (faux `systemctl` des tests) n'est accepté qu'avec `PDRIVE_API_URL`, comme
  `PDRIVE_DAEMON_TIMINGS`.
- Bug trouvé et corrigé en cours de route : une pause ou un reset arrivant pendant une exécution
  la stoppait, puis le contrôle relançait aussitôt une exécution (demandée par `look_again`) avant
  de lire le canal, elle-même stoppée par le drapeau encore levé : boucle de scans. Le contrôle
  sert maintenant la requête en attente avant toute exécution ; le test de pause pendant un envoi
  échoue sans la correction (vérifié).

Limites connues :

- Un autre UID ne peut pas être essayé sans `sudo` : la décision (`peer_allowed`) est testée, le
  dossier 0700 et la lecture de `SO_PEERCRED` le sont aussi ; revue : toute connexion passe par
  `serve::spawn`, qui ferme sans répondre si l'UID diffère ou est inconnu.
- `Offline` couvre encore toute panne distante qui arrête une exécution ; la distinction avec un
  refus durable (`Error`) est reportée au ticket 023 (noté dans le ticket).
- `Syncing N files` compte aussi les dossiers (créations, déplacements) et chaque relecture
  distante en attente ; un chemin d'un déplacement distant reste `syncing` jusqu'au cycle suivant
  s'il ne se relit pas en chemin local.
- `resume --allow-deletions` confirme les suppressions retenues *à la prochaine exécution* : si
  d'autres suppressions s'y ajoutent entre-temps, elles sont confirmées avec (le message dit le
  nombre vu au moment de la demande).
- Un argument non UTF-8 de `filestatus` est déclaré `unsyncable` par la CLI sans demander au
  démon (même hors du dossier synchronisé). Pas de limite au nombre de connexions simultanées (même
  utilisateur seulement).
- `subscribe` envoie une ligne à chaque changement de la vue, donc à chaque fichier terminé
  pendant une grosse synchronisation ; à lisser au besoin au ticket 021.

Essais réels : aucun. Ce ticket n'ajoute aucun appel à Proton (le socket, la pause et l'état sont
locaux ; `reset` mène à la fusion de première synchronisation, déjà essayée en réel au ticket 016) ;
l'essai réel du démon et de `status`/`filestatus` est le ticket 023.

Tickets mis à jour : 019 (exclusions dans `filestatus`, passage par le socket), 021 (`subscribe`
et la vue d'état), 023 (distinction `Offline` / `Error`, `XDG_RUNTIME_DIR`).
