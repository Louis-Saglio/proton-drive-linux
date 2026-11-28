# 019 — Synchronisation sélective : `pdrive exclude add|remove|list`

Depends on: 018

## Objectif

Exclure des dossiers à la Dropbox : un dossier exclu reste dans le nuage et quitte le disque ; une
exclusion ne produit jamais de suppression distante.

## Contexte

- `ARCHITECTURE.md` § 6.5.
- Note 12 § 4.1 (B197 : ajouter un motif d'exclusion mettait la copie distante à la corbeille).
- Note 09 § 7 (sorties de `dropbox exclude`).

## Travail

1. Table `exclusion`, états `RemovingLocal` → `Active` ; reprise après crash entre les étapes.
2. `exclude add` : refus si le sous-arbre local n'est pas entièrement synchronisé (message clair) ;
   sinon transaction (exclusion + oubli des lignes `synced` du sous-arbre), puis dossier local vers la
   corbeille XDG.
3. Nœuds exclus : ni scannés, ni téléchargés, événements ignorés ; dossier local recréé sous un nom
   exclu → « selective sync conflict », ni envoyé ni supprimé.
4. `exclude remove` : téléchargement du sous-arbre, fusion si un dossier local de même nom existe.
5. Sorties : `Excluded:` + chemins triés, `No directories are being excluded.`,
   `No longer excluded:` ; chemins relatifs à la racine, dossiers uniquement.

## Critères d'acceptation

- Tests : add/list/remove ; add sur un sous-arbre avec un fichier non envoyé → refus, rien
  supprimé ; crash entre les deux étapes de add → reprise ; propriété (générateurs du ticket 011
  étendus) : aucune séquence d'exclusions et de changements ne produit de mise à la corbeille
  distante dans un sous-arbre exclu.
- `filestatus` d'un chemin exclu → `excluded`. `./gate.sh` vert.

## Fichiers concernés

`crates/engine/src/`, `crates/pdrive/src/{sync/,cli.rs,ipc.rs,state.rs}`.

## Hérité du ticket 018

- `filestatus` est décidé par `pdrive_engine::status::file_status` sur des `PathFacts` ;
  aujourd'hui seul `.pdrive` à la racine donne `Place::Reserved` → `excluded`
  (`daemon/serve.rs::place_of`). Une exclusion active doit y conduire aussi (un chemin sous un
  dossier exclu), et `FileStatus::Excluded` existe déjà. L'instantané (`serve::Snapshot`) est le
  lieu des exclusions si `filestatus` doit les voir sans lire la base ; sinon `StateReader` (lecture
  seule) peut lire la table `exclusion`.
- `exclude add|remove` passeront par le socket comme `reset` : drapeau `hold` puis message au
  contrôle, servi avant toute exécution (`Control::hold_while_paused`), réponse au client une fois
  fait ; démon arrêté : directement sur la base (voir `cli::reset`).
