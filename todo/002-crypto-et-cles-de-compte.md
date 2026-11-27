# 002 — Module crypto et déverrouillage des clés de compte

Depends on: 001

## Objectif

Déverrouiller, à partir du mot de passe de clés de la session, les clés utilisateur puis les clés
d'adresse, avec la crypto officielle de Proton (`proton-rpgp`), et le prouver par des vecteurs de
test officiels. `pdrive whoami` affiche en plus le nombre de clés déverrouillées et l'adresse
primaire utilisée pour signer.

## Contexte

- `ARCHITECTURE.md` § 2 (dépendance git épinglée), § 4.4.
- Note 04 § 5 (mot de passe de clés : 31 derniers caractères de bcrypt), § 6 (chaîne de
  déverrouillage : `core/v4/users`, `core/v4/addresses`, `Token` + `Signature`, clés héritées).
- Note 06 § 1.3, 1.5, 1.6, 3, 6 (API de `proton-rpgp`, pièges, vecteurs de test).
- `refs/proton-crypto-rs/proton-crypto-account/src/crypto/key_import.rs`,
  `src/keys/address_keys.rs` (modèle à porter, MIT).

## Travail

1. Ajouter `proton-rpgp` et `proton-srp` en dépendance git épinglée
   (`https://github.com/ProtonMail/proton-crypto-rs`, `rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`),
   avec le commentaire de justification. Ne jamais résoudre les crates `proton-*` de crates.io.
2. Module `crypto` (seul importateur de `proton_rpgp`) : types `LockedPrivateKey`,
   `UnlockedPrivateKey` (sans `Debug` révélateur), `PublicKey`, `ArmoredMessage`, `Signature`,
   `VerificationResult` (enum explicite) ; opérations : déverrouiller une clé par phrase secrète,
   déchiffrer un message armuré, vérifier une signature détachée (à l'heure serveur ±60 s).
3. Module `account` : `GET core/v4/addresses` ; déverrouillage des clés utilisateur par le mot de
   passe de clés (toutes les clés utilisateur sont essayées ; échecs listés, pas fatals s'il en reste
   une primaire), puis des clés d'adresse (jeton chiffré par une clé utilisateur et signature vérifiée ;
   clé héritée sans jeton : directement par le mot de passe de clés). Adresse primaire = première
   adresse active ; clé primaire = première clé active de l'adresse.
4. Faux serveur : routes `core/v4/addresses` ; la fabrique de comptes génère un compte de test
   (clé utilisateur, adresse, jeton, signature) **directement avec `proton-rpgp`**, indépendamment de
   notre module `crypto`.
5. Copier dans `crates/proton/tests/fixtures/` les vecteurs nécessaires (clé utilisateur verrouillée
   et clé d'adresse avec jeton de `proton-crypto-account/tests/keys.rs`, vecteurs bcrypt de
   `proton-srp/tests/pmhash.rs`), avec un `README.md` qui cite source, commit et licence MIT.

## Critères d'acceptation

- Les vecteurs officiels se déverrouillent ; un mauvais mot de passe de clés donne une erreur typée
  « mot de passe de clés incorrect », pas une panique.
- Dérivation bcrypt du mot de passe de clés conforme aux vecteurs de `pmhash.rs` (préparé pour la
  connexion SRP du ticket 020).
- Contre le faux serveur : `whoami` affiche le nombre de clés déverrouillées.
- Aucun secret dans les sorties `Debug` (test).
- Essai réel `live_keys.rs` (`#[ignore]`) : déverrouille les clés de Louis et n'imprime que des
  comptes (« user keys: N unlocked, address keys: M unlocked »). Lancé une fois, résultat consigné.
- `./gate.sh` vert.

## Fichiers concernés

`crates/proton/Cargo.toml`, `crates/proton/src/{crypto.rs,account.rs}`,
`crates/proton/tests/{fixtures/,live_keys.rs}`, `crates/fake-proton/src/`, `Cargo.lock`.

## Hors périmètre

Clés de partage et de nœuds (003), SRP (020).

## Hérité du ticket 001

- `core/v4/addresses` est déjà dans la liste blanche (`api::ALLOWED_ROUTES`) ; ajouter une
  constante `Route::ADDRESSES` comme `Route::USERS`.
- Le mot de passe de clés est déjà décodé (base64 standard canonique) dans
  `session::KeyPassphrase` (`expose()` en `pub(crate)`), effacé à la libération.
- `account::fetch_user_info` ne lit que `Name`/`Email`/`UsedSpace`/`MaxSpace` : y ajouter `Keys`.
- L'heure serveur est disponible par `ApiClient::server_time()` (max des en-têtes `Date`).
- Le faux serveur sert un seul compte (`FakeUser`) ; l'étendre aux clés et adresses.
