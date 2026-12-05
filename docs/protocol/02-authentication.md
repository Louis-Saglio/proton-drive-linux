# Authentication, session and account keys

Two sign-in flows exist in official code [V]: **SRP with a password** (`auth/v4/info` →
`auth/v4` → `auth/v4/2fa` → salts → unlocking), used by the Windows client, go-proton-api and
rclone; and **sign-in through the browser** (a session "fork"), the only flow of the official CLI.
Both end with the same thing: a session (`UID`, `AccessToken`, `RefreshToken`) and the **key
passphrase** that unlocks the account's keys.

## Endpoints

Two families exist in the generated types [V] [`account/js/api-auth-types.ts`]
[`account/js/api-core-types.ts`]:

| Operation | `auth/v4` family | `core/v4/auth` family |
|---|---|---|
| SRP info | `POST auth/v4/info` | `POST core/v4/auth/info` |
| Authenticate | `POST auth/v4` | `POST core/v4/auth` |
| Second factor | `POST auth/v4/2fa` | `POST core/v4/auth/2fa` |
| Scopes | `GET auth/v4/scopes` | `GET core/v4/auth/scopes` |
| Refresh | `POST auth/v4/refresh` | `POST core/v4/auth/refresh` |
| Sign out | `DELETE auth/v4` | `DELETE core/v4/auth` |
| Unauthenticated session | `POST auth/v4/sessions` | |
| Session fork | `GET/POST auth/v4/sessions/forks`, `GET/DELETE auth/v4/sessions/forks/{selector}` | |

go-proton-api, the C# account module, the Windows client and Proton's Rust HTTP client `muon` use
`auth/v4` [V] [`go-proton-api/manager_auth.go:80-138`]
[`account/cs/Api/Authentication/AuthenticationApiClient.cs:20-92`].
The JS account module and the web client use `core/v4/auth` for info and authentication, and
`auth/v4` for the refresh and forks [V] [`account/js/accountApi.ts:98-169`].

## Password sign-in

### Sequence

1. *(Optional.)* `POST auth/v4/sessions` without a body gives an unauthenticated session whose
   headers then carry steps 2 and 4. The Windows client, the web client and `muon` do it;
   go-proton-api and the SDK account modules do not [V]
   [`windows-drive/…/Authentication/IAuthenticationApiClient.cs:9-18`].
2. `POST auth/v4/info` `{"Username": "<identifier>"}`.
3. Verify the signature of `Modulus`, compute `ClientEphemeral`, `ClientProof` and the expected
   server proof ([SRP computation](#srp-computation)).
4. `POST auth/v4` `{"Username", "ClientEphemeral", "ClientProof", "SRPSession"}`.
5. Compare `ServerProof` with the expected value in constant time; on mismatch, discard the
   tokens.
6. If the session lacks the `full` scope (or `2FA.Enabled ≠ 0`): [second factor](#second-factor).
7. If `PasswordMode == 2`: ask for the second password ([key passphrase](#key-passphrase)).
8. At once: `GET core/v4/keys/salts`, `GET core/v4/users`, `GET core/v4/addresses`. The salts route
   is open only for a while after a password sign-in.
9. Derive the key passphrase, unlock the primary user key to validate it, then the address keys
   ([unlock chain](#unlock-chain)).

[V] [`go-proton-api/manager_auth.go:35-73`]
[`account/cs/ProtonApiSession.cs:94-158`]
[`Proton-API-Bridge/common/user.go:87-143`].

### `POST auth/v4/info`

Body `{"Username": string}`; the `core` family also takes `Intent: "Proton" | "SSO" | "Auto"`.
Response [V] [`account/js/api-auth-types.ts:2064-2089`]
[`go-proton-api/manager_auth_types.go:3-14`]:

```json
{ "Code": 1000,
  "Modulus": "-----BEGIN PGP SIGNED MESSAGE-----…-----END PGP SIGNATURE-----",
  "ServerEphemeral": "<base64, 256 bytes>",
  "Version": 4,
  "Salt": "<base64, 10 bytes>",
  "SRPSession": "<hex>" }
```

An SSO account answers `{"SSOChallengeToken": "…"}` instead. Errors: 422 with 8100 (SSO account,
`Proton` requested), 8101 (the reverse), 5003; 400 with 2001 [V]
[`account/js/api-auth-types.ts:2092-2148`].

### `POST auth/v4`

```json
{ "Username": "<identifier>", "ClientEphemeral": "<base64, 256 bytes>",
  "ClientProof": "<base64, 256 bytes>", "SRPSession": "<from info>" }
```

Optional fields [V] [`account/js/api-auth-types.ts:682-787`]:
`TwoFactorCode` (a TOTP may be given here already), `FIDO2`, `PersistentCookies`, `Payload`
(anti-abuse fingerprints of the official clients; go-proton-api, the C# module and the Windows
client send none), `SSOResponseToken`, `ClientSecret`.

Response fields [V] [`account/js/api-auth-types.ts:2222-2283`]
[`go-proton-api/manager_auth_types.go:45-87`]:

| Field | Meaning |
|---|---|
| `UID` | session identifier (`x-pm-uid`) |
| `UserID` | user identifier |
| `AccessToken`, `RefreshToken` | absent if the session is in cookie mode |
| `TokenType` | `"Bearer"` |
| `ExpiresIn` | deprecated; no client relies on it |
| `Scopes` | session scopes (`Scope`, a string, is deprecated) |
| `ServerProof` | base64, to verify |
| `PasswordMode` | 1 = one password, 2 = two |
| `2FA` | `Enabled`: 0 none, 1 TOTP, 2 FIDO2, 3 both; `FIDO2.AuthenticationOptions`, `FIDO2.RegisteredKeys` |
| `TemporaryPassword` | 1 = the user must choose a new password |

The SRP session is single-use: after a failure, start again from `auth/v4/info` [V]
[`go-proton-api/…/backend/api_auth.go:45-51`] ("An SRP challenge can only be consumed once",
[`WebClients/…/authentication/interface.ts:91`]).

### SRP computation

A modified SRP-6a [V] [`go-srp/srp.go`] [`go-srp/hash.go`]
[`proton-crypto-rs/…/srp/core.rs:1-40`]:

- integers are **little-endian on 256 bytes** (2048 bits);
- `expand_hash(m) = SHA512(m‖0) ‖ SHA512(m‖1) ‖ SHA512(m‖2) ‖ SHA512(m‖3)` (256 bytes)
  [`go-srp/hash.go:55-66`];
- `bcrypt`: prefix `$2y$`, cost 10, 16-byte salt, output the 60-character string `$2y$10$` + 22
  salt characters + 31 hash characters; bcrypt's base64 alphabet `./A-Za-z0-9`, unpadded
  [`go-srp/hash.go:38-52`].

```
N   = LE(base64_decode(cleartext of Modulus))        # 256 bytes
g   = 2
B   = LE(base64_decode(ServerEphemeral))
s   = base64_decode(Salt)                            # 10 bytes
h   = bcrypt_2y_10(password_utf8, s ‖ "proton")      # 60 ASCII bytes
x   = LE(expand_hash(h ‖ N_bytes))
k   = LE(expand_hash(pad256(g) ‖ N_bytes)) mod N
a   = random, 1 < a < N−1;   A = g^a mod N
u   = LE(expand_hash(A_bytes ‖ B_bytes))             # u ≠ 0, else draw a again
S   = (B − k·g^x)^((a + u·x) mod (N−1)) mod N
M1  = expand_hash(A_bytes ‖ B_bytes ‖ S_bytes)       # ClientProof
M2  = expand_hash(A_bytes ‖ M1 ‖ S_bytes)            # expected ServerProof
```

Checks before computing [V] [`go-srp/srp.go:250-296`]
[`proton-crypto-rs/…/srp/core.rs:107-123`]: `N` is 2048 bits, `N mod 8 == 3`, a safe
prime, `2^((N−1)/2) ≡ −1 (mod N)`; `B` in `]1, N−1[`; `k` non-zero. The server proof is compared in
constant time [`proton-crypto-rs/…/srp/client.rs:22-67`]. The password is the UTF-8
bytes as typed, with no normalization [V] [`go-proton-api/manager_auth.go:41`]; [R] non-ASCII
passwords failed with 8002 in rclone (rclone #9207).

### Modulus

`Modulus` is a cleartext-signed PGP message whose text is the base64 of the 256 bytes of `N` [V]
[`go-srp/srp.go:69-93`]. It is verified with a key hard-coded in the clients
([`proton-crypto-rs/…/resources/server_public_key.asc:1-12`], identical to go-srp's
`modulusPubkey`): an Ed25519 v4 key with identity `proton@srp.modulus`. Reject data after the signed
message, a bad signature, or a decoded length other than 256 bytes [V]
[`proton-crypto-rs/…/srp/client.rs:313-323`].

### SRP versions

`Version` 0 to 4 [V] [`go-srp/hash.go:82-144`]: 4 and 3 hash
`bcrypt(password, Salt ‖ "proton") ‖ N`; 2 is 1 with a "cleaned" identifier (lowercase, without
`-`, `.`, `_`); 1 uses `hex(MD5(lowercase(identifier)))` as bcrypt salt; 0 hashes
`base64(SHA512(lowercase(identifier) ‖ password))` then as 1. 4 is current. The SDK modules handle
only salted versions (the C# FFI hard-codes 4,
[`dotnet-crypto/…/srp/client.rs:128-137`]); the web client signs in
with a fallback version and then migrates the account [V]
[`WebClients/…/authentication/loginWithFallback.ts:43-75`].

### Sign-in errors

8002 wrong credentials ([R] 422 in production, rclone #9207), 8100/8101 SSO, 9001 human
verification, 9002 device verification, 10002/10003 account deleted or disabled, 5001–5003
appversion, 2028 forbidden. See [error codes](01-api.md#error-codes).

## Second factor

- `2FA.Enabled` is a bit mask: 1 = TOTP, 2 = FIDO2 [V] [`go-proton-api/manager_auth_types.go:74-80`].
  The official clients also read the scopes: second factor pending while `full` is missing [V]
  [`windows-drive/…/Authentication/AuthenticationService.cs:479`].
- TOTP: `POST auth/v4/2fa` `{"TwoFactorCode": "123456"}` with the session of `auth/v4`; the code may
  also be a recovery code. Response `{"Code": 1000, "Scopes": ["full", …]}`; the tokens do not
  change [S] [V] [`go-proton-api/auth.go:9-13`]
  [`account/js/api-auth-types.ts:2381-2422`]. Wrong code: 422, ask again; 401
  with 8002: session invalidated, start over [V]
  [`WebClients/…/unauthApi/unAuthenticatedApi.ts:359-364`].
- FIDO2: `{"FIDO2": {AuthenticationOptions, ClientData, AuthenticatorData, Signature,
  CredentialID}}`, which needs a local WebAuthn stack [V]
  [`account/js/api-auth-types.ts:2389-2400`]. An account with FIDO2 only
  cannot complete the password flow; the browser flow handles it.

### Scopes

Seen: `full`, `loggedin`, `locked`, `password`, `drive`; example string
`full self organization payments keys paid nondelinquent mail calendar` [V]
[`account/js/api-auth-types.ts:1189`]. The Windows client refuses an account
whose session lacks `drive`: "Scopes are not refreshed without signing out and signing in again" [V]
[`windows-drive/…/Account/AccountService.cs:210-215`].
`GET auth/v4/scopes` → `{"Scopes": […]}` validates a stored session. A missing scope is a 403 with
`Details.MissingScopes`.

## Key passphrase

- `PasswordMode == 1`: the sign-in password also derives the key passphrase. `PasswordMode == 2`:
  the sign-in password serves SRP only, and a **second password** ("mailbox password") derives the
  key passphrase. A wrong second password shows up as a primary user key that does not unlock [V]
  [`Proton-API-Bridge/common/user.go:109-118`].
- `GET core/v4/keys/salts` → `{"KeySalts": [{"ID": "<key ID>", "KeySalt": "<base64, 16 bytes> |
  null"}]}` [V] [`go-proton-api/salt.go:9-21`]. A "Locked route"
  [`account/js/api-core-types.ts:1413-1417`]: usable for a few minutes after a
  password sign-in only, refused (403) on a forked or refreshed session [V]
  [`Proton-API-Bridge/common/keyring.go:42-45`] [R].
- Take the salt whose `ID` is the primary user key's [V] [`go-proton-api/salt_types.go:17-24`].
  The JS module takes the first of the list
  ([`account/js/auth.ts:103-104`]), which only works by chance.

Derivation [V] [`go-proton-api/salt_types.go:26-36`]
[`proton-crypto-rs/…/src/pmhash.rs:24-59`]:

```
h        = bcrypt_2y_10(password_utf8, base64_decode(KeySalt))   # 60 characters
key_pass = h[29..60]                                            # the last 31 characters
```

These 31 ASCII bytes are the OpenPGP passphrase of the user keys. Special cases: an account
without a salt (`KeySalt` null, old accounts) uses the raw password in the web client [V]
[`WebClients/…/authentication/unlockKey.ts:16-17`]; SSO accounts unlock their
keys with a device secret or a backup password; `TemporaryPassword == 1` or an account without
keys needs a password change or key creation, done on the web.

## Unlock chain

### User keys

`GET core/v4/users` → `{"User": {…}}` [V] [`go-proton-api/user.go:15-27`]: `ID`, `Name`,
`Email`, `Type`, `Private`, `Delinquent` (≥ 3: unpaid), `MaxSpace`, `UsedSpace`,
`ProductUsedSpace.Drive`, `Flags`, `Keys[]`. A key: `ID`, `Version`, `PrivateKey` (armored),
`Primary`, `Active`, `RecoverySecret`, `RecoverySecretSignature`
[`account/js/api-core-types.ts:8051-8078`].

- Unlock with the key passphrase. **Never unlock an inactive key** (`Active == 0`): "kept for
  reactivation only, they are not trusted, and should not be unlocked"
  [`account/js/api-core-types.ts:8066-8070`].
- Primary key: the first in the list, or the first with `Primary == 1` [V]
  [`go-proton-api/keyring.go:126-134`]. Another key that fails is ignored; if the primary fails,
  the key passphrase is wrong.

### Address keys

`GET core/v4/addresses` (`Page`, `PageSize`) → `{"Addresses": […]}` [V]
[`go-proton-api/address.go:12-28`]: `ID`, `Email`, `Status` (0 disabled, 1 active, 2 being
deleted), `Type`, `Order`, `Keys[]`. An address key: `ID`, `Version`, `PrivateKey`, `Token`,
`Signature`, `Activation` (deprecated), `Primary`, `Active`, `Flags`.

For each active address key [V] [`go-proton-api/keyring.go:180-221`]
[`proton-crypto-rs/…/keys/address_keys.rs:312-367`]:

1. With `Token` and `Signature`: decrypt `Token` (armored message) with the user keys; verify
   `Signature`, a detached signature of the plaintext token, with the user public keys — **a
   verification failure rejects the key**; the plaintext (64 hexadecimal characters) is the
   passphrase of `PrivateKey`.
2. Without `Token` (old format): the passphrase is the key passphrase.
3. A token without a signature belongs to an organization key; out of scope here.

`Flags` bits: 1 not compromised (may verify), 2 not obsolete (may encrypt), 4 no email encryption,
8 no email signing [V] [`proton-crypto-rs/…/src/constants.rs:1-4`]. OpenPGP v6
address keys are reserved for mail [V]
[`proton-crypto-rs/…/keys/address_keys.rs:121-132`]; [R] a post-quantum
primary address key "cannot be used yet in Drive" (thread 53609).

### What Drive uses

- Primary address: the first in the list (go-proton-api sorts by `Order`). It signs the creation
  of a volume [V] [`account/js/addresses.ts:221-227`].
- On an existing share, sign with the primary key of the **share's** address
  ([signing address](04-nodes-and-keys.md#signing-address)).
- Disabled addresses still decrypt old shares: the SDK loads the keys of every address whatever
  its `Status` [V] [`account/js/addresses.ts:52-65`].
- Another user's public keys: `GET core/v4/keys/all?Email=…&InternalOnly=1`; 33102/33103 =
  unknown or external address [V] [`account/js/accountApi.ts:7-8`] [`account/js/accountApi.ts:248-267`].

## Session

### Refresh

`POST auth/v4/refresh` with `x-pm-uid` [V] [`account/js/apiClient.ts:128-166`]:

```json
{ "ResponseType": "token", "GrantType": "refresh_token", "RefreshToken": "<current token>" }
```

- `UID` in the body is deprecated but is what go-proton-api sends, without the header [V]
  [`go-proton-api/manager_auth.go:109-138`]. `RedirectURI` is optional. `muon` sends no
  `Authorization` on the refresh; the SDK modules send the old one.
- Response: `AccessToken`, a **new** `RefreshToken`, `UID` (unchanged), `Scopes`, `TokenType`,
  `RefreshCounter` [V] [`account/js/api-auth-types.ts:2517-2546`].
- **Refresh tokens rotate and are single-use**: replaying a consumed one loses the session (400,
  10013). Two sessions derived from the same refresh token log each other out [R] (rclone #9880).
  Every official client allows a single refresh at a time; a request that got a 401 with a token
  already replaced replays with the new one [V]
  [`account/js/apiClient.ts:111-126`]
  [`account/cs/Authentication/TokenCredential.cs:38-95`].

Outcome of a refresh [V] [`WebClients/…/helpers/refreshHandlers.ts:39-47`]
[`go-proton-api/client.go:183-203`]:

| Status | Meaning |
|---|---|
| 200 | persist the new pair before any other request |
| 400, 401, 422 (incl. 10013) | session lost: sign in again |
| 409, 429, 5xx, network | keep the tokens, retry later |

### Expiry

`ExpiresIn` is deprecated and no client refreshes ahead of time: **401 → refresh → replay once** [V]
[`go-proton-api/client.go:142-151`]. No refresh on a 401 from the authentication routes themselves
[`account/js/apiClient.ts:183-200`], nor on a 401 with 10002 or 10003 (account
deleted or disabled)
[`account/cs/Authentication/AuthorizationHandler.cs:37-42`].
[R] Access tokens live about 25 minutes (rclone #9880). Session revocation and password changes
have no dedicated event: they show up as a 401 followed by a failed refresh.

### Revocation

`DELETE auth/v4` revokes the current session [V] [`go-proton-api/auth.go:15-19`];
`GET auth/v4/sessions` lists sessions (`UID`, `ClientID`, `LocalizedClientName`, `CreateTime`,
`Revocable`), `DELETE auth/v4/sessions/{uid}` and `DELETE auth/v4/sessions` revoke them
[`go-proton-api/auth.go:21-45`]. The official CLI does not revoke on logout, it only clears its
keyring [V] [`cli/credentials/credentials.ts:91-98`].

### Resuming a stored session

The go-proton-api/rclone format stores `client_uid` (the session `UID`), `client_access_token`,
`client_refresh_token` and `client_salted_key_pass` (standard base64 of the 31 bytes of the key
passphrase) [V] [`rclone/protondrive.go:317-357`] [`Proton-API-Bridge/common/config.go:38-43`].
Resuming reads `core/v4/users` and `core/v4/addresses` and unlocks the keys; `keys/salts` is not
available on such a session. The official CLI stores, in the system keyring, a JSON
`{cachePassword, userKeyPassword, session: {uid, accessToken, refreshToken}, telemetryEnabled}`:
the key passphrase, never the password [V] [`cli/credentials/interface.ts:5-13`].

## Browser sign-in (session fork)

Client side [V] [`account/js/auth.ts:113-176`]
[`account/js/authWeb.ts:1-65`]:

1. `GET auth/v4/sessions/forks` without authentication → `{"Selector": "<≈20 characters>",
   "UserCode": "<8 characters>"}` (`UserCode`: Crockford base32, uppercase, without I, L, O, U).
2. Draw 32 random bytes: an AES key that never leaves the client.
3. Payload `0:{UserCode}:{base64(key)}:{clientId}`, URL
   `https://account.proton.me/desktop/login?app=drive&pv=3#payload={urlencoded payload}`; the
   payload is in the fragment, never sent to the web server.
4. Poll `GET auth/v4/sessions/forks/{Selector}` (unauthenticated) every 5 s for at most 10 min:
   422 = not validated yet; 200 = `{"Payload", "UID", "AccessToken", "RefreshToken", "UserID",
   "Scopes", "LocalID", "TokenType"}`.
5. `Payload`: base64 of `nonce (12 bytes) ‖ ciphertext ‖ tag (16 bytes)`, AES-256-GCM, associated
   data the ASCII bytes `fork`. Plaintext: `{"type": "default", "keyPassword": "<key
   passphrase>"}` [V] [`WebClients/…/fork/blob.ts:7-17`].

A fork can be retrieved only once; `DELETE auth/v4/sessions/forks/{Selector}` cancels it [V]
[`account/js/api-auth-types.ts:126-137`]. On the web side, the page requires
that the client identifier contain the product name, handles password, second factor, security
keys, SSO, second password and CAPTCHA, shows a "Confirm sign in" page, then creates an
**independent** child session (`POST auth/v4/sessions/forks` with `ChildClientID`,
`Independent: 1`) [V]
[`WebClients/…/fork/handleDesktopFork.ts:25-93`]. The
official CLI uses `cli-drive` as client ID and `external-drive` "for 3p forks" [V]
[`cli/config.ts:32`] [`cli/config.ts:74`]. [S] Server acceptance of `external-drive` is not verified.

## Human verification (9001)

A 422 [V] [`go-proton-api/hv.go:11-39`]
[`windows-drive/…/HumanVerification/HumanVerificationHandler.cs:17-47`]:

```json
{ "Code": 9001, "Error": "For security reasons, please complete CAPTCHA…",
  "Details": { "HumanVerificationToken": "<challenge token>",
               "HumanVerificationMethods": ["captcha", "email", "sms"],
               "Title": "…", "Description": "…", "Direct": 1,
               "WebUrl": "<verification page>", "ExpiresAt": 1790000000 } }
```

The methods are an open set (`captcha`, `email`, `sms`, `payment`, `invite`, `coupon`,
`ownership-email`, `ownership-sms`). Two official ways to answer:

- **Verification page, then replay with the challenge token** (go-proton-api): the user solves the
  challenge in a browser (`Details.WebUrl`, read by Proton's Rust mail client
  [`proton-clients/…/verification/notifier.rs:31-79`];
  third parties build `https://verify.proton.me/?methods=<methods>&token=<token>`
  [`proton-sdk-rs/…/src/api.rs:66`]), then the sign-in restarts from
  `auth/v4/info` and `POST auth/v4` carries `x-pm-human-verification-token: <token>` and
  `x-pm-human-verification-token-type: <comma-joined methods>` [V]
  [`go-proton-api/manager_auth.go:35-56`] [`go-proton-api/manager_auth.go:140-141`].
- **Embedded CAPTCHA** (web, Windows): load `core/v4/captcha?Token=<token>&ForceWebMessaging=1`
  in a web view, receive a new token in a `pm_captcha` message, replay the same request with type
  `captcha` [V] [`WebClients/…/humanVerification/Captcha.tsx:9-57`].

A rejected token yields 12087. [R] Anti-abuse may require verification especially behind a VPN
(thread 53609), and rclone could never present it (rclone #9397).

**Device verification (9002)** is a proof of work (ECDLP or Argon2, 10 s at most) whose solvers are
published [V] [`proton-crypto-rs/…/src/lib.rs:1-62`]
[`go-srp/challenge.go:33-127`]; how the challenge and its solution travel is not in any code read.

## Test vectors

| Source | Content |
|---|---|
| [`proton-crypto-rs/…/tests/srp.rs:32-192`] | 11 + 2 complete SRP instances (client secret, A, M1, M2); the client secret is injected through a test-only field, so not through the public API |
| [`proton-crypto-rs/…/tests/pmhash.rs:37-105`] | key passphrase (`password` + `imK9IHsRcA2Zsv+yROZgbw==` → `$2y$10$gkI7GFqPa.0Xqt8wPMXeZuQ.Gd9rSsqE0xQ8Qcf0Q9ckInb4hIzOu`) and `x` for versions 0 to 4 |
| [`proton-crypto-rs/…/tests/pgp_modulus.rs:3-24`] | modulus signature valid, then tampered |
| [`dotnet-crypto/…/data/srp`] | a full exchange as files: identifier `Test`, signed modulus, verifier, ephemerals, proofs; password `Password\n密碼\n👍\r\n` with salt `JfLvsiBB+sw1BlhfsyNn3g==` |
| [`proton-crypto-rs/…/tests/keys.rs:15-143`] | locked user key + salt `6bIzN4A8bOwmsiEuCPj74g==` + `password` → unlocks; address keys with and without `Token` |
| [`go-srp/srp_test.go:34-53`] | a modulus genuinely signed by Proton, with a server ephemeral and proofs |

A test server can use the SRP **server** side of `proton-srp` (`ServerInteraction`,
[`proton-crypto-rs/…/examples/srp_round_trip.rs:12-71`]) with go-srp's test modulus,
genuinely signed by Proton's key: the client keeps its production signature check on.

<!-- links -->
[`Proton-API-Bridge/common/config.go:38-43`]: https://github.com/henrybear327/Proton-API-Bridge/blob/4ab06a053b2034ea9e3cbe6664620adcc384882d/common/config.go#L38-L43
[`Proton-API-Bridge/common/keyring.go:42-45`]: https://github.com/henrybear327/Proton-API-Bridge/blob/4ab06a053b2034ea9e3cbe6664620adcc384882d/common/keyring.go#L42-L45
[`Proton-API-Bridge/common/user.go:109-118`]: https://github.com/henrybear327/Proton-API-Bridge/blob/4ab06a053b2034ea9e3cbe6664620adcc384882d/common/user.go#L109-L118
[`Proton-API-Bridge/common/user.go:87-143`]: https://github.com/henrybear327/Proton-API-Bridge/blob/4ab06a053b2034ea9e3cbe6664620adcc384882d/common/user.go#L87-L143
[`WebClients/…/authentication/interface.ts:91`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/authentication/interface.ts#L91
[`WebClients/…/authentication/loginWithFallback.ts:43-75`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/authentication/loginWithFallback.ts#L43-L75
[`WebClients/…/authentication/unlockKey.ts:16-17`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/authentication/unlockKey.ts#L16-L17
[`WebClients/…/fork/blob.ts:7-17`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/authentication/fork/blob.ts#L7-L17
[`WebClients/…/fork/handleDesktopFork.ts:25-93`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/applications/account/src/app/public-app/fork/handleDesktopFork.ts#L25-L93
[`WebClients/…/helpers/refreshHandlers.ts:39-47`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/api/helpers/refreshHandlers.ts#L39-L47
[`WebClients/…/humanVerification/Captcha.tsx:9-57`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/components/containers/api/humanVerification/Captcha.tsx#L9-L57
[`WebClients/…/unauthApi/unAuthenticatedApi.ts:359-364`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/unauthApi/unAuthenticatedApi.ts#L359-L364
[`account/cs/Api/Authentication/AuthenticationApiClient.cs:20-92`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Authentication/AuthenticationApiClient.cs#L20-L92
[`account/cs/Authentication/AuthorizationHandler.cs:37-42`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/cs/src/Proton.Drive.Sdk.Account/Authentication/AuthorizationHandler.cs#L37-L42
[`account/cs/Authentication/TokenCredential.cs:38-95`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/cs/src/Proton.Drive.Sdk.Account/Authentication/TokenCredential.cs#L38-L95
[`account/cs/ProtonApiSession.cs:94-158`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/cs/src/Proton.Drive.Sdk.Account/ProtonApiSession.cs#L94-L158
[`account/js/accountApi.ts:248-267`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/accountApi.ts#L248-L267
[`account/js/accountApi.ts:7-8`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/accountApi.ts#L7-L8
[`account/js/accountApi.ts:98-169`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/accountApi.ts#L98-L169
[`account/js/addresses.ts:221-227`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/addresses.ts#L221-L227
[`account/js/addresses.ts:52-65`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/addresses.ts#L52-L65
[`account/js/api-auth-types.ts`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts
[`account/js/api-auth-types.ts:1189`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L1189
[`account/js/api-auth-types.ts:126-137`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L126-L137
[`account/js/api-auth-types.ts:2064-2089`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2064-L2089
[`account/js/api-auth-types.ts:2092-2148`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2092-L2148
[`account/js/api-auth-types.ts:2222-2283`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2222-L2283
[`account/js/api-auth-types.ts:2381-2422`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2381-L2422
[`account/js/api-auth-types.ts:2389-2400`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2389-L2400
[`account/js/api-auth-types.ts:2517-2546`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L2517-L2546
[`account/js/api-auth-types.ts:682-787`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-auth-types.ts#L682-L787
[`account/js/api-core-types.ts`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-core-types.ts
[`account/js/api-core-types.ts:1413-1417`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-core-types.ts#L1413-L1417
[`account/js/api-core-types.ts:8051-8078`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-core-types.ts#L8051-L8078
[`account/js/api-core-types.ts:8066-8070`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/api-core-types.ts#L8066-L8070
[`account/js/apiClient.ts:111-126`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/apiClient.ts#L111-L126
[`account/js/apiClient.ts:128-166`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/apiClient.ts#L128-L166
[`account/js/apiClient.ts:183-200`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/apiClient.ts#L183-L200
[`account/js/auth.ts:103-104`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/auth.ts#L103-L104
[`account/js/auth.ts:113-176`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/auth.ts#L113-L176
[`account/js/authWeb.ts:1-65`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/incubating/account/js/src/authWeb.ts#L1-L65
[`cli/config.ts:32`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/config.ts#L32
[`cli/config.ts:74`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/config.ts#L74
[`cli/credentials/credentials.ts:91-98`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/credentials/credentials.ts#L91-L98
[`cli/credentials/interface.ts:5-13`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/cli/src/credentials/interface.ts#L5-L13
[`dotnet-crypto/…/data/srp`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/tests/data/srp
[`dotnet-crypto/…/srp/client.rs:128-137`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/src/rust/proton-crypto-ffi/src/srp/client.rs#L128-L137
[`go-proton-api/address.go:12-28`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/address.go#L12-L28
[`go-proton-api/auth.go:15-19`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/auth.go#L15-L19
[`go-proton-api/auth.go:21-45`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/auth.go#L21-L45
[`go-proton-api/auth.go:9-13`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/auth.go#L9-L13
[`go-proton-api/client.go:142-151`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/client.go#L142-L151
[`go-proton-api/client.go:183-203`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/client.go#L183-L203
[`go-proton-api/hv.go:11-39`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/hv.go#L11-L39
[`go-proton-api/keyring.go:126-134`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/keyring.go#L126-L134
[`go-proton-api/keyring.go:180-221`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/keyring.go#L180-L221
[`go-proton-api/manager_auth.go:109-138`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L109-L138
[`go-proton-api/manager_auth.go:140-141`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L140-L141
[`go-proton-api/manager_auth.go:35-56`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L35-L56
[`go-proton-api/manager_auth.go:35-73`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L35-L73
[`go-proton-api/manager_auth.go:41`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L41
[`go-proton-api/manager_auth.go:80-138`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth.go#L80-L138
[`go-proton-api/manager_auth_types.go:3-14`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth_types.go#L3-L14
[`go-proton-api/manager_auth_types.go:45-87`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth_types.go#L45-L87
[`go-proton-api/manager_auth_types.go:74-80`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/manager_auth_types.go#L74-L80
[`go-proton-api/salt.go:9-21`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/salt.go#L9-L21
[`go-proton-api/salt_types.go:17-24`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/salt_types.go#L17-L24
[`go-proton-api/salt_types.go:26-36`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/salt_types.go#L26-L36
[`go-proton-api/user.go:15-27`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/user.go#L15-L27
[`go-proton-api/…/backend/api_auth.go:45-51`]: https://github.com/ProtonMail/go-proton-api/blob/79fbe0626d9b737a5a2b447e1f66e4bee4717763/server/backend/api_auth.go#L45-L51
[`go-srp/challenge.go:33-127`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/challenge.go#L33-L127
[`go-srp/hash.go`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/hash.go
[`go-srp/hash.go:38-52`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/hash.go#L38-L52
[`go-srp/hash.go:55-66`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/hash.go#L55-L66
[`go-srp/hash.go:82-144`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/hash.go#L82-L144
[`go-srp/srp.go`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/srp.go
[`go-srp/srp.go:250-296`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/srp.go#L250-L296
[`go-srp/srp.go:69-93`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/srp.go#L69-L93
[`go-srp/srp_test.go:34-53`]: https://github.com/ProtonMail/go-srp/blob/d323688777afbb6265d8bc4a51419991a24630ca/srp_test.go#L34-L53
[`proton-clients/…/verification/notifier.rs:31-79`]: https://github.com/ProtonMail/clients/blob/2ecb794dbc221384dc6d88840965ac144db301ad/project/mail/rust/api/mail-api-session/src/verification/notifier.rs#L31-L79
[`proton-crypto-rs/…/examples/srp_round_trip.rs:12-71`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/examples/srp_round_trip.rs#L12-L71
[`proton-crypto-rs/…/keys/address_keys.rs:121-132`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-crypto-account/src/keys/address_keys.rs#L121-L132
[`proton-crypto-rs/…/keys/address_keys.rs:312-367`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-crypto-account/src/keys/address_keys.rs#L312-L367
[`proton-crypto-rs/…/resources/server_public_key.asc:1-12`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/resources/server_public_key.asc#L1-L12
[`proton-crypto-rs/…/src/constants.rs:1-4`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-crypto-account/src/constants.rs#L1-L4
[`proton-crypto-rs/…/src/lib.rs:1-62`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-device-verification/src/lib.rs#L1-L62
[`proton-crypto-rs/…/src/pmhash.rs:24-59`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/pmhash.rs#L24-L59
[`proton-crypto-rs/…/srp/client.rs:22-67`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/srp/client.rs#L22-L67
[`proton-crypto-rs/…/srp/client.rs:313-323`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/srp/client.rs#L313-L323
[`proton-crypto-rs/…/srp/core.rs:1-40`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/srp/core.rs#L1-L40
[`proton-crypto-rs/…/srp/core.rs:107-123`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/srp/core.rs#L107-L123
[`proton-crypto-rs/…/tests/keys.rs:15-143`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-crypto-account/tests/keys.rs#L15-L143
[`proton-crypto-rs/…/tests/pgp_modulus.rs:3-24`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/tests/pgp_modulus.rs#L3-L24
[`proton-crypto-rs/…/tests/pmhash.rs:37-105`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/tests/pmhash.rs#L37-L105
[`proton-crypto-rs/…/tests/srp.rs:32-192`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-srp/src/tests/srp.rs#L32-L192
[`proton-sdk-rs/…/src/api.rs:66`]: https://github.com/narrrl/proton-sdk-rs/blob/0e8db2d8e8e8aab5cb9e22c3cfc057d385b1fec7/crates/proton-sdk/src/api.rs#L66
[`rclone/protondrive.go:317-357`]: https://github.com/rclone/rclone/blob/33e9251b5222bbb045f69c1797b45f41960819fe/backend/protondrive/protondrive.go#L317-L357
[`windows-drive/…/Account/AccountService.cs:210-215`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Agent/Account/AccountService.cs#L210-L215
[`windows-drive/…/Authentication/AuthenticationService.cs:479`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Authentication/AuthenticationService.cs#L479
[`windows-drive/…/Authentication/IAuthenticationApiClient.cs:9-18`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Authentication/IAuthenticationApiClient.cs#L9-L18
[`windows-drive/…/HumanVerification/HumanVerificationHandler.cs:17-47`]: https://github.com/ProtonDriveApps/windows-drive/blob/123f65d8aa2338ee2649e4e3d21b8beb8429eb2a/sync/cs/src/Proton.Drive.Shared/HumanVerification/HumanVerificationHandler.cs#L17-L47
