# 003 — Lecture du Drive : partage « Mes fichiers », nœuds, noms, xattr, `pdrive ls`

Depends on: 002

## Objectif

`pdrive ls [/chemin]` liste un dossier de « Mes fichiers » : nom déchiffré, type, taille réelle,
date de modification, SHA-1 du contenu (depuis les attributs étendus), `RevisionID` actif, état des
signatures. Aucun contenu de fichier n'est téléchargé.

## Contexte

- `ARCHITECTURE.md` § 4.4, 4.5.
- Note 02 : § 4 (hiérarchie de clés), § 5 (amorçage `GET drive/v2/shares/my-files`), § 6 (lecture :
  `folders/{id}/children` puis `POST drive/v2/volumes/{v}/links` par lots), § 7 (noms et `Hash`),
  § 8 (xattr), § 10 (UID), § 12 (codes d'erreur), § 14 (divergences entre SDK).
- Note 12 § 4.1 (B212 : nœud indéchiffrable omis → lu comme supprimé ; à ne jamais reproduire),
  § 4.3 (taille chiffrée vs réelle, lots de 150 au plus).

## Travail

1. Types de domaine : `VolumeId`, `ShareId`, `LinkId`, `RevisionId`, `NodeName` (UTF-8),
   `NameHash`, `Sha1Digest`, `NodeKind { File, Folder }`, `NodeState { Active, Trashed, Draft }`,
   `RemoteNode { link_id, parent, name: Result<NodeName, NameError>, kind, state, revision, size,
   sha1, mtime, signature: VerificationResult }`.
2. Amorçage : `GET drive/v2/shares/my-files` → volume, partage (clé de partage déverrouillée par la
   clé d'adresse), nœud racine (clé de nœud). 2501 → erreur explicite « pas de volume Drive »
   (**ne pas créer** de volume).
3. Listing d'un dossier : toutes les pages d'IDs (tout ou rien : une page en échec fait échouer le
   listing entier), métadonnées par lots de ≤ 100, déchiffrement de la clé de chaque nœud (chaîne
   parent → enfant), du nom, des xattr. **Un nœud indéchiffrable est rendu avec son erreur, jamais
   omis.** Les signatures invalides sont signalées, pas bloquantes.
4. Résolution d'un chemin d'affichage (`/a/b`) par listings successifs (comparaison exacte des noms).
5. Fonction `name_hash(hash_key_du_parent, nom)` = HMAC-SHA256 hexadécimal minuscule (servira aux
   écritures).
6. Faux serveur : routes `drive/v2/shares/my-files`, `folders/{id}/children` (pagination
   `AnchorID`), `drive/v2/volumes/{v}/links` ; la fabrique de comptes sait créer un arbre chiffré
   (dossiers, fichiers avec xattr) directement avec `proton-rpgp`, y compris un nœud dont le nom est
   corrompu.
7. `pdrive ls [--long] [/chemin]`.

## Critères d'acceptation

- Contre le faux serveur : un arbre de test de 3 niveaux est listé avec les bons noms, tailles,
  mtimes, SHA-1 ; pagination sur > 1 page d'enfants ; > 100 enfants (plusieurs lots) ; le nœud au
  nom corrompu apparaît avec une erreur, n'est pas omis ; une page en 503 permanent fait échouer le
  listing (pas de listing partiel).
- `name_hash` vérifié sur un vecteur calculé indépendamment (implémentation de référence JS ou
  donnée de test documentée).
- `pdrive ls` de bout en bout (binaire + faux serveur).
- `./gate.sh` vert.

## Fichiers concernés

`crates/proton/src/{drive.rs,crypto.rs,ids.rs}`, `crates/fake-proton/src/`,
`crates/pdrive/src/`, `crates/pdrive/tests/`.

## Hors périmètre

Écritures, téléchargement, événements. L'essai réel de cette couche est le ticket 004.

## Hérité du ticket 001

- La liste blanche des routes est **exacte** (`api::ALLOWED_ROUTES`, ARCHITECTURE § 4.1) : ajouter
  ici chaque route Drive lue, avec un motif `{id}` qui n'accepte qu'un segment d'identifiant opaque
  (`[A-Za-z0-9_=-]+`), et les paramètres de requête (`Page`, `PageSize`, `AnchorID`…) par un
  champ typé du `Route`, jamais par concaténation libre. Tests : un `{id}` contenant `/`, `..`,
  `?` ou vide est refusé.
- Seuls les GET sont rejoués aujourd'hui : `POST drive/v2/volumes/{v}/links` (lecture par lots)
  doit être marqué explicitement « sans effet, rejouable ».
- Poser ici le limiteur global de débit (seau à jetons, ARCHITECTURE § 4.1), avant les listings
  par lots : il n'existe pas encore.

## Hérité du ticket 002

- `account::unlock_account_keys(&client, &user.keys)` rend `AccountKeys` : clés utilisateur
  déverrouillées (primaire en tête), adresses triées par `Order`, **désactivées comprises** (les
  anciens partages restent chiffrés vers elles), chacune avec ses clés déverrouillées
  (`UnlockedAddress::keys()`) et sa clé de signature (`primary_key()` : première clé active, `None`
  si elle n'a pas pu être déverrouillée — on ne signe jamais avec une autre). Clé de partage :
  phrase secrète déchiffrée par les clés de **l'adresse du partage** (retrouvée par `AddressId`),
  signature vérifiée avec les clés publiques de `creatorEmail` (note 04 § 6.3).
- `crypto` fournit déjà `LockedPrivateKey::unlock(&[u8])`, `decrypt_message(&ArmoredMessage,
  &[&UnlockedPrivateKey]) -> Plaintext` (effacé à la libération) et `verify_detached(données,
  &DetachedSignature, &[&PublicKey], ServerTime) -> VerificationResult` (heure serveur + 60 s,
  comme les SDK) ; les constructeurs `from_armored` sont `pub(crate)`. Une clé de nœud se
  déverrouille avec ces briques. Le profil est `DEFAULT_PROFILE` ; le chiffrement AEAD des
  nouveaux fichiers viendra au ticket 007.
- Non traité : les `Flags` des clés d'adresse (bit 1 « non compromise » pour vérifier, bit 2
  « non obsolète » pour chiffrer) ; à lire si un partage en dépend.
- Faux serveur : `FakeUser::generated(nom, adresse, mot_de_passe_de_clés)` et les fabriques
  `fake_proton::{user_key, address_key, legacy_address_key}`, directement sur `proton_rpgp` ;
  `KeyMaterial` est la clé déverrouillée à réutiliser pour chiffrer une clé de partage.

## Notes d'implémentation

Fait (28/11) :

- **Identifiants** (`crates/proton/src/ids.rs`) : `VolumeId`, `ShareId`, `LinkId`, `RevisionId`,
  validés dès la désérialisation (`[A-Za-z0-9_=-]{1,256}`) : un identifiant piégé renvoyé par le
  serveur ne peut jamais devenir un chemin de requête.
- **Liste blanche à motifs** (`api.rs`) : `{id}` = un segment d'identifiant opaque ; paramètres de
  requête typés (`QueryName::AnchorId`, autorisés route par route, valeur opaque, `=` encodé
  `%3D`, répétition refusée) ; chaque route porte son `Effect` (`ReadOnly`/`Writes`), qui décide du
  rejeu : `POST volumes/{id}/links` est la seule écriture HTTP marquée sans effet. Tests : `{id}`
  vide, `..`, `/`, `?`, `%2F`, segment en trop ou en moins, méthode différente.
- **Limiteur global** (GCRA, 10 requêtes/s, rafales de 20, chaque tentative comptée), testé comme
  fonction pure sur des `Instant` explicites.
- **Crypto** (`crypto.rs`) : `decrypt_and_verify` (signature intégrée), `unlock_with_encrypted_passphrase`
  (séquence S-KEY, phrase secrète UTF-8 stricte, signature rendue à côté de la clé, jamais
  bloquante), `NameHashKey` (effacée à la libération), `name_hash` (HMAC-SHA256 hexadécimal
  minuscule ; vérifié sur les deux vecteurs du SDK JS **recalculés indépendamment** avec le module
  `hmac` de Python, plus un nom non ASCII).
- **Drive** (`drive.rs`) : types du ticket (`NodeName`, `NodeKind`, `NodeState`, `Sha1Digest`,
  `ModificationTime`, `Attributes`, `Signatures`, `RemoteNode`…), `open_my_files` (2501 → « pas de
  volume Drive », aucun volume créé), `list_folder`, `resolve_path`, `DisplayPath`, lecture des
  xattr aussi tolérante que le SDK JS (champ mal typé = inconnu), dates RFC 3339 des deux SDK
  (`Z`, `+01:00`, `+0100`, 0 à 9+ décimales). Arithmétique calendaire partagée dans `time.rs`
  (le parseur de l'en-tête `Date` l'utilise aussi).
- **Faux serveur** : `DriveBuilder` (partage, racine `root`, dossiers, fichiers avec xattr
  compressés et signés, brouillons, dégâts `UndecryptableName` / `NameSignedByStranger` /
  `UndecryptableNodeKey`), tout fait avec `proton_rpgp` et son propre HMAC ; routes `my-files`,
  `children` (pagination `AnchorID`, taille de page réglable), `links` (lots ≤ 100, IDs inconnus
  omis) ; pannes permanentes ciblées (`fail_matching`) ; `omit_from_batches` (nœud supprimé entre
  le listing et le lot) ; `FakeUser::generated_with_address_key`.
- **CLI** : `pdrive ls [--long] [--session-file] [/chemin]` ; `whoami` et `ls` partagent
  l'ouverture de session et le déverrouillage.

Critères d'acceptation, et les tests qui les prouvent :

- arbre de 3 niveaux (noms, tailles, dates, SHA-1, révision, signatures) :
  `a_three_level_tree_lists_with_names_sizes_times_and_digests` ;
- plusieurs pages d'enfants : `every_page_of_children_is_read` (23 enfants, pages de 5) ;
- plus de 100 enfants : `more_than_a_batch_of_children_is_read_in_several_batches` (lots de 100
  puis 30) ;
- nœud au nom corrompu rendu avec son erreur, pas omis :
  `a_node_that_cannot_be_decrypted_is_listed_with_its_error` (et clé indéchiffrable, signature
  d'un inconnu), `ls_lists_the_root_of_my_files` côté binaire ;
- page en 503 permanent → aucun listing partiel : `a_page_that_keeps_failing_fails_the_whole_listing`
  (aucun lot n'est même demandé), `a_failing_batch_fails_the_whole_listing`,
  `a_node_missing_from_its_batch_fails_the_listing_instead_of_vanishing` ;
- `name_hash` : `name_hash_matches_independent_vectors` ;
- `pdrive ls` de bout en bout : `crates/pdrive/tests/cli.rs` (`ls_*`, 5 tests) ;
- `./gate.sh` vert.

Choix :

- **Plus strict que les SDK** : tout écart (ID absent de son lot, nœud déplacé entre les deux
  appels, pagination incohérente, type ou état inconnu) fait échouer le listing entier plutôt
  que de rendre une liste trouée ; l'appelant réessaie. C'est le pendant distant de la règle
  « observation incomplète → rien n'est déduit ».
- La racine est décodée depuis la réponse `my-files` elle-même (comme le SDK C#), sans second
  appel.
- Signatures : tolérances de date du SDK JS reprises ; clés de vérification limitées aux adresses
  du compte (un collaborateur → `NoKey`, signalé).
- `jiff` abandonné au profit d'un parseur RFC 3339 maison (ARCHITECTURE § 2 mis à jour).
- Dépendances optimisées en `dev`/test (`[profile.dev.package."*"] opt-level = 2`) : 28 s → 0,5 s
  pour les tests Drive ; ARCHITECTURE § 2.
- `ls` court : nœuds actifs seulement ; `--long` montre aussi brouillons et corbeille. Une entrée
  indéchiffrable sort quand même (`<name cannot be decrypted>`), expliquée sur stderr, code 0
  (le listing est complet).

Limites connues :

- Pas d'essai réel dans ce ticket : c'est le ticket 004 (hypothèses à vérifier listées dans sa
  section « Hérité du ticket 003 »).
- `ContentKeyPacket` non lu et clé des fichiers non conservée (ticket 006) ; clés de session du
  nom et de la phrase secrète non conservées (ticket 005) ; unicité des `Hash` non imposée par le
  faux serveur (ticket 005).
- `resolve_path` relit chaque dossier du chemin (pas de cache) : suffisant pour un outil de
  diagnostic ; le démon travaillera sur son miroir.

ARCHITECTURE.md mis à jour (§ 2, § 4.1, § 4.5, § 11) ; tickets 004, 005 et 006 complétés d'une
section « Hérité du ticket 003 ».
