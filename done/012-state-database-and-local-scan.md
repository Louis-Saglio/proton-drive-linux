# 012 — SQLite state database and local scan

Depends on: 010

## Objective

Persist the synced state, the remote mirror and the intent journal in SQLite with safe
transactions, and observe the local folder completely and honestly (present / proven absent /
unknown).

## Context

- `ARCHITECTURE.md` § 5 (schema), § 6.1–6.2, § 7.1, § 9.
- Note 12 § 4.1 (B55, B196, B217, B221: incomplete scans read as deletions), B229
  (`synchronous=FULL`), B216 (never silently recreate a damaged database).

## Work

1. `state` module in `pdrive`: opening (`$XDG_STATE_HOME/pdrive/state.db`, 0600, WAL,
   `synchronous=FULL`, `foreign_keys=ON`), `flock` instance lock, § 5 schema created on opening
   (a different schema version → explicit error asking for `pdrive reset`, never a silent
   deletion), reading/writing the tables, explicit transactions, conversion to and from the types
   of `pdrive-engine`.
2. `local::scan` module: walk the root without following links and without crossing into another
   file system; for each entry: type, `dev`/`ino`, `nlink`, size, `mtime_ns`, `ctime`; non-UTF-8
   names and special types reported as inapplicable; unreadable folder → `Unknown(reason)` for its
   subtree only; unreadable root → error; `.pdrive/` ignored; SHA-1 computed on demand as a stream
   (only if the quick signature has changed).
3. Root marker `.pdrive/root-id` (random identifier recorded in `settings`) and root identity
   check (guard § 6.7).

## Acceptance criteria

- Tests (temporary folders): round trip of each table; rolled-back transaction → nothing written;
  two simultaneous openings → the second fails on the lock; database with a different schema →
  explicit error, database intact.
- Scan: tree with a symbolic link, a FIFO, a non-UTF-8 name, a folder without read permission
  (`chmod 000`) → each case classified correctly, the unreadable folder is `Unknown` and the rest
  is `Complete`; renaming a file between two scans → same `ino`.
- Scan of 50,000 files (generated in a "slow" test, `#[ignore]` if > 10 s): duration and memory
  noted.
- `./gate.sh` green.

## Affected files

`crates/pdrive/Cargo.toml` (rusqlite, rustix), `crates/pdrive/src/{state.rs,local/scan.rs}`.

## Inherited from ticket 010

- Types to persist and to produce: those of `pdrive_engine::model`. `synced` row of a file:
  either bound (`LocalFileBinding::Bound`: `dev`, `ino`, size, `mtime` in seconds **and**
  nanoseconds), or **set aside** (`SetAside`, without local identity); `sha1`, `revision_id`.
- Contract of `LocalObservation::new`: entries **in preorder** (parent before children), the root
  is not an entry (unreadable root → scan error), `.pdrive` at the root never listed, non-UTF-8
  names as `LocalName::NotUtf8`, special types and mount points as `Unsupported`, unreadable
  folder as `Folder(Unknown(reason))` without its children, `HardLinks::Multiple` if `nlink > 1`.
  SHA-1: computed when the signature differs from that of `synced` for the same inode **or** when
  the previous plan asked for it (`Plan::hash_requests`, path and expected state); otherwise
  `None` (the engine asks for what it lacks).
- `RemoteObservation::new(root, nodes, gone)`: each gone node carries its proof (`RemoteGone`); a
  node that is absent without proof is never a deletion.

## Implementation notes

### Done

- **`crates/pdrive/src/state.rs`**: `StateDb::open(folder)` — folder 0700, non-blocking `flock`
  lock on `lock` taken before anything else (`Locked` for a second instance), `state.db` created
  0600 by us (SQLite's `-wal`/`-shm` take this mode, tested), then read-only reading of
  `application_id` ("pdrv"), `user_version` (`SCHEMA_VERSION` = 1) and `quick_check`: empty file →
  schema created in a transaction; other version → `SchemaMismatch` (message asking for
  `pdrive reset`); other application → `NotPdrive`; corrupted file → `Damaged`; in all three
  cases, the database stays **byte for byte** what it was (tested, including overwritten pages).
  Then WAL, `synchronous=FULL`, `foreign_keys=ON`, each one re-read. `state_directory` (XDG,
  pure). Writes through `StateTransaction` (`BEGIN IMMEDIATE`, nothing written without `commit`).
  Tables `settings`, `synced`, `remote_node`, `volume_state`, `intent` (+ `intent_local`,
  `intent_remote`), `STRICT`, with the shape of each kind of row as a `CHECK`; conversions to and
  from `pdrive_engine` (`SyncedTree` validated on load, `remote_observation` pure).
- **`crates/pdrive/src/local/scan.rs`** (`local.rs` becomes `local/mod.rs`): `scan(root,
  &HashPolicy)` by descriptors and `statx`, without following links, without crossing mounts
  (`dev` or `STATX_ATTR_MOUNT_ROOT`), entries in preorder, `.pdrive` ignored at the root only,
  non-UTF-8 names, links, FIFOs, sockets, devices classified; unreadable folder → `Unknown` for
  itself alone; root missing / not a folder / unreadable → error. SHA-1 as a stream according to
  the rule of ticket 010 (signature different from `synced` for the same inode, or plan request).
  `create_root_marker` (`.pdrive/root-id`, 128 bits, `O_EXCL`, `fsync`); marker and root identity
  read through the scan descriptor → `LocalScan::root_state()` for `check_roots`.
- Tests: `tests/state.rs` (12: round trip of each table and after reopening, rewriting, deletion,
  ids never reused, constraints, inconsistent state reported and intact, abandoned transaction,
  intents, mirror conversion, lock, schema version, other application, arbitrary file, damaged
  pages), `tests/scan.rs` (8: each kind of entry, `chmod 000` and `r--` → `Unknown` only, rename →
  same inode, on-demand hashing, large file as a stream, unreadable file reported, roots in error,
  marker and guard, deep tree, **race**), `tests/scan_large.rs`, unit tests (classification, inode
  seen twice, `.pdrive`).

### Choices

- **A snapshot or nothing.** While writing the scan, a real risk appeared: a file moved during the
  scan from a folder not yet read to a folder already read is in no list, and the engine would
  read it as deleted (its synced folder is `Complete`) → Proton trash, then re-upload as a new
  file. Fix: each folder is kept only if it did not change while being read, and **at the end,
  each folder read is re-examined** (identity, `mtime`, `ctime`): if they are all unchanged, there
  is an instant at which the whole tree was exactly the observation. Otherwise the tree is walked
  again (3 times, hashes cached), then `ScanError::KeptChanging`: never a torn observation. The
  race test (a file that goes back and forth between two folders during 200 scans) **kills the
  mutant** without the final check (file lost from the first burst) and passes with it (≈ 100
  snapshots, ≈ 100 refusals, over 4 runs). This relies on the precision of folder timestamps:
  recent kernels (≥ 6.13, here 7.2) give a fine `ctime` after a read by `statx` ("multigrain"
  timestamps of ext4, xfs, btrfs, tmpfs); on an old kernel, two changes within the same clock tick
  can escape the check.
- Tables **deferred to the ticket that fills them** (YAGNI, their shape depends on its decisions):
  `audit` (013), `retry` (014), `remote_dirty`/`folder_scan` (015), `exclusion` (019, already
  planned). Each increments `SCHEMA_VERSION`; tickets updated.
- `remote_node.state` becomes `presence`: `active` or the `RemoteGone` verdict (`trashed`,
  `left_scope`, `confirmed_absent`) — the proof of deletion that the engine requires node by node
  (contract of ticket 011). The decrypted name is kept as is even if inapplicable (to show it),
  `NULL` if undecryptable. `volume_state.mode` = the engine's `RemoteMode` (no `Stopped`: that is
  a daemon state).
- `intent`: kind of action, ordered local paths and remote links (`add_intent_link` for the draft
  of an upload), and for a conflicted copy the copy, the expected identity and the set-aside row
  (without a foreign key; `AUTOINCREMENT` guarantees that an id is never reused).
- Proton identifiers revalidated on load (`pdrive_proton::ids`), `u64` stored bit for bit
  (`cast_signed`/`cast_unsigned`), local paths as text joined by `/` (names do not contain any).
- Dependencies: `rusqlite` 0.43 (`bundled`, no default features), `sha1` and `getrandom` (same
  versions as `pdrive-proton`), `peak_alloc` in dev; `pdrive` now depends on `pdrive-engine`.
  Modules `state` and `local` are public (tested from `tests/`).

### Measurements

Scan of 50,000 files (10 × 25 folders × 200 files, unoptimized test build): generation 0.9 s,
**scan 0.2 s**, **148 bytes per entry** kept (7.1 MiB), **peak of 13.1 MiB** (1 MiB hash buffer
included). Under 10 s: the test stays in the gate (bounds: 300 B per entry, 48 MiB, 10 s).

### Known limitations

- A file the user moves into a writable but unreadable folder (`-wx`) disappears from the view
  while its old folder is `Complete`: it is read as deleted (Proton trash, recoverable). Noted in
  ARCHITECTURE § 7.1; not handled (case never encountered).
- A tree deeper than the descriptor limit (≈ 1,000 levels): the folders beyond it are `Unknown`
  ("Too many open files"), honestly.
- `KeptChanging` on a tree under continuous activity: the caller retries (014, 017); the daemon's
  partial rescan will have to follow the same rule (recorded in ticket 017).
- `pdrive reset` does not exist yet: the open errors suggest it; ticket 018 says it will have to
  move an unreadable database aside, never delete it.
- No live test: this ticket does not talk to the server.
