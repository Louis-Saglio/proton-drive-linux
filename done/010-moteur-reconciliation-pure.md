# 010 — Moteur : modèle et réconciliation pure

Depends on: —

## Objectif

Le cœur du produit, sans aucune E/S : à partir de l'état synchronisé, de l'observation locale et
du miroir distant, calculer le plan d'actions qui fait converger les deux côtés sans jamais perdre
de données. Tout dans `pdrive-engine`, en fonctions pures.

## Contexte

- `ARCHITECTURE.md` § 6 (en entier : trois états, appariement, deltas, matrice, règles, noms,
  fusion, exclusions, garde-fous), § 16 (conventions).
- Note 07 § 4, 5, 10 (moteur Windows : conflits, pseudo-conflits, règles du gagnant, ordre).
- Note 12 § 4.1, 4.2 (bugs réels à ne pas reproduire).
- Dropbox, « Testing sync at Dropbox » (RESEARCH § 2.6).

## Travail

1. Types : `NodeName` (octets UTF-8 validés, règles de nom de § 6.3), `LocalIdentity { dev, ino }`,
   `LinkId`, `RevisionId`, `Sha1Digest`, `ContentSignature { size, mtime_ns }`, `NodeKind`,
   `SyncedNode`, `LocalNode`, `RemoteNode` (avec `Undecryptable`), complétude par dossier
   (`Complete` / `Unknown(raison)`), `DeletionProof`, `Delta` (type somme, pas de drapeaux).
2. Appariement et deltas (§ 6.2), y compris l'enregistrement d'éditeur (nouvel inode au même chemin)
   et les fichiers à liens multiples.
3. `reconcile(...) -> Plan` : matrice § 6.3, règles générales (édition/déplacement battent
   suppression, suppression de dossier du bas vers le haut avec sauvetage, pseudo-conflits, conflit
   d'édition avec copie locale, déplacements concurrents et cycles, fusion de dossiers, noms
   inapplicables gelés), ordre du plan, fusion de première synchronisation (§ 6.4).
4. Nommage des copies de conflit (§ 6.3) : hôte, date et heure, extension conservée, ≤ 255 octets
   à une frontière de caractère, suffixe en cas de collision.
5. Garde-fous purs (§ 6.7) : racine disparue/remplacée/vidée, suppressions en masse (seuils), mode
   distant non `Steady`.
6. Actions du plan : `Upload`, `UploadRevision`, `Download`, `DownloadRevision`, `CreateLocalFolder`,
   `CreateRemoteFolder`, `MoveLocal`, `MoveRemote`, `TrashLocal`, `TrashRemote`,
   `RenameLocalToConflictCopy`, `Adopt` (mise à jour de `synced` sans effet de bord),
   `ReportUnsyncable` ; chacune porte l'état attendu (préconditions, § 8.1).

## Critères d'acceptation

- Une table de tests nommés couvre chaque case de la matrice § 6.3, chaque règle générale, chaque
  garde-fou, la fusion initiale et le nommage des copies (dont noms longs, multioctets, sans
  extension, fichiers cachés `.bashrc`, collision).
- Cas à couvrir explicitement : dossier supprimé ici pendant qu'un fichier y est ajouté là-bas
  (B214) ; dossier supprimé là-bas contenant une édition locale (B211) ; même fichier créé des deux
  côtés avec le même contenu (aucune copie) et des contenus différents ; observation locale
  `Unknown` sous un dossier (aucune suppression) ; nœud distant indéchiffrable (aucune suppression) ;
  révision distante différente au même SHA-1 (adoption, pas de téléchargement).
- Aucune E/S, aucune dépendance de production dans `pdrive-engine`. `./gate.sh` vert.

## Fichiers concernés

`crates/engine/src/{lib.rs,model.rs,delta.rs,reconcile.rs,conflict_name.rs,guards.rs}`.

## Hors périmètre

Décisions sur les événements distants (015), exécution (013–014). Les tests de propriétés sont le
ticket 011.

## Notes d'implémentation

### Fait

Tout dans `pdrive-engine`, sans E/S ni dépendance (vérifié par `tests/purity.rs`, qui lit les
sources et le `Cargo.toml`).

- `model.rs` : `NodeName` (UTF-8, 1–255 octets, ni `.`/`..`, ni `/` ni NUL, comparaison exacte des
  octets), `LocalPath`, `LocalIdentity`, `SyncedId`, `LinkId`, `RevisionId`, `VolumeId`,
  `Sha1Digest`, `FileSize`, `ModificationTime` (secondes + nanosecondes validées),
  `ContentSignature`, `LocalFileState`, et les trois états validés à la construction :
  `SyncedTree::new` (identifiants, parents dossiers, cycles, noms, inodes et liens uniques ; rangé
  parents d'abord), `LocalObservation::new` (préordre, `.pdrive` réservé, inode partagé seulement
  pour les liens multiples), `RemoteObservation::new` (racine, nœuds, preuves de disparition).
  `Completeness::{Complete, Unknown(raison)}`, `RemoteName::{Valid, Unsyncable, Undecryptable}`,
  `LocalFileBinding::{Bound, SetAside}`.
- `delta.rs` : appariement (lien ; inode ; par place sous le nom synchronisé — enregistrement
  d'éditeur, liens multiples — ; restaurations retrouvées à la place et avec le contenu de l'autre
  côté) et `Delta::{Unchanged, Moved, Edited, MovedAndEdited, Deleted(preuve), SetAside,
  Unknown(cause)}` ; `DeletionProof::{AbsentFromCompleteFolder, Remote(RemoteGone),
  AncestorDeleted}`.
- `reconcile.rs` : `reconcile(synced, local, remote, label) -> Plan`, en deux temps (arbre cible,
  puis plan ordonné par simulation des deux côtés), décrit dans ARCHITECTURE § 6.3. Actions du
  ticket, plus `Forget` (ligne oubliée quand le nœud a disparu des deux côtés) ; chacune porte son
  état attendu, ses chemins tels qu'ils seront à son tour, la ligne qu'elle écrit et `depends_on`.
  Demandes de hachage (`Plan::hash_requests`) au lieu de deviner un contenu.
- `conflict_name.rs` : `conflict_copy_name` (hôte, date, heure ; extension gardée ; ≤ 255 octets
  coupés à une frontière de caractère ; ` 2`, ` 3`… en cas de collision), `swap_name` (noms cachés
  de garage), `DeviceName`, `ConflictTime` validés.
- `guards.rs` : `check_roots` et `hold_deletions` (§ 6.7).

### Tests (128, tous dans la gate, < 1 s en debug)

- `tests/common/mod.rs` : monde en mémoire et exécuteur strict (panique sur toute précondition
  violée : identité, signature, révision attendue, nom libre, parent présent).
- `tests/reconcile.rs` (63) : chaque case de la matrice, chaque règle générale, garde-fous du plan,
  fusion initiale, et les cas exigés : B214
  (`folder_deleted_locally_while_a_file_is_added_remotely_is_salvaged`), B211
  (`folder_deleted_remotely_holding_a_local_edit_is_salvaged`), même fichier créé des deux côtés
  avec le même contenu (`created_both_sides_same_content_is_adopted_without_copy`) et des contenus
  différents, observation `Unknown` (`unknown_local_listing_deletes_nothing_below_it`), nœud
  indéchiffrable (`undecryptable_remote_node_is_never_treated_as_deleted`,
  `undecryptable_remote_child_blocks_the_trash_of_its_folder`), révision différente au même SHA-1
  (`remote_revision_with_the_same_sha1_is_adopted_not_downloaded`). Chaque scénario exécuté va
  jusqu'au repos : deux côtés égaux, aucun contenu perdu (corbeilles et historique des révisions
  compris), un cycle de plus ne fait rien.
- `tests/reconcile_combinations.rs` (12) : conflits après déplacement, sauvetages imbriqués,
  déplacements dans un dossier supprimé, rotations, dossiers inversés.
- `tests/interruptions.rs` (3 × 15 scénarios × chaque action) : plan arrêté après chaque action ;
  chaque action en échec (ses dépendantes sautées) ; crash entre l'effet de chaque action et
  l'écriture de sa ligne. Tout converge sans perte.
- `tests/conflict_name.rs` (15) : extension, `.tar.gz`, sans extension, `.bashrc`, point final,
  dossier, extension absurde, collisions, noms longs, multioctets, hôte et extension maximaux,
  validations.
- `tests/delta.rs` (19), `tests/guards.rs` (13 : racines, seuils, mode distant, dépendantes
  retenues), `tests/large.rs` (20 100 nœuds planifiés en ~0,4 s en debug), `tests/purity.rs`.

### Choix

- **Copie de conflit d'édition** : le distant garde son nom et sa place, la version locale devient
  la copie dans le dossier où l'utilisateur l'a laissée (même s'il l'avait déplacée), puis est
  envoyée ; la ligne passe en « mise de côté » (`SetAside`) pour que la place vide ne soit jamais lue
  comme une suppression de l'utilisateur.
- **Numéro de collision** dans la parenthèse : `b (conflicted copy laptop 2026-11-28 143005 2).txt`.
- **Seuil de suppressions en masse** : plancher de 10 suppressions pour la règle des 10 % (sans quoi
  supprimer 2 fichiers sur 5 demandait confirmation) ; on compte les lignes emportées.
- **Unicité des lignes après chaque action** et **noms de garage** `.pdrive-swap-N-…` (visibles un
  instant des deux côtés pendant un échange de noms, comme le client Windows).
- **Restaurations retrouvées par l'appariement** (§ 9) plutôt qu'un cas spécial dans la
  réconciliation : trouvé par la suite de crash.
- **Dossier supprimé d'un côté et déplacé de l'autre** : revient avec tout son contenu (comme le
  client Windows), sinon le déplacement « gagnant » aurait envoyé un dossier vide.
- **Perdant distant d'une collision** face à ce que pdrive ne touche pas (lien symbolique local,
  nœud gelé) : gelé et signalé (`NameTaken`), jamais renommé à distance.
- `.pdrive` à la racine distante : réservé et signalé.
- Paramètre `exclusions` de § 6.3 non ajouté (YAGNI jusqu'au ticket 019), ni `hostname`/`now`
  séparés : `ConflictLabel` les porte, fourni par l'appelant (le moteur ne lit pas l'horloge).

### Bugs trouvés en route (corrigés, fixés par des tests)

- Échange de deux noms : une ligne prenait la place qu'une autre tenait encore (violation de
  `UNIQUE(parent, name)` après un arrêt au milieu) → suivi des places des lignes dans la simulation.
- Création attendant la place d'une ligne périmée dont le propre déplacement attendait cette
  création (interblocage, trouvé par la suite de crash) → la ligne neuve attend sous un nom caché.
- Rapports de collision perdus entre deux tours de stabilisation.

### Limites connues

- Le plan est valide exécuté **dans l'ordre, une action à la fois** ; `depends_on` sert à élaguer
  après un échec, pas à paralléliser. Le démon (017) devra n'exécuter en parallèle que des transferts
  sans dépendance commune et sans action structurelle intercalée.
- Un fichier déplacé par l'utilisateur dans un dossier illisible paraît supprimé (preuve = absent
  du dossier complet qui le contenait) : mis à la corbeille Proton, récupérable.
- Un inode réutilisé par un nouveau fichier du même type ailleurs est vu comme un déplacement suivi
  d'une édition (l'ancienne version reste dans l'historique des révisions).
- Crash entre un renommage en copie de conflit et l'écriture de la mise de côté : à fermer par
  l'exécuteur (014, ARCHITECTURE § 9), sinon une « copie de la copie » apparaît (rien n'est perdu).
- La mise à la corbeille locale d'un dossier ne porte que son identité : l'exécuteur doit revérifier
  son contenu juste avant (013).
- Un fichier à liens multiples est un nœud par chemin (envoyé autant de fois).
- Pas encore de tests de propriétés (011, qui part du monde en mémoire de ce ticket).

### Essais réels

Aucun : le moteur ne parle pas à Proton (aucune E/S). Les essais réels de la synchronisation sont
le ticket 016.

### Documents mis à jour

ARCHITECTURE § 5 (ligne `synced` mise de côté, unicité), § 6.2 (ordre d'appariement, restaurations,
demandes de hachage, preuves en cascade), § 6.3 (mise en œuvre, actions, unicité des lignes,
garages, copies de conflit, `.pdrive`), § 6.7 (comptage et plancher, mise en œuvre), § 9 (trois
lignes de reprise), § 15 (tests du moteur). Tickets 011, 012, 013, 014 : sections « Hérité du
ticket 010 ».
