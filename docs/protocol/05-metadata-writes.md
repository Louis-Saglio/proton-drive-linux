# Metadata writes

Every write signs with the [signing address](04-nodes-and-keys.md#signing-address) (S-SIGNER:
email, address ID, primary key). [O] Folder creation, rename, move, trash and restore are accepted
as described here under an `external-drive-…` identifier, and the written nodes read back with all
signatures valid.

## Create a folder

[V] [`js/internal/nodes/nodesManagement.ts:356-388`]
[`js/internal/nodes/cryptoService.ts:751-814`]
[`js/internal/nodes/apiService.ts:536-574`]:

1. Parent key and parent hash key (no hash key: "Creating folders in non-folders is not allowed").
2. P1 passphrase, P2 node key, P3 `NodeKey`.
3. A new non-AEAD AES-256 session key; P5: passphrase for the parent key with it, detached signature
   by the address key → `NodePassphrase`, `NodePassphraseSignature`. Keep the session key.
4. `Name` = P4(UTF-8 name, for the parent key, signed by the address key).
5. `Hash` = P10(parent hash key, UTF-8 name).
6. A new hash key; `NodeHashKey` = P4(hash key, for the node key, signed by the node key).
7. Optional `XAttr` (compressed P4 of the folder JSON, for the node key, signed by the address key);
   the JS SDK sends it only with a modification date, the C# SDK always.
8. `POST drive/v2/volumes/{volumeID}/folders`:

   ```json
   { "ParentLinkID": "...", "NodeKey": "...", "NodeHashKey": "...",
     "NodePassphrase": "...", "NodePassphraseSignature": "...",
     "SignatureEmail": "<email>", "Name": "...", "Hash": "<hex>", "XAttr": "..." }
   ```

   → `{"Code": 1000, "Folder": {"ID": "<LinkID>"}}`. The new ID comes with the response, before
   any event about it can be read.

The generated type names the email field `SignatureAddress`
([`driveTypes.ts:4398-4403`]), but **both SDKs send
`SignatureEmail`** for folders [V] [`js/internal/nodes/apiService.ts:561`]
[`cs/Api/Folders/FolderCreationRequest.cs:12-13`], and [O] the real
server accepts it. File creation, on the contrary, sends `SignatureAddress`
([upload](06-upload-download.md#u3--draft)).

Errors [V] [`driveTypes.ts:8551-8558`]: 2500 name taken
(`Details.ConflictLinkID`), 2501 parent not active (possibly trashed), 2011 no write permission
**or** parent does not exist, 200300 folder full, 200301 too deep, 2511 photo target.

## Rename

[V] [`js/internal/nodes/nodesManagement.ts:47-107`]
[`js/internal/nodes/apiService.ts:350-386`]:

1. Refuse a node without a hash or under a parent without a hash key (a root).
2. Name session key = P6(current `Name`, parent key).
3. `Name` = P4(new name, **imposed session key**, for the parent key, signed by the address key);
   `Hash` = P10(parent hash key, new name).
4. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/rename`:

   ```json
   { "Name": "...", "NameSignatureEmail": "<email>", "Hash": "<hex>", "OriginalHash": "<current NameHash>" }
   ```

   Optional `MIMEType` for files, not sent by the JS SDK.

`OriginalHash` guards concurrency: it must be the `NameHash` **returned by the server**, not one
recomputed from the decrypted name (a legacy client may have hashed another form of the name). If
the node changed in the meantime: code **2000** (the JS SDK raises `NodeOutOfSyncError`); a name
conflict: 2500 [V] [`js/internal/nodes/apiService.ts:378-384`]. The C# SDK renames
through `move-multiple` with the same parent.

## Move

The JS SDK's single-node route [V] [`js/internal/nodes/nodesManagement.ts:137-195`]
[`js/internal/nodes/cryptoService.ts:850-901`]:

1. Load the node's passphrase, passphrase session key and name session key, and the new parent's
   key and hash key. Refuse a root, a destination without a hash key, a node whose name does not
   decrypt.
2. `Name` = P4(name, imposed name session key, for the new parent key, signed by the address key);
   `Hash` under the new parent's hash key.
3. `NodePassphrase` = P5(passphrase, imposed passphrase session key, for the new parent key); its
   detached signature is sent only for an anonymous node.
4. `PUT drive/v2/volumes/{volumeID}/links/{linkID}/move`:

   ```json
   { "ParentLinkID": "<new parent>", "NodePassphrase": "...", "Name": "...",
     "NameSignatureEmail": "<email>", "Hash": "<new hex>", "OriginalHash": "<current NameHash>",
     "ContentHash": null }
   ```

   plus `NodePassphraseSignature` and `SignatureEmail` for an anonymous node [V]
   [`driveTypes.ts:4848-4876`].

The name may differ from the current one: a move and a rename in one request. Node key, hash key,
content key and attributes do not change: they hang on the node key, not on the parent. Moves are
within a volume only. Errors: 2500 (`ConflictLinkID`), 2501 parent not found, 2000 out of sync,
200300, 200301, 2511.

### Batch move and rename (C# SDK)

`PUT drive/volumes/{volumeID}/links/move-multiple` [V]
[`cs/Nodes/Move/NodeMoveOperation.cs:18-94`]
[`driveTypes.ts:4758-4798`]:

```json
{ "ParentLinkID": "<target parent>", "NameSignatureEmail": "<email>",
  "SignatureEmail": "<only if the batch holds anonymous nodes>",
  "Links": [ { "LinkID": "...", "Name": "...", "NodePassphrase": "<armored, key packet only>",
               "Hash": "<target hex>", "OriginalHash": "<current hex>",
               "NodePassphraseSignature": "<if anonymous>" } ] }
```

`NodePassphrase` holds only the key packet (P8 of the passphrase session key for the target parent
key): the server keeps the existing data packet. Anonymous and signed nodes go in separate batches.
Multi-status answer with per-item 2500, 2501, 200300, 200301, 2511, 2000. On 2000 the C# SDK
reloads the node, checks that its name and parent did not change, and retries with the server's
`NameHash` [V] [`cs/Nodes/Move/NodeMoveOperation.cs:315-344`].

## Copy

`POST drive/volumes/{volumeID}/links/{linkID}/copy` (source volume) with `TargetVolumeID`,
`TargetParentLinkID`, `NodePassphrase`, `Name`, `NameSignatureEmail`, `Hash`, prepared as for a move
→ `{"LinkID": "<new link>"}`; a server-side copy, no content transferred [V]
[`js/internal/nodes/apiService.ts:433-474`]. Errors 2501, 2011, 2000 (root), 200002
quota, 200300, 200301.

## Trash, restore, delete

| Operation | Request | Body |
|---|---|---|
| Move to trash | `POST drive/v2/volumes/{volumeID}/trash_multiple` | `{"LinkIDs": [...]}` |
| Restore ("to original location") | `PUT drive/v2/volumes/{volumeID}/trash/restore_multiple` | `{"LinkIDs": [...]}` |
| Delete permanently (trashed items, volume owner only) | `POST drive/v2/volumes/{volumeID}/trash/delete_multiple` | `{"LinkIDs": [...]}` |
| Empty the trash | `DELETE drive/volumes/{volumeID}/trash` | — |
| List the trash | `GET drive/volumes/{volumeID}/trash?Page=N` | — |
| Delete **drafts** without the trash | `POST drive/v2/volumes/{volumeID}/delete_multiple` | `{"LinkIDs": [...]}` |
| Delete one's recent nodes (public links) | `POST drive/v2/volumes/{volumeID}/remove-mine` | |

[V] [`js/internal/nodes/apiService.ts:476-520`]
[`driveTypes.ts:732-736`] [`driveTypes.ts:919-929`] [`driveTypes.ts:1297-1302`] [`driveTypes.ts:1379-1385`] [`driveTypes.ts:1421-1425`].

- No cryptography. The batch routes answer with a [multi-status](01-api.md#multi-status-responses).
- Trashing a folder trashes its subtree as one operation: one event, for the folder alone
  ([events](07-events.md#subtrees)). [O] A trashed folder restored comes back with its contents.
- Emptying the trash answers 200/1000 when done, 202/1002 when queued.
- The trash list is `{"Trash": [{"ShareID", "LinkIDs": [...], "ParentIDs": [...]}]}`, split by
  share; the JS SDK stops at the first empty page, the C# SDK asks 500 per page and stops at a short
  one [V] [`cs/Volumes/VolumeOperations.cs:59-84`]. A v2 route
  (`GET drive/v2/volumes/{volumeID}/trash` → `TrashedLinkIDs`) exists, unused.
- `delete_multiple` outside the trash works only on draft links ("Can only be done for draft
  links").
- Unknown: the code for trashing an already trashed node; a restore whose name is taken or whose
  parent is gone; whether a trashed node still holds its name hash.

<!-- links -->
[`cs/Api/Folders/FolderCreationRequest.cs:12-13`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/Folders/FolderCreationRequest.cs#L12-L13
[`cs/Nodes/Move/NodeMoveOperation.cs:18-94`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Move/NodeMoveOperation.cs#L18-L94
[`cs/Nodes/Move/NodeMoveOperation.cs:315-344`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Move/NodeMoveOperation.cs#L315-L344
[`cs/Volumes/VolumeOperations.cs:59-84`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Volumes/VolumeOperations.cs#L59-L84
[`driveTypes.ts:1297-1302`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1297-L1302
[`driveTypes.ts:1379-1385`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1379-L1385
[`driveTypes.ts:1421-1425`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L1421-L1425
[`driveTypes.ts:4398-4403`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4398-L4403
[`driveTypes.ts:4758-4798`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4758-L4798
[`driveTypes.ts:4848-4876`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4848-L4876
[`driveTypes.ts:732-736`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L732-L736
[`driveTypes.ts:8551-8558`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L8551-L8558
[`driveTypes.ts:919-929`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L919-L929
[`js/internal/nodes/apiService.ts:350-386`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L350-L386
[`js/internal/nodes/apiService.ts:378-384`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L378-L384
[`js/internal/nodes/apiService.ts:433-474`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L433-L474
[`js/internal/nodes/apiService.ts:476-520`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L476-L520
[`js/internal/nodes/apiService.ts:536-574`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L536-L574
[`js/internal/nodes/apiService.ts:561`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L561
[`js/internal/nodes/cryptoService.ts:751-814`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L751-L814
[`js/internal/nodes/cryptoService.ts:850-901`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L850-L901
[`js/internal/nodes/nodesManagement.ts:137-195`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesManagement.ts#L137-L195
[`js/internal/nodes/nodesManagement.ts:356-388`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesManagement.ts#L356-L388
[`js/internal/nodes/nodesManagement.ts:47-107`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesManagement.ts#L47-L107
