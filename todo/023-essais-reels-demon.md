# 023 — Essais réels : démon sur le dossier de test

Depends on: 016, 018, 022

## Objectif

Faire tourner le vrai démon (pas `--once`) contre le vrai compte, sur un sous-dossier de
`proton-drive-linux-tests/`, pendant un scénario d'une dizaine de minutes, et vérifier `status`,
`filestatus`, l'arrivée des événements, l'arrêt et la reprise.

## Règles

Celles des tickets 004, 009 et 016 (relire `BRIEF.md`) : session importée, bac à sable, dossier
local et base d'état temporaires, aucun accès hors du dossier de test, arrêt sur 9001 / 401 après
rafraîchissement / réponse inattendue, cadence d'événements ≥ 30 s.

## Travail

1. Test `crates/pdrive/tests/live_daemon.rs` (`#[ignore]`) : démarre `pdrive daemon` avec la
   session importée et le dossier distant de test ; crée, édite, renomme, déplace et supprime des
   fichiers localement et à distance (second client en bac à sable) ; vérifie la convergence et les
   sorties de `status`/`filestatus` ; envoie `SIGTERM` pendant un envoi, relance, vérifie la
   convergence.
2. Mesures : latence locale → distante, distante → locale, requêtes par minute au repos.

## Critères d'acceptation

- Essai réel passé, ou échec documenté avec la décision prise. Mesures consignées. Requêtes au repos
  conformes à la cadence (≤ 2 par minute hors transferts). `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/tests/live_daemon.rs`, `crates/pdrive/src/`, `docs/premier-essai.md`.
