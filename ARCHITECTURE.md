# ARCHITECTURE.md — `pdrive`, client de synchronisation Proton Drive pour Linux

Document de référence du projet. Écrit pendant la phase 0 (nuit du 27 au 28 novembre 2026) à partir
de `BRIEF.md` et de la recherche (`RESEARCH.md`, `docs/recherche/`). Tout ticket qui change une
décision ci-dessous met ce document à jour dans le même commit.

Les autres documents (ticket 024) : `README.md` (la page d'accueil), `docs/USER_GUIDE.md` (le guide
d'utilisation), `docs/premier-essai.md` (la procédure du premier essai réel de Louis),
`docs/DEVELOPER_GUIDE.md` (carte du code, tests, déploiement ; il renvoie ici pour les
décisions), `CHANGELOG.md`. Ce document reste la référence des décisions et des algorithmes.

Nom du produit : **`pdrive`** (binaire unique : démon + CLI). Le nom ne contient pas « Proton » : le
SDK interdit aux applications tierces d'utiliser la marque (`refs/sdk/README.md`). L'aide et toute
invite d'identifiants affichent : *« pdrive est une application tierce, non prise en charge par
Proton. »*

---

## 1. Ce qu'on construit

Un démon `systemd --user` qui garde **un dossier local ordinaire** (`~/ProtonDrive` chez Louis,
choisi par `pdrive init --local`) synchronisé dans les deux sens avec **un dossier de « Mes
fichiers »** (la racine par défaut), comme
le client Dropbox : détection locale en direct (inotify), détection distante par les événements Drive,
copies de conflit sans perte, suppressions vers les corbeilles, reprise après coupure, veille, crash.
Une CLI (`pdrive status`, `filestatus`, `exclude`, `start`/`stop`, `login`…) parle au démon par un
socket Unix ; `pdrive status --json --follow` alimente un greffon de la barre Omarchy (Quickshell).

Principes directeurs, dans l'ordre où ils tranchent les conflits :

1. **Aucune perte ni corruption de données.** Dans le doute, on attend, on ne détruit pas. Toute
   suppression va dans une corbeille (Proton ou XDG). Toute écriture locale est atomique.
2. **Format exactement celui des clients officiels** (crypto déléguée aux crates de Proton).
3. **Sécurité des secrets** : aucun mot de passe stocké ; session et mot de passe de clés dans le
   Secret Service.
4. **Simplicité** : synchrone, threads et canaux de la bibliothèque standard, un seul binaire, pas de
   runtime embarqué, pas de configuration spéculative.
5. **Croissance par couches** : chaque ticket livre une version qui marche.

---

## 2. Langage et dépendances

**Rust stable** (édition 2024, 1.98.1 sur la machine ; plancher 1.96). Pas d'`unsafe`
(`unsafe_code = "forbid"` dans le workspace).

**Pas d'async, pas de tokio.** Le démon est un petit nombre de threads qui communiquent par
`std::sync::mpsc` ; l'HTTP est bloquant. Raisons : le parallélisme utile est faible (quelques
transferts simultanés, une boucle d'événements toutes les 30 s), le code bloquant est plus simple à
lire, à tester et à déboguer, et c'est l'esprit « parler directement au noyau » de Louis.

Dépendances retenues (chacune justifiée par un commentaire dans le `Cargo.toml` qui l'introduit ;
un ticket n'ajoute que celles dont il a besoin) :

| Crate | Où | Pourquoi |
| --- | --- | --- |
| `proton-rpgp`, `proton-srp` (git `ProtonMail/proton-crypto-rs`, `rev = "3f28b875d94da5e27743d53bab5978fec6e59239"`) | `pdrive-proton` | Crypto exacte de Proton (OpenPGP au profil Proton, AEAD/SEIPDv2, SRP). Socle de la crypto du SDK C# officiel. Voir RESEARCH § 4–5. |
| `sha2`, `sha1`, `hmac` (RustCrypto) | `pdrive-proton`, `pdrive` | SHA-256 des blocs et du manifeste, SHA-1 du contenu (digest Proton), HMAC-SHA256 des noms. |
| `base64` | `pdrive-proton` | Encodages de l'API ; mot de passe de clés du fichier de session importée. |
| `zeroize` | `pdrive-proton` | Effacement des secrets (jetons, mot de passe de clés) à la libération, sans `unsafe` chez nous ; déjà dans l'arbre via rustls. |
| `getrandom` | `pdrive-proton`, `pdrive` | Phrases secrètes aléatoires (32 octets) et identifiants ; marqueur `.pdrive/root-id` (ticket 012). |
| `serde`, `serde_json` | partout sauf `engine` | JSON de l'API, IPC, fichier de session importée. |
| `ureq` (3.x, rustls) | `pdrive-proton` | Client HTTPS bloquant, minimal ; pas de runtime. |
| `rusqlite` (0.43, `bundled`, sans fonctionnalité par défaut) | `pdrive` | Base d'état transactionnelle (WAL, `synchronous=FULL`). `bundled` : même SQLite en test et en production. |
| `rustix` | `pdrive` | Appels système sans `unsafe` : `renameat2(RENAME_EXCHANGE / RENAME_NOREPLACE)`, `SO_PEERCRED` ; inotify (`fs::inotify`, ticket 017 : plutôt que le crate `inotify`, une dépendance de moins pour la même enveloppe) et `poll(2)` (`event`). (`flock` et `fsync` de répertoire viennent de la bibliothèque standard : `File::try_lock` depuis Rust 1.89, `File::sync_all` sur un dossier ouvert.) |
| `signal-hook` (`iterator`) | `pdrive` | `SIGTERM`/`SIGINT` du démon remis à un fil (ticket 017) : installer un gestionnaire de signal demande de l'`unsafe`, interdit chez nous ; `libc` est déjà dans l'arbre. |
| `dbus-secret-service` (4.2, `crypto-rust`) | `pdrive` | Secret Service synchrone par libdbus (présente sur la machine), secret chiffré sur le bus (session Diffie-Hellman). Ticket 020 : utilisé directement plutôt que par `keyring-core` (une abstraction multiplateforme sans usage pour un seul magasin sur une seule plateforme) ; `zbus` écarté (runtime async). |
| `clap` (derive) | `pdrive` | Une quinzaine de sous-commandes, aide et erreurs cohérentes. |
| ~~`rpassword`~~ | — | Refusé au ticket 020 : l'écho est coupé par `rustix::termios` (déjà dans l'arbre), et une entrée qui n'est pas un terminal (tests) est lue telle quelle. |
| `thiserror` | partout | Moins de code répétitif pour les types d'erreur dédiés à chaque fonction. |
| `proptest` (dev) | `engine`, `pdrive` | Tests de propriétés à graine. |
| `tempfile` (dev) | `pdrive`, `pdrive-proton` | Dossiers temporaires de test. |
| `tiny_http` | `fake-proton` (tests seulement) | Serveur HTTP synchrone minimal pour le faux serveur Proton. |
| `proton-srp` | `fake-proton` (tests seulement) | Côté serveur du SRP de Proton (`ServerInteraction`) et son bcrypt (ticket 020) : la connexion du client est vérifiée contre l'algorithme réel, pas contre une copie du sien. |
| `peak_alloc` (dev) | `pdrive-proton`, `pdrive` | Allocateur global de test qui compte les octets vivants du tas et leur pic (ticket 007) : bornes mémoire des transferts mesurées en octets, déterministes ; l'écrire nous-mêmes demanderait `unsafe`. |

Refusés : `jiff` (prévu en phase 0 pour les dates RFC 3339 des attributs étendus ; le ticket 003
les lit avec une centaine de lignes d'arithmétique entière, `pdrive-proton/src/time.rs` et
`ModificationTime::parse_rfc3339`, couvertes par des tests : deux formats fixes, en UTC, ne
justifient pas une bibliothèque de dates), tokio/reqwest (async inutile), `notify` (abstraction), `trash` (la spécification XDG de la
corbeille tient en une centaine de lignes et nous voulons contrôler le cas des systèmes de fichiers
multiples), `tracing` (le démon écrit sur stderr avec les préfixes de niveau de `sd-daemon`
`<3>`/`<4>`/`<6>`/`<7>`, que journald comprend ; aucune dépendance), `sd-notify` (envoi de
`READY=1` par `UnixDatagram` de la bibliothèque standard), crates `proton-*` de crates.io
(republiés par un tiers), `proton-sdk`/`proton-drive-rs` (voir RESEARCH § 4).

**Profil de compilation.** Les dépendances sont optimisées (`opt-level = 2`) même en `dev` et en
test (`[profile.dev.package."*"]` du `Cargo.toml` racine) : la crypto non optimisée est des
dizaines de fois plus lente (déverrouillage S2K de chaque clé de nœud), un listing de 130 nœuds
passait de 28 s à 0,5 s. Nos propres crates restent non optimisées.

**Registre de Proton.** Le registre cargo officiel (`sparse+https://rust-registry.proton.me/index/`)
publie des versions plus récentes que le miroir GitHub. L'utiliser demande un
`.cargo/config.toml` (`[registries.proton] index = "…"`) que l'environnement de la phase 0 n'a pas
pu écrire. Pour basculer : créer ce fichier, remplacer `git = …, rev = …` par
`version = "=X.Y.Z", registry = "proton"`, relire le diff de `Cargo.lock`.

---

## 3. Composants

```
crates/
  engine/       pdrive-engine   Domaine pur : modèle, réconciliation, conflits, décisions sur les
                                événements distants, garde-fous, agrégation d'état. Aucune E/S,
                                aucune dépendance (hors proptest en dev).
  proton/       pdrive-proton   Adaptateur distant : seul crate qui parle à Proton.
                                  api/      HTTP, en-têtes, enveloppe d'erreurs, politique de
                                            réessai, liste blanche des routes, débit
                                  session/  jetons, rafraîchissement, stockage (port SessionStore,
                                            adaptateur fichier « session importée »)
                                  crypto/   SEUL module qui importe proton_rpgp / proton_srp ;
                                            opérations de niveau Drive avec nos propres types
                                  account/  utilisateur, adresses, déverrouillage des clés, SRP
                                  drive/    partage My files, nœuds, noms, xattr, listing,
                                            métadonnées, téléchargement, envoi, événements
                                tests/live_*.rs : essais réels #[ignore]
  fake-proton/  fake-proton     Faux serveur Proton HTTP en mémoire + fabrique de comptes de test.
                                Dépendance de test uniquement.
  pdrive/       pdrive          Application : CLI, démon, base d'état SQLite, système de fichiers
                                local (scan, inotify, écritures atomiques, corbeille XDG),
                                orchestrateur de synchronisation (ports LocalFs / RemoteDrive),
                                IPC, Secret Service, état suivi pour la barre.
```

Dépendances entre crates : `pdrive → pdrive-engine`, `pdrive → pdrive-proton`,
`pdrive-proton` et `pdrive` → `fake-proton` en `dev-dependencies` seulement. `pdrive-engine` ne
dépend de rien : il ne connaît ni Proton, ni SQLite, ni le disque.

Posé au ticket 014 dans `pdrive` : `remote.rs` (port `RemoteDrive`, erreurs qui disent quoi
faire : `Changed`/`NameTaken`/`RevisionChanged` = replanifier, `Busy`/`Unconfirmed`/`Failed` =
plus tard, `SignedOut` = tout arrêter, `Unreachable` = arrêter l'exécution, hors ligne — pour les
écritures depuis le ticket 027), `remote/proton.rs` (adaptateur sur `DriveClient`),
`remote/memory.rs` (`MemoryDrive`, double de test aux règles de Proton qui comptent : noms uniques
parmi les enfants actifs, révision seulement sur l'active, corbeille qui garde, enfants d'un
dossier à la corbeille restés actifs dessous, toutes les révisions gardées ; pannes
`fail_next_write`, `lose_next_answer`, `cut_off_next_write`), `sync/` (orchestrateur, § 9),
`local_time.rs` (heure
locale, § 8.3).

Revu au ticket 015 : le port ne liste plus le dossier synchronisé en entier. Il lit la racine
(`observe_root`, garde de racine), le flux d'événements du volume (`latest_event`,
`events_since` → `EventPage::{Events, Refresh}`, erreurs `CursorRefused` 2061 et
`VolumeUnavailable` 2501), les nœuds par ID, déchiffrés sous la racine synchronisée seulement
(`read_nodes`), leur place en clair (`read_placements`), les enfants d'un dossier par IDs
(`list_children`), et dit de combien une relecture peut retarder sur une écriture
(`read_delay` : 3 s contre Proton, 0 contre le faux serveur, qui n'a pas de réplicas). Les
décisions sont dans `pdrive-engine` (`remote_decision.rs`, § 6.6) ; leur orchestration dans
`sync/remote_mirror.rs` (§ 7.2). `MemoryDrive` est devenu un volume : un « Mes fichiers » au-dessus
de la racine synchronisée, des nœuds ailleurs, le flux d'événements tel que Proton l'écrit (un
événement par lien, aucun pour les descendants, IDs opaques non ordonnés) et ses pannes (pages
courtes, répétées, inversées ; curseur oublié, refusé ; flux inaccessible, muet, `More` sans
avance ; relectures en échec ou en retard, par nombre ou par durée ; changements sans
événement).

Architecture hexagonale : le moteur est un ensemble de **fonctions pures**
(`(état synchronisé, observation locale, miroir distant) → plan`). L'orchestrateur de `pdrive`
lit l'état par deux ports — `LocalFs` (implémenté sur le vrai disque et en mémoire pour les tests)
et `RemoteDrive` (implémenté sur `pdrive-proton` et en mémoire) — exécute le plan action par action
et enregistre les résultats. Les ports sont définis dans `pdrive` (là où vit l'orchestration), avec
les seuls besoins actuels (pas d'abstraction « au cas où »).

### Flux de données

```
inotify ──► chemins sales ─┐
scan local ────────────────┤                          ┌──► actions locales (LocalFs)
                           ├─► observation locale ─┐  │
                           │                       ├─► réconciliation pure ─► plan ─┤
événements Drive ─► nœuds ─┴─► miroir distant ─────┘     (pdrive-engine)           │
 (curseur)        à relire     (SQLite)          ▲                                  └──► actions distantes (RemoteDrive)
                                                 │                                          │
                          état synchronisé (SQLite) ◄──── résultat de chaque action ◄───────┘
```

---

## 4. Client Proton (`pdrive-proton`)

### 4.1 HTTP

- Base : `https://drive-api.proton.me/` en dur. Un constructeur de test accepte une autre base ; le
  binaire n'accepte une surcharge (`PDRIVE_API_URL`) que si elle désigne `127.0.0.1` (tests de
  bout en bout du binaire contre le faux serveur) : le README du SDK impose les domaines officiels.
- En-têtes de chaque requête : `x-pm-appversion: external-drive-pdrive@<version>-alpha` (nom en
  minuscules sans tiret, sinon 400/2064), `User-Agent: pdrive/<version> (Linux)`,
  `Accept: application/vnd.protonmail.v1+json`, et pour les requêtes authentifiées `x-pm-uid` +
  `Authorization: Bearer`. Jamais `x-pm-drive-sdk-version` (nous n'utilisons pas le SDK).
- Enveloppe : succès `Code` 1000/1001/1002 ; erreur `{Code, Error, Details}` décodée en erreur typée
  (enum des codes connus : 2000 désynchronisé, 2011 droits, 2028 blocage, 2032, 2061, 2064, 2500
  existe déjà, 2501 introuvable, 2511, 5001/5003 version, 8002, 8100 SSO, 9001 vérification
  humaine, 9002, 10013, 33102/33103 adresse inconnue ou externe de `core/v4/keys/all`, 200002
  quota, 200300/200301, 200501 ; le reste en `Unknown(code)`). Le texte serveur n'est jamais
  interprété ; affiché, il passe d'abord par `api::displayable` (borné, sans caractère de contrôle
  ni de mise en forme bidirectionnelle : un serveur ne peut pas envoyer de séquence d'échappement
  au terminal), comme la valeur d'un identifiant refusé (`ids.rs`).
- **Liste blanche des routes** (`api::ALLOWED_ROUTES`) : une requête ne s'exprime que par un
  `Route`, qui ne se construit que depuis la liste ; la correspondance est **exacte**
  (méthode + chemin, ni préfixe, ni `..`, ni chaîne de requête libre). Aujourd'hui : `auth/v4`
  (info, auth, 2fa, refresh, déconnexion), `core/v4/users`, `core/v4/addresses`,
  `core/v4/keys/salts`, `core/v4/keys/all`, depuis le ticket 003 `GET drive/v2/shares/my-files`,
  `GET drive/v2/volumes/{id}/folders/{id}/children`, `POST drive/v2/volumes/{id}/links`, et depuis
  le ticket 005 les écritures de métadonnées (`Effect::Writes`) : `POST drive/v2/volumes/{id}/folders`,
  `PUT drive/v2/volumes/{id}/links/{id}/rename`, `PUT drive/v2/volumes/{id}/links/{id}/move`,
  `POST drive/v2/volumes/{id}/trash_multiple`, `PUT drive/v2/volumes/{id}/trash/restore_multiple`
  (un test vérifie que `trash/delete_multiple`, `delete_multiple`, `remove-mine` et le vidage de la
  corbeille restent refusés), et depuis le ticket 006 `GET drive/v2/volumes/{id}/files/{id}/revisions/{id}`
  (paramètres `PageSize`, `FromBlockIndex`) et les paramètres `Email`, `InternalOnly` de
  `core/v4/keys/all`, et depuis le ticket 007 l'envoi : `POST drive/v2/volumes/{id}/files`
  (brouillon), `GET drive/v2/volumes/{id}/links/{id}/revisions/{id}/verification` (lecture),
  `POST drive/blocks`, `PUT drive/v2/volumes/{id}/files/{id}/revisions/{id}` (validation), tous
  `Writes` sauf la lecture, et depuis le ticket 008 `POST drive/v2/volumes/{id}/files/{id}/revisions`
  (brouillon de nouvelle révision). `delete_multiple` (suppression **définitive**, réservée aux
  brouillons par l'API) reste refusé par `Route::new` : seul `Route::delete_own_drafts`,
  `pub(crate)`, le construit, et seul l'envoi l'appelle, pour **son** brouillon relu comme tel
  (§ 4.5). De même `DELETE drive/v2/volumes/{id}/files/{id}/revisions/{id}` (E9), qui supprime
  un brouillon de révision **mais aussi une révision obsolète** (l'historique du fichier) : refusé
  par `Route::new`, construit seulement par `Route::delete_own_revision_draft`, appelé seulement
  pour un brouillon de révision de ce poste relu `State = 0` juste avant. L'enveloppe d'erreur
  décode les `Details` d'un 2500 (`ConflictDetails`, en boîte : `ConflictLinkID`,
  `ConflictRevisionID`, `ConflictDraftRevisionID`, `ConflictDraftClientUID`, chacun gardé
  seulement s'il est bien formé) ; un `Details` illisible ou vide (`[]`) ne masque jamais le
  code. Un motif
  `{id}` vaut exactement un segment d'identifiant opaque (`[A-Za-z0-9_=-]{1,256}`, base64 URL) ;
  les identifiants reçus du serveur sont validés de même dès leur lecture (`ids.rs` : `VolumeId`,
  `ShareId`, `LinkId`, `RevisionId`), si bien qu'un `LinkID` piégé (`../../mail`) ne devient
  jamais un chemin. Les paramètres de requête sont typés (`QueryName`), autorisés route par route,
  chacun avec sa règle de valeur (identifiant opaque, entier sans zéro de tête, adresse sans
  espace ni caractère de contrôle, `1`), et toute valeur est encodée en pourcentage hors caractères
  non réservés (un `=` d'identifiant devient `%3D`, la forme acceptée par le vrai serveur ; `+`
  et `@` d'une adresse `%2B`, `%40`). Chaque route porte son
  effet (`Effect::ReadOnly` / `Writes`) : c'est lui, et non la méthode, qui décide du rejeu. Les
  routes `drive/…` sont ajoutées **une par une** par le ticket qui en a besoin, jamais
  par famille ; ne le seront jamais : photos, appareils, invitations, membres, liens publics,
  partages (création, suppression), corbeille (vider, supprimer définitivement). Le stockage de
  blocs a sa propre garde (ticket 006, `api::BlockUrl`) : une `BareURL` n'est suivie que si elle
  est `https://<hôte>.proton.me/…` (hôte en minuscules, ni port, ni utilisateur, ni adresse IP,
  ni `\`, `#`, espace), ou, contre le faux serveur, sous sa base `http://127.0.0.1:<port>/`. La
  requête de bloc porte `pm-storage-token` (type secret `StorageToken`) **et** les en-têtes de
  session, comme les clients Go qui fonctionnent contre le vrai stockage ; corps lu dans un tampon
  réservé d'après `Content-Length`, borné à 6 Mio (`MAX_BLOCK_BYTES`, marge au-dessus des
  5 300 000 octets déclarés par l'API) ; l'heure serveur n'est prise que des réponses de l'API ;
  réessais comme une lecture, sauf 404 (jeton expiré, renouvelé par l'appelant). L'envoi d'un
  bloc (ticket 007, `api::MultipartBlock`) : `POST {BareURL}` en `multipart/form-data` (partie
  `Block`, fichier `blob`, frontière aléatoire de 128 bits), même garde d'URL, mêmes en-têtes ; le
  bloc chiffré est écrit directement dans le corps, sans copie ; **réessayé comme une lecture**
  (comme les deux SDK) : un essai renvoie les mêmes octets pour la même case du même brouillon,
  que le jeton seul désigne ; succès = statut 2xx, sauf enveloppe Proton d'erreur. Le jeton donne accès au
  compte entier : cette liste rend impossible par construction un appel Mail, Contacts,
  Calendrier, paramètres. Il n'existe aucune méthode « vider la corbeille ».
- Les redirections ne sont jamais suivies (un changement de serveur non relu). Proxy : celui de
  l'environnement en production, aucun vers `127.0.0.1`.
- **Politique de réessai** (`NetworkPolicy`, 5 tentatives en production) : seules les requêtes
  sans effet (`Effect::ReadOnly`) sont rejouées automatiquement — les GET, et le seul POST de
  lecture, `volumes/{id}/links` (lot d'IDs dans le corps). 429/503 : respect de `Retry-After` en
  secondes (plafonné à 5 min, 10 s si absent ou illisible) ; autres 5xx, délai dépassé, connexion
  perdue : backoff exponentiel avec gigue dans `[d/2, d]` (1 s → 5 min). Une écriture (y compris
  le rafraîchissement) n'est **jamais** rejouée : l'appelant relit l'état et décide (§ 8.2).
  Un corps au-delà de sa borne (16 Mio pour l'API, `MAX_BLOCK_BYTES` pour un bloc) est une
  réponse, pas une panne réseau : `SendError::ResponseTooLarge`, jamais rejoué, classé `Refused`
  (ureq le rend comme une erreur d'E/S, `BodyExceedsLimit`, qui passait pour `NoAnswer`).
  Limiteur global de débit (ticket 003) : seau à jetons sous la forme GCRA (heure théorique de la
  prochaine requête), partagé par tous les fils d'un `ApiClient`, appliqué à **chaque tentative**
  (réessais et rafraîchissement compris) : 10 requêtes/s en régime, rafales de 20. La place est
  réservée sous verrou, l'attente se fait hors verrou. Les 4 transferts de blocs simultanés au
  plus viendront avec les transferts (tickets 006–007).
- Heure serveur : l'en-tête `Date` des réponses alimente une horloge « serveur » (max observé),
  utilisée pour dater les clés générées (moins 60 s) et les signatures : un client en avance de
  quelques secondes voit ses envois rejetés (200501), constaté par `proton-sdk-rs`.

### 4.2 Session

Une session = `{UID, AccessToken, RefreshToken, mot de passe de clés, UserID?, nom d'utilisateur}`,
plus le **`ClientUID` de ce poste** (ticket 008) : l'identifiant que portent ses brouillons
d'envoi, grâce auquel un envoi suivant reconnaît et supprime les restes d'un envoi interrompu
(et seulement les siens, § 4.5). Il doit survivre au processus (bug B287 de narrrl : un
identifiant neuf à chaque démarrage, et chaque brouillon laissé bloquait son nom) ; il vit donc
dans le magasin de la session, **écrit avant qu'un brouillon ne le porte** : `pdrive-` + 128 bits
aléatoires en hexadécimal (format du CLI officiel). Ce n'est pas un secret. Une nouvelle
connexion (ticket 020) doit **reprendre** celui de la session précédente du même compte, sinon
B287 revient.

- 401 → **un seul** rafraîchissement (`POST auth/v4/refresh`, sous verrou, avec `x-pm-uid` seul,
  sans l'ancien `Authorization`, comme muon), puis rejeu unique. Les refresh tokens sont à usage
  unique : la nouvelle paire est **persistée avant d'être utilisée** (écriture atomique). Si la
  sauvegarde échoue, la session reste « à sauvegarder » et **aucune** requête ne part tant qu'une
  sauvegarde n'a pas réussi. Un fil qui reçoit 401 avec un jeton déjà remplacé rejoue sans
  rafraîchir. Refus du rafraîchissement (400/401/422, dont 10013) ou 401 juste après → session
  morte, plus aucune requête ; jamais de reconnexion automatique (un client qui multiplie les échecs
  se fait bloquer). 429/5xx/réseau, ou 9001, sur le rafraîchissement : jetons conservés, erreur
  temporaire. 401 avec 10002/10003 (compte supprimé ou désactivé) : pas de rafraîchissement.
- Port `SessionStore { load, save }` avec trois adaptateurs :
  - **Secret Service** (production, ticket 020, `pdrive/src/secret_store.rs`) : un seul élément
    dans la collection par défaut, attributs `{application: "pdrive", account: <nom du compte
    selon core/v4/users>}`, secret = JSON `{uid, access_token, refresh_token, key_passphrase
    (base64), client_uid}` (type `application/json`), transport chiffré (session DH). Aucune
    connexion D-Bus gardée : lecture à l'ouverture, connexion neuve à chaque sauvegarde (un démon
    qui tourne des semaines ne dépend pas d'une connexion vieille). Verrou `flock` exclusif sur
    `$XDG_STATE_HOME/pdrive/session.lock` (dossier 0700) pendant toute la vie du magasin, comme
    le fichier importé. `Prompting::Allowed` pour une commande lancée par l'utilisateur (un
    trousseau verrouillé ouvre sa boîte de dialogue), `Never` pour le démon (trousseau verrouillé
    → `Needs attention`, nouvel essai une minute plus tard ; jamais de `create_item` sur une
    collection verrouillée, qui attendrait une boîte que personne ne voit). Plusieurs éléments
    `pdrive` ou un élément illisible : refus explicite (`pdrive logout` les efface). **Garde des
    tests** : `main` n'ouvre le Secret Service contre un faux serveur (`PDRIVE_API_URL`) que si
    `PDRIVE_TEST_KEYRING_BUS` est égal à `DBUS_SESSION_BUS_ADDRESS` (le bus privé que le test a
    lancé) ; sinon, et toujours dans les tests en processus (`Environment::default`), il est
    refusé avant toute question ni requête.
  - **Fichier de session importée** (essais réels uniquement) : format de go-proton-api/rclone
    (`client_uid` — l'`UID` de la session dans ce format, pas notre `ClientUID` —,
    `client_access_token`, `client_refresh_token`, `client_salted_key_pass` = base64 standard du
    mot de passe de clés, `username`), plus notre champ `pdrive_client_uid`, ajouté par une
    réécriture atomique à la **première ouverture** par pdrive s'il manque (un champ présent mais
    mal formé est refusé, jamais remplacé) ; champs inconnus conservés ; le magasin ne garde
    entre deux sauvegardes que ces autres champs : jetons, `UID` et mot de passe de clés sont
    retirés du document dès la lecture (ils ne vivent que dans la `Session`, effacée à la
    libération) et ne sont remis que dans la copie écrite, effacée aussitôt après, succès ou
    échec (ticket 027) ; réécriture
    atomique (fichier temporaire dans le même dossier, `fsync`, `rename`, `fsync` du dossier),
    mode 0600 ; verrou exclusif `flock` sur le **dossier parent** pendant toute la durée de vie
    du processus (aucun fichier créé, et deux processus ne peuvent pas rafraîchir la même session).
  - **Mémoire** (tests).
- Le démon est le **seul** propriétaire de la session en fonctionnement normal ; la CLI passe par
  lui. Les commandes de diagnostic directes (`pdrive whoami`, `ls`, `get`, `put`) prennent le même
  verrou et refusent de tourner si le démon tient la session.
- Sans `--session-file` ni `PDRIVE_SESSION_FILE`, toute commande prend la session du trousseau
  (ticket 020). **L'origine décide du bac à sable** : session importée → `Sandbox::TestFolder`
  (essais réels, inchangé), session du trousseau → `Sandbox::Unrestricted` (tout « Mes fichiers »,
  `init --remote` libre).
- Un rafraîchissement dont la sauvegarde échoue laisse la seule copie de la session dans le
  client (`has_unsaved_session`) : le démon le garde et retente la sauvegarde (`save_pending`)
  toutes les minutes au lieu de le lâcher, ce qui perdrait la session (ticket 020), quelle que
  soit la fin de la connexion (ouverture de « Mes fichiers » comprise), et un arrêt demandé pendant
  cette attente l'interrompt. Les commandes ponctuelles (`whoami`, `ls`, `mkdir`, `mv`, `get`,
  `put`, `rm`, `init`, `sync`) passent toutes par `with_session` : avant de rendre la main, une
  dernière tentative, puis, si elle échoue, `Warning: the refreshed session could not be saved
  (…); sign in again with `pdrive login`` sur la sortie d'erreur.
- Pourquoi stocker le mot de passe de clés et non les clés déverrouillées : il les déverrouille
  toutes, survit à l'ajout d'une clé, et c'est ce que stocke la CLI officielle. C'est un secret
  équivalent aux clés, traité comme tel (Secret Service, jamais sur disque en clair, jamais dans un
  journal ; type `KeyPassphrase` sans `Debug` ni `Display`, effacé à la libération).

### 4.3 Connexion

1. **Session importée** (`--session-file <chemin>` ou `PDRIVE_SESSION_FILE`) : pour les essais
   réels de la nuit et les tests. Pas de SRP. `core/v4/keys/salts` n'est jamais appelé (route
   verrouillée hors connexion).
2. **`pdrive login`** (Louis, le jour) : avertissement « application tierce », SRP
   (`auth/v4/info` → `auth/v4`, vérification de la signature du modulus et de `ServerProof` par
   `proton-srp`, sans option pour les désactiver), TOTP si demandé (`auth/v4/2fa`), second mot de
   passe si `PasswordMode = 2`, sels (`core/v4/keys/salts`) **pendant** la fenêtre de connexion,
   dérivation bcrypt, déverrouillage, enregistrement dans le Secret Service. Code 9001 : afficher
   l'URL de vérification, attendre que l'utilisateur l'ait résolue, rejouer une seule fois avec
   `x-pm-human-verification-token(-type)`. Clé de sécurité FIDO2 seule : refus explicite (hors
   périmètre). Aucun rejeu automatique après un échec.
3. `pdrive logout` : `DELETE auth/v4`, effacement de l'élément du trousseau.
4. Plus tard, éventuellement : connexion par le navigateur (fork de session, `external-drive`),
   voir note 04 § 8.

Posé au ticket 020 :

- **Machine à états typée** (`pdrive_proton::account::login`) : `start(api, username, password)
  → Started::{HumanVerification(VerificationNeeded), Authenticated(Next)}`, puis
  `Next::{SecondFactor, SecondPassword, SignedIn}` ; chaque état possède ce que l'étape suivante
  demande (le mot de passe seulement tant qu'il sert : mode un mot de passe, rejeu après 9001) et
  ne se construit que depuis le précédent. `VerificationNeeded::retry` est **le** rejeu : un second
  9001 est une erreur (`ChallengedAgain`), le type ne permet pas un troisième essai.
- **SRP** dans `crypto` (`srp_proofs`, `SrpProofs::server_proof_matches`, `LoginPassword`,
  `SrpVersion::{V3, V4}`) : `SRPAuth::with_pgp` vérifie la signature du modulus avec la clé de
  Proton incluse dans `proton-srp`, sa taille, sa primalité et l'éphémère serveur ; la preuve
  serveur est décodée puis comparée en temps constant. Versions 0–2 : refus avant toute preuve
  (« connectez-vous une fois sur account.proton.me »). Le mot de passe ne quitte jamais le
  processus (vérifié par un test sur tous les corps de requête).
- **Requêtes** : `auth/v4/info` et `auth/v4` sans session (`Auth::Anonymous`) ; pas de session non
  authentifiée préalable (`POST auth/v4/sessions`, faite par le client Windows et le web, omise par
  go-proton-api et les modules du SDK : route hors liste, à ajouter si le vrai serveur l'exige) ;
  ni `Payload` ni `PersistentCookies` dans `auth/v4`. Aucune requête de la connexion ne
  rafraîchit la session (un 401 sur une route d'authentification = échec). `ServerProof` faux →
  refus, et plus rien n'est envoyé avec ces jetons.
- **9001** : `Details` décodés dans `ApiFailure::human_verification` (jeton, méthodes, `WebUrl`
  gardée seulement si `https://…proton.me/…` en ASCII imprimable, sinon page construite
  `https://verify.proton.me/?methods=…&token=…`). Le rejeu porte les deux en-têtes **sur la seule
  requête refusée** (`auth/v4` comme go-proton-api, ou `auth/v4/info` si c'est elle), et repart de
  `auth/v4/info` (un défi SRP ne sert qu'une fois).
- **Échecs** : 8002 (sur `info` ou `auth`) → `WrongPassword` ; code TOTP refusé (422) →
  `WrongCode` ; second mot de passe qui n'ouvre pas la clé primaire → `WrongSecondPassword` ;
  mot de passe accepté par SRP mais qui n'ouvre pas les clés (mode 1) →
  `PasswordDoesNotUnlockKeys`. Tout échec après `auth/v4` **révoque la demi-session**
  (`DELETE auth/v4`, au mieux) : un échec ne laisse aucune session ouverte dans le compte.
  `TemporaryPassword`, SSO (8100, `SSOChallengeToken`), mode inconnu, absence du scope `drive`,
  absence de sel pour la clé primaire : erreurs nommées.
- **Ordre** : dès la portée complète (après `auth/v4`, ou après `2fa`), contrôle du scope `drive`,
  puis **sels, utilisateur et adresses lus d'un coup**, avant de demander le second mot de passe :
  la route des sels n'est ouverte qu'un temps. Sel choisi par l'`ID` de la clé utilisateur
  primaire (même règle que le déverrouillage, `primary_user_key`).
- **CLI** (`pdrive/src/login.rs`) : avertissement, `Username:`, `Password:` (sans écho sur un
  terminal), `Two-factor code:`, `Second password (mailbox password):` (sans écho) ; 9001 : URL
  affichée, attente d'Entrée, un rejeu. Verrou de session pris avant la première question : refusé
  si le démon (ou une autre commande) tient la session ; un démon déconnecté ne la tient pas et
  reprend la nouvelle session de lui-même. Une nouvelle connexion du **même compte** reprend le
  `ClientUID` de l'élément existant (B287) et révoque la session remplacée ; un autre compte est
  refusé (`pdrive logout` d'abord) et sa nouvelle session révoquée. Session non enregistrable →
  révoquée.
- **`pdrive logout`** : révoque (`AlreadyGone` si elle était déjà morte), puis efface tous les
  éléments `pdrive`, même si Proton n'a pas répondu (avertissement). Ne touche jamais un fichier
  de session importée.
- **Faux serveur** (`fake-proton/src/auth.rs`) : côté serveur de `proton-srp` et modulus des tests
  de go-srp, réellement signé par la clé de Proton ; comptes un/deux mots de passe, avec/sans TOTP,
  clé de sécurité seule, version 2/3/4 ; injection de modulus altéré, de `ServerProof` faux, de 8002
  et de 9001 (résolu ou non, avec ou sans `WebUrl`) ; session en attente du second facteur limitée
  à `2fa` et `DELETE auth/v4` (403 ailleurs) ; sels refusés (403) hors fenêtre, c'est-à-dire pour
  une session non ouverte par mot de passe ou déjà rafraîchie.

### 4.4 Crypto (`crypto/`)

Seul module à importer `proton_rpgp`/`proton_srp`. Il expose des opérations de niveau Drive sur nos
types (`NodeKey`, `SessionKey`, `ArmoredMessage`, `DetachedSignature`, `NameHash`…), calquées sur
`refs/sdk/client/js/src/crypto/driveCrypto.ts` : déverrouiller une clé de nœud, chiffrer/déchiffrer
un nom, calculer le `Hash` d'un nom, générer une clé de nœud (profil AEAD pour les fichiers), clé de
contenu (SEIPDv2 pour les nouveaux fichiers ; format de la première révision pour les suivantes),
chiffrer/signer un bloc, jeton de vérification, signature du manifeste, xattr. Les résultats de
vérification de signature sont un `enum` explicite (`Valid`, `Invalid`, `NotSigned`, `NoKey`) :
une signature invalide **n'empêche pas** la lecture (comme les SDK) mais est remontée dans `status`.
Quand Crypto v2 arrivera, c'est ce module (et `drive/`) qui changera.

Posé au ticket 002 : `LockedPrivateKey` (armure telle que l'API l'envoie, analysée au
déverrouillage pour qu'une clé illisible soit l'échec de cette clé et non de la réponse),
`UnlockedPrivateKey`, `PublicKey`, `ArmoredMessage`, `DetachedSignature`, `Plaintext` (effacé à la
libération), tous avec un `Debug` qui ne montre rien de secret ; `decrypt_message`,
`verify_detached` (à l'heure **serveur** + 60 s, la tolérance de `proton-crypto` ; sans heure
serveur connue, on refuse de vérifier plutôt que de prendre l'horloge locale) ;
`derive_key_passphrase` (bcrypt, pour la connexion du ticket 020). Profil `DEFAULT_PROFILE` de
`proton-rpgp`. Le faux serveur (crate de test) importe aussi `proton-rpgp`, pour fabriquer ses
comptes sans passer par ce module.

Posé au ticket 005 (écriture) : `random_passphrase` (P1 : 32 octets de `getrandom(2)` en base64
standard, 44 caractères ; sert aussi de clé de hachage des nouveaux dossiers, format du SDK JS),
`generate_node_key` (P2 + P3 : clé v4 Ed25519/Curve25519 « legacy », `Drive key
<no-reply@proton.me>`, **datée heure serveur − 60 s**, verrouillée par la phrase secrète),
`encrypt_signed` (P4 : signature en ligne, jamais AEAD, jamais compressé), `encrypt_with_detached_signature`
(P5), `session_key_of` (P6 : clé de session tirée des paquets de clé d'un message armuré, type
`SessionKey` secret). Une clé de session imposée sert au renommage et au déplacement. Les
signatures sont datées à l'heure **serveur** (pas l'horloge locale).

Posé au ticket 007 (envoi) : `generate_node_key(KeyPurpose::File | Folder, …)` — la clé d'un
fichier est générée au profil `HAZARD_AEAD_PROFILE` (clé **v4** qui annonce `SEIPDv2` et les
suites AEAD, comme JS `aeadProtect` et C# `ProtonAead` ; jamais v6, l'erreur de rclone) ;
`generate_content_key` (clé de session `SEIPDv2` AES-256, donc GCM) ; `content_key_packet` (PKESK
v6 vers la clé du fichier, même v4, et signature détachée des octets bruts par la clé du fichier) ;
`encrypt_block` (paquet de données seul sous la clé de contenu, écrit à la suite du tampon de
l'appelant, signature détachée binaire du clair par la clé d'adresse, à la C#) ;
`encrypt_block_signature` (`EncSignature` : la signature chiffrée vers la clé du fichier, clé de
session neuve, non AEAD) ; `sign_detached` (manifeste) ; `encrypt_signed` prend désormais
`Compression::{None, Zlib}` (les xattr sont compressés). Tout le reste reste au profil par défaut,
non AEAD (note 03 § 2).

### 4.4 bis Chaîne de clés du compte (`account/`)

`GET core/v4/users` (clés utilisateur) puis `GET core/v4/addresses`, déverrouillage pur
(`unlock_key_chain`) :

- Clés utilisateur **actives** seulement (les inactives ne sont « pas dignes de confiance » et ne
  sont jamais déverrouillées), par le mot de passe de clés. Primaire = première active marquée
  `Primary`, sinon première active. Si la primaire refuse la phrase : erreur typée
  `WrongKeyPassphrase` (le mot de passe de clés est faux) ; une autre clé qui échoue est listée,
  pas fatale.
- Clés d'adresse actives, de toutes les adresses (désactivées comprises : anciens partages) :
  `Token` déchiffré par les clés utilisateur, `Signature` vérifiée par leurs clés publiques —
  **une signature non valide rejette la clé** (jeton peut-être planté par le serveur) ; clé
  héritée sans jeton : mot de passe de clés ; jeton sans signature (clé d'organisation) : refusé.
- Adresses triées par `Order` (comme go-proton-api) ; adresse primaire = première **activée** ;
  sa clé de signature = sa **première clé active marquée `Primary`** (champ lu comme le fait
  go-proton-api, ticket 027), sinon sa première clé active, et seulement si celle-ci est
  déverrouillée (jamais de repli sur une autre clé). Même règle que la clé utilisateur primaire.
- **Vérification** (ticket 027) : chaque adresse garde aussi la **partie publique de toutes ses
  clés** (`UnlockedAddress::verification_keys`), inactives et verrouillées comprises, lue sans
  phrase secrète : un fichier signé avant une réinitialisation du mot de passe (ancienne clé
  désormais inactive, son jeton chiffré pour une clé utilisateur inactive elle aussi) se vérifie
  et se télécharge, comme le client web vérifie avec toutes les clés d'une adresse du compte.
  Écartées : une clé dont la partie publique est illisible (une signature d'elle seule reste
  `NoKey`, signalée), et une clé active dont la signature du jeton est fausse (peut-être
  plantée). Déchiffrer et signer restent réservés aux clés actives déverrouillées.
- Pas encore lus : les `Flags` des clés d'adresse (compromise, obsolète).

### 4.5 Drive

Calqué sur le SDK (notes 02, 03, 10) :

- Amorçage : `GET drive/v2/shares/my-files` (volume, partage, nœud racine). Code 2501 (pas de
  volume) : **ne pas créer de volume** automatiquement ; erreur explicite (cas d'un compte qui n'a
  jamais ouvert Drive, à traiter si Louis le rencontre).
- Lecture : `GET drive/v2/volumes/{v}/folders/{l}/children` (IDs, pagination `AnchorID`, tout ou
  rien), puis `POST drive/v2/volumes/{v}/links` par lots de ≤ 100. Un nœud indéchiffrable est rendu
  comme tel (`Undecryptable`), **jamais omis** (bug B212 de narrrl : nœud omis → lu comme supprimé).
- Posé au ticket 003 (`drive.rs`) : `open_my_files` (clé de partage déchiffrée par les clés de
  **l'adresse du partage**, signature vérifiée avec les clés de `CreatorEmail` ; racine lue dans la
  réponse même, sans second appel), `list_folder` (pages d'IDs puis lots de 100), `resolve_path`
  (un listing par segment, comparaison exacte, nœuds actifs seulement) et `name_hash`
  (`crypto.rs`). Un `RemoteNode` porte chaque échec séparément : `name: Result<NodeName,
  NameError>`, `node_key: Result<(), NodeKeyError>`, `attributes: Result<Attributes, …>`
  (taille, SHA-1, date déclarés ; chaque champ absent ou mal typé est **inconnu**, jamais deviné :
  la taille chiffrée n'est jamais montrée comme taille réelle), et `signatures` (clé, nom, clé de
  hachage, attributs, chacune `Option<VerificationResult>`). Les tolérances de date du SDK JS
  sont reprises (nom non signé avant 2021-01-01, clé de hachage avant 2021-08-01).
  **Tout ou rien, plus strict que les SDK** : une page en échec, une pagination qui boucle ou
  annonce une suite sans `AnchorID`, un ID listé absent de son lot (« supprimé entre-temps »), un
  nœud dont le parent a changé entre les deux appels, un type ou un état de lien inconnu font
  échouer tout le listing (l'appelant réessaie), plutôt que de rendre une liste dont un manque se
  lirait comme une suppression. Les brouillons sont rendus avec `NodeState::Draft`. **Une seule
  lecture du type et de l'état** d'un lien (`classify_link`, ticket 027), faite sur chaque
  relecture, par le listing comme par chaque écriture qui relit un nœud (suppression d'un
  brouillon, relecture d'une validation perdue, téléchargement, nouvelle révision, garde du bac à
  sable) : brouillon = fichier **sans révision active, quel que soit son `State`** (règle du SDK
  JS) ou nœud en `State` 0 (règle du SDK C#) ; un fichier en `State` 0 **avec** une révision
  active, seul cas où les deux SDK divergeraient, est refusé (`DraftWithRevision`) plutôt que
  pris pour un brouillon, que seule une suppression définitive suit. Les clés de vérification
  ne viennent que des adresses du compte : un nœud
  écrit par un collaborateur dans un dossier partagé a une signature « inconnue » (`NoKey`),
  signalée, non bloquante (récupérer ses clés publiques par `core/v4/keys/all` le jour où ce cas
  compte).
- **Constaté sur le vrai compte** (ticket 004, lecture seule) : identifiants de 88 caractères en
  base64 URL terminés par `=` ; `AnchorID` renvoyé encodé `%3D` accepté, au sens « après cet
  ID » ; `AnchorID` présent **aussi sur la dernière page** (`More` faux) — seul `More` termine le
  listing ; `Code` 1000 sur les trois routes (y compris le lot `links`) ; racine sans `XAttr`,
  `Sharing` nul, `ParentLinkID` nul ; `SignatureEmail` = une adresse du compte (toutes les
  signatures valides) ; **un fichier actif sans `XAttr`** (taille, SHA-1 et date inconnus,
  probablement envoyé par un ancien client) : rendu avec des attributs inconnus, sans erreur.
  Pas encore observés (racine de 5 fichiers, sans dossier, sans brouillon, sans corbeille) :
  taille réelle des pages, présence des brouillons dans `children` (les nœuds à la corbeille et la
  forme d'un dossier enfant l'ont été au ticket 005, ci-dessous).
- Écritures de métadonnées, posées au ticket 005 (`drive.rs`, `DriveClient`) : création de
  dossier, renommage, déplacement, mise à la corbeille, restauration. Pas de suppression
  définitive, pas de vidage de corbeille (aucune méthode, aucune route).
  - `DriveClient::new(client, compte, my_files, Sandbox)` porte les écritures et la garde (§ 14).
    Signataire : clé primaire de **l'adresse du partage** (`Share.AddressID`, note 02 § 4.2),
    e-mail en `SignatureEmail` (création) et `NameSignatureEmail` (renommage, déplacement).
  - **Chaque écriture relit d'abord par ID** (`POST links`) les nœuds qu'elle touche et ne part que
    s'ils sont tels que l'appelant les a vus : même type, état, parent, `NameHash` (et même révision
    active avant une corbeille). Sinon `Changed`, rien n'est envoyé (§ 8.1). L'`OriginalHash`
    envoyé est le `NameHash` **du serveur**, fraîchement relu : un renommage juste après un
    déplacement marche (B46/B121), et une modification faite ailleurs entre-temps arrête
    l'écriture au lieu d'être écrasée. `RemoteNode` porte désormais `name_hash`.
  - Création (`POST volumes/{v}/folders`) : nouvelle clé de nœud, phrase secrète chiffrée pour la
    clé du parent et signée (détachée) par l'adresse, nom chiffré et signé, `Hash` sous la clé de
    hachage du parent, clé de hachage chiffrée pour et signée par la nouvelle clé de nœud ; **sans
    `XAttr`** (le SDK JS n'en envoie qu'avec une date de modification). Le résultat est décodé par
    le même code que tout nœud listé (`decode_node`) : ce qui est rendu a été déchiffré et vérifié.
  - Renommage (`PUT links/{l}/rename`) : nouveau nom sous la **clé de session du nom actuel**.
    Déplacement : endpoint unitaire du SDK JS (`PUT links/{l}/move`) **avec le nom cible**, si bien
    qu'un déplacement + renommage est une seule requête (note 12 § 4.3) — plutôt que
    `move-multiple` (route `drive/volumes/…` non v2, SDK C#) ; nom et phrase secrète rechiffrés pour
    la clé du nouveau parent sous leurs clés de session d'origine, `NodePassphraseSignature` et
    `SignatureEmail` envoyés seulement pour un nœud anonyme (`ContentHash: null`).
  - Corbeille et restauration : un lot de ≤ 100 nœuds, résultat **nœud par nœud** (`BatchOutcome` :
    `Done`, `Vanished`, `Changed`, `Refused(ApiFailure)`, `Unknown` si la réponse ne le cite pas —
    jamais compté comme fait, contrairement au SDK JS). Codes : 2500 → `AlreadyExists` avec le
    `LinkID` en conflit, 2000 → `OutOfSync`, 2501/2011 → parent ou nœud introuvable.
  - Noms écrits : `NewName`, plus strict que les SDK (≤ 255 **octets**, ni `/`, ni NUL, ni `.`/`..`) :
    pdrive ne crée jamais à distance un nom qu'il ne saurait pas appliquer localement.
  - **Constaté sur le vrai compte** (ticket 005) : les cinq écritures acceptées telles quelles sous
    notre `x-pm-appversion`, sans CAPTCHA ; `children` ne liste **pas** les enfants à la corbeille
    (disparus aussitôt, revenus aussitôt après restauration) ; aucune latence de listing après
    écriture (0 relecture sur 9 vérifications) ; formes des réponses `links` de nos dossiers, actifs
    et à la corbeille, identiques au faux serveur.
- Envoi d'un nouveau fichier, posé au ticket 007 (`drive/upload.rs`,
  `DriveClient::upload_new(dossier, nom, source: impl Read, taille, mtime) ->
  UploadedFile { link_id, revision_id, size, sha1, blocks, confirmed }` ; le `ClientUID` est
  celui de la session, § 4.2), au format actuel des clients officiels (« crypto 1.5 ») :
  1. garde bac à sable sur le dossier (`precheck_destination`, puis ancêtres relus,
     `Reach::BelowOrSelf`) **avant toute requête** ;
  2. clé du fichier (AEAD, § 4.4), phrase secrète chiffrée pour la clé du dossier et signée
     (détachée) par l'adresse du partage, nom chiffré et signé, `Hash`, clé de contenu `SEIPDv2`,
     `ContentKeyPacket` (PKESK v6) et sa signature ; brouillon `POST volumes/{v}/files` avec
     `SignatureAddress`, `ClientUID`, `MIMEType` déduit de l'extension (ticket 009 : table
     `MEDIA_TYPES` des types que l'application web prévisualise et des documents courants, comme le
     client Windows ; `application/octet-stream` sinon — l'aperçu web ne dépend que de ce champ),
     `IntendedUploadSize` arrondi comme le SDK JS (rien sous 200 000 octets, sinon un multiple de
     100 000 : la taille exacte n'est pas révélée). 2500 → `AlreadyExists { conflict }` si un
     nœud validé tient le nom ; s'il s'agit d'un pur brouillon (`ConflictDraftRevisionID` sans
     `ConflictRevisionID`, la règle du SDK C#) : **le nôtre** (même `ClientUID`) est supprimé (relu
     comme brouillon, dans ce dossier, puis `delete_multiple`) et le brouillon recréé **une
     fois** ; celui d'un autre client (ou sans `ClientUID`) → `DraftByOtherClient`, intact ; notre
     brouillon impossible à supprimer, ou revenu aussitôt → `OwnDraftNotCleared`. Une réponse
     perdue → `DraftUnknown` (un brouillon peut tenir le nom : le prochain envoi le supprimera) ;
  3. données de vérification ; le `ContentKeyPacket` **du serveur** est rouvert et doit donner
     la clé de contenu locale (sinon arrêt) ;
  4. bloc par bloc (4 Mio de clair, séquentiel) : lecture (SHA-1 au fil de l'eau), chiffrement,
     **contrôle avant envoi** : le bloc doit se déchiffrer, avec la clé rendue par le serveur, en
     le clair lu (le contrôle du SDK JS ; un échec → rechiffré une fois, puis arrêt), jeton
     `code XOR 32 premiers octets du chiffré`, `EncSignature`, `POST drive/blocks` (un bloc par
     requête, comme le SDK C#), envoi au stockage ; URL expirée (404) → nouvelle URL, **une fois**
     par bloc. Une source qui donne plus ou moins que la taille annoncée (fichier modifié pendant
     la lecture) arrête l'envoi avant d'envoyer ce qui dépasse ;
  5. manifeste (SHA-256 des blocs chiffrés par indice ; pas de miniatures) signé par l'adresse,
     xattr `{"Common":{"ModificationTime","Size","BlockSizes","Digests":{"SHA1"}}}` (date au format
     `toISOString` du SDK JS) chiffrés pour la clé du fichier, signés, compressés ; validation
     `PUT …/revisions/{r}` (`ChecksumVerified: false` : le SHA-1 vient de cette même lecture).
  Échecs : **avant la validation**, ou validation refusée (4xx), le brouillon est supprimé
  (`DraftCleanup::Deleted`), seulement s'il est relu comme un brouillon de fichier sans révision
  active, par `delete_multiple` (seul usage de cette route) ; sinon il est laissé et l'erreur le dit
  (`Kept`). **Réponse de validation perdue** (réseau, réponse illisible, 5xx) : jamais rejouée ;
  le fichier est relu : actif avec notre révision → `Ok` (`CommitConfirmation::ReadBack`) ;
  encore brouillon → `CommitUnconfirmed(NotCommitted)`, brouillon **laissé** (une validation en
  vol pourrait encore aboutir) ; sinon `Unknown`. L'appelant décide.
  Mémoire mesurée (test `upload_memory`, octets du tas) : 20,4 Mio de pic pour 64 Mio, faux
  serveur compris. Pas encore : parallélisme (ticket 022), miniatures, chemin « petit fichier ».
- Nouvelle révision, posée au ticket 008 (`drive/upload.rs`,
  `DriveClient::upload_revision(fichier, dossier parent, révision attendue, source, taille, mtime)
  -> UploadedRevision { revision_id, size, sha1, blocks, confirmed }`). La révision attendue est
  celle que l'appelant a synchronisée (plus tard : `synced.revision_id`, jamais un cache) :
  1. garde bac à sable sur le fichier (`precheck_node`, `Reach::Below`), relecture par ID : même
     parent (sa clé ouvre celle du fichier ; un renommage seul ne gêne pas), actif, et **révision
     active = révision attendue**, sinon `RevisionChanged { current }` **sans aucune écriture**
     (bug B249 de narrrl : un envoi parti d'un plan périmé écrasait la révision d'un autre
     ordinateur) ;
  2. clé du fichier (même décodage que le listing) et **clé de contenu existante**, rouverte
     depuis le `ContentKeyPacket` : un fichier `SEIPDv1` (PKESK v3) reçoit des blocs `SEIPDv1`, un
     `SEIPDv2` des `SEIPDv2` (le serveur refuse une révision d'un autre format, note 08 § 5.1
     l. 26) ; aucune clé générée, ni nom, ni `Hash`, ni type MIME ;
  3. `POST …/files/{l}/revisions` avec `CurrentRevisionID`, `ClientUID`, `IntendedUploadSize`
     arrondie. Le serveur revérifie la révision (409) : la fenêtre entre la relecture et le
     brouillon est fermée par lui. Réponses : 2500 nommant un brouillon de révision **à nous** →
     relu `State = 0` (`GET …/revisions/{r}?PageSize=1`) puis `DELETE` (E9), et brouillon rouvert
     **une fois** (comme le SDK C#) ; d'un autre client → `DraftByOtherClient { draft }`, intact
     (l'appelant réessaiera plus tard) ; tout autre refus → **relecture** : révision active
     changée → `RevisionChanged` (le code d'un `CurrentRevisionID` périmé n'est pas documenté ;
     constaté au ticket 009 : 409/2511 **sans** `Details` ; on ne s'y fie pas), sinon un 409 → `DraftByOtherClient { draft: None }`, sinon
     `DraftRefused` ; 2501 → `Vanished` ; pas de réponse → `DraftUnknown` ;
  4. blocs, manifeste, xattr et validation **exactement** comme un nouveau fichier
     (`fill_and_commit`, contrôle de chaque bloc contre la clé rendue par `/verification`).
  Échec avant validation → **notre brouillon de révision** supprimé (relu brouillon puis E9),
  jamais le lien (le fichier est actif). Validation perdue → relecture : notre révision active →
  `Ok(ReadBack)` ; l'ancienne toujours active → `CommitUnconfirmed(NotCommitted)`, brouillon
  laissé ; sinon `Unknown`. La révision remplacée devient obsolète et reste dans l'historique ;
  pdrive ne supprime jamais une révision obsolète. Constaté sur le vrai serveur (ticket 009) :
  `CurrentRevisionID` périmé → 409/2511 sans `Details`, aucun brouillon ouvert ; un brouillon de
  révision est lu par `GET …/revisions/{r}` (`State` 0, notre `ClientUID`, signataire vide) ; le
  2500 d'un brouillon ouvert le nomme avec son `ConflictDraftClientUID` (le nôtre reconnu, supprimé
  par `DELETE`, puis 2501) ; source en échec au 2ᵉ bloc → brouillon relu puis supprimé.
- Historique des versions, posé au ticket 009 (`DriveClient::list_revisions(fichier) ->
  Vec<RevisionSummary { revision_id, state: Draft|Active|Obsolete, size, client_uid }>`,
  `GET …/files/{l}/revisions`, lecture seule, permise partout comme un listing) : un état inconnu
  fait échouer toute la liste. Constaté : le brouillon ouvert y figure, avec son `ClientUID` ; une
  révision validée n'a plus de `ClientUID` (nul), même la nôtre — le `ClientUID` ne sert donc
  qu'à reconnaître nos **brouillons**. Sert aux essais (un envoi refusé n'a rien créé) ; le moteur
  pourra s'en servir pour l'historique.
- Téléchargement, posé au ticket 006 (`drive/download.rs`, `DriveClient::download(fichier,
  dossier parent, destination: impl Write) -> DownloadReport`). **Un téléchargement qui ne
  vérifie pas n'est jamais publié** (les SDK, eux, écrivent avant de vérifier). Dans l'ordre,
  avant d'écrire un octet :
  1. garde bac à sable (`precheck_node`, puis ancêtres relus), relecture du fichier par ID : même
     parent (sa clé se déverrouille avec celle du parent), actif, **même révision active** que
     celle que l'appelant a vue (sinon `Changed` ; un renommage seul ne gêne pas) ;
  2. clé du fichier (redécodée depuis le parent par le même code que le listing), clé de session
     du `ContentKeyPacket` (PKESK v3 → `SEIPDv1`, v6 → `SEIPDv2` ; vecteurs de `dotnet-crypto`).
     `ContentKeyPacketSignature` (octets bruts de la clé de session, par la clé du fichier ou de
     l'adresse de `SignatureEmail`) : **rapportée, non bloquante**, comme les SDK — le manifeste
     signé lie déjà le contenu à son auteur ;
  3. **tout le listing des blocs d'abord** (`GET …/revisions/{r}?PageSize=10&FromBlockIndex=n`,
     la page du SDK C#, utilisée par le client Windows officiel ; une page courte est la
     dernière — un serveur qui couperait les pages ferait échouer le manifeste, jamais un fichier
     court), indices consécutifs depuis 1 exigés, puis **la signature du manifeste** (SHA-256 des
     miniatures triées par type, puis des blocs par indice ; l'ordre du listing est essayé aussi
     si les miniatures y sont dans un autre ordre), par les clés de `Revision.SignatureEmail`
     (clés d'adresse du compte, ou d'un autre utilisateur par `core/v4/keys/all` avec cache par
     `DriveClient`, clés compromises écartées, 33102/33103 = aucune clé), ou la clé du fichier sans
     signataire. Tout autre résultat que `Valid` arrête là (`Manifest(Invalid|NotSigned|NoKey)`),
     **avant tout bloc** : chaque bloc écrit ensuite a été comparé à un condensat signé par son
     auteur ;
  4. bloc par bloc, séquentiellement (un bloc chiffré et son clair en mémoire) : SHA-256 du chiffré
     contre le condensat listé (refait une fois si différent, puis `BlockHash`), déchiffrement
     (MDC ou étiquettes AEAD : un bloc altéré ou tronqué est une erreur, jamais un clair plus
     court — B84), écriture. URL expirée (404 du stockage) : la page est relistée depuis ce bloc,
     **une fois par bloc**, et doit redonner les mêmes condensats (sinon `BlockRelisted`) ;
  5. à la fin, taille et SHA-1 du clair contre les xattr, là où ils sont déclarés.
  Décision pour le **fichier sans `XAttr`** (cas réel, ticket 004) ou aux xattr illisibles :
  téléchargement autorisé sur les seuls contrôles 1–4 (manifeste signé exigé) ; le rapport dit
  `DeclaredCheck::NotDeclared` / `Unreadable`, et le SHA-1 calculé pendant le téléchargement
  (`DownloadReport::sha1`) devient celui de l'état synchronisé. Jamais un « même contenu » déduit
  d'un SHA-1 absent (§ 6.2). Mémoire mesurée (test `download_memory`) : depuis le ticket 007 en
  **octets du tas** (allocateur de test `peak_alloc`, pic remis à zéro avant le transfert), et non
  plus en RSS, qui variait avec la charge de la machine (gate rouge une fois à 35 Mio) : 20,3 Mio
  de pic pour 64 Mio, à l'octet près d'un essai à l'autre, faux serveur compris ; borne 6 blocs.
  Débit : un bloc à la fois ; le parallélisme (deux blocs en vol, quatre transferts) viendra avec
  le ticket 022.
- Posé au ticket 014 : `read_link_states(client, my_files, ids) -> {LinkId: LinkState { parent,
  state }}` (lecture seule par lots, rien de déchiffré, permise partout comme un listing : sert à
  relire un nœud synchronisé absent du listing, § 7.2) ; `AuthenticatedClient::is_signed_out` (session morte, quel que soit
  le type d'erreur qui l'a portée : l'orchestrateur arrête tout).
- Posé au ticket 015 : `events.rs` — `latest_event(client, volume) -> EventId` et
  `events_since(client, volume, curseur) -> EventPage::{Events { events, next, pagination },
  Refresh { latest }}` (v2 : type et `LinkID` seuls ; `More`/`Refresh` lus en booléens ou en
  0/1 ; un événement au `LinkID` illisible reste dans la page, sans lien, pour ne jamais faire
  refuser la page entière — un curseur bloqué pour toujours) ; erreurs `CursorRefused` (2061),
  `VolumeUnavailable` (2501 hors HTTP 404 ; un 404 nu reste une erreur ordinaire) ; `EventId`
  (identifiant opaque, jamais comparé que pour l'égalité) ; routes ajoutées à la liste blanche
  (`GET drive/volumes/{id}/events/latest`, `GET drive/v2/volumes/{id}/events/{id}`, lectures).
  Dans `drive.rs` : `list_children(client, volume, dossier)` (IDs des enfants, toutes les pages,
  sans clé ; `list_folder` s'appuie dessus) et `read_nodes(client, compte, my_files, ids,
  clé_du_parent)` → `NodeRead::{Decoded, Locked(LockedNode { parent, kind, state, revision })}` :
  déchiffré seulement quand l'appelant donne la clé du parent. `ApiBase::target()`.
- Événements : § 7.2.
- Posé au ticket 022 : `SeenFile { link_id, parent, revision }` (un fichier tel que l'appelant
  l'a vu, sans son nœud déchiffré), `DriveClient::download_seen` et `upload_revision_seen`.
  `download` et `upload_revision` (sur un `RemoteNode`, pour `pdrive get`/`put --replace` et les
  tests) n'en sont plus que des enveloppes : la relecture par ID qui ouvrait déjà chacune de ces
  opérations vérifie la place et la révision, et déchiffre ce que l'opération demande. C'est ce
  qui permet à la synchronisation de ne plus garder aucun nœud de fichier en mémoire (§ 5).

Mémoire : **un bloc à la fois, un transfert à la fois**, ≈ 20 Mio de tas au pic, envoi comme
téléchargement, quelle que soit la taille du fichier. Le plan initial (deux blocs en vol par
transfert, quatre transferts simultanés) est **abandonné** (consigne de Louis du 01/12, BRIEF :
pas de transferts parallèles vers Proton). Mesuré au ticket 022 (binaire release contre le faux
serveur, `VmHWM` du processus entier) : 64 Mio et 5 Gio se téléchargent avec le même pic
(42,1 et 38,4 Mio ; 5 Gio en 17,4 s) et s'envoient avec le même pic (43,1 et 43,3 Mio ; 5 Gio en
33,4 s, depuis un fichier creux).

**Limite connue, non traitée** : `XAttr` est limité à 65 535 octets
(`ExtendedAttributesMaxSizeInBytes` des clients web, sans dire s'il compte le clair, le
compressé ou l'armure) et `BlockSizes` y grandit d'environ 8 octets par bloc de 4 Mio. Au-delà
d'environ 30 Gio, un envoi pourrait être refusé à la validation (brouillon supprimé, erreur
rapportée, aucune perte) au lieu d'être refusé d'avance. À vérifier dans le code des SDK si des
fichiers de cette taille deviennent un besoin.

---

## 5. Base d'état locale

SQLite dans `$XDG_STATE_HOME/pdrive/state.db` (mode 0600), WAL, `synchronous=FULL`, un seul
écrivain (le fil de contrôle du démon), verrou d'instance `flock` sur
`$XDG_STATE_HOME/pdrive/lock`. Aucune migration tant que rien n'est publié : un changement de schéma
change `SCHEMA_VERSION`, et une base d'une autre version est **refusée** (erreur qui demande
`pdrive reset`), jamais recréée en silence (B216) ; `reset` impose alors une resynchronisation par
fusion, sans suppression.

Posé au ticket 012 (`crates/pdrive/src/state.rs`) :

- Ouverture : dossier 0700, verrou `flock` non bloquant (`File::try_lock`) pris **avant** la base
  (une seconde instance échoue aussitôt : `Locked`), fichier créé 0600 par nous avant que SQLite
  ne l'ouvre (ses `-wal`/`-shm` prennent ce mode), puis, en **lecture seule** d'abord :
  `application_id` (`0x70647276`, « pdrv ») et `user_version` (= `SCHEMA_VERSION`, 1). Fichier
  vide → schéma créé dans une transaction ; autre version → `SchemaMismatch` ; autre application
  → `NotPdrive` ; fichier illisible ou `PRAGMA quick_check` différent de `ok` → `Damaged`. Dans
  ces trois cas la base reste octet pour octet ce qu'elle était (testé). Puis `journal_mode=WAL`,
  `synchronous=FULL`, `foreign_keys=ON`, chacun relu (refus explicite sinon).
- Écritures uniquement par `StateTransaction` (`BEGIN IMMEDIATE`) ; abandonnée sans `commit`, elle
  n'écrit rien. Lectures (`load_*`) validées entièrement : identifiants Proton revalidés comme
  ceux du serveur, `synced` reconstruit par `SyncedTree::new` (un état incohérent est une erreur,
  jamais réparé).
- Contraintes dans le schéma (tables `STRICT`) : une forme de ligne par sorte (dossier ; fichier
  lié ; fichier mis de côté), place unique (`coalesce(parent_id, 0), name`), lien unique,
  identité unique entre dossiers, parent existant (clé étrangère **différée** : les lignes d'un
  dossier mis à la corbeille s'effacent dans n'importe quel ordre, vérifiées au `commit`).
  `AUTOINCREMENT` : un identifiant de ligne n'est jamais réutilisé (une intention qui nomme une
  ligne effacée entre-temps ne peut pas en désigner une autre). Device, inode et tailles (`u64`)
  sont stockés bit pour bit dans des entiers signés.
- Tables posées : `settings`, `synced`, `remote_node`, `volume_state`, `intent` (+
  `intent_local`, `intent_remote`), `audit` au ticket 013, `retry` au ticket 014, `remote_dirty`
  et `folder_scan` au ticket 015 (`SCHEMA_VERSION` = 4), `exclusion` au ticket 019
  (`SCHEMA_VERSION` = 6, § 6.5) ; au ticket 027, `synced.remote_binding` (`bound`/`vacant`) et
  la ligne de dossier sans identité locale (dossier vacant, § 6.2) (`SCHEMA_VERSION` = 7).
- `remote_dirty` (ticket 015) : `link_id`, `reason` (`verify` < `deleted` < `enumerated` <
  `created` < `updated` : deux marques se fondent dans la plus forte), `first_seen_at` (la
  patience de 15 min compte d'ici), `not_before` (relance et recul, qu'une nouvelle marque avance),
  `read_after` (plancher du délai de relecture, qui ne recule jamais), `attempts`, `absent_since`
  (première relecture qui n'a pas trouvé un nœud connu). Pas d'indices de l'événement (parent,
  corbeille) : seul l'état relu décide. `mark_dirty` fusionne dans la transaction (fonction
  `mark` du moteur). `folder_scan` : `link_id`, `depth` (`shallow`/`deep`, le plus profond
  l'emporte). `prune_gone_mirror_nodes` efface les verdicts qu'aucune ligne `synced` ne nomme.
- `retry` (ticket 014) : `subject` (clé texte stable d'un cycle à l'autre, le plan n'ayant pas
  d'identité : `synced:<id>` pour une ligne, `local:<chemin>` pour un nœud local pas encore
  synchronisé, `remote:<lien>` pour un nœud distant), `path` (affichage), `attempts`,
  `next_attempt_at` (1 min après le premier échec, doublé, plafonné à 1 h :
  `retry_delay_seconds`), `last_error`. `record_failure` / `clear_failure` (dans la transaction
  du succès) / `load_failures`. Le démon (017) s'en servira pour l'échéance ; `sync --once` ne
  réessaie pas dans la même exécution ce qui a échoué, mais réessaie à l'exécution suivante.
- `audit` (ticket 013) : `at` (secondes Unix), `event` (`trashed_locally` avec sa place dans la
  corbeille XDG, `trashed_remotely`, `conflict_copy` avec le chemin de la copie), `subject` (le
  chemin relatif à la racine, en octets : un reste de `.pdrive/tmp/` peut avoir un nom non
  UTF-8), `destination`, `cause` (`deleted_remotely`, `deleted_locally`, `edit_conflict`,
  `edited_during_download`, `left_by_interrupted_replacement`) ; la forme est vérifiée par la base
  (une destination exactement pour les deux événements locaux). `record_audit` dans la
  transaction qui clôt l'intention, `prune_audit(maintenant − AUDIT_RETENTION_SECONDS)` (90 jours),
  `load_audit`.

| Table | Contenu |
| --- | --- |
| `settings` | racine locale (chemin, `dev`, `ino`, identifiant du marqueur `.pdrive/root-id`), dossier distant synchronisé (`volume_id`, `share_id`, `root_link_id`, chemin d'affichage), nom d'hôte. (Le `ClientUID` de ce poste vit avec la session, § 4.2 : les commandes de diagnostic, sans base d'état, en ont besoin aussi.) |
| `synced` | **Dernier état synchronisé**, un nœud par ligne : `id`, `parent_id`, `name` (octets, UTF-8 valide), `kind` (fichier/dossier), identité locale (`dev`, `ino`), `link_id` (unique), et pour un fichier : `size`, `mtime` local (secondes et nanosecondes), `sha1` du clair, `revision_id` distant — ou, à la place de l'identité et de la signature locales, l'état **« mis de côté »** (`SetAside`, ticket 010) : pdrive a renommé la version locale en copie de conflit, la place est vide de son fait, ce n'est jamais une suppression de l'utilisateur (depuis le ticket 027, aussi un fichier qu'un dossier en cours de restauration va remettre) ; un dossier peut de même perdre son identité locale (**dossier vacant**), et toute ligne porte `remote_binding` (`bound`, ou `vacant` : supprimé à distance, pdrive l'y remet), § 6.2. Contrainte `UNIQUE(parent_id, name)`, tenue après **chaque** action (§ 6.3, ordre). L'identité locale est unique entre dossiers, et un dossier ne partage la sienne avec aucun fichier ; deux fichiers peuvent la partager (les liens d'un fichier à liens multiples, synchronisés par chemin, une ligne chacun : ticket 011) — pas d'index `UNIQUE` sur `(dev, ino)`. |
| `remote_node` | **Miroir distant** du périmètre (note 10 § 10.2) : `link_id`, `parent_link_id`, `kind`, `presence` (`active` ; `pending` : sous un dossier qui a reçu un verdict, pas encore relu — ni présent ni parti, le moteur le gèle ; ou le verdict qui l'en a sorti : `trashed`, `left_scope`, `confirmed_absent` — la preuve `RemoteGone` du moteur, gardée tant qu'une ligne `synced` nomme le nœud), `name` (le nom déchiffré tel quel, même inapplicable ; `NULL` = indéchiffrable), pour un dossier `listing` (`complete`/`unknown` + raison ; un dossier qui vient d'apparaître est `unknown` tant que ses enfants n'ont pas été listés), pour un fichier `revision_id`, `previous_revision_id`, `size`, `sha1` (absents sans xattr), `seen_generation`. Aucun chemin stocké. Les types (`MirrorNode`…) sont ceux du moteur (`remote_decision`). `state::remote_observation(racine, miroir)` en fait l'observation du moteur (fonction pure). |
| `volume_state` | curseur d'événements (`NULL` avant l'amorçage), mode (`Bootstrap`/`Steady`/`Resync`, le `RemoteMode` du moteur ; un arrêt est un état du démon, pas du miroir), génération, `renewed_at` (heure Unix où le dernier amorçage ou renouvellement a posé le curseur : plancher des relectures, § 7.2 ; schéma 5, ticket 017). |
| `remote_dirty`, `folder_scan` | nœuds distants à relire par ID et dossiers à examiner (note 10 § 10.2, ticket 015), écrits dans la même transaction que ce qui les a marqués (curseur compris). |
| `intent` | journal des effets de bord en cours (§ 9) : la sorte d'action (`upload`, …, `conflict_copy`), les chemins locaux à rescanner (`intent_local`, ordonnés) et les liens distants à relire (`intent_remote`, complétés par `add_intent_link` dès qu'un lien est connu, le brouillon d'un envoi) ; pour un renommage en copie de conflit, le chemin de la copie, l'identité attendue et la ligne mise de côté (pas une clé étrangère : la ligne peut avoir disparu à la reprise). |
| `exclusion` | dossiers exclus (synchronisation sélective, ticket 019) : `link_id` (clé : l'exclusion suit le dossier quand un autre client le déplace, et survit à une mise à la corbeille suivie d'une restauration, même lien), `path` (le chemin sous lequel il a été exclu, montré quand le miroir ne le place plus), `stage` (`removing_local` : enregistrée, copie locale pas encore à la corbeille, lignes `synced` gardées ; `active`). `reset` la garde (choix de l'utilisateur). La cause d'audit `excluded` dit une copie locale mise à la corbeille par une exclusion. |
| `retry` | échecs par élément : tentatives, prochaine échéance, dernière erreur. |
| `audit` | une ligne par action destructrice ou de conflit : date, action, chemin, cause. Conservée 90 jours. |

Les noms de fichiers sont en clair dans la base, comme ils le sont sur le disque ; le contenu et
les clés n'y sont jamais.

L'observation locale (arbre scanné) est en mémoire : environ 200 octets par entrée, soit 20 Mio pour
100 000 fichiers. Elle est reconstruite au démarrage par un scan complet. Mesuré au ticket 012
(`tests/scan_large.rs`, build de test non optimisé) : 50 000 fichiers en 0,2 s, 148 octets par
entrée gardés (7,1 Mio), pic de 13,1 Mio pendant le scan.

Revu au ticket 022 (mesures en release sur 2 500 fichiers en 100 dossiers, `tests/scale.rs`) :

- **Identifiants partagés** : `LinkId` et `RevisionId` du moteur sont des `Arc<str>` (une copie
  est un compteur, pas 120 octets de tas) ; `SharedIds` (`state.rs`) fait qu'un cycle charge
  chaque identifiant une seule fois pour l'état synchronisé et le miroir
  (`load_synced_sharing`, `load_mirror_sharing`). Le miroir passe de 549 à 188 octets par entrée,
  l'observation distante de 604 à 218.
- **Plus de copies par cycle** : l'orchestrateur ne clone plus l'état synchronisé (il prend
  les lignes une fois le plan fait, `SyncedTree::into_nodes`) et libère les copies du cycle
  précédent avant les chargements du suivant.
- **Aucun nœud de fichier gardé par l'adaptateur Proton** : il ne garde que les dossiers (leurs
  clés évitent les dérivations répétées) ; un téléchargement ou une nouvelle révision nomme le
  fichier par la place et la révision du miroir (`SeenFile`, § 4.5 ; le port `RemoteDrive` reçoit
  le parent attendu), un déplacement ou une corbeille relit le nœud. Chaque fichier lu gardait
  ≈ 5 Kio (la clé déverrouillée d'un dossier, 2 Kio, était en place dans chaque `ListedNode`).
  Les 100 éditions passent de 1 413 à 1 215 requêtes.
- Mesures (`VmHWM` du binaire, tas en processus) : premier envoi 30,1 Mio (44,0 avant), premier
  téléchargement 26,4 Mio et 10,5 Mio de tas (20,7 avant), exécution sans changement 23,9 Mio,
  5,9 Mio de tas, 0,1 s et 11 requêtes sans aucune liste de l'arbre.

**Limite connue** (consigne de Louis du 01/12 : pas d'exigence de montée en charge) : le tas
d'une exécution croît d'environ 2,4 Kio par entrée sans changement et de 4,2 Kio pendant un
premier téléchargement — par extrapolation, ≈ 250 Mio et ≈ 420 Mio de pic à 100 000 fichiers,
au-dessus des 200 Mio visés au départ. Les plus gros postes, à 2 600 entrées : `reconcile`
(≈ 1 Kio par entrée au pic), la validation de `SyncedTree::new` (≈ 1 Kio au pic), l'état
synchronisé gardé (538 octets), l'observation distante (218), le scan (209), le miroir (188) ;
le coût d'un très gros dossier exclu (§ 6.5) n'a pas été mesuré. La mesure à 50 000 fichiers n'a
pas été menée à terme (arrêtée à la demande de Louis) : le premier envoi y dépassait 25 min contre
le faux serveur, sans qu'on sache encore quelle part revenait à pdrive.

---

## 6. Moteur de synchronisation (`pdrive-engine`)

### 6.1 Les trois états

- **Synchronisé** (`synced`) : ce que les deux côtés avaient en commun à la dernière synchronisation
  réussie de chaque nœud. C'est la seule source qui permet de distinguer « créé ici » de « supprimé
  là-bas ».
- **Local observé** : résultat du scan (chemins, `dev`/`ino`, type, taille, `mtime_ns`, SHA-1 calculé
  à la demande), avec pour chaque dossier un **statut de complétude** : `Complete`, ou
  `Unknown(raison)` si `read_dir`/`stat` a échoué. Un sous-arbre `Unknown` est gelé : rien n'y est
  supprimé, rien n'y est déduit.
- **Distant** : le miroir `remote_node`, tenu à jour par les événements et les relectures par ID.
  Un nœud peut être `Undecryptable` (jamais traité comme absent).

### 6.2 Appariement et deltas (purs)

Côté local, un nœud observé est apparié à une ligne `synced` par son **identité (`dev`, `ino`)** —
un renommage ou un déplacement garde l'inode. Repli : un fichier dont l'inode a disparu et dont le
chemin est repris par un nouvel inode est traité comme une **édition du même nœud** (enregistrement
d'éditeur : fichier temporaire puis `rename`). Fichiers à liens multiples (`nlink > 1`) : identité par
chemin. Côté distant, appariement par `link_id`.

Chaque côté produit pour chaque nœud un delta de type somme (pas de drapeaux combinables) :

```
enum Delta { Unchanged, Created, Deleted(Proof), Changed { content: bool, moved: Option<Move> } }
```

- Contenu changé (fichier) : local = `(size, mtime_ns)` différent de `synced` **et** SHA-1 différent
  (le hachage n'est calculé que si la signature rapide diffère) ; distant = `revision_id` différent
  **et** SHA-1 différent (une révision différente au même contenu met seulement `synced` à jour).
  Jamais le mtime distant. SHA-1 distant inconnu (révision sans `XAttr`, cas réel, § 4.5) : une
  révision différente compte comme un changement de contenu (on ne déduit jamais « même
  contenu » d'une absence).
- `Deleted` exige une preuve : local = absent d'un dossier `Complete`, ou absent sous un dossier
  lui-même supprimé localement (`AncestorDeleted` : le scan complet voit, par inode, tout ce qui
  en est sorti) ; distant = verdict de relecture par ID (corbeille explicite, sortie de périmètre,
  ou absence constatée deux fois), **nœud par nœud**. Sans preuve : `Unknown`, le nœud est gelé.
- **Contrat du miroir distant** (révisé au ticket 011, à tenir par le ticket 015) : un seul
  événement décrit le retrait de tout un sous-arbre (note 10) ; le miroir **cascade** ce verdict sur
  chaque descendant qu'il connaît (toute ligne `synced` en fait partie), et ne l'affirme qu'après
  avoir relu ce qui en est sorti. Le moteur ne déduit plus côté distant une suppression d'un ancêtre
  supprimé : un nœud sorti du dossier avant sa mise à la corbeille, puis absent du miroir, aurait
  été pris pour supprimé (et sa version locale mise à la corbeille) ; et la restauration d'un
  dossier (qui donne un nouveau lien à sa ligne) aurait fait perdre leur preuve à ses descendants,
  gelés alors pour toujours sans rapport. Un dossier distant mis à la corbeille dont un descendant
  synchronisé n'a pas encore de verdict n'est donc pas supprimé localement (`DeletionBlocked`,
  passager). Un refus 2500 (nom pris par un nœud que le miroir ne montre pas encore) nomme le
  lien en conflit : le miroir le relit.

Mis en œuvre au ticket 010 (`crates/engine/src/delta.rs`), avec en plus :

- l'ordre d'appariement : distant par `link_id` ; local par inode ; puis local par place, parents
  d'abord (sous le nom synchronisé : enregistrement d'éditeur et liens multiples ; **sous le nom
  et avec le contenu distants** : le nœud que pdrive restaurait localement quand il s'est arrêté
  avant de l'enregistrer, § 9) ; puis distant par place (sous le nom et avec le contenu locaux, à
  la place d'un nœud synchronisé dont la disparition distante est prouvée : le nœud que pdrive
  restaurait à distance). « Même contenu » = deux dossiers, ou deux SHA-1 connus et égaux ;
- la signature ne vaut que pour l'inode synchronisé : un nouvel inode sous le nom synchronisé
  (enregistrement d'éditeur) est toujours jugé sur son SHA-1, même à taille et mtime égales
  (`cp -p`, `rsync -t`), sans quoi une révision distante écraserait un contenu jamais envoyé ;
- signature locale différente et SHA-1 local inconnu : `Unknown(NeedsHash)`, le nœud attend ; le
  plan porte une **demande de hachage** (`Plan::hash_requests`) que l'observateur satisfait avant la
  réconciliation suivante (le hachage reste fait à la demande, jamais pour un fichier inchangé) ;
- nom local non UTF-8, nom distant inapplicable, indéchiffrable, parent distant inconnu (orphelin),
  inode réutilisé par un autre type : `Unknown` avec sa cause, gelé et signalé.

Revu au ticket 027 (défauts E1, E2, E5 de la revue du ticket 025) :

- **Place vacante du fait de pdrive, des deux côtés.** La ligne d'un fichier « mis de côté »
  (`LocalFileBinding::SetAside`) disait déjà qu'une absence locale était l'œuvre de pdrive. Il en
  existe maintenant l'équivalent pour un dossier (`LocalFolderBinding::Vacant` : la ligne perd son
  identité locale) et pour le côté distant (`RemoteBinding::Vacant`, colonne `remote_binding`) :
  le nœud a été supprimé de ce côté et pdrive est en train de l'y remettre. Le delta d'une telle
  ligne absente est `Delta::Vacant` (côté distant : seulement avec le verdict de suppression du
  miroir), jamais une suppression ; la réconciliation remet le nœud (cause `Vacant`, ou le
  déplacement ou l'édition de l'autre côté s'il y en a un, qui garde alors son héritage). Une
  ligne marquée retrouvée des deux côtés est réécrite par une adoption, qui efface la marque.
  Qui marque : l'exécuteur, dans la transaction de l'intention d'une **création de dossier qui
  restaure** (`CreateLocalFolder`/`CreateRemoteFolder`, champ `vacates`, § 9) — la ligne du
  dossier lui-même, et, quand il revient parce qu'il a été déplacé (ou avec un dossier qui l'a
  été), celles de tous les nœuds synchronisés en dessous qui ne sont pas de ce côté. Avant, ces
  enfants n'héritaient de la restauration (`Inherited`) que tant que le parent était restauré
  dans le même plan : une exécution arrêtée après la réécriture de la ligne du parent (échec d'un
  transfert, arrêt, crash) les voyait supprimés d'un côté et inchangés de l'autre, et les mettait
  à la corbeille au lieu de les remettre.
- **Appariement par la place des dossiers** (étapes 3b et 4) : être deux dossiers ne prouve rien
  (l'utilisateur a pu en créer un à cet endroit) ; un dossier n'est reconnu à sa place que si sa
  ligne est marquée vacante de ce côté, c'est-à-dire si pdrive était en train de l'y créer. Les
  fichiers gardent la preuve du SHA-1.
- **Dossier illisible** : tant qu'un dossier local est illisible (`Unknown`), aucune absence locale
  ne prouve une suppression (`UnknownCause::AbsentWhileAFolderIsUnreadable`, signalé
  `AbsentWhileAFolderIsUnreadable`) : un fichier déplacé dans ce dossier aurait été mis à la
  corbeille de Proton. Coût assumé : un dossier durablement illisible gèle les suppressions
  locales (et les restaurations de ce qui a disparu) jusqu'à ce qu'il redevienne lisible. La
  variante plus fine (garder la preuve tant que chaque dossier illisible a son mtime enregistré)
  demanderait les mtimes des dossiers dans le scan et dans `synced` : non faite.

### 6.3 Réconciliation

Fonction pure `reconcile(synced, local, remote, label) -> Plan` (ticket 010 ; `label` = nom de
l'appareil et date-heure locale des copies de conflit, fournis par l'appelant : le moteur ne lit
pas l'horloge ; les dossiers exclus, `Exclusions`, depuis le ticket 019, § 6.5). Le plan est
**jetable** : recalculé à chaque cycle, jamais persisté (seul le journal d'intentions l'est, § 9).

| Local \ Distant | inchangé | créé | contenu changé | déplacé/renommé | supprimé |
| --- | --- | --- | --- | --- | --- |
| **inchangé** | — | télécharger / créer le dossier | télécharger la révision | déplacer localement | corbeille locale (garde-fous § 8) |
| **créé** | envoyer / créer le dossier distant | même nom : fusion (§ 6.4) | — | — | — |
| **contenu changé** | envoyer une révision | — | **conflit d'édition** sauf même SHA-1 | télécharger nulle part : déplacer localement puis envoyer la révision | **l'édition gagne** : réenvoyer comme nouveau fichier |
| **déplacé/renommé** | déplacer à distance | — | déplacer à distance + télécharger la révision | même destination : rien ; sinon **le distant gagne** (déplacement local annulé) | **le déplacement gagne** : réenvoyer à la nouvelle place |
| **supprimé** | corbeille distante (garde-fous § 8) | — | **l'édition gagne** : retélécharger | **le déplacement gagne** : retélécharger à la nouvelle place | les deux : oublier la ligne |

Règles générales (inspirées du moteur Windows et de Dropbox, note 07 § 5 et 10) :

- **Une édition ou un déplacement bat toujours une suppression.**
- **Suppression d'un dossier** : propagée nœud par nœud, du bas vers le haut. Un dossier n'est mis à
  la corbeille de l'autre côté que si tout son sous-arbre de l'autre côté est inchangé par rapport à
  `synced` et entièrement connu. Sinon les éléments vivants sont sauvés (le dossier est recréé du côté
  qui l'a supprimé avec seulement ce qui a changé) — c'est la correction des bugs B211/B214 de narrrl.
  Côté Proton, mettre un dossier à la corbeille emporte tout son sous-arbre, y compris ce que nous
  n'avons pas vu : on ne met donc à la corbeille un dossier distant que si le miroir de ce dossier est
  complet et à jour.
- **Pseudo-conflits** absorbés sans copie : mêmes changements des deux côtés (même contenu, même
  destination, double suppression).
- **Conflit d'édition** (et création/création de fichiers de même nom, contenus différents) : le
  **distant garde le nom**, la version locale est renommée en copie de conflit puis envoyée comme un
  nouveau fichier. Les deux versions existent des deux côtés ; rien n'est perdu.
- **Nom de la copie** (à la Dropbox, avec l'hôte pour départager deux machines, et l'heure pour deux
  conflits le même jour) : `rapport (conflicted copy machine 2026-11-28 143005).pdf` ; extension
  conservée ; nom tronqué à une frontière de caractère pour rester ≤ 255 octets ; collision → suffixe
  ` 2`, ` 3`… dans la parenthèse (`rapport (conflicted copy machine 2026-11-28 143005 2).pdf`).
  Pas d'extension pour un dossier, un fichier caché (`.bashrc`), un nom qui finit par un point, ni
  au-delà de 64 octets (`crates/engine/src/conflict_name.rs`).
- **Déplacement/déplacement** différents, **cycles** de déplacements : le distant gagne, le
  déplacement local est annulé (aucune donnée en jeu).
- **Création/création de dossiers** de même nom et même parent : fusion (le dossier local adopte le
  `link_id`) ; c'est aussi ce qui absorbe la course « l'événement de création de notre dossier arrive
  avant la réponse » (note 10 § 10.9).
- **Noms** : comparaison exacte des octets (Linux et le `Hash` de Proton sont sensibles à la casse et
  ne normalisent pas l'Unicode). Un nom distant contenant `/` ou NUL, égal à `.`/`..`, ou de plus de
  255 octets est **inappliquable** : le nœud est signalé (`filestatus` : « unsyncable ») et son
  sous-arbre gelé, jamais supprimé à distance. Un nom local non UTF-8 est inappliquable de la même
  façon. Liens symboliques, tubes, sockets, périphériques, et tout ce qui est sur un autre système de
  fichiers que la racine : ignorés et signalés, jamais suivis.
- **Mise en œuvre (ticket 010, `crates/engine/src/reconcile.rs`)** en deux temps. (1) Un **arbre
  cible** : chaque nœud (synchronisé, nouveau d'un côté, ou paire fusionnée) reçoit un sort —
  gardé (place et contenu attendus des deux côtés), parti (à mettre à la corbeille de l'autre côté),
  oublié (supprimé des deux côtés), en attente (suppression impossible sans risque :
  `DeletionBlocked`) ou gelé. Les règles ci-dessus s'y appliquent dans l'ordre : gel de ce qui ne
  peut être connu (et de tout ce qui pend dessous, dans l'arbre synchronisé, local, distant ou
  cible), fusion des créations, matrice, cycles (le distant gagne : les déplacements locaux du cycle
  sont annulés), vie des suppressions (de bas en haut ; un dossier supprimé d'un côté et déplacé de
  l'autre revient **avec tout ce qu'il contenait** ; un dossier dont une ligne synchronisée
  descendante est gelée n'est ni mis à la corbeille ni oublié), collisions de noms. (2) Un **plan
  ordonné**, obtenu en simulant les deux côtés action par action : chaque action nomme ses chemins
  tels qu'ils seront quand elle s'exécutera, porte l'état attendu (§ 8.1) et la liste
  `depends_on` des actions antérieures dont elle a besoin (parent créé ou déplacé, nom libéré,
  sous-arbre vidé de ce qui en sort) ; l'exécuteur saute les dépendantes d'une action échouée et
  continue le reste. Le plan est valide exécuté dans l'ordre, une action à la fois.
- **Actions** : `Adopt` (ligne `synced` complète, sans effet de bord), `Forget`, `Upload`,
  `UploadRevision`, `Download`, `DownloadRevision`, `CreateLocalFolder`, `CreateRemoteFolder`,
  `MoveLocal`, `MoveRemote`, `TrashLocal`, `TrashRemote` (avec les lignes qu'elles oublient),
  `RenameLocalToConflictCopy` (avec, pour un conflit d'édition, la ligne qui passe en « mis de
  côté »), `ReportUnsyncable`. Une création écrit une ligne neuve (`RowRef::New`) ou réécrit celle
  du nœud restauré (`RowRef::Existing`) ; un parent créé plus tôt dans le plan est désigné par
  l'action qui le crée (`CreatedBy`). La création d'un dossier restauré porte `vacates`, les
  lignes que l'exécuteur marque vacantes de ce côté avec son intention (ticket 027, § 6.2).
  Un déplacement n'écrit la place dans la ligne que quand les
  deux côtés y sont (`Completion::Records`) ; quand l'autre côté bouge plus loin dans le plan,
  rien (`RecordsNothing`) : un échec entre les deux replanifie depuis la vérité.
- **Contrainte d'unicité des lignes** : aucune action ne donne à une ligne une place qu'une autre
  ligne tient encore (échange de deux noms en cours) ; la ligne prend alors un nom caché libre
  (`.pdrive-swap-N-nom`), que le cycle suivant remplace par adoption (les deux côtés y sont).
- **Interblocages** (deux noms échangés, un nœud qui prend la place du dossier qui le contient, un
  dossier créé là où est assis un fichier qui doit y entrer) : un des nœuds est garé sous un nom
  caché libre `.pdrive-swap-N-nom`, puis rejoint sa place. La ligne d'un nœud garé dont l'autre côté
  est déjà à sa place enregistre la place de garage : un arrêt entre les deux laisse au cycle
  suivant un simple déplacement du côté garé. Précisé au ticket 011 (interblocages et boucles
  trouvés par les tests de propriétés) : un nœud **à mettre à la corbeille** qui occupe une place
  voulue est garé lui aussi (sa ligne avec lui, pour qu'un échec de la corbeille ne se lise pas
  comme un déplacement par l'utilisateur), puis mis à la corbeille depuis le garage ; un nom de
  garage évite aussi les places que tiennent des lignes ; une ligne déjà garée sous un nom de
  garage de ce nom y reste tant que sa place est tenue (par une ligne gelée, par exemple) au lieu
  d'en changer à chaque cycle ; la corbeille d'un dossier n'attend plus un descendant dont la ligne
  en est déjà sortie, mais attend tant qu'une ligne descendante y pend encore (une ligne orpheline
  rendrait `synced` invalide : mieux vaut `Stalled`, signalé).
- **Dépendances des lignes** (ticket 011) : une action qui donne à une ligne une place libérée plus
  tôt dans le plan (oubli, corbeille, déplacement) dépend de l'action qui la libère ; une ligne
  placée sous une ligne que le plan déplace, elle ou l'un de ses ancêtres, dépend de ces
  déplacements (sinon un échec laisserait
  deux lignes à la même place, ou un cycle de parents). Une révision (téléchargée ou envoyée)
  attend les déplacements de son propre nœud (un fichier téléchargé est un nouvel inode : un
  déplacement émis après lui attendrait l'ancien).
- Une ligne **mise de côté** retrouvée par l'appariement avec le contenu distant (téléchargement
  fait mais non enregistré, § 9) est adoptée, liée au fichier retrouvé.
- **Copies de conflit** : conflit d'édition → le distant garde son nom et sa place ; la version
  locale devient la copie **là où l'utilisateur l'a laissée** (son dossier local), puis est envoyée.
  Collision de noms → gagne le nœud déjà à cette place à distance, sinon celui déjà là localement ;
  un perdant local devient une copie de conflit (dossier compris, sans extension) ; un perdant
  distant face à quelque chose que pdrive ne déplace pas (lien symbolique, nœud gelé) est gelé et
  signalé (`NameTaken`), jamais renommé à distance.
- **`.pdrive`** directement sous la racine distante : réservé (la racine locale y garde les fichiers
  de pdrive), signalé, jamais téléchargé.
- **Ordre du plan** : créations de dossiers parent d'abord ; déplacements avant créations et
  suppressions ; mises à la corbeille du nœud le plus haut seulement ; un échec élague la descendance
  de l'action, le reste du plan continue.

### 6.4 Première synchronisation et fusion

Sans ligne `synced` (premier lancement, base perdue, réinitialisation), le moteur **fusionne** :
dossiers de même chemin appariés ; fichiers de même chemin et même SHA-1 (distant d'après les xattr)
appariés ; fichiers de même chemin et contenus différents → conflit d'édition ; un fichier sans SHA-1
distant connu → conflit (jamais d'adoption à l'aveugle, bug B248). **Une fusion ne supprime jamais
rien.** C'est aussi la sortie non destructive de tout garde-fou : `pdrive reset` vide `synced` et
refusionne.

### 6.5 Synchronisation sélective (`exclude`)

Sémantique Dropbox : un dossier exclu reste dans le nuage et quitte le disque ; **une exclusion ne
produit jamais de suppression distante** (note 12 B197 : ajouter un motif d'exclusion mettait la
copie distante à la corbeille, « dans la base, absent du parcours » lu comme une suppression).
Mis en œuvre au ticket 019 (`crates/engine/src/exclusion.rs`, `crates/pdrive/src/sync/exclusion.rs`,
`crates/pdrive/src/exclude.rs`).

- **Par lien.** Un dossier est exclu par son `link_id` : l'exclusion le suit quand un autre client
  le déplace ou le renomme, et survit à une corbeille suivie d'une restauration. Seuls des dossiers
  s'excluent (dossiers synchronisés, ou dossiers du miroir pas encore téléchargés).
- **Le même filtre sur les trois états**, dans le moteur (`pair` et `reconcile` reçoivent
  `Exclusions`) : un nœud distant exclu ou sous un dossier exclu (`Anchoring::Excluded`) n'est
  apparié à rien et reste gelé (jamais téléchargé, jamais touché, ses événements sans effet) ; il
  **tient sa place** distante, si bien qu'un dossier qui le contient n'est jamais mis à la
  corbeille Proton (sa suppression locale est `DeletionBlocked` : le reste de son contenu part,
  lui reste dans le nuage, et revient avec ce qu'il contient si le dossier exclu est inclus de
  nouveau). Un nœud synchronisé qu'un autre client a déplacé dans un dossier exclu quitte la
  synchronisation comme un nœud sorti du dossier synchronisé (`DeletionProof::Excluded`) : sa
  copie locale va à la corbeille XDG si elle est inchangée (cause d'audit `excluded`, message
  `Moved to the trash: x (moved in Proton Drive into a folder excluded from the sync, where it
  stays)`), sinon l'édition gagne et est renvoyée comme un nouveau fichier — sauf si ce qu'il est
  devenu ne se sait pas (nom indéchiffrable ou inapplicable, autre type) : il reste alors gelé, sa
  copie locale gardée (peut-être la seule lisible, B212) et signalée sur sa ligne (trouvé par une
  campagne longue de la propriété). Une entrée locale à la
  place d'un dossier exclu (et tout ce qui est dessous) est gelée et signalée
  (`SelectiveSyncConflict`, « selective sync conflict ») : ni envoyée ni supprimée. Ces places sont
  calculées après l'appariement des créations (un dossier exclu dans un dossier créé des deux
  côtés est trouvé où le dossier fusionné est) et prises aux copies de conflit.
- **Le miroir suit aussi les sous-arbres exclus** (aucun changement à § 7.2) : `exclude remove`
  trouve tout de suite ce qu'il faut télécharger. Le coût (relectures des événements d'un dossier
  exclu) n'a pas été mesuré (limite connue, § 5). Une ligne `synced` oubliée garde dans le miroir son nœud
  encore actif (seuls les verdicts partent avec elle, et ce que pdrive met lui-même à la corbeille
  Proton) : sans cela, un fichier déplacé dans un dossier exclu par un autre client n'était plus
  connu du miroir et ne revenait jamais à l'inclusion (trouvé par la répétition de l'essai réel).
- **`exclude add <dossier>`** : le moteur décide (`exclusion::excludable`, pur) sur un scan neuf
  (haché là où la signature a changé : un fichier touché mais pas modifié reste synchronisé), la
  base et le miroir. Refusé, rien n'est changé, si le sous-arbre local n'est pas entièrement
  synchronisé : une entrée locale sans ligne (`is not in Proton Drive yet`), modifiée, déplacée ou
  supprimée ici et pas encore propagée, un lien symbolique, un nom non UTF-8, un dossier illisible,
  le dossier lui-même (ou un dossier au-dessus) déplacé d'un côté et pas encore synchronisé (le
  dossier doit être au chemin demandé des deux côtés), ou un nœud dessous que pdrive ne peut pas
  vérifier dans Proton Drive (`cannot be checked in Proton Drive` : nom indéchiffrable, absent du
  miroir…).
  Une modification distante pas encore téléchargée ne l'empêche pas (la version la plus récente est
  dans le nuage). Un dossier désigné par son chemin dans le miroir n'est « seulement dans Proton
  Drive » que si ni lui ni rien dessous n'a de ligne `synced` (sinon c'est un nœud synchronisé
  déplacé par un autre client, pas encore appliqué ici : refusé, `changed in Proton Drive` ; trouvé
  par une campagne longue : exclu par son nouveau chemin, il quittait le disque sans les
  vérifications ci-dessus). Sinon, deux étapes,
  chacune durable avant la suivante : (1) ligne `exclusion` en `removing_local` (les lignes `synced`
  gardées : elles sont ce que la copie locale doit encore être) ; (2) le dossier local vers la
  corbeille XDG, revérifié contenu compris (`TrashExpectation`, comme `TrashLocal`), puis **une**
  transaction oublie les lignes du sous-arbre (et leurs échecs `retry`), passe l'exclusion en
  `active` et écrit la ligne d'audit. Le ticket 019 a inversé l'ordre prévu (oubli des lignes dès
  la première transaction) : avec les lignes gardées, une reprise sait encore vérifier la copie
  locale, et un abandon laisse la synchronisation telle qu'elle était. Un refus de la corbeille
  (dossier changé entre-temps, aucune corbeille) abandonne l'exclusion, rien n'est enlevé. Une
  corbeille en échec est jugée sur un nouveau scan, comme à la reprise (`removal`) : une copie
  locale déjà partie (renommée dans la corbeille, puis un `fsync` en échec) termine l'exclusion,
  sans ligne d'audit (sa place dans la corbeille n'est pas connue) ; l'abandonner aurait gardé des
  lignes sans copie, lues au cycle suivant comme une suppression locale, et le dossier serait parti
  dans la corbeille Proton (ticket 027). Un dossier
  seulement dans Proton Drive est exclu en une transaction ; un dossier déjà exclu ou sous un
  dossier exclu ne change rien.
- **Reprise** (`exclusion::resume`, à la fin de `sync::recover`, avant `exclude add` sans démon,
  et au début de chaque `sync_once` — une requête quand rien n'est à mi-chemin ; un `exclude add`
  du démon dont la corbeille a échoué sans que le dossier puisse être réexaminé laisse
  l'exclusion en `removing_local` après la reprise de démarrage, et un plan lirait l'absence de la
  copie locale comme une suppression à reporter dans Proton Drive) :
  une exclusion restée en `removing_local` est terminée si la copie locale est encore telle que
  synchronisée (corbeille, puis transaction) ou déjà absente (transaction seule), et abandonnée
  sinon (ligne `exclusion` effacée : les lignes `synced` sont intactes, la synchronisation reprend
  comme avant, rien n'est enlevé ; problème `not excluded after all`). Le moteur ne voit une
  exclusion qu'`active`.
- **`exclude remove`** : la ligne `exclusion` effacée ; le sous-arbre redevient un « créé distant »
  et se télécharge ; un dossier local de même nom est fusionné (création/création, § 6.4).
- **Sorties** (calquées sur `dropbox exclude`, chemins relatifs à la racine, triés) : `Excluded:`
  puis les dossiers exclus (`list`, `add`), `No directories are being excluded.`, `No longer
  excluded:` puis les dossiers inclus de nouveau ; chaque refus sur la sortie d'erreur, code 1.
  Les dossiers sont montrés où le miroir les place maintenant, sinon sous le chemin enregistré.
- **`filestatus`** d'un dossier exclu ou d'un chemin dessous : `excluded` (même une entrée locale en
  conflit de synchronisation sélective : le problème est dans `status`).
- Limites connues : le scan local parcourt encore une entrée en conflit de synchronisation
  sélective (sans la synchroniser) ; les exclusions imbriquées sont gardées
  telles quelles (inclure le parent laisse l'enfant exclu) ; un dossier exclu dont un ancêtre est
  absent du miroir sans preuve n'est plus reconnu comme exclu, mais comme orphelin (gelé, jamais
  supprimé) : sa place locale n'est alors plus réservée, et un dossier local créé là serait envoyé
  puis refusé par Proton (nom pris, 2500), ce qui replanifie.

### 6.6 Décisions sur les événements distants

Fonction pure `decide(marque, miroir[id], nœud relu, périmètre, maintenant, génération) ->
Décision`, table de la note 10 § 10.4 (apparu, restauré, déplacé, contenu modifié, corbeille, sortie
de périmètre, lecture périmée → replanifier, brouillon → replanifier, indéchiffrable → gardé tel
quel). Mise en œuvre au ticket 015 (`crates/engine/src/remote_decision.rs`), avec :

- **les types du miroir** (`MirrorNode`, `MirrorKind`, `MirrorPresence` dont `Pending`,
  `Generation`, `UnixSeconds`), que la base stocke ;
- `ingest(page)` : une marque par lien nommé (type inconnu compris : relire est toujours sûr) ; un
  type connu sans lien perd l'attribution (`Attribution::Lost` → `Resync`) ; un type inconnu sans
  lien est ignoré ;
- `mark(ligne?, lien, raison, maintenant, read_after)` : fusion idempotente (S6) ; la raison la plus
  forte, la première absence et la patience gardées ; le recul avancé par toute nouvelle marque ; le
  plancher `read_after` ne recule jamais (une vérification n'anticipe pas la relecture qu'un
  événement attend) ;
- `ancestry(parent, racine, miroir, placements frais)` : remonte les parents, les lectures fraîches
  d'abord (un ancêtre relu à la corbeille l'emporte sur le miroir), le miroir sinon ; rend
  `Inside`, `UnderTrash`, `Outside`, `MissingAncestors` (dans le périmètre sous des dossiers que le
  miroir ne connaît pas : à relire d'abord, pour qu'aucun nœud ne pende sans parent), `Unsettled`
  (contradiction, cycle, plus de 64 niveaux) ou demande la place d'un ancêtre inconnu ;
- `decide` : absent et connu → `AbsentOnce` puis, à 30 s au moins, `Gone(ConfirmedAbsent)` ;
  absent et inconnu → relu pendant 15 min (30 s, puis doublé) si un événement l'annonçait, sinon
  rien ; brouillon → même patience ; corbeille, sous un dossier à la corbeille ou hors périmètre
  et connu → `Gone(Trashed | LeftScope)` ; dans le périmètre et nouveau ou revenu d'un verdict →
  `Upsert` (dossier : contenu `Unknown` jusqu'à son examen `Deep` ; de même un fichier connu
  relu comme un dossier, ticket 027 — Proton n'est pas censé changer le type d'un lien, mais un
  dossier dont personne n'a listé les enfants n'est jamais `Complete`) ; connu et différent →
  `Upsert` (révision précédente gardée), sauf la révision d'avant relue (lecture périmée, S9 :
  relu pendant la patience) ; identique → `Seen` (l'écho, S8 ; un dossier mis à jour par un
  événement est examiné `Shallow`). Un nom indéchiffrable entre dans le miroir comme tel : le
  moteur gèle le nœud et le signale (« quarantaine », S12), rien n'est supprimé ;
- `examine(dossier, IDs listés, miroir)` : nouveaux (à relire), manquants (à vérifier par ID,
  jamais retirés : S3), vus, sous-dossiers vus (examen `Deep`) ; `descendants` : ce qu'un verdict
  sur un dossier atteint.

### 6.7 Garde-fous (purs, testés comme tels)

- **Racine** : si la racine locale n'existe plus, a changé de `(dev, ino)`, n'a plus son marqueur
  `.pdrive/root-id`, ou est vide alors que `synced` ne l'est pas (point de montage démonté,
  dossier recréé) → arrêt, aucune action, état « intervention requise ». Même chose si le dossier
  distant synchronisé change d'ID ou de volume, est mis à la corbeille ou sort de « Mes fichiers ».
- **Suppressions en masse** : si un cycle veut mettre à la corbeille (d'un côté ou de l'autre) plus
  de 50 éléments ou plus de 10 % des éléments synchronisés, rien n'est supprimé ; le démon se met en
  attente (« N suppressions en attente de confirmation ») jusqu'à `pdrive resume --allow-deletions`
  ou disparition de la cause. Le reste de la synchronisation (créations, éditions) continue.
  Précisé au ticket 010 : on compte les **lignes** que les mises à la corbeille emportent (un dossier
  de 60 fichiers compte 61) ; la règle des 10 % ne joue qu'au-delà de **10 suppressions** (sinon
  supprimer 2 fichiers sur 5 demanderait confirmation ; les deux corbeilles les gardent de toute
  façon) ; ce qui dépend d'une action retenue est retenu aussi (`DependsOnHeld`, par exemple une
  création qui attendait le nom libéré).
- Tant que le mode distant n'est pas `Steady` (amorçage, `Refresh`), aucune suppression locale n'est
  exécutée.
- **Garage d'une corbeille retenue** (ticket 027, revue E3) : un nœud à mettre à la corbeille qui
  occupe une place voulue est d'abord garé sous `.pdrive-swap-N-…` (§ 6.3, interblocages), et sa
  corbeille dépend de ce déplacement. Quand la corbeille est retenue (suppressions en masse,
  miroir pas `Steady`), le garage l'est aussi, avec la même cause : sinon le dossier de
  l'utilisateur restait caché sous un nom de garage tant que la suppression attendait. Ce qui
  attendait la place libérée par le garage est retenu par `DependsOnHeld`.
- Mise en œuvre : `crates/engine/src/guards.rs` — `check_roots` (racine locale : présence, inode,
  marqueur, vidée alors que `synced` ne l'est pas ; dossier distant : volume, lien, corbeille,
  sortie de « Mes fichiers ») et `hold_deletions(plan, synced, mode, autorisation)`, qui rend le
  plan sans les actions retenues et la liste de celles-ci avec leur cause.

---

## 7. Détection des changements

### 7.1 Locale

- **Scan complet** au démarrage du démon (les changements faits pendant l'arrêt n'ont pas
  d'événement), après un débordement inotify (`IN_Q_OVERFLOW`), et toutes les 6 heures par sécurité
  (lecture des métadonnées seulement ; hachage seulement des fichiers dont `(size, mtime_ns)` a
  changé).
- Posé au ticket 012 (`crates/pdrive/src/local/scan.rs`, `scan(racine, HashPolicy)`) : par
  descripteurs (`openat(O_NOFOLLOW | O_DIRECTORY)` relatif au parent, `statx` sans suivre les
  liens, `rustix`), jamais un lien suivi ni un montage traversé (autre `dev`, ou
  `STATX_ATTR_MOUNT_ROOT` pour un montage lié du même système de fichiers). Chaque entrée : type,
  `dev`/`ino`, `nlink` (`> 1` → `HardLinks::Multiple`), taille, `mtime` à la nanoseconde ; le
  `ctime` sert aux contrôles (pas au moteur). **Un instantané ou rien** : un dossier n'est retenu
  que s'il n'a pas changé pendant sa lecture (identité, `mtime`, `ctime` identiques avant et
  après, aucune entrée disparue entre `getdents` et `statx` ; relu jusqu'à 3 fois), et quand tout
  l'arbre est lu, **chaque dossier est réexaminé** et doit être encore tel qu'il a été lu. Sans
  ce contrôle final, un fichier déplacé pendant le scan d'un dossier pas encore lu vers un dossier
  déjà lu ne serait dans aucune des deux listes, et se lirait comme supprimé (prouvé par un test
  de course qui tue le mutant). Un inode vu deux fois, un dossier disparu ou remplacé avant son
  ouverture : même verdict. L'arbre est alors reparcouru (3 fois au plus, hachages gardés en
  cache) puis le scan échoue (`ScanError::KeptChanging`) : jamais d'observation déchirée ;
  l'appelant réessaie plus tard. Dossier illisible (droits, E/S, trop de descripteurs) →
  `Unknown(raison)` pour son sous-arbre seulement ; racine illisible, absente ou qui n'est pas un
  dossier → erreur. SHA-1 en flux (tampon de 1 Mio) seulement pour un fichier dont la signature
  diffère de celle de `synced` pour le même inode, ou demandé par le plan précédent (par chemin),
  et seulement s'il n'a pas changé pendant la lecture (identité, taille, `mtime`, `ctime` avant
  et après, octets lus = taille) ; ouvert `O_NONBLOCK` (un FIFO substitué ne bloque pas) ; un
  fichier illisible est rapporté (`hash_failures`), son SHA-1 reste inconnu. Le marqueur
  `.pdrive/root-id` (128 bits aléatoires en hexadécimal, écrit `O_EXCL` et `fsync` par
  `create_root_marker`) et l'identité de la racine sont lus **par le même descripteur** que le
  contenu : `LocalScan::root_state()` alimente `guards::check_roots`. Un `.pdrive` qui est un lien
  ne vaut pas marqueur.
- Limite connue : un fichier déplacé **par l'utilisateur** dans un dossier qu'on ne peut pas lire
  mais où l'on peut écrire (droits `-wx`, rarissime) disparaît de l'observation alors que son
  ancien dossier est `Complete` : le moteur le lirait comme supprimé (vers la corbeille Proton,
  donc récupérable). Le moteur pourrait refuser les suppressions locales tant qu'un dossier
  `Unknown` est inscriptible ; non fait (cas jamais rencontré).
- **inotify** : une surveillance par dossier (ajoutée à la création d'un dossier), masque
  `CREATE | DELETE | MOVED_FROM | MOVED_TO | CLOSE_WRITE | MODIFY | ATTRIB | DELETE_SELF |
  MOVE_SELF`. Les événements ne servent qu'à marquer des chemins « sales » à rescanner (jamais à
  déduire une opération) ; la vérité est le rescan du dossier concerné. Si la limite
  `max_user_watches` est atteinte : scans périodiques (toutes les 5 min) et avertissement dans
  `status`.
- **Dossier refusé** (ticket 027, revue B6) : un `add_watch` refusé pour une autre raison que la
  limite (`EACCES` d'un dossier illisible, `ENOMEM`…) n'est plus tu. Le dossier est retenu
  (`Watches::unwatched`, avec l'erreur) et la couverture publiée devient
  `FoldersUnwatched { folders, first, reason }` (exécution complète toutes les 5 min comme pour la
  limite, avertissement au journal) ; un dossier disparu ou qui n'est plus un dossier (`ENOENT`,
  `ENOTDIR`, `ELOOP`) n'a rien à surveiller et n'est pas retenu. Les dossiers retenus sont
  réessayés **toutes les minutes** par le fil inotify (un `chmod +r` ne produit aucun événement
  pour qui ne surveille pas le dossier) : surveillé enfin, le dossier et ce qu'il contient sont
  rapportés comme changés (ils ont pu changer sans être vus) et la couverture redevient
  `Complete`. Retenu plutôt que « réessayer au prochain scan du dossier » : le scan appartient
  au fil de contrôle, la surveillance au fil inotify, et un essai par minute de quelques
  `inotify_add_watch` ne coûte rien. Un déplacement, un débordement ou la racine revenue
  resurveillent tout l'arbre et recalculent la liste.
- Posé au ticket 017 (`crates/pdrive/src/local/watch.rs`) : un fil dédié (le noyau est vidé même
  quand le fil de contrôle transfère), `rustix::fs::inotify` non bloquant et `poll(2)` à 1 s.
  Surveillances `DONT_FOLLOW | ONLYDIR`, jamais à travers un lien ni un autre système de fichiers,
  pas dans `.pdrive/` de la racine. Un dossier créé ou arrivé : surveillé avec tout son
  sous-arbre, ses fichiers rapportés comme « juste écrits » (ils l'ont peut-être été avant sa
  surveillance). Un dossier déplacé (`MOVED_FROM`/`MOVED_TO` de dossier), un débordement
  (`IN_Q_OVERFLOW`), la racine perdue puis revenue : **tout l'arbre est resurveillé** sous ses
  chemins actuels (les surveillances d'un dossier sorti de l'arbre sont retirées) ; débordement et
  racine revenue disent au démon que des événements ont été perdus (`EventsLost` : exécution
  complète). La couverture (`Complete`, `LimitReached`, `RootUnwatched`, `Unavailable`) est
  publiée à chaque changement ; hors `Complete`, le démon fait une exécution complète toutes les
  5 min, et `RootUnwatched` en demande une sur-le-champ (ticket 018 : la garde de racine l'arrête
  sans rien faire et `status` dit `Needs attention` au lieu de « à jour » pendant 5 min).
  **Le rescan est complet** : chaque exécution du démon reprend `sync_once`, scan complet
  compris (0,2 s pour 50 000 fichiers, ticket 012), au lieu d'un rescan partiel des dossiers
  sales ; la règle héritée du ticket 012 (source et destination d'un déplacement rescannées
  ensemble) est donc tenue d'office. Le rescan partiel attendra une mesure qui le justifie :
  au ticket 022, une exécution sans changement sur 5 000 fichiers (scan, garde, événements,
  réconciliation) prend 0,1 s en release et ne relit rien à distance (11 requêtes, aucune liste
  de l'arbre) ; son coût est sa mémoire (§ 5), pas sa durée.
- **Les écritures du démon lui-même** (ticket 026 : téléchargement publié, dossier créé,
  déplacement local, corbeille XDG) reviennent par inotify comme celles de l'utilisateur ; avant,
  chacune valait `Syncing` ~3 s et une exécution pour rien (2 requêtes à Proton). Le fil de
  contrôle regarde donc chaque chemin rapporté **avant** de le compter
  (`crates/pdrive/src/daemon/echo.rs`) : la base (`StateDb::recorded_along`, la ligne `synced`
  de chaque composant depuis la racine, jusqu'à la première absente) et le disque
  (`scan::look_along`, chaque composant par descripteur, sans suivre de lien, classé comme le
  scan le classe, jusqu'au premier absent ou qui n'est pas un dossier) doivent concorder
  composant par composant : même dossier (identité), même fichier (identité, taille, `mtime` à la
  nanoseconde, un seul lien), ou rien là où rien n'est enregistré ; et la racine doit être celle
  qu'enregistre la garde. Alors le scan n'y verrait aucun changement local : l'événement est
  ignoré (`<7>N local event(s) showed only pdrive's own writes`). Tout le reste compte comme
  avant : chemin nouveau, absent, modifié, d'un autre type, fichier mis de côté ou à liens
  multiples, `.pdrive/`, nom non synchronisable, erreur de base ou de disque. **Jamais un chemin
  écarté sans ce regard sur le disque**, fait après la lecture de son événement : une édition
  faite juste après un téléchargement (avant ou après son propre événement, avant ou après la
  transaction de l'exécution) diffère de ce que l'exécution a enregistré (l'état du fichier
  temporaire, relevé avant sa publication) et reste envoyée (test de course
  `an_edit_right_after_a_download_is_still_uploaded`). Le critère est celui du moteur (§ 6.2 :
  identité, puis signature `(taille, mtime)`), en plus strict ; il vaut pour tout chemin, pas
  seulement ceux que le démon vient d'écrire (une édition déjà envoyée par l'exécution pendant
  laquelle son événement attendait est ignorée de même). Écarté : la piste « exécution locale
  seule » (scan d'abord, Proton seulement si le scan diffère), qui ne réglait pas le `Syncing`
  transitoire.
- **Stabilité avant envoi** : un fichier n'est envoyé que s'il n'a reçu aucun événement depuis 2 s et
  que deux `stat` successifs concordent ; après l'envoi, s'il a changé pendant la lecture (taille,
  `mtime_ns`, `ctime`), la révision est considérée comme « déchirée » et un nouvel envoi est planifié
  (la base n'enregistre que ce qui a été lu, bug B40). Posé au ticket 017 : les chemins qui ont eu
  un événement depuis moins de 2 s sont passés à `sync_once` (`SyncOptions::settling`) et leurs
  `Upload`/`UploadRevision` sautés (avec leurs dépendantes) jusqu'à l'exécution suivante, que le
  démon programme quand ils seront calmes ; un fichier écrit sans fin ne retient que lui (une
  exécution a lieu au plus 10 s après un premier changement). Les deux `stat` : celui du scan et
  celui du descripteur ouvert (`open_source`). La lecture déchirée est détectée **avant** la
  validation : à la fin du contenu, `DiskSource` refait `statx` sur le même descripteur (identité,
  taille, `mtime`, `ctime`) ; un écart fait échouer la lecture, l'envoi est abandonné sans
  validation (`SourceChanged` → replanifier). Ticket 027 (revue B9) : cette erreur porte un type
  à elle (`local::fs::TornRead`, dans l'`io::Error`), et seule elle (avec un fichier plus long
  qu'annoncé) vaut `SourceChanged` ; une vraie erreur de lecture (`EIO`…) est un échec de
  l'action (table `retry`), et non plus trois replanifications suivies de « it kept changing ».
- Ignorés : `.pdrive/` à la racine (marqueur et fichiers temporaires), et c'est tout. Pas de liste
  d'ignorés heuristique (`*.tmp`…) : un vrai fichier ne doit jamais être exclu en silence (B95) ; la
  stabilité suffit pour les fichiers en cours d'écriture.

### 7.2 Distante

Algorithme de la note 10 § 10, mis en œuvre au ticket 015 (`crates/pdrive/src/sync/remote_mirror.rs`,
appelé au début de chaque cycle, après la garde de racine) :

1. **Amorçage** : sans curseur, `events/latest` est lu et enregistré (mode `Bootstrap`, génération
   + 1) avec un examen `Deep` de la racine, **avant** tout listing (S2).
2. **Ingestion** : chaque page d'événements devient des marques `remote_dirty`, **dans la même
   transaction** que le curseur qui la suit (S1), avance à vide comprise. `More` avec un curseur
   inchangé arrête la lecture (pas de boucle). `Refresh` (ou un curseur refusé en 2061, après
   relecture de `events/latest`) : curseur au dernier événement, mode `Resync`, génération + 1,
   examen `Deep` de la racine ; **le miroir n'est jamais vidé** (S13). Une panne (délai, 429, 5xx,
   réponse illisible) arrête l'exécution sans rien écrire ; `2501` arrête tout
   (`SyncError::VolumeUnavailable`), sans effet local (S5).
3. **Travail**, par tours : chaque dossier à examiner (enfants par IDs ; nouveaux à relire,
   manquants à vérifier, vus marqués vus — et relus aussi pendant un renouvellement, leurs
   événements étant perdus) puis chaque marque due, relue par lots de 100, les ancêtres inconnus
   placés en clair ; `decide` pour chacune, dans l'ordre, contre le miroir tel que les décisions
   précédentes l'ont laissé ; une transaction par lot. Un verdict sur un dossier passe ses
   descendants en `Pending` avec une marque `Verify` : chacun n'est retiré qu'après sa propre
   relecture (un nœud sorti du dossier avant la corbeille n'est pas parti). Pendant un
   renouvellement, un dossier mis à jour (déplacé) est examiné `Deep` lui aussi. Un nœud n'est
   pas décidé tant qu'un de ses ancêtres a une marque pas encore due (sa place relue pourrait
   retarder sur le changement de cet ancêtre) ; un nœud au nom indéchiffrable est placé sur les
   seules lectures fraîches, jamais sur le miroir (un ancêtre peut avoir quitté le dossier).
4. **Repos** : plus rien à examiner ni de marque due sur un nœud que le miroir suit (actif ou
   `Pending`) ; un miroir en renouvellement vérifie alors par ID chaque nœud non vu dans la
   génération, puis passe `Steady`. Les marques de liens que le miroir ne suit pas (création
   annoncée pas encore lisible, événement ailleurs sur le volume) sont relues pendant la patience
   et ne retiennent rien. Tant que le mode n'est pas `Steady`, aucune suppression locale n'est
   exécutée (`hold_deletions`). Les verdicts qu'aucune ligne `synced` ne nomme sont effacés.

**Délai de relecture** (trouvé par le test de modèle) : une relecture par ID peut retarder sur une
écriture que le flux décrit déjà (réplicas, note 10 § 8.2, I6) ; une lecture périmée identique au
miroir cacherait le changement pour toujours. Une marque d'événement n'est donc pas relue avant
`read_delay` (3 s contre Proton) ; pendant un renouvellement, **rien** n'est relu avant ce délai
compté depuis la mise en place du curseur (aucun événement ne corrigerait une lecture périmée d'un
changement antérieur ; `volume_state.renewed_at`, ticket 017 : compté avant depuis le début de
chaque exécution, le plancher reculait à chaque fois et le démon, qui n'attend pas, n'aurait jamais
fini un renouvellement — prouvé par un test). `sync --once` attend ces quelques secondes
(`Clock::wait_until`) plutôt que de les laisser à l'exécution suivante ; le démon ne les attend pas
et programme une exécution à l'échéance des marques ; les relances plus longues (absence à confirmer, patience)
restent pour la suivante, et la sortie le dit (`N change(s) in Proton Drive are still being
checked`, issue `Incomplete`).

**Écho** de nos propres écritures : chaque écriture distante enregistre son résultat dans le miroir
dans la transaction qui clôt son intention (envoi, révision, dossier créé, déplacement ; une mise à
la corbeille retire du miroir tout le sous-arbre) ; son événement relu donne `Seen`. Un seul
écrivain (`sync --once` est séquentiel : l'ingestion n'a jamais lieu pendant un effet) : la table
`own_op` de la note n'est pas nécessaire, l'intention suffit. Un effet replanifié ou en échec marque
ses liens à relire, et le lien qui tient un nom refusé en 2500 aussi : le cycle suivant relit au lieu
de se fier au miroir. L'arrêt brutal pendant une création de dossier (l'événement arrive avant la
réponse) se résout par fusion création/création (§ 6.3) : adoption, pas de doublon.

**Adaptateur Proton** : il garde chaque nœud déchiffré (clé de dossier comprise) ; un nœud relu dont
le parent n'est pas encore déverrouillé fait remonter sa chaîne de parents **en clair** jusqu'à un
dossier connu : s'il atteint la racine synchronisée, la chaîne est déchiffrée vers le bas ; sinon
(nœud ailleurs sur le volume) rien n'est déchiffré, seuls sa place et son état servent. Une écriture
sur un nœud que ce processus n'a pas encore lu le relit et le déchiffre à la demande. La chaîne est
lue par tranches de 64 parents jusqu'à son bout (dossier connu, sommet du volume, ou dossier déjà
vu : une boucle s'arrête), au plus 64 tranches (4 096 dossiers) ; coupée après 64, un nœud plus
profond se lisait comme ailleurs sur le volume, à chaque appel (ticket 027, revue B8). Limite
connue : l'ascendance du moteur (`remote_decision::MAX_DEPTH`, 64) ne place pas encore un nœud plus
profond que 64 dossiers sous la racine synchronisée (il reste « en cours de vérification »).

**Limites connues** : la vérification périodique facultative de la note (§ 10.6) n'est pas faite ;
la garde d'identité du volume au démarrage est celle de la racine (§ 6.7), sans état `Stopped`
persisté (un arrêt est un état du démon, ticket 017) ; une page bloquée (`More` sans avance) remet
la lecture des événements à l'exécution suivante, et les marques laissées par une exécution
précédente sont alors relues sans le délai de relecture (une lecture périmée est corrigée par ces
événements à l'exécution suivante).

---

## 8. Exécution et sûreté des effets de bord

### 8.1 Préconditions

Chaque action porte l'état attendu des deux côtés et le revérifie **juste avant** l'effet :

- local : le fichier ou dossier a toujours l'identité, la taille et le `mtime_ns` attendus ;
- distant : `CurrentRevisionID` (révision), `OriginalHash` (renommage, déplacement), état relu par ID
  avant une mise à la corbeille.

Un écart n'est pas une erreur : l'action est abandonnée, le nœud est marqué à revoir, le cycle
suivant replanifie avec l'état réel.

### 8.2 Écritures locales atomiques

- Téléchargement dans `<racine>/.pdrive/tmp/` (même système de fichiers), `fsync`, vérification
  complète (taille, SHA-256 des blocs, signature du manifeste, SHA-1 du clair).
- Posé au ticket 006 pour `pdrive get /distant <local>` (`pdrive/src/local/mod.rs`, `PartFile`) : le
  téléchargement s'écrit dans `<local>.pdrive-part`, créé en `O_EXCL` (un reste d'un essai
  interrompu est refusé, jamais réutilisé ni écrasé), supprimé à la moindre erreur ; s'il a
  vérifié : `fsync`, `renameat2(RENAME_NOREPLACE)` vers `<local>` (un fichier apparu entre-temps
  n'est jamais remplacé : erreur, part supprimé), `fsync` du dossier. Une cible qui existe déjà est
  refusée avant tout appel. Une cible qui est un dossier reçoit le fichier sous son nom (comme
  cp). En session importée, `get` passe par la garde bac à sable comme les écritures.
- Nouveau fichier : `renameat2(RENAME_NOREPLACE)` vers sa place (un fichier apparu entre-temps n'est
  jamais écrasé : conflit).
- Nouvelle version d'un fichier existant : `renameat2(RENAME_EXCHANGE)` entre le temporaire et la
  cible, puis contrôle de **l'ancien contenu sorti** : s'il correspond à `synced` (identité, taille,
  `mtime_ns`, **et SHA-1**, ticket 027), il est supprimé (cette version existe dans l'historique
  des révisions de Proton) ; sinon (édition locale arrivée pendant le téléchargement), il est placé
  en copie de conflit. La fenêtre « vérification puis remplacement » est ainsi fermée.
- `fsync` du dossier après chaque renommage. Les copies de conflit sont créées avec `O_EXCL` /
  `RENAME_NOREPLACE`.
- Posé au ticket 013 : le port `LocalFs` (`crates/pdrive/src/local/mod.rs`), son implémentation
  disque `DiskFs` (`local/fs.rs`) et son double en mémoire `MemoryFs` (`local/memory.rs`), tenus
  au même contrat par les mêmes scénarios (`tests/local_fs.rs`, chacun lancé sur les deux).
  Méthodes : `scan`, `create_temp` / `discard_temp`, `publish_new`, `replace`,
  `rename_to_conflict_copy`, `create_dir`, `move_node`, `trash`, `clean_temporaries`. Chemins
  parcourus depuis le descripteur de la racine, dossier par dossier (`openat(O_NOFOLLOW |
  O_DIRECTORY)`, même système de fichiers exigé, `.pdrive/` refusé) ; préconditions par `statx`
  sans suivre les liens, juste avant l'effet ; un écart est une erreur typée (`SourceChanged`,
  `Taken`, `ParentChanged`, `TargetChanged`, `Changed`) que l'orchestrateur traite en
  « replanifier », jamais en « forcer ».
  - Temporaires : `.pdrive/tmp/` (créé 0700 à l'ouverture, refusé si c'est un lien ou un autre
    système de fichiers), `part-<16 hex>` créé `O_EXCL`, mode 0666 moins l'umask.
  - `publish_new` : `fsync` du contenu, état du fichier lu **sur son descripteur avant** le
    renommage (une édition juste après la publication diffère donc de ce que `synced`
    enregistre : elle est vue), `renameat2(RENAME_NOREPLACE)`, `fsync` des deux dossiers.
  - `replace` : la cible doit être un fichier régulier ; le temporaire est d'abord renommé
    `swap-<16 hex>-<nom>` (`fsync`), puis échangé avec la cible (`RENAME_EXCHANGE`) : après un
    crash, un `swap-` est toujours une version sortie (ou un téléchargement vérifié) et part à la
    corbeille, un `part-` toujours un téléchargement et est supprimé. Ce qui est sorti est
    comparé à l'attendu (`SyncedVersion` : fichier régulier, identité, taille, `mtime` à la
    nanoseconde, **puis SHA-1 du contenu**) : égal → supprimé (version présente dans l'historique
    Proton) ; différent (édition en place, ou enregistrement atomique d'un éditeur = nouvel inode)
    → renommé en copie de conflit à côté (`conflict_copy_name` avec l'étiquette fournie, noms du
    dossier relus, `RENAME_NOREPLACE`, nom suivant si pris) ; à défaut, corbeille XDG ; à
    défaut, laissé dans `.pdrive/tmp/` pour le nettoyage du démarrage. Le résultat
    (`PreviousVersion`) dit lequel, pour la ligne `audit`.
  - **Le contenu prouve seul l'absence d'édition** (ticket 027 ; décision prise pour Louis, dont
    la priorité est de ne jamais perdre de données, contre le coût d'un hachage à chaque
    remplacement). Une édition qui garde la taille et remet le `mtime` d'origine (`cp -p`,
    `touch -r`, une application qui restaure ses dates) a la signature de `synced` : sur la seule
    signature, elle était supprimée définitivement. Avant l'`unlink`, la version sortie est donc
    relue et hachée (`hash_file` du scan : même descripteur, inchangée avant et après la lecture,
    octets lus = taille) et son SHA-1 comparé à celui de la ligne `synced` du nœud (l'exécuteur le
    lit dans `rows` ; le moteur ne planifie ce remplacement que si le contenu local est celui de
    la ligne). Différent, illisible, changé pendant la lecture, ligne sans hachage, ou version
    qu'on ne peut même pas examiner (`statx` raté) : **gardée comme une version éditée** (copie de
    conflit). Coût : une lecture du fichier remplacé, à chaque nouvelle révision téléchargée.
  - **Passé le renommage, jamais d'erreur** (ticket 027, revues B2, B4, B11). Une fois l'échange
    (`replace`) ou la publication (`publish_new`, `PartFile::publish` de `pdrive get`) faits,
    l'effet a eu lieu : un `fsync` raté devient `Durability::Unconfirmed { reason }` dans la
    valeur rendue (`Replaced`, `Published`), signalé à l'utilisateur
    (`Problem::NotDurable` : « written, but the disk did not confirm it… », avertissement de
    `pdrive get`), la ligne `synced` est écrite comme pour un succès. Avant, l'erreur faisait
    réessayer l'action alors que le téléchargement était en place, laissait la version sortie
    dans `swap-*` sans le dire, et un `pdrive get` relancé se voyait refuser « target exists ».
  - Une version sortie **inchangée** dont la suppression échoue est
    `PreviousVersion::UnchangedLeftInTemporaries` (« the version it replaced, the same as the
    previous version in Proton Drive, could not be removed… »), et non plus le message d'une
    version éditée (revue B5).
  - Un téléchargement qui n'a pas été échangé (échange raté, `fsync` raté juste avant) est déjà
    nommé `swap-` : il est supprimé, et si la suppression échoue il reprend un nom `part-` ;
    laissé en `swap-`, le nettoyage du démarrage l'aurait pris pour une version de l'utilisateur
    et envoyé à la corbeille XDG.
  - Pour les tests seulement, une couture (`local::DiskStep`, `injected_failure`, compilée à vide
    hors `cfg(test)`) fait échouer après coup le `fsync`, le `statx` de la version sortie,
    l'échange ou la suppression d'un temporaire, ce qu'un disque sain ne sait pas faire à la
    demande ; `MemoryFs::unconfirm_next_rename` fait de même pour l'orchestrateur.
  - Le dossier mis à la corbeille est revérifié **contenu compris** : `TrashExpectation::for_action`
    (pur) fait, depuis l'observation du plan, l'instantané du sous-arbre (chemins relatifs,
    identités, signatures des fichiers) ; il est refusé (`None`, donc pas de corbeille) si le
    sous-arbre contient un nom non UTF-8 ou un dossier illisible. Juste avant l'effet, le
    sous-arbre est relu par descripteurs et doit être identique.
  - Seules trois fonctions de production suppriment quoi que ce soit, vérifié par un test qui lit
    les sources (`tests/no_deletion.rs`) : `DiskFs::remove_temporary` (`unlinkat` relatif au
    descripteur de `.pdrive/tmp/`, jamais un dossier), `XdgTrash::release_reservation` (le
    `.trashinfo` que l'appel vient de créer, quand l'entrée n'a pas pu prendre sa place), et
    `remove_part` (le `.pdrive-part` de `pdrive get`, créé `O_EXCL` par le même processus).
  - Limites connues : la fenêtre entre la précondition et le renommage n'est pas fermée (un
    fichier remplacé pendant ces microsecondes serait déplacé à sa place : rien n'est perdu, le
    scan suivant le voit) ; une application qui garde le fichier ouvert et y écrit **après**
    l'échange écrit dans la version sortie, supprimée si elle était encore conforme à l'attendu
    (signature et contenu) au moment du contrôle (comme tout remplacement par renommage) ; le
  `mtime` d'un fichier
    téléchargé est l'heure de son écriture, pas celle de Proton (non demandé).
- Envoi : lecture en flux depuis un descripteur ouvert ; SHA-1 calculé pendant la lecture ; contrôle
  de stabilité après (§ 7.1).
- Posé au ticket 014 : `LocalFs::open_source(chemin, attendu)` ouvre le fichier par descripteurs
  (`O_NOFOLLOW | O_NONBLOCK`) et vérifie **sur ce descripteur** identité, taille et `mtime` (sinon
  `SourceChanged`) : ce qui est envoyé est le fichier vérifié. La ligne `synced` enregistre le
  fichier **tel qu'ouvert** (B40) : modifié pendant la lecture, il diffère de la ligne au scan
  suivant, qui le renvoie ; une taille changée arrête l'envoi (`SourceChanged`, rien de validé).
  Limite : un fichier modifié pendant l'envoi puis remis à sa date d'origine (même taille) ne
  serait pas renvoyé.

### 8.3 Corbeilles

- Suppression locale → `trash` côté Proton (récupérable depuis l'application web).
- Suppression distante → **corbeille XDG** (spécification freedesktop : `$XDG_DATA_HOME/Trash`
  avec `.trashinfo`, ou `$topdir/.Trash-$uid` si la racine est sur un autre système de fichiers que
  le dossier personnel) ; jamais `unlink`. Restaurable depuis Nautilus.
- Chaque mise à la corbeille, de chaque côté, écrit une ligne `audit` avec sa cause.
- Posé au ticket 013 (`crates/pdrive/src/local/trash.rs`, spécification freedesktop 1.0) :
  corbeille du dossier personnel (`$XDG_DATA_HOME/Trash`, ou `$HOME/.local/share/Trash`) si elle
  est sur le système de fichiers de la racine (périphérique du plus proche ancêtre existant, puis
  des dossiers `files/` et `info/` ouverts) ; sinon celle du `$topdir` de la racine (ancêtre le
  plus haut sur le même périphérique, ou racine d'un montage) : `$topdir/.Trash/$uid` si
  `$topdir/.Trash` est un vrai dossier avec le bit collant, sinon `$topdir/.Trash-$uid` (créé
  0700, refusé si c'est un lien ou s'il n'est pas à nous). Une entrée : `info/NOM.trashinfo`
  créé `O_EXCL` (0600), écrit, `fsync` du fichier et du dossier, **puis** le nœud renommé dans
  `files/NOM` avec `RENAME_NOREPLACE` (nom pris → réservation relâchée, `NOM.2`, `NOM.3`… ;
  jamais rien d'écrasé dans la corbeille), `fsync` de `files/` et du dossier d'origine. Un crash
  entre les deux laisse au pire un `.trashinfo` sans fichier, ignoré des navigateurs de
  corbeille, jamais un fichier sans information. `Path=` : chemin canonique d'origine (relatif à
  `$topdir` dans une corbeille de `$topdir`), octets hors de l'ensemble non réservé de la
  RFC 3986 et de `/` encodés `%XX` ; `DeletionDate=` : heure locale `AAAA-MM-JJThh:mm:ss`, fournie
  par l'appelant (`ConflictTime`, comme l'étiquette des copies de conflit). Pas de cache
  `directorysizes` (facultatif). Aucune corbeille utilisable → erreur `NoTrash`, le nœud reste en
  place : jamais de suppression à la place.
- **Heure locale** (décision du ticket 014, héritée des tickets 010 et 013) : `local_time.rs` lit
  la zone du système (`/etc/localtime`, `TZif` v1 à v3, RFC 8536) sans bibliothèque de dates : les
  transitions jusqu'à la dernière, puis la règle POSIX du pied de fichier (`Mm.w.d`, `Jn`, `n`,
  heures négatives ou au-delà de 24 h), pour les noms des copies de conflit et le
  `DeletionDate=` de la corbeille. Zone illisible ou incomprise → UTC (les noms restent valides,
  seule l'heure est décalée). `TZ` n'est pas lu (le service systemd ne le pose pas).

---

## 9. Reprise après crash

Ordre de durabilité d'une action : **(1) intention journalisée → (2) effet de bord → (3) une
transaction qui met à jour `synced` et le miroir et clôt l'intention.** Le plan, lui, n'est jamais
persisté.

Au démarrage : nettoyage de `.pdrive/tmp/` (les fichiers « sortis » par un `RENAME_EXCHANGE`
interrompu vont dans la corbeille XDG, jamais à la poubelle ; `LocalFs::clean_temporaries`,
ticket 013 : `part-*` supprimés, `swap-<hex>-<nom>` à la corbeille sous `<nom>`, tout autre nom
à la corbeille aussi — pdrive ne supprime jamais ce qu'il n'a pas nommé ; chaque entrée mise à
la corbeille donne une ligne `audit` `left_by_interrupted_replacement`, écrite par l'appelant),
puis chaque intention restante marque
ses nœuds à revérifier des deux côtés (rescan local, relecture par ID) et est supprimée. Le cycle
suivant replanifie à partir de l'état observé. Comme la réconciliation compare des états et que les
pseudo-conflits (même contenu, même dossier) sont absorbés, un effet de bord réalisé mais non
enregistré converge sans doublon ni perte :

| Crash entre… | Au redémarrage |
| --- | --- |
| validation d'une révision distante et (3) | les deux côtés ont changé vers le même SHA-1 → adoption |
| création d'un dossier distant et (3) | création/création de même nom → fusion |
| `RENAME_EXCHANGE` et (3) | contenu local = révision distante → adoption ; l'ancien contenu sorti → corbeille XDG |
| mise à la corbeille et (3) | relecture par ID : `Trashed` → la ligne est oubliée |
| restauration (nœud retéléchargé ou renvoyé du côté qui l'avait supprimé) et (3) | retrouvé par l'appariement à la place et avec le contenu de l'autre côté (§ 6.2) → adoption ; un dossier, seulement si sa ligne est marquée vacante de ce côté (ce que l'intention de sa création écrit, ticket 027) |
| création d'un dossier qui restaure et la restauration de ce qu'il contenait | les lignes de ce qu'il contenait ont été marquées vacantes de ce côté avec l'intention de sa création (ticket 027) : elles sont remises, jamais mises à la corbeille de l'autre côté |
| déplacement et (3) | les deux côtés à la même place → adoption |
| renommage en copie de conflit et (3) | **à fermer par l'exécuteur** : sans la ligne « mise de côté », le moteur voit la copie comme le fichier déplacé et édité, et fait une copie de la copie (rien n'est perdu, mais le nom est laid). À la reprise, une intention de renommage en copie dont la cible existe avec l'identité attendue enregistre la mise de côté avant toute réconciliation (ticket 014). |
| envoi partiel | brouillon resté côté serveur : supprimé au prochain envoi (même `ClientUID`) |

Les transferts ne reprennent pas au milieu d'un fichier après un redémarrage (aucun SDK ne le fait) :
ils recommencent.

Posé au ticket 014 (`crates/pdrive/src/sync/mod.rs`) :

- **Orchestrateur** (`sync_once`) : jusqu'à 20 cycles « observer (scan local + § 7.2) → gardes de
  racine → réconcilier (et, si le plan demande des hachages, hacher puis réconcilier à nouveau
  avant d'agir) → `hold_deletions` → exécuter dans l'ordre », jusqu'à un cycle sans rien à faire.
  Chaque action : intention dans sa propre transaction (frontière `BeforeIntent` puis
  `BeforeEffect`), effet par les ports (préconditions vérifiées juste avant), puis **une**
  transaction (`AfterEffect` puis `AfterTransaction`) qui écrit la ligne `synced` (insérée ou
  réécrite, parent `CreatedBy` résolu par l'action qui l'a créée), les lignes oubliées, le miroir,
  l'`audit`, efface l'échec `retry` du sujet et clôt l'intention. Un effet qui n'a pas eu lieu
  clôt son intention dans une transaction (et compte un échec s'il n'est pas un simple
  « replanifier »). Une action dont une dépendance a échoué, ou dont le sujet a échoué dans cette
  exécution, est sautée ; un sujet replanifié 3 fois dans une exécution (il ne cesse de changer)
  est signalé et laissé. Un `SignedOut` arrête tout. Proton qui ne répond pas à une écriture
  (`Unreachable` des erreurs d'écriture du port, ticket 027) arrête l'exécution comme une lecture
  sans réponse : le démon est `Offline`, pas `Error`. L'intention est close et ses liens marqués à
  relire dans une transaction, sans échec compté (aucun délai `retry`) : le démon relance dans le
  même processus, sans `recover`, et l'écriture a pu avoir lieu (création, déplacement, corbeille :
  la relecture ou les événements le disent, la création/création fusionne) ; un envoi n'est
  `Unreachable` qu'avant sa validation (un brouillon resté est supprimé au prochain envoi), une
  validation sans réponse reste `Unconfirmed`. Les échecs `retry` d'un sujet disparu partent : ceux
  d'une ligne oubliée dans la transaction qui l'oublie, ceux d'un chemin local au premier scan d'une
  exécution qui ne le voit plus (ou dans la transaction qui écrit une ligne à ce chemin).
- **Démarrage** (`recover`) : `clean_temporaries` (une ligne `audit` par reste mis à la
  corbeille), puis les intentions restantes : une copie de conflit dont la cible existe avec
  l'identité attendue enregistre sa ligne « mise de côté » (et son `audit`) avant toute
  réconciliation ; toutes les intentions sont closes, et **leurs chemins locaux sont hachés au
  premier scan** (`Recovery::verify`, `HashPolicy::and_paths`). Trouvé par l'injection de crash :
  sans ce hachage, un téléchargement publié mais non enregistré (crash entre `publish_new` et la
  transaction) restait un « nouveau fichier » au SHA-1 inconnu, que le moteur ne pouvait pas
  reconnaître comme le contenu distant (§ 6.2, appariement par place et contenu) : il en faisait
  une copie de conflit, la version distante se retrouvait deux fois. Puis `prune_audit`.
- Ticket 015 : les liens distants des intentions restantes sont marqués à relire par ID
  (`remote_dirty`, `verify`) dans la transaction qui les clôt ; le miroir les tranche au premier
  cycle. Les transactions du miroir ont leurs propres frontières de crash
  (`Boundary::BeforeMirrorWrite`, `AfterMirrorWrite`), que l'injection de crash parcourt aussi.

---

## 10. Démon

États publiés (ticket 018, `pdrive-engine::status`) : `Starting`, `UpToDate`, `Syncing(n)`,
`Paused`, `Offline(raison)`, `WaitingForConfirmation(n)` (suppressions retenues), `Incomplete(n)`
(« Synced, except N problems »), `NeedsAttention(raison)` (garde-fou déclenché, session expirée,
racine introuvable), `Error(raison)` ; et `NotRunning`, vu de la CLI.

Réseau et veille : une requête « sans réponse » (délai, connexion, 5xx, 429 une fois ses reprises
épuisées) fait passer à `Offline` avec sondage exponentiel (5 s → 5 min) ; un refus (4xx : 9001,
accès refusé, requête refusée) ou une réponse illisible, à `Error: …` avec le même recul (ticket
023). Un saut entre horloge monotone et horloge murale (sortie de veille)
déclenche une interrogation immédiate des événements et un rescan des dossiers sales. Rien n'est
déduit d'une panne.

systemd : `packaging/pdrive.service` (`Type=notify`, `ExecStart=%h/.cargo/bin/pdrive daemon`,
`Restart=on-failure`, `WantedBy=default.target` — et non `graphical-session.target`, qu'une session
Hyprland n'active pas forcément). `READY=1` est envoyé quand la base est ouverte ; `STOPPING=1` à
l'arrêt ; `SIGTERM` termine proprement (intentions conservées). Si le trousseau est verrouillé ou la
session absente, le démon attend et réessaie (ticket 020 : sans `--session-file`, `pdrive daemon`
prend la session du trousseau, sans jamais ouvrir de boîte de dialogue).

Posé au ticket 017 (`crates/pdrive/src/daemon/`) :

- **Fils.** *Contrôle* (seul à écrire la base et à se servir des ports ; transferts compris, un à
  la fois), *inotify* (§ 7.1), *signaux* (`signal-hook`), *IPC* (ticket 018, § 11 : un fil qui
  accepte, un par connexion). Un seul canal `mpsc` les relie au contrôle. Les
  **travailleurs** (transferts parallèles) et un **fil d'événements** séparé ne sont **pas
  faits, par décision** (consigne de Louis du 01/12, BRIEF : pas de transferts parallèles vers
  Proton, le limiteur n'est jamais relevé) ; de plus, tant que les transferts sont faits par le fil de contrôle, des pages d'événements
  lues en parallèle ne pourraient pas être ingérées plus tôt (le contrôle, seul écrivain, est
  occupé), et le parallélisme est à mesurer avant d'être payé en complexité. L'état est publié
  dans un instantané partagé (§ 11) et journalisé quand son état ou sa raison change.
- **Le travail** : une *exécution* est `sync_once` (scan complet, garde de racine, rafraîchissement
  du miroir, plan, actions, jusqu'au repos) ; un *sondage* lit une page d'événements sans rien
  écrire, pour savoir si une exécution vaut la peine (au repos, le démon coûte à Proton une
  requête par sondage). `sync::recover` une fois par processus, avant la première exécution ; son
  `Recovery` sert jusqu'à la première exécution qui aboutit.
- **Ordonnancement**, pur (`daemon/schedule.rs`, temps monotone écoulé depuis le démarrage, hasard
  en paramètre) : exécution au démarrage ; après un changement local, quand le dossier est calme
  depuis 2 s, ou 10 s après le premier changement ; un fichier retenu « en cours d'écriture » au
  début d'une exécution est repris à la fin de celle-ci si elle a duré plus que son délai de
  calme (ticket 027 : sur une machine chargée, il n'était plus jamais envoyé) ; sondage toutes
  les 30 s ±20 % (note 10 § 10.7),
  exécution si la page a des événements ; exécution de suite à l'échéance de ce qu'une exécution a
  laissé (marques distantes `remote_dirty.due_at`, échecs `retry.next_attempt_at`, jamais moins
  de 2 s : pas d'emballement), 10 s après un dossier qui « ne cessait de changer » pendant le scan ;
  exécution complète toutes les 6 h, ou 5 min si des dossiers ne sont pas surveillés. Les actions
  dont le sujet a une échéance `retry` future sont sautées avec leurs dépendantes
  (`Retries::WhenDue` ; `sync --once` garde `EveryRun`). Une horloge (`DaemonClock`) qui ne dort
  jamais : `wait_until` ne fait rien, l'échéance devient une minuterie.
- **Hors ligne** : une exécution ou un sondage que Proton laisse sans réponse
  (`SyncError::Unreachable`, `EventsError::Unreachable`) → `Offline (raison)` ; plus d'exécution,
  seulement des sondages après 5 s × {1, 1, 2, 3, 5, 8, 13, 21…} (au plus 5 min) ; la première
  réponse relance une exécution (les changements locaux gardés entre-temps). Le client HTTP fait
  déjà ses propres reprises (`Retry-After`, recul) à l'intérieur d'une requête.
- **Refus** (ticket 023) : `SendError::kind()` / `RequestError::kind()` (`pdrive-proton`) classent
  un échec en `FailureKind::NoAnswer` (transport, 5xx, 429 après ses reprises, page de mandataire
  5xx) ou `Refused` (tout autre code HTTP, corps illisible ou trop gros). Les erreurs du port
  distant qui arrêtent une exécution (`ObserveRootError`, `LatestEventError`, `EventsError`,
  `ReadNodesError`, `ReadPlacementsError`, `ListChildrenError`) ont deux variantes,
  `Unreachable` et `Failed` ; une réponse inattendue (corps non conforme, nœud indéchiffrable,
  pagination incohérente) est un `Failed`. `Failed` → `SyncError::Remote` → `Error: Proton
  Drive: …` (`<3>` au journal), **avec le recul du hors-ligne** et non la minute fixe des erreurs
  locales : redemander aussitôt serait refusé de nouveau (consigne de Louis : ne pas solliciter
  Proton pour rien). De même à la connexion (`ConnectionEnd::Refused`). Les écritures (actions) ne
  changent pas : un échec d'action, quelle qu'en soit la cause, est un problème de l'exécution
  et passe par la table `retry`.
- **Veille** : à chaque réveil (au plus toutes les 10 s), l'avance de l'horloge murale est comparée
  à celle de l'horloge monotone (`CLOCK_MONOTONIC` ne compte pas la suspension) ; un écart de plus
  de 30 s (ou une horloge murale qui recule) → sondage et exécution immédiats, même hors ligne.
- **Connexion** : session, clés, « Mes fichiers », dossier de test, racine résolue par son chemin et
  comparée au lien enregistré (≈ 10 requêtes, une fois par connexion). `SignedOut` (session
  expirée, révoquée, absente, mot de passe de clés refusé) → `Needs attention`, attente que le
  fichier de session ou l'élément du trousseau change (relu toutes les minutes, verrou de session
  relâché entre-temps pour que `pdrive login` puisse écrire ; ticket 020 ; le démon le tient
  encore le temps de relire le trousseau, jusqu'à 10 s : `pdrive login` attend donc le verrou
  jusqu'à 15 s, `LockWait::UpTo(LOGIN_LOCK_PATIENCE)`, au lieu de conseiller d'arrêter un démon
  qui attend justement ce login, ticket 027, revue A6 ; les autres commandes et le démon ne
  l'attendent pas, `LockWait::No`), jamais de
  rafraîchissement en boucle ; trousseau verrouillé, injoignable ou session tenue par un autre
  processus → `Needs attention`, nouvel essai une minute plus tard ;
  réseau → `Offline`, refus → `Error`, nouvel essai avec le même recul ; dossier local absent, racine changée ou
  garde de racine déclenchée (`Outcome::Stopped`) → `Needs attention`, tout est rouvert une minute
  plus tard (dossier local, connexion, résolution de la racine : un disque remonté, un dossier
  restauré) ; erreur de la base ou du dossier local → `Error`, nouvel essai une minute plus tard.
  Session importée : dossier de test absent, qui n'est pas un dossier ouvrable, ou plusieurs
  entrées de ce nom → `Needs attention` (seul l'utilisateur y peut quelque chose) ; son listing
  sans réponse → `Offline`, refusé → `Error`. Ces issues sont typées (`ConnectionEnd`, une issue
  du domaine et non l'erreur d'une fonction : `ended_by`, `open_target` → `Opened`, `run_sync` et
  `poll` → `Next`), leurs raisons sans le `Error: ` de la ligne de commande.
- **Arrêt** : au premier `SIGTERM`/`SIGINT`, `STOPPING=1`, puis l'exécution en cours s'arrête à sa
  prochaine frontière `BeforeIntent` ou `BeforeMirrorWrite` (comme un crash, journal cohérent ;
  une action commencée finit et s'enregistre). Après 10 s de grâce (`TimeoutStopSec=30`), ou à un
  second signal, le processus se termine où qu'il soit : chaque étape de la synchronisation est
  faite pour y survivre (§ 9), le redémarrage reprend de l'intention. Le drapeau d'arrêt est levé
  avant l'envoi du message `Stop`, et toute attente du contrôle (`wait`, donc `sleep`,
  `hold_while_paused`, `keep_until_saved`) le regarde d'abord : un `Stop` déjà consommé par une
  attente précédente n'est jamais perdu (sinon le démon dormait jusqu'à la grâce, sans retirer
  son socket ni dire `Stopped`). Les attentes rendent `Waited::{Continue, Stop}`.
- **Journal** sur stderr, une ligne par effet, problème nouveau (pas à chaque exécution), changement
  d'état (`Status: Up to date`, `Status: Offline (…)`, `Status: Needs attention: …`) ; préfixes
  `<3>`, `<4>`, `<6>`, `<7>`. Rien de la session ni des clés.
- **Essais** : `PDRIVE_DAEMON_TIMINGS` (`poll_ms=300,settle_ms=300,…`, y compris le délai de requête
  et le recul du client HTTP, et une limite de surveillances simulée) n'est accepté qu'avec
  `PDRIVE_API_URL` (faux serveur sur la boucle locale) : des délais courts ne visent jamais Proton.
  `crates/pdrive/tests/daemon.rs` : le binaire contre le faux serveur, qui sait s'arrêter et
  repartir sur le même port (`FakeProton::stop`/`restart`).
- Codes de sortie : 0 arrêté, 1 échec au démarrage (base verrouillée…), 2 non configuré, pas de
  session donnée, délais de test hors essais (`RestartPreventExitStatus=2`).

## 11. IPC et CLI

Socket Unix `$XDG_RUNTIME_DIR/pdrive/control.sock` (dossier 0700, contrôle `SO_PEERCRED` : même
UID). Protocole : une requête JSON par ligne, une réponse JSON par ligne ; `subscribe` envoie une
ligne à chaque changement d'état. Types des messages dans `pdrive` (un seul module, versionné avec le
binaire : aucune compatibilité ascendante à maintenir).

| Commande | Effet / sortie |
| --- | --- |
| `pdrive init --local <dossier> [--remote </chemin>]` | Crée la configuration (base d'état) ; dossier distant par défaut : racine de « Mes fichiers ». |
| `pdrive login [--username NAME]` / `logout` / `whoami` | § 4.3. `login` : `Signed in as alice. The session is kept in the system keyring (never your password).` ; `logout` : `Signed out of alice: the session is revoked and removed from the system keyring.` ou `Not signed in.` |
| `pdrive start` / `stop` | `systemctl --user start/stop pdrive.service` (affiche le résultat, à la Dropbox). |
| `pdrive daemon` | Le démon lui-même (lancé par systemd). |
| `pdrive status` | `Up to date` / `Syncing N files` / `Paused` / `Offline` / `Error: …` / `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)` / `Not running`. Option `--json` ; `--follow` : le réimprime à chaque changement (§ 12). |
| `pdrive filestatus [chemin…]` | `chemin: up to date | syncing | unsyncable (raison) | excluded | conflict | unwatched | doesn't exist`, une ligne par chemin, alignées comme Dropbox (`unknown (the daemon did not answer for it)` pour un chemin sans réponse). |
| `pdrive exclude [list]|add|remove <dossier…>` | § 6.5 ; sorties calquées sur Dropbox (`Excluded:`, `No directories are being excluded.`, `No longer excluded:`), refus sur la sortie d'erreur et code 1. Démon en marche : par le socket ; arrêté : directement sur la base. |
| `pdrive pause` / `resume [--allow-deletions]` | Suspendre / reprendre ; confirmer des suppressions retenues. |
| `pdrive reset` | Oublie l'état synchronisé et refusionne (sortie non destructive d'un garde-fou). |
| `pdrive ls`, `get`, `put`, `mkdir`, `mv`, `rm` | Outils de diagnostic directs sur le distant (démon arrêté), utiles aux essais réels. `ls [--long] [/chemin]` (ticket 003) : un nom par ligne, dossiers suffixés de `/`, tri par octets, entrée indéchiffrable affichée `<name cannot be decrypted>` et expliquée sur stderr ; `--long` ajoute type, taille réelle, date (UTC), SHA-1, révision, état des signatures, et les brouillons. `mkdir /chemin`, `mv <source> <destination>` (comme mv(1) : dans un dossier existant en gardant le nom, sinon vers le nouveau nom ; même dossier = renommage), `rm <chemin…>` (corbeille de Proton, jamais de suppression) — ticket 005, sorties `Created folder …`, `Moved … to …`, `Moved to trash: …`. Avec une session importée (seule connexion possible avant le ticket 020), ces écritures sont **confinées au dossier de test** (`Sandbox::TestFolder`), et `mkdir /proton-drive-linux-tests` est la seule écriture permise à la racine. `put <fichier local> </destination>` (ticket 007) : comme cp(1), dans un dossier existant sous le nom du fichier, sinon sous le nouveau nom ; jamais sur un nom pris ; lecture depuis le descripteur ouvert, `fstat` avant et après (taille, mtime, ctime) : un fichier modifié pendant l'envoi est signalé ; sortie `Uploaded <local> to </distant> (10 KiB)`. Un fichier existant n'est remplacé qu'avec `put --replace` (ticket 008) : nouvelle révision sur celle vue à l'instant (le nom pris est appris du refus du serveur, sans recherche préalable, ou du chemin qui désigne le fichier), refusée si le fichier change ailleurs entre-temps ; sans l'option, `already exists (pass --replace to upload a new version of a file)`. Le `ClientUID` est celui de la session (champ `pdrive_client_uid` du fichier de session). |

Codes de sortie : 0 succès, 1 erreur, 2 usage ; `status` (et `filestatus`, `pause`, `resume`)
rend 3 si le démon ne tourne pas.

Posé au ticket 018 (`crates/pdrive/src/{ipc.rs,cli.rs,daemon/serve.rs}`,
`crates/engine/src/status.rs`) :

- **Socket.** `ipc::bind` crée `$XDG_RUNTIME_DIR/pdrive/` en 0700 (un dossier existant est
  remis à 0700, refusé s'il n'est pas un dossier de l'utilisateur), remplace un socket resté là
  (le démon tient déjà le verrou de la base : aucun autre démon de cet état n'écoute) et ne touche
  à rien d'autre (`ipc::remove_socket` ne supprime qu'un socket, seul site autorisé par
  `tests/no_deletion.rs`). Il écoute **avant `READY=1`**. Chaque connexion passe
  `SO_PEERCRED` (`rustix::net::sockopt::socket_peercred`) : un autre UID est refusé et journalisé
  (décision pure `ipc::peer_allowed`, testée ; un vrai second utilisateur ne peut pas être créé
  sans `sudo` : le dossier 0700 est la première barrière, le contrôle la seconde). Sans
  `XDG_RUNTIME_DIR` absolu, le démon synchronise sans socket (avertissement) et la CLI le dit
  (`reset` et `exclude` passent alors par la base, comme démon arrêté : son verrou dit si un démon
  tourne) ; un socket qui ne peut être lié ou servi empêche le démon de démarrer.
- **Protocole** (`ipc.rs`, `serde`) : `{"request":"status"}`, `filestatus{paths}` (chemins
  absolus, UTF-8), `pause`, `resume{allow_deletions}`, `reset`, `subscribe` ; réponses
  `{"status":{…}}`, `{"files":[…]}`, `{"paused":{already}}`, `{"resumed":{was_paused,
  deletions_confirmed}}`, `{"reset":{message}}`, `{"error":{message}}`. Les booléens du fil sont
  des `enum` côté Rust, sérialisés en `true`/`false` : `allow_deletions` est la
  `DeletionAllowance` du moteur (`Confirmed` ↔ `true`), `already` et `was_paused` un `PauseState`
  (`Paused` ↔ `true`, aussi l'état de pause de l'instantané). `FileView.state` est un
  `FileState` en `snake_case` : `up_to_date`, `syncing`, `unsyncable`, `excluded`, `conflict`,
  `unwatched`, `does_not_exist`, et `unknown`, que seule la CLI écrit (`unknown (the daemon did
  not answer for it)`, un chemin sans réponse du démon). `{"error":{message}}` porte le texte de
  l'erreur typée du contrôle (`DaemonResetError`, `ChangeExclusionsError`), rendu par
  `serve::answer`. Lignes bornées à 1 Mio ;
  délai de lecture 60 s, d'écriture 10 s par connexion ; une requête illisible reçoit une erreur et
  la connexion reste utilisable.
- **Instantané** (`daemon/serve.rs`, `Snapshot` sous `Mutex` + `Condvar`) : activité, pause,
  chemins *remarqués* (inotify, hors `.pdrive/`, pas encore vus par une exécution), chemins
  *planifiés* (`Report::Pending` à chaque cycle de `sync_once` : les chemins locaux des actions
  du plan gardé, sautées comprises ; retirés à chaque `Report::Done`, sauf l'original d'une copie
  de conflit, dont la nouvelle version est l'action suivante), relectures distantes en cours,
  suppressions retenues, problèmes de la dernière exécution (chemin, ligne, raison). Le contrôle le
  modifie en place, verrou tenu quelques microsecondes ; les fils IPC répondent sans jamais
  attendre une exécution. `Syncing N` compte chemins (fichiers **et dossiers**) remarqués ∪
  planifiés, plus les relectures distantes ; un chemin en échec n'y est plus (il est un problème).
- **`filestatus`** : place lexicale (chemin absolu, `.` et `..` résolus sans suivre de lien) par
  rapport à la racine enregistrée ; `.pdrive` à la racine → `excluded` ; `.pdrive` plus bas, nom
  invalide → `unsyncable (raison)` ; absent → `doesn't exist` ; problème de la dernière exécution →
  `unsyncable (raison)` ; travail restant sur le chemin ou un descendant (ensemble ordonné : les
  descendants d'un dossier le suivent) → `syncing` ; nom de copie de conflit
  (`is_conflict_copy_name`) → `conflict` ; ligne `synced` → `up to date` ; sinon `syncing` (sur le
  disque, pas encore synchronisé : jamais « à jour » par défaut). La ligne `synced` est lue par une
  **connexion SQLite en lecture seule** propre à la requête (`StateReader`, WAL : voit la dernière
  transaction validée, ne bloque ni n'attend l'écrivain) ; une base illisible donne `syncing`.
  Sortie alignée comme `dropbox filestatus`, chemins tels que tapés ; sans argument, le dossier
  courant ; un argument non UTF-8 est déclaré `unsyncable` par la CLI elle-même.
- **`status`** : titre, puis la raison sous `Offline`, puis au plus 10 problèmes indentés
  (`--json` les a tous). Le démon journalise `Status: …` quand l'état ou la raison change, pas à
  chaque fichier.
- **`pause` / `resume`.** Une requête qui doit attendre la fin de l'exécution (pause, reset) lève
  le drapeau `hold` puis passe par le canal : l'exécution en cours s'arrête à sa prochaine
  frontière `BeforeIntent` / `BeforeMirrorWrite` (comme `SIGTERM` : l'action commencée finit et
  s'enregistre, aucune intention ouverte), et le contrôle sert la requête **avant toute autre
  exécution** (sinon chaque exécution s'arrêterait à sa première frontière : boucle trouvée et
  fixée par un test). En pause : ni exécution ni sondage (aussi hors connexion) ; inotify continue
  de remarquer, `filestatus` montre `syncing`. `resume --allow-deletions` ne confirme que si des
  suppressions sont retenues à cet instant, pour la seule exécution suivante
  (`DeletionAllowance::Confirmed`) ; la réponse dit combien.
- **`reset`** (`reset_state`) : dans une transaction, `forget_sync` vide `synced`, le miroir
  (`remote_node`, `volume_state`, `remote_dirty`, `folder_scan`), le journal (`intent…`) et `retry`,
  garde `settings` et `audit` ; le dossier trouvé au chemin synchronisé est enregistré à nouveau
  (identité, marqueur lu, ou écrit s'il manque) : lève les gardes « vidé », « remplacé »,
  « marqueur » et les suppressions retenues, par une fusion qui ne supprime rien. Le dossier distant
  reste celui enregistré (un distant déplacé n'est pas l'affaire de `reset`). Démon en marche : fait
  par le contrôle entre deux actions, puis exécution immédiate. Démon arrêté : directement ; base
  illisible (`SchemaMismatch`, `Damaged`, `NotPdrive`) → `StateDb::set_aside` sous le verrou :
  `state.db` → `state.db.<date>.bak`, `-wal` → `.bak-wal`, `-shm` → `.bak-shm` (noms appariés pour
  SQLite, `RENAME_NOREPLACE`, base déplacée en dernier, dossier `fsync`), jamais de suppression ;
  réglages relus de l'ancienne en lecture seule s'ils se lisent (sinon `pdrive init` est demandé),
  nouvelle base créée.
- **`exclude`** (ticket 019) : `{"request":"exclude_list"}` est servi depuis l'instantané (qui
  tient les dossiers exclus, republiés après chaque exécution et chaque changement) ;
  `exclude_add{paths}` et `exclude_remove{paths}` (chemins absolus, placés lexicalement comme ceux
  de `filestatus`) lèvent `hold` et passent au contrôle comme `reset`, qui les sert entre deux
  actions (un `DiskFs` ouvert pour l'occasion, la reprise de démarrage faite d'abord) puis lance une
  exécution ; réponse `{"exclusions":{excluded, removed, refused}}`. Sans démon, la CLI fait le même
  travail sur la base (verrou pris), après la seule reprise des exclusions (le reste du journal
  attend la prochaine synchronisation, qui hache ce qu'il a touché).
- **`start` / `stop`** : `systemctl --user start|stop pdrive.service` ; `Starting pdrive...` puis
  `Done!` quand le socket répond (30 s au plus), `pdrive is already running!`, `pdrive isn't
  running!`, `pdrive daemon stopped.` quand le socket ne répond plus (40 s au plus).
  `PDRIVE_SYSTEMCTL` remplace `systemctl` pour les tests, accepté seulement avec `PDRIVE_API_URL`.

Posé au ticket 014 :

- `pdrive init --local <dossier> [--remote </chemin>]` : base d'état ouverte (verrou), refus si
  déjà configuré ; dossier distant résolu (dossier dont la clé s'ouvre) ; en session importée
  (la seule connexion avant le ticket 020) **seulement `/proton-drive-linux-tests` ou un dossier
  dedans** (sinon usage, rien créé) ; racine locale créée si absente (`create_dir_all`, une
  racine existante est fusionnée), identité lue par le même `statx` que le scan
  (`scan::root_identity`) **avant** le marqueur `.pdrive/root-id` (un échec de la lecture ne
  laisse pas de marqueur, qui ferait refuser l'`init` suivant), nom d'hôte
  (`/proc/sys/kernel/hostname`, `/` et contrôles remplacés, ≤ 64 octets, `linux` à défaut ou
  s'il est illisible) ; `Settings` enregistrés. Sortie :
  `pdrive will sync <local> with </distant> in Proton Drive.`
- `pdrive sync --once [--allow-deletions]` (sans `--once` : usage, qui renvoie à `pdrive daemon`) : réglages,
  dossier distant résolu par son chemin **et** comparé au lien enregistré (renommé, déplacé,
  autre dossier → arrêt avant tout), `DiskFs`, bac à sable du dossier de test, `recover` puis
  `sync_once`. Une ligne par effet sur la sortie standard, à la Dropbox (`Uploaded a.txt`,
  `Downloaded a new version of b.txt`, `Moved a.txt to b.txt in Proton Drive`, `Moved to the
  trash: x (deleted in Proton Drive)`, `Moved to Proton Drive's trash: y (deleted here)`,
  `Conflict: r.txt changed on both sides; this computer's version is now r (conflicted copy …).txt`),
  `Not synced: <chemin>: <raison>` sur l'erreur, puis `Up to date` (code 0) ; sinon code 1 avec
  `Synced, except what is listed above (N problems)`, `Waiting: N deletions need confirmation,
  nothing was deleted (run `pdrive sync --once --allow-deletions` …)`, ou l'arrêt d'une garde de
  racine (`Error: the local folder is empty while files are synced; nothing was done (is … on a
  disk that is not mounted? nothing was deleted)`).
  `--stats` (ticket 016) ajoute, en dernière ligne de la sortie d'erreur, ce que l'exécution a
  coûté : `Stats: N requests to Proton (R retried), B block transfers, E events in P pages (S
  resynced), K session refreshes, X s waiting for reads to catch up, Y s paced, Z s in all, peak
  memory M MiB` (le dernier champ depuis le ticket 022 : `VmHWM` de `/proc/self/status`, lu à la
  fin ; `peak memory unknown` s'il est illisible).
  Compteurs d'`ApiClient::traffic()` (chaque tentative, API et blocs séparés ; attente du
  limiteur et entre tentatives), de l'adaptateur `ProtonDrive::events_read()` et de l'horloge
  (`wait_until`). Que des nombres et des durées : rien de la session, du compte ni des fichiers.
  Sert aux essais réels et au diagnostic du démon. Ticket 023 : `pdrive init --stats` (même
  ligne, en dernier, une fois configuré) et **`pdrive daemon --stats`** : après chaque sondage
  et chaque exécution, une ligne d'information `Stats: … ; after a poll` / `; after a run`, coût
  cumulé depuis le démarrage du processus (connexions terminées comprises, sauf une connexion
  qui échoue avant d'ouvrir « Mes fichiers » : son client est perdu avec elle), `0.0 s waiting`
  (le démon n'attend jamais). Sans l'option, rien : une ligne toutes les 30 s n'a pas sa place
  dans le journal de tous les jours.
- Contre le faux serveur (`PDRIVE_API_URL` sur `127.0.0.1`, seule surcharge acceptée), le
  limiteur de débit passe à 1 000 requêtes/s : il protège les serveurs de Proton, et un test de
  synchronisation en envoie des centaines.

---

## 12. État dans la barre (greffon Omarchy)

La barre de Louis n'est pas waybar mais celle d'Omarchy : un processus Quickshell
(`quickshell -p /usr/share/omarchy/shell`) qui charge des greffons QML. L'état y est montré par un
greffon `bar-widget`, `packaging/omarchy-plugin/louis-saglio.pdrive/` (ticket 023a), l'équivalent
de l'icône Dropbox de la zone de notification ; il lit une seule commande longue durée.

**Source : `pdrive status --json --follow`** (`crates/pdrive/src/follow.rs`, ticket 021 sous le nom
`pdrive waybar`, renommé et généralisé au ticket 023a). Elle reste connectée au démon
(`subscribe`) et imprime, à chaque changement de ce qu'elle montre, la ligne même de
`pdrive status --json` (sans `--json` : le texte de `pdrive status`), sans sondage :

- **Format** : `StatusView` sérialisé (`state`, `text`, `reason`, `syncing`, `held_deletions`,
  `problems`, `local_root`, `in_progress`), une ligne, `\n` échappé par JSON. Aucun échappement de
  balisage : les textes vont tels quels au greffon, qui les montre en texte brut. `local_root` (le
  dossier synchronisé, absolu, s'il est UTF-8 ; absent quand aucun démon ne répond) et
  `in_progress` (les `IN_PROGRESS_SHOWN` = 10 premiers chemins avec du travail restant, union
  triée de `noticed` et `planned` ; `syncing` les compte tous) ont été ajoutés au protocole pour
  le panneau : le dossier à ouvrir est dit par le démon, jamais deviné.
- **Sans démon** : la ligne de `StatusView::not_running()` (`not_running`), nouvel essai toutes
  les 5 s ; socket injoignable pour une autre raison (pas de `XDG_RUNTIME_DIR`, erreur d'E/S) :
  un état `error` dont la raison est le message. Démon qui raccroche (arrêt, redémarrage) :
  `not_running` tout de suite. Une ligne n'est imprimée que si elle diffère de la précédente.
- **Lecteur parti** : l'attente est un `poll(2)` sur le socket **et** sur la sortie standard du
  processus (aucun événement demandé : le noyau signale de lui-même `POLLERR` sur un tube dont le
  lecteur a fermé, `POLLHUP` sur un terminal raccroché). La commande se termine dès que la barre
  n'est plus là, au lieu d'attendre le prochain changement d'état en gardant un fil du démon.
  `Client::has_buffered` évite de dormir sur une ligne déjà lue dans le tampon.
- **Une seule commande** : `pdrive waybar` et `packaging/waybar-module.jsonc` ont été retirés
  (Louis n'a pas waybar ; son format `{text, alt, tooltip, class}` échappé pour Pango ne portait
  ni la racine ni les fichiers en cours, et garder les deux aurait fait deux formats à tenir).
  Un futur module waybar pourrait lire la même commande par un petit adaptateur.

**Greffon** (`Panel.qml`, `Model.js`, `i18n/{en,fr}.json`, `manifest.json`) :

- `Model.js` (`.pragma library`, pur) : `parse` vérifie chaque champ (état connu, compteurs
  entiers positifs, listes de textes) et rejette le reste ; les textes sont bornés (240
  caractères, caractères de contrôle et de bidirectionnalité retirés, sauts de ligne en espaces,
  coupe par point de code : le moteur JavaScript de Qt découpe `Array.from` par unité UTF-16),
  listes coupées à 10 avec leur longueur gardée ; seule une racine absolue est ouverte (une
  racine `--help` serait lue comme une option par xdg-open). États → 7 icônes (glyphes Material
  Design de la police de la barre) : `up_to_date` ; `syncing` (aussi `starting`) ; `paused` ;
  `offline` ; `attention` (`waiting`, `incomplete`, `attention`) ; `error` ; `stopped`
  (`not_running`, pdrive introuvable). Teinte : `attention`/`error` en couleur `urgent` du thème
  (`active` de `BarIconButton`), `stopped`/`paused`/`offline` atténués (`dimmed`), sinon la couleur
  de la barre ; aucune couleur codée en dur. Pas d'animation de synchronisation (une pulsation
  permanente dans la barre distrait, et les règles d'Omarchy limitent les animations à < 300 ms).
- `Panel.qml` : `Panel` + `BarIconButton` (infobulle : l'en-tête traduit, puis la raison) +
  `KeyboardPanel` au contenu paresseux (en-tête, raison, fichiers en cours, problèmes non
  synchronisés, actions au clavier et à la souris, mention « application tierce »). Actions :
  `pause`/`resume`/`start` (`pdrive …`), ouvrir le dossier (`xdg-open <local_root>`), ouvrir
  `https://drive.proton.me` ; rien de destructeur (`reset`, `--allow-deletions` restent dans la
  CLI). Toute commande est une liste d'arguments (`Quickshell.execDetached`), jamais une ligne de
  shell ; chaque `Text` est en `Text.PlainText`.
- **Commande suivie** : un `Process` + `SplitParser` ; à sa fin, relance après 2, 5, 10 puis 30 s
  (remis à 2 s dès qu'un état est lu), état effacé (périmé) ; jamais démarrée → « pdrive
  introuvable ». Le programme est le réglage `binary` du manifeste (`pdrive` dans le `PATH` par
  défaut, `~/` développé, aucun shell) ; le changer relance la commande.
- **Traductions** : `Commons.Translations` sur `i18n/` ; en-têtes reconstruits depuis l'état et les
  compteurs (pluriels par `strings.tn`, nombres par `I18n.formatNumber`) ; les raisons et les
  problèmes viennent de pdrive, en anglais.

**Tests** (`crates/pdrive/tests/omarchy_plugin.rs`, dans la gate, ~9 s) : manifeste, fichiers du
greffon (sans lien), clés de traduction utilisées = clés de `en.json` = clés de `fr.json`
(pluriels et `%1` compris), chaque bloc `Text` en `PlainText`, aucune commande par un shell, liste
des états de `Model.js` = `StatusState::ALL`. Puis Quickshell lui-même (`qs`, hors écran :
`QT_QPA_PLATFORM=offscreen`, environnement vidé, dossiers temporaires) charge le vrai `Panel.qml`
dans une copie privée de `Commons`/`Ui` d'Omarchy, et `packaging/omarchy-plugin/tests/harness.qml`
le pilote : vérifications de `Model.js` (`model-checks.js`, dont la première ligne du vrai
`pdrive status --json --follow`), pdrive introuvable, lignes d'un faux pdrive (lignes rejetées,
noms et racine hostiles), fin et relance après ≥ 2 s, actions (faux pdrive et faux xdg-open qui
notent leurs arguments : la racine `… $(touch pwned); rm -rf ~` arrive en un seul argument),
panneau ouvert dont chaque texte venu de pdrive est en texte brut ; aucun avertissement QML.
`KeyboardPanel` est le seul composant remplacé, dans la copie privée seulement, par un double sans
fenêtre (`tests/KeyboardPanel.qml` : une `PanelWindow` layer-shell ne peut exister hors écran) ;
un test vérifie que chacun de ses membres existe dans le vrai `KeyboardPanel` et que tout ce que
`Panel.qml` lui donne y est.

Icône SNI et emblèmes Nautilus : hors première version (§ 17) ; la même requête `filestatus` les
servira.

---

## 13. Sécurité

- Aucun mot de passe stocké. Le mot de passe de connexion et le second mot de passe ne vivent qu'en
  mémoire pendant `pdrive login` (types effacés à la libération : `LoginPassword`, `KeyPassword`,
  `SecondFactorCode`, lignes lues dans un tampon `Zeroizing` réservé d'avance) ; ils ne sont
  jamais envoyés (SRP). Tests (ticket 020) : sorties, journal du démon, fichiers du dossier
  personnel de test **et fichiers du trousseau privé** ne contiennent ni mot de passe ni jeton.
- Session et mot de passe de clés : Secret Service uniquement (gnome-keyring). Mode essai : fichier
  de session importée fourni par Louis, 0600, jamais copié ailleurs.
- Aucun secret dans un journal, une sortie, une erreur ou un message de panique : types secrets sans
  `Debug`/`Display` ; les erreurs HTTP ne recopient jamais les en-têtes ni les corps de requête.
- Base d'état 0600 (noms de fichiers en clair, comme sur le disque) ; fichiers temporaires dans
  `.pdrive/tmp/` (0700) ; socket réservé à l'utilisateur.
- Liste blanche des routes (§ 4.1). TLS par rustls avec les racines système/webpki ; pas
  d'épinglage pour l'instant (non requis pour un tiers, note 04 § 2).

---

## 14. Essais sur le vrai compte de Louis

Règles du brief (section « Essais sur le vrai compte de Louis », prioritaire), et leur traduction dans
le code :

| Règle | Mise en œuvre |
| --- | --- |
| Session importée `/path/to/live-session.json`, réécrite immédiatement à chaque rafraîchissement | Adaptateur `FileSessionStore` (§ 4.2) : persistance **avant** utilisation des nouveaux jetons, écriture atomique 0600, verrou sur le dossier parent. Jamais de connexion SRP, jamais de nouvelle session. |
| Essais = tests ignorés par défaut, hors gate | `crates/proton/tests/live_*.rs` (puis `crates/pdrive/tests/live_*.rs`), `#[ignore]`, lancés par `cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' test -p pdrive-proton --test live_<nom> -- --ignored --test-threads=1` (la section `[env]` de cargo transmet la variable au test). Sans la variable, ils échouent immédiatement avec un message clair. |
| Écrire uniquement dans `proton-drive-linux-tests/` à la racine de « Mes fichiers » | **Garde « bac à sable »** (`pdrive-proton/src/sandbox.rs`, appliquée par `DriveClient`, ticket 005) : un `DriveClient` construit avec `Sandbox::TestFolder(link_id)` refuse localement toute écriture (création, envoi, renommage, déplacement, corbeille, restauration) dont la cible n'est pas **strictement sous** le dossier de test, ou dont la destination n'est pas lui ou sous lui. Deux temps : (1) sur la vue de l'appelant, **sans aucune requête** : la racine, le dossier de test lui-même et tout enfant direct de la racine sont refusés ; (2) avant la requête d'écriture, la chaîne des `ParentLinkID` **relue du serveur** (lots par niveau, ≤ 256 niveaux) doit passer par le dossier de test, qui doit être un dossier actif enfant direct de la racine de « Mes fichiers » (jamais par nom ; une chaîne coupée, bouclée ou trop longue refuse tout ; la racine ne peut pas être le bac à sable). Seule exception, nommée : `create_test_folder` crée `proton-drive-linux-tests/` à la racine. Le dossier de test n'est trouvé par son nom exact qu'une fois, pour obtenir son ID. En essai, le démon ne synchronise que ce dossier (`--remote /proton-drive-linux-tests`). |
| Ne jamais télécharger ni déchiffrer le contenu d'un fichier non créé par nous | `DriveClient::check_download` applique la même garde (cible strictement sous le dossier de test) ; le téléchargement (ticket 006) l'appelle avant toute requête de bloc. Lister les noms et métadonnées de la racine est permis. |
| Jamais vider la corbeille ; ne toucher ni partages, ni photos, ni appareils, ni rien hors Drive | Aucune méthode correspondante n'existe ; liste blanche des routes (§ 4.1). |
| Jamais afficher un jeton, une clé, le contenu de la session | Types secrets sans `Debug`/`Display` ; les tests live n'impriment que des métadonnées. |
| Backoff sur 429/503 ; arrêt sur 9001, 401 après rafraîchissement, réponse inattendue | Politique HTTP (§ 4.1). Les tests live s'arrêtent au premier de ces cas avec une erreur nommée ; l'agent le consigne dans son ticket et poursuit contre le faux serveur. |
| Ne pas lire `~/Backups/proton-drive/` | Aucun code ni test ne référence ce chemin. |

Risque identifié : la session importée a été créée par rclone sous un autre `x-pm-appversion`. On
ignorait si son rafraîchissement sous le nôtre serait accepté (note 04, incertitude 4). **Levé le
28/11 (ticket 001)** : premier essai réel, `core/v4/users` a répondu 401, le rafraîchissement sous
`external-drive-pdrive@0.1.0-alpha` a été accepté, la session réécrite, la requête rejouée avec
succès. Le premier essai
fait d'abord une **lecture** avec le jeton d'accès existant ; le premier rafraîchissement est observé
avec soin (et la session réécrite avant toute autre requête). Si le rafraîchissement est refusé, la
session est peut-être perdue : on s'arrête et on le note, sans réessayer.

Ticket 002 (28/11) : la chaîne de clés de Louis se déverrouille entièrement avec le mot de passe
de clés importé (clés utilisateur actives, toutes les clés d'adresse, clé de signature présente),
sans rafraîchissement ni code d'erreur.

Ticket 004 (28/11) : lecture complète de bout en bout sur le vrai compte (identité, clés,
amorçage, listing de la racine de « Mes fichiers », 5 nœuds), sans erreur de déchiffrement, toutes
les signatures valides, sans rafraîchissement, en 0,6 s et 9 requêtes. Écarts de forme avec le faux
serveur corrigés (§ 4.5, § 15). Le dossier `proton-drive-linux-tests/` n'existe pas encore.

Ticket 005 (28/11, `live_metadata.rs`) : premier essai en écriture, réussi du premier coup.
`proton-drive-linux-tests/` n'existait pas : créé à la racine ; dedans,
`run-20261128T010427Z/a` créé, renommé `b`, `c` créé, `b` déplacé dans `c`, `c` mis à la corbeille
puis restauré (avec `b` dedans), `run-…` remis à la corbeille ; chaque étape vérifiée par un
nouveau listing (noms, signatures). 0 rafraîchissement, 0 CAPTCHA, 19 s. Louis peut voir le
dossier de test (vide) dans l'application web, et `run-…` dans la corbeille.

Ticket 006 (28/11) : pas de téléchargement réel (aucun fichier à nous dans le dossier de test
avant le ticket 007 ; essai au ticket 009). Seule la comparaison de forme de `live_read`
(métadonnées) a été relancée, une fois : plus aucun champ « seulement réel » —
`File.ContentKeyPacket`, `File.ContentKeyPacketSignature`, `ActiveRevision.ManifestSignature`
sont émis par le faux serveur ; restent deux écarts de type sans conséquence (`XAttr` nul sur le
fichier sans attributs et sur le dossier de test créé par pdrive). 0 rafraîchissement, 2,4 s.

Ticket 009 (28/11, `live_transfer.rs` puis `pdrive/tests/live_cli.rs`, une fois chacun) : premier
envoi et premier téléchargement réels, **réussis du premier coup**. Dans `run-20261128T024649Z/` :
fichiers de 0 o, 1 o, 4 Mio, 4 Mio + 1 et 20 Mio + 12 345 envoyés, relus **identiques** par le
téléchargement vérifié (manifeste signé valide, taille et SHA-1 déclarés concordants, signature du
paquet de clé valide) ; nouvelle révision relue ; second envoi depuis la même révision attendue
refusé (`RevisionChanged`, rien créé) ; requête brute sur un `CurrentRevisionID` périmé : le
serveur refuse, **409/2511 sans `Details`** (le faux répondait 409/2500 : corrigé ; pdrive relisait
déjà le fichier, sans dépendre du code) ; brouillon de révision laissé ouvert exprès : lu par
`GET …/revisions/{r}` (`State` 0, avec notre `ClientUID`), listé par `GET …/revisions`, reconnu comme
le nôtre par le 2500 de l'envoi suivant, supprimé (`DELETE`, puis 2501 à la relecture), envoi réussi ;
sources en échec au 2ᵉ bloc (révision et nouveau fichier) : brouillons supprimés
(`DraftCleanup::Deleted`), fichier intact, nom libéré. `BareURL` d'envoi et de téléchargement sur
`zrh-storage.proton.me` (garde `BlockUrl` satisfaite) ; `PageSize` respecté (pages de 2 : `[1,2]`,
`[3,4]`, `[5,6]`) ; `VerificationCode` de 32 octets. Débits (profil de test **non optimisé**, un
bloc à la fois) : envoi 1,9–4,3 Mio/s, téléchargement 3,6–8,8 Mio/s ; ~1,1–1,6 s par petit fichier
(5 à 7 requêtes, rythme du limiteur). 0 rafraîchissement, 0 CAPTCHA, 0 relecture pour latence,
59 s. `live-session.json` intact (mode 600, champs d'origine + `pdrive_client_uid`). Le binaire
(`mkdir`, `put`, `get`, `put` refusé sans `--replace`, `put --replace`, `get`, `ls --long`, `rm`) :
tout passé, 2,4 Mio/s en envoi, 2,7 Mio/s en téléchargement pour 5 Mio. Restent dans
`proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/` : `bonjour.txt` (deux
versions), `image.png`, `aleatoire-10Mio.bin` et son `.sha256`, pour le contrôle dans
l'application web (`docs/premier-essai.md`).

Ticket 014 (28/11, `pdrive/tests/live_sync_once.rs`, une fois ; test remplacé par `live_sync.rs` au ticket 016) : premier `pdrive sync --once`
réel, **réussi du premier coup**, dans `sync-20261128T065047Z/` (remis à la corbeille) : envoi d'un
petit arbre, exécution à vide, révision envoyée, révision téléchargée, fichier supprimé ailleurs
vers la corbeille XDG (relecture par ID d'un nœud à la corbeille), suppression locale vers la
corbeille Proton. 37 s, aucun écart, aucun CAPTCHA. L'essai complet avec événements reste le
ticket 016.

Ticket 015 (28/11, même test, une fois) : le même scénario, la synchronisation passant désormais
par le flux d'événements, **réussi** dans `sync-20261128T080556Z/` (remis à la corbeille) :
`events/latest` et `drive/v2/volumes/{id}/events/{id}` acceptés avec notre `x-pm-appversion`
(incertitude 11 de la note 10 levée), amorçage puis examen de la racine, écho de nos quatre envois
absorbé (la deuxième exécution ne fait rien, 4,4 s), révision envoyée par un autre client et mise
à la corbeille vues **dès la première exécution** qui a suivi (12,5 s, délais de relecture de 3 s
compris : les événements étaient déjà dans le flux), suppression locale vers la corbeille
Proton. 69,6 s en tout (première exécution 19 s), aucun écart, aucun CAPTCHA, aucun jeton dans
une sortie.

Ticket 016 (28/11, `pdrive/tests/live_sync.rs`, une fois, après la répétition contre le faux) :
essai complet de `pdrive sync --once`, **réussi du premier coup**, dans `run-20261128T093101Z/`
(remis à la corbeille) : envoi d'un arbre de 6 fichiers et 2 dossiers, exécution à vide, édition
de chaque côté et fichier créé ailleurs, conflit d'édition (copie de conflit locale envoyée,
relue identique par `get`), renommage et déplacement de chaque côté, dossier renommé ailleurs,
suppression de chaque côté (corbeille Proton ; corbeille XDG temporaire), restauration ailleurs
depuis la corbeille Proton (re-téléchargée), exécution finale à vide ; les deux côtés finissent
avec les mêmes 9 entrées. Chaque changement d'ailleurs vu dès la première exécution qui suit.
Mesures (`--stats` et sonde en processus) : une exécution à vide coûte 11 requêtes (0,8 à 4,4 s) ;
le premier envoi 63 requêtes et 6 transferts de blocs (29 s) ; aucune nouvelle tentative, aucune
attente du limiteur, aucun rafraîchissement de session ; chaque exécution qui ingère des
événements attend 3 s (6 s quand elle écrit : l'écho de ses écritures est relu au cycle suivant,
après un nouveau délai). Tous les événements étaient dans le flux à la première interrogation de
la sonde (≤ 0,9–4,8 s, ouverture de la sonde comprise), et chaque relecture par ID faite aussitôt
était déjà fraîche : aucun retard de réplica observé, le délai de 3 s est gardé par prudence.
Types : création 1, révision 2, renommage, déplacement, corbeille **et restauration** 3 (le faux
serveur et `MemoryDrive` émettaient 2 pour la restauration : corrigés), un seul événement par
changement, aucun pour les parents ni pour les enfants d'un dossier renommé ; 0 événement
étranger sur le volume pendant l'essai. 200 s, aucun CAPTCHA, aucun jeton dans une sortie.

Ticket 023 (01/12, `pdrive/tests/live_daemon.rs`, une fois, après la répétition contre le faux) :
le vrai démon (`pdrive daemon --stats`, délais de production), **réussi du premier coup**, dans
`daemon-20261201T175240Z/` (remis à la corbeille) : premier envoi (2 fichiers, 1 dossier) 2,3 s
après le démarrage, connexion comprise ; au repos, **4 requêtes en 128 s sur 4 sondages (1,88 par
minute)**, intervalles de 27,9 à 35,8 s ; édition, renommage avec déplacement et suppression d'un
dossier vus et envoyés en **4,2 à 9,0 s** (2 s de calme, puis l'exécution) ; `SIGTERM` pendant les
envois d'`e1`/`e2` (les deux finis avant l'arrêt, sortie 0, `Stopped`) ; changements faits
pendant l'arrêt par une sonde (fichier créé, renommé, mis à la corbeille) retrouvés au
redémarrage en **8,6 à 10,2 s** (connexion, flux d'événements, délai de relecture de 3 s
compris) ; `status`/`filestatus` à `Up to date`/`up to date` à chaque étape ; arbres local et
distant égaux. **158 requêtes** en tout (budget 200 ; sondes 43, `init` 9, démons 106 ; 7 transferts
de blocs en tout), 0 nouvelle tentative, aucun avertissement du démon, 213 s. Le même
total que la répétition contre le faux serveur, qui compte exactement ce qu'il reçoit. Constat
(réel comme faux) : les écritures locales de pdrive (téléchargement, déplacement, corbeille XDG)
reviennent par inotify ; `status` dit `Syncing N files` ~3 s, et une exécution de plus (2
requêtes) ne trouve rien à faire (réglé au ticket 026, § 7.1).

Progression des essais réels, une couche à la fois (voir `todo/`) : lecture (identité, clés,
listing de la racine) → écritures de métadonnées et création du dossier de test → envoi et
téléchargement aller-retour dans le dossier de test → synchronisation ponctuelle → démon.

---

## 15. Stratégie de test

Rien dans la gate ne touche le réseau, le vrai trousseau, ni le dossier personnel : tout passe par des
dossiers temporaires, le faux serveur et des magasins en mémoire.

1. **Unitaires purs** (`pdrive-engine`, ticket 010 : `crates/engine/tests/`) : un monde en mémoire
   (`tests/common/mod.rs` : arbres local et distant, lignes `synced`, perturbations de chaque côté,
   exécuteur **strict** qui panique sur toute précondition violée) ; chaque scénario vérifie le plan
   puis l'exécute jusqu'au repos (deux côtés égaux, aucun contenu perdu — corbeilles et historique des
   révisions compris —, un cycle de plus ne fait rien). Les suites d'interruption arrêtent chaque
   plan après chaque action, font échouer chaque action (ses dépendantes sautées), et simulent un
   crash entre l'effet de chaque action et l'écriture de sa ligne : tout converge sans perte. Une
   table de scénarios nommés par cas de la matrice § 6.3,
   par conflit, par garde-fou, par règle de nom.
2. **Propriétés à graine** (`proptest`), à la manière de CanopyCheck : on engendre un arbre
   synchronisé, on le perturbe des deux côtés (créations, éditions, renommages, déplacements y compris
   cycles, suppressions, noms invalides), on exécute le plan en mémoire jusqu'au repos, et on vérifie :
   **terminaison** (≤ N cycles), **convergence** (les deux côtés égaux, hors éléments signalés
   inapplicables), **aucune perte** (toute version de contenu écrite par « l'utilisateur » existe à la
   fin sous un nom, dans une copie de conflit ou dans une corbeille), **idempotence** (un cycle de
   plus ne fait rien), **une exclusion ne supprime rien**, **une observation incomplète ne supprime
   rien**. La graine fautive est affichée et l'entrée réduite.
   Mis en œuvre au ticket 011 (`crates/engine/tests/properties.rs`, sur le monde de
   `tests/common`) : arbre synchronisé de profondeur ≤ 3, noms tirés d'un petit ensemble qui
   provoque les collisions (casse, extension, fichier caché, nom de copie de conflit, nom de garage,
   `.pdrive`) ; en une à trois manches, des perturbations indépendantes de chaque côté (dont
   éditions et créations identiques des deux côtés, déplacements croisés formant un cycle, fichiers
   non hachés, révisions sans SHA-1, liens multiples, liens symboliques, noms non UTF-8, noms
   distants inapplicables, nœuds indéchiffrables, dossier local illisible, listing distant
   incomplet, nœud absent du miroir) puis des cycles dont les actions échouent, perdent leur réponse
   (effet fait, ligne non écrite), ou dont le plan s'arrête ou plante ; les demandes de hachage sont
   satisfaites dans la boucle ; le refus 2500 d'un nom pris par un nœud invisible apprend le nœud au
   miroir. Invariants : exécuteur strict à chaque action, lignes valides après chaque cycle, jamais
   `Stalled` ni `NoConflictName`, repos en ≤ 10 cycles avec ce qui est gelé puis après levée des
   observations incomplètes, convergence exacte sans rapport quand rien d'insynchronisable n'a été
   créé (sinon hors de ce que les rapports gèlent, par fermeture à travers les trois arbres),
   aucune perte (frais gelés compris), plan déterministe et cycle suivant identique, et rien de ce
   qu'une observation incomplète cache ni de ce que pdrive ne peut lire n'est supprimé (à la course
   près d'un nœud que le miroir ne montre pas, emporté vers la corbeille Proton avec un dossier que
   le moteur ne savait pas le contenir). Une seconde propriété engendre des dossiers de 0 à 70
   fichiers et des suppressions de dossiers entiers : sans confirmation, rien n'est supprimé
   au-delà des seuils, ni par cycle ni au total jusqu'au repos, et rien localement tant que le
   miroir n'est pas `Steady` ; après confirmation, tout converge. La gate fixe la graine (jamais
   rouge par hasard) et passe 1 024 cas par propriété (environ 15 s en debug) ; `PROPTEST_CASES` et `PROPTEST_RNG_SEED` (passées par
   `cargo --config 'env.…'`) règlent une campagne longue. Ticket 019 : une troisième propriété
   reprend la première avec des exclusions (`exclude add` tel que l'orchestrateur le fait si le
   moteur l'accepte, `exclude remove`, dossier local créé à la place d'un dossier exclu) : aucun
   plan ne met à la corbeille, ne déplace, ne télécharge ni n'écrit dans un dossier exclu, ni ne
   met à la corbeille un dossier qui en contient un que le miroir montre ; au repos, les deux côtés
   sont égaux hors des dossiers exclus et de ce qui est signalé (seuls `SelectiveSyncConflict` et
   `DeletionBlocked` sans autre cause). Les mutants « exclusion ignorée par l'appariement » et
   « un dossier exclu ne bloque pas la corbeille de son parent » la font échouer.
3. **Injection de crash** (`pdrive`, ports en mémoire) : interrompre l'orchestrateur à chaque frontière
   (avant/après effet de bord, avant/après transaction), recharger depuis la base, continuer, et
   revérifier les invariants du point 2. Le port local en mémoire (`MemoryFs`, ticket 013) est
   tenu au contrat du disque par les scénarios de `tests/local_fs.rs` lancés sur les deux, et
   ajoute deux crochets : un changement entre la précondition d'un effet et l'effet
   (`interfere_before_next_effect`), un effet qui échoue (`fail_next_effect`).
   Mis en œuvre au ticket 014 (`crates/pdrive/tests/sync_crash.rs`) : `MemoryFs` et `MemoryDrive`
   (le monde, qui survit au crash), la **vraie base SQLite** dans un dossier temporaire, fermée au
   crash et rouverte ; un `Interrupt` arrête l'exécution à la n-ième frontière (avant
   l'intention, avant l'effet, après l'effet, après la transaction), pour **chaque** n jusqu'à la
   fin de l'exécution ; puis `recover` et des exécutions normales jusqu'à « à jour ». Invariants :
   les deux côtés égaux, rien de perdu (chaque contenu écrit par « l'utilisateur » est dans un
   arbre, la corbeille XDG ou l'historique Proton, corbeille comprise), aucun contenu deux fois
   dans l'arbre (pas de doublon, pas de copie de copie), une exécution de plus ne fait rien,
   journal d'intentions vide. Scénarios : ceux des suites d'interruption du moteur, puis des
   perturbations aléatoires à graine (SplitMix64, `PDRIVE_CRASH_CASES`, `PDRIVE_CRASH_SEED` par
   `cargo --config 'env.…'`), et une écriture distante qui échoue ou perd sa réponse.
4 bis. **Trousseau privé** (ticket 020, `crates/pdrive/tests/login.rs`) : chaque test lance son
   propre `dbus-daemon` (configuration sans répertoire de services : rien ne peut être activé) et
   son propre `gnome-keyring-daemon --unlock` dans un dossier temporaire ; le binaire y est
   adressé par `DBUS_SESSION_BUS_ADDRESS` et `PDRIVE_TEST_KEYRING_BUS`. Les autres tests du binaire
   pointent `DBUS_SESSION_BUS_ADDRESS` vers un bus inexistant et `HOME` vers un dossier qui ne peut
   pas être créé : aucun test n'atteint le trousseau ni le dossier personnel du développeur.
   Le trousseau privé est partagé par `crates/pdrive/tests/common/mod.rs` (ticket 024).
4 ter. **Le premier essai de bout en bout** (ticket 024, `crates/pdrive/tests/premier_essai.rs`,
   ~4 s) : les étapes 1 à 5 de `docs/premier-essai.md` dans l'ordre, avec le binaire, le faux
   serveur et le trousseau privé (`pdrive login` avec code TOTP, `whoami`, `ls`, `get`, `init`,
   `sync --once` et le scénario guidé, démon par `start`/`stop` contre un faux `systemctl`,
   `status`, `--follow`, `filestatus`, `pause`, `resume`, `exclude`, `reset`, `daemon --stats`,
   passage à tout « Mes fichiers », `logout`, outils directs) ; l'application web est jouée par une
   seconde session du compte (fichier importé). Puis **chaque commande `pdrive` citée** dans
   `README.md`, `CHANGELOG.md`, `docs/*.md` et `packaging/omarchy-plugin/README.md` (blocs de code
   et code en ligne) doit avoir été lancée par ce test, avec la même sous-commande et au moins les
   options citées : un document qui cite une commande jamais exécutée fait échouer la gate.
4. **Faux serveur Proton** (`fake-proton`) : HTTP réel sur `127.0.0.1`, état en mémoire, ne déchiffre
   jamais rien (comme le vrai). Il reproduit le tableau 5.1 de la note 08 — **plus strict que le vrai
   serveur là où l'on doute** (jeton de vérification exigé, index de blocs consécutifs, manifeste non
   vide, cohérence PKESK/SEIPD entre révisions, unicité des `Hash`, un seul brouillon de révision,
   `OriginalHash`/`CurrentRevisionID`), répond sur la même forme (`Code`, `{Code, Error, Details}`,
   en-tête `Date`, lots en 1001), tient un journal d'événements par volume (pagination `More`,
   `Refresh`, doublons, désordre), et sait injecter des pannes (429 + `Retry-After`, 5xx, délai,
   corps démesuré, coupure après réception d'une écriture, jeton de rafraîchissement déjà consommé, 9001, nœud
   indéchiffrable, retard de lecture après écriture). Chaque règle cite sa source et son niveau de
   certitude (`[V]` code officiel, `[R]` rapporté par des tiers, `[O]` observé par nos essais
   réels, `[S]` supposé, et alors plus strict). Les identifiants du faux serveur ont la forme des
   vrais (88 caractères terminés par `==`, `realistic_id`), pour que chaque test passe par
   l'encodage `%3D`. Chaque essai réel compare la **forme** des réponses réelles
   (noms de champs et types JSON, jamais les valeurs) à celle du faux serveur
   (`tests/common/mod.rs` : `record_shape`, `compare_shapes`) ; chaque écart devient une règle `[O]`
   et un test hors ligne. La fabrique de comptes de test génère clés et arbres chiffrés **directement avec
   `proton-rpgp`**, indépendamment de notre module `crypto` (une implémentation croisée vaut un
   oracle partiel) ; dans l'autre sens, `fake_proton::inspect_node` redéchiffre avec `proton-rpgp`
   seul, depuis le partage, ce que pdrive a écrit (phrase secrète et sa signature, nom et sa
   signature, clé de hachage, `NameHash`, clés de session conservées). Écritures du faux serveur
   (`fake-proton/src/writes.rs`) : champs inconnus refusés, armures vérifiées, e-mails de signature
   du compte, `Hash` uniques par dossier (brouillons compris, nœuds à la corbeille non), `OriginalHash`
   obligatoire et vérifié (2000), parent actif (2501), pas de déplacement sous soi-même, lots de ≤ 100
   sans doublon, réponses 1001 par lien. Contenu (ticket 006, `fake-proton/src/download.rs`,
   `DriveBuilder::file_with_content`) : chaque fichier a sa clé de session (`SEIPDv1` ou
   `SEIPDv2`), son `ContentKeyPacket` signé par la clé du fichier, ses blocs (taille libre),
   miniatures listées, manifeste signé par le signataire choisi (propriétaire, autre utilisateur
   servi par `core/v4/keys/all`, étranger, personne), xattr véridiques, absents ou faux ; listing
   paginé avec jetons de stockage, stockage qui répond 404 aux jetons expirés ; injections :
   blocs modifiés ou tronqués (le condensat listé reste celui de l'envoi, comme sur le vrai
   serveur), expiration à la n-ième lecture de bloc, changement de l'arbre à la n-ième lecture,
   pannes par route (`fail_matching`). Envoi (ticket 007, `fake-proton/src/upload.rs`, règles
   numérotées comme le tableau 5.1 de la note 08) : brouillon (champs connus seulement, armures,
   paquet de clé PKESK, `Hash` unique brouillons compris, 2500 avec
   `ConflictDraftRevisionID`/`ConflictDraftClientUID`), code de vérification **aléatoire** par
   brouillon, `drive/blocks` (adresse et volume du partage, `Verifier` **exigé**, indices ≥ 1,
   pas de miniatures), stockage (cadrage multipart exact, jeton = code XOR bloc sinon 422/200501,
   bloc vide 400/2003, > 5 300 000 octets refusé, bloc `SEIPDv2` exigé pour un PKESK v6 et v1 pour
   v3, SHA-256 calculé à la réception), validation (tous les blocs annoncés reçus, indices
   consécutifs depuis 1, `ManifestSignature` **vérifiée** avec les clés publiques de l'adresse sur
   les SHA-256 reçus, validation unique), `delete_multiple` réservé aux brouillons (2511 sinon).
   `inspect_file` relit un fichier envoyé avec `proton-rpgp` seul (clé AEAD annoncée, PKESK v6,
   signature de la clé de contenu, blocs `SEIPDv2` et leur `EncSignature`, manifeste, xattr, clair).
   Pannes : `Fault::AnswerLate` (traite puis répond après le délai du client : validation perdue),
   `fault_matching` (n'importe quelle panne sur un motif), `UploadedContent::Discarded` (garde les
   condensats et les tailles, pas les octets, ni dans l'arbre ni dans le journal : mesure mémoire ;
   la taille chiffrée d'une révision est la somme de ses blocs, un bloc renvoyé ne compte qu'une
   fois). Révisions
   (ticket 008) : états brouillon / active / obsolète (`FakeFile.draft`, `active_revision`,
   `obsolete_revisions`), `POST …/files/{l}/revisions` (`CurrentRevisionID` **exigé** et comparé
   à la révision active, 409/2511 sans `Details` si périmé — constaté au ticket 009 —, **un seul
   brouillon** par fichier, 409/2500 nommant le brouillon ouvert et son `ClientUID`, refus sur un
   lien brouillon ou à la corbeille), validation qui rend l'ancienne révision obsolète, `DELETE
   …/revisions/{r}` qui supprime un brouillon ou une révision obsolète (comme le vrai serveur :
   c'est aux tests de vérifier que pdrive ne le demande jamais) et refuse l'active et le brouillon
   d'un lien brouillon (2511), `GET …/revisions/{r}` qui sert aussi un brouillon (`State` 0) et une
   révision obsolète (2) — avec, constaté au ticket 009, le `ClientUID` et des signataires vides
   pour un brouillon, les champs obsolètes (`Thumbnail*`, `SignatureAddress`, `IsImported`,
   `Sdk`, `ThirdParty`) et, par bloc, `EncSignature`, `SignatureEmail` et `URL` remplis —,
   `GET …/files/{l}/revisions` (ticket 009 : obsolètes, active, brouillon ouvert avec son
   `ClientUID` ; `ClientUID` nul une fois validée) ; la cohérence de format (blocs v1 pour un PKESK v3) vaut pour chaque
   révision ; `DriveBuilder::draft` ouvre un vrai brouillon (sans `ClientUID`) ;
   `change_drive_before` (l'arbre change juste avant la première requête qui correspond : une
   révision validée ailleurs entre la relecture et l'écriture). Le `MIMEType` envoyé est gardé
   (`FakeFile.media_type`). Le SRP du faux serveur utilise le côté serveur de `proton-srp` et le modulus
   réellement signé par Proton tiré de ses tests, pour que la vérification de signature reste active.
5. **Vecteurs de test officiels** (MIT, copiés avec leur licence dans `crates/proton/tests/fixtures/`) :
   `proton-crypto-rs/proton-rpgp/test-data`, `dotnet-crypto/tests/data` (paquets de clé v4/v6,
   messages AEAD, signatures à contexte, SRP), `proton-srp/tests/pmhash.rs` (bcrypt du mot de passe de
   clés), clés de compte de `proton-crypto-account/tests`. Liste précise : note 06 § 6.
6. **Bout en bout du binaire** : `pdrive` lancé comme un processus, `HOME`/`XDG_*` dans un dossier
   temporaire, faux serveur, session en fichier ; scénarios de synchronisation complets.
   Ticket 014 (`crates/pdrive/tests/sync_once.rs`) : premier envoi, premier téléchargement, fusion
   de deux arbres non vides, éditions de chaque côté, conflit d'édition, renommages et
   déplacements de chaque côté, suppressions de chaque côté (corbeille Proton, corbeille XDG
   avec son `.trashinfo`), édition contre suppression, racine vidée, 100 suppressions en attente
   puis confirmées. Les changements « d'ailleurs » passent par les commandes de diagnostic du
   binaire ; l'arbre distant est relu **sans pdrive**, en déchiffrant l'état du faux serveur avec
   `proton-rpgp` seul (`inspect_node`, `inspect_file`). Aucune sortie ne contient un jeton.
7. **Événements distants** (ticket 015) : `crates/engine/tests/remote_decision.rs` (la table de
   décision ligne à ligne, ingestion, fusion des marques, ascendance, examen) ;
   `crates/proton/tests/events.rs` (flux du faux serveur : formes, pages, `Refresh`, 2061, 2501,
   404 nu, doublons, désordre, relecture déchiffrée seulement sous les dossiers donnés) ;
   `crates/pdrive/tests/remote_events.rs` (les scénarios T1–T24 de la note 10 § 10.11 sur
   `MemoryDrive`, la vraie base et `sync_once`) ; `crates/pdrive/tests/remote_events_model.rs`
   (test de modèle : historiques distants aléatoires — créer, éditer, renommer, déplacer dedans,
   dehors, vers l'intérieur, corbeille, restauration, suppression définitive, changements sans
   événement — sous pannes aléatoires — pages répétées, inversées, courtes, flux en échec, curseur
   refusé ou oublié, avance à vide, relectures en échec ou en retard jusqu'à 3 s, crash aux
   transactions du miroir — ; au repos : S7 (miroir = arbre du serveur restreint au périmètre, et
   les deux côtés égaux), rien dans la corbeille locale qui n'ait été retiré à distance, S6 (rejeu
   depuis un ancien curseur sans effet), aucune marque sur un nœud suivi, mode `Steady`). La gate
   en passe 40 graines ; `PDRIVE_EVENTS_CASES`/`PDRIVE_EVENTS_SEED` règlent une campagne (8 000
   graines passées au ticket 015, après neuf défauts de l'orchestration trouvés et corrigés). Faux serveur : journal
   d'événements calculé par différence d'état autour de chaque requête ou changement de test
   (`fake-proton/src/events.rs`).
   Revu au ticket 022 : la différence est faite contre l'état que le journal a décrit en
   dernier (`Journal::seen`), sans rien copier, et seulement après une requête qui peut changer
   un lien (les lectures, `drive/blocks` et le stockage n'y passent pas, sauf un changement de
   test au téléchargement d'un bloc) ; avant, chaque requête copiait le Drive entier et cherchait
   les liens supprimés en quadratique, ce qui rendait 50 000 liens impraticables.
8. **Gros volumes** (ticket 022, `crates/pdrive/tests/scale.rs`, **ignorés**, lancés en release :
   `cargo test --release -p pdrive --test scale -- --ignored --nocapture --test-threads=1`) :
   2 500 fichiers en 100 dossiers par défaut (premier envoi, exécution sans changement, 100
   éditions, premier téléchargement par un autre poste, en processus aussi pour le tas), fichiers
   de 64 Mio et 5 Gio dans les deux sens (même pic exigé) ; moins de 3 min en tout. Mesures : pic du noyau du binaire (`VmHWM`, dernière ligne
   de `--stats`), tas en processus (`peak_alloc`, une exécution entière par `pdrive::run`, puis
   structure par structure), CPU du faux serveur (`/proc/self/stat`). `PDRIVE_SCALE_TOP` règle la
   taille. Le faux serveur s'y prête : `log_paths_only` (journal des requêtes sans en-têtes ni
   corps), `DriveBuilder::file_of_zeros` (gigaoctets de zéros tenus en deux blocs partagés,
   `FakeBlock::data` étant un `Arc`), `TCP_NODELAY` sur sa socket d'écoute (sans lui, chaque
   réponse de plus de 1 Kio attendait 40 ms l'acquittement retardé du client : 229 s au lieu de
   18 s pour 1 250 fichiers). Les bornes de mémoire des transferts restent vérifiées dans la gate
   sur 64 Mio (`download_memory.rs`, `upload_memory.rs`).
9. **Essais réels** (§ 14), hors gate.

`./gate.sh` : `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`
(lints du workspace : `pedantic`, interdiction de `unwrap`/`expect`/`panic`/indexation en code de
production), `cargo build --workspace --all-targets --locked`, `cargo test --workspace --locked`.

---

## 16. Conventions de code

Celles de Louis (skill `rust-developer`) : chaque fonction faillible a **son propre type d'erreur**,
défini juste au-dessus d'elle ; aucun `unwrap`/`expect` en production (exception démontrée en
commentaire sous `#[expect(..., reason = "…")]`) ; types enveloppes pour les concepts du domaine
(`LinkId`, `VolumeId`, `RevisionId`, `EventId`, `NodeName`, `Sha1Digest`…) ; `enum` pour les
ensembles fermés ; fonctions pures autant que possible, E/S et journalisation aux frontières ;
fonctions longues et cohésives plutôt qu'une cascade de petites ; commentaires qui disent pourquoi.
Code et identifiants en anglais ; documents et messages à Louis en français ; sorties de la CLI en
anglais, à la Dropbox (un utilisateur de `dropbox` s'y retrouve).

**Exceptions décidées au ticket 025** à « une erreur par fonction » (les seules ; tout autre partage
est un défaut) :

- **Les ports** (`RemoteDrive`, `LocalFs`, `SessionStore`) : une erreur par méthode du trait,
  définie au-dessus du trait et rendue par chacun de ses adaptateurs ; c'est ce qui fait d'eux des
  ports. Leurs variantes portent du texte pour l'affichage là où le type de l'adaptateur ne doit
  pas traverser le port (`pdrive-proton` hors du moteur, `Box<dyn Error>` du magasin de session
  défini dans `pdrive`).
- **Les erreurs d'une couche de transport**, rendues par ses quelques points d'entrée qui font la
  même opération : `api::SendError` (une requête HTTP, d'API ou de bloc), `session::RequestError`
  (la même, authentifiée par la session), `RunError` de la CLI (l'écriture sur le terminal, seul
  échec d'une commande une fois ses propres erreurs affichées).
- **L'accumulateur de l'orchestrateur** : `Halt` (pourquoi une exécution s'arrête) et `Effecting`
  (pourquoi un effet n'a pas eu lieu), communs aux étapes d'une exécution parce qu'elles s'arrêtent
  toutes pour les mêmes raisons et que `attempt` les traite en un seul endroit.
- **Le faux serveur** : ses aides de route rendent `Result<_, Reply>`, la réponse HTTP elle-même,
  pas une erreur de la fonction.
- **Un appel système enveloppé** : une fonction qui ne fait qu'un appel système (`statx_at`,
  `statx_of`, `open_folder`…) rend son `Errno`, l'erreur même du noyau ; et les méthodes des traits
  de la bibliothèque standard (`Read`, `Write`) gardent la signature imposée. Dès qu'une fonction
  enchaîne plusieurs appels, elle a son type, qui dit lequel a échoué.

Ne sont pas des exceptions : une donnée de classement que plusieurs erreurs portent sans qu'aucune
fonction ne la rende (`secret_store::KeyringFailure` : verrouillé, injoignable, refusé), et une
issue du domaine rendue comme une valeur (`daemon::ConnectionEnd`, `Waited`, `Next`). Le texte
d'une erreur n'est produit qu'à la frontière : impression de la CLI (une session expirée dite
partout de la même façon par `proton_message`), journal et `Reply::Error` du démon.

`./conformity.sh`, lancé par la gate, compte dans le code de production les `Result<…, String>`, les
`.unwrap()`/`.expect(` non couverts par un `#[expect(…, reason = …)]` et les fonctions publiques qui
prennent un `bool` : tous à zéro depuis le ticket 025, la gate échoue au premier.

---

## 17. Hors périmètre de la première version

Fichiers à la demande (FUSE), partage, photos, appareils (« Computers »), synchronisation LAN,
plusieurs dossiers synchronisés, plusieurs comptes, volumes partagés avec moi, Proton Docs/Sheets
(ignorés et signalés), clés de sécurité FIDO2, connexion SSO, connexion par le navigateur (peut-être
plus tard), reprise d'un transfert au milieu d'un fichier, limitation de bande passante, icône SNI et
emblèmes Nautilus (prévus après la première version, sur la requête `filestatus`), paquet AUR,
Crypto v2 (à porter quand Proton la publiera dans le SDK).

---

## 18. Risques et questions ouvertes

- **Acceptation de notre `x-pm-appversion`** et CAPTCHA : accepté en lecture et au rafraîchissement, sans CAPTCHA, au premier essai réel (28/11), pour les écritures de métadonnées (ticket 005), et pour l'envoi et le téléchargement de blocs (ticket 009, ~50 Mio dans chaque sens).
- **Envoi essayé en réel** (ticket 009) : jetons de vérification acceptés, `BareURL` sur `*-storage.proton.me`, `delete_multiple` et `DELETE` de nos brouillons acceptés, fichiers relus identiques par pdrive. Reste à confirmer par Louis : **lisibilité dans l'application web** d'une clé v4 AEAD + contenu `SEIPDv2` (note 03 § 14), aperçu d'après le `MIMEType`, historique des versions (`docs/premier-essai.md`, dossier `a-verifier-par-louis/`).
- **Rafraîchissement de la session importée** sous notre identifiant : accepté (§ 14, 28/11).
- **Connexion réelle jamais essayée** (`pdrive login` : SRP, TOTP, 9001, scope `drive`), ni
  l'unité systemd, ni le greffon de la barre à l'écran : c'est le premier essai de Louis,
  `docs/premier-essai.md`, qui dit aussi ce qui peut différer du faux serveur (§ 4.3).
- **Crypto v2** (2027) : confinée à `pdrive-proton/{crypto,drive}` ; suivre le SDK.
- **`proton-rpgp` instable** (API cassante à chaque mineure) : version épinglée, montée par ticket.
- **Limites inotify** sur de très grands arbres : repli sur scans périodiques, signalé.
- **Contrôles du serveur** non documentés : le faux serveur est plus strict ; chaque écart découvert
  en réel devient une règle du faux serveur et un test.
