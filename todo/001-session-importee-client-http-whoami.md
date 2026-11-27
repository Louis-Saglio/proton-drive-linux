# 001 — Session importée, client HTTP et `pdrive whoami`

Depends on: —

## Objectif

La plus petite chose qui marche de bout en bout : `pdrive whoami --session-file <fichier>` charge
une session existante, parle à l'API Proton avec les bons en-têtes, rafraîchit la session si le
jeton d'accès a expiré **en réécrivant immédiatement le fichier**, et affiche le nom du compte et
l'espace utilisé. Cela pose le client HTTP, l'enveloppe d'erreurs, la liste blanche des routes, le
port `SessionStore`, le squelette du faux serveur et le premier essai réel (lecture seule).

## Contexte

- `ARCHITECTURE.md` § 4.1, 4.2, 14 ; `BRIEF.md` section « Essais sur le vrai compte de Louis ».
- Note 04 : § 1 (URL, enveloppe), § 2 (en-têtes), § 7 (session, refresh, rotation), § 13 (format
  de session rclone/go-proton-api).
- Note 08 § 5.1 (règles du vrai serveur à reproduire : lignes 1, 7, 8, 29).
- Format du fichier de session : JSON avec `client_uid`, `client_access_token`,
  `client_refresh_token`, `client_salted_key_pass` (base64), `username`. Conserver tels quels les
  champs inconnus à la réécriture.

## Travail

1. `pdrive-proton`, module `api` :
   - client HTTP bloquant (`ureq`, rustls), base `https://drive-api.proton.me/` en dur, autre base
     seulement par un constructeur explicite (tests) ;
   - en-têtes `x-pm-appversion: external-drive-pdrive@<CARGO_PKG_VERSION>-alpha`,
     `User-Agent: pdrive/<version> (Linux)`, `Accept: application/vnd.protonmail.v1+json`,
     `x-pm-uid` + `Authorization: Bearer` si authentifié ;
   - décodage de l'enveloppe (`Code` 1000/1001/1002 ; erreur `{Code, Error, Details}` → enum de
     codes connus, `Unknown(code)` sinon) ;
   - **liste blanche des routes** (ARCHITECTURE § 4.1) : toute autre route est refusée localement,
     avant tout envoi ;
   - politique de réessai pour les lectures seulement : 429/503 avec `Retry-After` (plafond 5 min,
     10 s si absent), 5xx et erreurs de transport en backoff exponentiel avec gigue, nombre de
     tentatives borné ; une écriture n'est jamais rejouée ;
   - mémorisation de l'heure serveur (en-tête `Date`, maximum observé).
2. Module `session` : types `Session`, `AccessToken`, `RefreshToken`, `KeyPassphrase` **sans**
   `Debug`/`Display` révélateurs ; port `SessionStore { load, save }` ; adaptateurs
   `FileSessionStore` (format rclone ; écriture atomique : temporaire dans le même dossier, mode
   0600, `fsync`, `rename`, `fsync` du dossier ; verrou `flock` exclusif sur le **dossier parent**
   tenu pendant la vie de l'objet, refus clair si déjà pris) et `MemorySessionStore`.
   Sur 401 : un seul rafraîchissement (`POST auth/v4/refresh`), **sauvegarde de la nouvelle paire
   avant toute autre requête**, rejeu unique ; échec → erreur « session expirée », plus aucune
   requête.
3. `GET core/v4/users` → `UserInfo { name, used_space, max_space }` (types dédiés).
4. `fake-proton` : serveur `tiny_http` sur `127.0.0.1:0` (port libre), état en mémoire, routes
   `core/v4/users` et `auth/v4/refresh` ; exige `x-pm-appversion` bien formé (5001 sinon) ;
   expiration de jeton d'accès pilotable ; rotation des refresh tokens à usage unique (un refresh
   token rejoué → 400, `Code` 10013) ; injection de 429 avec `Retry-After`, 503, délai.
5. `pdrive whoami [--session-file <chemin>]` (ou `PDRIVE_SESSION_FILE`) : affiche
   `Logged in as <nom>` et `Used <x> of <y>`. Sans session : message clair, code 1. La sortie ne
   contient jamais de jeton. Avertissement « application tierce » dans `--help`.
6. Essai réel `crates/proton/tests/live_whoami.rs`, `#[ignore]`, lit `PDRIVE_LIVE_SESSION` :
   lecture `core/v4/users` avec la session existante ; si 401, rafraîchissement unique et
   réécriture du fichier ; n'imprime que « whoami OK » (ni nom, ni jeton). S'arrête net (échec
   nommé) sur 9001, 401 après rafraîchissement, ou code inattendu.

## Critères d'acceptation

- Tests contre le faux serveur :
  - les en-têtes attendus sont présents sur chaque requête (le faux serveur les vérifie) ;
  - jeton d'accès expiré → un seul refresh, fichier de session réécrit **avant** le rejeu (le faux
    serveur constate que le fichier contient déjà le nouveau jeton quand la requête rejouée arrive),
    champs inconnus conservés, mode 0600 ;
  - refresh refusé → erreur « session expirée », aucune autre requête ;
  - deux `FileSessionStore` sur le même fichier : le second échoue à prendre le verrou ;
  - 429 avec `Retry-After: 1` → une attente puis succès ; 503 répété → abandon après le nombre
    borné de tentatives ;
  - une route hors liste blanche (ex. `mail/v4/messages`) est refusée sans requête réseau ;
  - aucun `Debug` d'une session ne contient la valeur d'un jeton (test sur la sortie formatée).
- Test du binaire (`crates/pdrive/tests/`) : `pdrive whoami --session-file` contre le faux serveur
  (base surchargée par `PDRIVE_API_URL=http://127.0.0.1:…`, refusée si ce n'est pas `127.0.0.1`).
- `./gate.sh` vert. L'essai réel est lancé **une fois** (commande exacte dans `CLAUDE.md`,
  § Essais réels : la variable est passée par `cargo --config env…` pour que la commande commence
  par `cargo`) :
  `cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' test -p pdrive-proton --test live_whoami -- --ignored --test-threads=1`,
  et son résultat (succès, refresh observé ou non, erreur exacte sans secret) est consigné dans les
  notes d'implémentation. En cas d'échec de rafraîchissement : ne pas réessayer, le noter.

## Fichiers concernés

`crates/proton/Cargo.toml`, `crates/proton/src/{lib.rs,api.rs,session.rs,account.rs}`,
`crates/proton/tests/live_whoami.rs`, `crates/fake-proton/{Cargo.toml,src/lib.rs}`,
`crates/pdrive/{Cargo.toml,src/lib.rs,src/main.rs,tests/cli.rs}`.

## Hors périmètre

Clés, Drive, Secret Service, connexion SRP.
