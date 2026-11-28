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
