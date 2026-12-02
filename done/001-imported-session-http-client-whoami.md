# 001 — Imported session, HTTP client and `pdrive whoami`

Depends on: —

## Objective

The smallest thing that works end to end: `pdrive whoami --session-file <file>` loads an existing
session, talks to the Proton API with the right headers, refreshes the session if the access token
has expired **by immediately rewriting the file**, and prints the account name and the space used.
This lays down the HTTP client, the error envelope, the route allowlist, the `SessionStore` port,
the skeleton of the fake server and the first live test (read-only).

## Context

- `ARCHITECTURE.md` § 4.1, 4.2, 14; `BRIEF.md`, section "Tests on Louis's real account".
- Note 04: § 1 (URL, envelope), § 2 (headers), § 7 (session, refresh, rotation), § 13 (rclone/go-proton-api
  session format).
- Note 08 § 5.1 (rules of the real server to reproduce: lines 1, 7, 8, 29).
- Session file format: JSON with `client_uid`, `client_access_token`,
  `client_refresh_token`, `client_salted_key_pass` (base64), `username`. Keep unknown fields as they
  are when rewriting.

## Work

1. `pdrive-proton`, module `api`:
   - blocking HTTP client (`ureq`, rustls), base `https://drive-api.proton.me/` hard-coded, another
     base only through an explicit constructor (tests);
   - headers `x-pm-appversion: external-drive-pdrive@<CARGO_PKG_VERSION>-alpha`,
     `User-Agent: pdrive/<version> (Linux)`, `Accept: application/vnd.protonmail.v1+json`,
     `x-pm-uid` + `Authorization: Bearer` if authenticated;
   - envelope decoding (`Code` 1000/1001/1002; error `{Code, Error, Details}` → enum of known
     codes, `Unknown(code)` otherwise);
   - **route allowlist** (ARCHITECTURE § 4.1): any other route is refused locally, before anything
     is sent;
   - retry policy for reads only: 429/503 with `Retry-After` (cap 5 min, 10 s if absent), 5xx and
     transport errors with exponential backoff with jitter, bounded number of attempts; a write is
     never replayed;
   - recording of the server time (`Date` header, maximum observed).
2. Module `session`: types `Session`, `AccessToken`, `RefreshToken`, `KeyPassphrase` **without**
   revealing `Debug`/`Display`; port `SessionStore { load, save }`; adapters
   `FileSessionStore` (rclone format; atomic write: temporary file in the same folder, mode
   0600, `fsync`, `rename`, `fsync` of the folder; exclusive `flock` on the **parent folder**
   held for the lifetime of the object, clear refusal if already taken) and `MemorySessionStore`.
   On 401: a single refresh (`POST auth/v4/refresh`), **saving the new pair
   before any other request**, a single replay; failure → "session expired" error, no further
   requests.
3. `GET core/v4/users` → `UserInfo { name, used_space, max_space }` (dedicated types).
4. `fake-proton`: `tiny_http` server on `127.0.0.1:0` (free port), in-memory state, routes
   `core/v4/users` and `auth/v4/refresh`; requires a well-formed `x-pm-appversion` (5001 otherwise);
   controllable access token expiry; rotation of single-use refresh tokens (a replayed refresh
   token → 400, `Code` 10013); injection of 429 with `Retry-After`, 503, delay.
5. `pdrive whoami [--session-file <path>]` (or `PDRIVE_SESSION_FILE`): prints
   `Logged in as <name>` and `Used <x> of <y>`. Without a session: clear message, code 1. The output
   never contains a token. "Third-party application" warning in `--help`.
6. Live test `crates/proton/tests/live_whoami.rs`, `#[ignore]`, reads `PDRIVE_LIVE_SESSION`:
   reads `core/v4/users` with the existing session; on 401, a single refresh and rewrite of the
   file; prints only "whoami OK" (no name, no token). Stops dead (named failure) on 9001, 401 after
   refresh, or an unexpected code.

## Acceptance criteria

- Tests against the fake server:
  - the expected headers are present on every request (the fake server checks them);
  - expired access token → a single refresh, session file rewritten **before** the replay (the fake
    server observes that the file already contains the new token when the replayed request
    arrives), unknown fields kept, mode 0600;
  - refresh refused → "session expired" error, no other request;
  - two `FileSessionStore` on the same file: the second fails to take the lock;
  - 429 with `Retry-After: 1` → one wait then success; repeated 503 → give up after the bounded
    number of attempts;
  - a route outside the allowlist (e.g. `mail/v4/messages`) is refused without a network request;
  - no `Debug` of a session contains the value of a token (test on the formatted output).
- Binary test (`crates/pdrive/tests/`): `pdrive whoami --session-file` against the fake server
  (base overridden by `PDRIVE_API_URL=http://127.0.0.1:…`, refused if it is not `127.0.0.1`).
- `./gate.sh` green. The live test is run **once** (exact command in `CLAUDE.md`,
  § 14: the variable is passed through `cargo --config env…` so that the command starts
  with `cargo`):
  `cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' test -p pdrive-proton --test live_whoami -- --ignored --test-threads=1`,
  and its result (success, refresh observed or not, exact error without secrets) is recorded in the
  implementation notes. If the refresh fails: do not retry, note it.

## Files concerned

`crates/proton/Cargo.toml`, `crates/proton/src/{lib.rs,api.rs,session.rs,account.rs}`,
`crates/proton/tests/live_whoami.rs`, `crates/fake-proton/{Cargo.toml,src/lib.rs}`,
`crates/pdrive/{Cargo.toml,src/lib.rs,src/main.rs,tests/cli.rs}`.

## Out of scope

Keys, Drive, Secret Service, SRP login.

## Implementation notes

### Done

- `pdrive-proton::api`: blocking `ApiClient` on `ureq` 3 (rustls, webpki roots, no gzip),
  base `https://drive-api.proton.me/` hard-coded; `ApiBase::loopback` accepts only
  `http://127.0.0.1:<port>/` (tests; refuses `localhost`, another host, a path, port 0). Headers
  `x-pm-appversion: external-drive-pdrive@0.1.0-alpha`, `User-Agent: pdrive/0.1.0 (Linux)`,
  `Accept: application/vnd.protonmail.v1+json`, `x-pm-uid` + `Authorization: Bearer`. Envelope:
  success = 2xx **and** `Code` 1000/1001/1002; otherwise `ApiFailure { status, code: Option<ApiCode>,
  message }` (server message capped at 300 characters, never interpreted); `ApiCode` covers the
  codes of ARCHITECTURE (+ 2001, 5002, 8002, 9002, 10002, 10003), `Unknown(n)` otherwise.
  Redirects are never followed; environment proxy in production, none toward the fake server.
- Allowlist: `Route::new(method, path)` is the only way to designate a request, by exact match;
  `mail/v4/messages`, `core/v4/settings`, `drive/photos/…`, `DELETE …/trash`, `..`, query string:
  refused before anything is sent.
- Retry (`NetworkPolicy`, `PRODUCTION` = 5 attempts): GET only; 429/503 → `Retry-After` in seconds
  (cap 5 min, 10 s by default); other 5xx and transient transport errors (I/O, timeout, DNS,
  connection) → exponential backoff 1 s → 5 min with jitter in `[d/2, d]` (randomness drawn from
  `RandomState`, no dependency). Any POST (including the refresh) is sent only once.
- Server time: `Date` header (IMF-fixdate, strict and tested in-house parser), maximum observed,
  `ApiClient::server_time()`.
- `pdrive-proton::session`: `Uid`, `AccessToken`, `RefreshToken`, `KeyPassphrase` (zeroize,
  `Debug` = `<redacted>`, no `Display`); port `SessionStore { load, save }` (dedicated errors
  wrapping those of the adapter); `MemorySessionStore`; `FileSessionStore` (rclone format, unknown
  fields kept, canonical base64 required so that the rewrite is identical, atomic write
  `.<name>.pdrive-tmp` 0600 + `fsync` + `rename` + `fsync` of the folder, exclusive non-blocking
  `flock` on the parent folder held by the object).
  `AuthenticatedClient`: on 401, a single refresh under lock, save **before** the replay, a single
  replay; refusal (400/401/422) or 401 after refresh → final `SessionExpired` with no further
  request; save failure → no request until a save has succeeded; 9001/429/5xx/network on the
  refresh → temporary error, tokens kept; 10002/10003 → no refresh.
- `pdrive-proton::account::fetch_user_info` (`GET core/v4/users`) → `UserInfo { name, used_space,
  max_space }` (name, or address if the account has no name; the parse error never quotes the
  body).
- `fake-proton`: `tiny_http` on `127.0.0.1:0`, in-memory state, request journal, `on_request` hook
  (called before the response: used to observe the contents of the session file when the replayed
  request arrives), `x-pm-appversion` required (missing: 400/5001; malformed: 400/2064), `Accept`
  and `User-Agent` required (stricter than the real one), `core/v4/users`, `auth/v4/refresh` with
  rotation and consumed tokens (400/10013), controllable expiry, injectable faults (status +
  `Retry-After`, delay handled on a separate thread). Each rule cites its source and its certainty.
- `pdrive whoami [--session-file <PATH>]` (or `PDRIVE_SESSION_FILE`): `Logged in as <name>` /
  `Used 1.2 GiB of 500 GiB` (binary units); without a session: message and code 1; session expired:
  "Signed out… Sign in again."; `PDRIVE_API_URL` accepted only on `127.0.0.1`. The CLI moves to
  `clap` (planned by ARCHITECTURE); the general help and that of `whoami` carry the notice required
  by the SDK, "This is a third-party application not officially supported by Proton." (the existing
  test now checks this exact sentence).
- Tests: unit (base, allowlist, envelope, codes, retry delays, backoff, dates, size format, the
  fake's appversion rules), integration against the fake server
  (`crates/proton/tests/{api,session}.rs`) covering each acceptance criterion, binary
  (`crates/pdrive/tests/cli.rs`).

### Choices

- **Exact** allowlist rather than "`drive/…` except families": safer, and each Drive route enters
  deliberately with its own ticket (ARCHITECTURE § 4.1 updated, instruction added to
  ticket 003).
- `flock` and `fsync` of the folder via the standard library (`File::try_lock`, Rust ≥ 1.89):
  `rustix` is not needed here (ARCHITECTURE § 2 updated). New dependency `zeroize`
  (already transitive via rustls).
- Refresh with `x-pm-uid` alone (like muon, Proton's Rust client), without the old bearer.
- The user name in the session file is not modeled (YAGNI): it is kept as an unknown
  field.
- The integration test helpers are under `#![cfg(test)]` so that the already configured
  `allow-unwrap-in-tests` rule in `clippy.toml` applies to them; no lint rule was relaxed.

### Known limitations

- No global rate limiter yet (deferred to ticket 003, noted in ARCHITECTURE).
- `Retry-After` in HTTP date format is treated as absent (10 s); Proton sends seconds.
- The lock only protects against other `FileSessionStore` instances (pdrive); rclone or another tool
  that ignored the lock could still consume the refresh token (rclone no longer uses this
  file, according to the BRIEF).
- Refusing to run `whoami` when the daemon holds the session will come with the daemon.

### Live test (28 Nov, a single run)

Exact command from the ticket (`live_whoami`, `--nocapture` added to see the result line):
`test whoami_on_the_real_account ... whoami OK (refreshes: 1)`, in 0.32 s. The imported access
token had expired (401), **the refresh under our `x-pm-appversion` was accepted**, the
new pair was written to `live-session.json` before the replayed request, which succeeded. No
9001, no 429. No name, token, or quota displayed. The mode of the rewritten file and the absence of
a temporary file could not be verified directly (listing this folder outside the repository was
refused by the environment); they are guaranteed by the code and verified by the test
`expired_access_token_is_refreshed_once_and_saved_before_the_replay`.
