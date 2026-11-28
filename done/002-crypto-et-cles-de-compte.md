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

## Notes d'implémentation

### Fait

- Dépendances `proton-rpgp` 0.10.0 et `proton-srp` 0.9.0 en git épinglé (`rev = 3f28b875…`),
  justifiées dans `crates/proton/Cargo.toml`. Inquiétude levée : bien que les manifestes du dépôt
  citent `registry = "proton"`, ces deux crates n'ont aucune dépendance interne à Proton et
  se résolvent et compilent sans déclarer le registre (aucune crate `proton-*` de crates.io dans
  `Cargo.lock`).
- `pdrive-proton::crypto` (seul importateur de `proton_rpgp`/`proton_srp` dans le code livré) :
  `LockedPrivateKey`, `UnlockedPrivateKey`, `PublicKey`, `ArmoredMessage`, `DetachedSignature`,
  `Plaintext` (zeroize), `VerificationResult { Valid, Invalid, NotSigned, NoKey }`,
  `UnlockKeyError { Malformed, WrongPassphrase, NotLocked, Inconsistent, Other }` ; opérations
  `LockedPrivateKey::unlock` (contrôle public/secret de rPGP, `KeyLock::Expected`),
  `decrypt_message`, `verify_detached` (heure serveur + 60 s) ; `KeySalt`, `KeyPassword`,
  `derive_key_passphrase` (bcrypt, 31 derniers caractères) pour le ticket 020. Tous les `Debug`
  sont expurgés.
- `pdrive-proton::account` : `fetch_user_info` lit `Keys` (`LockedUserKey` : id, rôle, état) ;
  `unlock_account_keys(client, &keys)` fait `GET core/v4/addresses` (constante
  `Route::ADDRESSES`) puis la chaîne pure `unlock_key_chain` décrite en ARCHITECTURE § 4.4 bis ;
  rend `AccountKeys` (clés utilisateur, adresses avec clés et clé de signature, échecs typés
  `KeyUnlockFailure`). `AuthenticatedClient::key_passphrase()` (`pub(crate)`) donne la phrase de
  la session vivante.
- `pdrive whoami` ajoute `Keys unlocked: 1 user key, 1 address key` et `Signing address: <adresse>`
  (ou la raison de son absence) ; échecs non fatals en avertissement sur stderr (identifiant de
  clé et raison) ; mot de passe de clés faux → message dédié, code 1.
- `fake-proton` : `core/v4/users` sert les clés, nouvelle route `core/v4/addresses` ; module
  `keys` : `FakeUser::generated`, `user_key`, `address_key` (jeton aléatoire de 64 hexadécimaux
  chiffré vers une clé, signé par une autre au choix), `legacy_address_key`, tous directement sur
  `proton_rpgp`.
- Vecteurs officiels copiés dans `crates/proton/tests/fixtures/` (JSON + `README.md` avec source,
  lignes, commit ; licence MIT recopiée).
- Tests : unitaires sur les vecteurs (bcrypt × 3, clé salée bonne/mauvaise phrase, jeton +
  signature + clé d'adresse, clé héritée, résultats de signature dont heure serveur antérieure à
  la signature, entrées malformées, `Debug`) ; intégration contre le faux serveur
  (`tests/account.rs` : compte neuf, mauvaise phrase, jeton signé par une clé étrangère → `NoKey`,
  signature d'un autre jeton → `Invalid`, jeton pour une autre clé, clés héritées et tri par
  `Order` avec adresse désactivée, `Debug`) ; binaire (`whoami` complet, mauvaise phrase sans
  secret affiché).

### Choix

- Les opérations sur octets bruts (`unlock(&[u8])`, `Plaintext::expose`) restent `pub(crate)` :
  les tests des vecteurs sont donc des tests unitaires qui incluent les fixtures par
  `include_str!`, plutôt qu'une API publique qui exposerait des secrets.
- Mauvaise phrase = `KeyOperationError::Unlock` de rPGP (échec du retrait de la protection S2K) ;
  rPGP ne distingue pas plus finement.
- Primaire utilisateur = première active marquée `Primary` (sinon première active) ; clés
  inactives jamais essayées (note 04 § 6.1), là où `proton-crypto-account` les essaie : la
  documentation de l'API fait foi.
- Pas d'heure serveur connue → erreur `NoServerTime` plutôt que l'horloge locale.
- `CLAUDE.md` précise que `fake-proton` importe aussi `proton_rpgp` (ce que le ticket demandait).

### Limites connues

- `Flags` des clés d'adresse non lus (clé compromise ou obsolète) ; noté pour le ticket 003.
- Clés v6 non distinguées (`proton-crypto-account` les écarte comme clé primaire, « mail
  seulement ») ; aucun compte réel concerné à ce jour.
- Les messages `Other`/`DecryptMessageError` recopient le texte de rPGP (identifiants de clé
  publics, jamais de clair).

### Essai réel (28/11, une seule exécution)

`cargo --config 'env.PDRIVE_LIVE_SESSION="…/live-session.json"' test -p pdrive-proton --test
live_keys -- --ignored --test-threads=1 --nocapture`, 3,2 s :
`user keys: 1 unlocked (2 listed, 0 failed), address keys: 5 unlocked over 5 addresses (0 failed),
signing key: yes, refreshes: 0`. La seconde clé utilisateur listée est inactive, donc
volontairement non essayée. Seules routes appelées : `GET core/v4/users`,
`GET core/v4/addresses`. Ni 9001, ni 429, ni rafraîchissement.
