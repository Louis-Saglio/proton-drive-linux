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
