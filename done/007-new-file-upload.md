# 007 — Uploading a new file (`pdrive put`)

Depends on: 006

## Objective

Upload a new file in exactly the format of the current official clients ("crypto 1.5":
PKESK v6, SEIPDv2 AES-GCM), streamed and in bounded memory, with a per-block verification token,
signed manifest and extended attributes; the file must be re-readable by our download **and**
by the official clients.

## Context

- `ARCHITECTURE.md` § 4.4, 4.5, 8.2.
- Note 03: § 2 (who encrypts and signs what), § 3 (full sequence), § 4 (blocks, verification
  token), § 5 (thumbnails: optional), § 6 (validation, manifest, xattr), § 9, § 12,
  § 13, § 14 (JS/C# divergences), § 15.
- Note 06 § 1.3 (AEAD in `proton-rpgp`: `HAZARD_AEAD_PROFILE`, `SessionKey::generate_for_seipdv2`,
  encrypted detached signature sharing the session key), § 3 (operations table), pitfalls
  (server time − 60 s for keys).
- Note 08 § 5.1 (server checks to reproduce, lines 9–28); SDK issue #74 (block rejected without
  a verification token).
- RESEARCH § 2.2: rclone produced files that the web client could not read by getting the format wrong.

## Work

1. `upload_new(parent, name, source: impl Read, size, mtime) -> UploadedFile { link_id,
   revision_id, sha1 }`: generation of the node key (AEAD profile, dated at server time − 60 s),
   passphrase encrypted for the parent key and signed, encrypted name and `Hash`, SEIPDv2 content
   key, `ContentKeyPacket` and its signature, draft with our `ClientUID`, verification
   code, 4 MiB blocks encrypted and signed (at most two in flight), verification token,
   storage URLs, multipart `POST` with `pm-storage-token`, validation with signed manifest and
   xattr (size, mtime, block sizes, SHA-1 computed while reading).
2. Failure during upload (before validation): delete **our** draft (best effort), return a typed
   error. Validation response lost: do **not** replay; re-read the node and report
   "validated" or "not validated" (the caller decides).
3. Fake server, strict: verification token required and checked, block indexes consecutive from 1,
   SHA-256 of the blocks recomputed and compared with the manifest, non-empty `ManifestSignature`,
   uniqueness of the `Hash` including drafts (2500 with `Details`), maximum block size, empty block
   rejected.
4. Cross-interoperability test: a file uploaded by us is re-read by the fake server's account
   factory (independent implementation on `proton-rpgp`): node key, name, content,
   manifest, xattr.
5. `pdrive put <local_file> /remote/folder` (sandbox guard respected in trial mode).

## Acceptance criteria

- Against the fake server: sizes 0, 1, 4 MiB, 4 MiB + 1, 10 MiB; `put` then `get` round trip
  identical byte for byte; name already taken → typed error; cut during a block → draft
  cleaned up, no visible file; validation response lost → no duplicate.
- The content key packet is a PKESK v6 and the blocks are SEIPDv2 (test on the packets).
- Bounded memory on a 64 MiB file (as in 006).
- `./gate.sh` green. (Live test in ticket 009.)

## Files involved

`crates/proton/src/{upload.rs,crypto.rs,drive.rs}`, `crates/fake-proton/src/`, `crates/pdrive/src/`.

## Out of scope

New revision of an existing file (008), thumbnails, "small file" single-request path.

## Inherited from ticket 005

- Primitives in place in `crypto.rs`: `generate_node_key` (P1+P2+P3, dated server time −60 s,
  without AEAD preference: the key of a **file**, however, must advertise AEAD — add a variant,
  note 02 § 3.2), `encrypt_signed` (P4), `encrypt_with_detached_signature` (P5),
  `session_key_of` (P6), `random_passphrase` (P1). Signer: `share_signer` (`drive.rs`, primary
  key of the share's address); email as `SignatureAddress` for a file (note 02 § 9.1).
- Every write goes through `DriveClient` and its guard (`precheck_destination` then
  `check_sandbox`); the upload must do the same (destination `Reach::BelowOrSelf`).
- The fake server checks the shape of writes (`fake-proton/src/writes.rs`: unknown fields
  rejected, armors, account emails, uniqueness of `Hash` including drafts) and
  `fake_proton::inspect_node` re-reads a node with `proton_rpgp` alone: extend it to the content
  key packet and to the revision xattr.

## Inherited from ticket 006

- The verified download exists (`DriveClient::download`, `crates/proton/src/drive/download.rs`)
  and serves as the oracle for the `put` then `get` round trip: it requires a valid signed manifest
  (thumbnails sorted by type then blocks by index), consecutive indexes from 1, and compares
  size and SHA-1 with the xattr. What the upload writes must pass through it without warnings
  (`DownloadReport`: `declared_size`/`declared_sha1` = `Matched`, `content_key_signature` =
  `Valid`).
- On the crypto side, only read operations exist (`decrypt_content_key`,
  `verify_content_key`, `decrypt_block`). The `proton-rpgp` calls for writing are already
  exercised by the fake server's factory (`fake-proton/src/drive.rs`, `file_node`):
  `SessionKey::generate_for_seipdv2(AES256, …)`, `Encryptor::encrypt_session_key` (PKESK v6 even
  to a v4 key), detached signature of `export_bytes()` by the file key,
  `Encryptor::with_session_key(..).encrypt_raw(block, Unarmored)` (data packet only).
- The fake server already serves reads (paginated `GET …/revisions/{r}`, `storage/blocks` with
  `pm-storage-token`, 404 on expired token); the upload adds `POST drive/blocks`, the multipart
  `POST` to storage and the validation, and must fill the same `FakeRevision.blocks`
  (digest = SHA-256 computed by the server on receipt) so that `get` re-reads what `put`
  wrote. `FakeProton::change_drive` and `change_drive_at_fetch` allow the injections.
- Memory: the test `crates/proton/tests/download_memory.rs` (RSS peak reset by
  `/proc/self/clear_refs`, alone in its binary) serves as a model for the upload bound; the
  download measures ≈ 25 MiB, fake server included.
- Storage guard: `api::BlockUrl` (HTTPS `*.proton.me`, or the fake server's base) also
  applies to upload URLs.

## To do first (added by Hermes, 28 Nov 02:45)
The gate went RED once after ticket 006: `crates/proton/tests/download_memory.rs` measured a growth of 35,952 KiB for a bound of 32 MiB, even though it passes 3 times out of 3 when run alone and the full gate went green again. The machine is very busy tonight (about ten agents). A test measured on the process RSS is unstable. Make it deterministic, for example by counting the allocated bytes with a global test allocator rather than the RSS, and keep a bound that really proves "a few blocks at most". Don't just widen the bound.

## Implementation notes

### Done first: deterministic memory test
- `download_memory.rs` no longer measures the RSS but the **heap bytes**: global test allocator
  `peak_alloc` (0.3, MIT, no dependencies, dev-dependency of `pdrive-proton`; writing it
  ourselves required `unsafe`, which is forbidden). Peak reset just before the transfer. Measured:
  20,801 KiB for 64 MiB, **identical to the byte** from one run to the next (fake server included:
  its copy of the served block counts). Bound: 6 blocks (24 MiB), i.e. "a few blocks"; holding
  the file would take 64.

### Upload (`crates/proton/src/drive/upload.rs`)
- `DriveClient::upload_new(folder, name, source: impl Read, size, mtime, &ClientUid) ->
  UploadedFile { link_id, revision_id, size, sha1, blocks, confirmed }`. Sequence and rules:
  ARCHITECTURE § 4.5. Format: v4 file key that advertises `SEIPDv2` (`HAZARD_AEAD_PROFILE`),
  `SEIPDv2` AES-256-GCM content key in a PKESK v6, blocks = data packet only, signature
  detached by the address key, `EncSignature` as in the C# client (fresh session key, non-AEAD),
  signed manifest, compressed and signed xattr.
- Each block is **decrypted before upload** with the content key returned by the server
  (`/verification`) and compared with the plaintext that was read (JS SDK check); a mismatch → re-encrypted once,
  then stop.
- Failure before commit (or commit refused with a 4xx) → deletion of **our** draft,
  only if it is re-read as a draft (`DraftCleanup`). Commit response lost →
  re-read: `Ok(confirmed: ReadBack)` if our revision is active, otherwise
  `CommitUnconfirmed { NotCommitted | Unknown }`, draft left in place, nothing is replayed.
- Architecture decision: `delete_multiple` (permanent deletion) is **not** in the
  allowlist: `Route::new` always refuses it (the existing test is unchanged); only
  `Route::delete_own_drafts`, `pub(crate)`, builds it, for this one use.
- Upload to storage (`api::MultipartBlock`): encrypted block written directly into the multipart
  body (no copy), retried like a read (same bytes, same slot), 404 → new
  URL once per block. `POST drive/blocks` and the commit are never replayed.
- `ModificationTime::from_unix` / `to_rfc3339` (`toISOString` format).
- `pdrive put <local> </remote>`: like cp(1), never onto a name already taken, sandbox in an
  imported session, `fstat` before/after to report a file modified during the upload.

### Fake server (`crates/fake-proton/src/upload.rs`)
- Draft, verification (random code per draft), `drive/blocks` (`Verifier` required),
  storage (token verified 200501, empty block 2003, max size, PKESK v6 ↔ SEIPD v2 consistency),
  commit (announced blocks = received, consecutive from 1, **manifest signature verified** with
  the address public key over the SHA-256 values computed on receipt), `delete_multiple` reserved
  for drafts. Each rule cites its source (`[V]`/`[R]`/`[S]`, numbers from table 5.1 of
  note 08) and has its own unit test.
- `inspect_file`: independent re-read (proton-rpgp only) of everything pdrive writes.
- `Fault::AnswerLate`, `fault_matching`, `discard_uploaded_content`.

### Tests (acceptance criteria)
- `tests/upload.rs`: sizes 0, 1, 4 MiB, 4 MiB + 1, 10 MiB, `upload_new` then
  `download` round trip identical (report `Matched`/`Matched`/`Valid`); independent re-read; PKESK v6
  and SEIPDv2 blocks checked on the bytes; name taken (file and draft) → `AlreadyExists`; cut
  during the 2nd block → draft deleted, nothing visible; file that changes during the read
  (shorter, longer, read error) → nothing committed; commit response lost →
  re-read, a single commit, no duplicate; commit lost before it took place →
  `NotCommitted`; expired URL renewed once; sandbox.
- `tests/upload_memory.rs`: 64 MiB uploaded, 20,856 KiB heap peak (bound of 6 blocks).
- `pdrive/tests/cli.rs`: `put` then `get` identical; refusal outside the test folder, name taken,
  local folder, missing file.
- `./gate.sh` green.

### Known limitations
- **No live test** (planned in ticket 009 by this ticket): nothing was uploaded to Louis's
  account last night; points to observe are listed in `todo/009` ("Inherited from ticket 007").
- Sequential (one block at a time); parallelism in ticket 022. No thumbnails, no "small file"
  path, `MIMEType` always `application/octet-stream`.
- `ClientUid` of `pdrive put` is random on each call (no state database); an orphan draft
  (crash, `DraftUnknown`, `CommitUnconfirmed`) blocks the name until ticket 008, which
  inherits it (along with decoding the draft `Details` in `ApiFailure`).
- `ChecksumVerified` always `false` (the SHA-1 comes from the read itself).
- `XAttr` limited to 65,535 bytes: `BlockSizes` of a file larger than ~30 GiB to be checked (022).
