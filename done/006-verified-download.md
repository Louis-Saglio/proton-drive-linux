# 006 — Verified download (`pdrive get`)

Depends on: 005

## Objective

Download the active revision of a file as a stream, in bounded memory, with **all** the
verifications, into a temporary file that is published only if everything verified.

## Context

- `ARCHITECTURE.md` § 4.5 (download), § 8.2.
- Note 03 § 10 (revision and paginated blocks, `BareURL` + `Token`, `pm-storage-token` header,
  decryption with the session key of the `ContentKeyPacket`, SEIPDv1 and SEIPDv2 formats), § 11,
  § 12, § 13 (constants: download token 30 min), § 14 (the SDKs write before verifying; we do
  not).
- Note 12 § 4.3 (B84: short block read that silently truncates; B85: blocks not always 4 MiB).

## Work

1. `download(node, destination: &mut impl Write) -> DownloadReport`: pages of blocks, at most two
   blocks in memory, URLs re-listed once if they expire along the way; for each block, verifies
   the SHA-256 of the encrypted data against the list, the manifest signature (the author's address
   key, `core/v4/keys/all` with cache), the total length and the SHA-1 of the plaintext against
   the xattr; returns an explicit report (`Verified`, or a typed error: block hash, manifest,
   size, SHA-1).
2. Both content formats (SEIPDv1 old, SEIPDv2 AEAD current): vectors from
   `dotnet-crypto/tests/data/pgp/` (`key_packet_v4.b64`, `key_packet_v6.b64`, `data_packet.b64`…)
   copied into the fixtures with their license.
3. Respect of the sandbox guard (refusal outside the test folder in test mode).
4. Fake server: revision/block routes and block storage; the account factory can create a file of
   N blocks (v1 or v2); injections: modified block, truncated block, expired URL, 503 on a block,
   invalid manifest.
5. `pdrive get /remote/path <local_file>`: writes to `<local_file>.pdrive-part` then renames
   without overwriting (`RENAME_NOREPLACE`) only if verified.

## Acceptance criteria

- Against the fake server: files of 0 bytes, 1 byte, exactly 4 MiB, 4 MiB + 1, 3 blocks;
  v1 and v2 formats; each injection gives the expected typed error **and no published file**;
  expired URL → re-listing then success.
- Bounded memory: a 64 MiB file downloads without ever holding more than two blocks (test
  on the number of live buffers or on the maximum allocation measured by a test allocator).
- `./gate.sh` green. (Live test: at ticket 009, once we have uploaded our own files.)

## Files concerned

`crates/proton/src/{download.rs,crypto.rs,drive.rs}`, `crates/proton/tests/fixtures/`,
`crates/fake-proton/src/`, `crates/pdrive/src/`.

## Inherited from ticket 003

- `ContentKeyPacket` / `ContentKeyPacketSignature` are not read yet (`RawFile` in
  `drive.rs` keeps only the active revision), and `ListedNode` keeps the unlocked key only for
  **folders** (`UnlockedFolder`): also keep the one for files (or decrypt it again from the
  parent) for the download. Verification of the key packet signature: with
  `[node key, SignatureEmail keys]` (note 02 § 6.3, point 6).
- The fake server does not emit a `ContentKeyPacket` yet (`FakeFile`): to be added with the
  blocks.
- `Attributes` already gives the declared size, SHA-1 and date (`Option` fields: unknown if
  absent).

## Inherited from ticket 004

- Observed on the real account: `File.ContentKeyPacket`, `File.ContentKeyPacketSignature` and
  `ActiveRevision.ManifestSignature` (strings) are in the response of `volumes/{id}/links`;
  the fake server does not emit them yet (`only real` in the `live_read` report). Add them there
  with real values (session key packet encrypted to the node key, signed) and run the shape
  comparison to check that no difference remains on files.
- **File without `XAttr`**: one of the real files at the root does not have one (size, SHA-1 and
  date unknown; `DriveBuilder::file_without_attributes` reproduces it). For it, the checks of
  total length and of the plaintext SHA-1 against the xattr are impossible; what remains is the
  SHA-256 of each block against the manifest and the manifest signature. A decision must be made
  and written in ARCHITECTURE § 4.5; proposal: download allowed with only these checks (a valid
  manifest signature required), the SHA-1 computed during the download becomes that of the synced
  state. Never a "same content" deduced from a missing SHA-1 (§ 6.2).

## Inherited from ticket 005

- The guard exists: `DriveClient::check_download(&RemoteNode)` (`drive.rs`) refuses outside the
  test folder in `Sandbox::TestFolder` mode, first on the caller's view (root, test folder,
  direct children of the root: no request), then by walking up the re-read `ParentLinkID`s. Call
  it **before** any revision or block request; `download` must therefore be a method of
  `DriveClient` (or require proof that the guard has been passed).
- `DriveClient` re-reads by ID (`read_links`, private to `drive.rs`): to be reused to re-read the
  active revision just before downloading.

## Implementation notes

### Done

- **`DriveClient::download(file, parent folder, destination: impl Write) -> DownloadReport`**
  (`crates/proton/src/drive/download.rs`, submodule of `drive` to reuse `read_links`, the
  guard and `decode_node` without exposing anything). Order: sandbox guard (before any revision
  or block request), re-read by ID (same parent, active, **same revision**; a rename does not
  matter), file key decoded again from the parent (`decode_node_keeping_file_key`), session key
  of the `ContentKeyPacket`, **full listing then manifest signature before any block**, blocks
  one by one (SHA-256 against the signed digest, redone once; intact decryption; write), size and
  SHA-1 against the xattr at the end. Expired URL (404): page re-listed once per block, same
  digests required. Typed errors (`DownloadError`: `Manifest(result)`, `BlockHash`,
  `BlockDecryption`, `BlockExpired`, `BlockRelisted`, `SizeMismatch`, `Sha1Mismatch`,
  `Changed`, `Sandbox`…); explicit report (`DeclaredCheck::Matched | NotDeclared | Unreadable`
  for size and SHA-1, computed SHA-1, key packet signature).
- **Crypto** (`crypto.rs`): `decrypt_content_key` (PKESK v3 and v6), `verify_content_key` (raw
  bytes of the session key), `decrypt_block` (data packet alone, `SEIPDv1` or `SEIPDv2`),
  `PublicKey::from_armored`. Official `dotnet-crypto` vectors copied with their license
  (`tests/fixtures/dotnet-crypto/`, README); a test also checks that an altered or truncated
  block (MDC or AEAD tag) is an error and never a shorter plaintext.
- **API** (`api.rs`, `session.rs`): revision route (`PageSize`, `FromBlockIndex`),
  `Email`/`InternalOnly` parameters of `core/v4/keys/all`, value rules per parameter and
  percent-encoding of every reserved character; `BlockUrl` storage guard (HTTPS `*.proton.me`
  only, or the fake server's base), secret `StorageToken` token, body bounded to 6 MiB and
  reserved based on `Content-Length`, same handling of 401 as the API.
- **Keys of another user** (`core/v4/keys/all`, cache per `DriveClient`, compromised keys
  discarded, 33102/33103 = no key) for the files of a collaborator.
- **Fake server**: `DriveBuilder::file_with_content` (v1/v2 format, free block size,
  thumbnails, signer, truthful/absent/false xattr), `ContentKeyPacket` and
  `ManifestSignature` in the links, paginated revision route, storage with tokens and 404,
  `keys/all`, injections (`change_drive`, `change_drive_at_fetch`, `expire_block_urls_at_fetch`,
  `fail_matching`).
- **`pdrive get /remote <local>`** (`crates/pdrive/src/local.rs`): `<local>.pdrive-part` created
  with `O_EXCL`, deleted on any error, `fsync` then `renameat2(RENAME_NOREPLACE)` then `fsync` of
  the folder; existing target refused before any call; target folder = name of the remote file;
  sandbox guard in an imported session. Dependencies added: `sha1` (pdrive-proton),
  `base64`, `sha1` (fake-proton), `rustix` (`fs`), `thiserror` (pdrive), all already in the tree.

### Choices

- **Manifest verified first** (the SDKs do it at the end, after writing): each block written
  has been compared to a digest that its author signed; a false manifest costs no block
  download. Requirement: `Valid`, otherwise nothing (the C# SDK does the same; the JS one leaves
  the decision to the application).
- **File without `XAttr`** (decision inherited from ticket 004, written in ARCHITECTURE § 4.5):
  downloaded on the signed manifest alone; the computed SHA-1 becomes that of the synced state.
- Pages of **10** blocks (C# SDK, official Windows client), a short page ends the listing
  (one request fewer per small file than the JS SDK's rule; a server that cut the pages short
  would make the manifest fail, never produce a short file).
- `ContentKeyPacketSignature` reported, non-blocking (like the SDKs): the signed manifest
  already ties the content to the author; `pdrive get` displays it as a warning.
- The storage receives the session headers in addition to `pm-storage-token`, like the Go clients
  that work against the real server; the server time is taken only from the API.
- Memory measured on the process (RSS peak reset by `/proc/self/clear_refs`) rather than by a
  counting allocator, which is impossible without `unsafe` (forbidden in the workspace).

### Known limitations

- Sequential download (one block at a time): throughput of a single stream; parallelism is covered
  in ticket 022 (note added).
- Never tried against the real storage (no file of ours exists before ticket 007): the shape of the
  revision response, the host of the `BareURL`s, the headers accepted by the storage, and whether
  `PageSize` is respected all remain `[S]`; points listed in ticket 009.
- The persistent 503 on a block is tested at the library level (fast retry policy) and not through
  the binary, whose production policy would wait 10 s per attempt; the binary's error path is the
  same as for the other injections, which are tested.
- The declared SHA-1 is only compared once everything has been written to the partial file: a
  wrong file is written in full before being rejected (and then deleted).

### Live tests

No live download (nothing created by us to download; live test in ticket 009). Only
`live_read` (metadata, once) was re-run for the shape comparison inherited from ticket
004: no more "real-only" fields on files; two remaining type differences
(`XAttr` null on the file without attributes and on the test folder created by pdrive), with no
consequence. 6 nodes, all decrypted and verified, 0 refreshes, 2.4 s.
