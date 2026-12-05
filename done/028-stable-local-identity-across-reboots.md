# 028 — Local identity must survive a reboot (no persisted `st_dev`)

Depends on: 027

## Problem

The local identity of the root and of every synced node is `(st_dev, st_ino)` (`LocalIdentity`,
`crates/engine/src/model.rs`), and both numbers are persisted: `settings.local_root_device` /
`local_root_inode`, `synced.local_device` / `local_inode`, `intent` (`copy_device` /
`copy_inode`).

`st_dev` is not stable across boots. On btrfs, every subvolume gets an anonymous device number
allocated at mount time, so the same subvolume can come back with another number after a reboot
(seen on a real machine: the `@home` subvolume went from device 54 to 57; the root's inode stayed
the same). Other setups do the same (device-mapper/LVM minor numbers, USB disks, NFS).

Effect after the first reboot following `pdrive` setup: the root guard sees a different identity
and stops with `the local folder was replaced by another folder` (`RootProblem::LocalRootReplaced`).
`pdrive reset` lifts it, but it comes back at every boot. And if only the root check were relaxed,
every `synced` row would still carry the old device: no local node would pair with its row any
more (rename detection by identity, § 6 of ARCHITECTURE), which would turn into conflict copies,
re-uploads or deletions.

## What to do

Stop persisting and comparing the device number across runs. Within one run, the device is still
needed and stays as it is: it is how `pdrive` keeps to the root's file system (nodes on another
file system, including nested btrfs subvolumes, are excluded; `local/fs.rs` compares each node's
device with the root's live device). Because of that exclusion, every node `pdrive` syncs is on
the root's file system, so the inode alone identifies it among them.

- The persisted identity of a synced node, of the root and of the intent journal becomes the inode
  only. Choose the shape that fits the `rust-developer` skill (for example a `LocalInode` wrapper
  for what is persisted and compared across runs, the live `(device, inode)` kept where a run
  checks that a node is on the root's file system). Do not leave a `device` field that is
  persisted but meant to be ignored.
- The root guard: identity = root inode + `.pdrive/root-id` marker. The marker already catches a
  recreated folder and an unmounted mount point; the inode still catches a copy restored at the
  same path.
- Everything that compares a scanned node to a persisted row (pairing, the read-stability checks
  of § 6.x, the intent journal's expected identity, `daemon/echo.rs`, exclusion) compares inodes.
  Checks within a single run that the device did not change (e.g. "same file before and after the
  read") may keep the device; say in the notes which ones you kept and why.
- Schema: bump `SCHEMA_VERSION`. No migration (CLAUDE.md): an older database is handled by the
  existing path for a state database that cannot be read, which must still move it aside and never
  delete it. Check that this path gives a clear status and that `pdrive reset` recovers from it.
- Update ARCHITECTURE.md in the same commit (§ 5 tables, § 6 pairing and guards, § 6.7), with the
  reason: `st_dev` is not stable across boots.

## Tests

- Engine (pure): the root guard accepts the same inode + marker whatever the device was; still
  refuses a different inode, a missing marker, a different marker, an emptied root.
- `pdrive` crate: a test that simulates a reboot. Sync a small tree, then reopen the state with
  the root and the nodes reported under another device number (through the existing local
  file-system seam, `local/memory.rs`, or a test hook on the device read; do not mount anything,
  no `sudo`). Expected: no root problem, every node pairs with its row, a renamed file is detected
  as a rename (one remote move, no upload, no trash), nothing is uploaded or deleted for unchanged
  files.
- A node on another file system (different live device than the root) is still excluded.
- The full gate (`./gate.sh`) green, conformity counters at zero.

No live test is needed for this ticket (no new remote call).

## Implementation notes

### What was done

- **Engine** (`model.rs`): `LocalIdentity { device, inode }` is replaced by `LocalInode(u64)`,
  the identity of a node across renames, moves **and runs**. Every engine type that carried a local
  identity (`LocalFileState`, `LocalFolderBinding::Bound`, `LocalExpectation::Folder`,
  `LocalEntry::identity`, `RecordKind`, `Action::CreateRemoteFolder`, `Excludable`, `Removal`, the
  root guard's `LocalRootRecord` / `LocalRootState`) now holds the inode only: there is no `device`
  field anywhere that would be persisted and ignored. The field names (`identity`) are kept; the
  type says what it is.
- **Observer** (`local/scan.rs`): `Facts::identity` is a `LiveIdentity { device: DeviceNumber,
  inode: LocalInode }`, crate-private and never recorded. Only its inode reaches the engine, the
  state database, the root guard, `FoundAlong` and `root_identity` (what `init` and `reset`
  record).
- **Root guard**: identity = root inode + `.pdrive/root-id` marker. `check_roots` itself is
  unchanged (it compares what it is given; the inputs lost the device).
- **State** (`state.rs`): `SCHEMA_VERSION` 7 → 8; columns `settings.local_root_device`,
  `synced.local_device`, `intent.copy_device` removed; the unique index on folders is on
  `local_inode` alone; a folder row is `Bound` iff its inode is present.
- **A mount point's inode** (found along the way): without the device, the inode a mount point has
  in its own file system could equal an inode of the root's file system. Such an entry
  (`UnsupportedKind::OtherFileSystem`, including a bind mount's root) is now exempt from the
  "only hard-linked files share an inode" check of `LocalObservation::new`, and from the scan's
  "an inode met twice means something moved" check; it was and stays never paired. Before, a
  bind mount of a folder of the tree inside the tree (same device, same inode) already made every
  walk fail with `KeptChanging`; it is now just reported as another file system.
- **Effects' preconditions** (`local/fs.rs`, `matches_expectation`): a node matches an expectation
  when it has the expected inode **and** is on the root's file system (the live device of the root
  read at `DiskFs::open`, not a mount root). Used by moves, conflict copies, upload sources, the
  replaced version of a download, trash of a file, and now also the folder of a trash snapshot.
- **Trash** (`local/trash.rs`): its device reads go through the same `scan::device_number` (typed
  `DeviceNumber`), so that the test hook below renumbers them too; `XdgTrash::locate` became
  `pub(crate)` (its only caller is `DiskFs`; a public function cannot take a crate-private type).
- `MemoryFs` lost its constant device; `daemon/echo.rs` compares inodes.
- ARCHITECTURE § 5 (tables, schema 8), § 6.1, § 6.2 (new "Revised in ticket 028" block with the
  reason and the list below), § 6.7 (root guard), § 7.1 and § 11 (`init`) updated; CHANGELOG
  entry under "Fixed".

### Device comparisons kept within a run, and why

All of them compare devices read during the same run (`LiveIdentity` / `DeviceNumber`), never a
recorded one:

- **Keeping to the root's file system**: the scan's classification (`classify`: another device or
  `STATX_ATTR_MOUNT_ROOT` → `OtherFileSystem`), `look_along`, `DiskFs::open_parent` (each folder on
  the way), `DiskFs::observe_folder` (snapshot of a folder to trash), `.pdrive/tmp/` at
  `DiskFs::open`, and `matches_expectation`. This is what makes the inode alone sufficient across
  runs: nothing on another file system is ever synced nor acted upon.
- **"Same node before and after"**: a folder's `Stamp` before/after its listing and at the scan's
  final check, the file being hashed (`hash_file`), the digest cache of one scan, the upload source
  re-examined on its descriptor at the end of its reading (`DiskSource`). These compare two reads a
  few milliseconds apart; keeping the device costs nothing and only makes them stricter.
- **Trash placement** (home trash or `$topdir`, `files/` and `info/` on the right file system):
  unchanged, devices of the moment.
- `local/watch.rs` (which folders to watch) compares `metadata.dev()` values read at the same
  moment; untouched.

### Older databases

A schema-7 database is refused at opening by the existing path (`SchemaMismatch`: "has schema
version 7, this pdrive needs version 8; it was left untouched: run `pdrive reset` to start over
from a merge of both sides (nothing is deleted)"; the daemon logs it and exits). `pdrive reset`
moves it aside (`state.db.<stamp>.bak`, never deleted) and carries its settings over: they are
read with the new query, which does not name the removed column, so a schema-7 `settings` row
still loads. `reset` then re-records the root's inode and merges. Test:
`a_schema_7_database_is_refused_then_set_aside_with_its_settings` (`tests/state.rs`, a hand-built
schema-7 file with device columns: refused byte for byte intact, set aside identical, settings
salvaged, new state empty). The existing end-to-end test of `reset` on another schema version
(`cli_status.rs`) still passes.

### Tests added

- Engine: `the_root_is_its_inode_and_its_marker_whatever_the_device` (`tests/guards.rs`: accepted
  with the same inode and marker; refused for another inode, a missing marker, a foreign marker,
  an emptied root); `a_mount_point_may_have_the_inode_of_an_entry_of_the_root_file_system`
  (`model.rs`).
- `pdrive`: `a_reboot_that_renumbers_the_file_system_changes_nothing` (`sync/mod.rs`, unit test):
  the real disk (`DiskFs`, a temporary folder), the memory drive and the real state database. A
  small tree is synced (3 uploads); then a thread-local test hook
  (`scan::shift_devices_on_this_thread`, compiled in unit tests only, like `fail_on_this_thread`)
  adds 1000 to every device number pdrive reads (scan, effects, trash): the reboot. Result: no root problem, no effect at
  all, remote tree unchanged; then a file renamed and a folder moved locally give exactly two
  remote moves (no upload, no trash, the XDG trash never created); another renumbering later:
  nothing again. `a_mount_point_is_never_taken_for_an_inode_met_twice` (`scan.rs`: a mount on
  another device and a bind mount with inodes of the tree are `OtherFileSystem`, not "moved");
  `an_expectation_holds_on_the_root_file_system_only` (`fs.rs`: same inode on another device or at
  a mount root is refused). The existing classification test still checks that a node on another
  device is `OtherFileSystem`.
- Gate: `./gate.sh` green (formatting, the three conformity counters at 0, clippy `-D warnings`,
  build, 760 workspace tests passed, plus the 2 Omarchy plugin tests). No live test (none needed:
  no new remote call).

### Limits

- The reboot is simulated by renumbering what pdrive reads (no mount, no `sudo`); the real
  scenario (a btrfs subvolume renumbered by a reboot) was not reproduced on a machine.
- A `TrashExpectation` snapshot records an unsupported entry below the folder (a link, a FIFO, a
  mount point) by its inode; for a mount point that is an inode of another file system, so a
  mount point replaced, between the scan and the trash, by another one whose root has the same
  inode number would not be noticed. The folder is still refused if anything else changed, and a
  trash rename never crosses file systems (`EXDEV`); the observation carries no device to do better
  without bringing the device back into the engine.
- Inode reuse within the root's file system after a deletion is unchanged by this ticket: it was
  already the case with `(dev, ino)` (same device), and is handled as before (type check,
  signature, SHA-1).
