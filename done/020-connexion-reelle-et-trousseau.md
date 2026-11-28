# 020 — Connexion réelle (SRP, TOTP, deux mots de passe) et Secret Service

Depends on: 018

## Objectif

`pdrive login` connecte Louis comme le font les clients officiels (SRP + TOTP + second mot de passe
le cas échéant), sans jamais stocker de mot de passe ; la session et le mot de passe de clés vont
dans le Secret Service ; `pdrive logout` révoque la session. Le démon lit la session dans le
trousseau.

## Contexte

- `ARCHITECTURE.md` § 4.2, 4.3, 13.
- Note 04 : § 3 (séquence SRP implémentable), § 4 (2FA), § 5 (mode deux mots de passe, sels, route
  verrouillée), § 6, § 7, § 10 (vérification humaine 9001 : URL, rejeu avec deux en-têtes), § 12
  (vecteurs SRP), « Recommandation pour un client tiers ».
- Note 06 § 1.5 (`proton-srp` : client, vérification du modulus, côté serveur `ServerInteraction`,
  exemple `srp_round_trip.rs`), § 6 (modulus réellement signé).
- Note 08 § 1 (faux serveur Go : ne pas le reprendre tel quel).

## Travail

1. `pdrive-proton::account::login` : machine à états typée
   `Start → (HumanVerification) → (SecondFactor) → (MailboxPassword) → Unlocked`, versions de
   hachage 3 et 4, modulus et `ServerProof` toujours vérifiés, TOTP, sels pendant la fenêtre de
   connexion, dérivation et déverrouillage (ticket 002), contrôle du scope `drive`. FIDO2 seul :
   erreur claire. Aucun rejeu automatique.
2. Faux serveur : `auth/v4/info`, `auth/v4`, `auth/v4/2fa`, `core/v4/keys/salts` (refusé hors
   fenêtre), `DELETE auth/v4`, avec `proton-srp` côté serveur et le modulus signé de ses tests ;
   comptes à un et à deux mots de passe, avec et sans TOTP ; injection de 9001 et de 8002.
3. Adaptateur `SecretServiceStore` (Secret Service par D-Bus, synchrone) ; tests contre un
   gnome-keyring **privé** lancé dans un `dbus-run-session` temporaire si possible (sinon test
   `#[ignore]` documenté) — jamais contre le trousseau réel de Louis.
4. CLI `pdrive login` (avertissement « application tierce », nom d'utilisateur, mot de passe sans
   écho, code TOTP, second mot de passe ; 9001 : affiche l'URL, attend Entrée, rejoue une fois),
   `pdrive logout`. Le démon refuse `login` s'il tient une session (ou recharge après).

## Critères d'acceptation

- Contre le faux serveur : connexion réussie dans les quatre combinaisons (1/2 mots de passe ×
  avec/sans TOTP) ; mauvais mot de passe, mauvais code, mauvais second mot de passe → erreurs
  typées, pas de rejeu ; modulus à signature invalide → refus ; `ServerProof` faux → refus ; 9001 →
  URL affichée puis rejeu avec en-têtes.
- Aucun mot de passe ni jeton dans une sortie, un journal ou un fichier (test).
- **Pas d'essai réel de connexion SRP cette nuit** (interdit par le brief) : la procédure est écrite
  pour Louis dans le ticket 024. `./gate.sh` vert.

## Fichiers concernés

`crates/proton/src/{account.rs,srp.rs,session.rs}`, `crates/fake-proton/src/auth.rs`,
`crates/pdrive/src/{secret_store.rs,cli.rs}`.

## Hérité du ticket 002

- Dérivation prête et vérifiée sur les vecteurs de `proton-srp/tests/pmhash.rs` :
  `crypto::derive_key_passphrase(&KeyPassword, &KeySalt) -> KeyPassphrase` (31 derniers caractères
  de bcrypt `$2y$10$`), `KeySalt::from_base64` (16 octets exigés). Le SRP doit vivre dans
  `crypto` (seul importateur de `proton_srp`), pas dans un `srp.rs` à part.
- Validation du mot de passe de clés : `account::unlock_account_keys` rend
  `UnlockKeyChainError::WrongKeyPassphrase` si la clé utilisateur primaire refuse la phrase : c'est
  le signal « second mot de passe erroné, redemander » (note 04 § 5.1).
- Sel par clé : associer le sel à l'`ID` de la clé utilisateur primaire (`LockedUserKey::id()`),
  jamais « le premier de la liste ».

## Hérité du ticket 005

- Les commandes d'écriture de diagnostic (`pdrive mkdir`, `mv`, `rm`) sont confinées au dossier de
  test `proton-drive-linux-tests/` parce que la seule connexion possible aujourd'hui est la session
  importée, réservée aux essais (`pdrive/src/lib.rs`, `sandboxed`). Avec la vraie connexion
  (trousseau), décider : `Sandbox::Unrestricted` pour une session du trousseau, `TestFolder` pour
  une session importée — et le tester.

## Hérité du ticket 008

- La session porte désormais le `ClientUID` de ce poste (`Session::new(…, client_uid)`,
  `session.rs`) : le `SecretServiceStore` doit le stocker avec le reste (dans le JSON du secret),
  et **`pdrive login` doit reprendre celui de la session précédente du même compte** s'il en
  existe une (élément du trousseau existant), au lieu d'en tirer un neuf : sinon les brouillons
  laissés avant la reconnexion ne sont plus reconnus comme les nôtres et bloquent leur nom (bug
  B287 de narrrl). Un neuf (`ClientUid::generate`) seulement pour une toute première connexion.
- Le fichier de session importée gagne `pdrive_client_uid` à sa première ouverture ; un
  `pdrive login --import-session` éventuel le reprend tel quel.

## Notes d'implémentation

### Fait

- **SRP dans `crypto`** (seul importateur de `proton_srp`) : `LoginPassword`, `SrpVersion::{V3,
  V4}`, `SrpChallenge`, `srp_proofs` (`SRPAuth::with_pgp` : signature du modulus par la clé de
  Proton incluse dans `proton-srp`, taille, primalité, éphémère serveur ; aucune option pour les
  désactiver), `SrpProofs::server_proof_matches` (décodée, comparée en temps constant). Tests
  unitaires contre le côté serveur de `proton-srp` (aller-retour, mot de passe faux, modulus
  altéré, preuve serveur fausse ou mal formée).
- **Machine à états** `pdrive_proton::account::login` (`crates/proton/src/account/login.rs`) :
  `start → Started::{HumanVerification, Authenticated(Next)}`, `Next::{SecondFactor,
  SecondPassword, SignedIn}`, `VerificationNeeded::retry` (le seul rejeu ; un second 9001 →
  `ChallengedAgain`), `SignedIn::into_session(client_uid)`, `logout` (`Revoked`/`AlreadyGone`).
  Erreurs dédiées par étape (`StartLoginError`, `RetryLoginError`, `SecondFactorError`,
  `SecondPasswordError`, `OpenAccountError`, `LogoutError`). Tout échec après `auth/v4` révoque la
  demi-session ; `ServerProof` faux → rien de plus n'est envoyé avec ces jetons. Sels, utilisateur
  et adresses lus dès la portée complète, avant le second mot de passe ; sel par l'`ID` de la clé
  primaire (`primary_user_key`, partagé avec le déverrouillage) ; scope `drive` exigé.
- **HTTP** : `Auth::Anonymous(Option<&HumanVerificationProof>)` ; `ApiFailure::human_verification`
  (jeton, méthodes, `WebUrl` gardée seulement si `https://…proton.me/…` imprimable, sinon page
  `verify.proton.me` construite) ; les en-têtes vont sur la seule requête refusée. Constantes de
  routes `AUTH_INFO`, `AUTH`, `AUTH_2FA`, `LOGOUT`, `KEY_SALTS` (déjà dans la liste blanche).
  `account.rs` : lecture des corps de `users`/`addresses` séparée des requêtes (`read_user_info`,
  `read_addresses`), pour que la connexion n'ait pas besoin d'un `AuthenticatedClient`.
- **Faux serveur** (`crates/fake-proton/src/auth.rs`, + `proton-srp` en dépendance) : `info`,
  `auth`, `2fa`, `keys/salts` (403 hors fenêtre), `DELETE auth/v4` ; `FakeLogin` (un/deux mots de
  passe, TOTP, clé de sécurité seule, versions 2/3/4, `key_passphrase()` pour verrouiller les clés
  du compte) ; injections : modulus altéré, `ServerProof` faux, 8002, 9001 (résolu ou non, avec ou
  sans `WebUrl`, sur `info` ou `auth`) ; session en attente du second facteur limitée (403 avec
  `MissingScopes` ailleurs).
- **`SecretServiceStore`** (`crates/pdrive/src/secret_store.rs`, `dbus-secret-service` 4.2
  synchrone, transport DH) : un élément `{application: pdrive, account}`, JSON de la session avec
  le `ClientUID` ; mis à jour en place à chaque rafraîchissement ; verrou
  `$XDG_STATE_HOME/pdrive/session.lock` ; `Prompting::Allowed` (CLI) / `Never` (démon) ; garde
  `SecretServiceAccess` (jamais le trousseau dans les tests en processus, ni contre un faux serveur
  sans `PDRIVE_TEST_KEYRING_BUS` = `DBUS_SESSION_BUS_ADDRESS`).
- **CLI** (`crates/pdrive/src/login.rs`) : `pdrive login [--username]` (avertissement, questions
  sans écho par `rustix::termios`, 9001 : URL, Entrée, un rejeu), `pdrive logout`. Même compte :
  `ClientUID` repris (B287) et session remplacée révoquée ; autre compte : refus. Toutes les
  commandes sans `--session-file` prennent la session du trousseau.
- **Bac à sable selon l'origine** (hérité du ticket 005) : `Reach::{Everywhere, TestFolder}` dans
  `lib.rs` ; session importée → `TestFolder` (inchangé, mêmes messages), session du trousseau →
  `Sandbox::Unrestricted` (`mkdir /Projects`, `init --remote /` testés).
- **Démon** : `pdrive daemon` sans `--session-file` lit le trousseau sans jamais ouvrir de boîte de
  dialogue ; déconnecté, il attend que l'élément change sans tenir le verrou (donc `pdrive login`
  passe, puis le démon reprend tout seul) ; connecté, il tient le verrou (`login` refusé).
  Trousseau verrouillé ou injoignable → `Needs attention`, nouvel essai une minute plus tard.
- **Défaut trouvé et corrigé en route** : un rafraîchissement dont la sauvegarde échouait
  (trousseau verrouillé entre-temps) faisait lâcher le client par le démon, et avec lui la seule
  copie de la session (le jeton précédent est consommé). `AuthenticatedClient::has_unsaved_session`
  / `save_pending` ; le démon garde le client et retente la sauvegarde toutes les minutes
  (`keep_until_saved`). Régression évitée aussi : un fichier de session absent reste « déconnecté,
  attendre qu'il change » (test du démon existant).

### Tests

- `crates/proton/tests/login.rs` (11) : les quatre combinaisons 1/2 mots de passe × avec/sans
  TOTP, session utilisable ensuite, sels lus une fois, mot de passe jamais dans un corps de requête ;
  version 3 acceptée, 2 refusée avant toute preuve ; mauvais mot de passe (naturel et 8002 injecté)
  → `WrongPassword`, une seule requête `auth/v4`, aucune session ouverte ; mauvais code et mauvais
  second mot de passe → erreurs typées, demi-session révoquée ; modulus altéré → refus avant
  `auth/v4` ; `ServerProof` faux → refus, dernière requête = `auth/v4` ; clé de sécurité seule ;
  9001 sur `auth` et sur `info` → page, rejeu unique avec les deux en-têtes sur la requête refusée
  seulement ; 9001 non résolu → `ChallengedAgain` après exactement deux `auth/v4` ; `logout`.
- `crates/pdrive/tests/login.rs` (7), **binaire contre un trousseau privé** (`dbus-daemon` avec une
  configuration sans service activable + `gnome-keyring-daemon --unlock` dans un dossier
  temporaire) : login TOTP, `whoami`, deux rafraîchissements successifs (le second ne marche
  qu'avec les jetons sauvés par le premier, et le trousseau a le dernier), `mkdir` à la racine,
  reconnexion (même `ClientUID`, ancienne session fermée, un seul élément), `logout`, « Not signed
  in » ; deux mots de passe ; trois mauvaises réponses (une `auth/v4` par essai, rien gardé) ;
  9001 par la CLI ; login refusé pendant qu'un autre `pdrive login` tient le verrou ; trousseau
  refusé contre un faux serveur sans bus privé (aucune requête) ; démon avec la session du
  trousseau (synchronise tout « Mes fichiers », refuse un login pendant qu'il tourne, puis
  déconnecté attend et reprend la session d'un nouveau `login`, envoie un fichier). Sorties, journal
  du démon, fichiers du dossier personnel de test **et du trousseau privé** : ni mot de passe ni
  jeton.
- `crates/proton/tests/session.rs` : `has_unsaved_session` / `save_pending`. Tests existants mis à
  jour (sans en affaiblir) : « whoami sans session » vérifie maintenant que le trousseau est
  utilisé et refusé dans un test (unitaire) ou injoignable (binaire).

### Choix

- `dbus-secret-service` directement plutôt que `keyring-core` + magasin (un seul magasin, une seule
  plateforme) ; `rpassword` refusé (`rustix::termios` déjà là). `ARCHITECTURE.md` § 2 mis à jour.
- Pas de session non authentifiée préalable (`POST auth/v4/sessions`) : go-proton-api et les modules
  du SDK s'en passent ; route hors liste blanche, à ajouter si le vrai serveur l'exige (noté pour
  le ticket 024).
- Mauvais code ou mauvais second mot de passe : fin de la connexion (session révoquée), pas de
  nouvelle question dans le même processus — l'utilisateur relance `pdrive login`.
- Login dans `account/login.rs` (et non `srp.rs`/`account.rs` du ticket) : le SRP vit dans
  `crypto` comme l'exigeait le ticket 002 ; la machine à états est un module de `account`.

### Limites connues

- **Aucun essai réel** (interdit cette nuit) : la procédure de la première vraie connexion est
  écrite dans `todo/024-…` (« Hérité du ticket 020 »), avec ce qui peut différer du faux serveur
  (scope `drive`, statut exact de 8002, nom du scope avant 2FA, session non authentifiée).
- Un Ctrl-C pendant une question sans écho laisse le terminal sans écho (`reset` le rétablit) ;
  la plupart des shells restaurent d'eux-mêmes.
- FIDO2, SSO, comptes sans sel ou à mot de passe temporaire : refus explicite. Connexion par le
  navigateur (fork) non faite (note 04 § 8).
- **Écriture hors du dépôt par erreur** : un premier passage de la gate a créé
  `~/.local/state/pdrive/session.lock` (fichier vide) parce qu'un test du binaire tournait avec le
  vrai `HOME`. Corrigé (les tests du binaire ont un `HOME` impossible à créer et un bus inexistant
  par défaut) ; l'effacement hors du dépôt m'a été refusé : le fichier reste, inoffensif, et c'est
  le chemin même du verrou en production. Le trousseau réel n'a jamais été atteint (bus inexistant
  dans ce test).
