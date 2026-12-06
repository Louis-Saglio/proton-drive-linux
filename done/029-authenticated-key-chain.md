# 029 — Authenticated key chain: writes and unattended downloads fail closed

Issues: #1, #2, #3, #4 (one design, one acceptance criterion each; each issue stays a distinct
attack to test).

## Problem

pdrive checks signatures and reports them, never blocking (DEVELOPER_GUIDE § Talking to Proton),
like the official SDK. The SDK tolerates failures because it serves interactive apps: years of
legacy nodes were signed under older rules, a person sees the warning and decides. pdrive is an
unattended daemon that encrypts to keys the server supplies and replaces local files. Against a
malicious server, or anyone able to alter API responses, that tolerance gives the following:

- #4: the verification key set of an own address includes keys nothing authenticates (inactive,
  or failing to unlock), so a key planted by the server verifies as the user.
- #2: share and node key signatures are computed and ignored; `tolerate_legacy` turns "not
  signed" into "valid" from `CreateTime`, a clear-text field the server sends. pdrive then
  encrypts new nodes, names and moved passphrases to keys the server may have forged.
- #1: a new revision is encrypted under the session key of the current `ContentKeyPacket`, whose
  signature is never checked on that path. The official SDK does the same (it reuses the content
  key decrypted at node load, whose check is only an author warning).
- #3: the manifest check blocks, but against a signer the server chooses (`core/v4/keys/all`, or
  the file's own node key when there is no signer), so forged content passes and replaces local
  files.

The only key the server cannot forge is the user key, unlocked with the key passphrase.
Everything pdrive encrypts to, or trusts content from, must chain back to it through signatures.

## Decisions

- **Reads stay tolerant and are reported; writes fail closed.** A node whose chain is not
  authenticated can still be listed and shown, with its signature problem in `pdrive status` and
  `pdrive ls --long`. Nothing is encrypted to it or below it.
- **No legacy tolerance.** `tolerate_legacy` goes: a missing signature is `NotSigned`, whatever
  the date. Nodes from before 2021 with unsigned names or hash keys are refused for writes, with a
  named problem. Nothing is released, so no user's legacy data has to be supported; no
  trust-on-first-use pinning, no date exception.
- **Authenticated keys only.** The verification keys of an own address are the address keys
  pdrive unlocked with a token signed by a user key (or, for legacy address keys without a token,
  unlocked by the key passphrase), and not flagged compromised (`Flags` bit 1 unset). Inactive
  keys and keys that failed to unlock verify nothing. This does not break a password reset (see
  below): content stays readable after a reset only once the old keys are reactivated, and a
  reactivated key is active and unlocks through the normal chain. A Signed Key List would not help
  either: the web client builds it from the active keys only
  (`packages/shared/lib/keys/signedKeyList.ts`, `getSignedKeyListWithDeferredPublish`).
- **A password reset is handled, never worked around.** pdrive names each stage of it and
  stops where only the user can act; it never creates or reactivates a volume.
- **Own signers only, in My files.** A manifest, a content key packet signature or a node
  passphrase signature counts only if made by an authenticated key of one of the account's own
  addresses (the node key for the content key packet, itself authenticated). Another user's keys
  (`keys/all`) and the anonymous case (no signer, node key as verifier) are "unverified".

## What to do

### Authenticated key set (#4)

- `crates/proton/src/account.rs` (`unlock_key_chain`, `verification_keys`): build the verification
  list from authenticated keys only; drop the `public_part()` of inactive and failed keys; read
  `Flags` and drop keys flagged compromised. Make the distinction a type (for instance an
  `AuthenticatedPublicKey` only `account.rs` can build), so that no verification can be given an
  unauthenticated key by mistake.

### Authenticated chain (#2)

- `open_my_files`: the share's `PassphraseSignature` must be `Valid` under an authenticated own
  address key, otherwise the share is "unauthenticated" and the root is too.
- Each node: authenticated iff its parent is authenticated and its `NodePassphraseSignature` is
  `Valid` under an authenticated own address key named by `SignatureEmail`. A folder additionally
  needs a `Valid` hash key signature before anything is created in it or renamed in it (a forged
  hash key lets the server test guessed names against the name hashes).
- Carry the result in `RemoteNode` (a closed type, not a boolean: authenticated, or the first
  broken link with its part and `VerificationResult`).
- Refuse, before any request, with a dedicated error naming the broken link: upload of a new file
  into, create folder in, rename in, move into, and move of a node whose own chain is broken (the
  move re-encrypts its passphrase session key). Trash and restore do not encrypt and stay allowed.
- `crates/pdrive`: keep the authentication result in what `engine_read` gives the sync; an action
  refused for it becomes a `Problem` naming the path and the broken link, shown by `pdrive status`
  and not retried every cycle. Read-side signature problems (including names and attributes) are
  reported too, as the guide already promises.

### Content key of a new revision (#1)

- `upload_revision_seen`: verify `ContentKeyPacketSignature` over the session key with the file's
  node key, which must itself be authenticated; refuse unless `Valid` (missing = refused), nothing
  sent. Same check on the packet returned by `/verification`.

### Download verification (#3)

- `signer_keys`: in My files, only authenticated keys of own addresses. No `keys/all` request, no
  node-key fallback for a missing signer: such a revision is "unverified".
- A download counts as verified only if the manifest and the `ContentKeyPacketSignature` are both
  `Valid` under those keys.
- The daemon never downloads an unverified revision and never replaces a local file with one: a
  named problem with the claimed signer instead. `pdrive get` refuses it too (no override flag:
  nothing to support it for).
- If `keys/all` and `fetch_public_keys` have no caller left, remove them with the fake-server
  route and the test that exercised them.

### Password reset

What Proton does, read in the web client (`WebClients`, Drive app,
`legacy/store/_shares/useDefaultShare.ts`, `useLockedVolume/`; `packages/shared/lib/keys/
reactivation/`), not observed on the real service:

1. The reset revokes every session and makes every user and address key inactive: the volume and
   its shares become locked (volume `State` 3), their passphrases encrypted to keys nobody can
   unlock any more.
2. The next time the web app opens Drive and finds no active regular volume, it calls
   `POST drive/volumes`, which reactivates the locked volume with a **new, empty root share and
   folder**; the old tree stays locked beside it.
3. To get the files back, the user reactivates the old keys (old password, recovery phrase,
   recovery file or trusted device). A reactivated user key comes back active, locked with the
   current key passphrase; a reactivated address key gets a new token signed by the current user
   key. Both then unlock through pdrive's normal chain and are authenticated.
4. The web app then restores the locked tree as a folder "Restored files <date>" under the new
   root: its passphrase is re-encrypted and re-signed with the current address key; everything
   below keeps the signatures of the (reactivated) old keys.

What pdrive does at each stage:

- **1, signed out**: the existing "sign in again" path. After signing in, a share whose passphrase
  no active key can decrypt, or no active regular volume (2501 or a locked volume), is a named
  stop: "Proton Drive is locked after a password reset: recover your previous keys in Proton's web
  settings, then restore your files". Never `POST drive/volumes` (no such route in pdrive: keep it
  so, with a test).
- **2, new empty root**: the synced root is no longer the one recorded: the existing root guards
  (`RemoteRootChanged`, `RemoteRootMissing`) stop the daemon, nothing local is deleted. Check that
  the message points to the reset rather than only to `pdrive reset`.
- **3 and 4, keys reactivated and files restored**: the restored tree verifies with the
  reactivated keys like any other; the user points pdrive at it with `pdrive reset` (or `init`).
- **Old keys never reactivated** while some content signed by them is readable (a key left out of
  a partial reactivation): signatures by them read `NoKey`. Keep the fingerprints of the inactive
  keys of own addresses **to name the problem only, never to verify**: "signed by a key retired by
  a password reset and not recovered". Reads report it; writes under it and downloads of it are
  refused.
- Replace the doc comment of `UnlockedAddress::verification_keys` (it states the opposite).

### Documentation, same commit

- DEVELOPER_GUIDE: replace "Node signatures are checked and reported, never blocking" with the
  trust model above (what is authenticated, what each write requires, what reads report), with the
  reason: an unattended client has no one to judge a warning. Update § Known limits (unsigned
  legacy nodes and content signed by inactive keys are refused for writes and downloads;
  collaborator signatures).
- `docs/protocol/04-nodes-and-keys.md` and `06-upload-download.md`: add [V] that the JS SDK
  reuses the content key decrypted at node load for a new revision, without blocking on its
  signature. In `04-nodes-and-keys.md`, the password reset stages above, [V] for what the web
  client does, [S] for the server's answers.

## Tests

One hostile scenario per issue in `fake-proton` (a test-only switch serving forged data; never
reachable from the binary), each asserting that nothing secret leaves pdrive, nothing local is
replaced, and the problem is named:

- #4: an address key served `Active: 0` (and one with a token that does not decrypt) signs a
  share passphrase, a node passphrase and a manifest: none verifies; a key flagged compromised
  verifies nothing.
- #2: forged share and root before a first sync (no block, no node sent); a forged folder
  (upload into it, create in it, rename in it, move into it all refused before any request);
  a pre-2021 `CreateTime` with an unsigned name: still not authenticated.
- #1: a substituted `ContentKeyPacket` (encrypted to the file's public key, signature missing or
  wrong): `upload_revision` refused, no block sent; same with only the `/verification` copy
  substituted.
- #3: a revision signed by a key served from `keys/all` for an address that is not the account's,
  and one with no signer: not downloaded by the daemon, the local file untouched, `pdrive get`
  refuses; the existing test that accepted another user's key is turned into this refusal.
- Password reset, in `fake-proton` from the stages above: (1) all keys inactive and the volume
  locked: a named stop, no request outside the read routes, no local change; (2) a new empty
  root: the root guard stops, nothing deleted locally or remotely; (3–4) a reactivated old user
  key (active, non-primary) and its address keys, a restored tree signed by them: it verifies and
  syncs both ways; a node signed by an inactive key not reactivated: reported with the "retired
  key" problem, write and download refused. The existing test
  `a_file_signed_by_a_former_key_of_the_address_verifies_with_its_public_part` becomes the
  refusal case.
- Normal paths unchanged: a tree pdrive wrote itself syncs both ways as before (the existing suites
  stay green without change to their expectations).

Live test (once, sandbox only): list the sandbox, every node authenticated; upload, new revision,
create, rename, move and download still succeed. A password reset is never exercised live (it
would lock the real account's Drive): the server's answers after a reset stay [S] in the protocol
docs until observed.

## Implementation notes

Done in the ticket's order (#4, #2, #1, #3, password reset), each attack first written as a test
against the fake server.

### Authenticated key set (#4)

- `account.rs`: `UnlockedAddress::verification_keys()` now returns `AuthenticatedPublicKey`s, a
  type only `account.rs` builds: the public part of an address key pdrive unlocked itself (token
  signed by an unlocked user key, or a legacy key unlocked by the key passphrase), active, with
  `Flags` bit 1 set. `Flags` is read (`Compromise`); an absent `Flags` counts as compromised (the
  conservative reading). Inactive keys and keys that fail to unlock contribute nothing.
- Inactive keys of own addresses keep only their OpenPGP key IDs (`SignerKeyId`, read from the
  locked key by `crypto.rs`), to name a `NoKey` signature "by a key retired by a password reset
  and not recovered" (`SignatureFault::RetiredKey`). A key ID never verifies anything.
- `tolerate_legacy` and the two date constants are gone; `CreateTime` is no longer read.

### Authenticated chain (#2)

- `RemoteNode::chain: KeyChain` (`Authenticated` or `Broken(BrokenLink { node, part, fault })`):
  the share's `PassphraseSignature`, then each node's `NodePassphraseSignature`, must be `Valid`
  under an authenticated key of the address the signature names; a folder's hash key signature
  too. `UnlockedFolder::writable()` gives the first broken link.
- Refused before any request, with a dedicated `Unauthenticated(BrokenLink)` variant: upload into,
  create folder in, rename (in a broken folder, or of a node whose current name is not signed by
  the account: the new name reuses its session key), move into, move of a broken node, new
  revision of a broken file. Trash and restore stay allowed.
- `pdrive`: the engine's `ReadState::Active` and `MirrorNode` carry an `Authenticity`, stored in
  `remote_node.unverified` (`SCHEMA_VERSION` 9, no migration). Each run reports every active node
  that is not verified as `Problem::Unverified` ("not verified in Proton Drive (…)"), shown by
  `pdrive status`; a refused write becomes a `Failed` problem naming the broken link, under the
  existing retry schedule. `ls --long` shows the node's own broken link and warns.

### Content key of a new revision (#1)

- `upload_revision_seen` decrypts the file's content key with its (authenticated) node key, then
  requires `ContentKeyPacketSignature` to be `Valid` under that key and no other; missing or
  anything else is `ContentKeySignature(fault)`, before the draft is created. (The first version
  also accepted the link signer's address keys, for older clients: review showed a one-block
  manifest and its `ManifestSignature` then pass as a content key, see § Review below.)
- The `/verification` copy: the packet the server returns there must decrypt to the very key just
  verified, else the upload aborts (`ContentKeyMismatch`) before any block and the draft is
  deleted. That copy carries no signature of its own; key equality is the check.

### Download verification (#3)

- Before any block: the file's chain, its `ContentKeyPacketSignature` and the revision's manifest
  signer must all be the account's own authenticated keys. A revision without a signer, or signed
  by any other key, is `Manifest(UnknownSigner { claimed })`, never fetched. `pdrive get` refuses
  with no override; the daemon reports it and never replaces the local file.
- `keys/all` lost its last caller: removed with `fetch_public_keys`, `PublicKey::from_armored`,
  the `Email`/`InternalOnly` query names, API codes 33102/33103, the fake route, `FakeOtherUser`
  and their tests. `api.rs` now has a test that `GET core/v4/keys/all` and `POST drive/volumes`
  cannot be built.

### Password reset

- `OpenMyFilesError::DriveLocked` when no active key decrypts the share passphrase;
  `NoDriveVolume` (2501) now names both causes. The daemon treats both as "needs attention".
  No volume is ever created.
- `DriveLocked` is returned only when the share's address has inactive keys (what a reset
  leaves); a passphrase no key opens otherwise stays `ShareKey(..)`. The volume's `State` (3 when
  locked, [S]) is not read: the answer of `my-files` for a locked volume is not documented, and
  the 2501 and undecryptable-passphrase paths cover the reset.
- Root guard messages for a changed or missing remote root now say what a reset needs.

### Changed expectations (on purpose, per the ticket)

- `a_file_signed_by_a_former_key_of_the_address_verifies_with_its_public_part` became
  `a_file_signed_by_a_retired_key_of_the_address_is_named_and_not_downloaded`.
- `a_file_signed_by_another_user_verifies_with_their_public_keys_fetched_once` became
  `a_file_signed_by_another_user_or_by_nobody_named_is_not_downloaded`.
- `a_content_key_signature_problem_is_reported_not_blocking` became
  `a_content_key_signature_that_does_not_verify_stops_the_download`.
- The manifest test's `NoKey` case now expects `UnknownSigner`; two CLI tests expect the new
  messages ("no active Drive volume", "by none of the account's keys"). `DownloadReport` lost
  `content_key_signature` (always valid now), so the success paths no longer assert it.

### Tests added

- `fake-proton`: `DriveBuilder::sign_with`, `forge_share`, `forge_node` (`Forgery`),
  `Damage::UnsignedName`, `forged_content_key_packet`, `FakeAddressKey::flags`. Test-only crate,
  never reachable from the binary.
- #4: `keys_that_are_not_authenticated_vouch_for_nothing` (inactive, undecryptable token,
  compromised: share passphrase, node passphrase and manifest), the retired-key test, and
  `account.rs`/`crypto.rs` unit tests (inactive, undecryptable token, compromised, `Flags`
  parsing, key IDs of a signature).
- #2: forged share, forged folder, unsigned or stranger-signed name with a 2020 `CreateTime`
  (`drive_writes.rs`); `nothing_is_uploaded_under_a_share_the_account_never_signed` and
  `a_folder_with_a_forged_key_is_named_and_gets_nothing_uploaded` end to end (`sync_once.rs`).
- #1: `a_content_key_the_file_never_signed_gets_no_revision` (server packet with the old
  signature, unsigned, another file's signature).
- #3: the two download refusals above, the content key refusal, and
  `content_the_account_never_signed_is_not_downloaded_nor_replaces_a_local_file` end to end.
- Reset: stage 1 `a_drive_locked_by_a_password_reset_is_a_named_stop_and_nothing_is_written`
  (only GETs), stage 2
  `a_synced_folder_gone_with_a_password_reset_stops_the_sync_and_names_the_reset`, stages 3–4
  `a_tree_restored_after_a_reset_with_reactivated_keys_verifies_and_is_writable`, and
  `a_node_signed_by_a_retired_key_is_named_and_nothing_is_written_under_it`.

### Review (PR #47)

An independent review found that a valid signature did not prove what the code assumed: Proton
signatures carry no context, and the same keys sign data the server holds in clear (manifests,
Calendar's signed parts by the address key, Contacts' signed cards by the user key). Fixed:

- Content key: the file's own key only, on upload and download (`NotByNodeKey` otherwise).
  Regression test `a_manifest_and_its_signature_moved_onto_a_content_key_are_refused`: a
  one-block manifest and its signature moved onto another file are refused, nothing is sent; with
  the address keys accepted again, the test fails (the revision uploads).
- Share and node passphrases: the signature counts only over the generated shape (44-character
  base64 of 32 bytes), else `UnexpectedContent` (new `VerificationResult` and `SignatureFault`
  variants). Test: a key the server made, locked with a signed calendar text, for a node and
  for the share.
- Address-key tokens: 64 hexadecimal characters before the signature is checked, else
  `UnlockAddressKeyError::TokenShape`. Test: a token that is a contact card the user key signed
  unlocks no key and verifies nothing.
- Rename and move: the current name must be one Linux can hold and equal the name the caller
  saw. Test: a binary name, and a name swapped since the listing.
- Hash keys: the folder's own key only (the address key only at a share's root, where the C# SDK
  signs it), and the generated shapes only (44-character base64, or 32 bytes for C#). Test.
- `DriveLocked` only with inactive keys on the share's address; test of the other case.
- A broken chain at or above the synced folder (the share, an ancestor) is reported on the
  synced folder at every run (`RemoteDrive::root_authenticity`), even with nothing to sync.
  Read-side reports are labelled "Warning:", not "Not synced:".
- Compromised keys are named (`CompromisedKey`, their key IDs kept like retired ones'); content
  key faults no longer name the link's signer.
- A test for the `/verification` copy, a round trip of `remote_node.unverified`, test filters
  naming the batch-read route exactly, no issue numbers in comments, the verification table of
  06 repaired, missing citation links added.
- The fake server now generates passphrases and hash keys in the clients' shape (it used 64 hex
  characters).
- What remains is in DEVELOPER_GUIDE § Known limits (signatures without context): a short text
  signed elsewhere as a name being renamed, and the root's hash key signed by the address key.
- Not done: a hash key signed by a retired key is not named `RetiredKey` (an inline signature's
  issuer is not read). Below the root only the folder's key is accepted, so such a signature is
  `NotByNodeKey`; at the root, a retired address key would mean the share passphrase is locked
  too, which `DriveLocked` already reports.

### Second review (PR #47)

All first-review fixes were confirmed, each by a mutation of its check. Decided and done:

- Hash keys below the root signed by the address key, as older iOS/Android clients signed every
  folder's: kept refused, by the owner's decision. No data was created with those clients, and
  accepting a passphrase-shaped hash key from the address key, though safe from the manifest
  transplant, is not needed by any current data; it will be reconsidered if users hit it. Such
  folders get nothing created, renamed or moved directly in them; this is recorded in § Known
  limits. The refusal is now named accurately: a new `SignatureFault::AddressKeyNotNodeKey` (a
  second check against the signer's own keys, only to name it), carried on
  `RemoteNode::hash_key_fault` and shown by `pdrive status` ("is by the account's address key
  instead of the folder's own key") and `ls --long` ("hash key address key, not node key")
  instead of "a key that is not the account's" and "unknown signer". Tests: the fault and the
  message in `tests/drive.rs`, the `ls --long` column, the status wording.
- Content keys: a download also accepts the authenticated keys of the file's own signers (node
  and active revision), as older clients signed with the address key. That is safe because the
  manifest, checked before any block, signs the hashes of the encrypted blocks. A new revision
  keeps the file-key-only rule, which is what blocks the manifest transplant
  (`ContentKeyUse`). In the transplant regression test, the upload is still refused; the
  download now passes the content key check and then fails on block 1, which the planted key
  cannot decrypt, with nothing written (an expectation changed on purpose). New test
  `a_content_key_an_older_client_signed_downloads_but_gets_no_revision`: such a file downloads,
  gets no revision, and with a manifest by a key of its own is still not downloaded. A content
  key signature by no own key now names no claimed signer on download.
- Messages: a broken hash key says "pdrive creates, renames and moves nothing in it" rather than
  "writes nothing in or under it" (`refused_writes`, unit-tested). The name limit in § Known
  limits no longer cites Calendar (its signed parts contain `/`); no source of such a text is
  known.
- No live test this time: the earlier runs cover the download and hash-key paths, and the change
  only adds accepted keys on download and a naming check on a refusal.

### Deviations and limits

- Stages 3–4 are tested at the `pdrive-proton` level (read, download, create folder) rather than
  as a full two-way sync of a restored tree.
- Stage 2 in the end-to-end test keeps the test folder (the sandbox of an imported session must
  exist), and changes the volume and share; a real reset would also remove the test folder.
- An address key without `Flags` is treated as compromised; the real API always sends it.
- A refused write is retried on the usual schedule (1 minute, doubling up to 1 hour) rather than
  parked until the chain changes; it fails before any write request, and is reported each run.

### Live tests (once, sandbox only, sequential)

- `live_keys`: passed.
- `live_read`: passed. Share signature valid, root writable (chain authenticated); every node of
  the root listing decrypted, verified and authenticated; no shape difference.
- `live_metadata`: passed (create, rename, move, trash, restore; every node of ours authenticated).
- `live_transfer`: passed (upload, new revisions, drafts, download; every node of ours
  authenticated, downloads verified under the new rules).
- A password reset was not exercised live: the server's answers after a reset stay [S].

### Live tests after the review

Run once more, deliberately, because the shape and key checks now gate real data; sandbox only,
sequential.

- `live_keys`: passed.
- `live_read`: passed. Share passphrase signature valid over a passphrase of the generated
  shape, root writable (its hash key accepted); both nodes of the root listing decrypted, verified
  and authenticated; no `UnexpectedContent`, no `NoKey`.
- `live_metadata`: passed (every node of ours authenticated, hash keys by the folder's own key).
- `live_transfer`: passed (new revisions under content keys verified by the file key only;
  downloads verified).
