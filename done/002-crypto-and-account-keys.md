# 002 — Crypto module and account key unlocking

Depends on: 001

## Objective

Unlock the user keys and then the address keys from the session's key passphrase, using Proton's
official crypto (`proton-rpgp`), and prove it with official test vectors. `pdrive whoami` also
displays the number of unlocked keys and the primary address used for signing.

## Context

- `ARCHITECTURE.md` § 2 (pinned git dependency), § 4.4.
- Note 04 § 5 (key passphrase: last 31 characters of bcrypt), § 6 (unlock chain:
  `core/v4/users`, `core/v4/addresses`, `Token` + `Signature`, legacy keys).
- Note 06 § 1.3, 1.5, 1.6, 3, 6 (`proton-rpgp` API, pitfalls, test vectors).
- `refs/proton-crypto-rs/proton-crypto-account/src/crypto/key_import.rs`,
  `src/keys/address_keys.rs` (model to port, MIT).

## Work

1. Add `proton-rpgp` and `proton-srp` as a pinned git dependency
   (`https://github.com/ProtonMail/proton-crypto-rs`, `rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`),
   with the justification comment. Never resolve the `proton-*` crates from crates.io.
2. `crypto` module (the only importer of `proton_rpgp`): types `LockedPrivateKey`,
   `UnlockedPrivateKey` (without a revealing `Debug`), `PublicKey`, `ArmoredMessage`, `Signature`,
   `VerificationResult` (explicit enum); operations: unlock a key with a passphrase, decrypt an
   armored message, verify a detached signature (at server time ±60 s).
3. `account` module: `GET core/v4/addresses`; unlocking of the user keys with the key passphrase
   (all user keys are tried; failures are listed, not fatal if a primary one remains), then of the
   address keys (token encrypted by a user key and signature verified; legacy key without a token:
   directly with the key passphrase). Primary address = first active address; primary key = first
   active key of the address.
4. Fake server: `core/v4/addresses` routes; the account factory generates a test account
   (user key, address, token, signature) **directly with `proton-rpgp`**, independently of
   our `crypto` module.
5. Copy the necessary vectors into `crates/proton/tests/fixtures/` (locked user key
   and address key with token from `proton-crypto-account/tests/keys.rs`, bcrypt vectors from
   `proton-srp/tests/pmhash.rs`), with a `README.md` that cites the source, commit and MIT license.

## Acceptance criteria

- The official vectors unlock; a wrong key passphrase gives a typed error
  "incorrect key passphrase", not a panic.
- bcrypt derivation of the key passphrase conforms to the `pmhash.rs` vectors (prepared for the
  SRP login of ticket 020).
- Against the fake server: `whoami` displays the number of unlocked keys.
- No secret in `Debug` output (test).
- Live test `live_keys.rs` (`#[ignore]`): unlocks Louis's keys and prints only
  counts ("user keys: N unlocked, address keys: M unlocked"). Run once, result recorded.
- `./gate.sh` green.

## Files concerned

`crates/proton/Cargo.toml`, `crates/proton/src/{crypto.rs,account.rs}`,
`crates/proton/tests/{fixtures/,live_keys.rs}`, `crates/fake-proton/src/`, `Cargo.lock`.

## Out of scope

Share and node keys (003), SRP (020).

## Inherited from ticket 001

- `core/v4/addresses` is already in the allowlist (`api::ALLOWED_ROUTES`); add a
  `Route::ADDRESSES` constant like `Route::USERS`.
- The key passphrase is already decoded (canonical standard base64) in
  `session::KeyPassphrase` (`expose()` is `pub(crate)`), wiped on release.
- `account::fetch_user_info` only reads `Name`/`Email`/`UsedSpace`/`MaxSpace`: add `Keys` to it.
- Server time is available through `ApiClient::server_time()` (max of the `Date` headers).
- The fake server serves a single account (`FakeUser`); extend it to keys and addresses.

## Implementation notes

### Done

- Dependencies `proton-rpgp` 0.10.0 and `proton-srp` 0.9.0 as pinned git (`rev = 3f28b875…`),
  justified in `crates/proton/Cargo.toml`. Concern resolved: although the repository's manifests
  cite `registry = "proton"`, these two crates have no internal Proton dependency and
  resolve and compile without declaring the registry (no `proton-*` crate from crates.io in
  `Cargo.lock`).
- `pdrive-proton::crypto` (the only importer of `proton_rpgp`/`proton_srp` in the shipped code):
  `LockedPrivateKey`, `UnlockedPrivateKey`, `PublicKey`, `ArmoredMessage`, `DetachedSignature`,
  `Plaintext` (zeroize), `VerificationResult { Valid, Invalid, NotSigned, NoKey }`,
  `UnlockKeyError { Malformed, WrongPassphrase, NotLocked, Inconsistent, Other }`; operations
  `LockedPrivateKey::unlock` (rPGP public/secret check, `KeyLock::Expected`),
  `decrypt_message`, `verify_detached` (server time + 60 s); `KeySalt`, `KeyPassword`,
  `derive_key_passphrase` (bcrypt, last 31 characters) for ticket 020. All `Debug` impls
  are redacted.
- `pdrive-proton::account`: `fetch_user_info` reads `Keys` (`LockedUserKey`: id, role, state);
  `unlock_account_keys(client, &keys)` does `GET core/v4/addresses` (constant
  `Route::ADDRESSES`) then the pure chain `unlock_key_chain` described in ARCHITECTURE § 4.4 bis;
  returns `AccountKeys` (user keys, addresses with keys and signing key, typed failures
  `KeyUnlockFailure`). `AuthenticatedClient::key_passphrase()` (`pub(crate)`) gives the passphrase
  of the live session.
- `pdrive whoami` adds `Keys unlocked: 1 user key, 1 address key` and `Signing address: <address>`
  (or the reason for its absence); non-fatal failures as a warning on stderr (key identifier
  and reason); wrong key passphrase → dedicated message, exit code 1.
- `fake-proton`: `core/v4/users` serves the keys, new route `core/v4/addresses`; `keys`
  module: `FakeUser::generated`, `user_key`, `address_key` (random token of 64 hexadecimal characters
  encrypted to one key, signed by another of your choice), `legacy_address_key`, all directly on
  `proton_rpgp`.
- Official vectors copied into `crates/proton/tests/fixtures/` (JSON + `README.md` with source,
  lines, commit; MIT license copied over).
- Tests: unit tests on the vectors (bcrypt × 3, salted key with right/wrong passphrase, token +
  signature + address key, legacy key, signature results including server time earlier than
  the signature, malformed inputs, `Debug`); integration against the fake server
  (`tests/account.rs`: new account, wrong passphrase, token signed by a foreign key → `NoKey`,
  signature of another token → `Invalid`, token for another key, legacy keys and sorting by
  `Order` with a disabled address, `Debug`); binary (full `whoami`, wrong passphrase with no
  secret displayed).

### Choices

- Operations on raw bytes (`unlock(&[u8])`, `Plaintext::expose`) remain `pub(crate)`:
  the vector tests are therefore unit tests that include the fixtures through
  `include_str!`, rather than a public API that would expose secrets.
- Wrong passphrase = rPGP's `KeyOperationError::Unlock` (failure to remove the S2K protection);
  rPGP does not distinguish more finely.
- User primary = first active key marked `Primary` (otherwise first active); inactive
  keys are never tried (note 04 § 6.1), whereas `proton-crypto-account` tries them: the API
  documentation is authoritative.
- No known server time → `NoServerTime` error rather than the local clock.
- `CLAUDE.md` specifies that `fake-proton` also imports `proton_rpgp` (what the ticket asked for).

### Known limitations

- `Flags` of address keys not read (compromised or obsolete key); noted for ticket 003.
- v6 keys not distinguished (`proton-crypto-account` discards them as a primary key, "mail
  only"); no real account affected to date.
- The `Other`/`DecryptMessageError` messages copy rPGP's text (public key identifiers,
  never plaintext).

### Live test (28 Nov, a single run)

`cargo --config 'env.PDRIVE_LIVE_SESSION="…/live-session.json"' test -p pdrive-proton --test
live_keys -- --ignored --test-threads=1 --nocapture`, 3.2 s:
`user keys: 1 unlocked (2 listed, 0 failed), address keys: 5 unlocked over 5 addresses (0 failed),
signing key: yes, refreshes: 0`. The second listed user key is inactive, so deliberately not
tried. Only routes called: `GET core/v4/users`,
`GET core/v4/addresses`. No 9001, no 429, no refresh.
