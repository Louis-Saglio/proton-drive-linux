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

## Notes d'implémentation

### Nouvelle révision (`crates/proton/src/drive/upload.rs`)
- `DriveClient::upload_revision(fichier, dossier parent, révision attendue, source, taille, mtime)
  -> UploadedRevision { revision_id, size, sha1, blocks, confirmed }`. La révision attendue est
  un paramètre explicite (plus tard `synced.revision_id`), pas celle du `RemoteNode`.
- Ordre : garde bac à sable (`precheck_node`, puis ancêtres relus, `Reach::Below`), relecture par
  ID (même parent, actif, **révision active = attendue**, sinon `RevisionChanged { current }` sans
  aucune écriture : B249), clé du fichier, **clé de contenu existante** rouverte depuis le
  `ContentKeyPacket` (le format suit : `SEIPDv1` reste `SEIPDv1`), `POST …/files/{l}/revisions`
  avec `CurrentRevisionID`, `ClientUID`, `IntendedUploadSize`, puis `fill_and_commit` tel quel
  (blocs contrôlés avant envoi, manifeste, xattr, validation unique).
- Refus du brouillon : 2500 nommant un brouillon **à nous** → relu `State = 0`
  (`GET …/revisions/{r}?PageSize=1`) puis `DELETE` (E9), brouillon rouvert **une fois** ; d'un
  autre client (ou sans `ClientUID`) → `DraftByOtherClient { draft }`, intact. Tout autre refus →
  relecture du fichier : révision changée → `RevisionChanged` (on ne dépend pas du code non
  documenté d'un `CurrentRevisionID` périmé), sinon 409 → `DraftByOtherClient { draft: None }`,
  sinon `DraftRefused`. Échec avant validation → notre brouillon de révision supprimé (relu puis
  E9), jamais le lien. Validation perdue → relecture : `ReadBack`, ou `NotCommitted` si l'ancienne
  révision est toujours active (brouillon laissé).
- Décision : `DELETE …/revisions/{r}` supprime aussi une révision **obsolète** (l'historique) ;
  comme `delete_multiple`, `Route::new` le refuse et seul `Route::delete_own_revision_draft`
  (`pub(crate)`) le construit, après relecture du brouillon.

### Brouillons de nouveau fichier (`upload_new`)
- 2500 sur un pur brouillon (`ConflictDraftRevisionID` sans `ConflictRevisionID`, règle du SDK
  C#) : le nôtre est supprimé (relu brouillon **dans ce dossier**, puis `delete_multiple`) et le
  brouillon recréé une fois ; un autre → `DraftByOtherClient { conflict }` (avant : confondu avec
  `AlreadyExists`) ; suppression impossible ou brouillon revenu → `OwnDraftNotCleared`. Couvre les
  restes de `DraftUnknown`, `CommitUnconfirmed { NotCommitted }` et `Aborted { Kept }`.
- `ApiFailure.conflict: Box<ConflictDetails>` (les quatre `Details`, chacun gardé seulement s'il
  est bien formé ; en boîte, sinon toutes les erreurs de requête grossissaient au-delà de la
  limite de clippy).

### `ClientUID` persistant
- Choix : il vit **avec la session** (`Session::client_uid`, `AuthenticatedClient::client_uid`),
  pas dans la base d'état : les commandes de diagnostic (sans base) en ont besoin, et c'est ce que
  la session doit garder d'une exécution à l'autre. Le fichier de session importée gagne le champ
  `pdrive_client_uid`, écrit atomiquement **à la première ouverture** s'il manque (donc avant
  tout brouillon) ; mal formé → refusé, jamais remplacé. `upload_new` ne prend plus de
  `ClientUid` en paramètre (impossible d'en passer un autre). ARCHITECTURE § 4.2, § 5 (retiré de
  `settings`), tickets 014 et 020 mis à jour (020 : reprendre le `ClientUID` à la reconnexion,
  sinon B287).

### Faux serveur
- États brouillon / active / obsolète (`FakeFile.obsolete_revisions`), `create_revision`
  (`CurrentRevisionID` exigé, un seul brouillon, 409/2500 avec `Details`), validation qui rend
  l'ancienne révision obsolète, `delete_revision` (brouillon ou obsolète comme le vrai serveur,
  2511 pour l'active et pour le brouillon d'un lien brouillon), `GET …/revisions/{r}` qui sert
  aussi brouillon et obsolète, cohérence de format vérifiée pour chaque révision,
  `FakeDraft::opened`, `DriveBuilder::draft` avec un vrai brouillon (sans `ClientUID`),
  `FakeProton::change_drive_before`. Tests unitaires de chaque règle.

### CLI
- `pdrive put --replace` : nouvelle révision sur celle vue à l'instant ; le nom pris est appris
  du refus du serveur (pas de recherche préalable, comme avant) ou du chemin qui désigne le
  fichier. Sans l'option : `already exists (pass --replace to upload a new version of a file)`.

### Tests (critères d'acceptation)
- `crates/proton/tests/revision.rs` : révision relue identique (1 o, 0 o, 4 Mio + 1 ; relecture
  indépendante par `inspect_file`, historique conservé) ; révision validée ailleurs avant la
  relecture → `RevisionChanged`, aucun brouillon demandé ; validée ailleurs **entre** la relecture
  et le brouillon → refus du serveur → `RevisionChanged`, aucun bloc ; fichier v1 → révision v1
  (PKESK v3, blocs SEIPD v1), fichier v2 → v2 ; notre brouillon orphelin (injecté, ou laissé par
  une réponse perdue) → supprimé puis succès ; brouillon d'un autre client (avec ou sans
  `ClientUID`) → `DraftByOtherClient`, intact ; échec à mi-chemin → brouillon relu puis
  supprimé, fichier inchangé ; validation perdue → `ReadBack` / `NotCommitted` sans rejeu ;
  bac à sable ; brouillon de nouveau fichier laissé par une réponse perdue → nettoyé puis succès ;
  notre brouillon impossible à supprimer → `OwnDraftNotCleared`.
- `tests/upload.rs` : un nom tenu par le brouillon d'un autre client → `DraftByOtherClient`.
- `tests/session.rs` : `pdrive_client_uid` écrit une fois, gardé d'une exécution à l'autre et
  par le rafraîchissement, valeur mal formée refusée.
- `pdrive/tests/cli.rs` : `put --replace` (dans un dossier et par chemin), relu par `get`, refus
  sans l'option, refus hors du dossier de test.
- `./gate.sh` vert.

### Limites connues
- **Aucun essai réel** dans ce ticket (le 009 est l'essai réel de l'envoi et en hérite ; points
  à observer ajoutés à `todo/009`). Ce que le faux serveur suppose (`[S]`) : code d'un
  `CurrentRevisionID` périmé, lecture d'un brouillon par `GET …/revisions/{r}`, réponse de
  `DELETE`. Si le vrai serveur ne sert pas les brouillons par `GET`, pdrive laisse ses brouillons
  de révision (`Kept`) : sûr, mais à corriger au 009.
- La première ouverture du vrai `live-session.json` par ce code y ajoutera `pdrive_client_uid`.
- Fenêtre résiduelle connue : un brouillon relu `State = 0` puis validé par un envoi à nous en
  vol avant le `DELETE` serait refusé par le serveur (2511, révision active) : rien de perdu.
