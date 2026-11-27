# 014 — Synchronisation ponctuelle (`pdrive init`, `pdrive sync --once`)

Depends on: 008, 011, 013

## Objectif

Premier produit utilisable : `pdrive sync --once` fait converger le dossier local et le dossier
distant configuré, dans les deux sens, avec conflits, corbeilles, garde-fous et reprise après crash.

## Contexte

- `ARCHITECTURE.md` § 3 (ports), § 6, § 8, § 9, § 11 (`init`).
- Note 10 § 10.10 (invariants S3–S5, S11).
- Note 12 § 4.1–4.3.

## Travail

1. `pdrive init --local <dossier> [--remote </chemin>]` : enregistre la configuration (racine
   locale créée si absente, marqueur `.pdrive/root-id`, dossier distant résolu par `link_id`,
   `ClientUID` de ce poste).
2. Port `RemoteDrive` (dans `pdrive`) et son adaptateur sur `pdrive-proton` ; implémentation en
   mémoire pour les tests.
3. Miroir distant pour ce ticket : listing complet du dossier synchronisé (acceptable pour une
   commande ponctuelle) ; un nœud de `synced` absent du listing est **relu par ID** : corbeille
   explicite → preuve de suppression ; absent de la relecture → `Unknown` (aucune suppression dans
   ce ticket ; les absences confirmées arriveront avec les événements, 015).
4. Orchestrateur : observer → réconcilier → exécuter action par action avec préconditions, journal
   d'intentions (§ 9 : intention → effet → transaction qui met à jour `synced`/miroir et clôt
   l'intention), échecs par élément (`retry`), garde-fous (attente de confirmation, rien supprimé).
5. Reprise : au démarrage, intentions restantes → nœuds à revérifier, nettoyage de `.pdrive/tmp/`.
6. Injection de crash : l'orchestrateur testé avec `LocalFs` et `RemoteDrive` en mémoire, interrompu
   à chaque frontière (avant/après effet, avant/après transaction), rechargé depuis la base, relancé.

## Critères d'acceptation

- Scénarios de bout en bout (binaire + faux serveur + dossier temporaire) : premier envoi d'un arbre ;
  premier téléchargement d'un arbre ; fusion de deux arbres non vides (aucune suppression) ; édition
  locale ; édition distante ; conflit d'édition (copie créée et envoyée, nom distant conservé) ;
  renommage et déplacement de chaque côté ; suppression de chaque côté (corbeille Proton / XDG) ;
  édition contre suppression ; racine locale vidée → arrêt sans rien supprimer ; 100 suppressions
  locales → attente de confirmation.
- Propriété avec injection de crash : après reprise, mêmes invariants qu'au ticket 011 (convergence,
  aucune perte, pas de doublon).
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/{sync/,remote.rs,cli.rs,config.rs}`, `crates/pdrive/tests/sync_once.rs`.
