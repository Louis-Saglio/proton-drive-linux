# 009 — Essais réels : envoi et téléchargement dans le dossier de test

Depends on: 004, 008

## Objectif

Valider sur le vrai compte, dans `proton-drive-linux-tests/` uniquement, l'aller-retour complet :
envoi de nouveaux fichiers, téléchargement vérifié, nouvelle révision, conflit de révision, et
préparer le contrôle visuel de Louis dans l'application web.

## Règles

Celles du ticket 004 (relire `BRIEF.md`), avec en plus : écritures **uniquement** sous
`proton-drive-linux-tests/run-<horodatage>/`, par un `DriveClient` en mode bac à sable ; ne
télécharger que des fichiers créés par ce test ; ne jamais vider la corbeille ; à la fin, mettre
`run-<horodatage>` à la corbeille **sauf** un dossier `proton-drive-linux-tests/a-verifier-par-louis/`
qui garde quelques fichiers pour le contrôle dans l'application web.

## Travail

1. Test `live_transfer.rs` (`#[ignore]`) : envoie des fichiers de 0 o, 1 o, 4 Mio, 4 Mio + 1 et
   ~20 Mio (contenus pseudo-aléatoires à graine) ; les relit et compare ; envoie une nouvelle révision
   et la relit ; simule un conflit de révision (deux envois depuis la même révision attendue : le
   second doit être refusé) ; vérifie que la liste des révisions est cohérente.
2. Dépose dans `a-verifier-par-louis/` un texte court, une image PNG générée et un fichier de
   ~10 Mio avec son SHA-256 dans un fichier voisin, et écrit dans `docs/premier-essai.md` la
   vérification à faire par Louis dans l'application web (ouvrir, télécharger, comparer le SHA-256).
3. Tout écart avec le faux serveur → correction du faux serveur + test hors ligne.

## Critères d'acceptation

- Essai réel passé, ou échec documenté (étape, code, sans secret) avec la décision prise.
- Temps et débits mesurés, notés. `./gate.sh` vert.

## Fichiers concernés

`crates/proton/tests/live_transfer.rs`, `crates/proton/src/`, `crates/fake-proton/src/`,
`docs/premier-essai.md`.

## Hérité du ticket 005

- `proton-drive-linux-tests/` **existe** à la racine de « Mes fichiers » (créé le 28/11 par
  `live_metadata.rs`). Le trouver par son nom exact parmi les enfants actifs de la racine (seule
  fois où l'on va par nom), puis `Sandbox::TestFolder(son LinkID)` ; voir `live_metadata.rs`
  (`scenario`) pour le squelette : répétition contre le faux serveur d'abord, `run-<heure UTC>`
  remis à la corbeille à la fin.
- Constaté : les enfants à la corbeille ne sont **pas** listés par `children` ; aucune latence de
  listing après écriture sur 9 vérifications.

## Hérité du ticket 006

Le téléchargement n'a jamais parlé au vrai serveur. Points à observer, et à corriger dans le faux
serveur s'ils diffèrent (règles `[S]` aujourd'hui) :
- forme de `GET drive/v2/volumes/{v}/files/{l}/revisions/{r}?PageSize=10&FromBlockIndex=n`
  (`Revision.ID`, `ManifestSignature`, `SignatureEmail`, `Thumbnails[].Type/Hash`,
  `Blocks[].Index/Hash/BareURL/Token`) : ajouter une sonde de forme comme dans `live_read` ;
  `PageSize=10` respecté (une page courte est prise pour la dernière) ;
- hôte des `BareURL` : la garde `api::BlockUrl` n'accepte que `https://<hôte>.proton.me/…`
  (minuscules, sans port) ; si le vrai hôte est autre, le téléchargement s'arrête avant d'envoyer
  quoi que ce soit (`BlockUrl`) : décider en connaissance de cause ;
- le stockage accepte-t-il nos en-têtes de session en plus de `pm-storage-token` (comme pour les
  clients Go) ; réponse à un jeton expiré (404 attendu) ;
- `File.ContentKeyPacket` de nos fichiers en PKESK v6 et blocs en `SEIPDv2`.
Ne télécharger que des fichiers créés par le test, sous le dossier de test : `pdrive get` et
`DriveClient::download` passent par la garde bac à sable (refus avant toute requête de révision ou
de bloc, testé contre le faux serveur).

## Hérité du ticket 007

L'envoi n'a jamais parlé au vrai serveur (le ticket 007 prévoyait l'essai réel ici). À observer,
et à reporter dans le faux serveur (règles `[S]` de `fake-proton/src/upload.rs`) :
- réponse de `POST drive/v2/volumes/{v}/files` (`File.ID`, `File.RevisionID`) et du
  `GET …/links/{l}/revisions/{r}/verification` (`VerificationCode` : 32 octets ? égal aux 32
  derniers octets du `ContentKeyPacket` ?) ; acceptation de nos jetons (`200501` sinon) ;
- hôte des `BareURL` d'envoi (garde `api::BlockUrl` : `https://<hôte>.proton.me/…` seulement ;
  sinon l'envoi s'arrête avant d'envoyer quoi que ce soit, brouillon supprimé) et réponse du
  stockage à un envoi réussi ;
- `delete_multiple` sur un brouillon à nous (le test peut provoquer un échec à mi-chemin, par une
  source qui renvoie une erreur de lecture, pour l'observer) ;
- **lisibilité dans l'application web** d'un fichier pdrive (clé v4 AEAD, contenu `SEIPDv2`,
  `MIMEType: application/octet-stream` : l'aperçu web dépend peut-être du type ; noter ce que voit
  Louis) ;
- `pdrive put` envoie depuis le binaire ; `IntendedUploadSize` est arrondi (rien sous 200 000).

## Hérité du ticket 008

La nouvelle révision et le nettoyage des brouillons n'ont parlé qu'au faux serveur. À observer
sur le vrai, sans secret dans le ticket, et à reporter dans `fake-proton/src/upload.rs` (règles
`[S]` de `create_revision`, `delete_revision`, `download::revision`) :
- **la première ouverture de `live-session.json` par ce code y ajoute `pdrive_client_uid`**
  (réécriture atomique, 0600, autres champs intacts) : vérifier après coup que le fichier garde
  tous ses champs et que la session marche toujours ;
- `POST …/files/{l}/revisions` : forme de la réponse (`Revision.ID`) ; **statut et code** quand
  `CurrentRevisionID` est périmé (le faux répond 409/2500 avec `ConflictRevisionID`, supposé ;
  pdrive relit le fichier de toute façon) — le provoquer avec deux `upload_revision` depuis la
  même révision attendue (le second doit finir en `RevisionChanged`, aucune révision créée) ;
- un `upload_revision` dont la source échoue au 2ᵉ bloc : le brouillon de révision doit être
  relu puis supprimé (`DraftCleanup::Deleted`), le fichier inchangé ;
- 409/2500 d'un brouillon de révision ouvert : présence et forme de `ConflictDraftRevisionID` et
  `ConflictDraftClientUID`. Pas de moyen propre de laisser un brouillon ouvert depuis le test
  (un échec le supprime) : à observer seulement si l'occasion se présente, sinon noter que la
  forme reste celle des SDK (`RevisionConflict.cs`) ;
- `GET …/files/{l}/revisions/{r}?PageSize=1` sur un **brouillon** de révision : répond-il, avec
  `State: 0` ? Sinon pdrive ne supprime jamais ses brouillons de révision (`Kept`, sûr mais à
  corriger : par exemple en se fiant au seul `ConflictDraftClientUID`) ;
- `DELETE …/files/{l}/revisions/{r}` sur notre brouillon : réponse (1000 ? 202 ?) ;
- une révision envoyée par pdrive sur un fichier créé par pdrive est lisible dans l'application
  web, et l'ancienne apparaît dans l'historique des versions ;
- `pdrive put --replace` depuis le binaire.

## Notes d'implémentation

### Fait

- **`crates/proton/tests/live_transfer.rs`** (`#[ignore]`, scénario unique répété d'abord contre
  le faux serveur, dans la gate : `rehearsal_against_the_fake_server`). Sous
  `proton-drive-linux-tests/run-<heure UTC>/`, par un `DriveClient` en `Sandbox::TestFolder` :
  envoi de 0 o, 1 o, 4 Mio, 4 Mio + 1 et 20 Mio + 12 345 (octets pseudo-aléatoires à graine),
  téléchargement vérifié et comparaison octet pour octet (rapport `Matched`/`Matched`/`Valid`
  exigé) ; nouvelle révision relue ; second `upload_revision` depuis la même révision attendue →
  `RevisionChanged { current }`, historique inchangé ; sondes brutes (seules requêtes hors des
  méthodes de `DriveClient`, toutes sur nos propres fichiers du run) : `links`, révision avec
  `PageSize=10`, puis pages de 2, liste des révisions, `POST …/revisions` sur un
  `CurrentRevisionID` périmé, puis sur le bon pour **laisser un brouillon ouvert exprès** (lu,
  listé, données de vérification), nettoyé par l'envoi suivant ; sources qui échouent au 2ᵉ bloc
  (révision et nouveau fichier) → `DraftCleanup::Deleted`, fichier intact, nom libéré ; dépôt
  dans `a-verifier-par-louis/<run>/` ; `run-…` à la corbeille. Le rapport compare au faux serveur
  la **forme** de six réponses et douze « faits » (codes, pages, hôtes, états) ; il vérifie à la
  fin que `live-session.json` garde ses champs et son mode 600 (noms de champs seulement).
- **`crates/pdrive/tests/live_cli.rs`** (`#[ignore]`, répété contre le faux serveur dans la gate) :
  le binaire avec la session importée — `mkdir`, `put` (5 Mio + 3), `get` et comparaison, `put`
  refusé sans `--replace`, `put --replace` (1 Mio + 17), `get`, `ls --long`, `rm` du dossier ;
  aucune sortie ne doit contenir une valeur du fichier de session (lue avant et après chaque
  commande, jamais affichée). Dépendance de test ajoutée : `serde_json` (déjà dans l'arbre).
- **Historique des versions** : `DriveClient::list_revisions(&LinkId) -> Vec<RevisionSummary>`
  (`RevisionState::{Draft, Active, Obsolete}`, taille, `ClientUID`), route
  `GET drive/v2/volumes/{id}/files/{id}/revisions` ajoutée à la liste blanche (`ReadOnly`, sans
  paramètre ; `…/restore` reste refusé, test `the_version_history_is_read_only_…`). Le ticket
  exige de vérifier « que la liste des révisions est cohérente » : sans elle, impossible de prouver
  qu'un envoi refusé n'a rien créé.
- **`MIMEType` d'après l'extension** (`media_type`, table `MEDIA_TYPES` dans `drive/upload.rs`,
  insensible à la casse ; inconnue ou absente → `application/octet-stream`) : l'aperçu de
  l'application web ne dépend que de ce champ (`preview.ts:37-49`) et le client Windows officiel
  le déduit aussi de l'extension. Sans cela, le contrôle visuel demandé par ce ticket (texte,
  image) n'aurait montré qu'un bouton « télécharger ». Tests : unitaire (table en minuscules, sans
  doublon) et `the_media_type_follows_the_extension_…` (gardé par le faux serveur).
- **Faux serveur corrigé d'après le réel** (règles `[O]`, tests mis à jour) : `CurrentRevisionID`
  périmé → **409/2511 sans `Details`** (était 409/2500 avec la révision active, supposé) ; nouvelle
  route `GET …/files/{l}/revisions` (brouillon listé avec son `ClientUID`, `ClientUID` nul une fois
  validée) ; `GET …/revisions/{r}` : `ClientUID` et signataires vides pour un brouillon, champs
  obsolètes présents (`Thumbnail`, `ThumbnailHash`, `ThumbnailSize`, `SignatureAddress`,
  `IsImported`, `Sdk`, `ThirdParty`), et par bloc `EncSignature`, `SignatureEmail`, `URL` remplis.
  Le test hors ligne qui aurait détecté l'écart de code est
  `a_revision_committed_elsewhere_right_before_the_draft_is_refused_by_the_server` (il passe
  désormais par la réponse 2511 et exige toujours `RevisionChanged` sans aucun bloc envoyé) et le
  test unitaire du faux `a_new_revision_is_opened_only_on_the_current_one_…`.
- `run_name` passé dans `tests/common/` (partagé avec `live_metadata`).
- `docs/premier-essai.md` : lignes 005 et 009 du tableau, section « À vérifier par toi dans
  l'application web » (ouvrir, historique des versions, `sha256sum -c`). ARCHITECTURE § 4.5
  (type MIME, constats sur les révisions, historique), § 14 (résultats), § 15 (faux serveur), § 18
  (risques levés / restants). Tickets 016 et 022 complétés (« Hérité du ticket 009 »).

### Résultats des essais réels (28/11, une fois chacun, `--nocapture`)

`live_transfer` : **réussi du premier coup**, 59,3 s, 0 rafraîchissement, 0 CAPTCHA, 0 relecture
pour latence de listing, aucune réponse inattendue.

| Étape | Envoi | Téléchargement |
| --- | --- | --- |
| 0 o | 1,11 s | 0,64 s |
| 1 o | 1,65 s | 0,69 s |
| 4 Mio (1 bloc) | 1,95 s, 2,05 Mio/s | 1,11 s, 3,60 Mio/s |
| 4 Mio + 1 (2 blocs) | 2,12 s, 1,89 Mio/s | 1,09 s, 3,67 Mio/s |
| 20 Mio + 12 345 (6 blocs) | 4,69 s, 4,26 Mio/s | 2,27 s, 8,80 Mio/s |
| nouvelle révision 4 Mio + 100 | 2,06 s, 1,94 Mio/s | 1,07 s, 3,73 Mio/s |
| 10 Mio (pour Louis) | 3,10 s, 3,22 Mio/s | 1,58 s, 6,33 Mio/s |

(Profil de test non optimisé, un bloc à la fois : bornes basses.) Constats :

- Tous les fichiers relus **identiques**, manifeste signé valide, taille et SHA-1 déclarés
  concordants, `ContentKeyPacketSignature` valide ; nos jetons de vérification acceptés (aucun
  200501), `x-pm-appversion` accepté pour les blocs.
- `BareURL` (envoi et téléchargement) sur **`zrh-storage.proton.me`** : la garde `api::BlockUrl`
  convient telle quelle ; le stockage accepte nos en-têtes de session avec `pm-storage-token`.
- `PageSize=10` respecté (6 blocs d'un coup) ; pages de 2 : `[1,2]`, `[3,4]`, `[5,6]`.
- Second envoi depuis la même révision attendue : `RevisionChanged` (relecture de pdrive), rien
  créé. Le serveur, lui, refuse un `CurrentRevisionID` périmé en **409/2511 sans `Details`**
  (aucun brouillon ouvert) : la protection contre B249 est donc **double** (relecture + serveur).
- Brouillon de révision ouvert : `GET …/revisions/{r}?PageSize=1` répond, `State` 0, avec notre
  `ClientUID` ; il est **listé** par `GET …/revisions` ; l'envoi suivant reçoit le 2500 qui le
  nomme avec `ConflictDraftClientUID` = le nôtre, le supprime (`DELETE` accepté), réussit ; la
  relecture du brouillon supprimé donne 422/2501.
- Révision et nouveau fichier dont la source échoue au 2ᵉ bloc : brouillons supprimés
  (`DELETE …/revisions/{r}` et `delete_multiple`), `POST links` du brouillon supprimé → 0 lien,
  le nom est libre (renvoi réussi).
- `VerificationCode` : 32 octets, différent des 32 derniers octets du `ContentKeyPacket` (le faux,
  qui en tire un au hasard, est juste).
- Formes : `links` de nos fichiers, création de brouillon, données de vérification : 0 écart ;
  révision, liste, lecture d'un brouillon : écarts ci-dessus, corrigés dans le faux.
- `live-session.json` après coup : mode 600, champs d'origine intacts (dont un champ `source`
  inconnu de pdrive, conservé) + `pdrive_client_uid` ; la session marche toujours (essai du
  binaire juste après).

`live_cli` : **réussi**, 21,7 s avec la répétition ; `mkdir` 0,75 s, `put` 5 Mio 2,08 s
(2,4 Mio/s), `get` 1,86 s (2,7 Mio/s), `put` sans `--replace` refusé (code 1, message attendu),
`put --replace` 1 Mio 1,88 s, `get` 4,05 s, `ls --long` 3,94 s, `rm` 2,54 s. Chaque commande
du binaire refait identité, clés, amorçage et résolution du chemin, d'où ~1–2 s de base ; les deux
commandes à ~4 s n'ont pas été expliquées (le fichier de session ne peut pas être inspecté depuis
cet environnement pour savoir si un rafraîchissement a eu lieu ; aucun message d'erreur ni de
réessai). Aucune sortie ne contenait de secret.

Restent pour Louis : `proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/`
(`bonjour.txt` en deux versions, `image.png`, `aleatoire-10Mio.bin`, `aleatoire-10Mio.bin.sha256`)
et la marche à suivre dans `docs/premier-essai.md`. Les dossiers `run-20261128T024649Z` et
`cli-…` sont dans la corbeille de Proton Drive.

### Choix

- Sondes **brutes** en écriture (`POST …/revisions` sur un `CurrentRevisionID` périmé, puis sur le
  bon) : la relecture de pdrive empêche par construction la première d'être envoyée ; c'était la
  seule façon d'observer la protection du serveur et un brouillon ouvert, deux points hérités des
  tickets 007/008. Elles ne visent qu'un fichier créé par le run, dans le dossier de test, et un
  serveur qui aurait accepté la requête périmée aurait arrêté l'essai (`STOP`).
- Les observations non critiques (pages de 2, lecture d'un brouillon, relecture d'un brouillon
  supprimé) sont **consignées** même en cas de refus, sans arrêter l'essai ; tout ce qui touche à
  l'intégrité (contenu, historique, brouillons laissés, sortie avec secret) arrête au premier écart.
- `a-verifier-par-louis/` garde un sous-dossier **par run** : relancer l'essai ne bute jamais sur
  un nom pris et ne réécrit rien de ce que Louis a pu ouvrir.
- PNG écrit à la main (blocs zlib « stored », CRC-32 et Adler-32 testés) plutôt qu'une dépendance
  pour une image de test.

### Limites connues

- **La lisibilité par l'application web reste à confirmer par Louis** (clé v4 AEAD, `SEIPDv2`,
  aperçu d'après le `MIMEType`, historique des versions) : rien de ce que pdrive peut faire seul ne
  le prouve ; tout ce qui pouvait l'être côté serveur l'a été.
- Débits mesurés en profil de test non optimisé ; à remesurer en `--release` (ticket 022).
- `ConflictDraftClientUID` d'un **autre** client n'a pas été observé (aucun autre client) ; la
  forme reste celle des SDK.
- Les deux commandes du binaire à ~4 s ne sont pas expliquées (voir plus haut).
