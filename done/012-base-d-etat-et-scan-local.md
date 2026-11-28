# 012 — Base d'état SQLite et scan local

Depends on: 010

## Objectif

Persister l'état synchronisé, le miroir distant et le journal d'intentions dans SQLite avec des
transactions sûres, et observer le dossier local de façon complète et honnête (présent / absent
prouvé / inconnu).

## Contexte

- `ARCHITECTURE.md` § 5 (schéma), § 6.1–6.2, § 7.1, § 9.
- Note 12 § 4.1 (B55, B196, B217, B221 : scans incomplets lus comme suppressions), B229
  (`synchronous=FULL`), B216 (ne jamais recréer en silence une base endommagée).

## Travail

1. Module `state` dans `pdrive` : ouverture (`$XDG_STATE_HOME/pdrive/state.db`, 0600, WAL,
   `synchronous=FULL`, `foreign_keys=ON`), verrou d'instance `flock`, schéma § 5 créé à l'ouverture
   (une version de schéma différente → erreur explicite demandant `pdrive reset`, jamais de
   suppression silencieuse), lecture/écriture des tables, transactions explicites, conversion vers
   et depuis les types de `pdrive-engine`.
2. Module `local::scan` : parcours de la racine sans suivre les liens, sans traverser d'autre
   système de fichiers ; pour chaque entrée : type, `dev`/`ino`, `nlink`, taille, `mtime_ns`,
   `ctime` ; noms non UTF-8 et types spéciaux signalés inapplicables ; dossier illisible →
   `Unknown(raison)` pour son sous-arbre seulement ; racine illisible → erreur ; `.pdrive/` ignoré ;
   SHA-1 calculé à la demande en flux (seulement si la signature rapide a changé).
3. Marqueur de racine `.pdrive/root-id` (identifiant aléatoire enregistré dans `settings`) et
   vérification d'identité de la racine (garde § 6.7).

## Critères d'acceptation

- Tests (dossiers temporaires) : aller-retour de chaque table ; transaction annulée → rien écrit ;
  deux ouvertures simultanées → la seconde échoue sur le verrou ; base de schéma différent → erreur
  explicite, base intacte.
- Scan : arbre avec lien symbolique, FIFO, nom non UTF-8, dossier sans droit de lecture (`chmod
  000`) → chaque cas classé correctement, le dossier illisible est `Unknown` et le reste est
  `Complete` ; renommage d'un fichier entre deux scans → même `ino`.
- Scan de 50 000 fichiers (générés en test « lent », `#[ignore]` si > 10 s) : durée et mémoire notées.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/Cargo.toml` (rusqlite, rustix), `crates/pdrive/src/{state.rs,local/scan.rs}`.

## Hérité du ticket 010

- Types à persister et à produire : ceux de `pdrive_engine::model`. Ligne `synced` d'un fichier :
  soit liée (`LocalFileBinding::Bound` : `dev`, `ino`, taille, `mtime` en secondes **et**
  nanosecondes), soit **mise de côté** (`SetAside`, sans identité locale) ; `sha1`, `revision_id`.
- Contrat de `LocalObservation::new` : entrées **en préordre** (parent avant enfants), la racine
  n'est pas une entrée (racine illisible → erreur du scan), `.pdrive` à la racine jamais listé,
  noms non UTF-8 en `LocalName::NotUtf8`, types spéciaux et points de montage en `Unsupported`,
  dossier illisible en `Folder(Unknown(raison))` sans ses enfants, `HardLinks::Multiple` si
  `nlink > 1`. SHA-1 : calculé quand la signature diffère de celle de `synced` pour le même inode
  **ou** quand le plan précédent l'a demandé (`Plan::hash_requests`, chemin et état attendu) ;
  sinon `None` (le moteur demande ce qui lui manque).
- `RemoteObservation::new(racine, nœuds, disparus)` : chaque nœud disparu porte sa preuve
  (`RemoteGone`) ; un nœud absent sans preuve n'est jamais une suppression.

## Notes d'implémentation

### Fait

- **`crates/pdrive/src/state.rs`** : `StateDb::open(dossier)` — dossier 0700, verrou `flock` non
  bloquant sur `lock` pris avant tout (`Locked` pour une seconde instance), `state.db` créé 0600
  par nous (les `-wal`/`-shm` de SQLite prennent ce mode, testé), puis lecture seule de
  `application_id` (« pdrv »), `user_version` (`SCHEMA_VERSION` = 1) et `quick_check` : fichier vide
  → schéma créé dans une transaction ; autre version → `SchemaMismatch` (message qui demande
  `pdrive reset`) ; autre application → `NotPdrive` ; fichier corrompu → `Damaged` ; dans les trois
  cas, la base reste **octet pour octet** ce qu'elle était (testé, pages écrasées comprises). Puis
  WAL, `synchronous=FULL`, `foreign_keys=ON`, chacun relu. `state_directory` (XDG, pure).
  Écritures par `StateTransaction` (`BEGIN IMMEDIATE`, rien d'écrit sans `commit`). Tables
  `settings`, `synced`, `remote_node`, `volume_state`, `intent` (+ `intent_local`,
  `intent_remote`), `STRICT`, avec la forme de chaque sorte de ligne en `CHECK` ; conversions vers
  et depuis `pdrive_engine` (`SyncedTree` validé au chargement, `remote_observation` pure).
- **`crates/pdrive/src/local/scan.rs`** (`local.rs` devient `local/mod.rs`) : `scan(racine,
  &HashPolicy)` par descripteurs et `statx`, sans suivre de lien, sans traverser de montage
  (`dev` ou `STATX_ATTR_MOUNT_ROOT`), entrées en préordre, `.pdrive` ignoré à la racine seulement,
  noms non UTF-8, liens, FIFO, sockets, périphériques classés ; dossier illisible → `Unknown` pour
  lui seul ; racine absente / pas un dossier / illisible → erreur. SHA-1 en flux selon la règle du
  ticket 010 (signature différente de `synced` pour le même inode, ou demande du plan).
  `create_root_marker` (`.pdrive/root-id`, 128 bits, `O_EXCL`, `fsync`) ; marqueur et identité de
  la racine lus par le descripteur du scan → `LocalScan::root_state()` pour `check_roots`.
- Tests : `tests/state.rs` (12 : aller-retour de chaque table et après réouverture, réécriture,
  suppression, ids jamais réutilisés, contraintes, état incohérent signalé et intact, transaction
  abandonnée, intentions, conversion du miroir, verrou, version de schéma, autre application,
  fichier quelconque, pages endommagées), `tests/scan.rs` (8 : chaque sorte d'entrée, `chmod 000`
  et `r--` → `Unknown` seuls, renommage → même inode, hachage à la demande, gros fichier en flux,
  fichier illisible rapporté, racines en erreur, marqueur et garde, arbre profond, **course**),
  `tests/scan_large.rs`, tests unitaires (classification, inode vu deux fois, `.pdrive`).

### Choix

- **Un instantané ou rien.** En écrivant le scan, un vrai risque est apparu : un fichier déplacé
  pendant le scan d'un dossier pas encore lu vers un dossier déjà lu n'est dans aucune liste, et
  le moteur le lirait comme supprimé (son dossier synchronisé est `Complete`) → corbeille Proton
  puis renvoi comme nouveau fichier. Correction : chaque dossier n'est retenu que s'il n'a pas
  changé pendant sa lecture, et **à la fin, chaque dossier lu est réexaminé** (identité, `mtime`,
  `ctime`) : s'ils sont tous inchangés, il existe un instant où l'arbre entier était exactement
  l'observation. Sinon l'arbre est reparcouru (3 fois, hachages en cache), puis
  `ScanError::KeptChanging` : jamais d'observation déchirée. Le test de course (un fichier qui va
  et vient entre deux dossiers pendant 200 scans) **tue le mutant** sans contrôle final (fichier
  perdu dès la première salve) et passe avec (≈ 100 instantanés, ≈ 100 refus, sur 4 exécutions).
  Cela repose sur la précision des horodatages de dossier : les noyaux récents (≥ 6.13, ici 7.2)
  donnent un `ctime` fin après une lecture par `statx` (horodatages « multigrain » d'ext4, xfs,
  btrfs, tmpfs) ; sur un noyau ancien, deux changements dans le même tic d'horloge peuvent
  échapper au contrôle.
- Tables **reportées au ticket qui les remplit** (YAGNI, leur forme dépend de ses décisions) :
  `audit` (013), `retry` (014), `remote_dirty`/`folder_scan` (015), `exclusion` (019, déjà prévu).
  Chacun incrémente `SCHEMA_VERSION` ; tickets mis à jour.
- `remote_node.state` devient `presence` : `active` ou le verdict `RemoteGone`
  (`trashed`, `left_scope`, `confirmed_absent`) — la preuve de suppression que le moteur exige
  nœud par nœud (contrat du ticket 011). Le nom déchiffré est gardé tel quel même inapplicable
  (pour le montrer), `NULL` si indéchiffrable. `volume_state.mode` = `RemoteMode` du moteur (pas
  de `Stopped` : c'est un état du démon).
- `intent` : sorte d'action, chemins locaux et liens distants ordonnés (`add_intent_link` pour le
  brouillon d'un envoi), et pour une copie de conflit la copie, l'identité attendue et la ligne
  mise de côté (sans clé étrangère ; `AUTOINCREMENT` garantit qu'un id n'est jamais réutilisé).
- Identifiants Proton revalidés au chargement (`pdrive_proton::ids`), `u64` stockés bit pour bit
  (`cast_signed`/`cast_unsigned`), chemins locaux en texte joint par `/` (les noms n'en
  contiennent pas).
- Dépendances : `rusqlite` 0.43 (`bundled`, sans fonctionnalité par défaut), `sha1` et `getrandom`
  (mêmes versions que `pdrive-proton`), `peak_alloc` en dev ; `pdrive` dépend désormais de
  `pdrive-engine`. Modules `state` et `local` publics (testés depuis `tests/`).

### Mesures

Scan de 50 000 fichiers (10 × 25 dossiers × 200 fichiers, build de test non optimisé) :
génération 0,9 s, **scan 0,2 s**, **148 octets par entrée** gardés (7,1 Mio), **pic de 13,1 Mio**
(tampon de hachage de 1 Mio compris). Moins de 10 s : le test reste dans la gate (bornes : 300 o
par entrée, 48 Mio, 10 s).

### Limites connues

- Un fichier déplacé par l'utilisateur dans un dossier inscriptible mais illisible (`-wx`)
  disparaît de la vue alors que son ancien dossier est `Complete` : lu comme supprimé (corbeille
  Proton, récupérable). Noté dans ARCHITECTURE § 7.1 ; non traité (cas jamais rencontré).
- Une arborescence plus profonde que la limite de descripteurs (≈ 1 000 niveaux) : les dossiers
  au-delà sont `Unknown` (« Too many open files »), honnêtement.
- `KeptChanging` sur un arbre en activité continue : l'appelant réessaie (014, 017) ; le rescan
  partiel du démon devra tenir la même règle (consignée dans le ticket 017).
- `pdrive reset` n'existe pas encore : les erreurs d'ouverture le proposent ; le ticket 018 dit
  qu'il devra déplacer de côté une base illisible, jamais la supprimer.
- Pas d'essai réel : ce ticket ne parle pas au serveur.
