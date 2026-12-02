# 08 — go-proton-api (and its fake server), Proton-API-Bridge, rclone `protondrive` backend

- **Subject**: what the following are worth for our Rust sync client: (1) the Go fake Proton server shipped in `go-proton-api/server`, (2) the `go-proton-api` client itself, (3) `Proton-API-Bridge`, (4) the rclone `protondrive` backend, and (5) what all of this tells us about the checks made by the real server.
- **Date**: 2026-11-27 (web sources consulted during the night of 27 to 28 Nov).
- **Commits studied** (paths relative to `refs/`):
  - `go-proton-api` `79fbe062` (2026-11-02) — Proton upstream (Bridge team);
  - `Proton-API-Bridge` `4ab06a05` (2025-01-27) — original repository `henrybear327`;
  - clones added for this note:
    - `henrybear327-go-proton-api` `9ee38cb0` (branch `dev_2025_01_27`, 2025-01-27): this is the fork that `Proton-API-Bridge` actually builds (`Proton-API-Bridge/go.mod:40`);
    - `rclone-go-proton-api` `4e6ddcf7` (2026-08-01) and `rclone-Proton-API-Bridge` `9d772d08` (2026-08-01): the forks maintained by rclone since January 2026;
    - `rclone-protondrive.go`: `backend/protondrive/protondrive.go` from rclone `master` (last commit of the directory: 2026-08-29);
  - comparison baseline: `sdk` (official Proton Drive SDK), `go-srp`, `gopenpgp`, `WebClients`.
- **Legend**: **[V]** verified in the code (path:line); **[R]** reported by a third party (forum, issue, changelog) and not verified by me; **[S]** assumed or deduced.
- `git log` was denied to me: the commit dates come from GitHub's `commits/….atom` feeds and from `.git/packed-refs`. Nothing was compiled or run.

## 0. The essentials

1. **The Go fake server has no Drive routes.** It covers SRP authentication, sessions, users, addresses, keys and salts, `core/v4` events, and all of Mail. `grep -i drive` on `go-proton-api/server/`: zero results **[V]**. It can serve as an independent oracle for "SRP login + key unlocking", and for nothing else.
2. **It is not faithful in form.** No `"Code": 1000` in the responses, 401 with no body for a wrong password, no 2FA, no human verification, no scopes, RSA 2048 keys, same salt for SRP and for the keys. A strict client (the official SDK is one) does not work against it without adaptation (§1.9).
3. **The Drive code of upstream `go-proton-api` has been frozen since February 2023** and only calls the `/drive/shares/{shareID}/…` routes, marked `@deprecated` in the SDK types. Nothing to take from it for the current protocol; a lot to take from it for the HTTP mechanics (§2.1).
4. **`henrybear327/Proton-API-Bridge` is abandoned** (last commit 2025-01-27). **rclone forked both libraries on 2026-01-27** and actively maintains them; the backend went from "deprecated" back to T4 in May 2026 **[R]**.
5. **rclone only works in 2026 thanks to a server-side exemption.** It still does not send the block verification token (`rclone-go-proton-api/block_types.go:26-31` **[V]**); a Proton engineer wrote that this check has been mandatory since early 2024 and that rclone is exempted from it "temporarily" **[R]**. Our client, with its own `x-pm-appversion`, must not count on any exemption.
6. **Proton published its rules for third-party clients on the rclone forum** (thread 53609, March to September 2026): format of `x-pm-appversion`, host `drive-api.proton.me`, event polling at most every 30 s, removal of the `/drive/shares/{shareID}/…` routes within 6 to 12 months from 2026-09-16, and the cryptographic format of new files (§4.2).
7. **Two breaking changes are announced**: since June 2026 all official clients create files with a PKESK v6 content key packet and SEIPDv2 AES-GCM blocks, and a revision in the wrong format is rejected; a new "mostly symmetric" cryptographic model is to follow, already visible in the SDK types (`CommitRevisionCryptoV2Dto`, `/drive/v3/…` routes) **[V]**.
8. **A new client identifier can trigger a CAPTCHA right at login** (code 9001): this happened to rclone when it changed its identifier in May 2026 **[R]**. Direct risk for the first live test.

## 1. The fake server `go-proton-api/server/`

### 1.1 Structure

- `server.Server` wraps a gin router, an `httptest.Server` and an in-memory `backend.Backend` (`go-proton-api/server/server.go:26-64`).
- The backend is a set of maps protected by a `sync.RWMutex`: accounts, messages, attachments, labels, updates (events), SRP sessions in progress (`server/backend/backend.go:22-55`).
- Middlewares applied to all routes, in order: recovery (500 JSON `{Code, Error, Details}`), gin logger, `logCalls`, `handleOffline`, then `requireValidAppVersion`, `setSessionCookie`, `applyStatusHooks`, `applyRateLimit` (`server/server_builder.go:62-68` and `98-103`, `server/router.go:21-27`).
- Authenticated routes require `x-pm-uid` and `Authorization: Bearer <token>`; otherwise, 401 with no body (`server/router.go:292-316`).

### 1.2 Implemented routes (full list, `server/router.go`)

| Group | Routes | Auth | Lines |
|---|---|---|---|
| Flags | `GET /feature/v2/frontend` | no | 30 |
| `core/v4` | `GET /domains/available` ; `POST /reports/bug`, `POST /reports/bug/attachments` | no | 35-41 |
| `core/v4` | `GET /users` | yes | 47 |
| `core/v4` | `GET /addresses`, `GET /addresses/:id`, `DELETE /addresses/:id`, `PUT /addresses/:id/enable`, `PUT /addresses/:id/disable`, `PUT /addresses/order` | yes | 51-56 |
| `core/v4` | `GET/POST /labels`, `PUT/DELETE /labels/:id` | yes | 60-63 |
| `core/v4` | `GET /keys?Email=…` (public keys), `GET /keys/salts` | yes | 67-68 |
| `core/v4` | `GET /events/latest`, `GET /events/:eventID` | yes | 72-73 |
| `core/v4` | `GET /settings`, `PUT /settings/telemetry`, `PUT /settings/crashreports` | yes | 76-78 |
| `mail/v4` | settings, messages (list, import, drafts, send, labels, read/unread, deletion, counting), attachments | yes | 84-115 |
| `contacts/v4` | `GET`, `POST`, `GET/PUT /:id`, `GET /emails` | yes | 118-124 |
| `data/v1` | `POST /stats`, `POST /stats/multiple`, `POST /metrics` | yes | 127-134 |
| `auth/v4` | `POST ""` (login), `POST /info`, `POST /refresh` | no | 138-140 |
| `auth/v4` | `DELETE ""` (logout), `GET/DELETE /sessions`, `DELETE /sessions/:uid` | yes | 144-149 |
| Tests | `GET /tests/ping` | no | 156 |
| Quark | `GET /internal/quark/:command` (account creation over HTTP, see §1.5) | no | 161 |
| Proxy | `ANY /proxy/*path` to `proxyOrigin` | no | 166 |

Missing: everything under `/drive/…`, `POST /auth/v4/2fa`, `GET /auth/v4/modulus`, `GET /core/v4/keys/all`, `GET /core/v5/events/…` (the one the SDK calls, `sdk/client/js/src/internal/events/apiService.ts:45`), everything related to subscriptions.

Beware of `/proxy`: its default origin is `proton.DefaultHostURL`, that is `https://mail.proton.me/api` (`server/server_builder.go:43`, `manager_builder.go:13`). Calling it amounts to contacting the real API. Our tests must never use `GetProxyURL()`.

### 1.3 SRP emulation

- **Account creation** (`server/backend/backend.go:123-156`): random 16-byte salt; `srp.NewAuthForVerifier(password, modulus, salt)` then `GenerateVerifier(2048)`; the account stores `salt` and `verifier` in clear (`server/backend/account.go:22-23`).
- **Modulus**: `modulus.asc` and `modulus.sig` are embedded and recombined into a cleartext signed message (`server/backend/modulus.go:9-24`). `srp.NewServerFromSigned` verifies this signature against the modulus public key hardcoded in go-srp (`go-srp/server.go:89-100`, `go-srp/srp.go:66-89`). It is therefore a real modulus signed by Proton: our client can keep its production signature verification enabled during the test.
- **`POST /auth/v4/info`** (`server/auth.go:14-31`, `server/backend/api_auth.go:12-40`): creates an `srp.Server`, calls `GenerateChallenge()`, stores the SRP server in `b.srp[session]` under a UUID, and replies `{Version: 4, Modulus, ServerEphemeral, Salt, SRPSession}`. Unknown user: 401 with no body.
- **`POST /auth/v4`** (`server/auth.go:33-62`, `api_auth.go:42-65`): finds the SRP session, deletes it (single use), calls `server.VerifyProofs(clientEphemeral, clientProof)`; on failure, 401 with no body; on success, returns `ServerProof` in base64 with `UID`, `AccessToken`, `RefreshToken` (three UUIDs), `UserID`, `PasswordMode: 1` (`server/backend/types.go:54-65`).
- The server proof is computed by go-srp: `expandHash(A ‖ M1 ‖ K)` (`go-srp/server.go:187-191`).
- `Version: 4` makes the client take the bcrypt branch with `salt ‖ "proton"` (`go-srp/hash.go:86-118`). The username does not enter into the hash.
- The account lookup is done on the exact `acc.username` (`server/backend/backend.go:636-644`): you must log in with `alice`, not with `alice@proton.local`.

### 1.4 Sessions, refresh, 2FA

- Access token lifetime: one hour by default (`server/server_builder.go:53`), adjustable with `Server.SetAuthLife` (`server/server.go:232-234`).
- On expiry, `withAccAuth` replaces the session with one that has no access token but keeps the same refresh token; the request gets 401 (`server/backend/backend.go:656-671`).
- **`POST /auth/v4/refresh`** reads only `UID` and `RefreshToken`; it issues a new token pair under the same `UID` (rotation), and replies 422 with no body if the refresh token is wrong or the session is unknown (`server/auth.go:64-80`, `api_auth.go:67-88`).
- `Server.RevokeUser(userID)` deletes all sessions: 401, then refresh gives 422, which triggers the Go client's "deauth" (`server/server.go:244-257`, test `auth_test.go:147-189`).
- **No 2FA**: there is no `/auth/v4/2fa` route, and `toAuth` fills in neither `2FA` nor `Scope` (`server/backend/types.go:54-65`). **No two-password mode**, **no human verification** (code 9001 appears nowhere in `server/`).

### 1.5 Accounts and keys

- `Server.CreateUser(username, password)` creates the account, then an address `username@<domain>` with its key (`server/server.go:109-121`). Default domain: `proton.local` (`server/server_builder.go:41`).
- **User key**: `GenerateKey(username, username, passphrase, "rsa", 2048)`, where `GenerateKey` is `helper.GenerateKey` from gopenpgp v2 (`server/backend/crypto.go:9`, `backend.go:145`). The passphrase is made of the last 31 bytes of `srp.MailboxPassword(password, salt)`, that is bcrypt (`server/backend/crypto.go:11-18`), exactly the client-side computation of `Salts.SaltForKey` (`salt_types.go:17-37`).
- **Address key**: a random token of 32 raw bytes (`crypto.RandomToken(32)`, `gopenpgp/crypto/sessionkey.go:99-106`), an RSA 2048 key locked by this token, the token encrypted to the user key and signed with a detached signature by it; all of it exposed in `Token` and `Signature` (`server/backend/backend.go:300-336`, `crypto.go:20-42`, `address.go:33-52`).
- `GET /core/v4/keys/salts` returns, for each user key, the account salt, that is, the same one as for SRP (`server/backend/api.go:49-60`).
- Fast variant reserved for Go tests: `backend.GenerateKey = backend.FastGenerateKey` reuses a single RSA 1024 key for everything (`server/backend/crypto_fast.go:7-25`, `server/init_test.go:5-7`). To be avoided for us: RSA 1024 is rejected by the default policies of several OpenPGP libraries **[S]**.
- Another way to create an account, over HTTP and without authentication: `GET /internal/quark/user:create?strInput=--name alice --password secret --gen-keys rsa2048` (`server/quark.go:14-51`, `server/backend/quark.go:50-93`). `strInput` is split on spaces, so no password containing a space. The `x-pm-appversion` header is still required.

### 1.6 Rate limits and injectable faults

| Mechanism | API | Effect | Reference |
|---|---|---|---|
| Rate limit | `server.WithRateLimit(limit, window)` | global counter (neither per route nor per account); beyond it, 429 with no body and `Retry-After: <seconds>` | `server/rate_limit.go:39-55`, `router.go:226-237` |
| Same, other status | `server.WithRateLimitAndCustomStatusCode(limit, window, code)` | for example 503 | `server/server_builder.go:196-202` |
| Arbitrary status | `Server.AddStatusHook(func(*http.Request) (int, bool))` | response `{Code: 2001, Error: "Request failed with status N"}` with the chosen status | `server/router.go:208-224`, test `server_test.go:2072-2094` |
| API unavailable | `Server.SetOffline(true)` | 503 on all routes | `server/router.go:283-290` |
| Token expiry | `Server.SetAuthLife(d)` | 401 beyond `d` | `server/server.go:232-234` |
| Revocation | `Server.RevokeUser(userID)` | sessions deleted | `server/server.go:244-257` |
| Forced update | `Server.SetMinAppVersion(v)` | 400, code 5003 | `server/router.go:170-186` |
| Network faults | `server.WithListener(proton.NewListener(l, proton.NewHangConn))` or `NewDropConn` | connections that hang or drop | `netctl.go:17-120`, test `response_test.go:18-40` |
| Spy | `Server.AddCallWatcher(fn, paths...)` | receives every call with request and response bodies | `server/router.go:239-281`, `call.go:9-22` |

### 1.7 `x-pm-appversion`

- Header missing: 400 with `{Code: 5001, Error: "Missing x-pm-appversion header"}` (`server/router.go:170-178`).
- If a minimum version is set, the server expects the form `name_semver` (split on `_`) and replies 400, code 5003, below the minimum (`server/router.go:318-339`, test `server_test.go:952-982`). This format is not the production one (`client@semver-channel`).
- By default there is no minimum version: any non-empty value passes, so `external-drive-…@…` too.

### 1.8 Startup, and `main.go` for a Rust client

- `server.New(opts...)` immediately starts an `httptest.Server` (`server/server.go:66-74`, `server_builder.go:48-108`).
- By default: listens on `127.0.0.1:0` (free port) **with TLS** using the self-signed `httptest` certificate (`server_builder.go:40`, `70-96`). `server.WithTLS(false)` gives plain HTTP; `server.WithListener(l)` fixes the address.
- `Server.GetHostURL()` returns the API root, for example `http://127.0.0.1:41873`, with no `/api` prefix (`server/server.go:77-79`).
- Proton already provides a binary, `server/cmd/server/main.go`, which launches the fake server and exposes it to a gRPC control service (`GetInfo`, `CreateUser`, `RevokeUser`, `CreateAddress`, `RemoveAddress`, `CreateLabel`; `server/proto/server.proto:10-22`). Driving it from Rust would require a gRPC client: a home-made `main.go` is simpler.

Sketch, based on the package's public API (not compiled):

```go
// tools/fake-proton/main.go — our own module, outside refs/
package main

import (
	"encoding/json"
	"flag"
	"log"
	"net"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/ProtonMail/go-proton-api/server"
)

func main() {
	listen := flag.String("listen", "127.0.0.1:0", "listen address (port 0 = free port)")
	username := flag.String("user", "alice", "user name (login is by name, not by e-mail)")
	password := flag.String("password", "mot-de-passe-de-test", "password of the test account")
	authLife := flag.Duration("auth-life", time.Hour, "validity of the access token")
	rateLimit := flag.Int("rate-limit", 0, "if > 0: number of requests per window before 429")
	rateWindow := flag.Duration("rate-window", time.Second, "limiter window")
	flag.Parse()

	l, err := net.Listen("tcp", *listen)
	if err != nil {
		log.Fatalf("listen: %v", err)
	}

	opts := []server.Option{
		server.WithTLS(false),        // plain HTTP: no httptest certificate to get accepted
		server.WithListener(l),
		server.WithLogger(os.Stderr), // stdout is reserved for the JSON line below
	}
	if *rateLimit > 0 {
		opts = append(opts, server.WithRateLimit(*rateLimit, *rateWindow))
	}

	s := server.New(opts...)
	defer s.Close()
	s.SetAuthLife(*authLife)

	userID, addrID, err := s.CreateUser(*username, []byte(*password))
	if err != nil {
		log.Fatalf("create user: %v", err)
	}
	keyIDs, err := s.GetUserKeyIDs(userID)
	if err != nil {
		log.Fatalf("user keys: %v", err)
	}

	if err := json.NewEncoder(os.Stdout).Encode(map[string]any{
		"HostURL":    s.GetHostURL(),
		"Domain":     s.GetDomain(),
		"Username":   *username,
		"Password":   *password,
		"Email":      *username + "@" + s.GetDomain(),
		"UserID":     userID,
		"AddressID":  addrID,
		"UserKeyIDs": keyIDs,
	}); err != nil {
		log.Fatalf("stdout: %v", err)
	}

	sig := make(chan os.Signal, 1)
	signal.Notify(sig, syscall.SIGINT, syscall.SIGTERM)
	<-sig
}
```

All the functions used exist with these signatures: `server.New`, `WithTLS`, `WithListener`, `WithLogger`, `WithRateLimit` (`server/server_builder.go:116-256`), `SetAuthLife`, `CreateUser`, `GetUserKeyIDs`, `GetHostURL`, `GetDomain`, `Close` (`server/server.go`).

`go.mod` of the helper module:

```
module fake-proton

go 1.26.1

require github.com/ProtonMail/go-proton-api v0.4.1-0.20261102101905-79fbe0626d9b

replace github.com/go-resty/resty/v2 => github.com/ProtonMail/resty/v2 v2.0.0-20250929142426-e3dc6308c80b
```

- The pseudo-version is indicative: have it resolved with `go get github.com/ProtonMail/go-proton-api@79fbe0626d9b737a5a2b447e1f66e4bee4717763`.
- **The `replace` directive is essential.** The one in go-proton-api (`go-proton-api/go.mod:76`) does not apply to modules that consume it, yet the root package uses `resty.MultiPartStream` and `resty.NewByteMultipartStream` (`block.go:35`, `attachment.go:59`), which exist only in the ProtonMail fork of resty. Checked against the sources: absent from `go-resty/resty` v2.17.2 `request.go`, present in `ProtonMail/resty@e3dc6308c80b` `request.go:394-428`.
- Go ≥ 1.26 required (`go.mod:3`, use of `errors.AsType` in `manager.go:103`); Go 1.27 works.

**Dependencies pulled in**: `go-proton-api/go.mod` declares 21 direct modules and 42 indirect ones. The heaviest: gin v1.12.0 (which brings in sonic, quic-go and, indirectly, the MongoDB driver), `ProtonMail/gluon`, `go-crypto` v1.5.2-proton, `gopenpgp/v2` v2.11.1-proton, `go-srp` v0.0.7, `ProtonMail/bcrypt`, resty (fork), logrus, goquery. grpc and protobuf are only used by `server/cmd` and `server/proto`. The first `go build` therefore needs the network (Go module proxy).

**On the Rust side**: launch the binary, read the first line of stdout (JSON), point the client at `HostURL`, kill the process at the end of the test. To drive `SetOffline`, `RevokeUser` or `AddStatusHook` during a test, the simplest way is to add to `main.go` a loop of commands read from stdin.

### 1.9 Fidelity gaps: pitfalls for a Rust client

| Go fake server gap | Consequence | Reference |
|---|---|---|
| No success response contains `"Code": 1000` | a client that requires `Code` (the SDK does: `sdk/client/js/src/internal/apiService/apiService.ts:200`) fails | `server/users.go:17-19`, `server/auth.go:29,60,78` |
| Wrong password: 401 with no body | production answers 422 with `Code=8002` **[R]** (log of rclone issue #9207) | `server/auth.go:53-58` |
| Invalid refresh: 422 with no body | production answers 400 with `Code=10013` **[R]** (rclone issue #9880) | `server/auth.go:72-76` |
| Rate limit: 429 with no body | production attaches `Code=2011` and a message **[R]** (issue #9880) | `server/router.go:232-235` |
| SRP salt = key salt | a mix-up between the two salts goes unnoticed | `server/backend/api.go:49-60` |
| Address key token = 32 binary bytes | stricter than production, where the token is a hexadecimal string **[S]**: the decrypted token must be handled as bytes | `server/backend/backend.go:301` |
| `Token` and `Signature` are `""` (not `null`) on user keys | to be treated as "absent", which is what the Go client does | `keyring.go:183` |
| Key `Flags` set to 0 | a client that filters on flags (3 in production **[S]**) rejects everything | `server/backend/account.go:63-68`, `address.go:44-51` |
| RSA 2048 keys only | tests neither Curve25519 nor v6 or post-quantum keys | `server/backend/quark.go:76` (TODO) |
| `Auth` without `Scope`, `2FA`, `ExpiresIn`, `TokenType` | these fields must be optional on our side | `server/backend/types.go:54-65` |
| `/keys/salts` always accessible | production refuses it outside the window that follows the password login (§5.1) | `server/keys.go:25-37` |
| Login by username only | no login by email | `server/backend/backend.go:636-644` |
| `core/v4` events only | no `core/v5`, no Drive events | `server/router.go:71-74` |
| `Session-Id` cookie marked `Secure` even over HTTP | no practical effect | `server/router.go:200-204` |

To keep our client strict on `Code`, there are two options: accept "2xx without `Code`" only in the test profile, or put a small reverse proxy in `main.go` (`httputil.ReverseProxy` with `ModifyResponse`) that adds `"Code": 1000` to 2xx JSON responses. The second leaves the client unchanged.

### 1.10 Verdict

Yes, we can write this `main.go` and connect a Rust client to it for the SRP login and key unlocking. The value is real: the SRP server is Proton's (go-srp), the module is signed by the real key, and the keys are produced by gopenpgp. I recommend a single integration test of this kind, marked as depending on Go and on the network, in addition to the test vectors. Everything else (Drive, 2FA, human verification, scopes, error formats) must live in our Rust fake server.

## 2. The `go-proton-api` client

### 2.1 Design worth imitating

- **Two levels**: a shared `Manager` (HTTP client, host, application version, hooks, observers) and one `Client` per session holding `uid`, `acc`, `ref` under a `sync.RWMutex` (`manager.go:13-25`, `client.go:25-41`).
- **Headers**: `x-pm-appversion` on every request (`manager_builder.go:75-78`); `x-pm-uid` and `Authorization: Bearer` per session (`client.go:157-172`).
- **API errors**: `APIError{Status, Code, Message (JSON "Error"), Details}` where `Details` is kept as raw JSON because its shape depends on the route (`response.go:35-51`, `244-251`). If the body cannot be decoded, an `APIError` with code 0 is built from the HTTP status (`response.go:113-127`). The final error includes the method and route (`response.go:129-132`).
- **Known codes**: 1000, 1001, 2001, 5001, 5003, 6003, 8002, 9001, 10004, 10013, 12087 (`response.go:21-33`).
- **Per-code handlers**: `Manager.AddErrorHandler(code, fn)`, used for the forced update (`manager.go:52-54`, `64-78`).
- **429 and 503**: retry, with the wait read from `Retry-After` (seconds), 10 s by default, plus 0 to 9 s of jitter (`response.go:147-174`). Three attempts, wait capped at one minute (`manager_builder.go:39`, `88-93`). Also retried on connection failure and on a dropped connection (`response.go:176-186`).
- **401**: one refresh, then a single replay of the request (`client.go:142-151`).
- **Classification of refresh failures** (`client.go:183-203`): 400 and 422 mean a definitive logout, with a single call to the `deauthHandlers` (`sync.Once`); 409, 429, 500 and 503 are server outages, with no logout. To be taken over as is.
- **Token persistence**: `AddAuthHandler` is called after every successful refresh with the new token pair (`client.go:205-210`). For us: write immediately to the keyring.
- **Network state**: "down" when no HTTP response is received or on `net.OpError`, "up" as soon as a response arrives, even a 5xx (`manager.go:80-142`); `Ping` on `GET /tests/ping` (`manager_ping.go:5-15`). The test `server_test.go:97-125` fixes the semantics: API down but reachable = network "up".
- **Server time**: the `Date` header of each response feeds the OpenPGP clock (`response.go:135-144`). Without it, a skewed local clock makes signature verifications fail.
- **Human verification**: `APIError.IsHVError()` (code 9001), `GetHVDetails()` reads `Details.HumanVerificationMethods` and `Details.HumanVerificationToken`, and the request is replayed with `x-pm-human-verification-token` and `x-pm-human-verification-token-type` (`hv.go:12-39`, `manager_auth.go:35-56`, `140-141`). `GET /core/v4/captcha?Token=…&ForceWebMessaging=1` returns the CAPTCHA page (`manager_user.go:8`).
- **Login**: `AuthInfo`, SRP proofs, `POST /auth/v4`, comparison of `ServerProof` with the expected proof, `ErrInvalidProof` error otherwise (`manager_auth.go:35-73`). 2FA: `Auth.TwoFA.Enabled` is a bit mask (1 = TOTP, 2 = FIDO2) followed by `POST /auth/v4/2fa {TwoFactorCode}` (`manager_auth_types.go:74-80`, `auth.go:9-13`). `PasswordMode`: 1 or 2 (`manager_auth_types.go:82-87`).
- **Unlocking**: user key with the salted passphrase; address key by decrypting `Token` with the user keyring and verifying `Signature`; if `Token` or `Signature` is empty, fall back to the passphrase (`keyring.go:180-221`, `unlock.go:12-41`).
- **Events**: polling with a period plus jitter, aggregation of `More` pages within a limit of 50 (`event.go:25-102`, `ticker.go:17-62`).
- **Test tools**: `NetCtl` and `Listener` simulate outages and blocks (`netctl.go`).

### 2.2 Not to imitate

- **Refresh not shared**: each request that gets a 401 launches its own refresh, serialized by the lock but without checking whether another one has just succeeded (`client.go:174-213`). With single-use refresh tokens, this is fragile; we need a single shared refresh ("single flight").
- **Two sessions derived from the same refresh token** log each other out: this is rclone issue #9880 **[R]**. One session per account in the daemon, refresh serialized.
- **One-minute cap and three attempts**: unsuitable for a daemon facing a `Retry-After` of one hour (reported in #9880). We must honor `Retry-After` in full and suspend the queue. The capping of `Retry-After` by `SetRetryMaxWaitTime` is resty behavior that I cite from memory **[S]**.
- **`updateTime` fails if the `Date` header is missing** (`response.go:136-139`).
- **`Keys.Primary()` panics** when there is no primary key (`keyring.go:126-134`).

### 2.3 Upstream Drive coverage, compared with the SDK

The upstream Drive code dates from three commits in February 2023 (`link_file.go`: 2023-02-13 to 2023-02-27; `event_drive.go`: 2023-02-16 and 2023-02-27, according to the atom feeds). The repository remains active for Bridge (`BRIDGE-…` tickets up to 2026-11-02), not for Drive.

| Upstream method | Route called | Reference | Status according to the SDK |
|---|---|---|---|
| `ListVolumes`, `GetVolume` | `GET /drive/volumes`, `GET /drive/volumes/{id}` | `volume.go:9-35` | `GET drive/volumes/{id}` still used (`sdk/…/shares/apiService.ts:53`); the SDK entry point is `GET drive/v2/shares/my-files` (`:36`) |
| `ListShares`, `GetShare` | `GET /drive/shares[?ShowAll=1]`, `GET /drive/shares/{id}` | `share.go:9-39` | `GET drive/shares/{id}` still used (`shares/apiService.ts:60`) |
| `GetLink` | `GET /drive/shares/{s}/links/{l}` | `link.go:9-21` | `@deprecated` (`driveTypes.ts:787-792`); SDK: `POST drive/v2/volumes/{v}/links` in batches of 100 (`nodes/apiService.ts:32`, `689-695`) |
| `CreateFile` | `POST /drive/shares/{s}/files` | `link.go:23-35` | `@deprecated` (`driveTypes.ts:1102-1106`); SDK: `POST drive/v2/volumes/{v}/files` with `ClientUID` and `IntendedUploadSize` (`upload/apiService.ts:113-129`) |
| `CreateFolder` | `POST /drive/shares/{s}/folders` | `link.go:37-49` | `@deprecated` (`driveTypes.ts:544-549`); SDK: `POST drive/v2/volumes/{v}/folders` |
| `ListChildren` | `GET /drive/shares/{s}/folders/{l}/children?Page&PageSize=150&ShowAll` | `link_folder.go:12-41` | `@deprecated` (`driveTypes.ts:604-609`); SDK: `GET drive/v2/volumes/{v}/folders/{l}/children?AnchorID=…` which returns only identifiers (`nodes/apiService.ts:287-317`) |
| `TrashChildren` | `POST …/folders/{l}/trash_multiple` | `link_folder.go:43-72` | `@deprecated`; SDK: `POST drive/v2/volumes/{v}/trash_multiple` |
| `DeleteChildren` | `POST …/folders/{l}/delete_multiple` | `link_folder.go:74-103` | `@deprecated`, "Can only be done for draft links" (`driveTypes.ts:585-590`); SDK: `POST drive/v2/volumes/{v}/delete_multiple` |
| `ListRevisions`, `GetRevision` | `GET /drive/shares/{s}/files/{l}/revisions[/{r}?FromBlockIndex&PageSize]` | `link_file.go:11-49` | `@deprecated`; SDK: same parameters under `drive/v2/volumes/…`, pages of 20 blocks (`download/apiService.ts:7`, `41-44`) |
| `UpdateRevision` | `PUT …/revisions/{r}` with `{BlockList, State, ManifestSignature, SignatureAddress}` | `link_file.go:51-55`, `link_file_types.go:25-30` | `BlockList` and `State` are "Ignored entirely by API" (`driveTypes.ts:4961-4977`); the upstream type has no `XAttr`, so no size, no date, no fingerprint |
| `RequestBlockUpload` | `POST /drive/blocks` with `{AddressID, ShareID, LinkID, RevisionID, BlockList[{Index, Size, EncSignature, Hash}]}` | `block.go:21-33`, `block_types.go:17-31` | current route, but `ShareID`, `Size` and `Hash` are deprecated and `VolumeID` and `Verifier.Token` are missing (`driveTypes.ts:5229-5304`, `upload/apiService.ts:225-240`) |
| `GetBlock`, `UploadBlock` | storage URL, `pm-storage-token` header, multipart field `Block` | `block.go:10-19`, `35-42` | unchanged (`apiService/apiService.ts:241-253`, `upload/apiService.ts:308-309`) |
| `GetLatestVolumeEventID` | `GET /drive/volumes/{v}/events/latest` | `event_drive.go:9-21` | current (`events/apiService.ts:74-76`) |
| `GetVolumeEvent` | `GET /drive/volumes/{v}/events/{id}` | `event_drive.go:77-91` | SDK: `GET drive/v2/volumes/{v}/events/{id}` ("light events", `driveTypes.ts:481-486`) |
| `GetLatestShareEventID`, `GetShareEvent` | `GET /drive/shares/{s}/events/…` | `event_drive.go:23-35`, `93-107` | `@deprecated` (`driveTypes.ts:399-404`, `440-445`) |

Absent upstream: rename, move, `checkAvailableHashes`, revision creation and deletion, restore, emptying the trash, thumbnails, verification data, "small file" upload, `my-files`, volume creation, share, devices, photos.

Upstream types useful as a memory aid: `LinkState` (0 draft, 1 active, 2 trash, 3 deleted, 4 restoring), `RevisionState` (0 draft, 1 active, 2 obsolete, 3 deleted), `LinkType` (1 folder, 2 file), `LinkEventType` (0 deletion, 1 creation, 2 update, 3 metadata update) (`link_types.go:39-47`, `151-156`, `177-184`; `event_drive_types.go:23-30`). These values match the SDK (`events/apiService.ts:20-25`, `nodes/apiService.ts:116-120`). The upstream `Link` type has no `SignatureEmail`, no `NameSignatureEmail`, and no `XAttr` (`link_types.go:16-37`).

### 2.4 The forks

- **`henrybear327/go-proton-api`** (`9ee38cb0`, 2025-01-27) adds to upstream: `MoveLink`, `CheckAvailableHashes`, `CreateRevision`, `CommitRevision`, `DeleteRevision`, `GetRevisionAllBlocks`, `EmptyTrash`, the fields `SignatureEmail`, `NameSignatureEmail`, `XAttr`, the cryptographic helpers (`SetName`, `SetHash`, `SetContentKeyPacketAndSignature`, `SetNodeHashKey`, `SetEncXAttrString`) and `WithUserAgent`. Still on the `/drive/shares/…` routes (`henrybear327-go-proton-api/link.go`, `link_file.go`, `link_file_types.go`).
- **`rclone/go-proton-api`** (`4e6ddcf7`, 2026-08-01): default host `https://drive-api.proton.me` (`manager_builder.go:13`), migration to gopenpgp v3, revised `MoveLinkReq`, non-AEAD format forced for names, xattr and passphrases (`crypto_v3_compat.go:60-96`). **Still** the `/drive/shares/…` routes, **still** without `Verifier.Token`, and without support for human verification (no `hv.go`).

## 3. Proton-API-Bridge

### 3.1 State

- Original repository: last commit 2025-01-27 ("Update go-proton-api version"). On the rclone forum, in March 2026: the maintainer "has not visited the forum in two years" **[R]**. Abandoned.
- `rclone/Proton-API-Bridge` fork: 16 commits by Nick Craig-Wood between 2026-01-27 and 2026-08-01 (atom feed). Seven pull requests were pending in September 2026, and issues are disabled there **[R]** (thread 53609, post 24).

### 3.2 Initialization and login

- `common.Login` (`Proton-API-Bridge/common/user.go:50-145`): either reuse of a session (`UID`, `AccessToken`, `RefreshToken`, `SaltedKeyPass`), or a full login with TOTP (`:96-107`) and mailbox password in two-password mode (`:109-118`).
- The salted passphrase is computed right after login and then cached, because `/core/v4/keys/salts` is only accessible for a few minutes after a password authentication (`common/keyring.go:42-45`, `README.md:36`).
- `NewProtonDrive` (`drive.go:39-153`): lists the volumes, takes the first active volume and its main share, checks that this share is `ShareTypeMain` with `PrimaryShare` (`:84-105`), then the root link and the share keyring. The signing address is `mainShare.Creator` (`:147`). Accepted assumption: a single main share per account (`README.md:107`).

### 3.3 Upload (`file_upload.go`, version `4ab06a05`)

1. **MIME type** deduced from the extension, `text/plain` by default (`:428-432`).
2. **Draft** (`createFileUploadDraft`, `:77-241`):
   - node key: `helper.GenerateKey("Drive key", "noreply@protonmail.com", passphrase, "x25519", 0)`, passphrase = base64 of 32 random bytes (`crypto.go:12-35`);
   - passphrase encrypted to the parent node's key, not signed within the message, with a detached signature by the address key (`crypto.go:38-74`);
   - name encrypted to the parent's key and signed by the address key (`henrybear327-go-proton-api/link_file_types.go:14-28`);
   - name hash: hexadecimal of HMAC-SHA256(parent's hash key, name) (`link_file_types.go:30-38`);
   - content key: random session key, encrypted to the node key (`ContentKeyPacket`, base64), and detached signature of the session key bytes by the node key (`ContentKeyPacketSignature`) (`link_file_types.go:110-134`);
   - `POST /drive/shares/{shareID}/files` (`henrybear327-go-proton-api/link.go:39-78`).
3. **Blocks** (`uploadAndCollectBlockData`, `:243-386`):
   - reading in 4 MiB blocks (`constants.go:6`), index starting at 1 (`:310`, `:370`);
   - cumulative SHA-1 of the plaintext (`:336`);
   - encryption of each block with the session key (`:344-348`);
   - detached signature of the plaintext by the address key, encrypted to the node key (`EncSignature`, `:350-357`);
   - SHA-256 of the encrypted block, in base64 in the request, and concatenated in raw form in the manifest (`:359-366`);
   - in batches of 8 (`constants.go:7`): `POST /drive/blocks` then upload of each block to its `BareURL` with `pm-storage-token`, at most 20 simultaneous uploads (`:262-305`, `common/config.go:69`).
4. **Commit** (`commitNewRevision`, `:388-414`): detached signature of the manifest by the address key; `XAttr` = JSON `{"Common": {"ModificationTime", "Size", "BlockSizes", "Digests": {"SHA1"}}}` encrypted to the node key and signed by the address key (`link_file_types.go:162-195`); `PUT /drive/shares/{shareID}/files/{linkID}/revisions/{revisionID}` with `{ManifestSignature, SignatureAddress, XAttr}`.

No verification token, no thumbnails, no `ClientUID`, no `VolumeID`.

### 3.4 Conflicted drafts

- The name conflict is detected from the error: 422 with `Code=2500` gives `ErrFileNameExist`; 409 with `Code=2500` gives `ErrADraftExist` (`henrybear327-go-proton-api/link.go:51-72`, `response.go:34-43`).
- On conflict, the existing link is looked up by name hash, first in the active state and then in the draft state (`file_upload.go:161-183`). The lookup does a `checkAvailableHashes` and then lists all the children of the folder (`search.go:80-106`).
- `handleRevisionConflict` (`:21-75`): if a draft revision exists and `ReplaceExistingDraft` is false, error `ErrDraftExists` (a cautious default). If it is true: link itself a draft → the link is deleted through `delete_multiple` and created anew; otherwise → the draft revision is deleted and then `CreateRevision` is called.
- Without a `ClientUID`, it is impossible to tell its own draft from that of another client (TODO `:33`). The SDK handles this case: `Details.ConflictDraftClientUID` compared with the local `ClientUID`, automatic deletion of its own draft (`sdk/…/upload/manager.ts:255-328`).
- Fix in the rclone fork (2026-07-13): on a link that is a draft, listing the revisions returns 2501; the fork therefore handles this case before any call (`rclone-Proton-API-Bridge/file_upload.go:26-47`).
- For a new revision of an existing file, the session key is re-read from the link and reused (`file_upload.go:216-236`).

### 3.5 Download (`file_download.go`, `file.go`, `crypto.go`)

- Node keyring derived from the parent, session key derived from `ContentKeyPacket`, with verification of `ContentKeyPacketSignature` by the node key (`file_download.go:103-120`, `link_types.go:127-152` of the fork).
- Active revision: list of revisions, exactly one active required, then all the blocks in one request, without pagination (`file.go:93-110`, `GetRevisionAllBlocks`).
- Block by block (`DOWNLOAD_BATCH_BLOCK_SIZE = 1`, `constants.go:18`): download, decryption, verification of the encrypted signature, comparison of the SHA-256 of the encrypted block with `Block.Hash` (`crypto.go:130-168`).
- **The manifest signature is never verified** (TODO `file_download.go:26`). The SDK does the opposite: it does not verify block signatures but verifies the manifest, computed over the hashes of the thumbnails and then of the blocks (`sdk/…/download/cryptoService.ts:35-40`, `82-118`; `download/fileDownloader.ts:189-247`).
- Resumption at a given offset thanks to `BlockSizes` read from `XAttr` (`file_download.go:141-179`).

### 3.6 Cache, move, delete

- In-memory cache `linkID → {link, keyring}` plus a table of children, with no invalidation by events (`cache.go:12-23`). The "ByID" operations purge the entry before acting (`README.md:145`).
- A cache inconsistency calls `log.Fatalln`, and so kills the process (`cache.go:88`, `109`, `112`).
- The rclone documentation asks to disable this cache for a mount, since external changes are not seen (`rclone-protondrive.go:185-201`).
- Move: name re-encrypted to the new parent, passphrase key packet re-encrypted without touching the data, `OriginalHash`, then **`time.Sleep(5 * time.Second)`** after each move (`folder.go:202-257`), still present in the rclone fork (`rclone-Proton-API-Bridge/folder.go:259`).
- Delete: moved to the trash through `trash_multiple` (`delete.go:9-20`).

### 3.7 Limits acknowledged by the project (`README.md:103-137`)

- No thumbnails, no check of MIME types or of the maximum size, no initialization of a blank Drive.
- A single main share; active links only.
- To do, never done: confirm the HMAC algorithm (one case of a duplicate name observed, `:114`), missing signatures on old accounts (`:115`), parallel uploads and downloads, name encoding, events, accounts with several shares.

### 3.8 Differences from the official SDK

| Topic | Proton-API-Bridge | SDK |
|---|---|---|
| Routes | `/drive/shares/{shareID}/…` (deprecated) | `/drive/v2/volumes/{volumeID}/…` |
| Block verification | none | `GET …/revisions/{r}/verification`, trial decryption of the block, `Verifier.Token = code XOR first 32 bytes of the encrypted block` (`upload/blockVerifier.ts:35-42`, `upload/cryptoService.ts:203-231`) |
| `POST /drive/blocks` | `ShareID`, `Size`, `Hash`; links paired by position in the response | `VolumeID`, `Verifier`; links paired by `Index` (`upload/apiService.ts:243-247`) |
| Drafts | no `ClientUID` | `ClientUID`, `ConflictDraftClientUID` |
| Revision commit | no check after failure | after an error, re-read to find out whether the revision was committed anyway (`upload/manager.ts:410-427`) |
| Small files | normal three-step path | `POST …/files/small` in a single multipart request (`upload/apiService.ts:342-420`) |
| Listing | full links, pages of 150 | identifiers by anchor, then metadata in batches of 100 |
| Events | none | `GET drive/v2/volumes/{v}/events/{id}`; 30 s for its own volume, 60 s for the others (`events/index.ts:26-28`) |
| Download integrity | signature of each block, no manifest | manifest, no block signature |
| 429 errors | those of go-proton-api (3 attempts) | wait for `retry-after` or 10 s; stop after 50 consecutive 429 errors, 60 s pause (`apiService/apiService.ts:35-41`, `359-364`) |

### 3.9 Bugs verified in the code

- **Upload semaphore token leak**: the error channel is unbuffered and the wait loop returns on the first error; the other goroutines stay blocked on the send while holding their token (`file_upload.go:279-300`; identical in the rclone fork `:295-316`). This is rclone issue #10224, still open.
- **Semaphore acquisition failure mishandled**: the error is sent, then execution continues and releases a token that was never acquired (`file_upload.go:282-285`).
- **Pairing by position** of upload links and blocks (`file_upload.go:291-293`): if the server changes the order, blocks are sent to the wrong index.
- **Nil dereference** in `CreateFile` and `CreateFolder` when the request gets no response (`henrybear327-go-proton-api/link.go:45-51`, `85-91`): rclone issue #10468, opened on 2026-11-27.

## 4. rclone `protondrive` in 2026

### 4.1 Timeline

| Date | Event | Source |
|---|---|---|
| 2023-09 | backend introduced (rclone 1.64) | rclone changelog |
| 2025-09 | all uploads fail: `422 POST …-storage.proton.me/storage/blocks: Operation failed: Please retry (Code=200501)`, then `Code=2500` on later attempts | forum 52545 **[R]** |
| 2025-09 to 2026-03 | nobody maintains the backend; issue #8873 "Mark proton drive backend as unsupported"; backend marked deprecated | forum 52548, 53519 **[R]** |
| 2026-01-27 | rclone forks both libraries (rclone 1.73.0) | changelog; atom feed |
| 2026-03-31 | a Proton engineer opens the thread "Proton Drive x rclone" | forum 53609 **[R]** |
| 2026-05-01 | rclone 1.74.0: new application identifier, host `drive-api.proton.me`, move fixed; "All the integration tests are working with proton from v1.74.0" (ncw) | changelog; forum 53609 message 7 |
| 2026-05-14 | backend moved back up to T4 | forum 53609 message 9 |
| 2026-07-31 | rclone 1.75.0: retry logic; new files created in the "crypto-refresh" format with a v6 node key | changelog |
| 2026-08 | these files are unreadable in the web application; back to the old format | forum 53609 message 18; issue #9844 |
| 2026-09-04 | rclone 1.75.1: "Fix files uploaded with v1.75.0 not being readable in the Proton apps" and "Fix corrupted uploads after a retried upload error" | changelog |
| 2026-11-06 | rclone 1.76.0, with no Protondrive entry | changelog |
| 2026-11-27 | 67 issues mention `protondrive`; open ones include: #10468, #10467, #10224, #9880, #9816, #9622, #9252 ("find a maintainer"), #9207 | GitHub search |

State as of 2026-11-27: **it works**, maintained by the author of rclone, but on deprecated routes, without block verification, and with open interoperability defects.

### 4.2 What Proton wrote (forum.rclone.org thread 53609)

Authors: `dlaumen` ("I'm an engineer at Proton", also credited in the rclone 1.74.0 changelog) and `jonvk` ("Proton Drive dev here"). These are forum messages, not contractual documentation.

- **Verification on upload** (2026-03-31): "In early 2024 we rolled out a new data‑integrity mechanism for file uploads. The feature is mandatory". Since rclone does not implement it, Proton set up a temporary exemption, still in force.
- **`x-pm-appversion`** (2026-03-31): "External apps should identify as `external-drive-<project>@<version>`"; the header is used to check that the client protects data integrity, and misuse makes uploads fail.
- **Host** (2026-03-31): `mail.proton.me/api` is deprecated for Drive; the official applications use `drive-api.proton.me`.
- **Rate** (2026-03-31): same limits for everyone; the official applications rely on events and back off progressively.
- **CAPTCHA** (2026-03-31): the anti-abuse system may require human verification, especially behind a VPN.
- **Cryptographic format** (2026-06-03 and 06-04): all official clients now create files with a PKESK v6; the old ones use PKESK v3 and SEIPD v1; since the session key is shared between revisions, "Revisions that are submitted with the wrong version will be rejected". Creating new files in the old format is still accepted "nor do we plan to [prevent it] in the short term". AEAD must never be used for the name, the passphrase or the xattrs.
- **Target format for new files** (2026-08-05, jonvk): v4 node secret key with the AEAD preference flag, PKESK v6 for the content key, SEIPD v2 AES-GCM blocks; encrypted block signature: does not matter; "There is no plan to work on v6 support for secret key packets".
- **Upcoming overhaul** (2026-08-05): AEAD is a stopgap before "a complete overhaul of the crypto", a "mostly symmetric" model, an even bigger break, announced "in the coming months".
- **Deprecations** (2026-09-16): the routes `/drive/shares/{shareId}/links*`, `/events*`, `/folders*`, `/files/*` will be removed, "Expect everything that's superseded to be removed within 12 months". Events: "Clients should poll it at most every 30 seconds". "Our top API resource consumers are all rclone users, by far."
- **Expected client model** (2026-09-28 and 09-29): "Proton drive is meant for clients with a local replica of the remote state which keeps it up to date by polling for changes"; the server does not know the names, so it is up to the client to keep the listing and the mapping to the remote identifiers.
- **Future of third-party clients** (2026-03-31): after the SDK is released and a grace period, all the old clients will be deprecated; a third-party client will have to adopt the SDK "or fully emulate its safety, correctness, and availability features". No Go SDK planned (2026-04-07); JavaScript, C#, Swift and Kotlin bindings.
- **Post-quantum** (2026-06-03): if the option is enabled, the new primary address key is post-quantum and "cannot be used yet in Drive for cryptographic operations".

### 4.3 Recurring reported problems

| Problem | Detail | Source |
|---|---|---|
| Uploads rejected without a verification token | 422, `Code=200501` on the storage server; the draft remains and blocks the name (`Code=2500`) | forum 52545, 53373 **[R]** |
| CAPTCHA at login | `422 POST /auth/v4 … (Code=9001)`; rclone cannot present it. In May 2026, the brand-new `external-drive-rclone` identifier triggered it systematically for one user, until an adjustment on Proton's side: "Sometimes this can happen with new clients" (dlaumen) | issue #9397, forum 52302 **[R]** |
| 2FA | single-use TOTP code, hence the `otp_secret_key` option (rclone 1.72); failures with `Code=8002` | issue #8534, forum 52895 **[R]** |
| Non-ASCII passwords | `Code=8002` with accented characters, solved by going back to ASCII | issues #9207, #8993 **[R]** |
| Rate limit | "Too many recent API requests" visible even in the web interface; `429 … (Code=2011)` with a `Retry-After` of about one hour after bursts of reconnections | forum 52548, issue #9880 **[R]** |
| Lost session | two sessions born from the same refresh token: the second receives `400 Invalid refresh token (Code=10013)`, then the client erases its credentials | issue #9880 **[R]** |
| Truncated files | a retry re-read an already consumed stream and validated the rest as a complete file; fixed by `CallNoRetry` | issue #9722, rclone commit `a06df7a2` **[R]**; `rclone-protondrive.go:1116` **[V]** |
| False "corrupted" | uppercase SHA-1 in some xattrs; comparison made case-insensitive | issue #7345, commit `930a7335` **[R]**; `rclone-protondrive.go:999-1001` **[V]** |
| Permanent stall at 0 bytes/s | upload semaphore leak | issue #10224 **[R]**; §3.9 **[V]** |
| 2500 then 2501 loop | after a 502 from storage, the residual draft blocks all retries from the same process | issue #10347 **[R]** |
| Waits of several minutes | `Code=200501` with status 422 is a permanent error, not a transient one | commit `4235aa4f` **[R]**; `rclone-protondrive.go:265-275` **[V]** |
| Files unreadable in the web application | v6 node keys, and Argon2 locking inherited from gopenpgp's `RFC9580` profile | forum 53609 message 18, issue #9844 **[R]**; `gopenpgp/profile/preset.go:72-75` **[V]** |
| Folders created by 3.x clients not found | the author of #9622 speaks of a "different fingerprint format"; yet the JS and C# SDKs both compute HMAC-SHA256(key, UTF-8(name)) (`sdk/client/js/src/crypto/driveCrypto.ts:442-447`, `sdk/client/cs/src/Proton.Drive.Sdk/Nodes/Cryptography/NodeCrypto.cs:69-83`). Actual cause not established | issue #9622 **[R]** |
| Structural slowness | with no local state, each pass re-reads and decrypts the metadata: 12,615 requests for 2,068 checks in 261 folders | forum 53609 message 42 **[R]** |
| Old keys and signatures | "user ID signature with wrong type", "No matching signature", "signature made by unknown entity" | issues #9434, #8003, #7344 **[R]** |
| Missing features | "Shared with me", Photos, thumbnails, events | issues #7918, #7832; README |

### 4.4 What this tells us

1. **A local state fed by events is the model Proton expects.** Initial listing, then `drive/v2/volumes/{v}/events/{id}` at most every 30 s, with jitter and backoff. Periodic full passes are precisely what Proton wants to throttle.
2. **Block verification must be implemented from the first version**, as in the SDK, including the trial decryption of the block before computing the token.
3. **Never replay an upload from a stream that has already been partly consumed.** Any retry starts over from a re-read of the file; a test must cut the upload off midway and check the result.
4. **Leftover drafts are the number one error case.** Persistent `ClientUID`, recognition of its own drafts, cleanup after a failure and at startup. Lifetime of a draft: 4 h (`DraftRevisionLifetimeInSec: 14400`, `driveTypes.ts:3317-3318`).
5. **One session per account, serialized refresh, tokens written as soon as they are received.** Losing a refresh race is not a logout.
6. **Plan for human verification at login**: present the challenge to the user and replay with both headers. The procedure for the first live test must describe this case, especially since our identifier will be unknown to Proton.
7. **`x-pm-appversion`**: form `external-drive-<project>@<x.y.z>-<channel>`. The rclone test gives the pattern `(?i)^external-drive(-[a-z_]+)+@[0-9]+\.[0-9]+\.[0-9]+(\.[0-9]+)?-((stable|beta|RC|alpha)(([.-]?\d+)*)?)?([.-]?dev)?(\+.*)?$` (rclone commit `ae5d388e`) **[R]**: project name in letters and underscores, channel suffix after a hyphen.
8. **Host**: `https://drive-api.proton.me`.
9. **Cryptography**: read both formats; for a revision, follow the format of the existing content key (v3 → SEIPD v1, v6 → SEIPD v2 AES-GCM); never AEAD for name, passphrase, xattr; v4 node keys locked with iterated-salted S2K, never Argon2. **The OpenPGP library chosen in Rust must be able to produce PKESK v6 and SEIPD v2 AES-256-GCM**, otherwise it will be impossible to modify a file created by an official client since June 2026.
10. **Password**: fix and test the encoding (UTF-8, no implicit normalization) with non-ASCII characters against the go-srp vectors.
11. **Classify errors by (HTTP status, code)**: `200501` with 422 is permanent, with 5xx transient.
12. **Follow the SDK rather than the Go clients.** The two Go libraries show what happens to a client that falls behind: deprecated routes, exemption, interoperability regressions. The next breaking change ("Crypto V2" model) is already in the SDK types (`driveTypes.ts:4984-5002`, `5050-5066`; routes `/drive/v3/…` `:556`, `:1056`, `:1113`).

## 5. Lessons for our fake server in Rust

### 5.1 Real-server checks to reproduce

| # | Behavior | Evidence | Certainty |
|---|---|---|---|
| 1 | `x-pm-appversion` mandatory; codes 5001 (missing) and 5003 (too old) | `go-proton-api/response.go:25-26`, `server/router.go:170-186` | codes **[V]**; actual HTTP status unknown. A `Code=2028` with 422 was also observed with the message "This version of the app is no longer supported" (issue #9764) **[R]** |
| 2 | Wrong password or wrong SRP proof: 422, `Code=8002` | constant `response.go:28`; log of #9207 | **[R]** |
| 3 | Single-use SRP session | `server/backend/api_auth.go:51` | behavior of the Go fake server; **[S]** for the real one |
| 4 | Human verification: 422, `Code=9001`, `Details.HumanVerificationMethods`, `Details.HumanVerificationToken`; replay with two headers | `response_test.go:104-125`, `hv.go` | shape **[V]**; trigger conditions unknown |
| 5 | 2FA: `2FA.Enabled` as a bit mask, `POST /auth/v4/2fa` | `manager_auth_types.go:74-80`, `auth.go:9-13` | **[V]** on the client side |
| 6 | `GET /core/v4/keys/salts` refused outside the window following a password login (403, insufficient scope; `Details.MissingScopes` on the web side) | `Proton-API-Bridge/common/keyring.go:42-45`, `README.md:36`; `WebClients/packages/shared/lib/api/helpers/withApiHandlers.ts:111-119` | **[R]** + **[V]** on the web side |
| 7 | Expired access token: 401; refresh with rotation; single-use refresh token; reuse: 400, `Code=10013` | `client.go:142-151`, `183-194`; `response.go:31`; #9880 | mechanism **[V]**, codes **[R]** |
| 8 | 429 with `Retry-After` in seconds; body `Code=2011` | `response.go:147-170`; #9880 | **[V]** + **[R]** |
| 9 | Uniqueness of the name hash within a folder, drafts included: 422, `Code=2500`, `Details {ConflictLinkID, ConflictRevisionID, ConflictDraftRevisionID, ConflictDraftClientUID}` | `henrybear327-go-proton-api/link.go:51-59`; `sdk/…/driveTypes.ts:6949-6977`, `9605-9611`; `upload/manager.ts:261-324` | **[V]** in two clients |
| 10 | `checkAvailableHashes`: `AvailableHashes` and `PendingHashes` (drafts, filterable by `ClientUID`) | `driveTypes.ts:668-673`, `4448-4461`; `nodes/apiService.ts:628-658` | **[V]** |
| 11 | Only one revision draft per file: 409 when creating a second one | `driveTypes.ts:1140-1151`, `9761-9769`; `response.go:42` of the fork | **[V]** |
| 12 | Draft link: listing its revisions gives 422, `Code=2501`; you do not delete the draft revision of a draft link, you delete the link | `rclone-Proton-API-Bridge/file_upload.go:26-30`; `driveTypes.ts:1012-1015`; #10347 | **[V]** + **[R]** |
| 13 | Deleting an active revision: `Code=2511` | `driveTypes.ts:1014` | **[V]** (embedded documentation) |
| 14 | `delete_multiple` outside the trash is reserved for drafts | `driveTypes.ts:585-590` | **[V]** |
| 15 | Parent missing or in the trash: 2501; permissions: 2011; too many children: 200300; depth: 200301; quota: 200002 | `driveTypes.ts:9605-9611`, `8891-8902`; `apiService/errorCodes.ts:17-41` | **[V]** |
| 16 | Batch operations: 200 response with `Responses[{LinkID, Response{Code, Error}}]` | `link_folder.go:44-68`; `nodes/apiService.ts:716-738` | **[V]** |
| 17 | Rename and move with `OriginalHash`; out of sync: code 2000; `NameSignatureEmail` required on move | `nodes/apiService.ts:364-385`; `rclone-go-proton-api/link_file_types.go:37-58` | **[V]** |
| 18 | Verification data: `GET …/revisions/{r}/verification` → `VerificationCode`, `ContentKeyPacket`; token = base64(code XOR first 32 bytes of the encrypted block, padded with zeros) | `driveTypes.ts:5185-5194`, `5229-5232`; `upload/cryptoService.ts:225-227` | **[V]** |
| 19 | Verification code = last 32 bytes of the content key packet | `upload/blockVerifier.ts:63-65` ("small file" path) | **[V]** for this path; **[S]** for the `/verification` route |
| 20 | Without a valid token, storage refuses the block: 422, `Code=200501` | forum 52545, 53519 | **[R]** |
| 21 | Consecutive block indexes starting at 1 | `driveTypes.ts:5234` | **[V]** |
| 22 | The server computes the SHA-256 of each received block itself and returns it in `Block.Hash` | `driveTypes.ts:5244-5254`, `6978-6981` | **[V]** |
| 23 | Empty block refused: 400, `Code=2003` "Upload file empty" | #10347 | **[R]** |
| 24 | Commit: `ManifestSignature` mandatory; `SignatureAddress` must be the address of the share member; `BlockList` and `State` ignored | `driveTypes.ts:4940-4983` | **[V]** |
| 25 | Revision states 0, 1, 2; committing makes the revision active and the old one obsolete | `nodes/apiService.ts:116-120`; `driveTypes.ts:1005-1009` | **[V]** |
| 26 | Format consistency: a SEIPD v1 revision on a file with PKESK v6 is rejected | forum 53609 messages 11 and 14 | **[R]** |
| 27 | The server checks that `ContentKeyPacket` is encrypted to `NodeKey` ("Could not verify the nodeKey was used for encrypting contentKeyPacket"), a check since relaxed | forum 53609 message 18 | **[R]** |
| 28 | Constants: block ≤ 5,300,000 bytes, thumbnail ≤ 69,632, xattr ≤ 65,535, upload token 3 h, download token 30 min, draft 4 h | `driveTypes.ts:3312-3325` | **[V]** |
| 29 | Success: `Code` 1000, 1001 (batch) or 1002 (asynchronous), in the body and in the `x-pm-code` header | `apiService/errorCodes.ts:9-21`; `driveTypes.ts:9342-9344` | **[V]** |
| 30 | Volume events: `EventID`, `More`, `Refresh`, types 0 to 3, flags `IsTrashed`, `IsShared` | `events/apiService.ts:80-108` | **[V]** |

### 5.2 Faults to be able to inject

Reuse the levers of the Go fake server (§1.6) and add the failures observed with rclone:

- 429 with a short, long, missing, or unreadable `Retry-After`;
- 502 and 503 on storage in the middle of an upload;
- connection cut after the commit request is received, to force the "was the revision committed?" check;
- pre-existing draft, our own (same `ClientUID`) or that of another client;
- simultaneous 401 on several requests, to exercise the shared refresh;
- refresh replayed with an already consumed token (400, 10013);
- 9001 at login;
- `Refresh: true` and `More: true` on events;
- upload links returned in a different order than requested;
- download token expired midway through a file.

### 5.3 What we cannot know without a real account

- Whether our `x-pm-appversion` will be accepted as is, subjected to a CAPTCHA, or subjected to checks from which rclone is exempt.
- The HTTP statuses and the exact shape of `Details` for most validation errors.
- Whether the server cryptographically verifies anything (signature of the manifest, of the passphrase, of the name; algorithm and version of the keys; armor), beyond the two checks reported at lines 26 and 27.
- The exact semantics of `VerificationCode` on the `/verification` route (line 19).
- The rate limits per route and the values of `Retry-After`.
- The real lifetime of the access token (about 25 minutes according to #9880 **[R]**) and the scopes after a refresh.
- The retention of events and the conditions for `Refresh`.
- The behavior of an account whose primary address key is post-quantum.
- The schedule for removing deprecated routes and for switching to the "Crypto V2" model.

### 5.4 Recommendations

1. Our fake server must be **stricter than the real one wherever we have a doubt**: require the verification token, consecutive indexes, `VolumeID`, a non-empty `ManifestSignature`, PKESK/SEIPD consistency, and distinct salts for SRP and for the keys.
2. It must **answer like the real one on shape**: `Code` in every body, errors as `{Code, Error, Details}`, the `Date` header, batch responses with 1001.
3. Each rule in table 5.1 must carry its source and its level of certainty in the fake server's code, so we know what to revise after the first live test.
4. The first live test must start with the login alone, with the written instruction for the 9001 case, then reads, before any upload.

## Uncertainties

- **Nothing was compiled.** The `main.go` sketch follows the signatures I read, but the module's pseudo-version and the dependency resolution remain to be checked with a `go build` outside `refs/`.
- **Commit dates** are taken from GitHub's atom feeds, for lack of `git log`. I did not check which commit the `v1.0.5` tag of `rclone/Proton-API-Bridge` corresponds to, which rclone `master` requires; my clone is at `HEAD` of `master`.
- **Forum messages**: the statements attributed to Proton come from accounts that present themselves as such on forum.rclone.org; the rclone author treats them as such and `dlaumen` is credited in the changelog. They do not bind Proton and may be out of date.
- **rclone's exemption**: I infer that it is tied to the application identifier; Proton does not say explicitly what it applies to.
- **Verification code**: equality with the last 32 bytes of the content key packet is established only for the SDK's "small file" path.
- **Issue #9622**: cause not established; the SDK code contradicts its author's explanation. A difference in Unicode normalization of names is a lead that I have not verified (no normalization call found in `sdk/client`).
- **Issue #9764** (`Code=2028`): the user says they resolved it by enabling 2FA on their account; I do not know what this code really means.
- **resty**: the capping of `Retry-After` at `RetryMaxWaitTime` is cited from memory.
- **Production**: the shape of the address key token (hexadecimal) and the value of the key `Flags` are cited from memory, not verified here.
- **Off-topic, not explored**: the other third-party Rust repositories that appeared in `refs/` while I was working (`proton-sdk-rs`, `narrrl-*`); I only noted in them the URL `https://verify.proton.me/?methods=…&token=…` for human verification (`proton-sdk-rs/crates/proton-sdk/src/api.rs:66`), to be confirmed elsewhere.
