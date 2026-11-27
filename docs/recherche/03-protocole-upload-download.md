# 03 — Protocole upload / download : révisions, blocs chiffrés, manifeste et signatures

- **Sujet** : séquences exactes « requêtes HTTP + crypto » pour envoyer un fichier, créer une révision, télécharger et vérifier, telles qu'implémentées par le SDK officiel Proton Drive. Sert de spécification pour un portage Rust sans accès à un compte réel.
- **Date** : 2026-11-27
- **Commit principal étudié** : `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` (2026-11-19 d'après le brief ; hash revérifié dans `refs/sdk/.git/packed-refs`, date non revérifiée car `git log` indisponible dans ce bac à sable). Dernière version JS au changelog : `js/v0.23.0` (2026-10-19).
- **Autres sources recoupées** (hash lu dans `.git/packed-refs` ou `.git/logs/HEAD`) :
  - `refs/Proton-API-Bridge` (henrybear327, Go, ancien) = `4ab06a05…` ; `refs/henrybear327-go-proton-api` = `9ee38cb0…`
  - `refs/rclone-Proton-API-Bridge` (fork rclone, Go, gopenpgp v3, récent) = `9d772d08…` ; `refs/rclone-go-proton-api` = `4e6ddcf7…`
  - `refs/windows-drive` (client Windows officiel, consommateur du SDK C#) = `123f65d8…`
  - `refs/dotnet-crypto` = `fc2c1088…` et `refs/proton-crypto-rs` = `3f28b875…` (couche crypto du SDK C#, écrite en Rust)
- **Méthode** : lecture seule du code. Rien n'a été exécuté, aucun appel à l'API Proton.

## 0. Conventions

- **[V]** = vérifié dans le code, avec `chemin:ligne`. **[S]** = supposé / déduit (jamais observé sur un vrai serveur).
- Préfixes de chemins :
  - `JS/` = `refs/sdk/client/js/src/`
  - `CS/` = `refs/sdk/client/cs/src/Proton.Drive.Sdk/`
  - `CLI/` = `refs/sdk/cli/src/` (CLI officiel bâti sur le SDK JS)
  - `WIN/` = `refs/windows-drive/`
  - `GO1/` = `refs/Proton-API-Bridge/` ; `GO2/` = `refs/rclone-Proton-API-Bridge/` ; `GO2api/` = `refs/rclone-go-proton-api/`
  - `TYPES` = `JS/internal/apiService/driveTypes.ts` (types générés depuis l'OpenAPI du backend : c'est la seule « doc serveur » disponible ; ses commentaires sont cités comme tels).
- Vocabulaire : *link* = *node* (fichier ou dossier). UID de nœud = `volumeId~linkId`, UID de révision = `volumeId~linkId~revisionId` [V] (`JS/internal/upload/blockVerifier.test.ts:12`, `WIN/sync/cs/src/Proton.Drive.Sdk.Sync.Client/SdkFileSystemClient.cs:96,157,210`).
- Encodages JSON [V] (`TYPES:3326-3409`) : `BinaryString` = base64 standard ; `HexBinaryString` = hexadécimal ; `PGPMessage`, `PGPSignature`, `PGPPrivateKey` = blocs OpenPGP armurés ASCII.
- Base : `https://drive-api.proton.me/` ; tous les chemins ci-dessous sont relatifs à cette base [V] (`CS/ProtonDriveDefaults.cs:7-9`, `JS/interface/config.ts:3-6`).
- En-têtes des requêtes API JSON [V] (`JS/internal/apiService/apiService.ts:175-183`) : `Accept: application/vnd.protonmail.v1+json`, `Content-Type: application/json`, `Language: <lang>`, `x-pm-drive-sdk-version: js@<version>`. L'authentification (`x-pm-appversion`, `x-pm-uid`, `Authorization: Bearer …`) est ajoutée par le client HTTP de l'application hôte [V] (`refs/sdk/incubating/account/js/src/apiClient.ts:35,66-68,103-105`).
- Enveloppe de réponse : JSON avec `Code` ; succès = `1000`, `1001` (multi-réponses), `1002` (asynchrone) [V] (`JS/internal/apiService/errorCodes.ts:9-20`).

## 1. Synthèse

1. Un fichier = un *link* de type 2 portant une clé de nœud (`NodeKey`) et une **clé de session de contenu** unique (`ContentKeyPacket`), plus des **révisions**. Une révision = une liste de blocs chiffrés de 4 MiB indexés à partir de 1, des miniatures optionnelles, un `XAttr` chiffré et une `ManifestSignature`.
2. Cycle d'un upload « normal » : créer un brouillon (`POST drive/v2/volumes/{volumeID}/files` ou `…/files/{linkID}/revisions`) → lire le code de vérification (`GET …/verification`) → pour chaque bloc : chiffrer, signer, calculer le jeton de vérification, demander une URL (`POST drive/blocks`), envoyer en `multipart/form-data` vers le stockage → committer (`PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}`).
3. Il existe un chemin **en une seule requête** pour les petits fichiers (< 128 KiB chiffré, miniatures comprises), derrière le *feature flag* `DriveSmallFileUpload`.
4. Le contrôle optimiste existe à la **création du brouillon de révision** (`CurrentRevisionID`), pas au commit.
5. Au download, le SDK **ne vérifie pas** les signatures de bloc (`EncSignature`, déprécié) ni le SHA-1 des xattr ; il vérifie le SHA-256 de chaque bloc chiffré (JS) et la signature du manifeste (JS et C#). Les données sont écrites dans la sortie **avant** la vérification du manifeste.
6. Aucune reprise d'upload après redémarrage du processus dans aucune implémentation ; le SDK C# sait reprendre *en mémoire* après une erreur réseau.

### Table des endpoints utilisés

| # | Méthode et chemin | Rôle | Réf. |
|---|---|---|---|
| E1 | `POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes` | Trouver un nom libre (pas utilisé par l'upload lui-même) | `JS/internal/nodes/apiService.ts:628-658` |
| E2 | `POST drive/v2/volumes/{volumeID}/files` | Créer un fichier brouillon + sa 1re révision brouillon | `JS/internal/upload/apiService.ts:113-129` |
| E3 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | Créer une révision brouillon sur un fichier existant | `…/apiService.ts:149-156` |
| E4 | `GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification` | Code de vérification des blocs | `…/apiService.ts:168-170` |
| E5 | `POST drive/blocks` | Obtenir les URLs d'upload de blocs / miniatures | `…/apiService.ts:215-240` |
| E6 | `POST {BareURL}` (stockage) | Envoyer un bloc chiffré | `…/apiService.ts:301-322`, `JS/internal/apiService/apiService.ts:233-269` |
| E7 | `PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | Committer la révision | `…/upload/apiService.ts:267-277` |
| E8 | `POST drive/v2/volumes/{volumeID}/delete_multiple` | Supprimer un *link* brouillon | `…/apiService.ts:280-294` |
| E9 | `DELETE drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | Supprimer une révision brouillon (ou obsolète) | `…/apiService.ts:296-299` |
| E10 | `POST drive/v2/volumes/{volumeID}/files/small` | Petit fichier en une requête | `…/apiService.ts:410-414` |
| E11 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/small` | Petite révision en une requête | `…/apiService.ts:475-479` |
| E12 | `POST drive/v2/volumes/{volumeID}/links` | Métadonnées de *links* (dont `ContentKeyPacket`, `ActiveRevision`) | `…/apiService.ts:326-331`, `JS/internal/nodes/apiService.ts:689-696` |
| E13 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}?PageSize=&FromBlockIndex=&NoBlockUrls=` | Révision + blocs (download) | `JS/internal/download/apiService.ts:41-44` |
| E14 | `GET {BareURL}` (stockage) | Télécharger un bloc chiffré | `JS/internal/apiService/apiService.ts:215-221` |
| E15 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | Lister les révisions | `JS/internal/nodes/apiService.ts:600-610` |
| E16 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}/restore` | Restaurer une révision (réponse 202, code 1002) | `…/nodes/apiService.ts:612-618`, `TYPES:9903-9928` |
| E17 | `POST drive/volumes/{volumeID}/thumbnails` | URLs de téléchargement de miniatures | `JS/internal/download/apiService.ts:125-131` |

Le SDK C# utilise exactement les mêmes chemins [V] (`CS/Api/Files/FilesApiClient.cs:22,35,46,59,76,99,111,126,143`, `CS/Api/BlockVerification/BlockVerificationApiClient.cs:21`, `CS/Api/Links/LinksApiClient.cs:17,56,72`). Les implémentations Go utilisent les anciens chemins `/drive/shares/{shareID}/…` marqués `@deprecated` dans `TYPES` (voir §14).

## 2. Qui chiffre et qui signe quoi

Clé de signature « utilisateur » : **clé primaire de l'adresse** associée à l'adhésion au *share* racine du nœud (`AddressID` du share) ; l'email de cette adresse est envoyé comme `SignatureAddress` / `SignatureEmail` [V] (`JS/internal/nodes/nodesAccess.ts:468-495`, `JS/internal/shares/manager.ts:176-196` ; C# : `CS/Nodes/NodeOperations.cs:340-348`, `CS/Nodes/Upload/NewFileDraftProvider.cs:43-45`). Le cas « utilisateur anonyme » (upload via lien public, signature par clé de nœud, email `null`) existe (`JS/internal/upload/cryptoService.ts:93-115`) mais est hors périmètre d'un client de synchro.

| Élément | Chiffré avec | Signé par | Forme sur le fil | AEAD | Réf. |
|---|---|---|---|---|---|
| `NodeKey` | verrouillée par la *passphrase* | — | clé privée armurée, ECC `ed25519Legacy`, user ID `Drive key`. Version de clé **v4** : [V] pour C# (`refs/proton-crypto-rs/proton-rpgp/src/key/generation.rs:431-441`), [S] pour JS (déduit du nom de courbe) | la clé **annonce** SEIPDv2 (`aeadProtect: true`) pour les fichiers | `JS/crypto/openPGPCrypto.ts:54-71`, `JS/internal/upload/cryptoService.ts:47-49` |
| *passphrase* | — | — | 32 octets aléatoires **encodés en base64** ; ce sont les octets de la chaîne base64 qui servent de passphrase | — | `JS/crypto/openPGPCrypto.ts:14-19`, `CS/Cryptography/CryptoGenerator.cs:9-21` |
| `NodePassphrase` | clé du nœud **parent** (clé de session dédiée) | clé d'adresse, **détachée** → `NodePassphraseSignature` | message armuré + signature armurée | non | `JS/crypto/driveCrypto.ts:83-95,156-179` |
| `Name` | clé du nœud parent | clé d'adresse, **embarquée** | message armuré | non | `JS/crypto/driveCrypto.ts:457-480` |
| `Hash` (nom) | — | — | `hex_minuscule(HMAC-SHA256(clé = hashKey du parent, msg = nom UTF-8))` | — | `JS/crypto/driveCrypto.ts:442-447`, `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, `GO2api/link_file_types.go:27-35` |
| `ContentKeyPacket` | clé de session de contenu chiffrée pour la **clé du nœud lui-même** | — | paquet PKESK binaire, en base64 | clé de session AEAD pour les nouveaux fichiers (SDK) | `JS/crypto/driveCrypto.ts:117-147` |
| `ContentKeyPacketSignature` | — | **clé du nœud**, signature détachée des **octets bruts de la clé de session** | signature armurée | — | `JS/crypto/driveCrypto.ts:131-134`, `CS/Nodes/Upload/NewFileDraftProvider.cs:143`, `TYPES:5006-5010` |
| Bloc de contenu | clé de session de contenu, **sans** paquet de clé | clé d'adresse, signature **détachée** du clair | paquet de données OpenPGP binaire seul | suit la clé de session | `JS/crypto/driveCrypto.ts:768-794`, `JS/crypto/openPGPCrypto.ts:144-168` |
| `EncSignature` (bloc) | signature binaire du bloc, rechiffrée (détails §4.3) | — | message armuré | non | `JS/crypto/driveCrypto.ts:395-412` |
| Miniature | clé de session de contenu, sans paquet de clé | clé d'adresse, signature **embarquée** | binaire | suit la clé de session | `JS/crypto/driveCrypto.ts:722-743` |
| `ManifestSignature` | — | clé d'adresse, signature **détachée** du manifeste binaire | signature armurée | — | `JS/crypto/driveCrypto.ts:807-817` |
| `XAttr` | clé du nœud (nouvelle clé de session) | clé d'adresse, **embarquée** | message armuré, **compressé** | non | `JS/crypto/driveCrypto.ts:546-564`, `CS/Nodes/Upload/RevisionWriter.cs:243-246` |

Règle AEAD [V] : le SDK n'active l'AEAD (`enableAeadWithEncryptionKeys: true`) **que** pour la clé de session de contenu, les blocs et les miniatures ; tout le reste est forcé en non-AEAD (`JS/crypto/driveCrypto.ts:30-42` et chaque appel). Le fork rclone documente la même contrainte et l'origine du problème : des champs auxiliaires chiffrés en AEAD rendent le fichier illisible dans les clients officiels (`GO2api/crypto_v3_compat.go:60-73`, `GO2/crypto_block_test.go:176-181`).

Format AEAD [V] : SEIPDv2 (RFC 9580), AES-256, mode **GCM** (`refs/proton-crypto-rs/proton-rpgp/src/types.rs:547-551`, `JS/crypto/openPGPCrypto.ts:267-271`, `GO2/crypto.go:16-31`). Le SDK C# fixe la taille de *chunk* AEAD à 128 KiB (`CS/Cryptography/PgpDefaults.cs:11`). Les anciens fichiers ont une clé de session non-AEAD (SEIPDv1) : le format du bloc **suit la clé de session existante** (`CS/Api/Files/RegularRevisionUploadBackend.cs:55`, `JS/crypto/driveCrypto.ts:867`).

## 3. Upload d'un nouveau fichier — séquence complète (chemin « streaming »)

Pré-requis : clé privée et `hashKey` du dossier parent déchiffrés ; clé d'adresse du share ; `ClientUID` persistant.

### U0 — Préparation locale (application, pas SDK)

Le CLI officiel calcule le SHA-1 du fichier **avant** l'upload et le passe en `expectedSha1`, avec `expectedSize` et `modificationTime` [V] (`CLI/commands/fileSystem/commandFileSystemUpload.ts:318-336`, `CLI/commands/fileSystem/digest.ts:4-10`). Le client Windows fait de même sous *feature flag* (`WIN/sync/cs/src/Proton.Drive.Sdk.Sync.Client/FileUploading/SdkRemoteRevisionCreationProcess.cs:56`).

### U1 — Disponibilité du nom : pas de pré-vérification

**[V]** Ni le SDK JS ni le SDK C# n'appellent `checkAvailableHashes` avant de créer le brouillon. Ils tentent la création et traitent l'erreur `2500` (§7.3). `checkAvailableHashes` (E1) ne sert qu'à l'API publique `getAvailableName` :

```jsonc
// POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes
{ "Hashes": ["<hex>", "…"], "ClientUID": ["<clientUid>"] /* ou null */ }
// 200
{ "Code": 1000, "AvailableHashes": ["<hex>"],
  "PendingHashes": [{ "Hash": "<hex>", "RevisionID": "…", "LinkID": "…", "ClientUID": "…" }] }
```

`PendingHashes` = hashes occupés par des **brouillons**, hors ceux des `ClientUID` fournis [V] (`TYPES:4445-4469`, commentaire `TYPES:667-672`). Algorithme de nommage [V] (`JS/internal/nodes/nodesManagement.ts:18-19,450-487`, `JS/internal/nodes/nodeName.ts:15-26`) : lot 1 = nom d'origine + `nom (1).ext` … `nom (10).ext`, lots suivants de 10, tant que l'indice < 1000 ; on prend le premier hash rendu disponible.

### U2 — Génération des clés et du nom

[V] `JS/internal/upload/cryptoService.ts:35-70`, `JS/crypto/driveCrypto.ts:67-147` ; équivalent C# `CS/Nodes/NodeOperations.cs:142-171`, `CS/Nodes/Upload/NewFileDraftProvider.cs:91-146`.

1. `passphrase` = base64(32 octets aléatoires).
2. `nodeKey` = nouvelle clé ECC ; exportée verrouillée par `passphrase` → `NodeKey`.
3. `passphraseSessionKey` = clé de session non-AEAD générée pour la clé du parent ; `NodePassphrase` = `passphrase` chiffrée avec cette clé (+ PKESK vers la clé du parent) ; `NodePassphraseSignature` = signature détachée de `passphrase` par la clé d'adresse.
4. `Name` = nom UTF-8 chiffré pour la clé du parent, signature embarquée par la clé d'adresse.
5. `Hash` = HMAC-SHA256 hex du nom avec le `hashKey` du parent.
6. `contentSessionKey` = clé de session générée pour `nodeKey` (AEAD si la clé l'annonce) ; `ContentKeyPacket` = base64(PKESK de `contentSessionKey` pour `nodeKey`) ; `ContentKeyPacketSignature` = signature détachée armurée, par `nodeKey`, des octets bruts de `contentSessionKey`.

### U3 — Création du brouillon (E2)

```jsonc
// POST drive/v2/volumes/{volumeID}/files
{
  "ParentLinkID": "<linkId du dossier>",
  "Name": "-----BEGIN PGP MESSAGE-----…",
  "Hash": "<hex 64 car.>",
  "MIMEType": "application/octet-stream",
  "ClientUID": "<clientUid>",            // ou null
  "IntendedUploadSize": 4200000,          // ou null, voir ci-dessous
  "NodeKey": "-----BEGIN PGP PRIVATE KEY BLOCK-----…",
  "NodePassphrase": "-----BEGIN PGP MESSAGE-----…",
  "NodePassphraseSignature": "-----BEGIN PGP SIGNATURE-----…",
  "ContentKeyPacket": "<base64>",
  "ContentKeyPacketSignature": "-----BEGIN PGP SIGNATURE-----…",
  "SignatureAddress": "user@proton.me"
}
// 200
{ "Code": 1000, "File": { "ID": "<linkId>", "RevisionID": "<revisionId>", "ClientUID": "…" } }
```

[V] Champs : `JS/internal/upload/apiService.ts:115-128` ; schéma `TYPES:5003-5034` ; réponse `TYPES:5035-5049`.

- `IntendedUploadSize` — **divergence** : le SDK JS ne veut pas révéler la taille exacte ; il arrondit à 100 000 octets inférieurs et envoie `null` en dessous de 200 000 octets [V] (`JS/telemetry.ts:356-376` puis `JS/internal/upload/apiService.ts:106-110`). Le SDK C# envoie la **taille exacte** [V] (`CS/Nodes/Upload/NewFileDraftProvider.cs:144`). Rôle selon le commentaire JS : rejet précoce sur quota, le backend revalide de toute façon au bloc et au commit (`…/apiService.ts:101-105`).
- `MIMEType` : le chemin petit-fichier JS met `application/octet-stream` par défaut (`JS/internal/upload/manager.ts:177`) ; le Go note que « l'API exige un type MIME » (`GO1/file_upload.go:428-432`).
- `ClientUID` : identifiant **persistant** du client. Le CLI génère `<préfixe>-<uuid>` stocké sur disque (`CLI/clientUid.ts:18-41`) ; le C# en tire un aléatoire par instance s'il n'est pas fourni (`CS/ProtonDriveClient.cs:63`).
- Erreurs documentées, HTTP 422 [V] (`TYPES:9598-9616`) : `2500` nom déjà pris, `2501` parent non actif, `2011` pas de droit d'écriture, `200300` dossier plein, `200301` profondeur max, `200701` type document.

Le *link* créé est à l'état brouillon (`LinkState` 0 = Draft, 1 = Active, 2 = Trashed, `TYPES:3492-3496`) et n'apparaît pas dans les listages du SDK (`JS/internal/nodes/apiService.ts:787-791`).

### U4 — Données de vérification (E4)

```jsonc
// GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification
{ "Code": 1000, "VerificationCode": "<base64, 32 octets>", "ContentKeyPacket": "<base64>" }
```

[V] `JS/internal/upload/apiService.ts:163-176`, `TYPES:5185-5194`. Le client **redéchiffre** le `ContentKeyPacket` renvoyé par le serveur avec la clé du nœud et utilise cette clé de session pour la vérification, afin de détecter un paquet de clé enregistré qui ne correspondrait pas à la clé utilisée localement [V] (`JS/internal/upload/blockVerifier.ts:35-42`, commentaire `JS/internal/upload/cryptoService.ts:210-216`). Si cette étape échoue, le brouillon est supprimé (`JS/internal/upload/fileUploader.ts:208-215`).

### U5 — Boucle des blocs

Voir §4. En résumé, pour chaque bloc d'indice `i ≥ 1` : lire 4 MiB, mettre à jour le SHA-1 global, chiffrer + signer, SHA-256 du chiffré, vérifier + jeton, demander l'URL (E5), envoyer (E6).

### U6 — Contrôles d'intégrité avant commit

[V] `JS/internal/upload/streamUploader.ts:632-673` :
- si `expectedSize` connu : nombre de blocs envoyés = `ceil(expectedSize / 4 MiB) + nombre de miniatures`, et somme des tailles claires = `expectedSize`, sinon `IntegrityError` ;
- si `expectedSize` est `null` : au moins un bloc ou une miniature doit avoir été envoyé ;
- si `expectedSha1` fourni et différent du SHA-1 calculé : `IntegrityError` ;
- `ChecksumVerified = true` uniquement si `expectedSha1` fourni et égal.

C# : mêmes contrôles (`CS/Nodes/Upload/RevisionWriter.cs:202-227`).

### U7 — Commit (E7)

Voir §6.

### U8 — En cas d'échec ou d'annulation

Le SDK JS supprime le brouillon : *link* entier pour un nouveau fichier (E8), révision seule pour une nouvelle révision (E9) [V] (`JS/internal/upload/fileUploader.ts:137-142,223-225,296-298`). Les erreurs de suppression sont seulement journalisées (`JS/internal/upload/manager.ts:330-339,371-380`).

```jsonc
// POST drive/v2/volumes/{volumeID}/delete_multiple   — « Can only be done for draft links » (TYPES:733-734)
{ "LinkIDs": ["<linkId>"] }
// 200
{ "Code": 1001, "Responses": [{ "LinkID": "<linkId>", "Response": { "Code": 1000 } }] }
```

## 4. Blocs

### 4.1 Découpage

- Taille : `FILE_CHUNK_SIZE = 4 * 1024 * 1024` = 4 194 304 octets de **clair** [V] (`JS/internal/upload/streamUploader.ts:24`, `CS/Nodes/Upload/RevisionWriter.cs:19`, `GO1/constants.go:6`). Tous les blocs sont pleins sauf le dernier (`JS/internal/upload/chunkStreamReader.ts:21-76`).
- Indices à partir de **1**, consécutifs [V] (`JS/internal/upload/streamUploader.ts:300-303` ; schéma : « must be consecutive starting at 1 », `TYPES:5234-5235`).
- Fichier vide : **aucun bloc**, on committe directement [V] (`JS/internal/upload/streamUploader.test.ts:245-274`).
- La taille de bloc des fichiers existants n'est **pas garantie** : d'anciens clients utilisaient d'autres tailles (« 4 MiB vs 4 MB ») [V] (`JS/internal/download/fileDownloader.ts:73-78`). Le schéma déclare une taille max de bloc chiffré `BlockMaxSizeInBytes = 5300000` (`TYPES:3314`).

### 4.2 Chiffrement et empreinte

[V] `JS/internal/upload/cryptoService.ts:138-164`, `JS/crypto/driveCrypto.ts:768-794` :

1. `encryptedData`, `signature` = chiffrement du clair avec `contentSessionKey` **sans clé destinataire** (résultat : uniquement le paquet de données OpenPGP, binaire) + signature **détachée binaire** du clair par la clé d'adresse. Pas de compression.
2. `hash` = SHA-256(`encryptedData`) (32 octets).
3. `EncSignature` = voir §4.3.
4. `verificationToken` = voir §4.4.
5. On retient `originalSize` (clair) et `encryptedSize`.

C# fait la même chose en flux : chiffrement + signature détachée dans un flux séparé + SHA-256 du chiffré (`CS/Nodes/Upload/ContentEncryptionOperations.cs:135-184`).

### 4.3 `EncSignature` — divergence entre SDK

Le champ est marqué **déprécié** côté API (« Once clients do not validate the block signature, it should also not be calculated and uploaded anymore », `TYPES:5238-5243`) mais les deux SDK l'envoient toujours.

| Implémentation | Construction | Réf. |
|---|---|---|
| SDK JS | signature binaire chiffrée avec la **même clé de session de contenu**, plus un PKESK vers la clé du nœud ; non-AEAD demandé | `JS/crypto/driveCrypto.ts:395-412,788` |
| SDK C# | signature binaire chiffrée pour la clé du nœud avec une **nouvelle** clé de session (profil par défaut, non-AEAD) | `CS/Nodes/Upload/ContentEncryptionOperations.cs:168-170`, `refs/dotnet-crypto/src/dotnet/Pgp/EncryptionSecrets.cs:41-42` |
| Go ancien | `SignDetachedEncrypted(clair, nodeKR)` | `GO1/file_upload.go:350` |
| Go rclone | signature brute puis `EncryptMessageNonAead(nodeKR, sig)` : PKESK v3 + SEIPDv1 | `GO2/file_upload.go:377-397` |

Dans tous les cas, la clé du nœud suffit à déchiffrer. [S] La variante C# / rclone (clé de session fraîche, non-AEAD) est la plus sûre vis-à-vis des clients qui vérifient encore ce champ (le Go le fait au download, `GO2/crypto.go:234-265`).

### 4.4 Jeton de vérification

But (commentaire SDK) : détecter les *bitflips* / le mauvais matériel et s'assurer que la bonne clé a chiffré les données [V] (`JS/internal/upload/cryptoService.ts:210-216`).

Algorithme JS [V] (`JS/internal/upload/cryptoService.ts:203-231`) :

```
1. déchiffrer `encryptedData` en entier avec la clé de session issue du ContentKeyPacket du serveur (U4)
   - échec ⇒ IntegrityError("Part of the file appears to be corrupted")
   - la signature n'est PAS vérifiée ici
2. token[i] = verificationCode[i] XOR (encryptedData[i] ou 0 si i ≥ len(encryptedData)),  pour i dans 0..len(verificationCode)
```

Le jeton a donc la longueur du code (32 octets) et ne dépend que des 32 premiers octets du **bloc chiffré**. Le schéma le confirme : « base64(xor(verificationCode, padWithZeros(dataPacket, 32))) » (`TYPES:5229-5232`).

Algorithme C# [V] (`CS/Nodes/Upload/Verification/BlockVerifierBase.cs:8-46`, `VerificationToken.cs:14-39`) : même XOR, mais la vérification déchiffre seulement un **préfixe** du chiffré et compare les `min(16, taille)` premiers octets de clair au clair d'origine ; échec ⇒ `SessionKeyAndDataPacketMismatchException`.

En cas d'échec [V] : on **rechiffre le même bloc une fois** (`MAX_BLOCK_ENCRYPTION_RETRIES = 1`, `JS/internal/upload/streamUploader.ts:76,315-354` ; `MaxBlockVerificationRetries = 1`, `CS/Api/Files/RegularRevisionUploadBackend.cs:28`). Second échec ⇒ l'upload entier échoue et le brouillon est supprimé ; un événement de télémétrie `blockVerificationError` est émis. Côté serveur, un jeton refusé correspond au code `200501` « The verification token for a file block upload was rejected as invalid » [V] (`WIN/sync/cs/src/Proton.Drive.Shared/Client/ResponseCode.cs:78-81`).

Les implémentations Go n'envoient **aucun** `Verifier` [V] (`GO2api/block_types.go:26-31`) ; le schéma le déclare nullable (`TYPES:5236-5237`).

### 4.5 Demande d'URLs d'upload (E5)

```jsonc
// POST drive/blocks
{
  "AddressID": "<addressId du share>",
  "VolumeID": "<volumeId>",
  "LinkID": "<linkId>",
  "RevisionID": "<revisionId du brouillon>",
  "BlockList": [
    { "Index": 1,
      "EncSignature": "-----BEGIN PGP MESSAGE-----…",
      "Verifier": { "Token": "<base64 32 octets>" }
      /* C# ajoute : "Size": <taille chiffrée>, "Hash": "<base64 sha256>" */ }
  ],
  "ThumbnailList": [ { "Type": 1 /* C# ajoute Size et Hash */ } ]
}
// 200
{ "Code": 1000,
  "UploadLinks":    [ { "Index": 1, "BareURL": "https://…", "Token": "…", "URL": "…(déprécié)" } ],
  "ThumbnailLinks": [ { "ThumbnailType": 1, "BareURL": "https://…", "Token": "…" } ] }
```

[V] Requête JS : `JS/internal/upload/apiService.ts:225-240` ; réponse `:242-254` ; schémas `TYPES:5233-5330`. `Size` et `Hash` sont « Deprecated and unused. Calculated based on actual upload » (`TYPES:5244-5254`) : JS les omet (`…/apiService.ts:216-223`), C# les envoie (`CS/Api/Files/RegularRevisionUploadBackend.cs:75-82,125-130`). `ShareID` est déprécié au profit de `VolumeID` (`TYPES:5276-5281`).

Regroupement : JS demande en une requête **tous** les blocs déjà chiffrés en attente + toutes les miniatures (`JS/internal/upload/streamUploader.ts:362-381`). C# fait **une requête par bloc** (`CS/Api/Files/RegularRevisionUploadBackend.cs:67-87,187-191`). Go : lots de 8 (`GO1/constants.go:7`).

### 4.6 Envoi vers le stockage (E6)

```
POST {BareURL}
pm-storage-token: {Token}
Content-Type: multipart/form-data; boundary=…

--boundary
Content-Disposition: form-data; name="Block"; filename="blob"
Content-Type: application/octet-stream

<octets du bloc chiffré>
--boundary--
```

[V] Trois implémentations concordantes : `JS/internal/upload/apiService.ts:308-309` + `JS/internal/apiService/apiService.ts:241-253` ; `CS/Api/Storage/StorageApiClient.cs:20-31` ; `GO2api/block.go:35-41`. Autres en-têtes JS : `Language`, `x-pm-drive-sdk-version`. Les clients de référence envoient aussi les en-têtes d'authentification de session vers le stockage (le CLI passe par `authenticatedRequest`, `CLI/api/httpClient.ts:20-29`) ; [S] leur nécessité n'est pas établie. Réponse : JSON avec `Code` en C# (`StorageApiClient.cs:34-36`) ; JS ne regarde que le statut HTTP ≥ 400 (`JS/internal/apiService/apiService.ts:257-267`).

### 4.7 Expiration des URLs et retries

- Le schéma déclare `UploadTokenExpirationTimeInSec = 10800` (3 h) et `DownloadTokenExpirationTimeInSec = 1800` (30 min) [V comme constante de schéma, non utilisée par le code] (`TYPES:3312-3325`).
- Jeton expiré = **HTTP 404** du stockage (ou code API `2501`). JS : redemande un jeton pour ce seul bloc (mêmes `Index`, `EncSignature`, `Verifier`) et recommence, **sans borne** [V] (`JS/internal/upload/streamUploader.ts:538-558`). C# : un seul rafraîchissement, hors budget de retry (`CS/Api/Files/RegularRevisionUploadBackend.cs:215-232`).
- Miniatures : pas de gestion d'expiration en JS (`streamUploader.ts:466-470`).
- Autres échecs d'envoi : JS réessaie jusqu'à `MAX_BLOCK_UPLOAD_RETRIES = 3` fois (4 tentatives) [V] (`streamUploader.ts:82,564-567`) ; C# 1 retry Polly avec délai `2^(n-2)` s + jitter (`RegularRevisionUploadBackend.cs:197-210`, `CS/Resilience/RetryPolicy.cs:8-15`).
- `TimeoutError` en JS : la concurrence de **cet** upload est abaissée à 1 bloc définitivement, le bloc attend d'être le plus petit indice en cours puis réessaie, sans borne [V] (`streamUploader.ts:531-536,578-597`).
- S'ajoute la couche HTTP générique JS (§13) : 3 tentatives sur timeout / erreur réseau, 1 retry sur 5xx, attente `retry-after` sur 429.

## 5. Miniatures

- **Optionnelles** [V] : la liste peut être vide ; les tests committent sans miniature (`JS/internal/upload/streamUploader.test.ts:245-274`). Les Go n'en envoient jamais (`GO2/README.md:105`).
- Types [V] (`TYPES:4622-4625`) : `1` = *Preview* (512 px, max 69 632 octets chiffrés), `2` = *HDPreview* (1920 px, max 1 052 672 octets chiffrés), `3` = *MachineLearning* (max 69 632). Le SDK n'expose que 1 et 2 (`JS/interface/thumbnail.ts:6-9`). Un seul exemplaire par type ; contenu non vide (`JS/internal/upload/streamUploader.ts:275-284`).
- Chiffrement [V] : clé de session de contenu, signature **embarquée** par la clé d'adresse, pas de jeton de vérification, pas d'`EncSignature` (`JS/internal/upload/cryptoService.ts:117-136`, `CS/Nodes/Upload/ContentEncryptionOperations.cs:97-133`).
- Demande d'URL : entrée `{ "Type": n }` dans `ThumbnailList` de E5. Le commentaire JS dit que l'API exige que les miniatures soient demandées **avec la première demande de blocs** (`streamUploader.ts:466-470`) ; JS chiffre donc les miniatures avant les blocs (`:202-205`). C# les demande une par une, avant les blocs (`CS/Nodes/Upload/RevisionWriter.cs:125-127`).
- Envoi : identique à un bloc (E6).
- Fichier vide + miniature : E5 avec `BlockList: []` fonctionne dans les tests (`streamUploader.test.ts:276-303`).

## 6. Commit de la révision (E7)

### 6.1 Manifeste

[V] `JS/internal/upload/streamUploader.ts:706-714` ; `CS/Nodes/Upload/RevisionWriter.cs:168,184-200` :

```
manifest = SHA256(miniature type 1) ‖ SHA256(miniature type 2) ‖ … (tri par Type croissant)
         ‖ SHA256(bloc 1) ‖ SHA256(bloc 2) ‖ …                    (tri par Index croissant)
```

Concaténation des condensats **binaires** (32 octets chacun) des données **chiffrées**. Les miniatures sont **incluses et en premier**. Fichier vide sans miniature : manifeste = chaîne vide, signée quand même. Le Go ne met que les blocs (pas de miniatures) (`GO1/file_upload.go:366`).

`ManifestSignature` = signature OpenPGP **détachée, armurée**, par la clé d'adresse (`JS/crypto/driveCrypto.ts:807-817`, `CS/Nodes/Upload/RevisionWriter.cs:250`).

### 6.2 `XAttr`

JSON clair [V] (`JS/internal/nodes/extendedAttributes.ts:86-114` ; exemples exacts dans `extendedAttributes.test.ts:55-71,88-93`) :

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,"BlockSizes":[1200,34],"Digests":{"SHA1":"<hex 40 car.>"}},"Media":{"Width":100,"Height":100}}
```

- `Size` = taille **claire** totale ; `BlockSizes` = tailles claires par bloc, dans l'ordre des indices ; `Digests.SHA1` = SHA-1 hexadécimal du clair complet ; `ModificationTime` omis s'il est inconnu (`:102-104`).
- Fichier vide : `"Size":0,"BlockSizes":[]`.
- Les métadonnées additionnelles (`Media`, `Camera`, `Location`…) sont fusionnées à la racine ; la clé `Common` y est interdite (`:97-99`).
- Format de date selon l'émetteur : JS `toISOString()` (`…30.000Z`) ; C# format « O » (`CS/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:40`) ; Go `2006-01-02T15:04:05-0700` (`GO1/file_upload.go:458`). Un lecteur doit accepter les trois.
- Chiffrement : pour la clé du nœud, signé (embarqué) par la clé d'adresse, **compressé**, non-AEAD, armuré (`JS/crypto/driveCrypto.ts:546-564`).
- Le schéma déclare `ExtendedAttributesMaxSizeInBytes = 65535` (`TYPES:3320`).

### 6.3 Requête

```jsonc
// PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}
{
  "ManifestSignature": "-----BEGIN PGP SIGNATURE-----…",
  "SignatureAddress": "user@proton.me",
  "XAttr": "-----BEGIN PGP MESSAGE-----…",
  "ChecksumVerified": true,
  "Photo": null
}
// 200
{ "Code": 1000 }
```

[V] `JS/internal/upload/apiService.ts:271-277` ; `CS/Api/Files/RevisionUpdateRequest.cs:6-20` ; schéma `TYPES:4940-4983`. `BlockList`, `BlockNumber`, `ThumbnailToken`, `State` sont dépréciés ou ignorés (« revision will always be committed (made active) », `TYPES:4972-4977`) : **la liste des blocs n'est pas renvoyée au commit**, le serveur utilise ce qui a été téléversé. `Photo` ne sert qu'au volume Photos. Erreurs 422 : `2501` fichier non actif / non brouillon, `2011` droits (`TYPES:9350-9366`).

### 6.4 Réponse perdue

Le commit peut réussir côté serveur sans que la réponse arrive ; la couche HTTP rejoue alors la requête qui échoue. JS : sur **toute** erreur de commit, il relit le *link* (E12) et considère le commit réussi si `Link.State === 1` et `File.ActiveRevision.RevisionID === revisionId` [V] (`JS/internal/upload/manager.ts:405-427`, `JS/internal/upload/apiService.ts:324-340`). C# : seulement sur le code `2511` (`IncompatibleState`), en relisant la révision et en acceptant `State` ∈ {Active, Obsolete} [V] (`CS/Api/Files/RegularRevisionUploadBackend.cs:150-165,267-280`).

### 6.5 États de révision

`RevisionState` : `0` = Draft, `1` = Active, `2` = Obsolete [V] (`TYPES:5111-5115`, `JS/internal/nodes/apiService.ts:116-120`). Le commit rend la révision active ; l'ancienne devient obsolète (le SDK la nomme *superseded*). Le listage SDK masque les brouillons (`JS/internal/nodes/apiService.ts:607-609`). Une révision active ne peut pas être supprimée (code `2511`) ; pour un *link* brouillon il faut supprimer le *link*, pas sa révision [V] (`TYPES:1011-1016,9391-9407`).

## 7. Nouvelle révision d'un fichier existant

### 7.1 Séquence

```jsonc
// POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions
{ "CurrentRevisionID": "<révision active attendue>", "ClientUID": "<clientUid>", "IntendedUploadSize": 4200000 }
// 200
{ "Code": 1000, "Revision": { "ID": "<revisionId du brouillon>" } }
```

[V] `JS/internal/upload/apiService.ts:149-156`, `TYPES:5067-5093`. Ensuite : U4 → U7 **à l'identique**.

Différences avec un nouveau fichier [V] (`JS/internal/upload/manager.ts:341-369`) :
- **aucune clé générée** : on réutilise `NodeKey` et la clé de session de contenu existante (le `ContentKeyPacket` du fichier) ; le format des blocs (AEAD ou non) suit donc le fichier d'origine ;
- pas de `Name`, `Hash`, `MIMEType` ;
- le fichier doit avoir une révision active et une clé de contenu déchiffrable, sinon `ValidationError` ;
- en cas d'échec on supprime la **révision** brouillon (E9), jamais le *link* ;
- `IntendedUploadSize` : JS envoie la valeur arrondie (4095, 100 000 ou multiple de 100 000 ; `null` si 0) (`manager.ts:356-357`, `apiService.ts:154`).

### 7.2 Contrôle optimiste

**[V]** Oui, à la création du brouillon : `CurrentRevisionID`. Le schéma documente HTTP **409** « Conflict, the submitted revision is no longer up to date or another draft is open » (`TYPES:9761-9769`) ; pour la variante petite révision : « the passed CurrentRevisionID is no longer up to date » (`TYPES:10644-10652`).

- SDK JS : la valeur vient du **cache** du SDK (`node.activeRevision.uid`), l'appelant ne peut pas la fournir (`manager.ts:342,355`).
- SDK C# : l'appelant fournit explicitement la révision qu'il croit active (`CS/ProtonDriveClient.cs:218-229`, `CS/Nodes/Upload/NewRevisionDraftProvider.cs:34-39`). Le client Windows y passe l'identifiant de révision mémorisé dans sa base de synchro (`WIN/…/SdkFileSystemClient.cs:197-229`).
- Go : n'envoie pas `CurrentRevisionID` (`GO2api/link_file.go:79-91`).

Le commit (E7) ne porte **aucune** révision attendue. [S] Comme un seul brouillon peut exister par fichier (« Only one draft can be created at a time », `TYPES:1140-1150`), une autre écriture concurrente est bloquée tant que notre brouillon existe ; le cas d'une *restauration* de révision concurrente n'est pas déterminable par le code.

### 7.3 Conflits de brouillon

Erreur : code `2500` (`ALREADY_EXISTS`) avec `Details` [V] (`TYPES:6949-6977`) :

```jsonc
{ "Code": 2500, "Error": "…",
  "Details": { "ConflictLinkID": "…", "ConflictRevisionID": "… ou null",       // révision ACTIVE en conflit
               "ConflictDraftRevisionID": "… ou null",                          // révision BROUILLON en conflit
               "ConflictDraftClientUID": "… ou null" } }
```

Statuts HTTP observés par le Go : 422 pour « nom déjà pris », 409 pour « Draft already exists on this revision », même code 2500 [V comme constat tiers] (`GO2api/response.go:34-42`, `GO2api/link.go:51-72`).

**Nouveau fichier, SDK JS** [V] (`JS/internal/upload/manager.ts:255-328`) :
1. si `ConflictDraftRevisionID` présent **et** (`ConflictDraftClientUID` = notre `ClientUID` **ou** option `overrideExistingDraftByOtherClient`) : supprimer le *link* `ConflictLinkID` (E8) puis recréer le brouillon (récursion sans borne) ;
2. sinon lever `NodeWithSameNameExistsValidationError(existingNodeUid, isUnfinishedUpload = brouillon présent)`.
Sans `ClientUID` configuré, un brouillon n'est jamais considéré comme le nôtre (`:274-279`).

**Nouveau fichier, SDK C#** [V] (`CS/Nodes/Upload/NewFileDraftProvider.cs:148-197`) : même logique mais exige en plus `ConflictRevisionID == null` (le *link* est un pur brouillon), borne à 3 tentatives, tolère `2501` à la suppression.

**Nouvelle révision** : JS ne traite **rien** (l'erreur brute remonte) [V] (`manager.ts:354-358`). C# supprime le brouillon de révision s'il porte **son** `ClientUID` (E9) et réessaie, ≤ 3 fois ; sinon `RevisionDraftConflictException("A new version of this file is already being uploaded")` [V] (`CS/Nodes/Upload/NewRevisionDraftProvider.cs:83-111`). Pas d'option pour écraser le brouillon d'un autre client.

**Usage applicatif** [V] : sur conflit de nom, le CLI compare `activeRevision.claimedDigests.sha1` du fichier existant au SHA-1 local et **saute** l'upload s'ils sont égaux, sinon propose nouvelle révision / renommage / corbeille (`CLI/commands/fileSystem/commandFileSystemUpload.ts:270-301`). Le client Windows appelle toujours avec `overrideExistingDraftByOtherClient: false` (`WIN/…/SdkFileSystemClient.cs:118`).

## 8. Petits fichiers — chemin en une requête

### 8.1 Conditions

[V] `JS/internal/upload/index.ts:13,40-47`, `JS/internal/upload/fileUploader.ts:103-125` ; C# `CS/Nodes/Upload/RevisionUploadBackendFactory.cs:11-12,114-127` :

- `expectedSize` connu ;
- `(expectedSize + somme des tailles claires des miniatures) × 1.1 < 128 × 1024`, soit au plus **119 156 octets** de clair miniatures comprises ;
- *feature flag* `DriveSmallFileUpload` actif (`JS/interface/featureFlags.ts:9-11`) ;
- C# exige en plus un flux *seekable* et exclut les photos (`CS/Nodes/Upload/FileUploader.cs:298`).

Limite serveur : code `200003` « Small file upload can only be used for revisions up to 128 KiB in size (encrypted content + thumbnails) » (`TYPES:10419-10428`).

### 8.2 Nouveau petit fichier (E10)

`POST drive/v2/volumes/{volumeID}/files/small`, corps `multipart/form-data` [V] (`JS/internal/upload/apiService.ts:375-414`, `CS/Api/Files/FilesApiClient.cs:151-195`, exemple `TYPES:10326-10357`) :

| Partie (`name` = `filename`) | Content-Type | Contenu |
|---|---|---|
| `Metadata` | `application/json` | JSON ci-dessous |
| `ContentBlock` (absente si fichier vide) | `application/octet-stream` | bloc chiffré unique |
| `ThumbnailBlockType_1`, `ThumbnailBlockType_2`, … | `application/octet-stream` | miniature chiffrée |

```jsonc
{
  "ParentLinkID": "…", "Name": "<armuré>", "NameHash": "<hex>",        // NameHash, pas Hash
  "NodeKey": "<armuré>", "NodePassphrase": "<armuré>", "NodePassphraseSignature": "<armuré>",
  "SignatureEmail": "user@proton.me",                                    // SignatureEmail, pas SignatureAddress
  "MIMEType": "…", "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "<armuré>",
  "ManifestSignature": "<armuré>",
  "ContentBlockEncSignature": "<armuré> ou null",
  "ContentBlockVerificationToken": "<base64> ou null",
  "XAttr": "<armuré>", "ChecksumVerified": false, "Photo": null
}
// 200
{ "Code": 1000, "LinkID": "…", "RevisionID": "…" }
```

Particularités [V] :
- pas d'appel E4 : le code de vérification est **les 32 derniers octets du `ContentKeyPacket` binaire** (`JS/internal/upload/blockVerifier.ts:46-65`, `CS/Nodes/Upload/Verification/SmallFileUploadBlockVerifier.cs:7-12`) ; [S] c'est donc probablement aussi ainsi que le serveur dérive `VerificationCode` dans E4 ;
- un seul bloc contenant tout le fichier ; `BlockSizes = [taille]` ou `[]` si vide (`JS/internal/upload/smallFileUploader.ts:180-182,265`) ;
- manifeste : miniatures triées par type puis le bloc (`:231-248`) ;
- `Photo` est exigé par le backend même hors photos (`CS/Api/Files/SmallFileUploadMetadataRequest.cs:48-49`).

Erreurs : 400 métadonnées invalides, 409 collision de nom (`ConflictErrorResponseDto`), 422 codes `2501`, `2011`, `200003`, `200002`, `2001`, `200701`, `2511`, `200300` (`TYPES:10394-10432`).

### 8.3 Petite révision (E11)

`POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/small`, mêmes parties binaires, `Metadata` [V] (`JS/internal/upload/apiService.ts:449-457`, `TYPES:7145-7170`) :

```jsonc
{ "CurrentRevisionID": "…", "SignatureEmail": "…", "ManifestSignature": "…",
  "ContentBlockEncSignature": "… ou null", "ContentBlockVerificationToken": "… ou null",
  "XAttr": "…", "ChecksumVerified": false }
```

Le `ContentKeyPacket` nécessaire au code de vérification est relu par E12 (`Links[0].File.ContentKeyPacket`, `apiService.ts:178-198`).

### 8.4 Pièges

- **Requête non idempotente** (crée + committe atomiquement). C# le documente et ne rejoue pas après un échec ambigu ; sur conflit ou inapplicabilité il **retombe sur le chemin normal** [V] (`CS/Nodes/Upload/FileUploader.cs:165-184,323-337`). JS passe par la couche HTTP générique qui rejoue (§13) et n'a pas de repli [V] (`JS/internal/apiService/apiService.ts:143-149`). Un rejeu après succès non acquitté produit un `2500` contre son propre fichier.
- En JS, l'annulation n'est pas câblée sur ce chemin : l'`AbortController` interne n'est jamais relié au signal de l'appelant et `uploadFile` est appelé sans signal [V] (`JS/internal/upload/smallFileUploader.ts:43,114,319-326`).

## 9. Reprise, échecs, parallélisme, annulation

### 9.1 Brouillons orphelins

- Si le processus meurt, le brouillon reste côté serveur. Le schéma déclare `DraftRevisionLifetimeInSec = 14400` (4 h) [V comme constante de schéma] (`TYPES:3318`) ; [S] la sémantique exacte (depuis la création ou depuis la dernière activité, nettoyage effectif) n'est pas dans le code.
- Un brouillon de nouveau fichier **réserve le hash du nom** : la tentative suivante reçoit `2500` avec `ConflictDraftRevisionID`. D'où l'importance d'un `ClientUID` **persistant** pour reconnaître et supprimer ses propres restes (§7.3). Le schéma décrit ce rôle (`TYPES:1146-1149,5012`).
- Le Go rclone note qu'un *link* brouillon renvoie `2501` si on liste ses révisions ; il faut supprimer le *link* (`GO2/file_upload.go:26-47`).

### 9.2 Reprise

| Implémentation | Reprise | Réf. |
|---|---|---|
| SDK JS | **Aucune.** Tout échec ou annulation supprime le brouillon ; « The file uploader is not reusable » | `JS/internal/upload/streamUploader.ts:167-189`, `JS/protonDriveClient.ts:1099-1105` |
| SDK C# | **En mémoire seulement.** Sur erreur « résumable » le contrôleur se met en pause ; `Resume()` relance avec le même brouillon : blocs déjà envoyés conservés, blocs lus mais non envoyés rechiffrés et renvoyés, lecture du flux poursuivie | `CS/Nodes/Upload/UploadController.cs:65-79,157-195`, `CS/Nodes/Upload/RevisionDraft.cs:22-23,43,104-121`, `CS/Nodes/Upload/RevisionWriter.cs:406-418` |
| Go | Aucune | `GO2/file_upload.go:461-512` |

Non résumable en C# : erreurs API 4xx, nom déjà pris, erreurs d'intégrité, `InvalidOperationException`, échec de lecture de la source (`RevisionWriter.cs:98-104,448-455`). Le client Windows relance jusqu'à 5 fois, 60 s ± 20 % entre chaque (`WIN/…/Sdk/ResilienceExtensions.cs:10-38`, `WIN/src/Proton.Drive.App/ProtonDrive.config.json:22-23`). À la destruction, le brouillon non committé est supprimé (`RevisionDraft.cs:153-176`).

**Aucune implémentation ne reprend après redémarrage du processus** : rien n'est persisté.

### 9.3 Parallélisme

- JS, entre fichiers [V] (`JS/internal/upload/queue.ts:11,20,35,56-65`) : au plus 5 uploads et admission tant que la somme des tailles attendues en cours est < 40 MiB (taille inconnue comptée 20 MiB). Un gros fichier bloque donc les suivants jusqu'à sa fin.
- JS, dans un fichier [V] : chiffrement séquentiel ; nouvelle demande d'URLs seulement si moins de 5 envois en cours (`streamUploader.ts:69,615-618`), mais elle lance **tous** les blocs en attente (≤ 15) : jusqu'à 19 envois simultanés (déduction, §12).
- C# [V] : sémaphore **global** de 6 transferts de blocs, tous fichiers confondus (`CS/ProtonDriveClient.cs:28,75-78`, `CS/Nodes/TransferQueue.cs:39-41`).
- Go : sémaphore d'upload de blocs, lots de 8.

### 9.4 Pause et annulation

- JS : `pause()` est coopératif (testé avant chaque bloc à chiffrer et avant chaque demande d'URLs ; les requêtes en vol continuent) (`JS/internal/upload/controller.ts:12-29`, `streamUploader.ts:219,307`). Annulation par `AbortSignal` ⇒ `AbortError` ⇒ suppression du brouillon.
- C# : `Pause()` **annule** la tentative en cours et garde le brouillon ; `Resume()` relance (`CS/Nodes/TaskControl.cs:19-65`).

## 10. Download

### 10.1 Révision et blocs (E13)

```jsonc
// GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}?PageSize=20&FromBlockIndex=1
{ "Code": 1000,
  "Revision": {
    "ID": "…", "State": 1, "Size": 4195000,              // Size = taille CHIFFRÉE
    "CreateTime": 1700000000, "ClientUID": "… ou null",
    "ManifestSignature": "<armuré> ou null", "SignatureEmail": "… ou null",
    "XAttr": "<armuré> ou null", "ChecksumVerified": true,
    "Thumbnails": [ { "ThumbnailID": "…", "Type": 1, "Hash": "<base64 sha256>", "Size": 1234 } ],
    "Blocks": [ { "Index": 1, "Hash": "<base64 sha256>", "BareURL": "https://…", "Token": "…",
                  "EncSignature": "<armuré> (déprécié)", "SignatureEmail": "… (déprécié)", "URL": "… (déprécié)" } ],
    "Photo": null } }
```

[V] `TYPES:6978-7071`, paramètres `TYPES:9294-9301`.

- Pagination JS [V] (`JS/internal/download/apiService.ts:7,25-74`) : `PageSize=20`, `FromBlockIndex` initial 1 puis `dernier Index + 1`, arrêt quand `Blocks` est vide. Le manifeste et les miniatures ne sont lus que sur la première page.
- Pagination C# [V] (`CS/Nodes/Download/RevisionReader.cs:15,277-364`) : pages de 10, arrêt quand une page est incomplète ; exige des indices strictement consécutifs sinon « File contents are incomplete ».
- `NoBlockUrls=true` pour ne lire que les métadonnées (`JS/internal/nodes/apiService.ts:593-596`).
- Rafraîchir **un** bloc : `PageSize=1&FromBlockIndex=<index>` (`JS/internal/download/apiService.ts:76-90`).

### 10.2 Téléchargement d'un bloc (E14)

`GET {BareURL}` avec l'en-tête `pm-storage-token: {Token}` ; corps = octets chiffrés bruts [V] (`JS/internal/apiService/apiService.ts:215-221,244-248`, `CS/Api/Storage/StorageApiClient.cs:39-55`, `GO2api/block.go:10-19`).

### 10.3 Déchiffrement

Clé de session = déchiffrement du `ContentKeyPacket` du fichier avec la clé du nœud ; chaque bloc est un paquet de données autonome déchiffré avec cette clé [V] (`JS/internal/download/cryptoService.ts:32-51`, `CS/Nodes/Download/BlockDownloader.cs:63-89`).

### 10.4 Vérifications et conséquences

| Vérification | SDK JS | SDK C# | Go |
|---|---|---|---|
| SHA-256 du bloc chiffré = `Blocks[].Hash` | **Oui**, bloquant après 1 retry (`fileDownloader.ts:312-317`, `cryptoService.ts:70-80`) | Non (le champ n'est même pas désérialisé, `CS/Api/Files/BlockDto.cs:5-13`) | Oui (`GO2/crypto.go:271-277`) |
| Signature de bloc (`EncSignature`) | **Non** : « We do not verify signatures on blocks… We plan to drop signatures of individual blocks » (`cryptoService.ts:35-40`) | Non | **Oui**, bloquant (`GO2/crypto.go:234-265`) |
| Intégrité du chiffrement (MDC / tag AEAD) | Oui, `DecryptionError` | Oui, `FileContentsDecryptionException` | Oui |
| Signature du manifeste | **Oui**, en fin de download (`fileDownloader.ts:238-248`) | **Oui** (`RevisionReader.cs:64-73,366-385`) | Non (`GO2/file_download.go:26`) |
| `ContentKeyPacketSignature` | Au chargement du nœud ; échec = auteur de clé en erreur, **non bloquant** (`JS/internal/nodes/cryptoService.ts:239-261,647-709`) | Idem (`CS/Nodes/Cryptography/NodeCrypto.cs:310-350`) | — |
| Signature du `XAttr` | Au chargement ; échec = `contentAuthor` en erreur, non bloquant (`nodes/cryptoService.ts:573-627`) | Idem | Oui |
| SHA-1 du clair vs `XAttr.Common.Digests.SHA1` | **Non** (aucune référence dans `JS/internal/download/`) | **Non** | Non |

Manifeste reconstruit au download :
- JS : hashes **fournis par l'API** (miniatures dans l'ordre de la réponse, puis blocs dans l'ordre d'itération) (`fileDownloader.ts:191-205`) ; chaque bloc ayant été comparé à ce hash, c'est cohérent.
- C# : miniatures triées par `Type`, puis hashes **recalculés** sur les octets reçus (`RevisionReader.cs:45-56,198-200`).

Clés de vérification du manifeste [V] : clés publiques de l'adresse `SignatureEmail` de la révision, ou la clé du nœud si l'email est absent (`JS/internal/download/cryptoService.ts:120-125`, `RevisionReader.cs:373-375`).

Issue d'un échec de manifeste :
- JS [V] (`fileDownloader.ts:259-268`, `cryptoService.ts:88-117`, `JS/internal/download/interface.ts:40-52`) : signature invalide ou clés introuvables ⇒ `completion()` rejette avec `IntegrityError` **mais** `isDownloadCompleteWithSignatureIssues()` vaut `true` : le contenu est complet, l'application doit demander à l'utilisateur. Signature **absente** ⇒ `IntegrityError` simple, drapeau `false`.
- C# [V] (`CS/Nodes/Download/DownloadController.cs:128-132`) : tout résultat autre que `Ok` (y compris `NotSigned`) ⇒ `DataIntegrityException` + drapeau « complet avec problème de vérification ».
- Client Windows [V] : **ignore silencieusement** ce cas et garde le fichier (`WIN/…/SdkRemoteFileRevision.cs:109-112`).
- CLI [V] : après download, recalcule le SHA-1 local et n'échoue que si différent **et** `sha1Verified` (`CLI/commands/fileSystem/downloadOperations.ts:188-220`).

**Conséquence d'implémentation** : les blocs sont écrits dans la sortie au fil de l'eau, **avant** la vérification du manifeste (`fileDownloader.ts:220-230`). Il faut écrire dans un fichier temporaire et ne le promouvoir qu'après `completion()`.

Pourquoi la vérification est tardive : commentaire `JS/internal/nodes/cryptoService.ts:581-590` (le modèle « Crypto V1 » ne permet pas de vérifier l'auteur avant d'avoir tout téléchargé ; la signature du `XAttr` sert d'indice précoce).

### 10.5 Expiration et retries

- Jeton expiré = HTTP 404 ⇒ redemander le bloc (E13 `PageSize=1`) et recommencer, sans borne en JS [V] (`fileDownloader.ts:331-339`) ; C# le fait dans son budget de 4 retries (`BlockDownloader.cs:44,50-56`).
- Autre échec (réseau, hash, déchiffrement) : JS **1** retry par bloc (`fileDownloader.ts:345-349`) ; C# 4 retries sauf déchiffrement (`BlockDownloader.cs:39-44`).
- Écriture dans la sortie : JS réessaie 1 fois (`fileDownloader.ts:393-398`).
- C# : reprise en mémoire à partir du premier bloc non écrit (`CS/Nodes/Download/DownloadState.cs:34-40`).

### 10.6 Téléchargement partiel / seek

JS `getSeekableStream()` [V] (`JS/internal/download/fileDownloader.ts:63-158`, `blockIndex.ts:3-36`) :
- exige `claimedBlockSizes` (xattr) ; sinon exception ;
- position → (indice de bloc, décalage) par cumul des `BlockSizes` ;
- télécharge le bloc **entier** (E13 `PageSize=1` puis E14), le déchiffre, renvoie la fin à partir du décalage ;
- **sans** vérification de hash (`ignoreIntegrityErrors = true`, `:153`) ni de manifeste ; seule l'intégrité du chiffrement protège ;
- pas de cache de blocs.
Particularité : avant le 2025-01-01, un bogue du client Windows écrivait `BlockSizes` dans le désordre ; le SDK les retrie en ordre décroissant pour ces révisions (`JS/internal/nodes/extendedAttributes.ts:212-218`).

Le SDK C# n'a pas d'API de seek. Le Go se positionne par `BlockSizes` puis jette les octets du début du bloc (`GO2/file_download.go:143-170`).

### 10.7 Miniatures

`POST drive/volumes/{volumeID}/thumbnails` avec `{ "ThumbnailIDs": [… ≤ 30] }` → `{ "Thumbnails": [{ThumbnailID, BareURL, Token}], "Errors": [{ThumbnailID, Error, Code}] }` ; puis E14 ; déchiffrement avec la clé de session de contenu, signature non vérifiée [V] (`JS/internal/download/apiService.ts:8,107-159`, `cryptoService.ts:53-68`, `TYPES:5951-5974`).

## 11. Digests, tailles, et comparaison sans téléchargement

| Donnée | Où | Nature |
|---|---|---|
| SHA-1 du clair complet | `XAttr.Common.Digests.SHA1` (hex) | **Déclaré par le client**, chiffré ; calculé au fil de l'eau (`JS/internal/upload/digests.ts:1-18`, `streamUploader.ts:305`) |
| Taille claire | `XAttr.Common.Size` | Déclarée par le client |
| Tailles claires par bloc | `XAttr.Common.BlockSizes` | Déclarées par le client |
| Date de modification locale | `XAttr.Common.ModificationTime` | Déclarée par le client |
| SHA-256 de chaque bloc chiffré | `Revision.Blocks[].Hash`, `Thumbnails[].Hash` | Calculé par le serveur à la réception (`TYPES:5250-5253`) |
| Taille chiffrée de la révision | `Revision.Size`, `File.ActiveRevision.EncryptedSize` | Serveur |
| Quota consommé par le fichier | `File.TotalEncryptedSize` (somme des révisions) | Serveur (`TYPES:4654-4655`) |
| SHA-1 vérifié à l'upload | `ChecksumVerified` | Drapeau déclaré par le client (`TYPES:4638-4639`) |

Le SDK expose tout le contenu du `XAttr` sous des noms préfixés `claimed…` car le serveur ne peut rien en vérifier (`JS/interface/nodes.ts:188-214`, `JS/interface/download.ts:2-10`).

**Comparer local et distant sans télécharger** :
1. Lire les métadonnées du *link* (E12) : `File.ActiveRevision.{RevisionID, XAttr, SignatureEmail, ChecksumVerified, EncryptedSize, CreateTime}` (`TYPES:4632-4659`).
2. **Détection de changement distant sans crypto** : `RevisionID` change à chaque nouveau contenu. C'est ce que mémorise le client Windows (`WIN/…/SdkFileSystemClient.cs:154-155,197-202`).
3. Égalité de contenu : déchiffrer `XAttr` (clé du nœud), vérifier sa signature, comparer `Digests.SHA1` (insensible à la casse : rclone normalise en minuscules à cause de clients ayant émis des majuscules, `GO2/file.go:78-80`) et `Size` au fichier local. C'est le test du CLI (`CLI/…/commandFileSystemUpload.ts:280-284`).
4. Limites : SHA-1 ou `XAttr` absents sur d'anciens fichiers ou clients tiers ; valeurs seulement « déclarées » ; les empreintes serveur (SHA-256 des blocs **chiffrés**) ne sont pas reproductibles localement.

Surcoût de chiffrement : non constant ; JS prend une marge de 10 % pour le seuil petit-fichier (`JS/internal/upload/fileUploader.ts:123`).

## 12. Mémoire et contre-pression

**Upload JS** [V sauf mention] :
- un tampon clair réutilisé de 4 MiB (`JS/internal/upload/chunkStreamReader.ts:1-22`) ;
- `MAX_BUFFERED_BLOCKS = 15` blocs chiffrés en attente d'URL ; le chiffrement se suspend au-delà (`streamUploader.ts:63,599-613`) ;
- envois en cours : seuil de relance à 5, mais chaque relance prend tous les blocs en attente ;
- **[S, déduit]** pire cas ≈ 19 blocs en vol + 15 de nouveau en attente = 34 blocs chiffrés ≈ 136 MiB, hors copies de la couche HTTP ;
- chemin petit-fichier : tout le fichier en mémoire (≤ ~119 Kio).

**Download JS** [V] : au plus `MAX_DOWNLOAD_BLOCK_SIZE = 10` blocs par fichier, en vol ou déchiffrés en attente d'écriture **dans l'ordre** ; la boucle attend le bloc suivant attendu avant d'en lancer d'autres (`fileDownloader.ts:22,360-402`). Chaque bloc est entièrement lu en mémoire avant déchiffrement (`JS/internal/download/apiService.ts:98-104`). Au plus 5 fichiers simultanés (`JS/internal/download/queue.ts:17`). **[S]** ordre de grandeur 40 à 120 MiB par fichier.

**C#** [V] : 6 blocs en transfert au total + 1 bloc lu d'avance ; par bloc un tampon clair et un tampon chiffré (`CS/Nodes/Upload/RevisionWriter.cs:117-139,465-476`). Les tampons peuvent être des fichiers temporaires anonymes au lieu de mémoire (drapeau de compilation `TRANSFER_STORAGE_BUFFER_ENABLED`, `CS/IO/TransferBufferStreamProvider.cs:8-61`). La vérification ne déchiffre qu'un préfixe.

**Fichiers de plusieurs Go** : la mémoire est indépendante de la taille du fichier dans toutes les implémentations. Croissent linéairement : le manifeste (32 octets par bloc, ~82 Kio pour 10 Gio) et `BlockSizes`. Points d'attention [S] : durée de vie du brouillon (4 h déclarées) face à un débit lent ; taille max du `XAttr` (65 535 octets déclarés) face à un très grand `BlockSizes`.

## 13. Constantes

| Constante | Valeur | Origine | Réf. |
|---|---|---|---|
| Taille de bloc (clair) | 4 194 304 | JS, C#, Go | `streamUploader.ts:24`, `RevisionWriter.cs:19`, `GO1/constants.go:6` |
| Taille max bloc chiffré | 5 300 000 | schéma | `TYPES:3314` |
| Taille max miniature chiffrée | 69 632 (type 1 et 3), 1 052 672 (type 2) | schéma | `TYPES:4622`, `TYPES:3316` (`coreTypes.ts:5848` dit 65 536) |
| Taille max `XAttr` | 65 535 | schéma | `TYPES:3320` |
| Durée de vie d'un brouillon | 14 400 s | schéma | `TYPES:3318` |
| Expiration jeton d'upload / de download | 10 800 s / 1 800 s | schéma | `TYPES:3322-3324` |
| Longueur du code de vérification | 32 octets | C#, schéma | `BlockVerifierBase.cs:9`, `TYPES:5230` |
| Préfixe clair comparé (C#) | 16 octets | C# | `BlockVerifierBase.cs:8` |
| Seuil petit fichier | 131 072 (chiffré estimé = clair × 1.1) | JS, C# | `JS/internal/upload/index.ts:13`, `RevisionUploadBackendFactory.cs:11-12` |
| Retries de chiffrement / vérification | 1 | JS, C# | `streamUploader.ts:76`, `RegularRevisionUploadBackend.cs:28` |
| Retries d'envoi de bloc | 3 (JS), 1 (C#) | | `streamUploader.ts:82`, `RegularRevisionUploadBackend.cs:202` |
| Retries de download de bloc | 1 (JS), 4 (C#) | | `fileDownloader.ts:345-349`, `BlockDownloader.cs:44` |
| Tentatives de création de brouillon | 3 (C#), non borné (JS) | | `NewFileDraftProvider.cs:10` |
| Blocs chiffrés en attente max | 15 | JS | `streamUploader.ts:63` |
| Seuil d'envois simultanés par fichier | 5 | JS | `streamUploader.ts:69` |
| Blocs en download par fichier | 10 | JS | `fileDownloader.ts:22` |
| Transferts de blocs globaux | 6 | C# | `ProtonDriveClient.cs:28` |
| Uploads de fichiers simultanés | 5 et < 40 MiB cumulés | JS | `queue.ts:11,20` |
| Downloads de fichiers simultanés | 5 | JS | `download/queue.ts:17` |
| Page de blocs | 20 (JS), 10 (C#) | | `download/apiService.ts:7`, `RevisionReader.cs:15` |
| Miniatures par requête / en parallèle | 30 / 10 (JS), 8 (C#) | | `download/apiService.ts:8`, `thumbnailDownloader.ts:14`, `ProtonDriveClient.cs:29` |
| Lot de noms candidats / limite | 10 / 1000 | JS | `nodesManagement.ts:18-19` |
| Arrondi `IntendedUploadSize` | 100 000 | JS | `upload/apiService.ts:106` |
| Timeout API / stockage | 30 s / 600 s (JS) ; 30 s / 300 s (C#) | | `JS/internal/apiService/apiService.ts:15,20`, `refs/sdk/client/cs/src/Proton.Sdk/Api/ProtonApiDefaults.cs:5`, `CS/ProtonDriveDefaults.cs:5` |
| Tentatives sur timeout / erreur réseau | 3 / 3 | JS | `apiService.ts:25,30` |
| Délais de retry : 5xx, réseau, hors-ligne, 429 par défaut, général | 1 s, 5 s, 5 s, 10 s, 1 s | JS | `apiService.ts:62-82` |
| Coupe-circuit 429 / 5xx | 50 / 10 erreurs consécutives, 60 s | JS | `apiService.ts:35-52` |
| Chunk AEAD | 131 072 | C# | `PgpDefaults.cs:11` |
| Relances de transfert / délai | 5 / 60 s | client Windows | `ProtonDrive.config.json:22-23` |
| Transferts de fichiers simultanés | 4 | client Windows | `ProtonDrive.config.json:60` |

Codes d'erreur utiles [V] (`JS/internal/apiService/errorCodes.ts:17-41`, `CS/Api/DriveApiResponseCodes.cs:5-27`, `WIN/…/ResponseCode.cs`) : `2000` exigences invalides, `2001` valeur invalide, `2011` permissions, `2500` existe déjà, `2501` n'existe pas, `2511` état incompatible, `200001` / `200002` quota / espace, `200003` taille max, `200300` trop d'enfants, `200301` trop profond, `200501` jeton de vérification invalide, `200700` / `200701` type document. HTTP 404 sur le stockage = jeton expiré ; `apiErrorFactory` transforme tout HTTP 404 en `APIHTTPError` (`JS/internal/apiService/errors.ts:19-27`).

## 14. Divergences entre implémentations

| Sujet | SDK JS | SDK C# | Go (Bridge, fork rclone) |
|---|---|---|---|
| Chemins | `/drive/v2/volumes/{volumeID}/…` | idem | `/drive/shares/{shareID}/…` (dépréciés) ; `ShareID` dans E5 |
| Jeton `Verifier` | envoyé | envoyé | **non envoyé** |
| Vérification locale | déchiffrement complet | préfixe + comparaison de 16 octets | aucune |
| `Size` / `Hash` dans E5 | omis | envoyés | envoyés |
| Regroupement E5 | tous les blocs en attente + miniatures | 1 bloc par requête | lots de 8 |
| `EncSignature` | clé de session de contenu réutilisée | clé de session fraîche | clé de session fraîche, non-AEAD |
| Nouveaux fichiers | clé v4 annonçant SEIPDv2, contenu AEAD | idem (`PgpProfile.ProtonAead`) | rclone : **non-AEAD volontairement** |
| `IntendedUploadSize` | arrondi ou `null` | exact | absent |
| `CurrentRevisionID` | depuis le cache SDK | fourni par l'appelant | absent |
| `ClientUID` | optionnel | toujours | absent |
| Conflit de brouillon de révision | non géré | supprime son propre brouillon | liste les révisions, option de remplacement |
| Repli petit fichier → normal | non | oui | sans objet |
| Reprise | non | en mémoire | non |
| Hash de bloc au download | comparé à l'API | recalculé pour le manifeste | comparé à l'API |
| Signature de bloc au download | ignorée | ignorée | vérifiée |
| Manifeste au download | vérifié | vérifié | non vérifié |
| Ordre des miniatures dans le manifeste (download) | ordre de l'API | trié par `Type` | — |
| Manifeste absent | erreur dure | « complet avec problème » | — |
| Manifeste à l'upload | miniatures + blocs | miniatures + blocs | blocs seuls |
| User ID de la clé de nœud | `Drive key` | `Drive key <no-reply@proton.me>` | `Drive key <noreply@protonmail.com>` |

Sur l'AEAD : le fork rclone affirme que les clients officiels ne savent pas lire des fichiers créés « au format crypto-refresh » et revient au format ancien pour les créations (`GO2/file_upload.go:97-103`, `GO2api/link_file_types.go:119-125`). Or son essai générait des clés de nœud **v6** (`GO2/crypto.go:43-58`, `GO2/crypto_block_test.go:137-139`), alors que les SDK officiels génèrent des clés **v4** qui annoncent seulement SEIPDv2 (`JS/crypto/openPGPCrypto.ts:55-60` ; `refs/proton-crypto-rs/proton-rpgp/src/key/generation.rs:431-464`). **[S]** L'échec constaté par rclone tient probablement à la version de clé, pas à l'AEAD du contenu. À trancher par un test réel.

Hors périmètre mais présent dans `TYPES` : une famille `/drive/v3/…` « CryptoV2 » (`ManifestHash`, `Salt`, `XAttr` binaire, code `2032` « crypto v2 disabled ») (`TYPES:4984-5002,5050-5066,10542`). **Aucun** des deux SDK ne l'utilise à ce commit (recherche de `v3/volumes`, `CryptoV2`, `ManifestHash` sans résultat hors `driveTypes.ts`).

## 15. Recommandations pour le portage Rust

Ce sont des choix, pas des faits.

1. Suivre le SDK C# là où il est plus strict : exiger `ConflictRevisionID == null` avant de supprimer un *link* brouillon, borner les tentatives, trier les miniatures par `Type`, exiger des indices de blocs consécutifs, ne pas rejouer aveuglément l'upload « petit fichier ».
2. Combiner les vérifications de download des deux SDK : comparer chaque bloc à `Blocks[].Hash` **et** recalculer le manifeste à partir des octets reçus, puis vérifier le SHA-1 du clair contre le `XAttr` (comme le CLI). Écrire dans un fichier temporaire.
3. Passer `CurrentRevisionID` depuis la base de synchro, jamais depuis un cache.
4. `ClientUID` persistant, stocké avec l'état du démon.
5. Toujours calculer et envoyer le `Verifier`, y compris en vérifiant le déchiffrement localement.
6. Produire `EncSignature` à la manière du C# (clé de session fraîche, non-AEAD).
7. La couche crypto du SDK C# est **déjà en Rust** : une FFI au-dessus de `proton-rpgp` (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/pgp/encrypt.rs:58-99`, `keys.rs:500-512`). Les appels nécessaires y sont visibles (`Encryptor`, `with_session_key`, `using_detached_signature`, `with_aead_chunk_size`, `SessionKey::generate_for_seipdv2`). Licence à vérifier séparément.

## 16. Incertitudes

1. **Aucune observation serveur.** Statuts HTTP, forme exacte des erreurs et comportements en bordure viennent des types générés, des commentaires et des constats du Go.
2. **Durée de vie des brouillons** (`DraftRevisionLifetimeInSec = 14400`) : constante de schéma jamais utilisée par le code. Point de départ du délai et effet sur un upload de plusieurs heures inconnus.
3. **Expiration des jetons** (3 h upload, 30 min download) : même statut.
4. **`Verifier` obligatoire ?** Les SDK l'envoient toujours, le schéma le dit nullable, le Go ne l'envoie pas. Rien ne dit si le serveur l'exige selon le client ou l'endpoint.
5. **Dérivation de `VerificationCode`** : supposée être les 32 derniers octets du `ContentKeyPacket` (c'est ce que fait le chemin petit-fichier), non confirmée pour E4.
6. **Format exact d'`EncSignature` côté JS** quand la clé de contenu est AEAD : dépend de la bibliothèque `@protontech/crypto`, absente de `refs/`.
7. **Clés v4 + SEIPDv2 lisibles par tous les clients officiels ?** Voir §14.
8. **Réponse au dépassement de `CurrentRevisionID`** : 409 documenté, code applicatif inconnu.
9. **Révision restaurée ou fichier mis à la corbeille pendant un upload** : comportement du commit inconnu.
10. **Réenvoi d'un bloc au même `Index`** (reprise C#) : supposé remplacer le précédent.
11. **Reprise après redémarrage** : aucune implémentation ne le fait ; faisabilité (relire les blocs d'un brouillon par E13) non vérifiée.
12. **En-têtes d'authentification vers le stockage** : envoyés par les clients de référence, nécessité inconnue.
13. **Sans pagination, E13 renvoie-t-il tous les blocs ?** Le Go le suppose (`GO2api/link_file.go:25-39`).
14. **Limite `XAttr`** : s'applique-t-elle au clair, au compressé ou à l'armuré ?
15. **Ordre des `Thumbnails` renvoyé par l'API** : JS s'y fie, C# trie.
16. **Estimations mémoire** du §12 : déduites du code, non mesurées.
17. **Le client web (`refs/WebClients`) n'a pas été analysé** pour ce sujet.
