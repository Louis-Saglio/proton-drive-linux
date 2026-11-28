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

## Notes d'implémentation

### Fait

- `crates/engine/tests/properties.rs` : deux propriétés `proptest`, lancées par un exécuteur qui
  fixe la graine de la gate (`GATE_SEED`, jamais rouge par hasard) et 256 cas, sauf si
  `PROPTEST_RNG_SEED` / `PROPTEST_CASES` disent autre chose (passées par
  `cargo --config 'env.PROPTEST_CASES="100000"' …`). En cas d'échec : la graine, la commande qui
  rejoue, l'entrée réduite, et la **trace** du cas réduit sous forme d'appels au harnais
  (`synced_file("a", "v1")`, `remote_move(…)`, `// cycle, [(0, LosesRecord)]: [plan]`), directement
  transposable en test unitaire. Réduction bornée (65 536 pas, 60 s).
  - `reconciliation_converges_terminates_and_loses_nothing` : arbre synchronisé (profondeur ≤ 3,
    noms d'un petit ensemble qui force les collisions : casse, extension, fichier caché, nom de
    copie de conflit, nom de garage, `.pdrive`) ; une à trois manches de perturbations
    indépendantes (créer, éditer en place / par nouvel inode / sans hachage / `touch`, renommer,
    déplacer, supprimer, liens multiples, liens symboliques, noms non UTF-8, dossier illisible ;
    à distance : éditer avec ou sans SHA-1, nouvelle révision au même contenu, créer, déplacer,
    corbeille avec cascade complète ou limitée aux nœuds connus, nom inapplicable, nœud
    indéchiffrable, listing incomplet, nœud absent du miroir ; des deux côtés : même édition,
    même création, même déplacement, déplacements croisés formant un cycle), chacune suivie de 1 à
    3 cycles propres, arrêtés, ou dont des actions échouent / perdent leur réponse / plantent ;
    puis repos avec ce qui est gelé, levée des observations incomplètes, repos.
  - `guards_hold_deletions_beyond_the_thresholds_until_confirmed` : dossiers de 0 à 70 fichiers,
    suppressions de dossiers entiers d'un côté, perturbations, mode distant `Steady`, `Bootstrap`
    ou `Resync`, sans confirmation jusqu'au repos, puis confirmation.
- Invariants vérifiés : exécuteur strict à chaque action ; `synced` valide après chaque cycle ;
  jamais `Stalled` ni `NoConflictName` ; repos en ≤ 10 cycles de travail (avant et après levée) ;
  convergence exacte et **aucun rapport** quand rien d'insynchronisable n'a été créé, sinon
  égalité hors de ce que les rapports gèlent (fermeture à travers les arbres local, distant et
  synchronisé, par l'appariement du moteur) ; aucune perte (chaque contenu écrit existe sur un
  côté, gelé compris, dans une corbeille ou l'historique des révisions ; un contenu détruit par
  l'utilisateur n'est pardonné que s'il n'existait nulle part ailleurs) ; plan déterministe et
  cycle de plus identique ; rien de ce qu'un dossier illisible, un listing incomplet, un nœud
  absent du miroir, un nœud indéchiffrable ou inapplicable, `.pdrive`, un lien symbolique ou un
  nom non UTF-8 protège n'est supprimé (vérifié après chaque cycle) ; garde-fous : pas de
  suppression au-delà des seuils ni par cycle ni **cumulée** jusqu'au repos, aucune corbeille
  locale hors `Steady`.
- Harnais (`tests/common/mod.rs`) : `apply_with` et `Mishap::{Fails, LosesRecord, Crashes}`
  (les dépendantes d'une action en échec sont sautées, le reste continue ; `apply` et
  `apply_crashing` passent par lui) ; refus 2500 quand le nom est pris par un nœud que le miroir
  ne montre pas (le miroir l'apprend) ; `remote_trash_known` (le miroir cascade le verdict sur
  les nœuds synchronisés) ; `remote_trash_top_only` met aussi en corbeille ce qui est dessous ;
  `MoveRemote` refuse un déplacement sous soi-même ; contrôle de perte plus strict
  (`forgive`, `assert_nothing_lost_anywhere`) ; trace des perturbations.
- `tests/found_by_properties.rs` : un test nommé par bug trouvé (ci-dessous), sur son cas réduit ;
  `tests/conflict_name.rs` : `parking_names_are_recognized_as_such`.

### Bugs trouvés, corrigés dans le moteur, fixés par un test nommé

Tous dans `tests/found_by_properties.rs` (le cas réduit de chacun), sauf indication.

1. **Boucle sans fin** : la ligne d'un nouveau dossier, garée tant qu'une ligne gelée tenait sa
   place, changeait de nom de garage à chaque cycle (`.pdrive-swap-1-A` ↔ `-2-A`). Une ligne déjà
   garée sous un nom de garage de ce nom y reste, et une adoption qui ne change rien n'est pas
   émise (`is_swap_name_of`). `a_row_parked_behind_a_frozen_row_stays_parked`.
2. **Précondition violée** : la révision d'un fichier était téléchargée avant le déplacement du
   même fichier (qui attendait un nom libéré plus loin) ; le déplacement attendait alors l'ancien
   inode. Une révision attend les déplacements de son nœud.
   `a_downloaded_revision_waits_for_the_move_of_its_file`.
3. **Base invalide** : deux lignes partagent légitimement l'inode d'un fichier à liens multiples
   (synchronisés par chemin) ; `SyncedTree::new` le refusait. L'unicité ne vaut plus que pour les
   dossiers (et entre dossier et fichier) ; un inode partagé n'apparie rien (l'appariement par
   place prend le relais). `two_rows_may_share_the_inode_of_a_hard_linked_file`,
   `only_files_may_share_an_inode_in_the_synced_state`.
4. **Deux lignes à la même place** : un déplacement enregistrait une place libérée par un `forget`
   antérieur sans en dépendre ; l'oubli échouait. Toute action qui donne une place libérée plus tôt
   dépend de l'action qui la libère. `a_row_never_takes_a_place_whose_release_failed`.
5. **Cycle de lignes** : une ligne placée sous une ligne que le plan déplace plus tôt n'en
   dépendait pas. `a_row_never_hangs_under_a_row_whose_move_failed` ; et la même chose un
   niveau plus haut (le déplacement d'un **ancêtre** du parent échouait : cycle aussi, que le
   test révélait d'abord par une boucle sans fin de son propre contrôle) :
   `a_row_never_hangs_under_a_row_whose_ancestor_s_move_failed`. Ce sont les bugs 5 et 12.
6. **Interblocage** (`Stalled`) : la corbeille d'un dossier attendait le dernier déplacement d'un
   enfant déjà garé hors de lui, qui attendait le nom du dossier. La corbeille n'attend plus un
   descendant dont la ligne est sortie. `a_folder_to_trash_makes_way_for_its_child_taking_its_name`.
7. **Interblocage** (`Stalled`) : un dossier à jeter occupait la place d'un dossier à créer, et un
   enfant devait passer de l'un à l'autre. Le nœud à jeter est garé à son tour (sa ligne aussi),
   puis jeté depuis le garage. `a_folder_to_trash_is_parked_when_its_name_is_wanted`.
8. **Interblocage** (`Stalled`) : le nom de garage, libre des deux côtés, était tenu par une ligne
   (un dossier de l'utilisateur nommé comme un garage, déplacé). Le garage évite aussi les places
   des lignes. `a_parking_name_avoids_the_places_rows_hold`.
9. **Ligne orpheline** (`MissingParent`) : une ligne mise de côté (conflit d'édition) dont le
   téléchargement de retour était fait mais non enregistré était retrouvée mais jamais adoptée,
   puis la corbeille de son ancien dossier la laissait sans parent. Elle est adoptée, et une
   corbeille attend tant qu'une ligne descendante pend encore sous la sienne.
   `a_set_aside_file_found_again_is_bound_and_keeps_its_parent`.
10. **Suppression à tort** : côté distant, un nœud absent du miroir sous un dossier mis à la
    corbeille était déduit supprimé (`AncestorDeleted`) alors qu'il en était sorti avant ; sa
    version locale partait à la corbeille. Côté distant, chaque nœud exige désormais son propre
    verdict (le miroir cascade, contrat ci-dessous).
    `a_node_that_left_a_folder_before_its_trash_is_not_taken_for_gone` ; les deux tests 010 qui
    figeaient l'ancienne déduction sont réécrits pour la nouvelle règle
    (`tests/delta.rs::absent_under_a_deleted_folder_is_deleted_locally_but_needs_its_own_proof_remotely`,
    `tests/reconcile.rs::folder_trashed_remotely_known_only_at_its_top_waits_for_its_children_s_verdicts`).
11. **Gel silencieux pour toujours** (même cause que 10) : un dossier mis à la corbeille à distance
    est restauré pour garder un ajout local pendant que la corbeille de ses fichiers attend une
    confirmation ; la restauration donne un nouveau lien à sa ligne et les fichiers, prouvés partis
    par leur seul ancêtre, perdaient leur preuve. Avec le contrat de cascade, ils gardent la leur.
    `a_salvaged_folder_s_files_stay_proved_gone_while_their_deletion_waits`.

### Choix

- **Contrat du miroir** (ARCHITECTURE § 6.2, ticket 015 mis à jour) : le miroir cascade le
  verdict d'un dossier retiré sur chaque descendant qu'il connaît et ne l'affirme qu'après avoir
  relu ce qui en est sorti ; le moteur n'infère plus de suppression distante par l'ancêtre. Seul
  le miroir connaît les anciens liens (une restauration en donne un nouveau à la ligne du dossier),
  la correction ne pouvait donc pas être dans le moteur seul. Conséquence visible : un dossier
  distant mis à la corbeille dont un descendant n'a pas encore son verdict reste localement, avec
  `DeletionBlocked` (passager).
- **Ce que le moteur ne peut pas protéger** (accepté, sans perte) : un nœud distant que le miroir
  ne montre pas (créé ou déplacé ailleurs par un autre client, événement pas encore lu) part dans
  la corbeille Proton avec un dossier que pdrive y met ; un nœud local déplacé dans un dossier
  illisible paraît supprimé (limite déjà notée au ticket 010). Les invariants de protection en
  tiennent compte précisément : la protection d'un nœud absent du miroir ne vaut que tant qu'il
  est absent et que le moteur sait où il est (ses ancêtres synchronisés), et tombe dès que son
  départ est prouvé.
- Graine fixe dans la gate plutôt qu'aléatoire : la gate reste reproductible ; l'exploration se
  fait par campagnes. Pas de fichier `proptest-regressions` (la graine suffit à rejouer, et tout
  bug trouvé devient un test nommé).
- `proptest` sans `fork` ni `timeout`, avec `handle-panics` (les paniques des réductions sont
  tues) : aucune dépendance de plus que nécessaire.
- Le harnais applique les **mêmes** préconditions strictes qu'au ticket 010 ; seules entorses,
  modélisées comme le vrai serveur : un nom pris par un nœud invisible du miroir est refusé (2500)
  et le miroir apprend ce nœud ; avant d'affirmer la corbeille d'un dossier, le miroir relit ce
  qu'il croyait dedans.

### Limites connues

- Le monde en mémoire reste un modèle : un seul appareil local (pas de second système de
  fichiers), pas de fichiers qui changent pendant leur transfert (ticket 013/014), pas de
  latence ni d'ordre des événements distants (le « miroir absent » modélise le retard ; le flux
  lui-même est le ticket 015), et les liens multiples sont modélisés par le seul drapeau
  `HardLinks::Multiple` (deux chemins partageant l'inode seulement dans le test nommé 3).
- Taille bornée (≤ 14 nœuds de départ, profondeur ≤ 4, ≤ 3 manches de ≤ 8 perturbations) pour
  la vitesse et la réduction ; les gros volumes restent couverts par `tests/large.rs` et le ticket
  022. La propriété des garde-fous monte à ~200 nœuds.
- Les limites déjà notées au ticket 010 demeurent (fichier déplacé dans un dossier illisible vu
  comme supprimé, copie de la copie après un crash pendant un renommage en copie de conflit,
  fichier à liens multiples envoyé une fois par chemin ; renommer un tel fichier produit une
  copie de conflit, sans perte).
- Un dossier distant mis à la corbeille avec le seul verdict du dossier (miroir qui ne cascade
  pas, hors contrat) reste localement en `DeletionBlocked` jusqu'aux verdicts des descendants.
- « Une exclusion ne supprime rien » attend les exclusions (ticket 019, déjà prévu dans ses
  critères avec ces générateurs).

### Campagnes longues (hors gate, `--release`)

Commande : `cargo --config 'env.PROPTEST_RNG_SEED="<graine>"' --config
'env.PROPTEST_CASES="<cas>"' test --release -p pdrive-engine --test properties <propriété>`.

- Pendant le développement, graines 1 à 8 et celle de la gate (de 256 à 300 000 cas) : la graine
  de la gate et les graines 1, 2, 3, 4, 5 et 7 ont trouvé les bugs ci-dessus, corrigés au fur et à
  mesure (6 et 8 n'ont rien trouvé de plus), ainsi que des imprécisions des
  invariants eux-mêmes (corrigées en distinguant ce que le moteur peut savoir de ce qu'il ne peut
  pas : course du miroir en retard, limites du ticket 010).
- Sur le code final : `reconciliation_converges_terminates_and_loses_nothing`, graines 2
  (150 000 cas, 39 s), 3 (150 000, 39 s), 9 (400 000, 103 s) et 10 (300 000, 79 s), soit
  **1 000 000 de cas, tous verts** ; `guards_hold_deletions_beyond_the_thresholds_until_confirmed`,
  graine 9, **100 000 cas, verts** (189 s ; suppressions en masse retenues dans environ 90 % des
  cas).
- Dans la gate : graine fixe, 1 024 cas par propriété, ~15 s en debug ; tests du crate : 144, ~16 s.
- Profil d'un échantillon de 2 000 cas : 81 % des perturbations s'appliquent ; toutes les sortes
  d'actions sont exécutées (adoptions, envois, téléchargements, révisions, déplacements des deux
  côtés, corbeilles des deux côtés, copies de conflit, oublis), ~3 400 rapports.

### Essais réels

Aucun : le moteur ne fait aucune E/S (les essais réels de la synchronisation sont le ticket 016).

### Documents mis à jour

ARCHITECTURE § 5 (identité locale partagée entre fichiers), § 6.2 (preuve distante nœud par nœud,
contrat du miroir), § 6.3 (garages des nœuds à jeter, noms de garage et places des lignes, ligne
garée stable, dépendances des lignes, révision après les déplacements, adoption d'une ligne mise de
côté retrouvée), § 15.2 (mise en œuvre des propriétés). Ticket 015 : section « Hérité du ticket
011 » (contrat du miroir). `crates/engine/Cargo.toml` : `proptest` en dépendance de dev, justifiée.
