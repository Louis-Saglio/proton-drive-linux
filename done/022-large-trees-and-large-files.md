# 022 — Large trees and large files: memory and duration bounds

Depends on: 017

## Objective

Verify and guarantee the behavior with tens of thousands of files and files of several GB: bounded
memory, no quadratic work, streamed transfers.

## Context

- `ARCHITECTURE.md` § 4.5 (transfer memory), § 5 (size of the local observation).
- Note 12 § 4.3 (B14, B12: cost of S2K unlocks; batches), B294 (large folder never
  synchronized).

## Work

1. "Slow" tests (`#[ignore]`, run once and measured): 50,000 files in 2,000 folders
   (first upload, then a cycle with no changes, then 100 edits) against the fake server; a sparse
   5 GiB file (upload and download; the fake server keeps only the block hashes so as not to hold
   5 GiB in memory).
2. Measurement of peak memory (`/proc/self/status` `VmHWM`) and of durations; targets: < 200 MiB
   for 100,000 files, transfer memory independent of the file size, a cycle with no
   changes in O(changes) (no remote relisting).
3. Fix whatever exceeds them (in-memory index, SQL queries, node key cache to avoid repeated
   S2K unlocks).

## Acceptance criteria

- Measurements recorded in the notes; targets met or the gap documented with a follow-up ticket.
- A fast test in the gate verifies the memory bound of transfers on a 64 MiB file.
- `./gate.sh` green.

## Files concerned

`crates/pdrive/tests/scale.rs`, `crates/fake-proton/src/`, modules concerned by the fixes.

## Inherited from ticket 006

- The fast test of the memory bound of a 64 MiB download already exists
  (`crates/proton/tests/download_memory.rs`, alone in its binary, RSS peak reset by
  `/proc/self/clear_refs`): ≈ 25 MiB measured for 16, 64 and 160 MiB, fake server included, bound
  at 32 MiB.
- The download is sequential (one block at a time, URLs listed in advance in pages of 10):
  parallelism (two blocks in flight per transfer, ARCHITECTURE § 4.5) remains to be done here,
  keeping the write order and the verification of each block against the manifest before writing.
- For a file of several GB, the complete listing is held in memory (≈ 1 KiB per block with
  URL and token, i.e. ≈ 1.3 MiB for 5 GiB) and the URLs listed at the start expire after
  30 min: they are renewed block by block (re-listing of the page), which is enough but costs
  one request per page at each expiry.

## Inherited from ticket 007

- The two transfer memory bounds are now measured in **heap bytes**
  (`peak_alloc` test allocator, `download_memory.rs` and `upload_memory.rs`, each alone in
  its binary), no longer in RSS (unstable under load): 20.3 MiB (download) and 20.4 MiB
  (upload) peak for 64 MiB, identical from one trial to the next, bounds at 6 blocks. For a sparse
  5 GiB file, `FakeProton::discard_uploaded_content()` exists (the fake server keeps only
  the digests, neither the bytes nor the bodies in its journal).
- The upload is sequential (one block read, encrypted, checked, announced and sent at a time; one
  `POST drive/blocks` per block, like the C# SDK): parallelism (two blocks in flight) remains to
  be done here. The check of each block decrypts it entirely (like the JS SDK): the C# one only
  decrypts a 16-byte prefix, to be considered if CPU time matters.
- `XAttr` is limited to 65,535 bytes (note 03 § 13) and `BlockSizes` grows in it by ≈ 8 bytes per
  block: beyond about 30 GiB, to be verified (and to be refused cleanly before the upload).

## Inherited from ticket 009

- Throughputs measured on the real account (28 Nov, **unoptimized** test profile, one block at a
  time, storage `zrh-storage.proton.me`): upload 1.9–4.3 MiB/s (20 MiB in 4.7 s), download
  3.6–8.8 MiB/s (20 MiB in 2.3 s); a small file costs ~1.1–1.6 s, mostly in requests
  (draft, verification, `drive/blocks`, storage, validation, then re-read). Measure in
  `--release` before concluding on parallelism; the expected gain is mostly on numerous small
  files (several simultaneous transfers), the limiter (10 req/s) then becoming the bound.
- The server respects `PageSize` (pages of 2 tried: `[1,2]`, `[3,4]`, `[5,6]`): listing in
  pages of 10 is safe for large files.

## Inherited from ticket 015

- The refresh of the mirror (`sync/remote_mirror.rs`) holds the mirror and all the marks
  in memory (`HashMap`), reloads `folder_scan` at each round, and `descendants`/`examine`
  traverse the entire mirror (O(n) per verdict on a folder, per examined folder): to be measured
  on 50,000 nodes, at bootstrap (one examination per folder, re-reads in batches of 100) as well as
  after a `Refresh` (each node re-read by ID). An index of children by parent may be needed.
- A bootstrap stops after `MAX_ROUNDS` (1,000) rounds: harmlessly (the mode stays
  `Bootstrap`, no local deletion; the rest at the next cycle), but to be verified on a deep
  tree.

## Inherited from ticket 017

- The daemon does **one complete run per trigger**: each local change (after 2 s of
  quiet), each non-empty page of events, each deadline relaunches `sync_once`, full local scan
  included. Measure on 50,000 files the cost of a run with no changes (scan +
  reconciliation) and its frequency under continuous editing (at most one every 2 to 10 s);
  if it is too much, the partial rescan of dirty folders, with the rule inherited from ticket 012
  (source and destination of a move in the same pass, final re-examination), is to be done here.
- The **workers** (4 parallel transfers) and a separate **event thread** are not
  done (ARCHITECTURE § 10): transfers go one by one through the control thread. With
  workers, the control thread remains the sole writer: a worker returns a result, the control thread
  writes its transaction (§ 9); the stop (`SIGTERM`) abandons the transfers in progress after the
  grace period, their intents journaled.
- Each local write by pdrive (a published download) produces an inotify event that
  triggers one more run, without effect: to be counted in the measurement (two more requests
  against Proton per burst of downloads).

## Inherited from ticket 019

- The mirror also follows excluded subtrees (events re-read, nodes kept): this is what makes
  `exclude remove` immediate, but a very large excluded folder (the reason for excluding) costs
  re-reads and memory. To be measured; if it is too much, stop examining (`folder_scan`) excluded
  folders and examine them `Deep` on inclusion.
- `reconcile` and `pair` compute membership in excluded folders by a cached (linear) walk up the
  parents; `exclusion::excludable` redoes a complete `pair` per excluded folder.

## Implementation notes

Instruction from Louis received during the ticket (1 Dec): **no scalability requirement**, do not
request anything from Proton. The "50,000 files" phase was therefore **not carried through** (the
process was stopped at his request during the first upload, after more than 25 min against the fake
server); the ticket's numeric targets become known limits, written in
`ARCHITECTURE.md` § 4.5 and § 5. No call to the real server in this ticket (no live test).
The follow-up tickets opened along the way (026 "memory at 100,000 files", 027
"parallel transfers and `XAttr` limit") were deleted as requested.

### Done

- **Measurement**: `crates/pdrive/tests/scale.rs` (ignored, release, < 3 min): the binary against the
  fake server on a tree of 2,500 files in 100 folders by default (`PDRIVE_SCALE_TOP`
  enlarges it: 40 gives the ticket's 50,000 files in 2,000 folders) — first upload,
  run with no changes (no listing of the remote tree required, < 20 requests), 100 edits,
  first download by a second machine, then the same in-process for the heap; 64 MiB and 5 GiB files
  downloaded then uploaded (sparse file), with a required peak identical to within 8 MiB.
  `pdrive sync --once --stats` now ends with `peak memory N MiB` (`VmHWM` of
  `/proc/self/status`, pure function `peak_resident` tested).
- **Fake server** (it was the bottleneck, not pdrive): `TCP_NODELAY` on the listening socket (Nagle
  + delayed ACK: 40 ms per response of more than 1 KiB; 1,250 files in 229 s → 18 s); event
  journal by difference against the last described state, without copying and only after a
  request that can change a link (before: copy of the entire Drive per request and quadratic search
  for deleted links); `log_paths_only`; `DriveBuilder::file_of_zeros` (5 GiB in
  two shared blocks, `FakeBlock::data` becomes an `Arc<Vec<u8>>`).
- **pdrive, memory**: `LinkId`/`RevisionId` as `Arc<str>`; `SharedIds` when loading the synced
  state and the mirror (mirror 549 → 188 bytes per entry, remote observation 604 → 218); no
  more clone of the synced state per cycle (`SyncedTree::into_nodes`), copies of the previous
  cycle released before the loads; validation of `SyncedTree::new` without copying the
  names; the Proton adapter now keeps only folders (a file's `ListedNode` cost
  ≈ 5 KiB: a folder's key, 2 KiB, was stored in place there). For this,
  `DriveClient::download_seen` / `upload_revision_seen` (`SeenFile { link_id, parent, revision }`)
  and the port `RemoteDrive::download` / `upload_revision` receive the expected parent (taken from the
  mirror by the orchestrator; `MemoryDrive` checks the parent like Proton). A move or a
  trash operation re-reads the node by ID (one more request, for these rare actions). `ListedNode::set_revision`
  removed (no more callers).
- **Test made explicit**: `cli_status::a_file_being_written_is_syncing_until_it_is_uploaded`
  depended, without saying so, on the fake server's 40 ms per response to see "Syncing 2 files";
  the upload there is now slowed by one second by an injected fault (`Fault::Delay`), which
  guarantees the window instead of relying on an accidental TCP delay.

### Measurements (release, fake server, binary's `VmHWM`)

| Scenario | Before | After |
| --- | --- | --- |
| 2,500 files, first upload | 44.0 MiB | 30.1 MiB, 30.0 s, 22,940 requests |
| no change | 26.9 MiB | 23.9 MiB, 0.1 s, 11 requests, 0 tree listings |
| 100 edits | 33.2 MiB, 1,413 requests | 30.0 MiB, 1.4 s, 1,215 requests |
| first download (other machine) | 39.3 MiB; heap 20.7 MiB (*) | 26.4 MiB, 38.6 s; heap 10.5 MiB |
| 64 MiB ↓ / ↑ | — | 42.1 / 43.1 MiB |
| 5 GiB ↓ / ↑ | 46.5 / 44.8 MiB | 38.4 MiB in 17.4 s / 43.3 MiB in 33.4 s |

(*) heap measured after the identifiers were switched to `Arc<str>`, before the other fixes.

Heap per entry (2,600 entries): run with no change ≈ 2.4 KiB (of which `reconcile` ≈ 1 KiB and the
`SyncedTree` validation ≈ 1 KiB at the peak, synced state 538 B, observation 218 B, scan
209 B, mirror 188 B), first download ≈ 4.2 KiB. At 5,000 files (before the memory fixes): first
upload 111 s / 68 MiB, no change 0.1 s / 36.5 MiB.

### Known limits (in `ARCHITECTURE.md`)

- By extrapolation, ≈ 250 MiB (no change) and ≈ 420 MiB (first download) at
  100,000 files: above the targeted 200 MiB; not a requirement from Louis, not pursued.
- First upload time is superlinear at 50,000 files against the fake server, pdrive's share
  not measured (measurement stopped). The fake server keeps linear searches for links.
- Cost of a very large excluded folder not measured.
- Transfers: one block at a time, one transfer at a time (parallelism is abandoned: BRIEF).
- `XAttr` limited to 65,535 bytes (`BlockSizes` ≈ 8 bytes per block): beyond about 30 GiB, an
  upload would be refused at validation rather than in advance; the exact rule is not verified.
- The rescan remains full on every daemon run (0.1 s on 5,000 files): partial rescan is not
  justified by the measurements.

### Choices

- `download_seen` / `upload_revision_seen` keep the error types of `download` /
  `upload_revision`, of which they are the core (the latter two are only wrappers around them);
  `Fetch` and `Effecting` remain the shared errors of the adapter and orchestrator helpers,
  as before this ticket: ticket 025 will settle these discrepancies with the skill along with the rest.
- Profiling tools absent (`missing_tools.md`): measurements via `VmHWM`, `peak_alloc` and
  `/proc/self/stat`.
