# 008 — New revision of an existing file, conflicting drafts

Depends on: 007

## Objective

Upload a new version of an existing file **without ever overwriting** a revision that another
device may have created in the meantime, keeping the format of the first revision, and handle the
drafts left behind by an interrupted upload.

## Context

- `ARCHITECTURE.md` § 4.5, 8.1.
- Note 03 § 7 (revision creation, `CurrentRevisionID` → 409, differences from a new file, drafts),
  § 9.
- Note 08 § 5.1 lines 11–13, 26 (a single revision draft; format consistency between revisions;
  deleting the active revision is forbidden).
- Note 12 § 4.2 (B249: a revision uploaded from a stale plan overwrote the one from another
  computer), § 4.3 (B287: a draft blocking after a `ClientUID` change).

## Work

1. `upload_revision(node, expected_revision, source, size, mtime) -> UploadedRevision`:
   `CurrentRevisionID` is mandatory; 409 or equivalent → typed error `RevisionChanged` (never
   forced); same content format as the first revision (v1 stays v1, v2 stays v2).
2. Existing draft: if it is ours (same `ClientUID`, persistent: stored in the session or in the
   configuration), delete it and start over once; if it belongs to another client: typed error
   `DraftByOtherClient` (the caller will retry later).
3. Fake server: revision creation with `CurrentRevisionID`, a single draft per file, format
   consistency required, revision states (draft, active, obsolete).
4. `pdrive put --replace` on an existing file.

## Acceptance criteria

- Against the fake server: new revision re-read identical; remote revision changed between the
  read and the upload → `RevisionChanged`, no new revision; v1 file → v1 revision; our orphaned
  draft → cleaned up, then success; draft from another client → typed error.
- `./gate.sh` green.

## Files involved

`crates/proton/src/{upload.rs,drive.rs}`, `crates/fake-proton/src/`, `crates/pdrive/src/`.

## Inherited from ticket 007

- Uploading a new file exists (`crates/proton/src/drive/upload.rs`,
  `DriveClient::upload_new`): AEAD file key, `SEIPDv2` content key, blocks checked before upload,
  verification token, manifest, xattr, deletion of **our** draft on failure
  (`Route::delete_own_drafts`, `delete_multiple`, only after re-reading the node as a draft). The
  new revision reuses `fill_and_commit` / `upload_block` (blocks, manifest, commit) with the
  **existing** content key (reopened from the `ContentKeyPacket`, which keeps the v1 or v2
  format); a revision's draft is deleted with `DELETE …/files/{l}/revisions/{r}` (E9), a route to
  add, never `delete_multiple` (the file is active).
- `ClientUid` exists (type, `generate`) but `pdrive put` draws a random one on each call: make it
  persistent (imported session or configuration) so that our drafts can be recognized.
- `ApiFailure` only decodes `ConflictLinkID` from `Details`: it also needs `ConflictRevisionID`,
  `ConflictDraftRevisionID`, `ConflictDraftClientUID` (the fake server already sends them,
  `fake-proton/src/upload.rs`, `name_taken`). Today a name held by a draft gives
  `UploadError::AlreadyExists`, just like a name held by a file.
- Drafts remain after `UploadError::DraftUnknown` (creation response lost),
  `CommitUnconfirmed { NotCommitted }` (commit possibly still in flight) and
  `Aborted { draft: Kept(..) }`: these are the "our orphaned draft" cases to clean up.
- The fake server does not yet know revision drafts on an active file (`FakeFile.draft` today
  exists only for a link in state 0).

## Implementation notes

### New revision (`crates/proton/src/drive/upload.rs`)
- `DriveClient::upload_revision(file, parent folder, expected revision, source, size, mtime)
  -> UploadedRevision { revision_id, size, sha1, blocks, confirmed }`. The expected revision is
  an explicit parameter (later `synced.revision_id`), not the one from the `RemoteNode`.
- Order: sandbox guard (`precheck_node`, then ancestors re-read, `Reach::Below`), re-read by ID
  (same parent, active, **active revision = expected**, otherwise `RevisionChanged { current }`
  with no write at all: B249), file key, **existing content key** reopened from the
  `ContentKeyPacket` (the format follows: `SEIPDv1` stays `SEIPDv1`), `POST …/files/{l}/revisions`
  with `CurrentRevisionID`, `ClientUID`, `IntendedUploadSize`, then `fill_and_commit` as is
  (blocks checked before upload, manifest, xattr, single commit).
- Draft refusal: 2500 naming a draft that is **ours** → re-read `State = 0`
  (`GET …/revisions/{r}?PageSize=1`) then `DELETE` (E9), draft reopened **once**; from another
  client (or without `ClientUID`) → `DraftByOtherClient { draft }`, left intact. Any other
  refusal → re-read of the file: revision changed → `RevisionChanged` (we do not depend on the
  undocumented code for a stale `CurrentRevisionID`), otherwise 409 →
  `DraftByOtherClient { draft: None }`, otherwise `DraftRefused`. Failure before commit → our
  revision draft deleted (re-read then E9), never the link. Commit lost → re-read: `ReadBack`, or
  `NotCommitted` if the old revision is still active (draft left in place).
- Decision: `DELETE …/revisions/{r}` also deletes an **obsolete** revision (the history); like
  `delete_multiple`, `Route::new` refuses it and only `Route::delete_own_revision_draft`
  (`pub(crate)`) builds it, after re-reading the draft.

### New-file drafts (`upload_new`)
- 2500 on a pure draft (`ConflictDraftRevisionID` without `ConflictRevisionID`, C# SDK rule):
  ours is deleted (re-read as a draft **in this folder**, then `delete_multiple`) and the draft
  recreated once; another one → `DraftByOtherClient { conflict }` (before: confused with
  `AlreadyExists`); deletion impossible or draft back → `OwnDraftNotCleared`. Covers the leftovers
  of `DraftUnknown`, `CommitUnconfirmed { NotCommitted }` and `Aborted { Kept }`.
- `ApiFailure.conflict: Box<ConflictDetails>` (the four `Details`, each kept only if well formed;
  boxed, otherwise all request errors grew beyond the clippy limit).

### Persistent `ClientUID`
- Choice: it lives **with the session** (`Session::client_uid`, `AuthenticatedClient::client_uid`),
  not in the state database: the diagnostic commands (without a database) need it, and it is what
  the session must keep from one run to the next. The imported session file gains the
  `pdrive_client_uid` field, written atomically **on first open** if it is missing (so before any
  draft); malformed → rejected, never replaced. `upload_new` no longer takes a `ClientUid`
  parameter (it is impossible to pass a different one). ARCHITECTURE § 4.2, § 5 (removed from
  `settings`), tickets 014 and 020 updated (020: reuse the `ClientUID` on reconnection, otherwise
  B287).

### Fake server
- Draft / active / obsolete states (`FakeFile.obsolete_revisions`), `create_revision`
  (`CurrentRevisionID` required, a single draft, 409/2500 with `Details`), commit that makes the
  old revision obsolete, `delete_revision` (draft or obsolete like the real server, 2511 for the
  active one and for the draft of a draft link), `GET …/revisions/{r}` which also serves draft and
  obsolete, format consistency checked for each revision, `FakeDraft::opened`,
  `DriveBuilder::draft` with a real draft (without `ClientUID`), `FakeProton::change_drive_before`.
  Unit tests for each rule.

### CLI
- `pdrive put --replace`: new revision on top of the one just seen; the taken name is learned from
  the server's refusal (no prior lookup, as before) or from the path that designates the file.
  Without the option: `already exists (pass --replace to upload a new version of a file)`.

### Tests (acceptance criteria)
- `crates/proton/tests/revision.rs`: revision re-read identical (1 B, 0 B, 4 MiB + 1; independent
  re-read by `inspect_file`, history kept); revision committed elsewhere before the re-read →
  `RevisionChanged`, no draft requested; committed elsewhere **between** the re-read and the
  draft → server refusal → `RevisionChanged`, no block; v1 file → v1 revision (PKESK v3, SEIPD v1
  blocks), v2 file → v2; our orphan draft (injected, or left by a lost response) → deleted, then
  success; draft from another client (with or without `ClientUID`) → `DraftByOtherClient`,
  untouched; failure midway → draft re-read then deleted, file unchanged; lost commit →
  `ReadBack` / `NotCommitted` without replay; sandbox; new-file draft left by a lost response →
  cleaned up, then success; our draft that cannot be deleted → `OwnDraftNotCleared`.
- `tests/upload.rs`: a name held by another client's draft → `DraftByOtherClient`.
- `tests/session.rs`: `pdrive_client_uid` written once, kept from one run to the next and across
  the refresh, malformed value rejected.
- `pdrive/tests/cli.rs`: `put --replace` (in a folder and by path), re-read by `get`, refusal
  without the option, refusal outside the test folder.
- `./gate.sh` green.

### Known limitations
- **No live test** in this ticket (009 is the live test of the upload and inherits it; points to
  observe added to `todo/009`). What the fake server assumes (`[S]`): the code for a stale
  `CurrentRevisionID`, reading a draft through `GET …/revisions/{r}`, the response to `DELETE`.
  If the real server does not serve drafts through `GET`, pdrive leaves its revision drafts
  (`Kept`): safe, but to be fixed in 009.
- The first time this code opens the real `live-session.json`, it will add `pdrive_client_uid` to
  it.
- Known residual window: a draft re-read as `State = 0` and then committed by an upload of ours
  in flight before the `DELETE` would be refused by the server (2511, active revision): nothing
  is lost.
