# 06 — Rust crypto libraries for Proton Drive

- **Subject**: choice of the cryptographic library (OpenPGP, SRP, key passphrase derivation) for a Proton Drive sync client in Rust, with exact end-to-end encryption compatibility.
- **Date**: 2026-11-27 (network checks done during the night of 27 to 28 Nov).
- **Commits studied**: `refs/proton-crypto-rs` 3f28b875 (2026-11-11), `refs/proton-clients` 2ecb794d (2026-06-24), `refs/gopenpgp` dcc4859a (2026-09-30).
- **Other sources read**: `refs/sdk` 39933bb1 (2026-11-19), `refs/dotnet-crypto` fc2c1088 (2026-10-22), `refs/proton-sdk-rs` 0e8db2d8 (third-party, cloned for this note, last commit of 2026-11-25), `refs/Proton-API-Bridge`, crates.io API, Proton's cargo registry index (`rust-registry.proton.me`), Go module proxy.
- **Method**: code reading only. **Nothing was compiled or run.** Paths are relative to the repository root; `$REG` denotes the cargo cache `~/.cargo/registry/src/rust-registry.proton.me-3e4be3e181bee2df` (sources unpacked by `cargo info`, read without building them).
- **Convention**: **[V]** = verified in the code or in a registry response read for this note; **[S]** = assumed, inferred or not verified.

## 0. Conclusions in brief

1. The official crates exist, are MIT-licensed, and cover all the OpenPGP and SRP that Drive needs. The pure Rust path (`proton-rpgp` + `proton-srp`) is the one used by the crypto layer of the official C# Drive SDK (`refs/dotnet-crypto/README.md:5`, `refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml:15-16`). [V]
2. **The `proton-crypto*` crates on crates.io are not published by Proton**: single owner `tirbofish`, modified manifests, version numbers that do not match the official versions (§2.1). Do not use them. [V]
3. The official channel is **Proton's cargo registry, publicly accessible without authentication** (`sparse+https://rust-registry.proton.me/index/`). It is ahead of the GitHub mirror: `proton-rpgp` 0.11.1 of 2026-11-25 versus 0.10.0 in the mirror (§2.2). [V]
4. The Rust backend was not the production default in the snapshots visible: Mail mobile forces Go ("the rust crypto is not approved for production yet", June 2026), the C# Drive SDK has Go by default and Rust as an option, with Go "until it is removed" (§1.8). [V]
5. For Drive, the Go backend of `proton-crypto` exposes no AEAD API (SEIPDv2), whereas both official SDKs now create new files with AEAD (§1.8, §3). The Rust backend is therefore the only one usable to reproduce the current format. [V]
6. There is no reusable official Rust library for authentication and API access: `muon` can be downloaded but has no license, and the rest of `refs/proton-clients` is under (A)GPL and not published (§4). [V]
7. Recommendation: `proton-rpgp` + `proton-srp` from the Proton registry, pinned versions and vendored sources, behind an in-house crypto module modeled on `driveCrypto.ts` (§7).

## 1. proton-crypto-rs, crate by crate

### 1.1 Overview

The repository presents itself as "Utility crates for cryptographic operations at Proton. Not intended or vetted for general usage outside Proton." (`refs/proton-crypto-rs/README.md:3-4`), accepts no external contributions, and describes itself as a mirror "for transparency and reference" (`README.md:30`). MIT license (`README.md:34`, `LICENSE:1-3`), edition 2021 (`Cargo.toml:14`). No `rust-version` is declared. [V]

| Crate | GitHub mirror (3f28b875) | Proton registry (official) | crates.io (unofficial) | Role |
|---|---|---|---|---|
| `proton-crypto` | 0.15.0 (2026-11-04) | 0.4.14 … 0.15.2 (2026-11-25) | 0.12.0, 0.12.1, 0.14.1 | Generic OpenPGP + SRP API, two backends |
| `proton-rpgp` | 0.10.0 (2026-11-04) | 0.1.0 … 0.11.1 (2026-11-25) | 0.3.1, 0.9.0 | Pure Rust OpenPGP with the Proton profile, on top of `pgp` (rPGP) |
| `gopenpgp-sys` | 0.3.10 (2026-11-04) | 0.2.16 … 0.3.10 | 0.3.4 … 0.3.9 | cgo binding to GopenPGP v3 |
| `proton-srp` | 0.9.0 (2026-11-04) | 0.6.1 … 0.9.0 | 0.8.2, 0.8.4 | Proton SRP, bcrypt hashing of passwords |
| `proton-crypto-account` | 0.20.2 (2026-11-04) | 0.9.1 … 0.20.3 (2026-11-19) | 0.18.1, 0.20.1 | account key models and unlocking |
| `proton-crypto-subtle` | 0.2.1 | present | 0.2.1 | AES-256-GCM, HKDF-SHA256, AES-256-KW |
| `proton-device-verification` | 0.1.1 | present | 0.1.1 | device verification proof of work |

Sources: `refs/proton-crypto-rs/Cargo.toml:66-101`, the CHANGELOG of each crate, Proton registry index and crates.io API queried on 2026-11-27/28. [V]

The repository has 453 `#[test]` functions, including 278 in `proton-rpgp`, 58 in `proton-crypto`, 39 in `gopenpgp-sys`, 34 in `proton-crypto-account`, 18 in `proton-srp` (count of `#[test]`). [V]

### 1.2 `proton-crypto` (0.15.0)

**Dependencies and features.** `proton-srp`, `thiserror`, `serde`, `hex`, `parking_lot`, `subtle`, `rand` 0.8, `web-time`; optional: `gopenpgp-sys`, `proton-rpgp`, `facet`, `jiff` (`proton-crypto/Cargo.toml:9-23`). Features: `default = ["gopgp"]`, `rustpgp`, `gopgp`, `multi_be` (both backends in the same binary), `facet`, `jiff` (`Cargo.toml:31-38`). A `cfg(forcego)` passed through `RUSTFLAGS` forces Go even if `rustpgp` is enabled (`Cargo.toml:25-26`, `src/lib.rs:158-189`). [V]

**Backend choice.** Default: Go (`Cargo.toml:32`, `README.md:22`). If `rustpgp` is enabled, `new_pgp_provider()` returns the Rust backend; enabling both without `multi_be` is a compile error (`src/lib.rs:218-230`). SRP is always the Rust implementation, whatever the backend (`src/lib.rs:268-271`). [V]

**API (traits, `src/crypto/`).**

- Provider: `PGPProviderSync` (`mod.rs:116-295`) and `PGPProviderAsync` (`mod.rs:302-467`). The futures of the async variant are not `Send`: "mainly targeted for web" (`mod.rs:297-301`). In a tokio daemon, use the synchronous API inside `spawn_blocking`.
- Key generation: `new_key_generator().with_user_id(name, email).with_generation_time(t).with_algorithm(KeyGeneratorAlgorithm::{ECC, RSA}).generate()` (`keys.rs:72-111`). On the Rust side, `ECC` = v4 `Ed25519Legacy` key + `ECDH(Curve25519Legacy)` subkey, `RSA` = RSA 4096 v4 (`proton-rpgp/src/profile/keygen.rs:59-78`, `:117-128`); on the Go side, `ECCurve25519` and `RSA4096` (`proton-crypto/src/go/pgp/keys.rs:188-195`). The v6 PQC type of `proton-rpgp` is not exposed by the generic enumeration.
- Encryption: `Encryptor` builder (`encrypt.rs:55-177`) with `with_encryption_key(s)`, `with_signing_key(s)`, `with_session_key(_ref)`, `with_passphrase`, `with_compression`, `with_signing_context`, `at_signing_time`, `with_utf8`; then `encrypt`, `encrypt_raw(data, DataEncoding)`, `encrypt_session_key(&sk)`, `generate_session_key()` and `encrypt_to_writer(source, encoding, SigningMode, WritingMode, dest)` (`encrypt.rs:186-291`).
- Session keys and split packets: `session_key_generate/import/export` (`mod.rs:168-184`), `decrypt_session_key(key_packets)` (`decrypt.rs:166`), `pgp_message_import` then `as_key_packets()` / `as_data_packet()` (`mod.rs:272-276`, `encrypt.rs:13-25`), `WritingMode::SplitKeyPackets` (`mod.rs:668-675`).
- Signatures: `sign_inline`, `sign_detached`, `sign_cleartext`, `sign_stream` (`sign.rs:66-101`); detached signature produced during encryption, in plaintext or encrypted, by `SigningMode::Detached(DetachedSignatureVariant::{Plaintext, Encrypted})` (`mod.rs:641-665`); verification at read time by `with_detached_signature(_ref)(sig, variant, armored)` (`decrypt.rs:123-143`).
- Verification: `verify_detached`, `verify_inline`, `verify_cleartext`, `verify_detached_stream` (`verify.rs:131-181`). The result distinguishes `NotSigned`, `NoVerifier`, `Failed`, `BadContext`, `RuntimeError` (`mod.rs:530-550`). A signature failure on decryption does not return an error: you must read `verification_result()` (`decrypt.rs:150-152`).
- Time: global clock `crypto_clock()` whose provider is replaced with `set_provider` (`lib.rs:83-118`), with the instruction to use server time (`lib.rs:90-91`); or per-operation time with `at_signing_time`, `at_verification_time`, `with_generation_time`. The provider applies a 60 s tolerance: verification at `t + 60`, keys dated at `t − 60` (`mod.rs:38-46`, `verify.rs:224-230`, `keys.rs:133-139`, `rust/pgp.rs:236-257`). Since 0.14.0, `UnixTimestamp::zero()` no longer disables time checks (`CHANGELOG.md:38`).
- Signing context: `new_signing_context(value, is_critical)` and `new_verification_context(value, is_required, required_after)` (`mod.rs:87-102`), carried by the `context@proton.ch` notation (`proton-rpgp/src/signature/context.rs:7`).
- Armor: `ArmorerSync` (`armor.rs:2-17`).
- Locking: `private_key_import(key, passphrase, encoding)`, `private_key_export(key, passphrase, encoding)`, `_unlocked` variants (`mod.rs:209-256`).
- SRP: `SRPProvider::generate_client_proof`, `mailbox_password`, `generate_client_verifier` (`src/srp.rs:61-130`). [V]

**Streaming.** `encrypt_to_writer` and `decrypt_stream` are truly streaming in both backends (`rust/pgp/encrypt.rs:473-496`, `rust/pgp/decrypt.rs:177-186`, `go/pgp/encrypt.rs:253-304`). The older `encrypt_stream*` are deprecated because the Rust backend holds everything in memory there (`crypto/encrypt.rs:220`, `rust/pgp/encrypt.rs:73`), as is `sign_stream` (`rust/pgp/sign.rs:40`, `:158`). For 4 MiB blocks, in-memory encryption is fine: the profile's read limit is 50 MiB (`proton-rpgp/src/profile/settings.rs:47`, `:206`). [V]

**Tests.** `proton-crypto/tests/crypto.rs` contains 34 backend-independent tests, including `test_api_encrypt_to_writer_split_decrypt_with_detached_signature` (`:758`), `test_api_encrypt_decrypt_session_key` (`:449`), `test_api_passphrase_encrypt_decrypt_session_key` (`:658`); `tests/crypto_clock.rs` tests the clock tolerance. [V]

### 1.3 `proton-rpgp` (0.10.0 in the mirror, 0.11.1 in the registry)

- **Base**: `pgp = "0.21.0"` without default features, with `pqc`, `malformed-artifact-compat`,
  `draft-wussler-openpgp-forwarding`, `large-rsa` (`proton-rpgp/Cargo.toml:10`); 0.11.x moves to
  `pgp` 0.21.1 (`$REG/proton-rpgp-0.11.1/Cargo.toml.orig:10`). Pinned pre-release dependency:
  `kem = "=0.3.0-pre.0"` (`Cargo.toml:18`). The crate re-exports `pgp` (`src/lib.rs:15`). [V]
- **Default Proton profile** (`src/profile/settings.rs:165-209`): SHA-512 hashing, AES-256, **no
  AEAD** (`preferred_aead_ciphersuite: None`, so SEIPDv1 is forced), no compression, iterated-salted
  S2K for keys (AES-256, SHA-256, count byte 96, i.e. 65,536 iterations), AEAD chunk size 256 KiB,
  minimum RSA 1023 bits, at most 16 signatures per message. Rejected: MD5 and RIPEMD-160 everywhere,
  SHA-1 for message signatures, Elgamal, DSA, secp256k1. Deliberate tolerances: reformatted keys,
  encryption to expired keys, decryption with signing keys. These values match the `ProtonV1`
  profile of the `-proton` branch of GopenPGP (SHA-512, AES-256, S2K 65,536, 50 MiB), read from
  `raw.githubusercontent.com/ProtonMail/gopenpgp/v3.5.2-proton/profile/preset.go`. [V]
- **AEAD**: `HAZARD_AEAD_PROFILE` (`src/profile.rs:31-39`), `Encryptor::with_aead_allowed` and
  `with_aead_chunk_size` (`src/encrypt.rs:192-213`), `SessionKey::generate_for_seipdv2` and
  `new_for_seipdv2` (`src/key.rs:645-685`). AEAD is negotiated only if the caller asks for it and
  all recipients advertise SEIPDv2 (`src/key/preferences.rs:57-58`, `:80-82`). A v6 session key
  always encrypts with SEIPDv2, with AES-256-GCM as fallback (`src/key.rs:706-734`,
  `src/profile.rs:134-141`). Keys generated with the AEAD profile advertise SEIPDv2 and the
  AES-256-GCM, AES-256-OCB, AES-128-GCM, AES-128-OCB suites (`src/profile.rs:176-185`,
  `src/profile/keygen.rs:29-34`). [V]
- **Keys**: `LockedPrivateKey::import`, `unlock(password, KeyLock)` with a check that the public
  parameters match the decrypted secret (`src/key.rs:283-316`), `PrivateKey::import`,
  `import_unlocked`, `export(profile, password, encoding)`, `lock` (`src/key.rs:416-549`). [V]
- **Encrypted detached signature**: `using_detached_signature(true)` (`src/encrypt.rs:162-169`).
  Since 0.10.0 it shares the message's session key, "as in gopenpgp" (`CHANGELOG.md:16`,
  `src/encrypt.rs:743-754`); in non-split mode it is a standalone message with its key packets. The
  test `encrypt_detached_signature_shares_session_key` explicitly targets Drive: "Session key only
  (e.g., Drive)." (`tests/encrypt.rs:2011`, `:2031-2115`). [V]
- **Maturity**: first version 0.1.0 on 2026-02-10 (`CHANGELOG.md:118-122`), eleven minor releases in
  nine and a half months, several marked BREAKING (`CHANGELOG.md:39`, `:80`, `:84`). The November
  2026 releases still fix discrepancies with GopenPGP: 0.10.0 (five fixes, `CHANGELOG.md:12-18`),
  0.11.0 and 0.11.1 (subpacket order, user-id validation, non-canonical backsig;
  `$REG/proton-rpgp-0.11.1/CHANGELOG.md:10-31`). [V]
- **Declared limits**: security advisories tracked in the README, including RUSTSEC-2023-0071
  (timing side channel in the `rsa` crate), awaiting a fix (`README.md:23-29`). The `asm` feature
  was removed because of instability on Apple silicon (`CHANGELOG.md:84`). [V]
- **Tests and data**: 220 integration tests and 58 unit tests; 51 keys, 21 messages and 13
  signatures in `proton-rpgp/test-data/`. [V]

### 1.4 `gopenpgp-sys` (0.3.10)

Binding to `github.com/ProtonMail/gopenpgp/v3 v3.5.2-proton` and `go-crypto v1.5.2-proton`
(`gopenpgp-sys/go/go.mod:3-8`), with the `profile.ProtonV1()` profile (`go/gopenpgp.go:24`). This
profile does not exist in the public `main` branch (`refs/gopenpgp/profile/preset.go:13-118`); the
`-proton` tags are nevertheless resolved by the public Go module proxy (response 200, tag
`v3.5.2-proton` of 2026-10-01). The build script runs `go build` with cgo in
`-buildmode=c-archive`, then `bindgen` (`build.rs:137-142`, `:170-200`, `:483`). It therefore needs
Go ≥ 1.23, a C compiler and libclang, and network access for the Go modules. [V]

On this machine: `/usr/bin/gcc` and `/usr/lib/libclang.so.23.1.3` exist; no `go` binary in
`/usr/bin`, `/usr/local` or `/usr/lib/go` (pattern search; `$HOME` not fully explored). cargo
1.98.1 is installed. [V]

### 1.5 `proton-srp` (0.9.0)

- **Dependencies**: `bcrypt` 0.19.3, `crypto-bigint` 0.7.10 (constant-time integers),
  `crypto-primes`, `md-5`, `rand` 0.10, `sha2` 0.11, optional `pgp` 0.21
  (`proton-srp/Cargo.toml:9-21`). Features: `default = ["pgpinternal"]`, `custom_csprng`
  (`Cargo.toml:27-30`). The crate pulls in `rand` 0.10 and `sha2` 0.11 whereas `proton-rpgp` uses
  `rand` 0.8 and `sha2` 0.10: two versions coexist. [V]
- **Client**: `SRPAuth::new(verifier, username, password, SrpHashVersion, salt, modulus,
  server_ephemeral)` or `SRPAuth::with_pgp(...)`, then `generate_proofs()`, which returns
  `SRPProof { client_ephemeral, client_proof, expected_server_proof }`; `SRPProofB64` for the API;
  `compare_server_proof` in constant time (`src/srp/client.rs:11-67`, `:137-202`). Hash versions 0
  to 4 (`src/lib.rs:22-31`).
- **Modulus signature**: verified against the embedded server key `resources/server_public_key.asc`
  (`src/srp/client.rs:313-316`), by rPGP with `pgpinternal` (`src/pgp_modulus.rs:61-78`) or by a
  supplied `ModulusSignatureVerifier` (`src/pgp_modulus.rs:32-48`). Modulus checks: N ≡ 3 mod 8,
  safe prime (added in 0.9.0, `CHANGELOG.md:16`), 2^(N−1) ≡ 1 (`src/srp/core.rs:112-116`,
  `:226-251`).
- **Verifier**: `SRPAuth::generate_verifier(verifier, password, salt_opt, modulus)` and
  `generate_verifier_with_pgp` (`src/srp/client.rs:233-301`).
- **Server side** (since 0.7.0): `ServerInteraction::new(&RawSRPModulus, &ServerClientVerifier)`,
  `new_with_modulus_extractor`, `generate_challenge()`, `verify_proof(&ServerClientProof)`,
  `state()` / `restore()` (`src/srp/server.rs:303-503`); `RawSRPModulus::new_with_pgp_modulus`
  extracts a signed modulus without verifying it (`:172-196`). The example
  `examples/srp_round_trip.rs:12-71` chains verifier, server challenge, client proof and server
  proof: it is the skeleton of a test fake server.
- **Key passphrase**: `mailbox_password_hash(password, salt_16_bytes)`, bcrypt cost 10 in `$2y$`
  format, whose `hashed_password()` returns the last 31 characters (`src/pmhash.rs:49-59`,
  `:131-139`, `:178-187`). [V]

### 1.6 `proton-crypto-account` (0.20.2)

- **Dependencies**: `proton-crypto` without default features, `serde`, `serde_with`, `serde_repr`,
  `futures`, `sha2`, `zeroize`; `rusqlite` and `facet` optional. Features: `default = ["gopgp"]`,
  `rustpgp`, `multi_be`, `sql`, `facet` (`proton-crypto-account/Cargo.toml:9-36`). Re-exports
  `proton_crypto` (`src/lib.rs:19`). [V]
- **Expected inputs** (deserializable API responses): `LockedKey` with `ID`, `Version`,
  `PrivateKey`, `Token`, `Signature`, `Activation`, `Primary`, `Active`, `Flags`, `RecoverySecret`,
  `RecoverySecretSignature`, `AddressForwardingID` (`src/keys/api_keys.rs:137-176`);
  `Salt { ID, KeySalt }` (`src/salts.rs:32-39`). The example cites `GET /core/v4/keys` and
  `GET /core/v4/keys/salts` (`examples/proton_keys.rs:10`, `:34`). [V]
- **Derivation**: `KeySalt::salted_key_passphrase(&srp, password)` returns a `KeySecret` (bcrypt
  hash without prefix); `Salts::salt_for_key(&srp, &key_id, password)` (`src/salts.rs:104-145`). In
  two-password mode, you pass it the second password; the crate does not decide which one. [S]
- **User keys**: `UserKeys::unlock(&provider, &key_secret)` returns the unlocked keys and the list
  of failures (`src/keys/user_keys.rs:199-242`); the primary key is the first in the list
  (`:106-110`).
- **Address keys**: `AddressKeys::unlock(&provider, user_keys, passphrase)`
  (`src/keys/address_keys.rs:312-367`). With `Token` and `Signature`: the token is decrypted by the
  user keys, the detached signature is verified, then the key is imported with the token
  (`src/crypto/key_import.rs:20-84`). Without a token (legacy key): direct unlock by the
  `KeySecret` (`address_keys.rs:326-335`). `primary_default()` skips v6 keys, "currently only used
  in mail" (`:121-132`).
- **Generation**: `LocalUserKey::generate` and `LocalAddressKey::generate` produce user key,
  address key, token and signature (`user_keys.rs:430-443`, `address_keys.rs:630-646`,
  `examples/generate_keys.rs:7-46`). Useful for building test accounts.
- The `crypto` module is private (`src/lib.rs:12`): `import_key_with_token` cannot be called from
  outside. The rest of the crate (contacts, recovery, SKL, organization keys, mail recipients) is
  not relevant to Drive. [V]

### 1.7 `proton-crypto-subtle` and `proton-device-verification`

- `proton-crypto-subtle` 0.2.1: `AesGcmKey` (AES-256-GCM), `derive_aes_gcm_key` (HKDF-SHA256),
  `AesKwKey` (AES-256-KW, not yet published) (`proton-crypto-subtle/src/lib.rs:1-9`,
  `CHANGELOG.md:8-12`). Not used anywhere in the current Drive format. No HMAC.
- `proton-device-verification` 0.1.1: solves the proof-of-work challenges issued by the API,
  `DeviceChallenge::{Ecdlp, Argon2}::solve()`, 10 s at most
  (`proton-device-verification/src/lib.rs:1-62`). This is the intended response to the challenge,
  not a workaround. [V]

### 1.8 Backend parity and the backend Proton actually uses

**Differences found while reading.** [V]

| Point | `rustpgp` | `gopgp` |
|---|---|---|
| AEAD / SEIPDv2 | v6 session key via `session_key_import(.., Unknown)` (`rust/pgp.rs:146`) | no API: no occurrence of `aead`, `seipd` or `v6` in `gopenpgp-sys/src/*.rs`, `go/*.go`, `go/*.h`; `Unknown` becomes AES-256 (`go/pgp/keys.rs:197-206`) |
| `generate_session_key()` | follows the recipients' preferences (`proton-rpgp/src/encrypt.rs:454-480`) | always AES-256, marked TODO (`go/pgp/encrypt.rs:247-251`) |
| `VerifiedData::is_verified()` | always returns `true` (`rust/pgp/verify.rs:31-33`) | true only if there is a result (`go/pgp/verify.rs:25-27`) |
| `pgp_message_import(.., Auto)` | treated as armored (`rust/pgp.rs:228-233`) | real detection (`go/pgp/encrypt.rs:343-349`) |
| `sign_stream`, old `encrypt_stream*` | in-memory buffer | stream |
| user-id with empty email | `"name <>"` in 0.10.0 (`proton-rpgp/src/key/generation.rs:34-38`), `"name"` since 0.11.0 (`$REG/proton-rpgp-0.11.1/src/key/generation.rs:42-50`) | `"name"` [S] |

**What Proton uses.** [V]

- Clients monorepo (Mail, Calendar), 2026-06-24: the workspace dependencies enable `features = ["facet", "rustpgp"]` with the comment "Use experimental version based on rprp instead of gopenpgp-sys" (`refs/proton-clients/Cargo.toml:308-324`). But the shipped builds force Go: `RUSTFLAGS="--cfg forcego"` (`project/mail/rust/rust-build/build_android.sh:79`, `build_ios_framework_uniffi.sh:212`, `:216`), and the application panics on Android and iOS without this flag: "Must use forcego for shipping as the rust crypto is not approved for production yet" (`project/mail/rust/mail/mail-uniffi/src/mail/session.rs:121-122`, `:1446-1450`).
- C# Drive SDK, 2026-11-19: two versions of `Proton.Cryptography`, `GoCryptoVersion` 0.32.1 and `RustCryptoVersion` 0.40.1, with "Default to Go crypto backend" (`refs/sdk/config/cs/Packages.props:4-9`); the Go backend stays "until it is removed" (`refs/sdk/config/cs/Build.props:30-31`).
- `refs/dotnet-crypto` (main branch, 2026-10-22): a .NET wrapper around `proton-rpgp` 0.9 and `proton-srp` 0.8 taken from the Proton registry, without going through `proton-crypto` (`README.md:5`, `src/rust/proton-crypto-ffi/Cargo.toml:15-16`). It chooses `HAZARD_AEAD_PROFILE` or `DEFAULT_PROFILE` depending on the requested profile (`src/pgp.rs:26`, `:44-54`).

Overall reading: Proton is migrating from GopenPGP to `proton-rpgp`; Go remained the shipped default in these snapshots, and Rust is the announced destination. The exact state of the applications published today is not visible. [S]

## 2. How to depend on it

### 2.1 crates.io: republication by a third party, to be ruled out

`cargo search proton-crypto` and `cargo info` find the seven crates, but: [V]

- Sole owner of the crates `proton-crypto`, `proton-rpgp`, `proton-srp`, `proton-crypto-account`, `gopenpgp-sys`: the user account `tirbofish`, not a Proton team (API `crates.io/api/v1/crates/<name>/owners`). Its public GitHub profile shows the organization `eggyengine` and mentions a `proton-sdk-rs` repository.
- Few versions, published in batches: `proton-crypto` 0.12.0 (2026-04-12), 0.12.1 (2026-04-14), 0.14.1 (2026-10-08).
- Version numbers unrelated to the official versions: `gopenpgp-sys` 0.3.5, 0.3.6 and 0.3.7 were published on crates.io on 2026-04-12, while the official versions bearing these numbers date from 2026-04-16, 2026-06-05 and 2026-07-02 (`refs/proton-crypto-rs/gopenpgp-sys/CHANGELOG.md:29`, `:35`, `:45`).
- Modified manifests: the `Cargo.toml.orig` of the crates.io `gopenpgp-sys` 0.9 has only `license-file`, adds `description` and `repository.workspace`, and comes from another git repository (sha1 853e98fc); `cargo info` also shows "license: unknown" for these crates and "MIT" for those from the Proton registry.
- The official repository publishes elsewhere: all internal dependencies carry `registry = "proton"` (`refs/proton-crypto-rs/Cargo.toml:66-101`).

Whether the source code is otherwise identical has not been verified. For a cryptographic library, this doubt is enough to rule it out.

### 2.2 Proton's cargo registry: official channel, public

`https://rust-registry.proton.me/index/config.json` answers 200 without authentication and returns `{"dl": "https://rust-registry.proton.me/downloads/{crate}@{version}.crate"}`. `cargo info --index "sparse+https://rust-registry.proton.me/index/" proton-rpgp` returns 0.11.1, MIT license. This is the registry declared by the repository (`refs/proton-crypto-rs/.cargo/config.toml:1-2`), by the clients monorepo (`refs/proton-clients/.cargo/config.toml:4-5`) and by `dotnet-crypto` (`src/rust/proton-crypto-ffi/.cargo/config.toml:7-8`). [V]

```toml
# .cargo/config.toml
[registries.proton]
index = "sparse+https://rust-registry.proton.me/index/"
```

```toml
# Cargo.toml
proton-rpgp = { version = "=0.11.1", registry = "proton" }
proton-srp  = { version = "=0.9.0",  registry = "proton" }
```

Checksums read from the index on 2026-11-28: `proton-rpgp` 0.11.1 `09bffd7239f585c73d03951c4a9d475c31f0fcc26f1c9e6e55cbe4e2abb09f76`, `proton-srp` 0.9.0 `3f73b0d6ad83a855072ed151d080ad117bd4286de8ce5154c68a5a4e28694215`, `proton-crypto` 0.15.2 `0371e91e8c54e77556636c03c284836d2bc8dbbf4964023d27c623dd988f9b32`, `proton-crypto-account` 0.20.3 `2724def652edd230f9eeb1e609c9b30ace42156539068f08518bf23afe2654d4`. [V]

Nothing says Proton intends this registry for third parties: the `muon` README calls it an "internal Proton registry" (`$REG/muon-7.0.0/README.md:12`). Its availability is not guaranteed. [S]

### 2.3 Git dependency

`git = "https://github.com/ProtonMail/proton-crypto-rs", rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`. The mirror publishes no tags (empty `/tags` page), so `rev` is mandatory. Two drawbacks: it lags behind the registry (no 0.11.x, so no fixes from 19 and 25 November), and its manifests cite `registry = "proton"`, which probably means the registry has to be declared anyway. [S for this last point: cargo behavior not tested]

### 2.4 MSRV, stability, scope of the warning

- **MSRV**: not declared by Proton. `pgp` 0.21.1 requires Rust 1.88 (`cargo info pgp`); `proton-rpgp` uses `LazyLock` and `is_none_or`. The local cargo 1.98.1 is fine. [V]
- **Stability**: `proton-crypto` published fifteen versions in 2026, eight of them minor, hence potentially breaking in 0.x (`proton-crypto/CHANGELOG.md:10-131`, `$REG/proton-crypto-0.15.2/CHANGELOG.md:10-20`). Examples: removal of `rustpgp_asm` (0.13.0), change of meaning of `UnixTimestamp::zero()` (0.14.0). [V]
- **"Not intended or vetted for general usage outside Proton"**: no support, no stability promise, no contributions accepted, vulnerabilities reported by email (`SECURITY.md:5-9`). The MIT license allows use. The profile's permissive settings serve compatibility with the Proton key base; that is what we need. [S for the interpretation]

## 3. Coverage of Drive's needs

Needs taken from `refs/sdk/client/js/src/crypto/interface.ts:40-220`, `openPGPCrypto.ts` and `driveCrypto.ts`. "Generic" column: `proton-crypto` API; it applies to both backends unless noted.

| JS SDK operation | `proton-crypto` API | Rust | Go |
|---|---|---|---|
| `generatePassphrase`: 32 random bytes in base64 (`openPGPCrypto.ts:14-19`) | `generate_secure_random_bytes::<32>()` (`lib.rs:276-281`) + base64 | yes | yes |
| `generateKey`: ECC `ed25519Legacy`, locked export armored (`openPGPCrypto.ts:54-71`) | `new_key_generator()…generate()` then `private_key_export(&k, passphrase, Armor)` | yes | yes |
| … with `aeadProtect` (`enableAead: true` for files, `internal/upload/cryptoService.ts:47-49`) | no setting in the trait | only via `proton_rpgp::KeyGenerator::new(HAZARD_AEAD_PROFILE.clone())` | no |
| `generateSessionKey` without AEAD | `new_encryptor().with_encryption_keys(..).generate_session_key()` | yes | yes (fixed AES-256) |
| `generateSessionKey` with AEAD (content key, `driveCrypto.ts:128-130`) | 32 random bytes then `session_key_import(.., SessionKeyAlgorithm::Unknown)` | yes | no |
| `encryptSessionKey` (content key packet, invitations) | `.with_encryption_key(k).encrypt_session_key(&sk)` | yes, PKESK v6 for a v6 key (`proton-rpgp/src/encrypt.rs:931-938`) | v3 only |
| `encryptSessionKeyWithPassword` | `.with_passphrase(p).encrypt_session_key(&sk)` | yes | yes |
| `encryptArmored` (including `encryptSignature`, `driveCrypto.ts:395-412`) | `.with_encryption_key(k).with_session_key_ref(&sk).encrypt_raw(data, Armor)` | yes | yes |
| `encryptAndSign` binary (thumbnails) | `.with_session_key_ref(&sk).with_signing_key(&k).encrypt_raw(data, Bytes)` | yes | without AEAD |
| `encryptAndSignArmored` (name, hash key, compressed extended attributes) | `.with_encryption_key().with_signing_key()[.with_compression()].encrypt_raw(data, Armor)` | yes | yes |
| `encryptAndSignDetached` (blocks, `driveCrypto.ts:768-794`) | `.with_session_key_ref(&sk).with_signing_key(&k).encrypt_to_writer(src, Bytes, SigningMode::Detached(Plaintext), WritingMode::All, dst)` | yes | without AEAD |
| `encryptAndSignDetachedArmored` (passphrase + signature, `driveCrypto.ts:156-179`) | same call in `Armor` with encryption keys; pattern identical to `proton-crypto-account/src/crypto/key_export.rs:65-83` | yes | yes |
| `sign` with critical context (`openPGPCrypto.ts:195-206`) | `new_signer().with_signing_key().with_signing_context(&ctx).sign_detached(data, Bytes)` | yes | yes |
| `signArmored` (manifest, content key packet signature) | `sign_detached(data, Armor)` | yes | yes |
| `verify`, `verifyArmored` | `new_verifier().with_verification_keys()[.with_verification_context()].verify_detached(data, sig, enc)` | yes | yes |
| `decryptSessionKey` | `new_decryptor().with_decryption_keys().decrypt_session_key(kp)`; algorithm `Unknown` for a PKESK v6 (`crypto/keys.rs:14-17`) | yes | not verified for v6 |
| `decryptArmoredSessionKey` | `pgp_message_import(a, Armor)` → `as_key_packets()` → same | yes | yes |
| `decryptKey` | `private_key_import(key, passphrase, Armor)` | yes | yes |
| `decryptAndVerify`, `decryptAndVerifyDetached` | `new_decryptor().with_session_key_ref().with_verification_keys()[.with_detached_signature_ref(sig, Plaintext, false)].decrypt(data, Bytes)` | yes | SEIPDv2 not verified |
| `decryptArmored`, `decryptArmoredAndVerify`, `decryptArmoredAndVerifyDetached` | `.with_decryption_keys()` or `.with_session_key_ref()`, `.decrypt(a, Armor)` | yes | yes |
| `decryptArmoredWithPassword` | `.with_passphrase(p).decrypt(a, Armor)` | yes | yes |
| `generateLookupHash`: HMAC of the name (`driveCrypto.ts:442-447`) | **absent** | crates `hmac` + `sha2` | same |
| SHA-256 hash of blocks, content digest | **absent** | crates `sha2`, `sha1` | same |
| `SRPModule.getSrp` (`interface.ts:5-20`) | `SRPProvider::generate_client_proof` | yes | yes |
| `getSrpVerifier`, `computeKeyPassword`, `generateKeySalt` | `generate_client_verifier`, `mailbox_password`, `KeySalt::generate()` (`proton-crypto-account/src/salts.rs:81-84`) | yes | yes |

**What is missing.** [V]

1. Plain HMAC-SHA256 and SHA-256/SHA-1: ordinary RustCrypto crates.
2. The AEAD settings in the generic API: no node key announcing SEIPDv2, no AEAD block size (256 KiB by default on the Rust side, the C# SDK sets 128 KiB: `refs/sdk/client/cs/src/Proton.Drive.Sdk/Cryptography/PgpDefaults.cs:11`). All of this exists in `proton-rpgp` used directly.
3. No Drive-specific logic (shares, nodes, manifest): only two mentions of Drive in the whole repository (`proton-crypto-account/src/keys/api_keys.rs:66`, `proton-rpgp/tests/encrypt.rs:2011`).

**Why AEAD matters.** Both official SDKs create new files with AEAD: JS with `enableAead: true` then a content key following the node key's preferences (`internal/upload/cryptoService.ts:47-49`, `driveCrypto.ts:128-130`); C# with `PgpProfile.ProtonAead` and `PgpSessionKey.GenerateForAead()` (`refs/sdk/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewFileDraftProvider.cs:109`, `:119`). The JS SDK calls this scheme "v1.5" (`driveCrypto.ts:867`). We therefore need, at a minimum, to decrypt SEIPDv2 and PKESK v6. [V]

**Variants tolerated by the server, hence not binding.** [V]

- User-id of node keys: `Drive key` (JS, `openPGPCrypto.ts:56`), `Drive key <no-reply@proton.me>` (C#, `Cryptography/CryptoGenerator.cs:25`), `Drive key <noreply@protonmail.com>` (rclone, `refs/Proton-API-Bridge/crypto.go:29`).
- Encrypted block signature: JS reuses the content session key (`driveCrypto.ts:788`), C# encrypts to the file key with a fresh session key (`Nodes/Upload/ContentEncryptionOperations.cs:168-170`).

**Pitfalls found.**

- Date generated keys at the server time minus 60 s. The third-party port `proton-sdk-rs` reports a 422 rejection with code 200501 for a key dated 2.85 s in the future (`refs/proton-sdk-rs/UPSTREAM_SYNC.md:50`). [S: third-party observation]
- Feed the crypto clock from the `Date` header of responses, as the C# SDK does (`refs/sdk/client/cs/src/Proton.Sdk/Cryptography/CryptographyTimeProvisionHandler.cs:13-16`) and the Mail client does (`refs/proton-clients/project/mail/rust/api/mail-api-session/src/crypto_clock.rs:9-71`). [V]
- `private_key_import` refuses an unlocked key since `proton-rpgp` 0.4.0 (`proton-rpgp/CHANGELOG.md:80`). [V]
- Never rely on `is_verified()`; read `verification_result()`. [V]
- `as_key_packets()` returns the whole message if the split fails (`proton-rpgp/src/encrypt/message.rs:130-132`). [V]

## 4. `refs/proton-clients`

- **Nature**: "sanitized" mirror of the GitLab monorepo of the Proton clients (Mail, Calendar, shared SDK), published at `github.com/ProtonMail/clients` (`refs/proton-clients/README.md:3-6`, `:264-267`). The root `Cargo.toml` lists about 160 members, but only `project/contact`, `project/core` (9 crates out of about thirty) and `project/mail` are present. It does not build as is: members are missing, and crates.io is replaced by an internal Nexus proxy (`.cargo/config.toml:7-12`). Edition 2024, Rust 1.93 (`Cargo.toml:169-171`). [V]
- **Licenses**: GPL v3 at the root (`license/LICENSE:1-2`), "version 3 … or any later version" in the standard header (`license/license-header.txt:5-8`); AGPL v3 for `project/mail/rust` (`project/mail/rust/LICENSE:1-2`), with `license = "AGPL-3.0-only"` in the crates (`project/mail/rust/account/account-api/Cargo.toml:7`). [V]
- **`muon` HTTP client**: the code is not in the mirror. It is consumed from the Proton registry (`muon` 2.4.1, `Cargo.toml:246-249`), plus a derivative of v1 copied in place, `project/mail/rust/forks/muon` (`mail-muon` 1.7.1, `Cargo.toml:845-848`, `:938-939`). `muon` can be downloaded from the public registry up to 7.0.0, dated 2026-11-27 (`$REG/muon-7.0.0/CHANGELOG.md:11`). It handles the session, SRP login, TOTP 2FA, token refresh, retries on 429 and 5xx, and nothing product-specific: "Only session logic, no product logic at all" (`$REG/muon-7.0.0/README.md:8`, `:199-214`, `examples/auth-login.rs:77-103`). **Its manifest has neither `license` nor `license-file`, and the package contains no LICENSE file** (`$REG/muon-7.0.0/Cargo.toml:12-28`). Three major versions in November 2026 (6.0.0 on the 10th, 7.0.0 on the 27th; `CHANGELOG.md:11`, `:100`). It validates the application name against a list of platforms, which can be extended with the `other-platform` feature (`src/app.rs:463-486`). [V]
- **Login, session and key flow**: login state machine `project/mail/rust/account/account-api/src/login/` (states `want_login`, `want_tfa`, `want_mbp`, `complete`), session and crypto clock `project/mail/rust/api/mail-api-session/src/`, core requests `project/mail/rust/core/core-api/src/`, keys `project/core/rust/core-key/src/`. All under AGPL, coupled to the monorepo, absent from crates.io; `mail-core-api`, `mail-account-api` and `mail-muon` return 404 on the public registry. [V]
- **Dependency on proton-crypto-rs**: `proton-crypto` 0.13.0 and `proton-crypto-account` 0.19.0 with `rustpgp`, Go forced at delivery (§1.8). `Cargo.lock`: `proton-rpgp` 0.4.0, `gopenpgp-sys` 0.3.6, `proton-srp` 0.8.2, `pgp` 0.19.0 (`Cargo.lock:4888-4891`, `:9228-9231`, `:9829-9832`, `:9922-9925`, `:9941-9944`). [V]

**Short answer**: no official Rust library is at the same time published, under a usable license, and reusable for authentication and API access. `muon` is an excellent reference to read; depending on it would raise a legal problem (no license) and a stability problem. The AGPL code can only be reused in a project that is itself AGPL-compatible.

## 5. Alternatives

| Option | Version, license | Interest | Risks compared with proton-crypto-rs |
|---|---|---|---|
| `pgp` (rPGP) directly | 0.21.1, MIT OR Apache-2.0, Rust 1.88 | it is the basis of `proton-rpgp`; no intermediary | the Proton profile must be rewritten: key selection, context notation, clock tolerances, reformatted keys, encrypted detached signature. This is what `proton-rpgp` already does under MIT, with 278 tests |
| `sequoia-openpgp` | 2.5.0, LGPL-2.0-or-later, Rust 1.85 | mature implementation, RFC 9580, good streaming | default backend is Nettle (system C library); a `crypto-rust` backend is available, the `allow-experimental-crypto` and `allow-variable-time-crypto` features exist and would be required [S]; strict policy to relax for old keys; no Proton conventions; LGPL obligations with static linking; not used by Proton |
| `proton-sdk` + `proton-drive-rs` (third-party) | 0.12.6 on crates.io, 0.12.7 in the repository, MIT, Rust 1.96 | Rust port of the Drive SDK: SRP, TOTP, session, keys, nodes, events, upload and download, AEAD | see below |

**`proton-sdk` in detail** (`refs/proton-sdk-rs`). Sole author and owner: Nils Pukropp, account `narrrl` (`Cargo.toml:9-12`, crates.io API). Describes itself as "unofficial, third-party", a pure Rust port of the C# SDK (`README.md:11-17`, `LICENSE:3-10`). Two crates: `proton-sdk` (account, session, HTTP, crypto) and `proton-drive-rs` (Drive and Photos client), about 31,700 lines. Scope: authentication and Drive, not Mail (`README.md:258-318`). Activity: 50 releases between 2026-06-28 and 2026-11-22, with documented tracking of the upstream SDK (`UPSTREAM_SYNC.md:10-11`). [V]

The README claims that it powers `narrrl/proton-drive-linux`, "native client and daemon for mounting (via FUSE) and syncing Proton Drive on Linux" (`README.md:24`). This repository exists (GitHub page 200) and its README advertises on-demand files, synced folders, a GTK4 application, a CLI and an AUR package. **These claims have not been verified.** They overlap directly with our project. [S]

Risks: single maintainer; 50 releases in five months, with recorded API breaking changes (`UPSTREAM_SYNC.md:36`); **does not use proton-crypto-rs** but `pgp` 0.21 directly (`Cargo.toml:48`), and therefore reimplements the Proton profile; homemade SRP on `num-bigint`, variable-time (`crates/proton-sdk/src/crypto/srp.rs:16`), without a full safe-prime test (`:170-175`); end-to-end tests against a real account, which we cannot reproduce (`README.md:414-428`). The modulus signature is verified (`srp.rs:91-105`). Reasonable use: a Rust reference to read and an oracle for cross-tests, not a foundation.

Another third-party crate, `proton-core` 0.2.0 (MIT, `filippofinke/protonmail-rs`), covers Mail only.

## 6. Test vectors and fixtures

Everything below is under the MIT license (`refs/proton-crypto-rs/LICENSE`, `refs/dotnet-crypto/LICENSE.txt`, `refs/gopenpgp/LICENSE`, `refs/go-srp/LICENSE.txt`, `refs/sdk/LICENSE.md`).

**OpenPGP**

- `refs/proton-crypto-rs/proton-rpgp/test-data/keys/`: 51 keys (v4 and v6, locked or not, RSA, NIST, expired, revoked, malformed keys), including `locked_private_key_v4.asc`, `private_key_v4.asc`, `public_key_v4.asc`, `locked_private_key_v4_aead.asc`, `locked_private_key_v4_seipdv2.asc`.
- `…/test-data/messages/`: 21 messages, including `encrypted_message_v4.asc`, `encrypted_message_v4_multi_key_packets.asc`, `encrypted_message_v6.asc`, `encrypted_message_v6_detached_signature.asc`.
- `…/test-data/signatures/`: 13 signatures, including `signature_v4.asc`, `signature_v4_unsigned_context.asc`, `signature_multiple.asc`. The files are to be compared byte for byte (`test-data/.gitattributes`).
- `refs/dotnet-crypto/tests/data/pgp/`: the set closest to Drive. `key_packet_v4.b64`, `key_packet_v6.b64`, `data_packet.b64`, `long_data_packet.b64`, `session_key_token.b64`, `encrypted_signature.asc`, `encrypted_aead_message_unsigned.asc`, `encrypted_message_signed_with_context.asc`, `locked_private_key_v4.asc` with `passphrase.txt`.
- `refs/proton-crypto-rs/proton-crypto/tests/common.rs`: keys, session key, messages and signatures as constants.
- `refs/gopenpgp/crypto/testdata/`: `keyring_userKey`, `keyring_privateKey`, `keyring_token`, and `signature/critical_context_detached_sig`, `non_critical_context_detached_sig`, `no_context_detached_sig`.

**Account keys**

- `refs/proton-crypto-rs/proton-crypto-account/tests/keys.rs:15-78`: address key with `Token` and `Signature`, locked user key, salt `6bIzN4A8bOwmsiEuCPj74g==`, passphrase `password`. The armored blocks carry `Version: ProtonMail`, so they come from an official client. [S for the origin]
- `…/tests/common.rs:5-45`: `TEST_USER_KEY`, `TEST_KEY_PASSWORD`.
- `…/examples/proton_keys.rs:12-36`: same user key, identifier and salt.

**SRP and passwords**

- `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs:38-105`: password, salt, expected hash for `mailbox_password_hash` and `srp_password_hash` (versions 0 to 4). Directly replayable.
- `…/proton-srp/tests/srp.rs:10` and `examples/srp_round_trip.rs:9`: modulus genuinely signed by Proton, verifiable with the embedded key. Combined with `ServerInteraction`, it allows a faithful SRP fake server without disabling signature verification.
- `…/proton-srp/src/tests/srp.rs:32-192`: 11 instances from the Python implementation and 2 from Go, with client secret, ephemeral and expected proofs. The imposed client secret goes through a `#[cfg(test)]` field (`src/srp/core.rs:90-92`): these vectors cannot be replayed through the public API.
- `refs/dotnet-crypto/tests/data/srp/`: `signed_modulus.asc`, `verifier.b64`, `client_proof.b64`, `server_proof.b64`, `server_secret.b64`, etc.
- `refs/go-srp/srp_test.go`, `hash_test.go`.

## 7. Recommendation

### 7.1 Library and backend

**Depend on `proton-rpgp` and `proton-srp`, taken from Proton's cargo registry, with no Go backend.** Reasons, in order of weight:

1. This is exactly the foundation of the crypto layer of the official C# Drive SDK (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml:15-16`). When the SDK changes its cryptographic model, this foundation will have to carry it.
2. It is the only path that reproduces the current format of the official clients: node keys advertising SEIPDv2, v6 content key, blocks in AES-256-GCM (§3). The Go backend of `proton-crypto` does not allow this.
3. No Go toolchain, which is absent from this machine, and no Go runtime embedded in a daemon.
4. Concrete types (`PrivateKey`, `PublicKey`, `SessionKey`): no `P: PGPProviderSync` genericity to propagate through the whole client.
5. MIT license, two Proton crates instead of four.

What this choice gives up compared with `proton-crypto` + `proton-crypto-account` with `rustpgp`:

- the `--cfg forcego` escape hatch, of little value here since Go cannot do AEAD through this API;
- the ready-made unlocking of account keys, which is about a hundred lines to write, modeled on `proton-crypto-account/src/crypto/key_import.rs:20-84` and `src/keys/address_keys.rs:312-367`;
- the global clock and the 60 s tolerance, which we must apply ourselves (`proton-crypto/src/crypto/mod.rs:38-46`).

`proton-crypto-account` remains useful as a test dependency, to build fake accounts and compare our unlocking against its own.

The "everything through generic `proton-crypto`" variant is defensible if you prefer to reuse as much proven Proton code as possible; you must then accept the genericity and a direct call to `proton-rpgp` to generate the AEAD node keys.

### 7.2 Structuring the dependency to limit risk

1. **A single crypto module**, the only one to import `proton_rpgp` and `proton_srp`, exposing the Drive-level operations listed in §3 (unlock a node key, encrypt a block, sign a manifest, etc.) with our own types. The change of model will be made in this module. The JS SDK isolates the switch in the same way: "The service owns the logic to switch between old and new crypto model" (`refs/sdk/client/js/src/internal/nodes/cryptoService.ts:65`).
2. **Exact versions** (`=0.11.1`, `=0.9.0`), a versioned `Cargo.lock`, and **vendored sources** (`cargo vendor`): the build no longer depends on the availability of Proton's registry, and each version bump becomes a reviewable diff.
3. **Never resolve these crates from crates.io.** Naming the registry in each dependency is enough.
4. **Interoperability tests before any real account**: decrypt the fixtures of §6 produced by other implementations, an SRP round trip against `ServerInteraction` with the signed modulus, fake accounts generated by `proton-crypto-account`.
5. **First live test read-only** (login, listing, download): a decryption error is loud and corrupts nothing. For the first upload, re-read the file from the web client.
6. **Monitoring**: `refs/sdk` (README and changelogs, which announce the migration: `refs/sdk/README.md:23-28`), `refs/dotnet-crypto/src/rust/proton-crypto-ffi/Cargo.toml` (which Rust crates the SDK pulls in), the `proton-rpgp` CHANGELOG in the registry. The model announced for late 2026 or early 2027 has no public specification; once it is in service, a client limited to the old model "will not interoperate".

## Uncertainties

1. **Nothing was compiled or run.** All API claims come from reading the code. Whether `proton-rpgp` 0.11.1 builds here (notably with `kem = "=0.3.0-pre.0"`) remains to be confirmed.
2. The backend Proton actually ships today: the hints date from Jun 2026 (Mail) and Nov 2026 (C# SDK configuration).
3. Status of the `rust-registry.proton.me` registry for third parties: public in practice, with no known commitment.
4. Identity and intentions of the account republishing on crates.io; whether the republished code is identical to the original (only two manifests were compared).
5. Whether the server accepts non-AEAD uploads, and the exact validation rules (the rejection of keys dated in the future is attested only by a third party).
6. Cargo's behavior for a git dependency whose manifests cite `registry = "proton"`.
7. OpenPGP.js defaults (AEAD block size, suites advertised with `aeadProtect`), the format of the Go user-id with an empty email, the exact algorithm of the name HMAC (SHA-256 assumed; `@protontech/crypto/subtle/hmac.ts` is not in `refs/`).
8. Whether the Go backend can decrypt SEIPDv2 with a raw session key.
9. New cryptographic model: contents unknown. The link with the `key_wrap` API under preparation in `proton-crypto-subtle` is pure hypothesis.
10. Legal status of `muon`: license absent from the package, perhaps defined elsewhere.
11. Claims in the READMEs of `proton-sdk-rs` and `narrrl/proton-drive-linux`: not verified.
12. Presence of Go on the machine: not found in the system locations, `$HOME` not fully explored.
13. Feature requirements of Sequoia's `crypto-rust` backend.
