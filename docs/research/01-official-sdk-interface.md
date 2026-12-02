# 01 — Official Proton Drive SDK (TypeScript): public interface, integration requirements, wiring by the official CLI

| | |
|---|---|
| **Subject** | The official Proton Drive SDK in TypeScript (`@protontech/drive-sdk`): what it exposes, what the host must provide to it, and how the official `proton-drive` CLI (Bun) wires it. Facts intended for the decision "(a) port the protocol to Rust" vs "(b) embed the official SDK". |
| **Date** | 2026-11-27 |
| **Commit studied** | `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` of 2026-11-19 (hash verified in `refs/sdk/.git/refs/heads/main:1`; shallow clone of `https://github.com/ProtonDriveApps/sdk.git`, `refs/sdk/.git/config:7`; the date comes from the instructions, I could not run `git log`). |
| **Sources read** | `refs/sdk/README.md`, `refs/sdk/client/js/` (TS SDK), `refs/sdk/cli/` (CLI), `refs/sdk/incubating/account/js/` (account module used by the CLI), `refs/sdk/config/js/`. Supplement: public metadata from the npm registry (read-only, 2026-11-27). No call to the Proton API, no code from `refs/` executed. |

**Conventions.** Path prefixes: `SDK/` = `refs/sdk/client/js/src/`, `CLI/` = `refs/sdk/cli/src/`, `ACC/` = `refs/sdk/incubating/account/js/src/`. Other paths are given from the root of the working repository.
Evidence level: **[V]** verified in the code (path:line) · **[D]** stated by the documentation / a comment / a CHANGELOG, not by code · **[R]** read from the npm registry metadata on 2026-11-27 · **[S]** assumed or deduced, not verified.

---

## 0. The essentials

1. The TS SDK is a **"Drive logic" library without authentication**: it does no login, no session management, and does not supply the user's addresses/keys (`refs/sdk/README.md:77-83` [D]). The host injects 6 mandatory dependencies (`httpClient`, `entitiesCache`, `cryptoCache`, `account`, `openPGPCryptoModule`, `srpModule`) and 5 optional ones (`SDK/interface/index.ts:139-151` [V]).
2. Official status: "**not yet ready for third-party production use**", personal non-commercial use allowed, interface still shifting, and a **change of cryptographic model announced for "end of 2026/early 2027"**, after which clients that implement only the old crypto "will **not** interoperate" (`refs/sdk/README.md:11-15, 21-30` [D]).
3. The README announces a **"Sync — Coming soon: high-level sync functionality using the Client module"** module (`refs/sdk/README.md:6` [D]). No sync code is present in the clone.
4. The repository package carries the placeholder version `0.0.1` (`refs/sdk/client/js/package.json:3` [V]); the clone's CHANGELOG stops at `js/v0.23.0` (2026-10-19); the npm registry serves `0.24.0`, published on 2026-11-19 [R].
5. At runtime the SDK depends on `@protontech/crypto` (Proton's OpenPGP.js v6) through direct imports (`SDK/crypto/driveCrypto.ts:1`, `SDK/internal/upload/cryptoService.ts:3` [V]); this package is declared **GPL-3.0** on npm whereas the SDK is MIT [R].
6. The only non-browser host in the repository is the **CLI under Bun 1.4.2** (`refs/sdk/cli/package.json:6-8` [V]). Node is used only for tests (with a polyfill), Deno is mentioned nowhere.
7. The CLI authenticates through a **"session fork" in the browser** (`ACC/auth.ts:113-176` [V]), not through SRP in the terminal; the account module's SRP path does not handle 2FA (`ACC/auth.ts:38-100` [V]).
8. SDK retry: **fixed delays, no exponential backoff** in the API service (1 s for 5xx, only once; `Retry-After` or 10 s for 429; 5 s when offline, with no limit) (`SDK/internal/apiService/apiService.ts:15-82, 276-406` [V]).
9. Transfers: blocks of **4 MiB**, **no resumption** of an interrupted transfer, upload bounded to 5 files / **40 MiB of cumulative expected size** (so one large file blocks all the others), download bounded to 5 files × 10 blocks (`SDK/internal/upload/streamUploader.ts:24`, `SDK/internal/upload/queue.ts:11-20`, `SDK/internal/download/fileDownloader.ts:22`, `SDK/internal/download/queue.ts:17` [V]).
10. Several behaviors to know about before relying on the SDK for a sync (details and references below): **file** names not validated on read, `sha1Verified` always `false` via `getNode`, automatic creation of a volume if the account has none, no SHA-1 verification on download, entity cache containing decrypted names in clear text, crypto cache never purged.

---

## 1. The package

### 1.1 Identity and distribution

| Item | Value | Evidence |
|---|---|---|
| Name | `@protontech/drive-sdk` | `refs/sdk/client/js/package.json:2` [V] |
| Version in the repository | `0.0.1` (placeholder) | `refs/sdk/client/js/package.json:3` [V] |
| `VERSION` constant | `packageJson.version` | `SDK/version.ts:1-3` [V] |
| Last CHANGELOG entry | `js/v0.23.0 (2026-10-19)` | `refs/sdk/client/js/CHANGELOG.md:3` [V] |
| Latest npm version | `0.24.0`, published 2026-11-19T08:01:25Z; `0.23.0` published 2026-10-19T10:45:38Z; 75 versions since 2025-07-02 | [R] |
| License | MIT | `refs/sdk/client/js/package.json:5`, `refs/sdk/README.md:98` [V] |
| Entry | `main: dist/index.js`, `types: dist/index.d.ts`; no `exports`, `type` or `engines` field | `refs/sdk/client/js/package.json:6-7` [V] + [R] |
| Published content | `dist`, `src`, `sbom.cdx.json`; 17.3 MB unpacked, 1143 files | `refs/sdk/client/js/package.json:8-12` [V] + [R] |
| Build | `tsc --emitDeclarationOnly` then `swc src -d dist` | `refs/sdk/client/js/package.json:14` [V] |
| API types | generated by `openapi-typescript ../../api/openapi-drive.json`; the OpenAPI JSON **is not in the clone**, the generated types are: `SDK/internal/apiService/driveTypes.ts` (13,922 lines), `coreTypes.ts` (25,742 lines) | `refs/sdk/client/js/package.json:19` [V] |
| Usage rule | "Use only what is exported by the library. […] Anything else is internal implementation that can change without warning." | `refs/sdk/client/js/README.md:3` [D] |

Consequence of the placeholder version: the SDK sends the header `x-pm-drive-sdk-version: js@${VERSION}` (`SDK/internal/apiService/apiService.ts:178, 247` [V]), so `js@0.0.1` if it is compiled from the repository sources without rewriting `package.json`. The published builds presumably rewrite the version [S] (the CLI's build script computes its version from the git tags `js/v*`, `refs/sdk/cli/scripts/build-cli.mjs:99-129` [V], but does not rewrite `package.json`).

Size of the TS code excluding tests and generated types (counted with `wc -l`): ~29,500 lines in total, of which the core useful for a sync ≈ 13,600 lines: `internal/apiService` 719, `internal/nodes` 4,306, `internal/shares` 853, `internal/events` 894, `internal/upload` 3,299, `internal/download` 1,582, `internal/devices` 421, `crypto` 1,508. The rest (`sharing`, `sharingPublic`, `photos`, `search`, `diagnostic`, `additionalNodeMetadata`) ≈ 10,550 lines. 88 `*.test.ts` files.

### 1.2 Dependencies

`refs/sdk/client/js/package.json:29-64` [V]:

- `dependencies`: `@boltffi/runtime` 0.31.1 (wasm bindings of the search module, ESM only, `refs/sdk/client/js/jest.config.js:7-8`), `@noble/hashes` ^1.8.0 (streaming SHA-1, `SDK/internal/upload/digests.ts:1`), `comlink` ^4.4.2, `ttag` ^1.8.7 (translation of error messages).
- `optionalDependencies`: `@xmldom/xmldom`, `exifreader` (optional `additionalNodeMetadata` module).
- `peerDependencies`: **`@protontech/crypto` ^2.2.0**, with a local patch (`refs/sdk/config/js/patches/@protontech%2Fcrypto@2.2.0.patch:1-16`: replaces `openpgp/lightweight` with `openpgp`).

`@protontech/crypto@2.2.0` depends on `openpgp` = `npm:@protontech/openpgp@~6.3.1`, `bcryptjs`, `core-js`, `comlink`, `@noble/hashes` ^2.4.0, `@openpgp/web-stream-tools` (`refs/sdk/cli/bun.lock:441` [V]). On npm: license **GPL-3.0**, `type: module`, exports `.`, `./polyfill`, `./proxy/endpoint/api.ts`, `./srp`, `./subtle/*`, `./serverTime`, `./constants`, `./utils`… [R]. The `.ts` paths and the CLI's `tsconfig`, which points to `node_modules/@protontech/crypto/src/index.ts` (`refs/sdk/cli/tsconfig.json:15-21` [V]), indicate a package distributed as TypeScript sources [S].

This is not just an "injectable" dependency: the SDK imports it directly, whatever OpenPGP module the host provides [V]:

- `SDK/crypto/interface.ts:1` (types `CryptoApiInterface`, `PrivateKeyReference`, `PublicKeyReference`, `SessionKey`, `VERIFICATION_STATUS`);
- `SDK/crypto/index.ts:4` (`export { VERIFICATION_STATUS } from '@protontech/crypto'`);
- `SDK/crypto/driveCrypto.ts:1` (HMAC: `@protontech/crypto/subtle/hmac.ts`);
- `SDK/internal/upload/cryptoService.ts:3` and `SDK/internal/download/cryptoService.ts:3` (`computeSHA256` from `@protontech/crypto/subtle/hash.ts`).

### 1.3 JS engines

- **Browsers**: primary target. The package README is titled "Drive SDK for web" (`refs/sdk/client/js/README.md:1`), SWC lowers the syntax according to a `.browserslistrc` (`:9`) — a file **absent from the clone**. No polyfill is shipped (`:17`); required runtime APIs are listed: `Array.fromAsync`, `Uint8Array.prototype.toBase64`/`fromBase64`/`toHex`/`fromHex`, the `cause` option of `Error` (`:21-23`) [D].
- Uses observed in the code [V]: `Promise.withResolvers` (`SDK/internal/nodes/debouncer.ts:54`), *iterator helpers* (`SDK/internal/upload/streamUploader.ts:253, 369`, `SDK/internal/download/fileDownloader.ts:405-412`, `SDK/internal/events/eventScheduler.ts:77`), `Array.fromAsync` (`SDK/internal/devices/manager.ts:29`), base64/hex on `Uint8Array` (`SDK/crypto/openPGPCrypto.ts:18`, `SDK/crypto/driveCrypto.ts:140, 351, 446`, `SDK/internal/upload/apiService.ts:173, 234`), WHATWG streams, `FormData`/`Blob` (`SDK/internal/upload/apiService.ts:308-309`), `Headers`/`Response`, `AbortSignal`, `crypto.getRandomValues` (`SDK/crypto/openPGPCrypto.ts:15`), `performance.now` (`SDK/crypto/driveCrypto.ts:729`). `tsconfig`: `target: es2021`, `lib: esnext, dom` (`refs/sdk/client/js/tsconfig.json:18-19`).
- **Bun**: the only non-browser host in the repository. `engines.bun: "1.4.2"` (`refs/sdk/cli/package.json:6-8` [V]); the CLI uses Bun-specific APIs (`bun:sqlite`, `Bun.secrets`, `Bun.file`, `Bun.Image`).
- **Node**: only a test runner (`refs/sdk/client/js/package.json:23`, `refs/sdk/client/js/README.md:13`), with `import '@protontech/crypto/polyfill'` as a preamble (`refs/sdk/config/js/jest.setup.ts:1`) and SWC transpilation of the ESM packages (`refs/sdk/config/js/jest.config.js:20-23`) [V]. No Node compatibility declaration for production.
- **Deno**: no mention in the repository (text search) [V].

### 1.4 What the CHANGELOG says (`refs/sdk/client/js/CHANGELOG.md`)

First entry: `js/v0.0.4 (2025-06-02) — Initial commit` (`:548-550`). Pace: 23 minor versions (0.1.0 on 2025-07-29 → 0.23.0 on 2026-10-19) in under 15 months in this file; npm counts a 24th [R]. Entries that break or change the interface in ways that matter for a sync:

| Version (date) | Change | Line |
|---|---|---|
| 0.23.0 (2026-10-19) | "Require node type for getting available name"; experimental search methods | `:3-8` |
| 0.21.0 (2026-08-11) | "Always fetch fresh children uids from the server" | `:50-53` |
| 0.20.1 (2026-08-07) | "Always return decrypted nodes before throwing errors" | `:56-59` |
| 0.20.0 (2026-07-29) | "Expose active revision directly instead of wrapping it in result object"; "Rename public link to URL access" | `:62-73` |
| 0.19.2 (2026-07-13) | "Allow upload with no expectedSize" | `:76-80` |
| 0.18.1 (2026-06-25) | "Rename lastSyncDate to lastSyncTime" | `:99-103` |
| 0.17.0 (2026-06-11) | "**Merge node entities**" (end of `MaybeNode`/`DegradedNode`); "Use error object instead of string in all NodeResults" | `:128-133` |
| 0.16.0 (2026-05-29) | "Add method to iterate events"; "Prefer iterate over UIDs over nodes" | `:135-146` |
| 0.15.2 (2026-05-19) | "Retry network errors more times and with bigger delay" | `:148-154` |
| 0.15.0 (2026-05-06) | "Integrate @protontech/crypto"; "Add events subscriptions for CLI" | `:161-169` |
| 0.14.5 (2026-04-08) | "Change move function to support returning validation error" | `:195-199` |
| 0.13.1 (2026-03-19) | "Make LatestEventIdProvider.getLatestEventId async" | `:225-229` |
| 0.13.0 (2026-03-11) | "Implement small file upload endpoint" | `:231-236` |
| 0.12.0 (2026-03-02) | "**Support AEAD block encryption**"; "Add AEAD crypto test and FF management" | `:242-246` |
| 0.9.8 (2026-02-10) | "Add SHA1 upload verification" | `:275-279` |
| 0.9.0 (2025-12-17) | "Allow download with signature issues"; "Add empty-trash Implementation" | `:319-323` |
| 0.6.0 (2025-10-24) | "Add getAvailableName method" | `:372-376` |
| 0.5.0 (2025-10-03) | "Do not send cleartext file size"; "Batch and split per volume trash/restore/delete nodes" | `:390-402` |
| 0.4.0 (2025-09-22) | "Add copyNodes"; "Return FastForward event if there is no relevant core event" | `:410-416` |
| 0.1.0 (2025-07-29) | "Refactor event manager"; "Add support of client UID" | `:471-479` |

CLI CHANGELOG (`refs/sdk/cli/CHANGELOG.md`): `cli/v0.4.2 (2026-06-09) Initial commit` (`:91-93`) → `cli/v0.9.0 (2026-10-05)` (`:3-15`: `takeout` command, "Suggest upgrades when hitting insufficient quota"). Notable: 0.7.0 (2026-07-30) "Automatically skip nodes with identical content", "Allow sqlite parallel reads"; 0.6.0 "Support pass as credentials store"; 0.5.0 "Respect telemetry preference", "Add log rotation".

### 1.5 Mentions of the new cryptographic model, of "sync", of Linux

- **New crypto model**: only in the README (`refs/sdk/README.md:14, 23-30` [D]) and in code comments: "The service owns the logic to switch between old and new crypto model" (`SDK/internal/nodes/cryptoService.ts:65`, `SDK/internal/shares/cryptoService.ts:23`), "The problem will be gone with migration to new crypto model" (`SDK/internal/nodes/cryptoService.ts:367, 555`), "The upcoming Crypto V2 model will close this gap by having a signature of a hash of the manifest" (`:584-590`). No "V2" implementation in the code; the CHANGELOGs do not mention it (text search) [V]. Telemetry distinguishes `cryptoModel: 'v1' | 'v1.5'` (`SDK/interface/telemetry.ts:142`), "v1.5" = AEAD session key (`SDK/crypto/driveCrypto.ts:867`) [V].
- **AEAD already in use** [V]: the node key of a **new file** is generated with `enableAead: true`, unconditionally (`SDK/internal/upload/cryptoService.ts:47-49`); the content key then follows the key's preferences (`SDK/crypto/driveCrypto.ts:128-130`) and the blocks/thumbnails are encrypted with `enableAeadWithEncryptionKeys: true` (`:736, 784`). Everything else (passphrases, names, hash key, extended attributes, folders) stays outside AEAD (`:30-41, 87, 172, 407, 434, 475, 559`). On read, a session key without an algorithm is interpreted as `aes256` + `gcm` (`SDK/crypto/openPGPCrypto.ts:267-271`).
- **Sync**: `refs/sdk/README.md:6` ("Coming soon"); `refs/sdk/incubating/README.md:11` cites "a sync, search" as examples of higher-level modules; the table of incubating modules lists only `Client` (Kotlin/Swift) and `Search` (Rust) (`:26-29`), and the clone contains only `incubating/account` and `incubating/client` [V].
- **Linux**: `DeviceType.Linux = 'Linux'` (`SDK/interface/devices.ts:15-19`), API value 3 (`SDK/internal/devices/apiService.ts:125-149`); on the CLI side: libsecret required (`refs/sdk/cli/README.md:14`), `linux/x64-baseline` build without AVX2 (`:20`), XDG paths (`:102-104`, `CLI/config.ts:127-134`). No mention of a Linux sync client [V].

---

## 2. Client construction and injected dependencies

### 2.1 Constructor

`SDK/interface/index.ts:139-151` [V] (the typo "Contructor" is in the source):

```ts
export interface ProtonDriveClientContructorParameters {
    httpClient: ProtonDriveHTTPClient;
    entitiesCache: ProtonDriveEntitiesCache;   // = ProtonDriveCache<string>
    cryptoCache: ProtonDriveCryptoCache;       // = ProtonDriveCache<CachedCryptoMaterial>
    account: ProtonDriveAccount;
    openPGPCryptoModule: OpenPGPCrypto;
    srpModule: SRPModule;
    config?: ProtonDriveConfig;
    telemetry?: ProtonDriveTelemetry;          // = Telemetry<MetricEvent>
    featureFlagProvider?: FeatureFlagProvider;
    latestEventIdProvider?: LatestEventIdProvider;
    searchServiceProvider?: SearchServiceProvider;
}
```

`new ProtonDriveClient({...})` (`SDK/protonDriveClient.ts:184-357`) instantiates `DriveCrypto`, `DriveAPIService`, then the modules `shares`, `nodes`, `sharing`, `download`, `upload`, `devices`, `events`; it wires up two internal listeners that keep the cache up to date from events (`:270-273`). The constructor makes no network calls [V].

Public exports (`SDK/index.ts:7-15`): `./cache`, type `OpenPGPCrypto`, class `OpenPGPCryptoWithCryptoProxy`, `./errors`, `NullFeatureFlagProvider`, `./interface`, types `CoreApiEvent`/`EventScheduler`/`EventSubscription`, `ProtonDriveClient`, `VERSION`, and `generateNodeUid` (deprecated). **Not exported** by the index: `ProtonDrivePhotosClient`, `ProtonDrivePublicLinkClient`, the `Telemetry` class and its handlers (`SDK/telemetry.ts`), `initDiagnostic`. The CLI reaches them through deep imports resolved to the sources (`refs/sdk/cli/tsconfig.json:13-14`, `CLI/init.ts:7-8`, `CLI/telemetry/telemetry.ts:1-8`) [V].

### 2.2 `httpClient: ProtonDriveHTTPClient`

`SDK/interface/httpClient.ts:1-27` [V]:

```ts
export interface ProtonDriveHTTPClient {
    fetchJson(request: ProtonDriveHTTPClientJsonRequest): Promise<Response>;
    fetchBlob(request: ProtonDriveHTTPClientBlobRequest): Promise<Response>;
}
type ProtonDriveHTTPClientBaseRequest = {
    url: string; method: string; headers: Headers;
    timeoutMs: number;          // "When timeout is reached, the request will be aborted with TimeoutError."
    signal?: AbortSignal;
};
export type ProtonDriveHTTPClientJsonRequest = Base & { json?: object; body?: XMLHttpRequestBodyInit };
export type ProtonDriveHTTPClientBlobRequest = Base & { body?: XMLHttpRequestBodyInit; onProgress?: (progress: number) => void };
```

Implicit contract, read from `SDK/internal/apiService/apiService.ts` [V]:

- **Return the `Response` even on an HTTP error** (do not throw on 4xx/5xx): the SDK reads `status`, `ok`, `statusText`, `headers.get('retry-after')` and `json()` (`:197-212, 257-268, 353-403`).
- **Signal through the `name` of the thrown error**: `'AbortError'` (`:315-318`), `'OfflineError'` (`:320-325`), `'TimeoutError'` (`:327-331`); other network errors are recognized by `isNetworkError` (`SDK/internal/errors.ts:71-123`: `name` `OfflineError`/`NetworkError`, message `network error`, `TypeError` "Failed to fetch"/"Load failed"…, "socket hang up", "other side closed", codes `ECONNRESET`/`EPIPE`/`UND_ERR_SOCKET`).
- **Honor `timeoutMs`**: 30,000 ms for JSON, 600,000 ms for blocks (`:15, 20, 191, 251`).
- **Add authentication and identification**: the SDK only sets `Accept`, `Language`, `x-pm-drive-sdk-version`, `Content-Type` (JSON) or `pm-storage-token` (blocks) (`:175-183, 244-248`). `x-pm-appversion`, `x-pm-uid`, `Authorization` and the session refresh on 401 are the host's responsibility (see §8.2).
- `onProgress` is optional: if it is never called, the SDK credits the whole block at the end (`SDK/internal/upload/apiService.ts:311-321`).
- The same `httpClient` serves requests to `baseUrl` and the absolute block storage URLs (`BareURL`) (`SDK/internal/apiService/apiService.ts:215-231`).

### 2.3 `account: ProtonDriveAccount`

`SDK/interface/account.ts:3-45` [V]:

```ts
export interface ProtonDriveAccount {
    getOwnPrimaryAddress(): Promise<ProtonDriveAccountAddress>;
    getOwnAddresses(): Promise<ProtonDriveAccountAddress[]>;
    getOwnAddress(emailOrAddressId: string): Promise<ProtonDriveAccountAddress>;
    hasProtonAccount(email: string): Promise<boolean>;
    getPublicKeys(email: string, forceRefresh?: boolean): Promise<PublicKey[]>;
}
export interface ProtonDriveAccountAddress {
    email: string; addressId: string; primaryKeyIndex: number;
    keys: { id: string; key: PrivateKey }[];
}
```

- `PrivateKey`/`PublicKey` are the `PrivateKeyReference`/`PublicKeyReference` types of `@protontech/crypto` (`SDK/crypto/interface.ts:1-3`): the host must therefore **unlock the address keys itself** (user key + address tokens) and hand them over as objects of that same crypto module.
- Usage: `keys[primaryKeyIndex]` to sign (`SDK/internal/shares/manager.ts:98, 151-152, 193-194`); all the keys of the address to decrypt the share (`SDK/internal/shares/cryptoService.ts:70, 79`); `getPublicKeys(email)` on every node decryption to verify signatures (`SDK/internal/nodes/cryptoService.ts:96-98, 114-116`) and on every download (`SDK/internal/download/cryptoService.ts:120-125`) → the host should cache them (the CLI does so in memory, `ACC/addresses.ts:27, 150-177`).

### 2.4 Caches

Aliases: `ProtonDriveEntitiesCache = ProtonDriveCache<string>`, `ProtonDriveCryptoCache = ProtonDriveCache<CachedCryptoMaterial>` (`SDK/interface/index.ts:117-118`). Interface and contents: §6. The SDK provides `MemoryCache` ("not recommended […] in production", `SDK/cache/memoryCache.ts:6-12`) and `NullCache` (`SDK/cache/index.ts:1-3`).

### 2.5 `openPGPCryptoModule: OpenPGPCrypto`

Interface with 24 operations (`SDK/crypto/interface.ts:40-220` [V]): `generatePassphrase`, `generateSessionKey`, `encryptSessionKey`, `encryptSessionKeyWithPassword`, `generateKey`, `encryptArmored`, `encryptAndSign`, `encryptAndSignArmored`, `encryptAndSignDetached`, `encryptAndSignDetachedArmored`, `sign` (with `signatureContext`), `signArmored`, `verify`, `verifyArmored`, `decryptSessionKey`, `decryptArmoredSessionKey`, `decryptKey`, `decryptAndVerify`, `decryptAndVerifyDetached`, `decryptArmored`, `decryptArmoredAndVerify`, `decryptArmoredAndVerifyDetached`, `decryptArmoredWithPassword`.

Provided implementation: `new OpenPGPCryptoWithCryptoProxy(cryptoProxy: CryptoApiInterface)` (`SDK/crypto/openPGPCrypto.ts:9-12`). Observable parameters: keys generated with `type: 'ecc'`, `curve: 'ed25519Legacy'`, userID `{ name: 'Drive key' }`, `aeadProtect` depending on `enableAead` (`:54-71`); passphrase = 32 random bytes encoded in base64 (`:14-19`). The CLI initializes the proxy in the same thread: `CryptoApi.init({}); CryptoProxy.setEndpoint(new CryptoApi(), …)` (`CLI/init.ts:102-106`).

### 2.6 `srpModule: SRPModule`

`SDK/crypto/interface.ts:5-27` [V]: `getSrp(version, modulus, serverEphemeral, salt, password)`, `getSrpVerifier(password)`, `computeKeyPassword(password, salt)`, `generateKeySalt()`. Mandatory in the constructor, but used only for password-protected public links (`SDK/crypto/driveCrypto.ts:250-329`, `SDK/protonDriveClient.ts:282-288`) — not for nodes, upload or download [V].

### 2.7 `config?: ProtonDriveConfig`

`SDK/interface/config.ts:1-28`, default values `SDK/config.ts:18-24` [V]:

- `baseUrl?: string` — **without scheme**; default `'drive-api.proton.me'`; the SDK prefixes `https://`.
- `language?: string` — default `'en'`; sent in the `Language` header.
- `clientUid?: string` — identifies the client for upload drafts: a conflicting draft created by the same `clientUid` is deleted and then recreated automatically; otherwise it is an error, unless `overrideExistingDraftByOtherClient` is set (`SDK/interface/config.ts:16-27`, `SDK/internal/upload/manager.ts:274-307`).

### 2.8 `telemetry?: ProtonDriveTelemetry`

`SDK/interface/telemetry.ts:1-11` [V]: `{ getLogger(name: string): Logger; recordMetric(event: MetricEvent): void }`, `Logger = { debug, info, warn, error(msg, error?) }`. Default if absent: `new Telemetry()` (`SDK/protonDriveClient.ts:197-199`) = console log at INFO level **and metrics printed to the console** (`SDK/telemetry.ts:84-88, 347-354`). The SDK itself sends nothing to Proton: it calls `recordMetric`, and the host decides (see §8.6). Events: `apiRetrySucceeded`, `debounceLongWait`, `upload`, `download`, `decryptionError`, `verificationError`, `blockVerificationError`, `volumeEventsSubscriptionsChanged`, `performance` (`SDK/interface/telemetry.ts:13-145`).

### 2.9 `featureFlagProvider?: FeatureFlagProvider`

`isEnabled(flagName: FeatureFlags, signal?): Promise<boolean>`; a single flag, `FeatureFlags.DriveSmallFileUpload` (`SDK/interface/featureFlags.ts:5-11`). Default `NullFeatureFlagProvider` → `false` (`SDK/featureFlags.ts:6-11`): the single-request "small file" upload is therefore **disabled by default** [V].

### 2.10 `latestEventIdProvider?: LatestEventIdProvider`

`getLatestEventId(treeEventScopeId: string): Promise<string | null>` (`SDK/interface/events.ts:8-10`). Required **only** by the deprecated subscriptions `subscribeToTreeEvents`/`subscribeToDriveEvents` (explicit error otherwise, `SDK/internal/events/index.ts:79-83, 188-192`); the scope is `'core'` or a `volumeId`. `iterateEvents` does not use it [V].

### 2.11 What the SDK does not provide

Authentication, session management, address provider (`refs/sdk/README.md:77-83` [D]); the `x-pm-appversion` header; persistence (caches, event cursors); any logic for synchronization, local file system access or name sanitization [V, by absence].

---

## 3. Public methods useful to a sync client

All in `SDK/protonDriveClient.ts`. The `NodeOrUid` parameters accept an entity or its UID (`SDK/transformers.ts:41-54`). Iterators are lazy `AsyncGenerator`s; ordering is never guaranteed.

| Need | Method | Line |
|---|---|---|
| "My files" root | `getMyFilesRootFolder(): Promise<NodeEntity>` | `:469` |
| Children (UIDs) | `iterateFolderChildrenNodeUids(parentNodeUid, filterOptions?: { type?: NodeType }, signal?): AsyncGenerator<string>` | `:484` |
| Children (entities, **deprecated**) | `iterateFolderChildren(parentNodeUid, filterOptions?, signal?): AsyncGenerator<NodeEntity>` | `:516` |
| Nodes by UID | `iterateNodes(nodeUids: NodeOrUid[], signal?): AsyncGenerator<MaybeMissingNode>` | `:552` |
| One node | `getNode(nodeUid): Promise<NodeEntity>` | `:563` |
| Root→node chain | `getNodeHierarchy(nodeUid): Promise<NodeEntity[]>` | `:577` |
| Folder size | `getFolderSize(nodeUid, signal?): Promise<FolderSizeInfo>` | `:590` |
| Create a folder | `createFolder(parentNodeUid, name, modificationTime?: Date): Promise<NodeEntity>` | `:748` |
| Rename | `renameNode(nodeUid, newName): Promise<NodeEntity>` | `:603` |
| Move | `moveNodes(nodeUids, newParentNodeUid, signal?): AsyncGenerator<NodeResult>` | `:627` |
| Copy | `copyNodes(items: (NodeOrUid \| { uid; name })[], newParentNodeUid, signal?): AsyncGenerator<NodeResultWithNewUid>` | `:656` |
| Trash | `trashNodes(nodeUids, signal?)`, `restoreNodes(nodeUids, signal?)`, `deleteNodes(nodeUids, signal?)`: `AsyncGenerator<NodeResult>` | `:689, 707, 725` |
| Empty the trash | `emptyTrash(): Promise<void>` | `:730` |
| List the trash | `iterateTrashedNodeUids(signal?): AsyncGenerator<string>`; `iterateTrashedNodes` deprecated | `:501, 538` |
| Upload | `getFileUploader(parentFolderUid, name, metadata: UploadMetadata, signal?): Promise<FileUploader>`; `getFileRevisionUploader(nodeUid, metadata, signal?)` | `:1119, 1132` |
| Download | `getFileDownloader(nodeUid, signal?): Promise<FileDownloader>`; `getFileRevisionDownloader(nodeRevisionUid: string, signal?)` | `:1059, 1067` |
| Free name | `getAvailableName(parentFolderUid, name, nodeType: NodeType): Promise<string>` | `:1152` |
| Events | `iterateEvents(treeEventScopeId, lastEventId?, signal?): AsyncGenerator<DriveEvent>`; `getEventScheduler(callback): Promise<EventScheduler>`; deprecated: `subscribeToTreeEvents`, `subscribeToDriveEvents` | `:391, 412, 430, 442` |
| SDK events | `onMessage(eventName: SDKEvent, callback: () => void): () => void` | `:369` |
| Revisions | `iterateRevisions(nodeUid, signal?)`, `restoreRevision(revisionUid)`, `deleteRevision(revisionUid)` | `:768, 783, 793` |
| Devices | `iterateDevices(signal?)`, `getDevice`, `createDevice(name, deviceType)`, `renameDevice`, `deleteDevice` | `:1167-1217` |

### 3.1 Root

`getMyFilesRootFolder()` → `SharesManager.getRootIDs()` → `GET drive/v2/shares/my-files` (`SDK/internal/shares/apiService.ts:35-50`), IDs memorized in RAM for the lifetime of the client (`SDK/internal/shares/manager.ts:24, 50-52`), share key decrypted and put in the crypto cache (`:60-61`), volume written to the entities cache (`:62-68`), then `getNode("volumeId~rootNodeId")` (`SDK/internal/nodes/nodesAccess.ts:82-86`) [V].

**Side effect**: if the API answers "not found" (`NotFoundAPIError`), the SDK **creates a volume** (`POST drive/volumes`) with the primary key of the primary address (`SDK/internal/shares/manager.ts:76-80, 96-114`, `SDK/internal/shares/apiService.ts:86-121`) [V].

### 3.2 Children of a folder

- `iterateFolderChildrenNodeUids`: first loads the parent (`getNode`), then paginates `GET drive/v2/volumes/{volumeId}/folders/{nodeId}/children?FoldersOnly=1&AnchorID=…` until `More === false` (`SDK/internal/nodes/nodesAccess.ts:122-136`, `SDK/internal/nodes/apiService.ts:287-317`). The only accepted filter is `NodeType.Folder`, otherwise `Error('Filter options supports only folders')` (`nodesAccess.ts:129-132`). **Always a network request**: the list of children is never served from the cache [V].
- `iterateFolderChildren` (deprecated): same listing; each child is served from the cache if it is there and not stale, otherwise it is loaded in batches of 30 UIDs (`BATCH_LOADING_SIZE`, `nodesAccess.ts:40, 146-178`) via `POST drive/v2/volumes/{volumeId}/links` `{ LinkIDs }` (`apiService.ts:684-697`), with decryption running at a concurrency of 30 (`nodesAccess.ts:46, 305-310`). Errors are **deferred**: all valid nodes are yielded, then `ProtonDriveError('Some items could not be loaded', { cause })` is thrown (`SDK/internal/batchLoading.ts:72-92`, `nodesAccess.ts:319-322`).
- Upload drafts (a file without an active revision) are filtered out (`apiService.ts:787-791`). The code does not filter out nodes moved to the trash; the server's behavior on this point is not visible from the client side (see Uncertainties).

### 3.3 Reading nodes

- `getNode(uid)`: cache if present and not `isStale`, otherwise API (`nodesAccess.ts:88-103`). A missing node or a draft → `ValidationError('Item not found')` (`apiService.ts:162-170`).
- `iterateNodes(uids)`: yields a `NodeEntity` or `{ missingUid }` for UIDs that the API no longer returns (and removes them from the cache) (`nodesAccess.ts:206-219, 324-331`). Per volume: batches of 100 `LinkIDs` (`API_NODES_BATCH_SIZE`, `apiService.ts:32, 230`), up to 15 volumes in parallel (`API_CONCURRENCY`, `:29, 213`).
- `getNodeHierarchy(uid)`: walks up `parentUid` to the root, with loop detection (`nodesAccess.ts:105-116`).
- `getFolderSize(uid)`: `GET drive/volumes/{volumeId}/folders/{nodeId}/calculate-descendents-size` → `{ size, numberOfDescendants }`, active **and** trashed nodes (`apiService.ts:576-588`, `SDK/interface/nodes.ts:230-241`).

### 3.4 `createFolder`

`SDK/internal/nodes/nodesManagement.ts:356-388` [V]: validates the name, loads the parent + keys, generates a node key, hash key, encrypted name, name hash and, if `modificationTime` is provided, an XAttr `{ Common: { ModificationTime } }` (`SDK/internal/nodes/extendedAttributes.ts:54-63`), then `POST drive/v2/volumes/{volumeId}/folders` (`apiService.ts:536-574`). Returns an entity **built locally** (`creationTime: new Date()`, `nodesManagement.ts:401-441`); the keys go to the crypto cache (`:386`).
Errors: `ValidationError` (empty name or longer than 255, `SDK/internal/nodes/validations.ts:5-23`), `ValidationError('Creating folders in non-folders is not allowed')` (`nodesManagement.ts:361-363`), `NodeWithSameNameExistsValidationError` with `existingNodeUid` taken from `Details.ConflictLinkID` (`apiService.ts:568-571, 740-756`).

### 3.5 `renameNode`

`nodesManagement.ts:47-107` [V]: `PUT drive/v2/volumes/{volumeId}/links/{nodeId}/rename` with `Name`, `NameSignatureEmail`, `Hash`, `OriginalHash` (`apiService.ts:350-386`). `OriginalHash` serves as a concurrency guard: if the node has changed on the server side, the API returns code 2000, converted into `NodeOutOfSyncError` (an **internal** subclass of `ValidationError`, `SDK/internal/nodes/errors.ts:3-5`) and the cache is marked stale (`nodesManagement.ts:88-96`). Renaming the root: `ValidationError('Renaming root item is not allowed')` (`:59-61`). **Name conflict**: no specific mapping in `renameNode` → a plain `ValidationError` with `code === 2500` (`SDK/internal/apiService/errors.ts:70, 84`). Returns an updated local copy.

### 3.6 `moveNodes`

`nodesManagement.ts:109-195` [V]: **sequential**, one result per node. For each node: re-encryption of the passphrase and of the name for the new parent, new hash, then `PUT drive/v2/volumes/{volumeId}/links/{nodeId}/move` with `ParentLinkID`, `NodePassphrase`, `Name`, `Hash`, `OriginalHash`, `ContentHash: null` (+ `NodePassphraseSignature`/`SignatureEmail` only if the key author is anonymous) (`apiService.ts:388-431`). Only the `nodeId` of the target parent is sent, in the URL of the source volume: **same volume only** (`:405-410`); the doc says "Only move withing the same section is supported" (`SDK/protonDriveClient.ts:617-620`).
Errors carried by `NodeResult`: "Moving root item is not allowed", "Moving item to a non-folder is not allowed" (`nodesManagement.ts:146-151`), "Cannot move item without a valid name, please rename the item first" (`SDK/internal/nodes/cryptoService.ts:866-870`), `NodeWithSameNameExistsValidationError` (`apiService.ts:427-430`). `AbortError` is thrown by the generator (`nodesManagement.ts:112-114`).

### 3.7 `copyNodes`

Sequential; **server-side** copy without any content transfer: `POST drive/volumes/{volumeId}/links/{nodeId}/copy` with `TargetVolumeID`, `TargetParentLinkID`, and the re-encrypted passphrase and name (`apiService.ts:433-474`, `nodesManagement.ts:198-281`); optional name per item. Reading note: the returned UID is built with the **source** volume (`apiService.ts:473`), which looks wrong for a cross-volume copy [S].

### 3.8 Trash

- `trashNodes` → `POST drive/v2/volumes/{volumeId}/trash_multiple`; `restoreNodes` → `PUT …/trash/restore_multiple`; `deleteNodes` (**permanent** deletion of nodes already in the trash, "Only the owner can do that", `SDK/protonDriveClient.ts:713`) → `POST …/trash/delete_multiple`; body `{ LinkIDs }` (`apiService.ts:476-520`). Grouped by volume, in batches of 100, sequential (`:904-929`). Per-item errors are read from `Responses[].Response.{Code, Error}` (`:716-738`); a failure of the whole request escapes from the generator. Cache: node marked stale after trash/restore, removed after delete (`nodesManagement.ts:283-308`).
- `emptyTrash()` → `DELETE drive/volumes/{volumeId}/trash` on the own volume (`apiService.ts:490-492`, `nodesManagement.ts:131-135`); no cache update [V].
- `iterateTrashedNodeUids()`: own volume only; `GET drive/volumes/{volumeId}/trash?Page=n` until an empty page (`apiService.ts:320-348`, `nodesAccess.ts:138-141`).

### 3.9 Upload

Obtaining an uploader: `getFileUploader` / `getFileRevisionUploader` **wait for a place in the upload queue**, with no network call (`SDK/internal/upload/index.ts:49-111`). The place is released only at the end of an upload that was started (`:64-66`, `SDK/internal/upload/fileUploader.ts:137-142, 209`): an uploader that was obtained but never started keeps its place [V, re-read].

`UploadMetadata` (`SDK/interface/upload.ts:3-55`):

```ts
type UploadMetadata = {
    mediaType: string;
    expectedSize: number | null;   // null = unknown size: disables size checks
    expectedSha1?: string;         // hex, 40 chars; mismatch -> IntegrityError
    modificationTime?: Date;       // encrypted in the XAttr
    additionalMetadata?: object;   // JSON, encrypted in the XAttr; "Common" key forbidden
    overrideExistingDraftByOtherClient?: boolean;
};
interface FileUploader {
    uploadFromStream(stream: ReadableStream, thumnbails: Thumbnail[], onProgress?: (uploadedBytes: number) => void): Promise<UploadController>;
    uploadFromFile(fileObject: File, thumnbails: Thumbnail[], onProgress?): Promise<UploadController>;
}
interface UploadController { pause(): void; resume(): void; completion(): Promise<{ nodeRevisionUid: string; nodeUid: string }>; }
```

Flow (stream path) [V]:

1. Draft: `POST drive/v2/volumes/{v}/files` with encrypted name, `Hash`, `MIMEType`, `ClientUID`, `IntendedUploadSize` (rounded to 100,000 bytes, `null` below that), node key, passphrase, `ContentKeyPacket` + signature, `SignatureAddress` (`SDK/internal/upload/apiService.ts:83-135`). For a new revision: `POST drive/v2/volumes/{v}/files/{l}/revisions` with `CurrentRevisionID`, `ClientUID`, `IntendedUploadSize` (`:137-161`).
2. Verification data: `GET drive/v2/volumes/{v}/links/{l}/revisions/{r}/verification` (`:163-176`).
3. Blocks: the stream is read in 4 MiB slices, SHA-1 of the plaintext computed on the fly, encryption + encrypted detached signature, a **verification re-decryption** of each block, and a verification token = XOR of the verification code and the first encrypted bytes (`SDK/internal/upload/cryptoService.ts:138-164, 203-231`), SHA-256 of the ciphertext; links request `POST drive/blocks` (`apiService.ts:200-255`); upload `POST <BareURL>` as multipart (field `Block`) with `pm-storage-token` (`:301-322`).
4. Commit: `PUT drive/v2/volumes/{v}/files/{l}/revisions/{r}` with `ManifestSignature` (signature of the manifest = concatenation of the SHA-256 hashes of the thumbnails sorted by type, then of the blocks sorted by index, `SDK/internal/upload/streamUploader.ts:706-714`), `SignatureAddress`, `XAttr`, `ChecksumVerified`, `Photo: null` (`apiService.ts:257-278`). XAttr written: `{ Common: { ModificationTime, Size, BlockSizes, Digests: { SHA1 } }, …additionalMetadata }` (`SDK/internal/nodes/extendedAttributes.ts:86-114`). `ChecksumVerified` is true only if `expectedSha1` was provided and matches (`streamUploader.ts:670-672`).

Integrity checks before commit (`streamUploader.ts:632-673`): block count and total size if `expectedSize !== null`, SHA-1 if `expectedSha1` → `IntegrityError`.

Internal retries: encryption of a block is retried once (`MAX_BLOCK_ENCRYPTION_RETRIES`, `:76, 315-354`); upload of a block is retried up to 3 times (`MAX_BLOCK_UPLOAD_RETRIES`, `:82, 564-567`); expired token (HTTP 404) → new token (`:538-558`); `TimeoutError` → parallelism reduced to 1 block, then retry, with no counter (`:531-536, 578-597`). If the commit fails, the SDK checks whether the revision is nonetheless active before concluding that it failed (`SDK/internal/upload/manager.ts:405-427`).

Failure: the draft is deleted (`fileUploader.ts:137-142, 223-225, 296-298`; `apiService.ts:280-299`). **No resume**: "The file uploader is not reusable. If the upload is interrupted, a new file uploader must be created." (`SDK/protonDriveClient.ts:1099-1100`). The doc adds: "Client should not automatically retry the upload if it fails. The upload should be initiated by the user again." (`:1102-1105`) [D].

Name conflict on creation (`SDK/internal/upload/manager.ts:255-328`): code 2500 with `Details.{ConflictLinkID, ConflictRevisionID?, ConflictDraftRevisionID?, ConflictDraftClientUID?}`. If the conflict is a draft with **our** `clientUid` (or if `overrideExistingDraftByOtherClient` is set), the draft is deleted and the creation is retried; otherwise `NodeWithSameNameExistsValidationError(message, code, existingNodeUid, isUnfinishedUpload)` (`SDK/errors.ts:73-85`). The **name is not validated on the client side** in the upload path (no call to `validateNodeName` in `SDK/internal/upload/`) [V].

Progress: `onProgress` receives a running total of **encrypted** bytes sent, which can go backwards when a block is retried (`streamUploader.ts:40-57, 155-160`).

### 3.10 Download

Obtaining a downloader: `getFileDownloader(nodeUid)` waits for a slot (5 simultaneous downloads), then loads the node and its keys (`SDK/internal/download/index.ts:31-69`). Errors: `ValidationError` "Cannot download a folder", "This file has missing crypto material", "This file has no version available to download". Same remark as for the upload: the slot is released only at the end of a download that has started (`:54`, `SDK/internal/download/fileDownloader.ts:269-272`).

```ts
interface FileDownloader {
    getClaimedSizeInBytes(): number | undefined;
    downloadToStream(streamFactory: WritableStream, onProgress?: (downloadedBytes: number) => void): DownloadController;
    unsafeDownloadToStream(streamFactory: WritableStream, onProgress?): DownloadController;   // no checks, debugging
    getSeekableStream(): SeekableReadableStream;                                              // random access, no verification
}
interface DownloadController { pause(): void; resume(): void; completion(): Promise<void>; isDownloadCompleteWithSignatureIssues(): boolean; }
```
(`SDK/interface/download.ts:1-98`)

Flow (`fileDownloader.ts:177-273`) [V]: the list of blocks is fetched in pages of 20 via `GET drive/v2/volumes/{v}/files/{l}/revisions/{r}?PageSize=20&FromBlockIndex=n` (`SDK/internal/download/apiService.ts:7, 25-74`); each block: `GET <BareURL>` with `pm-storage-token`, read entirely into memory, **SHA-256 of the encrypted data compared with the hash provided by the API** (`SDK/internal/download/cryptoService.ts:70-80`), decrypted with the content session key **without per-block signature verification** (`:32-51`); written **in order** to the `WritableStream`; at the end of the file, the **manifest signature** is verified with the public keys of the content author, or the node key if anonymous (`:82-125`).

- Manifest signature failure: all the data has **already been written**, `completion()` rejects with `IntegrityError` and `isDownloadCompleteWithSignatureIssues()` becomes true — it is up to the client to decide whether to keep the file (`fileDownloader.ts:260-264`, `SDK/interface/download.ts:65-80`).
- The SDK **does not compare** the decrypted content with `claimedDigests.sha1` or `claimedSize` (no occurrence in `SDK/internal/download/`) [V]. The CLI adds this check (§8.7).
- The SDK does not close the write stream, it only releases the lock (`fileDownloader.ts:252-258`).
- Internal retries: a block is retried once (`:345-349`); expired token (HTTP 404) → new token (`:331-339`). No resumption of an interrupted download; same guidance "Client should not automatically retry" (`SDK/protonDriveClient.ts:1035-1038`) [D].
- `getSeekableStream()` requires `claimedBlockSizes` in the XAttr and throws otherwise (`fileDownloader.ts:71-85`).

### 3.11 `getAvailableName`

`nodesManagement.ts:450-487` [V]: computes the HMAC hashes of `name`, then of `nom (1).ext` … in batches of 10 (`AVAILABLE_NAME_BATCH_SIZE`), up to index 1000 (`AVAILABLE_NAME_LIMIT`), and queries `POST drive/v2/volumes/{v}/links/{parent}/checkAvailableHashes` `{ Hashes, ClientUID }` (`apiService.ts:628-658`). Returns the name matching the first free hash returned. Format: `name (i).ext` for files/photos, `name (i)` for folders/albums (`SDK/internal/nodes/nodeName.ts:4-26`). Failure: `ValidationError('Could not find an available name')`. Numbering starts at **1** (`:459-464`), although the public documentation cites `file (2).txt` (`SDK/protonDriveClient.ts:1147`).

### 3.12 Devices

`SDK/interface/devices.ts:4-21`: `Device = { uid, type: DeviceType, name: Result<string, Error | InvalidNameError>, rootFolderUid, creationTime, lastSyncTime?, shareId (deprecated) }`, `DeviceType = Windows | MacOS | Linux`.

- `iterateDevices()`: `GET drive/devices`, then reads the root nodes to get the name (`SDK/internal/devices/manager.ts:40-61`, `SDK/internal/devices/apiService.ts:32-44`). `rootFolderUid = VolumeID~Share.LinkID`: a device is an additional root folder **in the user's volume**, with its own share.
- `createDevice(name, type)`: generates the share key, the root node key, the encrypted name, the hash key (`SDK/internal/devices/cryptoService.ts:16-69`), `POST drive/devices` with `Device: { Type, SyncState: 0 }` (`apiService.ts:63-117`).
- `renameDevice`: renames the root node (`manager.ts:93-113`); `deleteDevice`: `DELETE drive/devices/{id}`.
- The API type `DeviceDataDto3` accepts `SyncState` and `LastSyncTime` on update (`SDK/internal/apiService/driveTypes.ts:3881-3889`), but **the TS SDK exposes no method to write them**: its only `PUT drive/devices/{id}` is used to erase the old name (`apiService.ts:52-61`, comment "Web clients do not update Device fields, that is only for desktop clients") [V].
- Discovery of new devices: through the events of the "My Files" scope, nodes without a parent (`SDK/protonDriveClient.ts:1162-1163`) [D].

### 3.13 Miscellaneous

`iterateRevisions` (uncached, unpaginated list, Active/Superseded states, `apiService.ts:600-610`), `restoreRevision`, `deleteRevision`, `iterateThumbnails`, sharing (`shareNode`, `iterateSharedNodeUids`, invitations, bookmarks…), `reportRecentlyAccessed`, and `experimental.*` (`getNodeUrl`, `getDocsKey`, `processCoreEvent`, `authURLAccess`, `initSearch`…, `SDK/protonDriveClient.ts:93-182`).

---

## 4. Types

### 4.1 UID

Strings composed with `~` (`SDK/internal/uids.ts:68-78`) [V]: node `volumeId~nodeId` (`:9-16`), revision `volumeId~nodeId~revisionId` (`:18-25`), thumbnail `volumeId~nodeId~thumbnailId`, invitation/member/URL `shareId~id`, device = raw `deviceId` (`:1-7`). `splitUid` throws if the number of parts is wrong. A node's `treeEventScopeId` = its `volumeId` (`SDK/internal/nodes/nodesAccess.ts:401, 545`). The CLI recognizes a node UID with `^([a-zA-Z0-9=_-]{88,108}|[a-zA-Z0-9_-]{22})~(…idem…)$` (`CLI/cli/paths.ts:462-464`).

### 4.2 `NodeEntity` and the degraded node

`SDK/interface/nodes.ts:31-131` [V]:

```ts
type NodeEntity = {
    uid: string; parentUid?: string;
    name: Result<string, Error | InvalidNameError>;
    keyAuthor: Author; nameAuthor: Author;
    directRole: MemberRole; membership?: Membership;
    ownedBy: { email?: string; organization?: string };
    type: NodeType;                 // 'file' | 'folder' | 'album' | 'photo'
    mediaType?: string;
    isShared: boolean; isSharedByUrl: boolean; deprecatedShareId?: string;
    creationTime: Date;             // server
    modificationTime: Date;         // server ("renamed, moved, etc.")
    trashTime?: Date;
    totalStorageSize?: number;      // all revisions, encrypted size
    activeRevision?: Revision;      // files
    folder?: { claimedModificationTime?: Date; isImported: boolean };
    treeEventScopeId: string;
    errors?: unknown[];
};
type MaybeMissingNode = NodeEntity | MissingNode;   // MissingNode = { missingUid: string }
type InvalidNameError = { name: string; error: string };
```

- **The `MaybeNode` and `DegradedNode` types no longer exist**: they were merged in 0.17.0 (`refs/sdk/client/js/CHANGELOG.md:132`). The comments in `SDK/interface/nodes.ts:7, 24, 26` and `SDK/transformers.ts:45, 49` still cite them, but no type of that name is defined (text search) [V].
- Degradation is carried field by field: `name` in error (decryption `Error` or `InvalidNameError` with the raw name), `Author` in error, `errors` for whatever belongs to no field (node key, hash key, content key, XAttr) (`SDK/interface/nodes.ts:116-130`, `SDK/internal/nodes/cryptoService.ts:127-167, 169-215, 301`). Undecryptable parent → fully degraded node (`nodesAccess.ts:338-349, 374-403`).
- **Name validation on read**: `validateNodeName` only checks "non-empty" and "≤ 255" (`SDK/internal/nodes/validations.ts:5-23`) — not `/`, despite the `@throws … contains a slash` comments in `SDK/protonDriveClient.ts:600, 745` (the 0.15.1 CHANGELOG notes "Remove slash validation name after decryption", `CHANGELOG.md:156-159`). And in `parseNode`, the validated `nodeName` result is assigned only in the **folder** branch (`nodesAccess.ts:584-587`); the **file** branch returns `...unparsedNode` without `name: nodeName` (`:547-578`): an empty or too-long file name therefore comes out as `ok` [V, re-read]. A client that writes to disk must sanitize on its own (`/`, `.`, `..`, null byte…); the CLI does so (`CLI/commands/fileSystem/downloadPathValidation.ts:5-106`).

### 4.3 `Revision` / `activeRevision`

`SDK/interface/nodes.ts:188-219` [V]:

```ts
type Revision = {
    uid: string; state: RevisionState;       // 'active' | 'superseded'
    creationTime: Date;                       // server
    contentAuthor: Author;
    storageSize: number;                      // encrypted size on the server side
    isImported: boolean;
    claimedSize?: number;                     // XAttr Common.Size
    claimedModificationTime?: Date;           // XAttr Common.ModificationTime (ISO 8601)
    claimedDigests?: { sha1?: string; sha1Verified: boolean };   // XAttr Common.Digests.SHA1
    claimedAdditionalMetadata?: object;       // rest of the XAttr
};
```

- "claimed" = declared by the client that uploaded, encrypted, unverifiable by the server; may be missing or wrong (`SDK/interface/download.ts:3-9`). XAttr parsing: `SDK/internal/nodes/extendedAttributes.ts:116-220` (tolerant: invalid field → ignored with a warning).
- `sha1Verified` reflects the server flag `ChecksumVerified` ("verified by the client during upload", `SDK/internal/apiService/driveTypes.ts:4638-4639`). It is carried over for revisions read through the revision endpoints (`SDK/internal/nodes/apiService.ts:945`) but **not** in the conversion of link metadata (`:803-817`): via `getNode`/`iterateNodes`/`iterateFolderChildren`, `activeRevision.claimedDigests.sha1Verified` is therefore always `false` (`nodesAccess.ts:569-572`) [V, re-read].
- `claimedBlockSizes` and `thumbnails` exist internally (`SDK/internal/nodes/interface.ts:205-208`) but are not exposed (`SDK/transformers.ts:159-172`).

### 4.4 Authors and signature verification

`SDK/interface/author.ts:12-29` [V]: `Author = Result<string | AnonymousUser, UnverifiedAuthorError>`, `AnonymousUser = null`, `UnverifiedAuthorError = { claimedAuthor?: string | null; error: string }`.

- `keyAuthor` aggregates: signature of the node key passphrase, of the content key, of the hash key, of the folder XAttr; the first failure wins (`SDK/internal/nodes/cryptoService.ts:264-283`).
- `nameAuthor`: signature of the name; `contentAuthor`: signature of the revision XAttr, used as an early indicator, since the manifest signature can only be verified after download (`:581-599`).
- Node without `SignatureEmail` (anonymous upload through a public link): verified with the parent's key; author `ok(null)` (`:100-117`, `SDK/internal/nodes/cryptoReporter.ts:126-145`).
- Historical tolerances: unsigned name before 2021-01-01 (`cryptoService.ts:364-370`), unsigned hash key before 2021-08-01 (`:552-558`), fallback to all address keys for the content key of nodes from before 2023 in the own volume (`:666-708`).
- The doc asks to verify the content author before download and to warn the user in case of a problem (`SDK/protonDriveClient.ts:1031-1033`) [D].

### 4.5 `Result`, batch results, errors

- `Result<T, E> = { ok: true; value: T } | { ok: false; error: E }`, helpers `resultOk`, `resultError` (`SDK/interface/result.ts:1-9`).
- `NodeResult = { uid; ok: true } | { uid; ok: false; error: Error }`; `NodeResultWithNewUid` adds `newUid` (`SDK/interface/nodes.ts:224-225`).
- **Public** errors (`SDK/errors.ts`): `ProtonDriveError` (base); `AbortError`; `ValidationError { code?, details? }`; `NodeWithSameNameExistsValidationError { existingNodeUid?, isUnfinishedUpload }`; `ServerError { statusCode?, code? }`; `RateLimitedError` (`code = 429`); `ConnectionError`; `DecryptionError`; `IntegrityError { debug? }`. "When SDK throws an error and it is not `ProtonDriveError`, it is unhandled error by the SDK and usually indicates bug" (`:12-13`).
- **Internal, non-exported** errors, detectable only by `error.name` or by their parent class: `APIHTTPError { statusCode }`, `APICodeError { code, debug? }` (`ServerError`), `NotFoundAPIError`, `InvalidRequirementsAPIError` (`ValidationError`) (`SDK/internal/apiService/errors.ts:90-121`), `NodeOutOfSyncError`, `SignatureVerificationError`.
- `ConnectionError` is declared but **never instantiated** by the SDK (the only occurrence of `new ConnectionError` is in a test); raw `httpClient` errors come out as they are after the retries (`SDK/internal/apiService/apiService.ts:339-346`) [V].

---

## 5. API service (`SDK/internal/apiService/`)

### 5.1 URL and headers

- Default base: `https://drive-api.proton.me` (`SDK/config.ts:20`); URL = `${baseUrl}/${chemin}` (`apiService.ts:186`). The `core/…` routes go through the same host (`SDK/internal/events/apiService.ts:39, 45`).
- Headers set by the SDK (JSON): `Accept: application/vnd.protonmail.v1+json`, `Language`, `x-pm-drive-sdk-version: js@<VERSION>`, `Content-Type: application/json` (omitted for `FormData`) (`apiService.ts:175-183`). Blocks: `pm-storage-token`, `Language`, `x-pm-drive-sdk-version` (`:244-248`).
- Left to the host: `x-pm-appversion`, `x-pm-uid`, `Authorization: Bearer …`, handling of 401. `HTTPErrorCode.UNAUTHORIZED = 401` is declared (`errorCodes.ts:3`) but the SDK does not handle this status.
- A comment anticipates a priority header that is not implemented (`apiService.ts:271-275`).

### 5.2 Retry policy (`apiService.ts:15-82, 276-406`) [V]

| Situation | Behavior | Constants |
|---|---|---|
| Signal already aborted | `AbortError('Request aborted')` | `:289-291` |
| Error `name === 'OfflineError'` | wait 5 s and retry, **without limit**; on the 10th consecutive failure, SDK event `transfersPaused`; `transfersResumed` on the first success | `OFFLINE_RETRY_DELAY_SECONDS = 5`, `TOO_MANY_SUBSEQUENT_OFFLINE_ERRORS = 10` (`:320-325, 456-470`) |
| `name === 'TimeoutError'` | 3 attempts in total, 1 s between attempts | `MAX_TIMEOUT_ERROR_RETRY_ATTEMPTS = 3`, `SERVER_ERROR_RETRY_DELAY_SECONDS = 1` (`:327-331`) |
| Network error (`isNetworkError`) | 3 attempts in total, 5 s between attempts | `MAX_NETWORK_ERROR_RETRY_ATTEMPTS = 3`, `NETWORK_ERROR_RETRY_DELAY_SECONDS = 5` (`:333-337`) |
| Other exception | 1 new attempt after 1 s, then the raw error is rethrown | `GENERAL_RETRY_DELAY_SECONDS = 1` (`:339-346`) |
| HTTP 429 | wait `parseInt(Retry-After)` seconds, or 10 s if absent/0/non-numeric, then retry **with no per-request limit** | `DEFAULT_429_RETRY_DELAY_SECONDS = 10` (`:359-363`) |
| 50 consecutive 429 responses (instance-wide counter, reset to zero by any non-429 response) | every request immediately throws `RateLimitedError` as long as less than 60 s have elapsed since the last 429; events `requestsThrottled` / `requestsUnthrottled` | `TOO_MANY_SUBSEQUENT_429_ERRORS = 50`, `…_TIMEOUT_IN_SECONDS = 60` (`:303-306, 408-436`) |
| HTTP 5xx | 1 new attempt after 1 s; after that the response is converted into an error | (`:370-378`) |
| 10 consecutive 5xx responses (global counter) | `ServerError('Too many server errors, please try again later')` for 60 s | `TOO_MANY_SUBSEQUENT_SERVER_ERRORS = 10` (`:299-302, 438-454`) |
| Success after a retry | metric `apiRetrySucceeded` (unless the previous failure was timeout/offline/network) | (`:380-401`) |

There is **neither exponential backoff nor jitter** in this service; `Retry-After` in HTTP date format is not handled (`parseInt`). The only increasing backoff in the SDK is that of the deprecated event manager (Fibonacci, §7.3). The class header comment gives network errors the delay "SERVER_ERROR_RETRY_DELAY_SECONDS" (`:94`) whereas the code applies 5 s [V].

### 5.3 Timeouts and parallelism

- Timeouts: 30 s (metadata), 600 s (block) (`:15, 20`).
- No global limit on simultaneous requests in `DriveAPIService`; the bounds are per module [V]:

| Bound | Value | Reference |
|---|---|---|
| Volumes queried in parallel for metadata | 15 | `SDK/internal/nodes/apiService.ts:29` |
| `LinkIDs` per metadata request, and per trash/restore/delete request | 100 | `:32` |
| UIDs per loading batch | 30 | `SDK/internal/nodes/nodesAccess.ts:40` |
| Simultaneous node decryptions | 30 | `:46` |
| Simultaneous file uploads | 5, and cumulative expected size < 40 MiB | `SDK/internal/upload/queue.ts:11, 20` |
| Blocks being uploaded / encrypted and waiting, per file | 5 / 15 | `SDK/internal/upload/streamUploader.ts:63, 69` |
| Simultaneous downloads | 5 | `SDK/internal/download/queue.ts:17` |
| Simultaneous blocks per downloaded file | 10 | `SDK/internal/download/fileDownloader.ts:22` |
| Blocks per revision page | 20 | `SDK/internal/download/apiService.ts:7` |
| Thumbnails per request | 30 | `:8` |
| `moveNodes`, `copyNodes` | 1 at a time | `SDK/internal/nodes/nodesManagement.ts:109, 197` |
| Anti-duplicate wait on the same node | 5 s max | `SDK/internal/nodes/debouncer.ts:11` |

### 5.4 JSON envelope and codes

- Success: field `Code` ∈ {1000 `OK`, 1001 `OK_MANY`, 1002 `OK_ASYNC`} (`errorCodes.ts:9-20`); 1002 is logged as "deferred action" (`apiService.ts:203-205`).
- Error: `{ Code, Error, Details, Exception?, message?, file?, line?, trace? }` (`errors.ts:29-38`). Multiple operations: `Responses: [{ LinkID, Response: { Code, Error } }]` (`SDK/internal/nodes/apiService.ts:708-738`).
- Conversion (`errors.ts:6-88`) [V]:

| Case | Error |
|---|---|
| HTTP 404, or unreadable body | `APIHTTPError(statusText, status)` (404 deliberately distinct from "not found") |
| `Code` 2501 `NOT_EXISTS` | `NotFoundAPIError` (→ `ValidationError`) |
| `Code` 2000 `INVALID_REQUIREMENTS` | `InvalidRequirementsAPIError` (→ `ValidationError`) |
| 2001 `INVALID_VALUE`, 2011 `NOT_ENOUGH_PERMISSIONS`, 2026 `NOT_ENOUGH_PERMISSIONS_TO_GRANT_PERMISSIONS`, 2500 `ALREADY_EXISTS`, 200001 `INSUFFICIENT_QUOTA`, 200002 `INSUFFICIENT_SPACE`, 200003 `MAX_FILE_SIZE_FOR_FREE_USER`, 200004 `MAX_PUBLIC_EDIT_MODE_FOR_FREE_USER`, 200100 `INSUFFICIENT_VOLUME_QUOTA`, 200101 `INSUFFICIENT_DEVICE_QUOTA`, 200201 `ALREADY_MEMBER_OF_SHARE_IN_VOLUME_WITH_ANOTHER_ADDRESS`, 200300 `TOO_MANY_CHILDREN`, 200301 `NESTING_TOO_DEEP`, 200600/200601/200602 (invitation/share quotas), 200800 `INSUFFICIENT_BOOKMARKS_QUOTA` | `ValidationError(message, code, details)` |
| Other code | `APICodeError(message, code, debug \|\| details)` (→ `ServerError`) |

Full list of known codes: `errorCodes.ts:17-41`.

---

## 6. Cache

### 6.1 Interface (`SDK/cache/interface.ts:16-104`) [V]

```ts
export interface ProtonDriveCache<T> {
    clear(): Promise<void>;
    setEntity(key: string, value: T, tags?: string[]): Promise<void>;
    getEntity(key: string): Promise<T>;                             // throws if absent
    iterateEntities(keys: string[]): AsyncGenerator<EntityResult<T>>;
    iterateEntitiesByTag(tag: string): AsyncGenerator<EntityResult<T>>;
    removeEntities(keys: string[]): Promise<void>;                  // no effect if absent
}
export type EntityResult<T> = { key: string; ok: true; value: T } | { key: string; ok: false; error: string };
```

Model: key → opaque value + plaintext tags for searching; `setEntity` replaces the previous tags. The SDK never calls `clear()` itself (text search) [V].

### 6.2 Entity cache (`T = string`, JSON serialized by the SDK)

| Key | Value | Tags | Reference |
|---|---|---|---|
| `node-<uid>` | `JSON.stringify` of the internal decrypted node: **plaintext name**, `encryptedName`, `hash`, authors, role, dates, `activeRevision` (size, date, SHA-1, block sizes, thumbnails), `isStale`, `thirdParty`/`sdk` flags | `volume:<volumeId>`; `nodeParentUid:<parentUid>` or `nodeRoot:<volumeId>`; `nodeTrashed` if in the trash | `SDK/internal/nodes/cache.ts:6-10, 33-49, 217-230` |
| `volume-<volumeId>` | `{ volumeId, shareId, rootNodeId, creatorEmail, addressId }`; "There is no cache invalidation" | — | `SDK/internal/shares/cache.ts:10, 21-25, 48-54` |
| `sharing-sharedByMe-nodeUids`, `sharing-sharedWithMe-nodeUids` | Comma-separated UIDs | — | `SDK/internal/sharing/cache.ts:117-133` |

"The cache of node metadata should not contain any crypto material" (`SDK/internal/nodes/cache.ts:22`): no keys, but **decrypted metadata** (names, emails, SHA-1). Protection at rest is the host's responsibility.

### 6.3 Crypto cache (`T = CachedCryptoMaterial`, non-serialized objects)

`SDK/interface/index.ts:119-137` [V]:

```ts
type CachedCryptoMaterial = {
    nodeKeys?: {
        passphrase: string;                 // passphrase of the node key, in plaintext
        key: PrivateKey;                    // unlocked private key
        passphraseSessionKey: SessionKey;   // session key in plaintext
        contentKeyPacket?: Uint8Array; contentKeyPacketSessionKey?: SessionKey;
        hashKey?: Uint8Array;
    };
    shareKey?: { key: PrivateKey; passphraseSessionKey: SessionKey };
    publicShareKey?: { key: PrivateKey };
};
```

Keys: `nodeKeys-<nodeUid>` (`SDK/internal/nodes/cryptoCache.ts:19-24, 49-51`), `shareKey-<shareId>` (`SDK/internal/shares/cryptoCache.ts:24-28, 52-54`). **Yes: unlocked private keys, passphrases and session keys in plaintext.** The SDK hands over objects; it is up to the host to serialize and encrypt them if it persists them (the CLI: §8.4). Entries are removed only if they are corrupted (`cryptoCache.ts:26-41`): deleting a node does not purge its keys, so the crypto cache only grows [V].

### 6.4 Entity cache invalidation [V]

- By events (`SDK/internal/nodes/events.ts:17-51`): `NodeUpdated` → `isStale = true`, `parentUid`/`isShared`/`trashTime` adjusted; `NodeDeleted` → recursive removal of the node and its known descendants (`cache.ts:121-148`); `TreeRefresh` → all nodes of the volume marked stale (`:73-81`); `TreeRemove` → removal of the volume (`:88-92`). `NodeCreated`: nothing (child lists are always re-read).
- By local mutations: `notifyNodeChanged` (stale) after rename/move/trash/restore/revision upload; `notifyNodeDeleted` after deletion (`nodesAccess.ts:226-247`).
- Unreadable entry → deleted, then reloaded (`cache.ts:100-119`).
- A stale node stays readable in the cache but triggers a reload on the next request (`nodesAccess.ts:95-102`).
- Without event processing, the entity cache never goes stale on its own: "the client must call this method to receive events on updates and to keep the SDK cache in sync" (`SDK/protonDriveClient.ts:378-379`) [D].

---

## 7. Events (interface and general mechanics)

### 7.1 Types (`SDK/interface/events.ts:23-80`) [V]

```ts
type DriveEvent = NodeEvent | FastForwardEvent | TreeRefreshEvent | TreeRemovalEvent | SharedWithMeUpdated;
type NodeEvent =
  | { type: NodeCreated | NodeUpdated; nodeUid; parentNodeUid?; isTrashed: boolean; isShared: boolean; treeEventScopeId; eventId }
  | { type: NodeDeleted; nodeUid; parentNodeUid?; treeEventScopeId; eventId };
type FastForwardEvent    = { type: FastForward; treeEventScopeId; eventId };
type TreeRefreshEvent    = { type: TreeRefresh; treeEventScopeId; eventId };
type TreeRemovalEvent    = { type: TreeRemove;  treeEventScopeId; eventId: 'none' };
type SharedWithMeUpdated = { type: SharedWithMeUpdated; eventId; treeEventScopeId: 'core' };
enum DriveEventType { NodeCreated='node_created', NodeUpdated='node_updated', NodeDeleted='node_deleted',
  SharedWithMeUpdated='shared_with_me_updated', TreeRefresh='tree_refresh', TreeRemove='tree_remove', FastForward='fast_forward' }
```

Node events carry **only identifiers and flags**, never the metadata: the client must re-read the node. Mapping to the API: `EventType` 0 → deleted, 1 → created, 2 and 3 → updated (`SDK/internal/events/apiService.ts:20-25`).

`SDKEvent` (client state, unrelated to remote data): `transfersPaused`, `transfersResumed`, `requestsThrottled`, `requestsUnthrottled` (`SDK/interface/events.ts:1-6`), via `onMessage`.

### 7.2 Recommended model: `iterateEvents` + `getEventScheduler`

- `iterateEvents(treeEventScopeId, lastEventId?, signal?)` (`SDK/internal/events/index.ts:132-156`) [V]:
  - without `lastEventId`: reads `GET drive/volumes/{volumeId}/events/latest` and yields **a single** `FastForward` carrying the current identifier;
  - with `lastEventId`: reads `GET drive/v2/volumes/{volumeId}/events/{eventId}`, paginates while `More`, updates the internal cache **before** yielding each event;
  - server `Refresh` → `TreeRefresh`, then stop; no event but the identifier advanced → `FastForward` (`SDK/internal/events/volumeEventManager.ts:36-73`);
  - volume became inaccessible → `TreeRemove` (`eventId: 'none'`) **then** the error is rethrown (`:74-85`).
  - **Persisting the last identifier is entirely the caller's responsibility**; no built-in backoff.
- `getEventScheduler(callback)` → `EventScheduler` (`SDK/internal/events/eventScheduler.ts`) [V]: `addScope(id)` (immediate polling), `setForeground(id)`, `setBackground(id)`, `removeScope(id)`. Cadence: **30 s** for the own volume and for a foreground third-party volume, **10 min** for background third-party volumes, + random jitter ≤ 1 s (`:1-3, 106-118`); the timer is re-armed **only after** the callback finishes (`:90-104`). Only one third-party volume in the foreground at a time. Reading note: the re-arming happens in `void promise.finally(...)`; a callback that rejects therefore produces an unhandled rejected promise (`:91-103`) → the callback must never reject [S].
- "Only one instance of the SDK should subscribe to updates." (`SDK/protonDriveClient.ts:407`) [D].

### 7.3 Deprecated model: `subscribeToTreeEvents` / `subscribeToDriveEvents`

(`SDK/protonDriveClient.ts:428-445`, `SDK/internal/events/index.ts:57-98, 163-211`, `SDK/internal/events/eventManager.ts`) [V] — still used by the CLI.

- One `EventManager` per scope: own volume **30 s**, other volume **60 s**, "core" events **30 s** (`index.ts:26-28`).
- Startup: identifier read via `latestEventIdProvider.getLatestEventId(scope)`; absent → read the current identifier and first poll one interval later; present → immediate catch-up (`eventManager.ts:40-48`).
- The internal cache listeners run before the client's callback (`index.ts:206-208`); the identifier advances only after all listeners succeed (`eventManager.ts:92-101`).
- Read failure: interval × Fibonacci sequence `[1, 1, 2, 3, 5, 8, 13]`, no jitter (`:4, 126-133`).
- `EventSubscription = { dispose(): void; getLatestEventId(): string | null }` (`SDK/internal/events/interface.ts:16-26`).
- "Core" events (`core/v4/events/latest`, `core/v5/events/{id}`): only `SharedWithMeUpdated` is drawn from them (`SDK/internal/events/apiService.ts:38-71`). Replacement: `experimental.processCoreEvent(rawEvent)` if the host has its own loop (`SDK/protonDriveClient.ts:132-140`).

---

## 8. Wiring by the official CLI

### 8.1 Assembly (`CLI/init.ts:19-100`) [V]

Order: directories → telemetry → OpenPGP module → `initCredentials` → `initApi` → `clientUid` → caches → event provider → `new ProtonDriveClient(sdkDependencies)` (and `ProtonDrivePhotosClient`, `initDiagnostic` with the same dependencies) → `Manager.create(…)` for the events.

```ts
const sdkDependencies = {
    config: { baseUrl: config.baseUrl, clientUid },
    httpClient, entitiesCache: caches.entitiesCache, cryptoCache: caches.cryptoCache,
    telemetry, openPGPCryptoModule, account: addresses, srpModule: srp,
    latestEventIdProvider: eventsProvider, featureFlagProvider: …, searchServiceProvider: …,
};
```
(`:54-71`)

Entry point `CLI/proton-drive.ts:12-29`: `clientUidPrefix: 'sdk-js-cli'`, `enablePersistedEvents: true`, `enableMetrics: !!SENTRY_DSN`, `flags: { DriveSmallFileUpload: true }`. Configuration `CLI/config.ts:63-88`: `baseUrl = process.env.PROTON_DRIVE_BASE_URL || 'drive-api.proton.me'`, `authClientId = appVersion.startsWith('cli-drive') ? 'cli-drive' : 'external-drive'`, default log level `DEBUG`.

`clientUid` (`CLI/clientUid.ts:18-41`): `sdk-js-cli-<UUID v4>`, generated on first launch and kept as plain JSON in `clientUid.json` (data directory).

### 8.2 HTTP client and session

- Adapter (`CLI/api/httpClient.ts:5-30`): `fetchJson`/`fetchBlob` delegate to `apiClient.authenticatedRequest(url, { method, json | body, headers, timeout: timeoutMs, signal, throwHttpErrors: false })`. `onProgress` is ignored.
- `ApiClient` (`ky` library, `ACC/apiClient.ts`) [V]:
  - default headers: `x-pm-appversion: <appVersion>` plus those passed by the CLI, namely `x-pm-drive-sdk-version: <sdkVersion>` (`:34-43`, `CLI/api/index.ts:24-36`);
  - authenticated client: `x-pm-uid` and `Authorization: Bearer <accessToken>`, rebuilt on every session change (`:63-72`);
  - **refresh** on HTTP 401 (`:82-109`): `POST {base}/auth/v4/refresh` with `{ ResponseType: 'token', GrantType: 'refresh_token', RefreshToken }` (`:128-166`), only one refresh at a time, skipped if another one has already done it (`:111-126`), then the original request is replayed; failure with a 4xx (except 429) → `credentials.signOut()` (`:144-150`); excluded URLs: `/auth/v4/refresh`, `/auth/v4/sessions`, `/core/v4/auth` (`:183-200`).
- Two after-response hooks (`CLI/api/index.ts:32-35`):
  - server time: `x-pm-date` or `date` → `updateServerTime()` of the crypto module, because otherwise keys and signatures are dated by the local clock (`CLI/api/serverTimeHook.ts:5-23`);
  - server requirements: response headers `x-pm-drive-requirements` (e.g. "drive=1 photos=2", a feature mask) and `x-pm-drive-platform-requirements` (e.g. "required=2.0.0 suggested=9.9.9", compared with the SDK version) → a single message on stderr (`CLI/api/apiRequirements.ts:32-100`, `CLI/api/driveRequirementHook.ts:9-39`). This handling is in the CLI, not in the SDK.
- **Exact `x-pm-appversion`**: `${CLI_APP_VERSION_NAME || 'external-drive-sdkclijs'}@${version}` where `version` = the `CLI_VERSION` variable, or `<semver of the latest cli/v* tag>+<short hash>` (`refs/sdk/cli/scripts/build-cli.mjs:75-78, 99-133`). Build from source: `external-drive-sdkclijs@<x.y.z>+<hash>` (no channel). "Official release builds use `cli-drive`. Unmodified CLI repackaged for a distribution may use `cli-drive-<distro>`. Do not use this identifier for any other purpose." (`refs/sdk/cli/README.md:37-39`) [D]. `SDK_VERSION` = `js@<semver of the js/v* tag>+<hash>` (`build-cli.mjs:77-78`).
- The SDK itself sets `x-pm-drive-sdk-version: js@${VERSION}` on its requests; which of the two values wins depends on how `ky` merges headers [S].

### 8.3 Authentication and account (module `proton-drive-sdk-account`)

Module described as "temporary solution until the Account SDK is available", not intended to be published (`refs/sdk/incubating/account/README.md:3-5`) [D].

- **Login by web session fork** (`ACC/auth.ts:113-176`, `ACC/authWeb.ts`) [V]: `GET /auth/v4/sessions/forks` → `{ Selector, UserCode }`; URL `https://account.proton.me/desktop/login?app=drive&pv=3#payload=<0:UserCode:base64 key:authClientId>` with a random 32-byte AES key (`authWeb.ts:17-36`); polling of `GET /auth/v4/sessions/forks/{Selector}` every 5 s (HTTP 422 until it is ready), 10 min max (`authWeb.ts:8-10`); response `{ UID, AccessToken, RefreshToken, Payload }`, `Payload` decrypted with AES-256-GCM (AAD `fork`) to obtain `keyPassword` (`:38-65`). The CLI uses only this path (`CLI/commands/auth/commandAuthLogin.ts:11-34`): the password, 2FA and second password are entered in the browser.
- The SRP path `authViaPassword` exists (`ACC/auth.ts:38-100`) but is not called anywhere in the CLI and contains no 2FA or second-password step [V].
- `Addresses` implements `ProtonDriveAccount` (`ACC/addresses.ts`): `GET /core/v4/users`, unlocking of the user keys with `keyPassword` (`:194-219`), `GET /core/v4/addresses?Page=0&PageSize=50` (`ACC/accountApi.ts:212-231`), address key unlocked by its decrypted and verified token (`addresses.ts:297-310`), third-party public keys via `GET /core/v4/keys/all?Email=…&InternalOnly=1` (`accountApi.ts:248-267`). `primaryKeyIndex` is always 0 (`addresses.ts:98`).
- Credential storage (`CLI/credentials/`) [V]: a JSON `{ cachePassword, userKeyPassword, session: { uid, accessToken, refreshToken }, telemetryEnabled }` (`interface.ts:5-13`) in the system keyring via `Bun.secrets`, service `ch.proton.drive/drive-sdk-cli`, name `auth-session` (`secretCredentialsStore.ts:10-38`, `constants.ts:1-2`); alternatives `pass` and `unsafe_file` (`CLI/config.ts:9-13`).

### 8.4 Caches

- Two SQLite databases (`bun:sqlite`) in the cache directory: `cache-entities.sqlite`, `cache-crypto.sqlite` (`CLI/cache/index.ts:11-12, 41-58`). Schema: `entities(key TEXT PRIMARY KEY, value TEXT)`, `entities_labels(label TEXT, key TEXT, UNIQUE(label, key))`; `journal_mode = WAL`, `synchronous = NORMAL`, `busy_timeout = 5000` (`CLI/cache/sqliteCache.ts:5-17`).
- **Value encryption** (`CLI/cache/encryptedCache.ts`, `CLI/cache/crypto.ts:1-37`): HKDF-SHA256(ikm, random 16-byte salt, info = `"Drive.EncryptedCacheRepository"` ‖ entry key) → 32 bytes of AES key + 12 bytes of IV; AES-256-GCM, 16-byte tag; stored as base64(`salt ‖ ciphertext ‖ tag`). "matching `Proton.Sdk.Caching.EncryptedCacheRepository` in the C# SDK". The `ikm` is `cachePassword` (32 random bytes, base64), kept in the keyring with the session (`CLI/credentials/credentials.ts:41-47`).
- **Entry keys and labels remain in clear text** (`node-<uid>`, `nodeParentUid:<uid>`, `volume:<id>`…): the tree structure in UIDs is readable, the names are not.
- Failure to decrypt an entry → **the whole database concerned is emptied** (`encryptedCache.ts:26-35`, `sqliteCache.ts:19-22`).
- Crypto cache: `DriveCryptoCacheAdapter` serializes to versioned JSON (`v: 2`): passphrase, armored private key **exported without a passphrase**, session keys in base64, `contentKeyPacket`, `hashKey` (`CLI/cache/driveCryptoCacheAdapter.ts:4-29, 88-130`), all encrypted by the layer above.
- `PROTON_DRIVE_UNSAFE_CACHE` disables encryption, "Only for testing" (`CLI/config.ts:59-60, 86`).

### 8.5 Events

- **Deprecated** API `subscribeToTreeEvents` / `subscribeToDriveEvents` (`CLI/events/manager.ts:14, 84-109`).
- Cursors in `events.json` (data directory): `{ version: 1, drive: { <scope>: { lastEventId } }, photos: {…} }`, rewritten in full on every event (`CLI/events/storage.ts:6-20, 68-72`, `CLI/events/providerPersisted.ts:50-56`).
- Lock `events.lock` containing the PID: a single process handles the events; the others run without (`CLI/events/lock.ts:18-59`, `providerPersisted.ts:19-30`).
- At the start of **every command**, if the user is logged in: subscription to "core", then to all the scopes already known (`manager.ts:46-63`), hence an immediate catch-up that brings the SQLite cache back to a consistent state. Each path resolution subscribes the scope of the resolved node (`CLI/cli/paths.ts:197-207`).
- On `TreeRemove`: unsubscription and removal of the scope (`manager.ts:118-130`).
- Since the CLI is a short-lived process (outside interactive mode), it does not "follow" the drive continuously.

### 8.6 Telemetry, Sentry, logs

- File log `proton-drive.log` (rotation at 5 MiB, 5 files), `DEBUG` level by default: it contains every URL called, hence volume and link identifiers (`CLI/telemetry/fileHandler.ts:13-15`, `SDK/internal/apiService/apiService.ts:293-297`).
- **Sentry** (`CLI/telemetry/sentry.ts`) [V]: active only if `SENTRY_DSN` is defined at compile time (official builds, `CLI/proton-drive.ts:22-24`); `sendDefaultPii: false`, `includeServerName: false`, Console integration removed, paths and URLs redacted (`:19-31, 103-114`). Initialized at launch, then **disabled** if telemetry is not enabled for the user (`CLI/init.ts:36-46`). Sends: fatal exceptions, logs and metric names as breadcrumbs (`CLI/telemetry/sentryHandler.ts`), and detailed messages for `unknown`/`integrity_error` upload/download errors and for decryption errors (node UID, field, age, origin) (`CLI/telemetry/metricHandler.ts:162-173, 214-224, 237-249`).
- **Metrics** (`CLI/telemetry/metricHandler.ts`, `metrics/lib/requestService.ts`): only if it is an official build **and** the account preference `UserSettings.Telemetry === 1` (`ACC/telemetryPreference.ts:4-12`, `CLI/init.ts:41-46`). `POST {base}/api/data/v1/metrics` `{ Metrics: [...] }`, in batches of 100 every 6 s, given up after 3 failures (`metrics/constants.ts:1-3`). Counters/histograms: success rate and errors for upload/download, sizes in error, "erroring users", decryption/verification/block errors, success after retry, event subscriptions, verifier attempts (`CLI/telemetry/metrics/types/*.schema.d.ts`).
- Build from source without `SENTRY_DSN`: neither Sentry nor metrics [V].
- `version` queries `https://proton.me/download/drive/cli/version.json` (`CLI/cli/version.ts:3, 46-57`).

### 8.7 Upload / download of folders (`CLI/commands/fileSystem/`)

- **Parallelism**: `MAX_CONCURRENT_ITEMS = 5` files; folders are processed one at a time, breadth-first
  (`transferQueue.ts:12, 55-98`). The SDK queues (§5.3) come on top of this.
- **Resume**: none. Download: writes **directly to the destination file** (no temporary file), which
  is deleted on failure (`downloadOperations.ts:141-186`). Upload: a failure deletes the draft (SDK).
  A failed item is counted, and the command ends with an error (`commandFileSystemUpload.ts:193-196`).
- **Name conflicts on upload** (`commandFileSystemUpload.ts:74-85, 199-307`): no prior listing; it
  tries, and on `NodeWithSameNameExistsValidationError` it applies `create-new-revision` (files),
  `merge` (folders), `rename` (via `getAvailableName`), `replace` (moves the remote item to the trash
  then retries) or `skip`; the strategy is set by an option, otherwise an interactive question,
  otherwise an error in `--json` mode (`transferConflictResolver.ts:6-79`).
- **Conflicts on download**: `rename` (local suffix ` (n)`), `remove` (deletes the local item),
  `merge`, `skip` (`commandFileSystemDownload.ts:14-20`, `downloadOperations.ts:45-139`).
- **Digests**: before upload, SHA-1 of the local file by a full read (`digest.ts:4-10`,
  `commandFileSystemUpload.ts:328-336`), passed as `expectedSha1` along with `expectedSize` and
  `modificationTime`; the file is therefore read twice. If the conflicting node has the same
  `claimedDigests.sha1`, the upload is **skipped** (`:280-284`). After download, the SHA-1 of the
  written file is compared with `claimedDigests.sha1`; `IntegrityError` only if different **and**
  `sha1Verified` (`downloadOperations.ts:188-220`) — but `sha1Verified` is false for nodes coming
  from a listing (§4.3), so in practice a difference is only counted as a metric [V, reading].
- **Local names**: sanitized (`[\x00-\x1f\x7f<>:"|?*\\/]` → `_`, `.`/`..`, Windows reserved names) and
  confined to the target directory (`downloadPathValidation.ts:5-106`); symbolic links and special
  files are refused on upload, no mount-point traversal (`transferQueue.ts:156-177`).
- **Thumbnails**: WebP 512 px (≤ 64 KiB − 512) and 1920 px (≤ 1 MiB − 512) via Bun's image API,
  can be disabled (`generateThumbnails.ts:3-56`).
- Proton Docs/Sheets: ignored on download (`downloadOperations.ts:40-43, 89-91`).
- The CLI never creates, renames or deletes a device; it only lists them (text search;
  `commandFileSystemList.ts:105-107`).
- `takeout run`: full read-only export by breadth-first traversal with `iterateFolderChildren`, names
  deduplicated case-insensitively (`CLI/commands/takeout/exportFolderTree.ts:107-138`,
  `nameRegistry.ts:14-78`).

### 8.8 Locations on Linux

`CLI/config.ts:127-134`, `refs/sdk/cli/README.md:96-112`: cache `$XDG_CACHE_HOME/proton-drive-cli`
(default `~/.cache/…`); data (`clientUid.json`, `config.json`, `events.json`, `events.lock`)
`$XDG_DATA_HOME/proton-drive-cli`; logs `$XDG_STATE_HOME/proton-drive-cli`;
`PROTON_DRIVE_CACHE_DIR` groups everything together.

### 8.9 Packaging

`bun build --compile --bytecode --target=<target> --format=esm --minify --sourcemap=inline` with
`--define APP_VERSION`, `SDK_VERSION`, `SENTRY_DSN` (`refs/sdk/cli/scripts/build-cli.mjs:61-83`): a
standalone executable embedding Bun (`refs/sdk/cli/README.md:31`).

---

## 9. Memory and large files

### 9.1 Upload (`SDK/internal/upload/`) [V]

- **Block**: `FILE_CHUNK_SIZE = 4 * 1024 * 1024` (`streamUploader.ts:24`).
- **Reading**: `ChunkStreamReader` fills a single 4 MiB buffer reused from one block to the next
  (`chunkStreamReader.ts:1-22`); the source is read only on demand.
- **Backpressure**: encryption stops when 15 encrypted blocks are waiting (`MAX_BUFFERED_BLOCKS`,
  `streamUploader.ts:63, 599-613`); at most 5 blocks are being uploaded at a time
  (`MAX_UPLOADING_BLOCKS`, `:69, 615-618`). The waits are polling every 50 ms
  (`SDK/internal/wait.ts:3-18`).
- **Per-file bound** (computed, not measured): 1 read buffer + up to 15 + 5 encrypted blocks ≈ 21 ×
  4 MiB ≈ 84 MiB, not counting copies made by `Blob`/`FormData` and by the HTTP client.
- **Global queue** (`queue.ts:11-70`): admission while `files < 5` **and** `sum of expectedSize < 40
  MiB`. A file with an expected size ≥ 40 MiB therefore occupies the queue alone and **blocks every
  other upload** until it finishes. Unknown size (`null`): weighted as 20 MiB.
- **Small files** (`index.ts:13, 40-47`, `fileUploader.ts:98-125`, `smallFileUploader.ts`): if the
  `DriveSmallFileUpload` flag is active and `(size + thumbnails) × 1.1 < 128 KiB`, the content is read
  entirely into memory and sent in **a single multipart request** `POST
  drive/v2/volumes/{v}/files/small` (`Metadata`, `ContentBlock`, `ThumbnailBlockType_<n>`), or
  `…/files/{l}/revisions/small` (`apiService.ts:342-485`). Empty file: no `ContentBlock`.
- **CPU**: each block is encrypted, signed, **decrypted again**, hashed with SHA-256 (encrypted), and
  the plaintext is hashed with SHA-1 in pure JavaScript.
- **Pause/resume within a process**: `controller.pause()/resume()`, effective between two blocks
  (`controller.ts:12-29`).

### 9.2 Download (`SDK/internal/download/`) [V]

- Up to **10 blocks** per file being downloaded or waiting to be written (`fileDownloader.ts:22,
  360-386`); each block is entirely in memory (received pieces, then merged array, then plaintext:
  `SDK/internal/upload/streamReader.ts:6-38`, `download/apiService.ts:92-105`).
- Writing is **in order**; `await writer.write(chunk)` passes the sink's backpressure on to the loop:
  no new block is requested until the write has returned control, but blocks already started continue
  (`fileDownloader.ts:220-223, 388-402`).
- Per-file bound (computed): ~40 MiB of plaintext + transient copies of the encrypted data. At most 5
  simultaneous files.
- The size of the blocks read is the one chosen by the originating client ("old clients didn't use
  the same size (4 MiB vs 4 MB, for example)", `fileDownloader.ts:73-75`).

### 9.3 Metadata

Listing: UIDs paginated by the server, entities in batches of 30, decryption in parallel by 30; the
memory cost depends mainly on the cache provided by the host. Each listing of a folder costs at least
one `children` request, plus one `links` request per batch of 30 children missing from the cache or
stale (§3.2).

---

## 10. Requirements for third-party clients

### 10.1 Status and timeline (`refs/sdk/README.md`) [D]

- Intended audience: Proton clients first; **non-commercial personal projects allowed**; commercial or
  production third-party applications: "The SDK is not yet ready for third-party production use"
  (`:11-15`).
- "the architecture and public interface may still change" (`:21`).
- Change of cryptographic model targeted for "end of 2026/early 2027", an estimate that may slip; once
  in service, any client limited to the old crypto, **including earlier SDK versions**, "will **not**
  interoperate until upgraded"; follow the repository, the changelogs and the README (`:23-28`).
- "Once these changes are complete and the integration is stable, the SDK will be officially released
  for third-party use." (`:30`).
- Proton "strongly recommends integrating through this SDK rather than calling the Drive API
  directly"; without the SDK, the same rules must be followed; "non-compliant clients may be
  rate-limited or blocked" (`:32`).

### 10.2 Operational requirements (`:38-62`) [D]

| Requirement | Content |
|---|---|
| Use the SDK | Strongly encouraged. With direct calls, the application "**must** implement the same correctness and safety guarantees as the SDK"; not using "appropriate caching, event-based sync, parallelism limits, and exponential backoff" exposes it to rate limiting (`:44`). |
| Official endpoints | All requests to the official domain; no proxy or domain rewriting (`:45`). |
| Identify yourself | Honest `x-pm-appversion` header; do not impersonate a Proton client ("forbidden and may stop working at any time"); a specific version may be blocked (`:46`). |
| Event-based sync | "Do not poll the API or perform frequent recursive traversals of the file tree" (`:47`). |
| Rate limits | "per session and user"; same policy as the Proton clients (`:40`). No numeric threshold in the repository. |

Format: `external-drive-{name}@{semver}-{channel}+{suffix}` (`:51`) — `{name}` in lowercase and
underscores; `{semver}` = `major.minor.patch`; `{channel}` optional ∈ `stable`, `beta`, `alpha`;
`+{suffix}` optional (e.g. short hash) (`:53-56`). Examples: `external-drive-myapp@1.2.3-stable`,
`external-drive-my_app@2.0.0-beta`, `external-drive-photo_backup@1.0.0-alpha+abc123f` (`:60-62`). The
CLI specifies that the name contains no internal hyphen ("sdkclijs not sdk-cli-js",
`CLI/proton-drive.ts:7`).

### 10.3 Product and legal requirements (`:64-73`) [D]

- No Proton logos, trademarks or design elements; the application must present itself as unofficial.
- When asking for credentials, display that it is a third-party application; suggested text: "This is
  a third-party application not officially supported by Proton."
- Non-compliance may lead to throttling or blocking; recourse is through support.
- The MIT license covers only the code; access to the service remains subject to the terms of use
  (`:100`).

### 10.4 What the code adds [V]

- `x-pm-drive-sdk-version` header on every SDK request (§5.1).
- The server labels the origin: `ThirdParty` ("created by a 3rd party client (determined on a best-effort basis)") and `Sdk` ("created via the Drive SDK") on links and revisions (`SDK/internal/apiService/driveTypes.ts:4610-4613, 4647-4650`), carried into telemetry as `'1p' | '3p-sdk' | '3p'` (`SDK/internal/telemetry.ts:27-35`).
- The server may require or suggest a minimum version and signal required features through response headers (§8.2).
- Clock: the crypto module must be synchronized to the server time (§8.2).
- Only one SDK instance must subscribe to updates (§7.2, doc); the CLI guarantees this with a process lock (§8.5).
- A stable, persistent `clientUid` to clean up its own drafts (§2.7).
- Errors: "No retries should be done as that is already handled by the SDK" (`SDK/errors.ts:10`); after `RateLimitedError`, "Client should slow down calling SDK" (`:123`).

---

## 11. Facts gathered for the (a) / (b) decision

No conclusion is drawn; this recalls the facts that weigh on the decision, each established above.

**If we embed the TypeScript SDK (b)**

- A JavaScript engine offering modern web APIs is required (§1.3); the only reference host outside a browser is Bun 1.4.2. The repository provides no C interface for the TS SDK.
- We have to write what the CLI writes around it: an authenticated HTTP client with refresh, an account module (login, keys), two encrypted persistent caches, persistence of event cursors, `clientUid`, telemetry (§8). Proton's account module is "temporary" and unpublished (§8.3).
- Runtime dependency on `@protontech/crypto`, declared GPL-3.0 on npm (§1.2).
- The SDK will follow the new cryptographic model (§10.1); the public interface is still moving (§1.4).
- The SDK imposes its own bounds and behaviors: 4 MiB blocks, no resume, an upload queue blocked by one large file, an instruction not to automatically restart transfers (§3.9, §3.10, §9).
- A "Sync" module is announced (§1.5).
- Out of scope, observed without study: the C# SDK (`cs/v0.33.1` of 2026-11-18, `refs/sdk/client/cs/CHANGELOG.md:3`) compiles to a native library (`PublishAot`, `refs/sdk/client/cs/src/Proton.Drive.Sdk.CExports/Proton.Drive.Sdk.CExports.csproj:4-6`) exposing three C functions that exchange serialized messages (`refs/sdk/client/cs/headers/proton_drive_sdk.h:14-28`); the Kotlin and Swift bindings are built on it (`refs/sdk/incubating/README.md:28`); a `CryptoBackend=rust` is mentioned there (`refs/sdk/config/cs/Build.props:29-45`).

**If we port the protocol to Rust (a)**

- Size of the useful core: ≈ 13,600 lines of TS excluding tests (§1.1), plus the account module and the OpenPGP layer (24 operations, §2.5), **including AEAD** for file content (§1.5).
- Material available: generated API types (`driveTypes.ts`, `coreTypes.ts`), 88 test files. Only one deterministic vector found: the HMAC-SHA256 hex name hash of "new folder" = `758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a` for the given key (`SDK/integration-tests/nodesCrypto.test.ts:37-40, 128`); the other crypto tests are round trips on generated keys.
- Direct use of the API is tolerated provided it offers the same guarantees as the SDK (§10.2). A port has no official SDK version to declare in `x-pm-drive-sdk-version`; the effect of its absence on the server side is unknown [S].
- The new cryptographic model will have to be ported in turn, at a date that is not fixed (§10.1).
- Protocol details to reproduce exactly, all readable in the SDK: block verification token, manifest, XAttr schema, name hash, `OriginalHash` guard, draft handling via `ClientUID`, rounding of `IntendedUploadSize` (§3.9, §3.5).

---

## 12. Uncertainties

1. **Version actually studied.** `package.json` says `0.0.1`, the CHANGELOG stops at 0.23.0, npm serves 0.24.0 published on the day of the commit. I could not establish whether the code I read corresponds to 0.24.0 (shallow clone without tags; `git log` unavailable). The commit date comes from the instruction.
2. **Value of `x-pm-drive-sdk-version` sent by the official builds.** It depends on a version rewrite not visible in the repository and on the header merging of `ky`, whose code is not in the clone. Everything I say about `ky` (header merging, the `TimeoutError` name, possible default retries on network errors for GET/PUT/DELETE) comes from memory, not from reading.
3. **Files absent from the clone**: `.browserslistrc`, SWC configuration, OpenAPI JSON, continuous integration configuration, `incubating/search`. The module format of the published `dist` and the exact target browsers are not verified.
4. **Node/Deno compatibility**: neither tested nor claimed by the repository; I did not check which Node version natively provides all the required APIs.
5. **License of `@protontech/crypto`**: "GPL-3.0" according to the `license` field of the npm registry only; I read neither its license file nor its code (absent from the clone). Likewise for the exact effect of `aeadProtect` and the key export format.
6. **Server behaviors invisible on the client side**: whether the children listing includes nodes in the trash; rate-limiting thresholds; format of `Retry-After`; whether the web login page accepts the `external-drive` identifier; criteria for the `ThirdParty`/`Sdk` flags; handling of a client without `x-pm-drive-sdk-version`; actual use of the `x-pm-drive-*-requirements` headers.
7. **Offline mode.** Nothing in the CLI or the account module produces an error named `OfflineError`; I infer that the offline CLI fails after the short retries, without demonstrating it. A host that wants the SDK's unlimited waiting must produce this name itself.
8. **Code readings flagged as possible anomalies, not tested**: file name not validated in `parseNode` (§4.2); `sha1Verified` not carried over from link metadata (§4.3); copy UID built with the source volume (§3.7); unhandled rejection in `EventScheduler` (§7.2); queue place not released if an uploader/downloader is never started (§3.9, §3.10). Each may be intended or compensated elsewhere.
9. **Orphaned revision draft.** For `getFileRevisionUploader`, I saw no handling of a draft left behind by an abrupt stop; the server's reaction to `POST …/revisions` in that case is unknown.
10. **Figures from memory** (§9): bounds computed from the constants, not measurements.
11. **New cryptographic model**: neither a protocol nor a firm date; the code contains only comments.
12. **Events**: I limited myself to the interface and the mechanics; order, grouping, pagination limits and fine semantics belong to the other note.
13. **Devices**: I do not know whether a sync client must register as a device or can work in "My files", and whether the server expects `LastSyncTime`/`SyncState`, which the TS SDK cannot write.
14. **Telemetry**: nothing indicates that it is required of third-party clients; I did not check what the official binaries actually send, only what the source code allows.
15. **C# SDK** and native bindings: overviews, not studied.
16. **"Sync" module**: announced "Coming soon" with no date; I did not look for an announcement outside the repository.
