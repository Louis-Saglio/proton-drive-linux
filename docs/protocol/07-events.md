# Events

Each volume has an event stream. An event says only **which link changed**, never how: the client
re-reads the node by ID. The stream covers the whole volume, the cursor is held by the client, and
the delivery is "at least once".

## Endpoints

| Role | Route | Response |
|---|---|---|
| Latest event of a volume | `GET drive/volumes/{volumeID}/events/latest` | `{EventID, Code}` |
| Events of a volume, v2 ("light") | `GET drive/v2/volumes/{volumeID}/events/{eventID}` | below |
| Events of a volume, v1 | `GET drive/volumes/{volumeID}/events/{eventID}` | full links |
| Per share (deprecated) | `GET drive/shares/{shareID}/events/latest`, `…/events/{eventID}` | like v1 |
| Latest account event | `GET core/v4/events/latest` | `{EventID, Code}` |
| Account events | `GET core/v5/events/{id}` (v4 deprecated, v6 a newer form) | [core events](#core-events) |

[V] [`driveTypes.ts:392-494`]
[`js/internal/events/apiService.ts:38-108`]. The SDK uses v2; the Windows client and
go-proton-api still use v1. The volume routes take **no query parameter** (`query?: never`): page
size and filtering cannot be chosen [V] [`driveTypes.ts:8363-8457`].
The server keeps no per-client position: the cursor is in the URL, and several clients can read the
same stream independently. [O] The v2 and `latest` routes accept an `external-drive-…` identifier.

### v2 response

[V] [`driveTypes.ts:4335-4366`]:

```
{ "Events": [
    { "EventID": <id>, "EventType": 0|1|2|3,
      "Link": { "LinkID": <id>, "ParentLinkID": <id>|null (optional),
                "IsShared": bool, "IsTrashed": bool } } ],
  "ConvertibleExternalInvitations": [ { "LinkID": <id> } ],
  "EventID": <id>, "More": bool, "Refresh": bool,
  "DisableSdkQuotaChecks": bool, "Code": 1000 }
```

- `EventID` (top level): "Last event ID that can be used on the next call. Will be
  latest/newest-event-id if requested last-event-id does not exist."
- `More`: more events to pull now. `Refresh`: "true if client needs to refresh from scratch as their
  provided event does not exist anymore, i.e. too much time passed since the last event sync". v1
  sends both as `0|1`.
- `ConvertibleExternalInvitations` serves sharing; `DisableSdkQuotaChecks` tells the client to skip
  its local quota checks.
- Identifiers are opaque. **Event IDs have no order**: never compare two, only test equality [O]
  (capture below).

v1 events also carry `CreateTime`, the full link (encrypted name, keys, state, revision),
`ContextShareID` and `Data.FromParentLinkID` ("Parent before the move") [V]
[`driveTypes.ts:4271-4334`].

### Errors

| Situation | Meaning |
|---|---|
| body `Code` 2501 (not an HTTP 404) | the volume's events are no longer accessible: all its shared nodes were unshared, or it was deleted; the SDK stops tracking it [V] [`js/internal/events/volumeEventManager.ts:74-98`] [`js/internal/events/interface.ts:139-143`] |
| HTTP 404 | a plain HTTP error |
| `Code` 2061 | malformed cursor: the Windows client treats it as lost, reads `latest` again and rechecks everything [V] [`windows-drive/…/Events/VolumeEventClient.cs:87-108`] |
| 429, 5xx, timeout | as everywhere ([rate limits](01-api.md#rate-limits-and-retries)) |

## Event types

| `EventType` | API name | Used for |
|---|---|---|
| 0 | Delete | permanent deletion, **or** the node leaving what the user may access |
| 1 | Create | a node appeared (created, or entered what the user may access) |
| 2 | Update | new content (revision) |
| 3 | UpdateMetadata | rename, move, trash, restore, sharing change |

[V] [`driveTypes.ts:3968-3972`]
[`cs/Events/NodeDeletedEvent.cs:5-12`]. The official clients get
almost nothing from the type: the JS SDK maps 2 and 3 to one "updated", the C# SDK 1, 2 and 3 to one
"updated" [V] [`js/internal/events/apiService.ts:20-25`]. An unknown type is an error
in C#.

A v2 event carries only identifiers and two flags: no name, keys, size, revision, previous parent,
time or author [V] [O]. **After each event, the node must be re-read**: `POST
drive/v2/volumes/{volumeID}/links` ([loading](04-nodes-and-keys.md#loading-nodes-in-batches)), where
a node that no longer exists or is no longer accessible is simply absent — the API does not
distinguish the two.

## Semantics

| Remote operation | v2 event |
|---|---|
| File creation | type 1, `ParentLinkID` = the folder. Emitted when the first revision is committed: a draft produces nothing [V] [O] |
| Folder created then filled | one type 1 per node, the folder first, then each file naming it as parent [O] |
| New revision | type 2 [V] [O] |
| Rename | type 3, `ParentLinkID` unchanged; the parent folder gets no event [O] |
| Move | type 3, `ParentLinkID` = the **new** parent; the old one is not given in v2; neither parent gets an event [O] |
| Trash | type 3 with `IsTrashed = true` (not a Delete) [V] [O] |
| Restore from trash | type 3 with `IsTrashed = false` [V] [O] |
| Permanent deletion | type 0 [V]; shape of its `Link` not observed |
| Sharing change | type 3 with `IsShared` changed [V] |
| Descendants of a folder trashed, deleted, restored, moved or renamed | **no event**: only the folder's link [V] [O] |

[V] [`js/internal/nodes/events.ts:31-47`]
[`sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:11`]
[`osirison-sync-engine/src/events.rs:457-539`]. [O] On a real account, every change gave exactly
one event of the type above, none for the parents or for the children of a renamed folder.

### Subtrees

One event describes the fate of a whole subtree. Three rules follow [O]
[`osirison-sync-engine/src/reconstruct.rs:227-233`]:

1. **Removal** (trash, deletion, leaving the scope): cascade to the descendants known locally, or
   the folder just removed would be recreated. The SDK cascades in its cache the same way [V]
   [`js/internal/nodes/cache.ts:121-148`].
2. **Appearance** (a folder moved in or restored): enumerate its whole subtree, which no event
   describes.
3. **Update of a known folder**: the server may send only the folder's event when children are added
   or removed; the web client's search index therefore re-enumerates a folder on each update [V]
   [`WebClients/…/indexPopulators/NodeTreeIndexPopulator.ts:428-434`].
   Which operations do this is not specified [S].

### Echo of one's own writes

No event field identifies the author, session or client; `ClientUID` exists only on drafts [V]
[`driveTypes.ts:4271-4345`]. A client recognizes its own
writes by comparing the re-read state with what it wrote. The API returns a created node's ID with
the response (`Folder.ID`, `File.ID` and `File.RevisionID` at draft creation), before its event can
exist [V]. Server-side guards against acting on a stale state: `OriginalHash` on rename and move
(2000) and `CurrentRevisionID` on a new revision.

## Guarantees

| Property | Finding |
|---|---|
| Order | Every client applies events in array order, page after page; no Proton text guarantees chronological order [V]. [O] A folder came before its files. |
| At least once | Replaying from an old cursor gives the same events: processing must be idempotent [V]. |
| Coalescing | Unknown; two successive changes of a node are indistinguishable anyway [S]. |
| `More` | Ask again at once with the new `EventID` while `More` is true [V]. |
| Page `EventID` | [O] Equal to the last event's `EventID`; a page asked from it is empty. Each event's `EventID` is a valid cursor: "Consumers should persist it as the next cursor after applying the event" [V] [`cs/Events/DriveEvent.cs:9-12`]. |
| Empty advance | `Events` may be empty while `EventID` moved (events invisible to the user). The SDK emits `FastForward` so that the client stores the new ID: an old ID could be collected on the server [V] [`js/internal/events/volumeEventManager.ts:62-70`]. |
| `Refresh` | The cursor no longer exists; `EventID` is then the latest. Every official client marks its whole state for re-checking; none discards it [V] [`cs/Events/EventsContinuityLostEvent.cs:3-7`]. |
| Retention | Unknown: no constant, no documentation. |
| Scope | The **whole volume**: "My files", device roots (links without a parent), the trash. Photos are another volume [V]. [O] Any change elsewhere in the volume arrives in the stream. |
| Latency | [O] Events were in the stream 0.9 to 4.8 s after the write, and an immediate re-read by ID already returned the new state. [O] Another client saw the cursor advance about 9 s after a creation. |

### Bootstrap

Read `events/latest` **before** enumerating the tree, never after: a change made during the
enumeration is then either seen by it or given again by the stream. Reading the cursor after the
walk claims that the changes made during the walk were applied [O]
[`osirison-sync-engine/…/adr/0004-warm-start-reconcile.md:132-138`]. Without a cursor, the SDK's
`iterateEvents` reads `latest` and returns only a `FastForward` carrying it [V]
[`js/internal/events/index.ts:139-147`].

### Cadence

Proton asks for at most one poll every 30 s [R] (thread 53609). The SDK polls the own volume every
30 s, third-party volumes every 10 min (30 s for the one in the foreground), with up to 1 s of jitter,
re-arming the timer only once processing is done [V]
[`js/internal/events/eventScheduler.ts:1-3`] [`js/internal/events/eventScheduler.ts:90-118`]; after failures, the
deprecated subscription API multiplies the interval by 1, 1, 2, 3, 5, 8, 13 [V]
[`js/internal/events/eventManager.ts:4`] [`js/internal/events/eventManager.ts:126-133`]. The Windows client polls every
90 s ± 20 % (10 min for other volumes) with a 20 s floor [V]
[`windows-drive/…/Proton.Drive.App/ProtonDrive.config.json:24-26`]. "Only one instance of the SDK
should subscribe to updates" concerns the SDK's shared cache, not the server [V]
[`js/protonDriveClient.ts:407`].

## Pitfalls of the service

Seen by a third-party client on a real account [O]
([`osirison-sync-engine/…/adr/0006-shared-volume-event-scope.md`]), and still true for any client:

| # | Pitfall |
|---|---|
| I1 | The stream is per volume: most events concern other folders. Filter by ancestry after re-reading. |
| I2 | Events carry no name and no path: keep `LinkID → place` locally, even after a node is gone. |
| I3 | Trash is an update with a flag: test the re-read `State`, not the type. |
| I4 | One event per link, none for descendants ([subtrees](#subtrees)). |
| I5 | The stream goes down: timeouts, 429, 5xx, sometimes for tens of minutes. No answer says nothing about the tree. |
| I6 | Reads may lag writes: the web client waits 500 ms after its own actions because a just-committed file may still read as a draft on replicas [V] [`WebClients/…/internal/BusDriver.ts:122-135`]. A single read contradicting an event proves nothing. |
| I7 | The re-read state is "now", the event "before": apply states, not operations. |
| I8 | Retention is unknown: handle `Refresh`, persist empty advances. |
| I9 | Some events have no `ParentLinkID` (roots; maybe others): never trust the hint. |
| I10 | Restore from the trash: type 3 [O]; the case of a vanished original parent is not observed. |
| I11 | The synced root itself receives an event if it is renamed, moved or trashed; changes to its children send it none. |
| I12 | Order is assumed, never guaranteed. |

An unknown event type must not break a page, but an event of a known type without a `LinkID` must
not be skipped silently either: the cursor would move past a real change.

## Core events

`GET core/v5/events/{id}` (`EventInfo`) [V]
[`coreTypes.ts:11183-11474`]: `EventID`, `Refresh` (a mask: 0
nothing, 1 mail, 2 contacts, 255 everything), `More` (0/1), and collections including `User`,
`UserSettings`, `Addresses[]` (`ID`, `Action` 0 deleted, 1 created, 2 updated, 3 flags),
`Organization`, `Subscription`, `UsedSpace`, `ProductUsedSpace`, `DriveShareRefresh {Action}`.
Address changes matter to Drive: address keys decrypt share keys and verify signatures. A password
change re-encrypts the keys and would show in `User` or `Addresses` [S]; a revoked session has no
event. v6 (`core/v6/events/…`) carries only `{ID, Action}` lists per collection [V]
[`coreTypes.ts:7777-7837`].

## Captured page

A real page [O] [`osirison-sync-engine/…/fixtures/volume-events-folder-with-files.json`]: a
folder created from a phone, then three files. The folder comes first, each file names it as parent,
the page `EventID` is the last event's, and the IDs are not ordered.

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
  "More": false, "Refresh": false, "DisableSdkQuotaChecks": false, "Code": 1000
}
```

A `Refresh` page has empty `Events`, `Refresh: true` and the latest `EventID`.

<!-- links -->
[`WebClients/…/indexPopulators/NodeTreeIndexPopulator.ts:428-434`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/applications/drive/src/app/modules/search/internal/worker/indexer/indexPopulators/NodeTreeIndexPopulator.ts#L428-L434
[`WebClients/…/internal/BusDriver.ts:122-135`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/drive/modules/busDriver/internal/BusDriver.ts#L122-L135
[`coreTypes.ts:11183-11474`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/coreTypes.ts#L11183-L11474
[`coreTypes.ts:7777-7837`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/coreTypes.ts#L7777-L7837
[`cs/Events/DriveEvent.cs:9-12`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Events/DriveEvent.cs#L9-L12
[`cs/Events/EventsContinuityLostEvent.cs:3-7`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Events/EventsContinuityLostEvent.cs#L3-L7
[`cs/Events/NodeDeletedEvent.cs:5-12`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Events/NodeDeletedEvent.cs#L5-L12
[`driveTypes.ts:392-494`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L392-L494
[`driveTypes.ts:3968-3972`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3968-L3972
[`driveTypes.ts:4271-4334`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4271-L4334
[`driveTypes.ts:4271-4345`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4271-L4345
[`driveTypes.ts:4335-4366`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4335-L4366
[`driveTypes.ts:8363-8457`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L8363-L8457
[`js/internal/events/apiService.ts:20-25`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/apiService.ts#L20-L25
[`js/internal/events/apiService.ts:38-108`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/apiService.ts#L38-L108
[`js/internal/events/eventManager.ts:126-133`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/eventManager.ts#L126-L133
[`js/internal/events/eventManager.ts:4`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/eventManager.ts#L4
[`js/internal/events/eventScheduler.ts:1-3`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/eventScheduler.ts#L1-L3
[`js/internal/events/eventScheduler.ts:90-118`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/eventScheduler.ts#L90-L118
[`js/internal/events/index.ts:139-147`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/index.ts#L139-L147
[`js/internal/events/interface.ts:139-143`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/interface.ts#L139-L143
[`js/internal/events/volumeEventManager.ts:62-70`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/volumeEventManager.ts#L62-L70
[`js/internal/events/volumeEventManager.ts:74-98`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/events/volumeEventManager.ts#L74-L98
[`js/internal/nodes/cache.ts:121-148`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cache.ts#L121-L148
[`js/internal/nodes/events.ts:31-47`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/events.ts#L31-L47
[`js/protonDriveClient.ts:407`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/protonDriveClient.ts#L407
[`osirison-sync-engine/src/events.rs:457-539`]: https://github.com/osirison/proton-drive-sync-engine/blob/7f2c51e9473d9726315262917cf790b8fc27ca1c/src/events.rs#L457-L539
[`osirison-sync-engine/src/reconstruct.rs:227-233`]: https://github.com/osirison/proton-drive-sync-engine/blob/7f2c51e9473d9726315262917cf790b8fc27ca1c/src/reconstruct.rs#L227-L233
[`osirison-sync-engine/…/adr/0004-warm-start-reconcile.md:132-138`]: https://github.com/osirison/proton-drive-sync-engine/blob/7f2c51e9473d9726315262917cf790b8fc27ca1c/docs/adr/0004-warm-start-reconcile.md#L132-L138
[`osirison-sync-engine/…/adr/0006-shared-volume-event-scope.md`]: https://github.com/osirison/proton-drive-sync-engine/blob/7f2c51e9473d9726315262917cf790b8fc27ca1c/docs/adr/0006-shared-volume-event-scope.md
[`osirison-sync-engine/…/fixtures/volume-events-folder-with-files.json`]: https://github.com/osirison/proton-drive-sync-engine/blob/7f2c51e9473d9726315262917cf790b8fc27ca1c/tests/fixtures/volume-events-folder-with-files.json
[`sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:11`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt#L11
[`windows-drive/…/Events/VolumeEventClient.cs:87-108`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Volumes/Events/VolumeEventClient.cs#L87-L108
[`windows-drive/…/Proton.Drive.App/ProtonDrive.config.json:24-26`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/src/Proton.Drive.App/ProtonDrive.config.json#L24-L26
