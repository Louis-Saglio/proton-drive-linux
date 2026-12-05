# API conventions, errors and limits

## Hosts

- API: `https://drive-api.proton.me`. Every path in these files is relative to it, whatever its
  prefix (`drive/`, `core/`, `auth/`, `data/`) [V] [`js/config.ts:20`]
  [`cs/ProtonDriveDefaults.cs:7-9`]
  [`windows-drive/…/Proton.Drive.App/ProtonDrive.config.json:8-15`]. Native clients use
  `{product}-api.proton.me` [V] [`proton-clients/…/env/prod.rs:47-51`].
  `mail.proton.me/api`, the default of go-proton-api, is deprecated for Drive [R] (thread 53609).
  The SDK README requires every request to go to the official domain, with no proxy or rewriting
  [V] [`sdk/README.md:45`].
- Account pages (browser sign-in, human verification): `https://account.proton.me`, derived from
  the API host by replacing `drive-api.` with `account.` [V] [`cli/config.ts:95-100`].
- Block storage: absolute `BareURL`s returned by the API, on other hosts. [O] Upload and download
  URLs on `zrh-storage.proton.me`; [R] errors reported from `…-storage.proton.me/storage/blocks`.
- Deprecated: every `drive/shares/{shareID}/…` route (links, folders, files, events) is marked
  `@deprecated` in the API types in favor of `drive/v2/volumes/{volumeID}/…` [V]
  [`driveTypes.ts:787-792`]. Proton announced on 2026-09-16
  that superseded routes would be removed "within 12 months" [R] (thread 53609).

## Request headers

| Header | Value | When |
|---|---|---|
| `x-pm-appversion` | client identifier, see below | every request, authenticated or not |
| `x-pm-uid` | session `UID` | authenticated requests and the refresh |
| `Authorization` | `Bearer <AccessToken>` | authenticated requests |
| `Accept` | `application/vnd.protonmail.v1+json` | JSON requests (JS SDK) |
| `Content-Type` | `application/json` | JSON bodies |
| `Language` | e.g. `en` | optional |
| `x-pm-drive-sdk-version` | `js@<v>` or `dotnet@<v>` | sent by the official SDKs only |
| `x-pm-human-verification-token`, `x-pm-human-verification-token-type` | see [human verification](02-authentication.md#human-verification-9001) | replay after code 9001 |
| `pm-storage-token` | the block's `Token` | block storage requests |

[V] [`js/internal/apiService/apiService.ts:175-183`]
[`account/js/apiClient.ts:34-72`]
[`cs/Http/SdkHttpClientFactoryDecorator.cs:29`]
[`go-proton-api/client.go:157-172`]. A client that does not embed the SDK has no SDK version to
declare; the server labels nodes and revisions created "via the Drive SDK" with an `Sdk` flag, most
likely from this header [S] ([nodes](04-nodes-and-keys.md#loading-nodes-in-batches)).

## Response headers

- `Date` (or `x-pm-date`): the server time. The official clients feed their OpenPGP clock with it,
  so that keys and signatures are dated by the server, not the local clock [V]
  [`cli/api/serverTimeHook.ts:5-23`]
  [`cs/Proton.Sdk/Cryptography/CryptographyTimeProvisionHandler.cs:13-16`]
  [`go-proton-api/response.go:135-144`]. See [clock](03-cryptography.md#clock).
- `Retry-After`: seconds, on 429 and 503 [V] [`go-proton-api/response.go:147-170`].
- `x-pm-code`: the `Code` of the body, also as a header [V]
  [`driveTypes.ts:9342-9344`].
- `x-pm-drive-requirements` (a feature mask such as `drive=1 photos=2`) and
  `x-pm-drive-platform-requirements` (`required=2.0.0 suggested=9.9.9`, compared with the SDK
  version): the official CLI prints a message when the server asks for a newer client [V]
  [`cli/api/apiRequirements.ts:32-100`].
- A `Session-Id` cookie is set; clients working with tokens ignore it [V]
  [`go-proton-api/server/router.go:188-206`].

## `x-pm-appversion`

- Form `{clientID}@{version}`; `clientID` is two or three hyphen-separated segments: platform,
  product, optional section [V] [`WebClients/…/fetch/headers.ts:21-24`].
- Third-party clients: `external-drive-{name}@{semver}-{channel}+{suffix}`, `{name}` in lowercase
  letters and underscores, `{semver}` = `major.minor.patch`, `{channel}` optional among `stable`,
  `beta`, `alpha`, `+{suffix}` optional build metadata. Examples:
  `external-drive-myapp@1.2.3-stable`, `external-drive-photo_backup@1.0.0-alpha+abc123f` [V]
  [`sdk/README.md:49-62`]. No hyphen inside the name ("sdkclijs not sdk-cli-js") [V]
  [`cli/proton-drive.ts:7`]: [R] a hyphen there is refused with 400, code 2064. rclone
  sends `external-drive-rclone@X.Y.Z-stable` [V] [`rclone/protondrive.go:156-163`].
- Reserved for Proton: `cli-drive`, `cli-drive-<distro>` (an unmodified official CLI repackaged by a
  distribution), `windows-drive` [V] [`sdk/cli/README.md:37-39`]. Impersonating an official
  client is forbidden and may stop working at any time; a specific version can be blocked [V]
  [`sdk/README.md:46`].
- Proton uses the header to check that the client protects data integrity: "misuse makes uploads
  fail" [R] (thread 53609). Missing header: 400, code 5001; too old: 400, code 5003 [V]
  [`go-proton-api/response.go:21-33`]. [R] A 422 with code 2028 "This version of the app is no
  longer supported" was also reported (rclone #9764).
- [O] An `external-drive-…` identifier is accepted on the authentication, refresh, Drive read,
  write, transfer and event routes, with no CAPTCHA. A session created under another identifier
  (rclone's) was refreshed under it without objection.
- [R] A brand-new identifier can trigger human verification at sign-in until Proton adjusts:
  "Sometimes this can happen with new clients" (rclone #9397).

## Rules for third-party clients

From the SDK README [V] [`sdk/README.md:11-73`]:

- The SDK is "not yet ready for third-party production use"; personal non-commercial projects are
  allowed. Without the SDK, a client "must implement the same correctness and safety guarantees":
  appropriate caching, event-based sync, parallelism limits, exponential backoff. Non-compliant
  clients may be rate-limited or blocked.
- Sync by events: "Do not poll the API or perform frequent recursive traversals of the file tree",
  on pain of rate limiting of the application and of the account.
- No Proton logo, trademark or design element; any credentials prompt displays that the application
  is third-party, suggested text: "This is a third-party application not officially supported by
  Proton."

From Proton engineers on the rclone forum [R] (thread 53609): poll the event stream at most every
30 s; "Proton drive is meant for clients with a local replica of the remote state which keeps it up
to date by polling for changes"; the block verification token has been mandatory since early 2024
(rclone runs under a temporary exemption); after the SDK release and a grace period, third-party
clients must adopt it "or fully emulate its safety, correctness, and availability features".

## Envelope

- Every JSON response carries `Code`. Success: `1000` (OK), `1001` (multi-status), `1002`
  (accepted, processed asynchronously). The JS SDK counts a request as successful only if the HTTP
  status is 2xx **and** `Code` is one of these [V]
  [`js/internal/apiService/errorCodes.ts:9-21`]
  [`js/internal/apiService/apiService.ts:200-206`].
- Error body: `{ "Code": <int>, "Error": "<message>", "Details": { … } }`; `Details` has a
  route-specific shape [V] [`driveTypes.ts:3304-3311`]
  [`go-proton-api/response.go:35-51`]. The HTTP status is most often 422, sometimes 409 or 400
  [V] [`cs/Proton.Sdk/Api/Http/HttpResponseMessageExtensions.cs:18-50`].
- Timestamps (`CreateTime`, `ModifyTime`, `TrashTime`…) are Unix seconds [V]
  [`js/internal/nodes/apiService.ts:858-860`].
- Identifiers (`VolumeID`, `ShareID`, `LinkID`, `RevisionID`, `EventID`…) are opaque strings ("An
  encrypted ID") [V] [`driveTypes.ts:3326-3327`]. [O] 88
  characters of URL-safe base64 ending in `=`; a `=` sent percent-encoded (`%3D`) in a URL is
  accepted. The official CLI recognizes a node UID by
  `([a-zA-Z0-9=_-]{88,108}|[a-zA-Z0-9_-]{22})~…` [V] [`cli/cli/paths.ts:462-464`].
- Binary fields: standard base64 with padding (`BinaryString`), lowercase hexadecimal
  (`HexBinaryString`), or ASCII-armored OpenPGP (`PGPMessage`, `PGPSignature`, `PGPPrivateKey`) [V]
  [`driveTypes.ts:3326-3409`].

### Multi-status responses

Batch operations (`trash_multiple`, `restore_multiple`, `delete_multiple`, `move-multiple`,
`remove-mine`) answer [V] [`driveTypes.ts:6940-6947`]:

```json
{ "Code": 1001,
  "Responses": [
    { "LinkID": "<id>", "Response": { "Code": 1000 } },
    { "LinkID": "<id>", "Response": { "Code": 2011, "Error": "...", "Details": {} } } ] }
```

An entry fails if its `Code` is absent or not a success code, or if `Error` is present [V]
[`js/internal/nodes/apiService.ts:716-738`]. A requested ID missing from
`Responses` is counted as a success by the JS SDK and as "not found" by the C# SDK [V]
[`js/internal/nodes/apiService.ts:730-737`]
[`cs/Nodes/Move/NodeMoveOperation.cs:242-247`]: its outcome is
unknown. The C# SDK accepts only 1000 as a per-item success [V]
[`cs/Proton.Sdk/Api/ApiResponse.cs:12`].

## HTTP statuses

| Status | Meaning |
|---|---|
| 401 | expired access token or dead session; refresh then replay once ([session](02-authentication.md#session)) |
| 403 | missing scope, `Details.MissingScopes` (e.g. `["full","locked"]`); not a dead session |
| 404 | a plain HTTP error, **not** code 2501; on block storage, an expired token |
| 409 | conflict: revision no longer current, draft already open |
| 422 | business error, with `Code` |
| 429, 503 | rate limited or unavailable, with `Retry-After` |
| 400 | invalid request, appversion, refresh token |

[V] [`WebClients/…/helpers/withApiHandlers.ts:84-145`]
[`js/internal/apiService/errors.ts:19-27`].

## Error codes

Known codes, from both SDKs, the Windows and web clients, go-proton-api and the API types [V]
[`js/internal/apiService/errorCodes.ts:17-41`]
[`cs/Api/DriveApiResponseCodes.cs:5-27`]
[`WebClients/…/lib/errors.ts:15-70`] [`go-proton-api/response.go:21-33`]
[`proton-clients/…/src/consts.rs:97-169`]:

| Code | Name | Meaning |
|---|---|---|
| 1000, 1001, 1002 | OK, OK_MANY, OK_ASYNC | success, multi-status, accepted asynchronously |
| 2000 | INVALID_REQUIREMENTS | precondition not met: on rename or move, the node changed (`OriginalHash` stale); also the root cannot be renamed, moved or copied |
| 2001 | INVALID_VALUE | invalid value, e.g. a malformed PGP message or a wrong signature email |
| 2003 | | [R] "Upload file empty": an empty block, 400 (rclone #10347) |
| 2005 | | share still in use |
| 2011 | NOT_ENOUGH_PERMISSIONS | no permission, or target does not exist; [R] also the body of a 429 ("Too many recent API requests") |
| 2026 | NOT_ENOUGH_PERMISSIONS_TO_GRANT_PERMISSIONS | sharing |
| 2028 | | action forbidden (banned); [R] temporary sign-in blocks lifted after about 24 h without attempts |
| 2032 | | feature disabled: "crypto v2 disabled", "sharing is temporarily disabled" |
| 2061 | | invalid identifier (e.g. a malformed event cursor) |
| 2064 | | [R] malformed `x-pm-appversion` (400) |
| 2500 | ALREADY_EXISTS | name hash already taken in the folder; `Details` names the conflict ([drafts](06-upload-download.md#draft-conflicts)) |
| 2501 | NOT_EXISTS | volume, share, link or parent not found or not active; on `my-files`: no volume |
| 2511 | INCOMPATIBLE_STATE | incompatible state: photo link, deleting an active revision, [O] stale `CurrentRevisionID` |
| 5001, 5002, 5003 | | `x-pm-appversion` missing, invalid, too old: stop sending |
| 5098, 5099 | | external account not supported |
| 8002 | | wrong credentials; with 401 during the second factor: session invalidated |
| 8004 | | client not allowed to create a session |
| 8100, 8101 | | the account signs in with SSO / with a password |
| 9001 | | human verification required |
| 9002 | | device verification required |
| 10002, 10003 | | account deleted, disabled: do not refresh |
| 10013 | | invalid refresh token (400) |
| 10402–10404, 10406 | | browser sign-in: application not allowed or blocked by the organization; session limit |
| 12087 | | human verification token rejected |
| 12100 | | restricted state (second factor or password change enforced) |
| 33102, 33103 | | `core/v4/keys/all`: unknown or external address |
| 200001 | INSUFFICIENT_QUOTA | maximum number of items |
| 200002 | INSUFFICIENT_SPACE | storage quota exceeded |
| 200003 | MAX_FILE_SIZE_FOR_FREE_USER | also: "small file" upload above 128 KiB |
| 200004 | MAX_PUBLIC_EDIT_MODE_FOR_FREE_USER | |
| 200100, 200101 | INSUFFICIENT_VOLUME_QUOTA, INSUFFICIENT_DEVICE_QUOTA | |
| 200201 | | already a member of a share in this volume with another address |
| 200300 | TOO_MANY_CHILDREN | folder full |
| 200301 | NESTING_TOO_DEEP | maximum depth |
| 200501 | | invalid key packet; block verification token rejected; [R] a key dated in the future |
| 200502 | | invalid signature |
| 200600–200602, 200800 | | invitation, share and bookmark quotas |
| 200700, 200701 | | Proton Docs document |

The JS SDK treats 2001, 2011, 2026, 2500 and the `200xxx` quota codes as user errors (not
retried), 2501 as "not found", 2000 as a failed precondition, and everything else, including 2511
and 200501, as a server error [V] [`js/internal/apiService/errors.ts:57-87`].
[R] `200501` with 422 is permanent, with a 5xx transient (rclone commit `4235aa4f`)
[`rclone/protondrive.go:265-275`].

## Rate limits and retries

- Limits apply per session and per user, are the same for official and third-party clients, and
  are not published [V] [`sdk/README.md:40`].
- 429 carries `Retry-After` in seconds; [R] after bursts of reconnections, a 429 with code 2011 and
  a `Retry-After` of about one hour, also visible in the web interface (rclone #9880).
- The official clients do not retry a failed authentication automatically: the web client excludes
  429 from its retry handler on `POST auth` [V] [`WebClients/…/api/auth.ts:28`].
- Reference policy of the JS SDK [V] [`js/internal/apiService/apiService.ts:15-82`] [`js/internal/apiService/apiService.ts:276-406`]: 429 → wait `Retry-After` (10 s if absent), and after 50 consecutive 429 refuse every
  request for 60 s; 5xx → one retry after 1 s, and after 10 consecutive 5xx refuse every request
  for 60 s; timeout → 3 attempts, 1 s apart; network error → 3 attempts, 5 s apart. No exponential
  backoff, no jitter. Timeouts: 30 s for JSON, 600 s for blocks (300 s in C#
  [`cs/ProtonDriveDefaults.cs:5`]).
- go-proton-api: 429 and 503 retried after `Retry-After` (10 s by default) plus 0 to 9 s of
  jitter [V] [`go-proton-api/response.go:147-174`].

### Batch sizes used by the official clients

The server's maximums appear nowhere [S]; these are known to be accepted [V]:

| Operation | JS SDK | C# SDK |
|---|---|---|
| `LinkIDs` per `POST …/links` | 100 [`js/internal/nodes/apiService.ts:32`] | 50 [`cs/Nodes/NodeProvider.cs:18`] |
| Trash, restore, delete | 100 | 150 [`cs/Nodes/NodeOperations.cs:21`] |
| `move-multiple` | (one by one) | 150 [`cs/Nodes/Move/NodeMoveOperation.cs:16`] |
| Trash page | server default | 500 [`cs/Volumes/VolumeOperations.cs:17`] |
| Hashes per `checkAvailableHashes` | 10 [`js/internal/nodes/nodesManagement.ts:18`] | 10 |
| Blocks per revision page | 20 [`js/internal/download/apiService.ts:7`] | 10 |
| Thumbnails per request | 30 | |

<!-- links -->
[`WebClients/…/api/auth.ts:28`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/api/auth.ts#L28
[`WebClients/…/fetch/headers.ts:21-24`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/fetch/headers.ts#L21-L24
[`WebClients/…/helpers/withApiHandlers.ts:84-145`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/api/helpers/withApiHandlers.ts#L84-L145
[`WebClients/…/lib/errors.ts:15-70`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/errors.ts#L15-L70
[`account/js/apiClient.ts:34-72`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/apiClient.ts#L34-L72
[`cli/api/apiRequirements.ts:32-100`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/api/apiRequirements.ts#L32-L100
[`cli/api/serverTimeHook.ts:5-23`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/api/serverTimeHook.ts#L5-L23
[`cli/cli/paths.ts:462-464`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/cli/paths.ts#L462-L464
[`cli/config.ts:95-100`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/config.ts#L95-L100
[`cli/proton-drive.ts:7`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/proton-drive.ts#L7
[`cs/Api/DriveApiResponseCodes.cs:5-27`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Api/DriveApiResponseCodes.cs#L5-L27
[`cs/Http/SdkHttpClientFactoryDecorator.cs:29`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Http/SdkHttpClientFactoryDecorator.cs#L29
[`cs/Nodes/Move/NodeMoveOperation.cs:16`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Move/NodeMoveOperation.cs#L16
[`cs/Nodes/Move/NodeMoveOperation.cs:242-247`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Move/NodeMoveOperation.cs#L242-L247
[`cs/Nodes/NodeOperations.cs:21`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/NodeOperations.cs#L21
[`cs/Nodes/NodeProvider.cs:18`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/NodeProvider.cs#L18
[`cs/Proton.Sdk/Api/ApiResponse.cs:12`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Sdk/Api/ApiResponse.cs#L12
[`cs/Proton.Sdk/Api/Http/HttpResponseMessageExtensions.cs:18-50`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Sdk/Api/Http/HttpResponseMessageExtensions.cs#L18-L50
[`cs/Proton.Sdk/Cryptography/CryptographyTimeProvisionHandler.cs:13-16`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Sdk/Cryptography/CryptographyTimeProvisionHandler.cs#L13-L16
[`cs/ProtonDriveDefaults.cs:5`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/ProtonDriveDefaults.cs#L5
[`cs/ProtonDriveDefaults.cs:7-9`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/ProtonDriveDefaults.cs#L7-L9
[`cs/Volumes/VolumeOperations.cs:17`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Volumes/VolumeOperations.cs#L17
[`driveTypes.ts:3304-3311`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3304-L3311
[`driveTypes.ts:3326-3327`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3326-L3327
[`driveTypes.ts:3326-3409`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3326-L3409
[`driveTypes.ts:6940-6947`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L6940-L6947
[`driveTypes.ts:787-792`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L787-L792
[`driveTypes.ts:9342-9344`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L9342-L9344
[`go-proton-api/client.go:157-172`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/client.go#L157-L172
[`go-proton-api/response.go:135-144`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L135-L144
[`go-proton-api/response.go:147-170`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L147-L170
[`go-proton-api/response.go:147-174`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L147-L174
[`go-proton-api/response.go:21-33`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L21-L33
[`go-proton-api/response.go:35-51`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/response.go#L35-L51
[`go-proton-api/server/router.go:188-206`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/server/router.go#L188-L206
[`js/config.ts:20`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/config.ts#L20
[`js/internal/apiService/apiService.ts:15-82`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/apiService.ts#L15-L82
[`js/internal/apiService/apiService.ts:175-183`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/apiService.ts#L175-L183
[`js/internal/apiService/apiService.ts:200-206`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/apiService.ts#L200-L206
[`js/internal/apiService/apiService.ts:276-406`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/apiService.ts#L276-L406
[`js/internal/apiService/errorCodes.ts:17-41`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/errorCodes.ts#L17-L41
[`js/internal/apiService/errorCodes.ts:9-21`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/errorCodes.ts#L9-L21
[`js/internal/apiService/errors.ts:19-27`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/errors.ts#L19-L27
[`js/internal/apiService/errors.ts:57-87`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/errors.ts#L57-L87
[`js/internal/download/apiService.ts:7`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/download/apiService.ts#L7
[`js/internal/nodes/apiService.ts:32`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L32
[`js/internal/nodes/apiService.ts:716-738`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L716-L738
[`js/internal/nodes/apiService.ts:730-737`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L730-L737
[`js/internal/nodes/apiService.ts:858-860`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/apiService.ts#L858-L860
[`js/internal/nodes/nodesManagement.ts:18`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/nodesManagement.ts#L18
[`proton-clients/…/env/prod.rs:47-51`]: https://github.com/ProtonMail/clients/blob/2ecb794dbc221384dc6d88840965ac144db301ad/project/mail/rust/forks/muon/src/env/prod.rs#L47-L51
[`proton-clients/…/src/consts.rs:97-169`]: https://github.com/ProtonMail/clients/blob/2ecb794dbc221384dc6d88840965ac144db301ad/project/mail/rust/api/mail-api-session/src/consts.rs#L97-L169
[`rclone/protondrive.go:156-163`]: https://github.com/rclone/rclone/blob/33e9251b5222bbb045f69c1797b45f41960819fe/backend/protondrive/protondrive.go#L156-L163
[`rclone/protondrive.go:265-275`]: https://github.com/rclone/rclone/blob/33e9251b5222bbb045f69c1797b45f41960819fe/backend/protondrive/protondrive.go#L265-L275
[`sdk/README.md:11-73`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L11-L73
[`sdk/README.md:40`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L40
[`sdk/README.md:45`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L45
[`sdk/README.md:46`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L46
[`sdk/README.md:49-62`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L49-L62
[`sdk/cli/README.md:37-39`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/README.md#L37-L39
[`windows-drive/…/Proton.Drive.App/ProtonDrive.config.json:8-15`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/src/Proton.Drive.App/ProtonDrive.config.json#L8-L15
