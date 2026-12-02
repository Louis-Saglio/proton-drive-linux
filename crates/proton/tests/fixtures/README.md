# Official test vectors

Copied as is (only the formatting changes: Rust constants → JSON) from the official repository
`https://github.com/ProtonMail/proton-crypto-rs`, commit
`3f28b875d94da5e27743d53bab5978fec6e59239` (the one `pdrive-proton` depends on), cloned into
`refs/proton-crypto-rs`. MIT license, Copyright (c) 2025 Proton AG: full text in
`LICENSE-proton-crypto-rs`.

| File | Source | Contents |
| --- | --- | --- |
| `account_keys.json` → `salted_user_key` | `proton-crypto-account/tests/keys.rs:54-78,123-142` (`get_test_locked_user_keys`, `get_test_salts`, `test_user_keys_decrypt`) | User key locked by the key passphrase derived from `password` and the salt `6bIzN4A8bOwmsiEuCPj74g==`; `password1` must fail. |
| `account_keys.json` → `token_user_key` | `proton-crypto-account/tests/common.rs:4-24,44-58` (`TEST_USER_KEY`, `TEST_KEY_PASSWORD`, identifier of `get_test_decrypted_user_key`) | User key locked by the passphrase `password`; it is the one that decrypts the token below. Also serves as a "legacy" address key (without a token), like `get_test_locked_legacy_address_key` (`keys.rs:34-52`). |
| `account_keys.json` → `address_key` | `proton-crypto-account/tests/keys.rs:14-33` (`get_test_locked_address_key`) | Address key with `Token` (encrypted to `token_user_key`) and `Signature` (detached signature of the token by `token_user_key`). |
| `mailbox_password_hash.json` | `proton-srp/tests/pmhash.rs:38-57` (`test_mailbox_password_hash`) | Password, salt (16 bytes in base64), full bcrypt `$2y$10$` hash; the key passphrase is its last 31 characters (`proton-srp/src/pmhash.rs:24-59`). |

Used by the unit tests in `src/crypto.rs` and `src/account.rs` (`include_str!`).

## `dotnet-crypto/`: crypto layer of the official C# SDK

Copied as is from `https://github.com/ProtonDriveApps/dotnet-crypto`, commit
`fc2c10881e6fb44fc8a181c8db99cba73d06dfdb` (cloned into `refs/dotnet-crypto`), directory
`tests/data/pgp/`. MIT license, Copyright (c) 2025 Proton AG: full text in
`LICENSE-dotnet-crypto`. Relationships between files established by `tests/dotnet/Pgp/PgpSamples.cs`
and verified by our tests (`src/crypto.rs`, module `dotnet_vectors`):

| Files | Contents |
| --- | --- |
| `locked_private_key_v4.asc`, `locked_private_key_v6.asc`, `passphrase.txt`, `public_key_v4.asc` | v4 and v6 keys locked by the passphrase `passphrase`; public part of the v4. |
| `key_packet_v4.b64` | PKESK v3 to the v4 key: an AES-256 session key (the SDK only checks that it decrypts). |
| `key_packet_v6.b64` | PKESK v6 to the v6 key: the session key `session_key_token.b64`. |
| `session_key_token.b64` | AES-256 session key under which `data_packet.b64` and `long_data_packet.b64` are encrypted (`SEIPDv1`). |
| `data_packet.b64`, `plain_text.txt`; `long_data_packet.b64`, `long_plain_text.txt` | Data packets alone (a file block has this form) and their plaintext. |
| `encrypted_aead_message_unsigned.asc` | `SEIPDv2` (AEAD) message to the v6 key, plaintext `plain_text.txt`: its "data packet" half serves as a `SEIPDv2` block. |
