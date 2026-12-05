# 003 — Drive read: "My files" share, nodes, names, xattr, `pdrive ls`

Depends on: 002

## Goal

`pdrive ls [/path]` lists a folder in "My files": decrypted name, type, real size, modification
date, SHA-1 of the content (from the extended attributes), active `RevisionID`, signature status.
No file content is downloaded.

## Context

- `ARCHITECTURE.md` § 4.4, 4.5.
- Note 02: § 4 (key hierarchy), § 5 (bootstrap `GET drive/v2/shares/my-files`), § 6 (read:
  `folders/{id}/children` then `POST drive/v2/volumes/{v}/links` in batches), § 7 (names and
  `Hash`), § 8 (xattr), § 10 (UID), § 12 (error codes), § 14 (differences between SDKs).
- Note 12 § 4.1 (B212: undecryptable node omitted → read as deleted; never to be reproduced),
  § 4.3 (encrypted vs real size, batches of at most 150).

## Work

1. Domain types: `VolumeId`, `ShareId`, `LinkId`, `RevisionId`, `NodeName` (UTF-8),
   `NameHash`, `Sha1Digest`, `NodeKind { File, Folder }`, `NodeState { Active, Trashed, Draft }`,
   `RemoteNode { link_id, parent, name: Result<NodeName, NameError>, kind, state, revision, size,
   sha1, mtime, signature: VerificationResult }`.
2. Bootstrap: `GET drive/v2/shares/my-files` → volume, share (share key unlocked by the address
   key), root node (node key). 2501 → explicit error "no Drive volume" (**do not create** a
   volume).
3. Listing a folder: all pages of IDs (all or nothing: one failed page makes the whole listing
   fail), metadata in batches of ≤ 100, decryption of each node's key (parent → child chain), of
   the name, of the xattr. **An undecryptable node is returned with its error, never omitted.**
   Invalid signatures are reported, not blocking.
4. Resolving a display path (`/a/b`) by successive listings (exact name comparison).
5. Function `name_hash(parent_hash_key, name)` = lowercase hexadecimal HMAC-SHA256 (will be used
   for writes).
6. Fake server: routes `drive/v2/shares/my-files`, `folders/{id}/children` (`AnchorID`
   pagination), `drive/v2/volumes/{v}/links`; the account factory can create an encrypted tree
   (folders, files with xattr) directly with `proton-rpgp`, including a node whose name is
   corrupted.
7. `pdrive ls [--long] [/path]`.

## Acceptance criteria

- Against the fake server: a 3-level test tree is listed with the right names, sizes, mtimes,
  SHA-1; pagination over > 1 page of children; > 100 children (several batches); the node with
  the corrupted name appears with an error and is not omitted; a page returning a permanent 503
  makes the listing fail (no partial listing).
- `name_hash` verified against an independently computed vector (JS reference implementation or
  documented test data).
- `pdrive ls` end to end (binary + fake server).
- `./gate.sh` green.

## Files involved

`crates/proton/src/{drive.rs,crypto.rs,ids.rs}`, `crates/fake-proton/src/`,
`crates/pdrive/src/`, `crates/pdrive/tests/`.

## Out of scope

Writes, download, events. The live test of this layer is ticket 004.

## Inherited from ticket 001

- The route allowlist is **exact** (`api::ALLOWED_ROUTES`, ARCHITECTURE § 4.1): add every Drive
  route that is read here, with a `{id}` pattern that accepts only one opaque identifier segment
  (`[A-Za-z0-9_=-]+`), and the query parameters (`Page`, `PageSize`, `AnchorID`…) through a typed
  field of `Route`, never by free concatenation. Tests: an `{id}` containing `/`, `..`, `?` or
  empty is rejected.
- Only GETs are replayed today: `POST drive/v2/volumes/{v}/links` (batch read) must be explicitly
  marked "no effect, replayable".
- Put the global rate limiter (token bucket, ARCHITECTURE § 4.1) in place here, before the batch
  listings: it does not exist yet.

## Inherited from ticket 002

- `account::unlock_account_keys(&client, &user.keys)` returns `AccountKeys`: unlocked user keys
  (primary first), addresses sorted by `Order`, **disabled ones included** (old shares remain
  encrypted to them), each with its unlocked keys (`UnlockedAddress::keys()`) and its signing key
  (`primary_key()`: first active key, `None` if it could not be unlocked — we never sign with
  another one). Share key: passphrase decrypted by the keys of **the share's address** (found by
  `AddressId`), signature verified with the public keys of `creatorEmail` (note 04 § 6.3).
- `crypto` already provides `LockedPrivateKey::unlock(&[u8])`, `decrypt_message(&ArmoredMessage,
  &[&UnlockedPrivateKey]) -> Plaintext` (erased on drop) and `verify_detached(data,
  &DetachedSignature, &[&PublicKey], ServerTime) -> VerificationResult` (server time + 60 s, like
  the SDKs); the `from_armored` constructors are `pub(crate)`. A node key is unlocked with these
  building blocks. The profile is `DEFAULT_PROFILE`; AEAD encryption of new files will come in
  ticket 007.
- Not handled: the `Flags` of address keys (bit 1 "not compromised" for verifying, bit 2 "not
  obsolete" for encrypting); to be read if a share depends on them.
- Fake server: `FakeUser::generated(name, address, key_passphrase)` and the factories
  `fake_proton::{user_key, address_key, legacy_address_key}`, directly on `proton_rpgp`;
  `KeyMaterial` is the unlocked key to reuse to encrypt a share key.

## Implementation notes

Done (28 Nov):

- **Identifiers** (`crates/proton/src/ids.rs`): `VolumeId`, `ShareId`, `LinkId`, `RevisionId`,
  validated at deserialization (`[A-Za-z0-9_=-]{1,256}`): a booby-trapped identifier returned by
  the server can never become a request path.
- **Pattern-based allowlist** (`api.rs`): `{id}` = one opaque identifier segment; typed query
  parameters (`QueryName::AnchorId`, allowed route by route, opaque value, `=` encoded as `%3D`,
  repetition rejected); each route carries its `Effect` (`ReadOnly`/`Writes`), which decides
  replay: `POST volumes/{id}/links` is the only HTTP write marked as having no effect. Tests:
  empty `{id}`, `..`, `/`, `?`, `%2F`, extra or missing segment, different method.
- **Global limiter** (GCRA, 10 requests/s, bursts of 20, every attempt counted), tested as a pure
  function on explicit `Instant`s.
- **Crypto** (`crypto.rs`): `decrypt_and_verify` (embedded signature),
  `unlock_with_encrypted_passphrase` (S-KEY sequence, strict UTF-8 passphrase, signature returned
  alongside the key, never blocking), `NameHashKey` (erased on drop), `name_hash` (lowercase
  hexadecimal HMAC-SHA256; verified against the two JS SDK vectors **recomputed independently**
  with Python's `hmac` module, plus a non-ASCII name).
- **Drive** (`drive.rs`): the ticket's types (`NodeName`, `NodeKind`, `NodeState`, `Sha1Digest`,
  `ModificationTime`, `Attributes`, `Signatures`, `RemoteNode`…), `open_my_files` (2501 → "no
  Drive volume", no volume created), `list_folder`, `resolve_path`, `DisplayPath`, xattr reading
  as tolerant as the JS SDK (wrongly typed field = unknown), RFC 3339 dates of both SDKs (`Z`,
  `+01:00`, `+0100`, 0 to 9+ decimals). Calendar arithmetic shared in `time.rs` (the `Date`
  header parser uses it too).
- **Fake server**: `DriveBuilder` (share, `root` root, folders, files with compressed and signed
  xattr, drafts, damage kinds `UndecryptableName` / `NameSignedByStranger` /
  `UndecryptableNodeKey`), all done with `proton_rpgp` and its own HMAC; routes `my-files`,
  `children` (`AnchorID` pagination, adjustable page size), `links` (batches ≤ 100, unknown IDs
  omitted); targeted permanent failures (`fail_matching`); `omit_from_batches` (node deleted
  between the listing and the batch); `FakeUser::generated_with_address_key`.
- **CLI**: `pdrive ls [--long] [--session-file] [/path]`; `whoami` and `ls` share the session
  opening and unlocking.

Acceptance criteria, and the tests that prove them:

- 3-level tree (names, sizes, dates, SHA-1, revision, signatures):
  `a_three_level_tree_lists_with_names_sizes_times_and_digests`;
- several pages of children: `every_page_of_children_is_read` (23 children, pages of 5);
- more than 100 children: `more_than_a_batch_of_children_is_read_in_several_batches` (batches of
  100 then 30);
- node with a corrupted name returned with its error, not omitted:
  `a_node_that_cannot_be_decrypted_is_listed_with_its_error` (and undecryptable key, signature
  from a stranger), `ls_lists_the_root_of_my_files` on the binary side;
- page with a permanent 503 → no partial listing: `a_page_that_keeps_failing_fails_the_whole_listing`
  (no batch is even requested), `a_failing_batch_fails_the_whole_listing`,
  `a_node_missing_from_its_batch_fails_the_listing_instead_of_vanishing`;
- `name_hash`: `name_hash_matches_independent_vectors`;
- `pdrive ls` end to end: `crates/pdrive/tests/cli.rs` (`ls_*`, 5 tests);
- `./gate.sh` green.

Choices:

- **Stricter than the SDKs**: any discrepancy (ID missing from its batch, node moved between the
  two calls, inconsistent pagination, unknown type or state) makes the whole listing fail rather
  than returning a list with holes; the caller retries. This is the remote counterpart of the
  rule "incomplete observation → nothing is deduced".
- The root is decoded from the `my-files` response itself (like the C# SDK), without a second
  call.
- Signatures: the JS SDK's date tolerances are kept; verification keys limited to the account's
  addresses (a collaborator → `NoKey`, reported).
- `jiff` dropped in favor of a home-made RFC 3339 parser (ARCHITECTURE § 2 updated).
- Dependencies optimized in `dev`/test (`[profile.dev.package."*"] opt-level = 2`): 28 s → 0.5 s
  for the Drive tests; ARCHITECTURE § 2.
- Short `ls`: active nodes only; `--long` also shows drafts and trash. An undecryptable entry is
  still printed (`<name cannot be decrypted>`), explained on stderr, exit code 0 (the listing is
  complete).

Known limitations:

- No live test in this ticket: that is ticket 004 (assumptions to verify are listed in its
  "Inherited from ticket 003" section).
- `ContentKeyPacket` not read and file key not kept (ticket 006); session keys of the name and of
  the passphrase not kept (ticket 005); uniqueness of `Hash` not enforced by the fake server
  (ticket 005).
- `resolve_path` re-reads each folder of the path (no cache): sufficient for a diagnostic tool;
  the daemon will work on its mirror.

ARCHITECTURE.md updated (§ 2, § 4.1, § 4.5, § 11); tickets 004, 005 and 006 completed with an
"Inherited from ticket 003" section.

Measured detail of the build-profile change, kept from ARCHITECTURE.md § 2 when it was folded into
the developer guide: the slow case was a listing of 130 nodes (S2K unlocking of each node key),
28 s unoptimized, 0.5 s with the dependencies at `opt-level = 2`.
