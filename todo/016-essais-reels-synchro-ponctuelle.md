# 016 — Essais réels : synchronisation ponctuelle du dossier de test

Depends on: 009, 015

## Objectif

Faire tourner `pdrive sync --once` sur le vrai compte, entre un dossier local temporaire et
`proton-drive-linux-tests/run-<horodatage>/`, à travers un scénario qui exerce envois,
téléchargements, conflits, renommages, déplacements, corbeilles et événements.

## Règles

Celles des tickets 004 et 009 (relire `BRIEF.md`). Le dossier distant synchronisé est
**uniquement** un sous-dossier de `proton-drive-linux-tests/` ; le client est en mode bac à sable ;
la base d'état et le dossier local sont temporaires (dans `target/` ou un `tempfile`). Les
changements « venus d'ailleurs » sont simulés par un second `DriveClient` (bac à sable aussi) dans
le même test, pas par d'autres appareils.

## Travail

1. Test `crates/pdrive/tests/live_sync.rs` (`#[ignore]`) : init, premier envoi d'un petit arbre,
   changement distant simulé puis `sync --once` (téléchargement par les événements), édition des
   deux côtés (copie de conflit des deux côtés), renommage et déplacement de chaque côté,
   suppression de chaque côté (corbeille Proton ; corbeille XDG dans un `XDG_DATA_HOME` temporaire),
   relance sans changement (aucune action).
2. Mesures : nombre de requêtes, durée, événements reçus ; latence d'apparition des événements de
   nos propres écritures.
3. Écarts → faux serveur + tests hors ligne.

## Critères d'acceptation

- Essai réel passé, ou échec documenté (étape, code, sans secret) avec la décision prise. Résultats et
  mesures consignés. `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/tests/live_sync.rs`, `crates/pdrive/src/`, `crates/fake-proton/src/`,
`docs/premier-essai.md`.
