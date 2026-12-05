# ARCHITECTURE.md — `pdrive`, Proton Drive sync client for Linux

Reference document of the project. Written during phase 0 (the night of 27 to 28 November 2026)
from the brief and from the research (`RESEARCH.md`, `docs/research/`). The brief is the request
of Louis, the project's author and first user; it is not part of this repository. Any ticket that
changes a decision below updates this document in the same commit.

The other documents (ticket 024): `README.md` (the landing page), `docs/USER_GUIDE.md` (the user
guide), `docs/first-run.md` (a careful first run on a real account, step by step),
`docs/DEVELOPER_GUIDE.md` (code map, tests, deployment; it refers back here for
decisions), `CHANGELOG.md`. This document remains the reference for decisions and algorithms.

Product name: **`pdrive`** (single binary: daemon + CLI). The name does not contain "Proton": the
SDK forbids third-party applications from using the brand (`refs/sdk/README.md`). The help and any
credentials prompt display: *"pdrive is a third-party application, not supported by Proton."*

---

## 1. What we are building

A `systemd --user` daemon that keeps **an ordinary local folder** (`~/ProtonDrive` on Louis's
machine, chosen by `pdrive init --local`) synchronized in both directions with **a folder of "My
files"** (the root by default), like the Dropbox client: live local detection (inotify), remote
detection through Drive events, lossless conflicted copies, deletions sent to the trash, recovery
after a network cut, suspend, or crash. A CLI (`pdrive status`, `filestatus`, `exclude`,
`start`/`stop`, `login`…) talks to the daemon through a Unix socket; `pdrive status --json --follow`
feeds a plugin for the Omarchy bar (Quickshell).

Guiding principles, in the order in which they settle conflicts:

1. **No data loss or corruption.** When in doubt, wait; do not destroy. Every deletion goes to a
   trash (Proton or XDG). Every local write is atomic.
2. **Format exactly that of the official clients** (crypto delegated to Proton's crates).
3. **Security of secrets**: no password stored; session and key passphrase in the Secret Service.
4. **Simplicity**: synchronous, standard-library threads and channels, a single binary, no embedded
   runtime, no speculative configuration.
5. **Growth by layers**: each ticket delivers a version that works.

---

## 2. Language and dependencies

**Stable Rust** (2024 edition, 1.98.1 on the machine; floor 1.96). No `unsafe`
(`unsafe_code = "forbid"` in the workspace).

**No async, no tokio.** The daemon is a small number of threads that communicate through
`std::sync::mpsc`; HTTP is blocking. Reasons: the useful parallelism is low (a few simultaneous
transfers, an event loop every 30 s), blocking code is simpler to read, test, and debug, and it is
in the spirit of Louis's "talk directly to the kernel".

Dependencies kept (each justified by a comment in the `Cargo.toml` that introduces it; a ticket
adds only those it needs):

| Crate | Where | Why |
| --- | --- | --- |
| `proton-rpgp`, `proton-srp` (git `ProtonMail/proton-crypto-rs`, `rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`) | `pdrive-proton` | Proton's exact crypto (OpenPGP with the Proton profile, AEAD/SEIPDv2, SRP). Foundation of the official C# SDK's crypto. See RESEARCH § 4–5. |
| `sha2`, `sha1`, `hmac` (RustCrypto) | `pdrive-proton`, `pdrive` | SHA-256 of blocks and of the manifest, SHA-1 of the content (Proton digest), HMAC-SHA256 of names. |
| `base64` | `pdrive-proton` | API encodings; key passphrase of the imported session file. |
| `zeroize` | `pdrive-proton` | Wiping of secrets (tokens, key passphrase) on release, without `unsafe` on our side; already in the tree through rustls. |
| `getrandom` | `pdrive-proton`, `pdrive` | Random passphrases (32 bytes) and identifiers; `.pdrive/root-id` marker (ticket 012). |
| `serde`, `serde_json` | everywhere except `engine` | API JSON, IPC, imported session file. |
| `ureq` (3.x, rustls) | `pdrive-proton` | Minimal blocking HTTPS client; no runtime. |
| `rusqlite` (0.43, `bundled`, no default features) | `pdrive` | Transactional state database (WAL, `synchronous=FULL`). `bundled`: same SQLite in test and in production. |
| `rustix` | `pdrive` | System calls without `unsafe`: `renameat2(RENAME_EXCHANGE / RENAME_NOREPLACE)`, `SO_PEERCRED`; inotify (`fs::inotify`, ticket 017: rather than the `inotify` crate, one dependency fewer for the same wrapper) and `poll(2)` (`event`). (Directory `flock` and `fsync` come from the standard library: `File::try_lock` since Rust 1.89, `File::sync_all` on an opened folder.) |
| `signal-hook` (`iterator`) | `pdrive` | The daemon's `SIGTERM`/`SIGINT` handed to a thread (ticket 017): installing a signal handler requires `unsafe`, forbidden on our side; `libc` is already in the tree. |
| `dbus-secret-service` (4.2, `crypto-rust`) | `pdrive` | Synchronous Secret Service through libdbus (present on the machine), secret encrypted on the bus (Diffie-Hellman session). Ticket 020: used directly rather than through `keyring-core` (a cross-platform abstraction of no use for a single store on a single platform); `zbus` rejected (async runtime). |
| `clap` (derive) | `pdrive` | About fifteen subcommands, consistent help and errors. |
| ~~`rpassword`~~ | — | Rejected at ticket 020: echo is turned off by `rustix::termios` (already in the tree), and an input that is not a terminal (tests) is read as is. |
| `thiserror` | everywhere | Less boilerplate for the error types dedicated to each function. |
| `proptest` (dev) | `engine`, `pdrive` | Seeded property tests. |
| `tempfile` (dev) | `pdrive`, `pdrive-proton` | Temporary test folders. |
| `tiny_http` | `fake-proton` (tests only) | Minimal synchronous HTTP server for the Proton fake server. |
| `proton-srp` | `fake-proton` (tests only) | Server side of Proton's SRP (`ServerInteraction`) and its bcrypt (ticket 020): the client's login is checked against the real algorithm, not against a copy of its own. |
| `peak_alloc` (dev) | `pdrive-proton`, `pdrive` | Global test allocator that counts the live heap bytes and their peak (ticket 007): memory bounds of transfers measured in bytes, deterministic; writing it ourselves would require `unsafe`. |

Rejected: `jiff` (planned in phase 0 for the RFC 3339 dates of the extended attributes; ticket 003
reads them with about a hundred lines of integer arithmetic, `pdrive-proton/src/time.rs` and
`ModificationTime::parse_rfc3339`, covered by tests: two fixed formats, in UTC, do not justify a
date library), tokio/reqwest (async not needed), `notify` (abstraction), `trash` (the XDG trash
specification fits in about a hundred lines and we want to control the case of multiple file
systems), `tracing` (the daemon writes to stderr with the `sd-daemon` level prefixes
`<3>`/`<4>`/`<6>`/`<7>`, which journald understands; no dependency), `sd-notify` (sending
`READY=1` through the standard library's `UnixDatagram`), `proton-*` crates from crates.io
(republished by a third party), `proton-sdk`/`proton-drive-rs` (see RESEARCH § 4).

**Build profile.** Dependencies are optimized (`opt-level = 2`) even in `dev` and in test
(`[profile.dev.package."*"]` of the root `Cargo.toml`): unoptimized crypto is dozens of times
slower (S2K unlocking of each node key); a listing of 130 nodes went from 28 s to 0.5 s. Our own
crates remain unoptimized.

**Proton registry.** The official cargo registry (`sparse+https://rust-registry.proton.me/index/`)
publishes more recent versions than the GitHub mirror. Using it requires a
`.cargo/config.toml` (`[registries.proton] index = "…"`) that the phase 0 environment could not
write. To switch: create this file, replace `git = …, rev = …` with
`version = "=X.Y.Z", registry = "proton"`, re-read the diff of `Cargo.lock`.

---

## 3. Components

```
crates/
  engine/       pdrive-engine   Pure domain: model, reconciliation, conflicts, decisions on
                                remote events, guards, state aggregation. No I/O,
                                no dependencies (except proptest in dev).
  proton/       pdrive-proton   Remote adapter: the only crate that talks to Proton.
                                  api/      HTTP, headers, error envelope, retry
                                            policy, route allowlist, throughput
                                  session/  tokens, refresh, storage (SessionStore port,
                                            "imported session" file adapter)
                                  crypto/   ONLY module that imports proton_rpgp / proton_srp;
                                            Drive-level operations with our own types
                                  account/  user, addresses, key unlocking, SRP
                                  drive/    My files share, nodes, names, xattr, listing,
                                            metadata, download, upload, events
                                tests/live_*.rs: #[ignore] live tests
  fake-proton/  fake-proton     In-memory HTTP fake Proton server + test account factory.
                                Test dependency only.
  pdrive/       pdrive          Application: CLI, daemon, SQLite state database, local file
                                system (scan, inotify, atomic writes, XDG trash),
                                sync orchestrator (LocalFs / RemoteDrive ports),
                                IPC, Secret Service, tracked state for the bar.
```

Dependencies between crates: `pdrive → pdrive-engine`, `pdrive → pdrive-proton`,
`pdrive-proton` and `pdrive` → `fake-proton` in `dev-dependencies` only. `pdrive-engine` depends
on nothing: it knows neither Proton, nor SQLite, nor the disk.

Put in place at ticket 014 in `pdrive`: `remote.rs` (`RemoteDrive` port, errors that say what to
do: `Changed`/`NameTaken`/`RevisionChanged` = replan, `Busy`/`Unconfirmed`/`Failed` =
later, `SignedOut` = stop everything, `Unreachable` = stop the execution, offline — for writes
since ticket 027), `remote/proton.rs` (adapter over `DriveClient`),
`remote/memory.rs` (`MemoryDrive`, test double with the Proton rules that matter: unique names
among active children, revision only on the active one, trash that keeps, children of a folder in
the trash left active beneath it, all revisions kept; failures
`fail_next_write`, `lose_next_answer`, `cut_off_next_write`), `sync/` (orchestrator, § 9),
`local_time.rs` (local time, § 8.3).

Revised at ticket 015: the port no longer lists the synced folder in full. It reads the root
(`observe_root`, root guard), the volume's event stream (`latest_event`,
`events_since` → `EventPage::{Events, Refresh}`, errors `CursorRefused` 2061 and
`VolumeUnavailable` 2501), nodes by ID, decrypted under the synced root only
(`read_nodes`), their placement in the clear (`read_placements`), the children of a folder by IDs
(`list_children`), and says by how much a re-read may lag behind a write
(`read_delay`: 3 s against Proton, 0 against the fake server, which has no replicas). The
decisions are in `pdrive-engine` (`remote_decision.rs`, § 6.6); their orchestration is in
`sync/remote_mirror.rs` (§ 7.2). `MemoryDrive` has become a volume: a "My files" above
the synced root, nodes elsewhere, the event stream as Proton writes it (one
event per link, none for descendants, opaque unordered IDs) and its failures (short,
repeated, or reversed pages; forgotten or refused cursor; unreachable or silent stream, `More`
without progress; failing or late re-reads, by count or by duration; changes without
events).

Hexagonal architecture: the engine is a set of **pure functions**
(`(synced state, local observation, remote mirror) → plan`). The `pdrive` orchestrator
reads the state through two ports — `LocalFs` (implemented on the real disk and in memory for tests)
and `RemoteDrive` (implemented on `pdrive-proton` and in memory) — executes the plan action by
action and records the results. The ports are defined in `pdrive` (where the orchestration lives),
with only the current needs (no "just in case" abstraction).

### Data flow

```
inotify ──► chemins sales ─┐
scan local ────────────────┤                          ┌──► actions locales (LocalFs)
                           ├─► observation locale ─┐  │
                           │                       ├─► réconciliation pure ─► plan ─┤
événements Drive ─► nœuds ─┴─► miroir distant ─────┘     (pdrive-engine)           │
 (curseur)        à relire     (SQLite)          ▲                                  └──► actions distantes (RemoteDrive)
                                                 │                                          │
                          état synchronisé (SQLite) ◄──── résultat de chaque action ◄───────┘
```

---

## 4. Proton client (`pdrive-proton`)

### 4.1 HTTP

- Base: `https://drive-api.proton.me/`, hard-coded. A test constructor accepts another base; the
  binary accepts an override (`PDRIVE_API_URL`) only if it points to `127.0.0.1` (end-to-end tests
  of the binary against the fake server): the SDK README requires the official domains.
- Headers on every request: `x-pm-appversion: external-drive-pdrive@<version>-alpha` (name in
  lowercase without a hyphen, otherwise 400/2064), `User-Agent: pdrive/<version> (Linux)`,
  `Accept: application/vnd.protonmail.v1+json`, and for authenticated requests `x-pm-uid` +
  `Authorization: Bearer`. Never `x-pm-drive-sdk-version` (we do not use the SDK).
- Envelope: success `Code` 1000/1001/1002; error `{Code, Error, Details}` decoded into a typed error
  (enum of the known codes: 2000 out of sync, 2011 permissions, 2028 block, 2032, 2061, 2064, 2500
  already exists, 2501 not found, 2511, 5001/5003 version, 8002, 8100 SSO, 9001 human
  verification, 9002, 10013, 33102/33103 unknown or external address from `core/v4/keys/all`,
  200002 quota, 200300/200301, 200501; anything else as `Unknown(code)`). The server text is never
  interpreted; when displayed, it first goes through `api::displayable` (bounded, with no control
  characters or bidirectional formatting characters: a server cannot send an escape sequence to the
  terminal), like the value of a rejected identifier (`ids.rs`).
- **Route allowlist** (`api::ALLOWED_ROUTES`): a request can only be expressed as a `Route`, which
  can only be built from the list; matching is **exact** (method + path, no prefix, no `..`, no
  free-form query string). Today: `auth/v4` (info, auth, 2fa, refresh, logout), `core/v4/users`,
  `core/v4/addresses`, `core/v4/keys/salts`, `core/v4/keys/all`, since ticket 003
  `GET drive/v2/shares/my-files`, `GET drive/v2/volumes/{id}/folders/{id}/children`,
  `POST drive/v2/volumes/{id}/links`, and since ticket 005 the metadata writes (`Effect::Writes`):
  `POST drive/v2/volumes/{id}/folders`, `PUT drive/v2/volumes/{id}/links/{id}/rename`,
  `PUT drive/v2/volumes/{id}/links/{id}/move`, `POST drive/v2/volumes/{id}/trash_multiple`,
  `PUT drive/v2/volumes/{id}/trash/restore_multiple` (a test checks that `trash/delete_multiple`,
  `delete_multiple`, `remove-mine` and emptying the trash remain refused), and since ticket 006
  `GET drive/v2/volumes/{id}/files/{id}/revisions/{id}` (parameters `PageSize`, `FromBlockIndex`)
  and the `Email`, `InternalOnly` parameters of `core/v4/keys/all`, and since ticket 007 the upload:
  `POST drive/v2/volumes/{id}/files` (draft), `GET drive/v2/volumes/{id}/links/{id}/revisions/{id}/verification`
  (read), `POST drive/blocks`, `PUT drive/v2/volumes/{id}/files/{id}/revisions/{id}` (commit), all
  `Writes` except the read, and since ticket 008 `POST drive/v2/volumes/{id}/files/{id}/revisions`
  (draft of a new revision). `delete_multiple` (**permanent** deletion, reserved for drafts by the
  API) remains refused by `Route::new`: only `Route::delete_own_drafts`, `pub(crate)`, builds it,
  and only the upload calls it, for **its own** draft re-read as such (§ 4.5). Likewise
  `DELETE drive/v2/volumes/{id}/files/{id}/revisions/{id}` (E9), which deletes a revision draft
  **but also an obsolete revision** (the file's history): refused by `Route::new`, built only by
  `Route::delete_own_revision_draft`, called only for a revision draft of this machine re-read as
  `State = 0` just before. The error envelope decodes the `Details` of a 2500 (`ConflictDetails`,
  boxed: `ConflictLinkID`, `ConflictRevisionID`, `ConflictDraftRevisionID`,
  `ConflictDraftClientUID`, each kept only if well-formed); an unreadable or empty `Details` (`[]`)
  never masks the code. A `{id}` pattern matches exactly one opaque identifier segment
  (`[A-Za-z0-9_=-]{1,256}`, base64 URL); identifiers received from the server are validated the
  same way as soon as they are read (`ids.rs`: `VolumeId`, `ShareId`, `LinkId`, `RevisionId`), so
  a booby-trapped `LinkID` (`../../mail`) never becomes a path. Query parameters are typed
  (`QueryName`), allowed route by route, each with its own value rule (opaque identifier, integer
  with no leading zero, address with no space or control character, `1`), and every value is
  percent-encoded outside unreserved characters (an identifier's `=` becomes `%3D`, the form
  accepted by the real server; an address's `+` and `@` become `%2B`, `%40`). Each route carries
  its effect (`Effect::ReadOnly` / `Writes`): it, and not the method, decides on replay. The
  `drive/…` routes are added **one by one** by the ticket that needs them, never by family; these
  will never be added: photos, devices, invitations, members, public links, shares (creation,
  deletion), trash (empty, permanently delete). Block storage has its own guard (ticket 006,
  `api::BlockUrl`): a `BareURL` is followed only if it is `https://<host>.proton.me/…` (host in
  lowercase, no port, no user, no IP address, no `\`, `#`, space), or, against the fake server,
  under its base `http://127.0.0.1:<port>/`. The block request carries `pm-storage-token` (secret
  type `StorageToken`) **and** the session headers, like the Go clients that work against the real
  storage; body read into a buffer reserved from `Content-Length`, bounded to 6 MiB
  (`MAX_BLOCK_BYTES`, margin above the 5,300,000 bytes declared by the API); the server time is
  taken only from API responses; retried like a read, except 404 (expired token, renewed by the
  caller). Block upload (ticket 007, `api::MultipartBlock`): `POST {BareURL}` as
  `multipart/form-data` (part `Block`, file `blob`, random 128-bit boundary), same URL guard, same
  headers; the encrypted block is written directly into the body, without a copy; **retried like a
  read** (like the two SDKs): an attempt sends the same bytes for the same slot of the same draft,
  which the token alone identifies; success = 2xx status, unless there is a Proton error envelope.
  The token gives access to the whole account: this list makes a Mail, Contacts, Calendar or
  settings call impossible by construction. There is no "empty the trash" method.
- Redirects are never followed (a server change that has not been re-read). Proxy: the
  environment's proxy in production, none towards `127.0.0.1`.
- **Retry policy** (`NetworkPolicy`, 5 attempts in production): only requests with no effect
  (`Effect::ReadOnly`) are replayed automatically — the GETs, and the one read POST,
  `volumes/{id}/links` (batch of IDs in the body). 429/503: `Retry-After` is honored in seconds
  (capped at 5 min, 10 s if absent or unreadable); other 5xx, timeout, lost connection:
  exponential backoff with jitter in `[d/2, d]` (1 s → 5 min). A write (including the refresh) is
  **never** replayed: the caller re-reads the state and decides (§ 8.2). A body beyond its bound
  (16 MiB for the API, `MAX_BLOCK_BYTES` for a block) is a response, not a network failure:
  `SendError::ResponseTooLarge`, never replayed, classified `Refused` (ureq returns it as an I/O
  error, `BodyExceedsLimit`, which used to pass for `NoAnswer`). Global rate limiter (ticket 003):
  token bucket in GCRA form (theoretical arrival time of the next request), shared by all threads
  of an `ApiClient`, applied to **each attempt** (retries and refresh included): 10 requests/s
  steady-state, bursts of 20. The place is reserved under a lock, the wait happens outside the
  lock. The at most 4 simultaneous block transfers will come with the transfers (tickets 006–007).
- Server time: the `Date` header of responses feeds a "server" clock (maximum observed), used to
  date generated keys (minus 60 s) and signatures: a client a few seconds ahead sees its uploads
  rejected (200501), as observed by `proton-sdk-rs`.

### 4.2 Session

A session = `{UID, AccessToken, RefreshToken, key passphrase, UserID?, username}`, plus the
**`ClientUID` of this machine** (ticket 008): the identifier carried by its upload drafts, thanks
to which a later upload recognizes and deletes the leftovers of an interrupted upload (and only
its own, § 4.5). It must survive the process (narrrl's bug B287: a new identifier at each start,
and every draft left behind blocked its name); it therefore lives in the session store, **written
before any draft carries it**: `pdrive-` + 128 random bits in hexadecimal (format of the official
CLI). It is not a secret. A new login (ticket 020) must **reuse** the one from the previous
session of the same account, otherwise B287 comes back.

- 401 → **a single** refresh (`POST auth/v4/refresh`, under lock, with `x-pm-uid` alone, without
  the old `Authorization`, like muon), then a single replay. Refresh tokens are single-use: the new
  pair is **persisted before it is used** (atomic write). If the save fails, the session stays
  "to be saved" and **no** request goes out until a save has succeeded. A thread that receives 401
  with a token that has already been replaced replays without refreshing. Refresh refused
  (400/401/422, including 10013) or a 401 right after → dead session, no further requests; never an
  automatic reconnection (a client that piles up failures gets blocked). 429/5xx/network, or 9001,
  on the refresh: tokens kept, temporary error. 401 with 10002/10003 (account deleted or
  disabled): no refresh.
- `SessionStore { load, save }` port with three adapters:
  - **Secret Service** (production, ticket 020, `pdrive/src/secret_store.rs`): a single item in
    the default collection, attributes `{application: "pdrive", account: <account name according
    to core/v4/users>}`, secret = JSON `{uid, access_token, refresh_token, key_passphrase
    (base64), client_uid}` (type `application/json`), encrypted transport (DH session). No D-Bus
    connection is kept: read on open, a fresh connection for each save (a daemon that runs for
    weeks does not depend on an old connection). Exclusive `flock` lock on
    `$XDG_STATE_HOME/pdrive/session.lock` (folder 0700) for the whole life of the store, like the
    imported file. `Prompting::Allowed` for a command launched by the user (a locked keyring opens
    its dialog box), `Never` for the daemon (locked keyring → `Needs attention`, new attempt a
    minute later; never a `create_item` on a locked collection, which would wait for a dialog that
    nobody sees). Several `pdrive` items or an unreadable item: explicit refusal (`pdrive logout`
    erases them). **Test guard**: `main` opens the Secret Service against a fake server
    (`PDRIVE_API_URL`) only if `PDRIVE_TEST_KEYRING_BUS` is equal to `DBUS_SESSION_BUS_ADDRESS`
    (the private bus that the test launched); otherwise, and always in in-process tests
    (`Environment::default`), it is refused before any question or request.
  - **Imported session file** (live tests only): go-proton-api/rclone format (`client_uid` — the
    `UID` of the session in this format, not our `ClientUID` —, `client_access_token`,
    `client_refresh_token`, `client_salted_key_pass` = standard base64 of the key passphrase,
    `username`), plus our `pdrive_client_uid` field, added by an atomic rewrite on the **first
    opening** by pdrive if it is missing (a field that is present but malformed is refused, never
    replaced); unknown fields kept; between two saves the store keeps only these other fields:
    tokens, `UID` and key passphrase are removed from the document as soon as it is read (they live
    only in the `Session`, erased on release) and are put back only in the written copy, erased
    right after, whether it succeeds or fails (ticket 027); atomic rewrite (temporary file in the
    same folder, `fsync`, `rename`, `fsync` of the folder), mode 0600; exclusive `flock` lock on
    the **parent folder** for the whole lifetime of the process (no file created, and two processes
    cannot refresh the same session).
  - **Memory** (tests).
- The daemon is the **only** owner of the session in normal operation; the CLI goes through it. The
  direct diagnostic commands (`pdrive whoami`, `ls`, `get`, `put`) take the same lock and refuse to
  run if the daemon holds the session.
- Without `--session-file` or `PDRIVE_SESSION_FILE`, every command takes the session from the
  keyring (ticket 020). **The origin decides the sandbox**: imported session →
  `Sandbox::TestFolder` (live tests, unchanged), keyring session → `Sandbox::Unrestricted` (all of
  "My files", `init --remote` free).
- A refresh whose save fails leaves the only copy of the session in the client
  (`has_unsaved_session`): the daemon keeps it and retries the save (`save_pending`) every minute
  instead of dropping it, which would lose the session (ticket 020), however the connection ends
  (including opening "My files"), and a stop requested during this wait interrupts it. The one-shot
  commands (`whoami`, `ls`, `mkdir`, `mv`, `get`, `put`, `rm`, `init`, `sync`) all go through
  `with_session`: before handing control back, one last attempt, then, if it fails, `Warning: the
  refreshed session could not be saved (…); sign in again with `pdrive login`` on the error output.
- Why store the key passphrase and not the unlocked keys: it unlocks all of them, survives the
  addition of a key, and it is what the official CLI stores. It is a secret equivalent to the keys,
  treated as such (Secret Service, never on disk in clear, never in a journal; `KeyPassphrase`
  type without `Debug` or `Display`, erased on release).

### 4.3 Connexion

1. **Imported session** (`--session-file <path>` or `PDRIVE_SESSION_FILE`): for the overnight live
   tests and the tests. No SRP. `core/v4/keys/salts` is never called (route locked outside of
   login).
2. **`pdrive login`** (Louis, during the day): "third-party application" warning, SRP
   (`auth/v4/info` → `auth/v4`, verification of the modulus signature and of `ServerProof` by
   `proton-srp`, with no option to disable them), TOTP if requested (`auth/v4/2fa`), second
   password if `PasswordMode = 2`, salts (`core/v4/keys/salts`) **during** the login window, bcrypt
   derivation, unlocking, storage in the Secret Service. Code 9001: display the verification URL,
   wait for the user to have solved it, replay a single time with
   `x-pm-human-verification-token(-type)`. FIDO2 security key alone: explicit refusal (out of
   scope). No automatic replay after a failure.
3. `pdrive logout`: `DELETE auth/v4`, erasure of the keyring item.
4. Later, possibly: login through the browser (session fork, `external-drive`), see note 04 § 8.

Laid down in ticket 020:

- **Typed state machine** (`pdrive_proton::account::login`): `start(api, username, password)
  → Started::{HumanVerification(VerificationNeeded), Authenticated(Next)}`, then
  `Next::{SecondFactor, SecondPassword, SignedIn}`; each state owns what the next step asks for
  (the password only as long as it is needed: one-password mode, replay after 9001) and can only be
  built from the previous one. `VerificationNeeded::retry` is **the** replay: a second 9001 is an
  error (`ChallengedAgain`), the type does not allow a third attempt.
- **SRP** in `crypto` (`srp_proofs`, `SrpProofs::server_proof_matches`, `LoginPassword`,
  `SrpVersion::{V3, V4}`): `SRPAuth::with_pgp` verifies the modulus signature with the Proton key
  included in `proton-srp`, its size, its primality and the server ephemeral; the server proof is
  decoded then compared in constant time. Versions 0–2: refused before any proof ("sign in once on
  account.proton.me"). The password never leaves the process (checked by a test on all request
  bodies).
- **Requests**: `auth/v4/info` and `auth/v4` without a session (`Auth::Anonymous`); no prior
  unauthenticated session (`POST auth/v4/sessions`, done by the Windows client and the web, omitted
  by go-proton-api and the SDK modules: route not on the list, to be added if the real server
  requires it); neither `Payload` nor `PersistentCookies` in `auth/v4`. No request of the login
  refreshes the session (a 401 on an authentication route = failure). Wrong `ServerProof` →
  refusal, and nothing more is sent with these tokens.
- **9001**: `Details` decoded in `ApiFailure::human_verification` (token, methods, `WebUrl` kept
  only if `https://…proton.me/…` in printable ASCII, otherwise a constructed page
  `https://verify.proton.me/?methods=…&token=…`). The replay carries the two headers **on the
  refused request only** (`auth/v4` like go-proton-api, or `auth/v4/info` if that is the one), and
  starts again from `auth/v4/info` (an SRP challenge can be used only once).
- **Failures**: 8002 (on `info` or `auth`) → `WrongPassword`; TOTP code refused (422) →
  `WrongCode`; second password that does not open the primary key → `WrongSecondPassword`;
  password accepted by SRP but that does not open the keys (mode 1) →
  `PasswordDoesNotUnlockKeys`. Any failure after `auth/v4` **revokes the half-session**
  (`DELETE auth/v4`, best effort): a failure leaves no open session in the account.
  `TemporaryPassword`, SSO (8100, `SSOChallengeToken`), unknown mode, missing `drive` scope,
  missing salt for the primary key: named errors.
- **Order**: as soon as the full scope is obtained (after `auth/v4`, or after `2fa`), check of the
  `drive` scope, then **salts, user and addresses read in one go**, before asking for the second
  password: the salts route is open for only a limited time. Salt chosen by the `ID` of the primary
  user key (same rule as the unlocking, `primary_user_key`).
- **CLI** (`pdrive/src/login.rs`): warning, `Username:`, `Password:` (no echo on a terminal),
  `Two-factor code:`, `Second password (mailbox password):` (no echo); 9001: URL displayed, wait for
  Enter, a single replay. Session lock taken before the first question: refused if the daemon (or
  another command) holds the session; a disconnected daemon does not hold it and picks up the new
  session by itself. A new login of the **same account** reuses the `ClientUID` of the existing
  item (B287) and revokes the replaced session; another account is refused (`pdrive logout` first)
  and its new session revoked. Session that cannot be saved → revoked.
- **`pdrive logout`**: revokes (`AlreadyGone` if it was already dead), then erases all `pdrive`
  items, even if Proton did not answer (warning). Never touches an imported session file.
- **Fake server** (`fake-proton/src/auth.rs`): `proton-srp` server side and the go-srp test
  modulus, really signed by the Proton key; one-/two-password accounts, with/without TOTP, security
  key alone, version 2/3/4; injection of a tampered modulus, of a wrong `ServerProof`, of 8002 and
  of 9001 (solved or not, with or without `WebUrl`); session awaiting the second factor limited to
  `2fa` and `DELETE auth/v4` (403 elsewhere); salts refused (403) outside the window, that is, for
  a session not opened by password or already refreshed.

### 4.4 Crypto (`crypto/`)

The only module that imports `proton_rpgp`/`proton_srp`. It exposes Drive-level operations on our
types (`NodeKey`, `SessionKey`, `ArmoredMessage`, `DetachedSignature`, `NameHash`…), modeled on
`refs/sdk/client/js/src/crypto/driveCrypto.ts`: unlock a node key, encrypt/decrypt a name, compute
the `Hash` of a name, generate a node key (AEAD profile for files), a content key (SEIPDv2 for new
files; the format of the first revision for later ones), encrypt/sign a block, verification token,
manifest signature, xattr. Signature verification results are an explicit `enum` (`Valid`,
`Invalid`, `NotSigned`, `NoKey`): an invalid signature **does not prevent** reading (like the SDKs)
but is reported in `status`. When Crypto v2 arrives, this module (and `drive/`) is what will change.

Introduced in ticket 002: `LockedPrivateKey` (armor as the API sends it, parsed at unlock time so
that an unreadable key is a failure of that key and not of the response), `UnlockedPrivateKey`,
`PublicKey`, `ArmoredMessage`, `DetachedSignature`, `Plaintext` (wiped on drop), all with a `Debug`
that shows nothing secret; `decrypt_message`, `verify_detached` (at **server** time + 60 s, the
tolerance of `proton-crypto`; if no server time is known, it refuses to verify rather than use the
local clock); `derive_key_passphrase` (bcrypt, for the login of ticket 020). `DEFAULT_PROFILE`
profile of `proton-rpgp`. The fake server (a test crate) also imports `proton-rpgp`, to build its
accounts without going through this module.

Introduced in ticket 005 (write): `random_passphrase` (P1: 32 bytes from `getrandom(2)` in standard
base64, 44 characters; also serves as the hash key of new folders, JS SDK format),
`generate_node_key` (P2 + P3: "legacy" v4 Ed25519/Curve25519 key, `Drive key
<no-reply@proton.me>`, **dated server time − 60 s**, locked by the passphrase),
`encrypt_signed` (P4: inline signature, never AEAD, never compressed),
`encrypt_with_detached_signature` (P5), `session_key_of` (P6: session key taken from the key
packets of an armored message, secret `SessionKey` type). An imposed session key is used for rename
and move. Signatures are dated at **server** time (not the local clock).

Introduced in ticket 007 (upload): `generate_node_key(KeyPurpose::File | Folder, …)` — a file's key
is generated with the `HAZARD_AEAD_PROFILE` profile (a **v4** key that advertises `SEIPDv2` and the
AEAD suites, like JS `aeadProtect` and C# `ProtonAead`; never v6, rclone's mistake);
`generate_content_key` (`SEIPDv2` AES-256 session key, hence GCM); `content_key_packet` (PKESK v6
to the file's key, even though it is v4, and a detached signature of the raw bytes by the file's
key); `encrypt_block` (data packet only under the content key, written after the caller's buffer,
binary detached signature of the plaintext by the address key, as in C#); `encrypt_block_signature`
(`EncSignature`: the signature encrypted to the file's key, fresh session key, non-AEAD);
`sign_detached` (manifest); `encrypt_signed` now takes `Compression::{None, Zlib}` (xattrs are
compressed). Everything else stays on the default profile, non-AEAD (note 03 § 2).

### 4.4 bis Account key chain (`account/`)

`GET core/v4/users` (user keys) then `GET core/v4/addresses`, pure unlocking
(`unlock_key_chain`):

- **Active** user keys only (inactive ones are "not trustworthy" and are never unlocked), using the
  key passphrase. Primary = first active key marked `Primary`, otherwise the first active key. If
  the primary refuses the passphrase: typed error `WrongKeyPassphrase` (the key passphrase is
  wrong); another key that fails is listed, not fatal.
- Active address keys, from all addresses (disabled ones included: old shares): `Token` decrypted
  by the user keys, `Signature` verified by their public keys — **an invalid signature rejects the
  key** (token possibly planted by the server); legacy key without a token: key passphrase; token
  without a signature (organization key): refused.
- Addresses sorted by `Order` (like go-proton-api); primary address = first **enabled** one; its
  signing key = its **first active key marked `Primary`** (field read as go-proton-api does,
  ticket 027), otherwise its first active key, and only if that key is unlocked (never a fallback
  to another key). Same rule as the primary user key.
- **Verification** (ticket 027): each address also keeps the **public part of all its keys**
  (`UnlockedAddress::verification_keys`), inactive and locked ones included, read without a
  passphrase: a file signed before a password reset (old key now inactive, its token encrypted to a
  user key that is also inactive) can be verified and downloaded, just as the web client verifies
  with all the keys of an address of the account. Discarded: a key whose public part is unreadable
  (a signature from it alone stays `NoKey`, reported), and an active key whose token signature is
  wrong (possibly planted). Decrypting and signing remain reserved for unlocked active keys.
- Not read yet: the `Flags` of address keys (compromised, obsolete).

### 4.5 Drive

Modeled on the SDK (notes 02, 03, 10):

- Bootstrap: `GET drive/v2/shares/my-files` (volume, share, root node). Code 2501 (no volume): **do
  not create a volume** automatically; explicit error (the case of an account that has never opened
  Drive, to be handled if Louis runs into it).
- Reading: `GET drive/v2/volumes/{v}/folders/{l}/children` (IDs, `AnchorID` pagination, all or
  nothing), then `POST drive/v2/volumes/{v}/links` in batches of ≤ 100. An undecryptable node is
  returned as such (`Undecryptable`), **never omitted** (narrrl bug B212: omitted node → read as
  deleted).
- Added in ticket 003 (`drive.rs`): `open_my_files` (share key decrypted with the keys of the
  **share's address**, signature verified with the keys of `CreatorEmail`; root read from the
  response itself, with no second call), `list_folder` (pages of IDs, then batches of 100),
  `resolve_path` (one listing per segment, exact comparison, active nodes only) and `name_hash`
  (`crypto.rs`). A `RemoteNode` carries each failure separately: `name: Result<NodeName,
  NameError>`, `node_key: Result<(), NodeKeyError>`, `attributes: Result<Attributes, …>`
  (declared size, SHA-1, date; every missing or mistyped field is **unknown**, never guessed: the
  encrypted size is never shown as the real size), and `signatures` (key, name, hash key,
  attributes, each an `Option<VerificationResult>`). The date tolerances of the JS SDK are carried
  over (unsigned name before 2021-01-01, hash key before 2021-08-01).
  **All or nothing, stricter than the SDKs**: a failed page, a pagination that loops or announces
  a next page without an `AnchorID`, a listed ID missing from its batch ("deleted in the
  meantime"), a node whose parent changed between the two calls, an unknown link type or state
  make the whole listing fail (the caller retries), rather than return a list whose gap would be
  read as a deletion. Drafts are returned with `NodeState::Draft`. **A single reading of a link's
  type and state** (`classify_link`, ticket 027), done on every re-read, by the listing as well as
  by every write that re-reads a node (deleting a draft, re-reading a lost commit, download, new
  revision, sandbox guard): draft = file **with no active revision, whatever its `State`** (JS SDK
  rule) or node in `State` 0 (C# SDK rule); a file in `State` 0 **with** an active revision, the
  only case where the two SDKs would diverge, is refused (`DraftWithRevision`) rather than taken
  for a draft, which only a permanent deletion would follow. Verification keys come only from the
  account's addresses: a node written by a collaborator in a shared folder has an "unknown"
  signature (`NoKey`), reported, non-blocking (fetch their public keys through `core/v4/keys/all`
  the day this case matters).
- **Observed on the real account** (ticket 004, read-only): 88-character identifiers in URL
  base64 ending in `=`; an `AnchorID` returned encoded as `%3D` is accepted, meaning "after this
  ID"; `AnchorID` present **also on the last page** (`More` false) — only `More` ends the
  listing; `Code` 1000 on all three routes (including the `links` batch); root without `XAttr`,
  `Sharing` null, `ParentLinkID` null; `SignatureEmail` = an address of the account (all
  signatures valid); **an active file without `XAttr`** (size, SHA-1 and date unknown, probably
  uploaded by an old client): returned with unknown attributes, without error. Not yet observed
  (root of 5 files, no folder, no draft, no trash): actual page size, presence of drafts in
  `children` (trashed nodes and the shape of a child folder were observed in ticket 005, below).
- Metadata writes, added in ticket 005 (`drive.rs`, `DriveClient`): folder creation, rename, move,
  move to trash, restore. No permanent deletion, no emptying of the trash (no method, no route).
  - `DriveClient::new(client, account, my_files, Sandbox)` carries the writes and the guard
    (§ 14). Signer: primary key of the **share's address** (`Share.AddressID`, note 02 § 4.2),
    email in `SignatureEmail` (creation) and `NameSignatureEmail` (rename, move).
  - **Every write first re-reads by ID** (`POST links`) the nodes it touches and goes ahead only
    if they are as the caller saw them: same type, state, parent, `NameHash` (and same active
    revision before a trash). Otherwise `Changed`, nothing is sent (§ 8.1). The `OriginalHash`
    sent is the **server's** `NameHash`, freshly re-read: a rename right after a move works
    (B46/B121), and a change made elsewhere in the meantime stops the write instead of being
    overwritten. `RemoteNode` now carries `name_hash`.
  - Creation (`POST volumes/{v}/folders`): new node key, passphrase encrypted for the parent's key
    and signed (detached) by the address, encrypted and signed name, `Hash` under the parent's
    hash key, hash key encrypted for and signed by the new node key; **without `XAttr`** (the JS
    SDK only sends one with a modification date). The result is decoded by the same code as any
    listed node (`decode_node`): what is returned has been decrypted and verified.
  - Rename (`PUT links/{l}/rename`): new name under the **session key of the current name**.
    Move: the JS SDK's single-node endpoint (`PUT links/{l}/move`) **with the target name**, so a
    move + rename is a single request (note 12 § 4.3) — rather than `move-multiple` (non-v2
    `drive/volumes/…` route, C# SDK); name and passphrase re-encrypted for the new parent's key
    under their original session keys, `NodePassphraseSignature` and `SignatureEmail` sent only
    for an anonymous node (`ContentHash: null`).
  - Trash and restore: a batch of ≤ 100 nodes, result **node by node** (`BatchOutcome`: `Done`,
    `Vanished`, `Changed`, `Refused(ApiFailure)`, `Unknown` if the response does not mention it —
    never counted as done, unlike the JS SDK). Codes: 2500 → `AlreadyExists` with the conflicting
    `LinkID`, 2000 → `OutOfSync`, 2501/2011 → parent or node not found.
  - Names written: `NewName`, stricter than the SDKs (≤ 255 **bytes**, no `/`, no NUL, no
    `.`/`..`): pdrive never creates remotely a name it would not be able to apply locally.
  - **Observed on the real account** (ticket 005): all five writes accepted as is under our
    `x-pm-appversion`, without CAPTCHA; `children` does **not** list trashed children (gone
    immediately, back immediately after restore); no listing latency after a write (0 re-reads
    out of 9 checks); shapes of the `links` responses for our folders, active and trashed,
    identical to the fake server.
- Upload of a new file, added in ticket 007 (`drive/upload.rs`,
  `DriveClient::upload_new(folder, name, source: impl Read, size, mtime) ->
  UploadedFile { link_id, revision_id, size, sha1, blocks, confirmed }`; the `ClientUID` is the
  session's, § 4.2), in the current format of the official clients ("crypto 1.5"):
  1. sandbox guard on the folder (`precheck_destination`, then ancestors re-read,
     `Reach::BelowOrSelf`) **before any request**;
  2. file key (AEAD, § 4.4), passphrase encrypted for the folder's key and signed (detached) by
     the share's address, encrypted and signed name, `Hash`, `SEIPDv2` content key,
     `ContentKeyPacket` (PKESK v6) and its signature; draft `POST volumes/{v}/files` with
     `SignatureAddress`, `ClientUID`, `MIMEType` derived from the extension (ticket 009: table
     `MEDIA_TYPES` of the types the web application previews and of common documents, like the
     Windows client; `application/octet-stream` otherwise — the web preview depends only on this
     field), `IntendedUploadSize` rounded like the JS SDK (nothing under 200,000 bytes, otherwise
     a multiple of 100,000: the exact size is not revealed). 2500 → `AlreadyExists { conflict }`
     if a committed node holds the name; if it is a pure draft (`ConflictDraftRevisionID` without
     `ConflictRevisionID`, the C# SDK rule): **our own** (same `ClientUID`) is deleted (re-read as
     a draft, in this folder, then `delete_multiple`) and the draft recreated **once**; another
     client's (or one without `ClientUID`) → `DraftByOtherClient`, left intact; our draft cannot
     be deleted, or came straight back → `OwnDraftNotCleared`. A lost response → `DraftUnknown`
     (a draft may hold the name: the next upload will delete it);
  3. verification data; the **server's** `ContentKeyPacket` is reopened and must yield the local
     content key (otherwise stop);
  4. block by block (4 MiB of plaintext, sequential): read (SHA-1 on the fly), encrypt, **check
     before upload**: the block must decrypt, with the key returned by the server, to the
     plaintext read (the JS SDK's check; on failure → re-encrypted once, then stop), token
     `code XOR first 32 bytes of the ciphertext`, `EncSignature`, `POST drive/blocks` (one block
     per request, like the C# SDK), upload to storage; expired URL (404) → new URL, **once** per
     block. A source that yields more or less than the announced size (file modified during the
     read) stops the upload before sending what exceeds it;
  5. manifest (SHA-256 of the encrypted blocks by index; no thumbnails) signed by the address,
     xattr `{"Common":{"ModificationTime","Size","BlockSizes","Digests":{"SHA1"}}}` (date in the
     JS SDK's `toISOString` format) encrypted for the file key, signed, compressed; commit
     `PUT …/revisions/{r}` (`ChecksumVerified: false`: the SHA-1 comes from this same read).
  Failures: **before the commit**, or commit refused (4xx), the draft is deleted
  (`DraftCleanup::Deleted`), only if it is re-read as a file draft with no active revision, through
  `delete_multiple` (the only use of this route); otherwise it is left and the error says so
  (`Kept`). **Lost commit response** (network, unreadable response, 5xx): never replayed; the file
  is re-read: active with our revision → `Ok` (`CommitConfirmation::ReadBack`); still a draft →
  `CommitUnconfirmed(NotCommitted)`, draft **left** (a commit in flight might still succeed);
  otherwise `Unknown`. The caller decides.
  Measured memory (test `upload_memory`, heap bytes): 20.4 MiB peak for 64 MiB, fake server
  included. Not yet: parallelism (ticket 022), thumbnails, "small file" path.
- New revision, added in ticket 008 (`drive/upload.rs`,
  `DriveClient::upload_revision(file, parent folder, expected revision, source, size, mtime)
  -> UploadedRevision { revision_id, size, sha1, blocks, confirmed }`). The expected revision is
  the one the caller has synced (later: `synced.revision_id`, never a cache):
  1. sandbox guard on the file (`precheck_node`, `Reach::Below`), re-read by ID: same parent (its
     key opens the file's key; a rename alone is no obstacle), active, and **active revision =
     expected revision**, otherwise `RevisionChanged { current }` **with no write at all**
     (narrrl bug B249: an upload started from a stale plan overwrote another computer's
     revision);
  2. file key (same decoding as the listing) and **existing content key**, reopened from the
     `ContentKeyPacket`: a `SEIPDv1` file (PKESK v3) gets `SEIPDv1` blocks, a `SEIPDv2` file gets
     `SEIPDv2` blocks (the server refuses a revision in another format, note 08 § 5.1 l. 26); no
     key generated, no name, no `Hash`, no MIME type;
  3. `POST …/files/{l}/revisions` with `CurrentRevisionID`, `ClientUID`, rounded
     `IntendedUploadSize`. The server re-checks the revision (409): the window between the re-read
     and the draft is closed by it. Responses: 2500 naming a revision draft that is **ours** →
     re-read `State = 0` (`GET …/revisions/{r}?PageSize=1`) then `DELETE` (E9), and draft reopened
     **once** (like the C# SDK); another client's → `DraftByOtherClient { draft }`, left intact
     (the caller will retry later); any other refusal → **re-read**: active revision changed →
     `RevisionChanged` (the code for a stale `CurrentRevisionID` is not documented; observed in
     ticket 009: 409/2511 **without** `Details`; we do not rely on it), otherwise a 409 →
     `DraftByOtherClient { draft: None }`, otherwise `DraftRefused`; 2501 → `Vanished`; no
     response → `DraftUnknown`;
  4. blocks, manifest, xattr and commit **exactly** like a new file (`fill_and_commit`, check of
     each block against the key returned by `/verification`).
  Failure before the commit → **our revision draft** deleted (re-read as a draft then E9), never
  the link (the file is active). Lost commit → re-read: our revision active → `Ok(ReadBack)`; the
  old one still active → `CommitUnconfirmed(NotCommitted)`, draft left; otherwise `Unknown`. The
  replaced revision becomes obsolete and stays in the history; pdrive never deletes an obsolete
  revision. Observed on the real server (ticket 009): stale `CurrentRevisionID` → 409/2511
  without `Details`, no draft opened; a revision draft is read by `GET …/revisions/{r}` (`State`
  0, our `ClientUID`, empty signer); the 2500 of an open draft names it with its
  `ConflictDraftClientUID` (ours recognized, deleted by `DELETE`, then 2501); source failing at
  the 2nd block → draft re-read then deleted.
- Version history, added in ticket 009 (`DriveClient::list_revisions(file) ->
  Vec<RevisionSummary { revision_id, state: Draft|Active|Obsolete, size, client_uid }>`,
  `GET …/files/{l}/revisions`, read-only, allowed everywhere like a listing): an unknown state
  makes the whole list fail. Observed: the open draft appears there, with its `ClientUID`; a
  committed revision no longer has a `ClientUID` (null), even ours — so the `ClientUID` only
  serves to recognize our **drafts**. Used by the tests (a refused upload created nothing); the
  engine may use it for the history.
- Download, added in ticket 006 (`drive/download.rs`, `DriveClient::download(file,
  parent folder, destination: impl Write) -> DownloadReport`). **A download that does not verify
  is never published** (the SDKs, for their part, write before verifying). In order, before
  writing a single byte:
  1. sandbox guard (`precheck_node`, then ancestors re-read), re-read of the file by ID: same
     parent (its key unlocks with the parent's), active, **same active revision** as the one the
     caller saw (otherwise `Changed`; a rename alone is no obstacle);
  2. file key (re-decoded from the parent by the same code as the listing), session key of the
     `ContentKeyPacket` (PKESK v3 → `SEIPDv1`, v6 → `SEIPDv2`; vectors from `dotnet-crypto`).
     `ContentKeyPacketSignature` (raw bytes of the session key, by the file's key or the address
     key of `SignatureEmail`): **reported, non-blocking**, like the SDKs — the signed manifest
     already binds the content to its author;
  3. **the whole block listing first** (`GET …/revisions/{r}?PageSize=10&FromBlockIndex=n`, the C#
     SDK's page size, used by the official Windows client; a short page is the last one — a
     server that cut pages short would make the manifest fail, never a file come out short),
     consecutive indices from 1 required, then **the manifest signature** (SHA-256 of the
     thumbnails sorted by type, then of the blocks by index; the listing order is tried too if the
     thumbnails are in a different order there), by the keys of `Revision.SignatureEmail`
     (account address keys, or another user's through `core/v4/keys/all` with a cache per
     `DriveClient`, compromised keys discarded, 33102/33103 = no key), or the file key without a
     signer. Any result other than `Valid` stops there (`Manifest(Invalid|NotSigned|NoKey)`),
     **before any block**: every block written afterwards has been compared to a digest signed by
     its author;
  4. block by block, sequentially (one encrypted block and its plaintext in memory): SHA-256 of
     the ciphertext against the listed digest (redone once if different, then `BlockHash`),
     decryption (MDC or AEAD tags: a tampered or truncated block is an error, never a shorter
     plaintext — B84), write. Expired URL (storage 404): the page is re-listed from this block,
     **once per block**, and must return the same digests (otherwise `BlockRelisted`);
  5. at the end, size and SHA-1 of the plaintext against the xattr, where they are declared.
  Decision for the **file without `XAttr`** (real case, ticket 004) or with unreadable xattr:
  download allowed on checks 1–4 alone (signed manifest required); the report says
  `DeclaredCheck::NotDeclared` / `Unreadable`, and the SHA-1 computed during the download
  (`DownloadReport::sha1`) becomes the synced state's. Never a "same content" deduced from an
  absent SHA-1 (§ 6.2). Measured memory (test `download_memory`): since ticket 007 in **heap
  bytes** (test allocator `peak_alloc`, peak reset to zero before the transfer), and no longer in
  RSS, which varied with the machine's load (red gate once at 35 MiB): 20.3 MiB peak for 64 MiB,
  to the byte from one run to the next, fake server included; bound 6 blocks. Throughput: one
  block at a time; parallelism (two blocks in flight, four transfers) will come with ticket 022.
- Added in ticket 014: `read_link_states(client, my_files, ids) -> {LinkId: LinkState { parent,
  state }}` (read-only in batches, nothing decrypted, allowed everywhere like a listing: used to
  re-read a synced node absent from the listing, § 7.2); `AuthenticatedClient::is_signed_out`
  (dead session, whatever the type of error that carried it: the orchestrator stops everything).
- Added in ticket 015: `events.rs` — `latest_event(client, volume) -> EventId` and
  `events_since(client, volume, cursor) -> EventPage::{Events { events, next, pagination },
  Refresh { latest }}` (v2: type and `LinkID` only; `More`/`Refresh` read as booleans or as
  0/1; an event with an unreadable `LinkID` stays in the page, without a link, so as never to
  make the whole page be refused — a cursor stuck forever); errors `CursorRefused` (2061),
  `VolumeUnavailable` (2501 outside HTTP 404; a bare 404 remains an ordinary error); `EventId`
  (opaque identifier, only ever compared for equality); routes added to the allowlist
  (`GET drive/volumes/{id}/events/latest`, `GET drive/v2/volumes/{id}/events/{id}`, reads).
  In `drive.rs`: `list_children(client, volume, folder)` (IDs of the children, all pages, no key;
  `list_folder` builds on it) and `read_nodes(client, account, my_files, ids, parent_key)` →
  `NodeRead::{Decoded, Locked(LockedNode { parent, kind, state, revision })}`: decrypted only when
  the caller gives the parent's key. `ApiBase::target()`.
- Events: § 7.2.
- Added in ticket 022: `SeenFile { link_id, parent, revision }` (a file as the caller saw it,
  without its decrypted node), `DriveClient::download_seen` and `upload_revision_seen`.
  `download` and `upload_revision` (on a `RemoteNode`, for `pdrive get`/`put --replace` and the
  tests) are now only wrappers around them: the re-read by ID that already opened each of these
  operations checks the place and the revision, and decrypts what the operation asks for. This is
  what allows the sync to no longer keep any file node in memory (§ 5).

Memory: **one block at a time, one transfer at a time**, ≈ 20 MiB of heap at peak, for upload and
download alike, whatever the file size. The initial plan (two blocks in flight per transfer, four
simultaneous transfers) is **abandoned** (Louis's instruction of 1 Dec, BRIEF: no parallel
transfers to Proton). Measured in ticket 022 (release binary against the fake server, `VmHWM` of
the whole process): 64 MiB and 5 GiB download with the same peak (42.1 and 38.4 MiB; 5 GiB in
17.4 s) and upload with the same peak (43.1 and 43.3 MiB; 5 GiB in 33.4 s, from a sparse file).

**Known limit, not addressed**: `XAttr` is limited to 65,535 bytes
(`ExtendedAttributesMaxSizeInBytes` in the web clients, without saying whether it counts the
plaintext, the compressed form or the armor) and `BlockSizes` grows in it by about 8 bytes per
4 MiB block. Beyond about 30 GiB, an upload could be refused at validation (draft deleted, error
reported, no loss) instead of being refused up front. To be checked in the SDK code if files of
this size become a need.

---

## 5. Local state database

SQLite in `$XDG_STATE_HOME/pdrive/state.db` (mode 0600), WAL, `synchronous=FULL`, a single
writer (the daemon's control thread), `flock` instance lock on
`$XDG_STATE_HOME/pdrive/lock`. No migration as long as nothing is published: a schema change
changes `SCHEMA_VERSION`, and a database of another version is **refused** (an error that asks for
`pdrive reset`), never silently recreated (B216); `reset` then forces a resynchronization by
merge, without deletion.

Laid down in ticket 012 (`crates/pdrive/src/state.rs`):

- Opening: folder 0700, non-blocking `flock` lock (`File::try_lock`) taken **before** the database
  (a second instance fails immediately: `Locked`), file created 0600 by us before SQLite opens it
  (its `-wal`/`-shm` take this mode), then, **read-only** first: `application_id` (`0x70647276`,
  "pdrv") and `user_version` (= `SCHEMA_VERSION`, 1). Empty file → schema created in a
  transaction; other version → `SchemaMismatch`; other application → `NotPdrive`; unreadable file
  or `PRAGMA quick_check` different from `ok` → `Damaged`. In these three cases the database stays
  byte for byte what it was (tested). Then `journal_mode=WAL`, `synchronous=FULL`,
  `foreign_keys=ON`, each one re-read (explicit refusal otherwise).
- Writes only through `StateTransaction` (`BEGIN IMMEDIATE`); abandoned without `commit`, it
  writes nothing. Reads (`load_*`) fully validated: Proton identifiers revalidated like those from
  the server, `synced` rebuilt by `SyncedTree::new` (an inconsistent state is an error, never
  repaired).
- Constraints in the schema (`STRICT` tables): one row shape per kind (folder; linked file; file
  set aside), unique place (`coalesce(parent_id, 0), name`), unique link, unique identity among
  folders, existing parent (**deferred** foreign key: the rows of a folder moved to the trash are
  erased in any order, checked at `commit`). `AUTOINCREMENT`: a row identifier is never reused (an
  intent that names a row erased in the meantime cannot designate another one). Inodes and sizes
  (`u64`) are stored bit for bit in signed integers. **No device number (`st_dev`) is stored**
  (ticket 028, § 6.2): it is not stable across boots.
- Tables laid down: `settings`, `synced`, `remote_node`, `volume_state`, `intent` (+
  `intent_local`, `intent_remote`), `audit` in ticket 013, `retry` in ticket 014, `remote_dirty`
  and `folder_scan` in ticket 015 (`SCHEMA_VERSION` = 4), `exclusion` in ticket 019
  (`SCHEMA_VERSION` = 6, § 6.5); in ticket 027, `synced.remote_binding` (`bound`/`vacant`) and the
  folder row without local identity (vacant folder, § 6.2) (`SCHEMA_VERSION` = 7); in ticket
  028, the device columns removed (`settings.local_root_device`, `synced.local_device`,
  `intent.copy_device`): a local identity is the inode alone (`SCHEMA_VERSION` = 8). A database of
  schema 7 is refused like any other version (`pdrive reset` moves it aside, never deletes it, and
  carries its settings over: they are read without the device).
- `remote_dirty` (ticket 015): `link_id`, `reason` (`verify` < `deleted` < `enumerated` <
  `created` < `updated`: two marks merge into the stronger one), `first_seen_at` (the 15 min
  patience counts from here), `not_before` (retry and backoff, which a new mark moves forward),
  `read_after` (floor of the re-read delay, which never moves back), `attempts`, `absent_since`
  (first re-read that did not find a known node). No hints from the event (parent, trash): only
  the re-read state decides. `mark_dirty` merges within the transaction (engine function `mark`).
  `folder_scan`: `link_id`, `depth` (`shallow`/`deep`, the deeper one wins).
  `prune_gone_mirror_nodes` erases the verdicts that no `synced` row names.
- `retry` (ticket 014): `subject` (text key stable from one cycle to the next, the plan having no
  identity: `synced:<id>` for a row, `local:<path>` for a local node not yet synced,
  `remote:<link>` for a remote node), `path` (display), `attempts`, `next_attempt_at` (1 min after
  the first failure, doubled each time, capped at 1 h: `retry_delay_seconds`), `last_error`.
  `record_failure` / `clear_failure` (in the success's transaction) / `load_failures`. The daemon
  (017) will use it for the due time; `sync --once` does not retry in the same run what failed,
  but retries it in the next run.
- `audit` (ticket 013): `at` (Unix seconds), `event` (`trashed_locally` with its place in the XDG
  trash, `trashed_remotely`, `conflict_copy` with the path of the copy), `subject` (the path
  relative to the root, in bytes: a leftover in `.pdrive/tmp/` may have a non-UTF-8 name),
  `destination`, `cause` (`deleted_remotely`, `deleted_locally`, `edit_conflict`,
  `edited_during_download`, `left_by_interrupted_replacement`); the shape is checked by the
  database (a destination for exactly the two local events). `record_audit` in the transaction
  that closes the intent, `prune_audit(now − AUDIT_RETENTION_SECONDS)` (90 days), `load_audit`.

| Table | Contents |
| --- | --- |
| `settings` | local root (path, `ino` — not its `dev`, ticket 028 —, identifier of the `.pdrive/root-id` marker), synced remote folder (`volume_id`, `share_id`, `root_link_id`, display path), host name. (This machine's `ClientUID` lives with the session, § 4.2: the diagnostic commands, which have no state database, need it too.) |
| `synced` | **Last synced state**, one node per row: `id`, `parent_id`, `name` (bytes, valid UTF-8), `kind` (file/folder), local identity (`ino` only, ticket 028), `link_id` (unique), and for a file: `size`, local `mtime` (seconds and nanoseconds), `sha1` of the plaintext, remote `revision_id` — or, in place of the local identity and signature, the **"set aside"** state (`SetAside`, ticket 010): pdrive renamed the local version to a conflicted copy, the place is empty by its doing, it is never a deletion by the user (since ticket 027, also a file that a folder being restored will put back); a folder can likewise lose its local identity (**vacant folder**), and every row carries `remote_binding` (`bound`, or `vacant`: deleted remotely, pdrive puts it back there), § 6.2. Constraint `UNIQUE(parent_id, name)`, held after **each** action (§ 6.3, order). The local identity is unique among folders, and a folder shares its own with no file; two files can share it (the links of a multi-link file, synced by path, one row each: ticket 011) — the `UNIQUE` index on `ino` covers folders only. |
| `remote_node` | **Remote mirror** of the scope (note 10 § 10.2): `link_id`, `parent_link_id`, `kind`, `presence` (`active`; `pending`: under a folder that received a verdict, not yet re-read — neither present nor gone, the engine freezes it; or the verdict that took it out: `trashed`, `left_scope`, `confirmed_absent` — the engine's `RemoteGone` proof, kept as long as a `synced` row names the node), `name` (the decrypted name as is, even if inapplicable; `NULL` = undecryptable), for a folder `listing` (`complete`/`unknown` + reason; a folder that has just appeared is `unknown` until its children have been listed), for a file `revision_id`, `previous_revision_id`, `size`, `sha1` (absent without xattr), `seen_generation`. No path stored. The types (`MirrorNode`…) are the engine's (`remote_decision`). `state::remote_observation(racine, miroir)` turns it into the engine's observation (pure function). |
| `volume_state` | event cursor (`NULL` before the bootstrap), mode (`Bootstrap`/`Steady`/`Resync`, the engine's `RemoteMode`; a stop is a state of the daemon, not of the mirror), generation, `renewed_at` (Unix time at which the last bootstrap or renewal set the cursor: floor of the re-reads, § 7.2; schema 5, ticket 017). |
| `remote_dirty`, `folder_scan` | remote nodes to re-read by ID and folders to examine (note 10 § 10.2, ticket 015), written in the same transaction as what marked them (cursor included). |
| `intent` | journal of the side effects in progress (§ 9): the kind of action (`upload`, …, `conflict_copy`), the local paths to rescan (`intent_local`, ordered) and the remote links to re-read (`intent_remote`, completed by `add_intent_link` as soon as a link is known, the draft of an upload); for a rename to a conflicted copy, the path of the copy, the expected identity (its inode) and the row set aside (not a foreign key: the row may have disappeared at recovery). |
| `exclusion` | excluded folders (selective sync, ticket 019): `link_id` (key: the exclusion follows the folder when another client moves it, and survives a move to the trash followed by a restore, same link), `path` (the path under which it was excluded, shown when the mirror no longer places it), `stage` (`removing_local`: recorded, local copy not yet in the trash, `synced` rows kept; `active`). `reset` keeps it (the user's choice). The audit cause `excluded` denotes a local copy moved to the trash by an exclusion. |
| `retry` | failures per item: attempts, next due time, last error. |
| `audit` | one row per destructive or conflict action: date, action, path, cause. Kept 90 days. |

File names are in plaintext in the database, as they are on disk; content and keys never are.

The local observation (scanned tree) is in memory: about 200 bytes per entry, or 20 MiB for
100,000 files. It is rebuilt at startup by a full scan. Measured in ticket 012
(`tests/scan_large.rs`, unoptimized test build): 50,000 files in 0.2 s, 148 bytes per entry kept
(7.1 MiB), peak of 13.1 MiB during the scan.

Reviewed in ticket 022 (release measurements on 2,500 files in 100 folders, `tests/scale.rs`):

- **Shared identifiers**: the engine's `LinkId` and `RevisionId` are `Arc<str>` (a copy is a
  counter, not 120 bytes of heap); `SharedIds` (`state.rs`) makes a cycle load each identifier
  only once for the synced state and the mirror (`load_synced_sharing`, `load_mirror_sharing`).
  The mirror goes from 549 to 188 bytes per entry, the remote observation from 604 to 218.
- **No more copies per cycle**: the orchestrator no longer clones the synced state (it takes the
  rows once the plan is made, `SyncedTree::into_nodes`) and frees the previous cycle's copies
  before the next one's loads.
- **No file node kept by the Proton adapter**: it keeps only folders (their keys avoid repeated
  derivations); a download or a new revision names the file by the mirror's place and revision
  (`SeenFile`, § 4.5; the `RemoteDrive` port receives the expected parent), a move or a trash
  operation re-reads the node. Each file read used to keep ≈ 5 KiB (a folder's unlocked key,
  2 KiB, was in place in each `ListedNode`). The 100 edits go from 1,413 to 1,215 requests.
- Measurements (`VmHWM` of the binary, in-process heap): first upload 30.1 MiB (44.0 before),
  first download 26.4 MiB and 10.5 MiB of heap (20.7 before), run without changes 23.9 MiB,
  5.9 MiB of heap, 0.1 s and 11 requests without any listing of the tree.

**Known limit** (Louis's instruction of 1 Dec: no scale-up requirement): a run's heap grows by
about 2.4 KiB per unchanged entry and 4.2 KiB during a first download — by extrapolation, ≈ 250 MiB
and ≈ 420 MiB of peak at 100,000 files, above the 200 MiB targeted at the outset. The biggest
items, at 2,600 entries: `reconcile` (≈ 1 KiB per entry at peak), the validation in
`SyncedTree::new` (≈ 1 KiB at peak), the kept synced state (538 bytes), the remote observation
(218), the scan (209), the mirror (188); the cost of a very large excluded folder (§ 6.5) has not
been measured. The measurement at 50,000 files was not carried through (stopped at Louis's
request): the first upload there exceeded 25 min against the fake server, without it being known
yet what share was due to pdrive.

---

## 6. Sync engine (`pdrive-engine`)

### 6.1 The three states

- **Synced** (`synced`): what both sides had in common at the last successful synchronization of
  each node. It is the only source that makes it possible to tell "created here" from "deleted
  over there".
- **Observed local**: the result of the scan (paths, `ino`, type, size, `mtime_ns`, SHA-1
  computed on demand; the scan reads `dev` too, but only to leave out what is on another file
  system, § 6.2), with a **completeness status** for each folder: `Complete`, or
  `Unknown(reason)` if `read_dir`/`stat` failed. An `Unknown` subtree is frozen: nothing in it is
  deleted, nothing in it is inferred.
- **Remote**: the `remote_node` mirror, kept up to date by events and by re-reads by ID. A node can
  be `Undecryptable` (never treated as absent).

### 6.2 Pairing and deltas (pure)

On the local side, an observed node is paired with a `synced` row by its **identity, the inode
(`ino`)**: a rename or a move keeps the inode. Fallback: a file whose inode has disappeared and
whose path is taken over by a new inode is treated as an **edit of the same node** (editor save:
temporary file, then `rename`). Files with multiple links (`nlink > 1`): identity by path. On the
remote side, pairing is by `link_id`.

Each side produces a sum-type delta for each node (no combinable flags):

```
enum Delta { Unchanged, Created, Deleted(Proof), Changed { content: bool, moved: Option<Move> } }
```

- Content changed (file): local = `(size, mtime_ns)` differs from `synced` **and** SHA-1 differs
  (the hash is only computed if the quick signature differs); remote = `revision_id` differs
  **and** SHA-1 differs (a different revision with the same content only updates `synced`).
  Never the remote mtime. Unknown remote SHA-1 (revision without `XAttr`, a real-world case, § 4.5):
  a different revision counts as a content change (we never infer "same content" from an
  absence).
- `Deleted` requires proof: local = absent from a `Complete` folder, or absent under a folder that
  was itself deleted locally (`AncestorDeleted`: the full scan sees, by inode, everything that
  left it); remote = verdict of a re-read by ID (explicit trash, leaving the scope, or absence
  observed twice), **node by node**. Without proof: `Unknown`, the node is frozen.
- **Remote mirror contract** (revised in ticket 011, to be upheld by ticket 015): a single event
  describes the removal of a whole subtree (note 10); the mirror **cascades** this verdict to
  every descendant it knows (every `synced` row is one of them), and only asserts it after
  re-reading what has left it. The engine no longer infers a remote deletion from a deleted
  ancestor: a node moved out of the folder before it was trashed, then absent from the mirror,
  would have been taken for deleted (and its local version trashed); and the restoration of a
  folder (which gives its row a new link) would have made its descendants lose their proof,
  leaving them frozen forever for no reason. A trashed remote folder with a synced descendant
  that does not yet have a verdict is therefore not deleted locally (`DeletionBlocked`,
  transient). A 2500 refusal (name taken by a node that the mirror does not show yet) names the
  conflicting link: the mirror re-reads it.

Implemented in ticket 010 (`crates/engine/src/delta.rs`), with in addition:

- the pairing order: remote by `link_id`; local by inode; then local by place, parents first
  (under the synced name: editor save and multiple links; **under the remote name and with the
  remote content**: the node that pdrive was restoring locally when it stopped before recording
  it, § 9); then remote by place (under the local name and with the local content, in place of a
  synced node whose remote disappearance is proven: the node that pdrive was restoring remotely).
  "Same content" = two folders, or two known and equal SHA-1;
- the signature only applies to the synced inode: a new inode under the synced name (editor save)
  is always judged on its SHA-1, even with equal size and mtime (`cp -p`, `rsync -t`), otherwise a
  remote revision would overwrite content that was never uploaded;
- different local signature and unknown local SHA-1: `Unknown(NeedsHash)`, the node waits; the
  plan carries a **hash request** (`Plan::hash_requests`) that the observer satisfies before the
  next reconciliation (hashing remains on demand, never done for an unchanged file);
- non-UTF-8 local name, inapplicable remote name, undecryptable name, unknown remote parent
  (orphan), inode reused by another type: `Unknown` with its cause, frozen and reported.

Revised in ticket 027 (defects E1, E2, E5 of the ticket 025 review):

- **Place vacated by pdrive, on both sides.** The row of a file that was "set aside"
  (`LocalFileBinding::SetAside`) already said that a local absence was pdrive's doing. There is
  now an equivalent for a folder (`LocalFolderBinding::Vacant`: the row loses its local identity)
  and for the remote side (`RemoteBinding::Vacant`, column `remote_binding`): the node was deleted
  on that side and pdrive is in the process of putting it back there. The delta of such an absent
  row is `Delta::Vacant` (remote side: only with the mirror's deletion verdict), never a deletion;
  reconciliation puts the node back (cause `Vacant`, or the move or edit from the other side if
  there is one, which then keeps its inheritance). A row marked as found again on both sides is
  rewritten by an adoption, which clears the mark. Who marks: the executor, in the transaction of
  the intent of a **folder creation that restores** (`CreateLocalFolder`/`CreateRemoteFolder`,
  field `vacates`, § 9): the row of the folder itself, and, when it comes back because it was
  moved (or together with a folder that was), those of all the synced nodes below it that are not
  on that side. Before, these children only inherited the restoration (`Inherited`) as long as the
  parent was restored in the same plan: an execution stopped after the parent's row was rewritten
  (transfer failure, shutdown, crash) saw them as deleted on one side and unchanged on the other,
  and put them in the trash instead of putting them back.
- **Pairing by folder place** (steps 3b and 4): being two folders proves nothing (the user may
  have created one at that location); a folder is only recognized by its place if its row is
  marked vacant on that side, that is, if pdrive was in the middle of creating it there. Files
  keep the proof of the SHA-1.
- **Unreadable folder**: as long as a local folder is unreadable (`Unknown`), no local absence
  proves a deletion (`UnknownCause::AbsentWhileAFolderIsUnreadable`, reported as
  `AbsentWhileAFolderIsUnreadable`): a file moved into that folder would have been put in Proton's
  trash. Accepted cost: a durably unreadable folder freezes local deletions (and restorations of
  what has disappeared) until it becomes readable again. The finer variant (keeping the proof as
  long as each unreadable folder has its mtime recorded) would require the folder mtimes in the
  scan and in `synced`: not done.

Revised in ticket 028 (**the local identity is the inode alone**):

- **Why.** `st_dev` is not stable across boots: a btrfs subvolume gets an anonymous device number
  at mount time (seen on a real machine: the same subvolume came back under another number after
  a reboot, its inodes unchanged); device-mapper/LVM minors, USB disks and NFS do the same. With
  `(dev, ino)` recorded, the first reboot stopped everything on the root guard (`LocalRootReplaced`,
  at every boot), and lifting the guard alone would have left no node paired with its row by
  identity (conflict copies, re-uploads, deletions).
- **Why the inode suffices.** Everything pdrive syncs is on the root's file system: the scan
  classifies an entry whose live `dev` differs from the root's live `dev` (or a mount point's root,
  `STATX_ATTR_MOUNT_ROOT`) as `OtherFileSystem`, never entered, never paired; the effects reach a
  path only through folders of the root's file system. Among those nodes the inode is unique.
- **What is recorded and compared across runs**: the engine's `LocalInode` (`model.rs`), in
  `synced`, `settings` (the root) and the intent journal (the conflict copy's expected identity);
  pairing, the hash policy, the actions' expectations (§ 8.1), `TrashExpectation` snapshots,
  `daemon/echo.rs` and the exclusion's checks compare inodes.
- **What is compared within one run only, with the device** (`scan::LiveIdentity`, never
  recorded): the scan's "same folder before and after its listing" and final check, a file not
  replaced while it is hashed (and the digest cache of one scan), the upload source re-examined on
  its descriptor at the end of its reading (`DiskSource`), "on the root's file system" (the scan's
  classification, `DiskFs::open_parent`, the snapshot of a folder to trash, `.pdrive/tmp/` at
  opening), and each action's precondition: the node must have the expected inode **and** be on the
  root's file system (`matches_expectation`), so that a mount point with the same inode number in
  its own file system never passes. The trash's placement (home trash or `$topdir`) compares the
  devices of the moment, as before.
- An `OtherFileSystem` entry keeps the inode it has in its own file system; the engine does not
  require it to be unique (`LocalObservation::new`), the scan does not count it as "an inode met
  twice", and it is never paired (as before).

### 6.3 Reconciliation

Pure function `reconcile(synced, local, remote, label) -> Plan` (ticket 010; `label` = device name
and local date-time of the conflicted copies, supplied by the caller: the engine does not read the
clock; excluded folders, `Exclusions`, since ticket 019, § 6.5). The plan is **disposable**:
recomputed on every cycle, never persisted (only the intent journal is, § 9).

| Local \ Remote | unchanged | created | content changed | moved/renamed | deleted |
| --- | --- | --- | --- | --- | --- |
| **unchanged** | — | download / create the folder | download the revision | move locally | local trash (guards § 8) |
| **created** | upload / create the remote folder | same name: merge (§ 6.4) | — | — | — |
| **content changed** | upload a revision | — | **edit conflict** unless same SHA-1 | download nowhere: move locally then upload the revision | **the edit wins**: re-upload as a new file |
| **moved/renamed** | move remotely | — | move remotely + download the revision | same destination: nothing; otherwise **the remote wins** (local move undone) | **the move wins**: re-upload at the new place |
| **deleted** | remote trash (guards § 8) | — | **the edit wins**: download again | **the move wins**: download again at the new place | both: forget the row |

General rules (inspired by the Windows engine and by Dropbox, note 07 § 5 and 10):

- **An edit or a move always beats a deletion.**
- **Folder deletion**: propagated node by node, from the bottom up. A folder is moved to the trash
  on the other side only if its whole subtree on the other side is unchanged relative to `synced`
  and fully known. Otherwise the live items are saved (the folder is recreated on the side that
  deleted it, with only what changed) — this is the fix for narrrl bugs B211/B214. On the Proton
  side, trashing a folder takes its whole subtree with it, including what we have not seen: so a
  remote folder is only trashed if the mirror of that folder is complete and up to date.
- **Pseudo-conflicts** are absorbed without a copy: same changes on both sides (same content, same
  destination, double deletion).
- **Edit conflict** (and create/create of files with the same name but different contents): the
  **remote keeps the name**, the local version is renamed to a conflicted copy and then uploaded as
  a new file. Both versions exist on both sides; nothing is lost.
- **Name of the copy** (Dropbox-style, with the host to tell two machines apart, and the time for two
  conflicts on the same day): `rapport (conflicted copy machine 2026-11-28 143005).pdf`; extension
  kept; name truncated at a character boundary to stay ≤ 255 bytes; collision → suffix
  ` 2`, ` 3`… inside the parenthesis (`rapport (conflicted copy machine 2026-11-28 143005 2).pdf`).
  No extension for a folder, a hidden file (`.bashrc`), a name that ends with a dot, or beyond
  64 bytes (`crates/engine/src/conflict_name.rs`).
- **Move/move** to different destinations, move **cycles**: the remote wins, the local move is
  cancelled (no data at stake).
- **Create/create of folders** with the same name and same parent: merge (the local folder adopts
  the `link_id`); this is also what absorbs the race "the creation event for our folder arrives
  before the response" (note 10 § 10.9).
- **Names**: exact byte comparison (Linux and Proton's `Hash` are case-sensitive and do not
  normalize Unicode). A remote name containing `/` or NUL, equal to `.`/`..`, or longer than
  255 bytes is **unsyncable**: the node is reported (`filestatus`: "unsyncable") and its
  subtree frozen, never deleted remotely. A non-UTF-8 local name is unsyncable in the same way.
  Symbolic links, pipes, sockets, devices, and everything on a different file system than the
  root: ignored and reported, never followed.
- **Implementation (ticket 010, `crates/engine/src/reconcile.rs`)** in two stages. (1) A **target
  tree**: each node (synced, new on one side, or merged pair) receives a fate — kept (place and
  content expected on both sides), gone (to be trashed on the other side), forgotten (deleted on
  both sides), held (deletion impossible without risk: `DeletionBlocked`) or frozen. The rules
  above apply to it in this order: freezing of whatever cannot be known (and of everything hanging
  below it, in the synced, local, remote or target tree), merging of creations, matrix, cycles (the
  remote wins: the local moves in the cycle are cancelled), life of deletions (bottom up; a folder
  deleted on one side and moved on the other comes back **with everything it contained**; a folder
  with a frozen synced descendant row is neither trashed nor forgotten), name collisions. (2) An
  **ordered plan**, obtained by simulating both sides action by action: each action names its paths
  as they will be when it runs, carries the expected state (§ 8.1) and the `depends_on` list of
  earlier actions it needs (parent created or moved, name freed, subtree emptied of what leaves
  it); the executor skips the dependents of a failed action and continues with the rest. The plan
  is valid when executed in order, one action at a time.
- **Actions**: `Adopt` (complete `synced` row, no side effect), `Forget`, `Upload`,
  `UploadRevision`, `Download`, `DownloadRevision`, `CreateLocalFolder`, `CreateRemoteFolder`,
  `MoveLocal`, `MoveRemote`, `TrashLocal`, `TrashRemote` (with the rows they forget),
  `RenameLocalToConflictCopy` (with, for an edit conflict, the row that goes to "set aside"),
  `ReportUnsyncable`. A creation writes a new row (`RowRef::New`) or rewrites that of the restored
  node (`RowRef::Existing`); a parent created earlier in the plan is designated by the action that
  creates it (`CreatedBy`). The creation of a restored folder carries `vacates`, the rows that the
  executor marks vacant on that side with its intent (ticket 027, § 6.2).
  A move writes the place into the row only when both sides are there (`Completion::Records`);
  when the other side moves further along in the plan, nothing (`RecordsNothing`): a failure
  between the two replans from the truth.
- **Row uniqueness constraint**: no action gives a row a place that another row still holds (swap
  of two names in progress); the row then takes a free hidden name (`.pdrive-swap-N-nom`), which
  the next cycle replaces by adoption (both sides are there).
- **Deadlocks** (two names swapped, a node that takes the place of the folder that contains it, a
  folder created where a file that must enter it sits): one of the nodes is parked under a free
  hidden name `.pdrive-swap-N-nom`, then joins its place. The row of a parked node whose other side
  is already in its place records the parking place: a stop between the two leaves the next cycle
  a simple move of the parked side. Clarified in ticket 011 (deadlocks and loops found by the
  property tests): a node **to be trashed** that occupies a wanted place is parked too (its row
  with it, so that a failure of the trash is not read as a move by the user), then trashed from the
  parking place; a parking name also avoids the places held by rows; a row already parked under a
  parking name of that name stays there as long as its place is held (by a frozen row, for
  example) instead of changing it every cycle; the trashing of a folder no longer waits for a
  descendant whose row has already left it, but waits as long as a descendant row still hangs there
  (an orphan row would make `synced` invalid: better `Stalled`, reported).
- **Row dependencies** (ticket 011): an action that gives a row a place freed earlier in the plan
  (forget, trash, move) depends on the action that frees it; a row placed under a row that the plan
  moves, or one of its ancestors, depends on those moves (otherwise a failure would leave
  two rows at the same place, or a cycle of parents). A revision (downloaded or uploaded)
  waits for the moves of its own node (a downloaded file is a new inode: a move issued after it
  would wait for the old one).
- A row **set aside** that is found again by pairing with the remote content (download done but
  not recorded, § 9) is adopted, linked to the file found.
- **Conflicted copies**: edit conflict → the remote keeps its name and place; the local version
  becomes the copy **where the user left it** (its local folder), then is uploaded.
  Name collision → the node already at that place remotely wins, otherwise the one already there
  locally; a local loser becomes a conflicted copy (folder included, without extension); a remote
  loser facing something that pdrive does not move (symbolic link, frozen node) is frozen and
  reported (`NameTaken`), never renamed remotely.
- **`.pdrive`** directly under the remote root: reserved (the local root keeps pdrive's files
  there), reported, never downloaded.
- **Plan order**: parent folder creations first; moves before creations and deletions; trashing of
  the topmost node only; a failure prunes the descendants of the action, the rest of the plan
  continues.

### 6.4 First sync and merge

Without a `synced` row (first launch, lost database, reset), the engine **merges**: folders with the
same path are paired; files with the same path and the same SHA-1 (remote according to the xattr)
are paired; files with the same path and different contents → edit conflict; a file without a known
remote SHA-1 → conflict (never blind adoption, bug B248). **A merge never deletes anything.** It is
also the non-destructive exit from every guard: `pdrive reset` empties `synced` and merges again.

### 6.5 Selective sync (`exclude`)

Dropbox semantics: an excluded folder stays in the cloud and leaves the disk; **an exclusion never
produces a remote deletion** (note 12 B197: adding an exclusion pattern used to move the remote
copy to the trash, "in the database, absent from the walk" being read as a deletion).
Implemented in ticket 019 (`crates/engine/src/exclusion.rs`, `crates/pdrive/src/sync/exclusion.rs`,
`crates/pdrive/src/exclude.rs`).

- **By link.** A folder is excluded by its `link_id`: the exclusion follows it when another client
  moves or renames it, and survives a trashing followed by a restore. Only folders can be excluded
  (synced folders, or mirror folders not yet downloaded).
- **The same filter on the three states**, in the engine (`pair` and `reconcile` receive
  `Exclusions`): a remote node that is excluded or under an excluded folder (`Anchoring::Excluded`)
  is paired with nothing and stays frozen (never downloaded, never touched, its events without
  effect); it **holds its place** on the remote side, so a folder that contains it is never moved to
  the Proton trash (its local deletion is `DeletionBlocked`: the rest of its content goes, it
  stays in the cloud, and comes back with what it contains if the excluded folder is included
  again). A synced node that another client has moved into an excluded folder leaves the
  sync like a node that left the synced folder (`DeletionProof::Excluded`): its local copy goes to
  the XDG trash if it is unchanged (audit cause `excluded`, message `Moved to the trash: x (moved
  in Proton Drive into a folder excluded from the sync, where it stays)`), otherwise the edit wins
  and is uploaded again as a new file — unless what it has become is not known (undecryptable or
  inapplicable name, other type): it then stays frozen, its local copy kept (perhaps the only
  readable one, B212) and reported on its line (found by a long campaign of the property). A local
  entry in the place of an excluded folder (and everything below it) is frozen and reported
  (`SelectiveSyncConflict`, "selective sync conflict"): neither uploaded nor deleted. These places
  are computed after the pairing of creations (an excluded folder inside a folder created on both
  sides is found where the merged folder is) and are taken from the conflicted copies.
- **The mirror also follows the excluded subtrees** (no change to § 7.2): `exclude remove`
  immediately finds what needs to be downloaded. The cost (re-reads of the events of an excluded
  folder) has not been measured (known limit, § 5). A forgotten `synced` row keeps its
  still-active node in the mirror (only the verdicts leave with it, and what pdrive itself moves to
  the Proton trash): without this, a file moved into an excluded folder by another client was no
  longer known to the mirror and never came back on inclusion (found by the repetition of the live
  test).
- **`exclude add <folder>`**: the engine decides (`exclusion::excludable`, pure) on a fresh scan
  (hashed where the signature has changed: a file that was touched but not modified stays synced),
  the database and the mirror. Refused, nothing is changed, if the local subtree is not entirely
  synced: a local entry without a row (`is not in Proton Drive yet`), modified, moved or deleted
  here and not yet propagated, a symbolic link, a non-UTF-8 name, an unreadable folder, the folder
  itself (or a folder above it) moved on one side and not yet synced (the folder must be at the
  requested path on both sides), or a node below it that pdrive cannot verify in Proton Drive
  (`cannot be checked in Proton Drive`: undecryptable name, absent from the mirror…).
  A remote modification not yet downloaded does not prevent it (the most recent version is in the
  cloud). A folder designated by its path in the mirror is "only in Proton Drive" only if neither it
  nor anything below it has a `synced` row (otherwise it is a synced node moved by another client,
  not yet applied here: refused, `changed in Proton Drive`; found by a long campaign: excluded by
  its new path, it left the disk without the checks above). Otherwise, two steps, each durable
  before the next: (1) an `exclusion` row in `removing_local` (the `synced` rows kept: they are what
  the local copy must still be); (2) the local folder to the XDG trash, re-verified contents
  included (`TrashExpectation`, like `TrashLocal`), then **one** transaction forgets the rows of
  the subtree (and their `retry` failures), sets the exclusion to `active` and writes the audit
  row. Ticket 019 reversed the planned order (forgetting the rows in the first transaction): with
  the rows kept, a resume can still verify the local copy, and an abandon leaves the sync as it
  was. A refusal by the trash (folder changed in the meantime, no trash) abandons the exclusion,
  nothing is removed. A failed trashing is judged on a new scan, as at resume (`removal`): a local
  copy that has already gone (renamed into the trash, then a failed `fsync`) completes the
  exclusion, without an audit row (its place in the trash is not known); abandoning it would have
  kept rows without a copy, read at the next cycle as a local deletion, and the folder would have
  gone to the Proton trash (ticket 027). A folder only in Proton Drive is excluded in one
  transaction; a folder that is already excluded or under an excluded folder changes nothing.
- **Resume** (`exclusion::resume`, at the end of `sync::recover`, before `exclude add` without a
  daemon, and at the start of each `sync_once` — one query when nothing is half-done; an
  `exclude add` of the daemon whose trashing failed without the folder being able to be re-examined
  leaves the exclusion in `removing_local` after the startup resume, and a plan would read the
  absence of the local copy as a deletion to be reported to Proton Drive): an exclusion left in
  `removing_local` is completed if the local copy is still as synced (trash, then transaction) or
  already absent (transaction only), and abandoned otherwise (`exclusion` row erased: the `synced`
  rows are intact, the sync resumes as before, nothing is removed; problem `not excluded after
  all`). The engine only sees an exclusion as `active`.
- **`exclude remove`**: the `exclusion` row erased; the subtree becomes a "remote created" again
  and is downloaded; a local folder of the same name is merged (create/create, § 6.4).
- **Outputs** (modeled on `dropbox exclude`, paths relative to the root, sorted): `Excluded:`
  then the excluded folders (`list`, `add`), `No directories are being excluded.`, `No longer
  excluded:` then the folders included again; each refusal on the error output, code 1.
  Folders are shown where the mirror now places them, otherwise under the recorded path.
- **`filestatus`** of an excluded folder or of a path below it: `excluded` (even a local entry in
  selective sync conflict: the problem is in `status`).
- Known limits: the local scan still walks an entry in selective sync conflict (without syncing
  it); nested exclusions are kept as they are (including the parent leaves the child excluded); an
  excluded folder whose ancestor is absent from the mirror without proof is no longer recognized as
  excluded, but as an orphan (frozen, never deleted): its local place is then no longer reserved,
  and a local folder created there would be uploaded and then refused by Proton (name taken, 2500),
  which reschedules.

### 6.6 Decisions on remote events

Pure function `decide(mark, mirror[id], re-read node, scope, now, generation) -> Decision`, table
of note 10 § 10.4 (appeared, restored, moved, content modified, trash, left scope, stale read →
reschedule, draft → reschedule, undecryptable → kept as is). Implemented in ticket 015
(`crates/engine/src/remote_decision.rs`), with:

- **the mirror types** (`MirrorNode`, `MirrorKind`, `MirrorPresence` including `Pending`,
  `Generation`, `UnixSeconds`), which the database stores;
- `ingest(page)`: one mark per named link (unknown type included: re-reading is always safe); a
  known type without a link loses the attribution (`Attribution::Lost` → `Resync`); an unknown type
  without a link is ignored;
- `mark(row?, link, reason, now, read_after)`: idempotent merge (S6); the strongest reason, the
  first absence and the patience kept; the backoff advanced by any new mark; the `read_after` floor
  never moves back (a check does not anticipate the re-read that an event is waiting for);
- `ancestry(parent, root, mirror, fresh placements)`: walks up the parents, fresh reads first (an
  ancestor re-read in the trash wins over the mirror), the mirror otherwise; returns `Inside`,
  `UnderTrash`, `Outside`, `MissingAncestors` (in scope under folders that the mirror does not know:
  to be re-read first, so that no node hangs without a parent), `Unsettled` (contradiction, cycle,
  more than 64 levels) or asks for the place of an unknown ancestor;
- `decide`: absent and known → `AbsentOnce` then, at 30 s at least, `Gone(ConfirmedAbsent)`;
  absent and unknown → re-read for 15 min (30 s, then doubled) if an event announced it, otherwise
  nothing; draft → same patience; trash, under a folder in the trash or out of scope and known →
  `Gone(Trashed | LeftScope)`; in scope and new or returned from a verdict → `Upsert` (folder:
  content `Unknown` until its `Deep` examination; likewise a known file re-read as a folder,
  ticket 027 — Proton is not supposed to change the type of a link, but a folder whose children
  nobody has listed is never `Complete`); known and different → `Upsert` (previous revision kept),
  except the revision before re-read (stale read, S9: re-read during the patience); identical →
  `Seen` (the echo, S8; a folder updated by an event is examined `Shallow`). An undecryptable name
  enters the mirror as such: the engine freezes the node and reports it ("quarantine", S12),
  nothing is deleted;
- `examine(folder, listed IDs, mirror)`: new (to re-read), missing (to check by ID, never removed:
  S3), seen, seen subfolders (`Deep` examination); `descendants`: what a verdict on a folder
  reaches.

### 6.7 Guards (pure, tested as such)

- **Root**: if the local root no longer exists, has changed inode, no longer has its
  `.pdrive/root-id` marker, or is empty while `synced` is not (mount point unmounted, folder
  recreated) → stop, no action, state "intervention required". The root's identity is its inode
  plus the marker, never its device (ticket 028: `st_dev` is not stable across boots, § 6.2): the
  marker catches a recreated folder and an unmounted mount point, the inode a copy restored at the
  same path. The same applies if the synced
  remote folder changes ID or volume, is moved to the trash, or leaves "My files".
- **Mass deletions**: if a cycle wants to move to the trash (on either side) more than 50 items or
  more than 10% of the synced items, nothing is deleted; the daemon goes into a waiting state
  ("N deletions awaiting confirmation") until `pdrive resume --allow-deletions` or until the cause
  disappears. The rest of the sync (creations, edits) continues.
  Clarified in ticket 010: what is counted is the **rows** that the moves to the trash take with
  them (a folder of 60 files counts as 61); the 10% rule only applies above **10 deletions**
  (otherwise deleting 2 files out of 5 would require confirmation; both trashes keep them anyway);
  whatever depends on a held action is held too (`DependsOnHeld`, for example a creation that was
  waiting for the freed name).
- As long as the remote mode is not `Steady` (bootstrap, `Refresh`), no local deletion is
  executed.
- **Parking a held trash action** (ticket 027, review E3): a node to be moved to the trash that
  occupies a wanted place is first parked under `.pdrive-swap-N-…` (§ 6.3, deadlocks), and its
  trash move depends on that move. When the trash move is held (mass deletions, mirror not
  `Steady`), the parking is held too, with the same cause: otherwise the user's folder stayed
  hidden under a parking name for as long as the deletion was waiting. Whatever was waiting for
  the place freed by the parking is held by `DependsOnHeld`.
- Implementation: `crates/engine/src/guards.rs` — `check_roots` (local root: presence, inode,
  marker, emptied while `synced` is not; remote folder: volume, link, trash, leaving "My files")
  and `hold_deletions(plan, synced, mode, authorization)`, which returns the plan without the held
  actions and the list of those actions with their cause.

---

## 7. Change detection

### 7.1 Local

- **Full scan** at daemon startup (changes made while it was stopped have no event), after an
  inotify overflow (`IN_Q_OVERFLOW`), and every 6 hours as a safety measure (metadata reads only;
  only files whose `(size, mtime_ns)` has changed are hashed).
- Laid down in ticket 012 (`crates/pdrive/src/local/scan.rs`, `scan(root, HashPolicy)`): by
  descriptors (`openat(O_NOFOLLOW | O_DIRECTORY)` relative to the parent, `statx` without following
  links, `rustix`), never a followed link nor a crossed mount (other `dev`, or
  `STATX_ATTR_MOUNT_ROOT` for a bind mount of the same filesystem). Each entry: type, `dev`/`ino`
  (the engine receives the `ino` only, ticket 028), `nlink` (`> 1` → `HardLinks::Multiple`), size, `mtime` to the nanosecond; the `ctime` is used for
  checks (not by the engine). **A snapshot or nothing**: a folder is kept only if it did not change
  while it was being read (identity, `mtime`, `ctime` identical before and after, no entry vanished
  between `getdents` and `statx`; re-read up to 3 times), and once the whole tree is read, **each
  folder is examined again** and must still be as it was read. Without this final check, a file
  moved during the scan from a folder not yet read to a folder already read would be in neither of
  the two lists, and would read as deleted (proved by a race test that kills the mutant). An inode
  seen twice, a folder that vanished or was replaced before it was opened: same verdict. The tree
  is then walked again (3 times at most, hashes kept in cache), then the scan fails
  (`ScanError::KeptChanging`): never a torn observation; the caller retries later. Unreadable
  folder (permissions, I/O, too many descriptors) → `Unknown(reason)` for its subtree only;
  unreadable or missing root, or root that is not a folder → error. Streaming SHA-1 (1 MiB buffer)
  only for a file whose signature differs from that of `synced` for the same inode, or requested
  by the previous plan (by path), and only if it did not change during the read (identity, size,
  `mtime`, `ctime` before and after, bytes read = size); opened `O_NONBLOCK` (a substituted FIFO
  does not block); an unreadable file is reported (`hash_failures`), its SHA-1 stays unknown. The
  `.pdrive/root-id` marker (128 random bits in hexadecimal, written `O_EXCL` and `fsync` by
  `create_root_marker`) and the root identity are read **through the same descriptor** as the
  content: `LocalScan::root_state()` feeds `guards::check_roots`. A `.pdrive` that is a link does
  not count as a marker.
- Known limitation: a file moved **by the user** into a folder that cannot be read but can be
  written to (`-wx` permissions, very rare) disappears from the observation while its old folder is
  `Complete`: the engine would read it as deleted (to the Proton trash, so recoverable). The engine
  could refuse local deletions as long as an `Unknown` folder is writable; not done (case never
  encountered).
- **inotify**: one watch per folder (added when a folder is created), mask
  `CREATE | DELETE | MOVED_FROM | MOVED_TO | CLOSE_WRITE | MODIFY | ATTRIB | DELETE_SELF |
  MOVE_SELF`. Events only serve to mark "dirty" paths to rescan (never to infer an operation); the
  truth is the rescan of the folder concerned. If the `max_user_watches` limit is reached: periodic
  scans (every 5 min) and a warning in `status`.
- **Refused folder** (ticket 027, review B6): an `add_watch` refused for a reason other than the
  limit (`EACCES` of an unreadable folder, `ENOMEM`…) is no longer silenced. The folder is held
  (`Watches::unwatched`, with the error) and the published coverage becomes
  `FoldersUnwatched { folders, first, reason }` (full run every 5 min as for the limit, warning in
  the log); a folder that vanished or is no longer a folder (`ENOENT`, `ENOTDIR`, `ELOOP`) has
  nothing to watch and is not held. The held folders are retried **every minute** by the inotify
  thread (a `chmod +r` produces no event for someone not watching the folder): once finally
  watched, the folder and what it contains are reported as changed (they may have changed without
  being seen) and the coverage becomes `Complete` again. Held rather than "retried at the next scan
  of the folder": the scan belongs to the control thread, the watching to the inotify thread, and
  one attempt per minute of a few `inotify_add_watch` calls costs nothing. A move, an overflow or
  the root coming back re-watch the whole tree and recompute the list.
- Laid down in ticket 017 (`crates/pdrive/src/local/watch.rs`): a dedicated thread (the kernel
  queue is drained even while the control thread is transferring), non-blocking
  `rustix::fs::inotify` and `poll(2)` at 1 s. Watches are `DONT_FOLLOW | ONLYDIR`, never across a
  link or another filesystem, not in the root's `.pdrive/`. A folder created or arrived: watched
  with its whole subtree, its files reported as "just written" (they may have been written before
  it was watched). A folder moved (`MOVED_FROM`/`MOVED_TO` of a folder), an overflow
  (`IN_Q_OVERFLOW`), the root lost then back: **the whole tree is re-watched** under its current
  paths (the watches of a folder that left the tree are removed); overflow and root back tell the
  daemon that events were lost (`EventsLost`: full run). The coverage (`Complete`, `LimitReached`,
  `RootUnwatched`, `Unavailable`) is published at each change; outside `Complete`, the daemon does
  a full run every 5 min, and `RootUnwatched` asks for one immediately (ticket 018: the root guard
  stops it without doing anything and `status` says `Needs attention` instead of "up to date" for
  5 min). **The rescan is full**: each daemon run goes through `sync_once` again, full scan
  included (0.2 s for 50,000 files, ticket 012), instead of a partial rescan of the dirty folders;
  the rule inherited from ticket 012 (source and destination of a move rescanned together) is thus
  satisfied by construction. The partial rescan will wait for a measurement that justifies it: in
  ticket 022, a run with no changes on 5,000 files (scan, guard, events, reconciliation) takes
  0.1 s in release and re-reads nothing remotely (11 requests, no listing of the tree); its cost is
  its memory (§ 5), not its duration.
- **The daemon's own writes** (ticket 026: published download, folder created, local move, XDG
  trash) come back through inotify like the user's; previously, each one counted as `Syncing` for
  ~3 s and a run for nothing (2 requests to Proton). The control thread therefore looks at each
  reported path **before** counting it (`crates/pdrive/src/daemon/echo.rs`): the database
  (`StateDb::recorded_along`, the `synced` row of each component from the root, up to the first
  absent one) and the disk (`scan::look_along`, each component by descriptor, without following
  links, classified as the scan classifies it, up to the first one that is absent or is not a
  folder) must agree component by component: same folder (identity), same file (identity, size,
  `mtime` to the nanosecond, a single link), or nothing where nothing is recorded; and the root
  must be the one the guard records. Then the scan would see no local change there: the event is
  ignored (`<7>N local event(s) showed only pdrive's own writes`). Everything else counts as
  before: new path, absent, modified, of another type, file set aside or with multiple links,
  `.pdrive/`, unsyncable name, database or disk error. **Never a path discarded without this look
  at the disk**, done after reading its event: an edit made right after a download (before or after
  its own event, before or after the executor's transaction) differs from what the run recorded
  (the state of the temporary file, taken before its publication) and is still uploaded (race test
  `an_edit_right_after_a_download_is_still_uploaded`). The criterion is the engine's (§ 6.2:
  identity, then signature `(size, mtime)`), only stricter; it applies to any path, not only those
  the daemon has just written (an edit already uploaded by the run during which its event was
  waiting is ignored in the same way). Discarded: the "local-only run" idea (scan first, Proton
  only if the scan differs), which did not solve the transient `Syncing`.
- **Stability before upload**: a file is uploaded only if it has received no event for 2 s and two
  successive `stat` calls agree; after the upload, if it changed during the read (size,
  `mtime_ns`, `ctime`), the revision is considered "torn" and a new upload is planned (the database
  records only what was read, bug B40). Laid down in ticket 017: the paths that had an event less
  than 2 s ago are passed to `sync_once` (`SyncOptions::settling`) and their
  `Upload`/`UploadRevision` skipped (with their dependents) until the next run, which the daemon
  schedules when they are quiet; a file written endlessly holds back only itself (a run takes place
  at most 10 s after a first change). The two `stat` calls: the one from the scan and the one from
  the open descriptor (`open_source`). The torn read is detected **before** validation: at the end
  of the content, `DiskSource` does `statx` again on the same descriptor (identity, size, `mtime`,
  `ctime`); a mismatch makes the read fail, and the upload is abandoned without validation
  (`SourceChanged` → replan). Ticket 027 (review B9): this error carries a type of its own
  (`local::fs::TornRead`, inside the `io::Error`), and only it (together with a file longer than
  announced) counts as `SourceChanged`; a real read error (`EIO`…) is a failure of the action
  (`retry` table), and no longer three replans followed by "it kept changing".
- Ignored: `.pdrive/` at the root (marker and temporary files), and that is all. No heuristic
  ignore list (`*.tmp`…): a real file must never be excluded silently (B95); stability is enough
  for files being written.

### 7.2 Remote

Algorithm from note 10 § 10, implemented in ticket 015 (`crates/pdrive/src/sync/remote_mirror.rs`,
called at the start of each cycle, after the root guard):

1. **Bootstrap**: with no cursor, `events/latest` is read and stored (mode `Bootstrap`, generation
   + 1) with a `Deep` examination of the root, **before** any listing (S2).
2. **Ingestion**: each page of events becomes `remote_dirty` marks, **in the same transaction** as
   the cursor that follows it (S1), including empty advances. `More` with an unchanged cursor stops
   the read (no loop). `Refresh` (or a cursor rejected with 2061, after re-reading `events/latest`):
   cursor set to the last event, mode `Resync`, generation + 1, `Deep` examination of the root;
   **the mirror is never emptied** (S13). A failure (timeout, 429, 5xx, unreadable response) stops
   the run without writing anything; `2501` stops everything (`SyncError::VolumeUnavailable`), with
   no local effect (S5).
3. **Work**, in rounds: each folder to examine (children by ID; new ones to re-read, missing ones to
   verify, seen ones marked seen — and also re-read during a renewal, since their events are lost)
   then each due mark, re-read in batches of 100, with unknown ancestors placed in plaintext;
   `decide` for each one, in order, against the mirror as the previous decisions left it; one
   transaction per batch. A verdict on a folder sets its descendants to `Pending` with a `Verify`
   mark: each one is removed only after its own re-read (a node moved out of the folder before the
   trash has not left). During a renewal, an updated (moved) folder is also examined `Deep`. A node
   is not decided while one of its ancestors has a mark that is not yet due (its re-read place could
   lag behind that ancestor's change); a node with an undecryptable name is placed only on fresh
   reads, never on the mirror (an ancestor may have left the folder).
4. **Rest**: nothing left to examine and no due mark on a node that the mirror tracks (active or
   `Pending`); a mirror in renewal then verifies by ID each node not seen in the generation, then
   goes `Steady`. Marks on links that the mirror does not track (an announced creation not yet
   readable, an event elsewhere on the volume) are re-read during the patience and hold nothing
   back. As long as the mode is not `Steady`, no local deletion is executed (`hold_deletions`).
   Verdicts that no `synced` row names are erased.

**Re-read delay** (found by the model test): a re-read by ID may lag behind a write that the stream
already describes (replicas, note 10 § 8.2, I6); a stale read identical to the mirror would hide
the change forever. An event mark is therefore not re-read before `read_delay` (3 s against
Proton); during a renewal, **nothing** is re-read before this delay counted from the moment the
cursor was set (no event would correct a stale read of an earlier change; `volume_state.renewed_at`,
ticket 017: previously counted from the start of each run, the floor receded every time and the
daemon, which does not wait, would never have finished a renewal — proven by a test). `sync --once`
waits these few seconds (`Clock::wait_until`) rather than leaving them to the next run; the daemon
does not wait for them and schedules a run at the due time of the marks; longer retries (absence to
confirm, patience) are left for the next run, and the output says so (`N change(s) in Proton Drive
are still being checked`, outcome `Incomplete`).

**Echo** of our own writes: each remote write records its result in the mirror in the transaction
that closes its intent (upload, revision, folder created, move; a move to the trash removes the
whole subtree from the mirror); its re-read event gives `Seen`. A single writer (`sync --once` is
sequential: ingestion never takes place during an effect): the note's `own_op` table is not
needed, the intent is enough. A rescheduled or failed effect marks its links to re-read, and so does
the link that holds a name rejected with 2500: the next cycle re-reads instead of trusting the
mirror. A hard stop during a folder creation (the event arrives before the response) is resolved by
create/create merge (§ 6.3): adoption, no duplicate.

**Proton adapter**: it keeps each node decrypted (folder key included); a re-read node whose parent
is not yet unlocked makes its chain of parents climb **in plaintext** up to a known folder: if it
reaches the synced folder root, the chain is decrypted downward; otherwise (node elsewhere on the
volume) nothing is decrypted, only its place and state are used. A write on a node that this process
has not yet read re-reads and decrypts it on demand. The chain is read in slices of 64 parents up to
its end (known folder, top of the volume, or an already seen folder: a loop stops), at most 64
slices (4,096 folders); when cut off after 64, a deeper node was read as being elsewhere on the
volume, on every call (ticket 027, review B8). Known limit: the engine's ancestry
(`remote_decision::MAX_DEPTH`, 64) does not yet place a node deeper than 64 folders under the
synced root (it stays "being checked").

**Known limits**: the note's optional periodic verification (§ 10.6) is not done; the volume identity
guard at startup is the root one (§ 6.7), with no persisted `Stopped` state (a stop is a daemon
state, ticket 017); a blocked page (`More` with no advance) defers the event read to the next run,
and the marks left by a previous run are then re-read without the re-read delay (a stale read is
corrected by these events on the next run).

---

## 8. Execution and safety of side effects

### 8.1 Preconditions

Each action carries the expected state on both sides and re-checks it **just before** the effect:

- local: the file or folder still has the expected identity, size and `mtime_ns`;
- remote: `CurrentRevisionID` (revision), `OriginalHash` (rename, move), state re-read by ID
  before a move to the trash.

A mismatch is not an error: the action is abandoned, the node is marked for review, and the next
cycle replans with the real state.

### 8.2 Atomic local writes

- Download into `<root>/.pdrive/tmp/` (same file system), `fsync`, full verification
  (size, SHA-256 of the blocks, manifest signature, SHA-1 of the plaintext).
- Laid down in ticket 006 for `pdrive get /remote <local>` (`pdrive/src/local/mod.rs`, `PartFile`):
  the download is written to `<local>.pdrive-part`, created with `O_EXCL` (a leftover from an
  interrupted attempt is refused, never reused or overwritten), and deleted on the slightest error;
  if it has verified: `fsync`, `renameat2(RENAME_NOREPLACE)` to `<local>` (a file that appeared in
  the meantime is never replaced: error, part file deleted), `fsync` of the folder. A target that
  already exists is refused before any call. A target that is a folder receives the file under its
  own name (like cp). In an imported session, `get` goes through the sandbox guard like writes do.
- New file: `renameat2(RENAME_NOREPLACE)` to its place (a file that appeared in the meantime is
  never overwritten: conflict).
- New version of an existing file: `renameat2(RENAME_EXCHANGE)` between the temporary and the
  target, then a check of **the old content that was moved out**: if it matches `synced` (identity,
  size, `mtime_ns`, **and SHA-1**, ticket 027), it is deleted (this version exists in Proton's
  revision history); otherwise (a local edit that arrived during the download), it is placed in a
  conflicted copy. The "check then replace" window is thus closed.
- `fsync` of the folder after each rename. Conflicted copies are created with `O_EXCL` /
  `RENAME_NOREPLACE`.
- Laid down in ticket 013: the `LocalFs` port (`crates/pdrive/src/local/mod.rs`), its disk
  implementation `DiskFs` (`local/fs.rs`) and its in-memory double `MemoryFs` (`local/memory.rs`),
  held to the same contract by the same scenarios (`tests/local_fs.rs`, each run on both).
  Methods: `scan`, `create_temp` / `discard_temp`, `publish_new`, `replace`,
  `rename_to_conflict_copy`, `create_dir`, `move_node`, `trash`, `clean_temporaries`. Paths are
  walked from the root descriptor, folder by folder (`openat(O_NOFOLLOW |
  O_DIRECTORY)`, same file system required, `.pdrive/` refused); preconditions are checked with
  `statx` without following links, just before the effect; a mismatch is a typed error
  (`SourceChanged`, `Taken`, `ParentChanged`, `TargetChanged`, `Changed`) that the orchestrator
  handles as "replan", never as "force".
  - Temporaries: `.pdrive/tmp/` (created 0700 on open, refused if it is a link or on another file
    system), `part-<16 hex>` created with `O_EXCL`, mode 0666 minus the umask.
  - `publish_new`: `fsync` of the content, file state read **on its descriptor before** the rename
    (an edit just after publication therefore differs from what `synced` records: it is seen),
    `renameat2(RENAME_NOREPLACE)`, `fsync` of both folders.
  - `replace`: the target must be a regular file; the temporary is first renamed
    `swap-<16 hex>-<name>` (`fsync`), then exchanged with the target (`RENAME_EXCHANGE`): after a
    crash, a `swap-` is always a version that was moved out (or a verified download) and goes to
    the trash, while a `part-` is always a download and is deleted. What was moved out is compared
    with what is expected (`SyncedVersion`: regular file, identity, size, `mtime` to the
    nanosecond, **then SHA-1 of the content**): equal → deleted (version present in Proton's
    history); different (in-place edit, or an editor's atomic save = new inode) → renamed to a
    conflicted copy alongside (`conflict_copy_name` with the supplied label, folder names
    re-read, `RENAME_NOREPLACE`, next name if taken); failing that, XDG trash; failing that, left
    in `.pdrive/tmp/` for the startup cleanup. The result (`PreviousVersion`) says which, for the
    `audit` line.
  - **Only the content proves that there was no edit** (ticket 027; decision made for Louis, whose
    priority is never to lose data, against the cost of hashing on every replacement). An edit
    that keeps the size and resets the original `mtime` (`cp -p`, `touch -r`, an application that
    restores its dates) has the signature of `synced`: on the signature alone, it was deleted
    permanently. Before the `unlink`, the version that was moved out is therefore re-read and
    hashed (`hash_file` of the scan: same descriptor, unchanged before and after the read, bytes
    read = size) and its SHA-1 compared with that of the node's `synced` line (the executor reads
    it in `rows`; the engine only plans this replacement if the local content is that of the
    line). Different, unreadable, changed during the read, line without a hash, or a version that
    cannot even be examined (`statx` failed): **kept as an edited version** (conflicted copy).
    Cost: one read of the replaced file, on every new revision downloaded.
  - **Past the rename, never an error** (ticket 027, reviews B2, B4, B11). Once the exchange
    (`replace`) or the publication (`publish_new`, `PartFile::publish` of `pdrive get`) is done,
    the effect has taken place: a failed `fsync` becomes `Durability::Unconfirmed { reason }` in
    the returned value (`Replaced`, `Published`), reported to the user
    (`Problem::NotDurable`: "written, but the disk did not confirm it…", a warning from
    `pdrive get`), and the `synced` line is written as for a success. Before, the error made the
    action retry even though the download was in place, left the version that was moved out in
    `swap-*` without saying so, and a re-run `pdrive get` was refused with "target exists".
  - A moved-out version that is **unchanged** and whose deletion fails is
    `PreviousVersion::UnchangedLeftInTemporaries` ("the version it replaced, the same as the
    previous version in Proton Drive, could not be removed…"), and no longer the message for an
    edited version (review B5).
  - A download that was not exchanged (exchange failed, `fsync` failed just before) is already
    named `swap-`: it is deleted, and if the deletion fails it takes a `part-` name again; left as
    `swap-`, the startup cleanup would have taken it for a user's version and sent it to the XDG
    trash.
  - For tests only, a seam (`local::DiskStep`, `injected_failure`, compiled to nothing outside
    `cfg(test)`) makes the `fsync`, the `statx` of the moved-out version, the exchange or the
    deletion of a temporary fail after the fact, which a healthy disk cannot do on demand;
    `MemoryFs::unconfirm_next_rename` does the same for the orchestrator.
  - The folder moved to the trash is re-verified **contents included**:
    `TrashExpectation::for_action` (pure) takes, from the plan's observation, the snapshot of the
    subtree (relative paths, identities, file signatures); it is refused (`None`, so no trash) if
    the subtree contains a non-UTF-8 name or an unreadable folder. Just before the effect, the
    subtree is re-read through descriptors and must be identical.
  - Only three production functions delete anything, verified by a test that reads the sources
    (`tests/no_deletion.rs`): `DiskFs::remove_temporary` (`unlinkat` relative to the descriptor of
    `.pdrive/tmp/`, never a folder), `XdgTrash::release_reservation` (the `.trashinfo` that the
    call has just created, when the entry could not take its place), and `remove_part` (the
    `.pdrive-part` of `pdrive get`, created with `O_EXCL` by the same process).
  - Known limits: the window between the precondition and the rename is not closed (a file
    replaced during those microseconds would be moved into its place: nothing is lost, the next
    scan sees it); an application that keeps the file open and writes to it **after** the exchange
    writes into the moved-out version, which is deleted if it still matched what was expected
    (signature and content) at the time of the check (like any replacement by rename); the
  `mtime` of a downloaded file
    is the time it was written, not Proton's (not requested).
- Upload: streaming read from an open descriptor; SHA-1 computed during the read; stability check
  afterwards (§ 7.1).
- Laid down in ticket 014: `LocalFs::open_source(path, expected)` opens the file through
  descriptors (`O_NOFOLLOW | O_NONBLOCK`) and verifies identity, size and `mtime` **on that
  descriptor** (otherwise `SourceChanged`): what is uploaded is the verified file. The `synced`
  line records the file **as opened** (B40): modified during the read, it differs from the line at
  the next scan, which uploads it again; a changed size stops the upload (`SourceChanged`, nothing
  committed). Limit: a file modified during the upload and then reset to its original date (same
  size) would not be uploaded again.

### 8.3 Trash

- Local deletion → `trash` on the Proton side (recoverable from the web app).
- Remote deletion → **XDG trash** (freedesktop specification: `$XDG_DATA_HOME/Trash` with
  `.trashinfo`, or `$topdir/.Trash-$uid` if the root is on a different file system than the home
  folder); never `unlink`. Restorable from Nautilus.
- Every move to the trash, on either side, writes an `audit` line with its cause.
- Laid down in ticket 013 (`crates/pdrive/src/local/trash.rs`, freedesktop specification 1.0):
  the home folder trash (`$XDG_DATA_HOME/Trash`, or `$HOME/.local/share/Trash`) if it is on the
  root's file system (device of the nearest existing ancestor, then of the opened `files/` and
  `info/` folders); otherwise the one at the root's `$topdir` (highest ancestor on the same
  device, or mount root): `$topdir/.Trash/$uid` if `$topdir/.Trash` is a real folder with the
  sticky bit, otherwise `$topdir/.Trash-$uid` (created 0700, refused if it is a link or not owned
  by us). An entry: `info/NAME.trashinfo` created with `O_EXCL` (0600), written, `fsync` of the
  file and of the folder, **then** the node renamed into `files/NAME` with `RENAME_NOREPLACE`
  (name taken → reservation released, `NAME.2`, `NAME.3`…; nothing is ever overwritten in the
  trash), `fsync` of `files/` and of the original folder. A crash between the two leaves at worst
  a `.trashinfo` without a file, ignored by trash browsers, never a file without information.
  `Path=`: canonical original path (relative to `$topdir` in a `$topdir` trash), bytes outside the
  unreserved set of RFC 3986 and `/` encoded as `%XX`; `DeletionDate=`: local time
  `YYYY-MM-DDThh:mm:ss`, supplied by the caller (`ConflictTime`, like the label of conflicted
  copies). No `directorysizes` cache (optional). No usable trash → `NoTrash` error, the node stays
  in place: never a deletion instead.
- **Local time** (decision of ticket 014, inherited from tickets 010 and 013): `local_time.rs`
  reads the system's zone (`/etc/localtime`, `TZif` v1 to v3, RFC 8536) without a date library:
  the transitions up to the last one, then the POSIX rule from the file footer (`Mm.w.d`, `Jn`,
  `n`, negative hours or beyond 24 h), for the names of conflicted copies and the `DeletionDate=`
  of the trash. Unreadable or uncomprehended zone → UTC (names remain valid, only the time is
  shifted). `TZ` is not read (the systemd service does not set it).

---

## 9. Crash recovery

Durability order of an action: **(1) intent journaled → (2) side effect → (3) one transaction that
updates `synced` and the mirror and closes the intent.** The plan itself is never persisted.

At startup: cleanup of `.pdrive/tmp/` (files "moved out" by an interrupted `RENAME_EXCHANGE` go to
the XDG trash, never to the bin; `LocalFs::clean_temporaries`, ticket 013: `part-*` deleted,
`swap-<hex>-<name>` sent to the trash under `<name>`, any other name sent to the trash as well —
pdrive never deletes what it did not name; each entry sent to the trash produces an `audit` line
`left_by_interrupted_replacement`, written by the caller), then each remaining intent marks its
nodes to be re-verified on both sides (local rescan, re-read by ID) and is deleted. The next cycle
replans from the observed state. Because reconciliation compares states and pseudo-conflicts (same
content, same folder) are absorbed, a side effect that was carried out but not recorded converges
with no duplicate and no loss:

| Crash between… | On restart |
| --- | --- |
| validation of a remote revision and (3) | both sides changed to the same SHA-1 → adoption |
| creation of a remote folder and (3) | create/create with the same name → merge |
| `RENAME_EXCHANGE` and (3) | local content = remote revision → adoption; the old content moved out → XDG trash |
| move to the trash and (3) | re-read by ID: `Trashed` → the row is forgotten |
| restore (node downloaded again or re-uploaded to the side that had deleted it) and (3) | found by pairing at the same place and with the same content on the other side (§ 6.2) → adoption; a folder, only if its row is marked vacant on that side (which the intent of its creation writes, ticket 027) |
| creation of a folder that restores and the restore of what it contained | the rows of what it contained were marked vacant on that side with the intent of its creation (ticket 027): they are put back, never sent to the trash on the other side |
| move and (3) | both sides at the same place → adoption |
| rename to a conflicted copy and (3) | **to be closed by the executor**: without the "set aside" row, the engine sees the copy as the file that was moved and edited, and makes a copy of the copy (nothing is lost, but the name is ugly). On recovery, a rename-to-copy intent whose target exists with the expected identity records the set-aside before any reconciliation (ticket 014). |
| partial upload | draft left on the server side: deleted at the next upload (same `ClientUID`) |

Transfers do not resume in the middle of a file after a restart (no SDK does this): they start
over.

Laid down in ticket 014 (`crates/pdrive/src/sync/mod.rs`):

- **Orchestrator** (`sync_once`): up to 20 cycles of "observe (local scan + § 7.2) → root guards →
  reconcile (and, if the plan asks for hashes, hash then reconcile again before acting) →
  `hold_deletions` → execute in order", until a cycle with nothing to do. Each action: intent in its
  own transaction (boundary `BeforeIntent` then `BeforeEffect`), effect through the ports
  (preconditions checked just before), then **one** transaction (`AfterEffect` then
  `AfterTransaction`) that writes the `synced` row (inserted or rewritten, `CreatedBy` parent
  resolved by the action that created it), the forgotten rows, the mirror, the `audit`, clears the
  subject's `retry` failure and closes the intent. An effect that did not take place closes its
  intent in a transaction (and counts a failure if it is not a simple "replan"). An action whose
  dependency failed, or whose subject failed in this run, is skipped; a subject replanned 3 times
  in one run (it keeps changing) is reported and left alone. A `SignedOut` stops everything. Proton
  not answering a write (`Unreachable` from the port's write errors, ticket 027) stops the run like
  a read with no answer: the daemon is `Offline`, not `Error`. The intent is closed and its links
  marked to be re-read in a transaction, with no failure counted (no `retry` delay): the daemon
  restarts within the same process, without `recover`, and the write may have taken place
  (creation, move, trash: the re-read or the events say so, create/create merges); an upload is
  `Unreachable` only before its validation (a leftover draft is deleted at the next upload), a
  validation with no answer stays `Unconfirmed`. The `retry` failures of a vanished subject are
  removed: those of a forgotten row in the transaction that forgets it, those of a local path at
  the first scan of a run that no longer sees it (or in the transaction that writes a row at that
  path).
- **Startup** (`recover`): `clean_temporaries` (one `audit` line per leftover sent to the trash),
  then the remaining intents: a conflicted copy whose target exists with the expected identity
  records its "set aside" row (and its `audit`) before any reconciliation; all intents are closed,
  and **their local paths are hashed at the first scan** (`Recovery::verify`,
  `HashPolicy::and_paths`). Found by crash injection: without this hashing, a download that was
  published but not recorded (crash between `publish_new` and the transaction) remained a "new
  file" with an unknown SHA-1, which the engine could not recognize as the remote content (§ 6.2,
  pairing by place and content): it made a conflicted copy of it, and the remote version ended up
  twice. Then `prune_audit`.
- Ticket 015: the remote links of the remaining intents are marked to be re-read by ID
  (`remote_dirty`, `verify`) in the transaction that closes them; the mirror settles them at the
  first cycle. Mirror transactions have their own crash boundaries (`Boundary::BeforeMirrorWrite`,
  `AfterMirrorWrite`), which crash injection also walks through.

---

## 10. Daemon

Published states (ticket 018, `pdrive-engine::status`): `Starting`, `UpToDate`, `Syncing(n)`,
`Paused`, `Offline(reason)`, `WaitingForConfirmation(n)` (held deletions), `Incomplete(n)`
("Synced, except N problems"), `NeedsAttention(reason)` (guard triggered, session expired, root not
found), `Error(reason)`; and `NotRunning`, as seen from the CLI.

Network and suspend: a request "with no answer" (timeout, connection, 5xx, 429 once its retries are
exhausted) switches to `Offline` with exponential polling (5 s → 5 min); a refusal (4xx: 9001,
access denied, request refused) or an unreadable response switches to `Error: …` with the same
backoff (ticket 023). A jump between the monotonic clock and the wall clock (resume from suspend)
triggers an immediate poll of events and a rescan of dirty folders. Nothing is inferred from an
outage.

systemd: `packaging/pdrive.service` (`Type=notify`, `ExecStart=%h/.cargo/bin/pdrive daemon`,
`Restart=on-failure`, `WantedBy=default.target` — and not `graphical-session.target`, which a
Hyprland session does not necessarily activate). `READY=1` is sent when the database is open;
`STOPPING=1` on shutdown; `SIGTERM` terminates cleanly (intents kept). If the keyring is locked or
the session is missing, the daemon waits and retries (ticket 020: without `--session-file`,
`pdrive daemon` takes the session from the keyring, never opening a dialog box).

Laid down in ticket 017 (`crates/pdrive/src/daemon/`):

- **Threads.** *Control* (the only one that writes the database and uses the ports; transfers
  included, one at a time), *inotify* (§ 7.1), *signals* (`signal-hook`), *IPC* (ticket 018, § 11:
  one thread that accepts, one per connection). A single `mpsc` channel links them to control. The
  **workers** (parallel transfers) and a separate **event thread** are **not built, by decision**
  (instruction from Louis of 2026-12-01, BRIEF: no parallel transfers to Proton, the limiter is
  never lifted); moreover, as long as transfers are done by the control thread, pages of events
  read in parallel could not be ingested any sooner (control, the only writer, is busy), and
  parallelism should be measured before it is paid for in complexity. The status is published in a
  shared snapshot (§ 11) and logged when its state or its reason changes.
- **The work**: a *run* is `sync_once` (full scan, root guard, mirror refresh, plan, actions, until
  idle); a *poll* reads one page of events without writing anything, to find out whether a run is
  worth it (when idle, the daemon costs Proton one request per poll). `sync::recover` runs once per
  process, before the first run; its `Recovery` is used until the first run that succeeds.
- **Scheduling**, pure (`daemon/schedule.rs`, monotonic time elapsed since startup, randomness as a
  parameter): a run at startup; after a local change, when the folder has been quiet for 2 s, or
  10 s after the first change; a file held as "being written" at the start of a run is picked up
  again at the end of that run if it lasted longer than its quiet delay (ticket 027: on a loaded
  machine, it was never uploaded any more); polling every 30 s ±20 % (note 10 § 10.7), a run if the
  page has events; a run right at the due time of what a run left behind (remote marks
  `remote_dirty.due_at`, failures `retry.next_attempt_at`, never less than 2 s: no runaway loop),
  10 s after a folder that "kept changing" during the scan; a full run every 6 h, or every 5 min if
  some folders are not watched. Actions whose subject has a future `retry` due time are skipped
  together with their dependents (`Retries::WhenDue`; `sync --once` keeps `EveryRun`). A clock
  (`DaemonClock`) that never sleeps: `wait_until` does nothing, the due time becomes a timer.
- **Offline**: a run or a poll that Proton leaves unanswered (`SyncError::Unreachable`,
  `EventsError::Unreachable`) → `Offline (reason)`; no more runs, only polls after
  5 s × {1, 1, 2, 3, 5, 8, 13, 21…} (at most 5 min); the first answer triggers a run (the local
  changes kept in the meantime). The HTTP client already does its own retries (`Retry-After`,
  backoff) inside a request.
- **Refusal** (ticket 023): `SendError::kind()` / `RequestError::kind()` (`pdrive-proton`) classify
  a failure as `FailureKind::NoAnswer` (transport, 5xx, 429 after its retries, 5xx proxy page) or
  `Refused` (any other HTTP code, unreadable or oversized body). The errors of the remote port that
  stop a run (`ObserveRootError`, `LatestEventError`, `EventsError`, `ReadNodesError`,
  `ReadPlacementsError`, `ListChildrenError`) have two variants, `Unreachable` and `Failed`; an
  unexpected response (non-conforming body, undecryptable node, inconsistent pagination) is a
  `Failed`. `Failed` → `SyncError::Remote` → `Error: Proton Drive: …` (`<3>` in the log), **with
  the offline backoff** and not the fixed one minute of local errors: asking again right away would
  be refused again (instruction from Louis: do not bother Proton for nothing). The same applies at
  connection (`ConnectionEnd::Refused`). Writes (actions) do not change: an action failure,
  whatever its cause, is a problem of the run and goes through the `retry` table.
- **Sleep**: at each wake-up (at most every 10 s), the advance of the wall clock is compared with
  that of the monotonic clock (`CLOCK_MONOTONIC` does not count suspension); a gap of more than 30 s
  (or a wall clock that goes backwards) → immediate poll and run, even when offline.
- **Connection**: session, keys, "My files", test folder, root resolved by its path and compared
  with the recorded link (≈ 10 requests, once per connection). `SignedOut` (session expired,
  revoked, missing, key passphrase refused) → `Needs attention`, wait until the session file or the
  keyring item changes (re-read every minute, session lock released in the meantime so that
  `pdrive login` can write; ticket 020; the daemon still holds it while it re-reads the keyring, up
  to 10 s: `pdrive login` therefore waits for the lock for up to 15 s,
  `LockWait::UpTo(LOGIN_LOCK_PATIENCE)`, instead of advising to stop a daemon that is precisely
  waiting for this login, ticket 027, review A6; the other commands and the daemon do not wait for
  it, `LockWait::No`), never a refresh in a loop; keyring locked, unreachable, or session held by
  another process → `Needs attention`, new attempt one minute later; network → `Offline`, refusal →
  `Error`, new attempt with the same backoff; local folder missing, root changed or root guard
  triggered (`Outcome::Stopped`) → `Needs attention`, everything is reopened one minute later (local
  folder, connection, root resolution: a disk remounted, a folder restored); database or local
  folder error → `Error`, new attempt one minute later. Imported session: test folder missing, not
  an openable folder, or several entries of that name → `Needs attention` (only the user can do
  anything about it); its listing unanswered → `Offline`, refused → `Error`. These outcomes are
  typed (`ConnectionEnd`, an outcome of the domain and not the error of a function: `ended_by`,
  `open_target` → `Opened`, `run_sync` and `poll` → `Next`), their reasons without the `Error: `
  of the command line.
- **Stop**: on the first `SIGTERM`/`SIGINT`, `STOPPING=1`, then the current run stops at its next
  `BeforeIntent` or `BeforeMirrorWrite` boundary (like a crash, consistent journal; an action that
  has started finishes and is recorded). After 10 s of grace (`TimeoutStopSec=30`), or on a second
  signal, the process terminates wherever it is: every step of the synchronization is designed to
  survive that (§ 9), the restart resumes from the intent. The stop flag is raised before the
  `Stop` message is sent, and every wait of control (`wait`, hence `sleep`, `hold_while_paused`,
  `keep_until_saved`) looks at it first: a `Stop` already consumed by a previous wait is never lost
  (otherwise the daemon slept until the grace period, without removing its socket or saying
  `Stopped`). The waits return `Waited::{Continue, Stop}`.
- **Log** on stderr, one line per effect, new problem (not at every run), state change
  (`Status: Up to date`, `Status: Offline (…)`, `Status: Needs attention: …`); prefixes `<3>`,
  `<4>`, `<6>`, `<7>`. Nothing of the session or the keys.
- **Tests**: `PDRIVE_DAEMON_TIMINGS` (`poll_ms=300,settle_ms=300,…`, including the request timeout
  and the HTTP client backoff, and a simulated watch limit) is accepted only with `PDRIVE_API_URL`
  (fake server on the loopback): short delays never target Proton. `crates/pdrive/tests/daemon.rs`:
  the binary against the fake server, which can stop and restart on the same port
  (`FakeProton::stop`/`restart`).
- Exit codes: 0 stopped, 1 startup failure (database locked…), 2 not configured, no session given,
  test delays outside tests (`RestartPreventExitStatus=2`).

## 11. IPC and CLI

Unix socket `$XDG_RUNTIME_DIR/pdrive/control.sock` (folder 0700, `SO_PEERCRED` check: same UID).
Protocol: one JSON request per line, one JSON response per line; `subscribe` sends a line at each
state change. Message types in `pdrive` (a single module, versioned with the binary: no backward
compatibility to maintain).

| Command | Effect / output |
| --- | --- |
| `pdrive init --local <folder> [--remote </chemin>]` | Creates the configuration (state database); default remote folder: the root of "My files". |
| `pdrive login [--username NAME]` / `logout` / `whoami` | § 4.3. `login`: `Signed in as alice. The session is kept in the system keyring (never your password).`; `logout`: `Signed out of alice: the session is revoked and removed from the system keyring.` or `Not signed in.` |
| `pdrive start` / `stop` | `systemctl --user start/stop pdrive.service` (prints the result, Dropbox-style). |
| `pdrive daemon` | The daemon itself (launched by systemd). |
| `pdrive status` | `Up to date` / `Syncing N files` / `Paused` / `Offline` / `Error: …` / `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)` / `Not running`. `--json` option; `--follow`: reprints it at each change (§ 12). |
| `pdrive filestatus [path…]` | `chemin: up to date | syncing | unsyncable (raison) | excluded | conflict | unwatched | doesn't exist`, one line per path, aligned like Dropbox (`unknown (the daemon did not answer for it)` for a path without an answer). |
| `pdrive exclude [list]|add|remove <folder…>` | § 6.5; outputs modeled on Dropbox (`Excluded:`, `No directories are being excluded.`, `No longer excluded:`), refusals on the error output and exit code 1. Daemon running: through the socket; stopped: directly on the database. |
| `pdrive pause` / `resume [--allow-deletions]` | Suspend / resume; confirm held deletions. |
| `pdrive reset` | Forgets the synced state and merges again (non-destructive way out of a guard). |
| `pdrive ls`, `get`, `put`, `mkdir`, `mv`, `rm` | Direct diagnostic tools on the remote (daemon stopped), useful for live tests. `ls [--long] [/path]` (ticket 003): one name per line, folders suffixed with `/`, sorted by bytes, an undecryptable entry shown as `<name cannot be decrypted>` and explained on stderr; `--long` adds type, real size, date (UTC), SHA-1, revision, signature status, and the drafts. `mkdir /chemin`, `mv <source> <destination>` (like mv(1): into an existing folder keeping the name, otherwise to the new name; same folder = rename), `rm <path…>` (Proton's trash, never a deletion) — ticket 005, outputs `Created folder …`, `Moved … to …`, `Moved to trash: …`. With an imported session (the only possible connection before ticket 020), these writes are **confined to the test folder** (`Sandbox::TestFolder`), and `mkdir /proton-drive-linux-tests` is the only write allowed at the root. `put <local file> </destination>` (ticket 007): like cp(1), into an existing folder under the file's name, otherwise under the new name; never onto a taken name; reads from the open descriptor, `fstat` before and after (size, mtime, ctime): a file modified during the upload is reported; output `Uploaded <local> to </distant> (10 KiB)`. An existing file is replaced only with `put --replace` (ticket 008): a new revision on the one seen at that moment (the taken name is learned from the server's refusal, without a prior search, or from the path that designates the file), refused if the file changes elsewhere in the meantime; without the option, `already exists (pass --replace to upload a new version of a file)`. The `ClientUID` is the session's (field `pdrive_client_uid` of the session file). |

Exit codes: 0 success, 1 error, 2 usage; `status` (and `filestatus`, `pause`, `resume`) returns 3
if the daemon is not running.

Set down at ticket 018 (`crates/pdrive/src/{ipc.rs,cli.rs,daemon/serve.rs}`,
`crates/engine/src/status.rs`):

- **Socket.** `ipc::bind` creates `$XDG_RUNTIME_DIR/pdrive/` with mode 0700 (an existing folder is
  set back to 0700, and refused if it is not a folder owned by the user), replaces a socket left
  there (the daemon already holds the state database lock: no other daemon for this state is
  listening) and touches nothing else (`ipc::remove_socket` only removes a socket, the only site
  allowed by `tests/no_deletion.rs`). It listens **before `READY=1`**. Each connection goes through
  `SO_PEERCRED` (`rustix::net::sockopt::socket_peercred`): a different UID is refused and logged
  (pure decision `ipc::peer_allowed`, tested; a real second user cannot be created without `sudo`:
  the 0700 folder is the first barrier, the check the second). Without an absolute
  `XDG_RUNTIME_DIR`, the daemon syncs without a socket (warning) and the CLI says so (`reset` and
  `exclude` then go through the database, as with a stopped daemon: its lock tells whether a daemon
  is running); a socket that cannot be bound or served prevents the daemon from starting.
- **Protocol** (`ipc.rs`, `serde`): `{"request":"status"}`, `filestatus{paths}` (absolute paths,
  UTF-8), `pause`, `resume{allow_deletions}`, `reset`, `subscribe`; responses
  `{"status":{…}}`, `{"files":[…]}`, `{"paused":{already}}`, `{"resumed":{was_paused,
  deletions_confirmed}}`, `{"reset":{message}}`, `{"error":{message}}`. The booleans on the wire
  are `enum`s on the Rust side, serialized as `true`/`false`: `allow_deletions` is the engine's
  `DeletionAllowance` (`Confirmed` ↔ `true`), `already` and `was_paused` a `PauseState`
  (`Paused` ↔ `true`, also the snapshot's pause state). `FileView.state` is a
  `FileState` in `snake_case`: `up_to_date`, `syncing`, `unsyncable`, `excluded`, `conflict`,
  `unwatched`, `does_not_exist`, and `unknown`, which only the CLI writes (`unknown (the daemon did
  not answer for it)`, a path the daemon gave no answer for). `{"error":{message}}` carries the text
  of the control's typed error (`DaemonResetError`, `ChangeExclusionsError`), rendered by
  `serve::answer`. Lines are limited to 1 MiB;
  read timeout 60 s, write timeout 10 s per connection; an unreadable request receives an error and
  the connection remains usable.
- **Snapshot** (`daemon/serve.rs`, `Snapshot` under `Mutex` + `Condvar`): activity, pause,
  *noticed* paths (inotify, outside `.pdrive/`, not yet seen by a run), *planned* paths
  (`Report::Pending` at each `sync_once` cycle: the local paths of the actions of the guarded plan,
  skipped ones included; removed at each `Report::Done`, except the original of a conflicted copy,
  whose new version is the next action), remote re-reads in progress, held deletions, problems of
  the last run (path, line, reason). The control modifies it in place, holding the lock for a few
  microseconds; the IPC threads answer without ever waiting for a run. `Syncing N` counts noticed ∪
  planned paths (files **and folders**), plus the remote re-reads; a path that failed is no longer
  counted there (it is a problem).
- **`filestatus`**: lexical placement (absolute path, `.` and `..` resolved without following
  links) relative to the registered root; `.pdrive` at the root → `excluded`; `.pdrive` further
  down, invalid name → `unsyncable (reason)`; absent → `doesn't exist`; problem from the last run →
  `unsyncable (reason)`; work remaining on the path or a descendant (ordered set: the descendants
  of a folder follow it) → `syncing`; conflicted copy name (`is_conflict_copy_name`) → `conflict`;
  `synced` row → `up to date`; otherwise `syncing` (on disk, not yet synced: never "up to date" by
  default). The `synced` row is read by a **read-only SQLite connection** specific to the request
  (`StateReader`, WAL: sees the last committed transaction, neither blocks nor waits for the
  writer); an unreadable database gives `syncing`. Output aligned like `dropbox filestatus`, paths
  as typed; without an argument, the current folder; a non-UTF-8 argument is declared `unsyncable`
  by the CLI itself.
- **`status`**: title, then the reason under `Offline`, then at most 10 indented problems
  (`--json` has them all). The daemon logs `Status: …` when the state or the reason changes, not
  at each file.
- **`pause` / `resume`.** A request that must wait for the run to finish (pause, reset) raises the
  `hold` flag then goes through the channel: the current run stops at its next `BeforeIntent` /
  `BeforeMirrorWrite` boundary (like `SIGTERM`: the action that has begun finishes and is
  recorded, no intent left open), and the control serves the request **before any other run**
  (otherwise each run would stop at its first boundary: a loop found and fixed by a test). While
  paused: neither runs nor polling (also when offline); inotify keeps noticing, `filestatus` shows
  `syncing`. `resume --allow-deletions` confirms only if deletions are held at that moment, for the
  next run only (`DeletionAllowance::Confirmed`); the response says how many.
- **`reset`** (`reset_state`): in one transaction, `forget_sync` empties `synced`, the mirror
  (`remote_node`, `volume_state`, `remote_dirty`, `folder_scan`), the journal (`intent…`) and
  `retry`, and keeps `settings` and `audit`; the folder found at the synced path is registered
  again (identity, mark read, or written if missing): this lifts the "emptied", "replaced" and
  "mark" guards and the held deletions, through a merge that deletes nothing. The remote folder
  stays the registered one (a moved remote is not `reset`'s business). Daemon running: done by the
  control between two actions, then an immediate run. Daemon stopped: directly; unreadable database
  (`SchemaMismatch`, `Damaged`, `NotPdrive`) → `StateDb::set_aside` under the lock:
  `state.db` → `state.db.<date>.bak`, `-wal` → `.bak-wal`, `-shm` → `.bak-shm` (names paired for
  SQLite, `RENAME_NOREPLACE`, database moved last, folder `fsync`ed), never a deletion; settings
  re-read from the old one, read-only, if they can be read (otherwise `pdrive init` is requested),
  new database created.
- **`exclude`** (ticket 019): `{"request":"exclude_list"}` is served from the snapshot (which
  holds the excluded folders, republished after each run and each change); `exclude_add{paths}` and
  `exclude_remove{paths}` (absolute paths, placed lexically like those of `filestatus`) raise
  `hold` and go to the control like `reset`, which serves them between two actions (a `DiskFs`
  opened for the occasion, the startup recovery done first) and then starts a run; response
  `{"exclusions":{excluded, removed, refused}}`. Without a daemon, the CLI does the same work on
  the database (lock taken), after only the recovery of the exclusions (the rest of the journal
  waits for the next sync, which hashes what it touched).
- **`start` / `stop`**: `systemctl --user start|stop pdrive.service`; `Starting pdrive...` then
  `Done!` when the socket answers (30 s at most), `pdrive is already running!`, `pdrive isn't
  running!`, `pdrive daemon stopped.` when the socket no longer answers (40 s at most).
  `PDRIVE_SYSTEMCTL` replaces `systemctl` for tests, accepted only with `PDRIVE_API_URL`.

Set in ticket 014:

- `pdrive init --local <folder> [--remote </chemin>]`: state database opened (lock), refused if
  already configured; remote folder resolved (a folder whose key opens); in an imported session
  (the only login before ticket 020) **only `/proton-drive-linux-tests` or a folder inside it**
  (otherwise usage, nothing created); local root created if absent (`create_dir_all`, an existing
  root is merged), inode read by the same `statx` as the scan (`scan::root_identity`)
  **before** the `.pdrive/root-id` mark (a failure to read leaves no mark, which would make the
  next `init` refuse), host name (`/proc/sys/kernel/hostname`, `/` and control characters
  replaced, ≤ 64 bytes, `linux` by default or if it is unreadable); `Settings` registered. Output:
  `pdrive will sync <local> with </distant> in Proton Drive.`
- `pdrive sync --once [--allow-deletions]` (without `--once`: usage, which points to
  `pdrive daemon`): settings, remote folder resolved by its path **and** compared with the
  registered link (renamed, moved, another folder → stop before anything), `DiskFs`, sandbox of the
  test folder, `recover` then `sync_once`. One line per effect on standard output, Dropbox-style
  (`Uploaded a.txt`, `Downloaded a new version of b.txt`, `Moved a.txt to b.txt in Proton Drive`,
  `Moved to the trash: x (deleted in Proton Drive)`, `Moved to Proton Drive's trash: y (deleted here)`,
  `Conflict: r.txt changed on both sides; this computer's version is now r (conflicted copy …).txt`),
  `Not synced: <path>: <reason>` on error, then `Up to date` (code 0); otherwise code 1 with
  `Synced, except what is listed above (N problems)`, `Waiting: N deletions need confirmation,
  nothing was deleted (run `pdrive sync --once --allow-deletions` …)`, or the stop of a root guard
  (`Error: the local folder is empty while files are synced; nothing was done (is … on a
  disk that is not mounted? nothing was deleted)`).
  `--stats` (ticket 016) adds, as the last line of the error output, what the run cost:
  `Stats: N requests to Proton (R retried), B block transfers, E events in P pages (S
  resynced), K session refreshes, X s waiting for reads to catch up, Y s paced, Z s in all, peak
  memory M MiB` (the last field since ticket 022: `VmHWM` from `/proc/self/status`, read at the
  end; `peak memory unknown` if it is unreadable).
  Counters from `ApiClient::traffic()` (each attempt, API and blocks separate; waiting for the
  limiter and between attempts), from the `ProtonDrive::events_read()` adapter and from the clock
  (`wait_until`). Only numbers and durations: nothing from the session, the account or the files.
  Used for live tests and for diagnosing the daemon. Ticket 023: `pdrive init --stats` (same
  line, last, once configured) and **`pdrive daemon --stats`**: after each poll and each run, an
  information line `Stats: … ; after a poll` / `; after a run`, cumulative cost since the start of
  the process (finished connections included, except a connection that fails before opening "My
  files": its client is lost with it), `0.0 s waiting` (the daemon never waits). Without the
  option, nothing: a line every 30 s has no place in the everyday log.
- Against the fake server (`PDRIVE_API_URL` on `127.0.0.1`, the only override accepted), the rate
  limiter goes up to 1,000 requests/s: it protects Proton's servers, and a sync test sends hundreds
  of them.

---

## 12. Status in the bar (Omarchy plugin)

Louis's bar is not waybar but Omarchy's: a Quickshell process
(`quickshell -p /usr/share/omarchy/shell`) that loads QML plugins. The status is shown there by a
`bar-widget` plugin, `packaging/omarchy-plugin/louis-saglio.pdrive/` (ticket 023a), the equivalent
of the Dropbox icon in the notification area; it reads a single long-running command.

**Source: `pdrive status --json --follow`** (`crates/pdrive/src/follow.rs`, ticket 021 under the
name `pdrive waybar`, renamed and generalized in ticket 023a). It stays connected to the daemon
(`subscribe`) and, each time what it shows changes, prints the very line of `pdrive status --json`
(without `--json`: the text of `pdrive status`), with no polling:

- **Format**: serialized `StatusView` (`state`, `text`, `reason`, `syncing`, `held_deletions`,
  `problems`, `local_root`, `in_progress`), one line, `\n` escaped by JSON. No markup escaping: the
  texts go as they are to the plugin, which shows them as plain text. `local_root` (the synced
  folder, absolute, if it is UTF-8; absent when no daemon answers) and `in_progress` (the first
  `IN_PROGRESS_SHOWN` = 10 paths with work remaining, sorted union of `noticed` and `planned`;
  `syncing` counts all of them) were added to the protocol for the panel: the folder to open is
  told by the daemon, never guessed.
- **No daemon**: the line of `StatusView::not_running()` (`not_running`), retried every 5 s; socket
  unreachable for another reason (no `XDG_RUNTIME_DIR`, I/O error): an `error` state whose reason
  is the message. Daemon that hangs up (stop, restart): `not_running` right away. A line is printed
  only if it differs from the previous one.
- **Reader gone**: the wait is a `poll(2)` on the socket **and** on the process's standard output
  (no event requested: the kernel reports `POLLERR` by itself on a pipe whose reader has closed,
  `POLLHUP` on a hung-up terminal). The command ends as soon as the bar is no longer there, instead
  of waiting for the next status change while holding a daemon thread. `Client::has_buffered`
  avoids sleeping on a line already read into the buffer.
- **A single command**: `pdrive waybar` and `packaging/waybar-module.jsonc` were removed (Louis does
  not have waybar; its `{text, alt, tooltip, class}` format escaped for Pango carried neither the
  root nor the files in progress, and keeping both would have meant two formats to maintain). A
  future waybar module could read the same command through a small adapter.

**Plugin** (`Panel.qml`, `Model.js`, `i18n/{en,fr}.json`, `manifest.json`):

- `Model.js` (`.pragma library`, pure): `parse` checks each field (known state, positive integer
  counters, lists of texts) and rejects the rest; texts are bounded (240 characters, control and
  bidirectional characters removed, line breaks turned into spaces, cut by code point: Qt's
  JavaScript engine splits `Array.from` by UTF-16 unit), lists cut to 10 with their length kept;
  only an absolute root is opened (a root named `--help` would be read as an option by xdg-open).
  States → 7 icons (Material Design glyphs from the bar's font): `up_to_date`; `syncing` (also
  `starting`); `paused`; `offline`; `attention` (`waiting`, `incomplete`, `attention`); `error`;
  `stopped` (`not_running`, pdrive not found). Tint: `attention`/`error` in the theme's `urgent`
  color (`active` of `BarIconButton`), `stopped`/`paused`/`offline` dimmed (`dimmed`), otherwise the
  bar's color; no hard-coded color. No sync animation (a permanent pulse in the bar is distracting,
  and Omarchy's rules limit animations to < 300 ms).
- `Panel.qml`: `Panel` + `BarIconButton` (tooltip: the translated header, then the reason) +
  `KeyboardPanel` with lazy content (header, reason, files in progress, unsynced problems, keyboard
  and mouse actions, "third-party application" mention). Actions: `pause`/`resume`/`start`
  (`pdrive …`), open the folder (`xdg-open <local_root>`), open `https://drive.proton.me`; nothing
  destructive (`reset`, `--allow-deletions` stay in the CLI). Every command is an argument list
  (`Quickshell.execDetached`), never a shell line; every `Text` is `Text.PlainText`.
- **Followed command**: a `Process` + `SplitParser`; when it ends, restart after 2, 5, 10, then 30 s
  (reset to 2 s as soon as a state is read), state cleared (stale); never started → "pdrive not
  found". The program is the manifest's `binary` setting (`pdrive` in the `PATH` by default, `~/`
  expanded, no shell); changing it restarts the command.
- **Translations**: `Commons.Translations` on `i18n/`; headers rebuilt from the state and the
  counters (plurals through `strings.tn`, numbers through `I18n.formatNumber`); the reasons and the
  problems come from pdrive, in English.

**Tests** (`crates/pdrive/tests/omarchy_plugin.rs`, in the gate, ~9 s): manifest, plugin files
(no link), translation keys used = keys of `en.json` = keys of `fr.json` (plurals and `%1`
included), every `Text` block in `PlainText`, no command through a shell, list of states in
`Model.js` = `StatusState::ALL`. Then Quickshell itself (`qs`, off-screen:
`QT_QPA_PLATFORM=offscreen`, emptied environment, temporary folders) loads the real `Panel.qml` in
a private copy of Omarchy's `Commons`/`Ui`, and `packaging/omarchy-plugin/tests/harness.qml` drives
it: checks of `Model.js` (`model-checks.js`, including the first line of the real
`pdrive status --json --follow`), pdrive not found, lines from a fake pdrive (rejected lines,
hostile names and root), end and restart after ≥ 2 s, actions (fake pdrive and fake xdg-open that
record their arguments: the root `… $(touch pwned); rm -rf ~` arrives as a single argument), open
panel in which every text coming from pdrive is plain text; no QML warning. `KeyboardPanel` is the
only component replaced, in the private copy only, by a window-less stand-in
(`tests/KeyboardPanel.qml`: a layer-shell `PanelWindow` cannot exist off-screen); a test checks that
each of its members exists in the real `KeyboardPanel` and that everything `Panel.qml` gives it is
there. The two tests that need Omarchy (`qs` and `/usr/share/omarchy/shell`) are `#[ignore]`d:
`./gate.sh` runs them where Omarchy is installed and says that it skips them elsewhere, so that
the gate can be green on another distribution and in CI (`.github/workflows/gate.yml`).

SNI icon and Nautilus emblems: out of the first version (§ 17); the same `filestatus` request will
serve them.

---

## 13. Security

- No password stored. The login password and the second password live only in memory during
  `pdrive login` (types wiped on release: `LoginPassword`, `KeyPassword`, `SecondFactorCode`, lines
  read into a `Zeroizing` buffer reserved in advance); they are never sent (SRP). Tests (ticket
  020): outputs, daemon journal, files of the test home folder **and files of the private keyring**
  contain neither password nor token.
- Session and key passphrase: Secret Service only (gnome-keyring). Live-test mode: imported session
  file provided by Louis, 0600, never copied elsewhere.
- No secret in a journal, an output, an error or a panic message: secret types without
  `Debug`/`Display`; HTTP errors never copy headers or request bodies.
- State database 0600 (file names in clear text, as on disk); temporary files in `.pdrive/tmp/`
  (0700); socket reserved to the user.
- Route allowlist (§ 4.1). TLS through rustls with the system/webpki roots; no pinning for now (not
  required for a third party, note 04 § 2).

---

## 14. Tests on a real account

Rules from the brief for the live tests on the author's real account (they take priority over
everything else), and their translation into the code:

| Rule | Implementation |
| --- | --- |
| Imported session `/path/to/live-session.json`, rewritten immediately at each refresh | `FileSessionStore` adapter (§ 4.2): persistence **before** the new tokens are used, atomic 0600 write, lock on the parent folder. Never an SRP login, never a new session. |
| Live tests = tests ignored by default, outside the gate | `crates/proton/tests/live_*.rs` (then `crates/pdrive/tests/live_*.rs`), `#[ignore]`, run with `cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' test -p pdrive-proton --test live_<name> -- --ignored --test-threads=1` (cargo's `[env]` section passes the variable to the test). Without the variable, they fail immediately with a clear message. |
| Write only in `proton-drive-linux-tests/` at the root of "My files" | **"Sandbox" guard** (`pdrive-proton/src/sandbox.rs`, applied by `DriveClient`, ticket 005): a `DriveClient` built with `Sandbox::TestFolder(link_id)` locally refuses any write (create, upload, rename, move, trash, restore) whose target is not **strictly under** the test folder, or whose destination is not it or under it. Two steps: (1) on the caller's view, **without any request**: the root, the test folder itself and any direct child of the root are refused; (2) before the write request, the chain of `ParentLinkID`s **re-read from the server** (batches per level, ≤ 256 levels) must go through the test folder, which must be an active folder, direct child of the root of "My files" (never by name; a broken, looping or too long chain refuses everything; the root cannot be the sandbox). Only exception, named: `create_test_folder` creates `proton-drive-linux-tests/` at the root. The test folder is found by its exact name only once, to obtain its ID. In a live test, the daemon synchronizes only that folder (`--remote /proton-drive-linux-tests`). |
| Never download or decrypt the content of a file not created by us | `DriveClient::check_download` applies the same guard (target strictly under the test folder); the download (ticket 006) calls it before any block request. Listing the names and metadata of the root is allowed. |
| Never empty the trash; touch neither shares, nor photos, nor devices, nor anything outside Drive | No corresponding method exists; route allowlist (§ 4.1). |
| Never display a token, a key, the content of the session | Secret types without `Debug`/`Display`; the live tests print only metadata. |
| Backoff on 429/503; stop on 9001, 401 after refresh, unexpected response | HTTP policy (§ 4.1). The live tests stop at the first of these cases with a named error; the agent records it in its ticket and continues against the fake server. |
| Do not read the backup of the Drive kept on the machine | No code or test references it. |

Identified risk: the imported session was created by rclone under a different `x-pm-appversion`. We
did not know whether its refresh under ours would be accepted (note 04, uncertainty 4). **Resolved
on 28 Nov (ticket 001)**: first live test, `core/v4/users` answered 401, the refresh under
`external-drive-pdrive@0.1.0-alpha` was accepted, the session rewritten, the request replayed
successfully. The first test
first does a **read** with the existing access token; the first refresh is observed carefully (and
the session rewritten before any other request). If the refresh is refused, the session may be
lost: we stop and note it, without retrying.

Ticket 002 (28 Nov): Louis's key chain unlocks fully with the imported key passphrase (active user
keys, all address keys, signing key present), with no refresh and no error code.

Ticket 004 (28 Nov): complete end-to-end read on the real account (identity, keys, bootstrap,
listing of the root of "My files", 5 nodes), with no decryption error, all signatures valid, no
refresh, in 0.6 s and 9 requests. Shape differences with the fake server fixed (§ 4.5, § 15). The
`proton-drive-linux-tests/` folder does not exist yet.

Ticket 005 (28 Nov, `live_metadata.rs`): first write test, successful on the first try.
`proton-drive-linux-tests/` did not exist: created at the root; inside it,
`run-20261128T010427Z/a` created, renamed `b`, `c` created, `b` moved into `c`, `c` moved to the
trash then restored (with `b` inside), `run-…` moved back to the trash; each step checked by a new
listing (names, signatures). 0 refreshes, 0 CAPTCHAs, 19 s. Louis can see the test folder (empty)
in the web application, and `run-…` in the trash.

Ticket 006 (28 Nov): no real download (none of our files were in the test folder before ticket 007;
live test at ticket 009). Only the shape comparison of `live_read` (metadata) was run again, once:
there is no "real-only" field left: `File.ContentKeyPacket`, `File.ContentKeyPacketSignature` and
`ActiveRevision.ManifestSignature` are now emitted by the fake server. Two harmless type differences
remain (`XAttr` is null on the file without attributes and on the test folder created by pdrive).
0 refreshes, 2.4 s.

Ticket 009 (28 Nov, `live_transfer.rs` then `pdrive/tests/live_cli.rs`, once each): first real
upload and first real download, **succeeded on the first try**. In `run-20261128T024649Z/`: files
of 0 B, 1 B, 4 MiB, 4 MiB + 1 and 20 MiB + 12,345 were uploaded and re-read **identical** by the
verified download (valid signed manifest, declared size and SHA-1 matching, valid key packet
signature); new revision re-read; second upload from the same expected revision refused
(`RevisionChanged`, nothing created); raw request on a stale `CurrentRevisionID`: the server
refuses with **409/2511 without `Details`** (the fake answered 409/2500: fixed; pdrive already
re-read the file, without depending on the code); revision draft deliberately left open: read by
`GET …/revisions/{r}` (`State` 0, with our `ClientUID`), listed by `GET …/revisions`, recognized as
ours by the 2500 of the next upload, deleted (`DELETE`, then 2501 on re-read), upload succeeded;
sources failing at the 2nd block (revision and new file): drafts deleted
(`DraftCleanup::Deleted`), file intact, name freed. Upload and download `BareURL` on
`zrh-storage.proton.me` (`BlockUrl` guard satisfied); `PageSize` respected (pages of 2: `[1,2]`,
`[3,4]`, `[5,6]`); `VerificationCode` of 32 bytes. Throughput (**non-optimized** test profile, one
block at a time): upload 1.9–4.3 MiB/s, download 3.6–8.8 MiB/s; ~1.1–1.6 s per small file
(5 to 7 requests, at the pace of the limiter). 0 refreshes, 0 CAPTCHAs, 0 re-reads for latency,
59 s. `live-session.json` intact (mode 600, original fields + `pdrive_client_uid`). The binary
(`mkdir`, `put`, `get`, `put` refused without `--replace`, `put --replace`, `get`, `ls --long`,
`rm`): all passed, 2.4 MiB/s upload, 2.7 MiB/s download for 5 MiB. Left in
`proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/`: `bonjour.txt` (two
versions), `image.png`, `aleatoire-10Mio.bin` and its `.sha256`, for the check in the web
application (`docs/first-run.md`).

Ticket 014 (28 Nov, `pdrive/tests/live_sync_once.rs`, once; test replaced by `live_sync.rs` at ticket 016): first real `pdrive sync --once`,
**succeeded on the first try**, in `sync-20261128T065047Z/` (put back in the trash): upload of a
small tree, empty run, revision uploaded, revision downloaded, file deleted elsewhere
to the XDG trash (re-read by ID of a node in the trash), local deletion to the
Proton trash. 37 s, no discrepancy, no CAPTCHA. The full live test with events remains
ticket 016.

Ticket 015 (28 Nov, same test, once): the same scenario, with the sync now going through the
event stream, **succeeded** in `sync-20261128T080556Z/` (put back in the trash):
`events/latest` and `drive/v2/volumes/{id}/events/{id}` accepted with our `x-pm-appversion`
(uncertainty 11 of note 10 lifted), bootstrap then examination of the root, echo of our four
uploads absorbed (the second run does nothing, 4.4 s), revision uploaded by another client and
trashing seen **in the first run** that followed (12.5 s, including the 3 s re-read delays: the
events were already in the stream), local deletion to the Proton trash. 69.6 s in total (first
run 19 s), no discrepancy, no CAPTCHA, no token in any output.

Ticket 016 (28 Nov, `pdrive/tests/live_sync.rs`, once, after the rehearsal against the fake):
full live test of `pdrive sync --once`, **succeeded on the first try**, in `run-20261128T093101Z/`
(put back in the trash): upload of a tree of 6 files and 2 folders, empty run, edit on each side
and a file created elsewhere, edit conflict (local conflicted copy uploaded, re-read identical by
`get`), rename and move on each side, folder renamed elsewhere, deletion on each side (Proton
trash; temporary XDG trash), restoration elsewhere from the Proton trash (downloaded again),
final empty run; both sides end up with the same 9 entries. Each change from elsewhere was seen in
the first run that followed. Measurements (`--stats` and in-process probe): an empty run costs
11 requests (0.8 to 4.4 s); the first upload 63 requests and 6 block transfers (29 s); no retry,
no wait on the limiter, no session refresh; each run that ingests events waits 3 s (6 s when it
writes: the echo of its writes is re-read at the next cycle, after a new delay). All the events
were in the stream at the probe's first poll (≤ 0.9–4.8 s, including opening the probe), and
every re-read by ID made right away was already fresh: no replica lag observed, the 3 s delay is
kept as a precaution. Types: creation 1, revision 2, rename, move, trash **and restoration** 3
(the fake server and `MemoryDrive` emitted 2 for restoration: fixed), a single event per change,
none for the parents or for the children of a renamed folder; 0 foreign events on the volume
during the test. 200 s, no CAPTCHA, no token in any output.

Ticket 023 (1 Dec, `pdrive/tests/live_daemon.rs`, once, after the rehearsal against the fake):
the real daemon (`pdrive daemon --stats`, production delays), **succeeded on the first try**, in
`daemon-20261201T175240Z/` (put back in the trash): first upload (2 files, 1 folder) 2.3 s after
startup, connection included; at rest, **4 requests in 128 s over 4 polls (1.88 per minute)**,
intervals of 27.9 to 35.8 s; edit, rename with move, and deletion of a folder seen and uploaded in
**4.2 to 9.0 s** (2 s of quiet, then the run); `SIGTERM` during the uploads of `e1`/`e2` (both
finished before the stop, exit 0, `Stopped`); changes made during the stop by a probe (file
created, renamed, trashed) found again at restart in **8.6 to 10.2 s** (connection, event stream,
3 s re-read delay included); `status`/`filestatus` at `Up to date`/`up to date` at every step;
local and remote trees equal. **158 requests** in total (budget 200; probes 43, `init` 9, daemons
106; 7 block transfers in total), 0 retries, no daemon warning, 213 s. The same total as the
rehearsal against the fake server, which counts exactly what it receives. Finding (real as well as
fake): pdrive's own local writes (download, move, XDG trash) come back through inotify; `status`
says `Syncing N files` for ~3 s, and one more run (2 requests) finds nothing to do (fixed at
ticket 026, § 7.1).

Progression of the live tests, one layer at a time (see `todo/`): read (identity, keys, listing of
the root) → metadata writes and creation of the test folder → upload and download round trip in
the test folder → one-shot sync → daemon.

---

## 15. Test strategy

Nothing in the gate touches the network, the real keyring, or the home folder: everything goes
through temporary folders, the fake server and in-memory stores.

1. **Pure unit tests** (`pdrive-engine`, ticket 010: `crates/engine/tests/`): an in-memory world
   (`tests/common/mod.rs`: local and remote trees, `synced` rows, perturbations on each side,
   a **strict** executor that panics on any violated precondition); each scenario checks the plan,
   then runs it until rest (both sides equal, no content lost — trashes and revision history
   included —, one more cycle does nothing). The interruption suites stop each plan after every
   action, make each action fail (its dependents skipped), and simulate a crash between the effect
   of each action and the writing of its row: everything converges without loss. A table of
   scenarios named by case of the matrix in § 6.3, by conflict, by guard, by name rule.
2. **Seeded properties** (`proptest`), in the manner of CanopyCheck: a synced tree is generated,
   perturbed on both sides (creations, edits, renames, moves including cycles, deletions, invalid
   names), the plan is run in memory until rest, and we check: **termination** (≤ N cycles),
   **convergence** (both sides equal, except for items reported as unapplicable), **no loss** (every
   version of content written by "the user" exists at the end under a name, in a conflicted copy or
   in a trash), **idempotence** (one more cycle does nothing), **an exclusion deletes nothing**,
   **an incomplete observation deletes nothing**. The failing seed is printed and the input is
   shrunk.
   Implemented in ticket 011 (`crates/engine/tests/properties.rs`, on the world of
   `tests/common`): a synced tree of depth ≤ 3, names drawn from a small set that provokes
   collisions (case, extension, hidden file, conflicted copy name, parking name, `.pdrive`); in one
   to three rounds, independent perturbations on each side (including identical edits and creations
   on both sides, crossed moves forming a cycle, unhashed files, revisions without SHA-1, multiple
   links, symbolic links, non-UTF-8 names, unapplicable remote names, undecryptable nodes, an
   unreadable local folder, an incomplete remote listing, a node absent from the mirror), then
   cycles whose actions fail, lose their response (effect done, row not written), or whose plan
   stops or crashes; hash requests are satisfied within the loop; the 2500 refusal of a name taken
   by an invisible node teaches the node to the mirror. Invariants: strict executor at every action,
   valid rows after each cycle, never `Stalled` or `NoConflictName`, rest in ≤ 10 cycles with what
   is frozen and then after the incomplete observations are lifted, exact convergence with no report
   when nothing unsyncable was created (otherwise, outside of what the reports freeze, by closure
   across the three trees), no loss (including fresh files that are frozen), deterministic plan and
   identical next cycle, and nothing that an incomplete observation hides or that pdrive cannot read
   is deleted (except for the race of a node that the mirror does not show, carried to the Proton
   trash along with a folder that the engine did not know contained it). A second property generates
   folders of 0 to 70 files and deletions of whole folders: without confirmation, nothing is deleted
   beyond the thresholds, neither per cycle nor in total until rest, and nothing locally as long as
   the mirror is not `Steady`; after confirmation, everything converges. The gate fixes the seed
   (never red by chance) and runs 1,024 cases per property (about 15 s in debug); `PROPTEST_CASES`
   and `PROPTEST_RNG_SEED` (passed through `cargo --config 'env.…'`) set a long campaign. Ticket 019:
   a third property repeats the first with exclusions (`exclude add` as the orchestrator does it if
   the engine accepts it, `exclude remove`, a local folder created in place of an excluded folder):
   no plan trashes, moves, downloads or writes into an excluded folder, nor trashes a folder that
   contains one that the mirror shows; at rest, both sides are equal outside the excluded folders
   and what is reported (only `SelectiveSyncConflict` and `DeletionBlocked` with no other cause).
   The mutants "exclusion ignored by pairing" and "an excluded folder does not block the trashing of
   its parent" make it fail.
3. **Crash injection** (`pdrive`, in-memory ports): interrupt the orchestrator at every boundary
   (before/after side effect, before/after transaction), reload from the database, continue, and
   re-check the invariants of point 2. The in-memory local port (`MemoryFs`, ticket 013) is held to
   the disk's contract by the scenarios of `tests/local_fs.rs` run on both, and adds two hooks: a
   change between the precondition of an effect and the effect (`interfere_before_next_effect`), an
   effect that fails (`fail_next_effect`).
   Implemented in ticket 014 (`crates/pdrive/tests/sync_crash.rs`): `MemoryFs` and `MemoryDrive`
   (the world, which survives the crash), the **real SQLite database** in a temporary folder,
   closed at the crash and reopened; an `Interrupt` stops the run at the n-th boundary (before the
   intent, before the effect, after the effect, after the transaction), for **each** n up to the end
   of the run; then `recover` and normal runs until "up to date". Invariants: both sides equal,
   nothing lost (every content written by "the user" is in a tree, the XDG trash or the Proton
   history, trash included), no content twice in the tree (no duplicate, no copy of a copy), one
   more run does nothing, intent journal empty. Scenarios: those of the engine's interruption
   suites, then seeded random perturbations (SplitMix64, `PDRIVE_CRASH_CASES`, `PDRIVE_CRASH_SEED`
   through `cargo --config 'env.…'`), and a remote write that fails or loses its response.
4 bis. **Private keyring** (ticket 020, `crates/pdrive/tests/login.rs`): each test starts its own
   `dbus-daemon` (configuration with no services directory: nothing can be activated) and its own
   `gnome-keyring-daemon --unlock` in a temporary folder; the binary is pointed to it by
   `DBUS_SESSION_BUS_ADDRESS` and `PDRIVE_TEST_KEYRING_BUS`. The other tests of the binary point
   `DBUS_SESSION_BUS_ADDRESS` to a nonexistent bus and `HOME` to a folder that cannot be created:
   no test reaches the developer's keyring or home folder.
   The private keyring is shared through `crates/pdrive/tests/common/mod.rs` (ticket 024).
4 ter. **The first end-to-end live test** (ticket 024, `crates/pdrive/tests/first_run.rs`,
   ~4 s): steps 1 to 5 of `docs/first-run.md` in order, with the binary, the fake server and the
   private keyring (`pdrive login` with a TOTP code, `whoami`, `ls`, `get`, `init`, `sync --once`
   and the guided scenario, daemon through `start`/`stop` against a fake `systemctl`, `status`,
   `--follow`, `filestatus`, `pause`, `resume`, `exclude`, `reset`, `daemon --stats`, switching to
   all of "My files", `logout`, direct tools); the web application is played by a second session of
   the account (imported file). Then **every `pdrive` command quoted** in `README.md`,
   `CHANGELOG.md`, `docs/*.md` and `packaging/omarchy-plugin/README.md` (code blocks and inline
   code) must have been run by this test, with the same subcommand and at least the quoted options:
   a document that quotes a command that was never run fails the gate.
4. **Fake Proton server** (`fake-proton`): real HTTP on `127.0.0.1`, in-memory state, never
   decrypts anything (like the real one). It reproduces table 5.1 of note 08 — **stricter than the
   real server where there is doubt** (verification token required, consecutive block indices,
   non-empty manifest, PKESK/SEIPD consistency between revisions, uniqueness of `Hash`, a single
   revision draft, `OriginalHash`/`CurrentRevisionID`), answers in the same shape (`Code`,
   `{Code, Error, Details}`, `Date` header, batches in 1001), keeps an event journal per volume
   (`More` pagination, `Refresh`, duplicates, disorder), and can inject faults (429 + `Retry-After`,
   5xx, delay, oversized body, cut after a write is received, refresh token already consumed, 9001,
   undecryptable node, read delay after write). Each rule cites its source and its level of
   certainty (`[V]` official code, `[R]` reported by third parties, `[O]` observed by our live
   tests, `[S]` assumed, and then stricter). The fake server's identifiers have the shape of real
   ones (88 characters ending in `==`, `realistic_id`), so that each test goes through the `%3D`
   encoding. Each live test compares the **shape** of the real responses (JSON field names and
   types, never the values) with that of the fake server (`tests/common/mod.rs`: `record_shape`,
   `compare_shapes`); each discrepancy becomes an `[O]` rule and an offline test. The test account
   factory generates keys and encrypted trees **directly with `proton-rpgp`**, independently of our
   `crypto` module (a cross implementation is worth a partial oracle); in the other direction,
   `fake_proton::inspect_node` decrypts again with `proton-rpgp` alone, from the share, what pdrive
   wrote (passphrase and its signature, name and its signature, hash key, `NameHash`, retained
   session keys). Writes of the fake server (`fake-proton/src/writes.rs`): unknown fields refused,
   armors verified, signature emails of the account, `Hash` unique per folder (drafts included,
   trashed nodes not), `OriginalHash` mandatory and verified (2000), active parent (2501), no move
   under itself, batches of ≤ 100 without duplicates, 1001 responses per link. Content (ticket 006,
   `fake-proton/src/download.rs`, `DriveBuilder::file_with_content`): each file has its session key
   (`SEIPDv1` or `SEIPDv2`), its `ContentKeyPacket` signed by the file key, its blocks (free size),
   listed thumbnails, manifest signed by the chosen signer (owner, another user served by
   `core/v4/keys/all`, foreign, nobody), xattr truthful, absent or false; paginated listing with
   storage tokens, storage that answers 404 to expired tokens; injections: modified or truncated
   blocks (the listed digest remains that of the upload, as on the real server), expiry at the n-th
   block read, change of the tree at the n-th read, faults per route (`fail_matching`). Upload
   (ticket 007, `fake-proton/src/upload.rs`, rules numbered like table 5.1 of note 08): draft (known
   fields only, armors, PKESK key packet, unique `Hash` drafts included, 2500 with
   `ConflictDraftRevisionID`/`ConflictDraftClientUID`), **random** verification code per draft,
   `drive/blocks` (address and volume of the share, `Verifier` **required**, indices ≥ 1, no
   thumbnails), storage (exact multipart framing, token = code XOR block otherwise 422/200501, empty
   block 400/2003, > 5,300,000 bytes refused, `SEIPDv2` block required for a PKESK v6 and v1 for v3,
   SHA-256 computed on receipt), validation (all announced blocks received, consecutive indices from
   1, `ManifestSignature` **verified** with the public keys of the address over the received
   SHA-256s, single validation), `delete_multiple` reserved for drafts (2511 otherwise).
   `inspect_file` re-reads an uploaded file with `proton-rpgp` alone (announced AEAD key, PKESK v6,
   signature of the content key, `SEIPDv2` blocks and their `EncSignature`, manifest, xattr,
   plaintext). Faults: `Fault::AnswerLate` (processes, then answers after the client's timeout:
   validation lost), `fault_matching` (any fault on a pattern), `UploadedContent::Discarded` (keeps
   the digests and sizes, not the bytes, neither in the tree nor in the journal: memory measurement;
   the encrypted size of a revision is the sum of its blocks, a block sent again counts only once).
   Revisions (ticket 008): draft / active / obsolete states (`FakeFile.draft`, `active_revision`,
   `obsolete_revisions`), `POST …/files/{l}/revisions` (`CurrentRevisionID` **required** and
   compared with the active revision, 409/2511 without `Details` if stale — observed in ticket 009
   —, **a single draft** per file, 409/2500 naming the open draft and its `ClientUID`, refusal on a
   draft link or one in the trash), validation that makes the old revision obsolete, `DELETE
   …/revisions/{r}` which deletes a draft or an obsolete revision (like the real server: it is up to
   the tests to check that pdrive never asks for it) and refuses the active one and the draft of a
   draft link (2511), `GET …/revisions/{r}` which also serves a draft (`State` 0) and an obsolete
   revision (2) — with, observed in ticket 009, the `ClientUID` and empty signers for a draft, the
   obsolete fields (`Thumbnail*`, `SignatureAddress`, `IsImported`, `Sdk`, `ThirdParty`) and, per
   block, `EncSignature`, `SignatureEmail` and `URL` filled in —, `GET …/files/{l}/revisions`
   (ticket 009: obsolete ones, active one, open draft with its `ClientUID`; `ClientUID` null once
   validated); format consistency (v1 blocks for a PKESK v3) holds for each revision;
   `DriveBuilder::draft` opens a real draft (without `ClientUID`); `change_drive_before` (the tree
   changes just before the first matching request: a revision validated elsewhere between the
   re-read and the write). The `MIMEType` sent is kept (`FakeFile.media_type`). The fake server's
   SRP uses the server side of `proton-srp` and the modulus actually signed by Proton taken from its
   tests, so that signature verification remains active.
5. **Official test vectors** (MIT, copied with their license into `crates/proton/tests/fixtures/`):
   `proton-crypto-rs/proton-rpgp/test-data`, `dotnet-crypto/tests/data` (v4/v6 key packets, AEAD
   messages, context signatures, SRP), `proton-srp/tests/pmhash.rs` (bcrypt of the key passphrase),
   account keys from `proton-crypto-account/tests`. Precise list: note 06 § 6.
6. **End-to-end of the binary**: `pdrive` run as a process, `HOME`/`XDG_*` in a temporary folder,
   fake server, session in a file; complete sync scenarios.
   Ticket 014 (`crates/pdrive/tests/sync_once.rs`): first upload, first download, merge of two
   non-empty trees, edits on each side, edit conflict, renames and moves on each side, deletions on
   each side (Proton trash, XDG trash with its `.trashinfo`), edit against deletion, emptied root,
   100 pending deletions then confirmed. Changes "from elsewhere" go through the binary's diagnostic
   commands; the remote tree is re-read **without pdrive**, by decrypting the fake server's state
   with `proton-rpgp` alone (`inspect_node`, `inspect_file`). No output contains a token.
7. **Remote events** (ticket 015): `crates/engine/tests/remote_decision.rs` (the decision table row
   by row, ingestion, merging of marks, ancestry, examination); `crates/proton/tests/events.rs`
   (fake server stream: shapes, pages, `Refresh`, 2061, 2501, bare 404, duplicates, disorder,
   decrypted re-read only under the given folders); `crates/pdrive/tests/remote_events.rs` (the
   scenarios T1–T24 of note 10 § 10.11 on `MemoryDrive`, the real database and `sync_once`);
   `crates/pdrive/tests/remote_events_model.rs` (model test: random remote histories — create, edit,
   rename, move inside, outside, inward, trash, restore, permanent deletion, changes without an
   event — under random faults — repeated, reversed, short pages, failing streams, cursor refused or
   forgotten, empty advance, re-reads failing or late by up to 3 s, crash at mirror transactions —;
   at rest: S7 (mirror = the server's tree restricted to the scope, and both sides equal), nothing
   in the local trash that was not removed remotely, S6 (replay from an old cursor has no effect),
   no mark on a tracked node, `Steady` mode). The gate runs 40 seeds of it;
   `PDRIVE_EVENTS_CASES`/`PDRIVE_EVENTS_SEED` set a campaign (8,000 seeds run in ticket 015, after
   nine orchestration defects were found and fixed). Fake server: event journal computed by state
   difference around each request or test change (`fake-proton/src/events.rs`).
   Revised in ticket 022: the difference is made against the state that the journal last described
   (`Journal::seen`), without copying anything, and only after a request that can change a link
   (reads, `drive/blocks` and storage do not go through it, except for a test change on the download
   of a block); before, each request copied the entire Drive and searched for deleted links in
   quadratic time, which made 50,000 links impractical.
8. **Large volumes** (ticket 022, `crates/pdrive/tests/scale.rs`, **ignored**, run in release:
   `cargo test --release -p pdrive --test scale -- --ignored --nocapture --test-threads=1`): 2,500
   files in 100 folders by default (first upload, run without changes, 100 edits, first download by
   another machine, in-process too for the heap), files of 64 MiB and 5 GiB in both directions (same
   peak required); less than 3 min in total. Measurements: kernel peak of the binary (`VmHWM`, last
   line of `--stats`), in-process heap (`peak_alloc`, an entire run per `pdrive::run`, then
   structure by structure), CPU of the fake server (`/proc/self/stat`). `PDRIVE_SCALE_TOP` sets the
   size. The fake server lends itself to it: `log_paths_only` (request journal without headers or
   bodies), `DriveBuilder::file_of_zeros` (gigabytes of zeros held in two shared blocks,
   `FakeBlock::data` being an `Arc`), `TCP_NODELAY` on its listening socket (without it, each
   response of more than 1 KiB waited 40 ms for the client's delayed acknowledgment: 229 s instead
   of 18 s for 1,250 files). The memory bounds of transfers remain checked in the gate on 64 MiB
   (`download_memory.rs`, `upload_memory.rs`).
9. **Live tests** (§ 14), outside the gate.

`./gate.sh`: `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`
(workspace lints: `pedantic`, ban on `unwrap`/`expect`/`panic`/indexing in production code),
`cargo build --workspace --all-targets --locked`, `cargo test --workspace --locked`.

---

## 16. Code conventions

The author's (skill `rust-developer`): every fallible function has **its own error type**, defined just
above it; no `unwrap`/`expect` in production (an exception must be justified in a comment under
`#[expect(..., reason = "…")]`); wrapper types for domain concepts (`LinkId`, `VolumeId`,
`RevisionId`, `EventId`, `NodeName`, `Sha1Digest`…); `enum` for closed sets; pure functions as far as
possible, I/O and logging at the boundaries; long, cohesive functions rather than a cascade of small
ones; comments that say why. Everything is in English: code, identifiers, documents, tickets and
commit messages; the CLI's output is Dropbox-style (a `dropbox` user will feel at home).

**Exceptions decided in ticket 025** to "one error per function" (the only ones; any other share is
a defect):

- **The ports** (`RemoteDrive`, `LocalFs`, `SessionStore`): one error per trait method, defined
  above the trait and returned by each of its adapters; this is what makes them ports. Their
  variants carry text for display where the adapter's type must not cross the port (`pdrive-proton`
  outside the engine, the `Box<dyn Error>` of the session store defined in `pdrive`).
- **The errors of a transport layer**, returned by its few entry points that perform the same
  operation: `api::SendError` (an HTTP request, API or block), `session::RequestError` (the same,
  authenticated by the session), the CLI's `RunError` (writing to the terminal, the only failure of
  a command once its own errors have been displayed).
- **The orchestrator's accumulator**: `Halt` (why a run stops) and `Effecting` (why an effect did
  not take place), common to the steps of a run because they all stop for the same reasons and
  because `attempt` handles them in a single place.
- **The fake server**: its route helpers return `Result<_, Reply>`, the HTTP response itself, not an
  error of the function.
- **A wrapped system call**: a function that makes only one system call (`statx_at`, `statx_of`,
  `open_folder`…) returns its `Errno`, the kernel's own error; and the methods of the standard
  library traits (`Read`, `Write`) keep the imposed signature. As soon as a function chains several
  calls, it has its own type, which says which one failed.

Not exceptions: a classification datum that several errors carry without any function returning it
(`secret_store::KeyringFailure`: locked, unreachable, denied), and a domain outcome returned as a
value (`daemon::ConnectionEnd`, `Waited`, `Next`). The text of an error is produced only at the
boundary: CLI printing (an expired session reported the same way everywhere by `proton_message`),
the daemon's journal and `Reply::Error`.

`./conformity.sh`, run by the gate, counts in production code the `Result<…, String>`, the
`.unwrap()`/`.expect(` not covered by an `#[expect(…, reason = …)]`, and the public functions that
take a `bool`: all at zero since ticket 025, the gate fails on the first.

---

## 17. Out of scope for the first version

On-demand files (FUSE), sharing, photos, devices ("Computers"), LAN sync, multiple synced folders,
multiple accounts, volumes shared with me, Proton Docs/Sheets (ignored and reported), FIDO2 security
keys, SSO login, browser login (maybe later), resuming a transfer in the middle of a file, bandwidth
limiting, SNI icon and Nautilus emblems (planned after the first version, on the `filestatus`
request), AUR package, Crypto v2 (to be ported when Proton publishes it in the SDK).

---

## 18. Risks and open questions

- **Acceptance of our `x-pm-appversion`** and CAPTCHA: accepted for reading and for refresh, without CAPTCHA, at the first live test (28 Nov), for metadata writes (ticket 005), and for block upload and download (ticket 009, ~50 MiB in each direction).
- **Upload tried live** (ticket 009): verification tokens accepted, `BareURL` on `*-storage.proton.me`, `delete_multiple` and `DELETE` of our drafts accepted, files re-read identical by pdrive. Left for Louis to confirm: **readability in the web application** of a v4 AEAD key + `SEIPDv2` content (note 03 § 14), preview based on the `MIMEType`, version history (`docs/first-run.md`, folder `a-verifier-par-louis/`).
- **Refresh of the imported session** under our identifier: accepted (§ 14, 28 Nov).
- **Real login** (`pdrive login`: SRP, TOTP, `drive` scope), the systemd unit and the bar plugin:
  in use on the author's account since 2 Dec 2026. Not seen on the real server yet: a human
  verification (9001) at sign-in and a two-password account; `docs/first-run.md` says what may
  differ from the fake server (§ 4.3).
- **Crypto v2** (2027): confined to `pdrive-proton/{crypto,drive}`; follow the SDK.
- **`proton-rpgp` unstable** (breaking API on every minor version): pinned version, bumped by ticket.
- **inotify limits** on very large trees: fall back to periodic scans, reported.
- **Undocumented server checks**: the fake server is stricter; every discrepancy discovered live
  becomes a fake-server rule and a test.
