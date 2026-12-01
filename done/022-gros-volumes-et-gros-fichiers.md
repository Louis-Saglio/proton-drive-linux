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

## Hérité du ticket 007

- Les deux bornes de mémoire des transferts sont désormais mesurées en **octets du tas**
  (allocateur de test `peak_alloc`, `download_memory.rs` et `upload_memory.rs`, chacun seul dans
  son binaire), plus en RSS (instable sous charge) : 20,3 Mio (téléchargement) et 20,4 Mio
  (envoi) de pic pour 64 Mio, identiques d'un essai à l'autre, bornes à 6 blocs. Pour un fichier
  creux de 5 Gio, `FakeProton::discard_uploaded_content()` existe (le faux serveur ne garde que
  les condensats, ni les octets ni les corps dans son journal).
- L'envoi est séquentiel (un bloc lu, chiffré, contrôlé, annoncé et envoyé à la fois ; un
  `POST drive/blocks` par bloc, comme le SDK C#) : le parallélisme (deux blocs en vol) reste à
  faire ici. Le contrôle de chaque bloc le déchiffre en entier (comme le SDK JS) : le C# ne
  déchiffre qu'un préfixe de 16 octets, à envisager si le temps CPU compte.
- `XAttr` est limité à 65 535 octets (note 03 § 13) et `BlockSizes` y grandit de ≈ 8 octets par
  bloc : au-delà d'environ 30 Gio, à vérifier (et à refuser proprement avant l'envoi).

## Hérité du ticket 009

- Débits mesurés sur le vrai compte (28/11, profil de test **non optimisé**, un bloc à la fois,
  stockage `zrh-storage.proton.me`) : envoi 1,9–4,3 Mio/s (20 Mio en 4,7 s), téléchargement
  3,6–8,8 Mio/s (20 Mio en 2,3 s) ; un petit fichier coûte ~1,1–1,6 s, surtout en requêtes
  (brouillon, vérification, `drive/blocks`, stockage, validation, puis relecture). Mesurer en
  `--release` avant de conclure sur le parallélisme ; le gain attendu est surtout sur les petits
  fichiers nombreux (plusieurs transferts simultanés), le limiteur (10 req/s) devenant alors la
  borne.
- Le serveur respecte `PageSize` (pages de 2 essayées : `[1,2]`, `[3,4]`, `[5,6]`) : le listing par
  pages de 10 est sûr pour les gros fichiers.

## Hérité du ticket 015

- Le rafraîchissement du miroir (`sync/remote_mirror.rs`) tient le miroir et toutes les marques
  en mémoire (`HashMap`), recharge `folder_scan` à chaque tour, et `descendants`/`examine`
  parcourent le miroir entier (O(n) par verdict sur un dossier, par dossier examiné) : à mesurer
  sur 50 000 nœuds, à l'amorçage (un examen par dossier, relectures par lots de 100) comme après
  un `Refresh` (chaque nœud relu par ID). Un index des enfants par parent peut s'imposer.
- Un amorçage s'arrête au bout de `MAX_ROUNDS` (1 000) tours : sans dommage (le mode reste
  `Bootstrap`, aucune suppression locale ; la suite au prochain cycle), mais à vérifier sur une
  arborescence profonde.

## Hérité du ticket 017

- Le démon fait **une exécution complète par déclencheur** : chaque changement local (après 2 s de
  calme), chaque page d'événements non vide, chaque échéance relance `sync_once`, scan local
  complet compris. Mesurer sur 50 000 fichiers le coût d'une exécution sans changement (scan +
  réconciliation) et sa fréquence sous une édition continue (au plus une toutes les 2 à 10 s) ;
  si c'est trop, le rescan partiel des dossiers sales, avec la règle héritée du ticket 012 (source
  et destination d'un déplacement dans le même passage, réexamen final), est à faire ici.
- Les **travailleurs** (4 transferts en parallèle) et un **fil d'événements** séparé ne sont pas
  faits (ARCHITECTURE § 10) : les transferts passent un à un par le fil de contrôle. Avec des
  travailleurs, le contrôle reste seul écrivain : un travailleur rend un résultat, le contrôle
  écrit sa transaction (§ 9) ; l'arrêt (`SIGTERM`) abandonne les transferts en cours après la
  grâce, leurs intentions journalisées.
- Chaque écriture locale de pdrive (un téléchargement publié) produit un événement inotify qui
  déclenche une exécution de plus, sans effet : à compter dans la mesure (deux requêtes de plus
  contre Proton par rafale de téléchargements).

## Hérité du ticket 019

- Le miroir suit aussi les sous-arbres exclus (événements relus, nœuds gardés) : c'est ce qui rend
  `exclude remove` immédiat, mais un très gros dossier exclu (la raison d'exclure) coûte des
  relectures et de la mémoire. À mesurer ; si c'est trop, ne plus examiner (`folder_scan`) les
  dossiers exclus et les examiner `Deep` à l'inclusion.
- `reconcile` et `pair` calculent l'appartenance aux dossiers exclus par une remontée des parents
  mise en cache (linéaire) ; `exclusion::excludable` refait un `pair` complet par dossier exclu.

## Notes d'implémentation

Consigne de Louis reçue en cours de ticket (01/12) : **pas d'exigence de montée en charge**, ne
rien solliciter chez Proton. La phase « 50 000 fichiers » n'a donc **pas été menée à terme** (le
processus a été arrêté à sa demande pendant le premier envoi, après plus de 25 min contre le faux
serveur) ; les objectifs chiffrés du ticket deviennent des limites connues, écrites dans
`ARCHITECTURE.md` § 4.5 et § 5. Aucun appel au vrai serveur dans ce ticket (aucun essai réel).
Les tickets de suite ouverts en cours de route (026 « mémoire à 100 000 fichiers », 027
« transferts parallèles et limite `XAttr` ») ont été supprimés comme demandé.

### Fait

- **Mesure** : `crates/pdrive/tests/scale.rs` (ignoré, release, < 3 min) : le binaire contre le
  faux serveur sur un arbre de 2 500 fichiers en 100 dossiers par défaut (`PDRIVE_SCALE_TOP`
  l'agrandit : 40 donne les 50 000 fichiers en 2 000 dossiers du ticket) — premier envoi,
  exécution sans changement (aucune liste de l'arbre distant exigée, < 20 requêtes), 100 éditions,
  premier téléchargement par un second poste, puis le même en processus pour le tas ; fichiers de
  64 Mio et 5 Gio téléchargés puis envoyés (fichier creux), avec un pic exigé identique à 8 Mio
  près. `pdrive sync --once --stats` finit désormais par `peak memory N MiB` (`VmHWM` de
  `/proc/self/status`, fonction pure `peak_resident` testée).
- **Faux serveur** (il était le goulot, pas pdrive) : `TCP_NODELAY` sur la socket d'écoute (Nagle
  + ACK retardé : 40 ms par réponse de plus de 1 Kio ; 1 250 fichiers en 229 s → 18 s) ; journal
  d'événements par différence contre le dernier état décrit, sans copie et seulement après une
  requête qui peut changer un lien (avant : copie du Drive entier par requête et recherche
  quadratique des liens supprimés) ; `log_paths_only` ; `DriveBuilder::file_of_zeros` (5 Gio en
  deux blocs partagés, `FakeBlock::data` devient un `Arc<Vec<u8>>`).
- **pdrive, mémoire** : `LinkId`/`RevisionId` en `Arc<str>` ; `SharedIds` au chargement de l'état
  synchronisé et du miroir (miroir 549 → 188 octets par entrée, observation distante 604 → 218) ;
  plus de clone de l'état synchronisé par cycle (`SyncedTree::into_nodes`), copies du cycle
  précédent libérées avant les chargements ; validation de `SyncedTree::new` sans copier les
  noms ; l'adaptateur Proton ne garde plus que les dossiers (`ListedNode` d'un fichier coûtait
  ≈ 5 Kio : la clé d'un dossier, 2 Kio, y était stockée en place). Pour cela,
  `DriveClient::download_seen` / `upload_revision_seen` (`SeenFile { link_id, parent, revision }`)
  et le port `RemoteDrive::download` / `upload_revision` reçoivent le parent attendu (pris dans le
  miroir par l'orchestrateur ; `MemoryDrive` vérifie le parent comme Proton). Un déplacement ou une
  corbeille relit le nœud par ID (une requête de plus, pour ces actions rares). `ListedNode::set_revision`
  supprimé (plus d'appelant).
- **Test rendu explicite** : `cli_status::a_file_being_written_is_syncing_until_it_is_uploaded`
  dépendait, sans le dire, des 40 ms par réponse du faux serveur pour voir « Syncing 2 files » ;
  l'envoi y est désormais ralenti d'une seconde par une panne injectée (`Fault::Delay`), ce qui
  garantit la fenêtre au lieu de compter sur un délai TCP accidentel.

### Mesures (release, faux serveur, `VmHWM` du binaire)

| Scénario | Avant | Après |
| --- | --- | --- |
| 2 500 fichiers, premier envoi | 44,0 Mio | 30,1 Mio, 30,0 s, 22 940 requêtes |
| sans changement | 26,9 Mio | 23,9 Mio, 0,1 s, 11 requêtes, 0 liste de l'arbre |
| 100 éditions | 33,2 Mio, 1 413 requêtes | 30,0 Mio, 1,4 s, 1 215 requêtes |
| premier téléchargement (autre poste) | 39,3 Mio ; tas 20,7 Mio (*) | 26,4 Mio, 38,6 s ; tas 10,5 Mio |
| 64 Mio ↓ / ↑ | — | 42,1 / 43,1 Mio |
| 5 Gio ↓ / ↑ | 46,5 / 44,8 Mio | 38,4 Mio en 17,4 s / 43,3 Mio en 33,4 s |

(*) tas mesuré après le passage des identifiants en `Arc<str>`, avant les autres corrections.

Tas par entrée (2 600 entrées) : exécution sans changement ≈ 2,4 Kio (dont `reconcile` ≈ 1 Kio et
la validation de `SyncedTree` ≈ 1 Kio au pic, état synchronisé 538 o, observation 218 o, scan
209 o, miroir 188 o), premier téléchargement ≈ 4,2 Kio. À 5 000 fichiers (avant les corrections
de mémoire) : premier envoi 111 s / 68 Mio, sans changement 0,1 s / 36,5 Mio.

### Limites connues (dans `ARCHITECTURE.md`)

- Par extrapolation, ≈ 250 Mio (sans changement) et ≈ 420 Mio (premier téléchargement) à
  100 000 fichiers : au-dessus des 200 Mio visés ; pas d'exigence de Louis, non poursuivi.
- Temps du premier envoi superlinéaire à 50 000 fichiers contre le faux serveur, part de pdrive
  non mesurée (mesure arrêtée). Le faux serveur garde des recherches linéaires de liens.
- Coût d'un très gros dossier exclu non mesuré.
- Transferts : un bloc à la fois, un transfert à la fois (le parallélisme est abandonné : BRIEF).
- `XAttr` limité à 65 535 octets (`BlockSizes` ≈ 8 octets par bloc) : au-delà d'environ 30 Gio, un
  envoi serait refusé à la validation plutôt que d'avance ; la règle exacte n'est pas vérifiée.
- Le rescan reste complet à chaque exécution du démon (0,1 s sur 5 000 fichiers) : le rescan
  partiel n'est pas justifié par les mesures.

### Choix

- `download_seen` / `upload_revision_seen` gardent les types d'erreur de `download` /
  `upload_revision`, dont ils sont le cœur (les seconds n'en sont que des enveloppes) ; `Fetch`
  et `Effecting` restent les erreurs partagées des aides de l'adaptateur et de l'orchestrateur,
  comme avant ce ticket : le ticket 025 tranchera ces écarts au skill avec le reste.
- Outils de profilage absents (`missing_tools.md`) : mesures par `VmHWM`, `peak_alloc` et
  `/proc/self/stat`.
