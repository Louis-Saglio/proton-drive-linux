# 009 — Live tests: upload and download in the test folder

Depends on: 004, 008

## Objective

Validate the full round trip on the real account, in `proton-drive-linux-tests/` only: upload of
new files, verified download, new revision, revision conflict, and prepare Louis's visual check in
the web application.

## Rules

Those of ticket 004 (re-read `BRIEF.md`), plus: writes **only** under
`proton-drive-linux-tests/run-<timestamp>/`, through a `DriveClient` in sandbox mode; download only
files created by this test; never empty the trash; at the end, put `run-<timestamp>` in the trash
**except** a folder `proton-drive-linux-tests/a-verifier-par-louis/` that keeps a few files for the
check in the web application.

## Work

1. Test `live_transfer.rs` (`#[ignore]`): uploads files of 0 B, 1 B, 4 MiB, 4 MiB + 1 and
   ~20 MiB (seeded pseudo-random contents); re-reads and compares them; uploads a new revision
   and re-reads it; simulates a revision conflict (two uploads from the same expected revision: the
   second must be refused); checks that the list of revisions is consistent.
2. Drops into `a-verifier-par-louis/` a short text, a generated PNG image and a file of
   ~10 MiB with its SHA-256 in a neighbouring file, and writes in `docs/first-run.md` the
   check for Louis to perform in the web application (open, download, compare the SHA-256).
3. Any discrepancy with the fake server → fix the fake server + offline test.

## Acceptance criteria

- Live test passed, or failure documented (step, code, no secret) with the decision taken.
- Times and throughputs measured and noted. `./gate.sh` green.

## Files involved

`crates/proton/tests/live_transfer.rs`, `crates/proton/src/`, `crates/fake-proton/src/`,
`docs/first-run.md`.

## Inherited from ticket 005

- `proton-drive-linux-tests/` **exists** at the root of "My files" (created on 28 Nov by
  `live_metadata.rs`). Find it by its exact name among the active children of the root (the only
  time we go by name), then `Sandbox::TestFolder(its LinkID)`; see `live_metadata.rs`
  (`scenario`) for the skeleton: rehearsal against the fake server first, `run-<UTC time>`
  put back in the trash at the end.
- Observed: children in the trash are **not** listed by `children`; no listing latency
  after a write over 9 checks.

## Inherited from ticket 006

Download has never talked to the real server. Points to observe, and to fix in the fake
server if they differ (`[S]` rules today):
- shape of `GET drive/v2/volumes/{v}/files/{l}/revisions/{r}?PageSize=10&FromBlockIndex=n`
  (`Revision.ID`, `ManifestSignature`, `SignatureEmail`, `Thumbnails[].Type/Hash`,
  `Blocks[].Index/Hash/BareURL/Token`): add a shape probe as in `live_read`;
  `PageSize=10` respected (a short page is taken for the last one);
- host of the `BareURL`s: the `api::BlockUrl` guard only accepts `https://<host>.proton.me/…`
  (lowercase, no port); if the real host is different, the download stops before sending
  anything (`BlockUrl`): decide with full knowledge of the facts;
- does the storage accept our session headers in addition to `pm-storage-token` (as with the Go
  clients); response to an expired token (404 expected);
- `File.ContentKeyPacket` of our files in PKESK v6 and blocks in `SEIPDv2`.
Download only files created by the test, under the test folder: `pdrive get` and
`DriveClient::download` go through the sandbox guard (refusal before any revision or block
request, tested against the fake server).

## Inherited from ticket 007

Upload has never talked to the real server (ticket 007 planned the live test here). To observe,
and to carry over into the fake server (`[S]` rules of `fake-proton/src/upload.rs`):
- response of `POST drive/v2/volumes/{v}/files` (`File.ID`, `File.RevisionID`) and of
  `GET …/links/{l}/revisions/{r}/verification` (`VerificationCode`: 32 bytes? equal to the last
  32 bytes of the `ContentKeyPacket`?); acceptance of our tokens (`200501` otherwise);
- host of the upload `BareURL`s (`api::BlockUrl` guard: `https://<host>.proton.me/…` only;
  otherwise the upload stops before sending anything, draft deleted) and the storage's response
  to a successful upload;
- `delete_multiple` on a draft of ours (the test can cause a failure midway, through a
  source that returns a read error, to observe it);
- **readability in the web application** of a pdrive file (v4 AEAD key, `SEIPDv2` content,
  `MIMEType: application/octet-stream`: the web preview perhaps depends on the type; note what
  Louis sees);
- `pdrive put` uploads from the binary; `IntendedUploadSize` is rounded (nothing below 200,000).

## Inherited from ticket 008

The new revision and the draft cleanup have only talked to the fake server. To observe
on the real one, with no secret in the ticket, and to carry over into `fake-proton/src/upload.rs`
(`[S]` rules of `create_revision`, `delete_revision`, `download::revision`):
- **the first opening of `live-session.json` by this code adds `pdrive_client_uid` to it**
  (atomic rewrite, 0600, other fields intact): check afterwards that the file keeps all its
  fields and that the session still works;
- `POST …/files/{l}/revisions`: shape of the response (`Revision.ID`); **status and code** when
  `CurrentRevisionID` is stale (the fake answers 409/2500 with `ConflictRevisionID`, assumed;
  pdrive re-reads the file anyway) — provoke it with two `upload_revision` calls from the
  same expected revision (the second must end in `RevisionChanged`, no revision created);
- an `upload_revision` whose source fails at the 2nd block: the revision draft must be
  re-read then deleted (`DraftCleanup::Deleted`), the file unchanged;
- 409/2500 from an open revision draft: presence and shape of `ConflictDraftRevisionID` and
  `ConflictDraftClientUID`. No clean way to leave a draft open from the test
  (a failure deletes it): observe only if the occasion arises, otherwise note that the
  shape remains that of the SDKs (`RevisionConflict.cs`);
- `GET …/files/{l}/revisions/{r}?PageSize=1` on a revision **draft**: does it respond, with
  `State: 0`? Otherwise pdrive never deletes its revision drafts (`Kept`, safe but to be
  fixed: for example by relying on `ConflictDraftClientUID` alone);
- `DELETE …/files/{l}/revisions/{r}` on our draft: response (1000? 202?);
- a revision uploaded by pdrive on a file created by pdrive is readable in the web
  application, and the old one appears in the version history;
- `pdrive put --replace` from the binary.

## Implementation notes

### Done

- **`crates/proton/tests/live_transfer.rs`** (`#[ignore]`, single scenario rehearsed first against
  the fake server, in the gate: `rehearsal_against_the_fake_server`). Under
  `proton-drive-linux-tests/run-<UTC time>/`, through a `DriveClient` in `Sandbox::TestFolder`:
  upload of 0 B, 1 B, 4 MiB, 4 MiB + 1 and 20 MiB + 12,345 (seeded pseudo-random bytes),
  verified download and byte-for-byte comparison (report `Matched`/`Matched`/`Valid`
  required); new revision re-read; second `upload_revision` from the same expected revision →
  `RevisionChanged { current }`, history unchanged; raw probes (the only requests outside the
  methods of `DriveClient`, all on our own files of the run): `links`, revision with
  `PageSize=10`, then pages of 2, list of revisions, `POST …/revisions` on a stale
  `CurrentRevisionID`, then on the right one to **deliberately leave a draft open** (read,
  listed, verification data), cleaned up by the next upload; sources that fail at the 2nd block
  (revision and new file) → `DraftCleanup::Deleted`, file intact, name freed; drop into
  `a-verifier-par-louis/<run>/`; `run-…` put in the trash. The report compares with the fake server
  the **shape** of six responses and twelve "facts" (codes, pages, hosts, states); at the end it
  checks that `live-session.json` keeps its fields and its mode 600 (field names only).
- **`crates/pdrive/tests/live_cli.rs`** (`#[ignore]`, rehearsed against the fake server in the
  gate): the binary with the imported session — `mkdir`, `put` (5 MiB + 3), `get` and comparison,
  `put` refused without `--replace`, `put --replace` (1 MiB + 17), `get`, `ls --long`, `rm` of the
  folder; no output must contain a value from the session file (read before and after each
  command, never displayed). Test dependency added: `serde_json` (already in the tree).
- **Version history**: `DriveClient::list_revisions(&LinkId) -> Vec<RevisionSummary>`
  (`RevisionState::{Draft, Active, Obsolete}`, size, `ClientUID`), route
  `GET drive/v2/volumes/{id}/files/{id}/revisions` added to the allowlist (`ReadOnly`, no
  parameter; `…/restore` remains refused, test `the_version_history_is_read_only_…`). The ticket
  requires checking "that the list of revisions is consistent": without it, it is impossible to
  prove that a refused upload created nothing.
- **`MIMEType` from the extension** (`media_type`, table `MEDIA_TYPES` in `drive/upload.rs`,
  case-insensitive; unknown or absent → `application/octet-stream`): the web application's
  preview depends only on this field (`preview.ts:37-49`) and the official Windows client also
  derives it from the extension. Without this, the visual check requested by this ticket (text,
  image) would have shown only a "download" button. Tests: unit (lowercase table, no
  duplicates) and `the_media_type_follows_the_extension_…` (guarded by the fake server).
- **Fake server fixed according to the real one** (`[O]` rules, tests updated): stale
  `CurrentRevisionID` → **409/2511 without `Details`** (was 409/2500 with the active revision,
  assumed); new route `GET …/files/{l}/revisions` (draft listed with its `ClientUID`, `ClientUID`
  null once committed); `GET …/revisions/{r}`: `ClientUID` and signers empty for a draft,
  obsolete fields present (`Thumbnail`, `ThumbnailHash`, `ThumbnailSize`, `SignatureAddress`,
  `IsImported`, `Sdk`, `ThirdParty`), and per block `EncSignature`, `SignatureEmail`, `URL`
  filled in. The offline test that would have detected the code discrepancy is
  `a_revision_committed_elsewhere_right_before_the_draft_is_refused_by_the_server` (it now goes
  through the 2511 response and still requires `RevisionChanged` without any block uploaded) and
  the fake's unit test `a_new_revision_is_opened_only_on_the_current_one_…`.
- `run_name` moved into `tests/common/` (shared with `live_metadata`).
- `docs/first-run.md`: rows 005 and 009 of the table, section "For you to check in the web
  application" (open, version history, `sha256sum -c`). ARCHITECTURE § 4.5
  (MIME type, findings on revisions, history), § 14 (results), § 15 (fake server), § 18
  (risks removed / remaining). Tickets 016 and 022 completed ("Hérité du ticket 009").

### Live test results (28 Nov, once each, `--nocapture`)

`live_transfer`: **passed on the first try**, 59.3 s, 0 refreshes, 0 CAPTCHAs, 0 re-reads
for listing latency, no unexpected responses.

| Step | Upload | Download |
| --- | --- | --- |
| 0 B | 1.11 s | 0.64 s |
| 1 B | 1.65 s | 0.69 s |
| 4 MiB (1 block) | 1.95 s, 2.05 MiB/s | 1.11 s, 3.60 MiB/s |
| 4 MiB + 1 (2 blocks) | 2.12 s, 1.89 MiB/s | 1.09 s, 3.67 MiB/s |
| 20 MiB + 12,345 (6 blocks) | 4.69 s, 4.26 MiB/s | 2.27 s, 8.80 MiB/s |
| new revision 4 MiB + 100 | 2.06 s, 1.94 MiB/s | 1.07 s, 3.73 MiB/s |
| 10 MiB (for Louis) | 3.10 s, 3.22 MiB/s | 1.58 s, 6.33 MiB/s |

(Unoptimized test profile, one block at a time: lower bounds.) Findings:

- All files re-read **identical**, signed manifest valid, declared size and SHA-1 matching,
  `ContentKeyPacketSignature` valid; our verification tokens accepted (no 200501),
  `x-pm-appversion` accepted for blocks.
- `BareURL` (upload and download) on **`zrh-storage.proton.me`**: the `api::BlockUrl` guard works
  as is; the storage accepts our session headers with `pm-storage-token`.
- `PageSize=10` respected (6 blocks at once); pages of 2: `[1,2]`, `[3,4]`, `[5,6]`.
- Second upload from the same expected revision: `RevisionChanged` (pdrive's re-read), nothing
  created. The server, for its part, rejects a stale `CurrentRevisionID` with **409/2511 without
  `Details`** (no open draft): the protection against B249 is therefore **double** (re-read +
  server).
- Open revision draft: `GET …/revisions/{r}?PageSize=1` responds, `State` 0, with our
  `ClientUID`; it is **listed** by `GET …/revisions`; the next upload receives the 2500 that
  names it with `ConflictDraftClientUID` = ours, deletes it (`DELETE` accepted), and succeeds;
  re-reading the deleted draft gives 422/2501.
- Revision and new file whose source fails at the 2nd block: drafts deleted
  (`DELETE …/revisions/{r}` and `delete_multiple`), `POST links` of the deleted draft → 0 links,
  the name is free (retry succeeded).
- `VerificationCode`: 32 bytes, different from the last 32 bytes of the `ContentKeyPacket` (the
  fake server, which draws one at random, is correct).
- Shapes: `links` of our files, draft creation, verification data: 0 discrepancies; revision,
  list, draft read: discrepancies above, fixed in the fake server.
- `live-session.json` afterwards: mode 600, original fields intact (including a `source` field
  unknown to pdrive, preserved) + `pdrive_client_uid`; the session still works (binary tried
  right after).

`live_cli`: **passed**, 21.7 s with the repeat; `mkdir` 0.75 s, `put` 5 MiB 2.08 s
(2.4 MiB/s), `get` 1.86 s (2.7 MiB/s), `put` without `--replace` refused (code 1, expected
message), `put --replace` 1 MiB 1.88 s, `get` 4.05 s, `ls --long` 3.94 s, `rm` 2.54 s. Each
binary command redoes identity, keys, bootstrap and path resolution, hence ~1–2 s of baseline;
the two commands at ~4 s were not explained (the session file cannot be inspected from this
environment to know whether a refresh took place; no error message or retry). No output
contained a secret.

Remaining for Louis: `proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/`
(`bonjour.txt` in two versions, `image.png`, `aleatoire-10Mio.bin`, `aleatoire-10Mio.bin.sha256`)
and the procedure in `docs/first-run.md`. The folders `run-20261128T024649Z` and
`cli-…` are in the Proton Drive trash.

### Choices

- **Raw** write probes (`POST …/revisions` on a stale `CurrentRevisionID`, then on the right
  one): pdrive's re-read by construction prevents the first from being sent; it was the only way
  to observe the server's protection and an open draft, two points inherited from tickets
  007/008. They target only a file created by the run, in the test folder, and a server that had
  accepted the stale request would have stopped the test (`STOP`).
- Non-critical observations (pages of 2, draft read, re-read of a deleted draft) are
  **recorded** even if refused, without stopping the test; everything touching integrity
  (content, history, leftover drafts, output with a secret) stops at the first discrepancy.
- `a-verifier-par-louis/` keeps one subfolder **per run**: re-running the test never hits a
  taken name and never overwrites anything Louis may have opened.
- PNG written by hand (zlib "stored" blocks, CRC-32 and Adler-32 tested) rather than a
  dependency for a test image.

### Known limitations

- **Readability by the web application remains to be confirmed by Louis** (v4 AEAD key,
  `SEIPDv2`, preview based on the `MIMEType`, version history): nothing pdrive can do alone
  proves it; everything that could be proven on the server side has been.
- Throughputs measured in an unoptimized test profile; to be re-measured with `--release`
  (ticket 022).
- `ConflictDraftClientUID` from **another** client was not observed (no other client); the shape
  remains that of the SDKs.
- The two binary commands at ~4 s are not explained (see above).
