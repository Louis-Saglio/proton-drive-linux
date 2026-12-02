# 005 — Metadata writes and the sandbox guard

Depends on: 003

## Objective

Create a folder, rename, move, trash and restore, exactly like the official clients; and the
**sandbox guard** which, in test mode, locally forbids any write outside
`proton-drive-linux-tests/`. First live write test: create that folder.

## Context

- `ARCHITECTURE.md` § 4.5, 14.
- Note 02 § 9 (exact payloads: folder creation — node key generation, passphrase,
  `NodeHashKey`, signatures; rename with `OriginalHash`; move with re-encryption of the
  passphrase, new `Hash`, `NameSignatureEmail`; trash and restore in batches, 1001 responses per
  link), § 12 (codes 2500, 2501, 2000).
- Note 12 § 4.3 (B46/B121: renaming right after a move fails if the local state of the name is
  stale; a single `move-multiple` carrying the target name; no atomic replacement).
- Server time to date the generated keys (ARCHITECTURE § 4.1).

## Work

1. `create_folder(parent, name)`, `rename(node, new_name)`, `move_node(node, new_parent,
   target_name)`, `trash(nodes)`, `restore(nodes)`, with typed errors (name already taken → with
   the conflicting `LinkID` if provided; parent not found; out of sync 2000). Batch results are
   returned node by node. **No** method for permanent deletion or for emptying the trash.
2. `Sandbox` guard: a `DriveClient` built with `Sandbox::TestFolder(link_id)` refuses, before any
   request, a write whose target (or destination) does not have this folder as an ancestor
   (checked by walking up the re-read `parent_link_id`s, never by name); and refuses downloads
   outside the folder (used from ticket 006). Creating the test folder itself at the root is the
   only exception, explicit and named.
3. Fake server: matching routes, **strict**: uniqueness of `Hash` within a folder (2500),
   `OriginalHash` required and verified (2000), signatures and emails present, active parent;
   events not required here.
4. Diagnostic CLI: `pdrive mkdir`, `pdrive mv`, `pdrive rm` (trash).
5. Live test `live_metadata.rs` (`#[ignore]`): creates `proton-drive-linux-tests/` at the root if
   it does not exist; inside it, creates `run-<timestamp>/a`, renames `a` to `b`, creates `c`,
   moves `b` into `c`, trashes `c`, restores it, then trashes `run-<timestamp>` (the test folder
   itself stays). Checks each step by re-reading.

## Acceptance criteria

- Against the fake server: each operation, its error cases, a move followed by an immediate
  rename, and the creation of a folder that can be re-read by the account factory (proof that
  keys, passphrase and signatures are correct).
- The guard refuses (test): renaming a node of the root, moving a node from the test folder to
  the root, trashing the root or the test folder itself, downloading outside the folder — without
  any request reaching the fake server.
- Live test run once, result recorded (and, if it succeeded, Louis will be able to see the folder
  in the web application). `./gate.sh` green.

## Files concerned

`crates/proton/src/{drive.rs,crypto.rs,sandbox.rs}`, `crates/proton/tests/live_metadata.rs`,
`crates/fake-proton/src/`, `crates/pdrive/src/`.

## Out of scope

Upload and download of content (006–008).

## Inherited from ticket 003

- `crypto::name_hash(&NameHashKey, name)` (verified against the SDK vectors recomputed
  separately); a folder's hash key: `UnlockedFolder::hash_key()` (`Err(HashKeyError)` if absent
  or undecryptable: then refuse any write in that folder). The folder's key
  (`UnlockedFolder::key`, private to the crate) serves as the parent key to encrypt the name and
  the passphrase.
- Write routes are added to `api::ALLOWED_ROUTES` with `Effect::Writes` (never replayed).
- The fake server (`fake-proton/src/drive.rs`, `DriveBuilder`) already computes `NameHash` with
  its own HMAC; enforcing the uniqueness of `Hash` per folder remains to be done there (2500).
- The session keys of the name and of the passphrase are not yet kept (rename and move must
  reuse the one for the name, note 02 § 4.3): `crypto::decrypt_and_verify` and
  `unlock_with_encrypted_passphrase` need to be completed to return them.

## Inherited from ticket 004

- Live read test passed (28 Nov): `proton-drive-linux-tests/` **does not exist** at the root, no
  node of that name among the listed children (whatever its type or state). The root contains
  only 5 files, no folder: the shape of a real **child folder** (its `XAttr`, its `NodeHashKey`,
  `Folder.IsImported`…) has never been seen. The live test of this ticket should re-read the
  created folder and compare its shape with that of the fake server, using the tools in
  `crates/proton/tests/live_read.rs` (`record_shape`, `compare_shapes`: field names and JSON
  types, never the values; to be moved to `tests/common/` if several tests use them).
- Fake server identifiers: `fake_proton::realistic_id` (88 characters, trailing `==`, like the
  real ones); the fake server refuses an unencoded `=` in `AnchorID`. Do the same for any new
  identifier fabricated by the fake server.
- The real server answers `Code` 1000 to the `links` batch; `AnchorID` is present even on the
  last page. Root of "My files": no `XAttr`, `Sharing` null.
- `tests/live_read.rs::stop_on_request_error` is the stop rule (9001, 401 after refresh,
  unexpected response); reuse it as is.

## Implementation notes

### Done

- **Crypto** (`crypto.rs`): P1 `random_passphrase` (32 bytes from `getrandom(2)`, base64, 44
  characters), P2+P3 `generate_node_key` (v4 ECC key `Drive key <no-reply@proton.me>`, dated
  **server time − 60 s**), P4 `encrypt_signed`, P5 `encrypt_with_detached_signature`, P6
  `session_key_of` (secret type `SessionKey`), signatures dated at server time. New direct
  dependency `getrandom 0.4` (already in the tree, no additional crate compiled).
- **API** (`api.rs`): five `Effect::Writes` write routes added one by one; no route for
  permanent deletion or for emptying the trash (test). `ApiFailure.conflict_link_id`
  (`Details.ConflictLinkID`, tolerant of an empty `Details` or `[]`); `decode_batch_item` for the
  1001 responses.
- **Drive** (`drive.rs`): `DriveClient { create_folder, rename, move_node, trash, restore,
  check_download }`, `create_test_folder` (the guard's only exception), `NewName`,
  `BatchOutcome`, one dedicated error per operation. Each write **re-reads by ID** the nodes
  touched and refuses (`Changed`, nothing sent) if they are no longer as the caller saw them
  (type, state, parent, `NameHash`; plus revision before a trash). `OriginalHash` = the server's
  `NameHash`, freshly re-read. The result of a write is decoded by `decode_node`, like a listed
  node. `RemoteNode.name_hash` added; `MyFiles` keeps the address of the share (signer).
- **Guard** (`sandbox.rs`, pure): `Sandbox::{Unrestricted, TestFolder(LinkId)}`; pre-check
  without a request (root, test folder, direct children of the root), then the chain of
  `ParentLinkID`s re-read (batches per level) checked by `check_ancestry` (test folder active,
  direct child of the root of "My files"; chain cut, looping or > 256 levels: refusal).
- **Fake server**: `writes.rs` (creation, rename, move, trash, restore, strict rules listed at
  the top of each function with their `[V]/[S]` source); `FakeProton::drive()`; `inspect_node`
  decrypts a node again from the share with `proton_rpgp` alone (signatures, `NameHash`, session
  keys).
- **CLI**: `pdrive mkdir`, `pdrive mv` (like mv(1)), `pdrive rm` (trash), confined to the test
  folder with the imported session; `ls` now shares `open_remote`.
- **Tests**: `tests/drive_writes.rs` (19 tests: each operation, its errors, a move followed by an
  immediate rename, a created folder re-read by the account factory, guard without any request,
  guard on the real ancestors, misplaced sandbox, strictness of the fake server), crypto and
  `sandbox` unit tests, 2 end-to-end tests of the binary. The shape tools and the stop rule of
  `live_read.rs` were moved to `tests/common/`.

### Choices

- Move through the JS SDK's v2 single-node endpoint (`links/{l}/move`) **carrying the target
  name**, rather than `move-multiple` (non-v2 route of the C# SDK): same guarantee (a single
  request to move and rename), and it is the route of the current web client.
- No `XAttr` on folder creation (the JS SDK only sends one with a date): YAGNI as long as the
  engine does not need it.
- `NewName` stricter than the SDKs (≤ 255 bytes, no `/`, NUL, `.`, `..`).
- Trash/restore: a single batch (≤ 100) per call; a node missing from the response is
  `Unknown`, never counted as done.
- With an imported session, the CLI's write commands are **always** in sandbox mode (it is the
  only possible connection before ticket 020, and it is used for the live tests); noted in
  ticket 020.

### Known limitations

- Small window between the re-read and the write: the server protects rename and move
  (`OriginalHash`), but not trash.
- The "anonymous node" path of the move (`NodePassphraseSignature` + `SignatureEmail`) is written
  following the SDK but untested: the fake server does not yet build a node without a signer.
- Undocumented server behaviors carried over as `[S]` in the fake: trashing a node that is already
  in the trash, restoring onto a name that has been taken (2500) or under an inactive parent, moving
  under itself (2000). A `BatchOutcome::Unknown` is not exercised (the fake answers for every link).

### Live test (28 Nov, `live_metadata.rs`, run once)

Succeeded on the first try. `proton-drive-linux-tests/` absent → created at the root. Inside it:
`run-20261128T010427Z/a` created, renamed `b`, `c` created, `b` moved into `c`, `c` moved to the
trash then restored (with `b` inside), `run-20261128T010427Z` put back in the trash; each step
verified by a new listing (names, all signatures valid). 0 refreshes, no CAPTCHA or unexpected
code, 0 re-reads for listing latency, 18.9 s. Shapes of the `links` responses for our folders
(active, and in the trash): 0 differences from the fake server. Observed: children in the trash
are not listed by `children` (the fake's rule moved from `[S]` to `[O]`), and `SignatureEmail` is
indeed the field accepted at creation (uncertainty 1 of note 02 resolved). Louis can see
`proton-drive-linux-tests/` (empty) in the web application, and `run-…` in the trash.
