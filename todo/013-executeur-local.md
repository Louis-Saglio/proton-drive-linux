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
