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
