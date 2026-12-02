# 07 — Sync engine of the official Proton Drive Windows client

| | |
|---|---|
| **Subject** | Design of the two-way sync engine of the official Windows client (three-state reconciliation, conflicts, deletions, recovery), to inspire a simpler Rust engine (one root folder, no on-demand files). |
| **Date** | 2026-11-27 |
| **Commit studied** | `refs/windows-drive` 123f65d8 of 2026-10-29. Full hash read in `refs/windows-drive/.git/packed-refs`: `123f65d8aa2338ee2649e4e3d21b8beb8429eb2a` (`origin/main`, shallow clone). The date is the one supplied with the request; I could not re-check it (`git log` unavailable in my session). |
| **License** | GPL-3.0 (`refs/windows-drive/LICENSE.md`, `README.md:7`), part of it under MIT (`README.md:9`). **This note retains only ideas, structures and algorithms, reworded.** No block of code is copied; only names of types, methods, tables and a few constants are cited so the code can be found again. Do not copy-paste anything from that repository into the Rust project. |
| **Method** | Static reading only, nothing was run. The content of `refs/` was treated as untrusted data. |

## Reading conventions

- Abbreviated paths, all under `refs/windows-drive/sync/cs/src/`:
  `Engine/` = `Proton.Drive.Sdk.Sync.Engine/`, `Adapter/` = `Proton.Drive.Sdk.Sync.Adapter/`, `Shared/` = `Proton.Drive.Sdk.Sync.Shared/`, `Agent/` = `Proton.Drive.Sdk.Sync.Agent/`, `DataAccess/` = `Proton.Drive.Sdk.Sync.DataAccess/`, `Windows/` = `Proton.Drive.Sdk.Sync.Windows/`, `Client/` = `Proton.Drive.Sdk.Sync.Client/`, `DriveShared/` = `Proton.Drive.Shared/`. The configuration is in `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json` (abbreviated `config.json`).
- A statement followed by a `file:lines` reference is **verified in the code** (read at those lines).
- **[Deduced]**: a consequence I draw from several readings, not observed at runtime.
- **[Assumed]**: a hypothesis with no evidence in the repository.
- **[Analysis]**: my own transposition to Linux/Rust, absent from the code studied.

## 0. The essentials

1. A sync cycle chains four steps: **detection** (in the adapters) → **consolidation** → **reconciliation** → **propagation** (`Agent/SyncAgent.cs:361-381`, `Engine/SyncEngine.cs:233-248`).
2. The engine is **pure**: generic over the identifier type, it only handles nodes `(id, parent id, name, type, content version)` and depends only on the abstractions project (`Engine/Proton.Drive.Sdk.Sync.Engine.csproj:6-8`). No path, no NTFS identifier, no Proton identifier, no I/O.
3. The model is **state-based, not journal-based**: for each replica, an "update tree" describes the net difference from the last synced state, as per-node flags (`Created`, `Edited`, `Renamed`, `Moved`, `Deleted`).
4. The **plan** (propagation tree) is disposable: it is emptied and recomputed at every cycle (`Engine/Reconciliation/ReconciliationPipeline.cs:73`).
5. Conflicts: 11 real conflicts and 4 pseudo-conflicts recognized (`Engine/Shared/ConflictType.cs:3-22`). General rule: **the remote replica wins, the loser is kept** (renamed copy or restoration); no resolution destroys data.
6. Deletions: **trash on both sides**; a local disappearance is only a "lost" node until all doubtful branches have been re-enumerated.
7. Execution: **optimistic locking** on every operation (identity + expected metadata), download to a temporary file then rename, retries with exponential backoff per node.
8. Crash recovery: persistent queues between components with acknowledgment after commit, idempotent re-execution, full local rescan at every startup.
9. Neither a design document nor tests in the public repository (only `README.md`, `LICENSE.md`, `LICENSE-MIT.md` exist; the solution `refs/windows-drive/ProtonDrive.slnx:11-26` references no test project).

---

## 1. Overall architecture

### 1.1 Project map

| Project | Role |
|---|---|
| `Proton.Drive.Sdk.Sync.Engine` | Engine: consolidation, reconciliation, conflict resolution, propagation. Depends only on `Sync.Shared`. |
| `Proton.Drive.Sdk.Sync.Shared` | Generic trees, operations, contracts (`ISyncAdapter`, `IFileSystemClient`, `IEventLogClient`), transactional schedulers, change queues. |
| `Proton.Drive.Sdk.Sync.Adapter` | `GenericAdapter<TId, TAltId>`: mirror of a replica, change detection, execution of operations. **The same code serves both local and remote.** |
| `Proton.Drive.Sdk.Sync.DataAccess` | SQLite persistence (Microsoft.Data.Sqlite + Dapper, `DataAccess/Database.cs:2-3`), schemas, tree repositories. |
| `Proton.Drive.Sdk.Sync.Windows` | Local NTFS file system, watching, trash, Cloud Files placeholders. |
| `Proton.Drive.Sdk.Sync.Client` | Remote access: legacy API client + official SDK (`Client/HybridRemoteFileSystemClient.cs:39-124`), remote events. |
| `Proton.Drive.Sdk.Sync.Agent` | Orchestration: `SyncAgent` (loop), `SyncService` (lifecycle, pause, offline), local folder ↔ remote folder correspondences ("mappings"), decorators. |
| `Proton.Drive.Shared` | Utilities (schedulers, rate limiter, configuration). |

The layout under `sync/cs/` with `Proton.Drive.Sdk.Sync.*` namespaces and a separate Windows project suggests an engine designed to be reused outside the Windows application. **[Assumed]** as to the intent; the split itself is verified.

### 1.2 Components and the engine / adapter boundary

Three components, each owning its own SQLite database (`Agent/SyncAgentFactory.cs:119-121`):

- **Remote adapter** (`GenericAdapter<long, string>`, `RemoteAdapter.sqlite`);
- **Local adapter** (`GenericAdapter<long, long>`, `LocalAdapter.sqlite`);
- **Engine** (`SyncEngine<long>`, `SyncEngine.sqlite`).

The contract between engine and adapter comes down to three points (`Shared/Adapters/ISyncAdapter.cs:6-34`):

1. a stream of **detected updates** (`DetectedUpdates`), with acknowledgment;
2. `ExecuteOperation(operation)` → a **typed result code** (`Shared/Adapters/ExecutionResultCode.cs:3-57`) and, in case of a name collision, the identifier of the offending node (`Shared/Adapters/ExecutionResult.cs:11-17`);
3. opening a file revision `(id, content version)` for reading.

The engine never touches the content: it wires the two adapters to each other at initialization (`Engine/SyncEngine.cs:209-217`), and it is the destination adapter that requests the source revision from the opposite adapter (`Adapter/OperationExecution/NotifyingExecutionStep.cs:134-143`).

Under each adapter, two platform-specific ports: `IFileSystemClient<TAltId>` (read, enumerate, create, move, delete; `Shared/FileSystem/IFileSystemClient.cs`) and `IEventLogClient<TAltId>` (event stream). Around these ports, the agent stacks decorators: disk space, conflict backup, deletion fallback, transfer abort, logging (`Agent/FileSystem/Local/LocalDecoratedFileSystemClientFactory.cs:249-316`).

### 1.3 End-to-end flow

```
 Local FS ──events──▶ Local adapter ──DetectedUpdates queue──┐
                      (AdapterTree, DirtyTree)                │
                                                              ▼
                                                ┌──────── Engine ────────┐
                                                │ 1. Consolidation       │──▶ LocalUpdateTree / RemoteUpdateTree
 API ─────events──▶ Remote adapter ──queue─────▶ 2. Reconciliation      │──▶ PropagationTree (plan)
                      (AdapterTree, DirtyTree)   │ 3. Propagation         │──▶ SyncedTree updated
                                                └───────────┬────────────┘
                                                            │ ExecuteOperation(...)
                         adapter of the replica to modify ◀─┘  (which reads the content from the opposite adapter)
```

Example that can be checked step by step in the code: a synced file `F` is renamed to `G` locally and receives a new revision remotely.

1. The local adapter emits a `Move`; the remote one emits an `Edit` with a new content version.
2. Consolidation: `LocalUpdateTree` carries the node with `Renamed`, `RemoteUpdateTree` with `Edited`.
3. Reconciliation: no conflict. The propagation node takes the name `G` and the new version, with "to do remotely = `Renamed`" and "to do locally = `Edited`".
4. Propagation: immediate remote rename, then a scheduled download. After each success, `SyncedTree` is adjusted and the update trees pruned.

### 1.4 Queues, tasks, serialization

- **Timer**: `SyncAgent` wakes up every 2 s. It starts a cycle if new updates have been stable for 5 s, or to retry after 60 s the updates left pending and the nodes left doubtful (`Agent/SyncAgent.cs:23-25`, `476-531`). One cycle at a time, cancellable (`SingleAction`, `Agent/SyncAgent.cs:83`).
- **A cycle** = remote detection, then local, then engine; it loops again after 5 s as long as the adapters have produced new updates (`Agent/SyncAgent.cs:361-381`, `412-428`, `450-462`).
- **Engine**: all tree reads and writes go through a serial scheduler wrapped in a transaction: one scheduled function = one SQLite transaction (`Shared/TransactedScheduler.cs:77-112`, `Agent/SyncAgentFactory.cs:206`).
- **Adapter**: two serial schedulers (`Adapter/GenericAdapter.cs:102-108`). One protects the tree and the database, with grouped transactions committed at most every 5 s unless a commit is forced (`Shared/IntermittentTransactedScheduler.cs:9`, `29-71`). The other serializes detection and simple operations.
- **File transfers**: outside the serialization, so they run in parallel with detection and with each other (`Adapter/OperationExecution/OperationExecutionPipeline.cs:67-80`); at most 4 at a time (`config.json:60`, `Engine/Propagation/FileTransferPipeline.cs:155-168`).
- **Events**: pushed by the system (local) or by periodic polling (remote), put in a timestamped queue and processed by a single task that coalesces triggers (`Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:109-120`, `DriveShared/Threading/CoalescingAction.cs`).

In short: three single-threaded "actors", each with its own database, linked by persistent queues and asynchronous calls; only content I/O is concurrent.

---

## 2. Data model

### 2.1 Three levels of identity

| Level | Name in the code | Content |
|---|---|---|
| External identity | `AltId` of an adapter node, type `LooseCompoundAltIdentity<T>` (`Shared/Trees/LooseCompoundAltIdentity.cs:3-33`) | Local: (internal volume, 64-bit **NTFS file ID**). Remote: (internal volume, **Proton link ID**, string). |
| Internal identifier | `Id` (`long`) | Assigned by a single source shared between the two adapters and the engine (`Agent/SyncAgentFactory.cs:113`, `143`, `189`, `219`), re-seeded at startup from the persisted maximum (`Engine/SyncEngine.cs:199-204`, `Adapter/GenericAdapter.cs:461-462`). |
| Correspondence | `SyncedTree` node | `Id` = ID of the node on the local adapter side, `AltId` = ID on the remote adapter side (`Engine/Shared/Trees/Synced/SyncedTreeExtensions.cs:15-25`). |

**[Inferred]** A node created by propagation gets **the same internal ID** on both sides: the `Create` operation carries the ID of the source node, and the destination adapter reuses it for its own node (`Engine/Reconciliation/PreparationPipeline.cs:99-104`, `Engine/Reconciliation/ModelMergePipeline.cs:31-35`, `Adapter/OperationExecution/SuccessStep.cs:93-106`). Only nodes created independently on both sides and then paired (roots, folders with the same name) have two distinct IDs.

**Tracking local identity.** System events carry the ID of the file and that of its parent (`Windows/FileSystem/Client/EventLogClient.cs:129-130`, `Windows/FileSystem/Watcher/FileSystemExtendedWatcher.Win32.cs:406-407`), and so does enumeration (`Windows/FileSystem/Client/ClassicFileSystemClient.cs:575-584`). The adapter finds a node **by ID, never by path** (`Adapter/Shared/SuccessStep.cs:186-189`). Files are opened by path, and then the ID is compared with the expected one (`Windows/FileSystem/Client/ClassicFileSystemClient.cs:442-461`).

Two precautions around identity:

- **ID reuse**: if an object reappears with the same ID but a different type, the old node is marked deleted and detached from that ID (`Adapter/Shared/SuccessStep.cs:356-377`).
- **Save by replacement** (an editor writes a new file and then puts it in place of the old one, hence a new ID): if an unknown file appears under a name already held, in the same folder, by exactly one file node marked doubtful, lost or deleted, it is treated as an **edit of that node** and not as a deletion + creation (`Adapter/Shared/FileEditDetectionStep.cs:11-52`).

**[Analysis]** On Linux, the equivalent is (device, inode). Inode numbers are recycled faster than NTFS IDs: plan for a discriminator (inode generation or a `name_to_handle_at` handle), or failing that the same type and metadata checks. The save-by-replacement heuristic is essential on Linux, where writing a temporary file followed by a `rename` is the norm.

### 2.2 The persisted trees

They all share a common base: ID, parent, name, type (file or folder), content version (`Shared/Trees/FileSystem/FileSystemNodeModel.cs:3-33`). Nodes are loaded on demand from SQLite and cached in memory, and each modification is written immediately in the current transaction (`Shared/Trees/FileSystem/FileSystemTree.cs:94-135`, `267-287`, `332-350`).

**In the engine** (`DataAccess/Databases/SyncEngineDatabase.cs:59-123`):

| Tree / table | Own content | Role |
|---|---|---|
| `SyncedTree` | unique `AltId` | Last known common state, and the local ↔ remote correspondence table. |
| `LocalUpdateTree`, `RemoteUpdateTree` | `Status` (`UpdateStatus` flags) | Net difference of a replica relative to `SyncedTree`. Contains only the diverging nodes and their ancestors (copied with `Unchanged`). |
| `PropagationTree` | `AltId`, `RemoteStatus`, `LocalStatus`, `Backup` | The plan: what remains to be applied on each side. Recomputed on every cycle. |
| `LocalSyncedUpdates` | operation queue | Informs the local adapter of the nodes that have become synced again (used for placeholders, see §10.2). |
| `Properties` | key/value | Cursors: last update ID consumed per replica, etc. (`Engine/SyncEngine.cs:101-107`). |

Mind the direction of the two statuses in the plan: `RemoteStatus` = what must be **applied to the remote** (hence derived from local changes), `LocalStatus` = what must be **applied to the local side** (`Engine/Reconciliation/ModelMergePipeline.cs:31-35`, `Engine/Propagation/NodePropagationPipeline.cs:515-516`).

**In each adapter** (`DataAccess/Databases/AdapterDatabase.cs:59-109`, `LocalAdapterDatabase.cs:24-58`, `RemoteAdapterDatabase.cs:24-58`):

| Tree / table | Own content | Role |
|---|---|---|
| `AdapterTree` | `VolumeId` + `AltId` (unique index), `RevisionId`, `LastWriteTime`, `Size`, `Status` (`AdapterNodeStatus` flags) | Complete mirror of the replica as the adapter knows it (`Adapter/Trees/Adapter/AdapterTreeNodeModel.cs:5-26`). |
| `DirtyTree` | `Status` | Projection of `AdapterTree` limited to doubtful nodes and their ancestors, so they can be traversed quickly (`Adapter/UpdateDetection/DirtyNodes.cs:8-17`). |
| `DetectedUpdates` | operation queue | Persistent outbox to the engine. |
| `StateMaintenanceTree` (local only), `NodeLinks` | — | Placeholders and copies between roots (see §10.2). |
| `Properties` | key/value | Including the anchor of remote events. |

The sync roots are the top-level nodes, named after the mapping ID (`Adapter/UpdateDetection/StateBased/Enumeration/RootEnumerationSuccessStep.cs:43-50`, `Adapter/Trees/Adapter/AdapterTreeNodeExtensions.cs:75-81`).

### 2.3 State flags

**`UpdateStatus`** (engine, `Engine/Shared/UpdateStatus.cs:3-17`): `Created`, `Edited`, `Renamed`, `Moved`, `Deleted`, plus `Restore`. A small algebra combines them (`Engine/Shared/UpdateStatusExtensions.cs:20-72`): creation followed by deletion = nothing; a deletion overrides the rest; impossible combinations throw an exception.

**`AdapterNodeStatus`** (adapter, `Adapter/Trees/Adapter/AdapterNodeStatus.cs:6-117`):

| Flag | Meaning |
|---|---|
| `DirtyPlaceholder` | An unknown object exists at this location; type and attributes are to be discovered. Never passed to the engine. |
| `DirtyAttributes` | Attributes to re-read. |
| `DirtyParent` | "Lost": the object has left its parent, destination unknown (moved or deleted). |
| `DirtyDeleted` | Deleted, but kept as long as the branch is doubtful. |
| `DirtyChildren` | The folder may have new children: one-level enumeration. |
| `DirtyDescendants` | The whole branch is doubtful: deep enumeration. |
| `DirtyCopiedFrom`, `DirtyCopiedTo`, `Synced`, `StateUpdatePending`, `HydrationPending` | Copies between roots and placeholders (§10.2). |

A node carrying a doubtful flag, or located in a doubtful branch, **cannot be the target of an engine operation**.

### 2.4 Content version

An abstract integer, assigned by the adapter when it detects a content change (`Adapter/UpdateDetection/NodeUpdateDetection.cs:129-140`).

- Change criterion (`NodeUpdateDetection.cs:142-164`): if the revision ID is known on both sides of the comparison, it is authoritative (remote case); otherwise a different last-write time or size counts as a change (local case).
- Local versions are odd, remote ones are even: no collision is possible (`Agent/SyncAgentFactory.cs:145`, `191`, `Shared/OddIdentitySource.cs`, `Shared/EvenIdentitySource.cs`).
- During a transfer, the destination node **receives the version of the source** (`Adapter/OperationExecution/SuccessStep.cs:93-106`).
- For the engine, "edited" = a version different from the one in `SyncedTree`, and "same content" = same version (`Engine/Consolidation/ConsolidatedUpdateStatus.cs:75-88`, `Shared/Trees/FileSystem/FileContentEqualityComparer.cs:23-24`).

No content fingerprint is used to detect or compare changes: SHA-1 is only used to verify transfers (§7.4).

### 2.5 SQLite and transactions

- One connection per database, foreign keys enabled, no pool (`DataAccess/DatabaseConfig.cs:7-19`). No journal-mode or synchronous `PRAGMA` anywhere in the repository (search returned nothing): library defaults.
- The trees are adjacency tables; the root is its own parent (`DataAccess/Repositories/TreeNodeRepository.cs:27-35`, `49-52`). SQLite constraints serve as guards: a nonexistent parent, a duplicate ID or a duplicate `AltId` become tree errors (`TreeNodeRepository.cs:88-102`).
- **Poisoned transaction**: any unexpected exception causes a rollback and marks the database "faulty"; every subsequent transaction fails (`DataAccess/DatabaseTransaction.cs:49-54`, `DataAccess/Database.cs:38-46`). The agent fails and stops (`Agent/SyncAgent.cs:328-335`, `585-589`). **[Inferred]** Reason: after a rollback, the in-memory tree caches no longer match the database; everything has to be reloaded.
- A cancellation, on the other hand, **commits** the transaction (`Shared/TransactedScheduler.cs:89-95`): the work done so far is kept.

### 2.6 Persistent queues between components

Mechanism common to both directions (`Shared/Trees/Changes/DetectedTreeChanges.cs`,
`ReceivedTreeChanges.cs`):

1. The producer writes the item to its table **in the same transaction** as the tree change that
   caused it, with an increasing identifier (`DetectedTreeChanges.cs:46-52`).
2. The item is handed to the consumer **only after the commit** (`DetectedTreeChanges.cs:79-85`).
3. The consumer records "last consumed identifier" in **its own** transaction
   (`ReceivedTreeChanges.cs:78-87`), then acknowledges only after its own commit
   (`ReceivedTreeChanges.cs:116-133`).
4. The producer purges the acknowledged items at the start of its next transaction
   (`DetectedTreeChanges.cs:63-77`).
5. On restart, the producer resends everything that remains (`DetectedTreeChanges.cs:34-44`) and the
   consumer ignores anything less than or equal to its cursor (`ReceivedTreeChanges.cs:94-110`).

Result: "at least once" delivery + deduplication = exactly once, between two separate databases,
without a two-phase commit.

---

## 3. Change detection

### 3.1 Principle

Two complementary mechanisms feed the same mirror (`Adapter/UpdateDetection/UpdateDetection.cs:39-66`):

- **journal-based**: events update the mirror when they are sufficient, otherwise they set dirty
  flags;
- **state-based**: enumerating the dirty nodes re-reads the truth and clears the flags.

Events are therefore **hints**, and enumeration is the **truth**. Every modification of the mirror is
compared with the previous state and converted into `Create`, `Edit`, `Move`, `Delete` operations
added to the queue toward the engine (`Adapter/UpdateDetection/NodeUpdateDetection.cs:179-228`,
`Shared/Trees/FileSystem/EqualizeOperationsFactory.cs:18-87`).

Not sent to the engine (`NodeUpdateDetection.cs:272-296`): plain metadata updates, folder "edits",
dirty placeholders. A dirty placeholder that becomes a real node is sent as `Create`
(`NodeUpdateDetection.cs:230-246`).

### 3.2 Local events

- Recursive watching of the root with `ReadDirectoryChangesExW` with extended information
  (`Windows/FileSystem/Watcher/FileSystemExtendedWatcher.Win32.cs:173`), 64 KiB buffer
  (`Windows/FileSystem/Client/EventLogClient.cs:45-60`).
- Type mapping (`EventLogClient.cs:138-148`): creation → `CreatedOrMovedTo`; modification →
  `Changed`; in-place rename → `Moved`; deletion → `DeletedOrMovedFrom`. A move between folders
  arrives as a deletion followed by a creation (`EventLogClient.cs:83-84`): Windows does not
  distinguish "deleted" from "gone elsewhere".
- **No persistent journal**: on every activation, and on every error or buffer overflow, the client
  emits a `Skipped` entry (`EventLogClient.cs:31`, `99-106`). The adapter then marks all the
  affected roots `DirtyDescendants`
  (`Adapter/UpdateDetection/LogBased/IdentityBasedEventLogProcessingStep.cs:186-208`).
  **Consequence: the whole local tree is re-enumerated at every startup.**

**[Analyse]** Linux equivalent: inotify's `IN_Q_OVERFLOW` plays the role of `Skipped`. inotify does
not provide the inode in the event: a `stat` is needed after each event, which the Windows code
avoids.

### 3.3 Remote events

- Polling per volume every 90 s ± 20%, with a floor of 20 s between two polls (`config.json:24-26`,
  `Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:250-262`,
  `Client/RemoteEventLogClient.cs:145-149`). Each cycle also triggers a poll
  (`Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:100-107`).
- Mapping (`RemoteEventLogClient.cs:104-131`, `231-240`): `Create` → `CreatedOrMovedTo`; `Update` →
  `Changed`; `UpdateMetadata` → `ChangedOrMoved`; `Delete` → `Deleted`. A link whose state is no
  longer active (moved to the trash) is translated to `Deleted` (`RemoteEventLogClient.cs:107`).
- **The stream anchor is recorded only once the batch has been processed**, by a callback executed
  in the adapter's transaction (`RemoteEventLogClient.cs:311-321`, `LogBasedUpdateDetection.cs:228`):
  cursor and mirror advance atomically.
- Unknown or lost anchor, or server requesting a refresh: new anchor + `Skipped` entry, hence a full
  re-enumeration of the remote (`Client/Volumes/Events/VolumeEventClient.cs:34-71`,
  `RemoteEventLogClient.cs:196-203`).
- Failure to decrypt an event: `Error` entry, batch abandoned, anchor unchanged
  (`RemoteEventLogClient.cs:274-287`).

### 3.4 Normalization by identity

A single processing path for both streams (`IdentityBasedEventLogProcessingStep.cs:57-138`), always
by identifier:

- **Change or arrival** (`210-249`): the node is looked up by identifier, and so is the parent.
  Found → comparison with the mirror (resulting in `Edit`, `Move` or nothing). Unknown → creation;
  if it is a folder, it is marked `DirtyDescendants` because it may arrive already filled
  (`Adapter/Shared/SuccessStep.cs:120-130`).
- **Certain deletion** (`Deleted`): node marked `DirtyDeleted`. **Ambiguous departure**
  (`DeletedOrMovedFrom`): node marked `DirtyParent` (`153-184`). In both cases, nothing is yet
  announced to the engine.
- **Unexpected move**: different parent without a prior "departure", a sign of out-of-order events:
  the node is marked dirty and a dirty placeholder is placed at the destination, to be enumerated
  (`Adapter/Shared/SuccessStep.cs:90-108`).
- **Cyclic move** detected at this level: all the nodes on the path are marked dirty
  (`SuccessStep.cs:132-153`).
- Events targeting a sync root are ignored (`IdentityBasedEventLogProcessingStep.cs:82-87`).

### 3.5 Enumeration of dirty nodes

`StateBasedUpdateDetection` traverses `DirtyTree` depth-first
(`Adapter/UpdateDetection/StateBased/StateBasedUpdateDetection.cs:66-104`,
`DirtyNodesTraversal.cs:30-47`). For each dirty node:

1. **Re-read of the node**: its information is requested again (path + expected identifier), the
   mirror is updated, the node's flags are cleared (`Enumeration/NodeEnumeration.cs:36-64`,
   `NodeEnumerationSuccessStep.cs`).
2. **Enumeration of the children** if `DirtyChildren` (`Enumeration/ChildrenEnumeration.cs:42-79`):
   - before: all known children receive `DirtyAttributes`
     (`ChildrenEnumerationPreparationStep.cs:17-46`);
   - during: each listed child is matched by identifier and updated, or created
     (`ChildrenEnumerationSuccessStep.cs:30-94`);
   - after: known children that were **not listed** and not refreshed in the meantime by an event
     receive `DirtyParent`: lost, not deleted (`ChildrenEnumerationCompletionStep.cs:17-67`).

Robustness:

- If the tree changed during an enumeration (node deleted, branch became unstable), the result is
  abandoned (`EscapeException`, `ChildrenEnumeration.cs:113-143`,
  `DirtyNodeUpdateDetection.cs:50-54`).
- **An enumeration error never leads to a deletion being inferred.** It sets a dirty flag higher up
  (parent or grandparent) depending on the error code, to widen the re-read on the next pass
  (`Enumeration/EnumerationFailureStep.cs:72-157`).

### 3.6 Deletion detection

`DeletionDetection` (`Adapter/UpdateDetection/StateBased/DeletionDetection.cs:62-79`): per volume,
**if any branch remains to be enumerated, no deletion is declared**. Otherwise, all lost or deleted
nodes are removed from the mirror from the leaves to the root, which finally emits the `Delete`
operations to the engine (`101-122`, `DirtyNodesTraversal.cs:59-70`).

Two additions:

- **Two-pass detection** (can be disabled by a remote flag): journal → state without deletions →
  journal → state with deletions. Purpose explained in a comment: a node moved to a folder already
  traversed during the enumeration must not be mistaken for a deletion
  (`Adapter/UpdateDetection/UpdateDetection.cs:51-65`). A comment points out a known limitation on
  the remote side, due to the polling floor (`UpdateDetection.cs:62`).
- **Grouping of mass deletions** (local only, `Adapter/GenericAdapter.cs:341-354`): if a pass detects
  at least 20 deletions, detection loops again while waiting 5 s, as long as each pass finds at
  least 1000 more (`BulkDeletionDetector.cs:7-30`,
  `BulkDeletionDetectingUpdateDetectorDecorator.cs:23-56`). It is a grouping, not a confirmation
  request.

### 3.7 Files being written

Five mechanisms add up:

1. **Global stability delay**: a cycle starts only 5 s after new updates appear
   (`Agent/SyncAgent.cs:517-518`).
2. **Minimum age**: a local file whose last write was less than 4 s ago is not read; the operation is
   postponed (`Adapter/FileRevisionProvider.cs:181-186`, `config.json:39`,
   `Adapter/OperationExecution/FailureStep.cs:39-41`).
3. **Abort during upload**: an event on a file being read cancels the transfer; at the end of the
   read, size and date are checked again
   (`Agent/FileSystem/Local/FileTransferAbortingEventLogClientDecorator.cs:42-56`,
   `TransferAbortionCapableFileSystemClientDecorator.cs:160-174`,
   `Windows/FileSystem/Client/LocalFileRevision.cs:95-110`).
4. **Brake on repeated revisions**: per-file limiter for uploads of new revisions, from 5 s to 8 min,
   with decay (`Adapter/Shared/FileSystemAccessRateLimiter.cs:17-24`,
   `DriveShared/RateLimiterWithRecovery.cs`, `config.json:38`).
5. **Locked file**: opened with shared read, plus a trial read of one byte; a sharing violation
   yields "dirty node", retried later (`ClassicFileSystemClient.cs:121-125`,
   `LocalFileRevision.cs:39-45`, `FailureStep.cs:185-190`).

### 3.8 Exclusion filter

`ItemExclusionFilter` (`Adapter/UpdateDetection/ItemExclusionFilter.cs:8-23`, `45-89`) ignores:
reparse points that are not placeholders (so **symbolic links and junctions**), devices, the
temporary attribute, system files, hidden system folders, Office and LibreOffice temporary files
(prefixes `~$`, `.~`, `~…tmp`), partial download extensions (`.crdownload`, `.part`, `.partial`,
`.download`, `.tmp`, `.temp`, `.~tmp`), Google Drive temporary folders, and the application's
special folders at the root.

**Pitfall**: an ignored item is treated as nonexistent. A node that is **already known** and becomes
ignored (renamed to `.tmp`, for example) is marked deleted (`Adapter/Shared/SuccessStep.cs:303-349`,
`IdentityBasedEventLogProcessingStep.cs:226-231`): the deletion will therefore be propagated.

### 3.9 Initial enumeration

- On first connection, each root is created in the mirror with `DirtyDescendants`
  (`RootEnumerationSuccessStep.cs:43-50`): full enumeration of both sides. On the remote side, the
  children of a folder are listed in pages of 150 (`Client/RemoteFileSystemClient.cs:19`,
  `104-131`).
- Both adapters announce their root as a created folder, with the same name. The engine pairs them
  through the create/create pseudo-conflict (§5). **[Déduit]** This is the mechanism that links the
  roots, then the folders with the same name.
- **The client refuses to set up the main mapping if the local folder and the remote folder are both
  non-empty** (`Agent/Mapping/Setup/CloudFiles/CloudFilesMappingFoldersSetupStep.cs:146-170`). This
  check only runs on the first setup (`Agent/Mapping/Setup/MappingFoldersSetupDispatcher.cs:36-39`).
  The name of the remote method it calls is misleading: it returns true when the folder is empty
  (`Agent/Drive/Services/RemoteFolderService.cs:34-43`).
- **[Déduit]** The engine therefore never has to merge two populated trees. If it had to, two files
  with the same name created independently would have different content versions (odd/even): they
  would not be paired and one would be renamed to a conflicted copy, even with identical content.

---

## 4. Reconciliation

### 4.1 Consolidation: from the operation stream to the net difference

For each detected update, in order, remote then local (`Engine/Consolidation/ConsolidationPipeline.cs:52-64`,
`UpdateConsolidationPipeline.cs:50-80`):

1. **Consistency**: an operation targeting a node or a parent that is unknown to both `SyncedTree`
   and the update tree is ignored with a warning — typically an operation in a branch that has
   already been deleted (`StateConsistencyGuard.cs:30-61`).
2. **New status**, computed by comparison with `SyncedTree` (`ConsolidatedUpdateStatus.cs:38-106`):
   - `Create` → `Created`;
   - `Edit` → `Edited` if the version differs from the synced version, otherwise the flag is removed
     (a cancelled edit disappears);
   - `Move` → `Renamed` if the name differs, `Moved` if the parent differs, otherwise the flags are
     removed (a round trip disappears);
   - `Delete` → `Deleted`.
3. **Filter of operations with no effect** (`EffectiveOperationFilter.cs:15-46`).
4. **Deletion of a branch**, from the leaves to the root (`DeletionOperationsFactory.cs:41-82`): a
   `Created` node is simply removed; a `Moved` node is brought back to its original parent and then
   marked `Deleted`, or removed if that parent is itself deleted; the others become `Deleted`.
5. **Missing ancestors** are copied from `SyncedTree` with `Unchanged`
   (`MissingUpdateTreeAncestorsFactory.cs:34-94`), and `Unchanged` leaves are **pruned** going up
   (`Shared/Trees/LeavesRemovalOperationsFactory.cs:34-51`).

The whole batch, including the "last consumed identifier" cursor, is committed in a single
transaction (`ConsolidationPipeline.cs:46`, `60`).

### 4.2 Reconciliation: merging the two differences into a plan

`ReconciliationPipeline.Execute` (`Engine/Reconciliation/ReconciliationPipeline.cs:68-80`):

1. **Clear** `PropagationTree`.
2. **Copy** the remote updates into the plan, translated to local identifiers when the mapping
   exists (`109-139`, `371-386`).
3. **Merge the local updates one by one**: they are removed from `LocalUpdateTree` and kept in
   memory, in the order "everything except folder deletions, in preorder, then folder deletions"
   (`215-247`, `286-296`), then reinserted and merged (`303-324`). On cancellation, the ones that
   remain are put back into the tree, since the transaction will be committed (`141-158`,
   `329-362`).

The merge of a node always follows the same chain (`Engine/Reconciliation/UpdateMergePipeline.cs:116-138`):

| Step | Role | Reference |
|---|---|---|
| Preparation | Build the pair (remote view, local view). If one side has nothing: a copy of the synced state, marked `Deleted` if an ancestor is deleted on that side (indirect deletion). | `PreparationPipeline.cs:27-126` |
| Pseudo-conflicts | Recognize identical changes on both sides and absorb them. | `UpdateMergePipeline.cs:157-202` |
| Indirect conflicts | Destination parent deleted, creation under a deleted parent, cycle. | `ConflictDetectionPipeline.cs:36-60` |
| Move conflict | Renamed or moved differently on the two sides. | `62-88` |
| Edit conflict | Edited on both sides. | `90-105` |
| Model merge | A single plan node: attributes, name, parent taken from the side that changed. | `ModelMergePipeline.cs:27-80` |
| Deletion conflicts | Deleted on one side, modified on the other. | `ConflictDetectionPipeline.cs:107-136` |
| Name collision | Another node targets the same parent and the same name. | `138-176` |
| Status adjustment | Recomputes `Renamed`/`Moved` on each side relative to the final result; removes `Deleted` from a node whose ancestor is already deleted. | `StatusAdjustmentPipeline.cs:42-70` |
| Application | Writes the node into the plan with its ancestors, prunes. | `ApplyToPropagationTreePipeline.cs:42-128` |

**Folder deletion.** When a folder is deleted on one side, the merge is rerun for all its children
known to `SyncedTree` and for the children created on the other side (`UpdateMergePipeline.cs:271-324`,
`347-428`). This is what brings out the "something alive in a deleted folder" conflicts. A child
moved out of the branch on the same side survives, and its descendants are not revisited
(`361-381`).

**[Supposé]** The reason for removing and then reinserting the local updates is not documented.
Observable effect: each local update is merged against a plan containing all the remote updates and
the local ones already processed, in a deterministic order.

### 4.3 Propagation: order and dependencies

`TreePropagationPipeline.Execute` (`Engine/Propagation/TreePropagationPipeline.cs:115-134`):

- **First pass**: depth-first traversal, **parents before children**, of everything except folder
  deletions (`173-181`, `355-361`). Simple operations (folder creation, rename, move, file
  deletion) run immediately, in traversal order; transfers are queued and run in parallel
  (`149-156`, `317-326`).
- **Wait** for the transfers to finish.
- **Second pass**: folder deletions, **only if no unpropagated move remains** on this replica — a
  folder to delete may still contain a node to move (`186-201`, `376-409`).

For a node, the order is: rename/move (a single operation), creation, edit, deletion
(`Engine/Propagation/NodePropagationPipeline.cs:495-503`).

**Failures and pruning** (`TreePropagationPipeline.cs:328-353`): after a failure, the other replica
is not attempted for that node; depending on the code, the traversal skips the children, all the
remaining siblings (doubtful branch) or the whole root (offline). Nothing is lost: the update trees
keep the difference, and the next cycle recomputes the plan.

**Name collisions at execution time.** If the adapter answers "name already taken" and designates
the node in the way, and that node itself has a deletion, rename or move pending on that replica,
the engine **temporarily renames** it and then retries (`NodePropagationPipeline.cs:205-226`,
`NameConflictResolutionPipeline.cs:89-119`). This resolves name swaps and "delete X then create X"
without a dependency graph.

**Cycles**: defense in depth. Detection at reconciliation (`Engine/Shared/Trees/CyclicMove.cs:19-56`),
before adjusting `SyncedTree` (`NodePropagationPipeline.cs:243-306`), in the adapter's preconditions
(`Adapter/OperationExecution/PreconditionsValidationStep.cs:369-391`) and in the tree itself
(`Shared/Trees/FileSystem/FileSystemTree.cs:352-376`).

**After each success**, in a single transaction (`NodePropagationPipeline.cs:127-141`):
`SyncedTree` receives the changes that are now common (`308-353`), the update tree of the source
side loses the propagated flag and is pruned (`355-389`), the one on the destination side records
any residual difference (`391-454`), and the plan loses the executed status (`456-469`).

Two lightweight locks: a node cannot undergo two simultaneous propagations
(`Engine/Propagation/PropagatingNodes.cs`, `NodePropagationPipeline.cs:71-84`), and in a folder
where a transfer has signaled a doubtful branch, the other transfers are abandoned for that cycle
(`FileTransferPipeline.cs:135-138`, `159-163`).

### 4.4 Idempotence

- **Detection**: replaying an event or an enumeration produces nothing if the mirror is already up to date, since operations arise from a comparison.
- **Consolidation**: operations with no effect are filtered out; items already consumed are discarded by their identifier (§2.6).
- **Reconciliation**: starts from scratch on every cycle.
- **Execution**: creating a node already present in the mirror, or deleting a node that is absent, succeeds silently (`PreconditionsValidationStep.cs:84-112`).

---

## 5. Conflicts

Vocabulary: "root" means the sync root (top-level folder, `Engine/Shared/Trees/Synced/SyncedTreeNodeExtensions.cs:7-12`, `Engine/ConflictResolution/SyncRootLocator.cs:19-55`).

### 5.1 Pseudo-conflicts (same result on both sides)

| Type | Detection | Resolution |
|---|---|---|
| `CreateCreatePseudo` | Created on both sides, same parent, same exact name, same type. Folders: always. Files: only if same content version (`Engine/Reconciliation/PseudoConflictDetectionPipeline.cs:35-76`, `137-147`). | Both nodes are paired in `SyncedTree`, the flags removed (`Engine/ConflictResolution/PseudoConflictResolutionPipeline.cs:82-137`). |
| `EditEditPseudo` | Edited on both sides to the same version (`87-92`). | `SyncedTree` updated, flags removed. |
| `MoveMovePseudo` | Renamed to the same name and/or moved to the same parent (`94-109`). | Deferred to propagation (`UpdateMergePipeline.cs:169-176`, `Engine/Propagation/PseudoConflictPropagationPipeline.cs:38-116`). |
| `DeleteDeletePseudo` | Deleted on both sides (`111-115`). | Deferred to propagation, likewise. |

### 5.2 True conflicts

| Type | Situation | Resolution | Who wins |
|---|---|---|---|
| `EditEdit` | File edited on both sides, different versions (`ConflictDetectionPipeline.cs:90-105`). | The local edit is removed from the plan, the remote version will be downloaded with `Backup`: the local file is first **renamed** to an "Edit conflict" copy (`EditConflictResolutionPipeline.cs:28-46`, §7.4). **[Déduit]** The copy is then an ordinary new local file, so it is uploaded to the remote. | Remote; the local one is kept as a copy. |
| `MoveMoveSource` | Renamed on both sides to different names, or moved to different parents (`62-88`). | The local parent and name are replaced by those of the remote (`MoveConflictResolutionPipeline.cs:28-44`). | Remote; the local move is cancelled, with no copy. |
| `MoveMoveCycle` | The move would place the node under its own descendant, given the moves already in the plan (`53-57`). | Move cancelled (back to the synced parent and name); if impossible, root + name "Delete conflict" (`IndirectConflictResolutionPipeline.cs:56-68`). | **[Déduit]** In practice the remote, already in the plan. |
| `MoveParentDeleteDest` | Renamed or moved while the destination parent is deleted on the other side (`40-45`). | Move cancelled; if the origin is deleted, cyclic or occupied, root + name "Delete conflict" (`56-77`). | The folder deletion takes place; the node is saved. |
| `CreateParentDelete` | Created in a folder deleted on the other side (`47-51`). | Moved to the root with a "Delete conflict" name (`70-77`). | Likewise. |
| `EditDelete` | Edited on one side, itself deleted on the other (`122-133`). | The side that deleted receives a recreation (`Created` + `Restore`); nothing to do on the other (`DeleteConflictResolutionPipeline.cs:54-58`, `75-85`). | The edit. |
| `MoveDelete` | Renamed or moved on one side, deleted on the other (`113-120`). | Likewise. For a folder, the children deleted with it are restored step by step as the folders are recreated (`Engine/Propagation/DeletedChildrenRestorationPipeline.cs:45-77`, `NodePropagationPipeline.cs:228-236`). | The move. |
| `EditParentDelete` | Edited on one side, an **ancestor** deleted on the other (`125-129`, `196-222`). | Restored **and** moved to the root with a "Delete conflict" name (`60-73`). | The edit; the folder is still deleted. |
| `CreateCreate` | Two created nodes target the same parent and the same name, without being mergeable (`138-153`). | The loser is renamed to a "Name clash" copy (`NameClashConflictResolutionPipeline.cs:43-54`, `107-113`). | See rule below. |
| `MoveCreate` | A created node and a renamed or moved node target the same location (`155-170`). | Likewise. | Likewise. |
| `MoveMoveDest` | Two different nodes renamed or moved to the same location (`172`). | Likewise. | Likewise. |

The `ConflictType.MoveMove` value exists in the enumeration but is produced nowhere (a search in the engine returned no results).

**Winner rule in a name collision** (`NameClashConflictResolutionPipeline.cs:56-105`), in order: an existing node with no change keeps its name; a node created remotely wins; a node created locally loses; a node already created, renamed or moved remotely keeps its name; otherwise the existing one wins. The comment sums it up: the remote change always wins.

**Overall rule [Déduit].** Everything that is "alive" on one side (created, edited, renamed, moved) in a folder deleted on the other is evacuated — to its origin if still valid, otherwise to the root with a "Delete conflict" name — and the folder deletion proceeds. A deletion never prevails over an edit or a move.

### 5.3 Case and invalid characters

- **Case.** The search for a namesake among the children is **case-insensitive** (`Shared/Trees/FileSystem/FileSystemTree.cs:38`, `FileSystemNode.cs:82-97`), whereas rename detection compares names exactly (`ConsolidatedUpdateStatus.cs:96`). Hence: a rename that only changes the case is a normal rename; two siblings that differ only by case are a collision, and one is renamed to a "Name clash" copy. **[Déduit]** The rename applies on both sides: this client therefore also renames, on the remote, legitimate files that differ only by case.
- **Invalid characters.** No automatic resolution. The local client validates the name before creation or move — empty, longer than 255 characters, forbidden character, trailing space or dot, reserved name (`Windows/FileSystem/FileSystemObject.cs:158-196`, `Windows/FileSystem/Client/NodeInfoExtensions.cs:373-390`). The failure is classified as a simple error (`Adapter/OperationExecution/FailureStep.cs:54-56`): the item stays unsynced, retried with backoff and reported to the UI.

### 5.4 Format of copy names

A single factory parameterized by a pattern (`Shared/FileNameFactory{TId}.cs:19-51`), patterns in `Agent/SyncAgentFactory.cs:28-33`:

| Usage | Form |
|---|---|
| Concurrent edit | `<name> (# Edit conflict <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Name collision | `<name> (# Name clash <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Delete conflict | `<name> (# Delete conflict <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Temporary rename (name swaps) | `<name> (# Temporary renamed <AAAA-MM-JJ> <6 car.>R #)<.ext>` |
| Folder put in the fallback local trash | `<name><.ext> (# Deleted <AAAA-MM-JJ> <6 car.>D #)` |
| Temporary download file | `.~<name>-Temp-<6 car.>.tmp` |

Local date of the day, random suffix of 6 characters (digits and lowercase letters), original name truncated to stay under 255 characters, extension kept for files (`Shared/FileNameFactory.cs:5-13`).

---

## 6. Deletions

### 6.1 To the remote

A deletion propagated to the remote is a **move to the trash** (`Client/RemoteFileSystemClient.cs:417-428`). Permanent deletion is not implemented on the remote side (`430-433`). Before acting, the link is re-read and compared with the expected state: parent, name, active revision (`423-425`, `Client/RemoteFileSystemClientBase.cs:193-237`).

### 6.2 To the local side

- **System trash**, with no UI (`Windows/FileSystem/Client/FileSystemClientBase.cs:8-15`, `Windows/FileSystem/RecycleBin.cs:21-62`), after checking the type, the identity, the last write date and the size (`FileSystemClientBase.cs:38-42`, `Windows/FileSystem/Client/FileSystemExtensions.cs:331-365`).
- **Fallback** if the trash fails (`Agent/FileSystem/Local/PermanentDeletionFallbackFileSystemClientDecorator.cs:46-102`): a file is deleted permanently; a folder is moved into a hidden folder under the root (`$Temp/Trash`, `config.json:53-54`), emptied in the background every 5 minutes (`Agent/FileSystem/Local/SpecialFolders/LocalTrash.cs:73-94`, `LocalDecoratedFileSystemClientFactory.cs:289-295`).
- A folder whose branch contains doubtful or lost nodes is not deleted (`Adapter/OperationExecution/PreconditionsValidationStep.cs:339-367`).

### 6.3 Deletion versus concurrent edit

Two lines of defense:

1. **At reconciliation**: `EditDelete`, `MoveDelete`, `EditParentDelete` (§5.2) — the deletion loses.
2. **At execution**: if the file has changed since the decision without detection having seen it yet, the metadata check fails, the node is marked doubtful, and the operation returns "doubtful node" (`FailureStep.cs:159-166`). The next cycle sees the edit and falls back to case 1. **[Déduit]**

### 6.4 Guards against mass deletions

| Guard | Reference |
|---|---|
| A detected absence only yields a "lost" node; the deletion is declared only after all the doubtful branches of the volume have been enumerated. | `DeletionDetection.cs:62-79` |
| An enumeration or access error never leads to a deletion being inferred. If the root itself cannot be found, only a warning is emitted. | `EnumerationFailureStep.cs:72-157`, `FailureStep.cs:110-115` |
| Two-pass detection against moves mistaken for deletions. | `UpdateDetection.cs:51-65` |
| The root is never a target: events are ignored, operations are refused. | `IdentityBasedEventLogProcessingStep.cs:82-87`, `PreconditionsValidationStep.cs:114-136` |
| **Root identity checked at setup**: the ID of the root folder and the serial number of the volume must match the recorded ones. Otherwise the mapping goes into error and its client is replaced by an "offline" client. | `Agent/Mapping/Setup/LocalFolderIdentityValidator.cs:30-57`, `LocalFolderValidationStep.cs:120-160`, `LocalDecoratedFileSystemClientFactory.cs:126-132` |
| Deletion or move of the root seen in the event stream: the mapping is invalidated and set up again. | `Agent/FileSystem/RootDeletionDetector.cs:19-35`, `Agent/Mapping/MappingSetupService.cs:111-116`, `179-187` |
| The watched folder is opened in a share mode that prevents it from being renamed or deleted. | `EventLogClient.cs:24-27`, `57-59` |
| Removable and network volumes are refused, NTFS is required. | `Agent/Mapping/LocalSyncFolderValidator.cs:75-96`, `LocalDecoratedFileSystemClientFactory.cs:253-256` |
| Trash on both sides: even an erroneous mass deletion remains recoverable. | §6.1, §6.2 |

**What does not exist**: no threshold of the "more than N deletions → ask the user" kind. Starting at 1,000 deletions detected on a root, the code logs a warning and sends a report, without blocking (`DeletionDetection.cs:124-153`). The types `BulkDeletionState` and `BulkDeletionStatus` (`Detected`, `Deleting`, `Restoring`) exist in `Shared/` but are fed nowhere in this commit (only the empty value is used, `Shared/SyncState.cs:26`).

---

## 7. Execution and robustness

### 7.1 Preconditions checked on the mirror

Before any I/O, `PreconditionsValidationStep.Execute` (`Adapter/OperationExecution/PreconditionsValidationStep.cs:41-58`) directly returns a result if:

| Situation | Result |
|---|---|
| Creation of a node that is already present; deletion of a node that is absent. | Silent success (`84-112`) |
| Operation on a root, or targeting the root level. | Refusal (`114-136`) |
| Root disabled. | Offline (`138-184`) |
| Node or parent nonexistent, branch doubtful, lost or deleted. | Doubtful branch (`186-222`) |
| Node to re-read, lost or deleted, **or having detected updates that the engine has not consumed yet**. | Doubtful node (`248-283`) |
| Destination of a move nonexistent or doubtful; cyclic move. | Doubtful destination (`285-317`, `369-391`) |
| Deletion of a folder whose branch contains doubtful items. | Doubtful node (`339-367`) |

The bold line is the answer to "has the file changed since the decision?" at the tree level: if the adapter already knows something that the engine does not, it refuses to act. Some checks are done again after the I/O, before the result is applied to the mirror (`60-70`, `OperationExecutionPipeline.cs:183-186`).

### 7.2 File system checks

**Local**: the parent is opened by path and its ID compared (`ClassicFileSystemClient.cs:373-394`), the object is opened and its ID compared (`442-461`), then the last write date and, for a file, the size are compared with those of the mirror (`493-520`). Any discrepancy becomes a typed error: path not found, different identity, different metadata.

**Remote**: the link is re-read, then the parent, name, active revision and size are compared (`RemoteFileSystemClientBase.cs:193-272`). Uploading a new revision requires knowing the expected active revision (`Client/SdkFileSystemClient.cs:197-229`).

**On failure**, `FailureStep` translates the error into a result code **and repairs the mirror by setting the right doubtful flag** (`Adapter/OperationExecution/FailureStep.cs:104-217`): path not found → children of the parent to be re-enumerated; different identity → same; different metadata → node to re-read; sharing violation or access denied → nothing to repair, doubtful node.

### 7.3 Echo suppression

Two mechanisms prevent the client from mistaking its own writes for changes:

- **Sequencer**: just before a transfer is finalized, the processing of the events **received after that moment** is suspended until the result has been recorded in the mirror (`Adapter/OperationExecution/ExecutionStep.cs:56-71`, `Adapter/UpdateDetection/UpdateDetectionSequencer.cs:30-57`, `LogBasedUpdateDetection.cs:197-200`).
- **Version mapping table**: after a transfer, (node, date, size) → content version. When the echo event arrives with the same date and the same size, this version is reused instead of creating a new one (`Adapter/UpdateDetection/FileVersionMapping.cs:12-36`, `IdentityBasedEventLogProcessingStep.cs:256-259`).

In addition, the result of an operation is applied to the mirror without generating a detected update (`Adapter/OperationExecution/SuccessStep.cs:78-84`, `113-116`).

### 7.4 Download

**New file** (`ClassicFileSystemClient.cs:166-242`):

1. Check that the final name is free (create then immediately delete a witness file).
2. Create a **hidden** temporary file **in the same folder**.
3. Reserve space at the expected size, write, truncate to the size actually written (`Windows/FileSystem/Client/ClassicRevisionCreationProcess.cs:51-76`, `140-144`).
4. Set the last write date and the attributes, verify the SHA-1 if the expected value is known and verification is enabled (`146-149`, `195-218`).
5. Rename to the final name, **without replacement** (`189`).

**New revision of an existing file** (`ClassicFileSystemClient.cs:244-311`): before writing, the original is opened and its metadata compared with the expected values (`267-272`). At the end, **the original is reopened and re-checked** (`ClassicRevisionCreationProcess.cs:160-170`). Then either it is renamed to an "Edit conflict" copy if a backup is requested (`176-181`, `Agent/FileSystem/Local/BackingUpFileSystemClientDecorator.cs:27-73`), or the temporary file replaces it by renaming (`189`).

On failure or cancellation, the temporary file is deleted (`105-116`). Temporary files are invisible to detection (prefix `.~`, extension `.tmp`). Free disk space is checked before starting (`Agent/FileSystem/Local/LocalSpaceCheckingFileSystemClientDecorator.cs:71-80`).

### 7.5 Upload

- Source revision requested from the local adapter with the expected version: refusal if the mirror version has diverged, if the branch is deleted, or if the file is too recent (`Adapter/FileRevisionProvider.cs:145-187`).
- SHA-1 of the local file computed before the upload and supplied to the SDK for verification (`ExecutionStep.cs:150-152`, `Client/FileUploading/SdkRemoteRevisionCreationProcess.cs:52-67`).
- Transfer entrusted to the official SDK, with 5 retries spaced one minute apart (`SdkRemoteRevisionCreationProcess.cs:69-77`, `config.json:22-23`).
- Quota: space reservation based on the estimated encrypted size, shared between simultaneous uploads (`Agent/FileSystem/Remote/RemoteSpaceCheckingFileSystemClientDecorator.cs:87-123`).

### 7.6 Partial failures, retries, backoff

- A failure affects only its node and its descendants (§4.3); the rest of the plan continues.
- **Limiter per node and per parent**: after a failure, the next attempt waits for a delay that grows exponentially from 5 s up to 10 min (local) or 30 min (remote), in six steps at most; reset to zero on success (`Adapter/Shared/FileSystemAccessRateLimiter.cs:12-83`, `DriveShared/RateLimiter.cs:28-70`, `config.json:36-37`). The "parent" limiter applies only to the "too many children" error (`92-95`).
- Global retry of pending updates every 60 s (`Agent/SyncAgent.cs:520-521`). The counters are reset to zero when paused (`541-555`).
- Statistics: expected refusals (doubtful, offline, cancelled) are counted as "skipped", the rest as "failed" (`NodePropagationPipeline.cs:151-167`). Each operation publishes an activity state (step, progress, error code) for the UI (`Shared/SyncActivity/SyncActivityItem.cs:7-24`).

### 7.7 Pause, resume, offline

- Pausing cancels the current cycle; cancellation is cooperative and open transactions are committed (`Agent/SyncAgent.cs:118-136`).
- The service pauses the agent for two reasons, user pause or loss of connection, and distinguishes the two in the displayed state (`Agent/SyncService.cs:439-456`, `488-507`). Timed pause with automatic resume checked every minute (`Agent/SyncResumptionHandler.cs:12`, `70-87`).
- Offline per root: a dummy client answers "offline" to everything (`Agent/FileSystem/OfflineFileSystemClient.cs`); propagation then skips the whole root.
- During a pause, the adapters stay connected and event-based detection keeps feeding the mirrors and the queues. **[Deduced]**

### 7.8 Crash recovery

Durability order of an operation: (1) side effect, (2) forced commit of the adapter (`OperationExecutionPipeline.cs:107-112`), (3) commit of the engine (`NodePropagationPipeline.cs:127-141`).

| Crash point | State at restart | Recovery |
|---|---|---|
| During detection, before the adapter commit (up to 5 s of batch). | Mirror behind the real state. | Local: full rescan at startup. Remote: the anchor has not advanced (same transaction), so the events are re-read. |
| After the adapter commit, before the engine consumes it. | Items in the `DetectedUpdates` table. | Re-sent at initialization, deduplicated by identifier (§2.6). |
| During consolidation or reconciliation. | Uncommitted transaction, rolled back by SQLite. | The step restarts; the plan is rebuilt anyway. |
| Between (1) and (2). | The real state has changed, the mirror has not. | The change is rediscovered as coming from this replica. **[Inferred]** May produce a "Name clash" copy rather than a loss, because the rediscovered content version does not match the one from the source. |
| Between (2) and (3). | Mirror up to date, engine still "to do". | The operation is re-issued: creating something that exists or deleting something absent = silent success, then the engine adjusts its trees. **[Inferred]** A move or a transfer is simply replayed. |
| During a download. | Orphaned hidden temporary file. | Ignored by the filter; the transfer restarts from zero. I did not find any cleanup of these orphans. |

**Consistency check at startup** (`Agent/Health/SyncEngineStateConsistencyGuard.cs:54-138`, called by `Agent/SyncAgent.cs:171`): a `Created` node must not have a counterpart in `SyncedTree`, and every other node must have one. The only repair: a `Moved` node without a counterpart becomes `Created` + `Restore`. Otherwise the branch is ignored and an error is logged.

**Reset**: when the account changes, all databases are deleted (`Agent/SyncStateClearingService.cs:47-55`).

---

## 8. Edge cases

| Case | Behavior | Reference |
|---|---|---|
| Name invalid for the local system | The operation fails and is retried with backoff; no automatic renaming. | §5.3 |
| Length | Name limited to 255 characters; conflicted copies are truncated. Long paths are handled with an extended prefix specific to Windows. | `FileSystemObject.cs:165-168`, `FileNameFactory{TId}.cs:24-37`, `Windows/FileSystem/Internal/PathInternal.Windows.cs:84` |
| Symbolic links, junctions, devices | Ignored at detection; never followed or synced. | `ItemExclusionFilter.cs:47-49` |
| System files, temporary files | Ignored (§3.8). | `ItemExclusionFilter.cs:50-88` |
| Locked file | Sharing violation → dubious node, warning, new attempt. | `FailureStep.cs:185-190`, `NotifyingExecutionStep.cs:87-90` |
| Read-only file to replace | The attribute is removed from the original before replacement. | `ClassicRevisionCreationProcess.cs:162`, `182-186` |
| Case | Case-insensitive collision → "Name clash" copy. | §5.3 |
| Very large files | Streams, never loaded into memory; space reserved in advance; local space and remote quota checks; double read on upload (SHA-1 then transfer); 4 simultaneous transfers. No resuming of a transfer after a process restart found in this repository. | §7.4, §7.5 |
| Quota exceeded | "Insufficient space" error, from a prior check or from the API response; classed as a simple error, retried with backoff. | `RemoteSpaceCheckingFileSystemClientDecorator.cs:100-108`, `Client/ExceptionMapping.cs:141-142` |
| Too many children in a remote folder | Dedicated error; backoff on the parent. | `FailureStep.cs:58-60`, `FileSystemAccessRateLimiter.cs:92-95` |
| Transfer integrity failure | Dubious node, new attempt. | `FailureStep.cs:206-210` |
| Proton Docs and Sheets documents | The local name gets a dedicated extension (`.protondoc`, `.protonsheet`), removed in the other direction. | `Client/RemoteNodes/RemoteFile.cs:30-61` |
| Selective sync | **Absent from the engine.** The choice is made at the level of the pairings (which folders to sync). The exclusion filter is fixed, and "excluding" a known item amounts to deleting it (§3.8). | — |
| Move between two roots | Replaced by copy + delete when the roots do not have the same move scope. | `Adapter/Shared/SuccessStep.cs:110-117`, `SuccessStep.NodeCopying.cs:17-75` |

---

## 9. Tests

**Verified**: the public repository contains no tests. The solution lists only the application projects (`refs/windows-drive/ProtonDrive.slnx:11-26`); no test class or attribute shows up in a search; no design document either.

**What the project files reveal**: the friend assembly declarations name unpublished projects — `Proton.Drive.Sdk.Sync.Engine.Tests`, **`Proton.Drive.Sdk.Sync.Engine.RandomTest`**, `Proton.Drive.Sdk.Sync.Tests.Shared`, `…Adapter.Tests`, `…Agent.Tests`, etc., as well as the dynamic assembly used by the mocking libraries (`Engine/Proton.Drive.Sdk.Sync.Engine.csproj:10-15`, `Adapter/Proton.Drive.Sdk.Sync.Adapter.csproj:12-14`). **[Inferred]** There are unit tests with mocks, a test library shared between engine and adapter, and a harness of **random tests** for the engine. I do not know their content.

**Testing provisions visible in the code**:

- The engine depends only on injected abstractions: adapters, tree repositories, transaction provider, identifier source, name factories, scheduler (`Engine/SyncEngine.cs:53-70`). It can run entirely in memory.
- Its four trees are exposed with internal visibility (`Engine/SyncEngine.cs:190-193`): a test can check their content after each cycle.
- The adapter is parameterized by the two ports (file system, event stream): the same code can run against a simulated file system for both replicas.
- Clock injected into the limiters and schedulers (`DriveShared/RateLimiter.cs:12`, `Shared/IntermittentTransactedScheduler.cs:20`): deterministic time.
- The trees throw exceptions on any impossible state (missing parent, cycle, duplicate, invalid status combination): these are natural oracles for random tests.

**Reusable ideas [Analysis]**:

1. **Model-based random test**: two in-memory file systems, a generator of operations on both sides (including on the same nodes), cycles until idle, then invariants — convergence of the two trees, no content lost without an explicit uncontradicted deletion, one more cycle does nothing.
2. **Crash injection** between each step: discard the in-memory state, reload from the database, continue, re-check the invariants.
3. **Fault injection** in the adapters: each result code (§1.2), at each operation.
4. **Scenario table**: one named test per conflict type of §5.
5. **Properties** on the status algebra (create then delete = neutral, etc.).

---

## 10. Takeaways for a simpler Rust engine

### 10.1 The ten most important design decisions

| # | Decision | Pitfall avoided |
|---|---|---|
| 1 | **Pure engine, on internal identifiers, with no path and no I/O**; the platform sits behind two ports (file system, event stream). | State indexed by path breaks on every folder rename; an engine mixed with I/O is untestable. |
| 2 | **Stable per-node identity on both sides + pairing table**; nodes found by identifier, opened by path then verified; registration heuristic by replacement. | Renames seen as delete + create: loss of revision history, re-downloads, false conflicts. |
| 3 | **Three persisted states (synced, local delta, remote delta) and a disposable plan**, recomputed at each cycle; net deltas, no journal. | Replaying a journal containing intermediate states; stale plan after a crash. |
| 4 | **Abstract content version**, decided by the adapter, copied unchanged onto the destination; echo of its own writes neutralized. | Sync loops (its own download mistaken for a local edit); fragile date comparisons in the engine. |
| 5 | **Events = hints, enumeration = truth**: dubious flags per node, targeted re-enumeration, full rescan at startup and after any overflow. | Trusting a stream that loses, reorders or merges events. |
| 6 | **Cautiously inferred deletion**: "lost" first, "deleted" only after a complete enumeration; never on error; root identity verified; trash on both sides. | Mass deletion when a volume is unmounted, a scan is incomplete or a move is seen as a departure. |
| 7 | **Verify before acting**: each operation carries the expected state; typed refusal (dubious node, branch, destination, name taken, offline); the refusal marks the node to be re-read; also refuse when the adapter knows things the engine does not yet know. | Overwriting a file modified between the decision and the execution. |
| 8 | **Atomic writes and backup by rename**: hidden temporary file in the same folder, checks, rename; the conflicting original is renamed, never overwritten. | Visible partial files, loss of the local version during an edit conflict. |
| 9 | **Fixed conflict policy: remote wins, the loser is kept**; an edit or a move always beats a deletion; pseudo-conflicts absorbed silently. | Interactive decisions are impossible for a daemon; useless conflicted copies when both sides did the same thing. |
| 10 | **Order by two-pass tree traversal, pruning on failure, per-node backoff**; durability "side effect → mirror → engine" with idempotent re-execution; in-memory state considered corrupted after a rollback. | Global dependency graph, the whole plan blocked by one locked file, duplicates or losses after a crash. |

### 10.2 What exists only for on-demand files or multiple roots

To ignore for a client with a single root folder and no placeholders:

**On-demand files (Windows placeholders)**

- All of `Adapter/OnDemandHydration/`, `IFileHydrationDemandHandler`, `MetadataOnlySourceRevision`, `GetMetadataOnlyRevisionAsync`, `HydrateFileAsync`, `SetInSyncState`, the `ImmediateHydrationRequired` property.
- `StateMaintenanceTree`, `Adapter/SyncStateMaintenance/` (`SyncedStateHandler`, `FileSyncStateHandler`, `StateMaintenanceTreeHandler`), the `Synced`, `StateUpdatePending`, `HydrationPending` flags — this last group is active only for an on-demand root (`Adapter/Shared/SyncStateMaintenanceExtensions.cs:14-19`).
- The engine's `LocalSyncedUpdates` queue and what feeds it (`Engine/Shared/Trees/Changes/DetectedTreeChangesExtensions.cs:11-27`). The idea of a "this node is synced again" stream could nevertheless serve a `filestatus` command or emblems. **[Analyse]**
- `PlaceholderState`, `Windows/FileSystem/Client/CloudFiles/`, `OnDemandHydrationFileSystemClient`, `Windows/FileSystem/OnDemand/`, the "storage optimization" step.
- `PseudoUpdateTrigger` (forcing a fictitious re-emission).

**Several roots, several volumes, shares**

- The "sync roots" level of the trees, `RootInfo`, event and move scopes, the volume in the external identity, root migration.
- `Adapter/NodeCopying/`, the `NodeLinks` table, the `DirtyCopiedFrom`/`DirtyCopiedTo` flags, `CopySourceRevisionProvider`.
- Dispatcher and aggregator clients, virtual roots for isolated shared files, read-only decorators and NTFS permission protection, all the machinery for configuring and tearing down mappings.

**Out of scope**

- Photos, albums, thumbnails, metadata extraction, telemetry, migration of per-share events to per-volume events.
- `Agent/Health/FileConsistency/`: a consistency checker enabled remotely and limited to installations predating a given date (`Agent/Health/FileConsistency/FileConsistencyGuardApplicabilityVerifier.cs:76-92`, `config.json:63`). **[Supposé]** A repair tool following a past incident.

**To keep despite appearances**: the `Backup` flag of operations and the backup decorator — this is the edit conflicted copy, not a placeholder feature.

### 10.3 Simplifications and deviations to consider [Analyse]

Nothing in this section comes from the code studied.

1. **One database, one transaction per step.** The three databases and the inter-component queues exist because three components each have their own scheduler. A single-root daemon can keep the principle (write the fact and the cursor together) in a single SQLite database.
2. **Reconciliation as a pure function** `(synced state, local delta, remote delta) → plan`, synchronous and deterministic; async confined to the adapters. The Windows engine already has this shape, hidden by the tree mutations.
3. **Statuses as a sum type rather than flags.** The `UpdateStatus` algebra throws exceptions on invalid combinations; an enumeration with three cases (created, deleted, modified with three booleans edited/renamed/moved) makes these states impossible to construct.
4. **Dedicated types** for the node identifier, the local identity, the remote link identifier, the content version: the Windows code uses the same integer for the first four levels and relies on conventions (`Id` versus `AltId`).
5. **Initial merge by fingerprint.** The Windows client sidesteps the problem by refusing two non-empty sides (§3.9). A Linux client will run into this case (reinstallation, lost state database). Extending the create/create pseudo-conflict to files with the same name **and the same content** (size, then fingerprint, when the remote provides it) avoids duplicating the whole tree.
6. **Selective sync.** Do not implement it through the exclusion filter: a known item that becomes ignored is deleted on the other side (§3.8). An explicit "excluded" state is needed, which the engine does not translate into a deletion.
7. **Case.** Case-insensitive comparison is a Windows choice. On a case-sensitive Linux file system, an exact comparison avoids renaming legitimate files remotely.
8. **Mass-deletion guard.** The Windows client has none beyond the trash. A threshold with a pause and a message in `status` is cheap to add at the point where the adapter issues the deletions.
9. **Cleanup of orphaned temporary files** at startup: their name pattern makes them recognizable.

---

## Uncertainties

1. **Commit date** not re-verified (only the hash was).
2. **No execution.** Everything marked [Déduit] rests on cross-reading several files; the subtle sequences (crash windows of §7.8, fate of the "Edit conflict" copy, recursive restoration of a folder, winner of a move cycle) were not observed.
3. **Invisible tests.** The existence of a randomized test bench is deduced from an assembly name; its method and invariants are unknown.
4. **Theoretical origin.** The taxonomy (pseudo-conflicts, "source", "destination", "cycle", "deleted parent" conflicts, update trees) strongly resembles that of the Syncpal algorithm (Marius Shekow's thesis). **[Supposé]**: no bibliographic reference in the repository (search with no result); I cite from memory, to be verified before relying on it.
5. **Exact role of the `Restore` flag** and of the "restored deleted node" branch of `ModelMergePipeline.cs:67-77`, which seems unreachable to me as written; I only traced `Restore` for `MoveDelete`, `EditDelete`, `EditParentDelete` and the startup repair.
6. **Reason for removing and then reinserting local updates** during reconciliation (§4.2): not documented.
7. **SDK behavior** (outside the repository): resumption by blocks, revision drafts, server-side concurrency control when a revision is committed. The note covers only what this repository asks of it.
8. **First startup on the remote side**: the sequence "anchor absent → refresh → `Skipped` → enumeration" is read in `VolumeEventClient.cs`, but the actual order relative to the creation of the roots was not traced.
9. **Cleanup of orphaned temporary files** and **resumption of an interrupted transfer**: not found, which does not prove their absence elsewhere (application, SDK).
10. **`BulkDeletion*` types**: present but unused in this commit; a feature in preparation or removed, I don't know.
11. **SQLite settings**: absence of `PRAGMA` established by search; the library's effective default values were not verified.
12. **Linux transpositions** ([Analyse]): inode recycling, inotify, case sensitivity — to be validated by the dedicated notes and by tests.
