# Volumes, shares, nodes and keys

## Data model

[V] [`driveTypes.ts:3443-3457`] [`driveTypes.ts:6078-6087`] [`driveTypes.ts:4572-4581`] [`driveTypes.ts:5111-5115`]:

- **Volume**: the storage and quota container. `State` 1 active, 3 locked; `Type` 1 normal, 2
  photos, 3 organization. A user owns zero to two volumes (normal and photos).
- **Share**: the cryptographic entry point of a subtree. `Type` 1 `Main` (root of "My files"), 2
  `Standard` (collaborative), 3 `Device` (root of a computer), 4 `Photo`, 5 `Organization`;
  `State` 1 active, 2 deleted, 3 restored, 6 locked.
- **Link** (node): `Type` 1 folder, 2 file, 3 album; `State` 0 draft, 1 active, 2 trashed. The C#
  enumeration adds 3 (deleted, awaiting collection) and 4 (being restored), which "should not
  appear in responses" [`cs/Api/Links/LinkState.cs:9-31`]. A draft
  receiving no block for 3 hours is collected.
- **Revision**: `State` 0 draft, 1 active, 2 obsolete (the SDK says "superseded").
- Constants announced by the API: encrypted block ≤ 5,300,000 bytes, thumbnail ≤ 69,632 bytes,
  extended attributes ≤ 65,535 bytes, revision draft lifetime 14,400 s, upload token 10,800 s,
  download token 1,800 s [V] [`driveTypes.ts:3312-3325`].
  None is used by the SDK code.

## Key hierarchy

```
address key(s)  (the address is Share.AddressID)
  └─ decrypts Share.Passphrase ──► unlocks Share.Key                     (share key)
       └─ decrypts NodePassphrase and Name of the root ──► NodeKey      (root node key)
            ├─ decrypts the folder's NodeHashKey (HMAC key for the names of its children)
            └─ decrypts NodePassphrase and Name of each child ──► child NodeKey
                 ├─ folder: NodeHashKey, XAttr
                 └─ file: ContentKeyPacket ──► content session key; revision XAttr
```

The **parent key** of a node is its parent node's key, or the share key for a root (`ParentLinkID`
null) [V] [`js/internal/nodes/nodesAccess.ts:409-433`].

### Who encrypts and signs what

| Field | Plaintext | Encrypted for | Signed by (on write) | Verified with (on read) | Encoding |
|---|---|---|---|---|---|
| `Share.Key` | the share's private key | locked by the passphrase (P3) | — | — | armored key |
| `Share.Passphrase` | P1 | the address's primary key | detached, same address key → `PassphraseSignature` | keys of `Share.CreatorEmail` | armored message |
| `Link.NodeKey` | the node's private key | locked by the passphrase (P3) | — | — | armored key |
| `Link.NodePassphrase` | P1 | parent key (P5) | detached, address key of `SignatureEmail` → `NodePassphraseSignature` | keys of `SignatureEmail`; if null, the parent key | armored message |
| `Link.Name` | UTF-8 name | parent key (P4) | inline, address key of `NameSignatureEmail` | keys of `NameSignatureEmail`; if null, the parent key | armored message |
| `Folder.NodeHashKey` | hash key (opaque bytes) | the node's own key (P4) | inline, the node key (JS) or the address key (older clients, C# roots) | the node key **and** the keys of `SignatureEmail` | armored message |
| `Folder.XAttr` | JSON | node key (P4, compressed) | inline, address key of `SignatureEmail` | keys of `SignatureEmail`; if null, the node key | armored message |
| `File.ContentKeyPacket` | content session key | the file's node key (P8) | detached signature **of the raw session key bytes** by the node key → `ContentKeyPacketSignature` | the node key and the keys of `SignatureEmail` | binary PKESK in base64 |
| `ActiveRevision.XAttr` | JSON | node key (P4, compressed) | inline, address key of the revision's `SignatureEmail` | those keys; if null, the node key | armored message |

[V] [`js/internal/shares/cryptoService.ts:42-113`]
[`js/crypto/driveCrypto.ts:67-147`] [`js/crypto/driveCrypto.ts:194-233`] [`js/crypto/driveCrypto.ts:418-590`]
[`js/internal/nodes/cryptoService.ts:96-117`]. Block-level fields are in
[upload](06-upload-download.md#who-encrypts-and-signs-what).

### Signing address

The address that signs a write (**S-SIGNER**) is not the account's primary address but the member
address of the context share: the `AddressID` of the root share of the node's subtree. The JS SDK
walks up to the root, reads its share with `GET drive/shares/{shareID}` and takes `AddressID`, then
that address's primary key; `SignatureEmail`, `NameSignatureEmail` and `SignatureAddress` carry
that address's email [V] [`js/internal/nodes/nodesAccess.ts:468-495`]
[`js/internal/shares/manager.ts:176-196`]. The C# SDK gets the same share from
`GET drive/volumes/{volumeID}/links/{linkID}/context` → `ContextShareID` [V]
[`cs/Nodes/NodeOperations.cs:340-348`]. The two addresses differ
once the user has changed primary address after creating the volume. [V] The server requires the
commit's `SignatureAddress` to be the share member's address
[`driveTypes.ts:4940-4983`].

### Session keys reused for life

The session key of the **name** and that of the **passphrase** are fixed when the node is created
and **must be reused** on every rename and move, because shares pointing at the link depend on
them [V] [`driveTypes.ts:897-900`] [`driveTypes.ts:946-949`]
[`js/internal/nodes/nodesAccess.ts:448-466`].

### S-KEY: unlocking a share or node key

Inputs: the armored key, the armored passphrase, its detached signature (may be missing), the
decryption keys, the verification keys [V] [`js/crypto/driveCrypto.ts:194-233`]:

1. P6: the passphrase's session key, from its PKESK, with the decryption keys; failure is fatal.
2. P7: decrypt the passphrase with it, verify the detached signature ("Signature is missing" if
   absent).
3. Decode the bytes as **strict UTF-8**: the passphrase.
4. Unlock the armored key with it.
5. Keep the passphrase, the key, the passphrase's session key and the verification result. A
   signature problem never fails the operation.

### Anonymous nodes

A node whose `SignatureEmail` is null was created by someone not signed in, through a public link
with write access: its passphrase and name are signed by the **parent node's key**, its attributes
by its own key [V] [`js/internal/nodes/cryptoService.ts:100-117`]. On read, it is
verified with the parent key (none for a root: the author is "valid anonymous"). Moving or copying
it requires a new `NodePassphraseSignature` and `SignatureEmail` [V]
[`driveTypes.ts:4866-4875`].

## Bootstrap

### S-BOOT: "My files"

1. `GET drive/v2/shares/my-files` [V] [`js/internal/shares/apiService.ts:35-50`]
   [`driveTypes.ts:6052-6077`]:

   ```json
   { "Code": 1000,
     "Volume": { "VolumeID": "...", "UsedSpace": 0 },
     "Share":  { "ShareID": "...", "CreatorEmail": "...", "AddressID": "...",
                 "Key": "<armored private key>", "Passphrase": "<armored message>",
                 "PassphraseSignature": "<armored signature>" },
     "Link":   { "Link": { ... }, "Folder": { ... }, "Sharing": { ... }, "Membership": null } }
   ```

   `Link` has the shape of a [loaded folder](#loading-nodes-in-batches); it can be used directly.
2. `Code 2501`: the account has no active volume [V]
   [`js/internal/shares/manager.ts:76-80`]. An HTTP 404 is not this case.
3. Share key: S-KEY with all the private keys of the address `Share.AddressID`, verified with the
   public keys of `Share.CreatorEmail`. A decryption failure is fatal, a verification failure only
   reported (the C# SDK does not verify it) [V]
   [`js/internal/shares/cryptoService.ts:69-101`].
4. The root has a null `ParentLinkID`, a null `NameHash`, and `Sharing.ShareID` equal to the root
   share: that is what says which share key opens it. It decrypts like any folder (S-NODE) with the
   share key as parent key; its name is `root` when an SDK created the volume [V]
   [`js/internal/nodes/nodesAccess.ts:425-429`]. [O] The real root has no `XAttr`,
   a null `Sharing` and a null `ParentLinkID`.

Other entry points: `GET drive/volumes`, `GET drive/volumes/{volumeID}` (→ `Volume.Share.ShareID`),
`GET drive/shares?ShareType=1`, `GET drive/shares/{shareID}`. The latter returns `ShareID`,
`VolumeID`, `Type`, `State`, `Creator` (an email, not `CreatorEmail`), `LinkID` (root), `Key`,
`Passphrase`, `PassphraseSignature`, `AddressID` (null if the user is not a direct member — such a
share cannot be a root share), `Memberships[]` [V]
[`js/internal/shares/apiService.ts:155-176`].

### S-VOLCREATE: creating the volume

On 2501 the SDK creates a volume with the primary address's primary key [V]
[`js/internal/shares/manager.ts:96-114`]
[`js/internal/shares/cryptoService.ts:42-67`]: share key (P1, P2, P3), its
passphrase encrypted to the address key with a detached signature (P5); root folder key, its
passphrase encrypted to the **share key**, signed by the address key; `FolderName` = P4 of `root`
for the share key; `FolderHashKey` = P4 of a hash key for the folder key. Then `POST drive/volumes`
with `AddressID`, `AddressKeyID`, `ShareKey`, `SharePassphrase`, `SharePassphraseSignature`,
`FolderName`, `FolderKey`, `FolderPassphrase`, `FolderPassphraseSignature`, `FolderHashKey` →
`Volume.VolumeID`, `Volume.Share.ShareID`, `Volume.Share.LinkID` [V]
[`driveTypes.ts:6808-6864`]. If the user owns a **locked**
volume (after a password reset), this call reactivates it with a new root share instead [V]
[`driveTypes.ts:3194-3203`].

## Reading

### Listing a folder

`GET drive/v2/volumes/{volumeID}/folders/{linkID}/children[?AnchorID=…][&FoldersOnly=1]` →
`{"Code": 1000, "LinkIDs": [...], "AnchorID": "..." | null, "More": bool}` [V]
[`js/internal/nodes/apiService.ts:287-317`]
[`driveTypes.ts:4432-4444`]:

- only identifiers; no sort, no page size parameter; order not guaranteed;
- call again with `AnchorID` while `More` is true. [O] `AnchorID` is present **also on the last
  page**: only `More` ends the listing;
- errors 2011 (no access), 2032 (share temporarily disabled);
- [O] trashed children are **not** listed (gone at once after a trash, back at once after a
  restore). Drafts: not observed.

### Loading nodes in batches

`POST drive/v2/volumes/{volumeID}/links` `{"LinkIDs": [...]}` → `{"Code": 1000, "Links": [...]}`
[V] [`js/internal/nodes/apiService.ts:684-697`]. A read despite the method: it can
be replayed. **An ID that does not exist or is no longer accessible is simply absent from `Links`**,
with no error; a missing or locked volume fails the request [V]
[`js/internal/nodes/apiService.ts:231-234`]. [O] `Code` 1000 on this route too.
Each element [V] [`driveTypes.ts:4591-4757`]:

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

Meaning [V] [`js/internal/nodes/apiService.ts:758-902`]:

- `Type` 1 with `Folder`, 2 with `File`, 3 album. A file with a null `ActiveRevision` is a
  **draft**, hidden by the JS SDK; the C# SDK treats `State` 0 as the draft mark.
- `TrashTime` null or 0: not trashed (the types say null, the JS tests use 0).
- `Sharing` present: shared; `Sharing.ShareURLID`: shared by public link.
- `ThirdParty` ("created by a 3rd party client (determined on a best-effort basis)") and `Sdk`
  ("created via the Drive SDK") label each node and revision by origin [V]
  [`driveTypes.ts:4610-4613`].
- `MediaType`, `EncryptedSize` and `TotalEncryptedSize` (all revisions, the quota used) are in
  clear. The real size is only in the encrypted attributes.
- `ModifyTime` is the server's modification time (rename, move, commit), not the file's: it is not
  an identity of content [V] [`js/interface/nodes.ts:93-96`].
- [O] An active file may have no `XAttr` at all (uploaded by an old client): size, SHA-1 and date
  unknown. `SignatureEmail` is one of the account's addresses on nodes the account wrote.

### S-NODE: decrypting a node

With the loaded link and its parent key [V]
[`js/internal/nodes/cryptoService.ts:85-312`]:

1. **Parent key**: the parent node's (load missing ancestors by ID, up to a known key or the root;
   detect cycles), or for a root the key of share `Sharing.ShareID`.
2. **Verification keys**: `signatureKeys` = keys of `SignatureEmail`, else none; `parentKeys` =
   the parent key if any; `keysForKey` = `signatureKeys` if `SignatureEmail` is set, else
   `parentKeys`; `keysForName` = `keysForKey` if `NameSignatureEmail == SignatureEmail`, else the
   keys of `NameSignatureEmail`, else `parentKeys`.
3. **Node key**: S-KEY(`NodeKey`, `NodePassphrase`, `NodePassphraseSignature`, parent key,
   `keysForKey`). On failure the node has no key (its descendants cannot be decrypted) but its name
   is still decrypted.
4. **Name**: P7 with the parent key, inline signature checked with `keysForName`. A missing
   signature is tolerated for nodes created before 2021-01-01 [V]
   [`js/internal/nodes/cryptoService.ts:347-395`].
5. **Folder**: hash key = P7 of `NodeHashKey` with the node key, checked with the node key and
   `signatureKeys` (missing signature tolerated before 2021-08-01); the result is opaque bytes,
   used as is as the HMAC key [`js/internal/nodes/cryptoService.ts:533-571`].
   `XAttr` = P7 with the node key, checked with `signatureKeys` (the node key if anonymous).
   Without the hash key, no child can be created or renamed.
6. **File**: content session key = P6 of base64-decoded `ContentKeyPacket` with the node key; its
   signature (over the session key bytes) checked with the node key and `keysForKey`. For nodes of
   the user's own volume created before 2023 whose check fails, the JS SDK retries with every key of
   every address [`js/internal/nodes/cryptoService.ts:647-709`]. Revision `XAttr`
   = P7 with the node key, checked with the keys of the revision's `SignatureEmail` (else the node
   key). The session key decrypted here is the one a new revision reuses, whatever its signature
   check said [V] [`js/internal/upload/manager.ts:341-369`]
   ([New revision](06-upload-download.md#new-revision-of-an-existing-file)).

A node whose parent key cannot be obtained comes out "degraded": name and authors in error [V]
[`js/internal/nodes/nodesAccess.ts:335-403`].

### When a signature does not verify

Never blocking in the official clients: the node is returned with its key, name or content author
in error ("Missing signature for …", "Verification keys for … are not available", "Signature
verification for … failed") [V] [`js/internal/errors.ts:17-43`], and a
`verificationError` metric is sent, so these cases exist in production [V]
[`js/internal/nodes/cryptoReporter.ts:60-95`]. The C# SDK applies none of the date
tolerances. [O] On a real account, every signature of every node read was valid.

pdrive reports the same problems but, having no one to judge a warning, refuses writes under a
node whose key chain is not authenticated by the account's own active keys, and downloads that do
not verify (DEVELOPER_GUIDE § Talking to Proton). Signatures here carry no context, and the same
address and user keys sign data the server holds in clear (manifests, other Proton
applications' signed parts): pdrive counts a secret's signature only if the secret has the shape
the clients generate (P1 for passphrases; P1 or 32 bytes for a hash key, the C# SDK's being raw
bytes [V] [`cs/Cryptography/CryptoGenerator.cs:28-31`]) and, for a content key a new revision
encrypts under or a hash key, only if the node's own key made it (the address key only for a
root's hash key, which the C# SDK signs with it [V] [`cs/Volumes/VolumeOperations.cs:228-260`]; a
download also accepts an own address key for the content key, the manifest vouching for the
blocks). Older iOS and Android clients signed every folder's hash key with the address key
[V] [`js/crypto/driveCrypto.ts:524-529`]; below the root, pdrive refuses those by decision, so
nothing is created, renamed or moved in such folders (DEVELOPER_GUIDE § Known limits).

## Password reset

What a password reset does to Drive, read in the web client (Drive app, `useDefaultShare`,
`useLockedVolume`; the account's key reactivation) [V], the server's side not observed [S]:

1. The reset revokes every session and makes every user and address key inactive; new keys are
   made. The volume and its shares become locked (volume `State` 3): their passphrases stay
   encrypted to keys nobody can unlock any more [S].
2. Opening Drive in the web app, with no active regular volume, calls `POST drive/volumes`
   ([S-VOLCREATE](#s-volcreate-creating-the-volume)), which reactivates the locked volume with a
   **new, empty root share and folder**; the old tree stays locked beside it [V].
3. To get the files back, the user reactivates the previous keys (old password, recovery phrase or
   file, trusted device). A reactivated user key comes back active, locked with the current key
   passphrase; a reactivated address key gets a new token signed by the current user key [V].
   Both then unlock and are authenticated through the normal chain.
4. The web app restores the locked tree as a folder under the new root: its passphrase
   re-encrypted and re-signed with the current address key, everything below it keeping the
   signatures of the reactivated keys [V].

Until stage 2, `my-files` answers 2501, or its share passphrase opens with no active key [S]. A
key never reactivated stays inactive: what it signed verifies with no authenticated key.
pdrive names each stage and stops where only the user can act: a locked Drive is a named stop, a
new root stops the root guard, and pdrive never calls `POST drive/volumes`.

## Names

### Encryption

P4 of the UTF-8 bytes, for the parent key, signed inline by the signing address; on rename and
move, **with the original session key** (P6 of the current `Name` with the current parent key) [V]
[`js/internal/nodes/cryptoService.ts:397-399`] [`js/internal/nodes/cryptoService.ts:833-838`]. The root of a volume or
device has its name encrypted for the share key.

### Name hash

`Hash` = lowercase hexadecimal (64 characters) of **HMAC-SHA256(key = the parent folder's hash
key, message = UTF-8 bytes of the name)** (P10) [V]
[`js/crypto/driveCrypto.ts:442-447`]. Called `Hash` on write and `NameHash` on
read; roots have none.

- The HMAC key is the decrypted `NodeHashKey` bytes, **not decoded**: the JS SDK generates 32 random
  bytes in base64 and uses the 44 ASCII bytes, the C# SDK 32 raw bytes; both coexist [V]
  [`js/crypto/driveCrypto.ts:418-440`]
  [`cs/Cryptography/CryptoGenerator.cs:28-31`].
- Uniqueness in a folder is on this hash, so **exact to the byte**: no Unicode normalization, no
  case folding anywhere [V]. `a.txt` and `A.txt` coexist, as do the NFC and NFD forms of a name.
- Vectors [V] [`js/integration-tests/nodesCrypto.test.ts:37-40`] [`js/integration-tests/nodesCrypto.test.ts:128`] [`js/integration-tests/nodesCrypto.test.ts:196`]:
  key = the 44 ASCII bytes of `+q1jLrJ6NiKSF/7/6eB4zgBAeUygMdTZ5rdp3WRkF+A=`; `new folder` →
  `758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a`; `changed name` →
  `3b97d84974c61c722d2b2da26ba918cf910a1c8d101b0ca5914d2841d6aad12c`.

### Validation

Both SDKs check only: non-empty, and at most 255 **UTF-16 units** [V]
[`js/internal/nodes/validations.ts:5-23`]. No check of `/`, `.` or `..` (the JS
CHANGELOG notes "Remove slash validation name after decryption"); the web client refuses `/` on
input [V] [`WebClients/…/internal/validateNodeName.ts:33-41`]. The
server sees only ciphertext and cannot validate. A remote name may therefore contain `/` or NUL, be
`.` or `..`, or exceed 255 UTF-8 bytes. An invalid name read is reported as a name error carrying
the raw name, without failing the node (for files, the JS SDK does not even apply the check,
[`js/internal/nodes/nodesAccess.ts:547-578`]).

### Available name

`POST drive/v2/volumes/{volumeID}/links/{parentLinkID}/checkAvailableHashes`
`{"Hashes": ["<hex>", ...], "ClientUID": ["<uid>"] | null}` →
`{"AvailableHashes": [...], "PendingHashes": [{"Hash", "RevisionID", "LinkID", "ClientUID"}]}`;
`PendingHashes` are hashes held by drafts, those of the given `ClientUID`s excluded [V]
[`js/internal/nodes/apiService.ts:628-658`]
[`driveTypes.ts:4445-4469`]. The SDK tries the name, then
`name (1).ext`, `name (2).ext`… in batches of 10 up to 1000; for a folder the index goes at the end
[V] [`js/internal/nodes/nodeName.ts:4-26`].

## Extended attributes

JSON, encrypted for the node key, signed by the signing address, compressed (P4). Folder (only
written when a modification date is given):

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z"}}
```

File, on each revision [V] [`js/internal/nodes/extendedAttributes.ts:86-114`]:

```json
{"Common":{"ModificationTime":"2009-02-13T23:31:30.000Z","Size":1234,"BlockSizes":[1200,34],"Digests":{"SHA1":"<hex>"}},"Media":{"Width":100,"Height":100}}
```

- `ModificationTime`: ISO 8601. JS writes `toISOString()` (UTC, milliseconds, `Z`); C# the "O"
  format with the offset; Go `2006-01-02T15:04:05-0700` [V]
  [`cs/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:36-46`]
  [`Proton-API-Bridge/file_upload.go:458`]. Omitted if unknown.
- `Size`: plaintext size; `BlockSizes`: plaintext size of each block, in index order (`[]` for an
  empty file); `Digests.SHA1`: SHA-1 of the whole plaintext, hexadecimal — [R] some clients wrote
  it in uppercase (rclone #7345, compared case-insensitively since).
- Other top-level keys (`Media`, `Camera`, `Location`…) are additional metadata; `Common` is
  reserved.
- Tolerant reading in the JS SDK: invalid JSON → no attributes; a mistyped field → ignored; empty
  `BlockSizes` or with a value ≤ 0 → ignored; for revisions created before 2025, `BlockSizes` is
  re-sorted (an old Windows client wrote them out of order) [V]
  [`js/internal/nodes/extendedAttributes.ts:116-220`].
- Every value is **claimed** by the writing client, never checked by the server; the SDK names them
  `claimedSize`, `claimedModificationTime`, `claimedDigests` [V]
  [`js/interface/nodes.ts:188-214`]. A folder's attributes cannot be changed after
  creation.
- The 65,535-byte limit is declared without saying whether it counts plaintext, compressed or
  armored bytes; `BlockSizes` grows by about 8 bytes per 4 MiB block [S].

## UIDs

The SDKs address nodes by UIDs joined with `~`: node `{VolumeID}~{LinkID}`, revision
`{VolumeID}~{LinkID}~{RevisionID}`, thumbnail `{VolumeID}~{LinkID}~{ThumbnailID}`, device
`{DeviceID}`; the event scope of a node is its `VolumeID` and never changes [V]
[`js/internal/uids.ts:1-78`]. A convention of the SDKs, not of the API: the API takes
raw IDs, and recent routes are addressed by volume, never by share.

## Devices

A device (a computer) is a **share of type 3** in the main volume, with its own root node whose
encrypted name is the computer's [V] [`js/internal/devices/cryptoService.ts:16-69`]:

- `GET drive/devices` → `Devices[]`, each `Device {DeviceID, VolumeID, SyncState, Type,
  LastSyncTime, CreateTime, ModifyTime}` and `Share {ShareID, LinkID}`; `Type` 1 Windows, 2 macOS,
  3 Linux; `SyncState` 0 off, 1 on [V] [`driveTypes.ts:3777-3860`].
- `POST drive/devices` with `Device {Type, SyncState: 0}`, `Share {AddressID, AddressKeyID, Key,
  Passphrase, PassphraseSignature}`, `Link {Name, NodeKey, NodePassphrase,
  NodePassphraseSignature, NodeHashKey}`, built like S-VOLCREATE; `PUT drive/devices/{id}`
  (`SyncState`, `LastSyncTime`: "only for desktop clients"); `DELETE drive/devices/{id}` [V]
  [`js/internal/devices/apiService.ts:52-122`].
- Device roots are links without a parent in the main volume's event stream.

The official Windows client syncs "My files" itself (its `CloudFiles` mapping) and uses devices
only for backups of other folders [V]
[`windows-drive/…/Proton.Drive.Sdk.Sync.Shared/MappingType.cs:3-40`]: syncing "My files"
needs no device.

<!-- links -->
[`Proton-API-Bridge/file_upload.go:458`]: https://github.com/henrybear327/Proton-API-Bridge/blob/4ab06a053b2034ea9e3cbe6664620adcc384882d/file_upload.go#L458
[`WebClients/…/internal/validateNodeName.ts:33-41`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/drive/modules/validation/internal/validateNodeName.ts#L33-L41
[`cs/Api/Links/LinkState.cs:9-31`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/Links/LinkState.cs#L9-L31
[`cs/Cryptography/CryptoGenerator.cs:28-31`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Cryptography/CryptoGenerator.cs#L28-L31
[`cs/Nodes/NodeOperations.cs:340-348`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/NodeOperations.cs#L340-L348
[`cs/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs:36-46`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Serialization/Iso8601DateTimeOffsetResultJsonConverter.cs#L36-L46
[`cs/Volumes/VolumeOperations.cs:228-260`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Volumes/VolumeOperations.cs#L228-L260
[`driveTypes.ts:3194-3203`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3194-L3203
[`driveTypes.ts:3312-3325`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3312-L3325
[`driveTypes.ts:3443-3457`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3443-L3457
[`driveTypes.ts:3777-3860`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3777-L3860
[`driveTypes.ts:4432-4444`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4432-L4444
[`driveTypes.ts:4445-4469`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4445-L4469
[`driveTypes.ts:4572-4581`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4572-L4581
[`driveTypes.ts:4591-4757`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4591-L4757
[`driveTypes.ts:4610-4613`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4610-L4613
[`driveTypes.ts:4866-4875`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4866-L4875
[`driveTypes.ts:4940-4983`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4940-L4983
[`driveTypes.ts:5111-5115`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5111-L5115
[`driveTypes.ts:6052-6077`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6052-L6077
[`driveTypes.ts:6078-6087`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6078-L6087
[`driveTypes.ts:6808-6864`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6808-L6864
[`driveTypes.ts:897-900`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L897-L900
[`driveTypes.ts:946-949`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L946-L949
[`js/crypto/driveCrypto.ts:194-233`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L194-L233
[`js/crypto/driveCrypto.ts:418-440`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L418-L440
[`js/crypto/driveCrypto.ts:418-590`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L418-L590
[`js/crypto/driveCrypto.ts:442-447`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L442-L447
[`js/crypto/driveCrypto.ts:524-529`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L524-L529
[`js/crypto/driveCrypto.ts:67-147`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L67-L147
[`js/integration-tests/nodesCrypto.test.ts:128`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/integration-tests/nodesCrypto.test.ts#L128
[`js/integration-tests/nodesCrypto.test.ts:196`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/integration-tests/nodesCrypto.test.ts#L196
[`js/integration-tests/nodesCrypto.test.ts:37-40`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/integration-tests/nodesCrypto.test.ts#L37-L40
[`js/interface/nodes.ts:188-214`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/interface/nodes.ts#L188-L214
[`js/interface/nodes.ts:93-96`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/interface/nodes.ts#L93-L96
[`js/internal/devices/apiService.ts:52-122`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/devices/apiService.ts#L52-L122
[`js/internal/devices/cryptoService.ts:16-69`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/devices/cryptoService.ts#L16-L69
[`js/internal/errors.ts:17-43`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/errors.ts#L17-L43
[`js/internal/nodes/apiService.ts:231-234`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L231-L234
[`js/internal/nodes/apiService.ts:287-317`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L287-L317
[`js/internal/nodes/apiService.ts:628-658`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L628-L658
[`js/internal/nodes/apiService.ts:684-697`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L684-L697
[`js/internal/nodes/apiService.ts:758-902`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L758-L902
[`js/internal/nodes/cryptoReporter.ts:60-95`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoReporter.ts#L60-L95
[`js/internal/nodes/cryptoService.ts:100-117`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L100-L117
[`js/internal/nodes/cryptoService.ts:347-395`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L347-L395
[`js/internal/nodes/cryptoService.ts:397-399`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L397-L399
[`js/internal/nodes/cryptoService.ts:533-571`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L533-L571
[`js/internal/nodes/cryptoService.ts:647-709`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L647-L709
[`js/internal/nodes/cryptoService.ts:833-838`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L833-L838
[`js/internal/nodes/cryptoService.ts:85-312`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L85-L312
[`js/internal/nodes/cryptoService.ts:96-117`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L96-L117
[`js/internal/nodes/extendedAttributes.ts:116-220`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/extendedAttributes.ts#L116-L220
[`js/internal/nodes/extendedAttributes.ts:86-114`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/extendedAttributes.ts#L86-L114
[`js/internal/nodes/nodeName.ts:4-26`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodeName.ts#L4-L26
[`js/internal/nodes/nodesAccess.ts:335-403`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L335-L403
[`js/internal/nodes/nodesAccess.ts:409-433`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L409-L433
[`js/internal/nodes/nodesAccess.ts:425-429`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L425-L429
[`js/internal/nodes/nodesAccess.ts:448-466`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L448-L466
[`js/internal/nodes/nodesAccess.ts:468-495`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L468-L495
[`js/internal/nodes/nodesAccess.ts:547-578`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesAccess.ts#L547-L578
[`js/internal/nodes/validations.ts:5-23`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/validations.ts#L5-L23
[`js/internal/shares/apiService.ts:155-176`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/apiService.ts#L155-L176
[`js/internal/shares/apiService.ts:35-50`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/apiService.ts#L35-L50
[`js/internal/shares/cryptoService.ts:42-113`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/cryptoService.ts#L42-L113
[`js/internal/shares/cryptoService.ts:42-67`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/cryptoService.ts#L42-L67
[`js/internal/shares/cryptoService.ts:69-101`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/cryptoService.ts#L69-L101
[`js/internal/shares/manager.ts:176-196`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/manager.ts#L176-L196
[`js/internal/shares/manager.ts:76-80`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/manager.ts#L76-L80
[`js/internal/shares/manager.ts:96-114`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/shares/manager.ts#L96-L114
[`js/internal/uids.ts:1-78`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/uids.ts#L1-L78
[`js/internal/upload/manager.ts:341-369`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/manager.ts#L341-L369
[`windows-drive/…/Proton.Drive.Sdk.Sync.Shared/MappingType.cs:3-40`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Shared/MappingType.cs#L3-L40
