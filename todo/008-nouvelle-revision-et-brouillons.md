# 008 — Nouvelle révision d'un fichier existant, brouillons en conflit

Depends on: 007

## Objectif

Envoyer une nouvelle version d'un fichier existant **sans jamais écraser** une révision qu'un autre
appareil aurait créée entre-temps, en gardant le format de la première révision, et gérer les
brouillons laissés par un envoi interrompu.

## Contexte

- `ARCHITECTURE.md` § 4.5, 8.1.
- Note 03 § 7 (création de révision, `CurrentRevisionID` → 409, différences avec un nouveau
  fichier, brouillons), § 9.
- Note 08 § 5.1 lignes 11–13, 26 (un seul brouillon de révision ; cohérence de format entre
  révisions ; suppression de révision active interdite).
- Note 12 § 4.2 (B249 : une révision envoyée depuis un plan périmé écrasait celle d'un autre
  ordinateur), § 4.3 (B287 : brouillon bloquant après changement de `ClientUID`).

## Travail

1. `upload_revision(nœud, révision_attendue, source, taille, mtime) -> UploadedRevision` :
   `CurrentRevisionID` obligatoire ; 409 ou équivalent → erreur typée `RevisionChanged` (jamais
   forcée) ; même format de contenu que la première révision (v1 reste v1, v2 reste v2).
2. Brouillon existant : si c'est le nôtre (même `ClientUID`, persistant : stocké dans la session ou
   la configuration), le supprimer et recommencer une fois ; si c'est celui d'un autre client :
   erreur typée `DraftByOtherClient` (l'appelant réessaiera plus tard).
3. Faux serveur : création de révision avec `CurrentRevisionID`, un seul brouillon par fichier,
   cohérence de format exigée, états de révision (brouillon, active, obsolète).
4. `pdrive put --replace` sur un fichier existant.

## Critères d'acceptation

- Contre le faux serveur : nouvelle révision relue identique ; révision distante changée entre la
  lecture et l'envoi → `RevisionChanged`, aucune nouvelle révision ; fichier v1 → révision v1 ;
  notre brouillon orphelin → nettoyé puis succès ; brouillon d'un autre client → erreur typée.
- `./gate.sh` vert.

## Fichiers concernés

`crates/proton/src/{upload.rs,drive.rs}`, `crates/fake-proton/src/`, `crates/pdrive/src/`.

## Hérité du ticket 007

- L'envoi d'un nouveau fichier existe (`crates/proton/src/drive/upload.rs`,
  `DriveClient::upload_new`) : clé de fichier AEAD, clé de contenu `SEIPDv2`, blocs contrôlés
  avant envoi, jeton de vérification, manifeste, xattr, suppression de **notre** brouillon en cas
  d'échec (`Route::delete_own_drafts`, `delete_multiple`, seulement après relecture du nœud comme
  brouillon). La nouvelle révision réutilise `fill_and_commit` / `upload_block` (blocs, manifeste,
  validation) avec la clé de contenu **existante** (rouverte depuis le `ContentKeyPacket`, ce qui
  garde le format v1 ou v2) ; le brouillon d'une révision se supprime par
  `DELETE …/files/{l}/revisions/{r}` (E9), route à ajouter, jamais `delete_multiple` (le fichier
  est actif).
- `ClientUid` existe (type, `generate`) mais `pdrive put` en tire un au hasard à chaque appel :
  le rendre persistant (session importée ou configuration) pour reconnaître nos brouillons.
- `ApiFailure` ne décode de `Details` que `ConflictLinkID` : il faut aussi
  `ConflictRevisionID`, `ConflictDraftRevisionID`, `ConflictDraftClientUID` (le faux serveur les
  envoie déjà, `fake-proton/src/upload.rs`, `name_taken`). Aujourd'hui un nom tenu par un brouillon
  donne `UploadError::AlreadyExists` comme un nom tenu par un fichier.
- Restent des brouillons après `UploadError::DraftUnknown` (réponse de création perdue),
  `CommitUnconfirmed { NotCommitted }` (validation peut-être encore en vol) et
  `Aborted { draft: Kept(..) }` : ce sont les cas « notre brouillon orphelin » à nettoyer.
- Le faux serveur ne connaît pas encore les brouillons de révision sur un fichier actif
  (`FakeFile.draft` n'existe aujourd'hui que pour un lien à l'état 0).
