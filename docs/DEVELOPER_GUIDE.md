# `pdrive` Developer Guide

For anyone who maintains pdrive, human or agent: what the program guarantees, how it is built,
where each decision lives in the code, and how to change it without breaking a guarantee. The
Proton protocol itself (routes, keys, formats, events, server behavior) is specified in
[`docs/protocol/`](protocol/). Back to the [README](../README.md).

## Guiding principles

They settle conflicts between goals, in this order:

1. **No data loss or corruption.** When in doubt, wait; never destroy. Every deletion goes to a
   trash (Proton's or the desktop's), every local write is atomic, nothing is inferred from an
   absence that is not proven.
2. **Exactly the format of the official clients.** The cryptography is Proton's own crates;
   whatever pdrive writes, the web application and the official clients read.
3. **Security of secrets.** No password stored; the session and the key passphrase live in the
   Secret Service; no secret in an output, a log or an error.
4. **Simplicity.** Synchronous code, standard-library threads and channels, a single binary, no
   embedded runtime, no speculative configuration.
5. **Growth by layers.** Each change leaves a version that works end to end.

## Components and data flow

### Crates and repository map

| Path | Role |
| --- | --- |
| `crates/engine/` (`pdrive-engine`) | The pure domain: the three states, pairing, reconciliation, conflicts, decisions on remote events, guards, the displayed status. No I/O, no clock, no randomness, no production dependency (checked by `tests/purity.rs`). |
| `crates/proton/` (`pdrive-proton`) | The only crate that talks to Proton: HTTP (route allowlist, pacing, retries), session, crypto (`crypto.rs` is the only module that imports `proton_rpgp`/`proton_srp`), account and sign-in, Drive (nodes, upload, download, events), the sandbox guard of the real-account tests. |
| `crates/fake-proton/` | In-memory fake Proton server over real HTTP on the loopback, and test-account factory. Test dependency only, never linked into the binary. |
| `crates/pdrive/` | The binary: CLI (`lib.rs`, `cli.rs`, `login.rs`), daemon (`daemon/`), state database (`state.rs`), local side (`local/`: scan, inotify, atomic writes, XDG trash), orchestrator (`sync/`), the `LocalFs`/`RemoteDrive` ports and their in-memory doubles, control socket (`ipc.rs`), Secret Service (`secret_store.rs`), `status --follow` (`follow.rs`). |
| `packaging/pdrive.service` | The systemd user unit. |
| `packaging/omarchy-plugin/` | The Omarchy bar plugin (QML) and its test harness. |
| `docs/` | [User guide](USER_GUIDE.md), [first run](first-run.md), this guide, the [protocol](protocol/). |
| `todo/`, `done/` | Planned and finished work; each finished item ends with its implementation notes (choices, measurements, live-test results). |

Dependencies between crates: `pdrive → pdrive-engine, pdrive-proton`; `fake-proton` is a
dev-dependency of the other two. The engine knows neither Proton, nor SQLite, nor the disk.

The design is hexagonal. The engine is a set of pure functions,
`(synced state, local observation, remote mirror) → plan`. The orchestrator
(`crates/pdrive/src/sync/`) reads both sides through two ports defined where they are used —
`LocalFs` (`crates/pdrive/src/local/mod.rs`: `DiskFs` on the disk, `MemoryFs` in memory) and
`RemoteDrive` (`crates/pdrive/src/remote.rs`: `ProtonDrive` over `pdrive-proton`, `MemoryDrive`
in memory) — executes the plan action by action and records each result. A port carries only the current
needs, and its errors say what to do (replan, retry later, stop everything, go offline). The
in-memory doubles keep the rules that matter to the sync (unique names, revision on top of the
active one, a trash that keeps, the event stream as Proton writes it), and `LocalFs`'s two
implementations run the same contract scenarios.

### Data flow

```
inotify ─► changed paths ─┐
local scan ───────────────┴─► local observation ─┐
                                                 ├─► reconcile ─► plan ─┬─► local actions (LocalFs)
Drive events ─► links to read ─► remote mirror ──┘   (engine)           └─► remote actions (RemoteDrive)
  (cursor)        by ID           (SQLite)    ▲                                       │
                                              │                                       │
                   synced state (SQLite) ◄────┴───────── result of each action ◄──────┘
```

### The daemon's threads

`pdrive daemon` (`crates/pdrive/src/daemon/`) is a handful of threads linked by one `mpsc`
channel:

- **control**: the only thread that writes the state database and uses the ports, transfers
  included, one at a time. It runs the sync or polls the event stream when its pure schedule
  (`daemon/schedule.rs`) says something is due;
- **inotify** (`local/watch.rs`): drains the kernel queue even while control is transferring, and
  reports which paths changed and when, never what happened;
- **signals** (`signal-hook`): `SIGTERM`/`SIGINT` for a clean stop;
- **control socket** (`daemon/serve.rs`): one thread that accepts, one per connection. They answer
  from a snapshot that control keeps up to date under a mutex held for microseconds, and never wait
  for a run.

No worker threads and no separate event thread, by decision: pdrive never runs parallel
transfers, so as not to load Proton's servers, and events read in parallel could not be ingested
sooner by the only writer. A *run* is one `sync_once` (full scan, root
guard, mirror refresh, plan, actions, until a cycle has nothing to do); a *poll* reads one page of
events and writes nothing, to learn whether a run is worth it: at rest the daemon costs Proton one
request per poll.

### The state database

SQLite in `$XDG_STATE_HOME/pdrive/state.db` (`crates/pdrive/src/state.rs`, whose module doc lists
its guarantees). The local observation is not stored (a full scan rebuilds it at every run), nor is
the plan. It holds:

- `synced`: the last state both sides had in common, one row per node; the only source that tells
  "created here" from "deleted over there";
- the **remote mirror** (`remote_node`, `volume_state`, `remote_dirty`, `folder_scan`): what pdrive
  knows of the remote side, the event cursor, the links waiting to be read by ID;
- the **intent journal** (`intent`, `intent_local`, `intent_remote`): the side effects in progress;
- `exclusion` (selective sync), `retry` (failures per item and their next due time), `audit` (one
  line per destructive or conflict action, with its cause, kept 90 days), `settings`.

Decisions about the database:

- **One writer**: the daemon's control thread, under an exclusive `flock` that also prevents two
  instances from syncing the same folder. `filestatus` and `log` read through their own read-only
  connection, without the lock (WAL: they see the last committed transaction and never block the
  writer).
- **Durable**: WAL with `synchronous=FULL`; `NORMAL` can lose the last transactions on a power cut,
  which would make pdrive forget what it already did.
- **Never repaired in silence**: a database of another schema version, of another application, or
  damaged is refused and left byte for byte as it was. There are no migrations before the first
  release: a schema change bumps `SCHEMA_VERSION`, and `pdrive reset` sets the old database aside
  (renamed, never deleted), carries its settings over and merges again.
- **Validated on load** by the engine's own constructors: an inconsistent state is an error, never
  repaired.
- **No device number is stored.** A local identity is the inode alone: `st_dev` is not stable across
  boots (btrfs subvolumes, device-mapper, USB disks and NFS get new numbers), and recording it made
  every reboot look like a replaced root. The device is compared only within one run.
- File names are in clear in the database, as on disk (file mode 0600); content and keys never are.

## Sync model and safety rules

Each rule below names the module that implements it; the module doc and the code hold the detail.

### Three states

Reconciliation makes three trees converge (the three-tree model, see
[Design sources](#design-sources)). The three are **synced** (what both sides had in common at the
last sync of each node), **local** (the scan, where every folder is `Complete` or
`Unknown(reason)`), and **remote** (the mirror, kept by events and reads by ID; an undecryptable
node is never treated as absent). Vocabulary and validation:
`crates/engine/src/model.rs`.

### Pairing and identity

`crates/engine/src/delta.rs`. Locally a node is found again by its **inode** (a rename or a move
keeps it); remotely by its **link**. A new inode under the synced name is the same file edited (an
editor saving through a temporary file and `rename`), judged on its SHA-1; a hard-linked file is
identified by its path. Each side yields one sum-typed delta per node, never combinable flags.

- **Content identity** is the remote revision plus the SHA-1 of the plaintext, never a modification
  time: the server re-dates links on moves and renames. Locally, `(size, mtime_ns)` decides whether
  a file must be hashed; only a different SHA-1 is an edit. An unknown remote SHA-1 (a revision
  without extended attributes, which exists on real accounts) counts as a change: "same content"
  is never inferred from an absence.
- **A deletion needs a proof**: locally, absent from a `Complete` folder (or below a folder the
  scan saw leave); remotely, a verdict read by ID. Without proof the node is `Unknown` and frozen.
  As long as any local folder is unreadable, no local absence is a proof: a file moved into it
  would otherwise go to Proton's trash (accepted cost: a durably unreadable folder freezes local
  deletions).
- **A place vacated by pdrive is never a deletion.** A file renamed to a conflicted copy is
  *set aside*; a folder (or a remote node) that pdrive is putting back is *vacant* on that side.
  The executor writes these marks in the intent's transaction, before the effect, so a crash during
  a restore puts the nodes back instead of trashing them.
- **Unknowable means frozen**: non-UTF-8 local name, remote name invalid on Linux (`/`, NUL, `.`,
  `..`, over 255 bytes), undecryptable name, orphan, inode reused by another type. The node and its
  subtree are frozen and reported, never deleted.

### Change detection, local

`crates/pdrive/src/local/scan.rs`, `local/watch.rs`, `daemon/echo.rs`.

- **The scan is the truth, inotify only says when to look.** Every run does a full scan (fast:
  metadata only, hashing only on demand); a partial rescan of dirty folders is not built because no
  measurement justifies it. A full run also follows an inotify overflow, the root coming back, and
  every 6 hours; every 5 minutes while some folders cannot be watched (watch limit, refused
  watch).
- **A snapshot or nothing**: a folder counts only if it did not change while it was read, and once
  the tree is read every folder is checked again; otherwise a file moved during the scan from an
  unread folder to a read one would be in neither and read as deleted. After a few attempts the
  scan fails rather than return a torn observation.
- **Never followed, never crossed**: paths are walked by descriptors (`O_NOFOLLOW`); symbolic links,
  special files and other file systems are ignored and reported.
- **No heuristic ignore list.** Only `.pdrive/` at the root is ignored: a real file must never be
  excluded silently. Files being written are handled by stability: a path with an event in the last
  2 s is not uploaded in this run.
- **pdrive's own writes** come back through inotify. A reported path is discarded only after a look
  at the disk shows, component by component, exactly what `synced` records; never on the sole
  ground that pdrive just wrote there, so an edit made right after a download is still uploaded.

### Change detection, remote

`crates/pdrive/src/sync/remote_mirror.rs` (reading and writing),
`crates/engine/src/remote_decision.rs` (decisions). The algorithm and its safety invariants are in the module doc of `remote_mirror.rs`,
the server facts it relies on in [`docs/protocol/`](protocol/); the decisions:

- **An event is a hint**: "read this link again". What it becomes is decided on the node read by
  ID, never on the event (order, duplicates and grouping then do not matter) and never on an
  absence from a folder listing.
- **The cursor advances in the same transaction** as the marks of its page; a failure writes
  nothing. A `Refresh` or a refused cursor re-examines the whole tree; the mirror is never emptied.
- **A remote deletion is a verdict read by ID** (trash, outside the synced folder, or absent from
  two reads some time apart); a verdict on a folder reaches each descendant only after its own
  read (a node moved out before the trash did not go with it).
- **Re-reads wait a little** after a write the stream describes (replicas may lag), so a stale read
  identical to the mirror cannot hide a change forever.
- **No local deletion until the mirror is `Steady`** (bootstrap and renewal hold them).
- **Echo**: each remote write records its result in the mirror in the transaction that closes its
  intent; its event then reads as already seen. A single writer makes an "own operations" table
  unnecessary.
- **Only the synced folder is decrypted**; the rest of the volume is read in clear (place, state),
  never its names (`crates/pdrive/src/remote/proton.rs`).

### Reconciliation

`crates/engine/src/reconcile.rs`: `reconcile(synced, local, remote, label, exclusions) → Plan`.
The plan is **disposable**: recomputed every cycle, never persisted. It is built in two stages, a
target tree (each node's fate: kept, gone, forgotten, held, frozen), then an ordered plan obtained
by simulating both sides; each action names its paths as they will be, carries the state it expects
to find, and lists the earlier actions it depends on, so a failure skips only its dependents.

| Local \ Remote | unchanged | created | content changed | moved/renamed | deleted |
| --- | --- | --- | --- | --- | --- |
| **unchanged** | — | download / create the folder | download the revision | move locally | local trash (guards) |
| **created** | upload / create the remote folder | same name: merge | — | — | — |
| **content changed** | upload a revision | — | **edit conflict** unless same SHA-1 | move locally, then upload the revision | **the edit wins**: re-upload as a new file |
| **moved/renamed** | move remotely | — | move remotely + download the revision | same destination: nothing; otherwise **the remote wins** | **the move wins**: re-upload at the new place |
| **deleted** | remote trash (guards) | — | **the edit wins**: download again | **the move wins**: download again at the new place | both: forget the row |

General rules, after the Windows engine's conflict policy:

- **An edit or a move always beats a deletion.**
- **Pseudo-conflicts are absorbed** without a copy: same content, same destination, double
  deletion.
- **Folder deletion** is propagated bottom up. A folder is trashed on the other side only if its
  whole subtree there is unchanged and fully known; otherwise what changed is saved (the folder is
  recreated with only that). Trashing a Proton folder takes its whole subtree, seen or not, so a
  remote folder is trashed only when its mirror is complete and settled.
- **Move/move to different places and move cycles**: the remote wins, the local move is undone (no
  data at stake).
- **Same-name creations**: folders merge (the local one adopts the link: this also absorbs the
  event of a folder pdrive created arriving before the response); files merge if their SHA-1 are
  equal, otherwise it is an edit conflict.
- **Names are compared byte for byte**: Linux and Proton's name hash are case-sensitive and do not
  normalize Unicode; folding case or normalization would turn two names into a collision, which in
  a sync engine is a deletion or an overwrite.
- **`.pdrive` directly under the remote root** is reserved (the local root keeps pdrive's files
  there): reported, never downloaded.
- **Name swaps and deadlocks** (two names exchanged, a node taking the place of its own folder) go
  through a free hidden parking name, `.pdrive-swap-N-<name>`; a row never takes a place another
  row still holds, so `synced` stays valid after every single action.

### Conflicts and conflicted-copy names

Edit conflict (and two different files created under the same name): **the remote keeps the name
and place**; the local version is renamed to a conflicted copy where the user left it, then uploaded
as a new file. Both versions exist on both sides. Name collision between different nodes: the node
already at that place remotely wins, otherwise the one already there locally; a local loser becomes
a conflicted copy; a remote loser that pdrive cannot move aside is frozen and reported, never
renamed remotely.

The copy's name is pdrive's own format (`crates/engine/src/conflict_name.rs`):
`report (conflicted copy laptop 2026-11-28 143005).pdf`. The host name tells two machines apart,
the time to the second tells two conflicts of the same day apart, the extension is kept so the copy
opens with the same application, the name is cut at a character boundary to stay within 255 bytes,
and a taken name gets a number inside the parenthesis (`… 143005 2).pdf`). The time is local,
read from the system zone file without a date library (`crates/pdrive/src/local_time.rs`; an
unreadable zone falls back to UTC). `filestatus` reports such names as `conflict`.

### First sync and `reset`

Without `synced` rows (first run, lost database, `pdrive reset`), the engine **merges**: same-path
folders pair, same-path files with the same SHA-1 pair, anything else with the same path is an edit
conflict, and a file whose remote SHA-1 is unknown is a conflict too (never blind adoption). **A
merge deletes nothing.** That makes `pdrive reset` the non-destructive way out of every guard.

### Deletions and the trash

- A local deletion moves the node to **Proton's trash** (recoverable from the web application).
  pdrive has no method, and no allowed route, to delete permanently or to empty a trash; the only
  permanent deletion it sends is of its **own upload drafts**, read back as drafts first.
- A remote deletion moves the local node to the **XDG trash** (`crates/pdrive/src/local/trash.rs`),
  restorable from Nautilus: the home trash when it is on the synced folder's file system, otherwise
  that file system's top-directory trash, because a trash entry must be a rename, never a copy. The
  `.trashinfo` is written before the rename, so a crash leaves at worst an info file without a
  file; nothing in the trash is ever replaced. No usable trash: the node stays in place.
- A folder sent to the XDG trash is re-checked **contents included** just before the effect.
- Every trash, on either side, and every conflicted copy writes an `audit` line with its cause;
  `pdrive log` shows them, names escaped.
- **What pdrive deletes** — only its own files: a download not published, the version moved out by
  a replacement when it is exactly the synced one (Proton keeps it in the file's history), the
  `.trashinfo` it has just reserved, the part file of `pdrive get`, the daemon's socket.
  `crates/pdrive/tests/no_deletion.rs` reads the sources and fails if any other function calls a
  deleting primitive.

### Guards

`crates/engine/src/guards.rs`, pure and tested as such. They stop or hold what a plan would destroy
when the inputs look like an accident rather than the user's intent:

- **Root**: the local root missing, with another inode, without its `.pdrive/root-id` marker, or
  empty while `synced` is not (an unmounted disk looks exactly like that); the remote folder with
  another ID or volume, in the trash, or out of "My files" → stop, nothing done, `Needs attention`.
  The root's identity is its inode plus the marker, never its device (not stable across boots).
- **Mass deletions**: more than 50 deletions on one side in a cycle, or more than 10 % of the synced
  items once there are more than 10 → nothing is trashed, everything else proceeds, and the daemon
  waits for `pdrive resume --allow-deletions` or for the cause to go away. What is counted is the
  rows a trash takes with it; whatever depends on a held action (including the parking of a held
  trash) is held too.
- **Mirror not settled**: no local deletion while the remote mode is not `Steady`.

Every stop has a non-destructive way out (`reset`, `resume --allow-deletions`, fixing the mount).

### Selective sync

`crates/engine/src/exclusion.rs` (decisions), `crates/pdrive/src/sync/exclusion.rs` (the two
durable steps). An excluded folder stays in the cloud and leaves the disk; **an exclusion never
produces a remote deletion**.

- A folder is excluded **by its link**, so the exclusion follows it when another client moves it
  and survives a trash and restore. Only folders.
- **The same filter applies to the three states**: an excluded remote subtree is paired with
  nothing and never touched, and it holds its place, so a folder containing it is never trashed in
  Proton. A synced node another client moves into an excluded folder leaves the sync like a node
  moved out of the synced folder (its unchanged local copy goes to the XDG trash; an edit wins and
  is uploaded again). A local entry at an excluded folder's place is a *selective sync conflict*:
  neither uploaded nor deleted.
- `exclude add` is refused unless the local subtree is entirely synced, since the local copy is
  about to leave and the remote copy must be the same. It then goes in two durable steps (exclusion
  recorded with the rows kept; local copy to the trash, then one transaction forgets the rows),
  resumed or abandoned at startup; the engine sees an exclusion only once it is `active`.
- The mirror keeps following excluded subtrees, so `exclude remove` knows at once what to download.

### Executing an action safely

- **Preconditions just before the effect** (`crates/pdrive/src/local/mod.rs`, `remote.rs`): locally
  the expected identity, size and `mtime_ns`; remotely the expected revision and name hash, the
  node re-read by ID before any write. A mismatch is not an error: the action is dropped and the
  next cycle replans from the real state. Never "force".
- **Writes to Proton are sent once.** A lost answer leaves the outcome unknown; the next
  observation says what happened (create/create merges, adoption).
- **Atomic local writes**: a download goes to `.pdrive/tmp/` on the same file system, is fully
  verified, `fsync`ed, then published with `renameat2(RENAME_NOREPLACE)`, so a file that appeared
  meanwhile is never overwritten. A new version of an existing file is swapped in with
  `RENAME_EXCHANGE`, and the version moved out is kept as a conflicted copy unless it is exactly the
  synced one **including its SHA-1**: an edit that keeps the size and restores the old `mtime`
  (`cp -p`, `touch -r`) would otherwise be lost. The cost is one read of the replaced file per
  downloaded revision.
- **Past the rename, never an error**: once the file is in place, a failed `fsync` is reported as
  "written, but not confirmed durable", not retried.
- **Uploads read from an open descriptor**, checked on that descriptor before and after; a file that
  changed during the read (a torn read) is not committed, and `synced` records the file as it was
  read, never a later `stat`.
- **Downloads are verified before a byte is published** (`crates/proton/src/drive/download.rs`), and
  **revisions go only on top of the expected one** (`drive/upload.rs`): a revision another device
  committed meanwhile is never overwritten.

### Crash recovery

`crates/pdrive/src/sync/mod.rs` (`recover`, `sync_once`). Every action follows the same durability
order: **(1) intent journaled → (2) side effect → (3) one transaction that updates `synced`, the
mirror and the audit, and closes the intent.** The daemon can be killed anywhere.

At startup, `.pdrive/tmp/` is cleaned (`part-*` downloads deleted; `swap-*` versions moved out and
any unknown name sent to the XDG trash, since pdrive never deletes what it did not name), then each
remaining intent marks its local paths to be hashed and its links to be read by ID, and is closed.
Because reconciliation compares states and absorbs pseudo-conflicts, an effect done but not recorded
converges without duplicate or loss: an upload or a download found on both sides with the same
SHA-1 is adopted, a created folder merges, a trash reads back as a verdict, a restored folder finds
its contents marked vacant. Two cases need help from the executor: a rename to a conflicted copy is
recorded as "set aside" from its intent before any reconciliation, and a download published but not
recorded is hashed at the first scan so it is recognized as the remote content. A partial upload
leaves a draft that the next upload of the same name deletes, recognized by this installation's
`ClientUID`. Transfers restart from the beginning of the file.

## Daemon behavior

`crates/pdrive/src/daemon/`. Nothing is ever concluded from a failure:

- **Offline**: Proton not answering (timeout, connection, 5xx, 429 after its retries) stops the run
  and the daemon polls with a growing backoff (capped at 5 minutes); the first answer triggers a
  run. **Refused**: a 4xx or an unreadable answer is `Error` with the same backoff, because asking
  again at once would be refused again and only loads Proton's servers.
- **Suspend**: a gap between the wall and monotonic clocks triggers an immediate poll and run.
- **Signed out** (session expired, revoked, missing): `Needs attention`, waiting for the session to
  change, never a refresh in a loop and never an automatic sign-in.
- **Stop**: on `SIGTERM` the run stops at its next intent boundary (the action in progress finishes
  and is recorded); after 10 s of grace it ends wherever it is, and the next start resumes from the
  journal. `pause` and `reset` from the CLI use the same boundary.
- **Logs** go to stderr with `sd-daemon` level prefixes, which journald reads: one line per effect,
  per new problem and per status change, never a secret.
- The status shown by `status`, `filestatus` and the bar is decided purely in
  `crates/engine/src/status.rs`.

The control socket (`crates/pdrive/src/ipc.rs`) is reserved to the user twice: its folder is 0700
and each peer is checked with `SO_PEERCRED`. Its protocol is versioned with the binary: the daemon
and the CLI always come from the same build, so there is no compatibility to keep.

## Talking to Proton

pdrive implements the Drive protocol natively in `pdrive-proton`, on Proton's official
`proton-rpgp` and `proton-srp` crates, porting the official SDKs (TypeScript and C#, MIT): the
crypto is the very code Proton ships, so what pdrive writes stays readable; a change of Proton's
API or cryptographic model (Crypto v2) stays confined to one crate behind a port that does not
move; secrets pass only through pdrive's code and Proton's crates. Rejected: a third-party Rust
reimplementation (`proton-sdk`, `proton-drive-rs`: keys and content entrusted to unaudited code with
a single maintainer, without Proton's crypto crates); the C# SDK through its C exports (a .NET AOT
build with no public recipe and no Linux binary, `unsafe` FFI, unlocked keys copied into managed
memory); the TypeScript SDK in a helper process (an embedded runtime); driving the official CLI (a
stale cache, no events). The protocol is in [`docs/protocol/`](protocol/); the decisions on top:

- **A route allowlist** (`crates/proton/src/api.rs`): a request can only be built from it, by exact
  method and path. The session token gives access to the whole account; the list makes a Mail,
  Contacts, Calendar or settings call impossible to express, and permanent deletion is built only
  for pdrive's own drafts. Routes are added one by one, never by family; shares, photos, devices,
  invitations, public links and emptying the trash are never added. Identifiers from the server are
  validated as soon as they are read, so a hostile `LinkID` never becomes a path.
- **Only reads are replayed automatically.** A write is never replayed: the caller re-reads and
  decides. Each route carries its effect; the effect, not the HTTP method, decides.
- **Pacing**: one rate limiter per client, applied to every attempt (retries and refresh included).
  Against the loopback fake server it is raised far higher, since it exists to protect Proton's
  servers.
- **No parallel transfers**: one block at a time, one transfer at a time, so as not to load Proton's
  servers; memory stays at about 20 MiB of heap per transfer whatever the file size.
- **The server's clock** dates keys and signatures: a client a few seconds ahead sees its uploads
  rejected.
- **An authenticated key chain: reads report, writes and downloads fail closed.** The server
  holds every key pdrive decrypts with; it could plant its own share key, node key, hash key or
  content key and read what pdrive then encrypts under it. The official clients check node
  signatures and only report them, because a person sees the warning; an unattended daemon has
  no one to judge one, so pdrive refuses instead. The rules (`crates/proton/src/drive.rs`,
  `account.rs`):
  - **A signature proves the bytes, not what they are: check the decrypted secret's shape
    before trusting its signature.** Proton signatures are detached or inline, binary, and carry
    no context, and the same keys sign data the server holds in clear: the address keys sign
    every manifest (for a one-block file, 32 bytes: exactly an AES-256 key) and other
    applications' data (Calendar's signed event parts), the user keys sign Contacts' cards. A
    signature taken from there and served beside a secret the server chose verifies. So a
    secret's signature counts only if the secret has the exact shape a Proton client generates
    there (a token: 64 hexadecimal characters; a share or node passphrase: 32 bytes in base64,
    44 characters; a hash key: that, or 32 bytes; a name being renamed: the name the caller saw,
    one Linux can hold), and only if made by the one key that signs it there: the file's own key
    for a content key a new revision encrypts under, the folder's own key for a hash key (the
    address key only at a share's root, where the C# SDK signs it). Otherwise the signature reads
    `UnexpectedContent`, `NotByNodeKey`, or `AddressKeyNotNodeKey` when the account's own address
    key made it. What remains is in § Known limits.
  - **Verification keys** are the authenticated keys of the account's own addresses only: an
    address key whose token (of the token shape) is signed by an unlocked user key, or a legacy
    key unlocked by the key passphrase, active, and not flagged compromised (`Flags` bit 1). An
    inactive key, or one that does not unlock, is the server's word alone and verifies nothing.
    The OpenPGP key IDs (not fingerprints) of the inactive and of the compromised keys are kept
    only to name a problem ("a key retired by a password reset and not recovered", "a key
    flagged compromised"): the key ID in a signature is its writer's to choose, so it is a label,
    never a verdict. Only `account.rs` can build such a key (`AuthenticatedPublicKey`), so nothing
    else can be handed to a verification by mistake. No date tolerance either: `CreateTime` is
    the server's to set.
  - **A node is authenticated** if its parent is, and its `NodePassphraseSignature` is valid
    under such a key of the address it names, over a passphrase of the generated shape; the
    root's parent is the share, whose `PassphraseSignature` must be valid the same way. A
    folder's hash key signature must also hold before a name is hashed with it.
    `RemoteNode::chain` carries the result: authenticated, or the first broken link (which node,
    which part, which fault).
  - **Writes** — uploading a file, a new revision, creating a folder, renaming, moving into a
    folder, moving a node — are refused before any request under a broken chain, with an error
    naming the broken link. A rename or a move also needs the current name signed by the account
    and equal to the name the caller saw: the new name reuses its session key. A new revision
    needs the file's `ContentKeyPacketSignature` valid under the file's own key: a content key
    packet needs nothing but a public key to be made. Trash and restore encrypt nothing and stay
    allowed. A refused write is not parked: it fails before any write request, and the sync's
    usual retry schedule (1 minute, doubling up to 1 hour) tries it again, reporting it each
    run, until the chain is sound or the user acts.
  - **Downloads** need the file's chain, its `ContentKeyPacketSignature` and its manifest
    signature (by the account's own keys), before any block is fetched: another user's keys
    (from `keys/all`, the server's word too) and a revision without a signer are refused, by
    `pdrive get` as by the daemon, which never replaces a local file with such content. Unlike a
    new revision, a download also accepts a content key signed by an own authenticated address
    key (older clients signed it so): a download only decrypts, and the manifest, which signs the
    SHA-256 of the *encrypted* blocks, vouches for what is written out. A content key the server
    substituted cannot decrypt the account's blocks, and blocks of its own would need a manifest
    only the account signs. The address-key fallback is dangerous only where pdrive encrypts new
    content under the key (`ContentKeyUse` in `crates/proton/src/drive.rs`).
  - **Reads** never stop: a node that fails a check is listed, synced as read, and reported as a
    warning (`pdrive status`, `ls --long`); a break at the synced folder or above it (the share,
    an ancestor) is reported on the synced folder at every run.
  - **A password reset** retires every key: Drive stays locked until the user recovers the
    previous keys and restores the files on the web. pdrive names each stage and stops; it never
    creates or reactivates a volume (`POST drive/volumes` is not a route, a test keeps it so).
    Reactivated keys come back active and verify like any other.
- **The session** (`crates/proton/src/session.rs`): one process owns it (an exclusive lock), the
  daemon in normal use; refresh tokens are single-use, so a new pair is saved before it is used.
  The key passphrase is stored rather than the unlocked keys: it unlocks all of them, survives the
  addition of a key, and is what the official CLI stores. It lives in the Secret Service
  (`crates/pdrive/src/secret_store.rs`); an imported session file serves the real-account tests
  only, and always confines writes to the test folder.
- **Sign-in** (`crates/proton/src/account/login.rs`): a typed state machine; nothing is retried
  behind the user's back, a failure revokes the half-open session, a human verification gets one
  replay. `ClientUID`, the identifier on pdrive's upload drafts, survives restarts and new sign-ins
  of the same account, otherwise a draft left by an interrupted upload would block its name.

## Security

- Secrets live only in wiped memory, in types without `Debug`/`Display`; HTTP errors never copy
  headers or bodies; texts from the server are bounded and stripped of control characters before
  display.
- The state database is 0600 (file names in clear, as on disk), `.pdrive/tmp/` 0700, the socket
  reserved to the user.
- TLS through rustls with bundled webpki roots; no certificate pinning, which a third-party client
  does not need.
- The binary talks only to `https://drive-api.proton.me/` and to block storage URLs under
  `https://…proton.me/`; redirects are never followed. `PDRIVE_API_URL` is accepted only on
  `127.0.0.1`, for tests, and then the keyring only on the private bus the test names.

## Known limits, open risks, scope

### Known limits

- **Memory grows with the tree**: about 2.4 KiB of heap per unchanged entry during a run and
  4.2 KiB during a first download, the largest items being reconciliation and the validation of
  `synced`. No scale target is set; `crates/pdrive/tests/scale.rs` measures it.
- **Very large files**: the extended attributes are limited to 65,535 bytes, and the list of block
  sizes grows in them; beyond roughly 30 GiB an upload could be refused at commit (draft deleted,
  error reported, nothing lost) instead of up front.
- **A draft left by an interrupted upload** is deleted only by the next upload of the same name.
  If the local file is gone by then, the draft stays in Proton Drive, invisible, until the server
  removes it; whether and when the server does so is not known.
- **Unreadable but writable folders** (`-wx`): a file the user moves into one disappears from the
  observation while its old folder is complete; it would go to Proton's trash (recoverable).
- **The precondition-to-rename window** is not closed (a file replaced then is moved into place,
  nothing lost); an application writing to an open file after the exchange writes into the
  moved-out version; a file modified during an upload and reset to its original date and size is
  not uploaded again; a downloaded file's `mtime` is the time it was written.
- Remote nodes deeper than 64 folders under the synced root stay "being checked".
- Nested exclusions stay as they are; an excluded folder whose ancestor is missing from the mirror
  without proof is treated as an orphan (frozen), and its local place is not reserved meanwhile.
- **Content not signed by the account's current keys is read-only**: unsigned legacy nodes, and
  content signed by a key a password reset retired and that was not recovered, are listed and
  reported, but nothing is written under them and their files are not downloaded. Content signed
  by collaborators (another user's keys) is refused the same way; pdrive does not sync shared
  folders. A file whose content key an older client signed with the address key downloads, but
  gets no new revision from pdrive (the local edit is reported, never uploaded over it).
- **Folders created by older mobile clients are read-only for writes in them**, by decision.
  Older iOS and Android clients signed every folder's hash key with the address key
  (`driveCrypto.ts:524-529` in the JS SDK); below the root pdrive accepts only the folder's own
  key, so nothing is created, renamed or moved directly in such a folder (its subfolders and
  its files' new revisions are not affected), reported as `AddressKeyNotNodeKey`. Accepting the
  address key there for a passphrase-shaped hash key would be safe from the manifest
  transplant, but no current data needs it; it will be reconsidered if users hit it.
- **Signatures without context** (§ Talking to Proton): the shape checks leave a few
  transplants open, each needing a signature by the account over data of the very shape
  expected. A name being renamed or moved: a short UTF-8 text (no `/`, at most 255 bytes) the
  address key signed in clear elsewhere, wrapped by the server in a name message of its own,
  would pass if it is the name in pdrive's mirror; no source of such a text is known. The
  protocol makes a rename reuse the name's session key, so the server would read the new name
  of that one node (never content, nor other names). The hash key at the root of a share: the address
  key is accepted there, and a manifest's 32 bytes have the C# hash key's shape, so the server
  could know the root's hash key and test guessed names against the root's name hashes. A
  passphrase or token: only data the account signed with that exact shape, which no Proton
  application is known to sign in clear. These are weaknesses of the protocol that the official
  clients share (they check signatures without shape and only report them).
- Not seen on the real server yet: a human verification (9001) at sign-in and a two-password
  account; the fake server follows the official code.

### Open risks

- **Crypto v2** will break clients that only implement today's model; the change is confined to
  `crates/proton/src/{crypto.rs,drive*}`, to be ported from the SDK when Proton publishes it.
- **`proton-rpgp` breaks its API on minor versions**: it is pinned, bumped deliberately.
- **Undocumented server checks**: the fake server is stricter than the real one where unsure; every
  discrepancy found live becomes a fake-server rule and an offline test.

### Out of scope

On-demand files (FUSE), sharing, photos, devices ("Computers"), LAN sync, several synced folders or
accounts, volumes shared with the user, Proton Docs/Sheets (ignored and reported), FIDO2 security
keys, SSO and browser sign-in, resuming a transfer mid-file, bandwidth limiting, a tray icon and
Nautilus emblems (the `filestatus` request is the one they would use), distribution packages.

## Design sources

Ideas taken from other systems, cited where they are used above:

- **The official Proton Drive Windows client's sync engine**
  ([`ProtonDriveApps/windows-drive`, `sync/cs/src/`](https://github.com/ProtonDriveApps/windows-drive/tree/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src),
  GPL-3.0: ideas only, no code copied). Taken: a pure engine behind ports; three persisted states
  and a disposable plan; events as hints and enumeration as truth; deletions inferred cautiously and
  sent to a trash on both sides; preconditions re-checked before each operation; temporary file then
  rename; the conflict policy — the remote wins, the loser is kept, an edit or a move beats a
  deletion, pseudo-conflicts absorbed — and its name-collision winner rule
  ([`NameClashConflictResolutionPipeline.cs`](https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Engine/ConflictResolution/NameClashConflictResolutionPipeline.cs#L56-L105));
  failures pruning only their dependents. Deliberate deviations: one database instead of three, sum
  types instead of status flags, a merge by content on first sync (the Windows client refuses two
  non-empty sides), an explicit excluded state (its exclusion filter turns an exclusion into a
  deletion), exact case-sensitive names, a mass-deletion threshold (it has none), cleanup of
  temporaries at startup, no parallel transfers.
- **"Rewriting the heart of our sync engine"** (Dropbox, 2020,
  https://dropbox.tech/infrastructure/rewriting-the-heart-of-our-sync-engine) and **"Testing sync at
  Dropbox"** (Dropbox, 2020, https://dropbox.tech/infrastructure/-testing-our-new-sync-engine): the
  three-tree model (remote, local, synced, converging to one state) and the seeded randomized
  planner tests that shrink a failing input (CanopyCheck), used by
  `crates/engine/tests/properties.rs`.
- **A community Linux client's bug registry**
  ([`narrrl/proton-drive-linux`, `docs/BUGS.md`](https://github.com/narrrl/proton-drive-linux/blob/9b541899eff303029acf423d061cc2cf222ae1a1/docs/BUGS.md)):
  real failures that shaped the rules above. Code comments cite its entries by number:

  | Entry | What broke | Rule here |
  | --- | --- | --- |
  | B55, B196, B217, B221 | an incomplete scan or listing read as deletions | complete-or-`Unknown` scan; `Unknown` freezes |
  | B212 | undecryptable nodes omitted by the SDK, then deleted locally | an undecryptable node is returned, never omitted |
  | B54 | an empty mount point emptied the remote | root guard: empty while `synced` is not |
  | B197 | adding an exclusion trashed the remote copy | an exclusion never deletes remotely |
  | B211, B214, B18 | a folder deletion took unsynced content with it | trash a folder only if its subtree is unchanged and known |
  | B249 | an upload from a stale plan overwrote another device's revision | revisions only on top of the expected one |
  | B40 | a torn upload recorded as synced | record the file as read, detect torn reads |
  | B25, B16, B113 | modification times taken for content identity | revision + SHA-1, never mtime |
  | B248 | same name and size adopted without comparing content | merge only on equal SHA-1 |
  | B229 | `synchronous=NORMAL` lost committed work | `synchronous=FULL` |
  | B216 | a damaged database recreated empty | refuse, never repair silently |
  | B215 | a remote name with `/` or `..` escaped the folder | invalid remote names frozen |
  | B251 | two machines made the same conflicted-copy name | host name in the copy name |
  | B36 | NFC/NFD or case folding is a collision | byte-exact names |
  | B46, B121 | a rename right after a move refused | send the server's fresh name hash; move and rename in one request |
  | B84, B85 | a short block silently truncated a file | verify every block and the total before publishing |
  | B287 | a new `ClientUID` per start left drafts blocking names | persistent `ClientUID` |
  | B95 | real `*.tmp` files ignored forever | no heuristic ignore list |
  | B2 | a deletion with no trace | an audit line per destructive action |
  | B19 | the client's own cleanup read as the user's deletion | places vacated by pdrive are marked set aside or vacant |
  | B118 | a node just written not yet in its folder's listing | a listing never proves an absence; re-reads wait |

## Dependency policy

Each dependency is justified by a comment next to it in the `Cargo.toml` that introduces it; that
comment is the list. The global choices:

- **No async runtime, no tokio.** The daemon is a few threads that communicate through
  `std::sync::mpsc`, and HTTP is blocking. The useful parallelism is low (one transfer at a time, a
  poll every 30 s), and blocking code is simpler to read, test and debug. This excludes `reqwest`,
  and `zbus`-based keyring crates.
- **No `unsafe` on our side** (`unsafe_code = "forbid"`): where a system call or a signal handler
  needs it, a small, sound crate does it (`rustix`, `signal-hook`, `peak_alloc` in tests).
- **Prefer what is already in the tree**: many crates are declared at the version that Proton's
  crates already pull in, so nothing new is compiled. Add a dependency only when the work needs it.
- **Proton's crypto comes from the official repository**, `ProtonMail/proton-crypto-rs`, pinned by
  `rev`; never the `proton-*` crates of crates.io, republished by a third party. Proton's own cargo
  registry (`sparse+https://rust-registry.proton.me/index/`) publishes newer versions; switching to
  it means declaring it in `.cargo/config.toml` (`[registries.proton] index = "…"`), replacing
  `git = …, rev = …` with `version = "=X.Y.Z", registry = "proton"`, and re-reading the
  `Cargo.lock` diff.
- **`Cargo.lock` is versioned** and every build in the gate is `--locked`: no version changes
  without a reviewed diff.

Rejected, with their reasons:

| Crate | Why not |
| --- | --- |
| `tokio`, `reqwest` | An async runtime the workload does not need. |
| `jiff` (or any date library) | The API's two date formats are fixed and in UTC (`crates/proton/src/time.rs`), and the local zone is read from the `TZif` file directly (`crates/pdrive/src/local_time.rs`). |
| `notify` | An abstraction over platforms pdrive does not target. |
| `inotify` | `rustix` already wraps the same calls: one dependency fewer. |
| `trash` | The XDG trash specification fits in a few hundred lines, and pdrive must control the case of a synced folder on another file system. |
| `tracing` | The daemon writes to stderr with `sd-daemon` level prefixes, which journald understands. |
| `sd-notify` | `READY=1` and `STOPPING=1` are one datagram each, sent with the standard library. |
| `rpassword` | `rustix::termios` turns echo off, and input that is not a terminal (tests) is read as is. |
| `keyring-core` | A cross-platform abstraction for a single store on a single platform. |
| `proton-sdk`, `proton-drive-rs` | See [Talking to Proton](#talking-to-proton). |

## Building and testing

```sh
cargo build --release      # target/release/pdrive
./gate.sh                  # formatting, conformity, clippy -D warnings, build, all the tests
```

`./gate.sh` must be green before any commit; never weaken a test, a lint rule or a counter to get
there. CI runs the same gate (`.github/workflows/gate.yml`). Nothing in the gate touches the
network, the real keyring or the home folder: temporary folders, the fake server, in-memory stores.

The gate runs the tests with `TMPDIR` pointing to a fresh folder on a tmpfs (`$XDG_RUNTIME_DIR`,
otherwise `/dev/shm`, whichever first has 1 GiB and 200,000 inodes free and is not mounted
`noexec`), removed when the gate ends, even on failure; without one it runs them on the default
`TMPDIR` and says so. The tests open SQLite databases with `synchronous=FULL` in
temporary folders: on a disk every flush is real and the test step takes minutes, on a tmpfs about
one and a half. A tmpfs is a file system of the kernel, not a simulation: the same VFS and system
calls (`renameat2` with `RENAME_NOREPLACE` and `RENAME_EXCHANGE`, `statx`, inotify, hard links),
so the code under test runs unchanged. What differs is not what the gate tests: a flush costs
nothing (no test can check durability without cutting the power) and inode numbers are allocated
differently. Behaviour on a disk file system is left to the [live tests](#tests-on-a-real-account).

The test layers, from the inside out:

- **Engine scenarios** (`crates/engine/tests/`): an in-memory world with a strict executor that
  fails on any violated precondition; each scenario runs its plan until rest (both sides equal,
  nothing lost, one more cycle does nothing). The interruption suites stop each plan after every
  action, fail each action, and crash between an effect and its row.
- **Seeded properties** (`crates/engine/tests/properties.rs`, CanopyCheck-style, see
  [Design sources](#design-sources)): random synced trees perturbed on both sides, run to rest under
  failures and crashes; checked: termination, convergence, no loss, determinism and idempotence,
  nothing deleted that an incomplete observation hides, the mass-deletion thresholds, and that an
  exclusion deletes nothing. The gate fixes the seed and the case count; `PROPTEST_CASES` and
  `PROPTEST_RNG_SEED` (passed with `cargo --config 'env.…'`) set a longer campaign. A failure found
  by a campaign becomes a named test in `found_by_properties.rs`.
- **Crash injection** (`crates/pdrive/tests/sync_crash.rs`): the real orchestrator and SQLite
  database over `MemoryFs`/`MemoryDrive`, interrupted at every boundary of every action, reopened,
  recovered, run to rest; the same invariants plus "no content twice" and an empty journal.
  `PDRIVE_CRASH_CASES`/`PDRIVE_CRASH_SEED` set a campaign.
- **Remote events** (`crates/pdrive/tests/remote_events.rs`, `remote_events_model.rs`): scenarios,
  and a model test of random remote histories under random stream and read faults, checking that
  the mirror converges to the server's tree and that nothing reaches the local trash without a
  remote deletion. `PDRIVE_EVENTS_CASES`/`PDRIVE_EVENTS_SEED` set a campaign.
- **The fake server** (`fake-proton`): real HTTP, never decrypts anything, answers in the real
  shapes, **stricter than the real server where there is doubt**; each rule cites its source and
  certainty (`[V]` official code, `[R]` reported, `[O]` observed live, `[S]` assumed, then
  stricter). It builds its accounts with `proton-rpgp` directly, and `inspect_node`/`inspect_file`
  decrypt what pdrive wrote without pdrive's `crypto` module: two implementations checking each
  other. Official test vectors are in `crates/proton/tests/fixtures/` (MIT, with their licenses).
- **End to end**: the binary as a process against the fake server, `HOME` and `XDG_*` in temporary
  folders; the remote tree is checked by decrypting the fake server's state without pdrive.
  `tests/local_fs.rs` holds `DiskFs` and `MemoryFs` to one contract; `download_memory.rs` and
  `upload_memory.rs` bound a transfer's heap with a counting allocator, deterministically.
- **Large volumes** (`crates/pdrive/tests/scale.rs`, ignored, run in release):
  `cargo test --release -p pdrive --test scale -- --ignored --nocapture --test-threads=1`
  (`PDRIVE_SCALE_TOP` sets the size).

### Tests that launch system programs

- `crates/pdrive/tests/login.rs` and `first_run.rs` start a private `dbus-daemon` (no services
  directory: nothing can be activated) and a `gnome-keyring-daemon --unlock` in a temporary folder,
  and use `busctl` and `secret-tool` (`tests/common/mod.rs`). The other binary tests point
  `DBUS_SESSION_BUS_ADDRESS` to a nonexistent bus and `HOME` to a folder that cannot be created, so
  no test reaches the developer's keyring or home.
- `crates/pdrive/tests/omarchy_plugin.rs`: its last two tests load the real `Panel.qml` in
  Quickshell (`qs`, off-screen) against a private copy of Omarchy's shell components, which they
  need from `/usr/share/omarchy/shell`. They are ignored by default; `./gate.sh` runs them where Omarchy
  is installed and says it skips them elsewhere, so the gate is green on other distributions and in
  CI.

### Commands cited in the documents

`crates/pdrive/tests/first_run.rs` walks through steps 1 to 5 of [`first-run.md`](first-run.md)
against the fake server and the private keyring, then checks that **every `pdrive` command cited**
in `README.md`, `CHANGELOG.md`, `docs/USER_GUIDE.md`, this guide, `docs/first-run.md` and
`packaging/omarchy-plugin/README.md` was run with the same subcommand and options. A command added
to a document without being added to the test fails the gate.

## Tests on a real account

The tests against a real Proton account are `#[ignore]`d, outside the gate, and run by hand. They
risk a real account: a client that hammers the service, or signs in repeatedly, gets its account
rate-limited, challenged or blocked. The rules:

- **An imported session, never a password sign-in.** The session file (the go-proton-api/rclone
  format, passed as `PDRIVE_LIVE_SESSION`) is rewritten atomically at every refresh, before the new
  tokens are used. If a refresh is refused, stop: the session may be lost.
- **Writes only in `proton-drive-linux-tests/`** at the root of "My files". With an imported
  session, `DriveClient` refuses any write whose target is not strictly under that folder, checked
  first on the caller's view and then on the chain of parents re-read from the server
  (`crates/proton/src/sandbox.rs`); downloads too. Listing the root's names and metadata is allowed.
  A daemon under test syncs only that folder (`pdrive init --remote /proton-drive-linux-tests`).
- **Never empty a trash, never touch shares, photos, devices, or anything outside Drive**: no
  method exists for it, and the route allowlist refuses it.
- **Never in parallel** (`--test-threads=1`), **once** for the change that needs it, with a few
  small files and an indicative budget of 200 requests; never a load test.
- **Stop at the first 429, 9001, 2028, 401 after a refresh, or unexpected response**, and do not
  retry the same day; carry on against the fake server.
- **Print only counts, types and response shapes**, never a token, a key, a file name of the
  account or the session's content.
- Each test works in a timestamped folder under the test folder and puts it back in the trash.
- Each live test compares the **shape** of the real responses with the fake server's
  (`record_shape`, `compare_shapes`); every discrepancy becomes an `[O]` rule of the fake server and
  an offline test.
- Results go to the implementation notes of the finished work in `done/`.

```sh
cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
    test -p pdrive --test live_daemon -- --ignored --test-threads=1 --nocapture
```

| Test | What it tries |
| --- | --- |
| `pdrive-proton` `live_whoami`, `live_keys`, `live_read` | Session, keys, reading the root (names and metadata only). |
| `pdrive-proton` `live_metadata` | Folders: creation, renaming, moving, trash, restoration. |
| `pdrive-proton` `live_transfer` | Upload and download, new revisions, drafts. |
| `pdrive` `live_cli` | The binary's `mkdir`, `put`, `get`, `ls`, `rm` tools. |
| `pdrive` `live_sync` | `pdrive sync --once`, full scenario. |
| `pdrive` `live_exclude` | Selective sync. |
| `pdrive` `live_daemon` | The daemon at production delays. |

Most have a rehearsal against the fake server in the gate. To look at the test folder with the
imported session: `pdrive ls --long --session-file <file> /proton-drive-linux-tests`.

## Code conventions

The code follows the `rust-developer` skill (linked from `CLAUDE.md`), enforced by the workspace
lints and by `./conformity.sh`. What they do not say:

- **Exceptions to "one error type per fallible function"** — the only ones; any other shared error
  is a defect:
  - **the ports** (`RemoteDrive`, `LocalFs`, `SessionStore`): one error per trait method, defined
    above the trait and returned by each adapter; their variants carry display text where the
    adapter's own type must not cross the port;
  - **a transport layer's errors**, returned by its few entry points that perform the same
    operation: `api::SendError`, `session::RequestError`, the CLI's `RunError`;
  - **the orchestrator's accumulators** `Halt` (why a run stops) and `Effecting` (why an effect did
    not take place), common to the steps of a run because they all stop for the same reasons and
    `attempt` handles them in one place;
  - **the fake server's route helpers**, which return `Result<_, Reply>`: the HTTP response itself;
  - **a wrapped single system call** (`statx_at`, `open_folder`…) returns the kernel's `Errno`, and
    methods of standard traits (`Read`, `Write`) keep their imposed signature. A function that
    chains several calls has its own type, which says which one failed.
- Not exceptions: a classification several errors carry without any function returning it
  (`secret_store::KeyringFailure`), and a domain outcome returned as a value
  (`daemon::ConnectionEnd`, `Waited`, `Next`).
- **Error text is produced only at the boundary**: the CLI's printing, the daemon's log, the
  socket's error reply.
- **Purity and confinement**: `pdrive-engine` performs no I/O and has no production dependency;
  only `crates/proton/src/crypto.rs` imports `proton_rpgp`/`proton_srp` (and `fake-proton`, which
  builds its accounts independently).
- **No wildcard arm on an enum** (`clippy::wildcard_enum_match_arm`, denied for production code
  and tests, never `#[allow]`ed): a variant added later must force a decision at every `match`,
  so each arm names its variants, grouped with `|` when they share a decision. A foreign
  `#[non_exhaustive]` enum keeps a `_` inside the or-pattern, after its known variants.
- **Booleans on the wire are enums in Rust** (`DeletionAllowance`, `PauseState`), serialized as
  `true`/`false`.
- **Test seams compile to nothing** outside `cfg(test)` (`local::DiskStep`), and test-only
  environment variables are honored only with `PDRIVE_API_URL` on the loopback.
- Everything is in English. Comments say why, never what.

## Deploying

From a clone: `cargo install --path crates/pdrive --locked`, the `packaging/pdrive.service` unit in
`~/.config/systemd/user/`, the plugin linked into `~/.config/omarchy/plugins/` (procedure in the
[user guide](USER_GUIDE.md#installation) and in `packaging/omarchy-plugin/README.md`). No package
yet.

The unit is commented in place. In short: `Type=notify` (`READY=1` once the database is open),
`Restart=on-failure` except on exit code 2 (not configured, not signed in, invalid command line),
`TimeoutStopSec=30` (10 s of grace after `SIGTERM`, then the daemon ends wherever it is and the next
start resumes from the intent journal), `WantedBy=default.target`, since a Hyprland session does
not necessarily reach `graphical-session.target`.

Environment variables read by the binary:

| Variable | Usage |
| --- | --- |
| `XDG_STATE_HOME` | State database and locks (`$XDG_STATE_HOME/pdrive/`, otherwise `~/.local/state/pdrive/`). |
| `XDG_DATA_HOME` | The desktop trash (`$XDG_DATA_HOME/Trash`, otherwise `~/.local/share/Trash`). |
| `XDG_RUNTIME_DIR` | The daemon socket (`$XDG_RUNTIME_DIR/pdrive/control.sock`); without it the daemon syncs without a socket. |
| `NOTIFY_SOCKET` | Provided by systemd (`Type=notify`). |
| `PDRIVE_SESSION_FILE` | Imported session (rclone format) instead of the keyring: real-account tests; writes confined to the test folder. |
| `PDRIVE_API_URL` | Tests: the fake server, accepted only on `http://127.0.0.1:<port>/`. |
| `PDRIVE_DAEMON_TIMINGS` | Tests: shortened daemon delays, only with `PDRIVE_API_URL`. |
| `PDRIVE_SYSTEMCTL` | Tests: replaces `systemctl` for `start`/`stop`, only with `PDRIVE_API_URL`. |
| `PDRIVE_TEST_KEYRING_BUS` | Tests: the private bus on which the keyring is allowed against the fake server. |

To measure what a run costs: `pdrive sync --once --stats` and `pdrive daemon --stats` print
request counts, block transfers, events, waits and peak memory, and nothing else.

## Changing the code safely

- **A sync decision**: in `pdrive-engine`, pure, with a scenario and, if it is a general rule, a
  property; the orchestrator only executes the plan.
- **A new side effect**: journal its intent first, check its precondition in the port just before
  it, record its result in one transaction, and add it to the crash-injection scenarios.
- **Anything that deletes**: it goes to a trash. If it truly must delete pdrive's own file, it is a
  new entry in `tests/no_deletion.rs`, with its reason.
- **One more Proton route**: the allowlist in `crates/proton/src/api.rs` with its effect, the fake
  server's rule with its source, and the [`docs/protocol/`](protocol/) page that justifies it.
- **A schema change**: bump `SCHEMA_VERSION`; there are no migrations before the first release.
- **A CLI command or output**: `Command` in `crates/pdrive/src/lib.rs`, its end-to-end test, the
  [user guide](USER_GUIDE.md), `tests/first_run.rs` if a document cites it, and
  [`CHANGELOG.md`](../CHANGELOG.md) for anything a user can see.
- **A decision or invariant** described here: update this guide in the same commit.
