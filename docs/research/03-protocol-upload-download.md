# 03 — Upload / download protocol: revisions, encrypted blocks, manifest and signatures

- **Subject**: exact "HTTP requests + crypto" sequences for uploading a file, creating a revision, downloading and verifying, as implemented by the official Proton Drive SDK. Serves as a specification for a Rust port without access to a real account.
- **Date**: 2026-11-27
- **Main commit studied**: `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` (2026-11-19 according to the brief; hash re-checked in `refs/sdk/.git/packed-refs`, date not re-checked because `git log` is unavailable in this sandbox). Latest JS version in the changelog: `js/v0.23.0` (2026-10-19).
- **Other sources cross-checked** (hash read in `.git/packed-refs` or `.git/logs/HEAD`):
  - `refs/Proton-API-Bridge` (henrybear327, Go, old) = `4ab06a05…` ; `refs/henrybear327-go-proton-api` = `9ee38cb0…`
  - `refs/rclone-Proton-API-Bridge` (rclone fork, Go, gopenpgp v3, recent) = `9d772d08…` ; `refs/rclone-go-proton-api` = `4e6ddcf7…`
  - `refs/windows-drive` (official Windows client, consumer of the C# SDK) = `123f65d8…`
  - `refs/dotnet-crypto` = `fc2c1088…` and `refs/proton-crypto-rs` = `3f28b875…` (crypto layer of the C# SDK, written in Rust)
- **Method**: read-only reading of the code. Nothing was run, no call to the Proton API.

## 0. Conventions

- **[V]** = verified in the code, with `path:line`. **[S]** = assumed / deduced (never observed on a real server).
- Path prefixes:
  - `JS/` = `refs/sdk/client/js/src/`
  - `CS/` = `refs/sdk/client/cs/src/Proton.Drive.Sdk/`
  - `CLI/` = `refs/sdk/cli/src/` (official CLI built on the JS SDK)
  - `WIN/` = `refs/windows-drive/`
  - `GO1/` = `refs/Proton-API-Bridge/` ; `GO2/` = `refs/rclone-Proton-API-Bridge/` ; `GO2api/` = `refs/rclone-go-proton-api/`
  - `TYPES` = `JS/internal/apiService/driveTypes.ts` (types generated from the backend's OpenAPI: this is the only "server doc" available; its comments are quoted as such).
- Vocabulary: *link* = *node* (file or folder). Node UID = `volumeId~linkId`, revision UID = `volumeId~linkId~revisionId` [V] (`JS/internal/upload/blockVerifier.test.ts:12`, `WIN/sync/cs/src/Proton.Drive.Sdk.Sync.Client/SdkFileSystemClient.cs:96,157,210`).
- JSON encodings [V] (`TYPES:3326-3409`): `BinaryString` = standard base64; `HexBinaryString` = hexadecimal; `PGPMessage`, `PGPSignature`, `PGPPrivateKey` = ASCII-armored OpenPGP blocks.
- Base: `https://drive-api.proton.me/`; all the paths below are relative to this base [V] (`CS/ProtonDriveDefaults.cs:7-9`, `JS/interface/config.ts:3-6`).
- Headers of JSON API requests [V] (`JS/internal/apiService/apiService.ts:175-183`): `Accept: application/vnd.protonmail.v1+json`, `Content-Type: application/json`, `Language: <lang>`, `x-pm-drive-sdk-version: js@<version>`. Authentication (`x-pm-appversion`, `x-pm-uid`, `Authorization: Bearer …`) is added by the host application's HTTP client [V] (`refs/sdk/incubating/account/js/src/apiClient.ts:35,66-68,103-105`).
- Response envelope: JSON with `Code`; success = `1000`, `1001` (multi-responses), `1002` (asynchronous) [V] (`JS/internal/apiService/errorCodes.ts:9-20`).

## 1. Summary

1. A file = a *link* of type 2 carrying a node key (`NodeKey`) and a single **content session key** (`ContentKeyPacket`), plus **revisions**. A revision = a list of 4 MiB encrypted blocks indexed from 1, optional thumbnails, an encrypted `XAttr` and a `ManifestSignature`.
2. Cycle of a "normal" upload: create a draft (`POST drive/v2/volumes/{volumeID}/files` or `…/files/{linkID}/revisions`) → read the verification code (`GET …/verification`) → for each block: encrypt, sign, compute the verification token, request a URL (`POST drive/blocks`), upload as `multipart/form-data` to the storage → commit (`PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}`).
3. There is a **single-request** path for small files (< 128 KiB encrypted, thumbnails included), behind the `DriveSmallFileUpload` *feature flag*.
4. Optimistic concurrency control exists at **revision draft creation** (`CurrentRevisionID`), not at commit.
5. On download, the SDK **does not verify** block signatures (`EncSignature`, deprecated) nor the SHA-1 of the xattr; it verifies the SHA-256 of each encrypted block (JS) and the manifest signature (JS and C#). The data is written to the output **before** the manifest is verified.
6. No implementation resumes an upload after a process restart; the C# SDK can resume *in memory* after a network error.

### Table of endpoints used

| # | Method and path | Role | Ref. |
|---|---|---|---|
| E1 | `POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes` | Find a free name (not used by the upload itself) | `JS/internal/nodes/apiService.ts:628-658` |
| E2 | `POST drive/v2/volumes/{volumeID}/files` | Create a draft file + its 1st draft revision | `JS/internal/upload/apiService.ts:113-129` |
| E3 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | Create a draft revision on an existing file | `…/apiService.ts:149-156` |
| E4 | `GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification` | Block verification code | `…/apiService.ts:168-170` |
| E5 | `POST drive/blocks` | Get the upload URLs for blocks / thumbnails | `…/apiService.ts:215-240` |
| E6 | `POST {BareURL}` (storage) | Upload an encrypted block | `…/apiService.ts:301-322`, `JS/internal/apiService/apiService.ts:233-269` |
| E7 | `PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | Commit the revision | `…/upload/apiService.ts:267-277` |
| E8 | `POST drive/v2/volumes/{volumeID}/delete_multiple` | Delete a draft *link* | `…/apiService.ts:280-294` |
| E9 | `DELETE drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | Delete a draft (or obsolete) revision | `…/apiService.ts:296-299` |
| E10 | `POST drive/v2/volumes/{volumeID}/files/small` | Small file in one request | `…/apiService.ts:410-414` |
| E11 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/small` | Small revision in one request | `…/apiService.ts:475-479` |
| E12 | `POST drive/v2/volumes/{volumeID}/links` | *Link* metadata (including `ContentKeyPacket`, `ActiveRevision`) | `…/apiService.ts:326-331`, `JS/internal/nodes/apiService.ts:689-696` |
| E13 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}?PageSize=&FromBlockIndex=&NoBlockUrls=` | Revision + blocks (download) | `JS/internal/download/apiService.ts:41-44` |
| E14 | `GET {BareURL}` (storage) | Download an encrypted block | `JS/internal/apiService/apiService.ts:215-221` |
| E15 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | List revisions | `JS/internal/nodes/apiService.ts:600-610` |
| E16 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}/restore` | Restore a revision (202 response, code 1002) | `…/nodes/apiService.ts:612-618`, `TYPES:9903-9928` |
| E17 | `POST drive/volumes/{volumeID}/thumbnails` | Thumbnail download URLs | `JS/internal/download/apiService.ts:125-131` |

The C# SDK uses exactly the same paths [V] (`CS/Api/Files/FilesApiClient.cs:22,35,46,59,76,99,111,126,143`, `CS/Api/BlockVerification/BlockVerificationApiClient.cs:21`, `CS/Api/Links/LinksApiClient.cs:17,56,72`). The Go implementations use the old `/drive/shares/{shareID}/…` paths marked `@deprecated` in `TYPES` (see §14).

## 2. Who encrypts and who signs what

"User" signing key: **primary key of the address** associated with the membership of the node's root *share* (`AddressID` of the share); the email of this address is sent as `SignatureAddress` / `SignatureEmail` [V] (`JS/internal/nodes/nodesAccess.ts:468-495`, `JS/internal/shares/manager.ts:176-196`; C#: `CS/Nodes/NodeOperations.cs:340-348`, `CS/Nodes/Upload/NewFileDraftProvider.cs:43-45`). The "anonymous user" case (upload via public link, signature by node key, `null` email) exists (`JS/internal/upload/cryptoService.ts:93-115`) but is out of scope for a sync client.

| Element | Encrypted with | Signed by | Form on the wire | AEAD | Ref. |
|---|---|---|---|---|---|
| `NodeKey` | locked by the *passphrase* | — | armored private key, ECC `ed25519Legacy`, user ID `Drive key`. Key version **v4**: [V] for C# (`refs/proton-crypto-rs/proton-rpgp/src/key/generation.rs:431-441`), [S] for JS (deduced from the curve name) | the key **advertises** SEIPDv2 (`aeadProtect: true`) for files | `JS/crypto/openPGPCrypto.ts:54-71`, `JS/internal/upload/cryptoService.ts:47-49` |
| *passphrase* | — | — | 32 random bytes **encoded in base64**; the bytes of the base64 string are used as the passphrase | — | `JS/crypto/openPGPCrypto.ts:14-19`, `CS/Cryptography/CryptoGenerator.cs:9-21` |
| `NodePassphrase` | key of the **parent** node (dedicated session key) | address key, **detached** → `NodePassphraseSignature` | armored message + armored signature | no | `JS/crypto/driveCrypto.ts:83-95,156-179` |
| `Name` | key of the parent node | address key, **embedded** | armored message | no | `JS/crypto/driveCrypto.ts:457-480` |
| `Hash` (name) | — | — | `lowercase_hex(HMAC-SHA256(key = parent's hashKey, msg = UTF-8 name))` | — | `JS/crypto/driveCrypto.ts:442-447`, `CS/Nodes/Cryptography/NodeCrypto.cs:69-83`, `GO2api/link_file_types.go:27-35` |
| `ContentKeyPacket` | content session key encrypted for the **node's own key** | — | binary PKESK packet, in base64 | AEAD session key for new files (SDK) | `JS/crypto/driveCrypto.ts:117-147` |
| `ContentKeyPacketSignature` | — | **node key**, detached signature of the **raw bytes of the session key** | armored signature | — | `JS/crypto/driveCrypto.ts:131-134`, `CS/Nodes/Upload/NewFileDraftProvider.cs:143`, `TYPES:5006-5010` |
| Content block | content session key, **without** a key packet | address key, **detached** signature of the plaintext | OpenPGP binary data packet alone | follows the session key | `JS/crypto/driveCrypto.ts:768-794`, `JS/crypto/openPGPCrypto.ts:144-168` |
| `EncSignature` (block) | binary signature of the block, re-encrypted (details §4.3) | — | armored message | no | `JS/crypto/driveCrypto.ts:395-412` |
| Thumbnail | content session key, without a key packet | address key, **embedded** signature | binary | follows the session key | `JS/crypto/driveCrypto.ts:722-743` |
| `ManifestSignature` | — | address key, **detached** signature of the binary manifest | armored signature | — | `JS/crypto/driveCrypto.ts:807-817` |
| `XAttr` | node key (new session key) | address key, **embedded** | armored message, **compressed** | no | `JS/crypto/driveCrypto.ts:546-564`, `CS/Nodes/Upload/RevisionWriter.cs:243-246` |

AEAD rule [V]: the SDK enables AEAD (`enableAeadWithEncryptionKeys: true`) **only** for the content session key, blocks and thumbnails; everything else is forced to non-AEAD (`JS/crypto/driveCrypto.ts:30-42` and every call). The rclone fork documents the same constraint and the origin of the problem: auxiliary fields encrypted with AEAD make the file unreadable in the official clients (`GO2api/crypto_v3_compat.go:60-73`, `GO2/crypto_block_test.go:176-181`).

AEAD format [V]: SEIPDv2 (RFC 9580), AES-256, **GCM** mode (`refs/proton-crypto-rs/proton-rpgp/src/types.rs:547-551`, `JS/crypto/openPGPCrypto.ts:267-271`, `GO2/crypto.go:16-31`). The C# SDK sets the AEAD *chunk* size to 128 KiB (`CS/Cryptography/PgpDefaults.cs:11`). Old files have a non-AEAD session key (SEIPDv1): the block format **follows the existing session key** (`CS/Api/Files/RegularRevisionUploadBackend.cs:55`, `JS/crypto/driveCrypto.ts:867`).

## 3. Upload of a new file — full sequence ("streaming" path)

Prerequisites: private key and `hashKey` of the parent folder decrypted; address key of the share; persistent `ClientUID`.

### U0 — Local preparation (application, not SDK)

The official CLI computes the SHA-1 of the file **before** the upload and passes it as `expectedSha1`, together with `expectedSize` and `modificationTime` [V] (`CLI/commands/fileSystem/commandFileSystemUpload.ts:318-336`, `CLI/commands/fileSystem/digest.ts:4-10`). The Windows client does the same behind a *feature flag* (`WIN/sync/cs/src/Proton.Drive.Sdk.Sync.Client/FileUploading/SdkRemoteRevisionCreationProcess.cs:56`).

### U1 — Name availability: no pre-check

**[V]** Neither the JS SDK nor the C# SDK calls `checkAvailableHashes` before creating the draft. They attempt the creation and handle the `2500` error (§7.3). `checkAvailableHashes` (E1) is used only by the public `getAvailableName` API:

```jsonc
// POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes
{ "Hashes": ["<hex>", "…"], "ClientUID": ["<clientUid>"] /* ou null */ }
// 200
{ "Code": 1000, "AvailableHashes": ["<hex>"],
  "PendingHashes": [{ "Hash": "<hex>", "RevisionID": "…", "LinkID": "…", "ClientUID": "…" }] }
```

`PendingHashes` = hashes taken by **drafts**, excluding those of the supplied `ClientUID`s [V] (`TYPES:4445-4469`, comment `TYPES:667-672`). Naming algorithm [V] (`JS/internal/nodes/nodesManagement.ts:18-19,450-487`, `JS/internal/nodes/nodeName.ts:15-26`): batch 1 = original name + `name (1).ext` … `name (10).ext`, following batches of 10, as long as the index is < 1000; the first hash that comes back as available is taken.

### U2 — Key and name generation

[V] `JS/internal/upload/cryptoService.ts:35-70`, `JS/crypto/driveCrypto.ts:67-147`; C# equivalent `CS/Nodes/NodeOperations.cs:142-171`, `CS/Nodes/Upload/NewFileDraftProvider.cs:91-146`.

1. `passphrase` = base64(32 random bytes).
2. `nodeKey` = new ECC key; exported locked by `passphrase` → `NodeKey`.
3. `passphraseSessionKey` = non-AEAD session key generated for the parent's key; `NodePassphrase` = `passphrase` encrypted with this key (+ PKESK to the parent's key); `NodePassphraseSignature` = detached signature of `passphrase` by the address key.
4. `Name` = UTF-8 name encrypted for the parent's key, with an embedded signature by the address key.
5. `Hash` = hex HMAC-SHA256 of the name with the parent's `hashKey`.
6. `contentSessionKey` = session key generated for `nodeKey` (AEAD if the key advertises it); `ContentKeyPacket` = base64(PKESK of `contentSessionKey` for `nodeKey`); `ContentKeyPacketSignature` = armored detached signature, by `nodeKey`, of the raw bytes of `contentSessionKey`.

### U3 — Draft creation (E2)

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

[V] Fields: `JS/internal/upload/apiService.ts:115-128`; schema `TYPES:5003-5034`; response `TYPES:5035-5049`.

- `IntendedUploadSize` — **divergence**: the JS SDK does not want to reveal the exact size; it rounds down to 100,000 bytes and sends `null` below 200,000 bytes [V] (`JS/telemetry.ts:356-376` then `JS/internal/upload/apiService.ts:106-110`). The C# SDK sends the **exact size** [V] (`CS/Nodes/Upload/NewFileDraftProvider.cs:144`). Role according to the JS comment: early rejection on quota; the backend revalidates anyway at the block and at commit (`…/apiService.ts:101-105`).
- `MIMEType`: the JS small-file path defaults to `application/octet-stream` (`JS/internal/upload/manager.ts:177`); the Go code notes that "the API requires a MIME type" (`GO1/file_upload.go:428-432`).
- `ClientUID`: **persistent** identifier of the client. The CLI generates `<prefix>-<uuid>` stored on disk (`CLI/clientUid.ts:18-41`); the C# SDK derives a random one per instance if none is supplied (`CS/ProtonDriveClient.cs:63`).
- Documented errors, HTTP 422 [V] (`TYPES:9598-9616`): `2500` name already taken, `2501` parent not active, `2011` no write permission, `200300` folder full, `200301` max depth, `200701` document type.

The created *link* is in the draft state (`LinkState` 0 = Draft, 1 = Active, 2 = Trashed, `TYPES:3492-3496`) and does not appear in the SDK's listings (`JS/internal/nodes/apiService.ts:787-791`).

### U4 — Verification data (E4)

```jsonc
// GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification
{ "Code": 1000, "VerificationCode": "<base64, 32 octets>", "ContentKeyPacket": "<base64>" }
```

[V] `JS/internal/upload/apiService.ts:163-176`, `TYPES:5185-5194`. The client **re-decrypts** the `ContentKeyPacket` returned by the server with the node's key and uses this session key for the verification, in order to detect a stored key packet that would not match the key used locally [V] (`JS/internal/upload/blockVerifier.ts:35-42`, comment `JS/internal/upload/cryptoService.ts:210-216`). If this step fails, the draft is deleted (`JS/internal/upload/fileUploader.ts:208-215`).

### U5 — Block loop

See §4. In short, for each block with index `i ≥ 1`: read 4 MiB, update the global SHA-1, encrypt + sign, SHA-256 of the encrypted data, verify + token, request the URL (E5), upload (E6).

### U6 — Integrity checks before commit

[V] `JS/internal/upload/streamUploader.ts:632-673`:
- if `expectedSize` is known: number of blocks uploaded = `ceil(expectedSize / 4 MiB) + number of thumbnails`, and sum of the plaintext sizes = `expectedSize`, otherwise `IntegrityError`;
- if `expectedSize` is `null`: at least one block or one thumbnail must have been uploaded;
- if `expectedSha1` is supplied and differs from the computed SHA-1: `IntegrityError`;
- `ChecksumVerified = true` only if `expectedSha1` is supplied and equal.

C#: same checks (`CS/Nodes/Upload/RevisionWriter.cs:202-227`).

### U7 — Commit (E7)

See §6.

### U8 — On failure or cancellation

The JS SDK deletes the draft: the whole *link* for a new file (E8), the revision alone for a new revision (E9) [V] (`JS/internal/upload/fileUploader.ts:137-142,223-225,296-298`). Deletion errors are only logged (`JS/internal/upload/manager.ts:330-339,371-380`).

```jsonc
// POST drive/v2/volumes/{volumeID}/delete_multiple   — "Can only be done for draft links" (TYPES:733-734)
{ "LinkIDs": ["<linkId>"] }
// 200
{ "Code": 1001, "Responses": [{ "LinkID": "<linkId>", "Response": { "Code": 1000 } }] }
```

## 4. Blocks

### 4.1 Splitting

- Size: `FILE_CHUNK_SIZE = 4 * 1024 * 1024` = 4,194,304 bytes of **plaintext** [V] (`JS/internal/upload/streamUploader.ts:24`, `CS/Nodes/Upload/RevisionWriter.cs:19`, `GO1/constants.go:6`). All blocks are full except the last one (`JS/internal/upload/chunkStreamReader.ts:21-76`).
- Indices start at **1** and are consecutive [V] (`JS/internal/upload/streamUploader.ts:300-303`; schema: "must be consecutive starting at 1", `TYPES:5234-5235`).
- Empty file: **no block**, commit directly [V] (`JS/internal/upload/streamUploader.test.ts:245-274`).
- The block size of existing files is **not guaranteed**: older clients used other sizes ("4 MiB vs 4 MB") [V] (`JS/internal/download/fileDownloader.ts:73-78`). The schema declares a maximum encrypted block size `BlockMaxSizeInBytes = 5300000` (`TYPES:3314`).

### 4.2 Encryption and fingerprint

[V] `JS/internal/upload/cryptoService.ts:138-164`, `JS/crypto/driveCrypto.ts:768-794`:

1. `encryptedData`, `signature` = encryption of the plaintext with `contentSessionKey` **without a recipient key** (result: only the OpenPGP data packet, binary) + **binary detached signature** of the plaintext by the address key. No compression.
2. `hash` = SHA-256(`encryptedData`) (32 bytes).
3. `EncSignature` = see §4.3.
4. `verificationToken` = see §4.4.
5. `originalSize` (plaintext) and `encryptedSize` are kept.

C# does the same as a stream: encryption + detached signature in a separate stream + SHA-256 of the encrypted data (`CS/Nodes/Upload/ContentEncryptionOperations.cs:135-184`).

### 4.3 `EncSignature` — divergence between SDKs

The field is marked **deprecated** on the API side ("Once clients do not validate the block signature, it should also not be calculated and uploaded anymore", `TYPES:5238-5243`) but both SDKs still send it.

| Implementation | Construction | Ref. |
|---|---|---|
| JS SDK | binary signature encrypted with the **same content session key**, plus a PKESK to the node's key; non-AEAD requested | `JS/crypto/driveCrypto.ts:395-412,788` |
| C# SDK | binary signature encrypted for the node's key with a **new** session key (default profile, non-AEAD) | `CS/Nodes/Upload/ContentEncryptionOperations.cs:168-170`, `refs/dotnet-crypto/src/dotnet/Pgp/EncryptionSecrets.cs:41-42` |
| Old Go | `SignDetachedEncrypted(plaintext, nodeKR)` | `GO1/file_upload.go:350` |
| Go rclone | raw signature then `EncryptMessageNonAead(nodeKR, sig)`: PKESK v3 + SEIPDv1 | `GO2/file_upload.go:377-397` |

In all cases, the node's key is enough to decrypt. [S] The C# / rclone variant (fresh session key, non-AEAD) is the safest with respect to clients that still verify this field (Go does so on download, `GO2/crypto.go:234-265`).

### 4.4 Verification token

Purpose (SDK comment): detect *bitflips* / faulty hardware and make sure the right key encrypted the
data [V] (`JS/internal/upload/cryptoService.ts:210-216`).

JS algorithm [V] (`JS/internal/upload/cryptoService.ts:203-231`):

```
1. decrypt `encryptedData` entirely with the session key from the server's ContentKeyPacket (U4)
   - failure ⇒ IntegrityError("Part of the file appears to be corrupted")
   - the signature is NOT verified here
2. token[i] = verificationCode[i] XOR (encryptedData[i] or 0 if i ≥ len(encryptedData)),  for i in 0..len(verificationCode)
```

The token therefore has the length of the code (32 bytes) and depends only on the first 32 bytes of
the **encrypted block**. The schema confirms it: "base64(xor(verificationCode,
padWithZeros(dataPacket, 32)))" (`TYPES:5229-5232`).

C# algorithm [V] (`CS/Nodes/Upload/Verification/BlockVerifierBase.cs:8-46`,
`VerificationToken.cs:14-39`): same XOR, but the verification decrypts only a **prefix** of the
ciphertext and compares the first `min(16, size)` bytes of plaintext with the original plaintext;
failure ⇒ `SessionKeyAndDataPacketMismatchException`.

On failure [V]: the **same block is re-encrypted once** (`MAX_BLOCK_ENCRYPTION_RETRIES = 1`,
`JS/internal/upload/streamUploader.ts:76,315-354`; `MaxBlockVerificationRetries = 1`,
`CS/Api/Files/RegularRevisionUploadBackend.cs:28`). A second failure ⇒ the whole upload fails and
the draft is deleted; a `blockVerificationError` telemetry event is emitted. On the server side, a
rejected token corresponds to code `200501` "The verification token for a file block upload was
rejected as invalid" [V] (`WIN/sync/cs/src/Proton.Drive.Shared/Client/ResponseCode.cs:78-81`).

The Go implementations send **no** `Verifier` [V] (`GO2api/block_types.go:26-31`); the schema
declares it nullable (`TYPES:5236-5237`).

### 4.5 Requesting upload URLs (E5)

```jsonc
// POST drive/blocks
{
  "AddressID": "<addressId of the share>",
  "VolumeID": "<volumeId>",
  "LinkID": "<linkId>",
  "RevisionID": "<revisionId of the draft>",
  "BlockList": [
    { "Index": 1,
      "EncSignature": "-----BEGIN PGP MESSAGE-----…",
      "Verifier": { "Token": "<base64 32 bytes>" }
      /* C# adds: "Size": <encrypted size>, "Hash": "<base64 sha256>" */ }
  ],
  "ThumbnailList": [ { "Type": 1 /* C# adds Size and Hash */ } ]
}
// 200
{ "Code": 1000,
  "UploadLinks":    [ { "Index": 1, "BareURL": "https://…", "Token": "…", "URL": "…(deprecated)" } ],
  "ThumbnailLinks": [ { "ThumbnailType": 1, "BareURL": "https://…", "Token": "…" } ] }
```

[V] JS request: `JS/internal/upload/apiService.ts:225-240`; response `:242-254`; schemas
`TYPES:5233-5330`. `Size` and `Hash` are "Deprecated and unused. Calculated based on actual upload"
(`TYPES:5244-5254`): JS omits them (`…/apiService.ts:216-223`), C# sends them
(`CS/Api/Files/RegularRevisionUploadBackend.cs:75-82,125-130`). `ShareID` is deprecated in favor of
`VolumeID` (`TYPES:5276-5281`).

Batching: JS requests **all** pending already-encrypted blocks + all thumbnails in a single request
(`JS/internal/upload/streamUploader.ts:362-381`). C# makes **one request per block**
(`CS/Api/Files/RegularRevisionUploadBackend.cs:67-87,187-191`). Go: batches of 8
(`GO1/constants.go:7`).

### 4.6 Upload to storage (E6)

```
POST {BareURL}
pm-storage-token: {Token}
Content-Type: multipart/form-data; boundary=…

--boundary
Content-Disposition: form-data; name="Block"; filename="blob"
Content-Type: application/octet-stream

<bytes of the encrypted block>
--boundary--
```

[V] Three consistent implementations: `JS/internal/upload/apiService.ts:308-309` +
`JS/internal/apiService/apiService.ts:241-253`; `CS/Api/Storage/StorageApiClient.cs:20-31`;
`GO2api/block.go:35-41`. Other JS headers: `Language`, `x-pm-drive-sdk-version`. The reference
clients also send the session authentication headers to storage (the CLI goes through
`authenticatedRequest`, `CLI/api/httpClient.ts:20-29`); [S] whether they are needed is not
established. Response: JSON with `Code` in C# (`StorageApiClient.cs:34-36`); JS only looks at an
HTTP status ≥ 400 (`JS/internal/apiService/apiService.ts:257-267`).

### 4.7 URL expiry and retries

- The schema declares `UploadTokenExpirationTimeInSec = 10800` (3 h) and
  `DownloadTokenExpirationTimeInSec = 1800` (30 min) [V as a schema constant, not used by the code]
  (`TYPES:3312-3325`).
- Expired token = **HTTP 404** from storage (or API code `2501`). JS: requests a new token for that
  block alone (same `Index`, `EncSignature`, `Verifier`) and tries again, **without limit** [V]
  (`JS/internal/upload/streamUploader.ts:538-558`). C#: a single refresh, outside the retry budget
  (`CS/Api/Files/RegularRevisionUploadBackend.cs:215-232`).
- Thumbnails: no expiry handling in JS (`streamUploader.ts:466-470`).
- Other upload failures: JS retries up to `MAX_BLOCK_UPLOAD_RETRIES = 3` times (4 attempts) [V]
  (`streamUploader.ts:82,564-567`); C# 1 Polly retry with a `2^(n-2)` s delay + jitter
  (`RegularRevisionUploadBackend.cs:197-210`, `CS/Resilience/RetryPolicy.cs:8-15`).
- `TimeoutError` in JS: the concurrency of **this** upload is permanently lowered to 1 block, the
  block waits until it is the lowest index in progress, then retries, without limit [V]
  (`streamUploader.ts:531-536,578-597`).
- On top of this comes the generic JS HTTP layer (§13): 3 attempts on timeout / network error, 1
  retry on 5xx, wait for `retry-after` on 429.

## 5. Thumbnails

- **Optional** [V]: the list may be empty; the tests commit without a thumbnail
  (`JS/internal/upload/streamUploader.test.ts:245-274`). The Go clients never send any
  (`GO2/README.md:105`).
- Types [V] (`TYPES:4622-4625`): `1` = *Preview* (512 px, max 69,632 encrypted bytes), `2` =
  *HDPreview* (1920 px, max 1,052,672 encrypted bytes), `3` = *MachineLearning* (max 69,632). The
  SDK only exposes 1 and 2 (`JS/interface/thumbnail.ts:6-9`). One instance per type; non-empty
  content (`JS/internal/upload/streamUploader.ts:275-284`).
- Encryption [V]: content session key, signature **embedded** by the address key, no verification
  token, no `EncSignature` (`JS/internal/upload/cryptoService.ts:117-136`,
  `CS/Nodes/Upload/ContentEncryptionOperations.cs:97-133`).
- URL request: `{ "Type": n }` entry in `ThumbnailList` of E5. The JS comment says the API requires
  thumbnails to be requested **with the first block request** (`streamUploader.ts:466-470`); JS
  therefore encrypts thumbnails before blocks (`:202-205`). C# requests them one by one, before the
  blocks (`CS/Nodes/Upload/RevisionWriter.cs:125-127`).
- Upload: identical to a block (E6).
- Empty file + thumbnail: E5 with `BlockList: []` works in the tests (`streamUploader.test.ts:276-303`).

## 6. Revision commit (E7)

### 6.1 Manifest

[V] `JS/internal/upload/streamUploader.ts:706-714`; `CS/Nodes/Upload/RevisionWriter.cs:168,184-200`:

```
manifest = SHA256(thumbnail type 1) ‖ SHA256(thumbnail type 2) ‖ … (sorted by ascending Type)
         ‖ SHA256(block 1) ‖ SHA256(block 2) ‖ …                    (sorted by ascending Index)
```

Concatenation of the **binary** digests (32 bytes each) of the **encrypted** data. Thumbnails are
**included and come first**. Empty file without a thumbnail: manifest = empty string, signed all the
same. Go includes only the blocks (no thumbnails) (`GO1/file_upload.go:366`).

`ManifestSignature` = **detached, armored** OpenPGP signature by the address key
(`JS/crypto/driveCrypto.ts:807-817`, `CS/Nodes/Upload/RevisionWriter.cs:250`).

### 6.2 `XAttr`

Plain JSON [V] (`JS/internal/nodes/extendedAttributes.ts:86-114`; exact examples in
`extendedAttributes.test.ts:55-71,88-93`):

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,"BlockSizes":[1200,34],"Digests":{"SHA1":"<hex 40 car.>"}},"Media":{"Width":100,"Height":100}}
```

- `Size` = total **plaintext** size; `BlockSizes` = plaintext sizes per block, in index order;
  `Digests.SHA1` = hexadecimal SHA-1 of the whole plaintext; `ModificationTime` omitted if unknown
  (`:102-104`).
- Empty file: `"Size":0,"BlockSizes":[]`.
- Additional metadata (`Media`, `Camera`, `Location`…) is merged at the root; the `Common` key is
  forbidden there (`:97-99`).
- Date format depending on the sender: JS `toISOString()` (`…30.000Z`); C# "O" format
  (`CS/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:40`); Go
  `2006-01-02T15:04:05-0700` (`GO1/file_upload.go:458`). A reader must accept all three.
- Encryption: for the node key, signed (embedded) by the address key, **compressed**, non-AEAD,
  armored (`JS/crypto/driveCrypto.ts:546-564`).
- The schema declares `ExtendedAttributesMaxSizeInBytes = 65535` (`TYPES:3320`).

### 6.3 Request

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

[V] `JS/internal/upload/apiService.ts:271-277`; `CS/Api/Files/RevisionUpdateRequest.cs:6-20`; schema
`TYPES:4940-4983`. `BlockList`, `BlockNumber`, `ThumbnailToken`, `State` are deprecated or ignored
("revision will always be committed (made active)", `TYPES:4972-4977`): **the block list is not sent
again at commit**, the server uses what was uploaded. `Photo` is only used for the Photos volume.
422 errors: `2501` file not active / not a draft, `2011` permissions (`TYPES:9350-9366`).

### 6.4 Lost response

The commit can succeed on the server without the response arriving; the HTTP layer then replays the request that fails. JS: on **any** commit error, it re-reads the *link* (E12) and considers the commit successful if `Link.State === 1` and `File.ActiveRevision.RevisionID === revisionId` [V] (`JS/internal/upload/manager.ts:405-427`, `JS/internal/upload/apiService.ts:324-340`). C#: only on code `2511` (`IncompatibleState`), by re-reading the revision and accepting `State` ∈ {Active, Obsolete} [V] (`CS/Api/Files/RegularRevisionUploadBackend.cs:150-165,267-280`).

### 6.5 Revision states

`RevisionState`: `0` = Draft, `1` = Active, `2` = Obsolete [V] (`TYPES:5111-5115`, `JS/internal/nodes/apiService.ts:116-120`). The commit makes the revision active; the old one becomes obsolete (the SDK calls it *superseded*). The SDK listing hides drafts (`JS/internal/nodes/apiService.ts:607-609`). An active revision cannot be deleted (code `2511`); for a draft *link* you must delete the *link*, not its revision [V] (`TYPES:1011-1016,9391-9407`).

## 7. New revision of an existing file

### 7.1 Sequence

```jsonc
// POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions
{ "CurrentRevisionID": "<expected active revision>", "ClientUID": "<clientUid>", "IntendedUploadSize": 4200000 }
// 200
{ "Code": 1000, "Revision": { "ID": "<revisionId du brouillon>" } }
```

[V] `JS/internal/upload/apiService.ts:149-156`, `TYPES:5067-5093`. Then: U4 → U7 **identically**.

Differences from a new file [V] (`JS/internal/upload/manager.ts:341-369`):
- **no key generated**: the existing `NodeKey` and content session key (the file's `ContentKeyPacket`) are reused; the block format (AEAD or not) therefore follows the original file;
- no `Name`, `Hash`, `MIMEType`;
- the file must have an active revision and a decryptable content key, otherwise `ValidationError`;
- on failure the draft **revision** is deleted (E9), never the *link*;
- `IntendedUploadSize`: JS sends the rounded value (4095, 100,000 or a multiple of 100,000; `null` if 0) (`manager.ts:356-357`, `apiService.ts:154`).

### 7.2 Optimistic control

**[V]** Yes, at draft creation: `CurrentRevisionID`. The schema documents HTTP **409** "Conflict, the submitted revision is no longer up to date or another draft is open" (`TYPES:9761-9769`); for the small revision variant: "the passed CurrentRevisionID is no longer up to date" (`TYPES:10644-10652`).

- JS SDK: the value comes from the SDK **cache** (`node.activeRevision.uid`); the caller cannot supply it (`manager.ts:342,355`).
- C# SDK: the caller explicitly supplies the revision it believes is active (`CS/ProtonDriveClient.cs:218-229`, `CS/Nodes/Upload/NewRevisionDraftProvider.cs:34-39`). The Windows client passes the revision identifier stored in its sync database (`WIN/…/SdkFileSystemClient.cs:197-229`).
- Go: does not send `CurrentRevisionID` (`GO2api/link_file.go:79-91`).

The commit (E7) carries **no** expected revision. [S] Since only one draft can exist per file ("Only one draft can be created at a time", `TYPES:1140-1150`), another concurrent write is blocked as long as our draft exists; the case of a concurrent revision *restore* cannot be determined from the code.

### 7.3 Draft conflicts

Error: code `2500` (`ALREADY_EXISTS`) with `Details` [V] (`TYPES:6949-6977`):

```jsonc
{ "Code": 2500, "Error": "…",
  "Details": { "ConflictLinkID": "…", "ConflictRevisionID": "… ou null",       // révision ACTIVE en conflit
               "ConflictDraftRevisionID": "… ou null",                          // révision BROUILLON en conflit
               "ConflictDraftClientUID": "… ou null" } }
```

HTTP statuses observed by Go: 422 for "name already taken", 409 for "Draft already exists on this revision", same code 2500 [V as third-party observation] (`GO2api/response.go:34-42`, `GO2api/link.go:51-72`).

**New file, JS SDK** [V] (`JS/internal/upload/manager.ts:255-328`):
1. if `ConflictDraftRevisionID` is present **and** (`ConflictDraftClientUID` = our `ClientUID` **or** option `overrideExistingDraftByOtherClient`): delete the *link* `ConflictLinkID` (E8) then recreate the draft (unbounded recursion);
2. otherwise raise `NodeWithSameNameExistsValidationError(existingNodeUid, isUnfinishedUpload = draft present)`.
Without a configured `ClientUID`, a draft is never considered ours (`:274-279`).

**New file, C# SDK** [V] (`CS/Nodes/Upload/NewFileDraftProvider.cs:148-197`): same logic but additionally requires `ConflictRevisionID == null` (the *link* is a pure draft), caps at 3 attempts, tolerates `2501` on deletion.

**New revision**: JS handles **nothing** (the raw error propagates) [V] (`manager.ts:354-358`). C# deletes the draft revision if it carries **its own** `ClientUID` (E9) and retries, up to 3 times; otherwise `RevisionDraftConflictException("A new version of this file is already being uploaded")` [V] (`CS/Nodes/Upload/NewRevisionDraftProvider.cs:83-111`). No option to overwrite another client's draft.

**Application usage** [V]: on a name conflict, the CLI compares the existing file's `activeRevision.claimedDigests.sha1` with the local SHA-1 and **skips** the upload if they are equal, otherwise offers new revision / rename / trash (`CLI/commands/fileSystem/commandFileSystemUpload.ts:270-301`). The Windows client always calls with `overrideExistingDraftByOtherClient: false` (`WIN/…/SdkFileSystemClient.cs:118`).

## 8. Small files — single-request path

### 8.1 Conditions

[V] `JS/internal/upload/index.ts:13,40-47`, `JS/internal/upload/fileUploader.ts:103-125`; C# `CS/Nodes/Upload/RevisionUploadBackendFactory.cs:11-12,114-127`:

- `expectedSize` known;
- `(expectedSize + sum of the plaintext sizes of the thumbnails) × 1.1 < 128 × 1024`, i.e. at most **119,156 bytes** of plaintext, thumbnails included;
- feature flag `DriveSmallFileUpload` enabled (`JS/interface/featureFlags.ts:9-11`);
- C# additionally requires a *seekable* stream and excludes photos (`CS/Nodes/Upload/FileUploader.cs:298`).

Server limit: code `200003` "Small file upload can only be used for revisions up to 128 KiB in size (encrypted content + thumbnails)" (`TYPES:10419-10428`).

### 8.2 New small file (E10)

`POST drive/v2/volumes/{volumeID}/files/small`, `multipart/form-data` body [V] (`JS/internal/upload/apiService.ts:375-414`, `CS/Api/Files/FilesApiClient.cs:151-195`, example `TYPES:10326-10357`):

| Part (`name` = `filename`) | Content-Type | Content |
|---|---|---|
| `Metadata` | `application/json` | JSON below |
| `ContentBlock` (absent if the file is empty) | `application/octet-stream` | single encrypted block |
| `ThumbnailBlockType_1`, `ThumbnailBlockType_2`, … | `application/octet-stream` | encrypted thumbnail |

```jsonc
{
  "ParentLinkID": "…", "Name": "<armored>", "NameHash": "<hex>",        // NameHash, pas Hash
  "NodeKey": "<armored>", "NodePassphrase": "<armored>", "NodePassphraseSignature": "<armored>",
  "SignatureEmail": "user@proton.me",                                    // SignatureEmail, pas SignatureAddress
  "MIMEType": "…", "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "<armored>",
  "ManifestSignature": "<armored>",
  "ContentBlockEncSignature": "<armored> ou null",
  "ContentBlockVerificationToken": "<base64> ou null",
  "XAttr": "<armored>", "ChecksumVerified": false, "Photo": null
}
// 200
{ "Code": 1000, "LinkID": "…", "RevisionID": "…" }
```

Particularities [V]:
- no E4 call: the verification code is **the last 32 bytes of the binary `ContentKeyPacket`** (`JS/internal/upload/blockVerifier.ts:46-65`, `CS/Nodes/Upload/Verification/SmallFileUploadBlockVerifier.cs:7-12`); [S] so this is probably also how the server derives `VerificationCode` in E4;
- a single block containing the whole file; `BlockSizes = [size]` or `[]` if empty (`JS/internal/upload/smallFileUploader.ts:180-182,265`);
- manifest: thumbnails sorted by type, then the block (`:231-248`);
- `Photo` is required by the backend even for non-photos (`CS/Api/Files/SmallFileUploadMetadataRequest.cs:48-49`).

Errors: 400 invalid metadata, 409 name collision (`ConflictErrorResponseDto`), 422 codes `2501`, `2011`, `200003`, `200002`, `2001`, `200701`, `2511`, `200300` (`TYPES:10394-10432`).

### 8.3 Small revision (E11)

`POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/small`, same binary parts, `Metadata` [V] (`JS/internal/upload/apiService.ts:449-457`, `TYPES:7145-7170`):

```jsonc
{ "CurrentRevisionID": "…", "SignatureEmail": "…", "ManifestSignature": "…",
  "ContentBlockEncSignature": "… ou null", "ContentBlockVerificationToken": "… ou null",
  "XAttr": "…", "ChecksumVerified": false }
```

The `ContentKeyPacket` needed for the verification code is re-read by E12 (`Links[0].File.ContentKeyPacket`, `apiService.ts:178-198`).

### 8.4 Pitfalls

- **Non-idempotent request** (creates and commits atomically). C# documents this and does not retry after an ambiguous failure; on conflict or inapplicability it **falls back to the normal path** [V] (`CS/Nodes/Upload/FileUploader.cs:165-184,323-337`). JS goes through the generic HTTP layer, which retries (§13), and has no fallback [V] (`JS/internal/apiService/apiService.ts:143-149`). A retry after a success that was not acknowledged produces a `2500` against its own file.
- In JS, cancellation is not wired on this path: the internal `AbortController` is never linked to the caller's signal and `uploadFile` is called without a signal [V] (`JS/internal/upload/smallFileUploader.ts:43,114,319-326`).

## 9. Resume, failures, parallelism, cancellation

### 9.1 Orphaned drafts

- If the process dies, the draft stays on the server side. The schema declares `DraftRevisionLifetimeInSec = 14400` (4 h) [V as a schema constant] (`TYPES:3318`); [S] the exact semantics (from creation or from the last activity, actual cleanup) are not in the code.
- A draft for a new file **reserves the name hash**: the next attempt receives `2500` with `ConflictDraftRevisionID`. Hence the importance of a **persistent** `ClientUID` to recognize and delete its own leftovers (§7.3). The schema describes this role (`TYPES:1146-1149,5012`).
- The Go rclone notes that a draft *link* returns `2501` if you list its revisions; the *link* must be deleted (`GO2/file_upload.go:26-47`).

### 9.2 Resume

| Implementation | Resume | Ref. |
|---|---|---|
| JS SDK | **None.** Any failure or cancellation deletes the draft; "The file uploader is not reusable" | `JS/internal/upload/streamUploader.ts:167-189`, `JS/protonDriveClient.ts:1099-1105` |
| C# SDK | **In memory only.** On a "resumable" error the controller pauses; `Resume()` restarts with the same draft: blocks already uploaded are kept, blocks read but not uploaded are re-encrypted and re-sent, reading of the stream continues | `CS/Nodes/Upload/UploadController.cs:65-79,157-195`, `CS/Nodes/Upload/RevisionDraft.cs:22-23,43,104-121`, `CS/Nodes/Upload/RevisionWriter.cs:406-418` |
| Go | None | `GO2/file_upload.go:461-512` |

Not resumable in C#: API 4xx errors, name already taken, integrity errors, `InvalidOperationException`, failure to read the source (`RevisionWriter.cs:98-104,448-455`). The Windows client retries up to 5 times, 60 s ± 20% between attempts (`WIN/…/Sdk/ResilienceExtensions.cs:10-38`, `WIN/src/Proton.Drive.App/ProtonDrive.config.json:22-23`). On disposal, the uncommitted draft is deleted (`RevisionDraft.cs:153-176`).

**No implementation resumes after a process restart**: nothing is persisted.

### 9.3 Parallelism

- JS, between files [V] (`JS/internal/upload/queue.ts:11,20,35,56-65`): at most 5 uploads, and admission as long as the sum of the expected sizes in progress is < 40 MiB (unknown size counted as 20 MiB). A large file therefore blocks the following ones until it finishes.
- JS, within a file [V]: sequential encryption; a new URL request only if fewer than 5 uploads are in progress (`streamUploader.ts:69,615-618`), but it launches **all** pending blocks (≤ 15): up to 19 simultaneous uploads (deduction, §12).
- C# [V]: a **global** semaphore of 6 block transfers, across all files (`CS/ProtonDriveClient.cs:28,75-78`, `CS/Nodes/TransferQueue.cs:39-41`).
- Go: block upload semaphore, batches of 8.

### 9.4 Pause and cancellation

- JS: `pause()` is cooperative (checked before each block to encrypt and before each URL request; in-flight requests continue) (`JS/internal/upload/controller.ts:12-29`, `streamUploader.ts:219,307`). Cancellation via `AbortSignal` ⇒ `AbortError` ⇒ draft deletion.
- C#: `Pause()` **cancels** the current attempt and keeps the draft; `Resume()` restarts it (`CS/Nodes/TaskControl.cs:19-65`).

## 10. Download

### 10.1 Revision and blocks (E13)

```jsonc
// GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}?PageSize=20&FromBlockIndex=1
{ "Code": 1000,
  "Revision": {
    "ID": "…", "State": 1, "Size": 4195000,              // Size = ENCRYPTED size
    "CreateTime": 1700000000, "ClientUID": "… or null",
    "ManifestSignature": "<armored> or null", "SignatureEmail": "… or null",
    "XAttr": "<armored> or null", "ChecksumVerified": true,
    "Thumbnails": [ { "ThumbnailID": "…", "Type": 1, "Hash": "<base64 sha256>", "Size": 1234 } ],
    "Blocks": [ { "Index": 1, "Hash": "<base64 sha256>", "BareURL": "https://…", "Token": "…",
                  "EncSignature": "<armored> (deprecated)", "SignatureEmail": "… (deprecated)", "URL": "… (deprecated)" } ],
    "Photo": null } }
```

[V] `TYPES:6978-7071`, parameters `TYPES:9294-9301`.

- JS pagination [V] (`JS/internal/download/apiService.ts:7,25-74`): `PageSize=20`, initial `FromBlockIndex` 1 then `last Index + 1`, stop when `Blocks` is empty. The manifest and thumbnails are read only on the first page.
- C# pagination [V] (`CS/Nodes/Download/RevisionReader.cs:15,277-364`): pages of 10, stop when a page is incomplete; requires strictly consecutive indices, otherwise "File contents are incomplete".
- `NoBlockUrls=true` to read only the metadata (`JS/internal/nodes/apiService.ts:593-596`).
- Refresh **one** block: `PageSize=1&FromBlockIndex=<index>` (`JS/internal/download/apiService.ts:76-90`).

### 10.2 Downloading a block (E14)

`GET {BareURL}` with the header `pm-storage-token: {Token}`; body = raw encrypted bytes [V] (`JS/internal/apiService/apiService.ts:215-221,244-248`, `CS/Api/Storage/StorageApiClient.cs:39-55`, `GO2api/block.go:10-19`).

### 10.3 Decryption

Session key = decryption of the file's `ContentKeyPacket` with the node key; each block is a self-contained data packet decrypted with this key [V] (`JS/internal/download/cryptoService.ts:32-51`, `CS/Nodes/Download/BlockDownloader.cs:63-89`).

### 10.4 Verifications and consequences

| Verification | JS SDK | C# SDK | Go |
|---|---|---|---|
| SHA-256 of the encrypted block = `Blocks[].Hash` | **Yes**, blocking after 1 retry (`fileDownloader.ts:312-317`, `cryptoService.ts:70-80`) | No (the field is not even deserialized, `CS/Api/Files/BlockDto.cs:5-13`) | Yes (`GO2/crypto.go:271-277`) |
| Block signature (`EncSignature`) | **No**: "We do not verify signatures on blocks… We plan to drop signatures of individual blocks" (`cryptoService.ts:35-40`) | No | **Yes**, blocking (`GO2/crypto.go:234-265`) |
| Encryption integrity (MDC / AEAD tag) | Yes, `DecryptionError` | Yes, `FileContentsDecryptionException` | Yes |
| Manifest signature | **Yes**, at the end of the download (`fileDownloader.ts:238-248`) | **Yes** (`RevisionReader.cs:64-73,366-385`) | No (`GO2/file_download.go:26`) |
| `ContentKeyPacketSignature` | On node load; failure = key author in error, **non-blocking** (`JS/internal/nodes/cryptoService.ts:239-261,647-709`) | Same (`CS/Nodes/Cryptography/NodeCrypto.cs:310-350`) | — |
| `XAttr` signature | On load; failure = `contentAuthor` in error, non-blocking (`nodes/cryptoService.ts:573-627`) | Same | Yes |
| SHA-1 of the plaintext vs `XAttr.Common.Digests.SHA1` | **No** (no reference in `JS/internal/download/`) | **No** | No |

Manifest rebuilt at download:
- JS: hashes **provided by the API** (thumbnails in the order of the response, then blocks in iteration order) (`fileDownloader.ts:191-205`); since each block was compared to this hash, it is consistent.
- C#: thumbnails sorted by `Type`, then hashes **recomputed** over the received bytes (`RevisionReader.cs:45-56,198-200`).

Manifest verification keys [V]: the public keys of the revision's `SignatureEmail` address, or the node key if the email is absent (`JS/internal/download/cryptoService.ts:120-125`, `RevisionReader.cs:373-375`).

Outcome of a manifest failure:
- JS [V] (`fileDownloader.ts:259-268`, `cryptoService.ts:88-117`, `JS/internal/download/interface.ts:40-52`): invalid signature or keys not found ⇒ `completion()` rejects with `IntegrityError` **but** `isDownloadCompleteWithSignatureIssues()` is `true`: the content is complete, the application must ask the user. **Missing** signature ⇒ plain `IntegrityError`, flag `false`.
- C# [V] (`CS/Nodes/Download/DownloadController.cs:128-132`): any result other than `Ok` (including `NotSigned`) ⇒ `DataIntegrityException` + "complete with verification issue" flag.
- Windows client [V]: **silently ignores** this case and keeps the file (`WIN/…/SdkRemoteFileRevision.cs:109-112`).
- CLI [V]: after download, recomputes the local SHA-1 and fails only if it differs **and** `sha1Verified` (`CLI/commands/fileSystem/downloadOperations.ts:188-220`).

**Implementation consequence**: blocks are written to the output as they arrive, **before** the manifest verification (`fileDownloader.ts:220-230`). You must write to a temporary file and promote it only after `completion()`.

Why verification comes late: comment at `JS/internal/nodes/cryptoService.ts:581-590` (the "Crypto V1" model does not allow verifying the author before everything has been downloaded; the `XAttr` signature serves as an early hint).

### 10.5 Expiry and retries

- Expired token = HTTP 404 ⇒ request the block again (E13 `PageSize=1`) and start over, with no bound in JS [V] (`fileDownloader.ts:331-339`); C# does it within its budget of 4 retries (`BlockDownloader.cs:44,50-56`).
- Other failure (network, hash, decryption): JS **1** retry per block (`fileDownloader.ts:345-349`); C# 4 retries except for decryption (`BlockDownloader.cs:39-44`).
- Write to the output: JS retries once (`fileDownloader.ts:393-398`).
- C#: in-memory resume from the first block not yet written (`CS/Nodes/Download/DownloadState.cs:34-40`).

### 10.6 Partial download / seek

JS `getSeekableStream()` [V] (`JS/internal/download/fileDownloader.ts:63-158`, `blockIndex.ts:3-36`):
- requires `claimedBlockSizes` (xattr); otherwise it throws an exception;
- position → (block index, offset) by accumulating the `BlockSizes`;
- downloads the **whole** block (E13 `PageSize=1` then E14), decrypts it, returns the data from the offset onwards;
- **no** hash verification (`ignoreIntegrityErrors = true`, `:153`) and no manifest verification; only the integrity of the encryption protects it;
- no block cache.
Peculiarity: before 2025-01-01, a bug in the Windows client wrote `BlockSizes` out of order; the SDK re-sorts them in descending order for these revisions (`JS/internal/nodes/extendedAttributes.ts:212-218`).

The C# SDK has no seek API. The Go one positions itself by `BlockSizes` and then discards the bytes at the start of the block (`GO2/file_download.go:143-170`).

### 10.7 Thumbnails

`POST drive/volumes/{volumeID}/thumbnails` with `{ "ThumbnailIDs": [… ≤ 30] }` → `{ "Thumbnails": [{ThumbnailID, BareURL, Token}], "Errors": [{ThumbnailID, Error, Code}] }`; then E14; decryption with the content session key, signature not verified [V] (`JS/internal/download/apiService.ts:8,107-159`, `cryptoService.ts:53-68`, `TYPES:5951-5974`).

## 11. Digests, sizes, and comparison without downloading

| Data | Where | Nature |
|---|---|---|
| SHA-1 of the full plaintext | `XAttr.Common.Digests.SHA1` (hex) | **Declared by the client**, encrypted; computed on the fly (`JS/internal/upload/digests.ts:1-18`, `streamUploader.ts:305`) |
| Plaintext size | `XAttr.Common.Size` | Declared by the client |
| Plaintext sizes per block | `XAttr.Common.BlockSizes` | Declared by the client |
| Local modification date | `XAttr.Common.ModificationTime` | Declared by the client |
| SHA-256 of each encrypted block | `Revision.Blocks[].Hash`, `Thumbnails[].Hash` | Computed by the server on receipt (`TYPES:5250-5253`) |
| Encrypted size of the revision | `Revision.Size`, `File.ActiveRevision.EncryptedSize` | Server |
| Quota consumed by the file | `File.TotalEncryptedSize` (sum of the revisions) | Server (`TYPES:4654-4655`) |
| SHA-1 verified at upload | `ChecksumVerified` | Flag declared by the client (`TYPES:4638-4639`) |

The SDK exposes the whole content of the `XAttr` under names prefixed `claimed…` because the server cannot verify any of it (`JS/interface/nodes.ts:188-214`, `JS/interface/download.ts:2-10`).

**Comparing local and remote without downloading**:
1. Read the metadata of the *link* (E12): `File.ActiveRevision.{RevisionID, XAttr, SignatureEmail, ChecksumVerified, EncryptedSize, CreateTime}` (`TYPES:4632-4659`).
2. **Remote change detection without crypto**: `RevisionID` changes with every new content. This is what the Windows client remembers (`WIN/…/SdkFileSystemClient.cs:154-155,197-202`).
3. Content equality: decrypt `XAttr` (node key), verify its signature, compare `Digests.SHA1` (case-insensitive: rclone normalizes to lowercase because some clients emitted uppercase, `GO2/file.go:78-80`) and `Size` with the local file. This is the CLI's test (`CLI/…/commandFileSystemUpload.ts:280-284`).
4. Limits: SHA-1 or `XAttr` missing on older files or third-party clients; values only "declared"; the server fingerprints (SHA-256 of the **encrypted** blocks) cannot be reproduced locally.

Encryption overhead: not constant; JS takes a 10% margin for the small-file threshold (`JS/internal/upload/fileUploader.ts:123`).

## 12. Memory and backpressure

**JS upload** [V unless noted]:
- one reused plaintext buffer of 4 MiB (`JS/internal/upload/chunkStreamReader.ts:1-22`);
- `MAX_BUFFERED_BLOCKS = 15` encrypted blocks waiting for a URL; encryption is suspended beyond that (`streamUploader.ts:63,599-613`);
- uploads in progress: restart threshold at 5, but each restart takes all the waiting blocks;
- **[S, deduced]** worst case ≈ 19 blocks in flight + 15 waiting again = 34 encrypted blocks ≈ 136 MiB, not counting copies in the HTTP layer;
- small-file path: the whole file in memory (≤ ~119 KiB).

**JS download** [V]: at most `MAX_DOWNLOAD_BLOCK_SIZE = 10` blocks per file, in flight or decrypted and waiting to be written **in order**; the loop waits for the next expected block before starting others (`fileDownloader.ts:22,360-402`). Each block is read entirely into memory before decryption (`JS/internal/download/apiService.ts:98-104`). At most 5 simultaneous files (`JS/internal/download/queue.ts:17`). **[S]** order of magnitude 40 to 120 MiB per file.

**C#** [V]: 6 blocks in transfer in total + 1 block read ahead; per block one plaintext buffer and one encrypted buffer (`CS/Nodes/Upload/RevisionWriter.cs:117-139,465-476`). The buffers can be anonymous temporary files instead of memory (compile flag `TRANSFER_STORAGE_BUFFER_ENABLED`, `CS/IO/TransferBufferStreamProvider.cs:8-61`). Verification decrypts only a prefix.

**Files of several GB**: memory is independent of the file size in all implementations. These grow linearly: the manifest (32 bytes per block, ~82 KiB for 10 GiB) and `BlockSizes`. Points of attention [S]: the lifetime of the draft (4 h declared) against a slow throughput; the maximum size of the `XAttr` (65,535 bytes declared) against a very large `BlockSizes`.

## 13. Constants

| Constant | Value | Origin | Ref. |
|---|---|---|---|
| Block size (plaintext) | 4,194,304 | JS, C#, Go | `streamUploader.ts:24`, `RevisionWriter.cs:19`, `GO1/constants.go:6` |
| Max encrypted block size | 5,300,000 | schema | `TYPES:3314` |
| Max encrypted thumbnail size | 69,632 (type 1 and 3), 1,052,672 (type 2) | schema | `TYPES:4622`, `TYPES:3316` (`coreTypes.ts:5848` says 65,536) |
| Max `XAttr` size | 65,535 | schema | `TYPES:3320` |
| Draft lifetime | 14,400 s | schema | `TYPES:3318` |
| Upload / download token expiry | 10,800 s / 1,800 s | schema | `TYPES:3322-3324` |
| Verification code length | 32 bytes | C#, schema | `BlockVerifierBase.cs:9`, `TYPES:5230` |
| Plaintext prefix compared (C#) | 16 bytes | C# | `BlockVerifierBase.cs:8` |
| Small-file threshold | 131,072 (estimated encrypted = plaintext × 1.1) | JS, C# | `JS/internal/upload/index.ts:13`, `RevisionUploadBackendFactory.cs:11-12` |
| Encryption / verification retries | 1 | JS, C# | `streamUploader.ts:76`, `RegularRevisionUploadBackend.cs:28` |
| Block upload retries | 3 (JS), 1 (C#) | | `streamUploader.ts:82`, `RegularRevisionUploadBackend.cs:202` |
| Block download retries | 1 (JS), 4 (C#) | | `fileDownloader.ts:345-349`, `BlockDownloader.cs:44` |
| Draft creation attempts | 3 (C#), unbounded (JS) | | `NewFileDraftProvider.cs:10` |
| Max encrypted blocks waiting | 15 | JS | `streamUploader.ts:63` |
| Simultaneous uploads threshold per file | 5 | JS | `streamUploader.ts:69` |
| Blocks in download per file | 10 | JS | `fileDownloader.ts:22` |
| Global block transfers | 6 | C# | `ProtonDriveClient.cs:28` |
| Simultaneous file uploads | 5 and < 40 MiB cumulative | JS | `queue.ts:11,20` |
| Simultaneous file downloads | 5 | JS | `download/queue.ts:17` |
| Block page | 20 (JS), 10 (C#) | | `download/apiService.ts:7`, `RevisionReader.cs:15` |
| Thumbnails per request / in parallel | 30 / 10 (JS), 8 (C#) | | `download/apiService.ts:8`, `thumbnailDownloader.ts:14`, `ProtonDriveClient.cs:29` |
| Batch of candidate names / limit | 10 / 1000 | JS | `nodesManagement.ts:18-19` |
| `IntendedUploadSize` rounding | 100,000 | JS | `upload/apiService.ts:106` |
| API / storage timeout | 30 s / 600 s (JS); 30 s / 300 s (C#) | | `JS/internal/apiService/apiService.ts:15,20`, `refs/sdk/client/cs/src/Proton.Sdk/Api/ProtonApiDefaults.cs:5`, `CS/ProtonDriveDefaults.cs:5` |
| Attempts on timeout / network error | 3 / 3 | JS | `apiService.ts:25,30` |
| Retry delays: 5xx, network, offline, 429 default, general | 1 s, 5 s, 5 s, 10 s, 1 s | JS | `apiService.ts:62-82` |
| Circuit breaker 429 / 5xx | 50 / 10 consecutive errors, 60 s | JS | `apiService.ts:35-52` |
| AEAD chunk | 131,072 | C# | `PgpDefaults.cs:11` |
| Transfer retries / delay | 5 / 60 s | Windows client | `ProtonDrive.config.json:22-23` |
| Simultaneous file transfers | 4 | Windows client | `ProtonDrive.config.json:60` |

Useful error codes [V] (`JS/internal/apiService/errorCodes.ts:17-41`, `CS/Api/DriveApiResponseCodes.cs:5-27`, `WIN/…/ResponseCode.cs`): `2000` invalid requirements, `2001` invalid value, `2011` permissions, `2500` already exists, `2501` does not exist, `2511` incompatible state, `200001` / `200002` quota / space, `200003` max size, `200300` too many children, `200301` too deep, `200501` invalid verification token, `200700` / `200701` document type. HTTP 404 on storage = expired token; `apiErrorFactory` turns every HTTP 404 into an `APIHTTPError` (`JS/internal/apiService/errors.ts:19-27`).

## 14. Divergences between implementations

| Topic | JS SDK | C# SDK | Go (Bridge, rclone fork) |
|---|---|---|---|
| Paths | `/drive/v2/volumes/{volumeID}/…` | same | `/drive/shares/{shareID}/…` (deprecated); `ShareID` in E5 |
| `Verifier` token | sent | sent | **not sent** |
| Local verification | full decryption | prefix + 16-byte comparison | none |
| `Size` / `Hash` in E5 | omitted | sent | sent |
| E5 batching | all pending blocks + thumbnails | 1 block per request | batches of 8 |
| `EncSignature` | content session key reused | fresh session key | fresh session key, non-AEAD |
| New files | v4 key announcing SEIPDv2, AEAD content | same (`PgpProfile.ProtonAead`) | rclone: **non-AEAD on purpose** |
| `IntendedUploadSize` | rounded or `null` | exact | absent |
| `CurrentRevisionID` | from the SDK cache | provided by the caller | absent |
| `ClientUID` | optional | always | absent |
| Revision draft conflict | not handled | deletes its own draft | lists the revisions, replacement option |
| Fallback small file → normal | no | yes | not applicable |
| Resume | no | in memory | no |
| Block hash on download | compared to the API | recomputed for the manifest | compared to the API |
| Block signature on download | ignored | ignored | verified |
| Manifest on download | verified | verified | not verified |
| Thumbnail order in the manifest (download) | API order | sorted by `Type` | — |
| Missing manifest | hard error | "complete with problem" | — |
| Manifest on upload | thumbnails + blocks | thumbnails + blocks | blocks only |
| User ID of the node key | `Drive key` | `Drive key <no-reply@proton.me>` | `Drive key <noreply@protonmail.com>` |

On AEAD: the rclone fork claims that the official clients cannot read files created "in the crypto-refresh format" and goes back to the old format for creations (`GO2/file_upload.go:97-103`, `GO2api/link_file_types.go:119-125`). Yet its test generated **v6** node keys (`GO2/crypto.go:43-58`, `GO2/crypto_block_test.go:137-139`), whereas the official SDKs generate **v4** keys that only announce SEIPDv2 (`JS/crypto/openPGPCrypto.ts:55-60`; `refs/proton-crypto-rs/proton-rpgp/src/key/generation.rs:431-464`). **[S]** The failure rclone observed is probably due to the key version, not to the content AEAD. To be settled by a live test.

Out of scope but present in `TYPES`: a `/drive/v3/…` "CryptoV2" family (`ManifestHash`, `Salt`, binary `XAttr`, code `2032` "crypto v2 disabled") (`TYPES:4984-5002,5050-5066,10542`). **Neither** SDK uses it at this commit (a search for `v3/volumes`, `CryptoV2`, `ManifestHash` finds nothing outside `driveTypes.ts`).

## 15. Recommendations for the Rust port

These are choices, not facts.

1. Follow the C# SDK where it is stricter: require `ConflictRevisionID == null` before deleting a draft *link*, bound the number of attempts, sort thumbnails by `Type`, require consecutive block indices, do not blindly replay the "small file" upload.
2. Combine the download checks of both SDKs: compare each block to `Blocks[].Hash` **and** recompute the manifest from the received bytes, then verify the SHA-1 of the plaintext against the `XAttr` (as the CLI does). Write to a temporary file.
3. Pass `CurrentRevisionID` from the sync database, never from a cache.
4. A persistent `ClientUID`, stored with the daemon state.
5. Always compute and send the `Verifier`, including when verifying decryption locally.
6. Produce `EncSignature` the way the C# SDK does (fresh session key, non-AEAD).
7. The crypto layer of the C# SDK is **already in Rust**: an FFI on top of `proton-rpgp` (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/pgp/encrypt.rs:58-99`, `keys.rs:500-512`). The necessary calls are visible there (`Encryptor`, `with_session_key`, `using_detached_signature`, `with_aead_chunk_size`, `SessionKey::generate_for_seipdv2`). Licence to be checked separately.

## 16. Uncertainties

1. **No server observation.** HTTP statuses, the exact shape of errors and edge behaviours come from the generated types, the comments and the findings of the Go code.
2. **Lifetime of drafts** (`DraftRevisionLifetimeInSec = 14400`): a schema constant never used by the code. The starting point of the delay and its effect on an upload lasting several hours are unknown.
3. **Token expiry** (3 h upload, 30 min download): same status.
4. **Is `Verifier` mandatory?** The SDKs always send it, the schema says it is nullable, the Go code does not send it. Nothing says whether the server requires it depending on the client or the endpoint.
5. **Derivation of `VerificationCode`**: assumed to be the last 32 bytes of the `ContentKeyPacket` (this is what the small-file path does), not confirmed for E4.
6. **Exact format of `EncSignature` on the JS side** when the content key is AEAD: depends on the `@protontech/crypto` library, which is absent from `refs/`.
7. **Are v4 keys + SEIPDv2 readable by all official clients?** See §14.
8. **Response when `CurrentRevisionID` is exceeded**: 409 documented, application code unknown.
9. **Revision restored or file moved to the trash during an upload**: commit behaviour unknown.
10. **Resending a block with the same `Index`** (C# resume): assumed to replace the previous one.
11. **Resume after a restart**: no implementation does it; feasibility (re-reading the blocks of a draft through E13) not verified.
12. **Authentication headers to the storage**: sent by the reference clients, necessity unknown.
13. **Without pagination, does E13 return all blocks?** The Go code assumes so (`GO2api/link_file.go:25-39`).
14. **`XAttr` limit**: does it apply to the plaintext, the compressed form or the armored form?
15. **Order of `Thumbnails` returned by the API**: JS relies on it, C# sorts.
16. **Memory estimates** of §12: deduced from the code, not measured.
17. **The web client (`refs/WebClients`) was not analyzed** for this topic.
