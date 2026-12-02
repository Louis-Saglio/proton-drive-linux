# 05 — Proton Drive C# SDK, C exports and FFI binding from Rust (option c)

**Subject.** Assess option (c) on the evidence: linking, from a Rust daemon, the official Proton Drive C# SDK compiled as a native library (NativeAOT) through its C exports, as the official Kotlin and Swift bindings do.

**Date.** 2026-11-27.

**Commits studied.**

- `refs/sdk`: `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4`, 2026-11-19 ("chore: update changelog for cs/v0.33.1": this is the release commit of `cs/v0.33.1`).
- `refs/dotnet-crypto`: `fc2c10881e6fb44fc8a181c8db99cba73d06dfdb`, 2026-10-22 ("fix: size armor encoding and decoding buffers correctly").
- Consulted in passing, outside the assigned scope, and cited only when they shed light on the subject: `refs/proton-crypto-rs` (HEAD of the clone) and `refs/windows-drive` (`123f65d8`).

**Method and limits.** Source code reading only. Nothing was compiled or run (`dotnet` unavailable), and no call was made to the Proton API (account or Drive). Since `git log` is refused by the sandbox, the hashes were read from `.git/packed-refs` and the dates confirmed through the public GitHub API. Inspecting the machine outside the repository (presence of `dotnet`, `clang`, `cargo`, `just`) was refused: not verified.

**Evidence levels.**

- **[V]** verified by reading the file at the cited lines.
- **[R]** verified on 2026-11-27 by a read-only network request to a public registry (nuget.org, crates.io, Maven Central, GitHub API, Proton's cargo registry index).
- **[S]** assumed or inferred (general knowledge of .NET/NativeAOT, or deduction): not verifiable in `refs/`, not run.

**Path abbreviations** (relative to `/home/alice/Work/proton-drive-linux/`).

| Abbrev. | Path |
|---|---|
| `CEX/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk.CExports/` |
| `SDK/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `PSDK/` | `refs/sdk/client/cs/src/Proton.Sdk/` |
| `PROTO` | `refs/sdk/client/cs/src/protos/proton.drive.sdk.proto` |
| `CHLOG` | `refs/sdk/client/cs/CHANGELOG.md` |
| `ACC/` | `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/` |
| `KT/` | `refs/sdk/incubating/client/kt/` |
| `KTS/` | `refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/` |
| `SW/` | `refs/sdk/incubating/client/swift/ProtonDriveSDK/` |
| `DC/` | `refs/dotnet-crypto/` |

---

## 0. The essentials

1. **The C surface is three functions**; the real contract is the `proton.drive.sdk.proto` file (166 messages, 88 request types) plus function-pointer signatures described in comments, some of which are outdated (§1).
2. **The host must provide the HTTP client and the account**, including the address private keys *already unlocked*. In the "C exports" path, the SDK does no login, no session, no token refresh, no `x-pm-appversion`, and no retry of ordinary API calls on 429/5xx (§2).
3. **Build**: `net10.0`, `PublishAot=true`. The explicit build conditions target only `linux-bionic` (Android), `ios`, `osx`. Nothing excludes `linux-x64`, nothing proves that it is built or tested. The publication recipes (`internal/ci/…`) are not in the public mirror, and no `linux-x64` binary is published (§3).
4. **NuGet**: everything is on nuget.org except `Proton.Cryptography`, which is absent from nuget.org and tied to an undeclared "Proton" feed. You have to build it yourself from `dotnet-crypto` (§3.3).
5. **`dotnet-crypto` no longer wraps gopenpgp**: at this commit it is a C# wrapper on top of a **Rust** library (`proton_crypto`, built on `proton-rpgp` and `proton-srp`). Option (c) with this backend is therefore a Rust → .NET → Rust sandwich (§4).
6. **Kotlin/Swift bindings**: "incubating", published with every C# version, 7,800 and 9,500 lines, interfaces that differ from each other, locked to the SDK commit (§5).
7. **Functionally**, the C# covers what is needed to sync "My files" (listing, file and revision upload with block verification, verified download, volume events, move/rename, trash). The TS SDK has a wider surface (§6).
8. **The "upload resume" is an in-memory pause/resume**, within the same process; nothing survives a restart (§6.3).
9. **C# CHANGELOG**: `cs/v0.33.1` on 2026-11-18, about 33 minor versions in 13 months, frequent interop breaking changes; no mention of Linux, of a sync module, or of the new cryptographic model (§7).
10. **A C# sync engine exists at Proton** (`Proton.Drive.Sdk.Sync.*`, in the Windows client repository, GPLv3) but outside the SDK and not exported in C (§7.3).

---

## 1. Surface of the C exports

### 1.1 Three exported functions

[V] `refs/sdk/client/cs/headers/proton_drive_sdk.h:7-28` declares the whole header:

```c
typedef struct { const uint8_t* pointer; size_t length; } ByteArray;
typedef void array_action(intptr_t handle, ByteArray array);

void override_native_library_name(ByteArray library_name, ByteArray overriding_library_name);
void proton_drive_sdk_handle_request(ByteArray request, intptr_t bindings_handle, array_action response_action);
void proton_drive_sdk_handle_response(intptr_t sdk_handle, ByteArray response);
```

[V] There are only three `[UnmanagedCallersOnly]` in all the C# code: `CEX/InteropMessageHandler.cs:21` and `:338`, `CEX/NativeLibraryResolver.cs:14`. `cdecl` convention, `ByteArray` passed by value (`CEX/InteropArray.cs:5-10`).

### 1.2 Call model

**Host → SDK.** [V] `proton_drive_sdk_handle_request` receives a serialized `Request` protobuf message, whose `oneof payload` carries 88 request types (`PROTO:18-117`). The handler is an `async void` (`CEX/InteropMessageHandler.cs:22`): it deserializes (`:26`), dispatches through a `switch` (`:28-326`), then calls `response_action(bindings_handle, Response)` exactly once, with `Response{value: Any}`, an empty `Response`, or `Response{error}` (`:328`, `:330-335`, `PROTO:119-124`).

**Streamed results.** [V] Enumerations have no value response: the request carries a `yield_action` function pointer (an `int64` in the message) that the SDK calls once per element, with the same `bindings_handle`, before the final empty response (e.g. `CEX/InteropProtonDriveClient.cs:223-236`, `:406-424`).

**SDK → host.** [V] For what the host must provide, the SDK calls a function pointer, passing an `sdk_handle`; the host replies later through `proton_drive_sdk_handle_response(sdk_handle, Response)` (`CEX/InteropActionExtensions.cs:45-63`, `CEX/InteropMessageHandler.cs:338-390`). The only value types accepted in return are `Int32Value`, `Int64Value`, `StringValue`, `BytesValue`, `RepeatedBytesValue`, `Address`, `HttpResponse` (`:12-19`, `:355-389`).

**Actual callback signatures** (as the C# invokes them):

| Protobuf field | Signature actually called | Expected response | Source |
|---|---|---|---|
| `response_action` (parameter) | `void (intptr_t bindings_handle, ByteArray Response)` | — | `CEX/InteropMessageHandler.cs:22` |
| `yield_action`, `progress_action`, `log_action`, `record_metric_action` | `void (intptr_t, ByteArray)` | — | `CEX/InteropActionExtensions.cs:8-17`, `:135-153` |
| `HttpClient.request_function` | `intptr_t (intptr_t bindings_handle, ByteArray HttpRequest, intptr_t sdk_handle)`; returns a cancellation handle | `HttpResponse` | `CEX/InteropProtonDriveClient.cs:41`, `CEX/InteropHttpClientFactory.cs:59-62` |
| `HttpClient.response_content_read_action` | `intptr_t (intptr_t bindings_content_handle, ByteArray buffer, intptr_t sdk_handle)` | `Int32Value` | `CEX/InteropProtonDriveClient.cs:42`, `CEX/InteropHttpClientFactory.cs:123-131` |
| `HttpClient.response_content_dispose_action` | `void (intptr_t bindings_content_handle)` | — | `CEX/InteropProtonDriveClient.cs:43`, `CEX/InteropStream.cs:185-191` |
| `HttpClient.cancellation_action` | `void (intptr_t handle_returned_by_request_function)` | — | `CEX/InteropHttpClientFactory.cs:64` |
| `account_request_action` | `void (intptr_t bindings_handle, ByteArray AccountRequest, intptr_t sdk_handle)` | `Address`, `BytesValue` or `RepeatedBytesValue` | `CEX/InteropProtonAccountClient.cs:7-51` |
| `feature_enabled_function` | `int (intptr_t bindings_handle, ByteArray utf8_name)`, synchronous | return value | `CEX/InteropFeatureFlagProvider.cs:20-30` |
| `read_action` (upload), `write_action` (download) | `intptr_t (intptr_t bindings_handle, ByteArray buffer, intptr_t sdk_handle)`; returns an operation handle | `Int32Value` (read) or empty `Response` (write) | `CEX/InteropFileUploader.cs:16`, `CEX/InteropFileDownloader.cs:15`, `CEX/InteropStream.cs:102`, `:173` |
| `seek_action` | `void (intptr_t bindings_handle, ByteArray StreamSeekRequest, intptr_t sdk_handle)` | `Int64Value` | `CEX/InteropStream.cs:122-145` |
| `cancel_action` | `void (intptr_t operation_handle)` | — | `CEX/InteropStream.cs:107`, `:176` |
| `dispose_action` | `void (intptr_t bindings_handle)` | — | `CEX/InteropStream.cs:190` |
| `sha1_function` | `void (intptr_t bindings_handle, ByteArray output_20_bytes)`, synchronous | written into the buffer | `CEX/InteropFileUploader.cs:85-103` |

**The contract is written nowhere other than in comments, and some of them are wrong.** [V]

- `PROTO:537` describes `read_action` as `void handle_stream_operation(...)`, whereas the C# calls it as a function returning `intptr_t` (`CEX/InteropFileUploader.cs:16`, `CEX/InteropStream.cs:10`, `:102-103`). The Kotlin binding does return a `long` (`KT/sdk/src/main/jni/proton_drive_sdk.c:54-68`).
- `PROTO:540` describes `cancel_action` as `void on_cancel(intptr_t bindings_handle)`, whereas the argument passed is the operation handle returned by the read/write (`CEX/InteropStream.cs:103-107`).
- `PROTO:442` describes `response_content_read_action` as `void`; the C# wraps it in a type with a return value (`CEX/InteropProtonDriveClient.cs:42`) and the Kotlin JNI implements it as `void` (`proton_drive_sdk.c:94-100`). This works because the value read is never used for this stream (no `cancelAction`, `CEX/InteropHttpClientFactory.cs:126-130`).
- Fields annotated "Optional" are dereferenced without a guard: `request.ClientOptions.HasUid` (`CEX/InteropProtonDriveClient.cs:22-27`, `PROTO:464`) and `telemetry.HasLoggerProviderHandle` (`CEX/InteropTelemetryExtensions.cs:26`, `PROTO:475`). [S] An absent message field is `null` in C#, hence a `NullReferenceException` returned as `Response.error`: the host must send empty sub-messages.

A Rust binding author who followed the comments in the `.proto` would therefore write incorrect signatures. The reliable reference is the C# code and the Kotlin JNI.

### 1.3 Memory and handles

[V]

- **Request buffer**: owned by the caller, read synchronously before the first `await` (`CEX/InteropMessageHandler.cs:26`); the JNI layer frees it as soon as the call returns (`proton_drive_sdk.c:17-28`).
- **Buffers passed to callbacks**: managed arrays pinned (`fixed`) for the duration of the call only (`CEX/InteropActionExtensions.cs:11-16`). The host must copy or decode before handing control back; the Kotlin code notes this ("parsing of protobuf needs to be done serially", `KTS/internal/ProtonDriveSdkNativeClient.kt:354`).
- **Stream buffers**: .NET memory pinned until the host responds (`CEX/InteropStream.cs:98-110`, `:169-179`).
- **`StreamReadRequest.buffer_pointer`**: address of a native host buffer, passed as an `int64` in a protobuf message, into which the SDK writes (`PROTO:189-193`, `CEX/InteropStream.cs:66-75`). Same technique for `Thumbnail.data_pointer` (`PROTO:410-414`, `CEX/InteropFileUploader.cs:24-31`).
- **Handles**: these are raw `GCHandle`s converted to integers (`CEX/Interop.cs:9-13`). Every object obtained must be freed by a dedicated request: `DriveClientFree`, `FileUploaderFree`, `UploadControllerDispose` then `UploadControllerFree`, `FileDownloaderFree`, `DownloadControllerFree`, `CancellationTokenSourceFree` (`PROTO:493-495`, `:557-559`, `:582-589`, `:1022-1024`, `:1052-1054`, `:141-143`).
- **`sdk_handle`**: freed on response (`GetFromHandleAndFree`, `CEX/InteropMessageHandler.cs:392-420`). You must respond exactly once: not responding blocks the operation forever, and responding twice reuses a freed handle.
- **`bindings_handle` is not per request**: the one from `DriveClientCreate` is captured for all HTTP, account, feature flag and telemetry calls during the lifetime of the client (`CEX/InteropProtonDriveClient.cs:37-63`); the one from an upload is captured for its whole duration (`CEX/InteropFileUploader.cs:22`, `:40`).

### 1.4 Threads and reentrancy

[V] Because the entry point is `async void` with `ConfigureAwait(false)` everywhere, `response_action` and `yield_action` are called either synchronously on the caller's thread before `handle_request` returns (synchronous handlers: `CEX/InteropMessageHandler.cs:30-37`, `:45-46`), or later from a .NET pool thread. The Rust binding must support both and hold no lock during the call.

[V] The Kotlin JNI layer attaches to the JVM any unknown threads that call back into it (`KT/sdk/src/main/jni/global.c:17-30`), which confirms that callbacks arrive on threads created by .NET.

[V] `sha1_function`, `feature_enabled_function` and `seek_action` block a .NET thread: the first two are synchronous, and the third is a synchronous wait on an asynchronous response, marked `// TODO: use sync call` (`CEX/InteropStream.cs:139-140`).

[V] There is no version or negotiation request in `Request`; an unknown request raises `Unknown request type` (`CEX/InteropMessageHandler.cs:324-325`). A mismatch between binding and library cannot be detected any other way.

### 1.5 Errors

[V] `Error{type, message, domain, primary_code, secondary_code, context, inner_error, additional_data}` (`PROTO:177-186`). `context` carries the .NET call stack (`CEX/ExceptionExtensions.cs:18-22`). Domains: `Api`, `Network`, `Transport`, `Serialization`, `Cryptography`, `DataIntegrity`, `BusinessLogic`, `FileSystem`, `SuccessfulCancellation`… (`PROTO:163-175`). For an API error, `primary_code` is the Proton code and `secondary_code` the HTTP status (`CEX/InteropErrorConverter.cs:27-35`). Batch operations return one error per item (`NodeResultPair`, `PROTO:639-642`). Name conflicts carry `NodeNameConflictErrorData{conflicting_node_is_file_draft, conflicting_node_uid, conflicting_revision_uid}` (`PROTO:1538-1542`, `CEX/InteropDriveErrorConverter.cs:81-89`).

[V] `proton_drive_sdk_handle_response` has no `try/catch` (`CEX/InteropMessageHandler.cs:338-390`): an invalid handle or an unexpected value type raises a managed exception there. [S] An unhandled exception in an `UnmanagedCallersOnly` method terminates the process: a fault in the Rust binding kills the daemon instead of producing an error.

### 1.6 Protobuf messages for the main operations

[V] Numbers = tags of the `oneof` in `Request` (`PROTO:18-117`).

| Operation | Request(s) | Response / emitted items | `PROTO` |
|---|---|---|---|
| Create / free the client | `DriveClientCreateRequest` (1000), `DriveClientFreeRequest` (1001) | `Int64Value` (handle) / empty | 461-495 |
| "My files" root | `DriveClientGetMyFilesFolderRequest` (1010) | `FolderNode` | 699-702 |
| List a folder | `DriveClientEnumerateFolderChildrenRequest` (1009) | `yield_action` × `StringValue` (UID only) | 691-696 |
| Batch metadata | `DriveClientEnumerateNodesRequest` (1022) | `yield_action` × `Node` | 742-747, 959-966 |
| One node | `DriveClientGetNodeRequest` (1016) | `Node` or empty | 705-709 |
| Create a folder | `DriveClientCreateFolderRequest` (1007) | `FolderNode` | 601-607 |
| Available name | `DriveClientGetAvailableNameRequest` (1005) | `StringValue` | 592-598 |
| Upload a new file | `DriveClientGetFileUploaderRequest` (1002) → `UploadFromStreamRequest` (1100) or `UploadFromFileRequest` (1101) → `UploadControllerAwaitCompletionRequest` (1104) → `UploadControllerDisposeRequest` (1107), `UploadControllerFreeRequest` (1108), `FileUploaderFreeRequest` (1102) | `Int64Value` handles, then `UploadResult{node_uid, revision_uid}` | 505-518, 534-589, 428-431 |
| Upload a revision | `DriveClientGetFileRevisionUploaderRequest` (1003, requires `current_active_revision_uid`), then the same chain | same | 521-531 |
| Pause / resume | `UploadControllerPauseRequest` (1105), `UploadControllerResumeRequest` (1106), `UploadControllerIsPausedRequest` (1103); download equivalents 1203, 1206, 1207 | empty / `BoolValue` | 562-579, 1027-1049 |
| Download | `DriveClientGetFileDownloaderRequest` (1004, by `revision_uid`) → `DownloadToStreamRequest` (1200) or `DownloadToFileRequest` (1201) → `DownloadControllerAwaitCompletionRequest` (1205) → `DownloadControllerFreeRequest` (1208), `FileDownloaderFreeRequest` (1202) | handles, empty | 993-1054 |
| Download: verification alert | `DownloadControllerIsDownloadCompleteWithVerificationIssueRequest` (1204) | `BoolValue` | 1032-1034 |
| Events | `DriveClientEnumerateEventsRequest` (1021: `tree_event_scope_id`, `cursor_event_id`) | `yield_action` × `DriveEvent` (`node_updated`, `node_deleted`, `cursor_advanced`, `continuity_lost`, …) | 733-739, 756-786 |
| Move / rename | `DriveClientMoveNodesRequest` (1019) with `NodeMoveItem{node_uid, current_parent_uid, current_name, target_name}` | `yield_action` × `NodeResultPair` | 617-637 |
| Trash | `DriveClientTrashNodesRequest` (1008), `…RestoreNodesRequest` (1012), `…DeleteNodesRequest` (1011), `…EnumerateTrashRequest` (1013), `…EmptyTrashRequest` (1014) | `NodeResultPair` / `StringValue` / empty | 610-615, 649-679 |
| Cancellation | `CancellationTokenSourceCreateRequest` (100), `…CancelRequest` (101), `…FreeRequest` (102) | `Int64Value` / empty | 133-143 |
| Read a stream from the SDK | `StreamReadRequest` (200) | `Int32Value` | 189-193 |
| Log | `LoggerProviderCreate` (300) | `Int64Value` | 146-148 |
| Devices | `DriveClientEnumerateDevicesRequest` (1300), `…CreateDeviceRequest` (1301), `…RenameDeviceRequest` (1302), `…DeleteDeviceRequest` (1303) | `Device` | 795-833 |

[V] Count: 88 request types in total, of which 34 are Photos (2000-2033) and 4 are search (1400-1403). Excluding Photos and search, 50 remain; a minimal sync client would use about 27.

[V] The return type of each request is given only in a comment above the message (e.g. `PROTO:504`, `:566`, `:600`).

---

## 2. What the host must provide

The root README says so: the SDK includes no authentication, no session management, and no address provider (`refs/sdk/README.md:77-81`). [V]

### 2.1 HTTP client: mandatory, and more than a simple transport

[V] `DriveClientCreateRequest.http_client` carries four pointers (`PROTO:433-445`). `HandleCreate` wraps them with no alternative (`CEX/InteropProtonDriveClient.cs:37-44`) and their constructors reject a null pointer (`CEX/InteropAction.cs:101-110`). There is no mode in which .NET would do the HTTP itself on the C exports path.

[V] The SDK emits an `HttpRequest{type, url, method, headers, sdk_content_handle, first_multipart_json_content}` (`PROTO:214-221`) with an absolute URL (`CEX/InteropHttpClientFactory.cs:82-84`). `type` is `REGULAR_API`, `STORAGE_DOWNLOAD`, `STORAGE_UPLOAD` or `SMALL_UPLOAD` (`PROTO:201-206`).

[V] What the SDK itself puts in the headers: `x-pm-drive-sdk-version: dotnet[-<bindings_language>]@<version>` (`SDK/Http/SdkHttpClientFactoryDecorator.cs:16-29`), `Accept: application/vnd.protonmail.api+json` (`SDK/Http/HttpRequestHeadersExtensions.cs:7-12`), `pm-storage-token` on blocks (`SDK/Api/Storage/StorageApiClient.cs:30`, `:42`). It appends the `drive/` base to `base_url`, which must end with `/` (`SDK/ProtonDriveDefaults.cs:7-9`, `CEX/InteropProtonDriveClient.cs:17-20`).

[V] What is left to the host, because this code lives in the Account module (not exported) and not in the core:

- `x-pm-appversion` (`ACC/ProtonClientConfigurationExtensions.cs:127`);
- `x-pm-uid` and `Authorization: Bearer` (`ACC/Authentication/AuthorizationHandler.cs:11`, `:51`);
- session refresh: "The SDK never refreshes the session: a 401 is handed back to the caller" (`KTS/SdkHttpClient.kt:10-12`);
- **retries of ordinary API calls**. In the core, `RetryPolicy` is used only for block transfers (`SDK/Api/Files/RegularRevisionUploadBackend.cs:197-210`, `SDK/Nodes/Download/BlockDownloader.cs:39-48`); a 429 on an ordinary call simply raises `TooManyRequestsException` (`PSDK/Api/Http/HttpResponseMessageExtensions.cs:39-50`). In native C#, retries (exponential delay starting at 1.75 s, 4 attempts, `Retry-After` honored, circuit breaker) are in the Account module (`ACC/ProtonClientConfigurationExtensions.cs:75-104`). The Kotlin binding rewrites them on its own side (`KTS/internal/RetryAfterDelay.kt:11-53`, limited to `REGULAR_API` requests: `KTS/internal/OutgoingRequest.kt:20`);
- TLS, and certificate pinning if you want it (`ACC/ProtonClientConfigurationExtensions.cs:48-59`).

[V] On the C exports path, the SDK's HTTP chain boils down to `CryptographyTimeProvisionHandler` → `InteropHttpMessageHandler` (`CEX/InteropHttpClientFactory.cs:37-45`). The first sets the PGP clock from the `Date` header of responses (`PSDK/Cryptography/CryptographyTimeProvisionHandler.cs:13-17`): the host must therefore pass this header through.

[V] Default timeouts imposed by the SDK: 30 s for the API, 300 s for storage (`PSDK/Api/ProtonApiDefaults.cs:5`, `SDK/ProtonDriveDefaults.cs:5`, `SDK/ProtonDriveClient.cs:397-401`), adjustable through `ProtonDriveClientOptions` (`PROTO:447-458`).

### 2.2 Account, addresses, keys: unlocked private keys cross the boundary

[V] `account_request_action` must answer five requests (`PROTO:259-291`, interface `SDK/IProtonAccountClient.cs:6-13`): `GetAddress`, `GetDefaultAddress` → `Address` with its `AddressKey` entries; `GetAddressPrimaryPrivateKey` → `BytesValue`; `GetAddressPrivateKeys` → `RepeatedBytesValue`; `GetAddressPublicKeys(email)` → `RepeatedBytesValue`.

[V] Private keys must arrive **already unlocked**: the SDK calls `PgpPrivateKey.Import(response.Value.Span)` (`CEX/InteropProtonAccountClient.cs:34`, `:42`), whose parameter is named `unlockedKeyBytes` and whose type is documented as "Represents an unlocked OpenPGP private key" (`DC/src/dotnet/Pgp/PgpPrivateKey.cs:7-9`, `:86-97`).

Consequence: the whole account bootstrap has to be written on the Rust side. What the C# Account module does shows what this involves [V]:

- SRP login (`ACC/ProtonApiSession.cs:109-123`), second factor by code (`:269-275`), two-password mode (`:145-155`, `:277-292`);
- derivation of the key passphrase with bcrypt from the salts (`:330-336`);
- unlocking of the user keys (`ACC/ProtonAccountClient.cs:64-109`);
- decryption **and signature verification** of the token of each address key, then unlocking (`ACC/Addresses/AddressOperations.cs:165-173`, `:225-243`);
- retrieval of the active public keys of an email address (`:90-122`).

**Option (c) therefore does not remove the need for an SRP + OpenPGP stack on the Rust side.** It only delegates the cryptography of the Drive nodes to the SDK.

[V] The C# Account module (`refs/sdk/incubating/account/cs`, 83 files) implements all of this, but has no C export (no login request in `PROTO:18-117`) and its README declares it provisional: "not planned to be published or promoted outside of the incubating directory", "might not have all the features required" (`refs/sdk/incubating/account/README.md:3-5`).

### 2.3 Cache: managed by the SDK, the host gives a path and a key

[V] Unlike the TS SDK, the host does not provide a cache implementation: it passes `cache_path` and, optionally, a 32-byte `cache_encryption_key` (`PROTO:473`, `:484-486`). The SDK itself opens a SQLite database (`CEX/InteropProtonDriveClient.cs:48-55`) in WAL mode (`PSDK/Caching/SqliteCacheRepository.cs:323-327`), capped at 1,000 entries with LRU eviction (`:36-41`, `:158-178`).

[V] This cache contains secrets: share keys and operation data of the nodes, including keys and session keys (`SDK/Caching/DriveCache.cs:58-83`). Without `cache_encryption_key` they are in clear text in the file. With it, each value is encrypted with AES-GCM under a key derived by HKDF (`PSDK/Caching/EncryptedCacheRepository.cs:84-111`). To respect the brief's constraint (no readable key on disk), you must either omit `cache_path`, or pass a key taken from the keyring.

[V] This cache is a cache of metadata and secrets with 1,000 entries, not a sync state: the daemon's state database remains entirely to be written.

### 2.4 Logging, metrics, feature flags

[V] All optional in the code, provided that an empty `Telemetry{}` is sent (§1.2):

- log: `log_action` or `logger_provider_handle` (`PROTO:10-16`), messages `LogEvent{level, message, category_name}` (`PROTO:150-154`). `IsEnabled` always returns `true` (`CEX/Logging/InteropLogger.cs:42-45`): every trace is formatted, serialized and pushed across the boundary; filtering has to be done on the host side;
- metrics: `record_metric_action` receives `MetricEvent` messages (`PROTO:156-159`), can be ignored;
- feature flags: `feature_enabled_function`, a single known flag, `DriveSmallFileUpload` (`SDK/FeatureFlags.cs:5`); without a function, everything is disabled (`CEX/InteropProtonDriveClient.cs:61-63`).

### 2.5 How bytes cross the boundary

[V] Two variants per direction:

- **by stream**: `UploadFromStreamRequest.read_action` (the SDK pulls the plaintext into its pinned buffer, the host answers `Int32Value`) and `DownloadToStreamRequest.write_action` (the SDK pushes the plaintext, the host answers empty), with optional `seek_action`, `cancel_action`, `dispose_action` (`PROTO:534-544`, `:1003-1011`, `CEX/InteropStream.cs:91-120`, `:162-183`);
- **by path**: `UploadFromFileRequest.file_path` and `DownloadToFileRequest.file_path` (`PROTO:547-554`, `:1014-1019`). The SDK then opens the file itself: with shared read access for the upload (`SDK/Nodes/Upload/FileUploader.cs:67`), with exclusive `FileMode.Create` for the download (`SDK/Nodes/Download/FileDownloader.cs:29`). It therefore writes directly to the given path, with no temporary file and no atomic rename: it is up to the host to target a temporary file.

[V] In both variants, the **encrypted blocks** cross the boundary anyway, since HTTP is on the host side:

- upload: the host receives `HttpRequest.sdk_content_handle` and pulls the body through successive `StreamReadRequest` calls into a native buffer of its own (`CEX/InteropHttpClientFactory.cs:99-106`, `CEX/InteropStream.cs:66-75`);
- download: the host returns `HttpResponse.bindings_content_handle`, then the SDK pulls the body through `response_content_read_action` and signals the end through `response_content_dispose_action` (`CEX/InteropHttpClientFactory.cs:119-131`).

[V] Bounded memory footprint: 4 MiB blocks (`SDK/Nodes/Upload/RevisionWriter.cs:19`), 6 parallel block transfers by default (`SDK/ProtonDriveClient.cs:28`, `SDK/Nodes/TransferQueue.cs:39-43`), in-memory buffers via `RecyclableMemoryStream` (`SDK/IO/TransferBufferStreamProvider.cs:24-29`). A compile-time option `EnableTransferStorageBuffer` replaces these buffers with `mkstemp` temporary files that are deleted immediately (`SDK/Proton.Drive.Sdk.csproj:13-15`, `SDK/IO/TransferBufferStreamProvider.cs:31-60`, `SDK/IO/LibC.cs:7-14`).

---

## 3. Build

### 3.1 Targets and NativeAOT

[V]

- Single target `net10.0` (`refs/sdk/config/cs/Build.props:4`), `PublishAotUsingRuntimePack` enabled (`:10`). Move to .NET 10 in `cs/v0.14.0` of 2026-04-28 (`CHLOG:307-312`).
- `Proton.Drive.Sdk.CExports`: `PublishAot=true`, library named `proton_drive_sdk`, native crypto named `proton_crypto` (`CEX/Proton.Drive.Sdk.CExports.csproj:4-8`). The lock file pins `Microsoft.DotNet.ILCompiler` 10.0.14 (`CEX/packages.lock.json:17-21`).
- The public solution contains only two projects (`refs/sdk/Proton.Drive.Sdk.slnx:2-3`). There is no C# test project or CI file in the clone.

### 3.2 RID: `linux-x64` is neither excluded nor explicitly provided for

[V] Conditions present in the build files:

- `linux-bionic*` (Android): imposed SONAME and `DisableUnsupportedError` (`CEX/Proton.Drive.Sdk.CExports.csproj:33-40`);
- `ios*`, `osx*`: **static** library (`:43-45`), iOS links (`:47-50`), system SQLite (`PSDK/Proton.Sdk.csproj:24-27`);
- `win*`: `WINDOWS` constant (`refs/sdk/client/cs/Directory.Build.targets:7`);
- "everything else" (therefore `linux-x64`): shared library, SQLite through the `SQLitePCLRaw.config.e_sqlite3` + `SQLite` packages (`PSDK/Proton.Sdk.csproj:19-22`).

Indirect hints that the C# runs on glibc Linux [V]: the crypto library has `linux-x64` and `linux-arm64` recipes (`DC/src/rust/proton-crypto-ffi/justfile:45-46`); a comment mentions lock files differing "between Linux and macOS" and a C# CLI compiled with AOT (`refs/sdk/config/cs/Build.props:37-39`), a CLI absent from the mirror (the public `cli/` is in TypeScript).

What is missing [V]: the visible consumers of the C exports are Kotlin (`linux-bionic`) and Swift (`ios`/`osx`); none for desktop Linux. The publishing recipes are in `internal/ci/just/client-cs.just` (cited by `Build.props:33`, `:54`), absent from the clone, like all of `internal/`. The condition `'$(_IsPublishing)' == 'yes'` in `Directory.Build.targets:5` further suggests properties passed by this internal CI [S].

[R] Official binaries published: Android on Maven Central (`me.proton.drive:sdk`, up to `0.33.1` and `0.33.1-rust`, updated on 2026-11-19), Apple on GitHub (`ProtonDriveApps/sdk-swift`, `CProtonDriveSDK.xcframework.zip`). The GitHub API lists no release for `ProtonDriveApps/sdk`. **No `linux-x64` binary found.**

[S] By default, a library project with `PublishAot` produces a shared library; the comment "Produce a static link library by default only for Apple platforms" (`CEX/…csproj:42`) and the copying of a `libproton_drive_sdk.so` by Gradle (`KT/sdk/build.gradle.kts:175-180`) point in that direction.

### 3.3 NuGet dependencies

[V] `refs/sdk/nuget.config:3-5` declares only nuget.org, but `:8-10` maps `Proton.*` to a source named `Proton` that is defined nowhere: it is a private feed.

[R] `Proton.Cryptography`, `Proton.Drive.Sdk` and `Proton.Sdk` do not exist on nuget.org (HTTP 404 on the index of each package; search with no result).

[V] Only `Proton.Cryptography` is an external dependency of the build (`PSDK/Proton.Sdk.csproj:16`); the other two are projects of the repository. The other packages are public: `Google.Protobuf` 3.35.1, `Grpc.Tools` 2.84.0, `Polly` 8.8.0, `Microsoft.Extensions.Http` 10.0.14, `Microsoft.IO.RecyclableMemoryStream` 3.0.1, `Microsoft.Data.Sqlite.Core` 10.0.14, `SQLitePCLRaw.config.e_sqlite3` 3.0.5, `SQLite` 3.54.0, `CommunityToolkit.HighPerformance` 8.4.2, `System.Numerics.Tensors` 10.0.14 (`refs/sdk/config/cs/Packages.props:12-37`, `refs/sdk/client/cs/Directory.Packages.props:4-6`).

[V] **Two crypto backends** (`refs/sdk/config/cs/Packages.props:4-9`): `CryptoBackend=go` by default → `Proton.Cryptography` 0.32.1; `CryptoBackend=rust` → 0.40.1. The Go backend is on borrowed time: "The go backend has none [lock file] until it is removed" (`refs/sdk/config/cs/Build.props:30-33`). The public lock file is that of the Rust backend (`CEX/packages.lock.json:248-256`).

[V] The official Windows client references `Proton.Drive.Sdk` version `0.32.1-rust` (`refs/windows-drive/sync/cs/Directory.Packages.props:24`): Proton already ships the Rust backend in production, from its private feed.

### 3.4 Native dependencies

1. **`libproton_crypto.so`**: to be built from `dotnet-crypto` (§4). [V] Name fixed by `DC/src/dotnet/Interop/Constants.cs:5`.
2. **`libe_sqlite3.so`**: [R] the `SQLite` 3.54.0 package on nuget.org (published on 2026-10-12) contains `runtimes/linux-x64/native/libe_sqlite3.so` and `linux-arm64`. For Android, Proton builds it itself (`KT/scripts/build-sqlite.sh`).
3. **System OpenSSL**: [V] the SDK uses `System.Security.Cryptography` (`AesGcm`, `HKDF`, `IncrementalHash`: `PSDK/Caching/EncryptedCacheRepository.cs:88-101`, `SDK/Nodes/Upload/RevisionDraft.cs:38`), and Proton has to ship `libcrypto.so`/`libssl.so` with the Android binding (`KT/scripts/build-native-libs.sh:3-5`, `KT/scripts/build-openssl.sh:14`). [S] On glibc Linux, .NET loads the system OpenSSL at run time.
4. **ICU**: [V] there is no `InvariantGlobalization` in the build files (search returned nothing), and Swift links `icucore` (`SW/Package.swift:48`). [S] On Linux, the runtime will load the system `libicu`.
5. **Name resolution**: [V] `override_native_library_name` registers a substitution table consulted by `ResolvingUnmanagedDll` (`CEX/NativeLibraryResolver.cs:14-33`); Kotlin uses it to redirect `proton_crypto` to `gojni` (`KTS/ProtonDriveSdk.kt:125-134`). [S] An absolute path can be passed to it to control where the `.so` files are located.

### 3.5 Reconstructed recipe (not run)

[S] Assembly deduced from the files read; no step has been run.

1. In `DC/src/rust/proton-crypto-ffi`: `just builder=cargo mode=release linux-x64` (`justfile:2-7`, `:17-20`, `:45`) → `bin/runtimes/linux-x64/native/libproton_crypto.{a,so}`. Requires `cargo`, `just`, `jq` (`:1`).
2. `dotnet pack -c Release -p:Version=0.40.1 src/dotnet/Proton.Cryptography.csproj --output <local stream>` (`DC/README.md:57`); the project embeds `../../bin/**` (`DC/src/dotnet/Proton.Cryptography.csproj:32-35`).
3. Declare a local NuGet feed named exactly `Proton` (`refs/sdk/nuget.config:8-10`).
4. `dotnet publish CEX/ -c Release -r linux-x64 -p:CryptoBackend=rust` → `libproton_drive_sdk.so`. Requires the .NET 10 SDK and, [S], `clang` and the zlib headers.
5. Ship `libproton_drive_sdk.so`, `libproton_crypto.so`, `libe_sqlite3.so`.
6. On the Rust side: generate the types from `PROTO`, declare the three `extern "C"` functions, write the callbacks.

Known sticking points:

- [R] `dotnet-crypto` has no tag on GitHub: there is no way to know which commit corresponds to 0.40.1. [V] A spot check is favorable: seven symbols used by the SDK exist at HEAD (`PgpConfiguration.DefaultAeadStreamingChunkLength` and `GetAeadDecryptionMinimumInputLength`: `DC/src/dotnet/Pgp/PgpConfiguration.cs:9-14`; `PgpProfile.ProtonAead`: `DC/src/dotnet/Pgp/PgpProfile.cs:6`; `PgpSessionKey.IsAead`: `DC/src/dotnet/Pgp/PgpSessionKey.cs:123`; `SrpClient.GetDefaultModulusVerificationKey` and `HashPassword`: `DC/src/dotnet/Srp/SrpClient.cs:88`, `:105`). This is not a compilation.
- [V] `PROTO:1` uses `edition = "2023"` with `features.utf8_validation = NONE` (`:4`). [S] Support for *editions* in the Rust protobuf tooling needs to be checked.
- [V] The `*WithSearch` configurations cannot be built: they reference `incubating/search/…` (`SDK/Search.targets:4`, `CEX/Search.StaticLink.targets:5`), which is absent from the clone. The default configuration excludes it (`refs/sdk/config/cs/Build.props:122-123`).

### 3.6 Expected size

There is no artifact in the repository, so no measurement. The only hard reference [R]: `CProtonDriveSDK.xcframework.zip` from `sdk-swift` weighs 83,475,054 bytes (0.33.1, Go crypto supplied separately) and 104,320,278 bytes (0.33.1-rust, crypto statically linked), for several Apple slices of unlinked static libraries.

[S] Estimate for a linked, stripped `linux-x64` build: on the order of 15 to 30 MB for `libproton_drive_sdk.so`, a few MB for `libproton_crypto.so`, about 1 to 2 MB for `libe_sqlite3.so`. To be measured.

---

## 4. dotnet-crypto (`Proton.Cryptography`)

**Architecture.** [V] "wraps `proton-rpgp` and `proton-srp` for use in .NET projects" (`DC/README.md:5`). Two layers:

- **C#** (`DC/src/dotnet`, 6,537 lines): types `PgpPrivateKey`, `PgpSessionKey`, `PgpEncrypter`, `PgpDecrypter`, encryption streams, `SrpClient`… which call the native library through `LibraryImport("proton_crypto")` (`DC/src/dotnet/Interop/Constants.cs:5`, e.g. `DC/src/dotnet/Pgp/PgpPrivateKey.cs:186-217`). `net10.0`, `DisableRuntimeMarshalling` (`DC/src/dotnet/Proton.Cryptography.csproj:4`, `:12`). 67 native imports.
- **Rust** (`DC/src/rust/proton-crypto-ffi`, 7,321 lines): crate `proton-crypto`, library `proton_crypto` as `cdylib` and `staticlib` (`Cargo.toml:2`, `:6-8`), depending on `proton-rpgp = "0.9"` and `proton-srp = "0.8"` (`:15-16`). 67 `no_mangle` entry points. Errors are returned as `InteropError{message, message_length}` with panic interception (`src/interop.rs:27-32`, `:75-83`). Streams run on a thread supplied by the .NET host (`src/worker.rs:16-27`, `DC/src/dotnet/Interop/WorkDispatcher.cs:9-25`) or on a thread created by Rust (`src/worker.rs:32-45`).

**No more gopenpgp at this commit.** [V] There is no Go source in the repository; the only traces are the installation of `golang` in the Dockerfile (`DC/build/Dockerfile:35-39`) and two comments. The Go backend (0.32.x) therefore comes from an earlier history that the shallow clone does not contain.

**Where `proton-rpgp` and `proton-srp` come from.** [V] `Cargo.toml:15-16` requests them from the `proton` registry, which is `sparse+https://rust-registry.proton.me/index/` (`.cargo/config.toml:7-8`). [R] This index answers publicly (HTTP 200 on `config.json` and on the entries of both crates, with versions 0.9.0, 0.10.0 and 0.11.1 of `proton-rpgp` listed); downloading a `.crate` was not tested. [R] Both crates are also on crates.io: `proton-rpgp` 0.9.0 and `proton-srp` 0.8.4, published on 2026-10-08. [V] Their sources are in `refs/proton-crypto-rs` (`proton-rpgp` 0.10.0, `proton-srp` 0.9.0: `refs/proton-crypto-rs/Cargo.toml:82-101`); `proton-rpgp` is a layer on top of `rpgp` (`pgp = "0.21.0"`, `refs/proton-crypto-rs/proton-rpgp/Cargo.toml:10`).

**Build.** [V] With `just` (`justfile`), using `cross` by default and `cargo` in CI (`:4-5`). Targets: `linux-x64`, `linux-arm64`, `linux-bionic-{x64,arm,arm64}`, `osx-{x64,arm64}`, `ios-arm64`, `iossimulator-arm64`, `win-{x64,arm64}` (`:45-59`); the Apple targets require macOS (`:31`, `:39`). Release profile: LTO, one codegen unit, symbols stripped (`Cargo.toml:18-21`). The designated `cross` image is private (`harbor.protontech.ch/drive/dotnet/build-crypto:latest`, `Cross.toml:1-2`): outside Proton you need `builder=cargo`.

**Documentation lagging behind the code.** [V] The README cites `build/build-rust.sh` (`DC/README.md:47`, `:52`), which is absent from the repository (only `build/Dockerfile` exists), asks for `dotnet-sdk-9.0` (`:18`) although the target is `net10.0`, and leaves a `#TODO Rust` (`:19`).

**License.** [V] MIT, © 2025 Proton AG (`DC/LICENSE.txt:1-3`). The SDK is MIT (`refs/sdk/LICENSE.md:1-3`), and so is `proton-crypto-rs` (`refs/proton-crypto-rs/Cargo.toml:15`). "Contributions are not accepted at the moment" (`DC/README.md:75`). For `proton-crypto-rs`, Proton states: "Not intended or vetted for general usage outside Proton" (`refs/proton-crypto-rs/README.md:4`).

**Consequence for option (c).** With the Rust backend, the chain is: Rust daemon → FFI → .NET NativeAOT → P/Invoke → `libproton_crypto.so` (Rust). The cryptographic building block that (c) "brings in" is a crate that a Rust project can depend on directly. And since account bootstrap stays on the Rust side (§2.2), the process would contain two copies of this crypto.

---

## 5. Kotlin and Swift bindings

**Declared status.** [V] "Koltin and Swift bindings are still in incubation and are not guaranteed to have stable interface across releases" (`refs/sdk/client/README.md:10`). "Incubating does **not** mean unfinished or unsuitable for production. Proton clients ship with these modules" but "The API may change without prior announcement" (`refs/sdk/incubating/README.md:17-20`). "These bindings do not have the same interface yet and is still evolving" (`:28`).

**Publication.** [R] Aligned with each C# version, in two crypto variants: Maven Central `me.proton.drive:sdk` `0.33.1` and `0.33.1-rust`; GitHub `sdk-swift` `0.33.1` and `0.33.1-rust` (2026-11-19). [V] The variant is chosen by Gradle flavor (`KT/sdk/build.gradle.kts:47-61`): `go` redirects `proton_crypto` to `libgojni.so` from `me.proton.crypto:android-golib` (`KT/libs.versions.toml:11`, `KTS/ProtonDriveSdk.kt:125-134`); `rust` embeds `libproton_crypto.so` (`KT/sdk/build.gradle.kts:184-189`).

**How they call the library.**

- [V] **Kotlin** (7,802 lines + 625 lines of JNI C): `System.loadLibrary("proton_drive_sdk_jni")` (`KTS/ProtonDriveSdk.kt:24-27`). The JNI exposes `handleRequest`/`handleResponse` (`KT/sdk/src/main/jni/proton_drive_sdk.c:11-48`) and thirteen C trampolines whose address it returns to Kotlin to put in the messages (`:137-226`). Each request creates a `ProtonDriveSdkNativeClient` object, a weak reference to which serves as `bindings_handle` (`KTS/internal/ProtonDriveSdkNativeClient.kt:52`, `:74-79`); uploads are serialized in a per-object queue (`KTS/internal/JniBaseProtonDriveSdk.kt:16`, `KTS/internal/TaskQueue.kt:12-13`).
- [V] **Swift** (9,458 lines): direct call of the C code through a `CProtonDriveSDK` module (`refs/sdk/client/cs/headers/module.modulemap:1-4`, `SW/Sources/Plumbing/SDKRequestHandler.swift:98`), a registry of callback handles (`:95-96`), response decoding by inspecting the `Any` type (`:106-238`). **Static** linking that pulls in the .NET runtime: `GSS`, `sqlite3`, `icucore` frameworks and a `libbootstrapperdll` bootstrap object (`SW/Package.swift:44-61`). Binary downloaded (`:29-33`).

**Shape of the exposed API.**

- [V] Kotlin: `suspend` functions and `Flow` (`KTS/ProtonDriveClient.kt:23-54`), `Uploader.uploadFromStream(channel)` (`KTS/Uploader.kt:7-15`), `DownloadController` with `pause`/`tryResume` (`KTS/DownloadController.kt:6-15`). The host supplies a `ClientHost{userId, httpClient, userAddressResolver, publicAddressResolver}` (`KTS/ClientHost.kt:4-9`), that is, exactly the HTTP and the account of §2.
- [V] Swift: `async` functions paired with a `cancelXxx(cancellationToken: UUID)` per operation (`SW/Sources/Client/ProtonDriveClient/ProtonDriveClient.swift:236-1166`). Its HTTP protocol describes itself as provisional: "Temporary native-binding API pending a common HTTP-client interface" (`SW/Sources/Client/ProtonDriveClient/HttpClientProtocol.swift:22-26`).

**What they teach about ABI stability.**

1. [V] The C header is stable because it is empty of meaning: the whole ABI is in the `.proto` and in untyped pointer signatures.
2. [V] The binding is built from the same commit as the library: Gradle copies the header, the `.proto` and the `.so` from `client/cs` (`KT/sdk/build.gradle.kts:168-189`, `:228-236`). No compatibility between versions is promised or testable.
3. [V] The schema evolves without compatibility precautions: tag 1006 disappeared from `Request` without `reserved` (`PROTO:33-34`), field 6 skipped in `UploadFromFileRequest` (`PROTO:551-553`); `reserved` appears only twice (`PROTO:1455`, `:1464`).
4. [V] Interop breaking changes over the course of the CHANGELOG: enumerations returning UIDs instead of metadata (`CHLOG:203`), SHA-1 changed from string to bytes (`:179`), node type required for the available name (`:41`), move and trash results returned one by one (`:97`, `:129`), removal of `getThumbnails` (`:368`), error enumerations realigned to the proto order (`:212`).
5. [V] The same CHANGELOG lists the bugs this boundary has cost Proton: double free of a cancellation token (`:769`), native clients collected by the GC during a long request (`:565`), memory leak on SHA-1 supply (`:340`), deadlock caused by telemetry (`:424`), serialization of requests versus the freeing of their handle (`:106`), leak of cancellation tokens (`:105`), leak of JNI references (`:112`), wrong checksum on partial read (`:108`), HTTP response streams freed by end detection instead of an explicit signal (`:141`).
6. [V] The public copies are partial: `KT/settings.gradle.kts:49` includes a `:testapp` module and `KT/sdk/build.gradle.kts:65` a `src/hostExample/kotlin` directory, both absent from the clone; the Swift target `TestingToolkit` (`SW/Package.swift:63-65`) is too. There is neither a host example nor a test to read.

---

## 6. C# versus the TypeScript SDK

### 6.1 What C# covers

[V] Public API of `ProtonDriveClient` (`SDK/ProtonDriveClient.cs:142-373`), all of it exposed by the C exports.

| Sync client need | C# | Reference |
|---|---|---|
| Root, node, nodes in batches, children of a folder | yes (children: UID only) | `SDK/ProtonDriveClient.cs:142-165` |
| Volume events with cursor | yes | `:332-338`, `SDK/Volumes/VolumeOperations.cs:169-214` |
| Upload of a new file | yes | `:190-204` |
| Upload of a revision | yes, against the last known revision | `:218-229`, `SDK/Nodes/Upload/NewRevisionDraftProvider.cs:34-39` |
| Verified download | yes, by revision UID | `:237-240`, `SDK/Nodes/Download/RevisionReader.cs:66-73` |
| Folder creation | yes | `:157-160` |
| Move and rename | yes, in batches of 150; a rename is a move with `TargetName` | `:255-261`, `SDK/Nodes/Move/NodeMoveOperation.cs:16`, `SDK/Nodes/Move/NodeMoveItem.cs:11-16` |
| Trash: trash, restore, delete, list, empty | yes | `:290-330` |
| Available name (conflicted copies) | yes | `:243-246` |
| Devices | yes (`DEVICE_TYPE_LINUX` exists) | `:346-373`, `PROTO:788-793` |

**Events.** [V] `EnumerateEventsAsync` is not a subscription but a one-shot enumeration: without a cursor it returns only the latest identifier (`SDK/Volumes/VolumeOperations.cs:175-180`); with a cursor it pages through `v2/volumes/{id}/events/{cursor}` (`SDK/Api/Volumes/VolumesApiClient.cs:34-39`) until exhausted. A server-side `Refresh` yields `EventsContinuityLostEvent`: "mark their current state as stale and resync" (`SDK/Events/EventsContinuityLostEvent.cs:3-4`). The identifier of each event is the cursor to persist (`SDK/Events/DriveEvent.cs:9-12`). The polling cadence and the persistence are the host's responsibility. Creation, update and metadata update are merged into a single `NodeUpdatedEvent` (`SDK/Api/Volumes/Events/VolumeEventDtoExtensions.cs:19-24`). `SharedWithMeUpdatedEvent` and `EventsScopeAccessLostEvent` exist in the model but are instantiated nowhere in the core (search: only the conversions `CEX/InteropConversionExtensions.cs:274-288`).

### 6.2 What TS has in addition

[V] According to `refs/sdk/client/js/src/protonDriveClient.ts`: event subscriptions and scheduler (`:412-442`), `renameNode` (`:603`), `copyNodes` (`:656`), revisions `iterateRevisions`/`restoreRevision`/`deleteRevision` (`:768-793`), `getNodeHierarchy` and `getFolderSize` (`:577-590`), share management, invitations, bookmarks (`:877-1010`), `iterateFolderChildren` returning full nodes (`:516`), a readable stream with random access (`refs/sdk/client/js/src/interface/download.ts:58`), unknown size at upload (`refs/sdk/client/js/src/interface/upload.ts:24`), SDK events such as `RequestsThrottled` (`refs/sdk/client/js/src/interface/events.ts:1-6`), the `NodeCreated`/`NodeUpdated` distinction (`:72-80`). None of this is essential to the scope of the brief, unless one wants a ready-made event scheduler.

### 6.3 C# features useful for sync

[V] Most of them also exist on the TS side (block verification, fast upload of small files, pause/resume, expected SHA-1: files `refs/sdk/client/js/src/internal/upload/{blockVerifier,smallFileUploader,controller}.ts`, `interface/upload.ts:34`). What the C# code guarantees:

- **Verification of each block before upload**: decryption of the prefix of the encrypted packet and comparison with the first 16 bytes of the plaintext, then a verification token (`SDK/Nodes/Upload/Verification/BlockVerifierBase.cs:8-9`, `:20-46`); a new encryption attempt on failure (`SDK/Api/Files/RegularRevisionUploadBackend.cs:28`, `:50-60`).
- **Integrity checks at close**: uploaded size equal to the announced size (`SDK/Nodes/Upload/RevisionWriter.cs:202-207`), expected SHA-1 supplied by the host (`:216-227`), signed manifest of the block SHA-256 hashes (`:168`, `:250`). A file modified during upload is therefore detected.
- **Optimistic concurrency on revisions**: creation carries `CurrentRevisionId` (`SDK/Nodes/Upload/NewRevisionDraftProvider.cs:34-39`); a concurrent draft raises `RevisionDraftConflictException` (`:104-107`).
- **Cleanup of its own orphaned drafts**, recognized by the client UID (`:97-103`, `SDK/Nodes/Upload/NewFileDraftProvider.cs:172`). `ProtonDriveClientOptions.uid` must therefore be persisted (`PROTO:447-450`), otherwise a draft left behind by a crash blocks the file.
- **Tolerant close**: on `IncompatibleState`, checks whether the revision is already sealed (`SDK/Api/Files/RegularRevisionUploadBackend.cs:150-165`).
- **Retries on blocks**: 4 attempts for download (`SDK/Nodes/Download/BlockDownloader.cs:44`), 1 for upload plus a refresh of the target on 404 (`SDK/Api/Files/RegularRevisionUploadBackend.cs:197-231`), `Retry-After` is honored (`:251-265`).
- **Verified download**: manifest signature checked at the end of the download (`SDK/Nodes/Download/RevisionReader.cs:66-73`, `:366-385`).

**The "upload resume" is not a resume after a restart.** [V] The state of the draft (blocks read, blocks uploaded) is in memory (`SDK/Nodes/Upload/RevisionDraft.cs:22-23`). `Resume()` restarts the same function in the same `UploadController` (`SDK/Nodes/Upload/UploadController.cs:65-79`, `:140-155`). A read error on the source makes the draft non-resumable (`SDK/Nodes/Upload/RevisionWriter.cs:448-451`, with `// TODO: Seek the content stream and allow resuming the upload`). On disposal, the unfinished draft is deleted on the server (`SDK/Nodes/Upload/RevisionDraft.cs:168-175`). After the daemon stops, a large file starts over from zero.

---

## 7. C# CHANGELOG

### 7.1 Versions and dates

[V] `CHLOG`, at the top: `cs/v0.33.1` (2026-11-18, `:3`), `v0.33.0` (2026-11-05, `:10`), `v0.32.1` (2026-10-23, `:21`), `v0.32.0` (2026-10-22, `:25`), `v0.31.1` (2026-10-09, `:32`), `v0.31.0` (2026-10-08, `:38`), `v0.30.0` (2026-10-02, `:48`), `v0.29.2` (2026-09-30, `:54`). First dated entry: `cs/v0.1.0-alpha.3` of 2025-10-14 (`:799`). That is about 33 minor versions in 13 months, always in 0.x, one to four releases per month.

Milestones useful to sync [V]: upload pause/resume (`:663`, December 2025), SHA-1 verification (`:521`), .NET 10 (`:312`), event enumeration (`:245`, 2026-06-12) then through interop (`:118`, 2026-08-26), devices (`:199-201`), fast upload of small files (`:182`), move (`:163`) then in batches (`:99`), transfer buffers on disk (`:42`), "Resume upload on space available" (`:35`).

### 7.2 New cryptographic model, sync module, Linux

[V] **No mention** of these three topics in `CHLOG`: a search for `linux` returns nothing; `sync` appears only in "asynchronous" and "synchronously"; `crypto` appears only for package version bumps (`:238`, `:242`, `:729`), the clock (`:298`) and "Address security review of C# crypto" (`:746`). The C# handles AEAD (`:756`, `SDK/Api/Files/RegularRevisionUploadBackend.cs:55`).

[V] The change is announced at the repository level: the new model is targeted for "end of 2026/early 2027", after which "any client that only implements the previous cryptography including older SDK releases will **not** interoperate" (`refs/sdk/README.md:23-28`). The TS SDK already carries traces of it: telemetry `cryptoModel: 'v1' | 'v1.5'` (`refs/sdk/client/js/src/interface/telemetry.ts:142`) and "The service owns the logic to switch between old and new crypto model" (`refs/sdk/client/js/src/internal/nodes/cryptoService.ts:65`). Nothing equivalent in the C# code (a search for `crypto model`, `cryptoModel` returns nothing).

[V] The root README also classifies the audience: Proton clients first; non-commercial personal projects allowed under conditions; third-party production use "not yet ready" (`refs/sdk/README.md:11-15`). Conditions for a personal project: official endpoints, an honest `x-pm-appversion` in the format `external-drive-{name}@{semver}-{channel}`, event-based sync, no Proton branding, a "third-party application" notice when credentials are entered (`:40-71`).

### 7.3 The sync module exists, elsewhere

[V] The README announces "Sync - Coming soon" (`refs/sdk/README.md:6`) and the clone contains no sync module. But the Windows client repository contains seven projects `Proton.Drive.Sdk.Sync.{Agent,Adapter,Client,DataAccess,Engine,Shared,Windows}` (`refs/windows-drive/ProtonDrive.slnx:18-24`), in `net10.0` (`refs/windows-drive/sync/cs/Directory.Build.props:6`), built on the `Proton.Drive.Sdk` package (`refs/windows-drive/sync/cs/Directory.Packages.props:24`), with folders `ConflictResolution`, `Reconciliation`, `Propagation`, `UpdateDetection`. This repository is under GPLv3 (`refs/windows-drive/README.md:7`). Outside my scope: not analyzed here. It has no C export, so option (c) gives no access to it.

---

## 8. Factual verdict on option (c)

### 8.1 What it provides

- [V] Drive logic maintained by Proton: 23,017 lines of C# (`Proton.Drive.Sdk` and `Proton.Sdk`, 507 files) covering the key hierarchy, encrypted and hashed names, the upload protocol with verification, verified download, events, moves with re-encryption, and trash.
- [V][R] Code used in production by Proton: Android and Apple through the bindings, Windows through the NuGet package.
- [V] A sustained rate of fixes (§7.1).
- [S] Tracking of the cryptographic migration, **if** the C# SDK receives it in time and if the library is then rebuilt: nothing in the C# code starts it at this commit (§7.2).
- [V] Recognized identification: the `x-pm-drive-sdk-version` header and the `ITEM_CREATOR_THIRD_PARTY_WITH_SDK` category (`PROTO:1481-1486`).

### 8.2 What it does not provide

- [V] Authentication, session, second factor, account keys: on the host side, with SRP and OpenPGP in Rust (§2.2).
- [V] HTTP policy: application and session headers, 429/5xx retries for ordinary calls, refresh on 401 (§2.1).
- [V] Event ordering and sync state (§6.1, §2.3).
- [V] Resuming a transfer after a restart (§6.3).
- [V] Proton's sync engine (§7.3).

### 8.3 Costs

- **Build chain.** [V][S] Three toolchains: Rust for the daemon; .NET 10 SDK with AOT compilation (and `clang`); Rust again with `just` for `libproton_crypto`. Plus a local NuGet feed named `Proton` and manual packaging of `Proton.Cryptography`. No Go if the Rust backend is used. No public recipe, no official `linux-x64` binary (§3.2). The brief forbids installing packages tonight and the presence of `dotnet` could not be checked: to be recorded in `missing_tools.md` if applicable.
- **Binding to write.** [V] Order of magnitude given by the official bindings: 7,800 lines (Kotlin) and 9,500 (Swift) for the whole surface. A Drive subset requires about 27 request types, about ten `extern "C"` callbacks, the HTTP bridge streaming in both directions with cancellation, the retry policy, and a bridge between .NET threads and the Rust async executor.
- **Maintenance.** [V] Every version bump requires rebuilding the library, regenerating the protobuf and adapting the binding, with no backward compatibility (§5). The crypto migration will make this bump mandatory.
- **Distribution.** [V][S] Three `.so` files to ship, plus the system's OpenSSL and ICU (§3.4), and a .NET runtime with its garbage collector and its thread pool inside the daemon.

### 8.4 Risks

- **Informal ABI.** [V] Wrong signature comments, "optional" fields that are not, no version negotiation (§1.2, §1.4). The only reliable specification is the code of the two official bindings.
- **Safety.** [V] Handles are raw pointers; memory addresses are carried in protobuf messages; buffer lifetimes are defined by convention (§1.3). [S] A mistake results in undefined behavior or in the process being terminated (§1.5), not in an `Err`.
- **Secrets.** [V] Unlocked private keys cross the boundary as `BytesValue` and are copied into managed memory (`CEX/InteropMessageHandler.cs:341`, `CEX/InteropProtonAccountClient.cs:32-34`). [S] Wiping them can then no longer be controlled from Rust. The SDK's SQLite cache contains keys, in clear text without `cache_encryption_key` (§2.3).
- **Cross-runtime debugging.** [S] Three worlds in one process (Rust, .NET AOT, the crypto Rust), with no managed debugger; the .NET runtime installs its own signal handlers. [V] A favorable point: errors come back with the .NET stack in `Error.context`.
- **Dependence on a partial mirror.** [V] Tests, CI, host examples and the search module are absent from the public repository (§3.2, §5): the `linux-x64` build of the C exports would be validated by no one other than the maintainer.
- **Schedule.** [V] SDK declared not ready for third-party production use, interface liable to change, crypto migration in the coming months (`refs/sdk/README.md:11-30`).

### 8.5 Reading

This is a judgment, not a fact.

For a solo maintainer, option (c) combines the host obligations common to any use of a Proton SDK (HTTP and account, hence SRP and OpenPGP in Rust anyway) with the most expensive boundary to maintain: `unsafe` FFI, AOT compilation with no public recipe, two runtimes in the daemon. What it brings of its own compared with (a) is the Drive logic maintained by Proton; compared with (b), only the absence of Node. Yet the cryptographic building block it embeds is already published Rust (`proton-rpgp`, `proton-srp`), and the same Drive logic exists in TypeScript with a wider surface and a public npm package (`@protontech/drive-sdk`, `refs/sdk/client/README.md:5`).

If C# is kept in order to benefit from Proton's code, one variant deserves to be compared before (c): a C# helper process that uses the managed SDK and the Account module directly, with no C exports and no AOT. It keeps the .NET chain but removes the FFI boundary and gets login, second factor, retries and TLS pinning ready-made (`ACC/ProtonApiSession.cs:94-158`, `ACC/ProtonClientConfigurationExtensions.cs:40-109`). It inherits the provisional status of the Account module (§2.2). Not studied here.

---

## Uncertainties

1. **Nothing was compiled.** The buildability of `Proton.Drive.Sdk.CExports` for `linux-x64`, the recipe in §3.5, the size in §3.6 and the runtime behavior are unverified.
2. **Machine tooling not inspected** (refused by the sandbox): presence and version of `dotnet` (10 required), `clang`, `cargo`, `just`, `protoc`, and the real architecture (`x64` or `arm64`).
3. **Crypto version match.** `dotnet-crypto` has no public tag; nothing says that `fc2c1088` (2026-10-22) is the source of `Proton.Cryptography` 0.40.1 required by the SDK of 2026-11-19. The check on seven symbols is not proof.
4. **Proton's cargo registry.** The index responds publicly; the actual download of the crates and the durability of this access are not verified. Fallback: crates.io (0.9.0 and 0.8.4), at the price of a fix to `Cargo.toml`.
5. **Go backend.** Its source is not in the shallow clone; I did not check whether it can be built for Linux or when it will be removed.
6. **.NET behaviors marked [S]**: shared library by default in AOT, loading of the system's OpenSSL and ICU, process termination on an uncaught exception in an export, signal handlers, lookup of neighboring `.so` files, `null` value of absent protobuf submessages.
7. **Protobuf in Rust.** Support for `edition = "2023"` by the Rust tooling not verified.
8. **Cryptographic migration.** No trace in the C# at this commit; I do not know whether the work exists in an internal branch or when it will reach the C exports.
9. **Is the public mirror complete and up to date?** `internal/`, the tests, `incubating/search` and the examples are missing; other differences from the internal repository are possible.
10. **Sync module of the Windows client**: only spotted (§7.3). Its portability outside Windows and its license with regard to reuse were not studied.
11. **C# Account module**: partially read (session, address keys, HTTP configuration). Human verification (CAPTCHA), hardware security keys and error cases not examined.
12. **Bindings license.** The repository is MIT, but the Kotlin POM declares GPLv3 (`KT/build.gradle.kts:119-125`). No effect on a Rust binding written from scratch; to be clarified if one wanted to draw closely on the Kotlin code.
13. **Counts.** Line counts come from `wc -l` (comments and blank lines included); "about 27 requests" for a minimal client is my own count, not a measurement.
