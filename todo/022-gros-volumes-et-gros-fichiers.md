# 022 — Gros volumes et gros fichiers : bornes de mémoire et de durée

Depends on: 017

## Objectif

Vérifier et garantir le comportement avec des dizaines de milliers de fichiers et des fichiers de
plusieurs Go : mémoire bornée, pas de travail quadratique, transferts en flux.

## Contexte

- `ARCHITECTURE.md` § 4.5 (mémoire des transferts), § 5 (taille de l'observation locale).
- Note 12 § 4.3 (B14, B12 : coût des déverrouillages S2K ; lots), B294 (grand dossier jamais
  synchronisé).

## Travail

1. Tests « lents » (`#[ignore]`, lancés une fois et mesurés) : 50 000 fichiers en 2 000 dossiers
   (premier envoi, puis cycle sans changement, puis 100 éditions) contre le faux serveur ; fichier
   creux de 5 Gio (envoi et téléchargement ; le faux serveur ne garde que les hachages des blocs pour
   ne pas tenir 5 Gio en mémoire).
2. Mesure de la mémoire maximale (`/proc/self/status` `VmHWM`) et des durées ; objectifs : < 200 Mio
   pour 100 000 fichiers, mémoire de transfert indépendante de la taille du fichier, cycle sans
   changement en O(changements) (pas de relisting distant).
3. Corriger ce qui dépasse (index en mémoire, requêtes SQL, cache des clés de nœud pour éviter les
   déverrouillages S2K répétés).

## Critères d'acceptation

- Mesures consignées dans les notes ; objectifs atteints ou écart documenté avec un ticket de suite.
- Un test rapide dans la gate vérifie la borne de mémoire des transferts sur un fichier de 64 Mio.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/tests/scale.rs`, `crates/fake-proton/src/`, modules concernés par les corrections.
