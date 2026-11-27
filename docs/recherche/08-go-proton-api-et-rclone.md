# 08 — go-proton-api (et son faux serveur), Proton-API-Bridge, backend rclone `protondrive`

- **Sujet** : ce que valent, pour notre client de synchronisation en Rust, (1) le faux serveur Proton en Go livré dans `go-proton-api/server`, (2) le client `go-proton-api` lui-même, (3) `Proton-API-Bridge`, (4) le backend `protondrive` de rclone, et (5) ce que tout cela nous apprend sur les vérifications du vrai serveur.
- **Date** : 2026-11-27 (sources web consultées dans la nuit du 27 au 28).
- **Commits étudiés** (chemins relatifs à `refs/`) :
  - `go-proton-api` `79fbe062` (2026-11-02) — amont Proton (équipe Bridge) ;
  - `Proton-API-Bridge` `4ab06a05` (2025-01-27) — dépôt d'origine `henrybear327` ;
  - clones ajoutés pour cette note :
    - `henrybear327-go-proton-api` `9ee38cb0` (branche `dev_2025_01_27`, 2025-01-27) : c'est le fork que `Proton-API-Bridge` compile réellement (`Proton-API-Bridge/go.mod:40`) ;
    - `rclone-go-proton-api` `4e6ddcf7` (2026-08-01) et `rclone-Proton-API-Bridge` `9d772d08` (2026-08-01) : les forks maintenus par rclone depuis janvier 2026 ;
    - `rclone-protondrive.go` : `backend/protondrive/protondrive.go` de rclone `master` (dernier commit du répertoire : 2026-08-29) ;
  - base de comparaison : `sdk` (SDK officiel Proton Drive), `go-srp`, `gopenpgp`, `WebClients`.
- **Légende** : **[V]** vérifié dans le code (chemin:ligne) ; **[R]** rapporté par un tiers (forum, issue, changelog) et non vérifié par moi ; **[S]** supposé ou déduit.
- `git log` m'était refusé : les dates de commits viennent des flux `commits/….atom` de GitHub et de `.git/packed-refs`. Rien n'a été compilé ni exécuté.

## 0. L'essentiel

1. **Le faux serveur Go n'a aucune route Drive.** Il couvre l'authentification SRP, les sessions, les utilisateurs, adresses, clés et sels, les événements `core/v4`, et tout le Mail. `grep -i drive` sur `go-proton-api/server/` : zéro résultat **[V]**. Il peut servir d'oracle indépendant pour « login SRP + déverrouillage des clés », et pour rien d'autre.
2. **Il n'est pas fidèle sur la forme.** Pas de `"Code": 1000` dans les réponses, 401 sans corps pour un mauvais mot de passe, pas de 2FA, pas de vérification humaine, pas de scopes, clés RSA 2048, même sel pour SRP et pour les clés. Un client strict (le SDK officiel l'est) ne fonctionne pas contre lui sans adaptation (§1.9).
3. **Le code Drive de `go-proton-api` amont est figé depuis février 2023** et n'appelle que les routes `/drive/shares/{shareID}/…`, marquées `@deprecated` dans les types du SDK. Rien à en tirer pour le protocole actuel ; beaucoup à en tirer pour la mécanique HTTP (§2.1).
4. **`henrybear327/Proton-API-Bridge` est abandonné** (dernier commit 2025-01-27). **rclone a forké les deux bibliothèques le 2026-01-27** et les maintient activement ; le backend est repassé de « déprécié » à T4 en mai 2026 **[R]**.
5. **rclone ne fonctionne en 2026 que grâce à une exemption côté serveur.** Il n'envoie toujours pas le jeton de vérification de bloc (`rclone-go-proton-api/block_types.go:26-31` **[V]**) ; un ingénieur Proton a écrit que ce contrôle est obligatoire depuis début 2024 et que rclone en est exempté « temporairement » **[R]**. Notre client, avec son propre `x-pm-appversion`, ne doit compter sur aucune exemption.
6. **Proton a publié ses règles pour les clients tiers sur le forum rclone** (fil 53609, mars à septembre 2026) : format de `x-pm-appversion`, hôte `drive-api.proton.me`, sondage des événements au plus toutes les 30 s, suppression des routes `/drive/shares/{shareID}/…` sous 6 à 12 mois à compter du 2026-09-16, et format cryptographique des nouveaux fichiers (§4.2).
7. **Deux changements cassants sont annoncés** : depuis juin 2026 tous les clients officiels créent les fichiers avec un paquet de clé de contenu PKESK v6 et des blocs SEIPDv2 AES-GCM, et une révision au mauvais format est rejetée ; un nouveau modèle cryptographique « surtout symétrique » doit suivre, déjà visible dans les types du SDK (`CommitRevisionCryptoV2Dto`, routes `/drive/v3/…`) **[V]**.
8. **Un nouvel identifiant de client peut déclencher un CAPTCHA dès la connexion** (code 9001) : c'est arrivé à rclone quand il a changé d'identifiant en mai 2026 **[R]**. Risque direct pour le premier essai réel.

## 1. Le faux serveur `go-proton-api/server/`

### 1.1 Structure

- `server.Server` enveloppe un routeur gin, un `httptest.Server` et un `backend.Backend` en mémoire (`go-proton-api/server/server.go:26-64`).
- Le backend est un jeu de maps protégé par un `sync.RWMutex` : comptes, messages, pièces jointes, labels, mises à jour (événements), sessions SRP en cours (`server/backend/backend.go:22-55`).
- Middlewares appliqués à toutes les routes, dans l'ordre : recovery (500 JSON `{Code, Error, Details}`), logger gin, `logCalls`, `handleOffline`, puis `requireValidAppVersion`, `setSessionCookie`, `applyStatusHooks`, `applyRateLimit` (`server/server_builder.go:62-68` et `98-103`, `server/router.go:21-27`).
- Les routes authentifiées exigent `x-pm-uid` et `Authorization: Bearer <jeton>` ; à défaut, 401 sans corps (`server/router.go:292-316`).

### 1.2 Routes implémentées (liste complète, `server/router.go`)

| Groupe | Routes | Auth | Lignes |
|---|---|---|---|
| Drapeaux | `GET /feature/v2/frontend` | non | 30 |
| `core/v4` | `GET /domains/available` ; `POST /reports/bug`, `POST /reports/bug/attachments` | non | 35-41 |
| `core/v4` | `GET /users` | oui | 47 |
| `core/v4` | `GET /addresses`, `GET /addresses/:id`, `DELETE /addresses/:id`, `PUT /addresses/:id/enable`, `PUT /addresses/:id/disable`, `PUT /addresses/order` | oui | 51-56 |
| `core/v4` | `GET/POST /labels`, `PUT/DELETE /labels/:id` | oui | 60-63 |
| `core/v4` | `GET /keys?Email=…` (clés publiques), `GET /keys/salts` | oui | 67-68 |
| `core/v4` | `GET /events/latest`, `GET /events/:eventID` | oui | 72-73 |
| `core/v4` | `GET /settings`, `PUT /settings/telemetry`, `PUT /settings/crashreports` | oui | 76-78 |
| `mail/v4` | réglages, messages (liste, import, brouillons, envoi, labels, lu/non lu, suppression, comptage), pièces jointes | oui | 84-115 |
| `contacts/v4` | `GET`, `POST`, `GET/PUT /:id`, `GET /emails` | oui | 118-124 |
| `data/v1` | `POST /stats`, `POST /stats/multiple`, `POST /metrics` | oui | 127-134 |
| `auth/v4` | `POST ""` (login), `POST /info`, `POST /refresh` | non | 138-140 |
| `auth/v4` | `DELETE ""` (logout), `GET/DELETE /sessions`, `DELETE /sessions/:uid` | oui | 144-149 |
| Tests | `GET /tests/ping` | non | 156 |
| Quark | `GET /internal/quark/:command` (création de comptes par HTTP, voir §1.5) | non | 161 |
| Proxy | `ANY /proxy/*path` vers `proxyOrigin` | non | 166 |

Absents : tout `/drive/…`, `POST /auth/v4/2fa`, `GET /auth/v4/modulus`, `GET /core/v4/keys/all`, `GET /core/v5/events/…` (celui que le SDK appelle, `sdk/client/js/src/internal/events/apiService.ts:45`), tout ce qui touche aux abonnements.

Attention à `/proxy` : son origine par défaut est `proton.DefaultHostURL`, c'est-à-dire `https://mail.proton.me/api` (`server/server_builder.go:43`, `manager_builder.go:13`). L'appeler revient à contacter la vraie API. Nos tests ne doivent jamais utiliser `GetProxyURL()`.

### 1.3 Émulation de SRP

- **Création du compte** (`server/backend/backend.go:123-156`) : sel aléatoire de 16 octets ; `srp.NewAuthForVerifier(password, modulus, salt)` puis `GenerateVerifier(2048)` ; le compte stocke `salt` et `verifier` en clair (`server/backend/account.go:22-23`).
- **Module** : `modulus.asc` et `modulus.sig` sont embarqués et recombinés en message signé en clair (`server/backend/modulus.go:9-24`). `srp.NewServerFromSigned` vérifie cette signature contre la clé publique de module codée en dur dans go-srp (`go-srp/server.go:89-100`, `go-srp/srp.go:66-89`). C'est donc un vrai module signé par Proton : notre client peut garder sa vérification de signature de production activée pendant le test.
- **`POST /auth/v4/info`** (`server/auth.go:14-31`, `server/backend/api_auth.go:12-40`) : crée un `srp.Server`, appelle `GenerateChallenge()`, range le serveur SRP dans `b.srp[session]` sous un UUID, et répond `{Version: 4, Modulus, ServerEphemeral, Salt, SRPSession}`. Utilisateur inconnu : 401 sans corps.
- **`POST /auth/v4`** (`server/auth.go:33-62`, `api_auth.go:42-65`) : retrouve la session SRP, la supprime (usage unique), appelle `server.VerifyProofs(clientEphemeral, clientProof)` ; en cas d'échec, 401 sans corps ; en cas de succès, renvoie `ServerProof` en base64 avec `UID`, `AccessToken`, `RefreshToken` (trois UUID), `UserID`, `PasswordMode: 1` (`server/backend/types.go:54-65`).
- La preuve serveur est calculée par go-srp : `expandHash(A ‖ M1 ‖ K)` (`go-srp/server.go:187-191`).
- `Version: 4` fait prendre au client la branche bcrypt avec `sel ‖ "proton"` (`go-srp/hash.go:86-118`). Le nom d'utilisateur n'entre pas dans le hachage.
- La recherche du compte se fait sur `acc.username` exact (`server/backend/backend.go:636-644`) : il faut se connecter avec `alice`, pas avec `alice@proton.local`.

### 1.4 Sessions, refresh, 2FA

- Durée de vie du jeton d'accès : une heure par défaut (`server/server_builder.go:53`), réglable par `Server.SetAuthLife` (`server/server.go:232-234`).
- À l'expiration, `withAccAuth` remplace la session par une session sans jeton d'accès mais avec le même jeton de refresh ; la requête reçoit 401 (`server/backend/backend.go:656-671`).
- **`POST /auth/v4/refresh`** ne lit que `UID` et `RefreshToken` ; il émet un nouveau couple de jetons sous le même `UID` (rotation), et répond 422 sans corps si le jeton de refresh est faux ou la session inconnue (`server/auth.go:64-80`, `api_auth.go:67-88`).
- `Server.RevokeUser(userID)` supprime toutes les sessions : 401 puis refresh en 422, ce qui déclenche le « deauth » du client Go (`server/server.go:244-257`, test `auth_test.go:147-189`).
- **Pas de 2FA** : aucune route `/auth/v4/2fa`, et `toAuth` ne remplit ni `2FA` ni `Scope` (`server/backend/types.go:54-65`). **Pas de mode deux mots de passe**, **pas de vérification humaine** (le code 9001 n'apparaît nulle part dans `server/`).

### 1.5 Comptes et clés

- `Server.CreateUser(username, password)` crée le compte puis une adresse `username@<domaine>` avec sa clé (`server/server.go:109-121`). Domaine par défaut : `proton.local` (`server/server_builder.go:41`).
- **Clé utilisateur** : `GenerateKey(username, username, passphrase, "rsa", 2048)`, où `GenerateKey` est `helper.GenerateKey` de gopenpgp v2 (`server/backend/crypto.go:9`, `backend.go:145`). La phrase de passe est constituée des 31 derniers octets de `srp.MailboxPassword(password, salt)`, soit bcrypt (`server/backend/crypto.go:11-18`), exactement le calcul client de `Salts.SaltForKey` (`salt_types.go:17-37`).
- **Clé d'adresse** : jeton aléatoire de 32 octets bruts (`crypto.RandomToken(32)`, `gopenpgp/crypto/sessionkey.go:99-106`), clé RSA 2048 verrouillée par ce jeton, jeton chiffré vers la clé utilisateur et signé en détaché par elle ; le tout exposé dans `Token` et `Signature` (`server/backend/backend.go:300-336`, `crypto.go:20-42`, `address.go:33-52`).
- `GET /core/v4/keys/salts` renvoie, pour chaque clé utilisateur, le sel du compte, c'est-à-dire le même que celui de SRP (`server/backend/api.go:49-60`).
- Variante rapide réservée aux tests Go : `backend.GenerateKey = backend.FastGenerateKey` réutilise une unique clé RSA 1024 pour tout (`server/backend/crypto_fast.go:7-25`, `server/init_test.go:5-7`). À éviter pour nous : RSA 1024 est refusé par les politiques par défaut de plusieurs bibliothèques OpenPGP **[S]**.
- Autre voie de création, par HTTP et sans authentification : `GET /internal/quark/user:create?strInput=--name alice --password secret --gen-keys rsa2048` (`server/quark.go:14-51`, `server/backend/quark.go:50-93`). `strInput` est découpé sur les espaces, donc pas de mot de passe contenant une espace. L'en-tête `x-pm-appversion` reste exigé.

### 1.6 Limites de débit et fautes injectables

| Mécanisme | API | Effet | Référence |
|---|---|---|---|
| Limite de débit | `server.WithRateLimit(limit, window)` | compteur global (ni par route ni par compte) ; au-delà, 429 sans corps avec `Retry-After: <secondes>` | `server/rate_limit.go:39-55`, `router.go:226-237` |
| Idem, autre statut | `server.WithRateLimitAndCustomStatusCode(limit, window, code)` | par exemple 503 | `server/server_builder.go:196-202` |
| Statut arbitraire | `Server.AddStatusHook(func(*http.Request) (int, bool))` | réponse `{Code: 2001, Error: "Request failed with status N"}` avec le statut choisi | `server/router.go:208-224`, test `server_test.go:2072-2094` |
| API indisponible | `Server.SetOffline(true)` | 503 sur toutes les routes | `server/router.go:283-290` |
| Expiration des jetons | `Server.SetAuthLife(d)` | 401 au-delà de `d` | `server/server.go:232-234` |
| Révocation | `Server.RevokeUser(userID)` | sessions supprimées | `server/server.go:244-257` |
| Mise à jour forcée | `Server.SetMinAppVersion(v)` | 400, code 5003 | `server/router.go:170-186` |
| Fautes réseau | `server.WithListener(proton.NewListener(l, proton.NewHangConn))` ou `NewDropConn` | connexions qui pendent ou tombent | `netctl.go:17-120`, test `response_test.go:18-40` |
| Espion | `Server.AddCallWatcher(fn, paths...)` | reçoit chaque appel avec corps de requête et de réponse | `server/router.go:239-281`, `call.go:9-22` |

### 1.7 `x-pm-appversion`

- En-tête absent : 400 avec `{Code: 5001, Error: "Missing x-pm-appversion header"}` (`server/router.go:170-178`).
- Si une version minimale est fixée, le serveur attend la forme `nom_semver` (découpage sur `_`) et répond 400, code 5003, en dessous du minimum (`server/router.go:318-339`, test `server_test.go:952-982`). Ce format n'est pas celui de la production (`client@semver-canal`).
- Par défaut aucune version minimale : n'importe quelle valeur non vide passe, donc `external-drive-…@…` aussi.

### 1.8 Démarrage, et `main.go` pour un client Rust

- `server.New(opts...)` démarre immédiatement un `httptest.Server` (`server/server.go:66-74`, `server_builder.go:48-108`).
- Par défaut : écoute sur `127.0.0.1:0` (port libre) **en TLS** avec le certificat auto-signé de `httptest` (`server_builder.go:40`, `70-96`). `server.WithTLS(false)` donne du HTTP clair ; `server.WithListener(l)` fixe l'adresse.
- `Server.GetHostURL()` renvoie la racine de l'API, par exemple `http://127.0.0.1:41873`, sans préfixe `/api` (`server/server.go:77-79`).
- Proton fournit déjà un binaire, `server/cmd/server/main.go`, qui lance le faux serveur et l'expose à un service gRPC de contrôle (`GetInfo`, `CreateUser`, `RevokeUser`, `CreateAddress`, `RemoveAddress`, `CreateLabel` ; `server/proto/server.proto:10-22`). Le piloter depuis Rust imposerait un client gRPC : un `main.go` maison est plus simple.

Esquisse, d'après l'API publique du paquet (non compilée) :

```go
// tools/fake-proton/main.go — module à nous, hors de refs/
package main

import (
	"encoding/json"
	"flag"
	"log"
	"net"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/ProtonMail/go-proton-api/server"
)

func main() {
	listen := flag.String("listen", "127.0.0.1:0", "adresse d'écoute (port 0 = port libre)")
	username := flag.String("user", "alice", "nom d'utilisateur (le login se fait par nom, pas par e-mail)")
	password := flag.String("password", "mot-de-passe-de-test", "mot de passe du compte de test")
	authLife := flag.Duration("auth-life", time.Hour, "durée de validité du jeton d'accès")
	rateLimit := flag.Int("rate-limit", 0, "si > 0 : nombre de requêtes par fenêtre avant 429")
	rateWindow := flag.Duration("rate-window", time.Second, "fenêtre du limiteur")
	flag.Parse()

	l, err := net.Listen("tcp", *listen)
	if err != nil {
		log.Fatalf("listen: %v", err)
	}

	opts := []server.Option{
		server.WithTLS(false),        // HTTP clair : pas de certificat httptest à faire accepter
		server.WithListener(l),
		server.WithLogger(os.Stderr), // stdout est réservé à la ligne JSON ci-dessous
	}
	if *rateLimit > 0 {
		opts = append(opts, server.WithRateLimit(*rateLimit, *rateWindow))
	}

	s := server.New(opts...)
	defer s.Close()
	s.SetAuthLife(*authLife)

	userID, addrID, err := s.CreateUser(*username, []byte(*password))
	if err != nil {
		log.Fatalf("create user: %v", err)
	}
	keyIDs, err := s.GetUserKeyIDs(userID)
	if err != nil {
		log.Fatalf("user keys: %v", err)
	}

	if err := json.NewEncoder(os.Stdout).Encode(map[string]any{
		"HostURL":    s.GetHostURL(),
		"Domain":     s.GetDomain(),
		"Username":   *username,
		"Password":   *password,
		"Email":      *username + "@" + s.GetDomain(),
		"UserID":     userID,
		"AddressID":  addrID,
		"UserKeyIDs": keyIDs,
	}); err != nil {
		log.Fatalf("stdout: %v", err)
	}

	sig := make(chan os.Signal, 1)
	signal.Notify(sig, syscall.SIGINT, syscall.SIGTERM)
	<-sig
}
```

Toutes les fonctions utilisées existent avec ces signatures : `server.New`, `WithTLS`, `WithListener`, `WithLogger`, `WithRateLimit` (`server/server_builder.go:116-256`), `SetAuthLife`, `CreateUser`, `GetUserKeyIDs`, `GetHostURL`, `GetDomain`, `Close` (`server/server.go`).

`go.mod` du module d'aide :

```
module fake-proton

go 1.26.1

require github.com/ProtonMail/go-proton-api v0.4.1-0.20261102101905-79fbe0626d9b

replace github.com/go-resty/resty/v2 => github.com/ProtonMail/resty/v2 v2.0.0-20250929142426-e3dc6308c80b
```

- La pseudo-version est indicative : la faire résoudre par `go get github.com/ProtonMail/go-proton-api@79fbe0626d9b737a5a2b447e1f66e4bee4717763`.
- **La directive `replace` est indispensable.** Celle de go-proton-api (`go-proton-api/go.mod:76`) ne s'applique pas aux modules qui le consomment, or le paquet racine utilise `resty.MultiPartStream` et `resty.NewByteMultipartStream` (`block.go:35`, `attachment.go:59`), qui n'existent que dans le fork ProtonMail de resty. Vérifié sur les sources : absents de `go-resty/resty` v2.17.2 `request.go`, présents dans `ProtonMail/resty@e3dc6308c80b` `request.go:394-428`.
- Go ≥ 1.26 requis (`go.mod:3`, usage de `errors.AsType` dans `manager.go:103`) ; Go 1.27 convient.

**Dépendances tirées** : `go-proton-api/go.mod` déclare 21 modules directs et 42 indirects. Les plus lourds : gin v1.12.0 (qui amène sonic, quic-go et, indirectement, le pilote MongoDB), `ProtonMail/gluon`, `go-crypto` v1.5.2-proton, `gopenpgp/v2` v2.11.1-proton, `go-srp` v0.0.7, `ProtonMail/bcrypt`, resty (fork), logrus, goquery. grpc et protobuf ne servent qu'à `server/cmd` et `server/proto`. Le premier `go build` a donc besoin du réseau (proxy de modules Go).

**Côté Rust** : lancer le binaire, lire la première ligne de stdout (JSON), pointer le client sur `HostURL`, tuer le processus à la fin du test. Pour piloter `SetOffline`, `RevokeUser` ou `AddStatusHook` en cours de test, le plus simple est d'ajouter au `main.go` une boucle de commandes lues sur stdin.

### 1.9 Écarts de fidélité : pièges pour un client Rust

| Écart du faux serveur Go | Conséquence | Référence |
|---|---|---|
| Aucune réponse de succès ne contient `"Code": 1000` | un client qui exige `Code` (le SDK le fait : `sdk/client/js/src/internal/apiService/apiService.ts:200`) échoue | `server/users.go:17-19`, `server/auth.go:29,60,78` |
| Mauvais mot de passe : 401 sans corps | la production répond 422 avec `Code=8002` **[R]** (journal de l'issue rclone #9207) | `server/auth.go:53-58` |
| Refresh invalide : 422 sans corps | la production répond 400 avec `Code=10013` **[R]** (issue rclone #9880) | `server/auth.go:72-76` |
| Limite de débit : 429 sans corps | la production joint `Code=2011` et un message **[R]** (issue #9880) | `server/router.go:232-235` |
| Sel SRP = sel de clé | une confusion entre les deux sels passe inaperçue | `server/backend/api.go:49-60` |
| Jeton de clé d'adresse = 32 octets binaires | plus strict que la production, où le jeton est une chaîne hexadécimale **[S]** : il faut traiter le jeton déchiffré comme des octets | `server/backend/backend.go:301` |
| `Token` et `Signature` valent `""` (et non `null`) sur les clés utilisateur | à traiter comme « absent », ce que fait le client Go | `keyring.go:183` |
| `Flags` des clés à 0 | un client qui filtre sur les drapeaux (3 en production **[S]**) rejette tout | `server/backend/account.go:63-68`, `address.go:44-51` |
| Clés RSA 2048 uniquement | ne teste ni Curve25519 ni les clés v6 ou post-quantiques | `server/backend/quark.go:76` (TODO) |
| `Auth` sans `Scope`, `2FA`, `ExpiresIn`, `TokenType` | ces champs doivent être facultatifs chez nous | `server/backend/types.go:54-65` |
| `/keys/salts` toujours accessible | la production le refuse hors de la fenêtre qui suit le login par mot de passe (§5.1) | `server/keys.go:25-37` |
| Login par nom d'utilisateur seulement | pas de login par e-mail | `server/backend/backend.go:636-644` |
| Événements `core/v4` seulement | pas de `core/v5`, pas d'événements Drive | `server/router.go:71-74` |
| Cookie `Session-Id` marqué `Secure` même en HTTP | sans effet pratique | `server/router.go:200-204` |

Pour garder notre client strict sur `Code`, deux options : accepter « 2xx sans `Code` » uniquement dans le profil de test, ou placer dans le `main.go` un petit proxy inverse (`httputil.ReverseProxy` avec `ModifyResponse`) qui ajoute `"Code": 1000` aux réponses JSON 2xx. La seconde garde le client inchangé.

### 1.10 Verdict

Oui, on peut écrire ce `main.go` et y connecter un client Rust pour le login SRP et le déverrouillage des clés. L'intérêt est réel : le serveur SRP est celui de Proton (go-srp), le module est signé par la vraie clé, les clés sont produites par gopenpgp. Je recommande un seul test d'intégration de ce type, marqué comme dépendant de Go et du réseau, en complément des vecteurs de test. Tout le reste (Drive, 2FA, vérification humaine, scopes, formats d'erreur) doit vivre dans notre faux serveur Rust.

## 2. Le client `go-proton-api`

### 2.1 Conception utile à imiter

- **Deux niveaux** : un `Manager` partagé (client HTTP, hôte, version d'application, hooks, observateurs) et un `Client` par session portant `uid`, `acc`, `ref` sous `sync.RWMutex` (`manager.go:13-25`, `client.go:25-41`).
- **En-têtes** : `x-pm-appversion` sur toute requête (`manager_builder.go:75-78`) ; `x-pm-uid` et `Authorization: Bearer` par session (`client.go:157-172`).
- **Erreurs API** : `APIError{Status, Code, Message (JSON "Error"), Details}` où `Details` est conservé en JSON brut car sa forme dépend de la route (`response.go:35-51`, `244-251`). Si le corps n'est pas décodable, une `APIError` de code 0 est fabriquée à partir du statut HTTP (`response.go:113-127`). L'erreur finale inclut méthode et route (`response.go:129-132`).
- **Codes connus** : 1000, 1001, 2001, 5001, 5003, 6003, 8002, 9001, 10004, 10013, 12087 (`response.go:21-33`).
- **Gestionnaires par code** : `Manager.AddErrorHandler(code, fn)`, utilisé pour la mise à jour forcée (`manager.go:52-54`, `64-78`).
- **429 et 503** : nouvelle tentative, attente lue dans `Retry-After` (secondes), 10 s à défaut, plus 0 à 9 s de gigue (`response.go:147-174`). Trois tentatives, attente plafonnée à une minute (`manager_builder.go:39`, `88-93`). Nouvelle tentative aussi sur échec de connexion et sur connexion coupée (`response.go:176-186`).
- **401** : un refresh puis une seule relance de la requête (`client.go:142-151`).
- **Classement des échecs de refresh** (`client.go:183-203`) : 400 et 422 valent déconnexion définitive, avec appel unique des `deauthHandlers` (`sync.Once`) ; 409, 429, 500 et 503 sont des pannes serveur, sans déconnexion. À reprendre tel quel.
- **Persistance des jetons** : `AddAuthHandler` est appelé après chaque refresh réussi avec le nouveau couple de jetons (`client.go:205-210`). Chez nous : écriture immédiate dans le trousseau.
- **État du réseau** : « down » quand aucune réponse HTTP n'est reçue ou sur `net.OpError`, « up » dès qu'une réponse arrive, même un 5xx (`manager.go:80-142`) ; `Ping` sur `GET /tests/ping` (`manager_ping.go:5-15`). Le test `server_test.go:97-125` fixe la sémantique : API en panne mais joignable = réseau « up ».
- **Heure serveur** : l'en-tête `Date` de chaque réponse alimente l'horloge OpenPGP (`response.go:135-144`). Sans cela, une horloge locale décalée fait échouer des vérifications de signature.
- **Vérification humaine** : `APIError.IsHVError()` (code 9001), `GetHVDetails()` lit `Details.HumanVerificationMethods` et `Details.HumanVerificationToken`, et la requête est rejouée avec `x-pm-human-verification-token` et `x-pm-human-verification-token-type` (`hv.go:12-39`, `manager_auth.go:35-56`, `140-141`). `GET /core/v4/captcha?Token=…&ForceWebMessaging=1` renvoie la page du CAPTCHA (`manager_user.go:8`).
- **Login** : `AuthInfo`, preuves SRP, `POST /auth/v4`, comparaison de `ServerProof` avec la preuve attendue, erreur `ErrInvalidProof` sinon (`manager_auth.go:35-73`). 2FA : `Auth.TwoFA.Enabled` est un masque de bits (1 = TOTP, 2 = FIDO2) puis `POST /auth/v4/2fa {TwoFactorCode}` (`manager_auth_types.go:74-80`, `auth.go:9-13`). `PasswordMode` : 1 ou 2 (`manager_auth_types.go:82-87`).
- **Déverrouillage** : clé utilisateur avec la phrase de passe salée ; clé d'adresse en déchiffrant `Token` avec le trousseau utilisateur et en vérifiant `Signature` ; si `Token` ou `Signature` est vide, repli sur la phrase de passe (`keyring.go:180-221`, `unlock.go:12-41`).
- **Événements** : sondage à période plus gigue, agrégation des pages `More` dans la limite de 50 (`event.go:25-102`, `ticker.go:17-62`).
- **Outils de test** : `NetCtl` et `Listener` simulent coupures et blocages (`netctl.go`).

### 2.2 À ne pas imiter

- **Refresh non mutualisé** : chaque requête en 401 lance son propre refresh, sérialisé par le verrou mais sans vérifier qu'un autre vient d'aboutir (`client.go:174-213`). Avec des jetons de refresh à usage unique, c'est fragile ; il faut un refresh unique partagé (« single flight »).
- **Deux sessions issues du même jeton de refresh** se déconnectent mutuellement : c'est l'issue rclone #9880 **[R]**. Une session par compte dans le démon, refresh sérialisé.
- **Plafond d'une minute et trois tentatives** : inadapté à un démon face à un `Retry-After` d'une heure (rapporté dans #9880). Il faut respecter `Retry-After` intégralement et suspendre la file. Le plafonnement de `Retry-After` par `SetRetryMaxWaitTime` est un comportement de resty que je cite de mémoire **[S]**.
- **`updateTime` échoue si l'en-tête `Date` manque** (`response.go:136-139`).
- **`Keys.Primary()` panique** en l'absence de clé primaire (`keyring.go:126-134`).

### 2.3 Couverture Drive en amont, comparée au SDK

Le code Drive amont date de trois commits de février 2023 (`link_file.go` : 2023-02-13 au 2023-02-27 ; `event_drive.go` : 2023-02-16 et 2023-02-27, d'après les flux atom). Le dépôt reste actif pour Bridge (tickets `BRIDGE-…` jusqu'au 2026-11-02), pas pour Drive.

| Méthode amont | Route appelée | Référence | État d'après le SDK |
|---|---|---|---|
| `ListVolumes`, `GetVolume` | `GET /drive/volumes`, `GET /drive/volumes/{id}` | `volume.go:9-35` | `GET drive/volumes/{id}` encore utilisé (`sdk/…/shares/apiService.ts:53`) ; le point d'entrée du SDK est `GET drive/v2/shares/my-files` (`:36`) |
| `ListShares`, `GetShare` | `GET /drive/shares[?ShowAll=1]`, `GET /drive/shares/{id}` | `share.go:9-39` | `GET drive/shares/{id}` encore utilisé (`shares/apiService.ts:60`) |
| `GetLink` | `GET /drive/shares/{s}/links/{l}` | `link.go:9-21` | `@deprecated` (`driveTypes.ts:787-792`) ; SDK : `POST drive/v2/volumes/{v}/links` par lots de 100 (`nodes/apiService.ts:32`, `689-695`) |
| `CreateFile` | `POST /drive/shares/{s}/files` | `link.go:23-35` | `@deprecated` (`driveTypes.ts:1102-1106`) ; SDK : `POST drive/v2/volumes/{v}/files` avec `ClientUID` et `IntendedUploadSize` (`upload/apiService.ts:113-129`) |
| `CreateFolder` | `POST /drive/shares/{s}/folders` | `link.go:37-49` | `@deprecated` (`driveTypes.ts:544-549`) ; SDK : `POST drive/v2/volumes/{v}/folders` |
| `ListChildren` | `GET /drive/shares/{s}/folders/{l}/children?Page&PageSize=150&ShowAll` | `link_folder.go:12-41` | `@deprecated` (`driveTypes.ts:604-609`) ; SDK : `GET drive/v2/volumes/{v}/folders/{l}/children?AnchorID=…` qui ne renvoie que des identifiants (`nodes/apiService.ts:287-317`) |
| `TrashChildren` | `POST …/folders/{l}/trash_multiple` | `link_folder.go:43-72` | `@deprecated` ; SDK : `POST drive/v2/volumes/{v}/trash_multiple` |
| `DeleteChildren` | `POST …/folders/{l}/delete_multiple` | `link_folder.go:74-103` | `@deprecated`, « Can only be done for draft links » (`driveTypes.ts:585-590`) ; SDK : `POST drive/v2/volumes/{v}/delete_multiple` |
| `ListRevisions`, `GetRevision` | `GET /drive/shares/{s}/files/{l}/revisions[/{r}?FromBlockIndex&PageSize]` | `link_file.go:11-49` | `@deprecated` ; SDK : mêmes paramètres sous `drive/v2/volumes/…`, pages de 20 blocs (`download/apiService.ts:7`, `41-44`) |
| `UpdateRevision` | `PUT …/revisions/{r}` avec `{BlockList, State, ManifestSignature, SignatureAddress}` | `link_file.go:51-55`, `link_file_types.go:25-30` | `BlockList` et `State` sont « Ignored entirely by API » (`driveTypes.ts:4961-4977`) ; le type amont n'a pas de `XAttr`, donc ni taille, ni date, ni empreinte |
| `RequestBlockUpload` | `POST /drive/blocks` avec `{AddressID, ShareID, LinkID, RevisionID, BlockList[{Index, Size, EncSignature, Hash}]}` | `block.go:21-33`, `block_types.go:17-31` | route actuelle, mais `ShareID`, `Size` et `Hash` sont dépréciés et il manque `VolumeID` et `Verifier.Token` (`driveTypes.ts:5229-5304`, `upload/apiService.ts:225-240`) |
| `GetBlock`, `UploadBlock` | URL de stockage, en-tête `pm-storage-token`, champ multipart `Block` | `block.go:10-19`, `35-42` | inchangé (`apiService/apiService.ts:241-253`, `upload/apiService.ts:308-309`) |
| `GetLatestVolumeEventID` | `GET /drive/volumes/{v}/events/latest` | `event_drive.go:9-21` | actuel (`events/apiService.ts:74-76`) |
| `GetVolumeEvent` | `GET /drive/volumes/{v}/events/{id}` | `event_drive.go:77-91` | SDK : `GET drive/v2/volumes/{v}/events/{id}` (« light events », `driveTypes.ts:481-486`) |
| `GetLatestShareEventID`, `GetShareEvent` | `GET /drive/shares/{s}/events/…` | `event_drive.go:23-35`, `93-107` | `@deprecated` (`driveTypes.ts:399-404`, `440-445`) |

Absents en amont : renommage, déplacement, `checkAvailableHashes`, création et suppression de révision, restauration, vidage de corbeille, miniatures, données de vérification, envoi « petit fichier », `my-files`, création de volume, partage, appareils, photos.

Types amont utiles comme aide-mémoire : `LinkState` (0 brouillon, 1 actif, 2 corbeille, 3 supprimé, 4 restauration), `RevisionState` (0 brouillon, 1 actif, 2 obsolète, 3 supprimé), `LinkType` (1 dossier, 2 fichier), `LinkEventType` (0 suppression, 1 création, 2 mise à jour, 3 mise à jour des métadonnées) (`link_types.go:39-47`, `151-156`, `177-184` ; `event_drive_types.go:23-30`). Ces valeurs concordent avec le SDK (`events/apiService.ts:20-25`, `nodes/apiService.ts:116-120`). Le type `Link` amont n'a ni `SignatureEmail`, ni `NameSignatureEmail`, ni `XAttr` (`link_types.go:16-37`).

### 2.4 Les forks

- **`henrybear327/go-proton-api`** (`9ee38cb0`, 2025-01-27) ajoute à l'amont : `MoveLink`, `CheckAvailableHashes`, `CreateRevision`, `CommitRevision`, `DeleteRevision`, `GetRevisionAllBlocks`, `EmptyTrash`, les champs `SignatureEmail`, `NameSignatureEmail`, `XAttr`, les aides cryptographiques (`SetName`, `SetHash`, `SetContentKeyPacketAndSignature`, `SetNodeHashKey`, `SetEncXAttrString`) et `WithUserAgent`. Toujours sur les routes `/drive/shares/…` (`henrybear327-go-proton-api/link.go`, `link_file.go`, `link_file_types.go`).
- **`rclone/go-proton-api`** (`4e6ddcf7`, 2026-08-01) : hôte par défaut `https://drive-api.proton.me` (`manager_builder.go:13`), migration vers gopenpgp v3, `MoveLinkReq` révisé, format non-AEAD forcé pour noms, xattr et phrases de passe (`crypto_v3_compat.go:60-96`). **Toujours** les routes `/drive/shares/…`, **toujours** sans `Verifier.Token`, et sans prise en charge de la vérification humaine (pas de `hv.go`).

## 3. Proton-API-Bridge

### 3.1 État

- Dépôt d'origine : dernier commit 2025-01-27 (« Update go-proton-api version »). Sur le forum rclone, en mars 2026 : le mainteneur « has not visited the forum in two years » **[R]**. Abandonné.
- Fork `rclone/Proton-API-Bridge` : 16 commits de Nick Craig-Wood entre le 2026-01-27 et le 2026-08-01 (flux atom). Sept demandes de fusion étaient en attente en septembre 2026, les issues y sont désactivées **[R]** (fil 53609, message 24).

### 3.2 Initialisation et connexion

- `common.Login` (`Proton-API-Bridge/common/user.go:50-145`) : soit réutilisation d'une session (`UID`, `AccessToken`, `RefreshToken`, `SaltedKeyPass`), soit login complet avec TOTP (`:96-107`) et mot de passe de boîte en mode deux mots de passe (`:109-118`).
- La phrase de passe salée est calculée juste après le login puis mise en cache, parce que `/core/v4/keys/salts` n'est accessible que quelques minutes après une authentification par mot de passe (`common/keyring.go:42-45`, `README.md:36`).
- `NewProtonDrive` (`drive.go:39-153`) : liste des volumes, premier volume actif, son partage principal, contrôle que ce partage est `ShareTypeMain` avec `PrimaryShare` (`:84-105`), lien racine, trousseau du partage. L'adresse de signature est `mainShare.Creator` (`:147`). Hypothèse assumée : un seul partage principal par compte (`README.md:107`).

### 3.3 Envoi (`file_upload.go`, version `4ab06a05`)

1. **Type MIME** déduit de l'extension, `text/plain` à défaut (`:428-432`).
2. **Brouillon** (`createFileUploadDraft`, `:77-241`) :
   - clé de nœud : `helper.GenerateKey("Drive key", "noreply@protonmail.com", passphrase, "x25519", 0)`, phrase de passe = base64 de 32 octets aléatoires (`crypto.go:12-35`) ;
   - phrase de passe chiffrée vers la clé du nœud parent, non signée dans le message, avec signature détachée par la clé d'adresse (`crypto.go:38-74`) ;
   - nom chiffré vers la clé du parent et signé par la clé d'adresse (`henrybear327-go-proton-api/link_file_types.go:14-28`) ;
   - empreinte de nom : hexadécimal de HMAC-SHA256(clé de hachage du parent, nom) (`link_file_types.go:30-38`) ;
   - clé de contenu : clé de session aléatoire, chiffrée vers la clé du nœud (`ContentKeyPacket`, base64), et signature détachée des octets de la clé de session par la clé du nœud (`ContentKeyPacketSignature`) (`link_file_types.go:110-134`) ;
   - `POST /drive/shares/{shareID}/files` (`henrybear327-go-proton-api/link.go:39-78`).
3. **Blocs** (`uploadAndCollectBlockData`, `:243-386`) :
   - lecture par blocs de 4 Mio (`constants.go:6`), index à partir de 1 (`:310`, `:370`) ;
   - SHA-1 cumulé du clair (`:336`) ;
   - chiffrement de chaque bloc avec la clé de session (`:344-348`) ;
   - signature détachée du clair par la clé d'adresse, chiffrée vers la clé du nœud (`EncSignature`, `:350-357`) ;
   - SHA-256 du bloc chiffré, en base64 dans la requête, et concaténé à l'état brut dans le manifeste (`:359-366`) ;
   - par lots de 8 (`constants.go:7`) : `POST /drive/blocks` puis envoi de chaque bloc vers son `BareURL` avec `pm-storage-token`, 20 envois simultanés au plus (`:262-305`, `common/config.go:69`).
4. **Validation** (`commitNewRevision`, `:388-414`) : signature détachée du manifeste par la clé d'adresse ; `XAttr` = JSON `{"Common": {"ModificationTime", "Size", "BlockSizes", "Digests": {"SHA1"}}}` chiffré vers la clé du nœud et signé par la clé d'adresse (`link_file_types.go:162-195`) ; `PUT /drive/shares/{shareID}/files/{linkID}/revisions/{revisionID}` avec `{ManifestSignature, SignatureAddress, XAttr}`.

Ni jeton de vérification, ni miniatures, ni `ClientUID`, ni `VolumeID`.

### 3.4 Brouillons en conflit

- Le conflit de nom est détecté par l'erreur : 422 avec `Code=2500` donne `ErrFileNameExist` ; 409 avec `Code=2500` donne `ErrADraftExist` (`henrybear327-go-proton-api/link.go:51-72`, `response.go:34-43`).
- Sur conflit, recherche du lien existant par empreinte de nom, d'abord à l'état actif puis à l'état brouillon (`file_upload.go:161-183`). La recherche fait un `checkAvailableHashes` puis liste tous les enfants du dossier (`search.go:80-106`).
- `handleRevisionConflict` (`:21-75`) : s'il existe une révision brouillon et que `ReplaceExistingDraft` est faux, erreur `ErrDraftExists` (choix prudent par défaut). S'il est vrai : lien lui-même en brouillon → suppression du lien par `delete_multiple` et nouvelle création ; sinon → suppression de la révision brouillon puis `CreateRevision`.
- Faute d'un `ClientUID`, impossible de distinguer son propre brouillon de celui d'un autre client (TODO `:33`). Le SDK règle ce cas : `Details.ConflictDraftClientUID` comparé au `ClientUID` local, suppression automatique de son propre brouillon (`sdk/…/upload/manager.ts:255-328`).
- Correctif du fork rclone (2026-07-13) : sur un lien en brouillon, lister les révisions renvoie 2501 ; le fork traite donc ce cas avant tout appel (`rclone-Proton-API-Bridge/file_upload.go:26-47`).
- Pour une nouvelle révision d'un fichier existant, la clé de session est relue depuis le lien et réutilisée (`file_upload.go:216-236`).

### 3.5 Téléchargement (`file_download.go`, `file.go`, `crypto.go`)

- Trousseau du nœud à partir du parent, clé de session à partir de `ContentKeyPacket`, avec vérification de `ContentKeyPacketSignature` par la clé du nœud (`file_download.go:103-120`, `link_types.go:127-152` du fork).
- Révision active : liste des révisions, exactement une active exigée, puis tous les blocs en une requête, sans pagination (`file.go:93-110`, `GetRevisionAllBlocks`).
- Bloc par bloc (`DOWNLOAD_BATCH_BLOCK_SIZE = 1`, `constants.go:18`) : téléchargement, déchiffrement, vérification de la signature chiffrée, comparaison du SHA-256 du bloc chiffré avec `Block.Hash` (`crypto.go:130-168`).
- **La signature du manifeste n'est jamais vérifiée** (TODO `file_download.go:26`). Le SDK fait l'inverse : il ne vérifie pas les signatures de bloc mais vérifie le manifeste, calculé sur les empreintes des miniatures puis des blocs (`sdk/…/download/cryptoService.ts:35-40`, `82-118` ; `download/fileDownloader.ts:189-247`).
- Reprise à un décalage donné grâce à `BlockSizes` lu dans `XAttr` (`file_download.go:141-179`).

### 3.6 Cache, déplacement, suppression

- Cache en mémoire `linkID → {link, trousseau}` plus une table des enfants, sans invalidation par événements (`cache.go:12-23`). Les opérations « ByID » purgent l'entrée avant d'agir (`README.md:145`).
- Une incohérence de cache appelle `log.Fatalln`, donc tue le processus (`cache.go:88`, `109`, `112`).
- La documentation rclone demande de désactiver ce cache pour un montage, puisque les changements externes ne sont pas vus (`rclone-protondrive.go:185-201`).
- Déplacement : nom rechiffré vers le nouveau parent, paquet de clé de la phrase de passe rechiffré sans toucher aux données, `OriginalHash`, puis **`time.Sleep(5 * time.Second)`** après chaque déplacement (`folder.go:202-257`), toujours présent dans le fork rclone (`rclone-Proton-API-Bridge/folder.go:259`).
- Suppression : mise à la corbeille par `trash_multiple` (`delete.go:9-20`).

### 3.7 Limites reconnues par le projet (`README.md:103-137`)

- Pas de miniatures, pas de contrôle des types MIME ni de la taille maximale, pas d'initialisation d'un Drive vierge.
- Un seul partage principal ; liens actifs seulement.
- À faire, jamais fait : confirmer l'algorithme HMAC (un cas de doublon de nom observé, `:114`), signatures manquantes sur d'anciens comptes (`:115`), envois et téléchargements parallèles, encodage des noms, événements, comptes à plusieurs partages.

### 3.8 Écarts avec le SDK officiel

| Sujet | Proton-API-Bridge | SDK |
|---|---|---|
| Routes | `/drive/shares/{shareID}/…` (dépréciées) | `/drive/v2/volumes/{volumeID}/…` |
| Vérification de bloc | aucune | `GET …/revisions/{r}/verification`, déchiffrement d'essai du bloc, `Verifier.Token = code XOR 32 premiers octets du bloc chiffré` (`upload/blockVerifier.ts:35-42`, `upload/cryptoService.ts:203-231`) |
| `POST /drive/blocks` | `ShareID`, `Size`, `Hash` ; liens appariés par position dans la réponse | `VolumeID`, `Verifier` ; liens appariés par `Index` (`upload/apiService.ts:243-247`) |
| Brouillons | pas de `ClientUID` | `ClientUID`, `ConflictDraftClientUID` |
| Validation de révision | pas de contrôle après échec | après une erreur, relecture pour savoir si la révision a tout de même été validée (`upload/manager.ts:410-427`) |
| Petits fichiers | chemin normal en trois étapes | `POST …/files/small` en une requête multipart (`upload/apiService.ts:342-420`) |
| Listage | liens complets, pages de 150 | identifiants par ancre, puis métadonnées par lots de 100 |
| Événements | aucun | `GET drive/v2/volumes/{v}/events/{id}` ; 30 s pour son propre volume, 60 s pour les autres (`events/index.ts:26-28`) |
| Intégrité au téléchargement | signature de chaque bloc, pas de manifeste | manifeste, pas de signature de bloc |
| Erreurs 429 | celles de go-proton-api (3 tentatives) | attente `retry-after` ou 10 s ; arrêt après 50 erreurs 429 consécutives, pause de 60 s (`apiService/apiService.ts:35-41`, `359-364`) |

### 3.9 Bogues vérifiés dans le code

- **Fuite de jetons du sémaphore d'envoi** : le canal d'erreurs n'a pas de tampon et la boucle d'attente rend la main à la première erreur ; les autres goroutines restent bloquées sur l'envoi en gardant leur jeton (`file_upload.go:279-300` ; identique dans le fork rclone `:295-316`). C'est l'issue rclone #10224, encore ouverte.
- **Échec d'acquisition du sémaphore mal traité** : l'erreur est envoyée, puis l'exécution continue et libère un jeton jamais acquis (`file_upload.go:282-285`).
- **Appariement par position** des liens d'envoi et des blocs (`file_upload.go:291-293`) : si le serveur change l'ordre, les blocs partent au mauvais index.
- **Déréférencement nul** dans `CreateFile` et `CreateFolder` quand la requête n'obtient aucune réponse (`henrybear327-go-proton-api/link.go:45-51`, `85-91`) : issue rclone #10468, ouverte le 2026-11-27.

## 4. rclone `protondrive` en 2026

### 4.1 Chronologie

| Date | Fait | Source |
|---|---|---|
| 2023-09 | backend introduit (rclone 1.64) | changelog rclone |
| 2025-09 | tous les envois échouent : `422 POST …-storage.proton.me/storage/blocks: Operation failed: Please retry (Code=200501)`, puis `Code=2500` aux tentatives suivantes | forum 52545 **[R]** |
| 2025-09 à 2026-03 | personne ne maintient le backend ; issue #8873 « Mark proton drive backend as unsupported » ; backend marqué déprécié | forum 52548, 53519 **[R]** |
| 2026-01-27 | rclone forke les deux bibliothèques (rclone 1.73.0) | changelog ; flux atom |
| 2026-03-31 | un ingénieur Proton ouvre le fil « Proton Drive x rclone » | forum 53609 **[R]** |
| 2026-05-01 | rclone 1.74.0 : nouvel identifiant d'application, hôte `drive-api.proton.me`, déplacement réparé ; « All the integration tests are working with proton from v1.74.0 » (ncw) | changelog ; forum 53609 message 7 |
| 2026-05-14 | backend remonté en T4 | forum 53609 message 9 |
| 2026-07-31 | rclone 1.75.0 : logique de reprise ; nouveaux fichiers créés au format « crypto-refresh » avec clé de nœud v6 | changelog |
| 2026-08 | ces fichiers sont illisibles dans l'application web ; retour au format ancien | forum 53609 message 18 ; issue #9844 |
| 2026-09-04 | rclone 1.75.1 : « Fix files uploaded with v1.75.0 not being readable in the Proton apps » et « Fix corrupted uploads after a retried upload error » | changelog |
| 2026-11-06 | rclone 1.76.0, sans entrée Protondrive | changelog |
| 2026-11-27 | 67 issues mentionnent `protondrive` ; ouvertes notamment : #10468, #10467, #10224, #9880, #9816, #9622, #9252 (« find a maintainer »), #9207 | recherche GitHub |

État au 2026-11-27 : **il fonctionne**, maintenu par l'auteur de rclone, mais sur des routes dépréciées, sans vérification de bloc, et avec des défauts d'interopérabilité ouverts.

### 4.2 Ce que Proton a écrit (fil forum.rclone.org 53609)

Auteurs : `dlaumen` (« I'm an engineer at Proton », également crédité dans le changelog rclone 1.74.0) et `jonvk` (« Proton Drive dev here »). Ce sont des messages de forum, pas une documentation contractuelle.

- **Vérification à l'envoi** (2026-03-31) : « In early 2024 we rolled out a new data‑integrity mechanism for file uploads. The feature is mandatory ». rclone ne l'implémentant pas, Proton a mis en place une exemption temporaire, toujours en vigueur.
- **`x-pm-appversion`** (2026-03-31) : « External apps should identify as `external-drive-<project>@<version>` » ; l'en-tête sert à vérifier que le client protège l'intégrité des données, et un mauvais usage fait échouer les envois.
- **Hôte** (2026-03-31) : `mail.proton.me/api` est déprécié pour Drive ; les applications officielles utilisent `drive-api.proton.me`.
- **Débit** (2026-03-31) : mêmes limites pour tous ; les applications officielles reposent sur les événements et reculent progressivement.
- **CAPTCHA** (2026-03-31) : le système anti-abus peut exiger une vérification humaine, surtout derrière un VPN.
- **Format cryptographique** (2026-06-03 et 06-04) : tous les clients officiels créent désormais les fichiers avec un PKESK v6 ; les anciens utilisent PKESK v3 et SEIPD v1 ; la clé de session étant partagée entre révisions, « Revisions that are submitted with the wrong version will be rejected ». Créer de nouveaux fichiers à l'ancien format reste accepté « nor do we plan to [prevent it] in the short term ». L'AEAD ne doit jamais servir pour le nom, la phrase de passe ni les xattr.
- **Format cible des nouveaux fichiers** (2026-08-05, jonvk) : clé secrète de nœud v4 avec le drapeau de préférence AEAD, PKESK v6 pour la clé de contenu, blocs SEIPD v2 AES-GCM ; signature de bloc chiffrée : indifférent ; « There is no plan to work on v6 support for secret key packets ».
- **Refonte à venir** (2026-08-05) : l'AEAD est une mesure d'attente avant « a complete overhaul of the crypto », un modèle « mostly symmetric », rupture plus importante encore, annoncée « in the coming months ».
- **Dépréciations** (2026-09-16) : les routes `/drive/shares/{shareId}/links*`, `/events*`, `/folders*`, `/files/*` seront supprimées, « Expect everything that's superseded to be removed within 12 months ». Événements : « Clients should poll it at most every 30 seconds ». « Our top API resource consumers are all rclone users, by far. »
- **Modèle attendu d'un client** (2026-09-28 et 09-29) : « Proton drive is meant for clients with a local replica of the remote state which keeps it up to date by polling for changes » ; le serveur ne connaît pas les noms, c'est au client de garder le listing et la correspondance avec les identifiants distants.
- **Avenir des clients tiers** (2026-03-31) : après la sortie du SDK et un délai de grâce, tous les anciens clients seront dépréciés ; un client tiers devra adopter le SDK « or fully emulate its safety, correctness, and availability features ». Pas de SDK Go prévu (2026-04-07) ; JavaScript, C#, liaisons Swift et Kotlin.
- **Post-quantique** (2026-06-03) : si l'option est activée, la nouvelle clé d'adresse primaire est post-quantique et « cannot be used yet in Drive for cryptographic operations ».

### 4.3 Problèmes récurrents rapportés

| Problème | Détail | Source |
|---|---|---|
| Envois refusés sans jeton de vérification | 422, `Code=200501` sur le serveur de stockage ; le brouillon reste et bloque le nom (`Code=2500`) | forum 52545, 53373 **[R]** |
| CAPTCHA à la connexion | `422 POST /auth/v4 … (Code=9001)` ; rclone ne sait pas le présenter. En mai 2026, l'identifiant `external-drive-rclone` tout neuf le déclenchait systématiquement chez un utilisateur, jusqu'à un réglage côté Proton : « Sometimes this can happen with new clients » (dlaumen) | issue #9397, forum 52302 **[R]** |
| 2FA | code TOTP à usage unique, d'où l'option `otp_secret_key` (rclone 1.72) ; échecs en `Code=8002` | issue #8534, forum 52895 **[R]** |
| Mots de passe non ASCII | `Code=8002` avec des caractères accentués, résolu en repassant à l'ASCII | issues #9207, #8993 **[R]** |
| Limite de débit | « Too many recent API requests » visible jusque dans l'interface web ; `429 … (Code=2011)` avec `Retry-After` d'environ une heure après des reconnexions en rafale | forum 52548, issue #9880 **[R]** |
| Session perdue | deux sessions nées du même jeton de refresh : la seconde reçoit `400 Invalid refresh token (Code=10013)`, puis le client efface ses identifiants | issue #9880 **[R]** |
| Fichiers tronqués | une reprise relisait un flux déjà consommé et validait le reste comme fichier complet ; corrigé par `CallNoRetry` | issue #9722, commit rclone `a06df7a2` **[R]** ; `rclone-protondrive.go:1116` **[V]** |
| Faux « corrompu » | SHA-1 en majuscules dans certains xattr ; comparaison rendue insensible à la casse | issue #7345, commit `930a7335` **[R]** ; `rclone-protondrive.go:999-1001` **[V]** |
| Blocage définitif à 0 octet/s | fuite du sémaphore d'envoi | issue #10224 **[R]** ; §3.9 **[V]** |
| Boucle 2500 puis 2501 | après un 502 du stockage, le brouillon résiduel bloque toutes les reprises du même processus | issue #10347 **[R]** |
| Attentes de plusieurs minutes | `Code=200501` avec statut 422 est une erreur permanente, pas transitoire | commit `4235aa4f` **[R]** ; `rclone-protondrive.go:265-275` **[V]** |
| Fichiers illisibles dans l'application web | clés de nœud v6, et verrouillage Argon2 hérité du profil `RFC9580` de gopenpgp | forum 53609 message 18, issue #9844 **[R]** ; `gopenpgp/profile/preset.go:72-75` **[V]** |
| Dossiers créés par les clients 3.x introuvables | l'auteur de #9622 parle d'un « format d'empreinte différent » ; or les SDK JS et C# calculent tous deux HMAC-SHA256(clé, UTF-8(nom)) (`sdk/client/js/src/crypto/driveCrypto.ts:442-447`, `sdk/client/cs/src/Proton.Drive.Sdk/Nodes/Cryptography/NodeCrypto.cs:69-83`). Cause réelle non établie | issue #9622 **[R]** |
| Lenteur structurelle | sans état local, chaque passe relit et déchiffre les métadonnées : 12 615 requêtes pour 2 068 vérifications dans 261 dossiers | forum 53609 message 42 **[R]** |
| Clés et signatures anciennes | « user ID signature with wrong type », « No matching signature », « signature made by unknown entity » | issues #9434, #8003, #7344 **[R]** |
| Fonctions absentes | « Partagés avec moi », Photos, miniatures, événements | issues #7918, #7832 ; README |

### 4.4 Ce que cela nous apprend

1. **Un état local alimenté par les événements est le modèle attendu par Proton.** Listing initial, puis `drive/v2/volumes/{v}/events/{id}` toutes les 30 s au plus, avec gigue et recul. Les passes complètes périodiques sont précisément ce que Proton veut brider.
2. **La vérification de bloc est à implémenter dès la première version**, comme dans le SDK, y compris le déchiffrement d'essai du bloc avant calcul du jeton.
3. **Ne jamais rejouer un envoi à partir d'un flux entamé.** Toute reprise repart d'une relecture du fichier ; un test doit couper l'envoi en cours de route et vérifier le résultat.
4. **Les brouillons résiduels sont le cas d'erreur numéro un.** `ClientUID` persistant, reconnaissance de ses propres brouillons, nettoyage après échec et au démarrage. Durée de vie d'un brouillon : 4 h (`DraftRevisionLifetimeInSec: 14400`, `driveTypes.ts:3317-3318`).
5. **Une session par compte, refresh sérialisé, jetons écrits dès réception.** Perdre une course de refresh n'est pas une déconnexion.
6. **Prévoir la vérification humaine au login** : présenter le défi à l'utilisateur et rejouer avec les deux en-têtes. La procédure du premier essai doit décrire ce cas, d'autant que notre identifiant sera inconnu de Proton.
7. **`x-pm-appversion`** : forme `external-drive-<projet>@<x.y.z>-<canal>`. Le test de rclone donne le motif `(?i)^external-drive(-[a-z_]+)+@[0-9]+\.[0-9]+\.[0-9]+(\.[0-9]+)?-((stable|beta|RC|alpha)(([.-]?\d+)*)?)?([.-]?dev)?(\+.*)?$` (commit rclone `ae5d388e`) **[R]** : nom de projet en lettres et tirets bas, suffixe de canal après un tiret.
8. **Hôte** : `https://drive-api.proton.me`.
9. **Cryptographie** : lire les deux formats ; pour une révision, suivre le format de la clé de contenu existante (v3 → SEIPD v1, v6 → SEIPD v2 AES-GCM) ; jamais d'AEAD pour nom, phrase de passe, xattr ; clés de nœud v4 verrouillées en S2K itéré-salé, jamais Argon2. **La bibliothèque OpenPGP retenue en Rust doit savoir produire PKESK v6 et SEIPD v2 AES-256-GCM**, faute de quoi il sera impossible de modifier un fichier créé par un client officiel depuis juin 2026.
10. **Mot de passe** : fixer et tester l'encodage (UTF-8, sans normalisation implicite) avec des caractères non ASCII contre les vecteurs de go-srp.
11. **Classer les erreurs par (statut HTTP, code)** : `200501` en 422 est permanent, en 5xx transitoire.
12. **Suivre le SDK plutôt que les clients Go.** Les deux bibliothèques Go montrent ce qui arrive à un client qui prend du retard : routes dépréciées, exemption, régressions d'interopérabilité. La prochaine rupture (modèle « Crypto V2 ») est déjà dans les types du SDK (`driveTypes.ts:4984-5002`, `5050-5066` ; routes `/drive/v3/…` `:556`, `:1056`, `:1113`).

## 5. Leçons pour notre faux serveur en Rust

### 5.1 Vérifications du vrai serveur à reproduire

| # | Comportement | Preuve | Certitude |
|---|---|---|---|
| 1 | `x-pm-appversion` obligatoire ; codes 5001 (absent) et 5003 (trop ancien) | `go-proton-api/response.go:25-26`, `server/router.go:170-186` | codes **[V]** ; statut HTTP réel inconnu. Un `Code=2028` en 422 a aussi été observé avec le message « This version of the app is no longer supported » (issue #9764) **[R]** |
| 2 | Mauvais mot de passe ou mauvaise preuve SRP : 422, `Code=8002` | constante `response.go:28` ; journal de #9207 | **[R]** |
| 3 | Session SRP à usage unique | `server/backend/api_auth.go:51` | comportement du faux serveur Go ; **[S]** pour le vrai |
| 4 | Vérification humaine : 422, `Code=9001`, `Details.HumanVerificationMethods`, `Details.HumanVerificationToken` ; rejeu avec deux en-têtes | `response_test.go:104-125`, `hv.go` | forme **[V]** ; conditions de déclenchement inconnues |
| 5 | 2FA : `2FA.Enabled` en masque de bits, `POST /auth/v4/2fa` | `manager_auth_types.go:74-80`, `auth.go:9-13` | **[V]** côté client |
| 6 | `GET /core/v4/keys/salts` refusé hors de la fenêtre suivant un login par mot de passe (403, portée insuffisante ; `Details.MissingScopes` côté web) | `Proton-API-Bridge/common/keyring.go:42-45`, `README.md:36` ; `WebClients/packages/shared/lib/api/helpers/withApiHandlers.ts:111-119` | **[R]** + **[V]** côté web |
| 7 | Jeton d'accès expiré : 401 ; refresh avec rotation ; jeton de refresh à usage unique ; réutilisation : 400, `Code=10013` | `client.go:142-151`, `183-194` ; `response.go:31` ; #9880 | mécanique **[V]**, codes **[R]** |
| 8 | 429 avec `Retry-After` en secondes ; corps `Code=2011` | `response.go:147-170` ; #9880 | **[V]** + **[R]** |
| 9 | Unicité de l'empreinte de nom dans un dossier, brouillons compris : 422, `Code=2500`, `Details {ConflictLinkID, ConflictRevisionID, ConflictDraftRevisionID, ConflictDraftClientUID}` | `henrybear327-go-proton-api/link.go:51-59` ; `sdk/…/driveTypes.ts:6949-6977`, `9605-9611` ; `upload/manager.ts:261-324` | **[V]** dans deux clients |
| 10 | `checkAvailableHashes` : `AvailableHashes` et `PendingHashes` (brouillons, filtrables par `ClientUID`) | `driveTypes.ts:668-673`, `4448-4461` ; `nodes/apiService.ts:628-658` | **[V]** |
| 11 | Un seul brouillon de révision par fichier : 409 à la création d'un second | `driveTypes.ts:1140-1151`, `9761-9769` ; `response.go:42` du fork | **[V]** |
| 12 | Lien en brouillon : lister ses révisions donne 422, `Code=2501` ; on ne supprime pas la révision brouillon d'un lien brouillon, on supprime le lien | `rclone-Proton-API-Bridge/file_upload.go:26-30` ; `driveTypes.ts:1012-1015` ; #10347 | **[V]** + **[R]** |
| 13 | Supprimer une révision active : `Code=2511` | `driveTypes.ts:1014` | **[V]** (documentation embarquée) |
| 14 | `delete_multiple` hors corbeille réservé aux brouillons | `driveTypes.ts:585-590` | **[V]** |
| 15 | Parent absent ou à la corbeille : 2501 ; droits : 2011 ; trop d'enfants : 200300 ; profondeur : 200301 ; quota : 200002 | `driveTypes.ts:9605-9611`, `8891-8902` ; `apiService/errorCodes.ts:17-41` | **[V]** |
| 16 | Opérations par lots : réponse 200 avec `Responses[{LinkID, Response{Code, Error}}]` | `link_folder.go:44-68` ; `nodes/apiService.ts:716-738` | **[V]** |
| 17 | Renommage et déplacement avec `OriginalHash` ; désynchronisation : code 2000 ; `NameSignatureEmail` requis au déplacement | `nodes/apiService.ts:364-385` ; `rclone-go-proton-api/link_file_types.go:37-58` | **[V]** |
| 18 | Données de vérification : `GET …/revisions/{r}/verification` → `VerificationCode`, `ContentKeyPacket` ; jeton = base64(code XOR 32 premiers octets du bloc chiffré, complétés par des zéros) | `driveTypes.ts:5185-5194`, `5229-5232` ; `upload/cryptoService.ts:225-227` | **[V]** |
| 19 | Code de vérification = 32 derniers octets du paquet de clé de contenu | `upload/blockVerifier.ts:63-65` (chemin « petit fichier ») | **[V]** pour ce chemin ; **[S]** pour la route `/verification` |
| 20 | Sans jeton valide, le stockage refuse le bloc : 422, `Code=200501` | forum 52545, 53519 | **[R]** |
| 21 | Index de blocs consécutifs à partir de 1 | `driveTypes.ts:5234` | **[V]** |
| 22 | Le serveur calcule lui-même le SHA-256 de chaque bloc reçu et le renvoie dans `Block.Hash` | `driveTypes.ts:5244-5254`, `6978-6981` | **[V]** |
| 23 | Bloc vide refusé : 400, `Code=2003` « Upload file empty » | #10347 | **[R]** |
| 24 | Validation : `ManifestSignature` obligatoire ; `SignatureAddress` doit être l'adresse du membre du partage ; `BlockList` et `State` ignorés | `driveTypes.ts:4940-4983` | **[V]** |
| 25 | États de révision 0, 1, 2 ; la validation rend la révision active et l'ancienne obsolète | `nodes/apiService.ts:116-120` ; `driveTypes.ts:1005-1009` | **[V]** |
| 26 | Cohérence de format : révision en SEIPD v1 sur un fichier à PKESK v6 rejetée | forum 53609 messages 11 et 14 | **[R]** |
| 27 | Le serveur contrôle que `ContentKeyPacket` est chiffré vers `NodeKey` (« Could not verify the nodeKey was used for encrypting contentKeyPacket »), contrôle assoupli depuis | forum 53609 message 18 | **[R]** |
| 28 | Constantes : bloc ≤ 5 300 000 octets, miniature ≤ 69 632, xattr ≤ 65 535, jeton d'envoi 3 h, jeton de téléchargement 30 min, brouillon 4 h | `driveTypes.ts:3312-3325` | **[V]** |
| 29 | Succès : `Code` 1000, 1001 (lot) ou 1002 (asynchrone), dans le corps et dans l'en-tête `x-pm-code` | `apiService/errorCodes.ts:9-21` ; `driveTypes.ts:9342-9344` | **[V]** |
| 30 | Événements de volume : `EventID`, `More`, `Refresh`, types 0 à 3, drapeaux `IsTrashed`, `IsShared` | `events/apiService.ts:80-108` | **[V]** |

### 5.2 Fautes à pouvoir injecter

Reprendre les leviers du faux serveur Go (§1.6) et y ajouter les pannes observées chez rclone :

- 429 avec `Retry-After` court, long, absent, illisible ;
- 502 et 503 sur le stockage au milieu d'un envoi ;
- connexion coupée après réception de la requête de validation, pour forcer le contrôle « la révision a-t-elle été validée ? » ;
- brouillon préexistant, le nôtre (même `ClientUID`) ou celui d'un autre client ;
- 401 simultané sur plusieurs requêtes, pour éprouver le refresh mutualisé ;
- refresh rejoué avec un jeton déjà consommé (400, 10013) ;
- 9001 au login ;
- `Refresh: true` et `More: true` sur les événements ;
- liens d'envoi renvoyés dans un autre ordre que celui demandé ;
- jeton de téléchargement expiré en cours de fichier.

### 5.3 Ce qu'on ne peut pas savoir sans compte réel

- Si notre `x-pm-appversion` sera accepté tel quel, soumis à CAPTCHA, ou soumis à des contrôles dont rclone est exempté.
- Les statuts HTTP et la forme exacte de `Details` pour la plupart des erreurs de validation.
- Si le serveur vérifie cryptographiquement quelque chose (signature du manifeste, de la phrase de passe, du nom ; algorithme et version des clés ; armure), au-delà des deux contrôles rapportés aux lignes 26 et 27.
- La sémantique exacte de `VerificationCode` sur la route `/verification` (ligne 19).
- Les seuils de débit par route et les valeurs de `Retry-After`.
- La durée de vie réelle du jeton d'accès (environ 25 minutes d'après #9880 **[R]**) et les portées après refresh.
- La rétention des événements et les conditions du `Refresh`.
- Le comportement d'un compte dont la clé d'adresse primaire est post-quantique.
- Le calendrier de suppression des routes dépréciées et de bascule vers le modèle « Crypto V2 ».

### 5.4 Recommandations

1. Notre faux serveur doit être **plus strict que le vrai là où nous avons un doute** : exiger le jeton de vérification, les index consécutifs, `VolumeID`, un `ManifestSignature` non vide, la cohérence PKESK/SEIPD, des sels distincts pour SRP et pour les clés.
2. Il doit **répondre comme le vrai sur la forme** : `Code` dans chaque corps, erreurs `{Code, Error, Details}`, en-tête `Date`, réponses par lots en 1001.
3. Chaque règle du tableau 5.1 doit porter dans le code du faux serveur sa source et son niveau de certitude, pour savoir quoi réviser après le premier essai réel.
4. Le premier essai réel doit commencer par la connexion seule, avec la consigne écrite pour le cas 9001, puis des lectures, avant tout envoi.

## Incertitudes

- **Rien n'a été compilé.** L'esquisse `main.go` suit les signatures lues, mais la pseudo-version du module et la résolution des dépendances restent à vérifier par un `go build` hors de `refs/`.
- **Dates de commits** tirées des flux atom de GitHub, faute de `git log`. Je n'ai pas vérifié à quel commit correspond l'étiquette `v1.0.5` de `rclone/Proton-API-Bridge` que rclone `master` requiert ; mon clone est au `HEAD` de `master`.
- **Messages de forum** : les propos attribués à Proton viennent de comptes qui se présentent comme tels sur forum.rclone.org ; l'auteur de rclone les traite comme tels et `dlaumen` est crédité dans le changelog. Ils n'engagent pas Proton et peuvent être dépassés.
- **Exemption de rclone** : je déduis qu'elle est liée à l'identifiant d'application ; Proton ne dit pas explicitement sur quoi elle porte.
- **Code de vérification** : l'égalité avec les 32 derniers octets du paquet de clé de contenu n'est établie que pour le chemin « petit fichier » du SDK.
- **Issue #9622** : cause non établie ; le code des SDK contredit l'explication de son auteur. Une différence de normalisation Unicode des noms est une piste que je n'ai pas vérifiée (aucun appel de normalisation trouvé dans `sdk/client`).
- **Issue #9764** (`Code=2028`) : l'utilisateur dit l'avoir résolue en activant la 2FA sur son compte ; je ne sais pas ce que ce code signifie réellement.
- **resty** : le plafonnement de `Retry-After` à `RetryMaxWaitTime` est cité de mémoire.
- **Production** : la forme du jeton de clé d'adresse (hexadécimal) et la valeur des `Flags` de clé sont citées de mémoire, non vérifiées ici.
- **Hors sujet non creusé** : les autres dépôts Rust tiers apparus dans `refs/` pendant mon travail (`proton-sdk-rs`, `narrrl-*`) ; j'y ai seulement relevé l'URL `https://verify.proton.me/?methods=…&token=…` pour la vérification humaine (`proton-sdk-rs/crates/proton-sdk/src/api.rs:66`), à confirmer ailleurs.
