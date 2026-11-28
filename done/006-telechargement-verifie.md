# 006 — Téléchargement vérifié (`pdrive get`)

Depends on: 005

## Objectif

Télécharger la révision active d'un fichier en flux, en mémoire bornée, avec **toutes** les
vérifications, vers un fichier temporaire qui n'est publié que si tout a vérifié.

## Contexte

- `ARCHITECTURE.md` § 4.5 (téléchargement), § 8.2.
- Note 03 § 10 (révision et blocs paginés, `BareURL` + `Token`, en-tête `pm-storage-token`,
  déchiffrement par la clé de session du `ContentKeyPacket`, formats SEIPDv1 et SEIPDv2), § 11,
  § 12, § 13 (constantes : jeton de téléchargement 30 min), § 14 (les SDK écrivent avant de
  vérifier ; nous non).
- Note 12 § 4.3 (B84 : lecture de bloc courte qui tronque en silence ; B85 : blocs pas toujours de
  4 Mio).

## Travail

1. `download(nœud, destination: &mut impl Write) -> DownloadReport` : pages de blocs, au plus deux
   blocs en mémoire, URLs relistées une fois si elles expirent en cours de route ; vérifie pour chaque
   bloc le SHA-256 du chiffré contre la liste, la signature du manifeste (clé d'adresse de l'auteur,
   `core/v4/keys/all` avec cache), la longueur totale et le SHA-1 du clair contre les xattr ; rend un
   rapport explicite (`Verified`, ou erreur typée : hash de bloc, manifeste, taille, SHA-1).
2. Les deux formats de contenu (SEIPDv1 ancien, SEIPDv2 AEAD actuel) : vecteurs de
   `dotnet-crypto/tests/data/pgp/` (`key_packet_v4.b64`, `key_packet_v6.b64`, `data_packet.b64`…)
   copiés dans les fixtures avec leur licence.
3. Respect de la garde bac à sable (refus hors du dossier de test en mode essai).
4. Faux serveur : routes révision/blocs et stockage de blocs ; la fabrique de comptes sait créer un
   fichier de N blocs (v1 ou v2) ; injections : bloc modifié, bloc tronqué, URL expirée, 503 sur un
   bloc, manifeste invalide.
5. `pdrive get /chemin/distant <fichier_local>` : écrit dans `<fichier_local>.pdrive-part` puis
   renomme sans écraser (`RENAME_NOREPLACE`) seulement si vérifié.

## Critères d'acceptation

- Contre le faux serveur : fichiers de 0 octet, 1 octet, 4 Mio exactement, 4 Mio + 1, 3 blocs ;
  formats v1 et v2 ; chaque injection donne l'erreur typée attendue **et aucun fichier publié** ;
  URL expirée → relistage puis succès.
- Mémoire bornée : un fichier de 64 Mio se télécharge sans jamais tenir plus de deux blocs (test
  sur le nombre de tampons vivants ou sur l'allocation maximale mesurée par un allocateur de test).
- `./gate.sh` vert. (Essai réel : au ticket 009, une fois qu'on a envoyé nos propres fichiers.)

## Fichiers concernés

`crates/proton/src/{download.rs,crypto.rs,drive.rs}`, `crates/proton/tests/fixtures/`,
`crates/fake-proton/src/`, `crates/pdrive/src/`.

## Hérité du ticket 003

- `ContentKeyPacket` / `ContentKeyPacketSignature` ne sont pas encore lus (`RawFile` de
  `drive.rs` ne garde que la révision active), et `ListedNode` ne conserve la clé déverrouillée que
  des **dossiers** (`UnlockedFolder`) : garder aussi celle des fichiers (ou la redéchiffrer depuis
  le parent) pour le téléchargement. Vérification de la signature du paquet de clé : avec
  `[clé du nœud, clés de SignatureEmail]` (note 02 § 6.3, point 6).
- Le faux serveur n'émet pas encore de `ContentKeyPacket` (`FakeFile`) : à ajouter avec les blocs.
- `Attributes` donne déjà taille, SHA-1 et date déclarés (champs `Option` : inconnus si absents).

## Hérité du ticket 004

- Observé sur le vrai compte : `File.ContentKeyPacket`, `File.ContentKeyPacketSignature` et
  `ActiveRevision.ManifestSignature` (chaînes) sont dans la réponse de `volumes/{id}/links` ;
  le faux serveur ne les émet pas encore (`only real` dans le rapport de `live_read`). Les y
  ajouter avec de vraies valeurs (paquet de clé de session chiffré vers la clé du nœud, signé)
  et lancer la comparaison de forme pour vérifier qu'il ne reste plus d'écart sur les fichiers.
- **Fichier sans `XAttr`** : un des fichiers réels de la racine n'en a pas (taille, SHA-1 et date
  inconnus ; `DriveBuilder::file_without_attributes` le reproduit). Pour lui, les contrôles de
  longueur totale et de SHA-1 du clair contre les xattr sont impossibles ; restent le SHA-256 de
  chaque bloc contre le manifeste et la signature du manifeste. Décision à prendre et à écrire
  dans ARCHITECTURE § 4.5 ; proposition : téléchargement autorisé avec ces seuls contrôles
  (signature du manifeste valide exigée), le SHA-1 calculé pendant le téléchargement devient celui
  de l'état synchronisé. Jamais un « même contenu » déduit d'un SHA-1 absent (§ 6.2).

## Hérité du ticket 005

- La garde existe : `DriveClient::check_download(&RemoteNode)` (`drive.rs`) refuse hors du
  dossier de test en mode `Sandbox::TestFolder`, d'abord sur la vue de l'appelant (racine, dossier
  de test, enfants directs de la racine : aucune requête), puis en remontant les `ParentLinkID`
  relus. L'appeler **avant** toute requête de révision ou de bloc ; `download` doit donc être une
  méthode de `DriveClient` (ou exiger la preuve que la garde a été passée).
- `DriveClient` relit par ID (`read_links`, privé à `drive.rs`) : à réutiliser pour relire la
  révision active juste avant de télécharger.

## Notes d'implémentation

### Fait

- **`DriveClient::download(fichier, dossier parent, destination: impl Write) -> DownloadReport`**
  (`crates/proton/src/drive/download.rs`, sous-module de `drive` pour réutiliser `read_links`, la
  garde et `decode_node` sans rien exposer). Ordre : garde bac à sable (avant toute requête de
  révision ou de bloc), relecture par ID (même parent, actif, **même révision** ; un renommage ne
  gêne pas), clé du fichier redécodée depuis le parent (`decode_node_keeping_file_key`), clé de
  session du `ContentKeyPacket`, **listing complet puis signature du manifeste avant tout bloc**,
  blocs un par un (SHA-256 contre le condensat signé, refait une fois ; déchiffrement intègre ;
  écriture), taille et SHA-1 contre les xattr à la fin. URL expirée (404) : page relistée une fois
  par bloc, mêmes condensats exigés. Erreurs typées (`DownloadError` : `Manifest(résultat)`,
  `BlockHash`, `BlockDecryption`, `BlockExpired`, `BlockRelisted`, `SizeMismatch`, `Sha1Mismatch`,
  `Changed`, `Sandbox`…) ; rapport explicite (`DeclaredCheck::Matched | NotDeclared | Unreadable`
  pour taille et SHA-1, SHA-1 calculé, signature du paquet de clé).
- **Crypto** (`crypto.rs`) : `decrypt_content_key` (PKESK v3 et v6), `verify_content_key` (octets
  bruts de la clé de session), `decrypt_block` (paquet de données seul, `SEIPDv1` ou `SEIPDv2`),
  `PublicKey::from_armored`. Vecteurs officiels de `dotnet-crypto` copiés avec leur licence
  (`tests/fixtures/dotnet-crypto/`, README) ; un test vérifie aussi qu'un bloc altéré ou tronqué
  (MDC ou étiquette AEAD) est une erreur et jamais un clair plus court.
- **API** (`api.rs`, `session.rs`) : route de révision (`PageSize`, `FromBlockIndex`),
  paramètres `Email`/`InternalOnly` de `core/v4/keys/all`, règles de valeur par paramètre et
  encodage en pourcentage de tout caractère réservé ; garde du stockage `BlockUrl` (HTTPS
  `*.proton.me` seulement, ou la base du faux serveur), jeton `StorageToken` secret, corps borné
  à 6 Mio et réservé d'après `Content-Length`, même gestion du 401 que l'API.
- **Clés d'un autre utilisateur** (`core/v4/keys/all`, cache par `DriveClient`, clés compromises
  écartées, 33102/33103 = aucune clé) pour les fichiers d'un collaborateur.
- **Faux serveur** : `DriveBuilder::file_with_content` (format v1/v2, taille de bloc libre,
  miniatures, signataire, xattr véridiques/absents/faux), `ContentKeyPacket` et
  `ManifestSignature` dans les liens, route de révision paginée, stockage avec jetons et 404,
  `keys/all`, injections (`change_drive`, `change_drive_at_fetch`, `expire_block_urls_at_fetch`,
  `fail_matching`).
- **`pdrive get /distant <local>`** (`crates/pdrive/src/local.rs`) : `<local>.pdrive-part` créé en
  `O_EXCL`, supprimé à toute erreur, `fsync` puis `renameat2(RENAME_NOREPLACE)` puis `fsync` du
  dossier ; cible existante refusée avant tout appel ; dossier cible = nom du fichier distant ;
  garde bac à sable en session importée. Dépendances ajoutées : `sha1` (pdrive-proton),
  `base64`, `sha1` (fake-proton), `rustix` (`fs`), `thiserror` (pdrive), toutes déjà dans l'arbre.

### Choix

- **Manifeste vérifié en premier** (les SDK le font à la fin, après avoir écrit) : chaque bloc
  écrit a été comparé à un condensat que son auteur a signé ; un manifeste faux ne coûte aucun
  téléchargement de bloc. Exigence : `Valid`, sinon rien (le SDK C# fait de même ; le JS laisse
  l'application décider).
- **Fichier sans `XAttr`** (décision héritée du ticket 004, écrite dans ARCHITECTURE § 4.5) :
  téléchargé sur le seul manifeste signé ; le SHA-1 calculé devient celui de l'état synchronisé.
- Pages de **10** blocs (SDK C#, client Windows officiel), une page courte termine le listing
  (une requête de moins par petit fichier que la règle du SDK JS ; un serveur qui couperait les
  pages ferait échouer le manifeste, jamais un fichier court).
- `ContentKeyPacketSignature` rapportée, non bloquante (comme les SDK) : le manifeste signé lie
  déjà le contenu à l'auteur ; `pdrive get` l'affiche en avertissement.
- Le stockage reçoit les en-têtes de session en plus de `pm-storage-token`, comme les clients Go
  qui fonctionnent contre le vrai serveur ; l'heure serveur n'est prise que de l'API.
- Mémoire mesurée sur le processus (pic de RSS remis à zéro par `/proc/self/clear_refs`) plutôt
  que par un allocateur de comptage, impossible sans `unsafe` (interdit dans le workspace).

### Limites connues

- Téléchargement séquentiel (un bloc à la fois) : débit d'un seul flux ; le parallélisme est au
  ticket 022 (note ajoutée).
- Jamais essayé contre le vrai stockage (aucun fichier à nous avant le ticket 007) : forme de la
  réponse de révision, hôte des `BareURL`, en-têtes acceptés par le stockage, `PageSize` respecté
  restent `[S]` ; points listés dans le ticket 009.
- Le 503 persistant sur un bloc est testé au niveau de la bibliothèque (politique de réessai
  rapide) et non par le binaire, dont la politique de production attendrait 10 s par essai ;
  le chemin d'erreur du binaire est le même que pour les autres injections, testées, elles.
- Le SHA-1 déclaré n'est comparé qu'une fois tout écrit dans le fichier partiel : un fichier
  faux est écrit entièrement avant d'être refusé (puis supprimé).

### Essais réels

Pas de téléchargement réel (rien de créé par nous à télécharger ; essai au ticket 009). Seul
`live_read` (métadonnées, une fois) a été relancé pour la comparaison de forme héritée du ticket
004 : plus aucun champ « seulement réel » sur les fichiers ; deux écarts de type restants
(`XAttr` nul sur le fichier sans attributs et sur le dossier de test créé par pdrive), sans
conséquence. 6 nœuds, tout déchiffré et vérifié, 0 rafraîchissement, 2,4 s.
