# 004 — Live tests: read (identity, keys, root listing)

Depends on: 003

## Objective

Validate the whole 001–003 chain on Louis's real account, read-only: imported session, refresh,
keys, Drive bootstrap, listing of the "My files" root with names and metadata. Fix the code and
harden the fake server with every discrepancy found.

## Rules (BRIEF.md, section "Tests on Louis's real account" — re-read before starting)

- Session: `PDRIVE_LIVE_SESSION=$HOME/.config/hermes-proton-drive/live-session.json`. Never an SRP
  login, never a new session. The file is rewritten on every refresh.
- **Read-only in this ticket.** Listing the names and metadata of the root is allowed; **do not
  download, decrypt or display the content of any file.** (Names are only shown in the local test
  report, not in the committed notes: write only counts and types in the notes.)
- Do not display any token, any key, anything from the content of `live-session.json`.
- Stop the live tests immediately on: 9001, 401 after refresh, unexpected response. Record it in
  this ticket (section "Live test results") and continue the work against the fake server.
- `#[ignore]` tests, outside `gate.sh`, `--test-threads=1`.

## Work

1. Test `crates/proton/tests/live_read.rs`: identity, keys, bootstrap, root listing; checks that
   each node has a decrypted name or an explicit error, a type, and for a file a `RevisionID`;
   counts valid/invalid signatures; checks whether `proton-drive-linux-tests/` exists (without
   creating it: that is ticket 005).
2. Every discrepancy with the fake server (shape of a response, missing field, error code, header)
   becomes a fix to the fake server **and** an offline test that would have caught it.
3. Add at the top of `docs/first-run.md` (create the file if needed; it will be completed by
   ticket 024) a dated section "What has been verified on the real account".

## Acceptance criteria

- The live test passes, or its failure is documented precisely (step, code, no secret) with the
  decision taken.
- The result is recorded: number of nodes listed, number of decryption errors, signatures, whether
  a refresh was observed, total time.
- The discrepancies found are covered by offline tests. `./gate.sh` green.

## Files involved

`crates/proton/tests/live_read.rs`, `crates/proton/src/`, `crates/fake-proton/src/`,
`docs/first-run.md`.

## Inherited from ticket 003

- `pdrive ls [--long] [/path]` and `drive::{open_my_files, list_folder, resolve_path}` exist; the
  live test can rely on these functions (and `pdrive ls --long /` gives an overview, but its names
  do not go in the committed notes).
- Assumptions to confront with the real server (each is an `[S]` rule of the fake server or a
  strict refusal by the client): identifiers in `[A-Za-z0-9_=-]{1,256}` (otherwise the response is
  refused); `AnchorID` accepted encoded as `%3D`; real page size of `children` (fake: 150);
  presence or absence of trashed children and drafts in `children`; only `State` 0/1/2 and `Type`
  1/2 encountered (any other makes the listing fail); `NodeHashKey` present on every folder; shape
  of `my-files` (root in `Link`, null `ParentLinkID`); `SignatureEmail` of Louis's nodes = one of
  his addresses (otherwise `unknown signer` signatures).
- The limiter (10 requests/s, bursts of 20) applies: a root listing makes 1 page + 1 batch, that is
  a handful of requests together with identity, keys and bootstrap.

## Implementation notes

Done (28 Nov):

- **`crates/proton/tests/live_read.rs`**: the live test `reading_my_files_on_the_real_account`
  (`#[ignore]`) chains `core/v4/users`, key unlocking, `open_my_files`, `list_folder` of the root,
  then three raw read probes (`my-files`, `children`, `links` of the listed children) and, as the
  **last** request, an `AnchorID` probe (= first child, encoded `%3D`). It counts per node the
  type, state, errors on name / key / attributes / hash key, revision, known attribute fields, and
  the signatures per part (valid, invalid, unsigned, unknown signer, absent); it looks for
  `proton-drive-linux-tests` by exact name, without creating anything. It prints no name, no
  identifier, no token: only counts, types, and the **shape** of each response (field paths and
  JSON types, never the values), compared with that of a reference fake server (folder, subfolder,
  two files). It stops at the first 9001, 401 after refresh or unexpected response
  (`stop_on_request_error`, taken from `live_keys`).
- **Rehearsal in the gate**: the same report runs against the fake server
  (`rehearsal_against_the_fake_server`, `the_sandbox_is_found_by_exact_name_only`,
  `shapes_name_paths_and_types_without_values`): the live test happens only once per ticket, and
  it must not be lost to a bug in the test itself.
- **Fake server hardened** from the discrepancies found (rules marked `[O]`, a new tag "observed by
  our live tests", documented at the top of `fake-proton/src/lib.rs`): identifiers shaped like the
  real ones (`realistic_id`: 88 characters, trailing `==`); `AnchorID` present on the last page
  too; unencoded `AnchorID` (raw `=`) refused `[S]`; root without `XAttr`; `Sharing` null;
  `InviteeSharePassphraseSessionKeySignature` and `InviterSharePassphraseKeyPacketSignature` null
  on the share; `Photo` null on the revision; `DriveBuilder::file_without_attributes` (revision
  without `XAttr`).
- **Offline tests that would have caught each discrepancy** (`crates/proton/tests/drive.rs`):
  `every_page_of_children_is_read` (exactly 5 pages: a client that followed the `AnchorID` of the
  last page would send a 6th; anchors encoded `%3D%3D`, no raw `=`),
  `a_single_page_with_an_anchor_but_no_more_is_the_whole_listing`,
  `a_file_without_extended_attributes_is_listed_with_its_metadata_unknown`,
  `the_root_of_my_files_has_no_extended_attributes_like_the_real_one`; and in `fake-proton`,
  `realistic_ids_look_like_the_real_ones`. The client needed no fix: it already stopped on `More`,
  already encoded `=` and already rendered missing attributes as unknown; these tests lock that in.
- **`docs/first-run.md`** created, with the dated section "What has been verified on the real
  account" (tickets 001, 002, 004); ticket 024 will complete it.

## Live test results

Run once, on 28 Nov, with the command from `CLAUDE.md` with `--nocapture`: **passed**.

- Keys: 1 user key, 5 address keys on 5 addresses, 0 failures.
- "My files": share signature valid; root = active folder, name, key and hash key decrypted, valid
  signatures (key, name, hash key), no extended attributes.
- Root: **5 nodes listed**, all active files, each with a revision; **0 decryption errors** (names,
  keys, attributes); signatures: node keys 5/5 valid, names 5/5 valid, attributes 4 valid + 1
  absent (the file without `XAttr`), 0 invalid, 0 unknown signer (`SignatureEmail` = an address of
  the account, assumption confirmed). Size, SHA-1 and date known for 4 files out of 5.
- `proton-drive-linux-tests/`: **absent**.
- Raw `children` page: 5 identifiers of 88 characters, all ending in `=`, `More = false`, `AnchorID`
  **present** nonetheless; `Code` 1000 on `my-files`, `children` and `links`.
- `AnchorID` = first child, encoded `%3D`: accepted, page = the following children ("after this ID"
  semantics, the same as the fake server's).
- **No refresh** (the access token was valid); 9 requests; **0.6 s** in total.
- No 429, no 9001, no unexpected response.
- Shape discrepancies noted (all handled above, unless mentioned): `my-files` — `Link.Folder.XAttr`
  null, `Link.Sharing` null, two invitation signature fields null; `children` — `AnchorID` string
  on the last page; `links` — `File.ContentKeyPacket`, `File.ContentKeyPacketSignature`,
  `ActiveRevision.ManifestSignature` (**deferred to ticket 006**, which will build real key packets
  and manifests), `ActiveRevision.Photo` null, `ActiveRevision.XAttr` sometimes null. The remaining
  discrepancies (`Folder.*` in `links`) come only from there being no folder at the root.

Assumptions of ticket 003: confirmed — identifier format, `AnchorID` encoded `%3D`, shape of
`my-files` (root in `Link`, null `ParentLinkID`), `NodeHashKey` on the root, only `Type` 1/2 and
`State` 1 encountered, `SignatureEmail` of the account, limiter (9 requests, no visible wait).
**Not verifiable on this account** (root of 5 files with no folder, no visible drafts or trash):
real page size of `children`, presence of trashed children and drafts, `NodeHashKey` of a child
folder. The fake server keeps its (stricter) `[S]` rules for them; ticket 005 will see the shape of
a real folder.

Choices:

- The `AnchorID` probe is the last request: had the server refused it, nothing else would have gone
  out afterwards (BRIEF stop rule), and the refusal would have been reported, not panicked on.
- The names of Louis's files are printed nowhere, even in the local report: the search for the test
  folder is done by comparison, the rest does not need them.
- The test was not re-run after the fake server was hardened (once per ticket); the offline
  rehearsal guarantees that the report still works.
- File without remote SHA-1: decision written in ARCHITECTURE § 6.2 (a different revision counts as
  a content change; "same content" is never deduced from an absence); how to verify its download is
  to be decided in ticket 006 (proposal in the ticket).

Limits:

- No real pagination observed (5 children): the page size remains unknown.
- `pdrive ls` was not run on the real account (it goes through the same functions as the test, and
  its names would have taught nothing more).

ARCHITECTURE.md updated (§ 4.5 real findings, § 6.2 unknown remote SHA-1, § 14 test result, § 15
`[O]` tag, realistic identifiers and shape comparison). Tickets 005 and 006 completed with an
"Inherited from ticket 004" section.
