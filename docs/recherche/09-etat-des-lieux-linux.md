# 09 — État des lieux : Proton Drive sous Linux (officiel, SDK, CLI, communauté), références Dropbox et intégrations de bureau

- **Sujet** : où en est Proton sur Linux, que valent le SDK et la CLI officiels, quels clients communautaires existent, quels risques pour un client tiers, quel comportement de référence (Dropbox) et quelles intégrations de bureau viser.
- **Date** : 2026-11-27 (recherche close dans la nuit du 27 au 28 novembre 2026 ; toutes les pages ont été relues à cette date sauf mention contraire).
- **Conventions** : **[F]** fait sourcé (URL + date de publication ou de dernière activité) ; **[R]** rumeur ou témoignage de forum (non vérifié) ; **[S]** supposition ou inférence de ma part. Une inférence n'est jamais un fait, même quand elle s'appuie sur des faits.
- **Limites de méthode** : Reddit refuse les requêtes automatiques ; les fils r/ProtonDrive ont été lus via l'archive tierce Arctic Shift (`https://arctic-shift.photon-reddit.com/api/...`), texte intégral, les URL citées sont celles de Reddit. Les pages web ont été lues par un outil qui résume : les citations longues sont des fragments exacts mis bout à bout ; les clauses des CGU ont en plus été relues dans le HTML brut. Les compteurs GitHub (étoiles, commits) sont ceux affichés le 2026-11-27. Aucun appel à l'API Proton, aucun compte.

## 0. L'essentiel

1. **Il n'existe toujours pas de client Proton Drive officiel pour Linux, ni bêta publique, ni bêta fermée connue, ni dépôt.** Proton vise une **bêta d'un démon de synchronisation sans interface** ; l'interface graphique est renvoyée à 2027. Aucune date. [F, §1]
2. **Le moteur de synchronisation officiel existe déjà en source ouverte** : c'est du C# (.NET 10), dans le dépôt du client Windows, sous l'espace de noms `Proton.Drive.Sdk.Sync.*`. Le client Linux officiel réutilisera ce moteur. [F pour le code, S pour « le client Linux sera en .NET », §1.4]
3. **Le SDK officiel (TypeScript et C#) reste en pré-version**, « pas prêt pour la production tierce », sans authentification intégrée. Un **second changement de modèle cryptographique (« Crypto v2 ») est officiellement repoussé à 2027** et cassera tout client qui n'implémente que l'ancien modèle. [F, §2]
4. **La CLI officielle (0.9.0, 2026-10-05) ne synchronise pas** et n'a pas de montage ; la piloter depuis un démon est possible mais lent et fragile (cache périmé, pas de concurrence). [F/R, §3]
5. **L'écosystème communautaire a explosé depuis juin 2026** (76 dépôts sous le sujet GitHub `proton-drive`), dont **une réimplémentation Rust native publiée sur crates.io** (`proton-sdk` + `proton-drive-rs`, MIT) et un client complet construit dessus (`narrrl/proton-drive-linux`, v3.10.0, dans l'AUR). [F, §4]
6. **rclone fonctionne par à-coups** : backend classé « expérimental », sans mainteneur attitré, avec en 2026 des fichiers illisibles par l'application web et un bogue de corruption corrigé. [F, §5]
7. **Les CGU de Proton ont été modifiées le 2026-11-05** et encadrent explicitement l'accès automatisé ; les blocages constatés sont des blocages temporaires de connexion (code 2028), pas des fermetures de compte. [F/R, §6]

## 1. Position officielle de Proton sur Linux

### 1.1 Chronologie des déclarations (sources primaires)

| Date | Source | Contenu |
|---|---|---|
| 2025-07-04 | Blog, A. V. Singh — https://proton.me/blog/proton-drive-sdk-preview | [F] « This SDK is a work in progress. It's not ready for production use or third-party apps yet. » ; le SDK est « a step toward offering a client » Linux. |
| 2026-01-26 | Page feuille de route — https://proton.me/drive/roadmap | [F] Entrée « SDK update (in progress) » : « CLI tools for developers, and ultimately a Linux client. » |
| 2026-04-24 | Blog, A. Yen — https://proton.me/blog/2026-spring-summer-roadmaps | [F] « We're also working on the highly anticipated Linux app. » |
| 2026-06-04 | Blog — https://proton.me/blog/drive-sdk-june-2026 | [F] « the Proton Drive client for Linux, built from the ground up to leverage the SDK » ; « a preview of the SDK is available on GitHub ». |
| 2026-06-09 | Blog, M. Hořejšek — https://proton.me/blog/proton-drive-cli | [F] Annonce de la CLI ; « only the applications include a full synchronization engine that runs in the background » ; « a full-featured desktop client with sync is on its way ». |
| 2026-06-09 | Reddit, u/Proton_Andrew (flair « Director of Engineering - Drive ») — https://www.reddit.com/r/ProtonDrive/comments/1u1j4eu/ | [F] « The Journey to A Proton Drive Linux Client » : stratégie en trois volets (client de bureau, CLI, SDK) ; preuve de concept interne (« an initial version of the Windows sync engine running on Linux and powering a UI ») ; « It will of course be open-sourced as well. » ; « I will be very surprised if a beta does not happen by the end of the year, but I'm not able to make a promise ». |
| 2026-06-09/11 | Commentaires du même fil et de l'AMA https://www.reddit.com/r/ProtonDrive/comments/1u04ftl/ | [F] Voir §1.3. |
| 2026-08-26 | Reddit, u/Proton_Andrew — https://www.reddit.com/r/ProtonDrive/comments/1vyy38c/ | [F] « Proton Drive Roadmap for the second half of 2026 » : « It is still our intention to release a **beta** of the official Proton app for Linux this year. […] this initial launch will likely consist of our headless daemon-mode only » ; « A UI client will come along as well, but it probably will not be ready to launch this year » ; résumé : « headless sync engine daemon mode to get started, UI coming 2027 ». |
| 2026-10-15 | Blog, A. Yen — https://proton.me/blog/2026-autumn-winter-roadmaps | [F] « We are working towards releasing a beta of the official Proton Drive app for Linux. The initial launch will likely consist of our headless daemon mode only, meaning you'll have a sync engine running that keeps a configurable list of directories up to date ». Pas de date. |
| 2026-11-06 | Reddit, u/Proton_Andrew — fil https://www.reddit.com/r/ProtonDrive/comments/1xourlu/ | [F] « We don't officially support any third-party software or tools that interact with Proton Drive » ; neutralité revendiquée ; « no third-party tool is officially supported, use it at your own risk » qualifié d'attitude correcte. |

### 1.2 État constaté au 2026-11-27

- [F] La page de téléchargement ne propose pour Linux que la CLI (« Download the Proton Drive CLI […] for Linux, macOS, or Windows ») : aucune application ni démon Linux. https://proton.me/drive/download (lue le 2026-11-27).
- [F] L'organisation GitHub ne contient aucun dépôt de client Linux : 11 dépôts (`android-drive`, `mac-drive`, `sdk`, `sdk-swift`, `windows-drive`, `dotnet-crypto`, `ios-drive`, etc.). https://github.com/orgs/ProtonDriveApps/repositories (2026-11-27).
- [F] Flathub ne liste aucune application Proton Drive (recherche « proton drive » le 2026-11-27 : seul `me.proton.Pass` apparaît). https://flathub.org
- [F] Aucun message officiel n'annonce une bêta. Dans les fils des 11, 22 et 24 novembre 2026, les modérateurs bénévoles citent encore la feuille de route (« Also soon ») et les utilisateurs attendent (« even a beta would be fine at this point »). https://www.reddit.com/r/ProtonDrive/comments/1xtlqqb/ , https://www.reddit.com/r/ProtonDrive/comments/1y2dn52/ , https://www.reddit.com/r/ProtonDrive/comments/1y4bgnr/
- [F] La demande UserVoice « Drive Linux » a 2 180 votes, sans statut ni réponse d'administrateur ; derniers commentaires du 24 novembre 2026. https://protonmail.uservoice.com/forums/932839-proton-drive/suggestions/51117355-drive-linux
- [R] Un modérateur bénévole (pas un employé) soutient que « Autumn & Winter 2026 covers September 2026 until March 2027 », ce qui autoriserait une sortie au premier trimestre 2027. Fil 1xtlqqb, 2026-11-11.
- [F] Proton recrute : l'annonce du 26 août renvoyait à une offre « full-time Linux developer » ; le site carrières affiche le 2026-11-27 un poste « Product Engineer (Linux) » (Barcelone, Genève, Londres, étiqueté « New ») : « building native, open-source experiences that integrate deeply with the operating system ». https://job-boards.eu.greenhouse.io/proton/jobs/5047353101
- [S] L'expression « bêta limitée » du brief ne figure dans aucune source primaire que j'ai lue ; Proton parle de « beta » et, le 2026-06-09, d'un « public beta program » (commentaire `oqmf0e6` de l'AMA).

### 1.3 Ce que Proton a dit du futur client (commentaires d'employés, juin-août 2026)

- **Périmètre** [F] : « The Linux app will function akin to the Windows application […] it will have a sync engine, you will be able to keep files offline » (u/Proton_Andrew, 2026-06-11, `or0gmpy`) ; parité visée à terme avec Windows et macOS, sortie initiale « with a narrow scope » (u/vonaesch, « Proton Dev », 2026-06-09).
- **Démon sans interface** [F] : en juin, « we don't have any official plans to provide a headless sync engine », corrigé le jour même (« the current proof of concept client, which contains the sync engine, can indeed run headless ») ; en août c'est devenu le plan de lancement. Le démon « is/will be the officially supported solution » pour la synchronisation continue ; une commande de synchronisation ponctuelle depuis la CLI est seulement envisagée (« no promises »).
- **Interface graphique** [F] : prévue, « native » (u/vonaesch), pilotée par les ingénieurs (« more technical »), pas avant 2027.
- **Pas de montage** [F] : « We don't currently have a plan to provide the ability to mount your Proton Drive as a filesystem » (2026-06-11, `oqzse6j`).
- **Distributions et paquets** [F] : pas de limitation à une distribution ; Flatpak demandé, non promis ; « I will have more to say on that subject in 2027 » (2026-08-27, `p668l65`).
- **Open source** [F] : oui (« It will of course be open-sourced as well », 2026-06-09).
- **SDK** [F] : « Every HTTP call the Linux client makes to a Proton Drive endpoint has to be made through the SDK, with no exceptions. » (fil 1u1j4eu).
- **Délais** [F] : « it will most definitely be here within 2027, the question is whether it will be here BEFORE 2027 or not » (2026-06-10, `oqs0h3b`).

### 1.4 Langage et architecture : ce qui est établi et ce qui est déduit

- [F] Le SDK « non web » est en C# : « the C# SDK that is used across Windows, Mac, Android and iOS » (u/Proton_Andrew, 2026-06-09, `oqmhbrm`) ; deux implémentations seulement, TypeScript pour le web et C# pour le reste (fil 1u1j4eu).
- [F] Le moteur de synchronisation est celui de Windows, rendu indépendant du système : « turning our Windows sync capability (the "Sync Engine") into a platform-agnostic capability […] the Linux app is also using the same "Sync Engine" » (2026-08-26).
- [F] Ce moteur est lisible dès aujourd'hui dans `ProtonDriveApps/windows-drive` (GPLv3, mis à jour le 2026-10-29 d'après la page de l'organisation) : `sync/cs/src/Proton.Drive.Sdk.Sync.{Engine,Agent,Adapter,Client,DataAccess,Shared,Windows}`, 1 382 fichiers C#, cible `net10.0` (seul le projet `.Windows` cible Windows). Le projet `Engine` contient `Reconciliation`, `ConflictResolution`, `Consolidation`, `Propagation`. Clone local `refs/windows-drive` du 2026-11-27. Il n'y a pas de projet `.Linux` ni `.Mac` dans l'arbre public.
- [S] Le démon Linux officiel sera donc très probablement un programme .NET bâti sur `Proton.Drive.Sdk.Sync.*` et le SDK C#. Proton ne l'a pas écrit noir sur blanc ; aucune source ne nomme la boîte à outils graphique.
- [R] Un commentaire Reddit du 2026-11-22 affirme que le SDK commun est « written in Rust » : c'est faux au vu du dépôt. Ce qui est exact [F] : Proton introduit du Rust par morceaux (remplacement du runtime Go de cryptographie sur iOS, « common Rust-powered Proton Drive core on Android », module de recherche en Rust), d'après le fil 1vyy38c.

## 2. SDK officiel

- **Dépôt** [F] : https://github.com/ProtonDriveApps/sdk — MIT, 817 étoiles, 1 188 commits, 8 issues ouvertes (2026-11-27). Versions : `@protontech/drive-sdk` 0.24.0 sur npm (2026-11-19, 75 versions depuis le 2025-07-02, https://registry.npmjs.org/@protontech%2Fdrive-sdk) ; C# `cs/v0.33.1` (2026-11-18, `client/cs/CHANGELOG.md`). Aucune « release » GitHub. [R] Les paquets C# ne sont pas publiés sur NuGet (README de `NSky/protondrive-client`, 2026-11-25).
- **Langages** [F] : TypeScript et C# natifs ; Kotlin et Swift en liaisons « incubating » au-dessus du C# (`client/README.md`, clone du 2026-11-27). « We do not plan any other bindings at this moment. However, you can use the C interface. » puis « we do not plan to officially support C interface » (issue #5, 2026-03-02 et 2026-03-04, https://github.com/ProtonDriveApps/sdk/issues/5). **Pas de SDK Rust officiel.**
- **Statut** [F] (README, clone du 2026-11-27) : usage premier = applications Proton ; projets personnels non commerciaux autorisés sous conditions ; « Commercial or production third-party apps: The SDK is not yet ready for third-party production use. » ; « non-compliant clients may be rate-limited or blocked ».
- **Règles pour applications tierces** [F] (même README) :
  - passer par le SDK, sinon offrir les mêmes garanties (cache, synchronisation par événements, limites de parallélisme, backoff exponentiel) ;
  - domaines officiels uniquement ;
  - en-tête `x-pm-appversion` honnête, de forme `external-drive-{name}@{semver}-{channel}+{suffix}`, `{name}` en minuscules et tirets bas ; se faire passer pour un client officiel est interdit ; « a **specific version may be blocked** if it is known to ship a serious bug » ;
  - « Use event-based sync […] Do not poll the API or perform frequent recursive traversals of the file tree » ;
  - limites de débit « per session and user », mêmes règles que les clients officiels ;
  - pas de marque Proton ; avertissement obligatoire à la saisie des identifiants (« This is a third-party application not officially supported by Proton. ») ;
  - la licence MIT couvre le code, pas l'accès au service.
- **Ce que le SDK ne fait pas** [F] : « Authentication or login flows, Session management, User address provider ». Un module de compte expérimental existe dans `incubating/account` (C# et JS) ; « Long-term, there will be Account SDK and package that comes with batteries-included » (issue #72, 2026-10-20). Le SDK ne met pas en cache les clés d'adresse : sans cache côté application, « the client will hit the rate limit » (issue #22, 2026-06-16).
- **Événements** [F] (issue #22, 2026-06-16) : durée de rétention du journal non garantie, « something about a month » ; rafraîchir le curseur au moins une fois par semaine ; le serveur peut demander un rafraîchissement complet.
- **Module « Sync »** [F] : « Sync - Coming soon » dans le README ; « We are figuring out exactly how to package up the sync engine so that it can be consumed by 3p devs as part of the SDK » (2026-08-26). Ce sera du C# [S].
- **Jetons à portée limitée** [F] : refusés en mars (« We don't plan this feature anytime soon », issue #7, 2026-03-02) ; en août, l'accès par jeton est « hoped » pour la CLI cette année, sans promesse.
- **Disponibilité générale** [F] : pas de date. « SDK is moving steadily towards the v1.0 release » ; Crypto v2 est « the last major blocker for reaching SDK v1.0 » (2026-08-26). [S] Donc pas de v1.0 avant 2027.
- **Blocage et limitation des tiers** [F] :
  - issue #11 (ouverte le 2026-02-18, close le 2026-03-03) : une CLI tierce avec connexion SRP maison reçoit « We are detecting potentially abusive traffic coming from your network and have temporarily blocked logins » (code 2028) pendant des heures. Réponse du mainteneur : l'identifiant `external-drive-proton-drive-cli@0.1.1` est invalide (tiret interdit, réponse 400 code 2064 « Invalid section name ») et « Rate limit is more strict when client causes many failures ». https://github.com/ProtonDriveApps/sdk/issues/11
  - issue #74 (2026-10-05, close le 2026-10-20) : un client tiers sans SDK reçoit le code 2000 (« You are using an outdated version of the app ») sur `POST /drive/blocks`. Réponse : « The appversion is not the problem. The problem is missing verifier. […] Proton will not provide support for 3p without the SDK. » https://github.com/ProtonDriveApps/sdk/issues/74
  - [F] « Internally, we've seen a lot of new clients starting to call Drive » (u/Proton_Andrew, 2026-06-26, https://www.reddit.com/r/ProtonDrive/comments/1ug72v4/) : Proton observe les clients tiers et ne les bloque pas par principe.

### 2.1 Le « nouveau modèle cryptographique »

- **Crypto 1.5, déjà en production** [F] (blog du 2026-06-04, https://proton.me/blog/drive-cryptography-update) : avant, « uploaded files used a v3 PKESK and a v1 SEIPD » ; désormais « a v6 PKESK and a v2 SEIPD » avec AES-GCM. « all revisions on a file must match the encryption scheme used by the first one » ; les révisions au mauvais format « will be rejected ». Un client écrit pour l'ancien format ne peut plus mettre à jour les fichiers créés après le changement.
- **Crypto v2, à venir** [F] :
  - README du SDK : visé « end of 2026/early 2027 », estimation ; ensuite tout client limité à l'ancienne cryptographie « will **not** interoperate until upgraded ».
  - u/horejsek1 (« Proton SDK Lead »), 2026-06-09 : crypto v2 « will change drastically how especially node metadata are encrypted » (https://www.reddit.com/r/ProtonDrive/comments/1u04ftl/comment/oqmnofr/).
  - u/Proton_Andrew, 2026-08-26 : « **Crypto v2 (transparency: will slip to 2027)** » ; simplification du modèle ; des morceaux arriveront avant dans le SDK ; « 3p devs be advised, we do expect to break your API a little bit more ».
- [S] Aucune spécification publique de Crypto v2 n'existe à ce jour (rien dans le dépôt ni sur le blog) : un client natif devra suivre le code du SDK au fil de l'eau et prévoir une migration en 2027.

### 2.2 Briques Rust officielles (hors SDK Drive)

- [F] `ProtonMail/proton-crypto-rs` (MIT, 39 étoiles, 385 commits, 2026-11-27) : `proton-crypto` (OpenPGP et SRP, moteur GopenPGP par défaut ou pur Rust `proton-rpgp`), `proton-crypto-account`, `proton-srp`, `proton-device-verification`. Mises en garde du README : « Not intended or vetted for general usage outside Proton » ; pas de contributions externes ; pas de lien crates.io visible. https://github.com/ProtonMail/proton-crypto-rs
- [F] `ProtonMail/clients` : monorepo (Mail, Contact, cœur Rust `core-key`, `lattice-muon*`…), miroir « sanitized », **aucun projet Drive**. https://github.com/ProtonMail/clients (clone local du 2026-11-27).
- [F] Le module de recherche du SDK est annoncé en Rust (`proton-drive-sdk-search`, `incubating/README.md`), mais son dossier n'est pas dans l'arbre public cloné le 2026-11-27.

## 3. CLI officielle `proton-drive`

- **Nature** [F] : TypeScript + Bun, binaire unique, code dans `sdk/cli` (MIT). Identifiant `cli-drive` pour les binaires officiels, `cli-drive-<distro>` pour un repaquetage non modifié, `external-drive-sdkclijs` par défaut pour un fork (`cli/README.md`, clone du 2026-11-27).
- **Versions** [F] (`cli/CHANGELOG.md` et https://proton.me/download/drive/cli/index.html) : 0.4.2 (2026-06-09, première), 0.4.6 (06-17), 0.5.0 (07-13), 0.6.0 (07-17, stockage `pass`), 0.7.0 (07-30, photos, albums, saut des contenus identiques), 0.8.0 (08-12, stratégies de conflit clarifiées), **0.9.0 (2026-10-05** : `takeout`, recherche expérimentale, reprise après Ctrl-Z). Binaires Linux x64 et arm64, glibc et musl, plus FreeBSD. AUR : `proton-drive-cli-bin` 0.9.0-2 (2026-10-12, 14 votes).
- **Capacités** [F] : lister, envoyer, télécharger, corbeille, partage et invitations, photos et albums, export complet ; `--json` ; shell interactif ; `--folder-conflict-strategy merge --file-conflict-strategy skip` pour ne pas renvoyer l'existant (u/horejsek1, 2026-06-29).
- **Connexion** [F] : `proton-drive auth login` par navigateur, URL ouvrable sur un autre appareil ; session dans le trousseau (libsecret, service `ch.proton.drive/drive-sdk-cli`), ou `pass` (`PROTON_DRIVE_CREDENTIALS_STORE=pass`), ou fichier en clair `unsafe_file` (« do not use, for testing only »).
- **Limites** [F] : pas de moteur de synchronisation (« it will skip changed files, as CLI doesn't include sync engine ») ; pas de montage ; Proton Docs et Sheets ignorés ; il faut un Secret Service déverrouillé, d'où les échecs sur serveur sans session graphique (issue #39, close le 2026-06-26).
- **Défauts signalés** :
  - [F] issues closes : #43 « A single failed token refresh permanently signs out the CLI » (2026-07-14), #55 « upload reports success […] while some files are silently missing on the remote » (2026-08-13), #61 « filesystem list silently omits nodes after a cached node is removed » (2026-08-13) ; ouvertes : #75 liens symboliques (2026-10-10), #76 homonymes à la casse près (2026-10-11), #86 noms avec `[ ]` (2026-11-18). https://github.com/ProtonDriveApps/sdk/issues
  - [R] 2026-11-20 : une tâche nocturne avec la CLI 0.8.0 est déconnectée après « Failed to refresh session ». https://www.reddit.com/r/ProtonDrive/comments/1y1h1rd/
  - [R] `cron` échoue faute de trousseau ; un minuteur `systemd --user` fonctionne. Comparer `claimedSize`, pas `totalStorageSize`. Environ 8,8 s pour un fichier de 24 Ko inchangé avec `replace`. Fil 1ug72v4, 2026-06-27.
  - [R] Selon `osirison/proton-drive-sync-engine` (`CLAUDE.md`, clone du 2026-11-27) : la CLI n'est pas sûre en concurrence (magasin SQLite partagé) ; ses listages viennent d'un cache que sa boucle d'événements ne rafraîchit pas dans un processus court ; un parcours complet à froid d'environ 1 000 dossiers prend 80 minutes (mesure du 2026-11-03).

## 4. Inventaire des clients et outils communautaires

Contexte [F] : 76 dépôts sous `proton-drive` et 37 sous `protondrive` le 2026-11-27 (https://github.com/topics/proton-drive). Le 2026-11-05, un fil demande une règle contre les annonces en série d'outils générés par IA (https://www.reddit.com/r/ProtonDrive/comments/1xourlu/). Beaucoup de projets ont quelques semaines, zéro à dix étoiles et un seul auteur.

### 4.1 Tableau comparatif

| Projet | Langage, licence | Approche | Maturité (au 2026-11-27) | Fonctions | Problèmes connus |
|---|---|---|---|---|---|
| [narrrl/proton-drive-linux](https://github.com/narrrl/proton-drive-linux) | Rust, GTK4 ; MIT | Protocole réimplémenté en Rust (ses crates ci-dessous) | v3.10.0 (2026-11-22) ; 1.0.0 le 2026-07-22 ; 941 commits ; 91 étoiles ; AUR `proton-drive-for-linux` | Démon `systemd --user`, montage FUSE à la demande de « My files », dossiers synchronisés dans les deux sens (rangés sous « Computers »), copies de conflit, `.pdfsignore`, CLI `pdfs` (~55 commandes, `--json`), icône de zone de notification, 2FA et CAPTCHA, trousseau | Registre d'environ 300 bogues (`docs/BUGS.md`) ; issues #53 et #40 ouvertes (synchro qui ne démarre pas) ; #28 blocage 2028 ; mainteneur unique, une version tous les 2-3 jours |
| [narrrl/proton-sdk-rs](https://github.com/narrrl/proton-sdk-rs) — crates `proton-sdk`, `proton-drive-rs` | Rust (`unsafe` interdit) ; MIT | Réimplémentation pure Rust du SDK C# : rPGP 0.20, reqwest, SRP, TOTP, événements, envoi et téléchargement par blocs, SEIPDv2 | 0.12.6 (2026-11-22) ; créés le 2026-06-28 ; ~4 000 téléchargements ; 6 étoiles | Bibliothèque : session, clés, nœuds, corbeille, déplacements, révisions, partage, photos, lecture par plages | Suivi de l'amont documenté (`UPSTREAM_SYNC.md`, épinglé au commit du 2026-11-05) ; API instable (0.10 à 0.12 en un mois) ; non audité ; Crypto v2 à porter |
| [tirbofish/proton-sdk-rs2](https://github.com/tirbofish/proton-sdk-rs2) — crates `proton-sdk-rs2`, `proton-drive-sdk`, `pdcli` | Rust, GTK4 ; MIT | Portage Rust du SDK C# | 0.5.1 (2026-11-02) ; créé le 2026-04-12 ; 90 à 300 téléchargements | Montage FUSE, synchro en arrière-plan, zone de notification, photos, partage | Portage piloté par agent (`SYNC.md`) ; très peu d'utilisateurs |
| [osirison/proton-drive-sync-engine](https://github.com/osirison/proton-drive-sync-engine) | Rust, Tauri ; Apache-2.0 | Pilote la CLI officielle ; lit le flux d'événements en réutilisant la session de la CLI (`secret-tool`, `curl`) | « early prototype » ; 539 commits ; 4 étoiles ; 33 issues ouvertes | Bidirectionnel, trois sources de vérité + SQLite, planificateur pur, approbation des suppressions, corbeilles des deux côtés, conflit en fichier `.proton-cloud`, sélectif, emblèmes Nautilus et Nemo | Hérite des défauts de la CLI (§3) ; un dossier créé depuis un iPhone resté invisible onze jours (son `CLAUDE.md`) |
| [steph-ben/nucleon-sync](https://github.com/steph-ben/nucleon-sync) | TypeScript, Bun ; MIT | SDK JS officiel ; identifiant `external-drive-nucleon_sync` | Bêta ; 114 commits ; 4 étoiles ; annoncé le 2026-11-09 | Bidirectionnel, service systemd, corbeille Proton, quarantaine locale, deux versions gardées en conflit, `exclude add`, approbation au-delà de 20 suppressions, icône AppIndicator | Runtime Bun embarqué (~80 Mo) ; Linux x64 seulement |
| [flofischerpfuhl-stack/nucleon-sync](https://github.com/flofischerpfuhl-stack/nucleon-sync) | Tableau de bord Electron ; GPL-3.0 | Enveloppe la CLI officielle | 14 commits ; 1 étoile | Bidirectionnel, `systemd --user`, **module waybar et intégration Omarchy** | Ne voit pas les changements distants : sondage toutes les 6 heures ; Electron |
| [kosidhar/proton-drive](https://github.com/kosidhar/proton-drive) | TypeScript/Bun (démon), Rust (egui, FUSE) ; MIT | SDK JS officiel embarqué | v0.1.0 le 2026-11-26, 0.1.3 le 2026-11-27 ; 883 commits ; 92 issues ouvertes | Bidirectionnel, fichiers à la demande, extension Nautilus, zone de notification, partage | Pré-version ; « built with a lot of help from AI coding tools » |
| [NSky/protondrive-client](https://github.com/NSky/protondrive-client) | C#, .NET 10 ; MIT | SDK C# officiel, compilé depuis des forks | 0.2.8 (AUR, 2026-11-27) ; 41 commits ; 1 étoile | CLI, synchro bidirectionnelle par flux d'événements, comparaison à trois voies + SQLite, service `systemd --user`, corbeilles, garde-fous de suppression massive | Pas de CAPTCHA ; très récent (annonce du 2026-11-25) |
| [DamianB-BitFlipper/proton-drive-sync](https://github.com/DamianB-BitFlipper/proton-drive-sync) | TypeScript ; GPL-3.0 | Non précisé dans le README [S : SDK JS] | 690 étoiles ; 477 commits ; AUR 0.2.4 du 2026-03-02 | Démon, tableau de bord web local | Sens de synchro non documenté [S : local vers cloud] ; 54 issues ouvertes |
| [ColinMario/Protondrive-for-Linux](https://github.com/ColinMario/Protondrive-for-Linux) | Go ; GPL-3.0 | CLI officielle + rclone pour le montage | 76 étoiles ; 14 commits ; 2026-10-01 | Transferts, miroir gardé, montage | Pas de synchro bidirectionnelle |
| [khaosdoctor/proton-drive-linux-fs](https://github.com/khaosdoctor/proton-drive-linux-fs) | Go ; MIT | Système de fichiers FUSE, flux d'événements | AUR `proton-drive-fs` 0.30.1 (2026-10-26) ; 18 étoiles | Montage à la demande avec écriture | Bêta ouverte ; l'auteur dit s'être beaucoup appuyé sur l'IA |
| [Santuzius/syncative](https://github.com/Santuzius/syncative) | Rust, iced ; GPL-3.0 | Proton via `go-proton-api` (Go) | 743 commits ; 11 étoiles | Bidirectionnel multi-dossiers, sauvegardes, filtres, Android | Dépend de la pile Go de rclone |
| [SigmaCodez/NeutronDrive](https://github.com/SigmaCodez/NeutronDrive) | Rust, Qt Quick, pont TypeScript ; MIT | SDK JS officiel via un pont | v1.1.2 ; 194 commits ; 6 étoiles | FUSE, synchro de dossiers, corbeille, exclusions | Renommages non suivis comme déplacements |
| [CheckForUpdates/neutron-drive](https://github.com/CheckForUpdates/neutron-drive) | Rust, Qt6 ; GPL-3.0 | Réimplémentation native | 3.0.3-alpha ; 4 commits | FUSE, démon | Tests sur simulacres uniquement |
| [agusti-grau/atre-unofficial-proton-drive-client](https://github.com/agusti-grau/atre-unofficial-proton-drive-client) (« Atra ») | Rust, iced ; MIT | Réimplémentation native (SRP, rPGP) | 23 commits ; 0 étoile ; aucune version | CLI, GUI, démon `protond`, inotify, conflits | Se dit « feature-complete » ; le README parle de « AES-256-CBC block encryption », ce qui ne correspond pas au format décrit par Proton (§2.1) : à ne pas croire sans relecture du code |
| [PHNX-Studios/phnx-drive-sync](https://github.com/PHNX-Studios/phnx-drive-sync) | TypeScript, Rust, Python ; MIT | SDK officiel embarqué, connexion par la CLI | 66 commits ; 0 étoile | Bidirectionnel, FUSE, GTK4, Nautilus | Non éprouvé |
| rclone `protondrive` | Go ; MIT | `Proton-API-Bridge` + `go-proton-api` | Voir §5 | Copie, `bisync`, montage | Voir §5 |

Autres projets vus, non étudiés : `m411s/nucleodrive` (.NET et Avalonia sur la CLI), `hleroy/kation` (KDE, AUR 0.5.1 du 2026-11-18), `al3xg0r/protondrive-gui` (PySide6 sur la CLI), `traktuner/docker-proton-drive-backup`, `tibo-develop/proton-drive-sync-for-linux` (rclone bisync + systemd), `nearwood/profuse`, `YourDoritos/pDrive`, `broroeror/pdsync`, `screwys/pdrive-sync-rs`, `glibersat/gnome-proton-drive` (GVfs, 2026-05-04), `LLeny/proton-drive-bridge` (FTP, 2025-12-11), `roman-16/proton-cli`, `Christopher2K/proton-drive-sync-linux`, `ondreu/proton-sdk-sync`. Liste AUR obtenue par https://aur.archlinux.org/rpc/v5/search/proton le 2026-11-27.

### 4.2 Lecture du tableau

- **Trois familles** : (a) enveloppes de la CLI officielle, simples mais lentes et aveugles aux changements distants ; (b) applications sur le SDK officiel JS ou C#, conformes aux consignes de Proton mais avec un runtime Bun ou .NET ; (c) réimplémentations natives en Rust ou Go, sans runtime mais à resynchroniser avec l'amont à chaque évolution.
- **Existe-t-il une implémentation Rust native réutilisable comme bibliothèque ? Oui** [F] : `proton-sdk` et `proton-drive-rs` de narrrl (MIT, crates.io, exemple `live_login.rs`, journal de synchronisation avec l'amont). C'est la seule que j'aie vue à la fois publiée, documentée, suivie et éprouvée par un client réel. [S] Elle reste l'œuvre d'une personne, vieille de cinq mois, non auditée, au rythme d'écriture très élevé ; son usage engage la sécurité des clés de Louis.
- **Aucun projet ne colle exactement au besoin** [S] : le plus proche en technologie (narrrl) est centré sur un montage FUSE et range les dossiers synchronisés sous « Computers » ; le plus proche en ergonomie Omarchy et waybar (flofischerpfuhl) repose sur Electron et un sondage de 6 heures.

## 5. rclone `protondrive` en 2026

- [F] Classé « Tier 4 — Experimental: Use with care; expect gaps/changes », mainteneurs « Community », « currently in Beta » ; pas de système d'événements (« yet to be implemented ») ; « There is no official API documentation available from Proton Drive ». https://rclone.org/protondrive/ (source mise à jour le 2026-07-31), https://rclone.org/tiers/
- [F] Plus de mainteneur dédié : « Reluctantly, I'm considering marking the Proton Drive backend as **unsupported** until a new maintainer steps up » (ncw, issue #8873, ouverte le 2025-10-03, close le 2026-01-30). L'issue #9252 « Implement Proton Drive support (find a maintainer) » est ouverte depuis le 2026-03-12, dernier commentaire le 2026-11-26 ; ncw : « We can't accept anything which uses cgo » (2026-06-17), ce qui écarte une liaison directe au SDK C#. https://github.com/rclone/rclone/issues/9252
- [F] Les bibliothèques sont des forks tenus par rclone (`rclone/Proton-API-Bridge`, 9 demandes de fusion ouvertes ; `rclone/go-proton-api`).
- [F] Incidents de 2026 :
  - rclone 1.75.0 et les bêtas postérieures au 2026-07-13 ont écrit des fichiers dans le nouveau format OpenPGP que l'application web ne savait pas lire (« the Proton web app cannot yet decrypt one part of that format », ncw, 2026-08-01) ; données intactes mais à supprimer et recopier ; correctif fusionné le 2026-08-24. https://forum.rclone.org/t/proton-drive-unable-to-decrypt/54087
  - corruption d'envois après une erreur réessayée dans 1.75.0 (« we are retrying the upload after we've partially consumed the input »), corrigée le 2026-08-04. https://github.com/rclone/rclone/issues/9722
  - blocage définitif des envois après une erreur de bloc (1.75.2 et 1.76.0), issue ouverte le 2026-10-31, correctif non fusionné au 2026-11-23. https://github.com/rclone/rclone/issues/10224
  - « Signature Verification Error » / « no keyring is generated », issue #8003 ouverte depuis le 2024-08-12 (dernière activité 2026-07-29) ; [R] un utilisateur ne peut rien lister avec la 1.76.0 le 2026-11-25. https://www.reddit.com/r/ProtonDrive/comments/1y594yu/
- Conclusion [S] : utilisable pour une copie ponctuelle, pas comme fondation d'un démon de synchronisation fiable.

## 6. Risques pour l'utilisateur d'un client tiers

### 6.1 Conditions d'utilisation

Source : https://proton.me/legal/terms , « Last modified: November 05, 2026 », section 2 « Authorized use of the Services » (texte relu dans le HTML brut le 2026-11-27).

- Activité non autorisée, clause 2.10 [F] : « Accessing the Services through automated means (including but not limited to bots, scripts, or similar technologies) in a manner that is distinguishable from the standard client behavior of human users, that deviates significantly from normal usage patterns, that exhibits characteristics of abuse, or that attempts to circumvent the Company's security controls; »
- Paragraphe qui suit [F] : « Notwithstanding clause 2.10 above, automated access to the Services is permitted provided that the resulting traffic remains indistinguishable from the standard client behavior of human users. The Company reserves the right, in its sole discretion, to block or restrict access in response to any activity that deviates significantly from normal usage patterns, exhibits characteristics of abuse, or attempts to bypass its security controls. Users engaging in such activity shall not be eligible for support or any recourse in relation to such access restrictions. »
- [F] « Any Account found to be committing any of the listed unauthorized activities will be immediately suspended or restricted accordingly (which can include features and capabilities restrictions). »
- [F] Les CGU ne parlent ni de clients tiers, ni d'API, ni de rétro-ingénierie.
- [S] Il y a une tension apparente entre « indistinguishable from the standard client behavior » (CGU) et l'obligation de s'identifier honnêtement comme `external-drive-…` (README du SDK). Ma lecture : les CGU visent le volume et la forme du trafic, le README l'identité déclarée. Cette lecture n'est confirmée par aucune source ; un client sobre, piloté par événements, avec backoff et sans contournement de CAPTCHA, satisfait les deux textes.

### 6.2 Incidents documentés

- **Blocage temporaire de connexion, code 2028** : [F] issue SDK #11 (2026-02) ; [R] `narrrl/proton-drive-linux` #28 (2026-10-07 au 2026-10-11) : `/auth/v4` répond 422 code 2028 avec le message « This version of the app is no longer supported, please update », levé de lui-même après plus de 24 heures sans tentative, https://github.com/narrrl/proton-drive-linux/issues/28 ; [R] rclone, 2025-10-28, même code, https://forum.rclone.org/t/proton-drive-rejecting-rclone/52914 . Le même code porte donc deux messages différents : ne pas se fier au texte.
- **CAPTCHA à la connexion** : [R] `narrrl/proton-drive-linux` #3 (HTTP 422, close le 2026-08-20, depuis géré) ; `NSky/protondrive-client` ne le gère pas.
- **Rejet d'envoi sans « verifier »** : [F] issue SDK #74 (§2).
- **Limites de débit (429)** : [F] sur les clés publiques sans cache (issue #22) ; [R] erreurs 500 transitoires pendant de gros envois (fil 1ug72v4).
- **Compte suspendu ou fermé pour usage d'un client tiers** : **aucun témoignage trouvé** en 2026 (Reddit, forum rclone, GitHub). Absence de preuve, pas preuve d'absence.
- **Risque de données** [F] : le danger le mieux documenté n'est pas le blocage mais l'incompatibilité de format ou le bogue de transfert (rclone, §5 ; CLI #55). Proton écrit que le SDK protège « uploaded data from corruption due to incorrect encryption or invalid metadata ».

### 6.3 Conséquences pratiques [S]

Identifiant `x-pm-appversion` valide dès la première requête (pas de tiret dans le nom) ; aucune boucle de reconnexion automatique après un échec d'authentification ; synchronisation par événements avec curseur rafraîchi au moins chaque semaine ; cache des clés d'adresse ; backoff exponentiel respectant `Retry-After` ; avertissement « third-party application » à la connexion ; premiers essais réels dans un dossier de test.

## 7. Comportement de référence : le client Dropbox pour Linux

Source principale [F] : le script `dropbox` officiel (GPL, projet `dropbox/nautilus-dropbox`, 278 étoiles), lu le 2026-11-27 à https://linux.dropbox.com/packages/dropbox.py . Le démon `dropboxd` est propriétaire : ses chaînes d'état ne figurent pas dans le script. Aide officielle : https://help.dropbox.com/installs/linux-commands (« Updated Nov 26, 2025 »).

- **Transport** [F] : socket Unix `~/.dropbox/command_socket` ; requête = nom de commande, lignes `clé\tvaleur…`, puis `done` ; réponse `ok`, lignes, `done`. Fichier PID `~/.dropbox/dropbox.pid`. Démon absent : `Dropbox isn't running!`.
- **`dropbox status`** [F] : imprime telles quelles les lignes renvoyées par le démon (`get_dropbox_status`) ; liste vide : `Idle`. [R] Lignes observées par des utilisateurs : `Up to date` ; pendant une synchro `Syncing 45,868 files • 2 hrs`, `Indexing 273 files...`, `Uploading 3 files...`, `Downloading 45,592 files` (https://www.dropboxforum.com/discussions/101001016/syncing-in-linux/704277). Je n'ai pas trouvé de source pour `Starting...` ou `Connecting...`. Louis a le client : la sortie réelle est à relever sur sa machine.
- **`dropbox filestatus [-l] [-a] [FILE]...`** (alias `stat`) [F] : une ligne par fichier, `"%-*s %s" % (indent, file+':', status)`, donc nom suivi de `:`, alignement, état. États traités par le script : `up to date`, `syncing`, `unsyncable`, `selective sync` ou `ignored` ; fichier absent : `File doesn't exist`. Sans argument : le dossier courant. `-l` : colonnes colorées (vert, cyan, fond rouge, gris). [S] Hors du dossier Dropbox le démon répond `unwatched` (souvenir, non re-sourcé).
- **`dropbox exclude`** [F] (texte du script) : « "list" prints a list of directories currently excluded from syncing. "add" adds one or more directories to the exclusion list, then resynchronizes Dropbox. "remove" removes one or more directories from the exclusion list, then resynchronizes Dropbox. With no arguments, executes "list". Any specified path must be within Dropbox. » Sorties : `Excluded: ` puis chemins relatifs triés ; `No directories are being ignored.` ; `No longer excluded: `. Seuls des **dossiers** sont concernés. [S] Un dossier exclu est retiré du disque et reste dans le nuage.
- **`dropbox start [-i]`** [F] : « If dropboxd is already running, this will do nothing. » ; affiche `Starting Dropbox...` puis `Done!`, ou `Dropbox is already running!`. **`dropbox stop`** : `Dropbox daemon stopped.` quand le démon ferme le socket. **`dropbox running`** : code de retour 1 si le démon tourne, 0 sinon (inverse de la convention shell). Autres commandes : `ls`, `autostart`, `lansync`, `throttle`, `proxy`, `sharelink`, `version`, `update`.
- **Copies en conflit** [F] : « The editor's username, "conflicted copy", and the save date will be added to the filename. » et « The last version saved will always appear as the conflicted copy. » (https://help.dropbox.com/organize/conflicted-copy , mise à jour du 2025-05-15). [R] Exemple réel : `demo-current (Thor's conflicted copy 2014-09-14).png` (https://gist.github.com/jduprey/232ba910265d4cbbd495) ; un employé du forum indique que l'application de bureau met le nom de l'ordinateur. Forme : `<base> (<nom>'s conflicted copy AAAA-MM-JJ)<.ext>`, suffixe placé avant l'extension. Le cas de deux conflits le même jour n'est pas documenté. Le client libre Maestral ajoute `(case conflict)` et `(selective sync conflict)` (https://maestral.readthedocs.io/en/stable/background/sync_logic.html).
- **Suppressions** [F] : un fichier supprimé va dans « Deleted files », récupérable 30 jours (Basic, Plus, Family), 180 jours (Professional, Essentials, Standard, Business) ou 365 jours (https://help.dropbox.com/delete-restore/recover-deleted-files-folders). [S] La suppression locale se propage à tous les appareils.

### 7.1 Articles d'ingénierie de Dropbox

- **« Rewriting the heart of our sync engine »**, Sujay Jayakar, 2020-03-09 — https://dropbox.tech/infrastructure/rewriting-the-heart-of-our-sync-engine [F]
  - L'ancien moteur souffrait de son modèle de données : « files lacked a stable identifier that would be preserved across moves » ; un déplacement était une suppression plus un ajout.
  - Nucleus : identifiants uniques, déplacements atomiques, protocole où client et serveur partagent la même vue avant toute mutation (« any discrepancy is a bug »).
  - « Almost all of our code runs on a single thread » ; le reste (réseau, hachage, disque) est délégué.
  - « The Control thread is designed to be entirely deterministic when its inputs and scheduling decisions are fixed. »
  - « betting on Rust was one of the best decisions we made ».
- **« Testing sync at Dropbox »**, Isaac Goldberg, 2020-04-20 — https://dropbox.tech/infrastructure/-testing-our-new-sync-engine [F]
  - **Trois arbres** : Remote Tree (« the latest state of the user's Dropbox in the cloud »), Local Tree (« the last observed state of the user's Dropbox on disk »), Synced Tree (« the last known "fully synced" state ») ; but : « converge all three trees to the same state ».
  - **Aléatoire déterministe** : une graine, un générateur pseudo-aléatoire pour toutes les décisions, « If the test fails, output the seed ».
  - **CanopyCheck** : on engendre un arbre puis on le perturbe pour obtenir les deux autres ; on mélange les opérations du planificateur et on les suppose réussies jusqu'à épuisement ; on vérifie la termination (200 itérations), l'absence de panique, la convergence ; l'entrée fautive est réduite nœud par nœud.
  - **Trinity** : système de fichiers en mémoire, serveur simulé, horloge avançable, exécuteur de futures maison ; injection d'erreurs disque et réseau, de plantages, de réordonnancements. Limites : pas de vrai redémarrage, donc `fsync` non validé ; le simulacre de serveur peut dériver.
  - Volume : « Every night we run tens of millions of randomized test runs. »
- **À retenir pour ce projet** [S] : identifier les nœuds par l'identifiant Proton et l'inode, jamais par le chemin ; garder un arbre « synchronisé » persistant et un planificateur pur ; un seul fil de contrôle ; tests de propriété à graine sur le planificateur dès la première version, puis simulation du disque et du serveur.

## 8. Intégrations de bureau

### 8.1 Module personnalisé waybar

Source [F] : page de manuel `waybar-custom(5)`, https://raw.githubusercontent.com/Alexays/Waybar/master/man/waybar-custom.5.scd (lue le 2026-11-27).

- Module `custom/<name>`. Avec `"return-type": "json"`, une ligne par mise à jour : `{"text": "$text", "alt": "$alt", "tooltip": "$tooltip", "class": "$class", "percentage": $percentage }` ; « The whole JSON object must be printed on a single line. » ; `class` accepte un tableau ; `\r` pour une infobulle multiligne.
- `exec` : au plus 256 Kio de sortie (par ligne si le script tourne en continu). `exec-if` : `exec` ne tourne que si ce script sort avec 0.
- `interval` : secondes, ou `once` ; « If no *interval* or *signal* is defined, it is assumed that the out script loops itself. » ; avec les deux, le signal déclenche une mise à jour supplémentaire.
- `signal` : entier N, signal `SIGRTMIN+N` (en pratique `pkill -RTMIN+N waybar`).
- `restart-interval` : relance d'un script continu qui s'est arrêté ; incompatible avec `interval`.
- `format-icons` en objet : icône choisie d'après `alt` ; `on-click`, `on-click-right`, `tooltip-format`, `hide-empty-text`.
- [S] Deux montages possibles : un sous-programme `waybar` qui reste connecté au démon et imprime une ligne JSON à chaque changement d'état (sans `interval`, avec `restart-interval`), ou `interval` long plus signal envoyé par le démon. Le premier évite le sondage.

### 8.2 StatusNotifierItem sous Wayland et Hyprland

- [F] Spécification : https://wiki.freedesktop.org/Specifications/StatusNotifierItem/StatusNotifierItem/ — service D-Bus `org.freedesktop.StatusNotifierItem-PID-ID`, objet `StatusNotifierItem` ; propriétés `Category`, `Id`, `Title`, `Status` (`Passive`, `Active`, `NeedsAttention`), `IconName`, `OverlayIconName`, `AttentionIconName`, `ToolTip`, `Menu` (`com.canonical.dbusmenu`) ; signaux `NewIcon`, `NewStatus`, `NewToolTip`.
- [F] Hyprland n'a pas de zone de notification propre ; le module `tray` de waybar sert d'hôte : « tray is still in beta », éléments `Passive` masqués par défaut (https://raw.githubusercontent.com/Alexays/Waybar/master/man/waybar-tray.5.scd).
- [F] En Rust : crate `ksni` 0.3.8, mise à jour le 2026-11-26, 2,7 millions de téléchargements (https://crates.io/crates/ksni).

### 8.3 Emblèmes Nautilus

- [F] `nautilus-python` : `Nautilus.InfoProvider` avec `update_file_info(file)`, `update_file_info_full(provider, handle, closure, file)` (peut rendre `Nautilus.OperationResult.IN_PROGRESS`) et `cancel_update(provider, handle)` ; `Nautilus.FileInfo.add_emblem(emblem_name)` ; `invalidate_extension_info()` pour forcer une nouvelle demande. https://gnome.pages.gitlab.gnome.org/nautilus-python/
- [F] Modèle en C : l'extension de Dropbox interroge le démon avec `icon_overlay_file_status`, la même requête que `dropbox filestatus`, pose les emblèmes `dropbox-uptodate`, `dropbox-syncing`, `dropbox-unsyncable` (`nautilus_file_info_add_emblem`), et le démon la prévient par `shell_touch`, qui appelle `nautilus_file_info_invalidate_extension_info`. https://github.com/dropbox/nautilus-dropbox/blob/master/src/nautilus-dropbox.c
- [S] Leçon de conception : une seule requête « état d'un chemin » sur le socket du démon sert à la fois `filestatus`, le module waybar et les emblèmes.

## 9. Ce qui change (ou non) le plan

### 9.1 Faits qui plaident pour attendre l'officiel

- Proton vise une bêta d'un démon de synchronisation : exactement le cœur du besoin, avec le moteur éprouvé sur Windows, open source, sans risque de blocage ni charge de suivi du protocole (§1).
- Crypto v2 arrive en 2027 et cassera les clients qui n'auront pas suivi (§2.1) : tout client maison devra être retravaillé.
- Le SDK impose déjà des contraintes fines (« verifier », cache de clés, format d'identifiant) qu'un client tiers découvre par l'échec (§2, §6).
- En sens inverse : aucune date ; une attente de plusieurs années et des glissements répétés ; lancement « likely » limité au démon ; rien n'est dit d'une CLI d'état, d'un module de barre, des emblèmes ni de la forme des dossiers synchronisés ; paquets renvoyés à 2027 ; très probablement un runtime .NET [S].

### 9.2 Faits qui plaident pour réutiliser un projet existant

- Les crates `proton-sdk` et `proton-drive-rs` (MIT) couvrent déjà SRP, 2FA, comptes à deux mots de passe, CAPTCHA côté client, événements, blocs, SEIPDv2, corbeille, et suivent l'amont semaine après semaine (§4). Les réutiliser comme couche protocole épargnerait la partie la plus risquée du brief.
- `narrrl/proton-drive-linux` est installable depuis l'AUR aujourd'hui : il peut servir de solution d'attente ou de référence de comportement, sans engagement.
- Les briques officielles `proton-srp` et `proton-rpgp` (MIT) existent pour la cryptographie de compte (§2.2).
- Le moteur officiel C# est lisible (GPLv3) : source d'idées pour la réconciliation et les conflits, pas de code à copier dans un projet d'une autre licence.
- En sens inverse : mainteneur unique, code jeune écrit très vite, non audité ; dépendre de lui, c'est lui confier les clés et les fichiers ; la mise à niveau Crypto v2 dépendra de sa disponibilité ; Proton ne soutient aucun tiers hors SDK.
- Piloter la CLI officielle est à écarter pour un démon de type Dropbox : cache périmé, pas de concurrence, lenteur, déconnexions (§3).

### 9.3 Faits qui plaident pour construire

- Aucun projet ne réunit les exigences du brief : dossier ordinaire `~/ProtonDrive` synchronisé avec « My files », CLI calquée sur `dropbox`, module waybar sans sondage, Rust sans Electron ni runtime embarqué (§4.2).
- Proton autorise les projets personnels non commerciaux et applique aux tiers les mêmes limites de débit qu'à ses clients (§2).
- La valeur propre du projet est le **moteur de synchronisation et ses tests** (trois arbres, planificateur pur, simulation à graine), indépendant de la couche protocole (§7.1).

### 9.4 Ce que j'en déduis [S]

1. **Le plan n'est pas invalidé** : il n'existe ni client officiel ni bibliothèque officielle Rust. Ce qui change est le périmètre à écrire soi-même.
2. **Isoler la couche protocole derrière une interface étroite** (session, liste, événements, envoi, téléchargement, déplacement, corbeille) : elle pourra être servie par une implémentation maison, par les crates de narrrl ou, demain, par un composant officiel, et Crypto v2 n'atteindra que cette couche.
3. **Décider tôt, sur lecture du code, si l'on adopte `proton-sdk` et `proton-drive-rs`** ou si l'on s'en sert comme référence et source de vecteurs de test. Critères : qualité de la cryptographie (signatures, vérification, « verifier »), tests, nombre de dépendances, stabilité de l'API.
4. **Borner l'ambition de la première version** à ce que le démon officiel ne donnera pas tout de suite (CLI d'état, waybar, dossier unique) et garder en tête qu'il pourra remplacer le cœur.
5. **Surveiller trois signaux** : une annonce de bêta Linux (r/ProtonDrive, https://proton.me/drive/download), les notes de migration Crypto v2 dans le README du SDK, l'apparition d'un projet `Proton.Drive.Sdk.Sync.Linux` ou d'un dépôt `linux-drive`.

## 10. Incertitudes

- **Date de la bêta officielle** : inconnue ; l'intention « this year » date du 2026-08-26, le billet du 2026-10-15 ne donne plus d'échéance. Une bêta fermée non annoncée ne peut pas être exclue.
- **Technologie du client officiel** : C# et .NET sont une inférence (§1.4) ; forme des paquets, dépendances, existence d'une CLI d'état : inconnues.
- **Crypto v2** : ni spécification ni date ferme ; le README dit « end of 2026/early 2027 », le directeur de l'ingénierie dit 2027.
- **Blocages** : je n'ai trouvé que des blocages temporaires ; les seuils ne sont pas publics ; je n'ai pas pu lire les réponses officielles de la demande UserVoice « Rclone support ».
- **Qualité réelle des crates Rust tierces** : jugée ici sur README, journaux et métadonnées, pas sur une relecture du code ni sur un essai.
- **Dates de dernier commit** : `git log` sur les clones m'était refusé ; elles viennent des journaux de modifications, de l'AUR, de crates.io et des listes GitHub.
- **Chaînes exactes de `dropbox status`** et état `unwatched` : non documentés officiellement ; à relever sur la machine de Louis. Format des copies en conflit en cas de collision le même jour : non documenté.
- **`DamianB-BitFlipper/proton-drive-sync`** : approche et sens de synchronisation non confirmés par le README lu cette nuit.
- **CGU** : mon interprétation de la clause 2.10 n'engage que moi (§6.1).
- **Archive Reddit** : Arctic Shift peut être incomplète (commentaires supprimés ou tardifs) ; je n'y ai trouvé qu'un commentaire de u/Proton_Andrew postérieur au 2026-08-28.
