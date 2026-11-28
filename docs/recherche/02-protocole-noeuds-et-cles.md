# 02 — Protocole Drive : volumes, partages, nœuds, clés et opérations de métadonnées

- **Sujet** : spécification, tirée du code du SDK officiel, de tout ce qu'un client natif doit faire pour amorcer « My files », déchiffrer l'arbre, et créer / renommer / déplacer / copier / mettre à la corbeille / restaurer / supprimer des nœuds. Hors périmètre : authentification et clés de compte, téléversement et téléchargement de contenu (blocs), événements, partage.
- **Date** : 2026-11-27
- **Commit étudié** : `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` (2026-11-19). Hash vérifié dans `refs/sdk/.git/refs/heads/main` ; la date est celle fournie par le demandeur (je n'ai pas pu lancer `git log`, refusé par le bac à sable ; elle est cohérente avec l'entrée `cs/v0.33.1 (2026-11-18)` de `refs/sdk/client/cs/CHANGELOG.md:3`).
- **Méthode** : lecture statique uniquement. Aucun appel à l'API Proton, aucun code exécuté. Les vecteurs de test cités sont recopiés des tests du SDK, pas recalculés.

## Conventions de citation

| Abréviation | Chemin |
|---|---|
| `JS/` | `refs/sdk/client/js/src/` |
| `CS/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `types` | `refs/sdk/client/js/src/internal/apiService/driveTypes.ts` (types générés depuis l'OpenAPI de Proton) |
| `RPGP/` | `refs/proton-crypto-rs/proton-rpgp/src/` |
| `FFI/` | `refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/` |

- **[V]** = vérifié dans le code cité. **[S]** = supposé ou déduit, à confirmer au premier essai réel.
- Attention : `types` décrit ce que la documentation de l'API annonce, pas ce que le serveur accepte réellement. Quand `types` et le code des SDK divergent, je le signale et je donne la priorité au code que les deux SDK exécutent.

---

## 0. Résumé exécutif

1. Amorçage en une requête : `GET drive/v2/shares/my-files` renvoie le volume, le partage racine (clé + passphrase) et le lien racine complet. Code `2501` = pas de volume, le SDK en crée alors un par `POST drive/volumes`.
2. Chaîne de clés : clé d'adresse → clé de partage → clé du nœud racine → clé de chaque enfant. Chaque clé OpenPGP est verrouillée par une passphrase aléatoire (44 caractères base64) elle-même chiffrée pour la clé du parent et signée (signature détachée) par la clé d'adresse.
3. Le serveur ne voit jamais les noms. L'unicité dans un dossier repose sur `Hash` = HMAC-SHA256(hash key du parent, nom UTF-8) en hexadécimal minuscule. Aucune normalisation Unicode, aucune réduction de casse.
4. Lecture en deux temps : `GET drive/v2/volumes/{volumeID}/folders/{linkID}/children` ne renvoie que des `LinkIDs` (pagination par `AnchorID`), puis `POST drive/v2/volumes/{volumeID}/links` charge les métadonnées par lots.
5. Une signature invalide ne bloque jamais la lecture : le nœud est rendu avec un « auteur » en erreur. Seul un échec de déchiffrement dégrade le nœud.
6. Les deux SDK divergent sur plusieurs points (format de la hash key, endpoint de déplacement, vérification de la signature du partage, nom du champ d'e-mail). Voir §14.
7. La bibliothèque crypto du SDK C# est une façade sur la crate Rust `proton-rpgp` : un portage Rust peut utiliser exactement les mêmes profils (§3.3).
8. Le « nouveau modèle cryptographique » est déjà visible dans les types générés (`/drive/v3/...`, DTO `*CryptoV2*`, erreur `2032 crypto v2 disabled`) mais aucun des deux SDK ne l'appelle encore (§13).

---

## 1. Conventions générales de l'API

### 1.1 Base, en-têtes, enveloppe

- Base : `https://drive-api.proton.me`, chemins préfixés par `drive/`. [V] `JS/config.ts:20`, `CS/ProtonDriveDefaults.cs:7-9`.
- En-têtes posés par le SDK JS : `Accept: application/vnd.protonmail.v1+json`, `Language`, `x-pm-drive-sdk-version: js@<version>`, `Content-Type: application/json`. [V] `JS/internal/apiService/apiService.ts:175-183`. Le SDK C# pose `x-pm-drive-sdk-version: dotnet@<version>`. [V] `CS/Http/SdkHttpClientFactoryDecorator.cs:29`. Les en-têtes de session (`x-pm-uid`, `Authorization: Bearer`, `x-pm-appversion`) sont ajoutés par le client HTTP fourni par l'application, hors SDK.
- Toute réponse JSON porte un champ `Code`. Succès : `1000` (OK), `1001` (multi-statut), `1002` (accepté, traitement asynchrone). [V] `JS/internal/apiService/errorCodes.ts:9-21`. Le SDK JS considère la requête réussie si le statut HTTP est 2xx **et** `Code` ∈ {1000, 1001, 1002}. [V] `JS/internal/apiService/apiService.ts:200-206`.
- Erreur : corps `{ "Code": <int>, "Error": "<message>", "Details": { ... } }`. [V] `types:3304-3311`, `JS/internal/apiService/errors.ts:29-44`. Le statut HTTP est le plus souvent 422, parfois 409 ou 400. [V] `refs/sdk/client/cs/src/Proton.Sdk/Api/Http/HttpResponseMessageExtensions.cs:18-50`.
- Tous les horodatages (`CreateTime`, `ModifyTime`, `TrashTime`, `InviteTime`…) sont des secondes Unix. [V] `JS/internal/nodes/apiService.ts:858-860`.
- Tous les identifiants (`VolumeID`, `ShareID`, `LinkID`, `RevisionID`, `AddressID`…) sont des chaînes opaques (« encrypted ID »). [V] `types:3326-3327`.

### 1.2 Politique de reprise du SDK JS (à reproduire)

[V] `JS/internal/apiService/apiService.ts:15-82` et `276-406`.

| Situation | Comportement |
|---|---|
| Délai par défaut (métadonnées) | 30 s |
| HTTP 429 | attendre `retry-after` (10 s par défaut) puis réessayer ; après 50 réponses 429 consécutives, refuser toute requête pendant 60 s |
| HTTP 5xx | un seul nouvel essai après 1 s ; après 10 erreurs 5xx consécutives, refuser toute requête pendant 60 s |
| Timeout | jusqu'à 3 tentatives, 1 s d'attente |
| Erreur réseau | jusqu'à 3 tentatives, 5 s d'attente |
| Hors ligne | nouvel essai toutes les 5 s, sans limite |
| Autre exception | un seul nouvel essai après 1 s |

### 1.3 Réponses multi-statut

Les opérations par lots (`trash_multiple`, `restore_multiple`, `delete_multiple`, `move-multiple`, `remove-mine`) répondent :

```json
{ "Code": 1001,
  "Responses": [
    { "LinkID": "<id>", "Response": { "Code": 1000 } },
    { "LinkID": "<id>", "Response": { "Code": 2011, "Error": "...", "Details": {} } }
  ] }
```

[V] `types:6940-6947`. Une entrée est en erreur si `Code` est absent, n'est pas un code de succès, ou si `Error` est présent. [V] `JS/internal/nodes/apiService.ts:716-738`.

Piège : le SDK JS considère comme **réussi** tout identifiant demandé qui n'apparaît pas dans `Responses` (`JS/internal/nodes/apiService.ts:730-737`), alors que le SDK C# n'émet un résultat que pour les entrées présentes et, pour un déplacement, signale `NodeNotFoundException` pour les absents (`CS/Nodes/Move/NodeMoveOperation.cs:242-247`). Recommandation : traiter une entrée absente comme un état inconnu, pas comme un succès.

### 1.4 Tailles de lot et parallélisme observés

| Constante | JS | C# |
|---|---|---|
| `LinkIDs` par `POST .../links` | 100 (`JS/internal/nodes/apiService.ts:32`) | 50 (`CS/Nodes/NodeProvider.cs:18`) |
| Lot de chargement lors d'un listing d'enfants | 30 (`JS/internal/nodes/nodesAccess.ts:40`) | 50 |
| Déchiffrements en parallèle | 30 (`JS/internal/nodes/nodesAccess.ts:46`) | — |
| Volumes interrogés en parallèle | 15 (`JS/internal/nodes/apiService.ts:29`) | — |
| Corbeille / restauration / suppression | 100 (`JS/internal/nodes/apiService.ts:921`) | 150 (`CS/Nodes/NodeOperations.cs:21`) |
| Déplacement par lot | (un par un) | 150 (`CS/Nodes/Move/NodeMoveOperation.cs:16`) |
| Page de corbeille | (défaut serveur) | 500 (`CS/Volumes/VolumeOperations.cs:17`) |
| Hashes par `checkAvailableHashes` | 10 (`JS/internal/nodes/nodesManagement.ts:18`) | 10 (`CS/Nodes/NodeOperations.cs:289`) |

Les maxima acceptés par le serveur ne figurent nulle part dans le code. [S] 100 pour `links` et 150 pour les mutations sont sûrs puisque les clients officiels les utilisent.

---

## 2. Modèle de données

- **Volume** : conteneur de stockage et de quota. `State` : 1 actif, 3 verrouillé. `Type` : 1 normal, 2 photos, 3 organisation. Un utilisateur possède de zéro à deux volumes (normal et photos). [V] `types:3443-3457`, `types:3186-3191`.
- **Share** : point d'entrée cryptographique vers un sous-arbre. `Type` : 1 `Main` (racine de « My files »), 2 `Standard` (partage collaboratif), 3 `Device` (racine d'un ordinateur), 4 `Photo`, 5 `Organization` (le SDK JS lève une exception). `State` : 1 actif, 2 supprimé, 3 restauré, 6 verrouillé. [V] `types:6078-6087`, `JS/internal/shares/apiService.ts:178-191`.
- **Link** (= nœud) : `Type` 1 dossier, 2 fichier, 3 album. `State` 0 brouillon, 1 actif, 2 corbeille. [V] `types:4572-4581`. L'énumération C# ajoute 3 (supprimé, en attente de ramasse-miettes) et 4 (en restauration), « ne devraient pas apparaître dans les réponses ». [V] `CS/Api/Links/LinkState.cs:9-31`. Une « photo » est un lien de type 2 dans un contexte photo. [V] `JS/internal/apiService/transformers.ts:12-31`.
- **Revision** : `State` 0 brouillon, 1 active, 2 obsolète. [V] `types:5111-5115`.
- Constantes annoncées par l'API : bloc ≤ 5 300 000 octets, vignette ≤ 69 632 octets, attributs étendus ≤ 65 535 octets, brouillon de révision valable 14 400 s. [V] `types:3312-3325`.

---

## 3. Primitives cryptographiques

### 3.1 Dépendance « compte » attendue par le SDK

Le SDK ne gère ni la connexion ni les clés de compte. Il attend une interface `ProtonDriveAccount` : [V] `JS/interface/account.ts:3-45`.

- `getOwnPrimaryAddress()`, `getOwnAddresses()`, `getOwnAddress(emailOuAddressId)` → `{ email, addressId, primaryKeyIndex, keys: [{ id, key }] }`. `keys` contient **toutes** les clés privées déverrouillées de l'adresse ; `keys[primaryKeyIndex]` est la clé primaire (index 0 dans le client web et dans le module `account` du dépôt). [V] `refs/WebClients/packages/drive/internal/useAccount.ts:25-43`, `refs/sdk/incubating/account/js/src/addresses.ts:95-100`.
- `getPublicKeys(email)` : pour une adresse de l'utilisateur, les clés publiques dérivées de ses propres clés d'adresse ; sinon les clés publiques récupérées par l'API des clés. Ne lève pas d'erreur si l'adresse est inconnue (tableau vide). [V] `refs/sdk/incubating/account/js/src/addresses.ts:108-177`.

### 3.2 Primitives, telles que les deux SDK les appellent

| Id | Primitive | Détail | Références |
|---|---|---|---|
| P1 | Passphrase | 32 octets aléatoires encodés en base64 standard avec remplissage (44 caractères ASCII). La passphrase est **la chaîne base64 elle-même**, pas les 32 octets. | [V] `JS/crypto/openPGPCrypto.ts:14-19`, `CS/Cryptography/CryptoGenerator.cs:15-21` |
| P2 | Génération de clé | Clé OpenPGP v4 : clé primaire EdDSA « legacy » Ed25519 (signature + certification), une sous-clé ECDH Curve25519 « legacy » (chiffrement). Identité : `Drive key` (JS), `Drive key <no-reply@proton.me>` (C#). Préférences : AES-256 puis AES-128 ; SHA-512 puis SHA-256 ; non compressé puis ZLIB. | [V] `JS/crypto/openPGPCrypto.ts:54-71`, `CS/Cryptography/CryptoGenerator.cs:23-26`, `CS/Nodes/NodeOperations.cs:157`, `RPGP/profile/keygen.rs:13-27` et `51-53` et `60-78`, `RPGP/profile/settings.rs:20-21`, `RPGP/key/generation.rs:334-346` |
| P3 | Verrouillage de clé | Export armuré de la clé privée, chiffrée par la passphrase P1. Profil Rust : S2K itéré et salé SHA-256 (octet de compte 96, soit 65 536 itérations), AES-256 CFB. JS : `s2kIterationCountByte = 255`. Peu importe à la lecture : l'en-tête S2K est dans la clé. | [V] `RPGP/profile/settings.rs:182-186`, `FFI/pgp/keys.rs:46-50`, `refs/sdk/config/js/patches/@protontech%2Fcrypto@2.2.0.patch:10` |
| P4 | Chiffrer + signer en ligne | Message OpenPGP armuré : un PKESK par destinataire, puis un paquet SEIPD v1 (AES-256) contenant la signature « one-pass », les données littérales binaires et la signature. Hash de signature SHA-512. Option `compress` = ZLIB. Une clé de session peut être imposée. | [V] `JS/crypto/openPGPCrypto.ts:119-142`, `RPGP/profile/settings.rs:172-175`, `RPGP/encrypt.rs:187-189`, `FFI/pgp/encrypt.rs:59-99` |
| P5 | Chiffrer + signature détachée | Message armuré **sans** signature interne, plus une signature détachée armurée, non chiffrée, portant sur le texte clair. | [V] `JS/crypto/openPGPCrypto.ts:170-193`, `CS/Nodes/NodeOperations.cs:166` |
| P6 | Extraire la clé de session | Déchiffrer le PKESK d'un message avec une clé privée, sans toucher aux données. | [V] `JS/crypto/openPGPCrypto.ts:276-287` |
| P7 | Déchiffrer + vérifier | Avec clé privée ou clé de session ; signature en ligne ou détachée. Rend les données et un statut de vérification, sans lever d'erreur si la signature est absente ou invalide. | [V] `JS/crypto/openPGPCrypto.ts:350-390` |
| P8 | Chiffrer une clé de session | Produit le ou les paquets PKESK binaires seuls. | [V] `JS/crypto/openPGPCrypto.ts:32-41` |
| P9 | Signature détachée seule | Sur des octets arbitraires. | [V] `JS/crypto/openPGPCrypto.ts:208-218` |
| P10 | HMAC | HMAC-SHA256, sortie en hexadécimal minuscule. | [V] `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, `JS/crypto/driveCrypto.ts:442-447` |

Statuts de vérification JS : `NOT_SIGNED`, `SIGNED_AND_VALID`, `SIGNED_AND_INVALID`. C# : `Ok`, `NotSigned`, `NoVerifier`, `Failed`, `BadContext`. [V] `refs/dotnet-crypto/src/dotnet/Pgp/PgpVerificationStatus.cs:3-10`.

[S] Les détails de paquets côté JS (type littéral binaire, signature de type 0x00, algorithme de compression) sont déduits des paramètres passés (`binaryData`, `compress`) : la bibliothèque `@protontech/crypto` n'est pas dans `refs/`. Côté C#, ils sont vérifiés jusque dans `proton-rpgp`.

AEAD : désactivé partout **sauf** pour le contenu des fichiers. Le SDK passe explicitement `ignoreSEIPDv2FeatureFlag: true` pour les passphrases, noms, hash keys et attributs étendus. [V] `JS/crypto/driveCrypto.ts:30-42`. Les clés de nœud des **fichiers** sont générées avec la préférence AEAD (`aeadProtect: true` en JS, `PgpProfile.ProtonAead` en C#), ce qui ne change que le chiffrement des blocs. [V] `JS/internal/upload/cryptoService.ts:47-49`, `CS/Nodes/Upload/NewFileDraftProvider.cs:109`.

### 3.3 Correspondance Rust

La bibliothèque `Proton.Cryptography` du SDK C# appelle par FFI une bibliothèque Rust bâtie sur `proton_rpgp`. [V] `FFI/pgp.rs:18-24`, `refs/dotnet-crypto/src/dotnet/Pgp/PgpEncrypter.cs:508-519`. Les profils sont : `PgpProfile.Proton` → `proton_rpgp::DEFAULT_PROFILE`, `PgpProfile.ProtonAead` → `proton_rpgp::HAZARD_AEAD_PROFILE`. [V] `FFI/pgp.rs:44-54`.

| Besoin | API `proton_rpgp` observée | Référence |
|---|---|---|
| P2 | `KeyGenerator::new(profile).with_key_type(KeyGenerationType::ECC).with_user_id("Drive key", "no-reply@proton.me").generate()` | `FFI/pgp/keys.rs:607-630`, `RPGP/key/generation.rs:56-106` |
| P3 | `PrivateKey::lock(&DEFAULT_PROFILE, passphrase)`, `LockedPrivateKey::import(..)`, `.unlock(passphrase, KeyLock::Expected)` | `FFI/pgp/keys.rs:46-60`, `RPGP/key.rs:283`, `RPGP/key.rs:535` |
| P4 / P5 | `Encryptor::new(profile).with_encryption_keys(..).with_signing_keys(..)` puis au besoin `.with_session_key(..)`, `.compress()`, `.using_detached_signature(false)` ; `.encrypt(..)` ou `.encrypt_raw(.., encoding)` | `FFI/pgp/encrypt.rs:59-99` et `219-242`, `RPGP/encrypt.rs:71-213` |
| P6 | `Decryptor::decrypt_session_key(key_packets)` | `RPGP/decrypt.rs:318` |
| P7 | `Decryptor::new(profile).with_decryption_key(..)` ou `.with_session_key(..)`, `.with_verification_keys(..)`, `.with_external_detached_signature(..)`, `.decrypt(..)` | `RPGP/decrypt.rs:52-200` |
| P8 | `Encryptor::encrypt_session_key(&session_key)` | `RPGP/encrypt.rs:357` |
| P9 | `Signer::sign_detached(..)`, `Verifier::verify_detached(..)` | `RPGP/sign.rs:190`, `RPGP/verify.rs:179` |
| Clé de session | `SessionKey::generate_for_seipdv1(AES256, &DEFAULT_PROFILE)`, `SessionKey::generate_for_seipdv2(..)` | `FFI/pgp/keys.rs:476-512`, `RPGP/key.rs:669-679` |
| P10 | hors `proton-rpgp` : crates `hmac` + `sha2` | — |

---

## 4. Hiérarchie de clés

### 4.1 Vue d'ensemble

```
clé(s) d'adresse  (adresse = Share.AddressID)
  └─ déchiffre Share.Passphrase ──► déverrouille Share.Key            (clé de partage)
       └─ déchiffre NodePassphrase et Name du nœud racine ──► NodeKey (clé du nœud racine)
            ├─ déchiffre NodeHashKey du dossier (clé HMAC des noms des enfants)
            └─ déchiffre NodePassphrase et Name de chaque enfant ──► NodeKey enfant
                 ├─ dossier : NodeHashKey, XAttr
                 └─ fichier : ContentKeyPacket ──► clé de session du contenu ; XAttr de la révision
```

La « clé parente » d'un nœud est la clé du nœud parent, ou la clé de partage si le nœud est une racine (`ParentLinkID` nul). [V] `JS/internal/nodes/nodesAccess.ts:409-433`.

### 4.2 Qui chiffre quoi, qui signe quoi

| Champ API | Texte clair | Chiffré pour | Signature à l'écriture (SDK) | Clés de vérification à la lecture (JS) | Encodage |
|---|---|---|---|---|---|
| `Share.Key` | clé privée du partage | verrouillée par la passphrase | — | — | clé privée armurée |
| `Share.Passphrase` | passphrase P1 | clé d'adresse primaire | détachée, par la même clé d'adresse → `PassphraseSignature` | clés publiques de `Share.CreatorEmail` | message armuré |
| `Link.NodeKey` | clé privée du nœud | verrouillée par la passphrase | — | — | clé privée armurée |
| `Link.NodePassphrase` | passphrase P1 | clé parente | détachée, par la clé d'adresse de `SignatureEmail` → `NodePassphraseSignature` | clés de `SignatureEmail` ; si `SignatureEmail` est nul : la clé parente | message armuré |
| `Link.Name` | nom en UTF-8 | clé parente | en ligne, par la clé d'adresse de `NameSignatureEmail` | clés de `NameSignatureEmail` ; si nul : la clé parente | message armuré |
| `Folder.NodeHashKey` | hash key (octets opaques) | clé du nœud lui-même | en ligne, par la clé du nœud (SDK récents) ou par la clé d'adresse (anciens clients, racines C#) | la clé du nœud **et** les clés de `SignatureEmail` | message armuré |
| `Folder.XAttr` | JSON | clé du nœud | en ligne, par la clé d'adresse de `SignatureEmail` | clés de `SignatureEmail` ; si nul : la clé du nœud | message armuré, compressé |
| `File.ContentKeyPacket` | clé de session du contenu | clé du nœud fichier | signature détachée **de la clé de session** par la clé du nœud → `ContentKeyPacketSignature` | la clé du nœud et les clés de `SignatureEmail` | PKESK binaire en base64 |
| `ActiveRevision.XAttr` | JSON | clé du nœud fichier | en ligne, par la clé d'adresse de `ActiveRevision.SignatureEmail` | clés de `ActiveRevision.SignatureEmail` ; si nul : la clé du nœud | message armuré, compressé |

Références : [V] `JS/internal/shares/cryptoService.ts:42-113` ; `JS/crypto/driveCrypto.ts:67-109`, `117-147`, `194-233`, `418-440`, `457-507`, `515-590` ; `JS/internal/nodes/cryptoService.ts:96-117`, `180-193`, `602-604`, `657-664`.

Point essentiel : **quelle adresse signe ?** Ce n'est pas l'adresse primaire du compte mais l'adresse membre du partage de contexte, c'est-à-dire `AddressID` du partage racine du sous-arbre. Le SDK JS remonte la hiérarchie jusqu'à la racine, lit son `shareId`, charge `GET drive/shares/{shareID}`, prend `AddressID`, puis la clé primaire de cette adresse ; `SignatureEmail` et `NameSignatureEmail` valent l'e-mail de cette adresse. [V] `JS/internal/nodes/nodesAccess.ts:468-495`, `JS/internal/shares/manager.ts:176-196`. Le SDK C# obtient le même partage par `GET drive/volumes/{volumeID}/links/{linkID}/context` → `ContextShareID`. [V] `CS/Nodes/NodeOperations.cs:340-348`, `types:6212-6221`. Si l'utilisateur a changé d'adresse primaire depuis la création du volume, les deux diffèrent.

### 4.3 Clés de session réutilisées à vie

Deux clés de session sont fixées à la création du nœud et **doivent être réutilisées** lors d'un renommage ou d'un déplacement, parce que les partages pointant sur le lien en dépendent :

- la clé de session du **nom** ;
- la clé de session de la **passphrase**.

[V] descriptions de l'API `types:897-900` et `types:946-949` ; `JS/internal/nodes/nodesAccess.ts:448-466` (récupération), `JS/internal/nodes/interface.ts:159-174` (mise en cache de `passphrase` et `passphraseSessionKey`).

### 4.4 Séquence S-KEY : déchiffrer une clé (partage ou nœud)

Entrées : `armoredKey`, `armoredPassphrase`, `armoredPassphraseSignature` (peut manquer), clés de déchiffrement, clés de vérification. [V] `JS/crypto/driveCrypto.ts:194-233`.

1. P6 : `passphraseSessionKey` = déchiffrement du PKESK de `armoredPassphrase` avec les clés de déchiffrement. Échec → exception.
2. P7 : déchiffrer `armoredPassphrase` avec `passphraseSessionKey` et vérifier la signature détachée avec les clés de vérification. Si la signature est absente, le statut est `NOT_SIGNED` avec l'erreur « Signature is missing » (`JS/crypto/openPGPCrypto.ts:383-389`).
3. Décoder les octets en UTF-8 strict → `passphrase`.
4. P3 inverse : importer `armoredKey` en le déverrouillant avec `passphrase`.
5. Rendre `{ passphrase, key, passphraseSessionKey, verified, verificationErrors }`. La fonction ne lève **pas** d'erreur sur un problème de signature.

Le SDK C# fait la même chose, en un seul passage (`CS/Nodes/Cryptography/NodeCrypto.cs:209-250` et `352-371`).

### 4.5 Nœuds anonymes

Un nœud dont `SignatureEmail` est nul a été créé par un utilisateur non connecté via un lien public en écriture. Sa passphrase et son nom sont alors signés par la **clé du nœud parent**, et ses attributs étendus par sa propre clé de nœud. [V] `JS/internal/nodes/cryptoService.ts:100-117`, `766-772`, `782-783`.

- Lecture : clés de vérification = `[clé parente]` si le nœud a un parent ; aucune sinon. Sans e-mail et sans clé de vérification, l'auteur est rendu comme « anonyme valide » (`ok(null)`). [V] `JS/internal/nodes/cryptoReporter.ts:126-145`.
- Déplacement ou copie d'un nœud dont l'auteur de clé est anonyme : il faut fournir une nouvelle `NodePassphraseSignature` et `SignatureEmail`. [V] `JS/internal/nodes/nodesManagement.ts:160-170`, `types:4866-4875`.

Un client de synchronisation authentifié n'en crée jamais, mais peut en lire.

---

## 5. Amorçage

### 5.1 Séquence S-BOOT : volume principal, partage « My files », nœud racine

1. `GET drive/v2/shares/my-files`. [V] `JS/internal/shares/apiService.ts:35-50`, `CS/Api/Shares/SharesApiClient.cs:14-19`. Réponse (`types:6052-6077`) :

   ```json
   { "Code": 1000,
     "Volume": { "VolumeID": "...", "UsedSpace": 0 },
     "Share":  { "ShareID": "...", "CreatorEmail": "...", "AddressID": "...",
                 "Key": "<clé privée armurée>", "Passphrase": "<message armuré>",
                 "PassphraseSignature": "<signature armurée>" },
     "Link":   { "Link": { ... }, "Folder": { ... }, "Sharing": { ... }, "Membership": null } }
   ```

   `Link` a la forme d'un dossier détaillé (§6.2). Le SDK JS n'en garde que `Link.Link.LinkID` et rechargera le nœud ; le SDK C# le convertit directement.
2. Si l'API répond `Code 2501` : pas de volume actif → séquence S-VOLCREATE. [V] `JS/internal/shares/manager.ts:76-80`, `CS/Nodes/NodeOperations.cs:31-42`. Attention : un statut HTTP 404 n'est **pas** traité comme `2501` par le SDK JS (`JS/internal/apiService/errors.ts:19-27`).
3. Clés de déchiffrement : toutes les clés privées de l'adresse `Share.AddressID`. Clés de vérification : `getPublicKeys(Share.CreatorEmail)`. [V] `JS/internal/shares/cryptoService.ts:69-81`.
4. S-KEY avec `Share.Key`, `Share.Passphrase`, `Share.PassphraseSignature` → clé de partage. Un échec de déchiffrement est fatal ; un échec de vérification est seulement signalé (auteur en erreur, métrique `verificationError`). [V] `JS/internal/shares/cryptoService.ts:86-101`. Le SDK C# ne vérifie pas du tout cette signature (`CS/Shares/ShareCrypto.cs:21-26`).
5. Mémoriser `{ volumeId, shareId, rootNodeId, creatorEmail, addressId }` et la clé de partage. [V] `JS/internal/shares/manager.ts:60-75`.
6. Nœud racine : `POST drive/v2/volumes/{VolumeID}/links` avec `{"LinkIDs":["<rootNodeId>"]}` (ou réutiliser `Link` de l'étape 1). La racine a `ParentLinkID` nul, `NameHash` nul, et `Sharing.ShareID` égal au partage racine : c'est ce champ qui indique quelle clé de partage utiliser. [V] `JS/internal/nodes/nodesAccess.ts:82-86` et `425-429`, `CS/Nodes/NodeProvider.cs:205-259`.
7. Déchiffrer la racine comme tout dossier (S-NODE, §6.3) avec la clé de partage comme clé parente. Son nom vaut `root` quand le volume a été créé par un SDK. [V] `JS/internal/shares/cryptoService.ts:52-53`, `CS/Volumes/VolumeOperations.cs:16`.

Autres points d'entrée existants mais non utilisés par les SDK pour l'amorçage : `GET drive/volumes` (liste des volumes, `types:3179-3210`), `GET drive/volumes/{volumeID}` (→ `Volume.Share.ShareID`, `JS/internal/shares/apiService.ts:52-57`), `GET drive/shares?ShareType=1` (`types:12625-12652`), `GET drive/shares/{shareID}` (§5.3).

### 5.2 Séquence S-VOLCREATE : créer le volume

[V] `JS/internal/shares/manager.ts:96-114`, `JS/internal/shares/cryptoService.ts:42-67`, `JS/internal/shares/apiService.ts:86-121`, `CS/Volumes/VolumeOperations.cs:216-275`.

1. `adresse` = adresse primaire du compte ; `cléAdresse` = sa clé primaire ; `AddressKeyID` = identifiant de cette clé.
2. Clé de partage : P1 → `passPartage` ; P2 → clé ; P3 → `ShareKey`. P5 : chiffrer `passPartage` pour `cléAdresse`, signature détachée par `cléAdresse` → `SharePassphrase`, `SharePassphraseSignature`.
3. Clé du dossier racine : P1 → `passDossier` ; P2 ; P3 → `FolderKey`. P5 : chiffrer `passDossier` pour la **clé de partage**, signature détachée par `cléAdresse` → `FolderPassphrase`, `FolderPassphraseSignature`.
4. `FolderName` = P4 du texte `root`, chiffré pour la clé de partage, signé par `cléAdresse`.
5. `FolderHashKey` = P4 de la hash key, chiffrée pour la clé du dossier racine. Signée par la clé du dossier (JS) ou par `cléAdresse` (C#).
6. `POST drive/volumes` (`types:6842-6864`) :

   ```json
   { "AddressID": "...", "AddressKeyID": "...",
     "ShareKey": "...", "SharePassphrase": "...", "SharePassphraseSignature": "...",
     "FolderName": "...", "FolderKey": "...", "FolderPassphrase": "...",
     "FolderPassphraseSignature": "...", "FolderHashKey": "..." }
   ```

   Réponse : `Volume.VolumeID` (alias obsolète `Volume.ID`), `Volume.Share.ShareID`, `Volume.Share.LinkID`. [V] `types:6808-6841`, `JS/internal/shares/apiService.ts:116-120`.

Mise en garde : la documentation de l'endpoint précise que si l'utilisateur possède un volume **verrouillé**, la création le réactive avec un nouveau partage racine au lieu de créer un volume. [V] `types:3194-3203`. Recommandation pour le premier essai réel : ne pas créer de volume automatiquement ; sur `2501`, s'arrêter et demander confirmation.

### 5.3 `GET drive/shares/{shareID}`

Réponse (`types:6155-6211`) : `ShareID`, `VolumeID`, `Type`, `State`, `VolumeType`, `Creator` (e-mail ; attention, ici le champ s'appelle `Creator` et non `CreatorEmail`), `Locked`, `CreateTime`, `ModifyTime`, `LinkID` (lien racine), `LinkType`, `Key`, `Passphrase`, `PassphraseSignature`, `AddressID` (nul si l'utilisateur n'est pas membre direct), `Memberships[]`, `EditorsCanShare`. [V] `JS/internal/shares/apiService.ts:155-176`.

Le SDK refuse d'utiliser comme partage racine un partage sans `AddressID`. [V] `JS/internal/shares/apiService.ts:73-84`.

---

## 6. Lecture

### 6.1 Lister les enfants d'un dossier

`GET drive/v2/volumes/{volumeID}/folders/{linkID}/children` [V] `JS/internal/nodes/apiService.ts:287-317`, `CS/Api/Folders/FoldersApiClient.cs:12-19`.

- Paramètres de requête : `AnchorID` (optionnel), `FoldersOnly=1` (optionnel). Pas de tri, pas de taille de page. [V] `types:8728-8743`.
- Réponse : `{ "Code": 1000, "LinkIDs": ["..."], "AnchorID": "..." | null, "More": true | false }`. [V] `types:4432-4444`.
- Boucle : rappeler avec `AnchorID` tant que `More` est vrai et `AnchorID` non nul.
- L'ordre n'est pas garanti. [V] `JS/protonDriveClient.ts:474-483`.
- Erreurs documentées : `2011` (pas d'accès), `2032` (partage temporairement désactivé). [V] `types:8761-8766`.
- [S] Les nœuds à la corbeille ne semblent pas renvoyés : ni les SDK ni le client en ligne de commande ne filtrent, et ce dernier refuse de lister un dossier à la corbeille (`refs/sdk/cli/src/commands/fileSystem/commandFileSystemList.ts:72-77`). Par prudence, ignorer tout enfant dont `TrashTime` est renseigné ou `State` ≠ 1.

### 6.2 Charger des nœuds par lots

`POST drive/v2/volumes/{volumeID}/links`, corps `{ "LinkIDs": ["...", "..."] }`. [V] `JS/internal/nodes/apiService.ts:684-697`, `CS/Api/Links/LinksApiClient.cs:13-19`.

- Un nœud inexistant n'est **pas** une erreur : il est simplement absent de `Links`. Un volume inexistant ou verrouillé fait échouer la requête. [V] `JS/internal/nodes/apiService.ts:231-234`.
- Réponse `{ "Code": 1000, "Links": [ ... ] }`, chaque élément étant (`types:4591-4757`) :

```json
{ "Link": {
    "LinkID": "...", "Type": 1, "ParentLinkID": "...", "State": 1,
    "CreateTime": 0, "ModifyTime": 0, "TrashTime": null,
    "Name": "<message armuré>", "NameHash": "<hex>",
    "NodeKey": "<clé armurée>", "NodePassphrase": "<message armuré>",
    "NodePassphraseSignature": "<signature armurée>",
    "SignatureEmail": "...", "NameSignatureEmail": "...",
    "OwnedBy": { "Email": "...", "Organization": null },
    "DirectPermissions": null, "ThirdParty": false, "Sdk": false },
  "Folder": { "NodeHashKey": "<message armuré>", "XAttr": "<message armuré>", "IsImported": false },
  "File": null, "Album": null,
  "Sharing": { "ShareID": "...", "ShareURLID": null },
  "Membership": null }
```

Pour un fichier, `Folder` est nul et `File` vaut :

```json
{ "MediaType": "text/plain", "TotalEncryptedSize": 0,
  "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "<signature armurée>",
  "ActiveRevision": {
    "RevisionID": "...", "CreateTime": 0, "EncryptedSize": 0, "ChecksumVerified": false,
    "ManifestSignature": "<signature armurée>", "XAttr": "<message armuré>",
    "Thumbnails": [ { "ThumbnailID": "...", "Type": 1, "Hash": "<base64>", "EncryptedSize": 0 } ],
    "SignatureEmail": "...", "IsImported": false, "ThirdParty": false, "Sdk": false } }
```

Interprétation par le SDK JS [V] `JS/internal/nodes/apiService.ts:758-902` :

- `Type` 1 avec `Folder` → dossier. `Type` 2 avec `File` → fichier ; si `File.ActiveRevision` est nul, c'est un **brouillon**, ignoré silencieusement. `Type` 3 → album. Autre → erreur « Unknown node type », remontée après avoir rendu les nœuds reconnus.
- `TrashTime` nul ou 0 → pas à la corbeille (le test utilise 0 : `JS/internal/nodes/apiService.test.ts:74` et `165`).
- `Sharing` présent → `isShared` ; `Sharing.ShareURLID` présent → partagé par lien public. Pour un nœud racine, `Sharing.ShareID` est le partage racine.
- `ThirdParty` et `Sdk` : le serveur étiquette chaque nœud et chaque révision selon le client créateur (« 1p », « 3p-sdk », « 3p »). [V] `types:4610-4613`, `JS/internal/telemetry.ts:27-35`. Un client natif tiers verra ses nœuds marqués `ThirdParty: true`.
- `MediaType` est transmis **en clair**, ainsi que `EncryptedSize` et `TotalEncryptedSize`. La taille réelle du fichier n'est que dans les attributs étendus chiffrés.
- `ModifyTime` est la date de modification **côté serveur** (renommage, déplacement…), pas la date de modification du fichier. [V] `JS/interface/nodes.ts:93-96`.

### 6.3 Séquence S-NODE : déchiffrer un nœud

Entrées : le lien chargé et la clé parente. [V] `JS/internal/nodes/cryptoService.ts:85-312`.

1. **Clé parente** : si `ParentLinkID` est renseigné, c'est la clé du nœud parent (à charger récursivement si elle n'est pas en cache : un appel `links` par ancêtre manquant, jusqu'à une clé connue ou jusqu'à la racine). Sinon, c'est la clé du partage `Sharing.ShareID`. [V] `JS/internal/nodes/nodesAccess.ts:409-446`, `CS/Nodes/NodeProvider.cs:205-277` (avec détection de cycle).
2. **Clés de vérification** :
   - `clésSignature` = `getPublicKeys(SignatureEmail)` si l'e-mail est renseigné, sinon `[]` ;
   - `clésParent` = `[clé parente]` si le nœud a un parent, sinon `[]` ;
   - `clésPourLaClé` = `clésSignature` si `SignatureEmail` est renseigné, sinon `clésParent` ;
   - `clésPourLeNom` = `clésPourLaClé` si `NameSignatureEmail == SignatureEmail` ; sinon `getPublicKeys(NameSignatureEmail)` s'il est renseigné ; sinon `clésParent`.
3. **Clé du nœud** : S-KEY(`NodeKey`, `NodePassphrase`, `NodePassphraseSignature`, `[clé parente]`, `clésPourLaClé`). En cas d'échec de déchiffrement : le nœud est rendu **sans clés**, avec `keyAuthor` en erreur (« Failed to decrypt node key: … ») et l'erreur dans `errors` ; le nom est quand même déchiffré. Ses descendants ne pourront pas l'être.
4. **Nom** : P7 de `Name` avec la clé parente, vérification en ligne avec `clésPourLeNom`. Tolérance historique : une signature absente est acceptée si le nœud a été créé avant le 1er janvier 2021. Échec de déchiffrement → `name` en erreur, nœud conservé. [V] `JS/internal/nodes/cryptoService.ts:347-395`.
5. **Dossier** :
   - hash key : P7 de `NodeHashKey` avec la clé du nœud ; vérification avec `[clé du nœud, ...clésSignature]`. Signature absente tolérée avant le 1er août 2021. Le résultat est une suite d'octets **opaque**, à utiliser telle quelle comme clé HMAC. [V] `JS/internal/nodes/cryptoService.ts:533-571`, `JS/crypto/driveCrypto.ts:515-544`.
   - attributs étendus : P7 de `Folder.XAttr` s'il existe, avec la clé du nœud ; vérification avec `clésSignature`, ou `[clé du nœud]` si le nœud est anonyme.
   - un échec sur l'un ou l'autre est ajouté à `errors` ; le nœud reste utilisable (mais sans hash key on ne peut ni créer ni renommer d'enfant).
6. **Fichier** :
   - décoder `ContentKeyPacket` (base64), en extraire la clé de session avec la clé du nœud ; si `ContentKeyPacketSignature` existe, vérifier qu'elle signe **les octets de la clé de session**, avec `[clé du nœud, ...clésPourLaClé]`. Repli pour les nœuds d'avant 2023 du volume de l'utilisateur dont la vérification échoue : réessayer avec toutes les clés de toutes ses adresses. [V] `JS/internal/nodes/cryptoService.ts:647-709`, `JS/crypto/driveCrypto.ts:341-368`.
   - attributs de la révision active : P7 de `ActiveRevision.XAttr` avec la clé du nœud ; vérification avec les clés de `ActiveRevision.SignatureEmail`, sinon `[clé du nœud]`. Sans `XAttr`, rien n'est vérifié et l'auteur annoncé est accepté. [V] `JS/internal/nodes/cryptoService.ts:573-627`.
7. **Auteur de clé final** : la première erreur rencontrée dans l'ordre clé → clé de contenu → hash key → attributs du dossier ; sinon l'auteur de la clé. [V] `JS/internal/nodes/cryptoService.ts:264-283`.
8. Mettre en cache `{ passphrase, key, passphraseSessionKey, contentKeyPacket, contentKeyPacketSessionKey, hashKey }`. [V] `JS/internal/nodes/cryptoService.ts:303-310`.

Si la clé parente elle-même ne peut pas être obtenue (erreur de déchiffrement d'un ancêtre), le nœud est rendu « dégradé » : nom en erreur, auteurs en erreur, `errors` renseigné. [V] `JS/internal/nodes/nodesAccess.ts:335-349` et `374-403`.

### 6.4 Comportement quand une signature ne vérifie pas

- **Jamais bloquant.** Le nœud est rendu avec `keyAuthor`, `nameAuthor` ou `contentAuthor` = erreur `{ claimedAuthor, error }`. Messages : « Missing signature for … », « Verification keys for … are not available », « Signature verification for … failed ». [V] `JS/internal/errors.ts:17-43`, tests `JS/internal/nodes/cryptoService.test.ts:247-514`.
- Le SDK envoie une métrique `verificationError` : ces cas existent donc en production. [V] `JS/internal/nodes/cryptoReporter.ts:60-95`.
- Exception côté JS : si la récupération des clés publiques échoue (réseau), `decryptNode` échoue entièrement. [V] `JS/internal/nodes/cryptoService.test.ts:625-630`. Le SDK C# préfère rendre le nœud avec un auteur en erreur. [V] `CS/Nodes/AuthorshipClaim.cs:23-32`.
- Le SDK C# n'applique aucune des tolérances de date (2021, 2023). [V] recherche de « 2021 », « 2023 », « legacy » dans `CS/Nodes/` : aucun résultat.

Recommandation pour un client de synchronisation : journaliser et exposer l'état, mais ne pas refuser de synchroniser un nœud pour une signature invalide.

---

## 7. Noms

### 7.1 Chiffrement

- Création : P4 des octets UTF-8 du nom, chiffrés pour la clé parente (nouvelle clé de session), signés en ligne par la clé d'adresse. [V] `JS/crypto/driveCrypto.ts:457-480`, `JS/internal/nodes/cryptoService.ts:776`.
- Renommage et déplacement : même opération, mais en **imposant la clé de session d'origine**, extraite du nom actuel par P6 avec la clé parente actuelle. [V] `JS/internal/nodes/cryptoService.ts:397-399` et `833-838`.
- Racine d'un volume ou d'un appareil : le nom est chiffré pour la **clé de partage**. [V] `JS/internal/shares/cryptoService.ts:52-57`, `CS/Devices/DeviceCrypto.cs:81-83`.

Héritage à connaître : l'ancien client web chiffrait le nom comme **texte** avec suppression des espaces de fin (`textData`, `stripTrailingSpaces: true`), et la passphrase et la hash key comme texte également. [V] `refs/WebClients/packages/shared/lib/keys/driveKeys.ts:24-37`, `98-129`. Conséquences : un déchiffreur doit accepter les paquets littéraux et signatures de type texte, et le nom déchiffré d'un ancien nœud peut ne pas redonner le `NameHash` enregistré.

### 7.2 `Hash`

`Hash` = hexadécimal minuscule (64 caractères) de HMAC-SHA256(clé = hash key du dossier **parent**, message = octets UTF-8 du nom). [V] `JS/crypto/driveCrypto.ts:442-447`, `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, sérialisation hexadécimale minuscule `refs/sdk/client/cs/src/Proton.Sdk/Serialization/ForgivingBytesToHexJsonConverter.cs:43-49`.

- La clé HMAC est la suite d'octets obtenue en déchiffrant `NodeHashKey`, **sans décodage**. Le SDK JS génère 32 octets aléatoires encodés en base64 et utilise les 44 octets ASCII ; le SDK C# génère 32 octets bruts. Les deux coexistent. [V] `JS/crypto/driveCrypto.ts:418-440`, `CS/Cryptography/CryptoGenerator.cs:28-31`, `CS/Nodes/FolderOperations.cs:76` et `114`.
- Les nœuds racines n'ont pas de hash. [V] `JS/internal/nodes/interface.ts:24`.
- Le champ s'appelle `Hash` en écriture et `NameHash` en lecture.

Vecteurs de test [V] `JS/integration-tests/nodesCrypto.test.ts:37-40`, `128`, `196` (non recalculés par moi) :

- clé HMAC = les 44 octets ASCII de `+q1jLrJ6NiKSF/7/6eB4zgBAeUygMdTZ5rdp3WRkF+A=`
- nom `new folder` → `758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a`
- nom `changed name` → `3b97d84974c61c722d2b2da26ba918cf910a1c8d101b0ca5914d2841d6aad12c`

### 7.3 Validation

Les deux SDK n'appliquent que deux règles : nom non vide, et longueur ≤ 255 **unités UTF-16** (`String.length` en JS, `string.Length` en C#). [V] `JS/internal/nodes/validations.ts:5-23`, `CS/Nodes/NodeOperations.cs:22` et `356-369`.

- Pas de contrôle de `/`, de `.` ni de `..` dans le SDK. La documentation des méthodes publiques parle encore d'un rejet du slash (`JS/protonDriveClient.ts:600`), mais le code ne le fait plus ; le journal des versions note « Remove slash validation name after decryption » (`refs/sdk/client/js/CHANGELOG.md:159`). Le client web, lui, refuse `/` à la saisie. [V] `refs/WebClients/packages/drive/modules/validation/internal/validateNodeName.ts:33-41`.
- Aucune normalisation Unicode et aucune réduction de casse nulle part. [V] recherche de `normalize`, `NFC`, `toLowerCase` dans `refs/sdk/client` : aucun usage sur les noms.
- Le serveur ne peut rien valider puisqu'il ne voit que du chiffré et un HMAC : l'unicité est donc exacte à l'octet près. `a.txt` et `A.txt` coexistent, de même que deux formes Unicode d'un même nom.
- À la lecture, un nom invalide est rendu comme erreur de nom portant le nom brut, sans faire échouer le nœud. [V] `JS/internal/nodes/nodesAccess.ts:531-543`, `CS/Nodes/NodeOperations.cs:371-401`. Particularité JS : pour les fichiers, le résultat de la validation n'est pas appliqué (`JS/internal/nodes/nodesAccess.ts:547-578`).

Conséquences pour Linux (analyse, pas dans le SDK) : un nom distant peut contenir `/`, valoir `.` ou `..`, ou dépasser 255 **octets** UTF-8 tout en respectant 255 unités UTF-16. Le moteur de synchronisation doit prévoir ces cas.

### 7.4 Nom disponible

`POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes`, corps `{ "Hashes": ["<hex>", ...], "ClientUID": ["<uid>"] | null }`. Réponse `{ "AvailableHashes": [...], "PendingHashes": [ { "Hash", "RevisionID", "LinkID", "ClientUID" } ] }`. [V] `JS/internal/nodes/apiService.ts:628-658`, `types:4445-4469`. `PendingHashes` liste les brouillons en cours.

Algorithme : essayer le nom, puis `nom (1).ext` … par lots de 10, jusqu'à 1000 ; pour un dossier l'indice va à la fin (`nom.ext (1)`). [V] `JS/internal/nodes/nodesManagement.ts:450-487`, `JS/internal/nodes/nodeName.ts:4-26`.

---

## 8. Attributs étendus (`XAttr`)

JSON chiffré pour la clé du nœud, signé, compressé (§4.2). Taille maximale annoncée : 65 535 octets.

Dossier [V] `JS/internal/nodes/extendedAttributes.ts:54-63` :

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z"}}
```

Fichier (sur la révision) [V] `JS/internal/nodes/extendedAttributes.ts:86-114`, exemples `JS/internal/nodes/extendedAttributes.test.ts:53-93` :

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,"BlockSizes":[1200,34],"Digests":{"SHA1":"<hex>"}},"Media":{"Width":100,"Height":100}}
```

- `Common.ModificationTime` : ISO 8601. JS écrit `toISOString()` (UTC, millisecondes, suffixe `Z`) ; C# écrit le format « O » en conservant le décalage horaire. Le lecteur doit accepter aussi `+0000`. [V] `CS/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:36-46`, `JS/internal/nodes/extendedAttributes.test.ts:31`.
- `Common.Size` : taille en clair, en octets. `Common.BlockSizes` : tailles en clair des blocs, dans l'ordre. `Common.Digests.SHA1` : SHA-1 du contenu en clair, hexadécimal minuscule.
- Les autres clés de premier niveau (`Location`, `Camera`, `Media`…) sont des métadonnées additionnelles, à préserver.
- Lecture tolérante : JSON invalide → attributs vides ; type inattendu → champ ignoré ; `BlockSizes` vide, ou contenant une valeur ≤ 0 → ignoré ; pour une révision créée avant 2025, `BlockSizes` est retrié par ordre décroissant (bogue ancien du client Windows). [V] `JS/internal/nodes/extendedAttributes.ts:116-220`.
- Toutes ces valeurs sont « déclarées » par le client qui a écrit le nœud (`claimedSize`, `claimedModificationTime`…) et non garanties.
- Aucun endpoint ne permet de modifier les attributs d'un dossier après sa création dans le périmètre étudié.

---

## 9. Écritures de métadonnées

Préalable commun, noté **S-SIGNER** : obtenir l'adresse membre du partage de contexte (§4.2) → `{ email, addressId, cléAdresse }`.

### 9.1 createFolder

[V] `JS/internal/nodes/nodesManagement.ts:356-388`, `JS/internal/nodes/cryptoService.ts:751-814`, `JS/internal/nodes/apiService.ts:536-574`, `CS/Nodes/FolderOperations.cs:50-151`.

1. Valider le nom (§7.3).
2. Clés du parent : `cléParent` et `hashKeyParent`. Sans hash key → refus (« Creating folders in non-folders is not allowed »).
3. S-SIGNER.
4. P1 → `passphrase`. P2 → `cléNœud`. P3 → `NodeKey`.
5. Nouvelle clé de session AES-256 non AEAD ; P5 : chiffrer `passphrase` pour `cléParent` avec cette clé de session, signature détachée par `cléAdresse` → `NodePassphrase`, `NodePassphraseSignature`. Conserver la clé de session.
6. `Name` = P4(UTF-8(nom), pour `cléParent`, signé par `cléAdresse`).
7. `Hash` = P10(`hashKeyParent`, UTF-8(nom)).
8. Hash key du nouveau dossier ; `NodeHashKey` = P4(hash key, pour `cléNœud`, signé par `cléNœud`).
9. Facultatif : `XAttr` = P4 compressé du JSON de dossier, pour `cléNœud`, signé par `cléAdresse`. Le SDK JS n'envoie `XAttr` que si une date de modification est fournie.
10. `POST drive/v2/volumes/{volumeID}/folders` :

    ```json
    { "ParentLinkID": "...", "NodeKey": "...", "NodeHashKey": "...",
      "NodePassphrase": "...", "NodePassphraseSignature": "...",
      "SignatureEmail": "<email>", "Name": "...", "Hash": "<hex>", "XAttr": "..." }
    ```

    Réponse `{ "Code": 1000, "Folder": { "ID": "<LinkID>" } }`. [V] `types:4405-4417`.
11. Mettre en cache les clés du nouveau dossier.

**Divergence à connaître** : le type généré `CreateFolderDto` nomme le champ d'e-mail `SignatureAddress` (`types:4398-4403`), mais **les deux SDK envoient `SignatureEmail`** (`JS/internal/nodes/apiService.ts:561`, test `JS/internal/nodes/apiService.test.ts:733-743`, `CS/Api/Folders/FolderCreationRequest.cs:12-13`). Pour la création de **fichier**, les deux SDK envoient `SignatureAddress` (`JS/internal/upload/apiService.ts:127`, `CS/Api/Files/FileCreationRequest.cs:22`). Suivre les SDK.

Erreurs documentées [V] `types:8551-8558` : `2500` nom déjà pris (avec `Details.ConflictLinkID`), `2501` dossier parent inactif (peut-être à la corbeille), `2011` pas de droit d'écriture ou dossier inexistant, `200300` trop d'enfants, `200301` profondeur maximale, `2511` cible de type photo.

### 9.2 renameNode

[V] `JS/internal/nodes/nodesManagement.ts:47-107`, `JS/internal/nodes/cryptoService.ts:816-848`, `JS/internal/nodes/apiService.ts:350-386`.

1. Valider le nouveau nom. Refuser si le nœud n'a pas de hash ou si le parent n'a pas de hash key (racine).
2. `cléSessionNom` = P6(`Name` actuel, clé parente).
3. S-SIGNER.
4. `Name` = P4(UTF-8(nouveau nom), clé de session imposée = `cléSessionNom`, pour la clé parente, signé par `cléAdresse`).
5. `Hash` = P10(hash key du parent, UTF-8(nouveau nom)).
6. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/rename` :

   ```json
   { "Name": "...", "NameSignatureEmail": "<email>", "Hash": "<hex>", "OriginalHash": "<NameHash actuel>" }
   ```

   Champ facultatif `MIMEType` (fichiers seulement), non envoyé par le SDK JS. [V] `types:4877-4905`.
7. Erreurs : `2500` conflit de nom (`types:9253-9261`) ; `2000` → le nœud a changé entre-temps (`OriginalHash` ne correspond plus), le SDK lève `NodeOutOfSyncError` et invalide son cache. [V] `JS/internal/nodes/apiService.ts:378-384`.

`OriginalHash` doit être le `NameHash` **renvoyé par le serveur**, pas un hash recalculé à partir du nom déchiffré (voir l'héritage §7.1).

Le SDK C# n'a pas de renommage dédié pour les nœuds ordinaires : il utilise le déplacement par lot avec le même parent (§9.4).

### 9.3 moveNode (endpoint unitaire, SDK JS)

[V] `JS/internal/nodes/nodesManagement.ts:137-195`, `JS/internal/nodes/cryptoService.ts:850-901`, `JS/internal/nodes/apiService.ts:388-431`.

1. Charger le nœud, ses secrets (`passphrase`, `passphraseSessionKey`, `cléSessionNom`), les clés du nouveau parent (`cléNouveauParent`, `hashKeyNouveauParent`), S-SIGNER. Refuser une racine ou une destination sans hash key ; refuser si le nom actuel est en erreur.
2. `Name` = P4(nom, clé de session imposée = `cléSessionNom`, pour `cléNouveauParent`, signé par `cléAdresse`).
3. `Hash` = P10(`hashKeyNouveauParent`, nom).
4. `NodePassphrase` = P5(`passphrase`, clé de session imposée = `passphraseSessionKey`, pour `cléNouveauParent`). La signature détachée produite n'est envoyée que si le nœud est anonyme.
5. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/move` :

   ```json
   { "ParentLinkID": "<nouveau parent>", "NodePassphrase": "...", "Name": "...",
     "NameSignatureEmail": "<email>", "Hash": "<nouveau hex>", "OriginalHash": "<NameHash actuel>",
     "ContentHash": null }
   ```

   Pour un nœud anonyme, ajouter `NodePassphraseSignature` et `SignatureEmail`. [V] `types:4848-4876`.
6. Erreurs [V] `types:9195-9201` : `2500` (avec `ConflictLinkID`), `2501` parent introuvable, `200300`, `200301`, `2511`.

La clé du nœud, la hash key, la clé de contenu et les attributs étendus ne changent pas : ils dépendent de la clé du nœud, pas du parent.

### 9.4 Déplacement et renommage par lot (SDK C#)

[V] `CS/Nodes/Move/NodeMoveOperation.cs:18-94`, `186-313`, `CS/Api/Links/LinksApiClient.cs:29-38`, `types:4758-4798`.

`PUT drive/volumes/{volumeID}/links/move-multiple` :

```json
{ "ParentLinkID": "<parent cible>",
  "NameSignatureEmail": "<email>",
  "SignatureEmail": "<email, seulement si le lot contient des nœuds anonymes>",
  "Links": [
    { "LinkID": "...", "Name": "...", "NodePassphrase": "<message armuré ne contenant que le PKESK>",
      "Hash": "<hex cible>", "OriginalHash": "<hex actuel>", "NodePassphraseSignature": "<si anonyme>" } ] }
```

- Chaque élément porte un nom cible : c'est donc aussi l'opération de **renommage** (même parent, nom différent) et de déplacement + renommage atomique.
- `NodePassphrase` ne contient que le paquet de clé (P8 de `passphraseSessionKey` pour la clé du parent cible) ; le paquet de données existant est réutilisé par le serveur. [V] `CS/Nodes/Move/NodeMoveOperation.cs:286`, description `types:4762-4763`.
- Nœuds anonymes et non anonymes vont dans des lots séparés ; pour un anonyme, `NodePassphraseSignature` = P9(passphrase en clair, `cléAdresse`). [V] `CS/Nodes/Move/NodeMoveOperation.cs:289-294` et `371-381`.
- Réponse multi-statut (§1.3). Correspondance des codes par élément [V] `CS/Nodes/Move/NodeMoveOperation.cs:96-120` : `2500` nom déjà pris, `2501` parent introuvable, `200300`, `200301`, `2511`, `2000` nœud désynchronisé.
- Reprise sur `2000` : si `OriginalHash` avait été calculé localement, recharger le nœud, vérifier que nom et parent n'ont pas changé, puis réessayer avec le `NameHash` du serveur. [V] `CS/Nodes/Move/NodeMoveOperation.cs:252-253` et `315-344`.
- Erreurs globales : `2501` volume inexistant. [V] `types:9121-9126`.

### 9.5 copyNode

[V] `JS/internal/nodes/nodesManagement.ts:226-281`, `JS/internal/nodes/apiService.ts:433-474`, `types:4487-4538`.

Même préparation cryptographique que 9.3 (nom facultativement remplacé). `POST drive/volumes/{volumeID source}/links/{linkID}/copy` :

```json
{ "TargetVolumeID": "...", "TargetParentLinkID": "...", "NodePassphrase": "...",
  "Name": "...", "NameSignatureEmail": "<email>", "Hash": "<hex>" }
```

Réponse `{ "Code": 1000, "LinkID": "<nouveau lien>" }`. Erreurs [V] `types:8889-8902` : `2501`, `2011`, `2000` (racine), `200002` quota, `200300`, `200301`. La copie est unitaire dans le SDK (« copy a single file to a volume »).

### 9.6 trashNodes, restoreNodes, deleteNodes, emptyTrash

| Opération | Requête | Corps | Références |
|---|---|---|---|
| Mettre à la corbeille | `POST drive/v2/volumes/{volumeID}/trash_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:476-488`, `CS/Api/Files/TrashApiClient.cs:21-30` |
| Restaurer | `PUT drive/v2/volumes/{volumeID}/trash/restore_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:494-506` |
| Supprimer définitivement (éléments de la corbeille seulement) | `POST drive/v2/volumes/{volumeID}/trash/delete_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:508-520`, `types:1297-1302` |
| Vider la corbeille | `DELETE drive/volumes/{volumeID}/trash` | — | [V] `JS/internal/nodes/apiService.ts:490-492` |
| Lister la corbeille | `GET drive/volumes/{volumeID}/trash?Page=N` | — | [V] `JS/internal/nodes/apiService.ts:320-348` |

- Aucune cryptographie. Les trois premières répondent en multi-statut ; regrouper par volume.
- Restauration : « to original location ». [V] `types:1421-1425`.
- Suppression définitive : réservée au propriétaire du volume. [V] `types:1299-1300`.
- Vider la corbeille : HTTP 200 / `Code 1000` si c'est fait, HTTP 202 / `Code 1002` si c'est mis en file. [V] `types:1379-1385`, `10153-10185`.
- Lister : réponse `{ "Trash": [ { "ShareID", "LinkIDs": [...], "ParentIDs": [...] } ] }`, découpée par partage. Le SDK JS s'arrête à la première page vide ; le SDK C# demande `pageSize=500` et s'arrête quand une page est incomplète. [V] `types:5203-5219`, `CS/Volumes/VolumeOperations.cs:59-84`. Une version 2 existe (`GET drive/v2/volumes/{volumeID}/trash` → `TrashedLinkIDs`, `types:5220-5228`) mais aucun SDK ne l'utilise.
- Existent aussi : `POST drive/v2/volumes/{volumeID}/delete_multiple` (suppression de **brouillons** sans passer par la corbeille, `types:732-736`) et `POST drive/v2/volumes/{volumeID}/remove-mine` (suppression directe de nœuds récents créés par soi, pensée pour les liens publics, `types:919-929`).

---

## 10. Format des UID du SDK

[V] `JS/internal/uids.ts:1-78`, `CS/Nodes/NodeUid.cs:21-24`, `CS/Nodes/RevisionUid.cs:28-31`.

| UID | Format | Identifiants API |
|---|---|---|
| Nœud | `{VolumeID}~{LinkID}` | 2 parties exactement |
| Révision | `{VolumeID}~{LinkID}~{RevisionID}` | 3 parties |
| Vignette | `{VolumeID}~{LinkID}~{ThumbnailID}` | 3 parties |
| Appareil | `{DeviceID}` | tel quel |
| Invitation | `{ShareID}~{InvitationID}` | |
| Membre | `{ShareID}~{MemberID}` | |
| Accès par URL | `{ShareID}~{ShareURLID}` | |
| Portée d'événements (`treeEventScopeId`) | `{VolumeID}` | [V] `JS/internal/nodes/nodesAccess.ts:545` |

Le séparateur est `~`. JS découpe sur tous les `~` et exige le nombre exact de parties ; C# découpe sur le dernier. Un `ShareID` n'entre pas dans l'UID d'un nœud : les endpoints récents sont adressés par volume.

---

## 11. Devices

- Un « device » représente un ordinateur. C'est un **partage de type 3** dans le volume principal de l'utilisateur, avec son propre nœud racine dont le nom chiffré est le nom de l'ordinateur. [V] `JS/internal/devices/cryptoService.ts:16-69`, `JS/internal/devices/apiService.ts:32-44`.
- `GET drive/devices` → `Devices[]` avec `Device { DeviceID, VolumeID, SyncState, Type, LastSyncTime, CreateTime, ModifyTime }` et `Share { ShareID, LinkID, Name (obsolète) }`. Types : 1 Windows, 2 macOS, 3 **Linux**. `SyncState` : 0 désactivé, 1 activé. [V] `types:3777-3860`.
- `POST drive/devices` : `{ "Device": { "Type": 3, "SyncState": 0 }, "Share": { AddressID, AddressKeyID, Key, Passphrase, PassphraseSignature }, "Link": { Name, NodeKey, NodePassphrase, NodePassphraseSignature, NodeHashKey } }` → `Device { DeviceID, ShareID, LinkID }`. Même construction cryptographique que S-VOLCREATE, le nom étant celui de l'appareil. [V] `JS/internal/devices/apiService.ts:63-117`.
- `PUT drive/devices/{deviceID}` : `Device { SyncState, LastSyncTime }` (réservé aux clients de bureau selon le commentaire du SDK) et `Share { Name }` (obsolète). `DELETE drive/devices/{deviceID}`. [V] `JS/internal/devices/apiService.ts:52-61` et `119-122`, `types:3881-3905`.
- Renommer un appareil = renommer son nœud racine avec la clé de partage, sans hash. [V] `CS/Devices/DeviceCrypto.cs:74-93`.
- Les nouveaux appareils se détectent par les événements du volume « My files » (nœuds sans parent). [V] `JS/protonDriveClient.ts:1157-1166`.

**Le client Windows synchronise-t-il dans « My files » ou dans un device ?** Les deux, selon le type de correspondance. [V] `refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Shared/MappingType.cs:3-40` :

- `CloudFiles` : le sous-dossier local « My files » ↔ le dossier racine du partage par défaut. C'est le comportement « à la Dropbox ».
- `HostDeviceFolder` : un dossier local quelconque ↔ un dossier de premier niveau sous la racine de l'appareil hôte (sauvegarde d'ordinateur).
- `ForeignDevice` : la racine d'un autre appareil, exposée localement sous « Other computers ».

Conclusion : pour `~/ProtonDrive` synchronisé avec « My files », aucun device n'est nécessaire. Je n'ai pas creusé davantage le client Windows.

---

## 12. Codes d'erreur utiles

Codes gérés par les SDK [V] `JS/internal/apiService/errorCodes.ts:17-41`, `CS/Api/DriveApiResponseCodes.cs:5-27` :

| Code | Nom | Signification |
|---|---|---|
| 1000 / 1001 / 1002 | OK / OK_MANY / OK_ASYNC | succès, multi-statut, accepté en asynchrone |
| 2000 | INVALID_REQUIREMENTS | précondition non remplie ; sur renommage ou déplacement : nœud désynchronisé (`OriginalHash` périmé) ; aussi « impossible de déplacer ou renommer la racine » |
| 2001 | INVALID_VALUE | valeur invalide, notamment message PGP incorrect ou mauvais e-mail de signature |
| 2011 | NOT_ENOUGH_PERMISSIONS | droits insuffisants, ou cible inexistante |
| 2026 | NOT_ENOUGH_PERMISSIONS_TO_GRANT_PERMISSIONS | partage |
| 2500 | ALREADY_EXISTS | nom déjà pris dans le dossier ; `Details.ConflictLinkID`, et pour les fichiers `ConflictRevisionID`, `ConflictDraftRevisionID`, `ConflictDraftClientUID` |
| 2501 | NOT_EXISTS | volume, partage, lien ou parent introuvable ou inactif ; sur `my-files` : pas de volume |
| 2511 | INCOMPATIBLE_STATE | état incompatible (lien photo, révision active…) |
| 200001 | INSUFFICIENT_QUOTA | nombre maximal d'éléments atteint |
| 200002 | INSUFFICIENT_SPACE | quota de stockage dépassé |
| 200003 | MAX_FILE_SIZE_FOR_FREE_USER | aussi : envoi « petit fichier » limité à 128 Kio |
| 200100 / 200101 | INSUFFICIENT_VOLUME_QUOTA / INSUFFICIENT_DEVICE_QUOTA | |
| 200300 | TOO_MANY_CHILDREN | taille maximale du dossier atteinte |
| 200301 | NESTING_TOO_DEEP | profondeur maximale atteinte |
| 200600 à 200602, 200800 | quotas de partage et de signets | |

Autres codes relevés dans `types` ou dans le client web [V] `types` (descriptions des opérations), `refs/WebClients/packages/shared/lib/errors.ts:15-70` : `2005` (partage encore utilisé), `2028` (banni), `2032` (fonction désactivée, dont « crypto v2 disabled » et « sharing is temporarily disabled »), `2061` (identifiant invalide), `5003` (version d'application refusée), `9001` (vérification humaine requise), `200501` (paquet de clé invalide ; aussi « assurez-vous d'utiliser la dernière version »), `200502` (signature invalide), `200700` / `200701` (document Proton Docs).

Classement par le SDK JS [V] `JS/internal/apiService/errors.ts:57-87` : `2501` → `NotFoundAPIError` ; `2000` → `InvalidRequirementsAPIError` ; `2001`, `2011`, `2026`, `2500` et les codes `200xxx` du tableau ci-dessus → `ValidationError` (erreur d'utilisateur, à ne pas réessayer) ; tout le reste, y compris `2511` et `200501`, → `APICodeError` (erreur serveur).

Cas demandés sans réponse dans le code : voir §16.

---

## 13. Indices du « nouveau modèle cryptographique »

### 13.1 Ce qui est annoncé

Le fichier `refs/sdk/README.md:23-28` annonce un nouveau modèle « fin 2026 / début 2027 » ; tout client n'implémentant que l'ancien modèle cessera d'interopérer une fois la bascule faite côté service.

### 13.2 Ce qui est déjà dans le code

**a) Un modèle intermédiaire « v1.5 » : AEAD pour le contenu.** [V]
- La télémétrie distingue `cryptoModel: 'v1' | 'v1.5'` selon que la clé de session de contenu est AEAD. `JS/crypto/driveCrypto.ts:867`, `JS/interface/telemetry.ts:142`.
- Les clés de nœud des nouveaux fichiers annoncent la prise en charge de l'AEAD ; la clé de contenu est alors une clé SEIPD v2 AES-256-GCM dans un PKESK v6. `JS/internal/upload/cryptoService.ts:47-49`, `JS/crypto/openPGPCrypto.ts:267-271`, `CS/Nodes/Upload/NewFileDraftProvider.cs:109` et `119`, `CS/Cryptography/PgpDefaults.cs:11` (blocs AEAD de 128 Kio).
- Drapeau de fonctionnalité `DriveCryptoEncryptBlocksWithPgpAead` côté clients Windows et web. `refs/windows-drive/sync/cs/src/Proton.Drive.Shared/Features/Feature.cs:9-10`, `refs/WebClients/packages/unleash/UnleashFeatureFlags.ts:251-252`. Dans le SDK à ce commit, l'AEAD pour les nouveaux fichiers n'est conditionné par aucun drapeau (seul `DriveSmallFileUpload` existe : `JS/interface/featureFlags.ts:9-11`, `CS/FeatureFlags.cs:5`).
- Conséquence immédiate : un client natif doit **déjà** savoir lire SEIPD v2 / GCM pour télécharger les fichiers récents.

**b) Des commentaires qui nomment le « Crypto V2 ».** [V]
- « The service owns the logic to switch between old and new crypto model » en tête des deux services crypto, sans logique de bascule dans le code. `JS/internal/shares/cryptoService.ts:23`, `JS/internal/nodes/cryptoService.ts:65`.
- « The problem will be gone with migration to new crypto model » à propos des signatures manquantes. `JS/internal/nodes/cryptoService.ts:365-367` et `553-555`.
- Le modèle V2 apportera une signature d'un **hash du manifeste**, vérifiable avant le téléchargement. `JS/internal/nodes/cryptoService.ts:584-590`.

**c) Des endpoints `/drive/v3/` et des DTO `*CryptoV2*` dans les types générés.** [V]

| Endpoint | Corps | Champs |
|---|---|---|
| `POST /drive/v3/volumes/{volumeID}/folders` (`types:556-575`) | `CreateFolderCryptoV2Dto` (`types:3410-3417`) | `ParentLinkID`, `NodeKey` (base64), `Name` (base64), `NameHash` (hex), `XAttr` (base64 ou nul) |
| `POST /drive/v3/volumes/{volumeID}/files` (`types:1113-1129`) | `CreateFileCryptoV2Dto` (`types:5050-5066`) | `MIMEType`, `ClientUID`, `IntendedUploadSize`, `ParentLinkID`, `NodeKey`, `Name`, `NameHash` |
| `PUT /drive/v3/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` (`types:1056-1075`) | `CommitRevisionCryptoV2Dto` (`types:4984-5002`) | `ManifestHash` (hex), `SignatureEmail`, `ManifestSignature`, `Salt` (base64), `XAttr` (base64), `Photo`, `ChecksumVerified` |
| `POST /drive/v3/volumes/{volumeID}/files/small` et `.../revisions/small` (`types:1514-1530` et `1548-1564`) | `Small*UploadMetadataCryptoV2RequestDto` (`types:7121-7144` et `7171-7188`) | idem, plus `ContentBlockVerificationToken` |
| `POST /drive/v3/volumes/{volumeID}/documents`, `POST /drive/v3/photos/volumes/{volumeID}/albums` | `CreateDocumentCryptoV2Dto`, `CreateFolderCryptoV2Dto` | |

- Code d'erreur dédié : `2032: crypto v2 disabled`. `types:10542`, `types:10783`.
- **Aucun des deux SDK n'appelle ces endpoints** : la recherche de `drive/v3`, `CryptoV2`, `ManifestHash` hors `types` ne donne rien. Il n'existe pas non plus de DTO de **lecture** V2 (`LinkDto` reste au format PGP), ni de renommage ou déplacement V2.

**d) Au niveau des bibliothèques et du compte.** [V]
- `proton-rpgp` sait générer des clés v6 post-quantiques (ML-DSA-65 + Ed25519, ML-KEM-768 + X25519) et contient des jeux d'essai `private_key_v6_pqc.asc`. `RPGP/profile/keygen.rs:55-56`, `66`, `76`, `87-90`.
- Le client web propose des clés de compte post-quantiques sur option. `refs/WebClients/packages/shared/lib/constants.ts:924-940`, `refs/WebClients/packages/components/containers/keys/PostQuantumKeysOptInSection/`.
- À l'inverse, la construction Kotlin du SDK désactive ML-KEM et ML-DSA dans OpenSSL (« nothing here uses »). `refs/sdk/incubating/client/kt/scripts/build-openssl.sh:44-47`. Le SDK Drive n'emploie donc pas le post-quantique aujourd'hui.

### 13.3 Lecture que j'en fais [S]

Par rapport au modèle actuel, les DTO V2 n'ont plus ni `NodePassphrase`, ni `NodePassphraseSignature`, ni `SignatureEmail` / `NameSignatureEmail` au niveau du nœud, ni `NodeHashKey`, ni `ContentKeyPacket`. Les champs chiffrés passent de l'armure PGP à du binaire en base64. Seul le manifeste reste signé. Cela ressemble à l'abandon des clés asymétriques et signatures par nœud au profit de clés symétriques enveloppées par le parent, ce qui cadre avec « improves performance, simplifies the architecture ». Le mode de calcul de `NameHash` sans hash key, le rôle de `Salt` et le format exact de `NodeKey` sont inconnus.

### 13.4 Implications pour un client natif

- Isoler toute la cryptographie de nœud derrière une interface versionnée par nœud ; ne rien supposer du format hors de cette couche.
- Détecter et refuser proprement ce qu'on ne sait pas lire (nœud dégradé, pas de corruption ni d'écrasement) : échouer fermé en écriture.
- Suivre le journal des versions du SDK ; la bascule cassera un portage figé. C'est l'argument le plus fort pour rester au plus près du SDK officiel.
- Prendre dès maintenant une bibliothèque OpenPGP qui gère RFC 9580 (SEIPD v2, clés v6), ce que fait `proton-rpgp`.

---

## 14. Divergences entre les deux SDK officiels

| Sujet | SDK JS | SDK C# |
|---|---|---|
| Hash key | 32 octets aléatoires en base64, 44 octets ASCII (`JS/crypto/driveCrypto.ts:422-426`) | 32 octets bruts (`CS/Cryptography/CryptoGenerator.cs:28-31`) |
| Signature de la hash key de racine | clé du nœud (`JS/internal/shares/cryptoService.ts:58`) | clé d'adresse (`CS/Volumes/VolumeOperations.cs:260`) |
| Identité de la clé générée | `Drive key` | `Drive key <no-reply@proton.me>` |
| Signature de la passphrase du partage | vérifiée, échec toléré | non vérifiée (`CS/Shares/ShareCrypto.cs:21-26`) |
| Tolérances historiques (signatures absentes avant 2021, repli avant 2023) | oui | non |
| Échec de récupération des clés publiques | fait échouer le déchiffrement du nœud | auteur en erreur, nœud rendu |
| Adresse de signature | remontée jusqu'à la racine puis `GET drive/shares/{id}` | `GET drive/volumes/{v}/links/{l}/context` |
| Renommage | `PUT .../links/{id}/rename` | `move-multiple` avec le même parent |
| Déplacement | `PUT .../links/{id}/move`, un par un, message de passphrase complet | `PUT .../links/move-multiple`, lots de 150, PKESK seul |
| Attributs de dossier à la création | seulement si une date est fournie | toujours envoyés (`CS/Nodes/FolderOperations.cs:93-103`) |
| Lots `links` | 100 | 50 |
| Entrée absente d'une réponse multi-statut | comptée comme succès | pas de résultat, ou « introuvable » |
| Codes de succès par élément | 1000, 1001, 1002 | 1000 seulement (`refs/sdk/client/cs/src/Proton.Sdk/Api/ApiResponse.cs:12`) |
| Nom invalide sur un fichier lu | non signalé | signalé |

Un lecteur doit donc accepter tous ces formats ; un écrivain peut suivre l'un ou l'autre.

---

## 15. Tester sans compte Proton

- **HMAC** : les deux vecteurs du §7.2.
- **Aller-retour crypto** : reproduire `JS/integration-tests/nodesCrypto.test.ts` (créer un dossier, le redéchiffrer, renommer avec la même clé de session, déplacer vers un autre parent, cas anonyme). Cela prouve la cohérence interne, pas l'interopérabilité.
- **Interopérabilité de format** : les jeux d'essai de `refs/proton-crypto-rs/proton-rpgp/test-data/` (clés v4 verrouillées, messages v4 compressés, texte, v6).
- **Correspondance JSON** : les charges utiles de `JS/internal/nodes/apiService.test.ts:8-186` (réponses `links`) et `532-829` (corbeille, restauration, création de dossier, renommage) servent de fixtures pour un faux serveur.
- **Attributs étendus** : la table de cas de `JS/internal/nodes/extendedAttributes.test.ts`.
- **Décisions de vérification** : `JS/internal/nodes/cryptoService.test.ts` décrit, cas par cas, l'auteur attendu selon le statut de signature.

Ce qui ne peut être validé qu'avec un vrai compte : que les messages produits par le portage Rust sont acceptés par le serveur et lisibles par les clients officiels. Premier essai conseillé en lecture seule, puis création d'un dossier dans un dossier de test et contrôle depuis le client web.

---

## 16. Incertitudes

1. **`SignatureEmail` ou `SignatureAddress` à la création de dossier** : les types disent `SignatureAddress`, les deux SDK envoient `SignatureEmail`. Je recommande de suivre les SDK, mais c'est à confirmer au premier essai. **[O] Confirmé le 28/11 (ticket 005)** : `SignatureEmail` accepté par le vrai serveur, dossier relu avec toutes ses signatures valides. Constaté aussi : les enfants à la corbeille ne sont pas listés par `children`.
2. **Comportements serveur absents du code** : code renvoyé quand on met à la corbeille un nœud qui y est déjà ; issue d'une restauration quand le nom est repris ou le parent supprimé ; présence ou non des nœuds à la corbeille dans `children` ; un nœud à la corbeille réserve-t-il encore son hash ; effet de la mise à la corbeille d'un dossier sur l'état de ses descendants ; valeurs réelles des limites (enfants par dossier, profondeur, taille de lot).
3. **Dossier parent manquant** : `2501` d'après les descriptions, mais `2011` est aussi documenté pour « n'existe pas » à la création de dossier. Traiter les deux.
4. **Détails OpenPGP côté JS** : la bibliothèque `@protontech/crypto` n'est pas dans `refs/`. Type de paquet littéral, algorithme de compression et paramètres S2K côté JS sont déduits ; le côté C# / Rust est vérifié.
5. **Vecteurs HMAC** : recopiés du test du SDK, non recalculés.
6. **Volumes verrouillés** : réponse de `my-files` quand le volume est verrouillé (après réinitialisation du mot de passe) inconnue ; la création automatique de volume peut réactiver un volume verrouillé.
7. **Comptes à plusieurs adresses ou clés** : l'adresse de signature est celle du partage ; le cas d'une adresse désactivée ou d'une clé primaire post-quantique n'est pas traité par le SDK lu ici.
8. **Sérialisation C# des attributs de dossier sans date** : je crois que des champs `null` sont écrits, sans l'avoir prouvé. Un lecteur doit tolérer `null`.
9. **Crypto V2** : seuls des noms de champs sont connus. Format, dérivations, lecture, calendrier : inconnus.
10. **Devices** : sémantique exacte de `SyncState` et obligation éventuelle, pour un client de bureau, de s'enregistrer comme appareil : non établies. Rien dans le SDK ne l'impose pour « My files ».
11. **En-tête `x-pm-drive-sdk-version`** : un portage n'est pas le SDK ; faut-il l'omettre ? Le serveur s'en sert vraisemblablement pour le drapeau `Sdk` des nœuds.
12. **Date du commit** : non vérifiée par `git`.
13. **`TrashTime` à 0** : les tests JS traitent 0 comme « pas à la corbeille » ; les types annoncent `null`. Accepter les deux.
