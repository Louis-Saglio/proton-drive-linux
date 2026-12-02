# 02 — Drive protocol: volumes, shares, nodes, keys and metadata operations

- **Subject**: specification, derived from the code of the official SDK, of everything a native client must do to bootstrap "My files", decrypt the tree, and create / rename / move / copy / trash / restore / delete nodes. Out of scope: authentication and account keys, content upload and download (blocks), events, sharing.
- **Date**: 2026-11-27
- **Commit studied**: `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` (2026-11-19). Hash verified in `refs/sdk/.git/refs/heads/main`; the date is the one provided by the requester (I could not run `git log`, which the sandbox refused; it is consistent with the `cs/v0.33.1 (2026-11-18)` entry in `refs/sdk/client/cs/CHANGELOG.md:3`).
- **Method**: static reading only. No call to the Proton API, no code executed. The test vectors cited are copied from the SDK tests, not recomputed.

## Citation conventions

| Abbreviation | Path |
|---|---|
| `JS/` | `refs/sdk/client/js/src/` |
| `CS/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `types` | `refs/sdk/client/js/src/internal/apiService/driveTypes.ts` (types generated from Proton's OpenAPI) |
| `RPGP/` | `refs/proton-crypto-rs/proton-rpgp/src/` |
| `FFI/` | `refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/` |

- **[V]** = verified in the cited code. **[S]** = assumed or deduced, to be confirmed at the first live test.
- Warning: `types` describes what the API documentation announces, not what the server actually accepts. When `types` and the SDK code diverge, I point it out and give priority to the code that both SDKs execute.

---

## 0. Executive summary

1. Bootstrap in one request: `GET drive/v2/shares/my-files` returns the volume, the root share (key + passphrase) and the complete root link. Code `2501` = no volume, in which case the SDK creates one with `POST drive/volumes`.
2. Key chain: address key → share key → root node key → key of each child. Each OpenPGP key is locked by a random passphrase (44 base64 characters) that is itself encrypted for the parent's key and signed (detached signature) by the address key.
3. The server never sees names. Uniqueness within a folder relies on `Hash` = HMAC-SHA256(parent's hash key, UTF-8 name) in lowercase hexadecimal. No Unicode normalization, no case folding.
4. Two-step reading: `GET drive/v2/volumes/{volumeID}/folders/{linkID}/children` returns only `LinkIDs` (pagination by `AnchorID`), then `POST drive/v2/volumes/{volumeID}/links` loads the metadata in batches.
5. An invalid signature never blocks reading: the node is returned with an "author" in error. Only a decryption failure degrades the node.
6. The two SDKs diverge on several points (hash key format, move endpoint, share signature verification, name of the email field). See §14.
7. The C# SDK's crypto library is a facade over the Rust crate `proton-rpgp`: a Rust port can use exactly the same profiles (§3.3).
8. The "new cryptographic model" is already visible in the generated types (`/drive/v3/...`, `*CryptoV2*` DTOs, error `2032 crypto v2 disabled`) but neither SDK calls it yet (§13).

---

## 1. General API conventions

### 1.1 Base, headers, envelope

- Base: `https://drive-api.proton.me`, paths prefixed with `drive/`. [V] `JS/config.ts:20`, `CS/ProtonDriveDefaults.cs:7-9`.
- Headers set by the JS SDK: `Accept: application/vnd.protonmail.v1+json`, `Language`, `x-pm-drive-sdk-version: js@<version>`, `Content-Type: application/json`. [V] `JS/internal/apiService/apiService.ts:175-183`. The C# SDK sets `x-pm-drive-sdk-version: dotnet@<version>`. [V] `CS/Http/SdkHttpClientFactoryDecorator.cs:29`. The session headers (`x-pm-uid`, `Authorization: Bearer`, `x-pm-appversion`) are added by the HTTP client supplied by the application, outside the SDK.
- Every JSON response carries a `Code` field. Success: `1000` (OK), `1001` (multi-status), `1002` (accepted, asynchronous processing). [V] `JS/internal/apiService/errorCodes.ts:9-21`. The JS SDK considers the request successful if the HTTP status is 2xx **and** `Code` ∈ {1000, 1001, 1002}. [V] `JS/internal/apiService/apiService.ts:200-206`.
- Error: body `{ "Code": <int>, "Error": "<message>", "Details": { ... } }`. [V] `types:3304-3311`, `JS/internal/apiService/errors.ts:29-44`. The HTTP status is most often 422, sometimes 409 or 400. [V] `refs/sdk/client/cs/src/Proton.Sdk/Api/Http/HttpResponseMessageExtensions.cs:18-50`.
- All timestamps (`CreateTime`, `ModifyTime`, `TrashTime`, `InviteTime`…) are Unix seconds. [V] `JS/internal/nodes/apiService.ts:858-860`.
- All identifiers (`VolumeID`, `ShareID`, `LinkID`, `RevisionID`, `AddressID`…) are opaque strings ("encrypted ID"). [V] `types:3326-3327`.

### 1.2 The JS SDK's retry policy (to be reproduced)

[V] `JS/internal/apiService/apiService.ts:15-82` and `276-406`.

| Situation | Behavior |
|---|---|
| Default timeout (metadata) | 30 s |
| HTTP 429 | wait for `retry-after` (10 s by default) then retry; after 50 consecutive 429 responses, refuse any request for 60 s |
| HTTP 5xx | a single retry after 1 s; after 10 consecutive 5xx errors, refuse any request for 60 s |
| Timeout | up to 3 attempts, 1 s wait |
| Network error | up to 3 attempts, 5 s wait |
| Offline | retry every 5 s, with no limit |
| Other exception | a single retry after 1 s |

### 1.3 Multi-status responses

Batch operations (`trash_multiple`, `restore_multiple`, `delete_multiple`, `move-multiple`, `remove-mine`) respond:

```json
{ "Code": 1001,
  "Responses": [
    { "LinkID": "<id>", "Response": { "Code": 1000 } },
    { "LinkID": "<id>", "Response": { "Code": 2011, "Error": "...", "Details": {} } }
  ] }
```

[V] `types:6940-6947`. An entry is in error if `Code` is absent, is not a success code, or if `Error` is present. [V] `JS/internal/nodes/apiService.ts:716-738`.

Pitfall: the JS SDK considers any requested identifier that does not appear in `Responses` as **successful** (`JS/internal/nodes/apiService.ts:730-737`), whereas the C# SDK only emits a result for the entries that are present and, for a move, reports `NodeNotFoundException` for the missing ones (`CS/Nodes/Move/NodeMoveOperation.cs:242-247`). Recommendation: treat a missing entry as an unknown state, not as a success.

### 1.4 Observed batch sizes and parallelism

| Constant | JS | C# |
|---|---|---|
| `LinkIDs` per `POST .../links` | 100 (`JS/internal/nodes/apiService.ts:32`) | 50 (`CS/Nodes/NodeProvider.cs:18`) |
| Load batch when listing children | 30 (`JS/internal/nodes/nodesAccess.ts:40`) | 50 |
| Parallel decryptions | 30 (`JS/internal/nodes/nodesAccess.ts:46`) | — |
| Volumes queried in parallel | 15 (`JS/internal/nodes/apiService.ts:29`) | — |
| Trash / restore / delete | 100 (`JS/internal/nodes/apiService.ts:921`) | 150 (`CS/Nodes/NodeOperations.cs:21`) |
| Batch move | (one by one) | 150 (`CS/Nodes/Move/NodeMoveOperation.cs:16`) |
| Trash page | (server default) | 500 (`CS/Volumes/VolumeOperations.cs:17`) |
| Hashes per `checkAvailableHashes` | 10 (`JS/internal/nodes/nodesManagement.ts:18`) | 10 (`CS/Nodes/NodeOperations.cs:289`) |

The maximums accepted by the server appear nowhere in the code. [S] 100 for `links` and 150 for mutations are safe since the official clients use them.

---

## 2. Data model

- **Volume**: storage and quota container. `State`: 1 active, 3 locked. `Type`: 1 normal, 2 photos, 3 organization. A user owns from zero to two volumes (normal and photos). [V] `types:3443-3457`, `types:3186-3191`.
- **Share**: cryptographic entry point to a subtree. `Type`: 1 `Main` (root of "My files"), 2 `Standard` (collaborative share), 3 `Device` (root of a computer), 4 `Photo`, 5 `Organization` (the JS SDK throws an exception). `State`: 1 active, 2 deleted, 3 restored, 6 locked. [V] `types:6078-6087`, `JS/internal/shares/apiService.ts:178-191`.
- **Link** (= node): `Type` 1 folder, 2 file, 3 album. `State` 0 draft, 1 active, 2 trash. [V] `types:4572-4581`. The C# enumeration adds 3 (deleted, awaiting garbage collection) and 4 (being restored), "should not appear in responses". [V] `CS/Api/Links/LinkState.cs:9-31`. A "photo" is a type 2 link in a photo context. [V] `JS/internal/apiService/transformers.ts:12-31`.
- **Revision**: `State` 0 draft, 1 active, 2 obsolete. [V] `types:5111-5115`.
- Constants announced by the API: block ≤ 5,300,000 bytes, thumbnail ≤ 69,632 bytes, extended attributes ≤ 65,535 bytes, revision draft valid for 14,400 s. [V] `types:3312-3325`.

---

## 3. Cryptographic primitives

### 3.1 The "account" dependency expected by the SDK

The SDK handles neither login nor account keys. It expects a `ProtonDriveAccount` interface: [V] `JS/interface/account.ts:3-45`.

- `getOwnPrimaryAddress()`, `getOwnAddresses()`, `getOwnAddress(emailOrAddressId)` → `{ email, addressId, primaryKeyIndex, keys: [{ id, key }] }`. `keys` contains **all** the unlocked private keys of the address; `keys[primaryKeyIndex]` is the primary key (index 0 in the web client and in the repository's `account` module). [V] `refs/WebClients/packages/drive/internal/useAccount.ts:25-43`, `refs/sdk/incubating/account/js/src/addresses.ts:95-100`.
- `getPublicKeys(email)`: for one of the user's addresses, the public keys derived from the user's own address keys; otherwise the public keys fetched through the keys API. Does not raise an error if the address is unknown (empty array). [V] `refs/sdk/incubating/account/js/src/addresses.ts:108-177`.

### 3.2 Primitives, as the two SDKs call them

| Id | Primitive | Detail | References |
|---|---|---|---|
| P1 | Passphrase | 32 random bytes encoded in standard base64 with padding (44 ASCII characters). The passphrase is **the base64 string itself**, not the 32 bytes. | [V] `JS/crypto/openPGPCrypto.ts:14-19`, `CS/Cryptography/CryptoGenerator.cs:15-21` |
| P2 | Key generation | OpenPGP v4 key: "legacy" EdDSA Ed25519 primary key (signing + certification), one "legacy" ECDH Curve25519 subkey (encryption). Identity: `Drive key` (JS), `Drive key <no-reply@proton.me>` (C#). Preferences: AES-256 then AES-128; SHA-512 then SHA-256; uncompressed then ZLIB. | [V] `JS/crypto/openPGPCrypto.ts:54-71`, `CS/Cryptography/CryptoGenerator.cs:23-26`, `CS/Nodes/NodeOperations.cs:157`, `RPGP/profile/keygen.rs:13-27` et `51-53` et `60-78`, `RPGP/profile/settings.rs:20-21`, `RPGP/key/generation.rs:334-346` |
| P3 | Key locking | Armored export of the private key, encrypted with the P1 passphrase. Rust profile: iterated and salted S2K with SHA-256 (count byte 96, i.e. 65,536 iterations), AES-256 CFB. JS: `s2kIterationCountByte = 255`. It does not matter when reading: the S2K header is in the key. | [V] `RPGP/profile/settings.rs:182-186`, `FFI/pgp/keys.rs:46-50`, `refs/sdk/config/js/patches/@protontech%2Fcrypto@2.2.0.patch:10` |
| P4 | Encrypt + sign inline | Armored OpenPGP message: one PKESK per recipient, then a SEIPD v1 packet (AES-256) containing the one-pass signature, the binary literal data and the signature. Signature hash SHA-512. The `compress` option = ZLIB. A session key can be imposed. | [V] `JS/crypto/openPGPCrypto.ts:119-142`, `RPGP/profile/settings.rs:172-175`, `RPGP/encrypt.rs:187-189`, `FFI/pgp/encrypt.rs:59-99` |
| P5 | Encrypt + detached signature | Armored message **without** an inner signature, plus an armored, unencrypted detached signature over the plaintext. | [V] `JS/crypto/openPGPCrypto.ts:170-193`, `CS/Nodes/NodeOperations.cs:166` |
| P6 | Extract the session key | Decrypt the PKESK of a message with a private key, without touching the data. | [V] `JS/crypto/openPGPCrypto.ts:276-287` |
| P7 | Decrypt + verify | With a private key or a session key; inline or detached signature. Returns the data and a verification status, without raising an error if the signature is missing or invalid. | [V] `JS/crypto/openPGPCrypto.ts:350-390` |
| P8 | Encrypt a session key | Produces only the binary PKESK packet(s). | [V] `JS/crypto/openPGPCrypto.ts:32-41` |
| P9 | Detached signature only | Over arbitrary bytes. | [V] `JS/crypto/openPGPCrypto.ts:208-218` |
| P10 | HMAC | HMAC-SHA256, output in lowercase hexadecimal. | [V] `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, `JS/crypto/driveCrypto.ts:442-447` |

JS verification statuses: `NOT_SIGNED`, `SIGNED_AND_VALID`, `SIGNED_AND_INVALID`. C#: `Ok`, `NotSigned`, `NoVerifier`, `Failed`, `BadContext`. [V] `refs/dotnet-crypto/src/dotnet/Pgp/PgpVerificationStatus.cs:3-10`.

[S] The packet details on the JS side (binary literal type, type 0x00 signature, compression algorithm) are inferred from the parameters passed (`binaryData`, `compress`): the `@protontech/crypto` library is not in `refs/`. On the C# side, they are verified down to `proton-rpgp`.

AEAD: disabled everywhere **except** for file content. The SDK explicitly passes `ignoreSEIPDv2FeatureFlag: true` for passphrases, names, hash keys and extended attributes. [V] `JS/crypto/driveCrypto.ts:30-42`. The node keys of **files** are generated with the AEAD preference (`aeadProtect: true` in JS, `PgpProfile.ProtonAead` in C#), which only changes the encryption of the blocks. [V] `JS/internal/upload/cryptoService.ts:47-49`, `CS/Nodes/Upload/NewFileDraftProvider.cs:109`.

### 3.3 Rust mapping

The SDK's C# `Proton.Cryptography` library calls, through FFI, a Rust library built on `proton_rpgp`. [V] `FFI/pgp.rs:18-24`, `refs/dotnet-crypto/src/dotnet/Pgp/PgpEncrypter.cs:508-519`. The profiles are: `PgpProfile.Proton` → `proton_rpgp::DEFAULT_PROFILE`, `PgpProfile.ProtonAead` → `proton_rpgp::HAZARD_AEAD_PROFILE`. [V] `FFI/pgp.rs:44-54`.

| Need | `proton_rpgp` API observed | Reference |
|---|---|---|
| P2 | `KeyGenerator::new(profile).with_key_type(KeyGenerationType::ECC).with_user_id("Drive key", "no-reply@proton.me").generate()` | `FFI/pgp/keys.rs:607-630`, `RPGP/key/generation.rs:56-106` |
| P3 | `PrivateKey::lock(&DEFAULT_PROFILE, passphrase)`, `LockedPrivateKey::import(..)`, `.unlock(passphrase, KeyLock::Expected)` | `FFI/pgp/keys.rs:46-60`, `RPGP/key.rs:283`, `RPGP/key.rs:535` |
| P4 / P5 | `Encryptor::new(profile).with_encryption_keys(..).with_signing_keys(..)` then, as needed, `.with_session_key(..)`, `.compress()`, `.using_detached_signature(false)`; `.encrypt(..)` or `.encrypt_raw(.., encoding)` | `FFI/pgp/encrypt.rs:59-99` et `219-242`, `RPGP/encrypt.rs:71-213` |
| P6 | `Decryptor::decrypt_session_key(key_packets)` | `RPGP/decrypt.rs:318` |
| P7 | `Decryptor::new(profile).with_decryption_key(..)` or `.with_session_key(..)`, `.with_verification_keys(..)`, `.with_external_detached_signature(..)`, `.decrypt(..)` | `RPGP/decrypt.rs:52-200` |
| P8 | `Encryptor::encrypt_session_key(&session_key)` | `RPGP/encrypt.rs:357` |
| P9 | `Signer::sign_detached(..)`, `Verifier::verify_detached(..)` | `RPGP/sign.rs:190`, `RPGP/verify.rs:179` |
| Session key | `SessionKey::generate_for_seipdv1(AES256, &DEFAULT_PROFILE)`, `SessionKey::generate_for_seipdv2(..)` | `FFI/pgp/keys.rs:476-512`, `RPGP/key.rs:669-679` |
| P10 | outside `proton-rpgp`: `hmac` + `sha2` crates | — |

---

## 4. Key hierarchy

### 4.1 Overview

```
address key(s)  (address = Share.AddressID)
  └─ decrypts Share.Passphrase ──► unlocks Share.Key                  (share key)
       └─ decrypts NodePassphrase and Name of the root node ──► NodeKey (root node key)
            ├─ decrypts the folder's NodeHashKey (HMAC key for the children's names)
            └─ decrypts NodePassphrase and Name of each child ──► child NodeKey
                 ├─ folder: NodeHashKey, XAttr
                 └─ file: ContentKeyPacket ──► content session key; revision XAttr
```

The "parent key" of a node is the key of the parent node, or the share key if the node is a root (`ParentLinkID` null). [V] `JS/internal/nodes/nodesAccess.ts:409-433`.

### 4.2 Who encrypts what, who signs what

| API field | Plaintext | Encrypted for | Signature on write (SDK) | Verification keys on read (JS) | Encoding |
|---|---|---|---|---|---|
| `Share.Key` | the share's private key | locked with the passphrase | — | — | armored private key |
| `Share.Passphrase` | P1 passphrase | primary address key | detached, by the same address key → `PassphraseSignature` | public keys of `Share.CreatorEmail` | armored message |
| `Link.NodeKey` | the node's private key | locked with the passphrase | — | — | armored private key |
| `Link.NodePassphrase` | P1 passphrase | parent key | detached, by the address key of `SignatureEmail` → `NodePassphraseSignature` | keys of `SignatureEmail`; if `SignatureEmail` is null: the parent key | armored message |
| `Link.Name` | name in UTF-8 | parent key | inline, by the address key of `NameSignatureEmail` | keys of `NameSignatureEmail`; if null: the parent key | armored message |
| `Folder.NodeHashKey` | hash key (opaque bytes) | the node's own key | inline, by the node key (recent SDKs) or by the address key (older clients, C# roots) | the node key **and** the keys of `SignatureEmail` | armored message |
| `Folder.XAttr` | JSON | node key | inline, by the address key of `SignatureEmail` | keys of `SignatureEmail`; if null: the node key | armored message, compressed |
| `File.ContentKeyPacket` | content session key | file node key | detached signature **of the session key** by the node key → `ContentKeyPacketSignature` | the node key and the keys of `SignatureEmail` | binary PKESK in base64 |
| `ActiveRevision.XAttr` | JSON | file node key | inline, by the address key of `ActiveRevision.SignatureEmail` | keys of `ActiveRevision.SignatureEmail`; if null: the node key | armored message, compressed |

References: [V] `JS/internal/shares/cryptoService.ts:42-113`; `JS/crypto/driveCrypto.ts:67-109`, `117-147`, `194-233`, `418-440`, `457-507`, `515-590`; `JS/internal/nodes/cryptoService.ts:96-117`, `180-193`, `602-604`, `657-664`.

Key point: **which address signs?** It is not the account's primary address but the member address of the context share, that is, the `AddressID` of the root share of the subtree. The JS SDK walks up the hierarchy to the root, reads its `shareId`, loads `GET drive/shares/{shareID}`, takes `AddressID`, then the primary key of that address; `SignatureEmail` and `NameSignatureEmail` are the email of that address. [V] `JS/internal/nodes/nodesAccess.ts:468-495`, `JS/internal/shares/manager.ts:176-196`. The C# SDK obtains the same share through `GET drive/volumes/{volumeID}/links/{linkID}/context` → `ContextShareID`. [V] `CS/Nodes/NodeOperations.cs:340-348`, `types:6212-6221`. If the user has changed primary address since the volume was created, the two differ.

### 4.3 Session keys reused for life

Two session keys are fixed when the node is created and **must be reused** on a rename or a move,
because the shares pointing at the link depend on them:

- the session key of the **name**;
- the session key of the **passphrase**.

[V] API descriptions `types:897-900` and `types:946-949`; `JS/internal/nodes/nodesAccess.ts:448-466`
(retrieval), `JS/internal/nodes/interface.ts:159-174` (caching of `passphrase` and
`passphraseSessionKey`).

### 4.4 Sequence S-KEY: decrypting a key (share or node)

Inputs: `armoredKey`, `armoredPassphrase`, `armoredPassphraseSignature` (may be missing), decryption
keys, verification keys. [V] `JS/crypto/driveCrypto.ts:194-233`.

1. P6: `passphraseSessionKey` = decryption of the PKESK of `armoredPassphrase` with the decryption
   keys. Failure → exception.
2. P7: decrypt `armoredPassphrase` with `passphraseSessionKey` and verify the detached signature with
   the verification keys. If the signature is absent, the status is `NOT_SIGNED` with the error
   "Signature is missing" (`JS/crypto/openPGPCrypto.ts:383-389`).
3. Decode the bytes as strict UTF-8 → `passphrase`.
4. P3 inverse: import `armoredKey`, unlocking it with `passphrase`.
5. Return `{ passphrase, key, passphraseSessionKey, verified, verificationErrors }`. The function does
   **not** throw an error on a signature problem.

The C# SDK does the same thing, in a single pass (`CS/Nodes/Cryptography/NodeCrypto.cs:209-250` and
`352-371`).

### 4.5 Anonymous nodes

A node whose `SignatureEmail` is null was created by a user who was not logged in, through a public
link with write access. Its passphrase and its name are then signed by the **parent node's key**, and
its extended attributes by its own node key. [V] `JS/internal/nodes/cryptoService.ts:100-117`,
`766-772`, `782-783`.

- Read: verification keys = `[parent key]` if the node has a parent; none otherwise. With no email and
  no verification key, the author is reported as "valid anonymous" (`ok(null)`). [V]
  `JS/internal/nodes/cryptoReporter.ts:126-145`.
- Moving or copying a node whose key author is anonymous: a new `NodePassphraseSignature` and
  `SignatureEmail` must be provided. [V] `JS/internal/nodes/nodesManagement.ts:160-170`,
  `types:4866-4875`.

An authenticated sync client never creates any, but can read them.

---

## 5. Bootstrap

### 5.1 Sequence S-BOOT: main volume, "My files" share, root node

1. `GET drive/v2/shares/my-files`. [V] `JS/internal/shares/apiService.ts:35-50`,
   `CS/Api/Shares/SharesApiClient.cs:14-19`. Response (`types:6052-6077`):

   ```json
   { "Code": 1000,
     "Volume": { "VolumeID": "...", "UsedSpace": 0 },
     "Share":  { "ShareID": "...", "CreatorEmail": "...", "AddressID": "...",
                 "Key": "<armored private key>", "Passphrase": "<armored message>",
                 "PassphraseSignature": "<armored signature>" },
     "Link":   { "Link": { ... }, "Folder": { ... }, "Sharing": { ... }, "Membership": null } }
   ```

   `Link` has the shape of a detailed folder (§6.2). The JS SDK keeps only `Link.Link.LinkID` and
   reloads the node; the C# SDK converts it directly.
2. If the API answers `Code 2501`: no active volume → sequence S-VOLCREATE. [V]
   `JS/internal/shares/manager.ts:76-80`, `CS/Nodes/NodeOperations.cs:31-42`. Note: an HTTP 404 status
   is **not** treated as `2501` by the JS SDK (`JS/internal/apiService/errors.ts:19-27`).
3. Decryption keys: all the private keys of the address `Share.AddressID`. Verification keys:
   `getPublicKeys(Share.CreatorEmail)`. [V] `JS/internal/shares/cryptoService.ts:69-81`.
4. S-KEY with `Share.Key`, `Share.Passphrase`, `Share.PassphraseSignature` → share key. A decryption
   failure is fatal; a verification failure is only reported (author in error, `verificationError`
   metric). [V] `JS/internal/shares/cryptoService.ts:86-101`. The C# SDK does not verify this
   signature at all (`CS/Shares/ShareCrypto.cs:21-26`).
5. Store `{ volumeId, shareId, rootNodeId, creatorEmail, addressId }` and the share key. [V]
   `JS/internal/shares/manager.ts:60-75`.
6. Root node: `POST drive/v2/volumes/{VolumeID}/links` with `{"LinkIDs":["<rootNodeId>"]}` (or reuse
   `Link` from step 1). The root has a null `ParentLinkID`, a null `NameHash`, and `Sharing.ShareID`
   equal to the root share: this field is what indicates which share key to use. [V]
   `JS/internal/nodes/nodesAccess.ts:82-86` and `425-429`, `CS/Nodes/NodeProvider.cs:205-259`.
7. Decrypt the root like any folder (S-NODE, §6.3) with the share key as the parent key. Its name is
   `root` when the volume was created by an SDK. [V] `JS/internal/shares/cryptoService.ts:52-53`,
   `CS/Volumes/VolumeOperations.cs:16`.

Other entry points exist but are not used by the SDKs for bootstrap: `GET drive/volumes` (list of
volumes, `types:3179-3210`), `GET drive/volumes/{volumeID}` (→ `Volume.Share.ShareID`,
`JS/internal/shares/apiService.ts:52-57`), `GET drive/shares?ShareType=1` (`types:12625-12652`),
`GET drive/shares/{shareID}` (§5.3).

### 5.2 Sequence S-VOLCREATE: creating the volume

[V] `JS/internal/shares/manager.ts:96-114`, `JS/internal/shares/cryptoService.ts:42-67`,
`JS/internal/shares/apiService.ts:86-121`, `CS/Volumes/VolumeOperations.cs:216-275`.

1. `adresse` = the account's primary address; `addressKey` = its primary key; `AddressKeyID` = the
   identifier of that key.
2. Share key: P1 → `passPartage`; P2 → key; P3 → `ShareKey`. P5: encrypt `passPartage` for
   `addressKey`, detached signature by `addressKey` → `SharePassphrase`, `SharePassphraseSignature`.
3. Root folder key: P1 → `passDossier`; P2; P3 → `FolderKey`. P5: encrypt `passDossier` for the
   **share key**, detached signature by `addressKey` → `FolderPassphrase`,
   `FolderPassphraseSignature`.
4. `FolderName` = P4 of the text `root`, encrypted for the share key, signed by `addressKey`.
5. `FolderHashKey` = P4 of the hash key, encrypted for the root folder key. Signed by the folder key
   (JS) or by `addressKey` (C#).
6. `POST drive/volumes` (`types:6842-6864`):

   ```json
   { "AddressID": "...", "AddressKeyID": "...",
     "ShareKey": "...", "SharePassphrase": "...", "SharePassphraseSignature": "...",
     "FolderName": "...", "FolderKey": "...", "FolderPassphrase": "...",
     "FolderPassphraseSignature": "...", "FolderHashKey": "..." }
   ```

   Response: `Volume.VolumeID` (obsolete alias `Volume.ID`), `Volume.Share.ShareID`,
   `Volume.Share.LinkID`. [V] `types:6808-6841`, `JS/internal/shares/apiService.ts:116-120`.

Warning: the endpoint's documentation specifies that if the user owns a **locked** volume, creation
reactivates it with a new root share instead of creating a volume. [V] `types:3194-3203`.
Recommendation for the first live test: do not create a volume automatically; on `2501`, stop and ask
for confirmation.

### 5.3 `GET drive/shares/{shareID}`

Response (`types:6155-6211`): `ShareID`, `VolumeID`, `Type`, `State`, `VolumeType`, `Creator` (email;
note that here the field is called `Creator` and not `CreatorEmail`), `Locked`, `CreateTime`,
`ModifyTime`, `LinkID` (root link), `LinkType`, `Key`, `Passphrase`, `PassphraseSignature`,
`AddressID` (null if the user is not a direct member), `Memberships[]`, `EditorsCanShare`. [V]
`JS/internal/shares/apiService.ts:155-176`.

The SDK refuses to use a share without an `AddressID` as the root share. [V]
`JS/internal/shares/apiService.ts:73-84`.

---

## 6. Reading

### 6.1 Listing a folder's children

`GET drive/v2/volumes/{volumeID}/folders/{linkID}/children` [V]
`JS/internal/nodes/apiService.ts:287-317`, `CS/Api/Folders/FoldersApiClient.cs:12-19`.

- Query parameters: `AnchorID` (optional), `FoldersOnly=1` (optional). No sorting, no page size. [V]
  `types:8728-8743`.
- Response: `{ "Code": 1000, "LinkIDs": ["..."], "AnchorID": "..." | null, "More": true | false }`.
  [V] `types:4432-4444`.
- Loop: call again with `AnchorID` as long as `More` is true and `AnchorID` is not null.
- The order is not guaranteed. [V] `JS/protonDriveClient.ts:474-483`.
- Documented errors: `2011` (no access), `2032` (share temporarily disabled). [V] `types:8761-8766`.
- [S] Nodes in the trash do not seem to be returned: neither the SDKs nor the command-line client
  filter them, and the latter refuses to list a folder that is in the trash
  (`refs/sdk/cli/src/commands/fileSystem/commandFileSystemList.ts:72-77`). To be safe, ignore any
  child whose `TrashTime` is set or whose `State` ≠ 1.

### 6.2 Loading nodes in batches

`POST drive/v2/volumes/{volumeID}/links`, body `{ "LinkIDs": ["...", "..."] }`. [V]
`JS/internal/nodes/apiService.ts:684-697`, `CS/Api/Links/LinksApiClient.cs:13-19`.

- A nonexistent node is **not** an error: it is simply absent from `Links`. A nonexistent or locked
  volume makes the request fail. [V] `JS/internal/nodes/apiService.ts:231-234`.
- Response `{ "Code": 1000, "Links": [ ... ] }`, each element being (`types:4591-4757`):

```json
{ "Link": {
    "LinkID": "...", "Type": 1, "ParentLinkID": "...", "State": 1,
    "CreateTime": 0, "ModifyTime": 0, "TrashTime": null,
    "Name": "<armored message>", "NameHash": "<hex>",
    "NodeKey": "<armored key>", "NodePassphrase": "<armored message>",
    "NodePassphraseSignature": "<armored signature>",
    "SignatureEmail": "...", "NameSignatureEmail": "...",
    "OwnedBy": { "Email": "...", "Organization": null },
    "DirectPermissions": null, "ThirdParty": false, "Sdk": false },
  "Folder": { "NodeHashKey": "<armored message>", "XAttr": "<armored message>", "IsImported": false },
  "File": null, "Album": null,
  "Sharing": { "ShareID": "...", "ShareURLID": null },
  "Membership": null }
```

For a file, `Folder` is null and `File` is:

```json
{ "MediaType": "text/plain", "TotalEncryptedSize": 0,
  "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "<armored signature>",
  "ActiveRevision": {
    "RevisionID": "...", "CreateTime": 0, "EncryptedSize": 0, "ChecksumVerified": false,
    "ManifestSignature": "<armored signature>", "XAttr": "<armored message>",
    "Thumbnails": [ { "ThumbnailID": "...", "Type": 1, "Hash": "<base64>", "EncryptedSize": 0 } ],
    "SignatureEmail": "...", "IsImported": false, "ThirdParty": false, "Sdk": false } }
```

Interpretation by the JS SDK [V] `JS/internal/nodes/apiService.ts:758-902`:

- `Type` 1 with `Folder` → folder. `Type` 2 with `File` → file; if `File.ActiveRevision` is null, it
  is a **draft**, silently ignored. `Type` 3 → album. Anything else → "Unknown node type" error,
  raised after returning the recognized nodes.
- `TrashTime` null or 0 → not in the trash (the test uses 0: `JS/internal/nodes/apiService.test.ts:74`
  and `165`).
- `Sharing` present → `isShared`; `Sharing.ShareURLID` present → shared by public link. For a root
  node, `Sharing.ShareID` is the root share.
- `ThirdParty` and `Sdk`: the server labels each node and each revision according to the client that
  created it ("1p", "3p-sdk", "3p"). [V] `types:4610-4613`, `JS/internal/telemetry.ts:27-35`. A
  third-party native client will see its nodes marked `ThirdParty: true`.
- `MediaType` is transmitted **in the clear**, as are `EncryptedSize` and `TotalEncryptedSize`. The
  real size of the file is only in the encrypted extended attributes.
- `ModifyTime` is the **server-side** modification date (rename, move…), not the file's modification
  date. [V] `JS/interface/nodes.ts:93-96`.

### 6.3 Sequence S-NODE: decrypt a node

Inputs: the loaded link and the parent key. [V] `JS/internal/nodes/cryptoService.ts:85-312`.

1. **Parent key**: if `ParentLinkID` is set, this is the key of the parent node (to be loaded recursively if it is not in the cache: one `links` call per missing ancestor, until a known key or until the root). Otherwise, it is the key of the share `Sharing.ShareID`. [V] `JS/internal/nodes/nodesAccess.ts:409-446`, `CS/Nodes/NodeProvider.cs:205-277` (with cycle detection).
2. **Verification keys**:
   - `signatureKeys` = `getPublicKeys(SignatureEmail)` if the email is set, otherwise `[]`;
   - `parentKeys` = `[parent key]` if the node has a parent, otherwise `[]`;
   - `keysForKey` = `signatureKeys` if `SignatureEmail` is set, otherwise `parentKeys`;
   - `keysForName` = `keysForKey` if `NameSignatureEmail == SignatureEmail`; otherwise `getPublicKeys(NameSignatureEmail)` if it is set; otherwise `parentKeys`.
3. **Node key**: S-KEY(`NodeKey`, `NodePassphrase`, `NodePassphraseSignature`, `[parent key]`, `keysForKey`). If decryption fails: the node is returned **without keys**, with `keyAuthor` in error ("Failed to decrypt node key: …") and the error in `errors`; the name is still decrypted. Its descendants cannot be decrypted.
4. **Name**: P7 of `Name` with the parent key, inline verification with `keysForName`. Historical tolerance: a missing signature is accepted if the node was created before 1 January 2021. Decryption failure → `name` in error, node kept. [V] `JS/internal/nodes/cryptoService.ts:347-395`.
5. **Folder**:
   - hash key: P7 of `NodeHashKey` with the node key; verification with `[node key, ...signatureKeys]`. A missing signature is tolerated before 1 August 2021. The result is an **opaque** sequence of bytes, to be used as is as the HMAC key. [V] `JS/internal/nodes/cryptoService.ts:533-571`, `JS/crypto/driveCrypto.ts:515-544`.
   - extended attributes: P7 of `Folder.XAttr` if it exists, with the node key; verification with `signatureKeys`, or `[node key]` if the node is anonymous.
   - a failure in either one is added to `errors`; the node remains usable (but without a hash key you can neither create nor rename a child).
6. **File**:
   - decode `ContentKeyPacket` (base64), extract the session key from it with the node key; if `ContentKeyPacketSignature` exists, verify that it signs **the bytes of the session key**, with `[node key, ...keysForKey]`. Fallback for nodes from before 2023 in the user's volume whose verification fails: retry with all keys of all the user's addresses. [V] `JS/internal/nodes/cryptoService.ts:647-709`, `JS/crypto/driveCrypto.ts:341-368`.
   - attributes of the active revision: P7 of `ActiveRevision.XAttr` with the node key; verification with the keys of `ActiveRevision.SignatureEmail`, otherwise `[node key]`. Without `XAttr`, nothing is verified and the claimed author is accepted. [V] `JS/internal/nodes/cryptoService.ts:573-627`.
7. **Final key author**: the first error encountered in the order key → content key → hash key → folder attributes; otherwise the key author. [V] `JS/internal/nodes/cryptoService.ts:264-283`.
8. Cache `{ passphrase, key, passphraseSessionKey, contentKeyPacket, contentKeyPacketSessionKey, hashKey }`. [V] `JS/internal/nodes/cryptoService.ts:303-310`.

If the parent key itself cannot be obtained (decryption error on an ancestor), the node is returned "degraded": name in error, authors in error, `errors` set. [V] `JS/internal/nodes/nodesAccess.ts:335-349` and `374-403`.

### 6.4 Behavior when a signature does not verify

- **Never blocking.** The node is returned with `keyAuthor`, `nameAuthor` or `contentAuthor` = error `{ claimedAuthor, error }`. Messages: "Missing signature for …", "Verification keys for … are not available", "Signature verification for … failed". [V] `JS/internal/errors.ts:17-43`, tests `JS/internal/nodes/cryptoService.test.ts:247-514`.
- The SDK sends a `verificationError` metric: these cases therefore exist in production. [V] `JS/internal/nodes/cryptoReporter.ts:60-95`.
- Exception on the JS side: if fetching the public keys fails (network), `decryptNode` fails entirely. [V] `JS/internal/nodes/cryptoService.test.ts:625-630`. The C# SDK prefers to return the node with an author in error. [V] `CS/Nodes/AuthorshipClaim.cs:23-32`.
- The C# SDK applies none of the date tolerances (2021, 2023). [V] search for "2021", "2023", "legacy" in `CS/Nodes/`: no results.

Recommendation for a sync client: log and expose the state, but do not refuse to sync a node because of an invalid signature.

---

## 7. Names

### 7.1 Encryption

- Creation: P4 of the UTF-8 bytes of the name, encrypted for the parent key (new session key), signed inline by the address key. [V] `JS/crypto/driveCrypto.ts:457-480`, `JS/internal/nodes/cryptoService.ts:776`.
- Rename and move: same operation, but **forcing the original session key**, extracted from the current name by P6 with the current parent key. [V] `JS/internal/nodes/cryptoService.ts:397-399` and `833-838`.
- Root of a volume or of a device: the name is encrypted for the **share key**. [V] `JS/internal/shares/cryptoService.ts:52-57`, `CS/Devices/DeviceCrypto.cs:81-83`.

Legacy to be aware of: the old web client encrypted the name as **text** with trailing spaces stripped (`textData`, `stripTrailingSpaces: true`), and the passphrase and the hash key as text as well. [V] `refs/WebClients/packages/shared/lib/keys/driveKeys.ts:24-37`, `98-129`. Consequences: a decryptor must accept literal packets and text-type signatures, and the decrypted name of an old node may not reproduce the stored `NameHash`.

### 7.2 `Hash`

`Hash` = lowercase hexadecimal (64 characters) of HMAC-SHA256(key = hash key of the **parent** folder, message = UTF-8 bytes of the name). [V] `JS/crypto/driveCrypto.ts:442-447`, `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, lowercase hexadecimal serialization `refs/sdk/client/cs/src/Proton.Sdk/Serialization/ForgivingBytesToHexJsonConverter.cs:43-49`.

- The HMAC key is the sequence of bytes obtained by decrypting `NodeHashKey`, **without decoding**. The JS SDK generates 32 random bytes encoded in base64 and uses the 44 ASCII bytes; the C# SDK generates 32 raw bytes. Both coexist. [V] `JS/crypto/driveCrypto.ts:418-440`, `CS/Cryptography/CryptoGenerator.cs:28-31`, `CS/Nodes/FolderOperations.cs:76` and `114`.
- Root nodes have no hash. [V] `JS/internal/nodes/interface.ts:24`.
- The field is called `Hash` on write and `NameHash` on read.

Test vectors [V] `JS/integration-tests/nodesCrypto.test.ts:37-40`, `128`, `196` (not recomputed by me):

- HMAC key = the 44 ASCII bytes of `+q1jLrJ6NiKSF/7/6eB4zgBAeUygMdTZ5rdp3WRkF+A=`
- name `new folder` → `758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a`
- name `changed name` → `3b97d84974c61c722d2b2da26ba918cf910a1c8d101b0ca5914d2841d6aad12c`

### 7.3 Validation

The two SDKs apply only two rules: non-empty name, and length ≤ 255 **UTF-16 units** (`String.length` in JS, `string.Length` in C#). [V] `JS/internal/nodes/validations.ts:5-23`, `CS/Nodes/NodeOperations.cs:22` and `356-369`.

- No check for `/`, `.` or `..` in the SDK. The documentation of the public methods still mentions rejecting the slash (`JS/protonDriveClient.ts:600`), but the code no longer does it; the changelog notes "Remove slash validation name after decryption" (`refs/sdk/client/js/CHANGELOG.md:159`). The web client, for its part, rejects `/` on input. [V] `refs/WebClients/packages/drive/modules/validation/internal/validateNodeName.ts:33-41`.
- No Unicode normalization and no case folding anywhere. [V] search for `normalize`, `NFC`, `toLowerCase` in `refs/sdk/client`: no usage on names.
- The server cannot validate anything since it only sees ciphertext and an HMAC: uniqueness is therefore exact to the byte. `a.txt` and `A.txt` coexist, as do two Unicode forms of the same name.
- On read, an invalid name is returned as a name error carrying the raw name, without making the node fail. [V] `JS/internal/nodes/nodesAccess.ts:531-543`, `CS/Nodes/NodeOperations.cs:371-401`. JS peculiarity: for files, the validation result is not applied (`JS/internal/nodes/nodesAccess.ts:547-578`).

Consequences for Linux (analysis, not in the SDK): a remote name may contain `/`, be `.` or `..`, or exceed 255 UTF-8 **bytes** while respecting 255 UTF-16 units. The sync engine must handle these cases.

### 7.4 Available name

`POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes`, body `{ "Hashes": ["<hex>", ...], "ClientUID": ["<uid>"] | null }`. Response `{ "AvailableHashes": [...], "PendingHashes": [ { "Hash", "RevisionID", "LinkID", "ClientUID" } ] }`. [V] `JS/internal/nodes/apiService.ts:628-658`, `types:4445-4469`. `PendingHashes` lists the drafts in progress.

Algorithm: try the name, then `name (1).ext` … in batches of 10, up to 1000; for a folder the index goes at the end (`name.ext (1)`). [V] `JS/internal/nodes/nodesManagement.ts:450-487`, `JS/internal/nodes/nodeName.ts:4-26`.

---

## 8. Extended attributes (`XAttr`)

JSON encrypted for the node key, signed, compressed (§4.2). Advertised maximum size: 65,535 bytes.

Folder [V] `JS/internal/nodes/extendedAttributes.ts:54-63`:

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z"}}
```

File (on the revision) [V] `JS/internal/nodes/extendedAttributes.ts:86-114`, examples
`JS/internal/nodes/extendedAttributes.test.ts:53-93`:

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,"BlockSizes":[1200,34],"Digests":{"SHA1":"<hex>"}},"Media":{"Width":100,"Height":100}}
```

- `Common.ModificationTime`: ISO 8601. JS writes `toISOString()` (UTC, milliseconds, `Z` suffix); C# writes the "O" format and keeps the time zone offset. The reader must also accept `+0000`. [V] `CS/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:36-46`, `JS/internal/nodes/extendedAttributes.test.ts:31`.
- `Common.Size`: plaintext size, in bytes. `Common.BlockSizes`: plaintext sizes of the blocks, in order. `Common.Digests.SHA1`: SHA-1 of the plaintext content, lowercase hexadecimal.
- The other top-level keys (`Location`, `Camera`, `Media`…) are additional metadata, to be preserved.
- Tolerant reading: invalid JSON → empty attributes; unexpected type → field ignored; empty `BlockSizes`, or containing a value ≤ 0 → ignored; for a revision created before 2025, `BlockSizes` is re-sorted in descending order (old bug in the Windows client). [V] `JS/internal/nodes/extendedAttributes.ts:116-220`.
- All these values are "claimed" by the client that wrote the node (`claimedSize`, `claimedModificationTime`…) and are not guaranteed.
- No endpoint allows modifying a folder's attributes after its creation in the studied scope.

---

## 9. Metadata writes

Common prerequisite, noted **S-SIGNER**: obtain the member address of the context share (§4.2) → `{ email, addressId, addressKey }`.

### 9.1 createFolder

[V] `JS/internal/nodes/nodesManagement.ts:356-388`, `JS/internal/nodes/cryptoService.ts:751-814`, `JS/internal/nodes/apiService.ts:536-574`, `CS/Nodes/FolderOperations.cs:50-151`.

1. Validate the name (§7.3).
2. Parent keys: `parentKey` and `hashKeyParent`. Without a hash key → refuse ("Creating folders in non-folders is not allowed").
3. S-SIGNER.
4. P1 → `passphrase`. P2 → `nodeKey`. P3 → `NodeKey`.
5. New non-AEAD AES-256 session key; P5: encrypt `passphrase` for `parentKey` with this session key, detached signature by `addressKey` → `NodePassphrase`, `NodePassphraseSignature`. Keep the session key.
6. `Name` = P4(UTF-8(name), for `parentKey`, signed by `addressKey`).
7. `Hash` = P10(`hashKeyParent`, UTF-8(name)).
8. Hash key of the new folder; `NodeHashKey` = P4(hash key, for `nodeKey`, signed by `nodeKey`).
9. Optional: `XAttr` = compressed P4 of the folder JSON, for `nodeKey`, signed by `addressKey`. The JS SDK only sends `XAttr` if a modification date is provided.
10. `POST drive/v2/volumes/{volumeID}/folders`:

    ```json
    { "ParentLinkID": "...", "NodeKey": "...", "NodeHashKey": "...",
      "NodePassphrase": "...", "NodePassphraseSignature": "...",
      "SignatureEmail": "<email>", "Name": "...", "Hash": "<hex>", "XAttr": "..." }
    ```

    Response `{ "Code": 1000, "Folder": { "ID": "<LinkID>" } }`. [V] `types:4405-4417`.
11. Cache the keys of the new folder.

**Divergence to be aware of**: the generated type `CreateFolderDto` names the email field `SignatureAddress` (`types:4398-4403`), but **both SDKs send `SignatureEmail`** (`JS/internal/nodes/apiService.ts:561`, test `JS/internal/nodes/apiService.test.ts:733-743`, `CS/Api/Folders/FolderCreationRequest.cs:12-13`). For **file** creation, both SDKs send `SignatureAddress` (`JS/internal/upload/apiService.ts:127`, `CS/Api/Files/FileCreationRequest.cs:22`). Follow the SDKs.

Documented errors [V] `types:8551-8558`: `2500` name already taken (with `Details.ConflictLinkID`), `2501` parent folder inactive (possibly in the trash), `2011` no write permission or folder does not exist, `200300` too many children, `200301` maximum depth, `2511` target is of photo type.

### 9.2 renameNode

[V] `JS/internal/nodes/nodesManagement.ts:47-107`, `JS/internal/nodes/cryptoService.ts:816-848`, `JS/internal/nodes/apiService.ts:350-386`.

1. Validate the new name. Refuse if the node has no hash or if the parent has no hash key (root).
2. `nameSessionKey` = P6(current `Name`, parent key).
3. S-SIGNER.
4. `Name` = P4(UTF-8(new name), imposed session key = `nameSessionKey`, for the parent key, signed by `addressKey`).
5. `Hash` = P10(parent's hash key, UTF-8(new name)).
6. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/rename`:

   ```json
   { "Name": "...", "NameSignatureEmail": "<email>", "Hash": "<hex>", "OriginalHash": "<current NameHash>" }
   ```

   Optional field `MIMEType` (files only), not sent by the JS SDK. [V] `types:4877-4905`.
7. Errors: `2500` name conflict (`types:9253-9261`); `2000` → the node has changed in the meantime (`OriginalHash` no longer matches), the SDK raises `NodeOutOfSyncError` and invalidates its cache. [V] `JS/internal/nodes/apiService.ts:378-384`.

`OriginalHash` must be the `NameHash` **returned by the server**, not a hash recomputed from the decrypted name (see the legacy note in §7.1).

The C# SDK has no dedicated rename for ordinary nodes: it uses the batch move with the same parent (§9.4).

### 9.3 moveNode (single-node endpoint, JS SDK)

[V] `JS/internal/nodes/nodesManagement.ts:137-195`, `JS/internal/nodes/cryptoService.ts:850-901`, `JS/internal/nodes/apiService.ts:388-431`.

1. Load the node, its secrets (`passphrase`, `passphraseSessionKey`, `nameSessionKey`), the keys of the new parent (`newParentKey`, `hashKeyNouveauParent`), S-SIGNER. Refuse a root or a destination without a hash key; refuse if the current name is in error.
2. `Name` = P4(name, imposed session key = `nameSessionKey`, for `newParentKey`, signed by `addressKey`).
3. `Hash` = P10(`hashKeyNouveauParent`, name).
4. `NodePassphrase` = P5(`passphrase`, imposed session key = `passphraseSessionKey`, for `newParentKey`). The detached signature produced is only sent if the node is anonymous.
5. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/move`:

   ```json
   { "ParentLinkID": "<new parent>", "NodePassphrase": "...", "Name": "...",
     "NameSignatureEmail": "<email>", "Hash": "<new hex>", "OriginalHash": "<current NameHash>",
     "ContentHash": null }
   ```

   For an anonymous node, add `NodePassphraseSignature` and `SignatureEmail`. [V] `types:4848-4876`.
6. Errors [V] `types:9195-9201`: `2500` (with `ConflictLinkID`), `2501` parent not found, `200300`, `200301`, `2511`.

The node key, the hash key, the content key and the extended attributes do not change: they depend on the node key, not on the parent.

### 9.4 Batch move and rename (C# SDK)

[V] `CS/Nodes/Move/NodeMoveOperation.cs:18-94`, `186-313`, `CS/Api/Links/LinksApiClient.cs:29-38`, `types:4758-4798`.

`PUT drive/volumes/{volumeID}/links/move-multiple`:

```json
{ "ParentLinkID": "<target parent>",
  "NameSignatureEmail": "<email>",
  "SignatureEmail": "<email, only if the batch contains anonymous nodes>",
  "Links": [
    { "LinkID": "...", "Name": "...", "NodePassphrase": "<armored message containing only the PKESK>",
      "Hash": "<target hex>", "OriginalHash": "<current hex>", "NodePassphraseSignature": "<if anonymous>" } ] }
```

- Each item carries a target name: this is therefore also the **rename** operation (same parent, different name) and the atomic move + rename.
- `NodePassphrase` contains only the key packet (P8 of `passphraseSessionKey` for the target parent's key); the existing data packet is reused by the server. [V] `CS/Nodes/Move/NodeMoveOperation.cs:286`, description `types:4762-4763`.
- Anonymous and non-anonymous nodes go in separate batches; for an anonymous one, `NodePassphraseSignature` = P9(plaintext passphrase, `addressKey`). [V] `CS/Nodes/Move/NodeMoveOperation.cs:289-294` and `371-381`.
- Multi-status response (§1.3). Per-item code mapping [V] `CS/Nodes/Move/NodeMoveOperation.cs:96-120`: `2500` name already taken, `2501` parent not found, `200300`, `200301`, `2511`, `2000` node out of sync.
- Recovery on `2000`: if `OriginalHash` had been computed locally, reload the node, check that name and parent have not changed, then retry with the server's `NameHash`. [V] `CS/Nodes/Move/NodeMoveOperation.cs:252-253` and `315-344`.
- Global errors: `2501` volume does not exist. [V] `types:9121-9126`.

### 9.5 copyNode

[V] `JS/internal/nodes/nodesManagement.ts:226-281`, `JS/internal/nodes/apiService.ts:433-474`, `types:4487-4538`.

Same cryptographic preparation as 9.3 (name optionally replaced). `POST drive/volumes/{volumeID source}/links/{linkID}/copy`:

```json
{ "TargetVolumeID": "...", "TargetParentLinkID": "...", "NodePassphrase": "...",
  "Name": "...", "NameSignatureEmail": "<email>", "Hash": "<hex>" }
```

Response `{ "Code": 1000, "LinkID": "<new link>" }`. Errors [V] `types:8889-8902`: `2501`, `2011`, `2000` (root), `200002` quota, `200300`, `200301`. The copy is single-node in the SDK ("copy a single file to a volume").

### 9.6 trashNodes, restoreNodes, deleteNodes, emptyTrash

| Operation | Request | Body | References |
|---|---|---|---|
| Move to trash | `POST drive/v2/volumes/{volumeID}/trash_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:476-488`, `CS/Api/Files/TrashApiClient.cs:21-30` |
| Restore | `PUT drive/v2/volumes/{volumeID}/trash/restore_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:494-506` |
| Delete permanently (trash items only) | `POST drive/v2/volumes/{volumeID}/trash/delete_multiple` | `{ "LinkIDs": [...] }` | [V] `JS/internal/nodes/apiService.ts:508-520`, `types:1297-1302` |
| Empty the trash | `DELETE drive/volumes/{volumeID}/trash` | — | [V] `JS/internal/nodes/apiService.ts:490-492` |
| List the trash | `GET drive/volumes/{volumeID}/trash?Page=N` | — | [V] `JS/internal/nodes/apiService.ts:320-348` |

- No cryptography. The first three respond with a multi-status; group requests by volume.
- Restore: "to original location". [V] `types:1421-1425`.
- Permanent deletion: reserved to the volume owner. [V] `types:1299-1300`.
- Empty the trash: HTTP 200 / `Code 1000` if it is done, HTTP 202 / `Code 1002` if it is queued.
  [V] `types:1379-1385`, `10153-10185`.
- List: response `{ "Trash": [ { "ShareID", "LinkIDs": [...], "ParentIDs": [...] } ] }`, split by
  share. The JS SDK stops at the first empty page; the C# SDK requests `pageSize=500` and stops when
  a page is incomplete. [V] `types:5203-5219`, `CS/Volumes/VolumeOperations.cs:59-84`. A version 2
  exists (`GET drive/v2/volumes/{volumeID}/trash` → `TrashedLinkIDs`, `types:5220-5228`) but no SDK
  uses it.
- Also existing: `POST drive/v2/volumes/{volumeID}/delete_multiple` (deletion of **drafts** without
  going through the trash, `types:732-736`) and `POST drive/v2/volumes/{volumeID}/remove-mine`
  (direct deletion of recent nodes created by oneself, designed for public links, `types:919-929`).

---

## 10. SDK UID format

[V] `JS/internal/uids.ts:1-78`, `CS/Nodes/NodeUid.cs:21-24`, `CS/Nodes/RevisionUid.cs:28-31`.

| UID | Format | API identifiers |
|---|---|---|
| Node | `{VolumeID}~{LinkID}` | exactly 2 parts |
| Revision | `{VolumeID}~{LinkID}~{RevisionID}` | 3 parts |
| Thumbnail | `{VolumeID}~{LinkID}~{ThumbnailID}` | 3 parts |
| Device | `{DeviceID}` | as is |
| Invitation | `{ShareID}~{InvitationID}` | |
| Member | `{ShareID}~{MemberID}` | |
| URL access | `{ShareID}~{ShareURLID}` | |
| Event scope (`treeEventScopeId`) | `{VolumeID}` | [V] `JS/internal/nodes/nodesAccess.ts:545` |

The separator is `~`. JS splits on every `~` and requires the exact number of parts; C# splits on
the last one. A `ShareID` is not part of a node's UID: recent endpoints are addressed by volume.

---

## 11. Devices

- A "device" represents a computer. It is a **share of type 3** in the user's main volume, with its
  own root node whose encrypted name is the computer's name. [V]
  `JS/internal/devices/cryptoService.ts:16-69`, `JS/internal/devices/apiService.ts:32-44`.
- `GET drive/devices` → `Devices[]` with `Device { DeviceID, VolumeID, SyncState, Type, LastSyncTime, CreateTime, ModifyTime }` and `Share { ShareID, LinkID, Name (obsolete) }`. Types: 1 Windows, 2 macOS, 3 **Linux**. `SyncState`: 0 disabled, 1 enabled. [V] `types:3777-3860`.
- `POST drive/devices`: `{ "Device": { "Type": 3, "SyncState": 0 }, "Share": { AddressID, AddressKeyID, Key, Passphrase, PassphraseSignature }, "Link": { Name, NodeKey, NodePassphrase, NodePassphraseSignature, NodeHashKey } }` → `Device { DeviceID, ShareID, LinkID }`. Same cryptographic construction as S-VOLCREATE, the name being that of the device. [V] `JS/internal/devices/apiService.ts:63-117`.
- `PUT drive/devices/{deviceID}`: `Device { SyncState, LastSyncTime }` (reserved for desktop clients according to the SDK comment) and `Share { Name }` (obsolete). `DELETE drive/devices/{deviceID}`. [V] `JS/internal/devices/apiService.ts:52-61` and `119-122`, `types:3881-3905`.
- Renaming a device = renaming its root node with the share key, without a hash. [V] `CS/Devices/DeviceCrypto.cs:74-93`.
- New devices are detected through the events of the "My files" volume (nodes without a parent). [V] `JS/protonDriveClient.ts:1157-1166`.

**Does the Windows client sync into "My files" or into a device?** Both, depending on the mapping type. [V] `refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Shared/MappingType.cs:3-40`:

- `CloudFiles`: the local "My files" subfolder ↔ the root folder of the default share. This is the "Dropbox-like" behavior.
- `HostDeviceFolder`: any local folder ↔ a top-level folder under the root of the host device (computer backup).
- `ForeignDevice`: the root of another device, exposed locally under "Other computers".

Conclusion: for `~/ProtonDrive` synced with "My files", no device is needed. I did not dig further
into the Windows client.

---

## 12. Useful error codes

Codes handled by the SDKs [V] `JS/internal/apiService/errorCodes.ts:17-41`, `CS/Api/DriveApiResponseCodes.cs:5-27`:

| Code | Name | Meaning |
|---|---|---|
| 1000 / 1001 / 1002 | OK / OK_MANY / OK_ASYNC | success, multi-status, accepted asynchronously |
| 2000 | INVALID_REQUIREMENTS | precondition not met; on rename or move: node out of sync (stale `OriginalHash`); also "cannot move or rename the root" |
| 2001 | INVALID_VALUE | invalid value, notably incorrect PGP message or wrong signature email |
| 2011 | NOT_ENOUGH_PERMISSIONS | insufficient permissions, or nonexistent target |
| 2026 | NOT_ENOUGH_PERMISSIONS_TO_GRANT_PERMISSIONS | share |
| 2500 | ALREADY_EXISTS | name already taken in the folder; `Details.ConflictLinkID`, and for files `ConflictRevisionID`, `ConflictDraftRevisionID`, `ConflictDraftClientUID` |
| 2501 | NOT_EXISTS | volume, share, link or parent not found or inactive; on `my-files`: no volume |
| 2511 | INCOMPATIBLE_STATE | incompatible state (photo link, active revision…) |
| 200001 | INSUFFICIENT_QUOTA | maximum number of items reached |
| 200002 | INSUFFICIENT_SPACE | storage quota exceeded |
| 200003 | MAX_FILE_SIZE_FOR_FREE_USER | also: "small file" upload limited to 128 KiB |
| 200100 / 200101 | INSUFFICIENT_VOLUME_QUOTA / INSUFFICIENT_DEVICE_QUOTA | |
| 200300 | TOO_MANY_CHILDREN | maximum folder size reached |
| 200301 | NESTING_TOO_DEEP | maximum depth reached |
| 200600 to 200602, 200800 | share and bookmark quotas | |

Other codes found in `types` or in the web client [V] `types` (operation descriptions), `refs/WebClients/packages/shared/lib/errors.ts:15-70`: `2005` (share still in use), `2028` (banned), `2032` (feature disabled, including "crypto v2 disabled" and "sharing is temporarily disabled"), `2061` (invalid identifier), `5003` (application version rejected), `9001` (human verification required), `200501` (invalid key packet; also "make sure you are using the latest version"), `200502` (invalid signature), `200700` / `200701` (Proton Docs document).

Classification by the JS SDK [V] `JS/internal/apiService/errors.ts:57-87`: `2501` → `NotFoundAPIError`; `2000` → `InvalidRequirementsAPIError`; `2001`, `2011`, `2026`, `2500` and the `200xxx` codes from the table above → `ValidationError` (user error, do not retry); everything else, including `2511` and `200501`, → `APICodeError` (server error).

Requested cases with no answer in the code: see §16.

---

## 13. Hints of the "new cryptographic model"

### 13.1 What is announced

The file `refs/sdk/README.md:23-28` announces a new model "late 2026 / early 2027"; any client that
implements only the old model will stop interoperating once the switch is made on the service side.

### 13.2 What is already in the code

**a) An intermediate "v1.5" model: AEAD for content.** [V]
- Telemetry distinguishes `cryptoModel: 'v1' | 'v1.5'` depending on whether the content session key is AEAD. `JS/crypto/driveCrypto.ts:867`, `JS/interface/telemetry.ts:142`.
- The node keys of new files advertise AEAD support; the content key is then an AES-256-GCM SEIPD v2 key in a PKESK v6. `JS/internal/upload/cryptoService.ts:47-49`, `JS/crypto/openPGPCrypto.ts:267-271`, `CS/Nodes/Upload/NewFileDraftProvider.cs:109` and `119`, `CS/Cryptography/PgpDefaults.cs:11` (128 KiB AEAD blocks).
- Feature flag `DriveCryptoEncryptBlocksWithPgpAead` on the Windows and web clients. `refs/windows-drive/sync/cs/src/Proton.Drive.Shared/Features/Feature.cs:9-10`, `refs/WebClients/packages/unleash/UnleashFeatureFlags.ts:251-252`. In the SDK at this commit, AEAD for new files is not conditioned by any flag (only `DriveSmallFileUpload` exists: `JS/interface/featureFlags.ts:9-11`, `CS/FeatureFlags.cs:5`).
- Immediate consequence: a native client **already** has to be able to read SEIPD v2 / GCM to download recent files.

**b) Comments that name "Crypto V2".** [V]
- "The service owns the logic to switch between old and new crypto model" at the top of both crypto services, with no switching logic in the code. `JS/internal/shares/cryptoService.ts:23`, `JS/internal/nodes/cryptoService.ts:65`.
- "The problem will be gone with migration to new crypto model" about missing signatures. `JS/internal/nodes/cryptoService.ts:365-367` and `553-555`.
- The V2 model will bring a signature of a **manifest hash**, verifiable before download. `JS/internal/nodes/cryptoService.ts:584-590`.

**c) `/drive/v3/` endpoints and `*CryptoV2*` DTOs in the generated types.** [V]

| Endpoint | Body | Fields |
|---|---|---|
| `POST /drive/v3/volumes/{volumeID}/folders` (`types:556-575`) | `CreateFolderCryptoV2Dto` (`types:3410-3417`) | `ParentLinkID`, `NodeKey` (base64), `Name` (base64), `NameHash` (hex), `XAttr` (base64 or null) |
| `POST /drive/v3/volumes/{volumeID}/files` (`types:1113-1129`) | `CreateFileCryptoV2Dto` (`types:5050-5066`) | `MIMEType`, `ClientUID`, `IntendedUploadSize`, `ParentLinkID`, `NodeKey`, `Name`, `NameHash` |
| `PUT /drive/v3/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` (`types:1056-1075`) | `CommitRevisionCryptoV2Dto` (`types:4984-5002`) | `ManifestHash` (hex), `SignatureEmail`, `ManifestSignature`, `Salt` (base64), `XAttr` (base64), `Photo`, `ChecksumVerified` |
| `POST /drive/v3/volumes/{volumeID}/files/small` and `.../revisions/small` (`types:1514-1530` and `1548-1564`) | `Small*UploadMetadataCryptoV2RequestDto` (`types:7121-7144` and `7171-7188`) | same, plus `ContentBlockVerificationToken` |
| `POST /drive/v3/volumes/{volumeID}/documents`, `POST /drive/v3/photos/volumes/{volumeID}/albums` | `CreateDocumentCryptoV2Dto`, `CreateFolderCryptoV2Dto` | |

- Dedicated error code: `2032: crypto v2 disabled`. `types:10542`, `types:10783`.
- **Neither SDK calls these endpoints**: searching for `drive/v3`, `CryptoV2`, `ManifestHash` outside `types` finds nothing. There is also no V2 **read** DTO (`LinkDto` remains in PGP format), and no V2 rename or move.

**d) At the library and account level.** [V]
- `proton-rpgp` can generate post-quantum v6 keys (ML-DSA-65 + Ed25519, ML-KEM-768 + X25519) and contains test fixtures `private_key_v6_pqc.asc`. `RPGP/profile/keygen.rs:55-56`, `66`, `76`, `87-90`.
- The web client offers post-quantum account keys as an option. `refs/WebClients/packages/shared/lib/constants.ts:924-940`, `refs/WebClients/packages/components/containers/keys/PostQuantumKeysOptInSection/`.
- Conversely, the SDK's Kotlin build disables ML-KEM and ML-DSA in OpenSSL ("nothing here uses"). `refs/sdk/incubating/client/kt/scripts/build-openssl.sh:44-47`. The Drive SDK therefore does not use post-quantum cryptography today.

### 13.3 My reading of it [S]

Compared with the current model, the V2 DTOs no longer have `NodePassphrase`, `NodePassphraseSignature`, `SignatureEmail` / `NameSignatureEmail` at the node level, `NodeHashKey`, or `ContentKeyPacket`. The encrypted fields move from PGP armor to base64-encoded binary. Only the manifest remains signed. This looks like the abandonment of per-node asymmetric keys and signatures in favor of symmetric keys wrapped by the parent, which fits with "improves performance, simplifies the architecture". How `NameHash` is computed without a hash key, the role of `Salt` and the exact format of `NodeKey` are unknown.

### 13.4 Implications for a native client

- Isolate all node cryptography behind an interface versioned per node; assume nothing about the format outside that layer.
- Detect and cleanly refuse what cannot be read (degraded node, no corruption or overwrite): fail closed on writes.
- Follow the SDK's changelog; the switch will break a frozen port. This is the strongest argument for staying as close as possible to the official SDK.
- Adopt now an OpenPGP library that handles RFC 9580 (SEIPD v2, v6 keys), which `proton-rpgp` does.

---

## 14. Differences between the two official SDKs

| Topic | JS SDK | C# SDK |
|---|---|---|
| Hash key | 32 random bytes in base64, 44 ASCII bytes (`JS/crypto/driveCrypto.ts:422-426`) | 32 raw bytes (`CS/Cryptography/CryptoGenerator.cs:28-31`) |
| Signature of the root hash key | node key (`JS/internal/shares/cryptoService.ts:58`) | address key (`CS/Volumes/VolumeOperations.cs:260`) |
| Identity of the generated key | `Drive key` | `Drive key <no-reply@proton.me>` |
| Signature of the share passphrase | verified, failure tolerated | not verified (`CS/Shares/ShareCrypto.cs:21-26`) |
| Historical tolerances (signatures missing before 2021, fallback before 2023) | yes | no |
| Failure to fetch public keys | makes the node decryption fail | author in error, node returned |
| Signing address | walked up to the root, then `GET drive/shares/{id}` | `GET drive/volumes/{v}/links/{l}/context` |
| Rename | `PUT .../links/{id}/rename` | `move-multiple` with the same parent |
| Move | `PUT .../links/{id}/move`, one at a time, full passphrase message | `PUT .../links/move-multiple`, batches of 150, PKESK only |
| Folder attributes at creation | only if a date is provided | always sent (`CS/Nodes/FolderOperations.cs:93-103`) |
| `links` batches | 100 | 50 |
| Entry missing from a multi-status response | counted as success | no result, or "not found" |
| Per-item success codes | 1000, 1001, 1002 | 1000 only (`refs/sdk/client/cs/src/Proton.Sdk/Api/ApiResponse.cs:12`) |
| Invalid name on a file being read | not reported | reported |

A reader must therefore accept all of these formats; a writer can follow either one.

---

## 15. Testing without a Proton account

- **HMAC**: the two vectors in §7.2.
- **Crypto round trip**: reproduce `JS/integration-tests/nodesCrypto.test.ts` (create a folder, decrypt it again, rename with the same session key, move to another parent, anonymous case). This proves internal consistency, not interoperability.
- **Format interoperability**: the test sets in `refs/proton-crypto-rs/proton-rpgp/test-data/` (locked v4 keys, compressed v4 messages, text, v6).
- **JSON matching**: the payloads in `JS/internal/nodes/apiService.test.ts:8-186` (`links` responses) and `532-829` (trash, restore, folder creation, rename) serve as fixtures for a fake server.
- **Extended attributes**: the case table in `JS/internal/nodes/extendedAttributes.test.ts`.
- **Verification decisions**: `JS/internal/nodes/cryptoService.test.ts` describes, case by case, the expected author depending on the signature status.

What can only be validated with a real account: that the messages produced by the Rust port are accepted by the server and readable by the official clients. Recommended first live test: read-only, then creation of a folder inside a test folder and a check from the web client.

---

## 16. Uncertainties

1. **`SignatureEmail` or `SignatureAddress` at folder creation**: the types say `SignatureAddress`, both SDKs send `SignatureEmail`. I recommend following the SDKs, but this needs confirmation at the first live test. **[O] Confirmed on 28 Nov (ticket 005)**: `SignatureEmail` accepted by the real server, folder re-read with all its signatures valid. Also observed: children in the trash are not listed by `children`.
2. **Server behaviors absent from the code**: code returned when trashing a node that is already in the trash; outcome of a restore when the name is taken or the parent is deleted; whether nodes in the trash appear in `children`; whether a node in the trash still reserves its hash; effect of trashing a folder on the state of its descendants; real values of the limits (children per folder, depth, batch size).
3. **Missing parent folder**: `2501` according to the descriptions, but `2011` is also documented for "does not exist" at folder creation. Handle both.
4. **OpenPGP details on the JS side**: the `@protontech/crypto` library is not in `refs/`. Literal packet type, compression algorithm and S2K parameters on the JS side are inferred; the C# / Rust side is verified.
5. **HMAC vectors**: copied from the SDK test, not recomputed.
6. **Locked volumes**: response of `my-files` when the volume is locked (after a password reset) unknown; automatic volume creation may reactivate a locked volume.
7. **Accounts with several addresses or keys**: the signing address is the share's; the case of a disabled address or a post-quantum primary key is not handled by the SDK read here.
8. **C# serialization of folder attributes without a date**: I believe `null` fields are written, without having proved it. A reader must tolerate `null`.
9. **Crypto V2**: only field names are known. Format, derivations, reading, schedule: unknown.
10. **Devices**: exact semantics of `SyncState` and any obligation, for a desktop client, to register as a device: not established. Nothing in the SDK requires it for "My files".
11. **`x-pm-drive-sdk-version` header**: a port is not the SDK; should it be omitted? The server most likely uses it for the nodes' `Sdk` flag.
12. **Commit date**: not verified with `git`.
13. **`TrashTime` at 0**: the JS tests treat 0 as "not in the trash"; the types declare `null`. Accept both.
