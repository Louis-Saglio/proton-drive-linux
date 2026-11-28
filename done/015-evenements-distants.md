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

## Notes d'implémentation

### Fait

- **`pdrive-proton`** : `events.rs` (`latest_event`, `events_since` → `EventPage::{Events,
  Refresh}`, `EventKind` dont `Unknown(n)`, `CursorRefused` 2061, `VolumeUnavailable` 2501 hors
  404 nu), `EventId`, deux routes de lecture ajoutées à la liste blanche, `ApiCode::InvalidId`
  (2061). `drive.rs` : `list_children` (IDs, toutes les pages ; `list_folder` s'en sert),
  `read_nodes` → `NodeRead::{Decoded, Locked}` (déchiffré seulement avec la clé du parent donnée
  par l'appelant), `clear_state` partagé avec `read_link_states`, `ApiBase::target()`.
- **`pdrive-engine`** : `remote_decision.rs` — types du miroir (déplacés de `state.rs`, qui les
  réexporte ; `MirrorPresence::Pending` ajouté, `absent_strikes` retiré au profit de
  `remote_dirty.absent_since`), `ingest`, `mark` (fusion idempotente), `ancestry`, `decide` (table
  de la note 10 § 10.4), `examine`, `descendants`.
- **`pdrive`** : schéma 4 (`remote_dirty`, `folder_scan`, présence `pending`) ; port `RemoteDrive`
  refait (plus de `list` : `observe_root`, `latest_event`, `events_since`, `read_nodes`,
  `read_placements`, `list_children`, `read_delay`) ; adaptateur Proton qui déverrouille à la
  demande la chaîne des parents sous la racine synchronisée seulement (rien n'est déchiffré
  ailleurs sur le volume) et charge à la demande les nœuds qu'une écriture touche ; `MemoryDrive`
  devenu un volume avec flux d'événements et pannes ; `sync/remote_mirror.rs` (amorçage,
  ingestion, examens, relectures, repos ; ARCHITECTURE § 7.2) à la place de `sync/mirror.rs` ;
  `sync --once` passe le mode du miroir à `hold_deletions` ; reprise et effets replanifiés
  marquent leurs liens à relire (et le lien d'un refus 2500) ; `Problem::RemoteStillChecking` ;
  `SyncError::VolumeUnavailable` ; `Clock::wait_until`.
- **Faux serveur** : journal d'événements calculé par différence d'état autour de chaque requête
  et de chaque `change_drive` (création, corbeille, restauration, révision, renommage,
  déplacement, suppression ; rien pour un brouillon ni pour les descendants), IDs opaques non
  ordonnés, pages (`More`), `Refresh`, avance à vide, doublons, inversion, 2061, 2501,
  événements fabriqués (type inconnu, sans `Link`), relectures en retard (`serve_stale_links`).

### Tests (critères d'acceptation)

- T1–T24 : `crates/pdrive/tests/remote_events.rs` (24 scénarios sur `MemoryDrive`, vraie base,
  `sync_once`) ; T15 et les invariants S1–S15 : `crates/pdrive/tests/remote_events_model.rs`
  (test de modèle, 40 graines dans la gate, campagne de 8 000 graines — 100 à 8 099 — passée, 19 min en profil release) ; T17 (404 nu) dans
  `crates/proton/tests/events.rs`. Table de décision : `crates/engine/tests/remote_decision.rs`.
  Bout en bout du binaire contre le faux serveur (vrai adaptateur) : six scénarios ajoutés à
  `sync_once.rs` (dossier sorti puis rentré, restauration depuis la corbeille, `Refresh`,
  événements doublés/inversés/paginés, 2501, événements ailleurs sur le volume). Toute la suite du
  ticket 014 (bout en bout, crash à chaque frontière, désormais aussi aux transactions du
  miroir) passe sans changement de ses attentes.

### Défauts trouvés par le test de modèle (corrigés, chacun fixé par la campagne)

1. Après un `Refresh`, un enfant connu resté dans son dossier n'était que « vu » : renommé ou
   révisé, il n'était jamais relu. En renouvellement, chaque enfant listé est relu par ID.
2. Les relances de liens que le miroir ne suit pas (création annoncée illisible, événements
   ailleurs) empêchaient le repos, donc `Steady`, donc toute suppression locale pendant 15 min :
   elles ne retiennent plus rien.
3. **Lecture en retard sur l'événement** (I6) : une relecture périmée identique au miroir cachait
   le changement pour toujours. Délai de relecture des marques d'événement (`read_delay`, 3 s
   contre Proton), attendu par `sync --once` (`Clock::wait_until`).
4. Pendant un renouvellement, aucun événement ne corrige une lecture périmée : plus rien n'est
   relu avant le délai compté depuis la mise en place du curseur (marques nouvelles comme
   anciennes).
5. Une marque reprogrammée par un examen du même tour était lue quand même (liste des dues
   calculée avant les examens).
6. En renouvellement, un dossier trouvé déplacé n'était pas examiné : ce qu'on y avait créé
   pendant que les événements étaient perdus restait inconnu.
7. Une marque en recul (nœud qui attend ses ancêtres) n'était pas avancée quand l'ancêtre
   arrivait : `read_after` (plancher du délai, ne recule jamais) séparé de `not_before` (recul,
   qu'une nouvelle marque avance).
8. Un nœud dont le nom ne se déchiffrait pas (son parent venait de quitter le dossier
   synchronisé côté serveur) était placé « dedans » d'après le miroir périmé et entrait dans le
   miroir indéchiffrable, gelé pour toujours : un nœud indéchiffrable est placé sur les seules
   lectures fraîches, en clair (`Trust::ReadsOnly`).
9. Un nœud recevait `LeftScope` d'après la place, en retard, d'un ancêtre dont le propre
   changement attendait encore son délai de relecture, et rien ne le corrigeait : un nœud n'est
   pas décidé tant qu'un ancêtre a une marque pas encore due ; il l'attend.
10. (Double de test) `MemoryDrive` décidait du déchiffrement sur l'arbre courant au lieu de
   l'instantané en retard qu'il servait.

### Choix

- Discipline B de la note (§ 6) : curseur avancé dès que les marques sont écrites, dans la même
  transaction ; un nœud en échec ne bloque jamais le curseur.
- `sync --once` ne garde pas l'état `Stopped` dans `volume_state` : 2501 est une erreur qui
  arrête l'exécution sans rien écrire ; une racine changée, la garde de racine existante (lue par
  ID à chaque cycle, avant tout accès au miroir).
- Pas de table `own_op` : un seul écrivain séquentiel, l'intention porte les liens, le résultat
  est écrit dans le miroir dans la transaction qui la clôt ; l'écho relu donne `Seen`.
- Un nom indéchiffrable entre dans le miroir comme tel (le moteur gèle et signale) plutôt qu'en
  quarantaine hors miroir : le nœud reste connu, rien n'est supprimé, et la marque ne bloque pas
  le repos.
- Les indices de l'événement (`ParentLinkID`, `IsTrashed`) ne sont pas stockés : seul l'état relu
  décide (YAGNI).
- `replace_mirror` (ticket 014) retiré : le miroir n'est plus jamais remplacé en bloc.
- Délai de relecture : 3 s contre Proton (hypothèse `[S]` de la note), 0 contre le faux serveur
  (pas de réplicas : les tests de bout en bout ne paient pas d'attente) ; le test de modèle
  simule des réplicas en retard jusqu'à 3 s.

### Limites connues

- Une page `More` qui n'avance pas remet les événements à l'exécution suivante ; les marques
  restées d'une exécution précédente sont alors relues sans délai (une lecture périmée est
  corrigée par ces événements à l'exécution suivante).
- Pas de vérification périodique facultative (note 10 § 10.6) ; pas de garde de masse dédiée aux
  événements : celle du moteur (§ 6.7) s'applique (T22).
- Une suppression définitive (type 0) demande deux exécutions de `sync --once` à 30 s au moins ;
  `sync --once` le dit (`still being checked`).
- Le coût d'un `Refresh` sur un grand arbre (chaque nœud relu par ID) et la mémoire du
  rafraîchissement restent à mesurer (ticket 022, note ajoutée).

### Essai réel (28/11, `live_sync_once.rs`, une fois)

Réussi dans `proton-drive-linux-tests/sync-20261128T080556Z/` (remis à la corbeille) : routes
d'événements acceptées avec notre `x-pm-appversion` (incertitude 11 de la note 10 levée),
amorçage, écho des quatre envois absorbé (deuxième exécution sans effet, 4,4 s), révision envoyée
ailleurs et mise à la corbeille vues dès l'exécution suivante (12,5 s, délais de 3 s compris),
suppression locale vers la corbeille Proton ; 69,6 s, aucun CAPTCHA, aucun jeton affiché. Le
scénario relance désormais `sync --once` (3 fois au plus) tant qu'un changement d'ailleurs n'est
pas vu : il n'en a pas eu besoin.

### Tickets mis à jour

`todo/016` (essai réel complet : latence et délai à mesurer, formes d'événements à capturer),
`todo/017` (démon : minuterie d'événements, `wait_until` non bloquant, `Offline` sur panne du
flux, `RemoteStillChecking` dans `status`), `todo/022` (coût d'un `Refresh` et mémoire du
rafraîchissement).
