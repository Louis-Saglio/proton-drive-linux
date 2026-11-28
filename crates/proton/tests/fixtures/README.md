# Vecteurs de test officiels

Copiés tels quels (seule la mise en forme change : constantes Rust → JSON) depuis le dépôt
officiel `https://github.com/ProtonMail/proton-crypto-rs`, commit
`3f28b875d94da5e27743d53bab5978fec6e59239` (celui dont dépend `pdrive-proton`), cloné dans
`refs/proton-crypto-rs`. Licence MIT, Copyright (c) 2025 Proton AG : texte complet dans
`LICENSE-proton-crypto-rs`.

| Fichier | Source | Contenu |
| --- | --- | --- |
| `account_keys.json` → `salted_user_key` | `proton-crypto-account/tests/keys.rs:54-78,123-142` (`get_test_locked_user_keys`, `get_test_salts`, `test_user_keys_decrypt`) | Clé utilisateur verrouillée par le mot de passe de clés dérivé de `password` et du sel `6bIzN4A8bOwmsiEuCPj74g==` ; `password1` doit échouer. |
| `account_keys.json` → `token_user_key` | `proton-crypto-account/tests/common.rs:4-24,44-58` (`TEST_USER_KEY`, `TEST_KEY_PASSWORD`, identifiant de `get_test_decrypted_user_key`) | Clé utilisateur verrouillée par la phrase `password` ; c'est elle qui déchiffre le jeton ci-dessous. Sert aussi de clé d'adresse « héritée » (sans jeton), comme `get_test_locked_legacy_address_key` (`keys.rs:34-52`). |
| `account_keys.json` → `address_key` | `proton-crypto-account/tests/keys.rs:14-33` (`get_test_locked_address_key`) | Clé d'adresse avec `Token` (chiffré vers `token_user_key`) et `Signature` (signature détachée du jeton par `token_user_key`). |
| `mailbox_password_hash.json` | `proton-srp/tests/pmhash.rs:38-57` (`test_mailbox_password_hash`) | Mot de passe, sel (16 octets en base64), hachage bcrypt `$2y$10$` complet ; le mot de passe de clés en est les 31 derniers caractères (`proton-srp/src/pmhash.rs:24-59`). |

Utilisés par les tests unitaires de `src/crypto.rs` et `src/account.rs` (`include_str!`).
