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
