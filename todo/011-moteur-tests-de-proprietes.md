# 011 — Moteur : tests de propriétés à graine

Depends on: 010

## Objectif

Prouver, sur des millions de combinaisons aléatoires reproductibles, que la réconciliation converge,
termine et ne perd jamais de données, à la manière de CanopyCheck (Dropbox).

## Contexte

- `ARCHITECTURE.md` § 15 point 2.
- RESEARCH § 2.6 (CanopyCheck : arbre engendré puis perturbé, plan exécuté jusqu'au repos,
  terminaison, convergence, réduction de l'entrée fautive).
- Note 07 § 9 (idées de tests aléatoires du moteur Windows).

## Travail

1. Générateurs `proptest` : arbre synchronisé (profondeur et largeur bornées, noms dont certains
   invalides côté local ou distant), perturbations locales et distantes indépendantes (créer,
   éditer, renommer, déplacer — y compris des déplacements qui formeraient un cycle — supprimer
   fichier ou dossier, éditions identiques des deux côtés), observations incomplètes (`Unknown`),
   nœuds indéchiffrables.
2. Simulateur en mémoire : applique un plan à deux arbres modèles (en supposant chaque action
   réussie, puis avec échecs aléatoires d'actions), met à jour l'état synchronisé, recommence jusqu'au
   repos.
3. Invariants : terminaison (≤ 10 cycles) ; convergence (deux côtés égaux hors éléments signalés
   inapplicables ou gelés) ; aucune perte (chaque contenu écrit par une perturbation existe à la fin,
   sous un nom, en copie de conflit, ou dans la corbeille modélisée d'un côté) ; idempotence (un
   cycle de plus au repos produit un plan vide) ; une observation `Unknown` ne produit aucune
   suppression ; les garde-fous bloquent toute suppression au-delà des seuils.
4. En cas d'échec, la graine et l'entrée réduite sont affichées ; une variable d'environnement
   permet d'augmenter le nombre de cas pour une campagne longue hors gate.

## Critères d'acceptation

- Les propriétés passent avec le nombre de cas par défaut dans la gate (durée totale des tests du
  crate < 60 s en mode debug) ; une campagne longue (≥ 100 000 cas) est lancée une fois et son
  résultat noté.
- Tout bug trouvé est corrigé dans le moteur et fixé par un test unitaire nommé dans la table du
  ticket 010.
- `./gate.sh` vert.

## Fichiers concernés

`crates/engine/Cargo.toml` (proptest en dev), `crates/engine/tests/properties.rs`,
`crates/engine/src/`.

## Hérité du ticket 010

- Le monde en mémoire existe déjà : `crates/engine/tests/common/mod.rs` (arbres local et distant,
  lignes `synced`, perturbations, exécuteur **strict** qui panique sur toute précondition violée,
  `sync()` jusqu'au repos, `assert_converged`, `assert_nothing_lost` qui compte les corbeilles et
  l'historique des révisions, `apply_crashing` pour un crash entre un effet et sa ligne). Les
  générateurs `proptest` n'ont qu'à produire des suites de perturbations de ce monde ; les suites
  d'interruption (`tests/interruptions.rs`) donnent les trois modes d'échec à reprendre en
  propriétés (arrêt après une action, échec d'une action, crash avant l'écriture de sa ligne).
- Le harnais hache tout d'avance (`sync()` refuse un plan avec demandes de hachage) : engendrer
  aussi des fichiers non hachés et satisfaire `Plan::hash_requests` dans la boucle.
- Invariants déjà vérifiés par le harnais, à garder : lignes `synced` uniques par `(parent, nom)`
  après chaque action (`SyncedTree::new` à chaque plan), aucun rapport `Stalled` ni
  `NoConflictName`.
- Les noms de perturbation du harnais (`local_*`, `remote_*`) supposent des chemins existants ;
  les générateurs doivent choisir parmi les chemins présents.
