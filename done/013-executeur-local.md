# 013 — Exécuteur local : écritures atomiques, corbeille XDG, copies de conflit

Depends on: 012

## Objectif

Appliquer au disque les actions locales du plan sans jamais perdre de données : publication
atomique d'un téléchargement, remplacement d'une version sans fenêtre de course, copies de conflit,
suppressions vers la corbeille XDG.

## Contexte

- `ARCHITECTURE.md` § 8 (préconditions, écritures atomiques, corbeilles), § 9 (nettoyage au
  démarrage).
- Note 07 § 7.4 (téléchargement du client Windows : temporaire caché, renommage sans remplacement).
- Note 12 § 4.1 (B39, B42, B49, B213, B302 : plans périmés, `O_EXCL`, échecs de suppression).
- Spécification freedesktop de la corbeille (`$XDG_DATA_HOME/Trash/{files,info}`, `.trashinfo`,
  `$topdir/.Trash-$uid`).

## Travail

1. Port `LocalFs` (dans `pdrive`, besoins actuels uniquement) et son implémentation réelle :
   - `publish_new(temp, cible)` : `renameat2(RENAME_NOREPLACE)` ; cible apparue → erreur typée
     (le moteur fera une copie de conflit) ;
   - `replace(temp, cible, attendu)` : `RENAME_EXCHANGE`, contrôle de l'ancien contenu sorti contre
     l'attendu, suppression s'il correspond, sinon copie de conflit ;
   - `rename_to_conflict_copy`, `create_dir`, `move` (préconditions d'identité), `trash` (corbeille
     XDG avec `.trashinfo` ; corbeille du système de fichiers de la racine si différent du dossier
     personnel) ;
   - `fsync` des dossiers après chaque renommage ; fichiers temporaires dans `.pdrive/tmp/` (0700).
2. Nettoyage au démarrage : contenu de `.pdrive/tmp/` → les fichiers « sortis » vers la corbeille
   XDG, les téléchargements partiels supprimés.
3. Implémentation en mémoire de `LocalFs` pour les tests de l'orchestrateur (ticket 014).
4. Ligne `audit` pour chaque mise à la corbeille et chaque copie de conflit.

## Critères d'acceptation

- Tests (dossiers temporaires, corbeille XDG dans un `XDG_DATA_HOME` temporaire) : publication sur
  cible apparue → refus, rien écrasé ; remplacement alors que le fichier a été modifié juste avant
  (simulé entre préparation et échange) → l'édition est conservée en copie de conflit ; mise à la
  corbeille → fichier et `.trashinfo` corrects (chemin d'origine encodé, date) ; deux fichiers de
  même nom mis à la corbeille → pas d'écrasement dans la corbeille ; nettoyage au démarrage.
- Aucun appel à `remove_file`/`remove_dir_all` hors de `.pdrive/tmp/` dans le code de production
  (vérifié par un test qui grep le source, ou par revue documentée).
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/local/{mod.rs,fs.rs,trash.rs,memory.rs}`, `crates/pdrive/src/state.rs`.

## Hérité du ticket 010

Sémantique des actions locales du plan (`pdrive_engine::Action`) :
- `Download` / `CreateLocalFolder` : destination libre (`RENAME_NOREPLACE`) ; la ligne écrite est
  `RowRef::New` (nouvelle) ou `RowRef::Existing(id)` (réécrite : nouvelle identité locale), à la
  place `place` — qui peut être un nom caché `.pdrive-swap-N-…` quand une autre ligne tient encore
  le nom : ce n'est pas le nom sur le disque, c'est l'état transitoire de la ligne.
- `DownloadRevision` : remplacement par `RENAME_EXCHANGE` contre l'état attendu (`expected`).
- `MoveLocal` : contrôle de l'identité (`LocalExpectation`) ; la place n'est écrite dans la ligne
  que si `completes` vaut `Completion::Records(place)`.
- `TrashLocal` : corbeille XDG, puis suppression des lignes `forgets` (toutes, même transaction).
  Pour un dossier, revérifier juste avant que son contenu n'a pas changé depuis le scan (le moteur
  ne porte que l'identité du dossier).
- `RenameLocalToConflictCopy` : nom créé sans écraser ; avec `sets_aside: Some(id)`, la ligne `id`
  passe en `LocalFileBinding::SetAside` **dans la transaction qui clôt l'intention** ; à la reprise,
  une intention de ce type dont la cible existe avec l'identité attendue enregistre la mise de côté
  (ARCHITECTURE § 9).
- Les tests de l'exécuteur peuvent réutiliser les scénarios du moteur : l'exécuteur strict de
  `crates/engine/tests/common/mod.rs` dit, action par action, ce qui est attendu.

## Hérité du ticket 012

- La table `audit` n'existe pas encore : l'ajouter au `SCHEMA` de `crates/pdrive/src/state.rs` et
  incrémenter `SCHEMA_VERSION` (une base de la version 1 est alors refusée, jamais migrée :
  acceptable, rien n'est publié). Mêmes conventions : `STRICT`, une erreur par fonction,
  écriture par `StateTransaction`.
- Lignes `synced` : `StateTransaction::insert_synced` (la base choisit l'id, jamais réutilisé)
  pour `RowRef::New`, `replace_synced` pour `RowRef::Existing`, `delete_synced` (dans n'importe
  quel ordre pour un sous-arbre : la clé étrangère du parent est vérifiée au `commit`). La place
  unique est vérifiée **à chaque instruction** : dans une transaction, supprimer les lignes
  `forgets` avant d'écrire la ligne qui reprend leur place.
- Intentions : `record_intent` (transaction à elle seule, **avant** l'effet), `close_intent` dans
  la transaction qui écrit le résultat. `IntentKind::RenameLocalToConflictCopy` porte déjà la copie,
  son identité attendue et la ligne mise de côté pour la reprise.
- Le scan (`local::scan`) lit les dossiers par descripteur, sans suivre les liens ; l'exécuteur
  devrait faire de même pour ses préconditions (`openat` relatif au parent avec `O_NOFOLLOW`,
  `statx`), plutôt que des chemins absolus résolus à chaque appel.

## Notes d'implémentation

### Fait

- **Port `LocalFs`** (`crates/pdrive/src/local/mod.rs`) : `scan`, `create_temp` /
  `discard_temp` (type associé `Temp: Write`), `publish_new`, `replace`,
  `rename_to_conflict_copy`, `create_dir`, `move_node`, `trash`, `clean_temporaries`. Une erreur
  par méthode, aux variantes qui disent à l'orchestrateur « replanifier » (`Taken`,
  `SourceChanged`, `ParentChanged`, `TargetChanged`, `Changed`, `Reserved`) ou « réessayer »
  (`Io`), et pour la corbeille `NoTrash` (l'élément reste, jamais supprimé à la place). Valeurs
  rendues pour la base et l'audit : `LocalFileState` publié, `Replaced { state, previous }`,
  `Trashed { trashed_as }`, `Cleanup { removed_partial, trashed, stuck }`.
- **`DiskFs`** (`local/fs.rs`) : chemins parcourus depuis le descripteur de la racine avec
  `O_NOFOLLOW | O_DIRECTORY`, même périphérique et pas de racine de montage exigés à chaque
  dossier, `.pdrive/` refusé ; préconditions `statx` sans suivre les liens juste avant l'effet ;
  `renameat2` `NOREPLACE` / `EXCHANGE`, `fsync` de chaque dossier touché, du contenu avant son
  nom. `replace` : la cible doit être un fichier ; temporaire renommé `swap-<hex>-<nom>` avant
  l'échange (après un crash, `swap-` = à la corbeille, `part-` = à supprimer, sans ambiguïté) ;
  version sortie comparée à l'attendu → supprimée, ou copie de conflit à côté (nom de
  `conflict_copy_name`, noms du dossier relus, nom suivant si pris), ou corbeille XDG, ou laissée
  dans `.pdrive/tmp/`. L'état du nouveau fichier est lu sur son descripteur **avant** qu'il prenne
  son nom (une édition juste après n'est jamais enregistrée comme le contenu téléchargé).
- **Corbeille XDG** (`local/trash.rs`) : choix corbeille personnelle / `$topdir/.Trash/$uid` /
  `$topdir/.Trash-$uid` selon le système de fichiers ; `.trashinfo` `O_EXCL` écrit et `fsync`
  avant le renommage `NOREPLACE` dans `files/` ; noms `NOM`, `NOM.2`… ; `Path=` encodé
  (RFC 3986), relatif à `$topdir` pour une corbeille de `$topdir` ; `DeletionDate=` heure locale
  fournie par l'appelant.
- **Instantané d'un dossier à mettre à la corbeille** : `TrashExpectation::for_action` (pur,
  depuis l'observation du plan) ; relu par descripteurs juste avant l'effet, doit être identique
  (identités, signatures, chemins). Refusé d'avance si un nom non UTF-8 ou un dossier illisible
  s'y trouve.
- **Nettoyage au démarrage** : `part-*` supprimés, `swap-<hex>-<nom>` à la corbeille sous `<nom>`,
  tout autre nom à la corbeille aussi.
- **`MemoryFs`** (`local/memory.rs`) : même contrat, prouvé par les mêmes scénarios
  (`tests/local_fs.rs` : 16 scénarios lancés sur le disque et en mémoire), plus deux crochets
  pour 014 : `interfere_before_next_effect` (changement entre précondition et effet) et
  `fail_next_effect`.
- **Table `audit`** (`state.rs`, `SCHEMA_VERSION` 1 → 2) : `record_audit`, `prune_audit`,
  `load_audit`, rétention 90 jours (`AUDIT_RETENTION_SECONDS`), forme vérifiée par la base.
- **Aucune suppression hors `.pdrive/tmp/`** : `tests/no_deletion.rs` lit les sources de
  production et exige que tout appel destructeur (`remove_file`, `remove_dir*`, `unlinkat`,
  `rmdir`, troncature…) soit dans l'une de trois fonctions, chacune limitée à ce qu'elle doit
  atteindre : `DiskFs::remove_temporary` (`unlinkat` sur le descripteur de `.pdrive/tmp/`),
  `XdgTrash::release_reservation` (le `.trashinfo` que l'appel vient de créer) et `remove_part`
  (le `.pdrive-part` de `pdrive get`, créé `O_EXCL` par le même processus : `PartFile` a été
  ramené à ce seul point de suppression).
- Critères d'acceptation, chacun sur le disque et en mémoire : publication sur cible apparue →
  `Taken`, rien d'écrasé, temporaire supprimé ; remplacement après édition en place **et** après
  enregistrement atomique d'un éditeur (nouvel inode) → l'édition conservée en copie de conflit
  (numérotée si le premier nom est pris), le nouveau contenu en place ; en mémoire, édition
  injectée exactement entre le contrôle et l'échange → même résultat ; corbeille → fichier et
  `.trashinfo` exacts (chemin encodé avec espace, `é`, `%`, date, mode 0600) ; deux fichiers de
  même nom → `same.txt` et `same.txt.2`, contenus intacts ; dossier modifié depuis le scan →
  refusé, intact ; nettoyage au démarrage. Mutants vérifiés à la main : `NOREPLACE` retiré de la
  publication, ou contrôle de la version sortie court-circuité → 3 scénarios disque échouent.

### Choix

- `scan` fait partie du port : l'orchestrateur de 014 doit pouvoir tourner entièrement sur
  `MemoryFs`. Les primitives du scan (`Facts`, `statx_at`, `open_folder`, `list_folder`,
  `HashPolicy::wants`) sont passées `pub(crate)` pour être réutilisées, pas dupliquées.
- Pas de contrôle de contenu **avant** l'échange d'un `replace` (seulement « c'est un fichier ») :
  une édition faite pendant le téléchargement donne directement le résultat que le moteur aurait
  planifié (version distante à sa place, édition locale en copie de conflit), sans cycle ni
  téléchargement perdu.
- `rename_to_conflict_copy` refuse un nom pris au lieu d'en choisir un autre : l'intention a
  enregistré ce nom-là pour la reprise (ARCHITECTURE § 9).
- La date de `DeletionDate` est un `ConflictTime` passé par l'appelant (accesseurs ajoutés au
  moteur) : le port reste sans horloge, l'heure locale se décide une fois au ticket 014.
- `rustix` reçoit la fonctionnalité `process` (`getuid`, pour `.Trash-$uid`) : pas de nouvelle
  crate, `Cargo.lock` inchangé.
- Le nom d'un reste `swap-…` mis à la corbeille au démarrage est celui de la cible, mais son
  `Path=` est sa place réelle (`.pdrive/tmp/…`) : le chemin complet d'origine n'est pas connu à
  ce moment, et un `Path=` inventé restaurerait ailleurs.

### Limites connues

- La fenêtre entre la précondition et l'effet n'est pas fermée (microsecondes) : un nœud remplacé
  pile à ce moment serait déplacé ou mis à la corbeille à la place de l'autre — rien n'est perdu
  (la corbeille est restaurable, le scan suivant voit l'état réel). Un fichier ajouté à un
  dossier pendant sa mise à la corbeille part avec lui (testé en mémoire).
- Une application qui garde un fichier ouvert et y écrit **après** l'échange écrit dans la
  version sortie, supprimée si elle était conforme à l'attendu au moment du contrôle (limite de
  tout remplacement par renommage).
- Le `mtime` d'un fichier téléchargé est l'heure de son écriture (celui de Proton n'est pas
  appliqué : non demandé ; à ajouter si Louis le souhaite).
- Pas de cache `directorysizes` dans la corbeille (facultatif dans la spécification).
- La corbeille de `$topdir` n'est testée qu'avec un dossier temporaire tenant lieu de `$topdir`
  (aucun second système de fichiers n'est montable sans sudo) ; le choix entre corbeille
  personnelle et `$topdir` dépend du périphérique, testé pour le cas « même système ».

### Essais réels

Aucun : ce ticket ne touche que le disque local (aucun appel à Proton). Les essais réels de la
synchronisation viennent avec le ticket 016.

### Documents mis à jour

`ARCHITECTURE.md` § 5 (table `audit`), § 8.2 (port `LocalFs`, `DiskFs`, `MemoryFs`, garde des
suppressions, limites), § 8.3 (corbeille XDG), § 9 (nettoyage au démarrage), § 15 (double en
mémoire) ; `todo/014` : section « Hérité du ticket 013 » (correspondance action par action,
lignes `audit`, démarrage, `SCHEMA_VERSION` à 3 pour `retry`).
