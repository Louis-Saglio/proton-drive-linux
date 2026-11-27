# 04 — Authentification, session et clés de compte

- **Sujet** : connexion à un compte Proton depuis un client tiers Rust (démon + CLI), gestion de la session, dérivation du mot de passe de clés, déverrouillage des clés utilisateur et d'adresse, stockage dans le trousseau, obstacles (vérification humaine, appversion).
- **Date** : 2026-11-27.
- **Méthode** : lecture du code source uniquement. Aucun appel réseau, aucun accès à un compte, rien d'exécuté depuis `refs/`. Tous les chemins sont relatifs à `/home/alice/Work/proton-drive-linux/`.
- **Commits étudiés** (vérifiés dans `.git/shallow` de chaque clone) :

| Dépôt | Commit | Date | Licence |
|---|---|---|---|
| `refs/sdk` | 39933bb1 | 2026-11-19 | MIT |
| `refs/go-proton-api` | 79fbe062 | 2026-11-02 | MIT |
| `refs/go-srp` | d3236887 | 2025-01-21 | MIT |
| `refs/WebClients` | 2fe725ce | 2026-11-27 | GPL-3 (lu pour comprendre, rien recopié) |
| `refs/proton-crypto-rs` | 3f28b875 | 2026-11-11 | MIT |

- **Sources complémentaires présentes dans `refs/`** et utilisées ponctuellement : `refs/dotnet-crypto` (fc2c1088, MIT : vecteurs SRP), `refs/Proton-API-Bridge` (4ab06a05, MIT), `refs/rclone-protondrive.go` + `refs/rclone-Proton-API-Bridge` (9d772d08) + `refs/rclone-go-proton-api` (4e6ddcf7) (tiers), `refs/windows-drive` (123f65d8, **GPL-3**, client Windows officiel), `refs/proton-clients` (2ecb794d, **GPL-3**, client mail Rust officiel avec son client HTTP `muon`). Les sources GPL sont décrites en prose ; seuls des noms de champs, d'en-têtes, de chemins et des constantes (des faits) en sont cités.
- **Légende** : **[V]** vérifié dans le code (chemin:ligne) · **[S]** supposé ou inféré · **[?]** introuvable dans `refs/`.

---

## 0. Synthèse

1. Il existe **deux flux de connexion** dans le code officiel : (a) SRP par mot de passe (`auth/v4/info` → `auth/v4` → `auth/v4/2fa` → sels → déverrouillage), utilisé par le client Windows officiel, go-proton-api et rclone ; (b) **connexion par le navigateur** (« fork » de session avec code utilisateur), seul flux utilisé par la CLI officielle. [V]
2. Le flux navigateur est **explicitement prévu pour les forks tiers** : `authClientId` vaut `cli-drive` pour la CLI officielle et `external-drive` « for 3p forks » (`refs/sdk/cli/src/config.ts:32,74`). Il délègue à `account.proton.me` le mot de passe, le TOTP, les clés FIDO2, le SSO, le second mot de passe et le CAPTCHA ; le client ne reçoit que `UID`, `AccessToken`, `RefreshToken` et le **mot de passe de clés déjà dérivé**, chiffré de bout en bout. [V pour le code, [S] pour l'acceptation serveur]
3. Le « mot de passe de clés » est partout la même chose : les **31 derniers caractères** de `bcrypt($2y$, coût 10, sel de 16 octets)` appliqué au mot de passe (de connexion, ou second mot de passe en mode deux mots de passe). C'est lui, et jamais le mot de passe, qu'on stocke. [V]
4. `GET core/v4/keys/salts` est une **« Locked route »** (`refs/sdk/incubating/account/js/src/api-core-types.ts:1413-1417`) : utilisable juste après une authentification par mot de passe, pas ensuite. Il faut dériver le mot de passe de clés pendant la connexion. [V + S]
5. Les **refresh tokens sont à usage unique et tournent** : un seul processus doit rafraîchir, et le nouveau couple doit être persisté immédiatement. [V]
6. Le module `account` du SDK et la CLI officielle **ne gèrent ni la vérification humaine (9001) ni le 2FA dans le flux mot de passe** ; go-proton-api, le client Windows et le client mail Rust montrent comment la traiter légitimement (page de vérification + rejouer la requête avec deux en-têtes). [V]

---

## 1. Conventions générales

### 1.1 URL de base

- API : `https://drive-api.proton.me` pour un client Drive non web. [V] `refs/sdk/cli/src/config.ts:69` (`PROTON_DRIVE_BASE_URL || 'drive-api.proton.me'`), `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/ProtonAccountDefaults.cs:5`, `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:8-15`, et la règle générale `{product}-api.proton.me` pour les plateformes non web dans `refs/proton-clients/project/mail/rust/forks/muon/src/env/prod.rs:47-51`.
- Pages de compte (flux navigateur) : `https://account.proton.me`, dérivée de l'URL d'API en remplaçant `drive-api.` par `account.`. [V] `refs/sdk/cli/src/config.ts:95-100`, `refs/sdk/incubating/account/js/src/authWeb.ts:3`.
- go-proton-api a pour défaut `https://mail.proton.me/api` (`refs/go-proton-api/manager_builder.go:13`) : **à ne pas reprendre**, le README du SDK impose « All HTTP requests must go to the official Proton Drive domain » (`refs/sdk/README.md:45`).
- Les préfixes de service sous cette base : `auth/`, `core/`, `drive/`, `data/`, `payments/`, `feature/` (`refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:8-15`).

### 1.2 Deux familles d'endpoints d'authentification

Les deux existent dans les OpenAPI générés (`refs/sdk/incubating/account/js/src/api-auth-types.ts` pour `/auth/{_version}/…`, `api-core-types.ts` pour `/core/{_version}/auth/…`). [V]

| Opération | Famille `auth/v4` | Famille `core/v4/auth` |
|---|---|---|
| Infos SRP | `POST auth/v4/info` | `POST core/v4/auth/info` |
| Authentification | `POST auth/v4` | `POST core/v4/auth` |
| 2FA | `POST auth/v4/2fa` | `POST core/v4/auth/2fa` |
| Scopes | `GET auth/v4/scopes` | `GET core/v4/auth/scopes` |
| Refresh | `POST auth/v4/refresh` | `POST core/v4/auth/refresh` |
| Déconnexion | `DELETE auth/v4` | `DELETE core/v4/auth` |
| Session non authentifiée | `POST auth/v4/sessions` | — |
| Fork | `GET/POST auth/v4/sessions/forks`, `GET/DELETE auth/v4/sessions/forks/{selector}` | — |

Qui utilise quoi [V] :
- `auth/v4/*` : go-proton-api (`refs/go-proton-api/manager_auth.go:80,102,129`, `auth.go:11,17`), module C# (`refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Authentication/AuthenticationApiClient.cs:20,42,50,61,80,92`), client Windows (`refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Authentication/IAuthenticationApiClient.cs:9-39`), muon.
- `core/v4/auth*` pour info/auth, mais `auth/v4/refresh` et `auth/v4/sessions/forks` : module JS (`refs/sdk/incubating/account/js/src/accountApi.ts:146,165`, `apiClient.ts:135`, `accountApi.ts:101,111`) et client web (`refs/WebClients/packages/shared/lib/api/auth.ts:23,33,164`).

**Recommandation** : famille `auth/v4` partout (la plus utilisée par les clients natifs officiels).

### 1.3 Enveloppe des réponses

- Succès : JSON avec `Code: 1000` (`1001` = réponse multiple). [V] `refs/go-proton-api/response.go:21-33`.
- Erreur : `{ "Code": <int>, "Error": "<message>", "Details": { … } }`. [V] `refs/go-proton-api/response.go:38-51`, `api-auth-types.ts:541-548`.
- Statuts HTTP significatifs : `401` (jeton d'accès expiré ou session morte), `403` (scope manquant, `Details.MissingScopes`), `422` (erreurs métier : mauvais mot de passe, 9001, fork pas encore prêt), `429`/`503` (+ `Retry-After`), `400` (appversion, refresh invalide). [V] `refs/WebClients/packages/shared/lib/api/helpers/withApiHandlers.ts:84-145`.
- Binaire en base64 standard avec padding ; identifiants opaques (chaînes). [V] `refs/go-proton-api/manager_auth.go:53-54`.

---

## 2. En-têtes requis

| En-tête | Valeur | Quand | Preuve |
|---|---|---|---|
| `x-pm-appversion` | voir §11 | **toutes** les requêtes | `refs/sdk/incubating/account/js/src/apiClient.ts:34-37`, `refs/go-proton-api/manager_builder.go:74-78`, `…/Proton.Drive.Sdk.Account/ProtonClientConfigurationExtensions.cs:127` |
| `x-pm-uid` | `UID` de la session | requêtes authentifiées (et refresh) | `apiClient.ts:63-72`, `refs/go-proton-api/client.go:163-165`, `…/Authentication/AuthorizationHandler.cs:11,17` |
| `Authorization` | `Bearer <AccessToken>` | requêtes authentifiées | `apiClient.ts:66-69`, `client.go:167-169`, `AuthorizationHandler.cs:51` |
| `Content-Type` | `application/json` | corps JSON | `refs/sdk/client/js/src/internal/apiService/apiService.ts:181-183` |
| `Accept` | `application/vnd.protonmail.v1+json` (SDK Drive JS) ; `application/vnd.protonmail.api+json` (client Windows) | SDK Drive | `apiService.ts:176` ; `ProtonDrive.config.json:16` |
| `User-Agent` | libre ; Windows : `ProtonDrive/{AppVersion} ({SystemInfo})` | optionnel côté C# | `ProtonClientConfigurationExtensions.cs:130-133`, `ProtonDrive.config.json:5` |
| `Language` / `Accept-Language` / `x-pm-locale` | `en` | optionnel | `apiService.ts:177`, `refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Client/Configuration/HttpRequestHeadersExtensions.cs:18-22` |
| `x-pm-drive-sdk-version` | `js@<v>` / `dotnet@<v>` | **seulement** si on utilise le SDK officiel | `refs/sdk/cli/src/api/index.ts:29-31`, `ProtonClientConfigurationExtensions.cs:128` |
| `x-pm-human-verification-token`, `x-pm-human-verification-token-type` | voir §10 | rejeu après 9001 | `refs/go-proton-api/manager_auth.go:140-141` |
| `x-enforce-unauthsession` | `true` | sur `POST auth/v4/sessions` (web, module JS) | `accountApi.ts:124-127`, `refs/WebClients/packages/shared/lib/unauthApi/unAuthenticatedApi.ts:110-114` |

Remarques :
- Le module `account` JS n'ajoute lui-même que `x-pm-appversion` (+ `x-pm-uid`/`Authorization`) ; `Accept` et `Language` viennent du SDK Drive. [V] `apiClient.ts:34-43`.
- Un client qui n'embarque pas le SDK ne doit pas envoyer `x-pm-drive-sdk-version` (ce serait déclarer une version de SDK qu'il n'utilise pas). [S]
- En-têtes de **réponse** à lire : `Date` (ou `x-pm-date`) pour l'heure serveur utilisée par la crypto (`refs/sdk/cli/src/api/serverTimeHook.ts:21-23`, `refs/go-proton-api/response.go:135-144`) ; `Retry-After` (`response.go:147-170`, `apiService.ts:361`) ; `x-pm-drive-requirements` et `x-pm-drive-platform-requirements` (`refs/sdk/cli/src/api/apiRequirements.ts:36-45`).
- Cookies : le serveur pose un cookie `Session-Id` (`refs/go-proton-api/server/router.go:188-206`, `refs/proton-clients/project/mail/rust/forks/muon/src/client/flow/mod.rs:343-360`). La CLI JS n'a pas de pot à cookies et fonctionne en mode jetons ; non requis. [S]
- Épinglage TLS : pratiqué par les clients officiels (C# `Strict` par défaut, `ProtonClientConfiguration.cs:16-19` ; `ProtonDrive.config.json:99-114`), pas par la CLI JS. Non requis pour un tiers. [S]

---

## 3. Flux SRP par mot de passe

### 3.1 Séquence implémentable

1. *(Fait par le client Windows officiel, le web et muon ; omis par go-proton-api, le module C# et le module JS.)* `POST /auth/v4/sessions` sans corps → session non authentifiée `{UID, AccessToken, RefreshToken, Scopes: []}` ; les requêtes 2 et 4 portent alors `x-pm-uid` + `Authorization` de cette session. [V] `refs/windows-drive/…/Authentication/AuthenticationService.cs:120-133`, `IAuthenticationApiClient.cs:9-18`, `muon/src/client/middleware/auth.rs:60-70,304-342`, `api-auth-types.ts:1282-1336`.
2. `POST /auth/v4/info` avec `{"Username": "<identifiant>"}`.
3. Vérifier la signature PGP du `Modulus` (§3.4), calculer `ClientEphemeral`, `ClientProof` et la preuve serveur attendue (§3.3).
4. `POST /auth/v4` avec `{"Username", "ClientEphemeral", "ClientProof", "SRPSession"}`.
5. Comparer `ServerProof` à la valeur attendue **en temps constant** ; en cas d'écart, abandonner (et ne pas conserver les jetons).
6. Si la session n'a pas le scope `full` (ou si `2FA.Enabled != 0`) : étape 2FA (§4).
7. Si `PasswordMode == 2` : demander le second mot de passe (§5).
8. **Tout de suite** : `GET /core/v4/keys/salts`, puis `GET /core/v4/users` et `GET /core/v4/addresses`.
9. Dériver le mot de passe de clés (§5), déverrouiller la clé utilisateur primaire pour le valider, puis les clés d'adresse (§6).
10. Persister `{UID, AccessToken, RefreshToken, mot de passe de clés}` (§9) ; effacer le ou les mots de passe de la mémoire.

Preuves de la séquence : `refs/go-proton-api/manager_auth.go:35-73` ; `…/Proton.Drive.Sdk.Account/ProtonApiSession.cs:94-158` ; `refs/Proton-API-Bridge/common/user.go:87-143` ; `refs/windows-drive/…/AuthenticationService.cs:115-206`.

### 3.2 Requêtes et réponses

**`POST /auth/v4/info`** — corps `{"Username": string}` (`refs/go-proton-api/manager_auth_types.go:3-5`). La famille `core` accepte en plus `Intent: "Proton" | "SSO" | "Auto"` (`api-core-types.ts:21791-21797` ; le module JS envoie `Intent: 'Proton'`, `accountApi.ts:166-169`).

Réponse 200 [V] `api-auth-types.ts:2064-2089`, `manager_auth_types.go:7-14` :

```json
{
  "Code": 1000,
  "Modulus": "-----BEGIN PGP SIGNED MESSAGE-----…-----END PGP SIGNATURE-----",
  "ServerEphemeral": "<base64, 256 octets>",
  "Version": 4,
  "Salt": "<base64, 10 octets>",
  "SRPSession": "<hex>"
}
```

- `Username` est renvoyé par la variante `core` (`api-core-types.ts:21836-21837`).
- Le bloc `2FA` n'est présent que si l'on est **déjà** authentifié (« Only if already authenticated (not on login) », `api-auth-types.ts:2076-2088`).
- Autre forme de réponse : `{"SSOChallengeToken": "…"}` pour un compte SSO (`api-auth-types.ts:2058-2063`).
- Erreurs 422 documentées : `8100` (le compte est SSO alors qu'on a demandé `Proton`), `8101` (l'inverse), `5003` (application à mettre à jour) ; 400 `2001` (`api-auth-types.ts:2092-2148`).

**`POST /auth/v4`** — corps minimal [V] `manager_auth_types.go:36-43`, `…/Api/Authentication/AuthenticationRequest.cs:5-18`, `refs/windows-drive/…/Contracts/AuthRequest.cs:5-14` :

```json
{
  "Username": "<identifiant>",
  "ClientEphemeral": "<base64, 256 octets>",
  "ClientProof": "<base64, 256 octets>",
  "SRPSession": "<valeur reçue>"
}
```

Champs optionnels du schéma `AuthInput` (`api-auth-types.ts:682-787`) : `TwoFactorCode` (le TOTP peut être fourni dès cette requête), `FIDO2`, `PersistentCookies`, `Payload` (empreintes anti-abus des clients officiels), `SSOResponseToken`, `ClientSecret`. Le module JS envoie `PersistentCookies: 1` et `Payload: {}` (`auth.ts:63-70`) ; go-proton-api, le module C# et le client Windows n'envoient **pas** de `Payload`. **Un client tiers ne doit pas fabriquer d'empreintes** : omettre `Payload`. [S pour la consigne]

Réponse 200 [V] `api-auth-types.ts:2222-2283`, `api-core-types.ts:13257-13345`, `manager_auth_types.go:45-56`, `…/AuthenticationResponse.cs:9-34` :

| Champ | Type | Sens |
|---|---|---|
| `UID` | string | identifiant de session (→ `x-pm-uid`) |
| `UserID` | string | identifiant utilisateur |
| `AccessToken`, `RefreshToken` | string | « only if the session is not in cookie mode » |
| `TokenType` | `"Bearer"` | |
| `ExpiresIn` | int | **déprécié** (exemple 360000) : ne pas s'y fier |
| `Scopes` | string[] | scopes de la session ; `Scope` (chaîne) déprécié |
| `ServerProof` | base64 | preuve serveur à vérifier |
| `PasswordMode` | 1 \| 2 | 1 = un mot de passe, 2 = deux (`manager_auth_types.go:82-87`, `…/Authentication/PasswordMode.cs:3-7`) |
| `2FA` | objet | `Enabled` : 0 aucun, 1 TOTP, 2 FIDO2, 3 les deux ; `FIDO2.AuthenticationOptions`, `FIDO2.RegisteredKeys` |
| `TwoFactor` | int | alias déprécié de `2FA.Enabled` (variante `core`) |
| `TemporaryPassword` | 0 \| 1 | 1 = l'utilisateur doit choisir un nouveau mot de passe |
| `EventID`, `LocalID` | | non nécessaires ici |

### 3.3 Calcul SRP exact

Vérifié dans `refs/go-srp/srp.go`, `refs/go-srp/hash.go` et `refs/proton-crypto-rs/proton-srp/src/{pmhash.rs,srp/core.rs,srp/client.rs}`. La variante est SRP-6a modifiée ; l'en-tête de `core.rs:1-40` en donne le tableau.

Conventions [V] :
- Tous les entiers sont encodés en **petit-boutiste sur 256 octets** (2048 bits) : `srp.go:192-207`, `core.rs:120,203,253-258`.
- `expand_hash(m) = SHA512(m‖0x00) ‖ SHA512(m‖0x01) ‖ SHA512(m‖0x02) ‖ SHA512(m‖0x03)` (256 octets) : `hash.go:55-66`, `pmhash.rs:108-119`.
- `bcrypt` : préfixe `$2y$`, **coût 10**, sel de 16 octets ; la sortie est la chaîne ASCII de 60 caractères `$2y$10$` + 22 caractères de sel + 31 caractères de haché : `hash.go:50-52`, `pmhash.rs:24-33,178-187`. L'alphabet base64 de bcrypt est `./A-Za-z0-9` sans padding (`hash.go:38`).

Pseudo-code (rédigé pour cette note) :

```
N   = LE(base64_decode(texte_clair_du_Modulus))        # 256 octets
g   = 2
B   = LE(base64_decode(ServerEphemeral))
sel = base64_decode(Salt)                              # 10 octets
h   = bcrypt_2y_10(mot_de_passe_utf8, sel ‖ "proton")  # 60 octets ASCII
x   = LE(expand_hash(h ‖ N_octets))
k   = LE(expand_hash(pad256(g) ‖ N_octets)) mod N
a   = aléatoire cryptographique, 1 < a < N−1
A   = g^a mod N
u   = LE(expand_hash(A_octets ‖ B_octets))             # u ≠ 0, sinon retirer a
S   = (B − k·g^x)^((a + u·x) mod (N−1)) mod N
M1  = expand_hash(A_octets ‖ B_octets ‖ S_octets)      # ClientProof
M2  = expand_hash(A_octets ‖ M1 ‖ S_octets)            # ServerProof attendu
envoyer ClientEphemeral = base64(A_octets), ClientProof = base64(M1)
```

Références ligne à ligne :
- `x` (versions 3 et 4) : `hash.go:110-118`, `pmhash.rs:189-207` (sel SRP de 10 octets, `core.rs:64` ; suffixe `proton`, `pmhash.rs:19`).
- `k` : `srp.go:238-248`, `core.rs:150-154`.
- `a`, `A` : `srp.go:298-326` (Go exige en plus `a > 2·2048`), `core.rs:284-300`.
- `u` : `srp.go:328-337` ; Rust le réduit modulo `N−1` avant le test de non-nullité (`core.rs:170-178`), ce qui donne le même exposant.
- `S` : `srp.go:339-395`, `core.rs:182-194`.
- `M1`, `M2` : `srp.go:397-421`, `core.rs:260-282`.
- Comparaison en temps constant de la preuve serveur : `client.rs:22-31,58-67`.

Contrôles obligatoires avant de calculer [V] `srp.go:250-296`, `core.rs:226-251,107-123` :
- `N` fait 2048 bits, `N mod 8 == 3`, `N` est un **premier sûr** (`(N−1)/2` premier) et `2^((N−1)/2) ≡ −1 (mod N)` ;
- `B` dans `]1, N−1[` (Go) / `B mod N ≠ 0` (Rust) ;
- `k` dans `]1, N−1[` (Go) / non nul (Rust).

Mot de passe : octets UTF-8 tels que saisis, **sans normalisation** dans les implémentations MIT (`refs/go-proton-api/manager_auth.go:41` passe `[]byte` ; `refs/windows-drive/…/Srp/SrpClientFactory.cs:11-17` encode en UTF-8). Le comportement du web (`@protontech/crypto`, absent de `refs/`) n'a pas pu être vérifié. [?]

Session SRP à usage unique : le faux serveur supprime `SRPSession` dès le premier `POST /auth/v4` (`refs/go-proton-api/server/backend/api_auth.go:45-51`) et le web le dit (« An SRP challenge can only be consumed once », `refs/WebClients/packages/shared/lib/authentication/interface.ts:91`). Après un échec, repartir de `auth/v4/info`.

### 3.4 Vérification du modulus

- `Modulus` est un **message PGP signé en clair** dont le texte est le base64 des 256 octets de `N`. [V] `refs/go-srp/srp.go:69-89`.
- Clé publique de vérification, codée en dur dans les clients : `refs/go-srp/srp.go:67` (constante `modulusPubkey`, exposée par `GetModulusKey`, `srp.go:91-93`) et, à l'identique, `refs/proton-crypto-rs/proton-srp/resources/server_public_key.asc:1-12` (incluse par `client.rs:313-316`) :

```
-----BEGIN PGP PUBLIC KEY BLOCK-----

xjMEXAHLgxYJKwYBBAHaRw8BAQdAFurWXXwjTemqjD7CXjXVyKf0of7n9Ctm
L8v9enkzggHNEnByb3RvbkBzcnAubW9kdWx1c8J3BBAWCgApBQJcAcuDBgsJ
BwgDAgkQNQWFxOlRjyYEFQgKAgMWAgECGQECGwMCHgEAAPGRAP9sauJsW12U
MnTQUZpsbJb53d0Wv55mZIIiJL2XulpWPQD/V6NglBd96lZKBmInSXX/kXat
Sv+y0io+LR8i2+jV+AbOOARcAcuDEgorBgEEAZdVAQUBAQdAeJHUz1c9+KfE
kSIgcBRE3WuXC4oj5a2/U3oASExGDW4DAQgHwmEEGBYIABMFAlwBy4MJEDUF
hcTpUY8mAhsMAAD/XQD8DxNI6E78meodQI+wLsrKLeHn32iLvUqJbVDhfWSU
WO4BAMcm1u02t4VKw++ttECPt+HUgPUq5pqQWe5Q2cW4TMsE
=Y4Mw
-----END PGP PUBLIC KEY BLOCK-----
```

- Règles [V] : aucune donnée après le message signé (`srp.go:73-76`, erreur `ErrDataAfterModulus`) ; signature invalide → refus (`srp.go:83-86`) ; puis décodage base64 du texte (Rust applique `trim()` avant, `client.rs:319`) et longueur exactement 256 octets (`client.rs:320-323`).
- Indice d'implémentation [S, décodage manuel des octets de l'armure] : clé v4 EdDSA/Ed25519 d'identité `proton@srp.modulus`, identifiant de clé `350585C4E9518F26` ; signatures de type texte (0x01) avec SHA-256. À confirmer par les tests de `refs/proton-crypto-rs/proton-srp/src/tests/pgp_modulus.rs:3-24`.
- Avec la crate `proton-srp` : `RPGPVerifier` (feature `pgpinternal`, activée par défaut) fait tout cela (`refs/proton-crypto-rs/proton-srp/src/pgp_modulus.rs:55-79`, `Cargo.toml:27-29`).

### 3.5 Versions d'authentification

`Version` vaut de 0 à 4 [V] `refs/go-srp/hash.go:82-99`, `refs/proton-crypto-rs/proton-srp/src/lib.rs:22-46` :

| Version | Calcul de `x` |
|---|---|
| 4, 3 | `expand_hash(bcrypt(mdp, Salt ‖ "proton") ‖ N)` |
| 2 | comme 1 mais avec l'identifiant « nettoyé » (minuscules, sans `-`, `.`, `_`) (`hash.go:101-108,120-122`) |
| 1 | sel bcrypt = hexadécimal de `MD5(minuscule(identifiant))` (`hash.go:124-133`) |
| 0 | mot de passe = base64 de `SHA512(minuscule(identifiant) ‖ mdp)`, puis version 1 (`hash.go:135-144`) |

Constats [V] :
- La version courante est 4 (`lib.rs:69-70`).
- Le client web tente des versions de repli quand la version est inconnue puis migre le compte (`refs/WebClients/packages/shared/lib/authentication/loginWithFallback.ts:43-75`, `refs/WebClients/packages/components/containers/login/loginActions.ts:84-90`) ; l'algorithme de repli est dans `@protontech/crypto`, absent de `refs/`. [?]
- Les modules officiels du SDK ne gèrent **de fait que les versions salées** : le module JS exige `Salt` (`auth.ts:49-51`), la FFI C# code en dur la version 4 (`refs/dotnet-crypto/src/rust/proton-crypto-ffi/src/srp/client.rs:128-137`), et `SRPAuth::new` exige un sel de 10 octets quelle que soit la version (`refs/proton-crypto-rs/proton-srp/src/srp/client.rs:325-329`).

**Recommandation** : n'accepter que les versions 3 et 4 ; pour 0–2, afficher « connectez-vous une fois sur account.proton.me pour mettre le compte à niveau ».

### 3.6 Erreurs du flux

| Code | Sens | Preuve |
|---|---|---|
| 8002 | identifiants incorrects | `refs/go-proton-api/response.go:28`, `refs/WebClients/packages/shared/lib/api/auth.ts:6` |
| 8100 / 8101 | basculer vers SSO / vers SRP | `refs/WebClients/packages/shared/lib/errors.ts:33-34` |
| 9001 | vérification humaine requise (§10) | `response.go:29` |
| 9002 | vérification d'appareil (§10) | `errors.ts:36` |
| 10002 / 10003 | compte supprimé / désactivé | `…/Proton.Drive.Sdk.Account/Addresses/ApiResponseCodes.cs:8-13` |
| 5001 / 5002 / 5003 | appversion absente / invalide / périmée (§11) | `response.go:25-26` |
| 2028 | action interdite (banni) | `errors.ts:66` |

Le client web ne réessaie **pas** automatiquement `POST auth` sur 429 (`ignoreHandler: [TOO_MANY_REQUESTS]`, `refs/WebClients/packages/shared/lib/api/auth.ts:28`). Faire de même : jamais de nouvelle tentative automatique d'authentification.

---

## 4. Double authentification

### 4.1 Détection

- `2FA.Enabled` est un masque : bit 1 = TOTP, bit 2 = FIDO2 (`refs/go-proton-api/manager_auth_types.go:74-80`, `muon/src/rest/auth/v4/tfa.rs:22-42`).
- Les clients officiels se fient aussi aux **scopes** : session complète si elle a `loggedin` ; 2FA en attente si elle n'a pas `full` (`muon/src/client/flow/login.rs:182-200`, `muon/src/auth.rs:307-312`) ; le client Windows teste `!Scopes.Contains("full")` (`refs/windows-drive/…/AuthenticationService.cs:479`).
- Le nom du scope accordé avant 2FA n'apparaît pas dans `refs/`. [?]

### 4.2 TOTP

`POST /auth/v4/2fa` avec les en-têtes de la session obtenue à l'étape 4 du §3.1 [V] `refs/go-proton-api/auth.go:9-13`, `…/SecondFactorValidationRequest.cs:5-9`, `api-auth-types.ts:2381-2422` :

```json
{ "TwoFactorCode": "123456" }
```

Réponse : `{"Code": 1000, "Scopes": ["full", …]}` — remplacer les scopes mémorisés (`muon/…/login.rs:310-321`, `…/ProtonApiSession.cs:269-275`). Les jetons ne changent pas à cette étape. [S, aucun client ne les relit]

- `TwoFactorCode` accepte un code TOTP **ou un code de récupération** (`api-auth-types.ts:2384-2387`).
- N'envoyer que `TwoFactorCode` : go-proton-api envoie aussi un objet `FIDO2` vide (`manager_auth_types.go:89-92`), les SDK non.
- Échecs [V] : `422` = code erroné, on peut redemander (`refs/WebClients/…/loginActions.ts:241-246` ; `AuthenticationService.cs:439-444`) ; `401` avec code `8002` = session invalidée, recommencer la connexion (`unAuthenticatedApi.ts:359-364`). Le nombre de tentatives autorisées n'est pas dans le code. [?]

### 4.3 FIDO2 / clé de sécurité (hors périmètre)

Le corps serait `{"FIDO2": {AuthenticationOptions, ClientData, AuthenticatorData, Signature, CredentialID}}` (`api-auth-types.ts:2389-2400`). Cela demande une pile WebAuthn locale. Si `2FA.Enabled == 2` (FIDO2 seul), le flux mot de passe ne peut pas aboutir : orienter vers le flux navigateur (§8), qui le gère nativement.

### 4.4 Scopes

- Constantes vues : `full`, `loggedin` (`muon/src/auth.rs:309-311`), `locked`, `password` (`refs/WebClients/packages/shared/lib/api/auth.ts:161`), `drive` (ci-dessous). Exemple de chaîne dans l'OpenAPI : `full self organization payments keys paid nondelinquent mail calendar` (`api-auth-types.ts:1189`).
- **Drive** : le client Windows refuse le compte si la session n'a pas le scope `drive`, avec le commentaire « Scopes are not refreshed without signing out and signing in again » (`refs/windows-drive/sync/cs/src/Proton.Drive.Sdk.Sync.Agent/Account/AccountService.cs:210-215`).
- Scope manquant : `403` avec `Details.MissingScopes` (`withApiHandlers.ts:111-119` ; exemple `["full","locked"]` dans `refs/proton-clients/project/core/rust/lattice/tests/lattice-integration/auth_devices.rs:71-76`). **Ne pas traiter un 403 comme une session morte.**
- `GET /auth/v4/scopes` → `{"Scopes": […]}` : sonde utilisée par le client Windows au démarrage pour valider une session persistée (`AuthenticationService.cs:101-110`).

---

## 5. Mode deux mots de passe et mot de passe de clés

### 5.1 Quel mot de passe sert à quoi

- `PasswordMode == 1` : le mot de passe de connexion sert aussi à dériver le mot de passe de clés.
- `PasswordMode == 2` : le mot de passe de connexion ne sert qu'au SRP ; un **second mot de passe** (« mailbox password ») sert à la dérivation. [V] `refs/Proton-API-Bridge/common/user.go:109-118`, `AuthenticationService.cs:179-187,238-291`, `loginActions.ts:207-211`.
- Le mode se lit dans la réponse de `POST auth` ; le client mail Rust le relit dans `GET core/v4/settings` (`UserSettings.Password.Mode`, `api-core-types.ts:8889-8891`). La réponse d'authentification suffit.
- Validation : tenter de déverrouiller la clé utilisateur primaire ; échec → second mot de passe erroné, redemander (`loginActions.ts:126-129`, `AuthenticationService.cs:254-275`).

### 5.2 Sels

`GET /core/v4/keys/salts` (authentifié) → [V] `refs/go-proton-api/salt.go:9-21`, `api-core-types.ts:14822-14830` :

```json
{ "Code": 1000, "KeySalts": [ { "ID": "<ID de clé>", "KeySalt": "<base64, 16 octets> | null" } ] }
```

- **« Locked route »** (`api-core-types.ts:1413-1417`). Confirmations indirectes : commentaire de `refs/Proton-API-Bridge/common/keyring.go:42-45` (« Only within the first x minutes that the user logs in with username and password, the getSalts route will be available ») ; implémentations tierces qui constatent un 403 sur une session forkée ou rafraîchie (non officiel).
- Conséquence : appeler cette route **pendant** la connexion par mot de passe, ne jamais en dépendre ensuite.
- Associer le sel à la clé par `ID` : sel dont l'`ID` est celui de la clé utilisateur primaire (`refs/go-proton-api/salt_types.go:17-24`, `refs/proton-crypto-rs/proton-crypto-account/src/salts.rs:132-145`). Le module JS prend le premier sel de la liste (`auth.ts:103-104`) : fragile, ne pas imiter. Le client Windows et le module C# dérivent une phrase secrète **par sel** et les indexent par ID de clé (`refs/windows-drive/…/Cryptography/KeyPassphraseProvider.cs:50-59`, `ProtonApiSession.cs:277-292`).

### 5.3 Dérivation

```
sel16        = base64_decode(KeySalt)                         # 16 octets
h            = bcrypt_2y_10(mot_de_passe_utf8, sel16)         # 60 caractères ASCII
mdp_de_clés  = h[29..60]                                      # les 31 derniers caractères
```

[V] `refs/go-proton-api/salt_types.go:26-36` (`saltedKeyPass[len-31:]`), `ProtonApiSession.cs:330-336` (« Skip the first 29 characters »), `refs/proton-crypto-rs/proton-srp/src/pmhash.rs:24-59` et `proton-crypto-account/src/salts.rs:104-112`, `refs/go-srp/hash.go:76-80`.

Ce résultat (31 octets ASCII) est la **phrase secrète OpenPGP** des clés utilisateur.

### 5.4 Cas particuliers

- **Compte sans sel** (`KeySalt` nul, anciens comptes) : le web utilise le mot de passe brut comme phrase secrète (`refs/WebClients/packages/shared/lib/authentication/unlockKey.ts:16-17`, `keys/keys.ts:56`). Les autres implémentations échouent (`auth.ts:105-107`, `salts.rs:141-143`) ou ignorent le sel (`ProtonApiSession.cs:283-286`). go-proton-api renvoie `nil, nil` sur erreur bcrypt (`salt_types.go:31-34`), un défaut à ne pas reproduire.
- **Comptes SSO** : `auth/info` renvoie `SSOChallengeToken` ou l'erreur 8100 ; les clés se déverrouillent par un secret d'appareil ou un mot de passe de secours (`/auth/v4/devices…`, `api-auth-types.ts:7-86`). Hors périmètre du flux mot de passe ; le flux navigateur transmet directement le mot de passe de clés.
- **`TemporaryPassword == 1`** ou **compte sans clés** (`User.Keys` vide) : les clients officiels enchaînent sur un changement de mot de passe ou une création de clés (`refs/proton-clients/project/mail/rust/account/account-api/src/login/state/mod.rs:410-414,455-462`). Hors périmètre : demander de se connecter d'abord sur le web.
- **Membres non privés d'une organisation** : clés utilisateur protégées par un jeton chiffré vers la clé d'organisation (`refs/WebClients/packages/shared/lib/keys/getDecryptedUserKeys.ts:11-16`). Hors périmètre. [S]

---

## 6. Chaîne de déverrouillage

### 6.1 Utilisateur

`GET /core/v4/users` → `{"User": {…}}` [V] `refs/go-proton-api/user.go:15-27`, `api-core-types.ts:8079-8166,20613-20633`.

Champs utiles : `ID`, `Name`, `DisplayName`, `Email`, `Type` (1 Proton, 2 géré, 3 externe, 4 sans identifiants), `Private`, `Delinquent`, `MaxSpace`, `UsedSpace`, `ProductUsedSpace.Drive`, `Flags` (`sso`, `no-login`, `no-proton-address`, `has-temporary-password`), `Keys[]`.

Clé utilisateur (`api-core-types.ts:8051-8078`) : `ID`, `Version`, `PrivateKey` (armure), `Primary` (0/1), `Active` (0/1), `RecoverySecret`, `RecoverySecretSignature`.

Règles [V] :
- phrase secrète = mot de passe de clés (§5.3) ;
- **ne pas déverrouiller les clés inactives** (`Active == 0`) : « kept for reactivation only, they are not trusted, and should not be unlocked » (`api-core-types.ts:8066-8070` ; `refs/go-proton-api/keyring.go:152`, `…/ProtonAccountClient.cs:76-81`) ;
- clé primaire : première de la liste (`refs/WebClients/packages/shared/lib/keys/keys.ts:22-31`, `proton-crypto-account/src/keys/user_keys.rs:105-110`) ou première avec `Primary == 1` (`keyring.go:126-134`) ; en pratique les deux coïncident [S] ;
- une clé qui ne se déverrouille pas est ignorée, mais si la primaire échoue le mot de passe de clés est faux (`getDecryptedUserKeys.ts:42-47`) ;
- vérifier après déverrouillage que parties privée et publique correspondent (`keyring.go:235-240`).

### 6.2 Adresses

`GET /core/v4/addresses` → `{"Addresses": [ … ]}` (paramètres `Page`, `PageSize` ; le module JS demande `Page=0&PageSize=50`, `accountApi.ts:218-224`). [V] `refs/go-proton-api/address.go:12-28`, `api-core-types.ts:8251-8338`.

Adresse : `ID`, `Email`, `Send`, `Receive`, `Status` (0 désactivée, 1 active, 2 en suppression), `Type` (1 originale, 2 alias, 3 domaine personnalisé, 4 premium, 5 externe), `Order`/`Priority`, `Keys[]`.

Clé d'adresse (`api-core-types.ts:8168-8250`) : `ID`, `Version`, `PrivateKey`, `Token`, `Signature`, `Activation` (déprécié), `Primary`, `Active`, `Flags`.

Algorithme par clé d'adresse active [V] `refs/go-proton-api/keyring.go:180-221`, `refs/sdk/incubating/account/js/src/addresses.ts:252-328`, `…/Addresses/AddressOperations.cs:158-195,225-243`, `proton-crypto-account/src/keys/address_keys.rs:312-367` et `src/crypto/key_import.rs:20-45` :

1. **Format courant** (`Token` et `Signature` présents) :
   a. déchiffrer `Token` (message PGP armuré) avec les clés privées utilisateur ;
   b. vérifier `Signature` (signature détachée armurée du jeton en clair) avec les clés publiques utilisateur ; **échec de vérification = clé rejetée** ;
   c. le clair (64 caractères hexadécimaux, `refs/WebClients/packages/shared/lib/keys/addressKeys.ts:210-214`) est la phrase secrète de `PrivateKey`.
2. **Ancien format** (`Token` absent) : la phrase secrète est le mot de passe de clés lui-même (`keyring.go:183-184`, `addresses.ts:276-294`, `address_keys.rs:326-334`).
3. Autres cas (jeton sans signature = clé d'organisation ; champ `Activation`) : `addressKeys.ts:238-277`. Hors périmètre.

Drapeaux `Flags` [V] `refs/WebClients/packages/shared/lib/constants.ts:942-955`, `proton-crypto-account/src/constants.rs:1-4`, `…/Api/Addresses/AddressKeyCapabilities.cs:3-9` : 1 = non compromise (vérification de signatures), 2 = non obsolète (chiffrement), 4 = pas de chiffrement d'e-mail, 8 = pas de signature d'e-mail. La description OpenAPI du bit 4 (`api-core-types.ts:8235`) dit l'inverse ; les constantes du code font foi.

Clé primaire d'une adresse : première clé déverrouillée (`addresses.ts:95-100`) ou première avec `Primary == 1` (`AddressOperations.cs:207-210`). `proton-crypto-account` exclut les clés OpenPGP v6, réservées au mail (`address_keys.rs:121-132`).

### 6.3 Ce que Drive utilise

[V] `refs/sdk/client/js/src/interface/account.ts:3-45`, `refs/sdk/client/js/src/internal/shares/manager.ts:96-114,137-196`, `shares/cryptoService.ts:69-81` :

- **Adresse primaire** = première adresse de la liste (`addresses.ts:221-227`, `AddressOperations.cs:31` ; go-proton-api trie par `Order`, `address.go:23-25`). Utilisée pour créer le volume : la requête porte `addressId` et `addressKeyId` de sa clé primaire.
- **Partage existant** : le partage porte un `addressId` ; on signe avec la clé primaire de **cette** adresse, et on fournit `addressId`, `addressKeyId` et l'e-mail.
- **Déchiffrement d'un partage** : toutes les clés de l'adresse du partage sont essayées ; la signature est vérifiée avec les clés publiques de `creatorEmail`.
- Les adresses désactivées restent nécessaires pour lire d'anciens partages : le SDK charge les clés de toutes les adresses sans filtrer par `Status` (`addresses.ts:52-65`). Garder toutes les clés ; n'écrire qu'avec l'adresse du partage. [S pour la consigne]
- Clés publiques d'un tiers : `GET /core/v4/keys/all?Email=…&InternalOnly=1` (`accountApi.ts:248-267`) ; codes 33102/33103 = adresse inconnue ou externe (`accountApi.ts:7-8`).

---

## 7. Session

### 7.1 Refresh

`POST /auth/v4/refresh` [V] `refs/sdk/incubating/account/js/src/apiClient.ts:128-166`, `…/AuthenticationApiClient.cs:71-86`, `muon/src/client/middleware/auth.rs:134-176` :

```json
{ "ResponseType": "token", "GrantType": "refresh_token", "RefreshToken": "<jeton courant>" }
```

- En-tête `x-pm-uid` requis ; le champ `UID` dans le corps est déprécié (`api-auth-types.ts:2502-2507`) mais c'est ce qu'envoie go-proton-api, sans en-tête (`refs/go-proton-api/manager_auth.go:109-138`).
- `RedirectURI` est facultatif : absent du module JS, `https://proton.me` côté C# (`ProtonAccountDefaults.cs:6`), `https://protonmail.ch` côté go et muon.
- Le module JS et C# envoient aussi l'ancien `Authorization` ; muon n'envoie que `x-pm-uid`.

Réponse (`api-auth-types.ts:2517-2546`) : `AccessToken`, `RefreshToken` (**nouveau**), `UID` (inchangé ; muon l'affirme par une assertion, `auth.rs:167-168`), `Scopes`, `TokenType`, `RefreshCounter`.

**Rotation** [V] : chaque refresh rend un nouveau `RefreshToken` qui remplace l'ancien (`apiClient.ts:160-164`, `refs/go-proton-api/client.go:205-206`). Rejouer un jeton déjà utilisé fait perdre la session : muon commente le 400 par « It could be that the same token was refreshed twice » (`auth.rs:225-235`).

**Concurrence** [V] : un seul refresh à la fois, et les requêtes qui ont reçu un 401 avec un jeton d'accès déjà remplacé réessaient simplement avec le nouveau :
- JS : promesse partagée + comparaison du jeton rejeté (`apiClient.ts:111-126`, test `apiClient.test.ts:86-119`) ;
- C# : `Interlocked.CompareExchange` sur une tâche paresseuse (`…/Authentication/TokenCredential.cs:38-95`) ;
- go : verrou d'écriture (`client.go:174-213`) ;
- web : verrou inter-onglets (`refs/WebClients/packages/shared/lib/api/helpers/refreshHandlers.ts:9-37`).

**Issue du refresh** [V] `refreshHandlers.ts:39-47`, `client.go:186-200`, `auth.rs:406-414`, `AuthenticationService.cs:385-396`, `TokenCredential.cs:61-70` :

| Statut | Décision |
|---|---|
| 200 | persister le nouveau couple **avant** toute autre requête |
| 400, 401, 422 (dont code 10013) | session perdue : effacer, redemander une connexion |
| 409, 429, 5xx, erreur réseau | conserver les jetons, réessayer plus tard avec temporisation |

### 7.2 Expiration et 401

- `ExpiresIn` est déprécié ; aucun client ne programme de refresh préventif. La règle est : **401 → refresh → rejouer une fois**. [V] `apiClient.ts:82-109`, `client.go:142-151`, `AuthorizationHandler.cs:23-47`.
- Ne pas tenter de refresh sur un 401 venant des routes d'authentification elles-mêmes (`apiClient.ts:183-200`).
- 401 avec code 10002 ou 10003 : compte supprimé ou désactivé, ne pas rafraîchir (`AuthorizationHandler.cs:37-42`).
- Durée de vie réelle des jetons : inconnue. [?]

### 7.3 Révocation

- `DELETE /auth/v4` (authentifié) révoque la session courante (`refs/go-proton-api/auth.go:15-19`, `AuthenticationApiClient.cs:57-62` ; paramètres `Child`, `AuthDevice`, `api-auth-types.ts:2288-2295`).
- `GET /auth/v4/sessions` liste les sessions (`UID`, `ClientID`, `LocalizedClientName`, `CreateTime`, `Revocable`) ; `DELETE /auth/v4/sessions/{uid}` et `DELETE /auth/v4/sessions` en révoquent (`auth.go:21-45`).
- **La CLI officielle ne révoque pas la session à la déconnexion** : `auth logout` efface seulement le trousseau et les caches (`refs/sdk/incubating/account/js/src/auth.ts:34-36`, `refs/sdk/cli/src/credentials/credentials.ts:91-98`). Notre client doit appeler `DELETE /auth/v4`, puis effacer localement même si l'appel échoue (comme `AuthenticationService.cs:535-546`).

---

## 8. Connexion par le navigateur (CLI officielle)

### 8.1 Flux exact côté client

[V] `refs/sdk/cli/src/commands/auth/commandAuthLogin.ts:11-34`, `refs/sdk/incubating/account/js/src/auth.ts:113-176`, `authWeb.ts:1-65`, `accountApi.ts:98-116`.

1. `GET /auth/v4/sessions/forks` **sans authentification** (seulement `x-pm-appversion`) → `{"Code": 1000, "Selector": "<≈20 caractères>", "UserCode": "<8 caractères>"}`. `UserCode` est du base32 Crockford, majuscules, sans I, L, O, U (`refs/WebClients/packages/account/signInWithAnotherDevice/qrCodePayload.ts:11-13`).
2. Tirer **32 octets aléatoires** : la clé AES. Elle ne quitte jamais le client par le réseau.
3. Construire la charge `0:{UserCode}:{base64_standard(clé)}:{clientId}` puis l'URL
   `https://account.proton.me/desktop/login?app=drive&pv=3#payload={encodeURIComponent(charge)}`.
   La charge est dans le **fragment** : elle n'est pas envoyée au serveur web.
4. Ouvrir l'URL (`xdg-open`, seulement `http(s)`, `refs/sdk/cli/src/cli/openBrowserUrl.ts:7-38`) **et l'afficher**, car elle peut être ouverte sur un autre appareil.
5. Attendre 5 s, puis sonder `GET /auth/v4/sessions/forks/{Selector}` (sans authentification) toutes les 5 s, pendant 10 min au plus (`authWeb.ts:8-10`).
   - `422` : pas encore validé, continuer ;
   - autre erreur : abandon ;
   - `200` : `{"Payload": "<base64>", "UID", "AccessToken", "RefreshToken", "UserID", "Scopes", "LocalID", "TokenType"}` (`api-auth-types.ts:1167-1196`).
6. Déchiffrer `Payload` : base64 → `nonce (12 octets) ‖ chiffré ‖ étiquette (16 octets)` ; **AES-256-GCM**, clé de l'étape 2, données associées = les 4 octets ASCII `fork`.
7. Le clair est du JSON : `{"type": "default", "keyPassword": "<mot de passe de clés>"}` (`refs/WebClients/packages/shared/lib/authentication/fork/blob.ts:7-17`). `keyPassword` s'emploie exactement comme le résultat du §5.3 (même champ `userKeyPassword`, `auth.ts:157-166`, `addresses.ts:189-205`).
8. Persister, puis valider en déverrouillant la clé utilisateur primaire.

Points d'attention [V] :
- un fork récupéré **ne peut pas l'être deux fois** (« can only be used once per parent fork call », `api-auth-types.ts:126-129`) : persister avant toute autre action ;
- sur annulation, `DELETE /auth/v4/sessions/forks/{Selector}` invalide le sélecteur (`api-auth-types.ts:133-137`) ;
- `pv=3` fixe le format du chiffrement (versions 1 et 2 : nonce de 16 octets ; `blob.ts:39-52`, `refs/WebClients/packages/shared/lib/authentication/sessionBlobCryptoHelper.ts:6-24`) ;
- en Rust, `proton-crypto-subtle` (MIT) fait le déchiffrement : `AesGcmCiphertext::decode` (nonce de 12 octets) puis `AesGcmKey::decrypt(…, Some("fork"))` (`refs/proton-crypto-rs/proton-crypto-subtle/src/aead.rs:80-89,244-258,363-372`).

### 8.2 Ce qui se passe côté web (GPL, décrit)

[V] `refs/WebClients/applications/account/src/app/public-app/fork/handleDesktopFork.ts:25-93`, `actions/getProduceForkLoginResult.ts:143-184`, `refs/WebClients/packages/account/signInWithAnotherDevice/signInWithAnotherDevicePush.ts:22-53`.

- La page valide `app` (préfixée en `proton-drive`), lit la charge du fragment, et exige que **l'identifiant client contienne le nom de l'application** (`external-drive` contient `drive`).
- L'utilisateur choisit ou ouvre un compte : mot de passe, TOTP, clé de sécurité, SSO, second mot de passe et CAPTCHA se font dans le navigateur.
- Une page « Confirm sign in » affiche le nom de l'application et, si disponible, le pays et l'adresse IP de l'appareil demandeur (`fork/ConfirmDesktopForkContainer.tsx:47-87`).
- Après confirmation, le web envoie `POST /auth/v4/sessions/forks` avec `{Payload, ChildClientID, Independent: 1, UserCode}` : la session enfant est **indépendante** de celle du navigateur.
- Erreurs possibles à cette étape, affichées dans le navigateur seulement : 10402, 10403, 10404 (application non autorisée ou bloquée par l'organisation), 10406 (limite de sessions) (`refs/WebClients/packages/shared/lib/errors.ts:41-44`). Le client, lui, ne voit que des 422 jusqu'à l'expiration.

Le même protocole sert à Proton Pass bureau (`refs/WebClients/packages/pass/lib/auth/device-fork.ts:61-87`) et à la connexion par QR code du client mail Rust (`refs/proton-clients/project/mail/rust/account/account-api/src/login/state/want_login.rs:84-127`).

### 8.3 Utilisable par un tiers ?

Indices dans le code et la documentation [V] :
- `refs/sdk/cli/src/config.ts:32` : « Client ID for the authentication. cli-drive for the official CLI, **external-drive for 3p forks**. » ; ligne 74 : tout appversion ne commençant pas par `cli-drive` reçoit `external-drive`.
- `refs/sdk/cli/README.md:37` : la construction par défaut embarque `external-drive-sdkclijs` ; ligne 43 : « Sign-in uses the browser ».
- `refs/sdk/README.md:46,49-62` : format `external-drive-{name}@…` pour les tiers.
- Les tests web utilisent des identifiants `cli-pass`, `macos-pass`, `linux-pass` (`handleDesktopFork.test.ts:35`) : la forme est `plateforme-produit`.

Conclusion : le code publié **prévoit** ce flux pour des clients tiers, avec `ChildClientID = external-drive` et un `x-pm-appversion` `external-drive-{nom}@…`. Aucune clé ni secret d'application n'intervient. L'acceptation effective par le serveur ne peut pas se lire dans `refs/` : le web précise que « the API rejects the ones that don't exist » (`refs/WebClients/packages/shared/lib/authentication/fork/validation.ts:74-78`). [S] À confirmer au premier essai réel.

### 8.4 Chemin par mot de passe dans la CLI ou le module ?

- `Auth.authViaPassword` existe (`auth.ts:38-100`) mais **aucune commande de la CLI publique ne l'appelle** ; `readPasswordLine` est exporté (`refs/sdk/cli/src/cli/index.ts:21`) sans être utilisé. [V, recherche sur tout `refs/sdk`]
- Cette méthode est incomplète : pas de 2FA, pas de `PasswordMode`, premier sel de la liste, pas de vérification humaine (`auth.ts:88-111`).
- Le module C# a `BeginAsync` + `ApplySecondFactorCodeAsync` + `ApplyDataPasswordAsync` (`ProtonApiSession.cs:94-158,269-292`), mais **ne vérifie pas `ServerProof`** (le champ n'est lu nulle part, `AuthenticationResponse.cs:20`). À ne pas imiter.
- Le module se décrit comme provisoire, « until the Account SDK is available » (`refs/sdk/incubating/account/README.md:5`).

---

## 9. Ce que la CLI stocke dans le trousseau

[V] `refs/sdk/cli/src/credentials/{constants.ts,interface.ts,credentials.ts,parseCredentials.ts,secretCredentialsStore.ts}`.

- Bibliothèque : `Bun.secrets` (`secretCredentialsStore.ts:14,28-32,37`) ; sous Linux, libsecret (`refs/sdk/cli/README.md:11-14`).
- Entrée unique : service `ch.proton.drive/drive-sdk-cli`, nom `auth-session` (`constants.ts:1-2`).
- Valeur : une chaîne JSON (`interface.ts:5-13`, `credentials.ts:100-110`) :

```json
{
  "cachePassword": "<base64 de 32 octets aléatoires, optionnel>",
  "userKeyPassword": "<mot de passe de clés>",
  "session": { "uid": "…", "accessToken": "…", "refreshToken": "…" },
  "telemetryEnabled": false
}
```

- **Le mot de passe de connexion n'est jamais stocké** ; le mot de passe de clés l'est.
- `cachePassword` chiffre les caches SQLite locaux (HKDF-SHA256 puis AES-256-GCM, `refs/sdk/cli/src/cache/crypto.ts:9-20`).
- Rien n'est écrit tant que session **et** mot de passe de clés ne sont pas tous deux présents (`credentials.ts:100-103`) ; relecture stricte (`parseCredentials.ts:9-21`).
- Autres magasins : `pass` (`ch.proton.drive/drive-sdk-cli/auth-session`) et `unsafe_file` (fichier `auth-session.json`, mode 0600, réservé aux tests) (`passCredentialsStore.ts:21-57`, `fileCredentialsStore.ts:9-31`).
- Le schéma libsecret exact produit par Bun (nom de schéma, attributs) n'est pas dans le dépôt. [?]

Comparaison : le module C# met en cache les phrases secrètes par ID de clé (`account:passphrase:{keyId}`) **et** les clés privées déverrouillées (`…/Caching/SessionSecretCache.cs:31-34`, `AccountSecretCache.cs:11,60-63`) ; le client Windows garde session et phrases secrètes dans des dépôts protégés (`refs/windows-drive/…/Configuration/ApiClientConfigurator.cs:142-148`).

---

## 10. Vérification humaine et autres obstacles

### 10.1 Code 9001

Réponse type : HTTP **422** [V] `refs/windows-drive/sync/cs/src/Proton.Drive.Shared/HumanVerification/HumanVerificationHandler.cs:17-47`, `refs/go-proton-api/hv.go:11-39` et `response_test.go:104-125`, `refs/WebClients/packages/shared/lib/api/helpers/humanVerification.ts:5-14`, `refs/proton-clients/project/mail/rust/api/mail-api-session/src/challenge.rs:10-17` :

```json
{
  "Code": 9001,
  "Error": "For security reasons, please complete CAPTCHA…",
  "Details": {
    "HumanVerificationToken": "<jeton de défi>",
    "HumanVerificationMethods": ["captcha", "email", "sms"],
    "Title": "…", "Description": "…", "Direct": 1,
    "WebUrl": "<URL de la page de vérification>", "ExpiresAt": 1790000000
  }
}
```

Les méthodes forment un ensemble ouvert (`captcha`, `email`, `sms`, `payment`, `invite`, `coupon`, `ownership-email`, `ownership-sms`) : les garder en chaînes.

### 10.2 Ce que font les clients de référence

Deux variantes légitimes, toutes deux dans du code officiel :

**A. Page de vérification hors du client, puis rejeu avec le jeton de défi** (go-proton-api, utilisé par Bridge) [V] `refs/go-proton-api/manager_auth.go:35-56,97-107`, `hv.go:17-23` :
1. extraire `Details` ;
2. faire résoudre le défi par l'utilisateur dans une page web ;
3. **recommencer la connexion** depuis `auth/v4/info` (la session SRP est consommée) et joindre à `POST /auth/v4` :
   - `x-pm-human-verification-token: <HumanVerificationToken>`
   - `x-pm-human-verification-token-type: <méthodes jointes par des virgules>`

L'URL à ouvrir : préférer `Details.WebUrl` (champ lu par le client mail Rust, `mail-api-session/src/verification/notifier.rs:31-37,68-79`). Des implémentations tierces construisent `https://verify.proton.me/?methods=<méthodes>&token=<jeton>` ; cette forme n'est pas dans le code officiel présent. [S]

**B. CAPTCHA embarqué, puis rejeu avec le jeton rendu par la page** (web, client Windows) [V] `refs/WebClients/packages/components/containers/api/humanVerification/Captcha.tsx:9-57`, `refs/windows-drive/src/Proton.Drive.App.Windows/Dialogs/HumanVerification/HumanVerifier.cs:51-53`, `CaptchaMessageTypes.cs:5-6`, `HumanVerificationHandler.cs:49-62` :
1. charger dans une vue web `{base}/core/v4/captcha?Token=<jeton>` (+ `ForceWebMessaging=1`) ;
2. la page poste des messages `pm_height` et `pm_captcha` ; ce dernier porte un nouveau `token` ;
3. rejouer la **même requête** avec `x-pm-human-verification-token-type: captcha` et `x-pm-human-verification-token: <token reçu>`.

Pour un démon et une CLI sans vue web, la variante A est la seule praticable. Un jeton refusé donne le code 12087 (`refs/go-proton-api/response.go:32`) : ne pas boucler.

- La vérification peut aussi viser une route authentifiée : go-proton-api prévoit `GetUserWithHV` sur `GET /core/v4/users` (`refs/go-proton-api/user.go:15-27`). En fonctionnement normal, le démon doit **s'arrêter et signaler** « action requise », jamais réessayer en boucle.
- Le module `account` du SDK et la CLI officielle ne traitent pas 9001 (aucune occurrence dans `refs/sdk/incubating/account` ni dans `refs/sdk/cli`). Le flux navigateur y échappe puisque la connexion a lieu dans le navigateur.

### 10.3 Vérification d'appareil (9002)

- Preuve de travail demandée par le serveur ; les solveurs officiels sont publiés (MIT) : `refs/proton-crypto-rs/proton-device-verification/src/{lib.rs,pow.rs}` (défis ECDLP et Argon2, limite de 10 s) et `refs/go-srp/challenge.go:33-127`.
- Résoudre honnêtement ce calcul est le protocole prévu, pas un contournement. Mais **le transport** (où arrive le défi, quel en-tête porte la solution) n'apparaît nulle part dans `refs/`. [?] Traiter 9002 comme une erreur bloquante explicite.

### 10.4 Autres obstacles

| Obstacle | Code / signal | Conduite |
|---|---|---|
| appversion absente / invalide / périmée | 5001 / 5002 / 5003 | bloquant ; ne plus rien envoyer (le web se verrouille, `withApiHandlers.ts:42-44,129-132`) |
| compte externe non pris en charge | 5098 / 5099 | message clair |
| client non autorisé à créer une session | 8004 | message clair ; essayer l'autre flux |
| compte supprimé / désactivé | 10002 / 10003 | bloquant |
| état restreint (2FA ou changement de mot de passe imposé) | 12100 | renvoyer vers le web |
| limitation de débit | 429 + `Retry-After` (défaut 10 s + aléa, `refs/go-proton-api/response.go:147-170`) | attendre ; jamais de rejeu automatique d'une authentification |
| impayé | `User.Delinquent` ≥ 3 (`…/Users/DelinquentState.cs:3-10`) | signaler |

Codes 5002, 5098, 5099, 8004, 12100 : `refs/proton-clients/project/mail/rust/api/mail-api-session/src/consts.rs:97-169`.

---

## 11. `x-pm-appversion`

### 11.1 Format

- Forme générale : `{clientID}@{version}` (`refs/WebClients/packages/shared/lib/fetch/headers.ts:21-24`).
- `clientID` = **deux ou trois segments séparés par des tirets** : plateforme, produit, section optionnelle ; d'où l'interdiction des tirets dans le nom (« e.g. sdkclijs not sdk-cli-js », `refs/sdk/cli/src/proton-drive.ts:7`).
- Pour un tiers [V] `refs/sdk/README.md:49-62` :

  `external-drive-{name}@{semver}-{channel}+{suffix}`

  - `{name}` : minuscules et tirets bas ;
  - `{semver}` : `majeur.mineur.correctif` ;
  - `{channel}` (optionnel) : `stable`, `beta` ou `alpha` ;
  - `+{suffix}` (optionnel) : métadonnée de construction.
  - Exemples : `external-drive-myapp@1.2.3-stable`, `external-drive-photo_backup@1.0.0-alpha+abc123f`.
- Réservés à Proton : `cli-drive` et `cli-drive-<distro>` (`refs/sdk/cli/README.md:39`), `windows-drive@…` (`ProtonDrive.config.json:4`).
- rclone applique la règle : `external-drive-rclone@X.Y.Z-stable` (`refs/rclone-protondrive.go:156-163,364-399`).

### 11.2 Ce que le serveur en fait

- Requête sans en-tête ou avec une version trop ancienne : refusée (400 + 5001 / 5003 dans le faux serveur, `refs/go-proton-api/server/router.go:170-186`).
- Identification pour le support et **blocage possible d'une version précise** ; usurper un client officiel est interdit (`refs/sdk/README.md:46`).
- L'identifiant client nomme la session dans la liste des sessions du compte (`ClientID`, `LocalizedClientName`, `api-auth-types.ts:663-674,1272-1275`). [S pour le lien avec l'en-tête]
- Les limites de débit s'appliquent par session et par utilisateur, identiques pour les tiers (`refs/sdk/README.md:40`).
- Obligation annexe : toute invite d'identifiants doit afficher « This is a third-party application not officially supported by Proton. » et le client ne doit utiliser aucun élément de marque Proton (`refs/sdk/README.md:66-71`).

---

## 12. Vecteurs de test

### 12.1 SRP

| Fichier | Lignes | Contenu | Rejouable hors Go ? |
|---|---|---|---|
| `refs/go-srp/srp_test.go` | 34-53 | modulus signé réel, éphémère serveur, preuves attendues | constantes oui |
| `refs/go-srp/srp_test.go` | 61-84 | lecture du message signé : valide, altéré, données en trop | oui |
| `refs/go-srp/srp_test.go` | 86-118 | `TestSRPauth` : v4, `jakubqa`, `abc123`, sel `yKlc5/CvObfoiw==` | **non** : le secret client vient de `math/rand` graine 42 (55-59) |
| `refs/go-srp/srp_test.go` | 180-255 | aller-retour client/serveur, mot de passe avec retours ligne et `ä` | à refaire |
| `refs/proton-crypto-rs/proton-srp/src/tests/srp.rs` | 32-165 | **11 vecteurs complets** (secret client, A, M1, M2) ; cas limites : sels à zéros, mot de passe > 72 caractères, espaces | oui |
| idem | 167-192 | 2 vecteurs issus de Go (secrets de 256 octets) | oui |
| idem | 211-238 | pilote : injection du secret via un champ `cfg(test)` | interne à la crate |
| idem | 254-286 | vérifieur attendu (`123`, sel `SzHkg+YYA/eN1A==`) | oui |
| `refs/proton-crypto-rs/proton-srp/tests/srp.rs` | 6-137 | appels et allers-retours par l'API publique | oui |
| `refs/proton-crypto-rs/proton-srp/src/tests/pgp_modulus.rs` | 3-24 | signature valide puis modulus altéré | oui |
| `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs` | 56-105 | `x` attendu pour v4 (3 cas) et v0–v3 | oui |
| `refs/dotnet-crypto/tests/data/srp/*` | — | jeu complet en fichiers (identifiant `Test`, sel `46YZLllCYrstog==`, modulus, vérifieur, secret serveur, éphémères, preuves) | oui |

Limite : les vecteurs à secret client fixé emploient un modulus **non signé** avec un vérifieur factice (`src/tests/srp.rs:6-16`), et l'injection du secret n'est pas publique (`core.rs:90-92,214-221`). Avec `proton-srp` en dépendance, on ne peut pas les rejouer par son API ; on s'appuie sur ses tests et on écrit un aller-retour contre son côté serveur.

### 12.2 Dérivation du mot de passe de clés

| Fichier | Lignes | Vecteur |
|---|---|---|
| `refs/proton-crypto-rs/proton-srp/tests/pmhash.rs` | 37-54 | `password` + `imK9IHsRcA2Zsv+yROZgbw==` → `$2y$10$gkI7GFqPa.0Xqt8wPMXeZuQ.Gd9rSsqE0xQ8Qcf0Q9ckInb4hIzOu` ; deux autres cas (mot de passe long avec retours ligne ; un seul caractère) |
| `refs/dotnet-crypto/tests/data/srp/password.txt` + `password_hashing_salt.b64` + `derived_password.txt` | — | mot de passe de 22 octets `Password\n密碼\n👍\r\n` (vérifié octet par octet), sel `JfLvsiBB+sw1BlhfsyNn3g==` → `$2y$10$HdJtqg//8quz/jfdqwLl1eaa5orjqwAkd28IBfgrlF5ofUaGEel9i` ; tests `refs/dotnet-crypto/tests/dotnet/Srp/SrpClientTest.cs:25-33` |
| `refs/go-srp/hash_test.go` | 30-60 | 10 vecteurs bcrypt (`test!!!`, sel déjà encodé) |
| `refs/go-srp/hash_test.go` | 62-117 | `TestMailboxPassword`, `TestHashPassword` : **vides** |
| `refs/proton-crypto-rs/proton-crypto-account/tests/keys.rs` | 54-78, 123-143 | bout en bout : clé verrouillée + sel `6bIzN4A8bOwmsiEuCPj74g==` + `password` → déverrouillage ; `password1` → échec |
| idem | 15-52, 95-121 | clé d'adresse avec `Token` + `Signature`, et clé d'adresse à l'ancien format |

Dans chaque cas, le mot de passe de clés est la sortie bcrypt privée de ses 29 premiers caractères.

### 12.3 Ce qui manque

- `refs/WebClients/packages/srp` **n'existe plus** à ce commit : le SRP est dans le paquet npm `@protontech/crypto`, absent de `refs/`. Aucun vecteur SRP dans WebClients. [V]
- `refs/sdk/incubating/account` : aucun vecteur SRP ; seulement `apiClient.test.ts:67-120` (déduplication du refresh).
- Charge de fork : uniquement des allers-retours (`signInWithAnotherDevicePush.test.ts:8-37`, `refs/proton-clients/…/mail-api-session/src/fork_payload.rs:62-107`), aucun chiffré figé. Format de la charge d'URL : `qrCodePayload.test.ts:4-31`.
- Preuve de travail : `refs/go-srp/challenge_test.go:9-43`, `refs/proton-crypto-rs/proton-device-verification/tests/pow.rs:6-34`.

### 12.4 Faux serveurs

- `refs/go-proton-api/server/` (MIT, Go) : `auth/v4`, `auth/v4/info`, `auth/v4/refresh`, sessions, `core/v4/users`, `addresses`, `keys/salts` (`router.go:32-152`). Pas de 2FA, pas de fork, pas de Drive. Non exécuté.
- `proton-srp` expose le **côté serveur** SRP (`ServerInteraction`, `refs/proton-crypto-rs/proton-srp/tests/srp.rs:98-137`, `examples/srp_round_trip.rs`) : de quoi écrire un faux serveur d'authentification en Rust.
- Astuce : servir le **modulus de test réellement signé** (`refs/go-srp/srp_test.go:40-52`) pour que la vérification de signature du client reste active dans les tests.

---

## 13. Reprise d'une session existante (format rclone / go-proton-api)

[V] `refs/rclone-protondrive.go:47-50,317-357`, `refs/Proton-API-Bridge/common/{config.go:38-43,user.go:60-79,127,keyring.go:22-75}`.

| Clé rclone | Sens | Usage |
|---|---|---|
| `client_uid` | `UID` | en-tête `x-pm-uid` |
| `client_access_token` | `AccessToken` | `Authorization: Bearer` |
| `client_refresh_token` | `RefreshToken` | `POST /auth/v4/refresh` |
| `client_salted_key_pass` | **base64 standard** des 31 octets du mot de passe de clés | décoder → phrase secrète des clés utilisateur |

Séquence :
1. Charger les quatre valeurs ; décoder `client_salted_key_pass` en 31 octets.
2. `GET /core/v4/users` et `GET /core/v4/addresses` avec les jetons.
3. Déverrouiller clés utilisateur puis clés d'adresse (§6).
4. **Ne pas appeler `keys/salts`** (route verrouillée).
5. À chaque refresh, réécrire immédiatement les jetons (rclone le fait par `authHandler`, `rclone-protondrive.go:354-357`).

---

## Recommandation pour un client tiers en Rust

**Briques** (toutes MIT) : `proton-srp` (`SRPAuth::with_pgp`, `generate_proofs`, `compare_server_proof`, `mailbox_password_hash`), `proton-crypto-account` (`Salts::salt_for_key`, `UserKeys::unlock`, `AddressKeys::unlock`), `proton-crypto-subtle` (AES-GCM de la charge de fork). Leur disponibilité sur crates.io et le choix du moteur OpenPGP relèvent de la note sur la crypto Rust.

**Ordre conseillé**

1. **Socle commun** : client HTTP avec en-têtes du §2, enveloppe d'erreurs typée (9001, 9002, 5003, 403 + `MissingScopes`), 401 → refresh unique → rejeu, persistance immédiate des jetons ; déverrouillage des clés à partir d'un mot de passe de clés (§6). Ce socle sert aux trois modes d'entrée.
2. **Reprise de session** (§13) : c'est le socle plus un chargeur ; il permet les essais sans mot de passe.
3. **Connexion par le navigateur** (§8) en premier flux interactif. Raisons : c'est le seul flux de la CLI officielle et celui que le code destine aux forks tiers ; le mot de passe ne traverse jamais notre processus ; TOTP, clés de sécurité, SSO, mode deux mots de passe et CAPTCHA sont gérés par `account.proton.me` ; environ une centaine de lignes au-dessus du socle. Il fonctionne sur une machine sans écran, l'URL pouvant être ouverte ailleurs.
4. **Connexion SRP par mot de passe** (§3 à §5) ensuite, comme second chemin : machine à états `mot de passe → (TOTP) → (second mot de passe) → sels → déverrouillage`, versions 3 et 4 seulement, 9001 traité par la variante A du §10.2, FIDO2 seul et SSO renvoyés vers le flux navigateur. Les deux flux ont des risques indépendants (acceptation de `external-drive` par le serveur pour l'un, vérification humaine pour l'autre) : en avoir deux double les chances au premier essai réel.

**Règles transversales**

- Stocker dans le Secret Service un seul secret JSON : `UID`, `AccessToken`, `RefreshToken`, mot de passe de clés (plus `UserID` et `Scopes`). C'est le choix de la CLI officielle ; le mot de passe de clés équivaut aux clés déverrouillées et survit à l'ajout de clés. Jamais le mot de passe de connexion.
- **Le démon est seul propriétaire de la session** ; la CLI passe par lui. Deux processus qui rafraîchissent le même jeton perdent la session.
- Vérifier `ServerProof` et la signature du modulus, sans option pour les désactiver.
- Aucune empreinte fabriquée, aucun rejeu automatique d'authentification, arrêt net sur 9001 en tâche de fond.
- Déconnexion : `DELETE /auth/v4` puis effacement local.
- Afficher la mention « application tierce non prise en charge par Proton » avant toute invite d'identifiants et avant d'ouvrir le navigateur.
- Vérifier la présence du scope `drive` après connexion.

---

## Incertitudes

1. **Acceptation serveur du flux navigateur pour `external-drive`** : prévue par le code publié, non vérifiable sans compte. Si le serveur refuse, l'erreur n'apparaît que dans le navigateur et le client expire au bout de 10 min.
2. **Scopes d'une session forkée** : présence de `drive`, absence probable de `locked`. Non vérifiable.
3. **Correspondance entre `x-pm-appversion` et `ChildClientID`** : la CLI envoie `external-drive-sdkclijs@…` avec `ChildClientID = external-drive` ; la règle serveur est inférée.
4. **Session reprise sous un autre appversion** : rien dans `refs/` ne dit si une session est liée à l'identifiant client qui l'a créée. Une session créée par rclone peut l'avoir été sous un autre identifiant que le nôtre ; un refus au refresh ferait perdre la session. Sonde sans risque : une requête authentifiée en lecture (par exemple `GET /auth/v4/scopes`) avec notre appversion **avant** tout refresh.
5. **Fenêtre de validité de `keys/salts`** après connexion (« x minutes ») : durée inconnue.
6. **Durée de vie** des jetons d'accès, des refresh tokens et des sessions inactives : inconnue.
7. **Nombre de tentatives** de mot de passe et de TOTP avant blocage : absent du code.
8. **URL de vérification humaine** : `Details.WebUrl` est attesté par le client mail Rust ; la forme `verify.proton.me/?methods=…&token=…` ne vient que d'implémentations tierces. L'équivalence « jeton de défi résolu dans le navigateur = jeton à renvoyer » repose sur go-proton-api.
9. **Transport de la vérification d'appareil (9002)** : introuvable.
10. **Statut HTTP exact** d'un mauvais mot de passe (8002) et des autres erreurs d'authentification : seuls les codes applicatifs sont sûrs.
11. **Normalisation du mot de passe** côté web et algorithme de repli de version : dans `@protontech/crypto`, absent de `refs/`.
12. **Session non authentifiée préalable** (`POST /auth/v4/sessions`) : faite par le client Windows, le web et muon, omise par go-proton-api et les modules du SDK. Son effet sur le déclenchement de la vérification humaine est inconnu.
13. **Schéma libsecret de `Bun.secrets`** : non visible ; sans incidence, notre schéma est libre.
14. **Troncature bcrypt à 72 octets** : un vecteur de `proton-srp` a un mot de passe de 76 caractères (`src/tests/srp.rs:108`) ; à rejouer si l'on n'utilise pas `proton-srp` tel quel.
15. **Changement de modèle cryptographique** annoncé pour fin 2026 / début 2027 (`refs/sdk/README.md:23-28`) : son effet sur les clés de compte n'est pas documenté.
