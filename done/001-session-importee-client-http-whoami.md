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

## Notes d'implémentation

### Fait

- `pdrive-proton::api` : `ApiClient` bloquant sur `ureq` 3 (rustls, racines webpki, sans gzip),
  base `https://drive-api.proton.me/` en dur ; `ApiBase::loopback` n'accepte que
  `http://127.0.0.1:<port>/` (tests ; refuse `localhost`, autre hôte, chemin, port 0). En-têtes
  `x-pm-appversion: external-drive-pdrive@0.1.0-alpha`, `User-Agent: pdrive/0.1.0 (Linux)`,
  `Accept: application/vnd.protonmail.v1+json`, `x-pm-uid` + `Authorization: Bearer`. Enveloppe :
  succès = 2xx **et** `Code` 1000/1001/1002 ; sinon `ApiFailure { status, code: Option<ApiCode>,
  message }` (message serveur borné à 300 caractères, jamais interprété) ; `ApiCode` couvre les
  codes de l'ARCHITECTURE (+ 2001, 5002, 8002, 9002, 10002, 10003), `Unknown(n)` sinon.
  Redirections jamais suivies ; proxy de l'environnement en production, aucun vers le faux serveur.
- Liste blanche : `Route::new(method, path)` est le seul moyen de désigner une requête, par
  correspondance exacte ; `mail/v4/messages`, `core/v4/settings`, `drive/photos/…`,
  `DELETE …/trash`, `..`, chaîne de requête : refusés avant tout envoi.
- Réessai (`NetworkPolicy`, `PRODUCTION` = 5 tentatives) : GET seulement ; 429/503 → `Retry-After`
  en secondes (plafond 5 min, 10 s par défaut) ; autres 5xx et erreurs de transport passagères
  (E/S, délai, DNS, connexion) → backoff exponentiel 1 s → 5 min avec gigue dans `[d/2, d]`
  (aléa tiré de `RandomState`, sans dépendance). Tout POST (dont le rafraîchissement) est envoyé
  une seule fois.
- Heure serveur : en-tête `Date` (IMF-fixdate, analyseur maison strict et testé), maximum observé,
  `ApiClient::server_time()`.
- `pdrive-proton::session` : `Uid`, `AccessToken`, `RefreshToken`, `KeyPassphrase` (zeroize,
  `Debug` = `<redacted>`, aucun `Display`) ; port `SessionStore { load, save }` (erreurs dédiées
  enveloppant celles de l'adaptateur) ; `MemorySessionStore` ; `FileSessionStore` (format rclone,
  champs inconnus conservés, base64 canonique exigé pour que la réécriture soit identique,
  écriture atomique `.<nom>.pdrive-tmp` 0600 + `fsync` + `rename` + `fsync` du dossier, verrou
  `flock` exclusif non bloquant sur le dossier parent tenu par l'objet).
  `AuthenticatedClient` : sur 401, un seul rafraîchissement sous verrou, sauvegarde **avant** le
  rejeu, rejeu unique ; refus (400/401/422) ou 401 après rafraîchissement → `SessionExpired`
  définitif sans plus aucune requête ; échec de sauvegarde → aucune requête tant qu'une sauvegarde
  n'a pas réussi ; 9001/429/5xx/réseau sur le rafraîchissement → erreur temporaire, jetons gardés ;
  10002/10003 → pas de rafraîchissement.
- `pdrive-proton::account::fetch_user_info` (`GET core/v4/users`) → `UserInfo { name, used_space,
  max_space }` (nom, ou adresse si le compte n'a pas de nom ; l'erreur d'analyse ne cite jamais le
  corps).
- `fake-proton` : `tiny_http` sur `127.0.0.1:0`, état en mémoire, journal des requêtes, crochet
  `on_request` (appelé avant la réponse : sert à constater le contenu du fichier de session à
  l'arrivée de la requête rejouée), `x-pm-appversion` exigé (absent : 400/5001 ; mal formé :
  400/2064), `Accept` et `User-Agent` exigés (plus strict que le vrai), `core/v4/users`,
  `auth/v4/refresh` avec rotation et jetons consommés (400/10013), expiration pilotable, fautes
  injectables (statut + `Retry-After`, délai traité sur un fil à part). Chaque règle cite sa source
  et sa certitude.
- `pdrive whoami [--session-file <PATH>]` (ou `PDRIVE_SESSION_FILE`) : `Logged in as <nom>` /
  `Used 1.2 GiB of 500 GiB` (unités binaires) ; sans session : message et code 1 ; session expirée :
  « Signed out… Sign in again. » ; `PDRIVE_API_URL` accepté seulement sur `127.0.0.1`. La CLI
  passe à `clap` (prévu par l'ARCHITECTURE) ; l'aide générale et celle de `whoami` portent la
  mention exigée par le SDK, « This is a third-party application not officially supported by
  Proton. » (le test existant vérifie désormais cette phrase exacte).
- Tests : unitaires (base, liste blanche, enveloppe, codes, délais de réessai, backoff, dates,
  format des tailles, règles d'appversion du faux), intégration contre le faux serveur
  (`crates/proton/tests/{api,session}.rs`) couvrant chaque critère d'acceptation, binaire
  (`crates/pdrive/tests/cli.rs`).

### Choix

- Liste blanche **exacte** plutôt que « `drive/…` sauf familles » : plus sûre, et chaque route
  Drive entre consciemment avec son ticket (ARCHITECTURE § 4.1 mis à jour, consigne ajoutée au
  ticket 003).
- `flock` et `fsync` du dossier par la bibliothèque standard (`File::try_lock`, Rust ≥ 1.89) :
  `rustix` n'est pas nécessaire ici (ARCHITECTURE § 2 mis à jour). Nouvelle dépendance `zeroize`
  (déjà transitive via rustls).
- Rafraîchissement avec `x-pm-uid` seul (comme muon, client Rust de Proton), sans l'ancien bearer.
- Le nom d'utilisateur du fichier de session n'est pas modélisé (YAGNI) : il est conservé comme
  champ inconnu.
- Les helpers des tests d'intégration sont sous `#![cfg(test)]` pour que la règle déjà configurée
  `allow-unwrap-in-tests` de `clippy.toml` s'y applique ; aucune règle de lint n'a été assouplie.

### Limites connues

- Pas encore de limiteur global de débit (reporté au ticket 003, noté dans l'ARCHITECTURE).
- `Retry-After` au format date HTTP est traité comme absent (10 s) ; Proton envoie des secondes.
- Le verrou ne protège que contre d'autres `FileSessionStore` (pdrive) ; rclone ou un autre outil
  qui ignorerait le verrou pourrait encore consommer le refresh token (rclone n'utilise plus ce
  fichier, d'après le BRIEF).
- Le refus de lancer `whoami` quand le démon tient la session viendra avec le démon.

### Essai réel (28/11, une seule exécution)

Commande exacte du ticket (`live_whoami`, `--nocapture` ajouté pour voir la ligne de résultat) :
`test whoami_on_the_real_account ... whoami OK (refreshes: 1)`, en 0,32 s. Le jeton d'accès
importé était expiré (401), **le rafraîchissement sous notre `x-pm-appversion` a été accepté**, la
nouvelle paire a été écrite dans `live-session.json` avant la requête rejouée, qui a réussi. Aucun
9001, aucun 429. Ni nom, ni jeton, ni quota affichés. Le mode du fichier réécrit et l'absence de
fichier temporaire n'ont pas pu être constatés directement (lister ce dossier hors dépôt a été
refusé par l'environnement) ; ils sont garantis par le code et vérifiés par le test
`expired_access_token_is_refreshed_once_and_saved_before_the_replay`.
