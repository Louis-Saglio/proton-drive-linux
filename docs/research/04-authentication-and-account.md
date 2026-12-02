# 04 — Authentication, session and account keys

- **Subject**: signing in to a Proton account from a third-party Rust client (daemon + CLI), session management, key passphrase derivation, unlocking the user keys and address keys, storage in the keyring, obstacles (human verification, appversion).
- **Date**: 2026-11-27.
- **Method**: source code reading only. No network call, no access to an account, nothing executed from `refs/`. All paths are relative to `/home/alice/Work/proton-drive-linux/`.
- **Commits studied** (checked in `.git/shallow` of each clone):

| Repository | Commit | Date | License |
|---|---|---|---|
| `refs/sdk` | 39933bb1 | 2026-11-19 | MIT |
| `refs/go-proton-api` | 79fbe062 | 2026-11-02 | MIT |
| `refs/go-srp` | d3236887 | 2025-01-21 | MIT |
| `refs/WebClients` | 2fe725ce | 2026-11-27 | GPL-3 (read to understand, nothing copied) |
| `refs/proton-crypto-rs` | 3f28b875 | 2026-11-11 | MIT |

- **Additional sources present in `refs/`** and used occasionally: `refs/dotnet-crypto` (fc2c1088, MIT: SRP vectors), `refs/Proton-API-Bridge` (4ab06a05, MIT), `refs/rclone-protondrive.go` + `refs/rclone-Proton-API-Bridge` (9d772d08) + `refs/rclone-go-proton-api` (4e6ddcf7) (third-party), `refs/windows-drive` (123f65d8, **GPL-3**, official Windows client), `refs/proton-clients` (2ecb794d, **GPL-3**, official Rust mail client with its HTTP client `muon`). The GPL sources are described in prose; only field names, header names, paths and constants (facts) are quoted from them.
- **Legend**: **[V]** verified in the code (path:line) · **[S]** assumed or inferred · **[?]** not found in `refs/`.

---

## 0. Summary

1. There are **two sign-in flows** in the official code: (a) SRP with a password (`auth/v4/info` → `auth/v4` → `auth/v4/2fa` → salts → unlocking), used by the official Windows client, go-proton-api and rclone; (b) **sign-in through the browser** (session "fork" with a user code), the only flow used by the official CLI. [V]
2. The browser flow is **explicitly intended for third-party forks**: `authClientId` is `cli-drive` for the official CLI and `external-drive` "for 3p forks" (`refs/sdk/cli/src/config.ts:32,74`). It delegates the password, the TOTP, the FIDO2 keys, the SSO, the second password and the CAPTCHA to `account.proton.me`; the client only receives `UID`, `AccessToken`, `RefreshToken` and the **already derived key passphrase**, encrypted end to end. [V for the code, [S] for server acceptance]
3. The "key passphrase" is the same thing everywhere: the **last 31 characters** of `bcrypt($2y$, cost 10, 16-byte salt)` applied to the password (the sign-in password, or the second password in two-password mode). It is this, and never the password, that is stored. [V]
4. `GET core/v4/keys/salts` is a **"Locked route"** (`refs/sdk/incubating/account/js/src/api-core-types.ts:1413-1417`): usable right after a password authentication, not afterwards. The key passphrase must be derived during sign-in. [V + S]
5. **Refresh tokens are single-use and rotate**: only one process must refresh, and the new pair must be persisted immediately. [V]
6. The SDK's `account` module and the official CLI **handle neither human verification (9001) nor 2FA in the password flow**; go-proton-api, the Windows client and the Rust mail client show how to handle it legitimately (verification page + replaying the request with two headers). [V]

---

## 1. General conventions

### 1.1 Base URL

- API: `https://drive-api.proton.me` for a non-web Drive client. [V] `refs/sdk/cli/src/config.ts:69` (`PROTON_DRIVE_BASE_URL || 'drive-api.proton.me'`), `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/ProtonAccountDefaults.cs:5`, `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:8-15`, and the general rule `{product}-api.proton.me` for non-web platforms in `refs/proton-clients/project/mail/rust/forks/muon/src/env/prod.rs:47-51`.
- Account pages (browser flow): `https://account.proton.me`, derived from the API URL by replacing `drive-api.` with `account.`. [V] `refs/sdk/cli/src/config.ts:95-100`, `refs/sdk/incubating/account/js/src/authWeb.ts:3`.
- go-proton-api defaults to `https://mail.proton.me/api` (`refs/go-proton-api/manager_builder.go:13`): **do not reuse it**, the SDK README requires "All HTTP requests must go to the official Proton Drive domain" (`refs/sdk/README.md:45`).
- The service prefixes under this base: `auth/`, `core/`, `drive/`, `data/`, `payments/`, `feature/` (`refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:8-15`).

### 1.2 Two families of authentication endpoints

Both exist in the generated OpenAPI files (`refs/sdk/incubating/account/js/src/api-auth-types.ts` for `/auth/{_version}/…`, `api-core-types.ts` for `/core/{_version}/auth/…`). [V]

| Operation | `auth/v4` family | `core/v4/auth` family |
|---|---|---|
| SRP info | `POST auth/v4/info` | `POST core/v4/auth/info` |
| Authentication | `POST auth/v4` | `POST core/v4/auth` |
| 2FA | `POST auth/v4/2fa` | `POST core/v4/auth/2fa` |
| Scopes | `GET auth/v4/scopes` | `GET core/v4/auth/scopes` |
| Refresh | `POST auth/v4/refresh` | `POST core/v4/auth/refresh` |
| Sign-out | `DELETE auth/v4` | `DELETE core/v4/auth` |
| Unauthenticated session | `POST auth/v4/sessions` | — |
| Fork | `GET/POST auth/v4/sessions/forks`, `GET/DELETE auth/v4/sessions/forks/{selector}` | — |

Who uses what [V]:
- `auth/v4/*`: go-proton-api (`refs/go-proton-api/manager_auth.go:80,102,129`, `auth.go:11,17`), C# module (`refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Authentication/AuthenticationApiClient.cs:20,42,50,61,80,92`), Windows client (`refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Authentication/IAuthenticationApiClient.cs:9-39`), muon.
- `core/v4/auth*` for info/auth, but `auth/v4/refresh` and `auth/v4/sessions/forks`: JS module (`refs/sdk/incubating/account/js/src/accountApi.ts:146,165`, `apiClient.ts:135`, `accountApi.ts:101,111`) and web client (`refs/WebClients/packages/shared/lib/api/auth.ts:23,33,164`).

**Recommendation**: the `auth/v4` family everywhere (the most used by the official native clients).

### 1.3 Response envelope

- Success: JSON with `Code: 1000` (`1001` = multiple response). [V] `refs/go-proton-api/response.go:21-33`.
- Error: `{ "Code": <int>, "Error": "<message>", "Details": { … } }`. [V] `refs/go-proton-api/response.go:38-51`, `api-auth-types.ts:541-548`.
- Significant HTTP statuses: `401` (expired access token or dead session), `403` (missing scope, `Details.MissingScopes`), `422` (business errors: wrong password, 9001, fork not ready yet), `429`/`503` (+ `Retry-After`), `400` (appversion, invalid refresh). [V] `refs/WebClients/packages/shared/lib/api/helpers/withApiHandlers.ts:84-145`.
- Binary in standard base64 with padding; opaque identifiers (strings). [V] `refs/go-proton-api/manager_auth.go:53-54`.

---

## 2. Required headers

| Header | Value | When | Evidence |
|---|---|---|---|
| `x-pm-appversion` | see §11 | **all** requests | `refs/sdk/incubating/account/js/src/apiClient.ts:34-37`, `refs/go-proton-api/manager_builder.go:74-78`, `…/Proton.Drive.Sdk.Account/ProtonClientConfigurationExtensions.cs:127` |
| `x-pm-uid` | session `UID` | authenticated requests (and refresh) | `apiClient.ts:63-72`, `refs/go-proton-api/client.go:163-165`, `…/Authentication/AuthorizationHandler.cs:11,17` |
| `Authorization` | `Bearer <AccessToken>` | authenticated requests | `apiClient.ts:66-69`, `client.go:167-169`, `AuthorizationHandler.cs:51` |
| `Content-Type` | `application/json` | JSON body | `refs/sdk/client/js/src/internal/apiService/apiService.ts:181-183` |
| `Accept` | `application/vnd.protonmail.v1+json` (Drive JS SDK); `application/vnd.protonmail.api+json` (Windows client) | Drive SDK | `apiService.ts:176`; `ProtonDrive.config.json:16` |
| `User-Agent` | free; Windows: `ProtonDrive/{AppVersion} ({SystemInfo})` | optional on the C# side | `ProtonClientConfigurationExtensions.cs:130-133`, `ProtonDrive.config.json:5` |
| `Language` / `Accept-Language` / `x-pm-locale` | `en` | optional | `apiService.ts:177`, `refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Configuration/HttpRequestHeadersExtensions.cs:18-22` |
| `x-pm-drive-sdk-version` | `js@<v>` / `dotnet@<v>` | **only** if the official SDK is used | `refs/sdk/cli/src/api/index.ts:29-31`, `ProtonClientConfigurationExtensions.cs:128` |
| `x-pm-human-verification-token`, `x-pm-human-verification-token-type` | see §10 | replay after 9001 | `refs/go-proton-api/manager_auth.go:140-141` |
| `x-enforce-unauthsession` | `true` | on `POST auth/v4/sessions` (web, JS module) | `accountApi.ts:124-127`, `refs/WebClients/packages/shared/lib/unauthApi/unAuthenticatedApi.ts:110-114` |

Notes:
- The JS `account` module itself only adds `x-pm-appversion` (+ `x-pm-uid`/`Authorization`); `Accept` and `Language` come from the Drive SDK. [V] `apiClient.ts:34-43`.
- A client that does not embed the SDK must not send `x-pm-drive-sdk-version` (that would declare an SDK version it does not use). [S]
- **Response** headers to read: `Date` (or `x-pm-date`) for the server time used by the crypto (`refs/sdk/cli/src/api/serverTimeHook.ts:21-23`, `refs/go-proton-api/response.go:135-144`); `Retry-After` (`response.go:147-170`, `apiService.ts:361`); `x-pm-drive-requirements` and `x-pm-drive-platform-requirements` (`refs/sdk/cli/src/api/apiRequirements.ts:36-45`).
- Cookies: the server sets a `Session-Id` cookie (`refs/go-proton-api/server/router.go:188-206`, `refs/proton-clients/project/mail/rust/forks/muon/src/client/flow/mod.rs:343-360`). The JS CLI has no cookie jar and works in token mode; not required. [S]
- TLS pinning: practiced by the official clients (C# `Strict` by default, `ProtonClientConfiguration.cs:16-19`; `ProtonDrive.config.json:99-114`), not by the JS CLI. Not required for a third party. [S]

---

## 3. Password SRP flow

### 3.1 Implementable sequence

1. *(Done by the official Windows client, the web client and muon; omitted by go-proton-api, the C# module and the JS module.)* `POST /auth/v4/sessions` with no body → unauthenticated session `{UID, AccessToken, RefreshToken, Scopes: []}`; requests 2 and 4 then carry `x-pm-uid` + `Authorization` from this session. [V] `refs/windows-drive/…/Authentication/AuthenticationService.cs:120-133`, `IAuthenticationApiClient.cs:9-18`, `muon/src/client/middleware/auth.rs:60-70,304-342`, `api-auth-types.ts:1282-1336`.
2. `POST /auth/v4/info` with `{"Username": "<identifier>"}`.
3. Verify the PGP signature of the `Modulus` (§3.4), compute `ClientEphemeral`, `ClientProof` and the expected server proof (§3.3).
4. `POST /auth/v4` with `{"Username", "ClientEphemeral", "ClientProof", "SRPSession"}`.
5. Compare `ServerProof` to the expected value **in constant time**; on mismatch, abort (and do not keep the tokens).
6. If the session does not have the `full` scope (or if `2FA.Enabled != 0`): 2FA step (§4).
7. If `PasswordMode == 2`: ask for the second password (§5).
8. **Right away**: `GET /core/v4/keys/salts`, then `GET /core/v4/users` and `GET /core/v4/addresses`.
9. Derive the key passphrase (§5), unlock the primary user key to validate it, then the address keys (§6).
10. Persist `{UID, AccessToken, RefreshToken, key passphrase}` (§9); wipe the password(s) from memory.

Evidence for the sequence: `refs/go-proton-api/manager_auth.go:35-73`; `…/Proton.Drive.Sdk.Account/ProtonApiSession.cs:94-158`; `refs/Proton-API-Bridge/common/user.go:87-143`; `refs/windows-drive/…/AuthenticationService.cs:115-206`.

### 3.2 Requests and responses

**`POST /auth/v4/info`** — body `{"Username": string}` (`refs/go-proton-api/manager_auth_types.go:3-5`). The `core` family additionally accepts `Intent: "Proton" | "SSO" | "Auto"` (`api-core-types.ts:21791-21797`; the JS module sends `Intent: 'Proton'`, `accountApi.ts:166-169`).

200 response [V] `api-auth-types.ts:2064-2089`, `manager_auth_types.go:7-14`:

```json
{
  "Code": 1000,
  "Modulus": "-----BEGIN PGP SIGNED MESSAGE-----…-----END PGP SIGNATURE-----",
  "ServerEphemeral": "<base64, 256 bytes>",
  "Version": 4,
  "Salt": "<base64, 10 bytes>",
  "SRPSession": "<hex>"
}
```

- `Username` is returned by the `core` variant (`api-core-types.ts:21836-21837`).
- The `2FA` block is present only if one is **already** authenticated ("Only if already authenticated (not on login)", `api-auth-types.ts:2076-2088`).
- Another response shape: `{"SSOChallengeToken": "…"}` for an SSO account (`api-auth-types.ts:2058-2063`).
- Documented 422 errors: `8100` (the account is SSO but `Proton` was requested), `8101` (the reverse), `5003` (application must be updated); 400 `2001` (`api-auth-types.ts:2092-2148`).

**`POST /auth/v4`** — minimal body [V] `manager_auth_types.go:36-43`, `…/Api/Authentication/AuthenticationRequest.cs:5-18`, `refs/windows-drive/…/Contracts/AuthRequest.cs:5-14`:

```json
{
  "Username": "<identifier>",
  "ClientEphemeral": "<base64, 256 bytes>",
  "ClientProof": "<base64, 256 bytes>",
  "SRPSession": "<received value>"
}
```

Optional fields of the `AuthInput` schema (`api-auth-types.ts:682-787`): `TwoFactorCode` (the TOTP can be supplied as early as this request), `FIDO2`, `PersistentCookies`, `Payload` (anti-abuse fingerprints from the official clients), `SSOResponseToken`, `ClientSecret`. The JS module sends `PersistentCookies: 1` and `Payload: {}` (`auth.ts:63-70`); go-proton-api, the C# module and the Windows client do **not** send a `Payload`. **A third-party client must not fabricate fingerprints**: omit `Payload`. [S for the guideline]

200 response [V] `api-auth-types.ts:2222-2283`, `api-core-types.ts:13257-13345`, `manager_auth_types.go:45-56`, `…/AuthenticationResponse.cs:9-34`:

| Field | Type | Meaning |
|---|---|---|
| `UID` | string | session identifier (→ `x-pm-uid`) |
| `UserID` | string | user identifier |
| `AccessToken`, `RefreshToken` | string | "only if the session is not in cookie mode" |
| `TokenType` | `"Bearer"` | |
| `ExpiresIn` | int | **deprecated** (example 360000): do not rely on it |
| `Scopes` | string[] | session scopes; `Scope` (string) is deprecated |
| `ServerProof` | base64 | server proof to verify |
| `PasswordMode` | 1 \| 2 | 1 = one password, 2 = two (`manager_auth_types.go:82-87`, `…/Authentication/PasswordMode.cs:3-7`) |
| `2FA` | object | `Enabled`: 0 none, 1 TOTP, 2 FIDO2, 3 both; `FIDO2.AuthenticationOptions`, `FIDO2.RegisteredKeys` |
| `TwoFactor` | int | deprecated alias of `2FA.Enabled` (`core` variant) |
| `TemporaryPassword` | 0 \| 1 | 1 = the user must choose a new password |
| `EventID`, `LocalID` | | not needed here |

### 3.3 Exact SRP computation

Verified in `refs/go-srp/srp.go`, `refs/go-srp/hash.go` and `refs/proton-crypto-rs/proton-srp/src/{pmhash.rs,srp/core.rs,srp/client.rs}`. The variant is a modified SRP-6a; the header of `core.rs:1-40` gives the table.

Conventions [V]:
- All integers are encoded **little-endian on 256 bytes** (2048 bits): `srp.go:192-207`, `core.rs:120,203,253-258`.
- `expand_hash(m) = SHA512(m‖0x00) ‖ SHA512(m‖0x01) ‖ SHA512(m‖0x02) ‖ SHA512(m‖0x03)` (256 bytes): `hash.go:55-66`, `pmhash.rs:108-119`.
- `bcrypt`: prefix `$2y$`, **cost 10**, 16-byte salt; the output is the 60-character ASCII string `$2y$10$` + 22 salt characters + 31 hash characters: `hash.go:50-52`, `pmhash.rs:24-33,178-187`. The bcrypt base64 alphabet is `./A-Za-z0-9` without padding (`hash.go:38`).

Pseudo-code (written for this note):

```
N   = LE(base64_decode(texte_clair_du_Modulus))        # 256 bytes
g   = 2
B   = LE(base64_decode(ServerEphemeral))
sel = base64_decode(Salt)                              # 10 bytes
h   = bcrypt_2y_10(mot_de_passe_utf8, sel ‖ "proton")  # 60 ASCII bytes
x   = LE(expand_hash(h ‖ N_octets))
k   = LE(expand_hash(pad256(g) ‖ N_octets)) mod N
a   = cryptographic random, 1 < a < N−1
A   = g^a mod N
u   = LE(expand_hash(A_octets ‖ B_octets))             # u ≠ 0, otherwise redraw a
S   = (B − k·g^x)^((a + u·x) mod (N−1)) mod N
M1  = expand_hash(A_octets ‖ B_octets ‖ S_octets)      # ClientProof
M2  = expand_hash(A_octets ‖ M1 ‖ S_octets)            # expected ServerProof
send ClientEphemeral = base64(A_octets), ClientProof = base64(M1)
```

Line-by-line references:
- `x` (versions 3 and 4): `hash.go:110-118`, `pmhash.rs:189-207` (10-byte SRP salt, `core.rs:64`; suffix `proton`, `pmhash.rs:19`).
- `k`: `srp.go:238-248`, `core.rs:150-154`.
- `a`, `A`: `srp.go:298-326` (Go additionally requires `a > 2·2048`), `core.rs:284-300`.
- `u`: `srp.go:328-337`; Rust reduces it modulo `N−1` before the non-zero test (`core.rs:170-178`), which gives the same exponent.
- `S`: `srp.go:339-395`, `core.rs:182-194`.
- `M1`, `M2`: `srp.go:397-421`, `core.rs:260-282`.
- Constant-time comparison of the server proof: `client.rs:22-31,58-67`.

Mandatory checks before computing [V] `srp.go:250-296`, `core.rs:226-251,107-123`:
- `N` is 2048 bits, `N mod 8 == 3`, `N` is a **safe prime** (`(N−1)/2` prime) and `2^((N−1)/2) ≡ −1 (mod N)`;
- `B` in `]1, N−1[` (Go) / `B mod N ≠ 0` (Rust);
- `k` in `]1, N−1[` (Go) / non-zero (Rust).

Password: UTF-8 bytes as typed, **without normalization** in the MIT implementations (`refs/go-proton-api/manager_auth.go:41` passes `[]byte`; `refs/windows-drive/…/Srp/SrpClientFactory.cs:11-17` encodes in UTF-8). The behavior of the web client (`@protontech/crypto`, absent from `refs/`) could not be verified. [?]

Single-use SRP session: the fake server deletes `SRPSession` on the first `POST /auth/v4` (`refs/go-proton-api/server/backend/api_auth.go:45-51`) and the web client says so ("An SRP challenge can only be consumed once", `refs/WebClients/packages/shared/lib/authentication/interface.ts:91`). After a failure, start over from `auth/v4/info`.

### 3.4 Modulus verification

- `Modulus` is a **clear-signed PGP message** whose text is the base64 of the 256 bytes of `N`. [V] `refs/go-srp/srp.go:69-89`.
- Verification public key, hard-coded in the clients: `refs/go-srp/srp.go:67` (constant `modulusPubkey`, exposed by `GetModulusKey`, `srp.go:91-93`) and, identically, `refs/proton-crypto-rs/proton-srp/resources/server_public_key.asc:1-12` (included by `client.rs:313-316`):

```
-----BEGIN PGP PUBLIC KEY BLOCK-----

xjMEXAHLgxYJKwYBBAHaRw8BAQdAFurWXXwjTemqjD7CXjXVyKf0of7n9Ctm
L8v9enkzggHNEnByb3RvbkBzcnAubW9kdWx1c8J3BBAWCgApBQJcAcuDBgsJ
BwgDAgkQNQWFxOlRjyYEFQgKAgMWAgECGQECGwMCHgEAAPGRAP9sauJsW12U
MnTQUZpsbJb53d0Wv55mZIIiJL2XulpWPQD/V6NglBd96lZKBmInSXX/kXat
Sv+y0io+LR8i2+jV+AbOOARcAcuDEgorBgEEAZdVAQUBAQdAeJHUz1c9+KfE
kSIgcBRE3WuXC4oj5a2/U3oASExGDW4DAQgHwmEEGBYIABMFAlwBy4MJEDUF
hcTpUY8mAhsMAAD/XQD8DxNI6E78meodQI+wLsrKLeHn32iLvUqJbVDhfWSU
WO4BAMcm1u02t4VKw++ttECPt+HUgPUq5pqQWe5Q2cW4TMsE
=Y4Mw
-----END PGP PUBLIC KEY BLOCK-----
```

- Rules [V]: no data after the signed message (`srp.go:73-76`, error `ErrDataAfterModulus`); invalid signature → reject (`srp.go:83-86`); then base64 decoding of the text (Rust applies `trim()` first, `client.rs:319`) and a length of exactly 256 bytes (`client.rs:320-323`).
- Implementation hint [S, manual decoding of the armor bytes]: v4 EdDSA/Ed25519 key with identity `proton@srp.modulus`, key ID `350585C4E9518F26`; text-type signatures (0x01) with SHA-256. To be confirmed by the tests in `refs/proton-crypto-rs/proton-srp/src/tests/pgp_modulus.rs:3-24`.
- With the `proton-srp` crate: `RPGPVerifier` (feature `pgpinternal`, enabled by default) does all of this (`refs/proton-crypto-rs/proton-srp/src/pgp_modulus.rs:55-79`, `Cargo.toml:27-29`).

### 3.5 Authentication versions

`Version` ranges from 0 to 4 [V] `refs/go-srp/hash.go:82-99`, `refs/proton-crypto-rs/proton-srp/src/lib.rs:22-46`:

| Version | Computation of `x` |
|---|---|
| 4, 3 | `expand_hash(bcrypt(mdp, Salt ‖ "proton") ‖ N)` |
| 2 | like 1 but with the "cleaned" identifier (lowercase, without `-`, `.`, `_`) (`hash.go:101-108,120-122`) |
| 1 | bcrypt salt = hexadecimal of `MD5(lowercase(identifier))` (`hash.go:124-133`) |
| 0 | password = base64 of `SHA512(lowercase(identifier) ‖ mdp)`, then version 1 (`hash.go:135-144`) |

Findings [V]:
- The current version is 4 (`lib.rs:69-70`).
- The web client tries fallback versions when the version is unknown, then migrates the account (`refs/WebClients/packages/shared/lib/authentication/loginWithFallback.ts:43-75`, `refs/WebClients/packages/components/containers/login/loginActions.ts:84-90`); the fallback algorithm is in `@protontech/crypto`, which is absent from `refs/`. [?]
- The official SDK modules **in practice only handle salted versions**: the JS module requires `Salt` (`auth.ts:49-51`), the C# FFI hardcodes version 4 (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/srp/client.rs:128-137`), and `SRPAuth::new` requires a 10-byte salt whatever the version (`refs/proton-crypto-rs/proton-srp/src/srp/client.rs:325-329`).

**Recommendation**: accept only versions 3 and 4; for 0–2, display "sign in once on account.proton.me to upgrade the account".

### 3.6 Flow errors

| Code | Meaning | Evidence |
|---|---|---|
| 8002 | incorrect credentials | `refs/go-proton-api/response.go:28`, `refs/WebClients/packages/shared/lib/api/auth.ts:6` |
| 8100 / 8101 | switch to SSO / to SRP | `refs/WebClients/packages/shared/lib/errors.ts:33-34` |
| 9001 | human verification required (§10) | `response.go:29` |
| 9002 | device verification (§10) | `errors.ts:36` |
| 10002 / 10003 | account deleted / disabled | `…/Proton.Drive.Sdk.Account/Addresses/ApiResponseCodes.cs:8-13` |
| 5001 / 5002 / 5003 | appversion missing / invalid / outdated (§11) | `response.go:25-26` |
| 2028 | action forbidden (banned) | `errors.ts:66` |

The web client does **not** automatically retry `POST auth` on 429 (`ignoreHandler: [TOO_MANY_REQUESTS]`, `refs/WebClients/packages/shared/lib/api/auth.ts:28`). Do the same: never retry authentication automatically.

---

## 4. Two-factor authentication

### 4.1 Detection

- `2FA.Enabled` is a mask: bit 1 = TOTP, bit 2 = FIDO2 (`refs/go-proton-api/manager_auth_types.go:74-80`, `muon/src/rest/auth/v4/tfa.rs:22-42`).
- The official clients also rely on **scopes**: full session if it has `loggedin`; 2FA pending if it does not have `full` (`muon/src/client/flow/login.rs:182-200`, `muon/src/auth.rs:307-312`); the Windows client tests `!Scopes.Contains("full")` (`refs/windows-drive/…/AuthenticationService.cs:479`).
- The name of the scope granted before 2FA does not appear in `refs/`. [?]

### 4.2 TOTP

`POST /auth/v4/2fa` with the headers of the session obtained at step 4 of §3.1 [V] `refs/go-proton-api/auth.go:9-13`, `…/SecondFactorValidationRequest.cs:5-9`, `api-auth-types.ts:2381-2422`:

```json
{ "TwoFactorCode": "123456" }
```

Response: `{"Code": 1000, "Scopes": ["full", …]}` — replace the stored scopes (`muon/…/login.rs:310-321`, `…/ProtonApiSession.cs:269-275`). The tokens do not change at this step. [S, no client re-reads them]

- `TwoFactorCode` accepts a TOTP code **or a recovery code** (`api-auth-types.ts:2384-2387`).
- Send only `TwoFactorCode`: go-proton-api also sends an empty `FIDO2` object (`manager_auth_types.go:89-92`), the SDKs do not.
- Failures [V]: `422` = wrong code, you can ask again (`refs/WebClients/…/loginActions.ts:241-246`; `AuthenticationService.cs:439-444`); `401` with code `8002` = session invalidated, restart the login (`unAuthenticatedApi.ts:359-364`). The number of allowed attempts is not in the code. [?]

### 4.3 FIDO2 / security key (out of scope)

The body would be `{"FIDO2": {AuthenticationOptions, ClientData, AuthenticatorData, Signature, CredentialID}}` (`api-auth-types.ts:2389-2400`). This requires a local WebAuthn stack. If `2FA.Enabled == 2` (FIDO2 only), the password flow cannot succeed: direct the user to the browser flow (§8), which handles it natively.

### 4.4 Scopes

- Constants seen: `full`, `loggedin` (`muon/src/auth.rs:309-311`), `locked`, `password` (`refs/WebClients/packages/shared/lib/api/auth.ts:161`), `drive` (below). Example string in the OpenAPI: `full self organization payments keys paid nondelinquent mail calendar` (`api-auth-types.ts:1189`).
- **Drive**: the Windows client rejects the account if the session does not have the `drive` scope, with the comment "Scopes are not refreshed without signing out and signing in again" (`refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Agent/Account/AccountService.cs:210-215`).
- Missing scope: `403` with `Details.MissingScopes` (`withApiHandlers.ts:111-119`; example `["full","locked"]` in `refs/proton-clients/project/core/rust/lattice/tests/lattice-integration/auth_devices.rs:71-76`). **Do not treat a 403 as a dead session.**
- `GET /auth/v4/scopes` → `{"Scopes": […]}`: probe used by the Windows client at startup to validate a persisted session (`AuthenticationService.cs:101-110`).

---

## 5. Two-password mode and key passphrase

### 5.1 Which password is used for what

- `PasswordMode == 1`: the login password is also used to derive the key passphrase.
- `PasswordMode == 2`: the login password is only used for SRP; a **second password** ("mailbox password") is used for the derivation. [V] `refs/Proton-API-Bridge/common/user.go:109-118`, `AuthenticationService.cs:179-187,238-291`, `loginActions.ts:207-211`.
- The mode is read from the `POST auth` response; the Rust mail client re-reads it from `GET core/v4/settings` (`UserSettings.Password.Mode`, `api-core-types.ts:8889-8891`). The authentication response is enough.
- Validation: try to unlock the primary user key; failure → wrong second password, ask again (`loginActions.ts:126-129`, `AuthenticationService.cs:254-275`).

### 5.2 Salts

`GET /core/v4/keys/salts` (authenticated) → [V] `refs/go-proton-api/salt.go:9-21`, `api-core-types.ts:14822-14830`:

```json
{ "Code": 1000, "KeySalts": [ { "ID": "<key ID>", "KeySalt": "<base64, 16 bytes> | null" } ] }
```

- **"Locked route"** (`api-core-types.ts:1413-1417`). Indirect confirmations: comment in `refs/Proton-API-Bridge/common/keyring.go:42-45` ("Only within the first x minutes that the user logs in with username and password, the getSalts route will be available"); third-party implementations that observe a 403 on a forked or refreshed session (unofficial).
- Consequence: call this route **during** the password login, never depend on it afterwards.
- Match the salt to the key by `ID`: the salt whose `ID` is that of the primary user key (`refs/go-proton-api/salt_types.go:17-24`, `refs/proton-crypto-rs/proton-crypto-account/src/salts.rs:132-145`). The JS module takes the first salt in the list (`auth.ts:103-104`): fragile, do not imitate. The Windows client and the C# module derive one passphrase **per salt** and index them by key ID (`refs/windows-drive/…/Cryptography/KeyPassphraseProvider.cs:50-59`, `ProtonApiSession.cs:277-292`).

### 5.3 Derivation

```
salt16       = base64_decode(KeySalt)                         # 16 bytes
h            = bcrypt_2y_10(password_utf8, salt16)            # 60 ASCII characters
key_pass     = h[29..60]                                      # the last 31 characters
```

[V] `refs/go-proton-api/salt_types.go:26-36` (`saltedKeyPass[len-31:]`), `ProtonApiSession.cs:330-336` ("Skip the first 29 characters"), `refs/proton-crypto-rs/proton-srp/src/pmhash.rs:24-59` and `proton-crypto-account/src/salts.rs:104-112`, `refs/go-srp/hash.go:76-80`.

This result (31 ASCII bytes) is the **OpenPGP passphrase** of the user keys.

### 5.4 Special cases

- **Account without a salt** (`KeySalt` null, old accounts): the web client uses the raw password as the passphrase (`refs/WebClients/packages/shared/lib/authentication/unlockKey.ts:16-17`, `keys/keys.ts:56`). The other implementations fail (`auth.ts:105-107`, `salts.rs:141-143`) or ignore the salt (`ProtonApiSession.cs:283-286`). go-proton-api returns `nil, nil` on a bcrypt error (`salt_types.go:31-34`), a flaw not to reproduce.
- **SSO accounts**: `auth/info` returns `SSOChallengeToken` or error 8100; the keys are unlocked by a device secret or a backup password (`/auth/v4/devices…`, `api-auth-types.ts:7-86`). Out of scope for the password flow; the browser flow passes the key passphrase directly.
- **`TemporaryPassword == 1`** or **account without keys** (`User.Keys` empty): the official clients chain into a password change or a key creation (`refs/proton-clients/project/mail/rust/account/account-api/src/login/state/mod.rs:410-414,455-462`). Out of scope: ask the user to sign in on the web first.
- **Non-private members of an organization**: user keys protected by a token encrypted to the organization key (`refs/WebClients/packages/shared/lib/keys/getDecryptedUserKeys.ts:11-16`). Out of scope. [S]

---

## 6. Unlock chain

### 6.1 User

`GET /core/v4/users` → `{"User": {…}}` [V] `refs/go-proton-api/user.go:15-27`, `api-core-types.ts:8079-8166,20613-20633`.

Useful fields: `ID`, `Name`, `DisplayName`, `Email`, `Type` (1 Proton, 2 managed, 3 external, 4 no credentials), `Private`, `Delinquent`, `MaxSpace`, `UsedSpace`, `ProductUsedSpace.Drive`, `Flags` (`sso`, `no-login`, `no-proton-address`, `has-temporary-password`), `Keys[]`.

User key (`api-core-types.ts:8051-8078`): `ID`, `Version`, `PrivateKey` (armor), `Primary` (0/1), `Active` (0/1), `RecoverySecret`, `RecoverySecretSignature`.

Rules [V]:
- passphrase = key passphrase (§5.3);
- **do not unlock inactive keys** (`Active == 0`): "kept for reactivation only, they are not trusted, and should not be unlocked" (`api-core-types.ts:8066-8070`; `refs/go-proton-api/keyring.go:152`, `…/ProtonAccountClient.cs:76-81`);
- primary key: first in the list (`refs/WebClients/packages/shared/lib/keys/keys.ts:22-31`, `proton-crypto-account/src/keys/user_keys.rs:105-110`) or first with `Primary == 1` (`keyring.go:126-134`); in practice the two coincide [S];
- a key that does not unlock is ignored, but if the primary key fails, the key passphrase is wrong (`getDecryptedUserKeys.ts:42-47`);
- after unlocking, check that the private and public parts match (`keyring.go:235-240`).

### 6.2 Addresses

`GET /core/v4/addresses` → `{"Addresses": [ … ]}` (parameters `Page`, `PageSize`; the JS module requests `Page=0&PageSize=50`, `accountApi.ts:218-224`). [V] `refs/go-proton-api/address.go:12-28`, `api-core-types.ts:8251-8338`.

Address: `ID`, `Email`, `Send`, `Receive`, `Status` (0 disabled, 1 active, 2 being deleted), `Type` (1 original, 2 alias, 3 custom domain, 4 premium, 5 external), `Order`/`Priority`, `Keys[]`.

Address key (`api-core-types.ts:8168-8250`): `ID`, `Version`, `PrivateKey`, `Token`, `Signature`, `Activation` (deprecated), `Primary`, `Active`, `Flags`.

Algorithm for each active address key [V] `refs/go-proton-api/keyring.go:180-221`, `refs/sdk/incubating/account/js/src/addresses.ts:252-328`, `…/Addresses/AddressOperations.cs:158-195,225-243`, `proton-crypto-account/src/keys/address_keys.rs:312-367` and `src/crypto/key_import.rs:20-45`:

1. **Current format** (`Token` and `Signature` present):
   a. decrypt `Token` (armored PGP message) with the user private keys;
   b. verify `Signature` (armored detached signature of the plaintext token) with the user public keys; **verification failure = key rejected**;
   c. the plaintext (64 hexadecimal characters, `refs/WebClients/packages/shared/lib/keys/addressKeys.ts:210-214`) is the passphrase of `PrivateKey`.
2. **Old format** (`Token` absent): the passphrase is the key passphrase itself (`keyring.go:183-184`, `addresses.ts:276-294`, `address_keys.rs:326-334`).
3. Other cases (token without signature = organization key; `Activation` field): `addressKeys.ts:238-277`. Out of scope.

`Flags` bits [V] `refs/WebClients/packages/shared/lib/constants.ts:942-955`, `proton-crypto-account/src/constants.rs:1-4`, `…/Api/Addresses/AddressKeyCapabilities.cs:3-9`: 1 = not compromised (signature verification), 2 = not obsolete (encryption), 4 = no email encryption, 8 = no email signing. The OpenAPI description of bit 4 (`api-core-types.ts:8235`) says the opposite; the constants in the code are authoritative.

Primary key of an address: first unlocked key (`addresses.ts:95-100`) or first with `Primary == 1` (`AddressOperations.cs:207-210`). `proton-crypto-account` excludes OpenPGP v6 keys, which are reserved for mail (`address_keys.rs:121-132`).

### 6.3 What Drive uses

[V] `refs/sdk/client/js/src/interface/account.ts:3-45`, `refs/sdk/client/js/src/internal/shares/manager.ts:96-114,137-196`, `shares/cryptoService.ts:69-81`:

- **Primary address** = first address in the list (`addresses.ts:221-227`, `AddressOperations.cs:31`; go-proton-api sorts by `Order`, `address.go:23-25`). Used to create the volume: the request carries `addressId` and the `addressKeyId` of its primary key.
- **Existing share**: the share carries an `addressId`; sign with the primary key of **that** address, and provide `addressId`, `addressKeyId` and the email.
- **Decrypting a share**: all keys of the share's address are tried; the signature is verified with the public keys of `creatorEmail`.
- Disabled addresses remain necessary to read old shares: the SDK loads the keys of all addresses without filtering on `Status` (`addresses.ts:52-65`). Keep all keys; write only with the share's address. [S for the guideline]
- Public keys of a third party: `GET /core/v4/keys/all?Email=…&InternalOnly=1` (`accountApi.ts:248-267`); codes 33102/33103 = unknown or external address (`accountApi.ts:7-8`).

---

## 7. Session

### 7.1 Refresh

`POST /auth/v4/refresh` [V] `refs/sdk/incubating/account/js/src/apiClient.ts:128-166`, `…/AuthenticationApiClient.cs:71-86`, `muon/src/client/middleware/auth.rs:134-176`:

```json
{ "ResponseType": "token", "GrantType": "refresh_token", "RefreshToken": "<current token>" }
```

- The `x-pm-uid` header is required; the `UID` field in the body is deprecated (`api-auth-types.ts:2502-2507`) but it is what go-proton-api sends, without the header (`refs/go-proton-api/manager_auth.go:109-138`).
- `RedirectURI` is optional: absent from the JS module, `https://proton.me` on the C# side (`ProtonAccountDefaults.cs:6`), `https://protonmail.ch` on the go and muon side.
- The JS and C# modules also send the old `Authorization`; muon sends only `x-pm-uid`.

Response (`api-auth-types.ts:2517-2546`): `AccessToken`, `RefreshToken` (**new**), `UID` (unchanged; muon asserts this with an assertion, `auth.rs:167-168`), `Scopes`, `TokenType`, `RefreshCounter`.

**Rotation** [V]: each refresh returns a new `RefreshToken` that replaces the old one (`apiClient.ts:160-164`, `refs/go-proton-api/client.go:205-206`). Replaying a token that has already been used loses the session: muon comments the 400 with "It could be that the same token was refreshed twice" (`auth.rs:225-235`).

**Concurrency** [V]: only one refresh at a time, and requests that received a 401 with an access token that has already been replaced simply retry with the new one:
- JS: shared promise + comparison of the rejected token (`apiClient.ts:111-126`, test `apiClient.test.ts:86-119`);
- C#: `Interlocked.CompareExchange` on a lazy task (`…/Authentication/TokenCredential.cs:38-95`);
- go: write lock (`client.go:174-213`);
- web: cross-tab lock (`refs/WebClients/packages/shared/lib/api/helpers/refreshHandlers.ts:9-37`).

**Refresh outcome** [V] `refreshHandlers.ts:39-47`, `client.go:186-200`, `auth.rs:406-414`, `AuthenticationService.cs:385-396`, `TokenCredential.cs:61-70`:

| Status | Decision |
|---|---|
| 200 | persist the new pair **before** any other request |
| 400, 401, 422 (including code 10013) | session lost: clear it, ask for a new login |
| 409, 429, 5xx, network error | keep the tokens, retry later with backoff |

### 7.2 Expiry and 401

- `ExpiresIn` is deprecated; no client schedules a preventive refresh. The rule is: **401 → refresh → retry once**. [V] `apiClient.ts:82-109`, `client.go:142-151`, `AuthorizationHandler.cs:23-47`.
- Do not attempt a refresh on a 401 coming from the authentication routes themselves (`apiClient.ts:183-200`).
- 401 with code 10002 or 10003: account deleted or disabled, do not refresh (`AuthorizationHandler.cs:37-42`).
- Actual token lifetime: unknown. [?]

### 7.3 Revocation

- `DELETE /auth/v4` (authenticated) revokes the current session (`refs/go-proton-api/auth.go:15-19`, `AuthenticationApiClient.cs:57-62`; parameters `Child`, `AuthDevice`, `api-auth-types.ts:2288-2295`).
- `GET /auth/v4/sessions` lists sessions (`UID`, `ClientID`, `LocalizedClientName`, `CreateTime`, `Revocable`); `DELETE /auth/v4/sessions/{uid}` and `DELETE /auth/v4/sessions` revoke them (`auth.go:21-45`).
- **The official CLI does not revoke the session on logout**: `auth logout` only clears the keyring and the caches (`refs/sdk/incubating/account/js/src/auth.ts:34-36`, `refs/sdk/cli/src/credentials/credentials.ts:91-98`). Our client must call `DELETE /auth/v4`, then clear locally even if the call fails (as in `AuthenticationService.cs:535-546`).

---

## 8. Login through the browser (official CLI)

### 8.1 Exact flow on the client side

[V] `refs/sdk/cli/src/commands/auth/commandAuthLogin.ts:11-34`, `refs/sdk/incubating/account/js/src/auth.ts:113-176`, `authWeb.ts:1-65`, `accountApi.ts:98-116`.

1. `GET /auth/v4/sessions/forks` **without authentication** (only `x-pm-appversion`) → `{"Code": 1000, "Selector": "<≈20 characters>", "UserCode": "<8 characters>"}`. `UserCode` is Crockford base32, uppercase, without I, L, O, U (`refs/WebClients/packages/account/signInWithAnotherDevice/qrCodePayload.ts:11-13`).
2. Draw **32 random bytes**: the AES key. It never leaves the client over the network.
3. Build the payload `0:{UserCode}:{base64_standard(key)}:{clientId}` and then the URL
   `https://account.proton.me/desktop/login?app=drive&pv=3#payload={encodeURIComponent(charge)}`.
   The payload is in the **fragment**: it is not sent to the web server.
4. Open the URL (`xdg-open`, only `http(s)`, `refs/sdk/cli/src/cli/openBrowserUrl.ts:7-38`) **and display it**, because it may be opened on another device.
5. Wait 5 s, then poll `GET /auth/v4/sessions/forks/{Selector}` (without authentication) every 5 s, for 10 min at most (`authWeb.ts:8-10`).
   - `422`: not yet validated, continue;
   - other error: give up;
   - `200`: `{"Payload": "<base64>", "UID", "AccessToken", "RefreshToken", "UserID", "Scopes", "LocalID", "TokenType"}` (`api-auth-types.ts:1167-1196`).
6. Decrypt `Payload`: base64 → `nonce (12 bytes) ‖ ciphertext ‖ tag (16 bytes)`; **AES-256-GCM**, key from step 2, associated data = the 4 ASCII bytes `fork`.
7. The plaintext is JSON: `{"type": "default", "keyPassword": "<key passphrase>"}` (`refs/WebClients/packages/shared/lib/authentication/fork/blob.ts:7-17`). `keyPassword` is used exactly like the result of §5.3 (same `userKeyPassword` field, `auth.ts:157-166`, `addresses.ts:189-205`).
8. Persist, then validate by unlocking the primary user key.

Points of attention [V]:
- a fork that has been retrieved **cannot be retrieved twice** ("can only be used once per parent fork call", `api-auth-types.ts:126-129`): persist before any other action;
- on cancellation, `DELETE /auth/v4/sessions/forks/{Selector}` invalidates the selector (`api-auth-types.ts:133-137`);
- `pv=3` fixes the encryption format (versions 1 and 2: 16-byte nonce; `blob.ts:39-52`, `refs/WebClients/packages/shared/lib/authentication/sessionBlobCryptoHelper.ts:6-24`);
- in Rust, `proton-crypto-subtle` (MIT) does the decryption: `AesGcmCiphertext::decode` (12-byte nonce) then `AesGcmKey::decrypt(…, Some("fork"))` (`refs/proton-crypto-rs/proton-crypto-subtle/src/aead.rs:80-89,244-258,363-372`).

### 8.2 What happens on the web side (GPL, described)

[V] `refs/WebClients/applications/account/src/app/public-app/fork/handleDesktopFork.ts:25-93`, `actions/getProduceForkLoginResult.ts:143-184`, `refs/WebClients/packages/account/signInWithAnotherDevice/signInWithAnotherDevicePush.ts:22-53`.

- The page validates `app` (prefixed with `proton-drive`), reads the fragment payload, and requires that **the client identifier contain the application name** (`external-drive` contains `drive`).
- The user picks or opens an account: password, TOTP, security key, SSO, second password and CAPTCHA are all handled in the browser.
- A "Confirm sign in" page shows the application name and, if available, the country and IP address of the requesting device (`fork/ConfirmDesktopForkContainer.tsx:47-87`).
- After confirmation, the web app sends `POST /auth/v4/sessions/forks` with `{Payload, ChildClientID, Independent: 1, UserCode}`: the child session is **independent** of the browser's session.
- Errors possible at this step, shown in the browser only: 10402, 10403, 10404 (application not allowed or blocked by the organization), 10406 (session limit) (`refs/WebClients/packages/shared/lib/errors.ts:41-44`). The client only sees 422 responses until expiry.

The same protocol is used by Proton Pass desktop (`refs/WebClients/packages/pass/lib/auth/device-fork.ts:61-87`) and by the QR code sign-in of the Rust mail client (`refs/proton-clients/project/mail/rust/account/account-api/src/login/state/want_login.rs:84-127`).

### 8.3 Usable by a third party?

Hints in the code and documentation [V]:
- `refs/sdk/cli/src/config.ts:32`: "Client ID for the authentication. cli-drive for the official CLI, **external-drive for 3p forks**." ; line 74: any appversion not starting with `cli-drive` gets `external-drive`.
- `refs/sdk/cli/README.md:37`: the default build embeds `external-drive-sdkclijs`; line 43: "Sign-in uses the browser".
- `refs/sdk/README.md:46,49-62`: `external-drive-{name}@…` format for third parties.
- The web tests use `cli-pass`, `macos-pass`, `linux-pass` identifiers (`handleDesktopFork.test.ts:35`): the form is `platform-product`.

Conclusion: the published code **provides** for this flow for third-party clients, with `ChildClientID = external-drive` and an `x-pm-appversion` of `external-drive-{name}@…`. No application key or secret is involved. Whether the server actually accepts it cannot be read from `refs/`: the web app states that "the API rejects the ones that don't exist" (`refs/WebClients/packages/shared/lib/authentication/fork/validation.ts:74-78`). [S] To be confirmed on the first live test.

### 8.4 Password path in the CLI or the module?

- `Auth.authViaPassword` exists (`auth.ts:38-100`) but **no command of the public CLI calls it**; `readPasswordLine` is exported (`refs/sdk/cli/src/cli/index.ts:21`) without being used. [V, search across all of `refs/sdk`]
- This method is incomplete: no 2FA, no `PasswordMode`, first salt of the list, no human verification (`auth.ts:88-111`).
- The C# module has `BeginAsync` + `ApplySecondFactorCodeAsync` + `ApplyDataPasswordAsync` (`ProtonApiSession.cs:94-158,269-292`), but **does not verify `ServerProof`** (the field is read nowhere, `AuthenticationResponse.cs:20`). Not to be imitated.
- The module describes itself as temporary, "until the Account SDK is available" (`refs/sdk/incubating/account/README.md:5`).

---

## 9. What the CLI stores in the keyring

[V] `refs/sdk/cli/src/credentials/{constants.ts,interface.ts,credentials.ts,parseCredentials.ts,secretCredentialsStore.ts}`.

- Library: `Bun.secrets` (`secretCredentialsStore.ts:14,28-32,37`); on Linux, libsecret (`refs/sdk/cli/README.md:11-14`).
- Single entry: service `ch.proton.drive/drive-sdk-cli`, name `auth-session` (`constants.ts:1-2`).
- Value: a JSON string (`interface.ts:5-13`, `credentials.ts:100-110`):

```json
{
  "cachePassword": "<base64 de 32 octets aléatoires, optionnel>",
  "userKeyPassword": "<key passphrase>",
  "session": { "uid": "…", "accessToken": "…", "refreshToken": "…" },
  "telemetryEnabled": false
}
```

- **The login password is never stored**; the key passphrase is.
- `cachePassword` encrypts the local SQLite caches (HKDF-SHA256 then AES-256-GCM, `refs/sdk/cli/src/cache/crypto.ts:9-20`).
- Nothing is written until the session **and** the key passphrase are both present (`credentials.ts:100-103`); strict re-read (`parseCredentials.ts:9-21`).
- Other stores: `pass` (`ch.proton.drive/drive-sdk-cli/auth-session`) and `unsafe_file` (file `auth-session.json`, mode 0600, reserved for tests) (`passCredentialsStore.ts:21-57`, `fileCredentialsStore.ts:9-31`).
- The exact libsecret schema produced by Bun (schema name, attributes) is not in the repository. [?]

Comparison: the C# module caches passphrases by key ID (`account:passphrase:{keyId}`) **and** the unlocked private keys (`…/Caching/SessionSecretCache.cs:31-34`, `AccountSecretCache.cs:11,60-63`); the Windows client keeps the session and passphrases in protected stores (`refs/windows-drive/…/Configuration/ApiClientConfigurator.cs:142-148`).

---

## 10. Human verification and other obstacles

### 10.1 Code 9001

Typical response: HTTP **422** [V] `refs/windows-drive/sync/cs/src/Proton.Drive.Shared/HumanVerification/HumanVerificationHandler.cs:17-47`, `refs/go-proton-api/hv.go:11-39` and `response_test.go:104-125`, `refs/WebClients/packages/shared/lib/api/helpers/humanVerification.ts:5-14`, `refs/proton-clients/project/mail/rust/api/mail-api-session/src/challenge.rs:10-17`:

```json
{
  "Code": 9001,
  "Error": "For security reasons, please complete CAPTCHA…",
  "Details": {
    "HumanVerificationToken": "<challenge token>",
    "HumanVerificationMethods": ["captcha", "email", "sms"],
    "Title": "…", "Description": "…", "Direct": 1,
    "WebUrl": "<URL de la page de vérification>", "ExpiresAt": 1790000000
  }
}
```

The methods form an open set (`captcha`, `email`, `sms`, `payment`, `invite`, `coupon`, `ownership-email`, `ownership-sms`): keep them as strings.

### 10.2 What the reference clients do

Two legitimate variants, both in official code:

**A. Verification page outside the client, then replay with the challenge token** (go-proton-api, used by Bridge) [V] `refs/go-proton-api/manager_auth.go:35-56,97-107`, `hv.go:17-23`:
1. extract `Details`;
2. have the user solve the challenge in a web page;
3. **restart the login** from `auth/v4/info` (the SRP session is consumed) and attach to `POST /auth/v4`:
   - `x-pm-human-verification-token: <HumanVerificationToken>`
   - `x-pm-human-verification-token-type: <comma-joined methods>`

The URL to open: prefer `Details.WebUrl` (field read by the Rust mail client, `mail-api-session/src/verification/notifier.rs:31-37,68-79`). Third-party implementations build `https://verify.proton.me/?methods=<methods>&token=<token>`; this form is not in the official code present. [S]

**B. Embedded CAPTCHA, then replay with the token returned by the page** (web, Windows client) [V] `refs/WebClients/packages/components/containers/api/humanVerification/Captcha.tsx:9-57`, `refs/windows-drive/src/Proton.Drive.App.Windows/Dialogs/HumanVerification/HumanVerifier.cs:51-53`, `CaptchaMessageTypes.cs:5-6`, `HumanVerificationHandler.cs:49-62`:
1. load `{base}/core/v4/captcha?Token=<token>` (+ `ForceWebMessaging=1`) in a web view;
2. the page posts `pm_height` and `pm_captcha` messages; the latter carries a new `token`;
3. replay the **same request** with `x-pm-human-verification-token-type: captcha` and `x-pm-human-verification-token: <received token>`.

For a daemon and a CLI without a web view, variant A is the only workable one. A rejected token yields code 12087 (`refs/go-proton-api/response.go:32`): do not loop.

- Verification can also target an authenticated route: go-proton-api provides `GetUserWithHV` on `GET /core/v4/users` (`refs/go-proton-api/user.go:15-27`). In normal operation, the daemon must **stop and report** "action required", never retry in a loop.
- The SDK's `account` module and the official CLI do not handle 9001 (no occurrence in `refs/sdk/incubating/account` or in `refs/sdk/cli`). The browser flow avoids it since the login takes place in the browser.

### 10.3 Device verification (9002)

- Proof of work requested by the server; the official solvers are published (MIT): `refs/proton-crypto-rs/proton-device-verification/src/{lib.rs,pow.rs}` (ECDLP and Argon2 challenges, 10 s limit) and `refs/go-srp/challenge.go:33-127`.
- Honestly solving this computation is the intended protocol, not a workaround. But **the transport** (where the challenge arrives, which header carries the solution) appears nowhere in `refs/`. [?] Treat 9002 as an explicit blocking error.

### 10.4 Other obstacles

| Obstacle | Code / signal | Handling |
|---|---|---|
| appversion missing / invalid / outdated | 5001 / 5002 / 5003 | blocking; send nothing more (the web client locks itself, `withApiHandlers.ts:42-44,129-132`) |
| external account not supported | 5098 / 5099 | clear message |
| client not allowed to create a session | 8004 | clear message; try the other flow |
| account deleted / disabled | 10002 / 10003 | blocking |
| restricted state (2FA or password change enforced) | 12100 | redirect to the web |
| rate limiting | 429 + `Retry-After` (default 10 s + jitter, `refs/go-proton-api/response.go:147-170`) | wait; never automatically replay an authentication |
| unpaid account | `User.Delinquent` ≥ 3 (`…/Users/DelinquentState.cs:3-10`) | report it |

Codes 5002, 5098, 5099, 8004, 12100: `refs/proton-clients/project/mail/rust/api/mail-api-session/src/consts.rs:97-169`.

---

## 11. `x-pm-appversion`

### 11.1 Format

- General form: `{clientID}@{version}` (`refs/WebClients/packages/shared/lib/fetch/headers.ts:21-24`).
- `clientID` = **two or three segments separated by hyphens**: platform, product, optional section; hence the ban on hyphens in the name ("e.g. sdkclijs not sdk-cli-js", `refs/sdk/cli/src/proton-drive.ts:7`).
- For a third party [V] `refs/sdk/README.md:49-62`:

  `external-drive-{name}@{semver}-{channel}+{suffix}`

  - `{name}`: lowercase letters and underscores;
  - `{semver}`: `major.minor.patch`;
  - `{channel}` (optional): `stable`, `beta` or `alpha`;
  - `+{suffix}` (optional): build metadata.
  - Examples: `external-drive-myapp@1.2.3-stable`, `external-drive-photo_backup@1.0.0-alpha+abc123f`.
- Reserved for Proton: `cli-drive` and `cli-drive-<distro>` (`refs/sdk/cli/README.md:39`), `windows-drive@…` (`ProtonDrive.config.json:4`).
- rclone applies the rule: `external-drive-rclone@X.Y.Z-stable` (`refs/rclone-protondrive.go:156-163,364-399`).

### 11.2 What the server does with it

- A request with no header or with a version that is too old is refused (400 + 5001 / 5003 in the fake server, `refs/go-proton-api/server/router.go:170-186`).
- It is used for identification for support, and **a specific version can be blocked**; impersonating an official client is forbidden (`refs/sdk/README.md:46`).
- The client identifier names the session in the account's session list (`ClientID`, `LocalizedClientName`, `api-auth-types.ts:663-674,1272-1275`). [S for the link with the header]
- Rate limits apply per session and per user, and are the same for third parties (`refs/sdk/README.md:40`).
- Additional requirement: any credentials prompt must display "This is a third-party application not officially supported by Proton." and the client must not use any Proton brand element (`refs/sdk/README.md:66-71`).

---

## 12. Test vectors

### 12.1 SRP

| File | Lines | Content | Replayable outside Go? |
|---|---|---|---|
| `refs/go-srp/srp_test.go` | 34-53 | real signed modulus, server ephemeral, expected proofs | constants yes |
| `refs/go-srp/srp_test.go` | 61-84 | reading the signed message: valid, tampered, extra data | yes |
| `refs/go-srp/srp_test.go` | 86-118 | `TestSRPauth`: v4, `jakubqa`, `abc123`, salt `yKlc5/CvObfoiw==` | **no**: the client secret comes from `math/rand` seed 42 (55-59) |
| `refs/go-srp/srp_test.go` | 180-255 | client/server round trip, password with newlines and `ä` | to be redone |
| `refs/proton-crypto-rs/proton-srp/src/tests/srp.rs` | 32-165 | **11 complete vectors** (client secret, A, M1, M2); edge cases: zero salts, password > 72 characters, spaces | yes |
| same | 167-192 | 2 vectors from Go (256-byte secrets) | yes |
| same | 211-238 | driver: secret injection through a `cfg(test)` field | internal to the crate |
| same | 254-286 | expected verifier (`123`, salt `SzHkg+YYA/eN1A==`) | yes |
| `refs/proton-crypto-rs/proton-srp/tests/srp.rs` | 6-137 | calls and round trips through the public API | yes |
| `refs/proton-crypto-rs/proton-srp/src/tests/pgp_modulus.rs` | 3-24 | valid signature then tampered modulus | yes |
| `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs` | 56-105 | expected `x` for v4 (3 cases) and v0–v3 | yes |
| `refs/dotnet-crypto/tests/data/srp/*` | — | full set as files (identifier `Test`, salt `46YZLllCYrstog==`, modulus, verifier, server secret, ephemerals, proofs) | yes |

Limitation: the vectors with a fixed client secret use an **unsigned** modulus with a dummy verifier (`src/tests/srp.rs:6-16`), and the secret injection is not public (`core.rs:90-92,214-221`). With `proton-srp` as a dependency, they cannot be replayed through its API; we rely on its tests and write a round trip against its server side.

### 12.2 Key passphrase derivation

| File | Lines | Vector |
|---|---|---|
| `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs` | 37-54 | `password` + `imK9IHsRcA2Zsv+yROZgbw==` → `$2y$10$gkI7GFqPa.0Xqt8wPMXeZuQ.Gd9rSsqE0xQ8Qcf0Q9ckInb4hIzOu`; two other cases (long password with newlines; a single character) |
| `refs/dotnet-crypto/tests/data/srp/password.txt` + `password_hashing_salt.b64` + `derived_password.txt` | — | 22-byte password `Password\n密碼\n👍\r\n` (checked byte by byte), salt `JfLvsiBB+sw1BlhfsyNn3g==` → `$2y$10$HdJtqg//8quz/jfdqwLl1eaa5orjqwAkd28IBfgrlF5ofUaGEel9i`; tests `refs/dotnet-crypto/tests/dotnet/Srp/SrpClientTest.cs:25-33` |
| `refs/go-srp/hash_test.go` | 30-60 | 10 bcrypt vectors (`test!!!`, salt already encoded) |
| `refs/go-srp/hash_test.go` | 62-117 | `TestMailboxPassword`, `TestHashPassword`: **empty** |
| `refs/proton-crypto-rs/proton-crypto-account/tests/keys.rs` | 54-78, 123-143 | end to end: locked key + salt `6bIzN4A8bOwmsiEuCPj74g==` + `password` → unlock; `password1` → failure |
| same | 15-52, 95-121 | address key with `Token` + `Signature`, and address key in the old format |

In each case, the key passphrase is the bcrypt output stripped of its first 29 characters.

### 12.3 What is missing

- `refs/WebClients/packages/srp` **no longer exists** at this commit: SRP is in the npm package `@protontech/crypto`, which is absent from `refs/`. No SRP vector in WebClients. [V]
- `refs/sdk/incubating/account`: no SRP vector; only `apiClient.test.ts:67-120` (refresh deduplication).
- Fork payload: only round trips (`signInWithAnotherDevicePush.test.ts:8-37`, `refs/proton-clients/…/mail-api-session/src/fork_payload.rs:62-107`), no frozen ciphertext. URL payload format: `qrCodePayload.test.ts:4-31`.
- Proof of work: `refs/go-srp/challenge_test.go:9-43`, `refs/proton-crypto-rs/proton-device-verification/tests/pow.rs:6-34`.

### 12.4 Fake servers

- `refs/go-proton-api/server/` (MIT, Go): `auth/v4`, `auth/v4/info`, `auth/v4/refresh`, sessions, `core/v4/users`, `addresses`, `keys/salts` (`router.go:32-152`). No 2FA, no fork, no Drive. Not run.
- `proton-srp` exposes the SRP **server side** (`ServerInteraction`, `refs/proton-crypto-rs/proton-srp/tests/srp.rs:98-137`, `examples/srp_round_trip.rs`): enough to write a fake authentication server in Rust.
- Tip: serve the **really signed test modulus** (`refs/go-srp/srp_test.go:40-52`) so that the client's signature verification stays active in tests.

---

## 13. Resuming an existing session (rclone / go-proton-api format)

[V] `refs/rclone-protondrive.go:47-50,317-357`, `refs/Proton-API-Bridge/common/{config.go:38-43,user.go:60-79,127,keyring.go:22-75}`.

| rclone key | Meaning | Usage |
|---|---|---|
| `client_uid` | `UID` | `x-pm-uid` header |
| `client_access_token` | `AccessToken` | `Authorization: Bearer` |
| `client_refresh_token` | `RefreshToken` | `POST /auth/v4/refresh` |
| `client_salted_key_pass` | **standard base64** of the 31 bytes of the key passphrase | decode → passphrase of the user keys |

Sequence:
1. Load the four values; decode `client_salted_key_pass` into 31 bytes.
2. `GET /core/v4/users` and `GET /core/v4/addresses` with the tokens.
3. Unlock user keys, then address keys (§6).
4. **Do not call `keys/salts`** (locked route).
5. On every refresh, immediately rewrite the tokens (rclone does it through `authHandler`, `rclone-protondrive.go:354-357`).

---

## Recommendation for a third-party Rust client

**Building blocks** (all MIT): `proton-srp` (`SRPAuth::with_pgp`, `generate_proofs`, `compare_server_proof`, `mailbox_password_hash`), `proton-crypto-account` (`Salts::salt_for_key`, `UserKeys::unlock`, `AddressKeys::unlock`), `proton-crypto-subtle` (AES-GCM of the fork payload). Their availability on crates.io and the choice of OpenPGP engine fall under the note on Rust crypto.

**Recommended order**

1. **Common foundation**: HTTP client with the headers of §2, typed error envelope (9001, 9002, 5003, 403 + `MissingScopes`), 401 → single refresh → replay, immediate persistence of the tokens; key unlocking from a key passphrase (§6). This foundation serves all three entry modes.
2. **Session resumption** (§13): it is the foundation plus a loader; it allows live tests without a password.
3. **Browser sign-in** (§8) as the first interactive flow. Reasons: it is the only flow of the official CLI and the one the code intends for third-party forks; the password never goes through our process; TOTP, security keys, SSO, two-password mode and CAPTCHA are handled by `account.proton.me`; about a hundred lines on top of the foundation. It works on a machine without a screen, since the URL can be opened elsewhere.
4. **SRP password sign-in** (§3 to §5) next, as the second path: state machine `password → (TOTP) → (second password) → salts → unlock`, versions 3 and 4 only, 9001 handled by variant A of §10.2, FIDO2-only and SSO redirected to the browser flow. The two flows have independent risks (acceptance of `external-drive` by the server for one, human verification for the other): having two doubles the chances on the first live test.

**Cross-cutting rules**

- Store a single JSON secret in the Secret Service: `UID`, `AccessToken`, `RefreshToken`, key passphrase (plus `UserID` and `Scopes`). This is the official CLI's choice; the key passphrase is equivalent to the unlocked keys and survives the addition of keys. Never the sign-in password.
- **The daemon is the sole owner of the session**; the CLI goes through it. Two processes that refresh the same token lose the session.
- Verify `ServerProof` and the modulus signature, with no option to disable them.
- No fabricated fingerprint, no automatic replay of authentication, clean stop on 9001 in a background task.
- Sign-out: `DELETE /auth/v4` then local erasure.
- Display the notice "third-party application not supported by Proton" before any credentials prompt and before opening the browser.
- Check for the presence of the `drive` scope after sign-in.

---

## Uncertainties

1. **Server acceptance of the browser flow for `external-drive`**: planned for by the published code, but not verifiable without an account. If the server refuses, the error only appears in the browser and the client times out after 10 min.
2. **Scopes of a forked session**: `drive` is present, `locked` is probably absent. Not verifiable.
3. **Correspondence between `x-pm-appversion` and `ChildClientID`**: the CLI sends `external-drive-sdkclijs@…` with `ChildClientID = external-drive`; the server rule is inferred.
4. **Session resumed under a different appversion**: nothing in `refs/` says whether a session is tied to the client identifier that created it. A session created by rclone may have been created under an identifier other than ours; a refusal at refresh would lose the session. A risk-free probe: an authenticated read request (for example `GET /auth/v4/scopes`) with our appversion **before** any refresh.
5. **Validity window of `keys/salts`** after login ("x minutes"): duration unknown.
6. **Lifetime** of access tokens, refresh tokens and inactive sessions: unknown.
7. **Number of attempts** for password and TOTP before lockout: absent from the code.
8. **Human verification URL**: `Details.WebUrl` is attested by the Rust mail client; the form `verify.proton.me/?methods=…&token=…` comes only from third-party implementations. The equivalence "challenge token solved in the browser = token to send back" rests on go-proton-api.
9. **Transport of device verification (9002)**: not found.
10. **Exact HTTP status** of a wrong password (8002) and of the other authentication errors: only the application codes are reliable.
11. **Password normalization** on the web side and the version fallback algorithm: in `@protontech/crypto`, absent from `refs/`.
12. **Prior unauthenticated session** (`POST /auth/v4/sessions`): done by the Windows client, the web client and muon, omitted by go-proton-api and the SDK modules. Its effect on triggering human verification is unknown.
13. **libsecret schema of `Bun.secrets`**: not visible; irrelevant, our schema is free.
14. **bcrypt truncation at 72 bytes**: a `proton-srp` vector has a 76-character password (`src/tests/srp.rs:108`); to be replayed if `proton-srp` is not used as is.
15. **Change of cryptographic model** announced for late 2026 / early 2027 (`refs/sdk/README.md:23-28`): its effect on account keys is not documented.
