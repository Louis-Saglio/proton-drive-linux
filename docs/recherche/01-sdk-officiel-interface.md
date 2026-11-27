# 01 — SDK officiel Proton Drive (TypeScript) : interface publique, exigences d'intégration, câblage par la CLI officielle

| | |
|---|---|
| **Sujet** | Le SDK officiel Proton Drive en TypeScript (`@protontech/drive-sdk`) : ce qu'il expose, ce que l'hôte doit lui fournir, et comment la CLI officielle `proton-drive` (Bun) le câble. Faits destinés à la décision « (a) porter le protocole en Rust » vs « (b) embarquer le SDK officiel ». |
| **Date** | 2026-11-27 |
| **Commit étudié** | `refs/sdk` = `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4` du 2026-11-19 (hash vérifié dans `refs/sdk/.git/refs/heads/main:1` ; clone superficiel de `https://github.com/ProtonDriveApps/sdk.git`, `refs/sdk/.git/config:7` ; la date vient de la consigne, je n'ai pas pu lancer `git log`). |
| **Sources lues** | `refs/sdk/README.md`, `refs/sdk/client/js/` (SDK TS), `refs/sdk/cli/` (CLI), `refs/sdk/incubating/account/js/` (module compte utilisé par la CLI), `refs/sdk/config/js/`. Complément : métadonnées publiques du registre npm (lecture seule, 2026-11-27). Aucun appel à l'API Proton, aucun code de `refs/` exécuté. |

**Conventions.** Préfixes de chemins : `SDK/` = `refs/sdk/client/js/src/`, `CLI/` = `refs/sdk/cli/src/`, `ACC/` = `refs/sdk/incubating/account/js/src/`. Les autres chemins sont donnés depuis la racine du dépôt de travail.
Niveau de preuve : **[V]** vérifié dans le code (chemin:ligne) · **[D]** affirmé par la documentation / un commentaire / un CHANGELOG, pas par du code · **[R]** lu dans les métadonnées du registre npm le 2026-11-27 · **[S]** supposé ou déduit, non vérifié.

---

## 0. L'essentiel

1. Le SDK TS est une **bibliothèque « logique Drive » sans authentification** : il ne fait ni login, ni gestion de session, ni fourniture des adresses/clefs utilisateur (`refs/sdk/README.md:77-83` [D]). L'hôte injecte 6 dépendances obligatoires (`httpClient`, `entitiesCache`, `cryptoCache`, `account`, `openPGPCryptoModule`, `srpModule`) et 5 optionnelles (`SDK/interface/index.ts:139-151` [V]).
2. Statut officiel : « **not yet ready for third-party production use** », usage personnel non commercial autorisé, interface encore mouvante, et **changement de modèle cryptographique annoncé pour « end of 2026/early 2027 »** après lequel les clients n'implémentant que l'ancienne crypto « will **not** interoperate » (`refs/sdk/README.md:11-15, 21-30` [D]).
3. Le README annonce un module **« Sync — Coming soon: high-level sync functionality using the Client module »** (`refs/sdk/README.md:6` [D]). Aucun code de synchronisation n'est présent dans le clone.
4. Le paquet du dépôt porte la version factice `0.0.1` (`refs/sdk/client/js/package.json:3` [V]) ; le CHANGELOG du clone s'arrête à `js/v0.23.0` (2026-10-19) ; le registre npm sert `0.24.0`, publié le 2026-11-19 [R].
5. Le SDK dépend à l'exécution de `@protontech/crypto` (OpenPGP.js v6 de Proton) par imports directs (`SDK/crypto/driveCrypto.ts:1`, `SDK/internal/upload/cryptoService.ts:3` [V]) ; ce paquet est déclaré **GPL-3.0** sur npm alors que le SDK est MIT [R].
6. Le seul hôte non-navigateur présent dans le dépôt est la **CLI sous Bun 1.4.2** (`refs/sdk/cli/package.json:6-8` [V]). Node ne sert qu'aux tests (avec polyfill), Deno n'est mentionné nulle part.
7. La CLI s'authentifie par **« fork de session » dans le navigateur** (`ACC/auth.ts:113-176` [V]), pas par SRP en terminal ; le chemin SRP du module compte ne gère pas la 2FA (`ACC/auth.ts:38-100` [V]).
8. Retry du SDK : **délais fixes, pas d'exponentiel** dans le service API (1 s pour 5xx une seule fois, `Retry-After` ou 10 s pour 429, 5 s hors-ligne sans limite) (`SDK/internal/apiService/apiService.ts:15-82, 276-406` [V]).
9. Transferts : blocs de **4 MiB**, **aucune reprise** d'un transfert interrompu, upload borné à 5 fichiers / **40 MiB de taille attendue cumulée** (un gros fichier bloque donc tous les autres), download borné à 5 fichiers × 10 blocs (`SDK/internal/upload/streamUploader.ts:24`, `SDK/internal/upload/queue.ts:11-20`, `SDK/internal/download/fileDownloader.ts:22`, `SDK/internal/download/queue.ts:17` [V]).
10. Plusieurs comportements à connaître avant de s'appuyer sur le SDK pour une synchro (détails et références plus bas) : noms de **fichiers** non validés à la lecture, `sha1Verified` toujours `false` via `getNode`, création automatique d'un volume si le compte n'en a pas, pas de vérification SHA-1 au téléchargement, cache d'entités contenant les noms déchiffrés en clair, crypto-cache jamais purgé.

---

## 1. Le paquet

### 1.1 Identité et distribution

| Élément | Valeur | Preuve |
|---|---|---|
| Nom | `@protontech/drive-sdk` | `refs/sdk/client/js/package.json:2` [V] |
| Version dans le dépôt | `0.0.1` (factice) | `refs/sdk/client/js/package.json:3` [V] |
| Constante `VERSION` | `packageJson.version` | `SDK/version.ts:1-3` [V] |
| Dernière entrée du CHANGELOG | `js/v0.23.0 (2026-10-19)` | `refs/sdk/client/js/CHANGELOG.md:3` [V] |
| Dernière version npm | `0.24.0`, publiée 2026-11-19T08:01:25Z ; `0.23.0` publiée 2026-10-19T10:45:38Z ; 75 versions depuis 2025-07-02 | [R] |
| Licence | MIT | `refs/sdk/client/js/package.json:5`, `refs/sdk/README.md:98` [V] |
| Entrée | `main: dist/index.js`, `types: dist/index.d.ts` ; pas de champ `exports`, `type` ni `engines` | `refs/sdk/client/js/package.json:6-7` [V] + [R] |
| Contenu publié | `dist`, `src`, `sbom.cdx.json` ; 17,3 Mo décompressés, 1143 fichiers | `refs/sdk/client/js/package.json:8-12` [V] + [R] |
| Build | `tsc --emitDeclarationOnly` puis `swc src -d dist` | `refs/sdk/client/js/package.json:14` [V] |
| Types d'API | générés par `openapi-typescript ../../api/openapi-drive.json` ; le JSON OpenAPI **n'est pas dans le clone**, les types générés oui : `SDK/internal/apiService/driveTypes.ts` (13 922 lignes), `coreTypes.ts` (25 742 lignes) | `refs/sdk/client/js/package.json:19` [V] |
| Règle d'usage | « Use only what is exported by the library. […] Anything else is internal implementation that can change without warning. » | `refs/sdk/client/js/README.md:3` [D] |

Conséquence de la version factice : le SDK envoie l'en-tête `x-pm-drive-sdk-version: js@${VERSION}` (`SDK/internal/apiService/apiService.ts:178, 247` [V]), donc `js@0.0.1` s'il est compilé depuis les sources du dépôt sans réécriture de `package.json`. Les builds publiés réécrivent vraisemblablement la version [S] (le script de build de la CLI calcule sa version depuis les tags git `js/v*`, `refs/sdk/cli/scripts/build-cli.mjs:99-129` [V], mais ne réécrit pas `package.json`).

Taille du code TS hors tests et hors types générés (compté avec `wc -l`) : ~29 500 lignes au total, dont le cœur utile à une synchro ≈ 13 600 lignes : `internal/apiService` 719, `internal/nodes` 4 306, `internal/shares` 853, `internal/events` 894, `internal/upload` 3 299, `internal/download` 1 582, `internal/devices` 421, `crypto` 1 508. Le reste (`sharing`, `sharingPublic`, `photos`, `search`, `diagnostic`, `additionalNodeMetadata`) ≈ 10 550 lignes. 88 fichiers `*.test.ts`.

### 1.2 Dépendances

`refs/sdk/client/js/package.json:29-64` [V] :

- `dependencies` : `@boltffi/runtime` 0.31.1 (liaisons wasm du module de recherche, ESM seulement, `refs/sdk/client/js/jest.config.js:7-8`), `@noble/hashes` ^1.8.0 (SHA-1 en streaming, `SDK/internal/upload/digests.ts:1`), `comlink` ^4.4.2, `ttag` ^1.8.7 (traduction des messages d'erreur).
- `optionalDependencies` : `@xmldom/xmldom`, `exifreader` (module optionnel `additionalNodeMetadata`).
- `peerDependencies` : **`@protontech/crypto` ^2.2.0**, avec un patch local (`refs/sdk/config/js/patches/@protontech%2Fcrypto@2.2.0.patch:1-16` : remplace `openpgp/lightweight` par `openpgp`).

`@protontech/crypto@2.2.0` dépend de `openpgp` = `npm:@protontech/openpgp@~6.3.1`, `bcryptjs`, `core-js`, `comlink`, `@noble/hashes` ^2.4.0, `@openpgp/web-stream-tools` (`refs/sdk/cli/bun.lock:441` [V]). Sur npm : licence **GPL-3.0**, `type: module`, exports `.`, `./polyfill`, `./proxy/endpoint/api.ts`, `./srp`, `./subtle/*`, `./serverTime`, `./constants`, `./utils`… [R]. Les chemins en `.ts` et le `tsconfig` de la CLI, qui pointe vers `node_modules/@protontech/crypto/src/index.ts` (`refs/sdk/cli/tsconfig.json:15-21` [V]), indiquent un paquet distribué en sources TypeScript [S].

Ce n'est pas qu'une dépendance « injectable » : le SDK l'importe directement, quel que soit le module OpenPGP fourni par l'hôte [V] :

- `SDK/crypto/interface.ts:1` (types `CryptoApiInterface`, `PrivateKeyReference`, `PublicKeyReference`, `SessionKey`, `VERIFICATION_STATUS`) ;
- `SDK/crypto/index.ts:4` (`export { VERIFICATION_STATUS } from '@protontech/crypto'`) ;
- `SDK/crypto/driveCrypto.ts:1` (HMAC : `@protontech/crypto/subtle/hmac.ts`) ;
- `SDK/internal/upload/cryptoService.ts:3` et `SDK/internal/download/cryptoService.ts:3` (`computeSHA256` de `@protontech/crypto/subtle/hash.ts`).

### 1.3 Moteurs JS

- **Navigateurs** : cible première. Le README du paquet s'intitule « Drive SDK for web » (`refs/sdk/client/js/README.md:1`), SWC abaisse la syntaxe selon un `.browserslistrc` (`:9`) — fichier **absent du clone**. Aucun polyfill n'est livré (`:17`) ; APIs d'exécution requises et listées : `Array.fromAsync`, `Uint8Array.prototype.toBase64`/`fromBase64`/`toHex`/`fromHex`, option `cause` d'`Error` (`:21-23`) [D].
- Usages constatés dans le code [V] : `Promise.withResolvers` (`SDK/internal/nodes/debouncer.ts:54`), *iterator helpers* (`SDK/internal/upload/streamUploader.ts:253, 369`, `SDK/internal/download/fileDownloader.ts:405-412`, `SDK/internal/events/eventScheduler.ts:77`), `Array.fromAsync` (`SDK/internal/devices/manager.ts:29`), base64/hex sur `Uint8Array` (`SDK/crypto/openPGPCrypto.ts:18`, `SDK/crypto/driveCrypto.ts:140, 351, 446`, `SDK/internal/upload/apiService.ts:173, 234`), flux WHATWG, `FormData`/`Blob` (`SDK/internal/upload/apiService.ts:308-309`), `Headers`/`Response`, `AbortSignal`, `crypto.getRandomValues` (`SDK/crypto/openPGPCrypto.ts:15`), `performance.now` (`SDK/crypto/driveCrypto.ts:729`). `tsconfig` : `target: es2021`, `lib: esnext, dom` (`refs/sdk/client/js/tsconfig.json:18-19`).
- **Bun** : seul hôte hors navigateur du dépôt. `engines.bun: "1.4.2"` (`refs/sdk/cli/package.json:6-8` [V]) ; la CLI utilise des APIs propres à Bun (`bun:sqlite`, `Bun.secrets`, `Bun.file`, `Bun.Image`).
- **Node** : uniquement lanceur de tests (`refs/sdk/client/js/package.json:23`, `refs/sdk/client/js/README.md:13`), avec `import '@protontech/crypto/polyfill'` en préambule (`refs/sdk/config/js/jest.setup.ts:1`) et transpilation SWC des paquets ESM (`refs/sdk/config/js/jest.config.js:20-23`) [V]. Aucune déclaration de compatibilité Node en production.
- **Deno** : aucune mention dans le dépôt (recherche textuelle) [V].

### 1.4 Ce que dit le CHANGELOG (`refs/sdk/client/js/CHANGELOG.md`)

Première entrée : `js/v0.0.4 (2025-06-02) — Initial commit` (`:548-550`). Rythme : 23 versions mineures (0.1.0 le 2025-07-29 → 0.23.0 le 2026-10-19) en moins de 15 mois dans ce fichier ; npm en compte une 24ᵉ [R]. Entrées qui cassent ou changent l'interface utile à une synchro :

| Version (date) | Changement | Ligne |
|---|---|---|
| 0.23.0 (2026-10-19) | « Require node type for getting available name » ; méthodes de recherche expérimentales | `:3-8` |
| 0.21.0 (2026-08-11) | « Always fetch fresh children uids from the server » | `:50-53` |
| 0.20.1 (2026-08-07) | « Always return decrypted nodes before throwing errors » | `:56-59` |
| 0.20.0 (2026-07-29) | « Expose active revision directly instead of wrapping it in result object » ; « Rename public link to URL access » | `:62-73` |
| 0.19.2 (2026-07-13) | « Allow upload with no expectedSize » | `:76-80` |
| 0.18.1 (2026-06-25) | « Rename lastSyncDate to lastSyncTime » | `:99-103` |
| 0.17.0 (2026-06-11) | « **Merge node entities** » (fin de `MaybeNode`/`DegradedNode`) ; « Use error object instead of string in all NodeResults » | `:128-133` |
| 0.16.0 (2026-05-29) | « Add method to iterate events » ; « Prefer iterate over UIDs over nodes » | `:135-146` |
| 0.15.2 (2026-05-19) | « Retry network errors more times and with bigger delay » | `:148-154` |
| 0.15.0 (2026-05-06) | « Integrate @protontech/crypto » ; « Add events subscriptions for CLI » | `:161-169` |
| 0.14.5 (2026-04-08) | « Change move function to support returning validation error » | `:195-199` |
| 0.13.1 (2026-03-19) | « Make LatestEventIdProvider.getLatestEventId async » | `:225-229` |
| 0.13.0 (2026-03-11) | « Implement small file upload endpoint » | `:231-236` |
| 0.12.0 (2026-03-02) | « **Support AEAD block encryption** » ; « Add AEAD crypto test and FF management » | `:242-246` |
| 0.9.8 (2026-02-10) | « Add SHA1 upload verification » | `:275-279` |
| 0.9.0 (2025-12-17) | « Allow download with signature issues » ; « Add empty-trash Implementation » | `:319-323` |
| 0.6.0 (2025-10-24) | « Add getAvailableName method » | `:372-376` |
| 0.5.0 (2025-10-03) | « Do not send cleartext file size » ; « Batch and split per volume trash/restore/delete nodes » | `:390-402` |
| 0.4.0 (2025-09-22) | « Add copyNodes » ; « Return FastForward event if there is no relevant core event » | `:410-416` |
| 0.1.0 (2025-07-29) | « Refactor event manager » ; « Add support of client UID » | `:471-479` |

CHANGELOG de la CLI (`refs/sdk/cli/CHANGELOG.md`) : `cli/v0.4.2 (2026-06-09) Initial commit` (`:91-93`) → `cli/v0.9.0 (2026-10-05)` (`:3-15` : commande `takeout`, « Suggest upgrades when hitting insufficient quota »). Notables : 0.7.0 (2026-07-30) « Automatically skip nodes with identical content », « Allow sqlite parallel reads » ; 0.6.0 « Support pass as credentials store » ; 0.5.0 « Respect telemetry preference », « Add log rotation ».

### 1.5 Mentions du nouveau modèle cryptographique, de « sync », de Linux

- **Nouveau modèle crypto** : uniquement dans le README (`refs/sdk/README.md:14, 23-30` [D]) et dans des commentaires de code : « The service owns the logic to switch between old and new crypto model » (`SDK/internal/nodes/cryptoService.ts:65`, `SDK/internal/shares/cryptoService.ts:23`), « The problem will be gone with migration to new crypto model » (`SDK/internal/nodes/cryptoService.ts:367, 555`), « The upcoming Crypto V2 model will close this gap by having a signature of a hash of the manifest » (`:584-590`). Aucune implémentation « V2 » dans le code ; les CHANGELOG ne la mentionnent pas (recherche textuelle) [V]. La télémétrie distingue `cryptoModel: 'v1' | 'v1.5'` (`SDK/interface/telemetry.ts:142`), « v1.5 » = clef de session AEAD (`SDK/crypto/driveCrypto.ts:867`) [V].
- **AEAD déjà en service** [V] : la clef de nœud d'un **nouveau fichier** est générée avec `enableAead: true`, sans condition (`SDK/internal/upload/cryptoService.ts:47-49`) ; la clef de contenu suit alors les préférences de la clef (`SDK/crypto/driveCrypto.ts:128-130`) et les blocs/vignettes sont chiffrés avec `enableAeadWithEncryptionKeys: true` (`:736, 784`). Tout le reste (passphrases, noms, clef de hachage, attributs étendus, dossiers) reste hors AEAD (`:30-41, 87, 172, 407, 434, 475, 559`). À la lecture, une clef de session sans algorithme est interprétée comme `aes256` + `gcm` (`SDK/crypto/openPGPCrypto.ts:267-271`).
- **Sync** : `refs/sdk/README.md:6` (« Coming soon ») ; `refs/sdk/incubating/README.md:11` cite « a sync, search » comme exemples de modules de plus haut niveau ; le tableau des modules incubés ne liste que `Client` (Kotlin/Swift) et `Search` (Rust) (`:26-29`), et le clone ne contient que `incubating/account` et `incubating/client` [V].
- **Linux** : `DeviceType.Linux = 'Linux'` (`SDK/interface/devices.ts:15-19`), valeur d'API 3 (`SDK/internal/devices/apiService.ts:125-149`) ; côté CLI : libsecret requis (`refs/sdk/cli/README.md:14`), build `linux/x64-baseline` sans AVX2 (`:20`), chemins XDG (`:102-104`, `CLI/config.ts:127-134`). Aucune mention d'un client de synchronisation Linux [V].

---

## 2. Construction du client et dépendances injectées

### 2.1 Constructeur

`SDK/interface/index.ts:139-151` [V] (la faute « Contructor » est dans le source) :

```ts
export interface ProtonDriveClientContructorParameters {
    httpClient: ProtonDriveHTTPClient;
    entitiesCache: ProtonDriveEntitiesCache;   // = ProtonDriveCache<string>
    cryptoCache: ProtonDriveCryptoCache;       // = ProtonDriveCache<CachedCryptoMaterial>
    account: ProtonDriveAccount;
    openPGPCryptoModule: OpenPGPCrypto;
    srpModule: SRPModule;
    config?: ProtonDriveConfig;
    telemetry?: ProtonDriveTelemetry;          // = Telemetry<MetricEvent>
    featureFlagProvider?: FeatureFlagProvider;
    latestEventIdProvider?: LatestEventIdProvider;
    searchServiceProvider?: SearchServiceProvider;
}
```

`new ProtonDriveClient({...})` (`SDK/protonDriveClient.ts:184-357`) instancie `DriveCrypto`, `DriveAPIService`, puis les modules `shares`, `nodes`, `sharing`, `download`, `upload`, `devices`, `events` ; il branche deux écouteurs internes qui maintiennent le cache à partir des événements (`:270-273`). Le constructeur ne fait aucun appel réseau [V].

Exports publics (`SDK/index.ts:7-15`) : `./cache`, type `OpenPGPCrypto`, classe `OpenPGPCryptoWithCryptoProxy`, `./errors`, `NullFeatureFlagProvider`, `./interface`, types `CoreApiEvent`/`EventScheduler`/`EventSubscription`, `ProtonDriveClient`, `VERSION`, et `generateNodeUid` (déprécié). **Non exportés** par l'index : `ProtonDrivePhotosClient`, `ProtonDrivePublicLinkClient`, la classe `Telemetry` et ses handlers (`SDK/telemetry.ts`), `initDiagnostic`. La CLI les atteint par des imports profonds résolus vers les sources (`refs/sdk/cli/tsconfig.json:13-14`, `CLI/init.ts:7-8`, `CLI/telemetry/telemetry.ts:1-8`) [V].

### 2.2 `httpClient: ProtonDriveHTTPClient`

`SDK/interface/httpClient.ts:1-27` [V] :

```ts
export interface ProtonDriveHTTPClient {
    fetchJson(request: ProtonDriveHTTPClientJsonRequest): Promise<Response>;
    fetchBlob(request: ProtonDriveHTTPClientBlobRequest): Promise<Response>;
}
type ProtonDriveHTTPClientBaseRequest = {
    url: string; method: string; headers: Headers;
    timeoutMs: number;          // « When timeout is reached, the request will be aborted with TimeoutError. »
    signal?: AbortSignal;
};
export type ProtonDriveHTTPClientJsonRequest = Base & { json?: object; body?: XMLHttpRequestBodyInit };
export type ProtonDriveHTTPClientBlobRequest = Base & { body?: XMLHttpRequestBodyInit; onProgress?: (progress: number) => void };
```

Contrat implicite, lu dans `SDK/internal/apiService/apiService.ts` [V] :

- **Rendre la `Response` même en erreur HTTP** (ne pas lever sur 4xx/5xx) : le SDK lit `status`, `ok`, `statusText`, `headers.get('retry-after')` et `json()` (`:197-212, 257-268, 353-403`).
- **Signaler par le `name` de l'erreur levée** : `'AbortError'` (`:315-318`), `'OfflineError'` (`:320-325`), `'TimeoutError'` (`:327-331`) ; les autres erreurs réseau sont reconnues par `isNetworkError` (`SDK/internal/errors.ts:71-123` : `name` `OfflineError`/`NetworkError`, message `network error`, `TypeError` « Failed to fetch »/« Load failed »…, « socket hang up », « other side closed », codes `ECONNRESET`/`EPIPE`/`UND_ERR_SOCKET`).
- **Respecter `timeoutMs`** : 30 000 ms pour le JSON, 600 000 ms pour les blocs (`:15, 20, 191, 251`).
- **Ajouter l'authentification et l'identification** : le SDK ne pose que `Accept`, `Language`, `x-pm-drive-sdk-version`, `Content-Type` (JSON) ou `pm-storage-token` (blocs) (`:175-183, 244-248`). `x-pm-appversion`, `x-pm-uid`, `Authorization` et le rafraîchissement de session sur 401 sont à la charge de l'hôte (cf. §8.2).
- `onProgress` est facultatif : s'il n'est jamais appelé, le SDK crédite le bloc entier à la fin (`SDK/internal/upload/apiService.ts:311-321`).
- Le même `httpClient` sert aux requêtes vers `baseUrl` et aux URL absolues de stockage des blocs (`BareURL`) (`SDK/internal/apiService/apiService.ts:215-231`).

### 2.3 `account: ProtonDriveAccount`

`SDK/interface/account.ts:3-45` [V] :

```ts
export interface ProtonDriveAccount {
    getOwnPrimaryAddress(): Promise<ProtonDriveAccountAddress>;
    getOwnAddresses(): Promise<ProtonDriveAccountAddress[]>;
    getOwnAddress(emailOrAddressId: string): Promise<ProtonDriveAccountAddress>;
    hasProtonAccount(email: string): Promise<boolean>;
    getPublicKeys(email: string, forceRefresh?: boolean): Promise<PublicKey[]>;
}
export interface ProtonDriveAccountAddress {
    email: string; addressId: string; primaryKeyIndex: number;
    keys: { id: string; key: PrivateKey }[];
}
```

- `PrivateKey`/`PublicKey` sont les `PrivateKeyReference`/`PublicKeyReference` de `@protontech/crypto` (`SDK/crypto/interface.ts:1-3`) : l'hôte doit donc **déverrouiller lui-même** les clefs d'adresse (clef utilisateur + jetons d'adresse) et les remettre sous forme d'objets du même module crypto.
- Usages : `keys[primaryKeyIndex]` pour signer (`SDK/internal/shares/manager.ts:98, 151-152, 193-194`) ; toutes les clefs de l'adresse pour déchiffrer le share (`SDK/internal/shares/cryptoService.ts:70, 79`) ; `getPublicKeys(email)` à chaque déchiffrement de nœud pour vérifier les signatures (`SDK/internal/nodes/cryptoService.ts:96-98, 114-116`) et à chaque téléchargement (`SDK/internal/download/cryptoService.ts:120-125`) → l'hôte a intérêt à mettre en cache (la CLI le fait en mémoire, `ACC/addresses.ts:27, 150-177`).

### 2.4 Caches

Alias : `ProtonDriveEntitiesCache = ProtonDriveCache<string>`, `ProtonDriveCryptoCache = ProtonDriveCache<CachedCryptoMaterial>` (`SDK/interface/index.ts:117-118`). Interface et contenu : §6. Le SDK fournit `MemoryCache` (« not recommended […] in production », `SDK/cache/memoryCache.ts:6-12`) et `NullCache` (`SDK/cache/index.ts:1-3`).

### 2.5 `openPGPCryptoModule: OpenPGPCrypto`

Interface de 24 opérations (`SDK/crypto/interface.ts:40-220` [V]) : `generatePassphrase`, `generateSessionKey`, `encryptSessionKey`, `encryptSessionKeyWithPassword`, `generateKey`, `encryptArmored`, `encryptAndSign`, `encryptAndSignArmored`, `encryptAndSignDetached`, `encryptAndSignDetachedArmored`, `sign` (avec `signatureContext`), `signArmored`, `verify`, `verifyArmored`, `decryptSessionKey`, `decryptArmoredSessionKey`, `decryptKey`, `decryptAndVerify`, `decryptAndVerifyDetached`, `decryptArmored`, `decryptArmoredAndVerify`, `decryptArmoredAndVerifyDetached`, `decryptArmoredWithPassword`.

Implémentation fournie : `new OpenPGPCryptoWithCryptoProxy(cryptoProxy: CryptoApiInterface)` (`SDK/crypto/openPGPCrypto.ts:9-12`). Paramètres observables : clefs générées en `type: 'ecc'`, `curve: 'ed25519Legacy'`, userID `{ name: 'Drive key' }`, `aeadProtect` selon `enableAead` (`:54-71`) ; passphrase = 32 octets aléatoires encodés en base64 (`:14-19`). La CLI initialise le proxy dans le même fil : `CryptoApi.init({}); CryptoProxy.setEndpoint(new CryptoApi(), …)` (`CLI/init.ts:102-106`).

### 2.6 `srpModule: SRPModule`

`SDK/crypto/interface.ts:5-27` [V] : `getSrp(version, modulus, serverEphemeral, salt, password)`, `getSrpVerifier(password)`, `computeKeyPassword(password, salt)`, `generateKeySalt()`. Obligatoire au constructeur, mais utilisé uniquement pour les liens publics protégés par mot de passe (`SDK/crypto/driveCrypto.ts:250-329`, `SDK/protonDriveClient.ts:282-288`) — pas pour les nœuds, l'upload ni le download [V].

### 2.7 `config?: ProtonDriveConfig`

`SDK/interface/config.ts:1-28`, valeurs par défaut `SDK/config.ts:18-24` [V] :

- `baseUrl?: string` — **sans schéma** ; défaut `'drive-api.proton.me'` ; le SDK préfixe `https://`.
- `language?: string` — défaut `'en'` ; envoyé dans l'en-tête `Language`.
- `clientUid?: string` — identifie le client pour les brouillons d'upload : un brouillon en conflit créé par le même `clientUid` est supprimé puis recréé automatiquement ; sinon erreur, sauf `overrideExistingDraftByOtherClient` (`SDK/interface/config.ts:16-27`, `SDK/internal/upload/manager.ts:274-307`).

### 2.8 `telemetry?: ProtonDriveTelemetry`

`SDK/interface/telemetry.ts:1-11` [V] : `{ getLogger(name: string): Logger; recordMetric(event: MetricEvent): void }`, `Logger = { debug, info, warn, error(msg, error?) }`. Défaut si absent : `new Telemetry()` (`SDK/protonDriveClient.ts:197-199`) = journal console niveau INFO **et métriques imprimées sur la console** (`SDK/telemetry.ts:84-88, 347-354`). Le SDK n'envoie lui-même rien à Proton : il appelle `recordMetric`, l'hôte décide (cf. §8.6). Événements : `apiRetrySucceeded`, `debounceLongWait`, `upload`, `download`, `decryptionError`, `verificationError`, `blockVerificationError`, `volumeEventsSubscriptionsChanged`, `performance` (`SDK/interface/telemetry.ts:13-145`).

### 2.9 `featureFlagProvider?: FeatureFlagProvider`

`isEnabled(flagName: FeatureFlags, signal?): Promise<boolean>` ; un seul drapeau, `FeatureFlags.DriveSmallFileUpload` (`SDK/interface/featureFlags.ts:5-11`). Défaut `NullFeatureFlagProvider` → `false` (`SDK/featureFlags.ts:6-11`) : l'upload « petit fichier » en une requête est donc **désactivé par défaut** [V].

### 2.10 `latestEventIdProvider?: LatestEventIdProvider`

`getLatestEventId(treeEventScopeId: string): Promise<string | null>` (`SDK/interface/events.ts:8-10`). Requis **seulement** par les abonnements dépréciés `subscribeToTreeEvents`/`subscribeToDriveEvents` (erreur explicite sinon, `SDK/internal/events/index.ts:79-83, 188-192`) ; la portée vaut `'core'` ou un `volumeId`. `iterateEvents` ne l'utilise pas [V].

### 2.11 Ce que le SDK ne fournit pas

Authentification, gestion de session, fournisseur d'adresses (`refs/sdk/README.md:77-83` [D]) ; en-tête `x-pm-appversion` ; persistance (caches, curseurs d'événements) ; toute logique de synchronisation, d'accès au système de fichiers local ou d'assainissement des noms [V, par absence].

---

## 3. Méthodes publiques utiles à un client de synchronisation

Toutes dans `SDK/protonDriveClient.ts`. Les paramètres `NodeOrUid` acceptent une entité ou son UID (`SDK/transformers.ts:41-54`). Les itérateurs sont des `AsyncGenerator` paresseux ; l'ordre n'est jamais garanti.

| Besoin | Méthode | Ligne |
|---|---|---|
| Racine « My files » | `getMyFilesRootFolder(): Promise<NodeEntity>` | `:469` |
| Enfants (UID) | `iterateFolderChildrenNodeUids(parentNodeUid, filterOptions?: { type?: NodeType }, signal?): AsyncGenerator<string>` | `:484` |
| Enfants (entités, **déprécié**) | `iterateFolderChildren(parentNodeUid, filterOptions?, signal?): AsyncGenerator<NodeEntity>` | `:516` |
| Nœuds par UID | `iterateNodes(nodeUids: NodeOrUid[], signal?): AsyncGenerator<MaybeMissingNode>` | `:552` |
| Un nœud | `getNode(nodeUid): Promise<NodeEntity>` | `:563` |
| Chaîne racine→nœud | `getNodeHierarchy(nodeUid): Promise<NodeEntity[]>` | `:577` |
| Taille d'un dossier | `getFolderSize(nodeUid, signal?): Promise<FolderSizeInfo>` | `:590` |
| Créer un dossier | `createFolder(parentNodeUid, name, modificationTime?: Date): Promise<NodeEntity>` | `:748` |
| Renommer | `renameNode(nodeUid, newName): Promise<NodeEntity>` | `:603` |
| Déplacer | `moveNodes(nodeUids, newParentNodeUid, signal?): AsyncGenerator<NodeResult>` | `:627` |
| Copier | `copyNodes(items: (NodeOrUid \| { uid; name })[], newParentNodeUid, signal?): AsyncGenerator<NodeResultWithNewUid>` | `:656` |
| Corbeille | `trashNodes(nodeUids, signal?)`, `restoreNodes(nodeUids, signal?)`, `deleteNodes(nodeUids, signal?)` : `AsyncGenerator<NodeResult>` | `:689, 707, 725` |
| Vider la corbeille | `emptyTrash(): Promise<void>` | `:730` |
| Lister la corbeille | `iterateTrashedNodeUids(signal?): AsyncGenerator<string>` ; `iterateTrashedNodes` déprécié | `:501, 538` |
| Upload | `getFileUploader(parentFolderUid, name, metadata: UploadMetadata, signal?): Promise<FileUploader>` ; `getFileRevisionUploader(nodeUid, metadata, signal?)` | `:1119, 1132` |
| Download | `getFileDownloader(nodeUid, signal?): Promise<FileDownloader>` ; `getFileRevisionDownloader(nodeRevisionUid: string, signal?)` | `:1059, 1067` |
| Nom libre | `getAvailableName(parentFolderUid, name, nodeType: NodeType): Promise<string>` | `:1152` |
| Événements | `iterateEvents(treeEventScopeId, lastEventId?, signal?): AsyncGenerator<DriveEvent>` ; `getEventScheduler(callback): Promise<EventScheduler>` ; dépréciés : `subscribeToTreeEvents`, `subscribeToDriveEvents` | `:391, 412, 430, 442` |
| Événements SDK | `onMessage(eventName: SDKEvent, callback: () => void): () => void` | `:369` |
| Révisions | `iterateRevisions(nodeUid, signal?)`, `restoreRevision(revisionUid)`, `deleteRevision(revisionUid)` | `:768, 783, 793` |
| Devices | `iterateDevices(signal?)`, `getDevice`, `createDevice(name, deviceType)`, `renameDevice`, `deleteDevice` | `:1167-1217` |

### 3.1 Racine

`getMyFilesRootFolder()` → `SharesManager.getRootIDs()` → `GET drive/v2/shares/my-files` (`SDK/internal/shares/apiService.ts:35-50`), IDs mémorisés en RAM pour la vie du client (`SDK/internal/shares/manager.ts:24, 50-52`), clef de share déchiffrée et mise au crypto-cache (`:60-61`), volume écrit au cache d'entités (`:62-68`), puis `getNode("volumeId~rootNodeId")` (`SDK/internal/nodes/nodesAccess.ts:82-86`) [V].

**Effet de bord** : si l'API répond « introuvable » (`NotFoundAPIError`), le SDK **crée un volume** (`POST drive/volumes`) avec la clef primaire de l'adresse primaire (`SDK/internal/shares/manager.ts:76-80, 96-114`, `SDK/internal/shares/apiService.ts:86-121`) [V].

### 3.2 Enfants d'un dossier

- `iterateFolderChildrenNodeUids` : charge d'abord le parent (`getNode`), puis pagine `GET drive/v2/volumes/{volumeId}/folders/{nodeId}/children?FoldersOnly=1&AnchorID=…` jusqu'à `More === false` (`SDK/internal/nodes/nodesAccess.ts:122-136`, `SDK/internal/nodes/apiService.ts:287-317`). Seul filtre accepté : `NodeType.Folder`, sinon `Error('Filter options supports only folders')` (`nodesAccess.ts:129-132`). **Toujours une requête réseau** : la liste des enfants n'est jamais servie du cache [V].
- `iterateFolderChildren` (déprécié) : même listing ; chaque enfant est servi du cache s'il y est et n'est pas périmé, sinon chargé par lots de 30 UID (`BATCH_LOADING_SIZE`, `nodesAccess.ts:40, 146-178`) via `POST drive/v2/volumes/{volumeId}/links` `{ LinkIDs }` (`apiService.ts:684-697`), déchiffrement avec une concurrence de 30 (`nodesAccess.ts:46, 305-310`). Les erreurs sont **différées** : tous les nœuds valides sont produits, puis `ProtonDriveError('Some items could not be loaded', { cause })` (`SDK/internal/batchLoading.ts:72-92`, `nodesAccess.ts:319-322`).
- Les brouillons d'upload (fichier sans révision active) sont filtrés (`apiService.ts:787-791`). Le code ne filtre pas les nœuds mis à la corbeille ; le comportement du serveur sur ce point n'est pas visible côté client (cf. Incertitudes).

### 3.3 Lecture de nœuds

- `getNode(uid)` : cache si présent et non `isStale`, sinon API (`nodesAccess.ts:88-103`). Nœud absent ou brouillon → `ValidationError('Item not found')` (`apiService.ts:162-170`).
- `iterateNodes(uids)` : produit `NodeEntity` ou `{ missingUid }` pour les UID que l'API ne renvoie plus (et les retire du cache) (`nodesAccess.ts:206-219, 324-331`). Par volume : lots de 100 `LinkIDs` (`API_NODES_BATCH_SIZE`, `apiService.ts:32, 230`), jusqu'à 15 volumes en parallèle (`API_CONCURRENCY`, `:29, 213`).
- `getNodeHierarchy(uid)` : remonte `parentUid` jusqu'à la racine, avec détection de boucle (`nodesAccess.ts:105-116`).
- `getFolderSize(uid)` : `GET drive/volumes/{volumeId}/folders/{nodeId}/calculate-descendents-size` → `{ size, numberOfDescendants }`, actifs **et** corbeille (`apiService.ts:576-588`, `SDK/interface/nodes.ts:230-241`).

### 3.4 `createFolder`

`SDK/internal/nodes/nodesManagement.ts:356-388` [V] : valide le nom, charge parent + clefs, génère clef de nœud, clef de hachage, nom chiffré, hash de nom et, si `modificationTime` est fourni, un XAttr `{ Common: { ModificationTime } }` (`SDK/internal/nodes/extendedAttributes.ts:54-63`), puis `POST drive/v2/volumes/{volumeId}/folders` (`apiService.ts:536-574`). Retourne une entité **construite localement** (`creationTime: new Date()`, `nodesManagement.ts:401-441`) ; les clefs vont au crypto-cache (`:386`).
Erreurs : `ValidationError` (nom vide ou > 255, `SDK/internal/nodes/validations.ts:5-23`), `ValidationError('Creating folders in non-folders is not allowed')` (`nodesManagement.ts:361-363`), `NodeWithSameNameExistsValidationError` avec `existingNodeUid` tiré de `Details.ConflictLinkID` (`apiService.ts:568-571, 740-756`).

### 3.5 `renameNode`

`nodesManagement.ts:47-107` [V] : `PUT drive/v2/volumes/{volumeId}/links/{nodeId}/rename` avec `Name`, `NameSignatureEmail`, `Hash`, `OriginalHash` (`apiService.ts:350-386`). `OriginalHash` sert de garde de concurrence : si le nœud a changé côté serveur, l'API renvoie le code 2000, converti en `NodeOutOfSyncError` (sous-classe **interne** de `ValidationError`, `SDK/internal/nodes/errors.ts:3-5`) et le cache est marqué périmé (`nodesManagement.ts:88-96`). Renommer la racine : `ValidationError('Renaming root item is not allowed')` (`:59-61`). **Conflit de nom** : aucun mappage spécifique dans `renameNode` → `ValidationError` simple avec `code === 2500` (`SDK/internal/apiService/errors.ts:70, 84`). Retourne une copie locale mise à jour.

### 3.6 `moveNodes`

`nodesManagement.ts:109-195` [V] : **séquentiel**, un résultat par nœud. Par nœud : rechiffrement de la passphrase et du nom pour le nouveau parent, nouveau hash, puis `PUT drive/v2/volumes/{volumeId}/links/{nodeId}/move` avec `ParentLinkID`, `NodePassphrase`, `Name`, `Hash`, `OriginalHash`, `ContentHash: null` (+ `NodePassphraseSignature`/`SignatureEmail` seulement si l'auteur de la clef est anonyme) (`apiService.ts:388-431`). Seul le `nodeId` du parent cible est envoyé, dans l'URL du volume source : **même volume uniquement** (`:405-410`) ; la doc dit « Only move withing the same section is supported » (`SDK/protonDriveClient.ts:617-620`).
Erreurs portées par `NodeResult` : « Moving root item is not allowed », « Moving item to a non-folder is not allowed » (`nodesManagement.ts:146-151`), « Cannot move item without a valid name, please rename the item first » (`SDK/internal/nodes/cryptoService.ts:866-870`), `NodeWithSameNameExistsValidationError` (`apiService.ts:427-430`). `AbortError` est levée par le générateur (`nodesManagement.ts:112-114`).

### 3.7 `copyNodes`

Séquentiel ; copie **côté serveur** sans transfert de contenu : `POST drive/volumes/{volumeId}/links/{nodeId}/copy` avec `TargetVolumeID`, `TargetParentLinkID`, passphrase et nom rechiffrés (`apiService.ts:433-474`, `nodesManagement.ts:198-281`) ; nom optionnel par élément. Remarque de lecture : l'UID retourné est construit avec le volume **source** (`apiService.ts:473`), ce qui paraît faux pour une copie inter-volumes [S].

### 3.8 Corbeille

- `trashNodes` → `POST drive/v2/volumes/{volumeId}/trash_multiple` ; `restoreNodes` → `PUT …/trash/restore_multiple` ; `deleteNodes` (suppression **définitive** de nœuds déjà à la corbeille, « Only the owner can do that », `SDK/protonDriveClient.ts:713`) → `POST …/trash/delete_multiple` ; corps `{ LinkIDs }` (`apiService.ts:476-520`). Regroupement par volume, lots de 100, séquentiels (`:904-929`). Erreurs par élément lues dans `Responses[].Response.{Code, Error}` (`:716-738`) ; un échec de la requête entière sort du générateur. Cache : nœud marqué périmé après trash/restore, retiré après delete (`nodesManagement.ts:283-308`).
- `emptyTrash()` → `DELETE drive/volumes/{volumeId}/trash` sur le volume propre (`apiService.ts:490-492`, `nodesManagement.ts:131-135`) ; pas de mise à jour du cache [V].
- `iterateTrashedNodeUids()` : volume propre seulement ; `GET drive/volumes/{volumeId}/trash?Page=n` jusqu'à une page vide (`apiService.ts:320-348`, `nodesAccess.ts:138-141`).

### 3.9 Upload

Obtention : `getFileUploader` / `getFileRevisionUploader` **attendent une place dans la file d'upload**, sans appel réseau (`SDK/internal/upload/index.ts:49-111`). La place n'est rendue qu'à la fin d'un upload démarré (`:64-66`, `SDK/internal/upload/fileUploader.ts:137-142, 209`) : un uploader obtenu mais jamais démarré conserve sa place [V, lecture].

`UploadMetadata` (`SDK/interface/upload.ts:3-55`) :

```ts
type UploadMetadata = {
    mediaType: string;
    expectedSize: number | null;   // null = taille inconnue : désactive les contrôles de taille
    expectedSha1?: string;         // hex 40 car. ; mismatch -> IntegrityError
    modificationTime?: Date;       // chiffré dans les XAttr
    additionalMetadata?: object;   // JSON, chiffré dans les XAttr ; clef « Common » interdite
    overrideExistingDraftByOtherClient?: boolean;
};
interface FileUploader {
    uploadFromStream(stream: ReadableStream, thumnbails: Thumbnail[], onProgress?: (uploadedBytes: number) => void): Promise<UploadController>;
    uploadFromFile(fileObject: File, thumnbails: Thumbnail[], onProgress?): Promise<UploadController>;
}
interface UploadController { pause(): void; resume(): void; completion(): Promise<{ nodeRevisionUid: string; nodeUid: string }>; }
```

Déroulé (chemin en flux) [V] :

1. Brouillon : `POST drive/v2/volumes/{v}/files` avec nom chiffré, `Hash`, `MIMEType`, `ClientUID`, `IntendedUploadSize` (arrondi à 100 000 octets, `null` en dessous), clef de nœud, passphrase, `ContentKeyPacket` + signature, `SignatureAddress` (`SDK/internal/upload/apiService.ts:83-135`). Pour une nouvelle révision : `POST drive/v2/volumes/{v}/files/{l}/revisions` avec `CurrentRevisionID`, `ClientUID`, `IntendedUploadSize` (`:137-161`).
2. Données de vérification : `GET drive/v2/volumes/{v}/links/{l}/revisions/{r}/verification` (`:163-176`).
3. Blocs : lecture du flux par tranches de 4 MiB, SHA-1 du clair au fil de l'eau, chiffrement + signature détachée chiffrée, **re-déchiffrement de contrôle** de chaque bloc et jeton de vérification = XOR du code de vérification et des premiers octets chiffrés (`SDK/internal/upload/cryptoService.ts:138-164, 203-231`), SHA-256 du chiffré ; demande de liens `POST drive/blocks` (`apiService.ts:200-255`) ; envoi `POST <BareURL>` en multipart (champ `Block`) avec `pm-storage-token` (`:301-322`).
4. Commit : `PUT drive/v2/volumes/{v}/files/{l}/revisions/{r}` avec `ManifestSignature` (signature du manifeste = concaténation des SHA-256 des vignettes triées par type puis des blocs triés par index, `SDK/internal/upload/streamUploader.ts:706-714`), `SignatureAddress`, `XAttr`, `ChecksumVerified`, `Photo: null` (`apiService.ts:257-278`). XAttr écrit : `{ Common: { ModificationTime, Size, BlockSizes, Digests: { SHA1 } }, …additionalMetadata }` (`SDK/internal/nodes/extendedAttributes.ts:86-114`). `ChecksumVerified` vaut vrai seulement si `expectedSha1` a été fourni et concorde (`streamUploader.ts:670-672`).

Contrôles d'intégrité avant commit (`streamUploader.ts:632-673`) : nombre de blocs et taille totale si `expectedSize !== null`, SHA-1 si `expectedSha1` → `IntegrityError`.

Reprises internes : chiffrement d'un bloc retenté 1 fois (`MAX_BLOCK_ENCRYPTION_RETRIES`, `:76, 315-354`) ; envoi d'un bloc retenté jusqu'à 3 fois (`MAX_BLOCK_UPLOAD_RETRIES`, `:82, 564-567`) ; jeton expiré (HTTP 404) → nouveau jeton (`:538-558`) ; `TimeoutError` → parallélisme réduit à 1 bloc puis nouvelle tentative, sans compteur (`:531-536, 578-597`). Si le commit échoue, le SDK vérifie si la révision est malgré tout active avant de conclure à l'échec (`SDK/internal/upload/manager.ts:405-427`).

Échec : le brouillon est supprimé (`fileUploader.ts:137-142, 223-225, 296-298` ; `apiService.ts:280-299`). **Pas de reprise** : « The file uploader is not reusable. If the upload is interrupted, a new file uploader must be created. » (`SDK/protonDriveClient.ts:1099-1100`). La doc ajoute : « Client should not automatically retry the upload if it fails. The upload should be initiated by the user again. » (`:1102-1105`) [D].

Conflit de nom à la création (`SDK/internal/upload/manager.ts:255-328`) : code 2500 avec `Details.{ConflictLinkID, ConflictRevisionID?, ConflictDraftRevisionID?, ConflictDraftClientUID?}`. Si le conflit est un brouillon de **notre** `clientUid` (ou si `overrideExistingDraftByOtherClient`), le brouillon est supprimé et la création retentée ; sinon `NodeWithSameNameExistsValidationError(message, code, existingNodeUid, isUnfinishedUpload)` (`SDK/errors.ts:73-85`). Le **nom n'est pas validé côté client** dans le chemin d'upload (aucun appel à `validateNodeName` dans `SDK/internal/upload/`) [V].

Progression : `onProgress` reçoit un cumul d'octets **chiffrés** envoyés, qui peut reculer lors d'une nouvelle tentative de bloc (`streamUploader.ts:40-57, 155-160`).

### 3.10 Download

Obtention : `getFileDownloader(nodeUid)` attend une place (5 téléchargements simultanés), puis charge le nœud et ses clefs (`SDK/internal/download/index.ts:31-69`). Erreurs : `ValidationError` « Cannot download a folder », « This file has missing crypto material », « This file has no version available to download ». Même remarque que pour l'upload : la place n'est rendue qu'à la fin d'un téléchargement démarré (`:54`, `SDK/internal/download/fileDownloader.ts:269-272`).

```ts
interface FileDownloader {
    getClaimedSizeInBytes(): number | undefined;
    downloadToStream(streamFactory: WritableStream, onProgress?: (downloadedBytes: number) => void): DownloadController;
    unsafeDownloadToStream(streamFactory: WritableStream, onProgress?): DownloadController;   // sans vérifications, débogage
    getSeekableStream(): SeekableReadableStream;                                              // accès aléatoire, sans vérification
}
interface DownloadController { pause(): void; resume(): void; completion(): Promise<void>; isDownloadCompleteWithSignatureIssues(): boolean; }
```
(`SDK/interface/download.ts:1-98`)

Déroulé (`fileDownloader.ts:177-273`) [V] : liste des blocs par pages de 20 via `GET drive/v2/volumes/{v}/files/{l}/revisions/{r}?PageSize=20&FromBlockIndex=n` (`SDK/internal/download/apiService.ts:7, 25-74`) ; chaque bloc : `GET <BareURL>` avec `pm-storage-token`, lu entièrement en mémoire, **SHA-256 du chiffré comparé au hash fourni par l'API** (`SDK/internal/download/cryptoService.ts:70-80`), déchiffrement avec la clef de session de contenu **sans vérification de signature par bloc** (`:32-51`) ; écriture **dans l'ordre** dans le `WritableStream` ; en fin de fichier, vérification de la **signature du manifeste** avec les clefs publiques de l'auteur du contenu, ou la clef de nœud si anonyme (`:82-125`).

- Échec de la signature du manifeste : toutes les données ont **déjà été écrites**, `completion()` rejette avec `IntegrityError` et `isDownloadCompleteWithSignatureIssues()` devient vrai — au client de décider de garder ou non le fichier (`fileDownloader.ts:260-264`, `SDK/interface/download.ts:65-80`).
- Le SDK **ne compare pas** le contenu déchiffré à `claimedDigests.sha1` ni à `claimedSize` (aucune occurrence dans `SDK/internal/download/`) [V]. La CLI ajoute ce contrôle (§8.7).
- Le SDK ne ferme pas le flux d'écriture, il relâche seulement le verrou (`fileDownloader.ts:252-258`).
- Reprises internes : un bloc est retenté 1 fois (`:345-349`) ; jeton expiré (HTTP 404) → nouveau jeton (`:331-339`). Pas de reprise d'un téléchargement interrompu ; même consigne « Client should not automatically retry » (`SDK/protonDriveClient.ts:1035-1038`) [D].
- `getSeekableStream()` exige `claimedBlockSizes` dans les XAttr et lève sinon (`fileDownloader.ts:71-85`).

### 3.11 `getAvailableName`

`nodesManagement.ts:450-487` [V] : calcule les hash HMAC de `name`, puis de `nom (1).ext` … par lots de 10 (`AVAILABLE_NAME_BATCH_SIZE`), jusqu'à l'index 1000 (`AVAILABLE_NAME_LIMIT`), et interroge `POST drive/v2/volumes/{v}/links/{parent}/checkAvailableHashes` `{ Hashes, ClientUID }` (`apiService.ts:628-658`). Retourne le nom correspondant au premier hash libre renvoyé. Format : `name (i).ext` pour fichiers/photos, `name (i)` pour dossiers/albums (`SDK/internal/nodes/nodeName.ts:4-26`). Échec : `ValidationError('Could not find an available name')`. La numérotation part de **1** (`:459-464`), bien que la doc publique cite `file (2).txt` (`SDK/protonDriveClient.ts:1147`).

### 3.12 Devices

`SDK/interface/devices.ts:4-21` : `Device = { uid, type: DeviceType, name: Result<string, Error | InvalidNameError>, rootFolderUid, creationTime, lastSyncTime?, shareId (déprécié) }`, `DeviceType = Windows | MacOS | Linux`.

- `iterateDevices()` : `GET drive/devices`, puis lecture des nœuds racine pour le nom (`SDK/internal/devices/manager.ts:40-61`, `SDK/internal/devices/apiService.ts:32-44`). `rootFolderUid = VolumeID~Share.LinkID` : un device est un dossier racine supplémentaire **dans le volume de l'utilisateur**, avec son propre share.
- `createDevice(name, type)` : génère clef de share, clef de nœud racine, nom chiffré, clef de hachage (`SDK/internal/devices/cryptoService.ts:16-69`), `POST drive/devices` avec `Device: { Type, SyncState: 0 }` (`apiService.ts:63-117`).
- `renameDevice` : renomme le nœud racine (`manager.ts:93-113`) ; `deleteDevice` : `DELETE drive/devices/{id}`.
- Le type d'API `DeviceDataDto3` accepte `SyncState` et `LastSyncTime` en mise à jour (`SDK/internal/apiService/driveTypes.ts:3881-3889`), mais **le SDK TS n'expose aucune méthode pour les écrire** : son seul `PUT drive/devices/{id}` sert à effacer l'ancien nom (`apiService.ts:52-61`, commentaire « Web clients do not update Device fields, that is only for desktop clients ») [V].
- Découverte de nouveaux devices : par les événements de la portée « My Files », nœuds sans parent (`SDK/protonDriveClient.ts:1162-1163`) [D].

### 3.13 Divers

`iterateRevisions` (liste non mise en cache, non paginée, états Active/Superseded, `apiService.ts:600-610`), `restoreRevision`, `deleteRevision`, `iterateThumbnails`, partage (`shareNode`, `iterateSharedNodeUids`, invitations, bookmarks…), `reportRecentlyAccessed`, et `experimental.*` (`getNodeUrl`, `getDocsKey`, `processCoreEvent`, `authURLAccess`, `initSearch`…, `SDK/protonDriveClient.ts:93-182`).

---

## 4. Types

### 4.1 UID

Chaînes composées avec `~` (`SDK/internal/uids.ts:68-78`) [V] : nœud `volumeId~nodeId` (`:9-16`), révision `volumeId~nodeId~revisionId` (`:18-25`), vignette `volumeId~nodeId~thumbnailId`, invitation/membre/URL `shareId~id`, device = `deviceId` brut (`:1-7`). `splitUid` lève si le nombre de parties est faux. `treeEventScopeId` d'un nœud = son `volumeId` (`SDK/internal/nodes/nodesAccess.ts:401, 545`). La CLI reconnaît un UID de nœud par `^([a-zA-Z0-9=_-]{88,108}|[a-zA-Z0-9_-]{22})~(…idem…)$` (`CLI/cli/paths.ts:462-464`).

### 4.2 `NodeEntity` et nœud dégradé

`SDK/interface/nodes.ts:31-131` [V] :

```ts
type NodeEntity = {
    uid: string; parentUid?: string;
    name: Result<string, Error | InvalidNameError>;
    keyAuthor: Author; nameAuthor: Author;
    directRole: MemberRole; membership?: Membership;
    ownedBy: { email?: string; organization?: string };
    type: NodeType;                 // 'file' | 'folder' | 'album' | 'photo'
    mediaType?: string;
    isShared: boolean; isSharedByUrl: boolean; deprecatedShareId?: string;
    creationTime: Date;             // serveur
    modificationTime: Date;         // serveur (« renamed, moved, etc. »)
    trashTime?: Date;
    totalStorageSize?: number;      // toutes révisions, taille chiffrée
    activeRevision?: Revision;      // fichiers
    folder?: { claimedModificationTime?: Date; isImported: boolean };
    treeEventScopeId: string;
    errors?: unknown[];
};
type MaybeMissingNode = NodeEntity | MissingNode;   // MissingNode = { missingUid: string }
type InvalidNameError = { name: string; error: string };
```

- **Il n'existe plus de type `MaybeNode` ni `DegradedNode`** : fusionnés en 0.17.0 (`refs/sdk/client/js/CHANGELOG.md:132`). Les commentaires de `SDK/interface/nodes.ts:7, 24, 26` et `SDK/transformers.ts:45, 49` les citent encore, mais aucun type de ce nom n'est défini (recherche textuelle) [V].
- La dégradation est portée champ par champ : `name` en erreur (`Error` de déchiffrement ou `InvalidNameError` avec le nom brut), `Author` en erreur, `errors` pour ce qui ne relève d'aucun champ (clef de nœud, clef de hachage, clef de contenu, XAttr) (`SDK/interface/nodes.ts:116-130`, `SDK/internal/nodes/cryptoService.ts:127-167, 169-215, 301`). Parent indéchiffrable → nœud entièrement dégradé (`nodesAccess.ts:338-349, 374-403`).
- **Validation du nom à la lecture** : `validateNodeName` ne contrôle que « non vide » et « ≤ 255 » (`SDK/internal/nodes/validations.ts:5-23`) — pas les `/`, malgré les commentaires `@throws … contains a slash` de `SDK/protonDriveClient.ts:600, 745` (le CHANGELOG 0.15.1 note « Remove slash validation name after decryption », `CHANGELOG.md:156-159`). Et dans `parseNode`, le résultat validé `nodeName` n'est affecté que dans la branche **dossier** (`nodesAccess.ts:584-587`) ; la branche **fichier** renvoie `...unparsedNode` sans `name: nodeName` (`:547-578`) : un nom de fichier vide ou trop long ressort donc en `ok` [V, lecture]. Un client qui écrit sur disque doit assainir lui-même (`/`, `.`, `..`, octet nul…) ; la CLI le fait (`CLI/commands/fileSystem/downloadPathValidation.ts:5-106`).

### 4.3 `Revision` / `activeRevision`

`SDK/interface/nodes.ts:188-219` [V] :

```ts
type Revision = {
    uid: string; state: RevisionState;       // 'active' | 'superseded'
    creationTime: Date;                       // serveur
    contentAuthor: Author;
    storageSize: number;                      // taille chiffrée côté serveur
    isImported: boolean;
    claimedSize?: number;                     // XAttr Common.Size
    claimedModificationTime?: Date;           // XAttr Common.ModificationTime (ISO 8601)
    claimedDigests?: { sha1?: string; sha1Verified: boolean };   // XAttr Common.Digests.SHA1
    claimedAdditionalMetadata?: object;       // reste des XAttr
};
```

- « claimed » = déclaré par le client qui a uploadé, chiffré, invérifiable par le serveur ; peut manquer ou être faux (`SDK/interface/download.ts:3-9`). Analyse des XAttr : `SDK/internal/nodes/extendedAttributes.ts:116-220` (tolérante : champ invalide → ignoré avec avertissement).
- `sha1Verified` reflète le drapeau serveur `ChecksumVerified` (« verified by the client during upload », `SDK/internal/apiService/driveTypes.ts:4638-4639`). Il est repris pour les révisions lues par les points d'accès de révisions (`SDK/internal/nodes/apiService.ts:945`) mais **pas** dans la conversion des métadonnées de liens (`:803-817`) : via `getNode`/`iterateNodes`/`iterateFolderChildren`, `activeRevision.claimedDigests.sha1Verified` vaut donc toujours `false` (`nodesAccess.ts:569-572`) [V, lecture].
- `claimedBlockSizes` et `thumbnails` existent en interne (`SDK/internal/nodes/interface.ts:205-208`) mais ne sont pas exposés (`SDK/transformers.ts:159-172`).

### 4.4 Auteurs et vérification de signature

`SDK/interface/author.ts:12-29` [V] : `Author = Result<string | AnonymousUser, UnverifiedAuthorError>`, `AnonymousUser = null`, `UnverifiedAuthorError = { claimedAuthor?: string | null; error: string }`.

- `keyAuthor` agrège : signature de la passphrase de la clef de nœud, de la clef de contenu, de la clef de hachage, des XAttr de dossier ; la première en échec l'emporte (`SDK/internal/nodes/cryptoService.ts:264-283`).
- `nameAuthor` : signature du nom ; `contentAuthor` : signature des XAttr de la révision, utilisée comme indicateur anticipé, la signature du manifeste n'étant vérifiable qu'après téléchargement (`:581-599`).
- Nœud sans `SignatureEmail` (upload anonyme par lien public) : vérifié avec la clef du parent ; auteur `ok(null)` (`:100-117`, `SDK/internal/nodes/cryptoReporter.ts:126-145`).
- Tolérances historiques : nom non signé avant 2021-01-01 (`cryptoService.ts:364-370`), clef de hachage non signée avant 2021-08-01 (`:552-558`), repli sur toutes les clefs d'adresse pour la clef de contenu des nœuds d'avant 2023 dans le volume propre (`:666-708`).
- La doc demande de vérifier l'auteur du contenu avant téléchargement et d'avertir l'utilisateur en cas de problème (`SDK/protonDriveClient.ts:1031-1033`) [D].

### 4.5 `Result`, résultats par lot, erreurs

- `Result<T, E> = { ok: true; value: T } | { ok: false; error: E }`, aides `resultOk`, `resultError` (`SDK/interface/result.ts:1-9`).
- `NodeResult = { uid; ok: true } | { uid; ok: false; error: Error }` ; `NodeResultWithNewUid` ajoute `newUid` (`SDK/interface/nodes.ts:224-225`).
- Erreurs **publiques** (`SDK/errors.ts`) : `ProtonDriveError` (base) ; `AbortError` ; `ValidationError { code?, details? }` ; `NodeWithSameNameExistsValidationError { existingNodeUid?, isUnfinishedUpload }` ; `ServerError { statusCode?, code? }` ; `RateLimitedError` (`code = 429`) ; `ConnectionError` ; `DecryptionError` ; `IntegrityError { debug? }`. « When SDK throws an error and it is not `ProtonDriveError`, it is unhandled error by the SDK and usually indicates bug » (`:12-13`).
- Erreurs **internes non exportées**, détectables seulement par `error.name` ou par leur classe mère : `APIHTTPError { statusCode }`, `APICodeError { code, debug? }` (`ServerError`), `NotFoundAPIError`, `InvalidRequirementsAPIError` (`ValidationError`) (`SDK/internal/apiService/errors.ts:90-121`), `NodeOutOfSyncError`, `SignatureVerificationError`.
- `ConnectionError` est déclarée mais **jamais instanciée** par le SDK (seule occurrence de `new ConnectionError` : un test) ; les erreurs brutes du `httpClient` ressortent telles quelles après les tentatives (`SDK/internal/apiService/apiService.ts:339-346`) [V].

---

## 5. Service API (`SDK/internal/apiService/`)

### 5.1 URL et en-têtes

- Base par défaut : `https://drive-api.proton.me` (`SDK/config.ts:20`) ; URL = `${baseUrl}/${chemin}` (`apiService.ts:186`). Les routes `core/…` passent par le même hôte (`SDK/internal/events/apiService.ts:39, 45`).
- En-têtes posés par le SDK (JSON) : `Accept: application/vnd.protonmail.v1+json`, `Language`, `x-pm-drive-sdk-version: js@<VERSION>`, `Content-Type: application/json` (omis pour `FormData`) (`apiService.ts:175-183`). Blocs : `pm-storage-token`, `Language`, `x-pm-drive-sdk-version` (`:244-248`).
- À la charge de l'hôte : `x-pm-appversion`, `x-pm-uid`, `Authorization: Bearer …`, gestion du 401. `HTTPErrorCode.UNAUTHORIZED = 401` est déclaré (`errorCodes.ts:3`) mais le SDK ne traite pas ce statut.
- Un commentaire prévoit un en-tête de priorité non implémenté (`apiService.ts:271-275`).

### 5.2 Politique de retry (`apiService.ts:15-82, 276-406`) [V]

| Situation | Comportement | Constantes |
|---|---|---|
| Signal déjà annulé | `AbortError('Request aborted')` | `:289-291` |
| Erreur `name === 'OfflineError'` | attendre 5 s et réessayer, **sans limite** ; au 10ᵉ échec consécutif, événement SDK `transfersPaused` ; `transfersResumed` au premier succès | `OFFLINE_RETRY_DELAY_SECONDS = 5`, `TOO_MANY_SUBSEQUENT_OFFLINE_ERRORS = 10` (`:320-325, 456-470`) |
| `name === 'TimeoutError'` | 3 tentatives au total, 1 s entre deux | `MAX_TIMEOUT_ERROR_RETRY_ATTEMPTS = 3`, `SERVER_ERROR_RETRY_DELAY_SECONDS = 1` (`:327-331`) |
| Erreur réseau (`isNetworkError`) | 3 tentatives au total, 5 s entre deux | `MAX_NETWORK_ERROR_RETRY_ATTEMPTS = 3`, `NETWORK_ERROR_RETRY_DELAY_SECONDS = 5` (`:333-337`) |
| Autre exception | 1 nouvelle tentative après 1 s, puis l'erreur brute est relancée | `GENERAL_RETRY_DELAY_SECONDS = 1` (`:339-346`) |
| HTTP 429 | attendre `parseInt(Retry-After)` secondes, ou 10 s si absent/0/non numérique, puis réessayer **sans limite par requête** | `DEFAULT_429_RETRY_DELAY_SECONDS = 10` (`:359-363`) |
| 50 réponses 429 consécutives (compteur global à l'instance, remis à zéro par toute réponse non-429) | toute requête lève immédiatement `RateLimitedError` tant que moins de 60 s se sont écoulées depuis le dernier 429 ; événements `requestsThrottled` / `requestsUnthrottled` | `TOO_MANY_SUBSEQUENT_429_ERRORS = 50`, `…_TIMEOUT_IN_SECONDS = 60` (`:303-306, 408-436`) |
| HTTP 5xx | 1 nouvelle tentative après 1 s ; ensuite la réponse est convertie en erreur | (`:370-378`) |
| 10 réponses 5xx consécutives (compteur global) | `ServerError('Too many server errors, please try again later')` pendant 60 s | `TOO_MANY_SUBSEQUENT_SERVER_ERRORS = 10` (`:299-302, 438-454`) |
| Succès après tentative | métrique `apiRetrySucceeded` (sauf si l'échec précédent était timeout/hors-ligne/réseau) | (`:380-401`) |

Il n'y a **ni backoff exponentiel ni jitter** dans ce service ; `Retry-After` au format date HTTP n'est pas géré (`parseInt`). Le seul backoff croissant du SDK est celui du gestionnaire d'événements déprécié (Fibonacci, §7.3). Le commentaire d'en-tête de la classe attribue aux erreurs réseau le délai « SERVER_ERROR_RETRY_DELAY_SECONDS » (`:94`) alors que le code applique 5 s [V].

### 5.3 Timeouts et parallélisme

- Timeouts : 30 s (métadonnées), 600 s (bloc) (`:15, 20`).
- Aucune limite globale de requêtes simultanées dans `DriveAPIService` ; les bornes sont par module [V] :

| Borne | Valeur | Référence |
|---|---|---|
| Volumes interrogés en parallèle pour les métadonnées | 15 | `SDK/internal/nodes/apiService.ts:29` |
| `LinkIDs` par requête de métadonnées, et par requête trash/restore/delete | 100 | `:32` |
| UID par lot de chargement | 30 | `SDK/internal/nodes/nodesAccess.ts:40` |
| Déchiffrements de nœuds simultanés | 30 | `:46` |
| Uploads de fichiers simultanés | 5, et taille attendue cumulée < 40 MiB | `SDK/internal/upload/queue.ts:11, 20` |
| Blocs en cours d'envoi / chiffrés en attente par fichier | 5 / 15 | `SDK/internal/upload/streamUploader.ts:63, 69` |
| Téléchargements simultanés | 5 | `SDK/internal/download/queue.ts:17` |
| Blocs simultanés par fichier téléchargé | 10 | `SDK/internal/download/fileDownloader.ts:22` |
| Blocs par page de révision | 20 | `SDK/internal/download/apiService.ts:7` |
| Vignettes par requête | 30 | `:8` |
| `moveNodes`, `copyNodes` | 1 à la fois | `SDK/internal/nodes/nodesManagement.ts:109, 197` |
| Attente anti-doublon sur un même nœud | 5 s max | `SDK/internal/nodes/debouncer.ts:11` |

### 5.4 Enveloppe JSON et codes

- Succès : champ `Code` ∈ {1000 `OK`, 1001 `OK_MANY`, 1002 `OK_ASYNC`} (`errorCodes.ts:9-20`) ; 1002 est journalisé comme « deferred action » (`apiService.ts:203-205`).
- Erreur : `{ Code, Error, Details, Exception?, message?, file?, line?, trace? }` (`errors.ts:29-38`). Opérations multiples : `Responses: [{ LinkID, Response: { Code, Error } }]` (`SDK/internal/nodes/apiService.ts:708-738`).
- Conversion (`errors.ts:6-88`) [V] :

| Cas | Erreur |
|---|---|
| HTTP 404, ou corps illisible | `APIHTTPError(statusText, status)` (404 volontairement distinct de « introuvable ») |
| `Code` 2501 `NOT_EXISTS` | `NotFoundAPIError` (→ `ValidationError`) |
| `Code` 2000 `INVALID_REQUIREMENTS` | `InvalidRequirementsAPIError` (→ `ValidationError`) |
| 2001 `INVALID_VALUE`, 2011 `NOT_ENOUGH_PERMISSIONS`, 2026 `NOT_ENOUGH_PERMISSIONS_TO_GRANT_PERMISSIONS`, 2500 `ALREADY_EXISTS`, 200001 `INSUFFICIENT_QUOTA`, 200002 `INSUFFICIENT_SPACE`, 200003 `MAX_FILE_SIZE_FOR_FREE_USER`, 200004 `MAX_PUBLIC_EDIT_MODE_FOR_FREE_USER`, 200100 `INSUFFICIENT_VOLUME_QUOTA`, 200101 `INSUFFICIENT_DEVICE_QUOTA`, 200201 `ALREADY_MEMBER_OF_SHARE_IN_VOLUME_WITH_ANOTHER_ADDRESS`, 200300 `TOO_MANY_CHILDREN`, 200301 `NESTING_TOO_DEEP`, 200600/200601/200602 (quotas d'invitations/partages), 200800 `INSUFFICIENT_BOOKMARKS_QUOTA` | `ValidationError(message, code, details)` |
| Autre code | `APICodeError(message, code, debug \|\| details)` (→ `ServerError`) |

Liste complète des codes connus : `errorCodes.ts:17-41`.

---

## 6. Cache

### 6.1 Interface (`SDK/cache/interface.ts:16-104`) [V]

```ts
export interface ProtonDriveCache<T> {
    clear(): Promise<void>;
    setEntity(key: string, value: T, tags?: string[]): Promise<void>;
    getEntity(key: string): Promise<T>;                             // lève si absent
    iterateEntities(keys: string[]): AsyncGenerator<EntityResult<T>>;
    iterateEntitiesByTag(tag: string): AsyncGenerator<EntityResult<T>>;
    removeEntities(keys: string[]): Promise<void>;                  // sans effet si absent
}
export type EntityResult<T> = { key: string; ok: true; value: T } | { key: string; ok: false; error: string };
```

Modèle : clef → valeur opaque + étiquettes en clair pour la recherche ; `setEntity` remplace les étiquettes précédentes. Le SDK n'appelle jamais `clear()` lui-même (recherche textuelle) [V].

### 6.2 Cache d'entités (`T = string`, JSON sérialisé par le SDK)

| Clef | Valeur | Étiquettes | Référence |
|---|---|---|---|
| `node-<uid>` | `JSON.stringify` du nœud déchiffré interne : **nom en clair**, `encryptedName`, `hash`, auteurs, rôle, dates, `activeRevision` (taille, date, SHA-1, tailles de blocs, vignettes), `isStale`, drapeaux `thirdParty`/`sdk` | `volume:<volumeId>` ; `nodeParentUid:<parentUid>` ou `nodeRoot:<volumeId>` ; `nodeTrashed` si à la corbeille | `SDK/internal/nodes/cache.ts:6-10, 33-49, 217-230` |
| `volume-<volumeId>` | `{ volumeId, shareId, rootNodeId, creatorEmail, addressId }` ; « There is no cache invalidation » | — | `SDK/internal/shares/cache.ts:10, 21-25, 48-54` |
| `sharing-sharedByMe-nodeUids`, `sharing-sharedWithMe-nodeUids` | UID séparés par des virgules | — | `SDK/internal/sharing/cache.ts:117-133` |

« The cache of node metadata should not contain any crypto material » (`SDK/internal/nodes/cache.ts:22`) : pas de clefs, mais des **métadonnées déchiffrées** (noms, e-mails, SHA-1). La protection au repos relève de l'hôte.

### 6.3 Crypto-cache (`T = CachedCryptoMaterial`, objets non sérialisés)

`SDK/interface/index.ts:119-137` [V] :

```ts
type CachedCryptoMaterial = {
    nodeKeys?: {
        passphrase: string;                 // passphrase de la clef de nœud, en clair
        key: PrivateKey;                    // clef privée déverrouillée
        passphraseSessionKey: SessionKey;   // clef de session en clair
        contentKeyPacket?: Uint8Array; contentKeyPacketSessionKey?: SessionKey;
        hashKey?: Uint8Array;
    };
    shareKey?: { key: PrivateKey; passphraseSessionKey: SessionKey };
    publicShareKey?: { key: PrivateKey };
};
```

Clefs : `nodeKeys-<nodeUid>` (`SDK/internal/nodes/cryptoCache.ts:19-24, 49-51`), `shareKey-<shareId>` (`SDK/internal/shares/cryptoCache.ts:24-28, 52-54`). **Oui : clefs privées déverrouillées, passphrases et clefs de session en clair.** Le SDK remet des objets ; c'est à l'hôte de sérialiser et de chiffrer s'il persiste (la CLI : §8.4). Les entrées ne sont supprimées que si elles sont corrompues (`cryptoCache.ts:26-41`) : la suppression d'un nœud ne purge pas ses clefs, le crypto-cache ne fait que croître [V].

### 6.4 Invalidation du cache d'entités [V]

- Par événements (`SDK/internal/nodes/events.ts:17-51`) : `NodeUpdated` → `isStale = true`, `parentUid`/`isShared`/`trashTime` ajustés ; `NodeDeleted` → retrait récursif du nœud et de ses descendants connus (`cache.ts:121-148`) ; `TreeRefresh` → tous les nœuds du volume marqués périmés (`:73-81`) ; `TreeRemove` → retrait du volume (`:88-92`). `NodeCreated` : rien (les listes d'enfants sont toujours relues).
- Par mutations locales : `notifyNodeChanged` (périmé) après rename/move/trash/restore/upload de révision ; `notifyNodeDeleted` après suppression (`nodesAccess.ts:226-247`).
- Entrée illisible → supprimée puis rechargée (`cache.ts:100-119`).
- Un nœud périmé reste lisible en cache mais déclenche un rechargement à la prochaine demande (`nodesAccess.ts:95-102`).
- Sans traitement des événements, le cache d'entités ne se périme jamais de lui-même : « the client must call this method to receive events on updates and to keep the SDK cache in sync » (`SDK/protonDriveClient.ts:378-379`) [D].

---

## 7. Événements (interface et mécanique générale)

### 7.1 Types (`SDK/interface/events.ts:23-80`) [V]

```ts
type DriveEvent = NodeEvent | FastForwardEvent | TreeRefreshEvent | TreeRemovalEvent | SharedWithMeUpdated;
type NodeEvent =
  | { type: NodeCreated | NodeUpdated; nodeUid; parentNodeUid?; isTrashed: boolean; isShared: boolean; treeEventScopeId; eventId }
  | { type: NodeDeleted; nodeUid; parentNodeUid?; treeEventScopeId; eventId };
type FastForwardEvent    = { type: FastForward; treeEventScopeId; eventId };
type TreeRefreshEvent    = { type: TreeRefresh; treeEventScopeId; eventId };
type TreeRemovalEvent    = { type: TreeRemove;  treeEventScopeId; eventId: 'none' };
type SharedWithMeUpdated = { type: SharedWithMeUpdated; eventId; treeEventScopeId: 'core' };
enum DriveEventType { NodeCreated='node_created', NodeUpdated='node_updated', NodeDeleted='node_deleted',
  SharedWithMeUpdated='shared_with_me_updated', TreeRefresh='tree_refresh', TreeRemove='tree_remove', FastForward='fast_forward' }
```

Les événements de nœud ne portent **que des identifiants et drapeaux**, jamais les métadonnées : le client doit relire le nœud. Correspondance avec l'API : `EventType` 0 → deleted, 1 → created, 2 et 3 → updated (`SDK/internal/events/apiService.ts:20-25`).

`SDKEvent` (état du client, sans rapport avec les données distantes) : `transfersPaused`, `transfersResumed`, `requestsThrottled`, `requestsUnthrottled` (`SDK/interface/events.ts:1-6`), via `onMessage`.

### 7.2 Modèle recommandé : `iterateEvents` + `getEventScheduler`

- `iterateEvents(treeEventScopeId, lastEventId?, signal?)` (`SDK/internal/events/index.ts:132-156`) [V] :
  - sans `lastEventId` : lit `GET drive/volumes/{volumeId}/events/latest` et produit **un seul** `FastForward` portant l'identifiant courant ;
  - avec `lastEventId` : lit `GET drive/v2/volumes/{volumeId}/events/{eventId}`, pagine tant que `More`, met à jour le cache interne **avant** de produire chaque événement ;
  - `Refresh` serveur → `TreeRefresh` puis arrêt ; aucun événement mais identifiant avancé → `FastForward` (`SDK/internal/events/volumeEventManager.ts:36-73`) ;
  - volume devenu inaccessible → `TreeRemove` (`eventId: 'none'`) **puis** l'erreur est relancée (`:74-85`).
  - **La persistance du dernier identifiant est entièrement à la charge de l'appelant** ; aucun backoff intégré.
- `getEventScheduler(callback)` → `EventScheduler` (`SDK/internal/events/eventScheduler.ts`) [V] : `addScope(id)` (sondage immédiat), `setForeground(id)`, `setBackground(id)`, `removeScope(id)`. Cadence : **30 s** pour le volume propre et pour un volume tiers au premier plan, **10 min** pour les volumes tiers en arrière-plan, + jitter aléatoire ≤ 1 s (`:1-3, 106-118`) ; le minuteur n'est réarmé **qu'après** la fin du callback (`:90-104`). Un seul volume tiers au premier plan à la fois. Remarque de lecture : le réarmement se fait dans `void promise.finally(...)` ; un callback qui rejette produit donc une promesse rejetée non traitée (`:91-103`) → le callback ne doit jamais rejeter [S].
- « Only one instance of the SDK should subscribe to updates. » (`SDK/protonDriveClient.ts:407`) [D].

### 7.3 Modèle déprécié : `subscribeToTreeEvents` / `subscribeToDriveEvents`

(`SDK/protonDriveClient.ts:428-445`, `SDK/internal/events/index.ts:57-98, 163-211`, `SDK/internal/events/eventManager.ts`) [V] — encore utilisé par la CLI.

- Un `EventManager` par portée : volume propre **30 s**, autre volume **60 s**, événements « core » **30 s** (`index.ts:26-28`).
- Démarrage : identifiant lu via `latestEventIdProvider.getLatestEventId(scope)` ; absent → lecture de l'identifiant courant et premier sondage un intervalle plus tard ; présent → rattrapage immédiat (`eventManager.ts:40-48`).
- Les écouteurs internes de cache passent avant le callback du client (`index.ts:206-208`) ; l'identifiant n'avance qu'après succès de tous les écouteurs (`eventManager.ts:92-101`).
- Échec de lecture : intervalle × suite de Fibonacci `[1, 1, 2, 3, 5, 8, 13]`, sans jitter (`:4, 126-133`).
- `EventSubscription = { dispose(): void; getLatestEventId(): string | null }` (`SDK/internal/events/interface.ts:16-26`).
- Événements « core » (`core/v4/events/latest`, `core/v5/events/{id}`) : seul `SharedWithMeUpdated` en est tiré (`SDK/internal/events/apiService.ts:38-71`). Remplaçant : `experimental.processCoreEvent(rawEvent)` si l'hôte a sa propre boucle (`SDK/protonDriveClient.ts:132-140`).

---

## 8. Câblage par la CLI officielle

### 8.1 Assemblage (`CLI/init.ts:19-100`) [V]

Ordre : répertoires → télémétrie → module OpenPGP → `initCredentials` → `initApi` → `clientUid` → caches → fournisseur d'événements → `new ProtonDriveClient(sdkDependencies)` (et `ProtonDrivePhotosClient`, `initDiagnostic` avec les mêmes dépendances) → `Manager.create(…)` pour les événements.

```ts
const sdkDependencies = {
    config: { baseUrl: config.baseUrl, clientUid },
    httpClient, entitiesCache: caches.entitiesCache, cryptoCache: caches.cryptoCache,
    telemetry, openPGPCryptoModule, account: addresses, srpModule: srp,
    latestEventIdProvider: eventsProvider, featureFlagProvider: …, searchServiceProvider: …,
};
```
(`:54-71`)

Point d'entrée `CLI/proton-drive.ts:12-29` : `clientUidPrefix: 'sdk-js-cli'`, `enablePersistedEvents: true`, `enableMetrics: !!SENTRY_DSN`, `flags: { DriveSmallFileUpload: true }`. Configuration `CLI/config.ts:63-88` : `baseUrl = process.env.PROTON_DRIVE_BASE_URL || 'drive-api.proton.me'`, `authClientId = appVersion.startsWith('cli-drive') ? 'cli-drive' : 'external-drive'`, niveau de journal par défaut `DEBUG`.

`clientUid` (`CLI/clientUid.ts:18-41`) : `sdk-js-cli-<UUID v4>`, généré au premier lancement et conservé en JSON clair dans `clientUid.json` (répertoire de données).

### 8.2 Client HTTP et session

- Adaptateur (`CLI/api/httpClient.ts:5-30`) : `fetchJson`/`fetchBlob` délèguent à `apiClient.authenticatedRequest(url, { method, json | body, headers, timeout: timeoutMs, signal, throwHttpErrors: false })`. `onProgress` est ignoré.
- `ApiClient` (bibliothèque `ky`, `ACC/apiClient.ts`) [V] :
  - en-têtes par défaut : `x-pm-appversion: <appVersion>` + ceux passés par la CLI, soit `x-pm-drive-sdk-version: <sdkVersion>` (`:34-43`, `CLI/api/index.ts:24-36`) ;
  - client authentifié : `x-pm-uid` et `Authorization: Bearer <accessToken>`, reconstruits à chaque changement de session (`:63-72`) ;
  - **rafraîchissement** sur HTTP 401 (`:82-109`) : `POST {base}/auth/v4/refresh` avec `{ ResponseType: 'token', GrantType: 'refresh_token', RefreshToken }` (`:128-166`), un seul rafraîchissement à la fois, sauté si un autre l'a déjà fait (`:111-126`), puis la requête d'origine est rejouée ; échec en 4xx (hors 429) → `credentials.signOut()` (`:144-150`) ; URL exclues : `/auth/v4/refresh`, `/auth/v4/sessions`, `/core/v4/auth` (`:183-200`).
- Deux hooks après réponse (`CLI/api/index.ts:32-35`) :
  - heure serveur : `x-pm-date` ou `date` → `updateServerTime()` du module crypto, car sinon clefs et signatures sont datées par l'horloge locale (`CLI/api/serverTimeHook.ts:5-23`) ;
  - exigences serveur : en-têtes de réponse `x-pm-drive-requirements` (ex. « drive=1 photos=2 », masque de fonctionnalités) et `x-pm-drive-platform-requirements` (ex. « required=2.0.0 suggested=9.9.9 », comparé à la version du SDK) → message unique sur stderr (`CLI/api/apiRequirements.ts:32-100`, `CLI/api/driveRequirementHook.ts:9-39`). Ce traitement est dans la CLI, pas dans le SDK.
- **`x-pm-appversion` exact** : `${CLI_APP_VERSION_NAME || 'external-drive-sdkclijs'}@${version}` où `version` = variable `CLI_VERSION`, ou `<semver du dernier tag cli/v*>+<hash court>` (`refs/sdk/cli/scripts/build-cli.mjs:75-78, 99-133`). Build depuis les sources : `external-drive-sdkclijs@<x.y.z>+<hash>` (sans canal). « Official release builds use `cli-drive`. Unmodified CLI repackaged for a distribution may use `cli-drive-<distro>`. Do not use this identifier for any other purpose. » (`refs/sdk/cli/README.md:37-39`) [D]. `SDK_VERSION` = `js@<semver du tag js/v*>+<hash>` (`build-cli.mjs:77-78`).
- Le SDK pose lui-même `x-pm-drive-sdk-version: js@${VERSION}` sur ses requêtes ; laquelle des deux valeurs l'emporte dépend de la fusion d'en-têtes de `ky` [S].

### 8.3 Authentification et compte (module `proton-drive-sdk-account`)

Module décrit comme « temporary solution until the Account SDK is available », non destiné à être publié (`refs/sdk/incubating/account/README.md:3-5`) [D].

- **Connexion par fork de session web** (`ACC/auth.ts:113-176`, `ACC/authWeb.ts`) [V] : `GET /auth/v4/sessions/forks` → `{ Selector, UserCode }` ; URL `https://account.proton.me/desktop/login?app=drive&pv=3#payload=<0:UserCode:clef base64:authClientId>` avec une clef AES aléatoire de 32 octets (`authWeb.ts:17-36`) ; sondage de `GET /auth/v4/sessions/forks/{Selector}` toutes les 5 s (HTTP 422 tant que ce n'est pas prêt), 10 min max (`authWeb.ts:8-10`) ; réponse `{ UID, AccessToken, RefreshToken, Payload }`, `Payload` déchiffré en AES-256-GCM (AAD `fork`) pour obtenir `keyPassword` (`:38-65`). La CLI n'utilise que ce chemin (`CLI/commands/auth/commandAuthLogin.ts:11-34`) : le mot de passe, la 2FA et le second mot de passe sont saisis dans le navigateur.
- Le chemin SRP `authViaPassword` existe (`ACC/auth.ts:38-100`) mais n'est appelé nulle part dans la CLI et ne contient aucune étape 2FA ni second mot de passe [V].
- `Addresses` implémente `ProtonDriveAccount` (`ACC/addresses.ts`) : `GET /core/v4/users`, déverrouillage des clefs utilisateur avec `keyPassword` (`:194-219`), `GET /core/v4/addresses?Page=0&PageSize=50` (`ACC/accountApi.ts:212-231`), clef d'adresse déverrouillée par son jeton déchiffré et vérifié (`addresses.ts:297-310`), clefs publiques de tiers par `GET /core/v4/keys/all?Email=…&InternalOnly=1` (`accountApi.ts:248-267`). `primaryKeyIndex` vaut toujours 0 (`addresses.ts:98`).
- Stockage des identifiants (`CLI/credentials/`) [V] : un JSON `{ cachePassword, userKeyPassword, session: { uid, accessToken, refreshToken }, telemetryEnabled }` (`interface.ts:5-13`) dans le trousseau du système via `Bun.secrets`, service `ch.proton.drive/drive-sdk-cli`, nom `auth-session` (`secretCredentialsStore.ts:10-38`, `constants.ts:1-2`) ; alternatives `pass` et `unsafe_file` (`CLI/config.ts:9-13`).

### 8.4 Caches

- Deux bases SQLite (`bun:sqlite`) dans le répertoire de cache : `cache-entities.sqlite`, `cache-crypto.sqlite` (`CLI/cache/index.ts:11-12, 41-58`). Schéma : `entities(key TEXT PRIMARY KEY, value TEXT)`, `entities_labels(label TEXT, key TEXT, UNIQUE(label, key))` ; `journal_mode = WAL`, `synchronous = NORMAL`, `busy_timeout = 5000` (`CLI/cache/sqliteCache.ts:5-17`).
- **Chiffrement des valeurs** (`CLI/cache/encryptedCache.ts`, `CLI/cache/crypto.ts:1-37`) : HKDF-SHA256(ikm, sel aléatoire de 16 octets, info = `"Drive.EncryptedCacheRepository"` ‖ clef d'entrée) → 32 octets de clef AES + 12 octets d'IV ; AES-256-GCM, étiquette de 16 octets ; stocké en base64(`sel ‖ chiffré ‖ étiquette`). « matching `Proton.Sdk.Caching.EncryptedCacheRepository` in the C# SDK ». L'`ikm` est `cachePassword` (32 octets aléatoires, base64), conservé dans le trousseau avec la session (`CLI/credentials/credentials.ts:41-47`).
- **Les clefs d'entrée et les étiquettes restent en clair** (`node-<uid>`, `nodeParentUid:<uid>`, `volume:<id>`…) : la structure de l'arbre en UID est lisible, pas les noms.
- Échec de déchiffrement d'une entrée → **la base concernée est entièrement vidée** (`encryptedCache.ts:26-35`, `sqliteCache.ts:19-22`).
- Crypto-cache : `DriveCryptoCacheAdapter` sérialise en JSON versionné (`v: 2`) : passphrase, clef privée armurée **exportée sans passphrase**, clefs de session en base64, `contentKeyPacket`, `hashKey` (`CLI/cache/driveCryptoCacheAdapter.ts:4-29, 88-130`), le tout chiffré par la couche ci-dessus.
- `PROTON_DRIVE_UNSAFE_CACHE` désactive le chiffrement, « Only for testing » (`CLI/config.ts:59-60, 86`).

### 8.5 Événements

- API **dépréciée** `subscribeToTreeEvents` / `subscribeToDriveEvents` (`CLI/events/manager.ts:14, 84-109`).
- Curseurs dans `events.json` (répertoire de données) : `{ version: 1, drive: { <scope>: { lastEventId } }, photos: {…} }`, réécrit entièrement à chaque événement (`CLI/events/storage.ts:6-20, 68-72`, `CLI/events/providerPersisted.ts:50-56`).
- Verrou `events.lock` contenant le PID : un seul processus traite les événements ; les autres tournent sans (`CLI/events/lock.ts:18-59`, `providerPersisted.ts:19-30`).
- Au démarrage de **chaque commande**, si l'utilisateur est connecté : abonnement « core » puis à toutes les portées déjà connues (`manager.ts:46-63`), d'où un rattrapage immédiat qui remet le cache SQLite en cohérence. Chaque résolution de chemin abonne la portée du nœud résolu (`CLI/cli/paths.ts:197-207`).
- Sur `TreeRemove` : désabonnement et retrait de la portée (`manager.ts:118-130`).
- La CLI étant un processus court (hors mode interactif), elle ne « suit » pas le drive en continu.

### 8.6 Télémétrie, Sentry, journaux

- Journal fichier `proton-drive.log` (rotation à 5 Mio, 5 fichiers), niveau `DEBUG` par défaut : y figurent toutes les URL appelées, donc des identifiants de volume et de lien (`CLI/telemetry/fileHandler.ts:13-15`, `SDK/internal/apiService/apiService.ts:293-297`).
- **Sentry** (`CLI/telemetry/sentry.ts`) [V] : actif seulement si `SENTRY_DSN` est défini à la compilation (builds officiels, `CLI/proton-drive.ts:22-24`) ; `sendDefaultPii: false`, `includeServerName: false`, intégration Console retirée, chemins et URL caviardés (`:19-31, 103-114`). Initialisé dès le lancement puis **désactivé** si la télémétrie n'est pas activée pour l'utilisateur (`CLI/init.ts:36-46`). Envoie : exceptions fatales, journaux et noms de métriques en fil d'Ariane (`CLI/telemetry/sentryHandler.ts`), et des messages détaillés pour les erreurs d'upload/download `unknown`/`integrity_error` et de déchiffrement (UID du nœud, champ, ancienneté, origine) (`CLI/telemetry/metricHandler.ts:162-173, 214-224, 237-249`).
- **Métriques** (`CLI/telemetry/metricHandler.ts`, `metrics/lib/requestService.ts`) : seulement si build officiel **et** préférence de compte `UserSettings.Telemetry === 1` (`ACC/telemetryPreference.ts:4-12`, `CLI/init.ts:41-46`). `POST {base}/api/data/v1/metrics` `{ Metrics: [...] }`, par lots de 100 toutes les 6 s, abandon après 3 échecs (`metrics/constants.ts:1-3`). Compteurs/histogrammes : taux de succès et erreurs d'upload/download, tailles en erreur, « erroring users », erreurs de déchiffrement/vérification/bloc, succès après retry, abonnements d'événements, tentatives du vérificateur (`CLI/telemetry/metrics/types/*.schema.d.ts`).
- Build depuis les sources sans `SENTRY_DSN` : ni Sentry ni métriques [V].
- `version` interroge `https://proton.me/download/drive/cli/version.json` (`CLI/cli/version.ts:3, 46-57`).

### 8.7 Upload / download de dossiers (`CLI/commands/fileSystem/`)

- **Parallélisme** : `MAX_CONCURRENT_ITEMS = 5` fichiers ; les dossiers sont traités un par un, en largeur (`transferQueue.ts:12, 55-98`). S'y ajoutent les files du SDK (§5.3).
- **Reprise** : aucune. Download : écriture **directe dans le fichier de destination** (pas de fichier temporaire), supprimé en cas d'échec (`downloadOperations.ts:141-186`). Upload : un échec supprime le brouillon (SDK). Un élément en échec est compté, la commande se termine en erreur (`commandFileSystemUpload.ts:193-196`).
- **Conflits de nom à l'upload** (`commandFileSystemUpload.ts:74-85, 199-307`) : pas de listing préalable ; on tente, et sur `NodeWithSameNameExistsValidationError` on applique `create-new-revision` (fichiers), `merge` (dossiers), `rename` (via `getAvailableName`), `replace` (met le distant à la corbeille puis réessaie) ou `skip` ; stratégie fixée par option, sinon question interactive, sinon erreur en mode `--json` (`transferConflictResolver.ts:6-79`).
- **Conflits au download** : `rename` (suffixe local ` (n)`), `remove` (supprime le local), `merge`, `skip` (`commandFileSystemDownload.ts:14-20`, `downloadOperations.ts:45-139`).
- **Digests** : avant upload, SHA-1 du fichier local par une lecture complète (`digest.ts:4-10`, `commandFileSystemUpload.ts:328-336`), passé en `expectedSha1` avec `expectedSize` et `modificationTime` ; le fichier est donc lu deux fois. Si le nœud en conflit a le même `claimedDigests.sha1`, l'upload est **sauté** (`:280-284`). Après download, SHA-1 du fichier écrit comparé à `claimedDigests.sha1` ; `IntegrityError` seulement si différent **et** `sha1Verified` (`downloadOperations.ts:188-220`) — or `sha1Verified` est faux pour les nœuds issus d'un listing (§4.3), donc en pratique une différence n'est que comptée en métrique [V, lecture].
- **Noms locaux** : assainis (`[\x00-\x1f\x7f<>:"|?*\\/]` → `_`, `.`/`..`, noms réservés Windows) et confinés au répertoire cible (`downloadPathValidation.ts:5-106`) ; liens symboliques et fichiers spéciaux refusés à l'upload, pas de traversée de point de montage (`transferQueue.ts:156-177`).
- **Vignettes** : WebP 512 px (≤ 64 Kio − 512) et 1920 px (≤ 1 Mio − 512) via l'API image de Bun, désactivables (`generateThumbnails.ts:3-56`).
- Proton Docs/Sheets : ignorés au download (`downloadOperations.ts:40-43, 89-91`).
- La CLI ne crée, ne renomme ni ne supprime jamais de device ; elle les liste seulement (recherche textuelle ; `commandFileSystemList.ts:105-107`).
- `takeout run` : export complet en lecture seule par parcours en largeur avec `iterateFolderChildren`, noms dédupliqués sans tenir compte de la casse (`CLI/commands/takeout/exportFolderTree.ts:107-138`, `nameRegistry.ts:14-78`).

### 8.8 Emplacements sous Linux

`CLI/config.ts:127-134`, `refs/sdk/cli/README.md:96-112` : cache `$XDG_CACHE_HOME/proton-drive-cli` (défaut `~/.cache/…`) ; données (`clientUid.json`, `config.json`, `events.json`, `events.lock`) `$XDG_DATA_HOME/proton-drive-cli` ; journaux `$XDG_STATE_HOME/proton-drive-cli` ; `PROTON_DRIVE_CACHE_DIR` regroupe tout.

### 8.9 Empaquetage

`bun build --compile --bytecode --target=<cible> --format=esm --minify --sourcemap=inline` avec `--define APP_VERSION`, `SDK_VERSION`, `SENTRY_DSN` (`refs/sdk/cli/scripts/build-cli.mjs:61-83`) : un exécutable autonome embarquant Bun (`refs/sdk/cli/README.md:31`).

---

## 9. Mémoire et gros fichiers

### 9.1 Upload (`SDK/internal/upload/`) [V]

- **Bloc** : `FILE_CHUNK_SIZE = 4 * 1024 * 1024` (`streamUploader.ts:24`).
- **Lecture** : `ChunkStreamReader` remplit un unique tampon de 4 MiB réutilisé d'un bloc à l'autre (`chunkStreamReader.ts:1-22`) ; la source n'est lue qu'à la demande.
- **Contre-pression** : le chiffrement s'arrête quand 15 blocs chiffrés attendent (`MAX_BUFFERED_BLOCKS`, `streamUploader.ts:63, 599-613`) ; au plus 5 blocs en cours d'envoi (`MAX_UPLOADING_BLOCKS`, `:69, 615-618`). Les attentes sont des sondages toutes les 50 ms (`SDK/internal/wait.ts:3-18`).
- **Borne par fichier** (calcul, non mesuré) : 1 tampon de lecture + jusqu'à 15 + 5 blocs chiffrés ≈ 21 × 4 MiB ≈ 84 MiB, hors copies faites par `Blob`/`FormData` et par le client HTTP.
- **File globale** (`queue.ts:11-70`) : admission tant que `fichiers < 5` **et** `somme des expectedSize < 40 MiB`. Un fichier de taille attendue ≥ 40 MiB occupe donc la file seul et **bloque tout autre upload** jusqu'à sa fin. Taille inconnue (`null`) : pondérée 20 MiB.
- **Petits fichiers** (`index.ts:13, 40-47`, `fileUploader.ts:98-125`, `smallFileUploader.ts`) : si le drapeau `DriveSmallFileUpload` est actif et `(taille + vignettes) × 1,1 < 128 Kio`, contenu lu entièrement en mémoire et envoyé en **une requête multipart** `POST drive/v2/volumes/{v}/files/small` (`Metadata`, `ContentBlock`, `ThumbnailBlockType_<n>`), ou `…/files/{l}/revisions/small` (`apiService.ts:342-485`). Fichier vide : pas de `ContentBlock`.
- **CPU** : chaque bloc est chiffré, signé, **re-déchiffré**, haché en SHA-256 (chiffré), et le clair est haché en SHA-1 en JavaScript pur.
- **Pause/reprise en cours de processus** : `controller.pause()/resume()`, effectives entre deux blocs (`controller.ts:12-29`).

### 9.2 Download (`SDK/internal/download/`) [V]

- Jusqu'à **10 blocs** par fichier en téléchargement ou en attente d'écriture (`fileDownloader.ts:22, 360-386`) ; chaque bloc est entièrement en mémoire (morceaux reçus, puis tableau fusionné, puis clair : `SDK/internal/upload/streamReader.ts:6-38`, `download/apiService.ts:92-105`).
- Écriture **dans l'ordre** ; `await writer.write(chunk)` reporte la contre-pression du puits sur la boucle : aucun nouveau bloc n'est demandé tant que l'écriture n'a pas rendu la main, mais les blocs déjà lancés continuent (`fileDownloader.ts:220-223, 388-402`).
- Borne par fichier (calcul) : ~40 MiB de clair + copies transitoires du chiffré. 5 fichiers simultanés au plus.
- La taille des blocs lus est celle choisie par le client d'origine (« old clients didn't use the same size (4 MiB vs 4 MB, for example) », `fileDownloader.ts:73-75`).

### 9.3 Métadonnées

Listing : UID paginés par le serveur, entités par lots de 30, déchiffrement en parallèle par 30 ; le coût mémoire dépend surtout du cache fourni par l'hôte. Chaque listing d'un dossier coûte au moins une requête `children`, plus une requête `links` par lot de 30 enfants absents du cache ou périmés (§3.2).

---

## 10. Exigences pour les clients tiers

### 10.1 Statut et calendrier (`refs/sdk/README.md`) [D]

- Public visé : clients Proton d'abord ; **projets personnels non commerciaux autorisés** ; applications tierces commerciales ou de production : « The SDK is not yet ready for third-party production use » (`:11-15`).
- « the architecture and public interface may still change » (`:21`).
- Changement de modèle cryptographique visé « end of 2026/early 2027 », estimation susceptible de glisser ; une fois en service, tout client limité à l'ancienne crypto, **versions antérieures du SDK comprises**, « will **not** interoperate until upgraded » ; suivre le dépôt, les changelogs et le README (`:23-28`).
- « Once these changes are complete and the integration is stable, the SDK will be officially released for third-party use. » (`:30`).
- Proton « strongly recommends integrating through this SDK rather than calling the Drive API directly » ; sans SDK, il faut suivre les mêmes règles ; « non-compliant clients may be rate-limited or blocked » (`:32`).

### 10.2 Exigences opérationnelles (`:38-62`) [D]

| Exigence | Contenu |
|---|---|
| Utiliser le SDK | Fortement encouragé. En appels directs, l'application « **must** implement the same correctness and safety guarantees as the SDK » ; ne pas employer « appropriate caching, event-based sync, parallelism limits, and exponential backoff » expose au rate-limiting (`:44`). |
| Points d'accès officiels | Toutes les requêtes vers le domaine officiel ; ni proxy ni réécriture de domaine (`:45`). |
| S'identifier | En-tête `x-pm-appversion` honnête ; ne pas se faire passer pour un client Proton (« forbidden and may stop working at any time ») ; une version précise peut être bloquée (`:46`). |
| Synchro par événements | « Do not poll the API or perform frequent recursive traversals of the file tree » (`:47`). |
| Limites de débit | « per session and user » ; même politique que les clients Proton (`:40`). Aucun seuil chiffré dans le dépôt. |

Format : `external-drive-{name}@{semver}-{channel}+{suffix}` (`:51`) — `{name}` en minuscules et tirets bas ; `{semver}` = `major.minor.patch` ; `{channel}` optionnel ∈ `stable`, `beta`, `alpha` ; `+{suffix}` optionnel (ex. hash court) (`:53-56`). Exemples : `external-drive-myapp@1.2.3-stable`, `external-drive-my_app@2.0.0-beta`, `external-drive-photo_backup@1.0.0-alpha+abc123f` (`:60-62`). La CLI précise que le nom ne contient pas de tiret interne (« sdkclijs not sdk-cli-js », `CLI/proton-drive.ts:7`).

### 10.3 Exigences produit et juridiques (`:64-73`) [D]

- Pas de logos, marques ni éléments de design Proton ; l'application doit se présenter comme non officielle.
- Lors de la demande d'identifiants, afficher qu'il s'agit d'une application tierce ; texte suggéré : « This is a third-party application not officially supported by Proton. »
- Le non-respect peut entraîner limitation ou blocage ; recours via le support.
- La licence MIT ne couvre que le code ; l'accès au service reste soumis aux conditions d'utilisation (`:100`).

### 10.4 Ce que le code ajoute [V]

- En-tête `x-pm-drive-sdk-version` sur chaque requête du SDK (§5.1).
- Le serveur étiquette l'origine : `ThirdParty` (« created by a 3rd party client (determined on a best-effort basis) ») et `Sdk` (« created via the Drive SDK ») sur les liens et les révisions (`SDK/internal/apiService/driveTypes.ts:4610-4613, 4647-4650`), repris en télémétrie comme `'1p' | '3p-sdk' | '3p'` (`SDK/internal/telemetry.ts:27-35`).
- Le serveur peut exiger ou suggérer une version minimale et signaler des fonctionnalités requises par en-têtes de réponse (§8.2).
- Horloge : le module crypto doit être calé sur l'heure serveur (§8.2).
- Une seule instance du SDK doit s'abonner aux mises à jour (§7.2, doc) ; la CLI le garantit par un verrou de processus (§8.5).
- `clientUid` stable et persistant pour nettoyer ses propres brouillons (§2.7).
- Erreurs : « No retries should be done as that is already handled by the SDK » (`SDK/errors.ts:10`) ; après `RateLimitedError`, « Client should slow down calling SDK » (`:123`).

---

## 11. Faits rassemblés pour la décision (a) / (b)

Sans conclure ; rappel des faits qui pèsent, chacun établi plus haut.

**Si l'on embarque le SDK TypeScript (b)**

- Il faut un moteur JavaScript offrant les API web modernes (§1.3) ; le seul hôte de référence hors navigateur est Bun 1.4.2. Le dépôt ne fournit aucune interface C pour le SDK TS.
- Il faut écrire ce que la CLI écrit autour : client HTTP authentifié avec rafraîchissement, module compte (connexion, clefs), deux caches persistants chiffrés, persistance des curseurs d'événements, `clientUid`, télémétrie (§8). Le module compte de Proton est « temporary » et non publié (§8.3).
- Dépendance d'exécution à `@protontech/crypto`, déclaré GPL-3.0 sur npm (§1.2).
- Le SDK suivra le nouveau modèle cryptographique (§10.1) ; l'interface publique bouge encore (§1.4).
- Le SDK impose ses bornes et comportements : blocs de 4 MiB, pas de reprise, file d'upload bloquée par un gros fichier, consigne de ne pas relancer automatiquement les transferts (§3.9, §3.10, §9).
- Un module « Sync » est annoncé (§1.5).
- Hors périmètre, observé sans étude : le SDK C# (`cs/v0.33.1` du 2026-11-18, `refs/sdk/client/cs/CHANGELOG.md:3`) se compile en bibliothèque native (`PublishAot`, `refs/sdk/client/cs/src/Proton.Drive.Sdk.CExports/Proton.Drive.Sdk.CExports.csproj:4-6`) exposant trois fonctions C échangeant des messages sérialisés (`refs/sdk/client/cs/headers/proton_drive_sdk.h:14-28`) ; c'est sur lui que reposent les liaisons Kotlin et Swift (`refs/sdk/incubating/README.md:28`) ; un `CryptoBackend=rust` y est mentionné (`refs/sdk/config/cs/Build.props:29-45`).

**Si l'on porte le protocole en Rust (a)**

- Volume du cœur utile : ≈ 13 600 lignes de TS hors tests (§1.1), plus le module compte et la couche OpenPGP (24 opérations, §2.5), **AEAD compris** pour le contenu des fichiers (§1.5).
- Matière disponible : types d'API générés (`driveTypes.ts`, `coreTypes.ts`), 88 fichiers de tests. Un seul vecteur déterministe repéré : hash de nom HMAC-SHA256 hex de « new folder » = `758c29f021892c8180fc4c70777a39d312394f5bd1752502dba034980f82e91a` pour la clef donnée (`SDK/integration-tests/nodesCrypto.test.ts:37-40, 128`) ; les autres tests crypto sont des allers-retours sur clefs générées.
- L'usage direct de l'API est toléré sous condition d'offrir les mêmes garanties que le SDK (§10.2). Un portage n'a pas de version de SDK officiel à déclarer dans `x-pm-drive-sdk-version` ; l'effet de son absence côté serveur est inconnu [S].
- Le nouveau modèle cryptographique devra être porté à son tour, à une date non fixée (§10.1).
- Détails de protocole à reproduire à l'identique, tous lisibles dans le SDK : jeton de vérification de bloc, manifeste, schéma des XAttr, hash de nom, garde `OriginalHash`, gestion des brouillons par `ClientUID`, arrondi de `IntendedUploadSize` (§3.9, §3.5).

---

## 12. Incertitudes

1. **Version réellement étudiée.** `package.json` dit `0.0.1`, le CHANGELOG s'arrête à 0.23.0, npm sert 0.24.0 publié le jour du commit. Je n'ai pas pu établir si le code lu correspond à 0.24.0 (clone superficiel sans tags ; `git log` indisponible). La date du commit vient de la consigne.
2. **Valeur de `x-pm-drive-sdk-version` envoyée par les builds officiels.** Dépend d'une réécriture de version non visible dans le dépôt et de la fusion d'en-têtes de `ky`, dont le code n'est pas dans le clone. Tout ce que je dis de `ky` (fusion d'en-têtes, nom `TimeoutError`, relances par défaut éventuelles sur erreurs réseau pour GET/PUT/DELETE) relève de la mémoire, non de la lecture.
3. **Fichiers absents du clone** : `.browserslistrc`, configuration SWC, JSON OpenAPI, configuration d'intégration continue, `incubating/search`. Le format de module du `dist` publié et les navigateurs cibles exacts ne sont pas vérifiés.
4. **Compatibilité Node/Deno** : non testée ni revendiquée par le dépôt ; je n'ai pas vérifié quelle version de Node fournit nativement toutes les API requises.
5. **Licence de `@protontech/crypto`** : « GPL-3.0 » d'après le champ `license` du registre npm uniquement ; je n'ai lu ni son fichier de licence ni son code (absent du clone). Idem pour l'effet exact de `aeadProtect` et le format d'export des clefs.
6. **Comportements serveur invisibles côté client** : le listing d'enfants inclut-il les nœuds à la corbeille ; seuils de limitation de débit ; format de `Retry-After` ; acceptation de l'identifiant `external-drive` par la page de connexion web ; critères des drapeaux `ThirdParty`/`Sdk` ; traitement d'un client sans `x-pm-drive-sdk-version` ; usage réel des en-têtes `x-pm-drive-*-requirements`.
7. **Mode hors-ligne.** Rien dans la CLI ni dans le module compte ne produit d'erreur nommée `OfflineError` ; j'en déduis que la CLI hors-ligne échoue après les relances courtes, sans le démontrer. Un hôte voulant l'attente illimitée du SDK doit produire ce nom lui-même.
8. **Lectures de code signalées comme anomalies possibles, non testées** : nom de fichier non validé dans `parseNode` (§4.2) ; `sha1Verified` non repris des métadonnées de liens (§4.3) ; UID de copie construit avec le volume source (§3.7) ; rejet non traité dans `EventScheduler` (§7.2) ; place de file non rendue si un uploader/downloader n'est jamais démarré (§3.9, §3.10). Chacune peut être voulue ou compensée ailleurs.
9. **Brouillon de révision orphelin.** Pour `getFileRevisionUploader`, je n'ai vu aucun traitement d'un brouillon laissé par un arrêt brutal ; la réaction du serveur à `POST …/revisions` dans ce cas est inconnue.
10. **Chiffres de mémoire** (§9) : bornes calculées à partir des constantes, pas des mesures.
11. **Nouveau modèle cryptographique** : ni protocole ni date ferme ; le code ne contient que des commentaires.
12. **Événements** : je me suis limité à l'interface et à la mécanique ; ordre, regroupement, limites de pagination et sémantique fine relèvent de l'autre note.
13. **Devices** : j'ignore si un client de synchronisation doit s'enregistrer comme device ou peut travailler dans « My files », et si le serveur attend `LastSyncTime`/`SyncState` — que le SDK TS ne sait pas écrire.
14. **Télémétrie** : rien n'indique qu'elle soit exigée des clients tiers ; je n'ai pas vérifié ce que les binaires officiels envoient réellement, seulement ce que le code source permet.
15. **SDK C#** et liaisons natives : aperçus, non étudiés.
16. **Module « Sync »** : annoncé « Coming soon » sans date ; je n'ai pas cherché d'annonce hors du dépôt.
