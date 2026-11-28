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
