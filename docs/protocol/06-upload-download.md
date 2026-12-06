# Upload and download

A file is a link of type 2 with a node key and **one content session key** (`ContentKeyPacket`),
shared by all its **revisions**. A revision is a list of encrypted blocks of 4 MiB of plaintext,
indexed from 1, optional thumbnails, an encrypted `XAttr` and a `ManifestSignature`.

## Endpoints

| # | Method and path | Role |
|---|---|---|
| E1 | `POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes` | free names ([names](04-nodes-and-keys.md#available-name)); not used by the upload |
| E2 | `POST drive/v2/volumes/{volumeID}/files` | draft file and its first draft revision |
| E3 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | draft revision of an existing file |
| E4 | `GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification` | block verification data |
| E5 | `POST drive/blocks` | upload URLs for blocks and thumbnails |
| E6 | `POST {BareURL}` (storage) | upload one encrypted block |
| E7 | `PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | commit the revision |
| E8 | `POST drive/v2/volumes/{volumeID}/delete_multiple` | delete a draft link |
| E9 | `DELETE drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | delete a draft **or an obsolete** revision |
| E10 | `POST drive/v2/volumes/{volumeID}/files/small` | small file in one request |
| E11 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/small` | small revision in one request |
| E12 | `POST drive/v2/volumes/{volumeID}/links` | link metadata, including `ContentKeyPacket` and `ActiveRevision` |
| E13 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}?PageSize=&FromBlockIndex=&NoBlockUrls=` | a revision and a page of its blocks |
| E14 | `GET {BareURL}` (storage) | download one encrypted block |
| E15 | `GET drive/v2/volumes/{volumeID}/files/{linkID}/revisions` | list the revisions |
| E16 | `POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}/restore` | restore a revision (202, code 1002) |
| E17 | `POST drive/volumes/{volumeID}/thumbnails` | thumbnail download URLs |

[V] [`js/internal/upload/apiService.ts:83-485`]
[`js/internal/download/apiService.ts:7-159`]; the C# SDK uses the same paths
[`cs/Api/Files/FilesApiClient.cs`]. The Go clients still use the
deprecated `drive/shares/{shareID}/…` paths.

## Who encrypts and signs what

Node-level fields are in [nodes](04-nodes-and-keys.md#who-encrypts-and-signs-what). Here,
"address key" is the primary key of the [signing address](04-nodes-and-keys.md#signing-address)
[V] [`js/crypto/driveCrypto.ts:117-147`] [`js/crypto/driveCrypto.ts:395-412`] [`js/crypto/driveCrypto.ts:546-564`] [`js/crypto/driveCrypto.ts:722-817`]:

| Element | Encrypted with | Signed by | On the wire |
|---|---|---|---|
| `ContentKeyPacket` | content session key, for the file's **own node key** (P8) | — | binary PKESK in base64 (v6 for new files, v3 for old ones) |
| `ContentKeyPacketSignature` | — | the node key, detached, over the **raw session key bytes** | armored signature |
| Content block | the content session key, **no key packet** | address key, detached, over the plaintext | the lone binary data packet (SEIPD v1 or v2) |
| `EncSignature` (block) | the block's binary signature, encrypted (below) | — | armored message |
| Thumbnail | the content session key, no key packet | address key, **inline** | binary |
| `ManifestSignature` | — | address key, detached, over the binary manifest | armored signature |
| `XAttr` | node key, new session key, non-AEAD, compressed | address key, inline | armored message |

The block format follows the content session key: SEIPD v2 AES-256-GCM for a PKESK v6 key, SEIPD v1
for a v3 one ([crypto 1.5](03-cryptography.md#aead-the-crypto-15-format)).

## Upload of a new file

### U1 — no availability pre-check

Neither SDK calls E1 before the draft: they create it and handle 2500
([draft conflicts](#draft-conflicts)) [V].

### U2 — keys and name

[V] [`js/internal/upload/cryptoService.ts:35-70`]
[`cs/Nodes/Upload/NewFileDraftProvider.cs:91-146`]:

1. `passphrase` = P1.
2. `nodeKey` = P2 with the AEAD preference (new files), locked by the passphrase → `NodeKey`.
3. A non-AEAD session key for the parent key; `NodePassphrase` = the passphrase under it (with a
   PKESK to the parent key); `NodePassphraseSignature` = detached signature by the address key.
4. `Name` = UTF-8 name for the parent key, signed inline by the address key.
5. `Hash` = P10 of the name with the parent's hash key.
6. `contentSessionKey` = a session key for `nodeKey` (SEIPD v2, AES-256, since the key advertises
   AEAD); `ContentKeyPacket` = base64(PKESK of it for `nodeKey`); `ContentKeyPacketSignature` =
   armored detached signature, by `nodeKey`, of the raw session key bytes.

### U3 — draft

```jsonc
// POST drive/v2/volumes/{volumeID}/files
{ "ParentLinkID": "<folder>", "Name": "-----BEGIN PGP MESSAGE-----…", "Hash": "<64 hex>",
  "MIMEType": "application/octet-stream", "ClientUID": "<clientUid>" /* or null */,
  "IntendedUploadSize": 4200000 /* or null */,
  "NodeKey": "-----BEGIN PGP PRIVATE KEY BLOCK-----…",
  "NodePassphrase": "-----BEGIN PGP MESSAGE-----…",
  "NodePassphraseSignature": "-----BEGIN PGP SIGNATURE-----…",
  "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "-----BEGIN PGP SIGNATURE-----…",
  "SignatureAddress": "user@proton.me" }
// 200
{ "Code": 1000, "File": { "ID": "<linkId>", "RevisionID": "<revisionId>", "ClientUID": "…" } }
```

[V] [`js/internal/upload/apiService.ts:113-134`]
[`driveTypes.ts:5003-5049`].

- `IntendedUploadSize` allows an early quota refusal; the server checks again per block and at
  commit. The JS SDK hides the exact size: `null` below 200,000 bytes, else rounded down to a
  multiple of 100,000 [V] [`js/internal/upload/apiService.ts:101-110`]; the C# SDK
  sends the exact size.
- `MIMEType` is required, `application/octet-stream` by default [V]
  [`js/internal/upload/manager.ts:177`]. It travels in clear and decides the web
  preview.
- `ClientUID` identifies the client across runs, so that it recognizes its own drafts. The official
  CLI stores `<prefix>-<uuid>` on disk [V] [`cli/clientUid.ts:18-41`]. The C# SDK makes a
  random one per instance if none is given.
- Errors (422) [V] [`driveTypes.ts:9598-9616`]: 2500 name
  taken (draft included), 2501 parent not active, 2011, 200300, 200301, 200701.

The link is now a draft: it holds its name hash but is hidden from listings.

### U4 — verification data

```jsonc
// GET drive/v2/volumes/{volumeID}/links/{linkID}/revisions/{revisionID}/verification
{ "Code": 1000, "VerificationCode": "<base64, 32 bytes>", "ContentKeyPacket": "<base64>" }
```

[V] [`driveTypes.ts:5185-5194`]. The client re-opens the
`ContentKeyPacket` **returned by the server** with the node key and uses that session key for the
check, to detect a stored key packet that does not match the key used locally [V]
[`js/internal/upload/blockVerifier.ts:35-42`]. [O] `VerificationCode` is 32 bytes.

### U5 — blocks

For each block `i ≥ 1`: read 4 MiB, update the SHA-1 of the whole plaintext, encrypt and sign,
SHA-256 of the ciphertext, check and compute the token, request a URL (E5), upload (E6). Details in
[blocks](#blocks).

### U6 — integrity checks before the commit

[V] [`js/internal/upload/streamUploader.ts:632-673`]: with a known expected size,
block count = `ceil(size / 4 MiB)` and the sum of plaintext sizes = size; with an expected SHA-1,
equality with the computed one. `ChecksumVerified = true` only if an expected SHA-1 was given by
the caller and matched.

### U7 — commit

See [commit](#commit).

### U8 — failure or cancellation

The SDK deletes the draft: the whole link for a new file (E8), the revision alone for a new
revision (E9) [V] [`js/internal/upload/fileUploader.ts:137-142`]:

```jsonc
// POST drive/v2/volumes/{volumeID}/delete_multiple — "Can only be done for draft links"
{ "LinkIDs": ["<linkId>"] }
// 200
{ "Code": 1001, "Responses": [{ "LinkID": "<linkId>", "Response": { "Code": 1000 } }] }
```

## Blocks

### Splitting

- 4,194,304 bytes of **plaintext** per block, all full except the last [V]
  [`js/internal/upload/streamUploader.ts:24`]. Indices start at **1** and are
  consecutive ("must be consecutive starting at 1",
  [`driveTypes.ts:5234-5235`]).
- Empty file: no block; commit directly.
- Existing files may use other sizes ("old clients didn't use the same size (4 MiB vs 4 MB)") [V]
  [`js/internal/download/fileDownloader.ts:73-78`]. The encrypted block maximum is
  5,300,000 bytes.

### Encryption

[V] [`js/internal/upload/cryptoService.ts:138-164`]
[`cs/Nodes/Upload/ContentEncryptionOperations.cs:135-184`]: the
plaintext encrypted with the content session key **without a recipient** (only the data packet,
binary, no compression) and a **binary detached signature** of the plaintext by the address key;
`hash` = SHA-256 of the encrypted data (32 bytes).

### `EncSignature`

Deprecated on the API side ("Once clients do not validate the block signature, it should also not
be calculated and uploaded anymore",
[`driveTypes.ts:5238-5243`]), but both SDKs still send it:
the block's binary signature encrypted for the node key — under the content session key plus a
PKESK in JS, under a **fresh non-AEAD session key** in C# [V]
[`cs/Nodes/Upload/ContentEncryptionOperations.cs:168-170`]. [R]
"Does not matter" (thread 53609). The node key decrypts both.

### Verification token

Its purpose: catch bit flips and make sure the right key encrypted the data [V]
[`js/internal/upload/cryptoService.ts:203-231`]:

```
1. decrypt the encrypted block fully with the session key of the server's ContentKeyPacket (U4);
   failure ⇒ "Part of the file appears to be corrupted"; the signature is not checked here
2. token[i] = VerificationCode[i] XOR (encryptedBlock[i], or 0 past its end)   for i in 0..32
```

The token depends only on the first 32 bytes of the **encrypted** block: "base64(xor(verificationCode,
padWithZeros(dataPacket, 32)))" [V] [`driveTypes.ts:5229-5232`].
The C# SDK decrypts only a prefix and compares the first `min(16, size)` plaintext bytes [V]
[`cs/Nodes/Upload/Verification/BlockVerifierBase.cs:8-46`]. On a
failed check, both re-encrypt the block **once**, then fail the upload.

`VerificationCode` is **the last 32 bytes of the binary `ContentKeyPacket`** on the small-file path
[V] [`js/internal/upload/blockVerifier.ts:46-65`]; [S] presumably how the server
derives it for E4. The schema declares `Verifier` nullable, but the check is **mandatory**: storage
refuses a block without a valid token with 422, code 200501 ("The verification token for a file
block upload was rejected as invalid") [V]
[`windows-drive/…/Client/ResponseCode.cs:78-81`] [R] (thread 53609;
rclone runs under a temporary exemption).

### Upload URLs (E5)

```jsonc
// POST drive/blocks
{ "AddressID": "<address of the share>", "VolumeID": "<volumeId>", "LinkID": "<linkId>",
  "RevisionID": "<draft revision>",
  "BlockList": [ { "Index": 1, "EncSignature": "-----BEGIN PGP MESSAGE-----…",
                   "Verifier": { "Token": "<base64, 32 bytes>" }
                   /* C# also sends "Size" and "Hash" (base64 SHA-256) */ } ],
  "ThumbnailList": [ { "Type": 1 } ] }
// 200
{ "Code": 1000,
  "UploadLinks":    [ { "Index": 1, "BareURL": "https://…", "Token": "…", "URL": "…(deprecated)" } ],
  "ThumbnailLinks": [ { "ThumbnailType": 1, "BareURL": "https://…", "Token": "…" } ] }
```

[V] [`js/internal/upload/apiService.ts:200-255`]
[`driveTypes.ts:5233-5330`]. `Size` and `Hash` are
"Deprecated and unused. Calculated based on actual upload"; `ShareID` is deprecated for `VolumeID`.
Links are matched to blocks by `Index`, not by position. The JS SDK asks for every pending block in
one request, the C# SDK one block per request.

### Upload to storage (E6)

```
POST {BareURL}
pm-storage-token: {Token}
Content-Type: multipart/form-data; boundary=…

--boundary
Content-Disposition: form-data; name="Block"; filename="blob"
Content-Type: application/octet-stream

<encrypted block bytes>
--boundary--
```

[V] the same framing in the three implementations
[`js/internal/upload/apiService.ts:301-322`]
[`cs/Api/Storage/StorageApiClient.cs:20-36`]
[`rclone-go-proton-api/block.go:35-41`]. The reference clients also send the session headers to
storage; whether they are needed is unknown [S]. Success is a 2xx; the C# SDK reads a JSON `Code`.
[R] An empty block is refused with 400, code 2003.

### Expiry and retries

- Expired upload token: **HTTP 404** from storage. Both SDKs ask E5 again for that block (same
  `Index`, `EncSignature`, `Verifier`) and retry [V]
  [`js/internal/upload/streamUploader.ts:538-558`]. Sending a block again for the
  same index of the same draft replaces it [S].
- Other failures: JS retries a block upload up to 3 times, C# once.
- Upload tokens are declared valid 3 h, download tokens 30 min [V] (schema constants).

## Thumbnails

Optional; types 1 = preview (512 px, ≤ 69,632 encrypted bytes), 2 = HD preview (1920 px,
≤ 1,052,672), 3 = machine learning (≤ 69,632); one per type [V]
[`driveTypes.ts:4622-4625`]. Encrypted with the content
session key, signed inline, no token, no `EncSignature`; requested in `ThumbnailList` of E5 — the
API wants them **in the first** E5 request [V]
[`js/internal/upload/streamUploader.ts:466-470`]; uploaded like a block. Download:
E17 with `{"ThumbnailIDs": [≤ 30]}` → `{"Thumbnails": [{ThumbnailID, BareURL, Token}], "Errors":
[...]}`, then E14.

## Commit

### Manifest

[V] [`js/internal/upload/streamUploader.ts:706-714`]
[`cs/Nodes/Upload/RevisionWriter.cs:184-200`]:

```
manifest = SHA256(thumbnail type 1) ‖ SHA256(thumbnail type 2) ‖ …   (ascending Type)
         ‖ SHA256(block 1) ‖ SHA256(block 2) ‖ …                      (ascending Index)
```

The binary 32-byte digests of the **encrypted** data, thumbnails first. An empty file without
thumbnails has an empty manifest, signed all the same. `ManifestSignature` = armored detached
signature of it by the address key. The Go clients leave thumbnails out.

### Extended attributes

The revision's `XAttr`: see [extended attributes](04-nodes-and-keys.md#extended-attributes).

### Request (E7)

```jsonc
// PUT drive/v2/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}
{ "ManifestSignature": "-----BEGIN PGP SIGNATURE-----…", "SignatureAddress": "user@proton.me",
  "XAttr": "-----BEGIN PGP MESSAGE-----…", "ChecksumVerified": true, "Photo": null }
// 200
{ "Code": 1000 }
```

[V] [`js/internal/upload/apiService.ts:257-278`]
[`driveTypes.ts:4940-4983`]. `BlockList`, `BlockNumber`,
`ThumbnailToken`, `State` are deprecated or ignored ("revision will always be committed (made
active)"): **the block list is not sent again**, the server uses what was uploaded. Errors (422):
2501 file not active or not a draft, 2011. The commit carries no expected revision.

### Lost commit response

A commit may succeed on the server while its response is lost. The JS SDK, on any commit error,
re-reads the link (E12) and takes the commit as done if `Link.State == 1` and
`File.ActiveRevision.RevisionID` is the draft's [V]
[`js/internal/upload/manager.ts:405-427`]. The C# SDK does so on code 2511, accepting
a revision state Active or Obsolete [V]
[`cs/Api/Files/RegularRevisionUploadBackend.cs:150-165`]. [R]
Replaying an upload from a stream already partly consumed validated a truncated file (rclone #9722).

### Revision states

`0` draft, `1` active, `2` obsolete. The commit makes the revision active and the previous one
obsolete; it stays in the history (E15). An active revision cannot be deleted (2511); the draft
revision of a draft link is not deleted on its own: delete the link [V]
[`driveTypes.ts:1011-1016`]. [R] Listing the revisions of a
draft link answers 422, code 2501 [`rclone-Proton-API-Bridge/file_upload.go:26-47`].

[O] E15 lists the open draft with its `ClientUID`; a committed revision has a null `ClientUID`, the
client's own included: `ClientUID` identifies drafts only. A draft revision reads through E13 with
`State` 0, its `ClientUID` and an empty signer.

## New revision of an existing file

```jsonc
// POST drive/v2/volumes/{volumeID}/files/{linkID}/revisions
{ "CurrentRevisionID": "<active revision expected>", "ClientUID": "<clientUid>",
  "IntendedUploadSize": 4200000 }
// 200
{ "Code": 1000, "Revision": { "ID": "<draft revision>" } }
```

[V] [`js/internal/upload/apiService.ts:137-161`]. Then U4 to U7 identically, with
these differences [V] [`js/internal/upload/manager.ts:341-369`]: no key generated —
the existing `NodeKey` and content session key are reused, so the block format follows the file's
first revision; no `Name`, `Hash` or `MIMEType`; on failure only the draft revision is deleted (E9).

The reused session key is the one decrypted when the node was loaded, whose
`ContentKeyPacketSignature` check only reports an author problem: the JS SDK uploads a new revision
under it without blocking on that signature [V] [`js/internal/upload/manager.ts:341-369`]
[`js/internal/nodes/cryptoService.ts:218-250`]. A `ContentKeyPacket` needs nothing but the
file's public key to be made, so a server that substituted its own would read every revision
uploaded after. pdrive requires the signature to be valid under the file's own (authenticated)
key, and no other key, before anything is sent ([Verification](#verification) says why); the copy
returned by the verification data (U4) must decrypt to that same key, else the upload stops before
any block and its draft is deleted.

### Optimistic control

The guard is `CurrentRevisionID` at **draft creation**; the commit carries none. The schema documents
409 "Conflict, the submitted revision is no longer up to date or another draft is open" [V]
[`driveTypes.ts:9761-9769`]. [O] A stale `CurrentRevisionID`
is refused with **409, code 2511, without `Details`**, and no draft is opened. Only one draft
revision may exist per file ("Only one draft can be created at a time",
[`driveTypes.ts:1140-1150`]): a concurrent writer is blocked
while it exists. The JS SDK takes the expected revision from its cache, the C# SDK from the caller,
and the official Windows client from its sync database.

### Draft conflicts

A name or draft conflict is code 2500 with [V]
[`driveTypes.ts:6949-6977`]:

```jsonc
{ "Code": 2500, "Error": "…",
  "Details": { "ConflictLinkID": "…",
               "ConflictRevisionID": "… or null",        // the ACTIVE revision in conflict
               "ConflictDraftRevisionID": "… or null",   // the DRAFT revision in conflict
               "ConflictDraftClientUID": "… or null" } }
```

HTTP 422 for "name already taken", 409 for "Draft already exists on this revision" [V]
[`henrybear327-go-proton-api/link.go:51-72`].

- **New file**: the JS SDK deletes the conflicting link (E8) and retries when
  `ConflictDraftRevisionID` is set and `ConflictDraftClientUID` is its own `ClientUID` (or an
  override option is set), else reports "name exists" [V]
  [`js/internal/upload/manager.ts:255-328`]. The C# SDK also requires
  `ConflictRevisionID == null` (a pure draft), stops after 3 attempts and tolerates 2501 on the
  deletion [V] [`cs/Nodes/Upload/NewFileDraftProvider.cs:148-197`].
- **New revision**: the C# SDK deletes the draft revision if it carries its own `ClientUID` (E9) and
  retries, up to 3 times; another client's draft is "A new version of this file is already being
  uploaded" [V] [`cs/Nodes/Upload/NewRevisionDraftProvider.cs:83-111`].
  The JS SDK handles nothing. [O] The 2500 of an open revision draft names it with its
  `ConflictDraftClientUID`; deleted with E9, it then reads as 2501.

### Drafts left behind

A process that dies leaves its draft on the server: a new-file draft **holds the name hash**, so
the next attempt gets 2500 with `ConflictDraftRevisionID`; only a stable `ClientUID` tells one's
own leftovers from another client's [V]
[`driveTypes.ts:1146-1149`]. Drafts are declared to live
14,400 s (4 h) and are collected after 3 h without a block [V]; the exact rule is not in any code.
[R] Leftover drafts are the most reported upload failure of third-party clients (rclone #10347: a
502 from storage, then a 2500/2501 loop). No official client resumes an upload after a restart;
the C# SDK resumes in memory with the same draft.

## Small files

[V] [`js/internal/upload/fileUploader.ts:103-125`]
[`cs/Nodes/Upload/RevisionUploadBackendFactory.cs:11-12`]: used when
`(size + thumbnails) × 1.1 < 128 KiB` (at most 119,156 bytes of plaintext) and the
`DriveSmallFileUpload` feature flag is on. The server refuses more with 200003 "Small file upload can
only be used for revisions up to 128 KiB in size (encrypted content + thumbnails)".

E10 is a `multipart/form-data` body with parts `Metadata` (JSON), `ContentBlock` (absent for an empty
file), `ThumbnailBlockType_1`, `ThumbnailBlockType_2`… [V]
[`js/internal/upload/apiService.ts:342-485`]:

```jsonc
{ "ParentLinkID": "…", "Name": "<armored>", "NameHash": "<hex>",          // NameHash, not Hash
  "NodeKey": "<armored>", "NodePassphrase": "<armored>", "NodePassphraseSignature": "<armored>",
  "SignatureEmail": "user@proton.me",                                     // not SignatureAddress
  "MIMEType": "…", "ContentKeyPacket": "<base64>", "ContentKeyPacketSignature": "<armored>",
  "ManifestSignature": "<armored>", "ContentBlockEncSignature": "<armored> or null",
  "ContentBlockVerificationToken": "<base64> or null",
  "XAttr": "<armored>", "ChecksumVerified": false, "Photo": null }
// 200
{ "Code": 1000, "LinkID": "…", "RevisionID": "…" }
```

No E4: the verification code is the last 32 bytes of the binary `ContentKeyPacket`. One block holds
the whole file. `Photo` is required even for non-photos. E11 takes `CurrentRevisionID`,
`SignatureEmail`, `ManifestSignature`, `ContentBlockEncSignature`, `ContentBlockVerificationToken`,
`XAttr`, `ChecksumVerified`. The request creates and commits at once, so it is **not idempotent**: a
replay after an unacknowledged success gets 2500 on its own file; the C# SDK never replays it and
falls back to the normal path [V] [`cs/Nodes/Upload/FileUploader.cs:165-184`].
Errors: 400 bad metadata, 409 name collision, 422 with 2501, 2011, 200003, 200002, 2001, 200701,
2511, 200300.

## Download

### Revision and blocks (E13)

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
                  "EncSignature": "(deprecated)", "SignatureEmail": "(deprecated)", "URL": "(deprecated)" } ],
    "Photo": null } }
```

[V] [`driveTypes.ts:6978-7071`]. `Blocks[].Hash` is the SHA-256
the **server** computed of the block it received. Pagination: the JS SDK asks pages of 20 from
index 1, then from the last index + 1, until `Blocks` is empty; the C# SDK pages of 10, stops at a
short page and requires consecutive indices [V]
[`cs/Nodes/Download/RevisionReader.cs:277-364`]. [O] `PageSize` is
honored. `NoBlockUrls=true` reads the metadata only; `PageSize=1&FromBlockIndex=<i>` refreshes one
block's URL.

### Block (E14)

`GET {BareURL}` with `pm-storage-token: {Token}`; the body is the raw encrypted block [V]
[`js/internal/apiService/apiService.ts:215-221`]. An expired token is HTTP 404: ask E13
for that block again. The session key from the file's `ContentKeyPacket` decrypts each block, a
self-contained data packet; MDC (v1) or AEAD tags (v2) make a tampered block an error.

### Verification

| Check | JS SDK | C# SDK |
|---|---|---|
| SHA-256 of the encrypted block = `Blocks[].Hash` | yes | no (recomputes for the manifest) |
| Block signature (`EncSignature`) | no: "We plan to drop signatures of individual blocks" | no |
| Manifest signature | yes, **at the end** | yes |
| `ContentKeyPacketSignature`, `XAttr` signature | at node load, non-blocking | same |
| SHA-1 of the plaintext vs `XAttr` | no | no |

[V] [`js/internal/download/cryptoService.ts:32-125`]
[`cs/Nodes/Download/RevisionReader.cs:366-385`]. The manifest is
rebuilt as on upload (thumbnails by `Type`, then blocks by `Index`) and verified with the public keys
of the revision's `SignatureEmail`, or the node key when it is null. The JS SDK writes each block out
**before** the manifest is verified and reports a bad signature as "complete with signature issues";
a missing signature is a plain error. The "Crypto V1" model cannot authenticate the author before
the whole file is read; the `XAttr` signature is the early hint [V]
[`js/internal/nodes/cryptoService.ts:581-590`]. [O] Files of 0 B, 1 B, 4 MiB,
4 MiB + 1 and 20 MiB uploaded in the crypto 1.5 format read back identical through these checks.

Seeking needs `BlockSizes`: position → block index and offset by accumulation; the JS seekable stream
checks neither block hashes nor the manifest [V]
[`js/internal/download/fileDownloader.ts:63-158`].

pdrive differs: before any block is fetched, the file's key chain, its `ContentKeyPacketSignature`
(by the file's key or an own authenticated address key, as older clients signed it) and its
manifest signature (by the account's own authenticated address keys only: never keys fetched for
another address, never the node key standing in for a missing signer) must all be valid, and the
content is written out only once the manifest verifies. The address key is accepted for the
content key here only: the manifest signs the hashes of the encrypted blocks, so a content key
the server substituted cannot decrypt them. A new revision, which encrypts under the key, takes
the file's key alone: a manifest is signed by the address key, and for a one-block file without
thumbnails it is 32 bytes the server holds, exactly an AES-256 session key; a signature carries
no context, so an address-key signature would let such a manifest pass for a content key.

## Comparing without downloading

| Data | Where | Nature |
|---|---|---|
| SHA-1 of the plaintext | `XAttr.Common.Digests.SHA1` | claimed by the uploader |
| Plaintext size, block sizes, modification time | `XAttr.Common` | claimed |
| SHA-256 of each encrypted block | `Revision.Blocks[].Hash` | computed by the server |
| Encrypted size | `Revision.Size`, `ActiveRevision.EncryptedSize` | server |
| Quota used by the file | `File.TotalEncryptedSize` (all revisions) | server |
| SHA-1 checked at upload | `ChecksumVerified` | claimed |

[V] [`driveTypes.ts:4632-4659`]. `RevisionID` changes with
every new content: the identity of a remote content, what the Windows client stores. Equality of
content: decrypt and verify `XAttr`, compare `SHA1` (case-insensitively) and `Size`, as the official
CLI does before skipping an upload [V] [`cli/commands/fileSystem/commandFileSystemUpload.ts:280-284`].
The `XAttr` or its SHA-1 may be missing on old files; server digests are of the ciphertext and
cannot be reproduced locally. The node's `ModifyTime` changes on moves and commits: not an identity.

## Constants

| Constant | Value |
|---|---|
| Plaintext block | 4,194,304 bytes |
| Encrypted block maximum | 5,300,000 bytes |
| Encrypted thumbnail maximum | 69,632 (types 1, 3), 1,052,672 (type 2) |
| `XAttr` maximum | 65,535 bytes |
| Draft lifetime | 14,400 s |
| Upload / download token | 10,800 s / 1,800 s |
| Verification code | 32 bytes |
| Small-file threshold | 131,072 bytes, estimated encrypted (plaintext × 1.1) |
| AEAD chunk (C#) | 131,072 bytes |
| `IntendedUploadSize` rounding (JS) | 100,000 bytes, `null` below 200,000 |

[V] [`driveTypes.ts:3312-3325`]. Parallelism of the official
clients: at most 5 file uploads (JS), 6 block transfers in total (C#), 4 file transfers (Windows) [V]
[`cs/ProtonDriveClient.cs:28`].

<!-- links -->
[`cli/clientUid.ts:18-41`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/clientUid.ts#L18-L41
[`cli/commands/fileSystem/commandFileSystemUpload.ts:280-284`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/commands/fileSystem/commandFileSystemUpload.ts#L280-L284
[`cs/Api/Files/FilesApiClient.cs`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/Files/FilesApiClient.cs
[`cs/Api/Files/RegularRevisionUploadBackend.cs:150-165`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/Files/RegularRevisionUploadBackend.cs#L150-L165
[`cs/Api/Storage/StorageApiClient.cs:20-36`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/Storage/StorageApiClient.cs#L20-L36
[`cs/Nodes/Download/RevisionReader.cs:277-364`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Download/RevisionReader.cs#L277-L364
[`cs/Nodes/Download/RevisionReader.cs:366-385`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Download/RevisionReader.cs#L366-L385
[`cs/Nodes/Upload/ContentEncryptionOperations.cs:135-184`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/ContentEncryptionOperations.cs#L135-L184
[`cs/Nodes/Upload/ContentEncryptionOperations.cs:168-170`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/ContentEncryptionOperations.cs#L168-L170
[`cs/Nodes/Upload/FileUploader.cs:165-184`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/FileUploader.cs#L165-L184
[`cs/Nodes/Upload/NewFileDraftProvider.cs:148-197`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewFileDraftProvider.cs#L148-L197
[`cs/Nodes/Upload/NewFileDraftProvider.cs:91-146`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewFileDraftProvider.cs#L91-L146
[`cs/Nodes/Upload/NewRevisionDraftProvider.cs:83-111`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewRevisionDraftProvider.cs#L83-L111
[`cs/Nodes/Upload/RevisionUploadBackendFactory.cs:11-12`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/RevisionUploadBackendFactory.cs#L11-L12
[`cs/Nodes/Upload/RevisionWriter.cs:184-200`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/RevisionWriter.cs#L184-L200
[`cs/Nodes/Upload/Verification/BlockVerifierBase.cs:8-46`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/Verification/BlockVerifierBase.cs#L8-L46
[`cs/ProtonDriveClient.cs:28`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/ProtonDriveClient.cs#L28
[`driveTypes.ts:1011-1016`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1011-L1016
[`driveTypes.ts:1140-1150`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1140-L1150
[`driveTypes.ts:1146-1149`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1146-L1149
[`driveTypes.ts:3312-3325`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3312-L3325
[`driveTypes.ts:4622-4625`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4622-L4625
[`driveTypes.ts:4632-4659`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4632-L4659
[`driveTypes.ts:4940-4983`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4940-L4983
[`driveTypes.ts:5003-5049`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5003-L5049
[`driveTypes.ts:5185-5194`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5185-L5194
[`driveTypes.ts:5229-5232`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5229-L5232
[`driveTypes.ts:5233-5330`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5233-L5330
[`driveTypes.ts:5234-5235`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5234-L5235
[`driveTypes.ts:5238-5243`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5238-L5243
[`driveTypes.ts:6949-6977`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6949-L6977
[`driveTypes.ts:6978-7071`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6978-L7071
[`driveTypes.ts:9598-9616`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L9598-L9616
[`driveTypes.ts:9761-9769`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L9761-L9769
[`henrybear327-go-proton-api/link.go:51-72`]: https://github.com/henrybear327/go-proton-api/blob/9ee38cb0a689389c55f85c6cba9304d9352b76e0/link.go#L51-L72
[`js/crypto/driveCrypto.ts:117-147`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L117-L147
[`js/crypto/driveCrypto.ts:395-412`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L395-L412
[`js/crypto/driveCrypto.ts:546-564`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L546-L564
[`js/crypto/driveCrypto.ts:722-817`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L722-L817
[`js/internal/apiService/apiService.ts:215-221`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/apiService.ts#L215-L221
[`js/internal/download/apiService.ts:7-159`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/download/apiService.ts#L7-L159
[`js/internal/download/cryptoService.ts:32-125`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/download/cryptoService.ts#L32-L125
[`js/internal/download/fileDownloader.ts:63-158`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/download/fileDownloader.ts#L63-L158
[`js/internal/download/fileDownloader.ts:73-78`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/download/fileDownloader.ts#L73-L78
[`js/internal/nodes/cryptoService.ts:218-250`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L218-L250
[`js/internal/nodes/cryptoService.ts:581-590`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L581-L590
[`js/internal/upload/apiService.ts:101-110`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L101-L110
[`js/internal/upload/apiService.ts:113-134`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L113-L134
[`js/internal/upload/apiService.ts:137-161`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L137-L161
[`js/internal/upload/apiService.ts:200-255`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L200-L255
[`js/internal/upload/apiService.ts:257-278`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L257-L278
[`js/internal/upload/apiService.ts:301-322`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L301-L322
[`js/internal/upload/apiService.ts:342-485`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L342-L485
[`js/internal/upload/apiService.ts:83-485`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/apiService.ts#L83-L485
[`js/internal/upload/blockVerifier.ts:35-42`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/blockVerifier.ts#L35-L42
[`js/internal/upload/blockVerifier.ts:46-65`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/blockVerifier.ts#L46-L65
[`js/internal/upload/cryptoService.ts:138-164`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/cryptoService.ts#L138-L164
[`js/internal/upload/cryptoService.ts:203-231`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/cryptoService.ts#L203-L231
[`js/internal/upload/cryptoService.ts:35-70`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/cryptoService.ts#L35-L70
[`js/internal/upload/fileUploader.ts:103-125`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/fileUploader.ts#L103-L125
[`js/internal/upload/fileUploader.ts:137-142`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/fileUploader.ts#L137-L142
[`js/internal/upload/manager.ts:177`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/manager.ts#L177
[`js/internal/upload/manager.ts:255-328`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/manager.ts#L255-L328
[`js/internal/upload/manager.ts:341-369`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/manager.ts#L341-L369
[`js/internal/upload/manager.ts:405-427`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/manager.ts#L405-L427
[`js/internal/upload/streamUploader.ts:24`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/streamUploader.ts#L24
[`js/internal/upload/streamUploader.ts:466-470`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/streamUploader.ts#L466-L470
[`js/internal/upload/streamUploader.ts:538-558`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/streamUploader.ts#L538-L558
[`js/internal/upload/streamUploader.ts:632-673`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/streamUploader.ts#L632-L673
[`js/internal/upload/streamUploader.ts:706-714`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/streamUploader.ts#L706-L714
[`rclone-Proton-API-Bridge/file_upload.go:26-47`]: https://github.com/rclone/Proton-API-Bridge/blob/9d772d08d663a66cedbcbef759dd764cce7c8def/file_upload.go#L26-L47
[`rclone-go-proton-api/block.go:35-41`]: https://github.com/rclone/go-proton-api/blob/4e6ddcf7354cbb9f766580bd60823f50e9af61d7/block.go#L35-L41
[`windows-drive/…/Client/ResponseCode.cs:78-81`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Shared/Client/ResponseCode.cs#L78-L81
