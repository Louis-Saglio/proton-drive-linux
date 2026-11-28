# 015 — Événements distants : curseur, miroir, relecture par ID

Depends on: 014

## Objectif

Détecter les changements distants par le flux d'événements Drive (exigence de Proton), sans jamais
déduire une suppression d'une absence, et en absorbant l'écho de nos propres écritures.

## Contexte

- **Note 10 § 10 en entier** : principes, tables `volume_state`/`remote_node`/`remote_dirty`/
  `folder_scan`/`own_op`, ingestion, relecture et table de décision, examen de dossier, amorçage et
  `Refresh`, cadence, gardes, écho, invariants S1–S15, scénarios T1–T24, vecteurs de l'annexe A.
- `ARCHITECTURE.md` § 6.6, § 7.2.

## Travail

1. `pdrive-proton` : `latest_event_id`, `events_since(curseur) -> EventPage { events, next, more,
   refresh }`, relecture de nœuds par lots d'IDs (déjà en 003), codes 2061/2501.
2. `pdrive-engine` : fonction pure `decide` (table note 10 § 10.4) et ascendance/périmètre.
3. `pdrive` : ingestion (marques + curseur dans la même transaction), relecture, examen de dossier,
   amorçage (`events/latest` avant tout listing), `Refresh` (miroir jamais vidé, suppressions
   retenues jusqu'au repos), absences confirmées deux fois à ≥ 30 s, quarantaine des indéchiffrables,
   écho absorbé via `intent`/`own_op`.
4. `sync --once` utilise désormais le miroir tenu par les événements (premier lancement : amorçage
   complet).
5. Faux serveur : journal d'événements par volume (IDs opaques non ordonnés, `More`, `Refresh`,
   avance à vide, doublons, désordre, retard de lecture, 2501).

## Critères d'acceptation

- Les scénarios T1–T24 de la note 10 § 10.11 sont des tests (faux serveur), et les invariants
  S1–S15 sont vérifiés par un test de modèle (opérations distantes aléatoires, pannes aléatoires).
- `./gate.sh` vert.

## Hérité du ticket 011 (contrat du miroir, ARCHITECTURE § 6.2)

- Le moteur ne déduit plus côté distant une suppression d'un ancêtre supprimé : **chaque** nœud
  synchronisé disparu doit avoir son propre verdict dans `RemoteObservation::gone`. Le miroir
  cascade donc le retrait d'un dossier (corbeille, suppression, sortie du périmètre) sur tous les
  descendants qu'il connaît, et garde ces verdicts tant qu'une ligne `synced` les nomme (une
  restauration du dossier donne un nouveau lien à sa ligne : seul le miroir connaît encore les
  anciens liens des descendants).
- Il n'affirme le retrait d'un dossier qu'après avoir relu ce qui en est sorti (un nœud déplacé
  hors du dossier avant sa mise à la corbeille n'est pas parti).
- Un refus 2500 (nom pris) nomme le lien en conflit : le relire, pour que le cycle suivant le voie.
- Un nœud jamais vu par le miroir sous un dossier que pdrive met à la corbeille part avec lui dans
  la corbeille Proton (course inévitable, sans perte) ; le test de modèle du critère ci-dessous le
  tolère, mais pas qu'un nœud connu soit supprimé sans verdict.

## Hérité du ticket 012

- `remote_dirty`, `folder_scan` (et `own_op` si `intent` ne suffit pas pour l'écho) ne sont pas
  encore dans le schéma : les ajouter à `crates/pdrive/src/state.rs` et incrémenter
  `SCHEMA_VERSION`. `remote_node` porte déjà `presence` (`active` ou le verdict `RemoteGone`),
  `seen_generation`, `absent_strikes`, `previous_revision_id`, et `volume_state` le curseur
  (`EventCursor`), le mode (`RemoteMode`) et la génération. Pas de `name_hash` dans le miroir
  (note 10 § 10.2 en a un) : à ajouter si la décision en a besoin.
- Le curseur et les marques « à relire » dans la même `StateTransaction`.

## Fichiers concernés

`crates/proton/src/events.rs`, `crates/engine/src/remote_decision.rs`,
`crates/pdrive/src/sync/remote_mirror.rs`, `crates/fake-proton/src/events.rs`.

## Hérité du ticket 014

- L'orchestrateur existe (`crates/pdrive/src/sync/mod.rs`, `sync_once`) : son observation distante
  est `Runner::observe_remote` (listing complet par `RemoteDrive::list`, puis relecture par ID des
  absents et de leurs parents, `RemoteDrive::read_states`) suivie de `sync/mirror.rs::build` (pur)
  et de `replace_mirror` + `VolumeState { mode: Steady }`. C'est **ce bloc** que les événements
  remplacent : ingestion → miroir tenu à jour → `remote_observation`. Le reste du cycle ne change
  pas.
- Le port `RemoteDrive` (`crates/pdrive/src/remote.rs`) aura besoin de `latest_event`,
  `events_since` et d'une relecture **décodée** par ID (nom, révision, SHA-1 : aujourd'hui
  `read_states` ne rend que parent et état) ; l'adaptateur Proton garde les nœuds listés
  (`ListedNode`, clés de dossier comprises) parce que chaque écriture de `DriveClient` en prend
  un : avec les événements, un nœud relu doit pouvoir être décodé puis gardé de même (sa clé
  passe par celle de son parent).
- Les transactions de résultat écrivent déjà le miroir (`Writes::mirror` : nœud envoyé, révision,
  dossier créé, déplacement ; lignes des nœuds oubliés effacées) et l'intention porte les liens
  (`intent.remote`) : de quoi absorber l'écho.
- `sync/mirror.rs` ne donne qu'un verdict, `Trashed` (le nœud ou un ancêtre à la corbeille) ;
  `LeftScope` et `ConfirmedAbsent` restent à poser ici. Un nœud synchronisé déplacé hors du
  dossier synchronisé est aujourd'hui **gelé** (aucun verdict), jamais supprimé.
- Le mode `Steady` est enregistré après chaque listing complet ; l'amorçage par événements doit
  repasser par `Bootstrap` (aucune suppression locale) jusqu'au repos.
