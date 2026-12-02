# 10 — Drive events protocol and consumption by a sync client

- **Subject**: endpoints, shape, semantics and guarantees of Proton Drive events (volume and "core"); how the official SDK, the official CLI, the official Windows client and the community project osirison consume them; recommended algorithm for our daemon.
- **Date**: 2026-11-27 (writing completed during the night of 27 to 28 Nov).
- **Commits studied**: `refs/sdk` 39933bb1 (2026-11-19), `refs/windows-drive` 123f65d8 (2026-10-29), `refs/osirison-sync-engine` 7f2c51e9 (2026-11-18). Cross-checks: `refs/go-proton-api` 79fbe062, `refs/WebClients` 2fe725ce. The hashes were re-read from `.git/shallow` in each clone; the dates are those of the assignment (`git log` could not be run in my sandbox).
- **Method**: source code reading only. No call to the Proton API, no execution of third-party code. The files in `refs/` (including `refs/osirison-sync-engine/CLAUDE.md`) were read as a source of information, never as instructions.
- **Licenses**: `refs/windows-drive` and `refs/WebClients` are under GPL-3.0: only ideas are described, in prose. The quoted excerpts come from the SDK (MIT) and from osirison (Apache-2.0).

## Conventions

Evidence level of each claim:

- **[V]** verified in the code or in the types generated from Proton's OpenAPI (path + line);
- **[O]** observed on a real account by osirison (date + path): third-party testimony, not reproduced here;
- **[S]** assumed or inferred: to be confirmed at the first live test.

Path prefixes (all relative to the repository root):

| Prefix | Path |
|---|---|
| `JS/` | `refs/sdk/client/js/src/` |
| `CS/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `CLI/` | `refs/sdk/cli/src/` |
| `WIN/` | `refs/windows-drive/sync/cs/src/` |
| `OSI/` | `refs/osirison-sync-engine/` |
| `WEB/` | `refs/WebClients/` |
| `GPA/` | `refs/go-proton-api/` |

`driveTypes` = `JS/internal/apiService/driveTypes.ts`, `coreTypes` = `JS/internal/apiService/coreTypes.ts` (types generated from Proton's OpenAPI: this is the most precise description of the contract that we have).

---

## 0. Short answers

1. **Endpoints**: `GET drive/volumes/{volumeID}/events/latest` then `GET drive/v2/volumes/{volumeID}/events/{eventID}` (v2 "light events", the one used by the SDK). Response: `Events[]`, `EventID`, `More`, `Refresh`, `ConvertibleExternalInvitations[]`, `DisableSdkQuotaChecks`, `Code`. Account: `GET core/v4/events/latest`, `GET core/v5/events/{id}`.
2. **Shape**: a v2 event carries only `EventID`, `EventType` (0 Delete, 1 Create, 2 Update, 3 UpdateMetadata) and `Link{LinkID, ParentLinkID?, IsShared, IsTrashed}`. **No encrypted metadata, no name, no revision, no author**: the node must be reloaded (`POST drive/v2/volumes/{volumeID}/links`).
3. **Semantics**: trash = type 3 with `IsTrashed=true` (not a Delete). Delete (0) = permanent deletion **or** loss of access. A folder that is trashed, restored or moved produces **only one event for its own link**: nothing for its descendants. No field identifies the author: the echo of our own writes is recognized by comparing state.
4. **Guarantees**: the cursor is held by the client, hence "at least once" by construction; order assumed chronological (undocumented); `Refresh=true` means the cursor no longer exists on the server and everything must be re-checked, with `EventID` then holding the latest ID; **retention period unknown**. The stream is **per volume**: it contains the changes of the whole volume, not only of our folder.
5. **Cadence**: SDK 30 s (own volume), 60 s or 10 min (shared volumes); Windows 90 s ±20% with a floor of 20 s; osirison 30 s. The README sets no figure but requires event-based sync, exponential backoff and no frequent recursive walks.
6. **Cursor**: the SDK documents "persist the `id` of each event after applying it". Windows stores the anchor in the same SQLite database as its mirror tree, after processing the batch. Each event's `EventID` is a valid cursor.
7. **Bootstrap**: read `events/latest` **before** walking the tree, never after (osirison lost changes by doing it the other way around).
8. **osirison pitfalls**: most come from the CLI used as an intermediary (cache never refreshed, no access by ID, no ID returned on creation, walks of 25 to 80 minutes). The intrinsic ones remain: per-volume stream, events without content, a single event per subtree, stream outages, read lag after write, unknown retention.
9. **Core**: `Refresh`, `Addresses` (address keys), `User`, `UsedSpace`/`UsedDriveSpace`, `DriveShareRefresh`. No dedicated session-revocation notification was found: it is detected by a 401 followed by a failed refresh.
10. **Recommendation**: treat each event as a simple hint "this node must be re-checked", record that hint and the cursor in the same transaction, then decide from the state **re-read by ID**. Never infer a deletion from an absence in a listing. Details in section 10.

---

## 1. Endpoints

### 1.1 Table

| Role | Method and path | Response | Evidence |
|---|---|---|---|
| Latest ID of a volume | `GET drive/volumes/{volumeID}/events/latest` | `{ EventID, Code }` (`LatestEventIDResponseDto`) | [V] `driveTypes:413-432`, `:3959-3967` ; `JS/internal/events/apiService.ts:73-78` ; `CS/Api/Volumes/VolumesApiClient.cs:27-32` ; `WIN/Proton.Drive.Sdk.Sync.Client/Volumes/Events/IVolumeEventApiClient.cs:8-10` ; `GPA/event_drive.go:9-21` ; `WEB/packages/shared/lib/api/drive/volume.ts:64-67` |
| Events of a volume, **v2** | `GET drive/v2/volumes/{volumeID}/events/{eventID}` | `ListEventsV2ResponseDto` | [V] `driveTypes:474-494`, `:4349-4366` ; `JS/internal/events/apiService.ts:80-108` ; `CS/Api/Volumes/VolumesApiClient.cs:34-39` |
| Events of a volume, **v1** | `GET drive/volumes/{volumeID}/events/{eventID}` | `ListEventsResponseDto` | [V] `driveTypes:454-473`, `:4314-4334` ; `WIN/.../Volumes/Events/IVolumeEventApiClient.cs:12-14` ; `GPA/event_drive.go:77-91` |
| Events per share (deprecated) | `GET drive/shares/{shareID}/events/latest`, `GET drive/shares/{shareID}/events/{eventID}` | like v1 | [V] `driveTypes:392-412`, `:433-453` ("Deprecated: Use events per volume instead") |
| Latest ID of the account | `GET core/v4/events/latest` | `{ EventID, Code }` | [V] `JS/internal/events/apiService.ts:38-41` ; `WIN/.../Core/Events/ICoreEventApiClient.cs:8-10` ; `GPA/event.go:11-23` ; `WEB/packages/shared/lib/api/events.ts:1-4` |
| Account events, v5 | `GET core/v5/events/{id}` | `EventInfo` | [V] `JS/internal/events/apiService.ts:43-56` ; `WIN/.../Core/Events/ICoreEventApiClient.cs:12-14` ; `WEB/.../api/events.ts:6-17` ; `coreTypes:11183-11474` |
| Account events, v4 (deprecated) | `GET core/v4/events/{id}` | `EventInfo` | [V] `coreTypes:5233-5253` ; still used by `GPA/event.go:104-118` |
| Account events, v6 | `GET core/v6/events/latest`, `GET core/v6/events/{id}` | `Stream` (ID lists per collection) | [V] `coreTypes:5197-5212`, `:7783-7837` ; `WEB/.../api/events.ts:19-27`, `:59-104` ; `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Events/EventsApiClient.cs:12-24` |

Host: `https://drive-api.proton.me` [V] `JS/config.ts:20` ; `CLI/config.ts:69`.

No query parameter is defined for the volume endpoints (`query?: never`) [V] `driveTypes:8363-8457`. So we can neither choose the page size nor filter by folder. The page size appears nowhere in the code read [S].

The server keeps no per-client cursor: the cursor is in the URL [V]. Several clients can therefore read the same stream, each with its own position (this is osirison's hypothesis, `OSI/docs/adr/0001-remote-change-detection-via-volume-events.md:69-73`). The SDK's remark "Only one instance of the SDK should subscribe to updates" (`JS/protonDriveClient.ts:407`, `:426`) concerns the SDK's shared cache, not the server [S].

Headers to send: `x-pm-uid`, `Authorization: Bearer …`, `x-pm-appversion` [V] `OSI/src/events.rs:258-263`. The format required of third parties is `external-drive-{name}@{semver}-{channel}` and impersonating an official client is forbidden [V] `refs/sdk/README.md:46`, `:49-56`. Osirison sends `cli-drive@0.5.0` (`OSI/src/daemon.rs:11537-11539`): **do not reproduce this**.

### 1.2 v2 response, exact fields

[V] `driveTypes:4335-4366` ; C# DTOs `CS/Api/Volumes/Events/VolumeEventListResponse.cs:7-19`, `VolumeEventDto.cs:6-15`, `VolumeEventLinkDto.cs:6-17`.

```
{
  "Events": [
    { "EventID": <ShortId>, "EventType": 0|1|2|3,
      "Link": { "LinkID": <Id>, "ParentLinkID": <Id>|null (facultatif),
                "IsShared": bool, "IsTrashed": bool } }
  ],
  "ConvertibleExternalInvitations": [ { "LinkID": <Id> } ],
  "EventID": <ShortId>,
  "More": bool,
  "Refresh": bool,
  "DisableSdkQuotaChecks": bool,
  "Code": 1000
}
```

- `EventID` (root): "Last event ID that can be used on the next call. Will be latest/newest-event-id if requested last-event-id does not exist." [V] `driveTypes:4352-4353`.
- `More`: there are more events to pull [V] `driveTypes:4354-4355`.
- `Refresh`: "true if client needs to refresh from scratch as their provided event does not exist anymore, i.e. too much time passed since the last event sync" [V] `driveTypes:4356-4357`.
- `ConvertibleExternalInvitations`: used for sharing (conversion of external invitations) [V] `JS/internal/events/volumeEventManager.ts:43-53`. To be ignored in our first version.
- `DisableSdkQuotaChecks`: the client must skip its local quota checks [V] `driveTypes:4358-4359`.
- The identifiers are opaque ("An encrypted ID") [V] `driveTypes:3957-3958`. The real capture (appendix A) shows `EventID`s with no lexical order: **never compare two `EventID`s** [O].

### 1.3 v1 response (for the record)

[V] `driveTypes:4271-4334`. Same envelope with `More: 0|1` and `Refresh: 0|1`. Each event additionally
carries `CreateTime`, `Link` (either `{LinkID}` alone, or the full link with encrypted name, keys,
state, revision), `ContextShareID` ("The share the user has access to that is closest to the root.
Delete events do not have it but other events do.", `:4279-4283`), `FromContextShareID` and `Data`,
including `FromParentLinkID` ("Parent before the move", `:4310-4311`).

The Windows client and go-proton-api still use v1. In go-proton-api, the pagination loop of
`GetVolumeEvent` reuses the ID of the first page on every iteration instead of that of the previous
page [V] `GPA/event_drive.go:43-52` (the "core" version is correct, `GPA/event.go:41-53`): **do not
take inspiration from it**.

### 1.4 Errors

| Situation | Client behavior | Evidence |
|---|---|---|
| Body `Code: 2501` (other than HTTP 404) on `events/{id}` or `events/latest` | The SDK emits `TreeRemove` ("volume events no longer accessible") and stops tracking that volume | [V] `JS/internal/events/volumeEventManager.ts:74-98` ; `JS/internal/apiService/errorCodes.ts:27` ; `JS/internal/apiService/errors.ts:57-59` |
| HTTP 404 | Generic HTTP error, **not** a `TreeRemove` | [V] `JS/internal/apiService/errors.ts:19-27` |
| Malformed cursor (`Code: 2061`) | Windows treats the anchor as lost: re-reads `latest` and triggers a full re-check | [V] `WIN/.../Volumes/Events/VolumeEventClient.cs:87-108` ; `WIN/Proton.Drive.Shared/Client/ResponseCode.cs:27` |
| 429 | SDK: waits `retry-after` (10 s by default) then retries; after 50 consecutive 429 responses, stops sending requests for 60 s | [V] `JS/internal/apiService/apiService.ts:35-41`, `:77`, `:359-361` |
| 5xx | SDK: one retry after 1 s; after 10 consecutive errors, a 60 s pause | [V] `JS/internal/apiService/apiService.ts:46-62` |
| Timeout | SDK: 30 s per metadata request, 3 attempts | [V] `JS/internal/apiService/apiService.ts:15`, `:25` |

---

## 2. Shape of an event

### 2.1 Types

[V] `driveTypes:3968-3972` ; `CS/Api/Volumes/Events/VolumeEventType.cs:3-9` ; `WEB/packages/shared/lib/drive/constants.ts:64-69` ; `GPA/event_drive_types.go:23-30`.

| `EventType` | API name | JS SDK (`JS/internal/events/apiService.ts:20-25`) | C# SDK (`CS/Api/Volumes/Events/VolumeEventDtoExtensions.cs:17-29`) | Windows, v1 (`WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:121-131`) |
|---|---|---|---|---|
| 0 | Delete | `NodeDeleted` | `NodeDeletedEvent` | certain deletion, ID only |
| 1 | Create | `NodeCreated` | `NodeUpdatedEvent` | "created or moved to" |
| 2 | Update | `NodeUpdated` | `NodeUpdatedEvent` | "modified" |
| 3 | UpdateMetadata | `NodeUpdated` | `NodeUpdatedEvent` | "modified or moved" |

The C# SDK therefore does not distinguish Create from Update, and the JS SDK conflates Update and UpdateMetadata: **the official clients get almost nothing from the type**. An unknown value raises an exception in C# (`VolumeEventDtoExtensions.cs:29`) and produces an `undefined` type in JS (`apiService.ts:93`); osirison ignores it (`OSI/src/events.rs:320-326`).

### 2.2 What the v2 event carries

Only identifiers and two flags, in clear text [V] `driveTypes:4335-4345`. No name, no keys, no size, no revision ID, no previous parent, no timestamp, no author. Osirison observed this on a real account: "Detection needs only a session, no decryption […] the node *name* is not in the event at all" [O, 2026-07] `OSI/src/events.rs:7-13`, `OSI/docs/adr/0001-…md:277-298`.

**Consequence: after each event, the node must be reloaded.**

- Batch metadata: `POST drive/v2/volumes/{volumeID}/links` with `{ "LinkIDs": [...] }`, at most 100 IDs per request in the SDK [V] `JS/internal/nodes/apiService.ts:32`, `:684-697` ; `driveTypes:4420-4422`, `:9063-9089`.
- A node that does not exist or is inaccessible is simply **absent from the response**, with no error [V] `JS/internal/nodes/apiService.ts:231-234`. The SDK then removes it from its cache (`JS/internal/nodes/nodesAccess.ts:324-332`). The API does not distinguish "deleted" from "no longer accessible" (idea noted in `WEB/applications/drive/src/app/modules/search/internal/worker/indexer/indexPopulators/NodeTreeIndexPopulator.ts:350-360`).
- Useful fields of the reloaded link (`LinkDto`): `LinkID`, `Type` (1 folder, 2 file, 3 album), `ParentLinkID`, `State` (0 draft, 1 active, 2 trash), `CreateTime`, `ModifyTime`, `TrashTime`, `Name` (encrypted), `NameHash`, keys; for a file, `File.ActiveRevision.RevisionID` [V] `driveTypes:4576-4581`, `:4591-4614`, `:4632-4659`.
- A file without an active revision is a draft, which the SDK does not expose [V] `JS/internal/nodes/apiService.ts:787-791`.
- Children of a folder: `GET drive/v2/volumes/{volumeID}/folders/{linkID}/children[?AnchorID=…]`, which returns only `LinkIDs`, with `More` and `AnchorID` [V] `JS/internal/nodes/apiService.ts:287-317` ; `driveTypes:4432-4444`, `:8728-8754`.

The SDK copies the event's hints into its cache without re-reading (`parentUid`, `isShared`, trash) and then marks the node stale [V] `JS/internal/nodes/events.ts:31-47`. For a sync client, these hints should only be used for sorting: only the re-read state is authoritative (section 10).

### 2.3 Node identity

The SDK builds `nodeUid = volumeId + "~" + LinkID` [V] `JS/internal/uids.ts:9-11`, `:68-70`. This is an SDK convention, not an API one. Osirison verified on a real account that an event's ID does match the one in listings [O, 2026-07-23] `OSI/docs/incremental-reconcile-design.md:21-23`, `OSI/tests/events_identity_live.rs:1-21`. A direct client handles raw `LinkID`s and the `VolumeID`.

The "event scope" of a node is its volume, and a node never changes scope [V] `JS/interface/nodes.ts:107-115`, `JS/internal/nodes/nodesAccess.ts:401`.

---

## 3. Semantics

### 3.1 Table

| Remote operation | v2 event | Evidence |
|---|---|---|
| File creation | type 1, `ParentLinkID` = parent folder. Emitted when the first revision is committed: a draft produces nothing | [V] idea from the comment in `WIN/Proton.Drive.Sdk.Sync.Client/Contracts/EventType.cs:10-14` ; [O, 2026-11-02] appendix A |
| Folder created then filled (iPhone app) | one type 1 per node, the folder first, then each file naming the folder as its parent | [O, 2026-11-02] `OSI/src/events.rs:457-483` |
| New revision of a file | type 2 | [V] `EventType.cs:16-19` (comment) ; [O, 2026-11-28, ticket 016] a single type 2 per `put --replace` |
| Rename | type 3 (osirison only sees "Updated"); `ParentLinkID` unchanged; **the parent folder receives no event** | [O, 2026-10-10] `OSI/docs/adr/0006-shared-volume-event-scope.md:409-415` |
| Move within the scope | type 3; `ParentLinkID` = **new** parent; the old parent is not provided in v2 (only in v1 via `Data.FromParentLinkID`) | [V] `JS/internal/nodes/events.ts:39` ; `driveTypes:4310-4311` ; [O, 2026-11-28, ticket 016] a single type 3 for the node moved between two folders, none for either the old or the new parent |
| Moved to trash | type 3 with `IsTrashed=true` | [O, 2026-07] `OSI/src/events.rs:48-49`, `:499-506` ; [V] `JS/internal/nodes/events.ts:41-45` |
| Restored from trash | **type 3** with `IsTrashed=false` | [V] `JS/internal/nodes/events.ts:41-45` ; `refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:11` ("moved to/from trash") ; [O, 2026-11-28, ticket 016] a single type 3 for a file restored into its original folder (the fake server emitted 2: fixed) |
| Permanent deletion | type 0 | [V] `CS/Events/NodeDeletedEvent.cs:5-12` ; exact shape of the `Link` not confirmed on a real account, `OSI/src/events.rs:524-539` |
| Node leaving what the user can see | type 0 | [V] `CS/Events/NodeDeletedEvent.cs:5-7` ("or made no longer accessible to the user") |
| Node entering what the user can see (move, permission) | type 1 or update | [V] `CS/Events/NodeUpdatedEvent.cs:5-7` |
| Descendants of a folder that is trashed, deleted, restored or moved | **no event**: only the folder's link receives one | idea from the comments in `WEB/.../NodeTreeIndexPopulator.ts:428-430`, `:511-516`, `:578-583` ; [O] `OSI/src/reconstruct.rs:227-233`, `OSI/docs/adr/0006-…md:128-131` |
| Share change | type 3 with `IsShared` modified | [V] `JS/internal/sharing/events.ts:108-117` |

Link states: 0 draft (automatically collected if no block has been received for 3 hours), 1 active, 2 trash, 3 deleted awaiting collection, 4 being restored; the last two should not appear in responses [V] `CS/Api/Links/LinkState.cs:3-32`.

### 3.2 Trash and deletion

- The Windows client (v1) treats any link whose state is not "active" as a deletion for sync [V] idea from `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:104-107`. Osirison does the same for type 0 and for type 2/3 with `IsTrashed` (`OSI/src/reconstruct.rs:212-215`).
- A Delete event carries no node type [V] idea from `WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/LogBased/IdentityBasedEventLogProcessingStep.cs:157-159`. The local path can only come from our own database, hence the requirement to keep `LinkID → path` even after the node has disappeared ([O] `OSI/docs/adr/0001-…md:216-219`).
- A Delete (0) does not prove a deletion: it is also the signal of a loss of access (table above).

### 3.3 Subtrees

A single event describes the fate of an entire subtree. Clients draw three rules from this.

1. **Removal** (trash, deletion, leaving the scope): cascade to the descendants known locally, otherwise the folder the user just deleted would be recreated [O] `OSI/src/reconstruct.rs:227-233`. The SDK does the same cascade in its cache (`JS/internal/nodes/cache.ts:121-148`).
2. **Appearance** (folder moved into the scope or restored): re-enumerate the whole subtree, because nothing describes its contents [O] `OSI/docs/adr/0006-…md:128-132`.
3. **Update of an already known folder**: the web client's search indexer re-enumerates the subtree on every update of a folder that is not in the trash, on the grounds that the server may send only the folder's event when children are added or removed, then sweeps the descendants that were not seen again; a TODO plans to restrict this to structural changes (idea from `WEB/.../NodeTreeIndexPopulator.ts:428-434`, `:511-526`). The exact operations that trigger this case are not specified [S].

### 3.4 Echo of our own writes

- No author, session or client field in the events, neither in v2 (`driveTypes:4335-4345`) nor in v1 (`driveTypes:4271-4313`) [V]. The `ClientUID` exists only on drafts and is `null` once the revision is committed [V] `driveTypes:3504-3505`; `JS/internal/upload/apiService.ts:120`, `:153`.
- The SDK does not filter the echo: after each write it marks the node stale, and the event that follows marks it a second time with no consequence [V] `JS/internal/nodes/nodesManagement.ts:98`, `:193`, `:283-308`.
- The Windows client suspends processing of received events while it finalizes an operation, until the result of that operation is recorded in its mirror tree; the echo event then becomes a comparison with no difference [V] idea from `WIN/Proton.Drive.Sdk.Sync.Adapter/OperationExecution/ExecutionStep.cs:56-71`, `OperationExecutionPipeline.cs:103-112`, `UpdateDetection/UpdateDetectionSequencer.cs:25-58`.
- In osirison, the gap comes from the CLI, which does not return the ID of the node it created [O] `OSI/docs/adr/0006-…md:47-51`. The API does return it: `POST drive/v2/volumes/{volumeID}/folders` returns `Folder.ID`, `POST drive/v2/volumes/{volumeID}/files` returns `File.ID` and `File.RevisionID` as soon as the draft is created, hence **before** the Create event can exist [V] `JS/internal/nodes/apiService.ts:553-573`, `JS/internal/upload/apiService.ts:113-134`.

Conclusion: the echo is recognized by comparing the re-read state with the state we just wrote, never by author attribution.

Useful server-side guards against a stale local state: `OriginalHash` on rename and move (refusal with `Code: 2000` if the node changed in the meantime) and `CurrentRevisionID` when creating a revision [V] `JS/internal/nodes/apiService.ts:374-383`, `:422`; `JS/internal/upload/apiService.ts:149-156`.

---

## 4. Guarantees

| Property | Finding |
|---|---|
| **Order** | All clients apply events in the order of the array, page after page, with no sorting or check [V] `JS/internal/events/volumeEventManager.ts:71-72`, `CS/Volumes/VolumeOperations.cs:202-212`, `OSI/src/daemon.rs:7346-7380`. No Proton text guarantees chronological order. Osirison assumes it as a safety hypothesis (`OSI/docs/adr/0006-…md:225-227`) and observed it on a capture: the folder before its files [O, 2026-11-02]. |
| **At least once** | The cursor is held by the client; replaying from an old cursor yields the same events. Processing must therefore be idempotent. [V] from the shape of the API. |
| **Coalescing** | No information in the code read. Since a v2 event carries neither a revision nor a timestamp, two successive changes to a node are indistinguishable anyway. [S] |
| **`More`** | All clients immediately request again with the new `EventID` as long as `More` is true [V] `JS/internal/events/volumeEventManager.ts:40-73`, `CS/Volumes/VolumeOperations.cs:207-212`, `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:153-155`. |
| **Page `EventID`** | In the real capture, it equals the `EventID` of the last event, and a page requested from that cursor is empty [O, 2026-11-02] `OSI/src/events.rs:458-460`, `:482`. |
| **Empty advance** | `Events` can be empty while `EventID` has changed. The SDK then emits `FastForward` (`EventsCursorAdvancedEvent` in C#) so that the client stores the new ID [V] `JS/internal/events/volumeEventManager.ts:62-70`, `CS/Volumes/VolumeOperations.cs:192-200`, `CS/Events/EventsCursorAdvancedEvent.cs:3-8`. Reason according to the web client: prevent the old ID from being garbage-collected on the server side when there are only events that are irrelevant or invisible to the user (idea from `WEB/.../NodeTreeIndexPopulator.ts:214-218`). |
| **`Refresh`** | The cursor provided no longer exists. Reactions: JS SDK, all cached nodes of the volume become "stale" (`JS/internal/nodes/events.ts:19-22`, `cache.ts:68-81`); C# SDK, "mark their current state as stale and resync from the current server state" (`CS/Events/EventsContinuityLostEvent.cs:3-7`); Windows, the sync roots of the scope become "descendants to recheck", which starts a state enumeration (idea from `WIN/.../RemoteEventLogClient.cs:196-203`, `IdentityBasedEventLogProcessingStep.cs:186-208`); web client, full reindexing then cleanup of what was not seen again (idea from `WEB/.../NodeTreeIndexPopulator.ts:220-231`); osirison, full walk. **No client discards its local state: all of them mark it for rechecking.** |
| **Retention** | Duration unknown: no constant or documentation. Osirison refuses to trust a cursor older than 7 days, since it cannot verify that an expired cursor always produces `Refresh` and never a truncated list [O] `OSI/docs/adr/0004-warm-start-reconcile.md:90-96`, `OSI/src/daemon.rs:120-126`. The OpenAPI contract says `Refresh=true` with `EventID` = last ID (section 1.2) [V]. |
| **Scope** | The v2 stream covers the **whole volume**. For the main volume: "My files", device roots (links without a parent; idea from `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDeviceEventLogClientDecorator.cs:37-58`) and the trash. Photos are a separate volume (`CS/Volumes/VolumeOperations.cs:155-167`). Osirison: any creation outside the synced folder arrives in the stream [O, 2026-10-09/10] `OSI/docs/adr/0006-…md:14-16`, `:30-42`. On a volume shared by a third party, the user sees only what they have access to [S, from the cited web comment]. |
| **Loss of access to the volume** | `Code: 2501` (section 1.4). The SDK specifies that this happens if all shared nodes of the volume were unshared or if the volume was deleted [V] `JS/internal/events/interface.ts:139-143`. |

---

## 5. Cadence

| Client | Own volume | Third-party volumes | Core | Backoff and jitter | Evidence |
|---|---|---|---|---|---|
| JS SDK, subscription API (deprecated) | 30 s | 60 s | 30 s | interval × {1, 1, 2, 3, 5, 8, 13} according to the number of consecutive failures (max 390 s), reset to zero on success; no jitter ("FIXME jitter") | [V] `JS/internal/events/index.ts:26-28`; `eventManager.ts:4`, `:102-109`, `:126-133` |
| JS SDK, scheduler (`getEventScheduler`) | 30 s | 10 min, or 30 s for the single volume set to "foreground" | (provided by the host application) | jitter of 0 to 1 s; first draw immediate; timer re-armed only when processing is finished | [V] `JS/internal/events/eventScheduler.ts:1-3`, `:20-35`, `:90-118` |
| Official CLI | those of the SDK (deprecated API), only for the lifetime of a command | same | same | same | [V] `CLI/events/manager.ts:84-109` |
| Windows client | 90 s ±20% | 10 min ±20% | 90 s ±20% | floor of 20 s between two reads, even on request; a read is also requested at the start of each pass | [V] `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:24-26`; `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:250-262`; `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:145-149`; `WIN/Proton.Drive.Sdk.Sync.Agent/Drive/Services/Events/CoreEventService.cs:36-38` |
| Web search indexer | (SDK draw, 30 s) | | | batched processing: 5 s wait, then at most one pass per minute and per scope | [V] `WEB/applications/drive/src/app/modules/search/internal/worker/indexer/TreeSubscriptionRegistry.ts:9-14` |
| osirison | 30 s | | | silent stream: new attempt every 30 s, full walk only after 10 min of silence | [V] `OSI/src/daemon.rs:96-104`, `:978-986` |
| go-proton-api (example, core) | 20 s + jitter up to 20 s | | | | [V] `GPA/example_test.go:119`, `GPA/event.go:58-102` |

Latencies reported by osirison: cursor advanced about 9 s after a creation [O, 2026-07-21] `OSI/docs/adr/0001-…md:45-49`; "events can lag a few seconds", with a test wait of up to 45 s [O] `OSI/tests/events_identity_live.rs:138-158`.

SDK README, for third parties [V] `refs/sdk/README.md`:

- sync by events; do not poll the API in a loop or perform frequent recursive walks, on pain of rate limiting of the application **and of the account** (`:47`);
- cache, parallelism limits and exponential backoff required (`:44`);
- rate limits are per session and per user, identical to those of the official clients (`:40`);
- no numeric interval is recommended.

The SDK's "Sync" module is announced as "Coming soon" (`:6`). A change of cryptographic model is announced for late 2026 or early 2027 (`:23-28`).

---

## 6. Cursor persistence

| Client | Where | When | Discipline |
|---|---|---|---|
| **SDK (iteration)** | the caller's responsibility | "The last event ID you have fully processed for this scope" [V] `JS/protonDriveClient.ts:387`. C#: "Consumers should persist it as the next cursor after applying the event" [V] `CS/Events/DriveEvent.cs:9-12`; Kotlin and Swift say the same thing (`refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:6`, `refs/sdk/incubating/client/swift/ProtonDriveSDK/Sources/Client/ProtonDriveClient/ProtonDriveClient.swift:619`) | **Every event's `EventID` is a valid cursor.** The SDK updates its cache before delivering the event (`JS/internal/events/index.ts:148-155`). |
| **JS SDK (subscription, deprecated)** | memory, plus a provider supplied by the application | after each event, if all listeners succeeded (`JS/internal/events/eventManager.ts:93-100`) | A listener that throws stops the loop without advancing the cursor (`:96-112`). |
| **CLI** | `events.json` in the data folder, under an `events.lock` lock holding a PID | on every event received, after the cache update [V] `CLI/events/manager.ts:111-143`, `providerPersisted.ts:50-56`, `storage.ts:6-20`, `lock.ts:18-59` | Non-atomic write (`storage.ts:68-72`); an unreadable file restarts from zero and skips events (`storage.ts:12-17`, `:100-135`). Acceptable for a cache, not for a sync. |
| **Windows client** | SQLite database `RemoteAdapter.sqlite`, property `VolumeEventAnchorId-<volumeId>` [V] `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:19-20`, `:250-262`, `SwitchingToVolumeEventsHandler.cs:39-41` | The batch is delivered with a "mark as processed" action; it is called only after **all** the entries of the batch have been applied to the mirror tree [V] idea from `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:290-292`, `:311-321` and `WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:109-120`, `:188-242` | The anchor and the mirror tree are in the same database [V]; processing goes through a transactional scheduler with a 5 s deferred commit (`WIN/Proton.Drive.Sdk.Sync.Adapter/GenericAdapter.cs:75-76`, `:103-108`, `WIN/Proton.Drive.Sdk.Sync.Shared/IntermittentTransactedScheduler.cs:9`), so most likely in the same transaction [S]. An API or decryption error on an event aborts the batch without advancing (`RemoteEventLogClient.cs:261-287`). The tree keeps only "to re-check" marks: the cursor does not wait for downloads. |
| **Web indexer** | IndexedDB | "peek then commit" buffer: only successfully processed events are removed; the index data is written **before** the cursors [V] idea from `WEB/.../indexer/TreeEventCollector.ts:3-25`, `tasks/CoreTasks/IncrementalUpdateTask.ts:27-49`, `tasks/CoreTasks/PersistDataTask.ts:6-7`, `:17-45` | A failure specific to one node is quarantined and replayed later, so that the cursor does not stay stuck (`NodeTreeIndexPopulator.ts:200-211`). |
| **osirison** | SQLite table, one row per volume | in the final transaction of a fully successful pass, never in a checkpoint [O] `OSI/CLAUDE.md:184` | The cursor is held by: a deletion awaiting approval, a node that disappeared during the pass, a failed item, a node announced but absent from the listing (`OSI/CLAUDE.md:188`, `:200`, `:201`, `:204`). Hence frequent replays of the same delta. |

Two safe disciplines therefore exist:

- **(A) cursor held until complete application** (SDK, osirison): simple, but a failed item blocks everything and forces replays;
- **(B) cursor advanced as soon as the event is durably turned into a "to re-check" mark, in the same transaction** (Windows, quarantine variant of the web indexer): no blocking, and the mark survives a crash.

Replay idempotence: guaranteed in all four clients, because the event carries no data. Replaying amounts to re-reading the same current state.

---

## 7. Bootstrap

Safe sequence: **(1)** read the latest ID, **(2)** persist it with an "enumeration in progress" mark, **(3)** enumerate the tree, **(4)** replay from the ID read in (1). Any change that occurred during (3) is either already seen by the enumeration or given again by (4); since the re-read state is authoritative, the duplicate has no effect.

| Client | What it does | Evidence |
|---|---|---|
| SDK | Without a cursor, `iterateEvents` reads `latest` and returns only a `FastForward` carrying that ID; it is up to the caller to store it before loading anything | [V] `JS/internal/events/index.ts:139-147`; `CS/Volumes/VolumeOperations.cs:175-180` |
| CLI | Subscribes to a volume at the first resolved node: the node is loaded **before** `latest` is read. Small loss window, harmless for a cache | [V] `CLI/cli/paths.ts:197-207`, `CLI/events/manager.ts:98-109`, `JS/internal/events/eventManager.ts:40-48` |
| Windows | Empty anchor: reads `latest`, emits a "skipped events" entry that marks the roots to re-enumerate, then records the anchor. The anchor is therefore read before the enumeration | [V] idea from `WIN/.../Volumes/Events/VolumeEventClient.cs:34-71`, `RemoteEventLogClient.cs:196-203` |
| Web indexer | Resolves the latest ID (database, otherwise API), **subscribes first**, then walks the tree; events accumulated during the walk are processed afterwards. Breadth-first walk, resumable through checkpoints | [V] idea from `WEB/.../tasks/CoreTasks/IndexPopulatorTask.ts:26-32`, `TreeSubscriptionRegistry.ts:60-72`, `NodeTreeIndexPopulator.ts:73-90` |
| osirison | Captures the cursor before the walk; if it cannot read it, persists none | [O] `OSI/CLAUDE.md:184`; `OSI/docs/incremental-reconcile-design.md:110-118` |

osirison's lesson [O] `OSI/docs/adr/0004-…md:132-138`, `OSI/CLAUDE.md:184`: anchoring the cursor **after** the walk amounts to claiming that the changes made during the walk have been applied. Their walks lasted 30 minutes, and since a restart no longer re-walks everything, such an error is permanent.

Conditions for falling back to a full enumeration, across all clients: no cursor; `Refresh`; cursor rejected; change of the local schema version (web, `IndexPopulatorTask.ts:34-38`); explicit user request; in osirison, a cursor that is too old and an optional periodic sweep (`OSI/CLAUDE.md:190-191`).

Two protections in the Windows client against enumeration false positives (ideas, GPL):

- **Two passes**: the enumeration infers a deletion from the absence of a node in its folder. But a node moved during the enumeration to a folder that has already been walked is seen nowhere. The first pass therefore enumerates without concluding any deletions, the events then resolve the moves, and only the second pass deletes (`WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/UpdateDetection.cs:39-66`). A FIXME there acknowledges that the 20 s floor can prevent receiving the event that would save the node (`:62`).
- **No deletion while branches remain to be enumerated** on the volume (`WIN/.../UpdateDetection/StateBased/DeletionDetection.cs:62-79`).

With direct API access, we can do better: a "missing" node is re-checked **by its ID** before any conclusion (section 10).

---

## 8. Pitfalls osirison observed in live use

osirison drives the official `proton-drive` CLI as a subprocess and talks directly to the API only to read the stream (`OSI/CLAUDE.md`: modules `proton.rs`, `events.rs`, `session.rs`).

### 8.1 Caused by the CLI as an intermediary: they disappear with a direct client

| # | Pitfall | Observation | Why it disappears |
|---|---|---|---|
| C1 | **The listing stays indefinitely behind the stream.** The CLI answers from a local cache that only its own event loop refreshes; that loop is started without being awaited and abandoned at the end of the process. | 2026-10-22: a folder created from the iPhone is announced by the stream but absent from the listing; the fallback walk re-reads the same cache; the cursor, captured before the walk, moves past the creation; eight files created afterwards in that folder are classified "outside the folder". Folder lost for **eleven days**. Analysis of 2026-11-02 and 11-03: in 4,700 runs, no volume event reached the cache. `OSI/docs/adr/0006-…md:422-455`, `:457-482`; `OSI/CLAUDE.md:141`, `:144`, `:188`; `OSI/src/reconstruct.rs:46-53` | We keep our own mirror and re-read by ID. The mechanism is consistent with the CLI code: start not awaited (`JS/internal/events/eventManager.ts:47`), stop that waits only for processing already under way (`CLI/events/manager.ts:150-180`), cache served as long as the node is not "stale" (`JS/internal/nodes/nodesAccess.ts:88-103`). The "children loaded" marker described by osirison no longer exists in the SDK studied, which always re-reads the list of children (`refs/sdk/client/js/CHANGELOG.md:50-53`, `nodesAccess.ts:146-178`). |
| C2 | **Ruinous full walk**: the CLI is not concurrency-safe (shared SQLite), so one listing at a time. | Walks of 25 to 31 min for about 957 folders (11 walks measured); 80 min with a cold cache versus 28 with a warm one (2026-11-03). `OSI/src/daemon.rs:978-986`; `OSI/CLAUDE.md:143-144`; `OSI/docs/adr/0006-…md:517-522` | Children are obtained through paginated ID lists, metadata in batches of 100, with moderate parallelism possible. The fallback remains costly and must stay rare (README), but is no longer prohibitive. |
| C3 | **Impossible to read a node by its ID**: everything is addressed by path. Hence "condition S", the nodes that "cannot be placed", and a full walk for a foreign event. | 2026-10-09/10: seven fallbacks caused by two nodes located elsewhere on the volume. `OSI/docs/adr/0006-…md:25-42` | `POST drive/v2/volumes/{volumeID}/links` (section 2.2). |
| C4 | **The ID of the created node is not returned** by `upload` and `create-folder`: records without an ID until the next listing, ambiguous echo. | `OSI/docs/adr/0006-…md:47-51` | The API returns `Folder.ID` and `File.ID` (section 3.4). |
| C5 | **Session borrowed from the CLI** through the keyring: token expired if the CLI is inactive, pass skipped. | `OSI/docs/adr/0001-…md:203-208` | Own session and own refresh. |
| C6 | Per-pass cache: every walk is cold, loss of the CLI's journal. | 2026-11-03, `OSI/CLAUDE.md:144` | Not applicable. |
| C7 | Spoofing of `x-pm-appversion` (`cli-drive@0.5.0`). | `OSI/src/daemon.rs:11537-11539` | Forbidden by the README; we send `external-drive-…`. |
| C8 | **A partial listing makes deletions appear**: an undecodable node dropped from the listing reads as deleted and schedules a local deletion. | `OSI/CLAUDE.md:145` (#59) | The principle remains valid for us: a node that is present but unreadable is never "absent" (invariant S12). |

### 8.2 Intrinsic to the service: still true with a direct client

| # | Pitfall | Observation | Consequence for us |
|---|---|---|---|
| I1 | **Per-volume feed**: most events concern other folders. | 2026-10-09/10, `OSI/docs/adr/0006-…md:14-16`, `:30-42` | Filter by ancestry after a re-read. |
| I2 | **Events without content**: no name, no path. | 2026-07, `OSI/src/events.rs:7-13` | Re-read the node; keep `LinkID → path` locally. |
| I3 | **Trash = update with a flag.** | 2026-07, `OSI/src/events.rs:499-506` | Test `State` and `IsTrashed`, not the type. |
| I4 | **One event per link**: nothing for descendants. | `OSI/src/reconstruct.rs:227-233`; `OSI/docs/adr/0006-…md:128-131` | Cascade on removal, re-enumeration on appearance. |
| I5 | **The feed goes down**: timeouts, 429, 5xx. | Ten episodes from 2026-09-15 to 2026-10-10; three lasted 2.6, 8.9 and 32.6 min; in 20 of the 25 timeouts, the next request failed too (outages, not lost packets). On 2026-10-10, a single timeout cost 25 min of traversal; eight traversals of this kind in three weeks, 3.8 hours. `OSI/src/daemon.rs:978-986`; `OSI/docs/adr/0004-…md:58-83` | No response says nothing about the tree: wait and ask again; no action, no resync. Their transport is `curl` limited to 30 s, which may have amplified the phenomenon [S]. |
| I6 | **Reads lag behind writes**: right after a write, a read may return the old state. | The web client waits 500 ms after its own actions because a file that has just been committed may still appear as a draft on the replicas (idea from `WEB/packages/drive/modules/busDriver/internal/BusDriver.ts:122-135`). Osirison: "what lags is the server's listing" once the CLI cache was ruled out, `OSI/CLAUDE.md:188`, `OSI/docs/adr/0006-…md:344-350`; limitation #30, `OSI/docs/incremental-reconcile-design.md:41-43` | Never conclude from a single read that contradicts the event or that would undo our own write (invariants S4 and S9). |
| I7 | **The listing is "now", the delta is "before"**: the re-read state may be ahead of the event being processed. | `OSI/docs/adr/0006-…md:233-239` | Harmless if we apply states and not operations. |
| I8 | **Unknown retention.** | `OSI/docs/adr/0004-…md:90-96` | Handle `Refresh`; persist empty advances. |
| I9 | **Events without `ParentLinkID`**: root links; perhaps other cases too, such as a restored node. | Unmeasured hypothesis, `OSI/docs/adr/0006-…md:99-100`, `:417-420` | Never trust the hint: re-read. |
| I10 | **Restore from the trash**: never observed. | `OSI/CLAUDE.md:93` | Capture it at the first live test. |
| I11 | **The synced root receives its own events** if it is renamed, moved or trashed; creating or renaming a child does not send it any. | 2026-10-10, `OSI/docs/adr/0006-…md:409-415`; `OSI/src/reconstruct.rs:202-210` | Explicit stop case (invariant S15). |
| I12 | **Order** assumed, never guaranteed. | `OSI/docs/adr/0006-…md:225-227` | Our processing does not depend on it: it re-reads the state. |

### 8.3 Lessons of method to carry over

- **Model-based** tests: random histories of operations on a tree, converted into events, compared with what a full traversal would list. They found hundreds of wrong maps that hand-written tests had missed [O] `OSI/docs/adr/0006-…md:286-312`.
- Live tests "read-only by default, write on opt-in, probe cleaned up, no identifier displayed" [O] `OSI/tests/events_scope_live.rs:21-37`.
- An unknown type must not break the page, but a known type without a `LinkID` must not be silently skipped, otherwise the cursor would move past a real change [O] `OSI/src/events.rs:320-340`.

---

## 9. "Core" events

v5 response (`EventInfo`) [V] `coreTypes:11183-11474`: `EventID`, `Refresh` (mask: 0 nothing, 1 Mail, 2 Contacts, 255 everything), `More` (0 or 1), then collections including `User`, `UserSettings`, `Addresses[]`, `Organization`, `Subscription`, `UsedSpace`, `ProductUsedSpace`, and `DriveShareRefresh{Action}`.

| Element | Who uses it | Relevance for our daemon |
|---|---|---|
| `Refresh ≠ 0` (255 in practice on v5) | SDK: re-read the received shares [V] `JS/internal/events/apiService.ts:47-48`, `:58-71`. Windows: clear the address cache, re-read the user and settings [V] idea from `WIN/.../Core/Events/UserAddressChangeHandler.cs:18-29`, `WIN/Proton.Drive.Sdk.Sync.Agent/Account/UserStateChangeHandler.cs:18-24` | Reload user, addresses and keys. |
| `Addresses[]` (`ID`, `Action` 0 deleted, 1 created, 2 modified, 3 flags) | Windows: clears the address key cache | **Important**: address keys decrypt the share keys and verify signatures. |
| `User` | Windows: account state, unpaid, maximum space [V] idea from `UserStateChangeHandler.cs:26-41` | User keys, unpaid (stop uploads), quota. |
| `UsedSpace`, `UsedDriveSpace`, `ProductUsedSpace` | Windows [V] `WIN/.../Core/Events/Contracts/CoreEventListResponse.cs` | Quota for `status`. |
| `Subscription`, `Organization`, `UserSettings` | Windows | Plan change; secondary. |
| `DriveShareRefresh.Action == 2` | SDK: "shared with me" has changed [V] `JS/internal/events/apiService.ts:61`, `coreTypes:10125-10130` | Not applicable in the first version. |

**Revoked session or changed password**: no dedicated handling in the code read. Revocation shows up as a 401, then as a failure to refresh the token (`refs/sdk/incubating/account/js/src/apiClient.ts:82-160`). A password change re-encrypts the keys: it would arrive through `User` or `Addresses` [S]. The daemon must have a "reconnection required" state that **suspends** sync without deleting anything.

v6 (`Stream`) carries only `{ID, Action}` lists per collection, with boolean `More` and `Refresh`; each object must be re-read [V] `coreTypes:7777-7837`. The web client is migrating to it (`WEB/packages/shared/lib/api/events.ts:19-27`). The JS SDK stays on v5 with a TODO (`JS/internal/events/apiService.ts:44`). The "incubating" C# account module targets v6 but is not yet wired up (`refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Events/EventsApiClient.cs:8`). Recommendation: v5 for now, behind a narrow interface.

Cadence: 30 s in the SDK, 90 s ±20% on Windows (section 5). For us, 90 s is enough.

---

## 10. Recommendation for our daemon

Everything that follows is a design proposal, not an observed fact.

### 10.1 Principles

1. **An event is a hint, not an instruction.** It says "node `LinkID` needs to be re-checked". The decision is made on the state re-read by ID. This is what the SDK (stale cache then re-read) and the web indexer do in practice; it is also what makes order, duplicates, grouping and echo irrelevant.
2. **Hint and cursor in the same SQLite transaction** (discipline B of section 6). A change is never lost: it is either in the mirror, or in the table of nodes to re-check, or after the cursor.
3. **No local deletion by deduction.** An absence from a children listing triggers a re-check by ID, never a deletion.
4. **Error, outage or uncertainty: wait, do not act.**
5. **v2**: this is the SDK's contract, so the one Proton will keep alive. Our mirror provides the old parent that v1 used to give.

### 10.2 Persistent structures (one SQLite database, a single writer)

| Table | Contents |
|---|---|
| `volume_state` | `volume_id`, `root_link_id` (synced root), `cursor` (nullable), `cursor_updated_at`, `mode` ∈ {`Bootstrap`, `Steady`, `Resync`, `Stopped(reason)`}, `generation` (integer) |
| `remote_node` (the mirror) | `link_id` (key), `parent_link_id`, `kind` ∈ {`File`, `Folder`}, `state` ∈ {`Active`, `Trashed`}, `name`, `name_hash`, `revision_id`, `previous_revision_id`, `seen_generation`, `absent_strikes` |
| `remote_dirty` | `link_id` (key), `reason` ∈ {`Event`, `Enumerate`, `Verify`}, hints (`event_type`, `hint_parent`, `hint_trashed`), `first_seen_at`, `not_before`, `attempts`, `quarantine` (nullable) |
| `folder_scan` | `link_id` (key), `depth` ∈ {`Shallow`, `Deep`}, `anchor` (pagination resume point), `generation` |
| `own_op` | our own operations in progress: `link_id` (once it is known), `parent_link_id`, `kind`, `expected_revision_id`, `state` |

The mirror stores **no path**: a path is computed by walking up `parent_link_id`. A renamed folder therefore leaves no descendant with a stale path, a known defect in osirison (`OSI/docs/adr/0006-…md:229-231`).

Rust types: one `enum` per closed set (`EventType`, `LinkState`, `Mode`, `DirtyReason`) and distinct wrapper types for `VolumeId`, `LinkId`, `EventId`, `RevisionId`, so that an `EventId` can never be compared, ordered or confused with a `LinkId`.

### 10.3 Step 1, ingestion (every 30 s ±20%)

```
loop:
  r = GET drive/v2/volumes/{vol}/events/{cursor}
  depending on r:
    timeout | connection | 429 | 5xx
        -> write nothing; backoff (10.7); exit
    401 -> refresh the session once; on failure: mode = Stopped(AuthRequired)
    body Code 2501 (not HTTP 404)
        -> mode = Stopped(VolumeInaccessible); alert; DELETE NOTHING
    body Code 2061 (invalid cursor) -> same as Refresh, after reading events/latest
    200 unparseable, or any other 4xx
        -> write nothing; alert; long backoff
    200, Code 1000, Refresh = true
        -> TRANSACTION { cursor = r.EventID ; mode = Resync ; generation += 1 } ; exit
    200, Code 1000
        -> TRANSACTION {
             for each e in r.Events, in order:
               if e.Link.LinkID present:
                   upsert remote_dirty(e.Link.LinkID, Event, hints, not_before = now + 3 s)
               else if e.EventType ∈ {0,1,2,3}:
                   mode = Resync ; generation += 1     # change that cannot be attributed
               else: log and ignore                    # future type, no link
             cursor = r.EventID                         # even if Events is empty
           }
           if r.More and r.EventID ≠ old cursor: continue; else exit
```

Notes:

- an unknown type **with** a `LinkID` still marks the node: re-reading is always safe;
- the 3 s delay before the re-read absorbs read lag (I6). The web client waits 500 ms after its own actions and 5 s in its indexer; the value needs tuning [S];
- `ConvertibleExternalInvitations` is ignored; `DisableSdkQuotaChecks` is passed on to the upload module.

### 10.4 Step 2, re-reading marked nodes

```
ids   = up to 100 link_id from remote_dirty, not_before <= now, with no own_op in progress on that node
links = POST drive/v2/volumes/{vol}/links { LinkIDs: ids }     # all or nothing
for each id: decision = decider(mirror[id], links.get(id), ancestry, own_op)   # pure function
TRANSACTION { apply the decisions to the mirror ; create the sync intents ;
              delete or reschedule the remote_dirty rows }
```

`decider`, case by case:

| Re-read state | Mirror | Decision |
|---|---|---|
| **Absent from the response** | unknown | If the hint was Create or Update: reschedule (30 s, 1 min, 2 min… for 15 min), then give up and log it. If the hint was Delete: nothing. |
| **Absent from the response** | known | `absent_strikes += 1`. On the first observation: reschedule at 30 s. On the second: `RemoteGone`, cascade over the mirror subtree, "move to local trash" intent on the subtree root (guards in 10.8). |
| Draft (`State = 0` or no active revision) | any | Reschedule: a Create event only exists after validation, so seeing a draft is read lag. Ignore it if it is our own upload in progress. |
| `State = 2` (trash) | active | `RemoteTrashed`: cascade; "local trash" intent. The state is explicit: one read is enough. |
| `State = 2` | unknown | Nothing. |
| `State = 1`, ancestry **out of scope** | known | `LeftScope`: same treatment as a disappearance (the re-read parent is explicit). |
| `State = 1`, out of scope | unknown | Nothing: foreign event (I1). |
| `State = 1`, in scope | unknown, or known in trash | `Appeared` or `Restored`: insert. Folder: `folder_scan(Deep)`. File: download intent, after a local collision check. |
| `State = 1`, in scope | known, different parent or name | `MovedOrRenamed`: update the mirror; local move intent, by identity and not by path. |
| `State = 1`, in scope | known, different `RevisionID` | If the re-read revision is `previous_revision_id`: **stale read**, reschedule. Otherwise `ContentChanged`: download intent. |
| `State = 1`, in scope | known, identical | Nothing: this is how the echo is absorbed. If it is a folder and the hint was type 2 or 3: `folder_scan(Shallow)` (section 3.3, rule 3). |
| Node present but **undecryptable** | any | Never "absent". Quarantine the row with the reason, do not touch the mirror, report in `status`. |

Ancestry: walk up `ParentLinkID`. Parent in the mirror and active: in scope. Parent equal to the synced root: in scope. Parent in the mirror but in trash: treat as trash. Unknown parent: re-read it by ID (memoized for the batch) and continue. Null `ParentLinkID` without having crossed the root: out of scope. Depth bounded to 64, beyond that `mode = Resync`. An unknown ancestor found in scope is inserted with a `folder_scan(Deep)`.

### 10.5 Step 3, examining a folder

```
ids      = all pages of GET drive/v2/volumes/{vol}/folders/{id}/children   # all or nothing, resume by anchor
known    = active children of id in the mirror
new      = ids − known  -> upsert remote_dirty(Enumerate)   # re-read, inserted; folders get a Deep scan
missing  = known − ids  -> upsert remote_dirty(Verify)      # NEVER deleted here: the re-read by ID decides
if Deep: schedule the same examination for each already known subfolder
mark each node seen with seen_generation = current generation
```

We do not know whether this listing returns children that are in the trash [S]: we therefore rely only on the `State` re-read by ID.

### 10.6 Bootstrap and `Refresh`

```
1. if cursor missing or invalid:
       c = GET drive/volumes/{vol}/events/latest          # retry until success; nothing else before
       TRANSACTION { cursor = c ; mode = Bootstrap or Resync ; generation += 1 }
2. folder_scan(root_link_id, Deep) ; ingestion and re-reading continue meanwhile
3. when idle (folder_scan empty AND remote_dirty empty):
       for each active mirror node with seen_generation < generation:
           upsert remote_dirty(Verify)                    # verdict by ID, absence confirmed twice
4. when remote_dirty is empty again: mode = Steady
```

- `Refresh` never empties the mirror: emptying it would make every local file read as new, or every remote file as deleted.
- As long as `mode ≠ Steady`, no local deletion intent is **executed**: they are computed and held.
- Step 3 makes the idea of Windows' two passes unnecessary: a node moved during enumeration into an area already seen is found again by its ID, active, under another parent.
- Optional periodic verification, at most weekly and disabled by default: same procedure without touching the cursor. The README rules out frequent traversals.
- Identity guard at startup: if the main volume or `root_link_id` are no longer the recorded ones (volume locked then recreated after a password reset, `VolumeState` 3 in `driveTypes:3443-3446`; remote folder changed), `mode = Stopped` and an explicit user decision. Osirison had to add this guard after the fact (`OSI/CLAUDE.md:216`).

### 10.7 Cadence

- Volume: 30 s ±20% (the SDK's "own volume" constant). Switch to 90 s ±20% (the Windows value) if 429s appear. Immediate poll, with a jitter of 0 to 5 s, when the network returns or on wake from sleep.
- Consecutive failures: interval × {1, 1, 2, 3, 5, 8, 13}, like the SDK; `Retry-After` honored on 429, 10 s by default.
- Silent stream: we keep asking. **No fallback to an enumeration on mere silence.** `status` shows it after 10 minutes.
- Core: 90 s ±20%.
- Re-read: batches of 100, separated by a short pause.

### 10.8 Guards before any destructive local action

1. Destination: the local trash (XDG), never `unlink`.
2. Verdict by ID required: explicit trash, explicit exit from scope, or absence observed twice at least 30 s apart.
3. If the local file has changed since the last sync, the deletion is abandoned in favor of conflict handling.
4. Mass guard: beyond 20 top-level deletions in a single cycle, suspend, re-verify after a delay, then ask for confirmation. Windows throttles and restarts detection from 20 deletions, then in steps of 1,000 (`WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/BulkDeletionDetector.cs:7-8`, `:19-30`); osirison has an approval step for deletions (`OSI/CLAUDE.md:200`).
5. Event targeting the synced root itself: stop and require an explicit decision. Windows detects this case separately (`WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/RootDeletionDetector.cs:20-35`).

### 10.9 Echo and own operations

- Every write records the `link_id` in `own_op` as soon as it is known: at draft creation for an upload, hence before any event.
- The re-read of a node is deferred as long as an `own_op` concerns it.
- At the end of an operation, **the same transaction** writes the resulting remote state into the mirror (`revision_id`, the old one becoming `previous_revision_id`, parent, name) and closes the `own_op`. The echo event then yields "identical: nothing".
- The only remaining race: folder creation, whose ID only arrives with the response. If the event is re-read before that, the folder "appears" while a local folder with the same name and parent is waiting for its remote creation: the engine must **adopt** this `LinkID`, not create a duplicate. This merge case is needed anyway, since two devices can create the same folder.
- Writes are guarded on the server side by `OriginalHash` and `CurrentRevisionID`: a `Code: 2000` refusal marks the node for re-verification; it is never forced.

### 10.10 Safety invariants to test

| # | Invariant |
|---|---|
| S1 | The cursor is written only in a transaction that also contains the marks of all the events of the page, or the switch to `Resync`. |
| S2 | At bootstrap and on `Refresh`, the persistent cursor is read and written before the first listing. |
| S3 | No local delete intent is ever born from an absence in a children listing. |
| S4 | A local delete requires a verdict by ID (10.8, point 2) and goes to the local trash. |
| S5 | No error (network, 4xx, 5xx, parsing, decryption, `2501`) produces a local delete or advances the cursor. |
| S6 | Idempotence: replaying any sequence of already-ingested events, duplicated or reordered, changes neither the mirror nor the intents. |
| S7 | Convergence: at rest, the mirror equals the server tree restricted to the scope. |
| S8 | Echo: an own operation whose result is recorded produces no intent when its event arrives. |
| S9 | Stale read: a re-read state equal to a known earlier state triggers no action. |
| S10 | Mass guard respected. |
| S11 | Volume or root different from those recorded: stop, no action. |
| S12 | A node that is present but unreadable is never treated as absent. |
| S13 | `Refresh` never empties the mirror and produces no delete before the rest of step 3 of 10.6. |
| S14 | An out-of-scope event modifies neither the mirror nor the disk. |
| S15 | An event on the synced folder root stops the sync instead of propagating. |

### 10.11 Scenarios for the fake server

The fake server holds a model tree and an event journal with unordered opaque IDs, and can inject: pagination (`More`), expiry (`Refresh`), empty advance, read lag (returning a state N operations old), failures (timeout, 429 with `Retry-After`, 5xx), `Code: 2501`, and duplicated and reordered events.

| # | Scenario | Expected |
|---|---|---|
| T1 | Remote change during the bootstrap enumeration | seen once, applied once |
| T2 | Hard stop between the response and the ingestion transaction | replay without double effect |
| T3 | Hard stop after ingestion, before the re-read | marks kept, handled at restart |
| T4 | Three pages with `More`; then `More` with unchanged `EventID` | everything ingested; no infinite loop |
| T5 | `Refresh` with the tree modified in the meantime | cursor advanced first, mirror rechecked, deletes only at rest |
| T6 | Empty `Events` and changed `EventID` | cursor persisted |
| T7 | File moved to the trash, then restored | local trash, then new download |
| T8 | Folder of 50 files moved to the trash (a single event), then restored (a single event) | cascade, then `Deep` examination |
| T9 | Permanent deletion of a node already in the trash | nothing more locally |
| T10 | Delete (0) on an active node of the mirror | two absence findings, then local trash |
| T11 | Move within the scope; out of the scope; full folder moved into the scope | local move; local trash; `Deep` examination |
| T12 | Renames A→B→C read after the fact | a single local move to C |
| T13 | New remote revision; echo of our upload; re-read returning the old revision | download; nothing; reschedule without download |
| T14 | 500 events elsewhere on the volume, including links without a parent | mirror and disk unchanged |
| T15 | Property: random history with duplicated and permuted events | S6 and S7 |
| T16 | Timeout, 429, 503 for 20 minutes | no cursor, no resync, no action; backoff as specified |
| T17 | `Code: 2501`; bare HTTP 404 | `Stopped` with no local effect; plain error |
| T18 | Type 99 with `LinkID`; type 1 without `Link` | node re-read; `Resync` |
| T19 | Undecryptable name | quarantine, nothing deleted |
| T20 | Create announced, node absent for K reads then present | finally inserted |
| T21 | Update of a folder with children added and removed without their own events | `Shallow` examination: addition inserted, removal verified by ID |
| T22 | 200 disappearances in one cycle | mass guard |
| T23 | Volume or root changed at startup | `Stopped` |
| T24 | Folder creation whose event arrives before the response | adoption of the `LinkID`, no duplicate |

Model-based test, in the manner of osirison (section 8.3): random operations (create, modify, rename, move within, out of and into the scope, trash, restore, delete), consumer plugged into the fake server with random lag and failures; check S7 at rest, and that no local trash intent targeted a node that stayed continuously active in the scope.

---

## Appendix A — Test vectors

**A1. Real page** captured on 2026-11-02 by osirison (identifiers shortened by them), Apache-2.0, `OSI/tests/fixtures/volume-events-folder-with-files.json`: a folder created from the iPhone, then three files. Note: the folder comes first; each file names the folder as its parent; the page `EventID` equals that of the last event; the IDs are not ordered.

```json
{
  "Events": [
    { "EventID": "XjBkEFPgSWACqmqo2P1hbg", "EventType": 1,
      "Link": { "LinkID": "LlqrJsuOCxEzl0CAAroquYT2", "ParentLinkID": "GOFEby1gEiSABeGbi4Bcm_hd", "IsShared": false, "IsTrashed": false } },
    { "EventID": "LzxZxDE7CX5WqFj_pEChUA", "EventType": 1,
      "Link": { "LinkID": "WGk_tSUvJBJnMGw8R_POz5aZ", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } },
    { "EventID": "snsuZS3SyxEmJy7A2f4gXg", "EventType": 1,
      "Link": { "LinkID": "aGM3yEC3uYJdEHQnfvyilDTm", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } },
    { "EventID": "ByUJ_sj7HYfhqF78KNQJzQ", "EventType": 1,
      "Link": { "LinkID": "WDl_Oaxso8MSF6XRoIvmIPau", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } }
  ],
  "ConvertibleExternalInvitations": [],
  "EventID": "ByUJ_sj7HYfhqF78KNQJzQ",
  "More": false,
  "Refresh": false,
  "DisableSdkQuotaChecks": false,
  "Code": 1000
}
```

**A2. Synthetic forms**, conforming to the schema but not captured:

```json
{ "Code": 1000, "EventID": "c1", "More": false, "Refresh": false, "DisableSdkQuotaChecks": false,
  "ConvertibleExternalInvitations": [],
  "Events": [ { "EventID": "e1", "EventType": 3,
                "Link": { "LinkID": "n1", "ParentLinkID": "p1", "IsShared": false, "IsTrashed": true } } ] }
```

```json
{ "Code": 1000, "EventID": "dernier", "More": false, "Refresh": true, "DisableSdkQuotaChecks": false,
  "ConvertibleExternalInvitations": [], "Events": [] }
```

```json
{ "Code": 1000, "EventID": "dernier" }
```

Other synthetic examples from osirison: `OSI/tests/fixtures/volume-events-{create,trash,mixed,refresh,latest}.json`. Test cases for the SDK handlers: `JS/internal/events/volumeEventManager.test.ts:54-241`, `eventManager.test.ts:186-222` (backoff), `eventScheduler.test.ts:22-47` (intervals).

---

## Uncertainties

To be resolved during the first live test (read-only first, then writes in a test folder), capturing the raw pages.

1. **Retention period** of events and the exact behavior of an expired cursor: always `Refresh=true`, never a truncated list? The contract says so, nobody has measured it.
2. **Restore from the trash**: type emitted, value of `ParentLinkID`, case of the original parent having disappeared. *Partly resolved on 28 Nov (ticket 016)*: type 3, a single event; the case of the vanished parent remains unknown.
3. **Move**: shape of the event not captured; possible events for the old and the new parent (a priori none); case of a move between "My files" and a device. *Partly resolved on 28 Nov (ticket 016)*: one type 3 for the node alone, nothing for the parents; a renamed folder receives only one, its three files none. The device case remains unknown.
4. **Permanent deletion**: shape of the `Link` of a type 0; is there first an update, then a Delete at collection? *Still open*: the brief forbids any permanent deletion on the real account; type 0 is tested only against the fake server.
5. **Delete through loss of access** on one's own volume: in which real cases?
6. **Update of a folder without events for its children**: which operations exactly? The `Shallow` re-read of 10.4 is a precaution that we do not know to be necessary, nor sufficient.
7. **Order** guaranteed or not; possible **grouping**; **page size**.
8. **Read lag after write**: order of magnitude on `POST …/links` and `GET …/children`. The proposed delays (3 s, two findings at 30 s) are cautious choices, not measurements. *Measured on 28 Nov (ticket 016, 10 changes of 6 kinds)*: each event was in the stream from the first poll (0.9 to 4.8 s after the end of the write, probe opening time included: the real latency is shorter), and the re-read by ID done immediately was **every time already fresh**, the listing too. No lag observed; the 3 s delay is kept (10 samples from a quiet night do not prove the absence of lagging replicas under load).
9. **Does the children listing** return children in the trash? (The fake server does not return them; ticket 016 re-reads by ID so as not to depend on it.)
10. **Rate limits**: thresholds unknown; 30 s is the SDK's value, not a guarantee.
11. **Acceptance of `x-pm-appversion: external-drive-…`** on these endpoints: promised by the README, not tested (osirison impersonates the CLI).
12. **Revoked session or changed password**: no dedicated signal found; to be checked in the note on authentication.
13. **Exact atomicity** of the Windows anchor with its mirror tree: same database verified, same transaction assumed.
14. **Future of v1**: not marked deprecated, but absent from the SDK. And **cryptographic migration** announced for late 2026 or early 2027, whose effect on events is unknown.
15. **Locked volume** after a password reset: behavior of the stream not studied.
16. **Events without `ParentLinkID`**: frequency and real cases, apart from root links.
17. The dates of the header commits and the interpretation of osirison's incidents rest on their own writings: accounts consistent with the CLI code that I read, but not reproduced.
