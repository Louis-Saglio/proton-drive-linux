# 025 — Mise en conformité de tout le code avec le skill `rust-developer`

Depends on: 024

Ajouté le 01/12/2026 par Hermes. Louis l'avait demandé le 28/11 : « la mise en conformité avec
`rust-developer` se fera une fois le dernier ticket fini ».

## Pourquoi

Les tickets 001-021 ont été écrits sans que le prompt nomme le skill `rust-developer` : la moitié
des sessions ne l'ont pas chargé, et le code s'en écarte sur ses règles les plus importantes alors
que la gate est restée verte. Relevé du 01/12 (grep grossier, à refaire proprement) : 28
`Result<_, String>` hors tests, ~300 `unwrap()`/`expect(` (tests intégrés compris, à trier).
Louis lit le code que les agents écrivent pour lui : la conformité au skill fait partie de
« terminé ».

## Travail

1. **Invoque le skill `rust-developer` (outil Skill) avant tout**, puis relis `CLAUDE.md`
   (conventions du projet).
2. **Revue, en lecture seule**, par crate (`engine`, `proton`, `fake-proton`, `pdrive`) : un
   sous-agent (Task) par crate, chacun invoquant d'abord le skill, avec ce format par écart : ID,
   gravité, `[bug]` si c'est un défaut de correction, fichier:ligne, règle du skill citée,
   problème, correction, risque de la correction. Plus une section « Conflits avec les conventions
   du projet » (une décision documentée dans `ARCHITECTURE.md`/`CLAUDE.md` l'emporte sur un défaut
   du skill : signaler, ne pas corriger) et une liste « Vérifié et conforme ».
3. **Tri** (toi) : corriger les bugs et les écarts au risque faible ou moyen, en priorité les
   règles dures du skill — une erreur dédiée par fonction faillible, définie juste au-dessus
   d'elle, jamais partagée ; aucun `Result<_, String>` ; aucun `unwrap`/`expect`/`panic!`/indexation
   en production sauf sous `#[expect(…, reason = "…")]` qui démontre l'infaillibilité ; types
   enveloppes pour les concepts du domaine ; `enum` plutôt que `bool` ou chaînes dans les signatures
   publiques ; fonctions pures, E/S aux frontières ; dépendances justifiées dans le `Cargo.toml`.
   Écarts laissés de côté : seulement avec leur raison, dans les notes (décision produit, conflit
   documenté, risque disproportionné pour la fiabilité de la synchro).
4. **Corriger** crate par crate, `./gate.sh` vert après chaque crate. Aucun test affaibli, supprimé
   ou ignoré pour passer ; un comportement observable qui change est un bug de la refonte.
5. **Garde-fou mécanique dans `gate.sh`** : un script court (dans le dépôt) qui compte, dans le
   code de production (`crates/*/src`, hors `#[cfg(test)]` et hors `fake-proton` si le skill
   l'autorise pour du code de test), les `Result<…, String>`, les `.unwrap()`/`.expect(` sans
   `#[expect` au-dessus, et les `pub fn` qui prennent un `bool` ; la gate échoue si un compteur
   dépasse sa valeur après ce ticket (idéalement 0). Il doit rester simple et lisible.
6. `ARCHITECTURE.md` mis à jour si un type ou un module change de forme.

## Critères d'acceptation

- Rapport de revue consigné dans les notes (compteurs avant/après, écarts corrigés, écarts laissés
  et pourquoi).
- Compteurs du garde-fou à la valeur visée, vérifiés par la gate.
- Comportement inchangé : toute la suite de tests verte, sans modification d'assertion autre que
  les types d'erreur renommés.
- `./gate.sh` vert.

## Fichiers concernés

Tout `crates/`, `gate.sh`, `ARCHITECTURE.md`, `CLAUDE.md` (si une convention change).
