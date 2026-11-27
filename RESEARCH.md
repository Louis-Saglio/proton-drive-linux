# RESEARCH.md — État des lieux et choix du chemin technique

Rédigé dans la nuit du 27 au 28 novembre 2026 (phase 0). Ce document est la synthèse ; le détail,
avec les références ligne par ligne au code source lu, est dans `docs/recherche/` :

| Note | Sujet |
| --- | --- |
| [01](docs/recherche/01-sdk-officiel-interface.md) | SDK officiel TypeScript : interface publique, exigences, câblage par la CLI officielle |
| [02](docs/recherche/02-protocole-noeuds-et-cles.md) | Protocole : volumes, partages, nœuds, hiérarchie de clés, noms, xattr, écritures de métadonnées |
| [03](docs/recherche/03-protocole-upload-download.md) | Protocole : envoi, téléchargement, révisions, blocs, jeton de vérification, manifeste |
| [04](docs/recherche/04-authentification-et-compte.md) | Authentification SRP, 2FA, mode deux mots de passe, clés de compte, session, reprise de session |
| [05](docs/recherche/05-sdk-csharp-et-ffi.md) | SDK C#, exports C (NativeAOT), bindings, `dotnet-crypto` |
| [06](docs/recherche/06-crypto-rust.md) | Bibliothèques crypto Rust (`proton-crypto-rs`, rPGP, Sequoia, portages tiers) |
| [07](docs/recherche/07-moteur-synchro-windows.md) | Moteur de synchronisation du client Windows officiel (idées seulement, GPL-3.0) |
| [08](docs/recherche/08-go-proton-api-et-rclone.md) | `go-proton-api` (dont son faux serveur), Proton-API-Bridge, rclone ; règles du vrai serveur |
| [09](docs/recherche/09-etat-des-lieux-linux.md) | État des lieux Linux (officiel, communauté), CGU, comportement de référence Dropbox, waybar, SNI, Nautilus |
| [10](docs/recherche/10-evenements.md) | Protocole d'événements Drive et algorithme de consommation recommandé |
| [12](docs/recherche/12-client-communautaire-narrrl.md) | Client communautaire `narrrl/proton-drive-linux` et son registre de ~300 bugs réels |

La note 11 (audit approfondi du portage Rust tiers `proton-sdk`/`proton-drive-rs`) n'a pas été
terminée : le sous-agent a été coupé par l'épuisement du quota du modèle. Les faits utiles sur ce
portage sont repris ici depuis les notes 06, 09 et 12 et de mes propres lectures. Les notes 07 et
12 ont été écrites d'après du code GPL-3.0 : elles décrivent des idées, elles ne contiennent pas de
code à reprendre.

## 1. Sources locales

Clones superficiels en lecture seule dans `refs/` (ignoré par git), faits le 2026-11-27 :

| Dépôt | Commit | Date | Licence |
| --- | --- | --- | --- |
| [ProtonDriveApps/sdk](https://github.com/ProtonDriveApps/sdk) | `39933bb1` | 2026-11-19 | MIT |
| [ProtonDriveApps/windows-drive](https://github.com/ProtonDriveApps/windows-drive) | `123f65d8` | 2026-10-29 | GPL-3.0 |
| [ProtonDriveApps/dotnet-crypto](https://github.com/ProtonDriveApps/dotnet-crypto) | `fc2c1088` | 2026-10-22 | MIT |
| [ProtonMail/proton-crypto-rs](https://github.com/ProtonMail/proton-crypto-rs) | `3f28b875` | 2026-11-11 | MIT |
| [ProtonMail/clients](https://github.com/ProtonMail/clients) | `2ecb794d` | 2026-06-24 | GPL-3.0 / AGPL-3.0 |
| [ProtonMail/WebClients](https://github.com/ProtonMail/WebClients) | `2fe725ce` | 2026-11-27 | GPL-3.0 |
| [ProtonMail/go-proton-api](https://github.com/ProtonMail/go-proton-api) | `79fbe062` | 2026-11-02 | MIT |
| [ProtonMail/go-srp](https://github.com/ProtonMail/go-srp) | `d3236887` | 2025-01-21 | MIT |
| [ProtonMail/gopenpgp](https://github.com/ProtonMail/gopenpgp) | `dcc4859a` | 2026-09-30 | MIT |
| [henrybear327/Proton-API-Bridge](https://github.com/henrybear327/Proton-API-Bridge) (+ forks rclone) | `4ab06a05` | 2025-01-27 | MIT |
| [narrrl/proton-sdk-rs](https://github.com/narrrl/proton-sdk-rs) | `0e8db2d8` | 2026-11-25 | MIT |
| [narrrl/proton-drive-linux](https://github.com/narrrl/proton-drive-linux) | `9b541899` | 2026-11-27 | MIT |
| [narrrl/proton-rs](https://github.com/narrrl/proton-rs) | `414093f7` | 2026-11-22 | MIT |
| [tirbofish/proton-sdk-rs2](https://github.com/tirbofish/proton-sdk-rs2) | `1b996857` | 2026-11-02 | MIT |
| [osirison/proton-drive-sync-engine](https://github.com/osirison/proton-drive-sync-engine) | `7f2c51e9` | 2026-11-18 | Apache-2.0 |

## 2. Ce qui existe au 2026-11-28

### 2.1 Côté Proton

- **Aucun client Linux officiel**, ni bêta publique, ni bêta fermée annoncée. La feuille de route
  du 2026-10-15 ([blog](https://proton.me/blog/2026-autumn-winter-roadmaps)) vise « une bêta de
  l'application Linux officielle », d'abord en démon sans interface, sans date ; l'interface est
  renvoyée à 2027 (Reddit, directeur de l'ingénierie Drive, [2026-08-26](https://www.reddit.com/r/ProtonDrive/comments/1vyy38c/)).
  La page [de téléchargement](https://proton.me/drive/download) ne propose que la CLI. (note 09 §1)
- **Le moteur de synchronisation officiel est lisible** dans `windows-drive`
  (`sync/cs/src/Proton.Drive.Sdk.Sync.*`, .NET 10, GPL-3.0) ; Proton dit que le client Linux
  réutilisera ce moteur. Il n'est ni exporté par le SDK ni utilisable depuis Rust. (notes 07, 09)
- **SDK officiel** ([ProtonDriveApps/sdk](https://github.com/ProtonDriveApps/sdk), MIT) :
  TypeScript (`@protontech/drive-sdk` 0.24.0, npm, 2026-11-19) et C# (`cs/v0.33.1`, 2026-11-18),
  bindings Kotlin/Swift en incubation. **Pas de SDK Rust.** Statut : « not yet ready for
  third-party production use » ; projets personnels non commerciaux autorisés sous conditions.
  Le SDK ne fait ni connexion ni session : l'hôte fournit HTTP, compte, clés déverrouillées.
  Module « Sync — coming soon », sans code. (notes 01, 05)
- **CLI officielle** `proton-drive` 0.9.0 (2026-10-05, TypeScript + Bun) : pas de synchronisation,
  pas de montage, connexion par le navigateur. La piloter depuis un démon est lent et fragile
  (cache jamais rafraîchi, pas de concurrence ; constaté en production par osirison). (notes 01, 09)
- **Règles pour clients tiers** (README du SDK, et fil du forum rclone 53609 où des ingénieurs de
  Proton ont précisé les règles entre mars et septembre 2026) : `x-pm-appversion` honnête de la
  forme `external-drive-{nom}@{semver}-{canal}` (nom en minuscules et tirets bas, **pas de tiret** :
  un tiret donne 400 code 2064) ; hôte `drive-api.proton.me` uniquement ; synchronisation par
  événements, sondage au plus toutes les 30 s, pas de parcours récursifs fréquents ; backoff
  exponentiel ; pas de marque Proton ; mention « application tierce non prise en charge par Proton »
  avant toute saisie d'identifiants. (notes 01 §10, 08 §4, 09 §2)
- **CGU modifiées le 2026-11-05** ([proton.me/legal/terms](https://proton.me/legal/terms), §2.10) :
  l'accès automatisé est permis tant que le trafic reste indiscernable d'un usage humain normal.
  Incidents connus : blocages **temporaires** de connexion (code 2028, levés après ~24 h sans
  tentative), CAPTCHA (9001) au changement d'identifiant d'application ; aucun témoignage de
  compte fermé. (note 09 §6)

### 2.2 Le format cryptographique

- Hiérarchie : clé utilisateur (déverrouillée par le « mot de passe de clés » = 31 derniers
  caractères de `bcrypt($2y$, coût 10, sel)`) → clé d'adresse (jeton chiffré par la clé
  utilisateur et signé) → clé de partage → clé du nœud racine → clé de chaque nœud. Chaque clé est
  verrouillée par une phrase secrète aléatoire, chiffrée pour la clé du parent et signée par la clé
  d'adresse. Les noms sont chiffrés pour la clé du parent ; l'unicité dans un dossier repose sur
  `Hash = HMAC-SHA256(hash key du parent, nom UTF-8)` en hexadécimal, **sans normalisation Unicode
  ni réduction de casse**. (note 02)
- **« Crypto 1.5 » en production depuis juin 2026** ([blog du 2026-06-04](https://proton.me/blog/drive-cryptography-update)) :
  les nouveaux fichiers utilisent un PKESK v6 et des blocs SEIPDv2 (AES-256-GCM). Toutes les
  révisions d'un fichier doivent garder le format de la première, sinon rejet. rclone a produit
  pendant un mois des fichiers illisibles par l'application web en se trompant sur ce point.
  (notes 03, 06 §3, 09 §2.1)
- **« Crypto v2 » annoncée** (README du SDK : « fin 2026 / début 2027 » ; Proton : « will slip to
  2027 ») : changement profond du chiffrement des métadonnées ; tout client limité à l'ancien modèle
  cessera d'interopérer. Des traces existent déjà dans les types générés (`/drive/v3/…`,
  `*CryptoV2*`, erreur 2032) mais aucun SDK ne les appelle. **Aucune spécification publique.**
  (notes 02 §13, 08, 09)
- Envoi : brouillon → code de vérification → par bloc de 4 Mio : chiffrement, signature détachée
  chiffrée, SHA-256 du chiffré, **jeton de vérification** (XOR du code serveur avec les 32 premiers
  octets du bloc chiffré, après déchiffrement de contrôle) → URL de stockage → `POST` multipart →
  validation de la révision avec `ManifestSignature` (signature détachée armurée, par la clé
  d'adresse, des SHA-256 des blocs concaténés) et `XAttr` chiffré (taille, mtime, tailles de blocs,
  SHA-1 du clair). Sans jeton de vérification, le stockage refuse le bloc (rclone n'en envoie pas
  et ne fonctionne que par une exemption temporaire). (notes 03, 08)
- Comparaison sans télécharger : `RevisionID` de la révision active (identité), puis SHA-1 du clair
  et taille tirés des xattr déchiffrés. **Le mtime d'un nœud n'est pas une identité de révision**
  (le serveur le réécrit au déplacement et à la validation). (notes 03 §11, 12 §4.2)

### 2.3 Événements

`GET drive/volumes/{vol}/events/latest` puis `GET drive/v2/volumes/{vol}/events/{id}` : un
événement ne porte qu'un `LinkID`, un parent éventuel, `IsTrashed`, `IsShared` et un type (0 Delete,
1 Create, 2 Update, 3 UpdateMetadata). Aucune métadonnée : il faut relire le nœud par ID. Mise à la
corbeille = type 3 avec `IsTrashed`. Un sous-arbre déplacé ou mis à la corbeille ne produit qu'un
événement pour sa racine. Doublons, rejeu et désordre observés. `Refresh=true` : curseur perdu,
revérification complète. Rétention « environ un mois », non garantie. Le flux couvre tout le volume.
(note 10)

### 2.4 Bibliothèques Rust

| Bibliothèque | Statut | Verdict |
| --- | --- | --- |
| `proton-rpgp` + `proton-srp` (Proton, MIT) | OpenPGP au profil Proton sur rPGP ; SRP client **et serveur**. C'est le socle de la crypto du SDK C# officiel (`dotnet-crypto` enveloppe exactement ces deux crates). Seul chemin Rust qui produit le format AEAD actuel. Publiés au registre cargo de Proton (`rust-registry.proton.me`, public, sans authentification) et sur le miroir GitHub. « Not intended or vetted for general usage outside Proton » : pas de support, API instable (11 versions mineures en 10 mois). | **Retenu** |
| `proton-crypto` / `proton-crypto-account` (Proton, MIT) | Couche générique à deux moteurs (Go par défaut, Rust en option) ; le moteur Go n'expose pas l'AEAD. Utile en dépendance de **test** pour fabriquer des comptes factices. | Tests seulement |
| crates `proton-crypto*` **sur crates.io** | Republiés par un tiers (`tirbofish`), manifestes modifiés, numéros de version sans rapport avec les officiels. | **Écartés** (chaîne d'approvisionnement) |
| `muon` (Proton) | Client HTTP/session officiel de Mail, téléchargeable au registre Proton, **sans licence** dans le paquet. | Écarté (droit) ; bonne lecture |
| `ProtonMail/clients` (login, session, clés en Rust) | AGPL/GPL, non publié, couplé au monorepo. | Écarté (licence) |
| `pgp` (rPGP) en direct | MIT/Apache ; obligerait à réécrire le profil Proton. | Écarté (via `proton-rpgp`) |
| `sequoia-openpgp` | LGPL, Nettle par défaut, aucune convention Proton. | Écarté |
| `proton-sdk` + `proton-drive-rs` (narrrl, MIT) | Portage pur Rust complet du SDK (SRP, TOTP, clés, nœuds, envoi/téléchargement AEAD, événements), 0.12.6 (2026-11-22), ~31 700 lignes dont un `client.rs` de 10 400 lignes ; 50 versions en 5 mois ; mainteneur unique ; suit l'amont (`UPSTREAM_SYNC.md`). N'utilise pas les crates crypto de Proton (rPGP direct, SRP maison à temps variable sur `num-bigint`). | Référence de lecture, pas fondation (§3) |
| `proton-drive-sdk` (tirbofish) | Portage piloté par agent, très peu utilisé. | Écarté |

(notes 06, 09 §4, 12 ; métadonnées `cargo info` du 2026-11-27)

Vérifié cette nuit : `proton-rpgp` 0.10/0.11 et `proton-srp` 0.9 se compilent ici (cargo 1.98.1),
depuis le registre Proton comme depuis le miroir GitHub au commit `3f28b875`.

### 2.5 Clients communautaires pour Linux

Plus de 70 dépôts sous le sujet GitHub `proton-drive` (2026-11-27), presque tous récents et à un
seul auteur (tableau complet : note 09 §4). Les plus pertinents :

- **`narrrl/proton-drive-linux`** (Rust, MIT, v3.10.0, AUR `proton-drive-for-linux`) : le plus
  abouti. Mais « My files » n'existe localement que comme **montage FUSE** à la demande ; un dossier
  ordinaire synchronisé dans les deux sens n'est possible que pour un **sous-dossier** de My files
  (`sync attach`, fonction de 13 jours) ; FUSE et GTK sont des dépendances dures ; pas de
  `filestatus`, pas d'état agrégé pour une barre, pas d'exclusion à la Dropbox ; suppression
  distante → suppression définitive locale. Son **registre de 302 bugs** (`docs/BUGS.md`) est la
  source la plus précieuse de cette recherche : pertes de données par « absence prise pour une
  suppression », faux conflits par mtime, plans périmés, garde-fous contournés, comportements de
  l'API (note 12 §4).
- **`osirison/proton-drive-sync-engine`** (Rust, Apache-2.0) : pilote la CLI officielle ; trois
  sources de vérité + SQLite ; documente des pièges réels du flux d'événements (note 10 §8).
- **`steph-ben/nucleon-sync`** (Bun + SDK JS officiel), **`NSky/protondrive-client`** (SDK C#) :
  jeunes, runtime embarqué.
- **rclone `protondrive`** : expérimental, sans mainteneur attitré, incidents de format et de
  corruption en 2026 ; à écarter comme fondation. (notes 08, 09 §5)

Aucun projet ne réunit : dossier ordinaire `~/ProtonDrive` ↔ racine de My files, CLI calquée sur
`dropbox`, module waybar, Rust natif sans runtime embarqué ni FUSE.

### 2.6 Comportement de référence (Dropbox)

`dropbox status` (« Up to date », « Syncing N files… »), `dropbox filestatus` (« chemin: up to
date | syncing | unsyncable | selective sync »), `dropbox exclude add|remove|list` (dossiers
seulement : le dossier exclu quitte le disque et reste dans le nuage), copies « `nom (Louis's
conflicted copy AAAA-MM-JJ).ext` », suppressions récupérables dans « Deleted files ». Articles
d'ingénierie : [« Rewriting the heart of our sync engine »](https://dropbox.tech/infrastructure/rewriting-the-heart-of-our-sync-engine)
(2020-03-09 : identifiants stables, un fil de contrôle déterministe, Rust) et
[« Testing sync at Dropbox »](https://dropbox.tech/infrastructure/-testing-our-new-sync-engine)
(2020-04-20 : trois arbres distant / local / synchronisé, tests aléatoires à graine, CanopyCheck,
Trinity). (note 09 §7)

## 3. Options comparées pour parler à Proton Drive

| Critère | (a) Protocole natif Rust sur `proton-rpgp`/`proton-srp`, porté du SDK officiel | (b) Dépendre de `proton-sdk`/`proton-drive-rs` (narrrl) | (c) SDK C# en bibliothèque native (NativeAOT + exports C) | (d) SDK TypeScript dans un processus Bun/Node auxiliaire | (e) Piloter la CLI officielle |
| --- | --- | --- | --- | --- | --- |
| Conformité crypto | Celle de Proton : mêmes crates que le SDK C# | Réimplémentation tierce du profil OpenPGP, SRP maison | Celle de Proton | Celle de Proton | Celle de Proton |
| Qui voit les secrets | Notre code + crates Proton | Un auteur tiers unique | Runtime .NET (copies en mémoire managée) | Runtime JS | La CLI |
| Connexion, session, 2FA | À écrire (le SDK ne les fournit pas non plus) | Fournies | À écrire (côté hôte) | À écrire (module account incubé) | Navigateur, par la CLI |
| Événements, contrôle fin des transferts | Complet | Complet | Complet mais derrière protobuf | Complet | Inexistant / cache périmé |
| Chaîne de build | cargo seul | cargo seul | cargo + .NET 10 AOT + recette non publique, aucun binaire linux-x64 | cargo + Bun/Node (~80 Mo) | cargo + binaire Proton |
| Suivi de l'API / Crypto v2 | À porter nous-mêmes, isolé dans un crate | Dépend de la disponibilité d'un tiers | Rebâtir et adapter le binding à chaque version | Mettre à jour le paquet npm | Gratuit |
| Testabilité hors ligne | Totale (faux serveur HTTP) | Bonne (URL de base surchargeable) | Faible (FFI) | Moyenne | Faible |
| Conformité aux principes de Louis (Rust, simplicité, pas de runtime) | Oui | Oui | Non | Non | Non |
| Délai jusqu'au premier fichier synchronisé | Le plus long (~8 tickets de protocole) | Le plus court | Long et risqué | Moyen | Court, mais impasse |

## 4. Décision

**Option (a) : implémentation native en Rust du protocole Drive, isolée dans un crate
`pdrive-proton`, sur les crates officiels `proton-rpgp` et `proton-srp`, en portant fidèlement le
SDK officiel (MIT, TypeScript et C#) avec les notes 02, 03, 04 et 10 comme spécification.**

Raisons, par ordre de poids :

1. **Ne jamais corrompre de données et rester lisible par les clients officiels.** La crypto est
   faite par le code même que Proton embarque dans son SDK C# ; le format AEAD actuel n'est
   accessible que par ce chemin en Rust. Les incidents de rclone et le registre de bugs de narrrl
   montrent que le risque vient surtout des écarts de format et des cas limites du protocole : nous
   voulons les maîtriser et les tester nous-mêmes.
2. **Maintenabilité quand l'API évolue.** Crypto v2 arrivera en 2027 et cassera tout client non
   mis à jour. Dans les options (b) à (e), la date de notre mise à jour dépend d'un tiers ou d'une
   chaîne de build lourde. En (a), le changement est confiné à un crate dont l'interface vers le
   moteur (le port `Remote`) ne bouge pas, et le SDK officiel sert de référence vivante à porter.
3. **Principes de Louis** : Rust, pas de runtime embarqué, pas d'Electron, un seul outil de build.
4. **Sécurité** : le mot de passe de clés et les clés déverrouillées ne passent que par notre code
   et les crates de Proton.

Ce que la décision coûte, et comment on le limite :

- **Plus de travail** avant la première synchronisation réelle. Le découpage en tickets (voir
  `todo/`) livre une couche par ticket, chacune testée contre un faux serveur et, quand c'est sûr,
  sur le vrai compte de Louis (session importée), dans un dossier de test.
- **Risque d'écart de format.** Contre-mesures : crypto entièrement déléguée à `proton-rpgp`
  (aucune primitive OpenPGP à la main) ; vecteurs de test officiels (`proton-rpgp/test-data`,
  `dotnet-crypto/tests/data`, `proton-srp/tests`) ; faux serveur plus strict que le vrai là où l'on
  doute ; aller-retour réel dans le dossier de test ; contrôle final par Louis depuis l'application
  web (`docs/premier-essai.md`).
- Le portage tiers `proton-sdk-rs` reste une **lecture de référence** (MIT) pour les détails non
  documentés (heure serveur pour dater les clés, paramètres de pagination, réponses 202), avec
  mention de la source dans le code quand une idée en vient.

Écartés : (b) parce qu'il confierait clés et contenu à une réimplémentation tierce non auditée,
à mainteneur unique, écrite très vite, sans les crates crypto de Proton ; (c) pour la chaîne de
build (.NET AOT sans recette publique, trois runtimes dans un processus, FFI `unsafe`) ; (d) pour
le runtime embarqué ; (e) pour le cache périmé et l'absence d'événements.

**Attendre le client officiel ?** Pas de date, lancement limité au démon, probablement en .NET, sans
CLI d'état ni module de barre annoncés. Le projet garde sa valeur propre (moteur de synchronisation
et ses tests, intégration au bureau de Louis) et son port `Remote` permettrait de brancher plus tard
un composant officiel. Signaux à surveiller : annonce d'une bêta Linux, notes de migration Crypto v2
dans le README du SDK, projet `Proton.Drive.Sdk.Sync.Linux`.

## 5. Dépendance aux crates de Proton : modalités

- Source : **miroir GitHub officiel** `https://github.com/ProtonMail/proton-crypto-rs`, épinglé par
  `rev` (`3f28b875…`, versions `proton-rpgp` 0.10.0 et `proton-srp` 0.9.0). Le registre cargo de
  Proton est en avance (0.11.1 du 2026-11-25) mais il faut le déclarer dans `.cargo/config.toml`,
  fichier que l'environnement de cette nuit refuse d'écrire (fichier « sensible »). Passer au
  registre est un changement de deux lignes, à faire par Louis s'il le souhaite (voir
  `ARCHITECTURE.md` § Dépendances).
- **Jamais** les crates homonymes de crates.io.
- `Cargo.lock` versionné, `--locked` dans la gate ; chaque montée de version est un diff relu.

## 6. Leçons tirées des clients existants (à appliquer dès la conception)

Du registre de bugs de narrrl (note 12 §4), du moteur Windows (note 07 §10) et d'osirison (note 10 §8) :

1. **Une absence n'est pas une suppression.** Un scan ou un listing incomplet (erreur de
   `read_dir`, nœud indéchiffrable, page manquante, délai dépassé) ne doit produire aucune
   suppression : trois états par chemin, présent / absent prouvé / inconnu ; « inconnu » gèle son
   sous-arbre.
2. **Une suppression distante se prouve par une relecture par ID**, jamais par une absence dans un
   listing d'enfants ; elle va dans la corbeille locale (XDG), jamais `unlink`.
3. **Garde-fous de masse** : racine absente, vide ou remplacée (point de montage) ; part importante
   des éléments supprimés d'un coup → arrêt et décision explicite, avec une sortie non destructive.
4. **L'identité de révision est l'ID de révision distant et le contenu (SHA-1), jamais le mtime.**
5. **La base enregistre exactement ce qui a été transféré**, jamais une relecture postérieure.
6. **Le plan est périmé au moment d'agir** : revérifier l'état attendu juste avant chaque effet de
   bord, des deux côtés (`CurrentRevisionID` et `OriginalHash` côté serveur ; inode, taille, mtime
   côté disque).
7. **Les exclusions et les changements de configuration ne produisent jamais de suppression.**
8. **Pas de remplacement atomique côté serveur** ; un enregistrement d'éditeur (temporaire +
   `rename`) doit devenir une nouvelle révision du nœud existant.
9. **Le listing n'est pas cohérent juste après une écriture** ; les événements de nos propres
   écritures doivent être absorbés par comparaison d'état.
10. **Noms distants** : refuser `/`, NUL, `.`, `..` et les noms trop longs avant tout accès disque.
11. **N'envoyer qu'un fichier stable** ; détecter une lecture « déchirée ».
12. **Chaque action destructive écrit une ligne d'audit avec sa cause.**
13. **`synchronous=FULL`** pour les commits SQLite qui acceptent un changement.
14. **Les refresh tokens sont à usage unique** : un seul processus rafraîchit, et persiste le
    nouveau couple immédiatement.

## 7. Ce qu'on ne peut pas savoir sans compte réel

Acceptation de notre `x-pm-appversion` (CAPTCHA possible), statuts HTTP exacts de beaucoup
d'erreurs, contrôles cryptographiques côté serveur, seuils de débit, rétention des événements,
liaison éventuelle d'une session à l'identifiant d'application qui l'a créée (la session importée
cette nuit vient de rclone : son rafraîchissement sous notre identifiant est un risque, voir
`ARCHITECTURE.md` § Essais réels). Les essais réels sont conçus pour lever ces doutes un par un,
en lecture d'abord.

## 8. Environnement de développement constaté

cargo/rustc 1.98.1 (stable), clippy, rustfmt ; Go 1.27 (mise), Bun, Node, Deno, .NET (`/usr/sbin/dotnet`),
gcc, clang, SQLite 3.54, libdbus 1.16, libsecret 0.21, fuse3 ; gnome-keyring en cours d'exécution.
Absents : shellcheck, cargo-deny, cargo-audit, waybar (voir `missing_tools.md`).
