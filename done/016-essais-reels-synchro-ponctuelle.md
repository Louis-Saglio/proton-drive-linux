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

## Hérité du ticket 009

- L'envoi et le téléchargement ont passé l'essai réel (28/11) : formes, codes et hôtes de stockage
  sont reportés dans le faux serveur (`[O]`). Squelette à reprendre : `crates/proton/tests/live_transfer.rs`
  (répétition contre le faux serveur d'abord, `Notes` avec formes et « faits » comparés réel/faux,
  `run-<heure UTC>` remis à la corbeille) et `crates/pdrive/tests/live_cli.rs` (binaire lancé avec
  `PDRIVE_SESSION_FILE`, aucune sortie ne doit contenir un jeton du fichier de session).
- `proton-drive-linux-tests/` contient désormais **`a-verifier-par-louis/`** (fichiers laissés
  exprès pour le contrôle de Louis dans l'application web) : la synchro réelle doit porter sur un
  sous-dossier `run-…` et ne jamais toucher à ce dossier.
- Un `CurrentRevisionID` périmé est refusé par le serveur en **409/2511 sans `Details`** : la copie
  de conflit côté moteur ne peut pas compter sur le serveur pour nommer la révision qui a gagné ;
  `upload_revision` relit le fichier et rend `RevisionChanged { current }`.
- `DriveClient::list_revisions` existe (historique, brouillons compris avec leur `ClientUID` ; plus
  de `ClientUID` une fois validée) : utile pour vérifier qu'une étape n'a créé aucune révision.
- Rythme mesuré : ~1,1–1,6 s par petit fichier (5 à 7 requêtes au limiteur de production), 2 à
  4 Mio/s en envoi et 4 à 9 Mio/s en téléchargement (profil de test non optimisé, un bloc à la
  fois) : prévoir la durée du scénario en conséquence.

## Hérité du ticket 014

- Commandes : `pdrive init --local <dossier> --remote /proton-drive-linux-tests/run-<heure>` (en
  session importée, refus hors du dossier de test) puis `pdrive sync --once [--allow-deletions]`,
  avec `XDG_STATE_HOME` et `XDG_DATA_HOME` temporaires (la base d'état et la corbeille XDG ne
  doivent pas être celles de Louis) et `HOME` temporaire. Squelette de test : le `World` de
  `crates/pdrive/tests/sync_once.rs` (mêmes helpers, mais `PDRIVE_API_URL` absent).
- **Le dossier distant de l'essai doit exister avant `init`** (`pdrive mkdir`).
- Contre le vrai serveur, le limiteur est celui de production (10 requêtes/s, rafales de 20) :
  un `sync --once` d'un petit arbre coûte ~10 requêtes d'amorçage (utilisateur, adresses, « Mes
  fichiers », dossier de test, chemin du dossier synchronisé), puis par cycle la relecture de la
  racine et deux requêtes par dossier listé, puis ~7 requêtes par fichier envoyé (garde bac à
  sable comprise).
- Le nom d'hôte de la machine apparaît dans les copies de conflit créées sur le vrai compte
  (`… (conflicted copy <hôte> <date>).txt`) : c'est voulu, c'est ce que Louis verra.

## Hérité du ticket 015

- `sync --once` observe désormais le distant par le flux d'événements (ARCHITECTURE § 7.2) :
  premier lancement = amorçage (`events/latest` puis examen complet), ensuite seulement les
  pages d'événements et les relectures par ID. L'essai du ticket 015 (`live_sync_once.rs`) a
  passé sur le vrai compte : routes d'événements acceptées, écho absorbé, changements d'ailleurs
  vus dès l'exécution suivante. Le scénario relance `sync --once` (3 fois au plus, 10 s d'écart)
  tant qu'un changement d'ailleurs n'est pas vu : garder ce motif (le flux peut retarder de
  quelques secondes sur l'écriture) et mesurer cette latence (« seen after N run(s) »).
- Contre Proton, une marque d'événement n'est pas relue avant 3 s (`PROTON_READ_DELAY`,
  `remote/proton.rs`) : chaque exécution qui ingère des événements attend ces secondes. Mesurer
  si 3 s suffisent (une relecture périmée identique au miroir cacherait un changement) ; le délai
  est une hypothèse `[S]` de la note 10.
- Une exécution qui laisse une vérification en attente (absence à confirmer à 30 s, relecture
  périmée) finit en `Incomplete` avec « N change(s) in Proton Drive are still being checked » :
  pour une suppression définitive (`Delete`, type 0), il faut deux exécutions à 30 s au moins.
  La corbeille (type 3 + état relu `Trashed`) suffit en une.
- À capturer : la forme réelle d'un événement de restauration (type 2 ou 3 ?), d'un déplacement
  entre dossiers, d'une suppression définitive (incertitudes 2 à 4 de la note 10) ; le faux
  serveur les dérive aujourd'hui de la différence d'état (`fake-proton/src/events.rs` :
  création 1, corbeille 3, restauration 2, révision 2, renommage/déplacement 3, suppression 0).
- Ne jamais vider la corbeille ni supprimer définitivement en essai réel : le type 0 reste testé
  hors ligne seulement.

## Notes d'implémentation

### Fait

- **`crates/pdrive/tests/live_sync.rs`** (`#[ignore]`, hors gate ; répétition
  `rehearsal_against_the_fake_server` dans la gate, rejouée en tête de l'essai réel) : le binaire
  avec la session importée, `HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME` temporaires, dans
  `proton-drive-linux-tests/run-<heure UTC>/`. Étapes : (1) `mkdir`, `init`, premier envoi d'un
  arbre (6 fichiers, 2 dossiers) ; (2) exécution à vide ; (3) édition locale, révision et
  création faites ailleurs ; (4) même fichier édité des deux côtés → copie de conflit locale
  envoyée, relue par `get` et comparée ; (5) renommage et déplacement entre dossiers de chaque
  côté, (5b) dossier renommé ailleurs ; (6) suppression de chaque côté (corbeille Proton ;
  corbeille XDG temporaire, contenu vérifié) ; (7) restauration ailleurs depuis la corbeille
  Proton → re-téléchargée ; (8) exécution à vide, arbre local exact (contenus) et arbre distant
  identique ; `rm` du dossier de l'essai. Chaque exécution doit n'afficher **que** les effets
  attendus (aucun envoi à la place d'un déplacement, etc.) ; aucune sortie ne contient un jeton.
- **Sonde en processus** (dans le test) : client ouvert sur le même fichier de session **le temps
  d'une étape seulement** (deux clients vivants pourraient se faire perdre la session en faisant
  tourner les jetons l'un de l'autre). Elle relève le curseur avant le changement, puis mesure
  quand l'événement du nœud est dans le flux, ses types, et si une relecture par ID faite aussitôt
  est fraîche (attente explicite par sorte : actif, révision changée, nom, parent, corbeille).
  Elle ne déchiffre rien hors du dossier de l'essai (les noms de la racine mis à part, que la
  résolution d'un chemin liste), ne télécharge rien, n'imprime aucun ID. La restauration
  (`DriveClient::restore`, bac à sable du dossier de test) relit le nœud par son ID relevé avant
  la suppression, sans dépendre de ce qu'un listing montre des nœuds à la corbeille.
- **`pdrive sync --once --stats`** : dernière ligne de la sortie d'erreur, `Stats: N requests to
  Proton (R retried), B block transfers, E events in P pages (S resynced), K session refreshes,
  X s waiting for reads to catch up, Y s paced, Z s in all`. Compteurs `ApiClient::traffic()`
  (`pdrive-proton`, chaque tentative, API et blocs séparés, attente du limiteur et entre
  tentatives), `ProtonDrive::events_read()`, attente de `SystemClock::wait_until`.
  ARCHITECTURE § 11.
- Tests hors ligne : `the_traffic_counts_every_attempt_and_the_time_waited` (`proton/tests/api.rs` :
  429 puis succès, compte égal au journal du faux), `stats_count_what_the_run_sent_and_read`
  (`pdrive/tests/sync_once.rs` : requêtes API et transferts de blocs égaux à ce que le faux a
  reçu, événements égaux à ceux qu'il a journalisés), `the_stats_line_gives_counts_and_durations`
  (unitaire du rendu).
- `live_sync_once.rs` (tickets 014–015) **supprimé** : son scénario est entièrement contenu dans
  `live_sync.rs` (envois, exécution à vide, révision envoyée et téléchargée, suppression ailleurs
  vers la corbeille XDG, suppression locale vers la corbeille Proton).

### Essai réel (28/11, une fois, `run-20261128T093101Z/`, remis à la corbeille)

**Réussi du premier coup**, 200 s (219 s avec la répétition). Aucun CAPTCHA, aucun code
d'erreur, aucune nouvelle tentative, aucune attente du limiteur, aucun rafraîchissement de
session, aucun jeton dans une sortie. Chaque changement fait ailleurs a été vu **dès la première
exécution** qui l'a suivi (`seen after 1 run(s)` à chaque étape).

| Exécution | Requêtes | Blocs | Événements | Attente des relectures | Durée |
| --- | --- | --- | --- | --- | --- |
| 1. premier envoi (8 nœuds) | 63 | 6 | 8 (écho, dans la même exécution) | 3 s | 29,0 s |
| 2. à vide | 11 | 0 | 0 | 0 | 4,4 s |
| 3. 1 envoi de révision, 2 téléchargements | 37 | 3 | 3 | 6 s | 13,7 s |
| 4. conflit | 25 | 2 | 2 | 6 s | 11,5 s |
| 5. 4 déplacements | 31 | 0 | 4 | 6 s | 8,1 s |
| 5b. dossier renommé | 17 | 0 | 1 | 3 s | 8,9 s |
| 6. 2 suppressions | 20 | 0 | 2 | 6 s | 9,9 s |
| 7. restauration | 18 | 1 | 1 | 3 s | 4,6 s |
| 8. à vide | 11 | 0 | 0 | 0 | 0,8 s |

Sonde (10 changements de 6 sortes) : l'événement était dans le flux **à la première
interrogation** chaque fois, 0,9 à 4,8 s après la fin de l'écriture — temps d'ouverture de la
sonde compris (identité, clés, « Mes fichiers », listing du dossier) : la latence réelle est plus
courte, la résolution de la mesure ne permet pas de dire de combien. La relecture par ID faite
aussitôt était **chaque fois déjà fraîche**, le listing aussi. Types : création (fichier ou
dossier, par nous ou ailleurs) 1 ; révision 2 ; renommage, déplacement entre dossiers, mise à la
corbeille **et restauration** 3 ; un seul événement par changement, rien pour les parents ni
pour les enfants d'un dossier renommé ; 0 événement étranger sur le volume pendant l'essai.

### Écarts réel / faux (corrigés)

- **Restauration depuis la corbeille : type 3 sur le vrai serveur**, 2 dans le faux serveur
  (`fake-proton/src/events.rs`) et dans `MemoryDrive` : les deux émettent désormais 3 ;
  `proton/tests/events.rs` fixe la forme. Aucun effet sur le moteur (types 2 et 3 sont traités
  pareil : seul l'état relu décide), d'où aucun nouveau test de comportement ; les scénarios
  existants de restauration (`sync_once.rs`, `remote_events.rs`, test de modèle) passent avec le
  nouveau type.
- Note 10 mise à jour : tableau § 3.1 (révision, déplacement, restauration observés), incertitudes
  2, 3, 8 et 9 levées ou précisées ; la 4 (suppression définitive) reste ouverte, le brief
  interdisant toute suppression définitive sur le compte.

### Choix

- Changements « d'ailleurs » par les commandes de diagnostic du binaire (un processus chacun),
  plutôt que par un second `DriveClient` vivant tout l'essai comme le proposait le ticket : un
  client gardé ouvert pendant que le binaire rafraîchit la session tiendrait un jeton de
  rafraîchissement périmé, et le BRIEF interdit de risquer la session. Seule la restauration,
  qu'aucune commande ne fait, passe par la sonde, ouverte et fermée entre deux exécutions.
- Délai de relecture de 3 s **gardé** : aucun retard observé, mais 10 échantillons d'une nuit
  calme ne valent pas preuve sous charge (note 10 § 8.2). À revoir avec les mesures du démon.
- `--stats` est une option visible (et non une variable d'environnement de test) : elle ne
  montre que des nombres et des durées, et servira au diagnostic du démon.

### Limites connues

- La latence d'apparition d'un événement n'est connue que bornée par le temps d'ouverture de la
  sonde (~1 à 5 s) ; une mesure plus fine demanderait une sonde gardée ouverte pendant
  l'écriture, ce que la règle de session ci-dessus exclut avec un écrivain dans un autre
  processus.
- Non exercés en réel (interdits ou hors sujet) : suppression définitive (type 0), `Refresh` d'un
  curseur expiré, perte d'accès ; testés contre le faux serveur seulement.
- Un essai qui s'arrête en cours (`STOP`) laisse son `run-…` dans le dossier de test (jamais
  ailleurs) ; à mettre à la corbeille à la main.

### Tickets mis à jour

`todo/017` (coûts mesurés, double attente de l'écho, compteurs à publier), `todo/023` (squelette,
règle de la sonde, risque d'un démon et de commandes concurrentes sur le même fichier de session).
