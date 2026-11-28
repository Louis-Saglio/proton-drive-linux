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
