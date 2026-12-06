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
