# 020 — Real login (SRP, TOTP, two passwords) and Secret Service

Depends on: 018

## Objective

`pdrive login` signs Louis in the way the official clients do (SRP + TOTP + second password where
applicable), without ever storing a password; the session and the key passphrase go into the
Secret Service; `pdrive logout` revokes the session. The daemon reads the session from the
keyring.

## Context

- `ARCHITECTURE.md` § 4.2, 4.3, 13.
- Note 04: § 3 (implementable SRP sequence), § 4 (2FA), § 5 (two-password mode, salts, locked
  route), § 6, § 7, § 10 (human verification 9001: URL, replay with two headers), § 12 (SRP
  vectors), "Recommendation for a third-party client".
- Note 06 § 1.5 (`proton-srp`: client, modulus verification, server side `ServerInteraction`,
  example `srp_round_trip.rs`), § 6 (really signed modulus).
- Note 08 § 1 (Go fake server: do not reuse it as is).

## Work

1. `pdrive-proton::account::login`: typed state machine
   `Start → (HumanVerification) → (SecondFactor) → (MailboxPassword) → Unlocked`, hash versions
   3 and 4, modulus and `ServerProof` always verified, TOTP, salts during the login window,
   derivation and unlocking (ticket 002), check of the `drive` scope. FIDO2 only: clear error.
   No automatic replay.
2. Fake server: `auth/v4/info`, `auth/v4`, `auth/v4/2fa`, `core/v4/keys/salts` (refused outside
   the window), `DELETE auth/v4`, with `proton-srp` on the server side and the signed modulus from
   its tests; one-password and two-password accounts, with and without TOTP; injection of 9001 and
   8002.
3. `SecretServiceStore` adapter (Secret Service over D-Bus, synchronous); tests against a
   **private** gnome-keyring started in a temporary `dbus-run-session` if possible (otherwise a
   documented `#[ignore]` test) — never against Louis's real keyring.
4. CLI `pdrive login` ("third-party application" warning, username, password without echo, TOTP
   code, second password; 9001: prints the URL, waits for Enter, replays once), `pdrive logout`.
   The daemon refuses `login` if it holds a session (or reloads afterwards).

## Acceptance criteria

- Against the fake server: successful login in all four combinations (1/2 passwords × with/without
  TOTP); wrong password, wrong code, wrong second password → typed errors, no replay; modulus with
  an invalid signature → refusal; wrong `ServerProof` → refusal; 9001 → URL printed, then replay
  with headers.
- No password or token in any output, log or file (test).
- **No live SRP login test tonight** (forbidden by the brief): the procedure is written for Louis
  in ticket 024. `./gate.sh` green.

## Files involved

`crates/proton/src/{account.rs,srp.rs,session.rs}`, `crates/fake-proton/src/auth.rs`,
`crates/pdrive/src/{secret_store.rs,cli.rs}`.

## Inherited from ticket 002

- Derivation ready and verified against the vectors in `proton-srp/tests/pmhash.rs`:
  `crypto::derive_key_passphrase(&KeyPassword, &KeySalt) -> KeyPassphrase` (last 31 characters of
  bcrypt `$2y$10$`), `KeySalt::from_base64` (16 bytes required). SRP must live in `crypto` (the
  only importer of `proton_srp`), not in a separate `srp.rs`.
- Key passphrase validation: `account::unlock_account_keys` returns
  `UnlockKeyChainError::WrongKeyPassphrase` if the primary user key rejects the passphrase: this
  is the "wrong second password, ask again" signal (note 04 § 5.1).
- Salt per key: associate the salt with the `ID` of the primary user key
  (`LockedUserKey::id()`), never "the first in the list".

## Inherited from ticket 005

- The diagnostic write commands (`pdrive mkdir`, `mv`, `rm`) are confined to the
  `proton-drive-linux-tests/` test folder because the only possible login today is the imported
  session, reserved for live tests (`pdrive/src/lib.rs`, `sandboxed`). With the real login
  (keyring), decide: `Sandbox::Unrestricted` for a keyring session, `TestFolder` for an imported
  session — and test it.

## Inherited from ticket 008

- The session now carries the `ClientUID` of this machine (`Session::new(…, client_uid)`,
  `session.rs`): the `SecretServiceStore` must store it with the rest (in the secret's JSON), and
  **`pdrive login` must reuse the one from the previous session of the same account** if there is
  one (existing keyring item), instead of generating a new one: otherwise the drafts left before
  the reconnection are no longer recognized as ours and block their name (narrrl bug B287). A new
  one (`ClientUid::generate`) only for a very first login.
- The imported session file gains `pdrive_client_uid` the first time it is opened; a possible
  `pdrive login --import-session` takes it over as is.

## Implementation notes

### Done

- **SRP in `crypto`** (the only importer of `proton_srp`): `LoginPassword`, `SrpVersion::{V3,
  V4}`, `SrpChallenge`, `srp_proofs` (`SRPAuth::with_pgp`: signature of the modulus by the Proton
  key included in `proton-srp`, size, primality, server ephemeral; no option to disable them),
  `SrpProofs::server_proof_matches` (decoded, compared in constant time). Unit tests against the
  server side of `proton-srp` (round trip, wrong password, altered modulus, wrong or malformed
  server proof).
- **State machine** `pdrive_proton::account::login` (`crates/proton/src/account/login.rs`):
  `start → Started::{HumanVerification, Authenticated(Next)}`, `Next::{SecondFactor,
  SecondPassword, SignedIn}`, `VerificationNeeded::retry` (the only replay; a second 9001 →
  `ChallengedAgain`), `SignedIn::into_session(client_uid)`, `logout` (`Revoked`/`AlreadyGone`).
  Dedicated errors per step (`StartLoginError`, `RetryLoginError`, `SecondFactorError`,
  `SecondPasswordError`, `OpenAccountError`, `LogoutError`). Any failure after `auth/v4` revokes
  the half-session; wrong `ServerProof` → nothing more is sent with those tokens. Salts, user and
  addresses are read as soon as the full scope is available, before the second password; salt by
  the `ID` of the primary key (`primary_user_key`, shared with unlocking); `drive` scope required.
- **HTTP**: `Auth::Anonymous(Option<&HumanVerificationProof>)`; `ApiFailure::human_verification`
  (token, methods, `WebUrl` kept only if it is a printable `https://…proton.me/…`, otherwise a
  `verify.proton.me` page is built); the headers go on the refused request only. Route constants
  `AUTH_INFO`, `AUTH`, `AUTH_2FA`, `LOGOUT`, `KEY_SALTS` (already in the allowlist). `account.rs`:
  reading of the `users`/`addresses` bodies is separated from the requests (`read_user_info`,
  `read_addresses`), so that login does not need an `AuthenticatedClient`.
- **Fake server** (`crates/fake-proton/src/auth.rs`, + `proton-srp` as a dependency): `info`,
  `auth`, `2fa`, `keys/salts` (403 outside the window), `DELETE auth/v4`; `FakeLogin` (one/two
  passwords, TOTP, security key only, versions 2/3/4, `key_passphrase()` to lock the account's
  keys); injections: altered modulus, wrong `ServerProof`, 8002, 9001 (resolved or not, with or
  without `WebUrl`, on `info` or `auth`); session waiting for the second factor is restricted (403
  with `MissingScopes` elsewhere).
- **`SecretServiceStore`** (`crates/pdrive/src/secret_store.rs`, synchronous `dbus-secret-service`
  4.2, DH transport): one item `{application: pdrive, account}`, session JSON with the
  `ClientUID`; updated in place on each refresh; lock `$XDG_STATE_HOME/pdrive/session.lock`;
  `Prompting::Allowed` (CLI) / `Never` (daemon); `SecretServiceAccess` guard (never the keyring in
  in-process tests, nor against a fake server without `PDRIVE_TEST_KEYRING_BUS` =
  `DBUS_SESSION_BUS_ADDRESS`).
- **CLI** (`crates/pdrive/src/login.rs`): `pdrive login [--username]` (warning, questions without
  echo via `rustix::termios`, 9001: URL, Enter, one replay), `pdrive logout`. Same account:
  `ClientUID` reused (B287) and the replaced session revoked; other account: refusal. All commands
  without `--session-file` use the keyring session.
- **Sandbox by origin** (inherited from ticket 005): `Reach::{Everywhere, TestFolder}` in
  `lib.rs`; imported session → `TestFolder` (unchanged, same messages), keyring session →
  `Sandbox::Unrestricted` (`mkdir /Projects`, `init --remote /` tested).
- **Daemon**: `pdrive daemon` without `--session-file` reads the keyring without ever opening a
  dialog box; when logged out, it waits for the item to change without holding the lock (so
  `pdrive login` goes through, then the daemon resumes by itself); when logged in, it holds the
  lock (`login` refused). Keyring locked or unreachable → `Needs attention`, retry one minute
  later.
- **Defect found and fixed along the way**: a refresh whose save failed (keyring locked in the
  meantime) made the daemon drop the client, and with it the only copy of the session (the
  previous token is consumed). `AuthenticatedClient::has_unsaved_session` / `save_pending`; the
  daemon keeps the client and retries the save every minute (`keep_until_saved`). Regression also
  avoided: a missing session file remains "logged out, wait for it to change" (existing daemon
  test).

### Tests

- `crates/proton/tests/login.rs` (11): the four combinations of 1/2 passwords × with/without
  TOTP, session usable afterwards, salts read once, password never in a request body;
  version 3 accepted, 2 refused before any proof; wrong password (natural and injected 8002)
  → `WrongPassword`, a single `auth/v4` request, no session opened; wrong code and wrong
  second password → typed errors, half-session revoked; tampered modulus → refused before
  `auth/v4`; false `ServerProof` → refused, last request = `auth/v4`; security key alone;
  9001 on `auth` and on `info` → page, single replay with both headers on the refused request
  only; unresolved 9001 → `ChallengedAgain` after exactly two `auth/v4` requests; `logout`.
- `crates/pdrive/tests/login.rs` (7), **binary against a private keyring** (`dbus-daemon` with a
  configuration that has no activatable service + `gnome-keyring-daemon --unlock` in a temporary
  folder): TOTP login, `whoami`, two successive refreshes (the second only works with the tokens
  saved by the first, and the keyring holds the latest), `mkdir` at the root, reconnection (same
  `ClientUID`, old session closed, a single item), `logout`, "Not signed in"; two passwords; three
  wrong answers (one `auth/v4` per attempt, nothing kept); 9001 through the CLI; login refused
  while another `pdrive login` holds the lock; keyring refused against a fake server without a
  private bus (no request); daemon with the keyring session (syncs all of "My files", refuses a
  login while it is running, then, once signed out, waits and picks up the session of a new
  `login`, uploads a file). Outputs, daemon log, files of the test home folder **and of the private
  keyring**: no password and no token.
- `crates/proton/tests/session.rs`: `has_unsaved_session` / `save_pending`. Existing tests updated
  (without weakening them): "whoami without a session" now checks that the keyring is used and
  refused in a test (unit) or unreachable (binary).

### Choices

- `dbus-secret-service` directly rather than `keyring-core` + store (a single store, a single
  platform); `rpassword` rejected (`rustix::termios` is already there). `ARCHITECTURE.md` § 2
  updated.
- No prior unauthenticated session (`POST auth/v4/sessions`): go-proton-api and the SDK modules
  do without it; route outside the allowlist, to be added if the real server requires it (noted
  for ticket 024).
- Wrong code or wrong second password: the login ends (session revoked), no new question in the
  same process — the user runs `pdrive login` again.
- Login in `account/login.rs` (and not `srp.rs`/`account.rs` from the ticket): the SRP lives in
  `crypto` as ticket 002 required; the state machine is a module of `account`.

### Known limitations

- **No live test** (forbidden tonight): the procedure for the first real login is written in
  `todo/024-…` ("Inherited from ticket 020"), with what may differ from the fake server (scope
  `drive`, exact status of 8002, name of the scope before 2FA, unauthenticated session).
- A Ctrl-C during a no-echo question leaves the terminal without echo (`reset` restores it); most
  shells restore it by themselves.
- FIDO2, SSO, accounts without a salt or with a temporary password: explicit refusal. Login
  through the browser (fork) not done (note 04 § 8).
- **Write outside the repository by mistake**: a first run of the gate created
  `~/.local/state/pdrive/session.lock` (empty file) because a binary test was running with the
  real `HOME`. Fixed (the binary tests now have a `HOME` that cannot be created and a
  nonexistent bus by default); I was refused permission to delete it outside the repository: the
  file remains, harmless, and it is the very path of the lock in production. The real keyring was
  never reached (nonexistent bus in this test).

Status recorded in ARCHITECTURE.md § 18 before it was folded into the developer guide: the real
login (`pdrive login`: SRP, TOTP, `drive` scope), the systemd unit and the bar plugin have been in
daily use on the author's account since 2 Dec 2026. Not seen on the real server yet: a human
verification (9001) at sign-in, and a two-password account.
