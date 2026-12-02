# 013 — Local executor: atomic writes, XDG trash, conflicted copies

Depends on: 012

## Objective

Apply the plan's local actions to disk without ever losing data: atomic publication of a download,
replacement of a version with no race window, conflicted copies, deletions to the XDG trash.

## Context

- `ARCHITECTURE.md` § 8 (preconditions, atomic writes, trashes), § 9 (cleanup at startup).
- Note 07 § 7.4 (download in the Windows client: hidden temporary file, rename without replacement).
- Note 12 § 4.1 (B39, B42, B49, B213, B302: stale plans, `O_EXCL`, deletion failures).
- freedesktop trash specification (`$XDG_DATA_HOME/Trash/{files,info}`, `.trashinfo`,
  `$topdir/.Trash-$uid`).

## Work

1. `LocalFs` port (in `pdrive`, current needs only) and its real implementation:
   - `publish_new(temp, target)`: `renameat2(RENAME_NOREPLACE)`; target appeared → typed error
     (the engine will make a conflicted copy);
   - `replace(temp, target, expected)`: `RENAME_EXCHANGE`, check of the old content moved out
     against the expected one, deletion if it matches, otherwise conflicted copy;
   - `rename_to_conflict_copy`, `create_dir`, `move` (identity preconditions), `trash` (XDG trash
     with `.trashinfo`; trash of the root's file system if different from the home folder);
   - `fsync` of folders after each rename; temporary files in `.pdrive/tmp/` (0700).
2. Cleanup at startup: contents of `.pdrive/tmp/` → the files "moved out" go to the XDG trash,
   partial downloads are deleted.
3. In-memory implementation of `LocalFs` for the orchestrator tests (ticket 014).
4. An `audit` line for each move to the trash and each conflicted copy.

## Acceptance criteria

- Tests (temporary folders, XDG trash in a temporary `XDG_DATA_HOME`): publication onto a target
  that has appeared → refused, nothing overwritten; replacement while the file was modified just
  before (simulated between preparation and exchange) → the edit is kept as a conflicted copy;
  move to the trash → correct file and `.trashinfo` (encoded original path, date); two files with
  the same name moved to the trash → no overwrite in the trash; cleanup at startup.
- No call to `remove_file`/`remove_dir_all` outside `.pdrive/tmp/` in production code (checked by
  a test that greps the source, or by a documented review).
- `./gate.sh` green.

## Files concerned

`crates/pdrive/src/local/{mod.rs,fs.rs,trash.rs,memory.rs}`, `crates/pdrive/src/state.rs`.

## Inherited from ticket 010

Semantics of the plan's local actions (`pdrive_engine::Action`):
- `Download` / `CreateLocalFolder`: free destination (`RENAME_NOREPLACE`); the row written is
  `RowRef::New` (new) or `RowRef::Existing(id)` (rewritten: new local identity), at the place
  `place` — which can be a hidden name `.pdrive-swap-N-…` when another row still holds the name:
  this is not the name on disk, it is the row's transitional state.
- `DownloadRevision`: replacement by `RENAME_EXCHANGE` against the expected state (`expected`).
- `MoveLocal`: identity check (`LocalExpectation`); the place is written to the row only if
  `completes` is `Completion::Records(place)`.
- `TrashLocal`: XDG trash, then deletion of the `forgets` rows (all of them, same transaction).
  For a folder, re-check just before that its contents have not changed since the scan (the engine
  carries only the folder's identity).
- `RenameLocalToConflictCopy`: name created without overwriting; with `sets_aside: Some(id)`, row
  `id` becomes `LocalFileBinding::SetAside` **in the transaction that closes the intent**; on
  resume, an intent of this type whose target exists with the expected identity records the
  setting aside (ARCHITECTURE § 9).
- The executor tests can reuse the engine's scenarios: the strict executor in
  `crates/engine/tests/common/mod.rs` says, action by action, what is expected.

## Inherited from ticket 012

- The `audit` table does not exist yet: add it to the `SCHEMA` in `crates/pdrive/src/state.rs` and
  increment `SCHEMA_VERSION` (a version 1 database is then refused, never migrated: acceptable,
  nothing is published). Same conventions: `STRICT`, one error per function, writes through
  `StateTransaction`.
- `synced` rows: `StateTransaction::insert_synced` (the database picks the id, never reused)
  for `RowRef::New`, `replace_synced` for `RowRef::Existing`, `delete_synced` (in any order for a
  subtree: the parent's foreign key is checked at `commit`). The unique place is checked **at each
  statement**: in a transaction, delete the `forgets` rows before writing the row that takes their
  place.
- Intents: `record_intent` (a transaction on its own, **before** the effect), `close_intent` in
  the transaction that writes the result. `IntentKind::RenameLocalToConflictCopy` already carries
  the copy, its expected identity and the row set aside, for resume.
- The scan (`local::scan`) reads folders by descriptor, without following links; the executor
  should do the same for its preconditions (`openat` relative to the parent with `O_NOFOLLOW`,
  `statx`), rather than absolute paths resolved at each call.

## Implementation notes

### Done

- **`LocalFs` port** (`crates/pdrive/src/local/mod.rs`): `scan`, `create_temp` /
  `discard_temp` (associated type `Temp: Write`), `publish_new`, `replace`,
  `rename_to_conflict_copy`, `create_dir`, `move_node`, `trash`, `clean_temporaries`. One error
  per method, with variants that tell the orchestrator to "replan" (`Taken`, `SourceChanged`,
  `ParentChanged`, `TargetChanged`, `Changed`, `Reserved`) or "retry" (`Io`), and for the trash
  `NoTrash` (the item stays, never deleted instead). Values returned for the database and the
  audit: published `LocalFileState`, `Replaced { state, previous }`, `Trashed { trashed_as }`,
  `Cleanup { removed_partial, trashed, stuck }`.
- **`DiskFs`** (`local/fs.rs`): paths walked from the root's descriptor with
  `O_NOFOLLOW | O_DIRECTORY`, same device and no mount root required at each folder, `.pdrive/`
  refused; `statx` preconditions without following links just before the effect; `renameat2`
  `NOREPLACE` / `EXCHANGE`, `fsync` of each folder touched, of the content before its name.
  `replace`: the target must be a file; temporary renamed `swap-<hex>-<name>` before the exchange
  (after a crash, `swap-` = to the trash, `part-` = to delete, without ambiguity); version moved
  out compared with the expected one → deleted, or conflicted copy next to it (name from
  `conflict_copy_name`, folder names re-read, next name if taken), or XDG trash, or left in
  `.pdrive/tmp/`. The new file's state is read from its descriptor **before** it takes its name
  (an edit just afterwards is never recorded as the downloaded content).
- **XDG trash** (`local/trash.rs`): choice of home trash / `$topdir/.Trash/$uid` /
  `$topdir/.Trash-$uid` depending on the file system; `.trashinfo` written `O_EXCL` and `fsync`ed
  before the `NOREPLACE` rename into `files/`; names `NAME`, `NAME.2`…; `Path=` encoded
  (RFC 3986), relative to `$topdir` for a `$topdir` trash; `DeletionDate=` local time supplied by
  the caller.
- **Snapshot of a folder to be trashed**: `TrashExpectation::for_action` (pure, from the plan's
  observation); re-read by descriptors just before the effect, must be identical (identities,
  signatures, paths). Refused in advance if a non-UTF-8 name or an unreadable folder is found in
  it.
- **Cleanup at startup**: `part-*` deleted, `swap-<hex>-<name>` to the trash under `<name>`, any
  other name to the trash too.
- **`MemoryFs`** (`local/memory.rs`): same contract, proven by the same scenarios
  (`tests/local_fs.rs`: 16 scenarios run on disk and in memory), plus two hooks for 014:
  `interfere_before_next_effect` (change between precondition and effect) and
  `fail_next_effect`.
- **`audit` table** (`state.rs`, `SCHEMA_VERSION` 1 → 2): `record_audit`, `prune_audit`,
  `load_audit`, 90-day retention (`AUDIT_RETENTION_SECONDS`), shape verified by the database.
- **No deletion outside `.pdrive/tmp/`**: `tests/no_deletion.rs` reads the production sources and
  requires that every destructive call (`remove_file`, `remove_dir*`, `unlinkat`, `rmdir`,
  truncation…) be in one of three functions, each limited to what it must reach:
  `DiskFs::remove_temporary` (`unlinkat` on the `.pdrive/tmp/` descriptor),
  `XdgTrash::release_reservation` (the `.trashinfo` that the call has just created) and
  `remove_part` (the `.pdrive-part` of `pdrive get`, created `O_EXCL` by the same process:
  `PartFile` has been reduced to this single deletion point).
- Acceptance criteria, each on disk and in memory: publication onto a target that has appeared →
  `Taken`, nothing overwritten, temporary deleted; replacement after an in-place edit **and** after
  an atomic save by an editor (new inode) → the edit kept as a conflicted copy (numbered if the
  first name is taken), the new content in place; in memory, edit injected exactly between the
  check and the exchange → same result; trash → exact file and `.trashinfo` (path encoded with
  space, `é`, `%`, date, mode 0600); two files with the same name → `same.txt` and `same.txt.2`,
  contents intact; folder modified since the scan → refused, intact; cleanup at startup. Mutants
  checked by hand: `NOREPLACE` removed from the publication, or check of the version moved out
  short-circuited → 3 disk scenarios fail.

### Choices

- `scan` is part of the port: the orchestrator in 014 must be able to run entirely on
  `MemoryFs`. The scan primitives (`Facts`, `statx_at`, `open_folder`, `list_folder`,
  `HashPolicy::wants`) were made `pub(crate)` so they are reused, not duplicated.
- No content check **before** the swap of a `replace` (only "it is a file"): an edit made during
  the download directly gives the result the engine would have planned (remote version in its
  place, local edit as a conflicted copy), with no cycle and no lost download.
- `rename_to_conflict_copy` refuses a name that is taken instead of choosing another one: the
  intent recorded that exact name for resumption (ARCHITECTURE § 9).
- The date of `DeletionDate` is a `ConflictTime` passed in by the caller (accessors added to the
  engine): the port stays clockless, and local time is decided once, in ticket 014.
- `rustix` gets the `process` feature (`getuid`, for `.Trash-$uid`): no new crate, `Cargo.lock`
  unchanged.
- The name of a leftover `swap-…` put in the trash at startup is that of the target, but its
  `Path=` is its real location (`.pdrive/tmp/…`): the full original path is not known at that
  point, and an invented `Path=` would restore it to the wrong place.

### Known limits

- The window between the precondition and the effect is not closed (microseconds): a node
  replaced at exactly that moment would be moved or trashed in place of the other one — nothing
  is lost (the trash is restorable, the next scan sees the real state). A file added to a folder
  while it is being put in the trash goes with it (tested in memory).
- An application that keeps a file open and writes to it **after** the swap writes into the
  version that was swapped out, which is deleted if it matched what was expected at the time of
  the check (a limit of any replacement by rename).
- The `mtime` of a downloaded file is the time it was written (Proton's is not applied: not
  requested; to be added if Louis wants it).
- No `directorysizes` cache in the trash (optional in the specification).
- The `$topdir` trash is only tested with a temporary folder standing in for `$topdir` (no second
  file system can be mounted without sudo); the choice between the personal trash and `$topdir`
  depends on the device, tested for the "same file system" case.

### Live tests

None: this ticket only touches the local disk (no call to Proton). The live tests of
synchronization come with ticket 016.

### Updated documents

`ARCHITECTURE.md` § 5 (`audit` table), § 8.2 (`LocalFs` port, `DiskFs`, `MemoryFs`, deletion
guard, limits), § 8.3 (XDG trash), § 9 (cleanup at startup), § 15 (in-memory double); `todo/014`:
section "Inherited from ticket 013" (action-by-action mapping, `audit` rows, startup,
`SCHEMA_VERSION` at 3 for `retry`).
