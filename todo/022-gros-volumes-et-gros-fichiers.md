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

## Hérité du ticket 006

- Le test rapide de la borne de mémoire d'un téléchargement de 64 Mio existe déjà
  (`crates/proton/tests/download_memory.rs`, seul dans son binaire, pic de RSS remis à zéro par
  `/proc/self/clear_refs`) : ≈ 25 Mio mesurés pour 16, 64 et 160 Mio, faux serveur compris, borne
  à 32 Mio.
- Le téléchargement est séquentiel (un bloc à la fois, URLs listées d'avance par pages de 10) :
  le parallélisme (deux blocs en vol par transfert, ARCHITECTURE § 4.5) reste à faire ici, en
  gardant l'ordre d'écriture et la vérification de chaque bloc contre le manifeste avant écriture.
- Pour un fichier de plusieurs Gio, le listing complet est tenu en mémoire (≈ 1 Kio par bloc avec
  URL et jeton, soit ≈ 1,3 Mio pour 5 Gio) et les URLs listées au début expirent au bout de
  30 min : elles sont renouvelées bloc par bloc (relisting de la page), ce qui suffit mais coûte
  une requête par page à chaque expiration.
