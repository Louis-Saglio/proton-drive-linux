# 06 — Bibliothèques crypto Rust pour Proton Drive

- **Sujet** : choix de la bibliothèque cryptographique (OpenPGP, SRP, dérivation des mots de passe de clés) pour un client de synchronisation Proton Drive en Rust, avec compatibilité exacte du chiffrement de bout en bout.
- **Date** : 2026-11-27 (vérifications réseau faites dans la nuit du 27 au 28).
- **Commits étudiés** : `refs/proton-crypto-rs` 3f28b875 (2026-11-11), `refs/proton-clients` 2ecb794d (2026-06-24), `refs/gopenpgp` dcc4859a (2026-09-30).
- **Autres sources lues** : `refs/sdk` 39933bb1 (2026-11-19), `refs/dotnet-crypto` fc2c1088 (2026-10-22), `refs/proton-sdk-rs` 0e8db2d8 (tiers, cloné pour cette note, dernier commit du 2026-11-25), `refs/Proton-API-Bridge`, API crates.io, index du registre cargo de Proton (`rust-registry.proton.me`), proxy des modules Go.
- **Méthode** : lecture de code uniquement. **Rien n'a été compilé ni exécuté.** Les chemins sont relatifs à la racine du dépôt ; `$REG` désigne le cache cargo `~/.cargo/registry/src/rust-registry.proton.me-3e4be3e181bee2df` (sources dépaquetées par `cargo info`, lues sans les construire).
- **Convention** : **[V]** = vérifié dans le code ou dans une réponse de registre lue pour cette note ; **[S]** = supposé, déduit ou non vérifié.

## 0. Conclusions en bref

1. Les crates officiels existent, sont sous licence MIT et couvrent tout l'OpenPGP et le SRP dont Drive a besoin. Le chemin pur Rust (`proton-rpgp` + `proton-srp`) est celui qu'emprunte la couche crypto du SDK Drive officiel en C# (`refs/dotnet-crypto/README.md:5`, `refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml:15-16`). [V]
2. **Les crates `proton-crypto*` de crates.io ne sont pas publiés par Proton** : propriétaire unique `tirbofish`, manifestes modifiés, numéros de version qui ne correspondent pas aux versions officielles (§2.1). À ne pas utiliser. [V]
3. Le canal officiel est le **registre cargo de Proton, accessible publiquement sans authentification** (`sparse+https://rust-registry.proton.me/index/`). Il est en avance sur le miroir GitHub : `proton-rpgp` 0.11.1 du 2026-11-25 contre 0.10.0 dans le miroir (§2.2). [V]
4. Le backend Rust n'était pas le défaut en production dans les instantanés visibles : Mail mobile force Go (« the rust crypto is not approved for production yet », juin 2026), le SDK Drive C# a Go par défaut et Rust en option, avec Go « until it is removed » (§1.8). [V]
5. Pour Drive, le backend Go de `proton-crypto` n'expose aucune API AEAD (SEIPDv2), alors que les deux SDK officiels créent désormais les nouveaux fichiers en AEAD (§1.8, §3). Le backend Rust est donc le seul utilisable pour reproduire le format actuel. [V]
6. Il n'existe pas de bibliothèque Rust officielle réutilisable pour l'authentification et l'accès à l'API : `muon` est téléchargeable mais sans licence, le reste de `refs/proton-clients` est sous (A)GPL et non publié (§4). [V]
7. Recommandation : `proton-rpgp` + `proton-srp` depuis le registre Proton, versions épinglées et sources vendorisées, derrière un module crypto maison calqué sur `driveCrypto.ts` (§7).

## 1. proton-crypto-rs, crate par crate

### 1.1 Vue d'ensemble

Le dépôt se présente comme « Utility crates for cryptographic operations at Proton. Not intended or vetted for general usage outside Proton. » (`refs/proton-crypto-rs/README.md:3-4`), n'accepte pas de contributions externes et se décrit comme un miroir « for transparency and reference » (`README.md:30`). Licence MIT (`README.md:34`, `LICENSE:1-3`), édition 2021 (`Cargo.toml:14`). Aucun `rust-version` n'est déclaré. [V]

| Crate | Miroir GitHub (3f28b875) | Registre Proton (officiel) | crates.io (non officiel) | Rôle |
|---|---|---|---|---|
| `proton-crypto` | 0.15.0 (2026-11-04) | 0.4.14 … 0.15.2 (2026-11-25) | 0.12.0, 0.12.1, 0.14.1 | API générique OpenPGP + SRP, deux backends |
| `proton-rpgp` | 0.10.0 (2026-11-04) | 0.1.0 … 0.11.1 (2026-11-25) | 0.3.1, 0.9.0 | OpenPGP pur Rust au profil Proton, sur `pgp` (rPGP) |
| `gopenpgp-sys` | 0.3.10 (2026-11-04) | 0.2.16 … 0.3.10 | 0.3.4 … 0.3.9 | liaison cgo vers GopenPGP v3 |
| `proton-srp` | 0.9.0 (2026-11-04) | 0.6.1 … 0.9.0 | 0.8.2, 0.8.4 | SRP Proton, hachage bcrypt des mots de passe |
| `proton-crypto-account` | 0.20.2 (2026-11-04) | 0.9.1 … 0.20.3 (2026-11-19) | 0.18.1, 0.20.1 | modèles et déverrouillage des clés de compte |
| `proton-crypto-subtle` | 0.2.1 | présent | 0.2.1 | AES-256-GCM, HKDF-SHA256, AES-256-KW |
| `proton-device-verification` | 0.1.1 | présent | 0.1.1 | preuve de travail de vérification d'appareil |

Sources : `refs/proton-crypto-rs/Cargo.toml:66-101`, CHANGELOG de chaque crate, index du registre Proton et API crates.io interrogés le 2026-11-27/28. [V]

Le dépôt compte 453 fonctions `#[test]`, dont 278 dans `proton-rpgp`, 58 dans `proton-crypto`, 39 dans `gopenpgp-sys`, 34 dans `proton-crypto-account`, 18 dans `proton-srp` (comptage `#[test]`). [V]

### 1.2 `proton-crypto` (0.15.0)

**Dépendances et features.** `proton-srp`, `thiserror`, `serde`, `hex`, `parking_lot`, `subtle`, `rand` 0.8, `web-time` ; optionnelles : `gopenpgp-sys`, `proton-rpgp`, `facet`, `jiff` (`proton-crypto/Cargo.toml:9-23`). Features : `default = ["gopgp"]`, `rustpgp`, `gopgp`, `multi_be` (les deux backends dans le même binaire), `facet`, `jiff` (`Cargo.toml:31-38`). Un `cfg(forcego)` passé par `RUSTFLAGS` force Go même si `rustpgp` est activé (`Cargo.toml:25-26`, `src/lib.rs:158-189`). [V]

**Choix du backend.** Défaut : Go (`Cargo.toml:32`, `README.md:22`). Si `rustpgp` est activé, `new_pgp_provider()` rend le backend Rust ; activer les deux sans `multi_be` est une erreur de compilation (`src/lib.rs:218-230`). Le SRP est toujours l'implémentation Rust, quel que soit le backend (`src/lib.rs:268-271`). [V]

**API (traits, `src/crypto/`).**

- Fournisseur : `PGPProviderSync` (`mod.rs:116-295`) et `PGPProviderAsync` (`mod.rs:302-467`). Les futures de la variante async ne sont pas `Send` : « mainly targeted for web » (`mod.rs:297-301`). Dans un démon tokio, utiliser l'API synchrone dans `spawn_blocking`.
- Génération de clés : `new_key_generator().with_user_id(name, email).with_generation_time(t).with_algorithm(KeyGeneratorAlgorithm::{ECC, RSA}).generate()` (`keys.rs:72-111`). Côté Rust, `ECC` = clé v4 `Ed25519Legacy` + sous-clé `ECDH(Curve25519Legacy)`, `RSA` = RSA 4096 v4 (`proton-rpgp/src/profile/keygen.rs:59-78`, `:117-128`) ; côté Go, `ECCurve25519` et `RSA4096` (`proton-crypto/src/go/pgp/keys.rs:188-195`). Le type PQC v6 de `proton-rpgp` n'est pas exposé par l'énumération générique.
- Chiffrement : constructeur `Encryptor` (`encrypt.rs:55-177`) avec `with_encryption_key(s)`, `with_signing_key(s)`, `with_session_key(_ref)`, `with_passphrase`, `with_compression`, `with_signing_context`, `at_signing_time`, `with_utf8` ; puis `encrypt`, `encrypt_raw(data, DataEncoding)`, `encrypt_session_key(&sk)`, `generate_session_key()` et `encrypt_to_writer(source, encoding, SigningMode, WritingMode, dest)` (`encrypt.rs:186-291`).
- Clés de session et paquets séparés : `session_key_generate/import/export` (`mod.rs:168-184`), `decrypt_session_key(key_packets)` (`decrypt.rs:166`), `pgp_message_import` puis `as_key_packets()` / `as_data_packet()` (`mod.rs:272-276`, `encrypt.rs:13-25`), `WritingMode::SplitKeyPackets` (`mod.rs:668-675`).
- Signatures : `sign_inline`, `sign_detached`, `sign_cleartext`, `sign_stream` (`sign.rs:66-101`) ; signature détachée produite pendant le chiffrement, en clair ou chiffrée, par `SigningMode::Detached(DetachedSignatureVariant::{Plaintext, Encrypted})` (`mod.rs:641-665`) ; vérification à la lecture par `with_detached_signature(_ref)(sig, variant, armored)` (`decrypt.rs:123-143`).
- Vérification : `verify_detached`, `verify_inline`, `verify_cleartext`, `verify_detached_stream` (`verify.rs:131-181`). Le résultat distingue `NotSigned`, `NoVerifier`, `Failed`, `BadContext`, `RuntimeError` (`mod.rs:530-550`). Un échec de signature au déchiffrement ne rend pas d'erreur : il faut lire `verification_result()` (`decrypt.rs:150-152`).
- Heure : horloge globale `crypto_clock()` dont on remplace le fournisseur par `set_provider` (`lib.rs:83-118`), avec la consigne d'utiliser l'heure serveur (`lib.rs:90-91`) ; ou heure par opération avec `at_signing_time`, `at_verification_time`, `with_generation_time`. Le fournisseur applique 60 s de tolérance : vérification à `t + 60`, clés datées à `t − 60` (`mod.rs:38-46`, `verify.rs:224-230`, `keys.rs:133-139`, `rust/pgp.rs:236-257`). Depuis 0.14.0, `UnixTimestamp::zero()` ne désactive plus les contrôles temporels (`CHANGELOG.md:38`).
- Contexte de signature : `new_signing_context(value, is_critical)` et `new_verification_context(value, is_required, required_after)` (`mod.rs:87-102`), portés par la notation `context@proton.ch` (`proton-rpgp/src/signature/context.rs:7`).
- Armure : `ArmorerSync` (`armor.rs:2-17`).
- Verrouillage : `private_key_import(key, passphrase, encoding)`, `private_key_export(key, passphrase, encoding)`, variantes `_unlocked` (`mod.rs:209-256`).
- SRP : `SRPProvider::generate_client_proof`, `mailbox_password`, `generate_client_verifier` (`src/srp.rs:61-130`). [V]

**Streaming.** `encrypt_to_writer` et `decrypt_stream` sont réellement en flux dans les deux backends (`rust/pgp/encrypt.rs:473-496`, `rust/pgp/decrypt.rs:177-186`, `go/pgp/encrypt.rs:253-304`). Les anciennes `encrypt_stream*` sont dépréciées parce que le backend Rust y met tout en mémoire (`crypto/encrypt.rs:220`, `rust/pgp/encrypt.rs:73`), de même que `sign_stream` (`rust/pgp/sign.rs:40`, `:158`). Pour des blocs de 4 Mio, le chiffrement en mémoire convient : la limite de lecture du profil est de 50 Mio (`proton-rpgp/src/profile/settings.rs:47`, `:206`). [V]

**Tests.** `proton-crypto/tests/crypto.rs` contient 34 tests indépendants du backend, dont `test_api_encrypt_to_writer_split_decrypt_with_detached_signature` (`:758`), `test_api_encrypt_decrypt_session_key` (`:449`), `test_api_passphrase_encrypt_decrypt_session_key` (`:658`) ; `tests/crypto_clock.rs` teste la tolérance d'horloge. [V]

### 1.3 `proton-rpgp` (0.10.0 dans le miroir, 0.11.1 au registre)

- **Base** : `pgp = "0.21.0"` sans features par défaut, avec `pqc`, `malformed-artifact-compat`, `draft-wussler-openpgp-forwarding`, `large-rsa` (`proton-rpgp/Cargo.toml:10`) ; 0.11.x passe à `pgp` 0.21.1 (`$REG/proton-rpgp-0.11.1/Cargo.toml.orig:10`). Dépendance préversion épinglée : `kem = "=0.3.0-pre.0"` (`Cargo.toml:18`). Le crate ré-exporte `pgp` (`src/lib.rs:15`). [V]
- **Profil Proton par défaut** (`src/profile/settings.rs:165-209`) : hachage SHA-512, AES-256, **pas d'AEAD** (`preferred_aead_ciphersuite: None`, donc SEIPDv1 imposé), pas de compression, S2K itéré-salé pour les clés (AES-256, SHA-256, octet de compte 96, soit 65 536 itérations), taille de bloc AEAD 256 Kio, RSA minimal 1023 bits, 16 signatures au plus par message. Rejets : MD5 et RIPEMD-160 partout, SHA-1 pour les signatures de message, Elgamal, DSA, secp256k1. Tolérances volontaires : clés reformatées, chiffrement vers des clés expirées, déchiffrement avec des clés de signature. Ces valeurs recoupent le profil `ProtonV1` de la branche `-proton` de GopenPGP (SHA-512, AES-256, S2K 65 536, 50 Mio), lu sur `raw.githubusercontent.com/ProtonMail/gopenpgp/v3.5.2-proton/profile/preset.go`. [V]
- **AEAD** : `HAZARD_AEAD_PROFILE` (`src/profile.rs:31-39`), `Encryptor::with_aead_allowed` et `with_aead_chunk_size` (`src/encrypt.rs:192-213`), `SessionKey::generate_for_seipdv2` et `new_for_seipdv2` (`src/key.rs:645-685`). L'AEAD n'est négocié que si l'appelant le demande et que tous les destinataires annoncent SEIPDv2 (`src/key/preferences.rs:57-58`, `:80-82`). Une clé de session v6 chiffre toujours en SEIPDv2, avec AES-256-GCM en repli (`src/key.rs:706-734`, `src/profile.rs:134-141`). Les clés générées avec le profil AEAD annoncent SEIPDv2 et les suites AES-256-GCM, AES-256-OCB, AES-128-GCM, AES-128-OCB (`src/profile.rs:176-185`, `src/profile/keygen.rs:29-34`). [V]
- **Clés** : `LockedPrivateKey::import`, `unlock(password, KeyLock)` avec contrôle que les paramètres publics correspondent au secret déchiffré (`src/key.rs:283-316`), `PrivateKey::import`, `import_unlocked`, `export(profile, password, encoding)`, `lock` (`src/key.rs:416-549`). [V]
- **Signature détachée chiffrée** : `using_detached_signature(true)` (`src/encrypt.rs:162-169`). Depuis 0.10.0 elle partage la clé de session du message, « as in gopenpgp » (`CHANGELOG.md:16`, `src/encrypt.rs:743-754`) ; en mode non scindé c'est un message autonome avec ses paquets de clés. Le test `encrypt_detached_signature_shares_session_key` vise explicitement Drive : « Session key only (e.g., Drive). » (`tests/encrypt.rs:2011`, `:2031-2115`). [V]
- **Maturité** : première version 0.1.0 le 2026-02-10 (`CHANGELOG.md:118-122`), onze versions mineures en neuf mois et demi, plusieurs marquées BREAKING (`CHANGELOG.md:39`, `:80`, `:84`). Les versions de novembre 2026 corrigent encore des écarts avec GopenPGP : 0.10.0 (cinq correctifs, `CHANGELOG.md:12-18`), 0.11.0 et 0.11.1 (ordre des sous-paquets, validation des user-id, backsig non canonique ; `$REG/proton-rpgp-0.11.1/CHANGELOG.md:10-31`). [V]
- **Limites déclarées** : avis de sécurité suivis dans le README, dont RUSTSEC-2023-0071 (canal auxiliaire temporel du crate `rsa`), en attente de correctif (`README.md:23-29`). La feature `asm` a été retirée pour instabilité sur Apple silicon (`CHANGELOG.md:84`). [V]
- **Tests et données** : 220 tests d'intégration et 58 tests unitaires ; 51 clés, 21 messages et 13 signatures dans `proton-rpgp/test-data/`. [V]

### 1.4 `gopenpgp-sys` (0.3.10)

Liaison vers `github.com/ProtonMail/gopenpgp/v3 v3.5.2-proton` et `go-crypto v1.5.2-proton` (`gopenpgp-sys/go/go.mod:3-8`), avec le profil `profile.ProtonV1()` (`go/gopenpgp.go:24`). Ce profil n'existe pas dans la branche publique `main` (`refs/gopenpgp/profile/preset.go:13-118`) ; les étiquettes `-proton` sont néanmoins résolues par le proxy public des modules Go (réponse 200, étiquette `v3.5.2-proton` du 2026-10-01). Le script de construction lance `go build` avec cgo en `-buildmode=c-archive` puis `bindgen` (`build.rs:137-142`, `:170-200`, `:483`). Il faut donc Go ≥ 1.23, un compilateur C et libclang, et le réseau pour les modules Go. [V]

Sur cette machine : `/usr/bin/gcc` et `/usr/lib/libclang.so.23.1.3` existent ; aucun binaire `go` dans `/usr/bin`, `/usr/local` ni `/usr/lib/go` (recherche par motif ; `$HOME` non exploré en entier). cargo 1.98.1 est installé. [V]

### 1.5 `proton-srp` (0.9.0)

- **Dépendances** : `bcrypt` 0.19.3, `crypto-bigint` 0.7.10 (entiers à temps constant), `crypto-primes`, `md-5`, `rand` 0.10, `sha2` 0.11, `pgp` 0.21 optionnel (`proton-srp/Cargo.toml:9-21`). Features : `default = ["pgpinternal"]`, `custom_csprng` (`Cargo.toml:27-30`). Le crate tire `rand` 0.10 et `sha2` 0.11 alors que `proton-rpgp` utilise `rand` 0.8 et `sha2` 0.10 : deux versions cohabitent. [V]
- **Client** : `SRPAuth::new(verifier, username, password, SrpHashVersion, salt, modulus, server_ephemeral)` ou `SRPAuth::with_pgp(...)`, puis `generate_proofs()` qui rend `SRPProof { client_ephemeral, client_proof, expected_server_proof }` ; `SRPProofB64` pour l'API ; `compare_server_proof` en temps constant (`src/srp/client.rs:11-67`, `:137-202`). Versions de hachage 0 à 4 (`src/lib.rs:22-31`).
- **Signature du modulus** : vérifiée contre la clé serveur embarquée `resources/server_public_key.asc` (`src/srp/client.rs:313-316`), par rPGP avec `pgpinternal` (`src/pgp_modulus.rs:61-78`) ou par un `ModulusSignatureVerifier` fourni (`src/pgp_modulus.rs:32-48`). Contrôles du modulus : N ≡ 3 mod 8, premier sûr (ajouté en 0.9.0, `CHANGELOG.md:16`), 2^(N−1) ≡ 1 (`src/srp/core.rs:112-116`, `:226-251`).
- **Vérifieur** : `SRPAuth::generate_verifier(verifier, password, salt_opt, modulus)` et `generate_verifier_with_pgp` (`src/srp/client.rs:233-301`).
- **Côté serveur** (depuis 0.7.0) : `ServerInteraction::new(&RawSRPModulus, &ServerClientVerifier)`, `new_with_modulus_extractor`, `generate_challenge()`, `verify_proof(&ServerClientProof)`, `state()` / `restore()` (`src/srp/server.rs:303-503`) ; `RawSRPModulus::new_with_pgp_modulus` extrait un modulus signé sans le vérifier (`:172-196`). L'exemple `examples/srp_round_trip.rs:12-71` enchaîne vérifieur, défi serveur, preuve client et preuve serveur : c'est le squelette d'un faux serveur de test.
- **Mot de passe de clés** : `mailbox_password_hash(password, salt_16_octets)`, bcrypt coût 10 au format `$2y$`, dont `hashed_password()` rend les 31 derniers caractères (`src/pmhash.rs:49-59`, `:131-139`, `:178-187`). [V]

### 1.6 `proton-crypto-account` (0.20.2)

- **Dépendances** : `proton-crypto` sans features par défaut, `serde`, `serde_with`, `serde_repr`, `futures`, `sha2`, `zeroize` ; `rusqlite` et `facet` optionnels. Features : `default = ["gopgp"]`, `rustpgp`, `multi_be`, `sql`, `facet` (`proton-crypto-account/Cargo.toml:9-36`). Ré-exporte `proton_crypto` (`src/lib.rs:19`). [V]
- **Entrées attendues** (réponses d'API désérialisables) : `LockedKey` avec `ID`, `Version`, `PrivateKey`, `Token`, `Signature`, `Activation`, `Primary`, `Active`, `Flags`, `RecoverySecret`, `RecoverySecretSignature`, `AddressForwardingID` (`src/keys/api_keys.rs:137-176`) ; `Salt { ID, KeySalt }` (`src/salts.rs:32-39`). L'exemple cite `GET /core/v4/keys` et `GET /core/v4/keys/salts` (`examples/proton_keys.rs:10`, `:34`). [V]
- **Dérivation** : `KeySalt::salted_key_passphrase(&srp, password)` rend un `KeySecret` (hachage bcrypt sans préfixe) ; `Salts::salt_for_key(&srp, &key_id, password)` (`src/salts.rs:104-145`). En mode deux mots de passe, on lui passe le second mot de passe ; le crate ne décide pas lequel. [S]
- **Clés utilisateur** : `UserKeys::unlock(&provider, &key_secret)` rend les clés déverrouillées et la liste des échecs (`src/keys/user_keys.rs:199-242`) ; la clé primaire est la première de la liste (`:106-110`).
- **Clés d'adresse** : `AddressKeys::unlock(&provider, user_keys, passphrase)` (`src/keys/address_keys.rs:312-367`). Avec `Token` et `Signature` : déchiffrement du jeton par les clés utilisateur, vérification de la signature détachée, puis import de la clé avec le jeton (`src/crypto/key_import.rs:20-84`). Sans jeton (clé héritée) : déverrouillage direct par le `KeySecret` (`address_keys.rs:326-335`). `primary_default()` écarte les clés v6, « currently only used in mail » (`:121-132`).
- **Génération** : `LocalUserKey::generate` et `LocalAddressKey::generate` produisent clé utilisateur, clé d'adresse, jeton et signature (`user_keys.rs:430-443`, `address_keys.rs:630-646`, `examples/generate_keys.rs:7-46`). Utile pour fabriquer des comptes de test.
- Le module `crypto` est privé (`src/lib.rs:12`) : `import_key_with_token` n'est pas appelable de l'extérieur. Le reste du crate (contacts, récupération, SKL, clés d'organisation, destinataires mail) ne concerne pas Drive. [V]

### 1.7 `proton-crypto-subtle` et `proton-device-verification`

- `proton-crypto-subtle` 0.2.1 : `AesGcmKey` (AES-256-GCM), `derive_aes_gcm_key` (HKDF-SHA256), `AesKwKey` (AES-256-KW, non encore publié) (`proton-crypto-subtle/src/lib.rs:1-9`, `CHANGELOG.md:8-12`). Aucun usage dans le format Drive actuel. Pas de HMAC.
- `proton-device-verification` 0.1.1 : résout les défis de preuve de travail émis par l'API, `DeviceChallenge::{Ecdlp, Argon2}::solve()`, 10 s au plus (`proton-device-verification/src/lib.rs:1-62`). C'est la réponse prévue au défi, pas un contournement. [V]

### 1.8 Parité des backends et backend réellement utilisé par Proton

**Écarts constatés à la lecture.** [V]

| Point | `rustpgp` | `gopgp` |
|---|---|---|
| AEAD / SEIPDv2 | clé de session v6 par `session_key_import(.., Unknown)` (`rust/pgp.rs:146`) | aucune API : aucune occurrence de `aead`, `seipd` ou `v6` dans `gopenpgp-sys/src/*.rs`, `go/*.go`, `go/*.h` ; `Unknown` devient AES-256 (`go/pgp/keys.rs:197-206`) |
| `generate_session_key()` | suit les préférences des destinataires (`proton-rpgp/src/encrypt.rs:454-480`) | toujours AES-256, marqué TODO (`go/pgp/encrypt.rs:247-251`) |
| `VerifiedData::is_verified()` | rend toujours `true` (`rust/pgp/verify.rs:31-33`) | vrai seulement s'il y a un résultat (`go/pgp/verify.rs:25-27`) |
| `pgp_message_import(.., Auto)` | traité comme armuré (`rust/pgp.rs:228-233`) | détection réelle (`go/pgp/encrypt.rs:343-349`) |
| `sign_stream`, anciennes `encrypt_stream*` | tampon mémoire | flux |
| user-id avec e-mail vide | `"nom <>"` en 0.10.0 (`proton-rpgp/src/key/generation.rs:34-38`), `"nom"` depuis 0.11.0 (`$REG/proton-rpgp-0.11.1/src/key/generation.rs:42-50`) | `"nom"` [S] |

**Ce que Proton utilise.** [V]

- Monorepo des clients (Mail, Calendar), 2026-06-24 : les dépendances d'espace de travail activent `features = ["facet", "rustpgp"]` avec le commentaire « Use experimental version based on rprp instead of gopenpgp-sys » (`refs/proton-clients/Cargo.toml:308-324`). Mais les constructions livrées forcent Go : `RUSTFLAGS="--cfg forcego"` (`project/mail/rust/rust-build/build_android.sh:79`, `build_ios_framework_uniffi.sh:212`, `:216`), et l'application panique sur Android et iOS sans ce drapeau : « Must use forcego for shipping as the rust crypto is not approved for production yet » (`project/mail/rust/mail/mail-uniffi/src/mail/session.rs:121-122`, `:1446-1450`).
- SDK Drive C#, 2026-11-19 : deux versions de `Proton.Cryptography`, `GoCryptoVersion` 0.32.1 et `RustCryptoVersion` 0.40.1, avec « Default to Go crypto backend » (`refs/sdk/config/cs/Packages.props:4-9`) ; le backend Go reste « until it is removed » (`refs/sdk/config/cs/Build.props:30-31`).
- `refs/dotnet-crypto` (branche principale, 2026-10-22) : enveloppe .NET de `proton-rpgp` 0.9 et `proton-srp` 0.8 pris au registre Proton, sans passer par `proton-crypto` (`README.md:5`, `src/rust/proton-crypto-ffi/Cargo.toml:15-16`). Elle choisit `HAZARD_AEAD_PROFILE` ou `DEFAULT_PROFILE` selon le profil demandé (`src/pgp.rs:26`, `:44-54`).

Lecture d'ensemble : Proton migre de GopenPGP vers `proton-rpgp` ; Go restait le défaut livré dans ces instantanés, Rust est la destination annoncée. L'état exact des applications publiées aujourd'hui n'est pas visible. [S]

## 2. Comment en dépendre

### 2.1 crates.io : republication par un tiers, à écarter

`cargo search proton-crypto` et `cargo info` trouvent les sept crates, mais : [V]

- Propriétaire unique des crates `proton-crypto`, `proton-rpgp`, `proton-srp`, `proton-crypto-account`, `gopenpgp-sys` : le compte utilisateur `tirbofish`, pas une équipe Proton (API `crates.io/api/v1/crates/<nom>/owners`). Son profil GitHub public affiche l'organisation `eggyengine` et mentionne un dépôt `proton-sdk-rs`.
- Peu de versions, publiées par lots : `proton-crypto` 0.12.0 (2026-04-12), 0.12.1 (2026-04-14), 0.14.1 (2026-10-08).
- Numéros de version sans rapport avec les versions officielles : `gopenpgp-sys` 0.3.5, 0.3.6 et 0.3.7 ont été publiés sur crates.io le 2026-04-12, alors que les versions officielles portant ces numéros datent du 2026-04-16, du 2026-06-05 et du 2026-07-02 (`refs/proton-crypto-rs/gopenpgp-sys/CHANGELOG.md:29`, `:35`, `:45`).
- Manifestes modifiés : le `Cargo.toml.orig` du `gopenpgp-sys` 0.3.9 de crates.io n'a que `license-file`, ajoute `description` et `repository.workspace`, et provient d'un autre dépôt git (sha1 853e98fc) ; `cargo info` affiche d'ailleurs « license: unknown » pour ces crates et « MIT » pour ceux du registre Proton.
- Le dépôt officiel publie ailleurs : toutes les dépendances internes portent `registry = "proton"` (`refs/proton-crypto-rs/Cargo.toml:66-101`).

Que le code source soit par ailleurs identique n'a pas été vérifié. Pour une bibliothèque cryptographique, ce doute suffit à l'écarter.

### 2.2 Registre cargo de Proton : canal officiel, public

`https://rust-registry.proton.me/index/config.json` répond 200 sans authentification et rend `{"dl": "https://rust-registry.proton.me/downloads/{crate}@{version}.crate"}`. `cargo info --index "sparse+https://rust-registry.proton.me/index/" proton-rpgp` rend 0.11.1, licence MIT. C'est le registre déclaré par le dépôt (`refs/proton-crypto-rs/.cargo/config.toml:1-2`), par le monorepo des clients (`refs/proton-clients/.cargo/config.toml:4-5`) et par `dotnet-crypto` (`src/rust/proton-crypto-ffi/.cargo/config.toml:7-8`). [V]

```toml
# .cargo/config.toml
[registries.proton]
index = "sparse+https://rust-registry.proton.me/index/"
```

```toml
# Cargo.toml
proton-rpgp = { version = "=0.11.1", registry = "proton" }
proton-srp  = { version = "=0.9.0",  registry = "proton" }
```

Sommes de contrôle lues dans l'index le 2026-11-28 : `proton-rpgp` 0.11.1 `09bffd7239f585c73d03951c4a9d475c31f0fcc26f1c9e6e55cbe4e2abb09f76`, `proton-srp` 0.9.0 `3f73b0d6ad83a855072ed151d080ad117bd4286de8ce5154c68a5a4e28694215`, `proton-crypto` 0.15.2 `0371e91e8c54e77556636c03c284836d2bc8dbbf4964023d27c623dd988f9b32`, `proton-crypto-account` 0.20.3 `2724def652edd230f9eeb1e609c9b30ace42156539068f08518bf23afe2654d4`. [V]

Rien ne dit que Proton destine ce registre aux tiers : le README de `muon` le qualifie d'« internal Proton registry » (`$REG/muon-7.0.0/README.md:12`). Sa disponibilité n'est pas garantie. [S]

### 2.3 Dépendance git

`git = "https://github.com/ProtonMail/proton-crypto-rs", rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`. Le miroir ne publie aucune étiquette (page `/tags` vide), donc `rev` obligatoire. Deux défauts : il retarde sur le registre (pas de 0.11.x, donc pas les correctifs du 19 et du 25 novembre), et ses manifestes citent `registry = "proton"`, ce qui impose probablement de déclarer le registre de toute façon. [S pour ce dernier point : comportement de cargo non testé]

### 2.4 MSRV, stabilité, portée de l'avertissement

- **MSRV** : non déclaré par Proton. `pgp` 0.21.1 exige Rust 1.88 (`cargo info pgp`) ; `proton-rpgp` utilise `LazyLock` et `is_none_or`. cargo 1.98.1 local convient. [V]
- **Stabilité** : `proton-crypto` a publié quinze versions en 2026, dont huit mineures, donc potentiellement cassantes en 0.x (`proton-crypto/CHANGELOG.md:10-131`, `$REG/proton-crypto-0.15.2/CHANGELOG.md:10-20`). Exemples : retrait de `rustpgp_asm` (0.13.0), changement de sens de `UnixTimestamp::zero()` (0.14.0). [V]
- **« Not intended or vetted for general usage outside Proton »** : pas de support, pas de promesse de stabilité, pas de contributions acceptées, signalement de vulnérabilités par courriel (`SECURITY.md:5-9`). La licence MIT autorise l'usage. Les réglages permissifs du profil servent la compatibilité avec le parc de clés Proton ; c'est ce qu'il nous faut. [S pour l'interprétation]

## 3. Couverture des besoins de Drive

Besoins tirés de `refs/sdk/client/js/src/crypto/interface.ts:40-220`, `openPGPCrypto.ts` et `driveCrypto.ts`. Colonne « générique » : API de `proton-crypto` ; elle vaut pour les deux backends sauf mention.

| Opération du SDK JS | API `proton-crypto` | Rust | Go |
|---|---|---|---|
| `generatePassphrase` : 32 octets aléatoires en base64 (`openPGPCrypto.ts:14-19`) | `generate_secure_random_bytes::<32>()` (`lib.rs:276-281`) + base64 | oui | oui |
| `generateKey` : ECC `ed25519Legacy`, export verrouillé armuré (`openPGPCrypto.ts:54-71`) | `new_key_generator()…generate()` puis `private_key_export(&k, passphrase, Armor)` | oui | oui |
| … avec `aeadProtect` (`enableAead: true` pour les fichiers, `internal/upload/cryptoService.ts:47-49`) | aucun réglage dans le trait | seulement via `proton_rpgp::KeyGenerator::new(HAZARD_AEAD_PROFILE.clone())` | non |
| `generateSessionKey` sans AEAD | `new_encryptor().with_encryption_keys(..).generate_session_key()` | oui | oui (AES-256 fixe) |
| `generateSessionKey` avec AEAD (clé de contenu, `driveCrypto.ts:128-130`) | 32 octets aléatoires puis `session_key_import(.., SessionKeyAlgorithm::Unknown)` | oui | non |
| `encryptSessionKey` (paquet de clé de contenu, invitations) | `.with_encryption_key(k).encrypt_session_key(&sk)` | oui, PKESK v6 pour une clé v6 (`proton-rpgp/src/encrypt.rs:931-938`) | v3 seulement |
| `encryptSessionKeyWithPassword` | `.with_passphrase(p).encrypt_session_key(&sk)` | oui | oui |
| `encryptArmored` (dont `encryptSignature`, `driveCrypto.ts:395-412`) | `.with_encryption_key(k).with_session_key_ref(&sk).encrypt_raw(data, Armor)` | oui | oui |
| `encryptAndSign` binaire (vignettes) | `.with_session_key_ref(&sk).with_signing_key(&k).encrypt_raw(data, Bytes)` | oui | sans AEAD |
| `encryptAndSignArmored` (nom, clé de hachage, attributs étendus compressés) | `.with_encryption_key().with_signing_key()[.with_compression()].encrypt_raw(data, Armor)` | oui | oui |
| `encryptAndSignDetached` (blocs, `driveCrypto.ts:768-794`) | `.with_session_key_ref(&sk).with_signing_key(&k).encrypt_to_writer(src, Bytes, SigningMode::Detached(Plaintext), WritingMode::All, dst)` | oui | sans AEAD |
| `encryptAndSignDetachedArmored` (passphrase + signature, `driveCrypto.ts:156-179`) | même appel en `Armor` avec clés de chiffrement ; patron identique à `proton-crypto-account/src/crypto/key_export.rs:65-83` | oui | oui |
| `sign` avec contexte critique (`openPGPCrypto.ts:195-206`) | `new_signer().with_signing_key().with_signing_context(&ctx).sign_detached(data, Bytes)` | oui | oui |
| `signArmored` (manifeste, signature du paquet de clé de contenu) | `sign_detached(data, Armor)` | oui | oui |
| `verify`, `verifyArmored` | `new_verifier().with_verification_keys()[.with_verification_context()].verify_detached(data, sig, enc)` | oui | oui |
| `decryptSessionKey` | `new_decryptor().with_decryption_keys().decrypt_session_key(kp)` ; algorithme `Unknown` pour un PKESK v6 (`crypto/keys.rs:14-17`) | oui | non vérifié pour v6 |
| `decryptArmoredSessionKey` | `pgp_message_import(a, Armor)` → `as_key_packets()` → idem | oui | oui |
| `decryptKey` | `private_key_import(key, passphrase, Armor)` | oui | oui |
| `decryptAndVerify`, `decryptAndVerifyDetached` | `new_decryptor().with_session_key_ref().with_verification_keys()[.with_detached_signature_ref(sig, Plaintext, false)].decrypt(data, Bytes)` | oui | SEIPDv2 non vérifié |
| `decryptArmored`, `decryptArmoredAndVerify`, `decryptArmoredAndVerifyDetached` | `.with_decryption_keys()` ou `.with_session_key_ref()`, `.decrypt(a, Armor)` | oui | oui |
| `decryptArmoredWithPassword` | `.with_passphrase(p).decrypt(a, Armor)` | oui | oui |
| `generateLookupHash` : HMAC du nom (`driveCrypto.ts:442-447`) | **absent** | crates `hmac` + `sha2` | idem |
| hachage SHA-256 des blocs, empreinte du contenu | **absent** | crates `sha2`, `sha1` | idem |
| `SRPModule.getSrp` (`interface.ts:5-20`) | `SRPProvider::generate_client_proof` | oui | oui |
| `getSrpVerifier`, `computeKeyPassword`, `generateKeySalt` | `generate_client_verifier`, `mailbox_password`, `KeySalt::generate()` (`proton-crypto-account/src/salts.rs:81-84`) | oui | oui |

**Ce qui manque.** [V]

1. HMAC-SHA256 et SHA-256/SHA-1 nus : crates RustCrypto ordinaires.
2. Les réglages AEAD dans l'API générique : pas de clé de nœud annonçant SEIPDv2, pas de taille de bloc AEAD (256 Kio par défaut côté Rust, le SDK C# règle 128 Kio : `refs/sdk/client/cs/src/Proton.Drive.Sdk/Cryptography/PgpDefaults.cs:11`). Tout cela existe dans `proton-rpgp` en direct.
3. Aucune logique propre à Drive (partages, nœuds, manifeste) : seules deux mentions de Drive dans tout le dépôt (`proton-crypto-account/src/keys/api_keys.rs:66`, `proton-rpgp/tests/encrypt.rs:2011`).

**Pourquoi l'AEAD compte.** Les deux SDK officiels créent les nouveaux fichiers en AEAD : JS avec `enableAead: true` puis une clé de contenu suivant les préférences de la clé de nœud (`internal/upload/cryptoService.ts:47-49`, `driveCrypto.ts:128-130`) ; C# avec `PgpProfile.ProtonAead` et `PgpSessionKey.GenerateForAead()` (`refs/sdk/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewFileDraftProvider.cs:109`, `:119`). Le SDK JS nomme ce régime « v1.5 » (`driveCrypto.ts:867`). Il faut donc au minimum déchiffrer SEIPDv2 et des PKESK v6. [V]

**Variantes tolérées par le serveur, donc non contraignantes.** [V]

- User-id des clés de nœud : `Drive key` (JS, `openPGPCrypto.ts:56`), `Drive key <no-reply@proton.me>` (C#, `Cryptography/CryptoGenerator.cs:25`), `Drive key <noreply@protonmail.com>` (rclone, `refs/Proton-API-Bridge/crypto.go:29`).
- Signature de bloc chiffrée : JS réutilise la clé de session du contenu (`driveCrypto.ts:788`), C# chiffre vers la clé du fichier avec une clé de session fraîche (`Nodes/Upload/ContentEncryptionOperations.cs:168-170`).

**Pièges relevés.**

- Dater les clés générées à l'heure serveur moins 60 s. Le portage tiers `proton-sdk-rs` rapporte un rejet 422 code 200501 pour une clé datée 2,85 s dans le futur (`refs/proton-sdk-rs/UPSTREAM_SYNC.md:50`). [S : observation d'un tiers]
- Alimenter l'heure crypto par l'en-tête `Date` des réponses, comme le SDK C# (`refs/sdk/client/cs/src/Proton.Sdk/Cryptography/CryptographyTimeProvisionHandler.cs:13-16`) et le client Mail (`refs/proton-clients/project/mail/rust/api/mail-api-session/src/crypto_clock.rs:9-71`). [V]
- `private_key_import` refuse une clé non verrouillée depuis `proton-rpgp` 0.4.0 (`proton-rpgp/CHANGELOG.md:80`). [V]
- Ne jamais se fier à `is_verified()` ; lire `verification_result()`. [V]
- `as_key_packets()` rend le message entier si le découpage échoue (`proton-rpgp/src/encrypt/message.rs:130-132`). [V]

## 4. `refs/proton-clients`

- **Nature** : miroir « sanitized » du monorepo GitLab des clients Proton (Mail, Calendar, SDK partagés), publié sur `github.com/ProtonMail/clients` (`refs/proton-clients/README.md:3-6`, `:264-267`). Le `Cargo.toml` racine liste environ 160 membres, mais seuls `project/contact`, `project/core` (9 crates sur une trentaine) et `project/mail` sont présents. Il ne se construit pas tel quel : membres absents, et crates.io remplacé par un proxy Nexus interne (`.cargo/config.toml:7-12`). Édition 2024, Rust 1.93 (`Cargo.toml:169-171`). [V]
- **Licences** : GPL v3 à la racine (`license/LICENSE:1-2`), « version 3 … or any later version » dans l'en-tête type (`license/license-header.txt:5-8`) ; AGPL v3 pour `project/mail/rust` (`project/mail/rust/LICENSE:1-2`), avec `license = "AGPL-3.0-only"` dans les crates (`project/mail/rust/account/account-api/Cargo.toml:7`). [V]
- **Client HTTP `muon`** : le code n'est pas dans le miroir. Il est consommé depuis le registre Proton (`muon` 2.4.1, `Cargo.toml:246-249`), plus un dérivé de la v1 copié sur place, `project/mail/rust/forks/muon` (`mail-muon` 1.7.1, `Cargo.toml:845-848`, `:938-939`). `muon` est téléchargeable au registre public jusqu'à 7.0.0, datée du 2026-11-27 (`$REG/muon-7.0.0/CHANGELOG.md:11`). Il fait la session, le login SRP, le 2FA TOTP, le rafraîchissement des jetons, les reprises sur 429 et 5xx, et rien de métier : « Only session logic, no product logic at all » (`$REG/muon-7.0.0/README.md:8`, `:199-214`, `examples/auth-login.rs:77-103`). **Son manifeste n'a ni `license` ni `license-file` et le paquet ne contient pas de fichier LICENSE** (`$REG/muon-7.0.0/Cargo.toml:12-28`). Trois versions majeures en novembre 2026 (6.0.0 le 10, 7.0.0 le 27 ; `CHANGELOG.md:11`, `:100`). Il valide le nom d'application contre une liste de plateformes, à élargir par la feature `other-platform` (`src/app.rs:463-486`). [V]
- **Flux de login, session, clés** : automate de login `project/mail/rust/account/account-api/src/login/` (états `want_login`, `want_tfa`, `want_mbp`, `complete`), session et horloge crypto `project/mail/rust/api/mail-api-session/src/`, requêtes cœur `project/mail/rust/core/core-api/src/`, clés `project/core/rust/core-key/src/`. Tous sous AGPL, couplés au monorepo, absents de crates.io ; `mail-core-api`, `mail-account-api` et `mail-muon` répondent 404 au registre public. [V]
- **Dépendance à proton-crypto-rs** : `proton-crypto` 0.13.0 et `proton-crypto-account` 0.19.0 avec `rustpgp`, Go forcé à la livraison (§1.8). `Cargo.lock` : `proton-rpgp` 0.4.0, `gopenpgp-sys` 0.3.6, `proton-srp` 0.8.2, `pgp` 0.19.0 (`Cargo.lock:4888-4891`, `:9228-9231`, `:9829-9832`, `:9922-9925`, `:9941-9944`). [V]

**Réponse nette** : aucune bibliothèque Rust officielle n'est à la fois publiée, sous licence utilisable et réutilisable pour l'authentification et l'accès à l'API. `muon` est une excellente lecture de référence ; en dépendre poserait un problème de droit (absence de licence) et de stabilité. Le code AGPL ne peut être repris que dans un projet lui-même compatible AGPL.

## 5. Alternatives

| Option | Version, licence | Intérêt | Risques par rapport à proton-crypto-rs |
|---|---|---|---|
| `pgp` (rPGP) en direct | 0.21.1, MIT OR Apache-2.0, Rust 1.88 | c'est la base de `proton-rpgp` ; pas d'intermédiaire | il faut réécrire le profil Proton : sélection des clés, notation de contexte, tolérances d'horloge, clés reformatées, signature détachée chiffrée. C'est ce que `proton-rpgp` fait déjà sous MIT, avec 278 tests |
| `sequoia-openpgp` | 2.5.0, LGPL-2.0-or-later, Rust 1.85 | implémentation mûre, RFC 9580, bon streaming | backend par défaut Nettle (bibliothèque C système) ; backend `crypto-rust` disponible, les features `allow-experimental-crypto` et `allow-variable-time-crypto` existent et seraient requises [S] ; politique stricte à assouplir pour les vieilles clés ; aucune convention Proton ; obligations LGPL en liaison statique ; non utilisé par Proton |
| `proton-sdk` + `proton-drive-rs` (tiers) | 0.12.6 sur crates.io, 0.12.7 dans le dépôt, MIT, Rust 1.96 | portage Rust du SDK Drive : SRP, TOTP, session, clés, nœuds, événements, envoi et réception, AEAD | voir ci-dessous |

**`proton-sdk` en détail** (`refs/proton-sdk-rs`). Auteur et propriétaire unique : Nils Pukropp, compte `narrrl` (`Cargo.toml:9-12`, API crates.io). Se décrit comme « unofficial, third-party », portage pur Rust du SDK C# (`README.md:11-17`, `LICENSE:3-10`). Deux crates : `proton-sdk` (compte, session, HTTP, crypto) et `proton-drive-rs` (client Drive et Photos), environ 31 700 lignes. Périmètre : authentification et Drive, pas Mail (`README.md:258-318`). Activité : 50 versions entre le 2026-06-28 et le 2026-11-22, suivi documenté du SDK amont (`UPSTREAM_SYNC.md:10-11`). [V]

Le README affirme qu'il fait tourner `narrrl/proton-drive-linux`, « native client and daemon for mounting (via FUSE) and syncing Proton Drive on Linux » (`README.md:24`). Ce dépôt existe (page GitHub 200) et son README annonce fichiers à la demande, dossiers synchronisés, application GTK4, CLI et paquet AUR. **Ces affirmations n'ont pas été vérifiées.** Elles recoupent directement notre projet. [S]

Risques : mainteneur unique ; 50 versions en cinq mois, avec des ruptures d'API consignées (`UPSTREAM_SYNC.md:36`) ; **n'utilise pas proton-crypto-rs** mais `pgp` 0.21 en direct (`Cargo.toml:48`), donc réimplémente le profil Proton ; SRP maison sur `num-bigint`, à temps variable (`crates/proton-sdk/src/crypto/srp.rs:16`), sans test complet de premier sûr (`:170-175`) ; tests de bout en bout contre un compte réel, non reproductibles par nous (`README.md:414-428`). La signature du modulus est vérifiée (`srp.rs:91-105`). Usage raisonnable : lecture de référence en Rust et oracle de tests croisés, pas fondation.

Un autre crate tiers, `proton-core` 0.2.0 (MIT, `filippofinke/protonmail-rs`), ne couvre que Mail.

## 6. Vecteurs de test et fixtures

Tout ce qui suit est sous licence MIT (`refs/proton-crypto-rs/LICENSE`, `refs/dotnet-crypto/LICENSE.txt`, `refs/gopenpgp/LICENSE`, `refs/go-srp/LICENSE.txt`, `refs/sdk/LICENSE.md`).

**OpenPGP**

- `refs/proton-crypto-rs/proton-rpgp/test-data/keys/` : 51 clés (v4 et v6, verrouillées ou non, RSA, NIST, clés expirées, révoquées, malformées), dont `locked_private_key_v4.asc`, `private_key_v4.asc`, `public_key_v4.asc`, `locked_private_key_v4_aead.asc`, `locked_private_key_v4_seipdv2.asc`.
- `…/test-data/messages/` : 21 messages, dont `encrypted_message_v4.asc`, `encrypted_message_v4_multi_key_packets.asc`, `encrypted_message_v6.asc`, `encrypted_message_v6_detached_signature.asc`.
- `…/test-data/signatures/` : 13 signatures, dont `signature_v4.asc`, `signature_v4_unsigned_context.asc`, `signature_multiple.asc`. Les fichiers sont à comparer octet pour octet (`test-data/.gitattributes`).
- `refs/dotnet-crypto/tests/data/pgp/` : jeu le plus proche de Drive. `key_packet_v4.b64`, `key_packet_v6.b64`, `data_packet.b64`, `long_data_packet.b64`, `session_key_token.b64`, `encrypted_signature.asc`, `encrypted_aead_message_unsigned.asc`, `encrypted_message_signed_with_context.asc`, `locked_private_key_v4.asc` avec `passphrase.txt`.
- `refs/proton-crypto-rs/proton-crypto/tests/common.rs` : clés, clé de session, messages et signatures en constantes.
- `refs/gopenpgp/crypto/testdata/` : `keyring_userKey`, `keyring_privateKey`, `keyring_token`, et `signature/critical_context_detached_sig`, `non_critical_context_detached_sig`, `no_context_detached_sig`.

**Clés de compte**

- `refs/proton-crypto-rs/proton-crypto-account/tests/keys.rs:15-78` : clé d'adresse avec `Token` et `Signature`, clé utilisateur verrouillée, sel `6bIzN4A8bOwmsiEuCPj74g==`, mot de passe `password`. Les armures portent `Version: ProtonMail`, donc viennent d'un client officiel. [S pour l'origine]
- `…/tests/common.rs:5-45` : `TEST_USER_KEY`, `TEST_KEY_PASSWORD`.
- `…/examples/proton_keys.rs:12-36` : même clé utilisateur, identifiant et sel.

**SRP et mots de passe**

- `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs:38-105` : mot de passe, sel, hachage attendu pour `mailbox_password_hash` et `srp_password_hash` (versions 0 à 4). Directement rejouables.
- `…/proton-srp/tests/srp.rs:10` et `examples/srp_round_trip.rs:9` : modulus réellement signé par Proton, vérifiable avec la clé embarquée. Combiné à `ServerInteraction`, il permet un faux serveur SRP fidèle sans désactiver la vérification de signature.
- `…/proton-srp/src/tests/srp.rs:32-192` : 11 instances issues de l'implémentation Python et 2 de Go, avec secret client, éphémère et preuves attendus. Le secret client imposé passe par un champ `#[cfg(test)]` (`src/srp/core.rs:90-92`) : ces vecteurs ne sont pas rejouables par l'API publique.
- `refs/dotnet-crypto/tests/data/srp/` : `signed_modulus.asc`, `verifier.b64`, `client_proof.b64`, `server_proof.b64`, `server_secret.b64`, etc.
- `refs/go-srp/srp_test.go`, `hash_test.go`.

## 7. Recommandation

### 7.1 Bibliothèque et backend

**Dépendre de `proton-rpgp` et de `proton-srp`, pris au registre cargo de Proton, sans backend Go.** Raisons, par ordre de poids :

1. C'est exactement le socle de la couche crypto du SDK Drive officiel en C# (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml:15-16`). Quand le SDK changera de modèle cryptographique, ce socle devra le porter.
2. C'est le seul chemin qui reproduit le format actuel des clients officiels : clés de nœud annonçant SEIPDv2, clé de contenu v6, blocs en AES-256-GCM (§3). Le backend Go de `proton-crypto` ne le permet pas.
3. Pas de chaîne Go, absente de cette machine, ni d'exécutif Go embarqué dans un démon.
4. Types concrets (`PrivateKey`, `PublicKey`, `SessionKey`) : pas de généricité `P: PGPProviderSync` à propager dans tout le client.
5. Licence MIT, deux crates Proton au lieu de quatre.

Ce que ce choix abandonne par rapport à `proton-crypto` + `proton-crypto-account` avec `rustpgp` :

- l'échappatoire `--cfg forcego`, de peu de valeur ici puisque Go ne sait pas faire l'AEAD par cette API ;
- le déverrouillage tout fait des clés de compte, soit une centaine de lignes à écrire sur le modèle de `proton-crypto-account/src/crypto/key_import.rs:20-84` et `src/keys/address_keys.rs:312-367` ;
- l'horloge globale et les 60 s de tolérance, à appliquer nous-mêmes (`proton-crypto/src/crypto/mod.rs:38-46`).

`proton-crypto-account` reste utile en dépendance de test, pour fabriquer des comptes factices et comparer notre déverrouillage au sien.

La variante « tout par `proton-crypto` générique » se défend si l'on préfère réutiliser le maximum de code Proton éprouvé ; il faut alors accepter la généricité et un appel direct à `proton-rpgp` pour générer les clés de nœud AEAD.

### 7.2 Structurer la dépendance pour limiter le risque

1. **Un seul module crypto**, seul à importer `proton_rpgp` et `proton_srp`, exposant les opérations de niveau Drive listées en §3 (déverrouiller une clé de nœud, chiffrer un bloc, signer un manifeste, etc.) avec nos propres types. Le changement de modèle se fera dans ce module. Le SDK JS isole de la même façon la bascule : « The service owns the logic to switch between old and new crypto model » (`refs/sdk/client/js/src/internal/nodes/cryptoService.ts:65`).
2. **Versions exactes** (`=0.11.1`, `=0.9.0`), `Cargo.lock` versionné, et **sources vendorisées** (`cargo vendor`) : la construction ne dépend plus de la disponibilité du registre Proton et chaque montée de version devient un diff relisible.
3. **Ne jamais résoudre ces crates sur crates.io.** Le nommage du registre dans chaque dépendance y suffit.
4. **Tests d'interopérabilité avant tout compte réel** : déchiffrer les fixtures de §6 produites par d'autres implémentations, aller-retour SRP contre `ServerInteraction` avec le modulus signé, comptes factices générés par `proton-crypto-account`.
5. **Premier essai réel en lecture seule** (connexion, listage, téléchargement) : une erreur de déchiffrement est bruyante et ne corrompt rien. Pour le premier envoi, relire le fichier depuis le client web.
6. **Veille** : `refs/sdk` (README et changelogs, qui annoncent la migration : `refs/sdk/README.md:23-28`), `refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml` (quels crates Rust le SDK tire), CHANGELOG de `proton-rpgp` au registre. Le modèle annoncé pour fin 2026 ou début 2027 n'a pas de spécification publique ; quand il sera en service, un client limité à l'ancien modèle « will not interoperate ».

## Incertitudes

1. **Rien n'a été compilé ni exécuté.** Toutes les affirmations d'API viennent de la lecture du code. Que `proton-rpgp` 0.11.1 se construise ici (notamment avec `kem = "=0.3.0-pre.0"`) reste à constater.
2. Backend réellement livré aujourd'hui par Proton : les indices datent de juin 2026 (Mail) et de novembre 2026 (configuration du SDK C#).
3. Statut du registre `rust-registry.proton.me` pour les tiers : public de fait, sans engagement connu.
4. Identité et intentions du compte qui republie sur crates.io ; identité du code republié avec l'original (seuls deux manifestes ont été comparés).
5. Acceptation par le serveur d'envois non AEAD, et règles exactes de validation (le rejet des clés datées dans le futur n'est attesté que par un tiers).
6. Comportement de cargo pour une dépendance git dont les manifestes citent `registry = "proton"`.
7. Défauts d'OpenPGP.js (taille de bloc AEAD, suites annoncées avec `aeadProtect`), format du user-id Go avec e-mail vide, algorithme exact du HMAC des noms (SHA-256 supposé ; `@protontech/crypto/subtle/hmac.ts` n'est pas dans `refs/`).
8. Capacité du backend Go à déchiffrer du SEIPDv2 avec une clé de session brute.
9. Nouveau modèle cryptographique : contenu inconnu. Le lien avec l'API `key_wrap` en préparation dans `proton-crypto-subtle` est une pure hypothèse.
10. Statut juridique de `muon` : licence absente du paquet, peut-être définie ailleurs.
11. Affirmations des README de `proton-sdk-rs` et de `narrrl/proton-drive-linux` : non vérifiées.
12. Présence de Go sur la machine : non trouvé dans les emplacements système, `$HOME` non exploré en entier.
13. Exigences de features du backend `crypto-rust` de Sequoia.
