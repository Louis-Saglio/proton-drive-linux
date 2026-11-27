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
