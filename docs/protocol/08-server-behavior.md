# Server behavior

## Checks the real server makes

Numbered so that a fake server can cite them. Each rule links to where the protocol describes it.

| # | Rule | Evidence |
|---|---|---|
| 1 | `x-pm-appversion` is required: missing 5001, too old 5003, malformed 2064 ([appversion](01-api.md#x-pm-appversion)) | codes [V], statuses [R] |
| 2 | Wrong password or SRP proof: 422, code 8002 | [R] |
| 3 | An SRP session is single-use | [V] in go-proton-api's server, [S] for the real one |
| 4 | Human verification: 422, code 9001, `Details.HumanVerificationToken` and `…Methods`; replay with two headers ([9001](02-authentication.md#human-verification-9001)) | shape [V], triggers unknown |
| 5 | Second factor: `2FA.Enabled` bit mask, `POST auth/v4/2fa` | [V] |
| 6 | `core/v4/keys/salts` is refused (403, missing scope) outside the window after a password sign-in | [R] [V] |
| 7 | Expired access token: 401; refresh rotates the pair; a refresh token is single-use, a reused one gives 400, code 10013 ([session](02-authentication.md#refresh)) | mechanism [V], codes [R] |
| 8 | 429 with `Retry-After` in seconds and body code 2011 | [V] [R] |
| 9 | A name hash is unique in a folder, drafts included: 422, code 2500, `Details {ConflictLinkID, ConflictRevisionID, ConflictDraftRevisionID, ConflictDraftClientUID}` ([draft conflicts](06-upload-download.md#draft-conflicts)) | [V] |
| 10 | `checkAvailableHashes` answers `AvailableHashes` and `PendingHashes` (drafts, filtered by `ClientUID`) | [V] |
| 11 | One draft revision per file at most: 409 for a second one | [V] |
| 12 | Listing the revisions of a draft link: 422, code 2501; a draft link is deleted as a link, not through its revision | [V] [R] |
| 13 | Deleting an active revision: code 2511 | [V] |
| 14 | `delete_multiple` outside the trash works only on drafts | [V] |
| 15 | Parent missing or trashed: 2501; permission: 2011; folder full: 200300; too deep: 200301; quota: 200002 | [V] |
| 16 | Batch operations answer 200 with `Responses[{LinkID, Response{Code, Error}}]` | [V] |
| 17 | Rename and move carry `OriginalHash`; out of sync: 2000; move requires `NameSignatureEmail` | [V] |
| 18 | `GET …/verification` → `VerificationCode`, `ContentKeyPacket`; token = base64(code XOR the first 32 bytes of the encrypted block, zero-padded) ([token](06-upload-download.md#verification-token)) | [V] |
| 19 | The verification code is the last 32 bytes of the content key packet | [V] on the small-file path, [S] on `/verification` |
| 20 | Without a valid token, storage refuses the block: 422, code 200501 | [V] [R] |
| 21 | Block indices are consecutive from 1 | [V] |
| 22 | The server computes the SHA-256 of each received block and returns it in `Blocks[].Hash` | [V] |
| 23 | An empty block is refused: 400, code 2003 | [R] |
| 24 | Commit: `ManifestSignature` required; `SignatureAddress` is the share member's address; `BlockList` and `State` ignored | [V] |
| 25 | Revision states 0, 1, 2; a commit makes the revision active and the previous one obsolete | [V] |
| 26 | A revision in another format than the file's content key (SEIPD v1 on a PKESK v6 file, or the reverse) is refused ([crypto 1.5](03-cryptography.md#aead-the-crypto-15-format)) | [R] |
| 27 | The server checked that `ContentKeyPacket` is encrypted to `NodeKey` ("Could not verify the nodeKey was used for encrypting contentKeyPacket"), a check since relaxed | [R] |
| 28 | Encrypted block ≤ 5,300,000 bytes, thumbnail ≤ 69,632, xattr ≤ 65,535, upload token 3 h, download token 30 min, draft 4 h | [V] |
| 29 | Success is `Code` 1000, 1001 (batch) or 1002 (asynchronous), in the body and in the `x-pm-code` header | [V] |
| 30 | Volume events: `EventID`, `More`, `Refresh`, types 0 to 3, flags `IsTrashed`, `IsShared` ([events](07-events.md)) | [V] |

Sources: [`driveTypes.ts`] for the [V] rows,
[`go-proton-api/response.go:21-33`], [`henrybear327-go-proton-api/link.go:51-72`],
[`rclone-Proton-API-Bridge/file_upload.go:26-47`]; [R] rows from thread 53609 and rclone #9207,
#9880, #10347. Also observed on the real server [O]: a stale `CurrentRevisionID` gives 409 with code
2511 and no `Details` (the generated types document only the 409).

## Incidents reported by third-party clients

[R] unless noted, from rclone's issues and forum, in 2025–2026:

| Incident | What it teaches about the server |
|---|---|
| Uploads refused with 422, code 200501, on `…-storage.proton.me/storage/blocks`, then 2500 on retries | the verification token is mandatory; the failed draft keeps holding the name |
| CAPTCHA (9001) at sign-in right after a client changed its identifier | a new identifier may be challenged until Proton adjusts |
| 429, code 2011, `Retry-After` of about an hour after bursts of reconnections; "Too many recent API requests" even in the web interface | the limits are per account too |
| Two sessions born from the same refresh token: the second gets 400 "Invalid refresh token" (10013) | refresh tokens are single-use |
| A retried upload re-read an already consumed stream and committed a truncated file (#9722) | the server does not check the declared size or SHA-1 |
| Uppercase SHA-1 in some xattrs (#7345) | xattrs are free-form for the server |
| v6 node keys locked with Argon2: files unreadable in the web application (#9844) | the server accepts them; the official clients do not read them |
| A 502 from storage left a draft that blocked every retry from the same process (#10347) | drafts survive failures |
| Non-ASCII passwords failing with 8002 (#9207, #8993) | the password bytes must be exactly those the account was created with |
| "Our top API resource consumers are all rclone users, by far": 12,615 requests for 2,068 checks in 261 folders without local state (thread 53609) | why Proton insists on events and a local replica |

## Unknown

Not answered by any code, report or observation:

- the rate thresholds per route, and how `Retry-After` is chosen;
- the lifetime of access tokens (about 25 min reported), refresh tokens and idle sessions, and how
  many password or TOTP attempts lock an account;
- how long `keys/salts` stays open after a password sign-in;
- whether a session is bound to the identifier that created it beyond refresh (a refresh under
  another identifier was accepted [O]);
- what the server verifies cryptographically beyond rules 26 and 27: signatures of the manifest,
  passphrase or name, key algorithms and versions, armor;
- the exact derivation of `VerificationCode` on `/verification` (rule 19);
- whether storage needs the session headers besides `pm-storage-token`;
- whether the `XAttr` limit counts plaintext, compressed or armored bytes;
- the exact lifetime of drafts and tokens, which the code never uses;
- what happens to a commit when the revision was restored or the file trashed during the upload;
- event retention, whether an expired cursor always yields `Refresh` and never a truncated page, the
  page size, and whether events can be grouped;
- which folder updates hide changes to children ([rule 3](07-events.md#subtrees));
- the shape of a type 0 event's link, and when a Delete means loss of access on one's own volume;
- whether trashed or draft children ever appear in `children` (trashed ones were not observed [O]);
- the stream and the `my-files` answer of a volume locked after a password reset;
- the behavior with a post-quantum primary address key, and the transport of device verification
  (9002);
- the schedule of the removal of `drive/shares/…` routes and of the switch to Crypto v2.

<!-- links -->
[`driveTypes.ts`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts
[`go-proton-api/response.go:21-33`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L21-L33
[`henrybear327-go-proton-api/link.go:51-72`]: https://github.com/henrybear327/go-proton-api/blob/9ee38cb0a689389c55f85c6cba9304d9352b76e0/link.go#L51-L72
[`rclone-Proton-API-Bridge/file_upload.go:26-47`]: https://github.com/rclone/Proton-API-Bridge/blob/9d772d08d663a66cedbcbef759dd764cce7c8def/file_upload.go#L26-L47
