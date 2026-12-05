# Cryptography

Drive encrypts everything with OpenPGP: names, keys, attributes and file content. The server sees
only ciphertext, HMACs of names, and sizes. The crypto layer of the official C# SDK is Proton's
Rust crate `proton-rpgp` (through `dotnet-crypto`), with two profiles:
`PgpProfile.Proton` → `DEFAULT_PROFILE`, `PgpProfile.ProtonAead` → `HAZARD_AEAD_PROFILE` [V]
[`dotnet-crypto/…/src/pgp.rs:44-54`].

## OpenPGP profile

Proton's default profile [V] [`proton-crypto-rs/…/profile/settings.rs:165-209`]:
SHA-512 for signatures, AES-256, **no AEAD** (SEIPD v1), no compression, keys locked with
iterated-salted S2K (AES-256, SHA-256, count byte 96 = 65,536 iterations), AEAD chunk 256 KiB when
AEAD is asked for, at most 16 signatures per message, 50 MiB read limit. Refused: MD5 and
RIPEMD-160, SHA-1 for message signatures, Elgamal, DSA, secp256k1. Tolerated for compatibility with
existing keys: reformatted keys, encryption to expired keys. The same values as GopenPGP's
`ProtonV1` profile. The C# SDK sets the AEAD chunk to 128 KiB [V]
[`cs/Cryptography/PgpDefaults.cs:11`].

## Primitives

The other files refer to these by number [V], as both SDKs call them:

| Id | Primitive | Detail |
|---|---|---|
| P1 | Passphrase | 32 random bytes in standard base64 with padding (44 ASCII characters); the passphrase is **the base64 string**, not the 32 bytes [`js/crypto/openPGPCrypto.ts:14-19`] [`cs/Cryptography/CryptoGenerator.cs:15-21`] |
| P2 | Key generation | OpenPGP **v4** key: "legacy" EdDSA Ed25519 primary (sign, certify), "legacy" ECDH Curve25519 subkey (encrypt). User ID `Drive key` (JS), `Drive key <no-reply@proton.me>` (C#); the server accepts either. Preferences AES-256 then AES-128, SHA-512 then SHA-256, uncompressed then ZLIB [`js/crypto/openPGPCrypto.ts:54-71`] [`proton-crypto-rs/…/profile/keygen.rs:13-78`] |
| P3 | Key locking | armored private key locked with the P1 passphrase (S2K of the profile; the S2K header travels with the key, so a reader need not know it) [`proton-crypto-rs/…/profile/settings.rs:182-186`] |
| P4 | Encrypt and sign inline | armored message: one PKESK per recipient, then SEIPD v1 (AES-256) holding a one-pass signature, the binary literal data and the signature (SHA-512); optional ZLIB compression; a session key may be imposed [`js/crypto/openPGPCrypto.ts:119-142`] [`dotnet-crypto/…/pgp/encrypt.rs:59-99`] |
| P5 | Encrypt with detached signature | armored message **without** an inner signature, plus an armored, unencrypted detached signature of the plaintext [`js/crypto/openPGPCrypto.ts:170-193`] |
| P6 | Extract a session key | decrypt the PKESK of a message with a private key, without touching the data [`js/crypto/openPGPCrypto.ts:276-287`] |
| P7 | Decrypt and verify | with a private key or a session key, inline or detached signature; returns the data and a verification status, never an error for a missing or bad signature [`js/crypto/openPGPCrypto.ts:350-390`] |
| P8 | Encrypt a session key | only the binary PKESK packet(s) [`js/crypto/openPGPCrypto.ts:32-41`] |
| P9 | Detached signature | over arbitrary bytes [`js/crypto/openPGPCrypto.ts:208-218`] |
| P10 | HMAC | HMAC-SHA256, output in lowercase hexadecimal [`js/crypto/driveCrypto.ts:442-447`] [`cs/Nodes/Cryptography/NodeCrypto.cs:69-83`] |

Verification statuses: JS `NOT_SIGNED`, `SIGNED_AND_VALID`, `SIGNED_AND_INVALID`; C# `Ok`,
`NotSigned`, `NoVerifier`, `Failed`, `BadContext` [V]
[`dotnet-crypto/…/Pgp/PgpVerificationStatus.cs:3-10`]. A failed signature on decryption
is not an error: the caller must read the status.

## AEAD: the "crypto 1.5" format

Proton calls it "v1.5" [V] [`js/crypto/driveCrypto.ts:867`]; all official clients
write new files this way since June 2026 [R] (thread 53609,
[Proton blog, 2026-06-04](https://proton.me/blog/drive-cryptography-update)):

- the node key of a **new file** is a v4 key generated with the AEAD preference (`aeadProtect:
  true` in JS, `PgpProfile.ProtonAead` in C#): it advertises SEIPD v2 and the AES-256-GCM,
  AES-256-OCB, AES-128-GCM, AES-128-OCB suites [V]
  [`js/internal/upload/cryptoService.ts:47-49`]
  [`cs/Nodes/Upload/NewFileDraftProvider.cs:109`]
  [`proton-crypto-rs/…/src/profile.rs:176-185`];
- its content session key is therefore a SEIPD v2 key, carried in a **PKESK v6**, and blocks and
  thumbnails are **SEIPD v2, AES-256, GCM** [V]
  [`proton-crypto-rs/…/src/types.rs:547-551`]. A session key read without an
  algorithm is taken as AES-256 + GCM [V] [`js/crypto/openPGPCrypto.ts:267-271`];
- **everything else stays non-AEAD**: passphrases, names, hash keys, extended attributes, folders,
  the `EncSignature` of blocks. The JS SDK passes `ignoreSEIPDv2FeatureFlag: true` for these [V]
  [`js/crypto/driveCrypto.ts:30-42`]. [R] AEAD on these fields makes the file
  unreadable in the official clients [`rclone-go-proton-api/crypto_v3_compat.go:60-73`];
- older files have a PKESK v3 and SEIPD v1 blocks. The session key is shared by every revision of
  a file, so **a revision keeps the format of the file's first revision**: [R] "Revisions that are
  submitted with the wrong version will be rejected" (thread 53609). Creating new files in the old
  format is still accepted [R];
- node keys stay **v4**: [R] "There is no plan to work on v6 support for secret key packets"
  (thread 53609). Files created by rclone with **v6** node keys locked with Argon2 (GopenPGP's
  RFC 9580 profile) were unreadable in the web application [R] (rclone #9844)
  [`gopenpgp/profile/preset.go:72-75`].

A client must therefore read PKESK v3 and v6, SEIPD v1 and v2, and write the format of the file
it modifies.

## Clock

Keys and signatures must be dated by the **server** clock, taken from the `Date` header
([response headers](01-api.md#response-headers)). `proton-crypto` applies a 60 s tolerance: keys are
dated `t − 60 s`, verifications made at `t + 60 s` [V]
[`proton-crypto-rs/…/crypto/mod.rs:38-46`]. [R] A key dated 2.85 s in the future
was refused with 422, code 200501 [`proton-sdk-rs/UPSTREAM_SYNC.md:50`].

Signing contexts travel in the `context@proton.ch` notation
[`proton-crypto-rs/…/signature/context.rs:7`]; Drive uses them only for public-link
features.

## Legacy formats

The old web client encrypted names, passphrases and hash keys as **text** literal data, with
trailing spaces stripped from names [V]
[`WebClients/…/keys/driveKeys.ts:24-37`] [`WebClients/…/keys/driveKeys.ts:98-129`]. A reader must accept text
literal packets and text-type signatures; the decrypted name of such a node may not reproduce its
stored `NameHash`. Old signatures that current libraries reject ("user ID signature with wrong
type", "signature made by unknown entity") were reported [R] (rclone #9434, #7344).

## Crypto v2

A new model is announced for "end of 2026 / early 2027", after which clients limited to the current
model "will **not** interoperate until upgraded" [V] [`sdk/README.md:23-28`]; Proton describes it as
"a complete overhaul of the crypto", "mostly symmetric" [R] (thread 53609). No specification is
public. Traces in the generated types, called by neither SDK [V]:

| Endpoint | Body fields |
|---|---|
| `POST drive/v3/volumes/{volumeID}/folders` | `ParentLinkID`, `NodeKey` (base64), `Name` (base64), `NameHash` (hex), `XAttr` (base64 or null) [`driveTypes.ts:3410-3417`] |
| `POST drive/v3/volumes/{volumeID}/files` | `MIMEType`, `ClientUID`, `IntendedUploadSize`, `ParentLinkID`, `NodeKey`, `Name`, `NameHash` [`driveTypes.ts:5050-5066`] |
| `PUT drive/v3/volumes/{volumeID}/files/{linkID}/revisions/{revisionID}` | `ManifestHash` (hex), `SignatureEmail`, `ManifestSignature`, `Salt` (base64), `XAttr` (base64), `Photo`, `ChecksumVerified` [`driveTypes.ts:4984-5002`] |
| `POST drive/v3/volumes/{volumeID}/files/small`, `…/revisions/small` | the same, plus `ContentBlockVerificationToken` |

Error 2032 "crypto v2 disabled" [`driveTypes.ts:10542`].
These bodies no longer carry `NodePassphrase`, `NodePassphraseSignature`, per-node signature
emails, `NodeHashKey` or `ContentKeyPacket`, and move from armor to base64 binary [S]: per-node
asymmetric keys replaced by wrapped symmetric keys, with only the manifest signed — "a signature of
a hash of the manifest", verifiable before download [V]
[`js/internal/nodes/cryptoService.ts:584-590`]. There is no V2 read DTO and no V2
rename or move yet.

## Interoperability fixtures

All MIT [V]:

- [`dotnet-crypto/…/data/pgp`]: the closest to Drive: `key_packet_v4.b64`, `key_packet_v6.b64`,
  `data_packet.b64`, `long_data_packet.b64`, `session_key_token.b64`, `encrypted_signature.asc`,
  `encrypted_aead_message_unsigned.asc`, `locked_private_key_v4.asc` with `passphrase.txt`;
- [`proton-crypto-rs/proton-rpgp/test-data`]: 51 keys (v4 and v6, locked, RSA, expired, revoked,
  malformed, `locked_private_key_v4_seipdv2.asc`), 21 messages, 13 signatures;
- the HMAC name-hash vectors of [names](04-nodes-and-keys.md#name-hash).

<!-- links -->
[`WebClients/…/keys/driveKeys.ts:24-37`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/keys/driveKeys.ts#L24-L37
[`WebClients/…/keys/driveKeys.ts:98-129`]: https://github.com/ProtonMail/WebClients/blob/2fe725ce51d4befbca9acf8806172f8197d753c8/packages/shared/lib/keys/driveKeys.ts#L98-L129
[`cs/Cryptography/CryptoGenerator.cs:15-21`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Cryptography/CryptoGenerator.cs#L15-L21
[`cs/Cryptography/PgpDefaults.cs:11`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Cryptography/PgpDefaults.cs#L11
[`cs/Nodes/Cryptography/NodeCrypto.cs:69-83`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Cryptography/NodeCrypto.cs#L69-L83
[`cs/Nodes/Upload/NewFileDraftProvider.cs:109`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/cs/src/Proton.Drive.Sdk/Nodes/Upload/NewFileDraftProvider.cs#L109
[`dotnet-crypto/…/Pgp/PgpVerificationStatus.cs:3-10`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/src/dotnet/Pgp/PgpVerificationStatus.cs#L3-L10
[`dotnet-crypto/…/data/pgp`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/tests/data/pgp
[`dotnet-crypto/…/pgp/encrypt.rs:59-99`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/src/rust/proton-crypto-ffi/src/pgp/encrypt.rs#L59-L99
[`dotnet-crypto/…/src/pgp.rs:44-54`]: https://github.com/ProtonDriveApps/dotnet-crypto/blob/fc2c10881e6fb44fc8a181c8db99cba73d06dfdb/src/rust/proton-crypto-ffi/src/pgp.rs#L44-L54
[`driveTypes.ts:10542`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L10542
[`driveTypes.ts:3410-3417`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L3410-L3417
[`driveTypes.ts:4984-5002`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L4984-L5002
[`driveTypes.ts:5050-5066`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/apiService/driveTypes.ts#L5050-L5066
[`gopenpgp/profile/preset.go:72-75`]: https://github.com/ProtonMail/gopenpgp/blob/dcc4859aba4cd912c7562a534912fc8fc688e04b/profile/preset.go#L72-L75
[`js/crypto/driveCrypto.ts:30-42`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L30-L42
[`js/crypto/driveCrypto.ts:442-447`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L442-L447
[`js/crypto/driveCrypto.ts:867`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/driveCrypto.ts#L867
[`js/crypto/openPGPCrypto.ts:119-142`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L119-L142
[`js/crypto/openPGPCrypto.ts:14-19`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L14-L19
[`js/crypto/openPGPCrypto.ts:170-193`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L170-L193
[`js/crypto/openPGPCrypto.ts:208-218`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L208-L218
[`js/crypto/openPGPCrypto.ts:267-271`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L267-L271
[`js/crypto/openPGPCrypto.ts:276-287`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L276-L287
[`js/crypto/openPGPCrypto.ts:32-41`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L32-L41
[`js/crypto/openPGPCrypto.ts:350-390`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L350-L390
[`js/crypto/openPGPCrypto.ts:54-71`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/crypto/openPGPCrypto.ts#L54-L71
[`js/internal/nodes/cryptoService.ts:584-590`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/nodes/cryptoService.ts#L584-L590
[`js/internal/upload/cryptoService.ts:47-49`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/client/js/src/internal/upload/cryptoService.ts#L47-L49
[`proton-crypto-rs/proton-rpgp/test-data`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/test-data
[`proton-crypto-rs/…/crypto/mod.rs:38-46`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-crypto/src/crypto/mod.rs#L38-L46
[`proton-crypto-rs/…/profile/keygen.rs:13-78`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/profile/keygen.rs#L13-L78
[`proton-crypto-rs/…/profile/settings.rs:165-209`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/profile/settings.rs#L165-L209
[`proton-crypto-rs/…/profile/settings.rs:182-186`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/profile/settings.rs#L182-L186
[`proton-crypto-rs/…/signature/context.rs:7`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/signature/context.rs#L7
[`proton-crypto-rs/…/src/profile.rs:176-185`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/profile.rs#L176-L185
[`proton-crypto-rs/…/src/types.rs:547-551`]: https://github.com/ProtonMail/proton-crypto-rs/blob/3f28b875d94da5e27743d53bab5978fec6e59239/proton-rpgp/src/types.rs#L547-L551
[`proton-sdk-rs/UPSTREAM_SYNC.md:50`]: https://github.com/narrrl/proton-sdk-rs/blob/0e8db2d8e8e8aab5cb9e22c3cfc057d385b1fec7/UPSTREAM_SYNC.md#L50
[`rclone-go-proton-api/crypto_v3_compat.go:60-73`]: https://github.com/rclone/go-proton-api/blob/4e6ddcf7354cbb9f766580bd60823f50e9af61d7/crypto_v3_compat.go#L60-L73
[`sdk/README.md:23-28`]: https://github.com/ProtonDriveApps/sdk/blob/39933bb1ab7e4d08321c2ce43317c09ee5bac7d4/README.md#L23-L28
