# 05 — SDK C# de Proton Drive, exports C et liaison FFI depuis Rust (option c)

**Sujet.** Juger sur pièces l'option (c) : lier depuis un démon Rust le SDK C# officiel de Proton Drive compilé en bibliothèque native (NativeAOT) via ses exports C, comme le font les bindings Kotlin et Swift officiels.

**Date.** 2026-11-27.

**Commits étudiés.**

- `refs/sdk` : `39933bb1ab7e4d08321c2ce43317c09ee5bac7d4`, 2026-11-19 (« chore: update changelog for cs/v0.33.1 » : c'est le commit de publication de `cs/v0.33.1`).
- `refs/dotnet-crypto` : `fc2c10881e6fb44fc8a181c8db99cba73d06dfdb`, 2026-10-22 (« fix: size armor encoding and decoding buffers correctly »).
- Consultés à la marge, hors périmètre assigné, cités seulement quand ils éclairent le sujet : `refs/proton-crypto-rs` (HEAD du clone) et `refs/windows-drive` (`123f65d8`).

**Méthode et limites.** Lecture du code source uniquement. Rien n'a été compilé ni exécuté (`dotnet` indisponible), aucun appel à l'API Proton (compte ou Drive). `git log` étant refusé par le bac à sable, les empreintes ont été lues dans `.git/packed-refs` et les dates confirmées par l'API publique de GitHub. L'inspection de la machine hors dépôt (présence de `dotnet`, `clang`, `cargo`, `just`) a été refusée : non vérifiée.

**Niveaux de preuve.**

- **[V]** vérifié en lisant le fichier aux lignes citées.
- **[R]** vérifié le 2026-11-27 par une requête réseau en lecture seule vers un registre public (nuget.org, crates.io, Maven Central, API GitHub, index du registre cargo de Proton).
- **[S]** supposé ou inféré (connaissance générale de .NET/NativeAOT, ou déduction) : non vérifiable dans `refs/`, non exécuté.

**Abréviations de chemins** (relatifs à `/home/alice/Work/proton-drive-linux/`).

| Abrév. | Chemin |
|---|---|
| `CEX/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk.CExports/` |
| `SDK/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `PSDK/` | `refs/sdk/client/cs/src/Proton.Sdk/` |
| `PROTO` | `refs/sdk/client/cs/src/protos/proton.drive.sdk.proto` |
| `CHLOG` | `refs/sdk/client/cs/CHANGELOG.md` |
| `ACC/` | `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/` |
| `KT/` | `refs/sdk/incubating/client/kt/` |
| `KTS/` | `refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/` |
| `SW/` | `refs/sdk/incubating/client/swift/ProtonDriveSDK/` |
| `DC/` | `refs/dotnet-crypto/` |

---

## 0. L'essentiel

1. **La surface C tient en trois fonctions** ; le vrai contrat est le fichier `proton.drive.sdk.proto` (166 messages, 88 types de requêtes) plus des signatures de pointeurs de fonctions décrites en commentaires, dont certains sont périmés (§1).
2. **L'hôte fournit obligatoirement le client HTTP et le compte**, y compris les clés privées d'adresse *déjà déverrouillées*. Dans le chemin « exports C », le SDK ne fait ni login, ni session, ni rafraîchissement de jeton, ni `x-pm-appversion`, ni réessai des appels API ordinaires sur 429/5xx (§2).
3. **Build** : `net10.0`, `PublishAot=true`. Les conditions de build explicites ne visent que `linux-bionic` (Android), `ios`, `osx`. Rien n'exclut `linux-x64`, rien ne prouve qu'il soit construit ni testé. Les recettes de publication (`internal/ci/…`) ne sont pas dans le miroir public, et aucun binaire `linux-x64` n'est publié (§3).
4. **NuGet** : tout est sur nuget.org sauf `Proton.Cryptography`, absent de nuget.org et rattaché à un flux « Proton » non déclaré. Il faut le construire soi-même depuis `dotnet-crypto` (§3.3).
5. **`dotnet-crypto` n'enveloppe plus gopenpgp** : à ce commit c'est une enveloppe C# au-dessus d'une bibliothèque **Rust** (`proton_crypto`, bâtie sur `proton-rpgp` et `proton-srp`). L'option (c) avec ce backend est donc un sandwich Rust → .NET → Rust (§4).
6. **Bindings Kotlin/Swift** : « incubating », publiés à chaque version C#, 7 800 et 9 500 lignes, interfaces différentes entre eux, verrouillés sur le commit du SDK (§5).
7. **Fonctionnellement**, le C# couvre ce qu'il faut pour synchroniser « My files » (listing, upload de fichier et de révision avec vérification de blocs, download vérifié, événements de volume, déplacement/renommage, corbeille). Le SDK TS a une surface plus large (§6).
8. **La « reprise d'upload » est une pause/reprise en mémoire**, dans le même processus ; rien ne survit à un redémarrage (§6.3).
9. **CHANGELOG C#** : `cs/v0.33.1` le 2026-11-18, environ 33 versions mineures en 13 mois, ruptures d'interop fréquentes ; aucune mention de Linux, d'un module de synchronisation ni du nouveau modèle cryptographique (§7).
10. **Un moteur de synchro C# existe chez Proton** (`Proton.Drive.Sdk.Sync.*`, dans le dépôt du client Windows, GPLv3) mais hors SDK et non exporté en C (§7.3).

---

## 1. Surface des exports C

### 1.1 Trois fonctions exportées

[V] `refs/sdk/client/cs/headers/proton_drive_sdk.h:7-28` déclare tout l'en-tête :

```c
typedef struct { const uint8_t* pointer; size_t length; } ByteArray;
typedef void array_action(intptr_t handle, ByteArray array);

void override_native_library_name(ByteArray library_name, ByteArray overriding_library_name);
void proton_drive_sdk_handle_request(ByteArray request, intptr_t bindings_handle, array_action response_action);
void proton_drive_sdk_handle_response(intptr_t sdk_handle, ByteArray response);
```

[V] Il n'y a que trois `[UnmanagedCallersOnly]` dans tout le code C# : `CEX/InteropMessageHandler.cs:21` et `:338`, `CEX/NativeLibraryResolver.cs:14`. Convention `cdecl`, `ByteArray` passé par valeur (`CEX/InteropArray.cs:5-10`).

### 1.2 Modèle d'appel

**Hôte → SDK.** [V] `proton_drive_sdk_handle_request` reçoit un message protobuf `Request` sérialisé, dont le `oneof payload` porte 88 types de requêtes (`PROTO:18-117`). Le gestionnaire est un `async void` (`CEX/InteropMessageHandler.cs:22`) : il désérialise (`:26`), aiguille par un `switch` (`:28-326`), puis appelle `response_action(bindings_handle, Response)` exactement une fois, avec `Response{value: Any}`, un `Response` vide, ou `Response{error}` (`:328`, `:330-335`, `PROTO:119-124`).

**Résultats en flux.** [V] Les énumérations n'ont pas de réponse à valeur : la requête transporte un pointeur de fonction `yield_action` (un `int64` dans le message) que le SDK appelle une fois par élément, avec le même `bindings_handle`, avant la réponse finale vide (ex. `CEX/InteropProtonDriveClient.cs:223-236`, `:406-424`).

**SDK → hôte.** [V] Pour ce que l'hôte doit fournir, le SDK appelle un pointeur de fonction en passant un `sdk_handle` ; l'hôte répond plus tard par `proton_drive_sdk_handle_response(sdk_handle, Response)` (`CEX/InteropActionExtensions.cs:45-63`, `CEX/InteropMessageHandler.cs:338-390`). Les seuls types de valeur acceptés en retour sont `Int32Value`, `Int64Value`, `StringValue`, `BytesValue`, `RepeatedBytesValue`, `Address`, `HttpResponse` (`:12-19`, `:355-389`).

**Signatures réelles des callbacks** (telles que le C# les invoque) :

| Champ protobuf | Signature réellement appelée | Réponse attendue | Source |
|---|---|---|---|
| `response_action` (paramètre) | `void (intptr_t bindings_handle, ByteArray Response)` | — | `CEX/InteropMessageHandler.cs:22` |
| `yield_action`, `progress_action`, `log_action`, `record_metric_action` | `void (intptr_t, ByteArray)` | — | `CEX/InteropActionExtensions.cs:8-17`, `:135-153` |
| `HttpClient.request_function` | `intptr_t (intptr_t bindings_handle, ByteArray HttpRequest, intptr_t sdk_handle)` ; retourne un handle d'annulation | `HttpResponse` | `CEX/InteropProtonDriveClient.cs:41`, `CEX/InteropHttpClientFactory.cs:59-62` |
| `HttpClient.response_content_read_action` | `intptr_t (intptr_t bindings_content_handle, ByteArray buffer, intptr_t sdk_handle)` | `Int32Value` | `CEX/InteropProtonDriveClient.cs:42`, `CEX/InteropHttpClientFactory.cs:123-131` |
| `HttpClient.response_content_dispose_action` | `void (intptr_t bindings_content_handle)` | — | `CEX/InteropProtonDriveClient.cs:43`, `CEX/InteropStream.cs:185-191` |
| `HttpClient.cancellation_action` | `void (intptr_t handle_retourné_par_request_function)` | — | `CEX/InteropHttpClientFactory.cs:64` |
| `account_request_action` | `void (intptr_t bindings_handle, ByteArray AccountRequest, intptr_t sdk_handle)` | `Address`, `BytesValue` ou `RepeatedBytesValue` | `CEX/InteropProtonAccountClient.cs:7-51` |
| `feature_enabled_function` | `int (intptr_t bindings_handle, ByteArray nom_utf8)`, synchrone | valeur de retour | `CEX/InteropFeatureFlagProvider.cs:20-30` |
| `read_action` (upload), `write_action` (download) | `intptr_t (intptr_t bindings_handle, ByteArray buffer, intptr_t sdk_handle)` ; retourne un handle d'opération | `Int32Value` (lecture) ou `Response` vide (écriture) | `CEX/InteropFileUploader.cs:16`, `CEX/InteropFileDownloader.cs:15`, `CEX/InteropStream.cs:102`, `:173` |
| `seek_action` | `void (intptr_t bindings_handle, ByteArray StreamSeekRequest, intptr_t sdk_handle)` | `Int64Value` | `CEX/InteropStream.cs:122-145` |
| `cancel_action` | `void (intptr_t handle_d_opération)` | — | `CEX/InteropStream.cs:107`, `:176` |
| `dispose_action` | `void (intptr_t bindings_handle)` | — | `CEX/InteropStream.cs:190` |
| `sha1_function` | `void (intptr_t bindings_handle, ByteArray sortie_20_octets)`, synchrone | écrit dans le tampon | `CEX/InteropFileUploader.cs:85-103` |

**Le contrat n'est écrit nulle part ailleurs que dans des commentaires, et certains sont faux.** [V]

- `PROTO:537` décrit `read_action` comme `void handle_stream_operation(...)`, alors que le C# l'appelle comme une fonction retournant `intptr_t` (`CEX/InteropFileUploader.cs:16`, `CEX/InteropStream.cs:10`, `:102-103`). Le binding Kotlin retourne bien un `long` (`KT/sdk/src/main/jni/proton_drive_sdk.c:54-68`).
- `PROTO:540` décrit `cancel_action` comme `void on_cancel(intptr_t bindings_handle)`, alors que l'argument passé est le handle d'opération retourné par la lecture/écriture (`CEX/InteropStream.cs:103-107`).
- `PROTO:442` décrit `response_content_read_action` comme `void` ; le C# l'enveloppe dans un type à valeur de retour (`CEX/InteropProtonDriveClient.cs:42`) et le JNI Kotlin l'implémente en `void` (`proton_drive_sdk.c:94-100`). Cela fonctionne parce que la valeur lue n'est jamais utilisée pour ce flux (pas de `cancelAction`, `CEX/InteropHttpClientFactory.cs:126-130`).
- Des champs annotés « Optional » sont déréférencés sans garde : `request.ClientOptions.HasUid` (`CEX/InteropProtonDriveClient.cs:22-27`, `PROTO:464`) et `telemetry.HasLoggerProviderHandle` (`CEX/InteropTelemetryExtensions.cs:26`, `PROTO:475`). [S] Un champ message absent vaut `null` en C#, donc une `NullReferenceException` renvoyée comme `Response.error` : l'hôte doit envoyer des sous-messages vides.

Un auteur de binding Rust qui suivrait les commentaires du `.proto` écrirait donc des signatures incorrectes. La référence fiable est le code C# et le JNI Kotlin.

### 1.3 Mémoire et handles

[V]

- **Tampon de requête** : appartient à l'appelant, lu de façon synchrone avant le premier `await` (`CEX/InteropMessageHandler.cs:26`) ; le JNI le libère dès le retour (`proton_drive_sdk.c:17-28`).
- **Tampons passés aux callbacks** : tableaux managés épinglés (`fixed`) le temps de l'appel seulement (`CEX/InteropActionExtensions.cs:11-16`). L'hôte doit copier ou décoder avant de rendre la main ; le Kotlin le note (« parsing of protobuf needs to be done serially », `KTS/internal/ProtonDriveSdkNativeClient.kt:354`).
- **Tampons de flux** : mémoire .NET épinglée jusqu'à la réponse de l'hôte (`CEX/InteropStream.cs:98-110`, `:169-179`).
- **`StreamReadRequest.buffer_pointer`** : adresse d'un tampon natif de l'hôte, transmise comme `int64` dans un message protobuf, dans laquelle le SDK écrit (`PROTO:189-193`, `CEX/InteropStream.cs:66-75`). Même procédé pour `Thumbnail.data_pointer` (`PROTO:410-414`, `CEX/InteropFileUploader.cs:24-31`).
- **Handles** : ce sont des `GCHandle` bruts convertis en entiers (`CEX/Interop.cs:9-13`). Chaque objet obtenu doit être libéré par une requête dédiée : `DriveClientFree`, `FileUploaderFree`, `UploadControllerDispose` puis `UploadControllerFree`, `FileDownloaderFree`, `DownloadControllerFree`, `CancellationTokenSourceFree` (`PROTO:493-495`, `:557-559`, `:582-589`, `:1022-1024`, `:1052-1054`, `:141-143`).
- **`sdk_handle`** : libéré à la réponse (`GetFromHandleAndFree`, `CEX/InteropMessageHandler.cs:392-420`). Il faut répondre exactement une fois : ne pas répondre bloque l'opération pour toujours, répondre deux fois réutilise un handle libéré.
- **`bindings_handle` n'est pas par requête** : celui de `DriveClientCreate` est capturé pour tous les appels HTTP, compte, feature flags et télémétrie pendant la vie du client (`CEX/InteropProtonDriveClient.cs:37-63`) ; celui d'un upload l'est pour toute sa durée (`CEX/InteropFileUploader.cs:22`, `:40`).

### 1.4 Fils d'exécution et réentrance

[V] Parce que le point d'entrée est `async void` avec `ConfigureAwait(false)` partout, `response_action` et `yield_action` sont appelés soit de façon synchrone sur le fil de l'appelant avant le retour de `handle_request` (gestionnaires synchrones : `CEX/InteropMessageHandler.cs:30-37`, `:45-46`), soit plus tard depuis un fil du pool .NET. Le binding Rust doit supporter les deux et ne tenir aucun verrou pendant l'appel.

[V] Le JNI Kotlin attache à la JVM les fils inconnus qui le rappellent (`KT/sdk/src/main/jni/global.c:17-30`), ce qui confirme que les callbacks arrivent sur des fils créés par .NET.

[V] `sha1_function`, `feature_enabled_function` et `seek_action` bloquent un fil .NET : les deux premiers sont synchrones, le troisième est un attente synchrone d'une réponse asynchrone, marquée `// TODO: use sync call` (`CEX/InteropStream.cs:139-140`).

[V] Aucune requête de version ni de négociation n'existe dans `Request` ; une requête inconnue lève `Unknown request type` (`CEX/InteropMessageHandler.cs:324-325`). Un décalage entre binding et bibliothèque n'est pas détectable autrement.

### 1.5 Erreurs

[V] `Error{type, message, domain, primary_code, secondary_code, context, inner_error, additional_data}` (`PROTO:177-186`). `context` porte la pile d'appels .NET (`CEX/ExceptionExtensions.cs:18-22`). Domaines : `Api`, `Network`, `Transport`, `Serialization`, `Cryptography`, `DataIntegrity`, `BusinessLogic`, `FileSystem`, `SuccessfulCancellation`… (`PROTO:163-175`). Pour une erreur d'API, `primary_code` est le code Proton et `secondary_code` le statut HTTP (`CEX/InteropErrorConverter.cs:27-35`). Les opérations par lot rendent une erreur par élément (`NodeResultPair`, `PROTO:639-642`). Les conflits de nom portent `NodeNameConflictErrorData{conflicting_node_is_file_draft, conflicting_node_uid, conflicting_revision_uid}` (`PROTO:1538-1542`, `CEX/InteropDriveErrorConverter.cs:81-89`).

[V] `proton_drive_sdk_handle_response` n'a aucun `try/catch` (`CEX/InteropMessageHandler.cs:338-390`) : un handle invalide ou un type de valeur inattendu y lève une exception managée. [S] Une exception non rattrapée dans une méthode `UnmanagedCallersOnly` termine le processus : une faute du binding Rust tue le démon au lieu de produire une erreur.

### 1.6 Messages protobuf des opérations principales

[V] Numéros = étiquettes du `oneof` de `Request` (`PROTO:18-117`).

| Opération | Requête(s) | Réponse / éléments émis | `PROTO` |
|---|---|---|---|
| Créer / libérer le client | `DriveClientCreateRequest` (1000), `DriveClientFreeRequest` (1001) | `Int64Value` (handle) / vide | 461-495 |
| Racine « My files » | `DriveClientGetMyFilesFolderRequest` (1010) | `FolderNode` | 699-702 |
| Lister un dossier | `DriveClientEnumerateFolderChildrenRequest` (1009) | `yield_action` × `StringValue` (UID seulement) | 691-696 |
| Métadonnées par lot | `DriveClientEnumerateNodesRequest` (1022) | `yield_action` × `Node` | 742-747, 959-966 |
| Un nœud | `DriveClientGetNodeRequest` (1016) | `Node` ou vide | 705-709 |
| Créer un dossier | `DriveClientCreateFolderRequest` (1007) | `FolderNode` | 601-607 |
| Nom disponible | `DriveClientGetAvailableNameRequest` (1005) | `StringValue` | 592-598 |
| Upload d'un nouveau fichier | `DriveClientGetFileUploaderRequest` (1002) → `UploadFromStreamRequest` (1100) ou `UploadFromFileRequest` (1101) → `UploadControllerAwaitCompletionRequest` (1104) → `UploadControllerDisposeRequest` (1107), `UploadControllerFreeRequest` (1108), `FileUploaderFreeRequest` (1102) | handles `Int64Value`, puis `UploadResult{node_uid, revision_uid}` | 505-518, 534-589, 428-431 |
| Upload d'une révision | `DriveClientGetFileRevisionUploaderRequest` (1003, exige `current_active_revision_uid`), puis même chaîne | idem | 521-531 |
| Pause / reprise | `UploadControllerPauseRequest` (1105), `UploadControllerResumeRequest` (1106), `UploadControllerIsPausedRequest` (1103) ; équivalents download 1203, 1206, 1207 | vide / `BoolValue` | 562-579, 1027-1049 |
| Download | `DriveClientGetFileDownloaderRequest` (1004, par `revision_uid`) → `DownloadToStreamRequest` (1200) ou `DownloadToFileRequest` (1201) → `DownloadControllerAwaitCompletionRequest` (1205) → `DownloadControllerFreeRequest` (1208), `FileDownloaderFreeRequest` (1202) | handles, vide | 993-1054 |
| Download : alerte de vérification | `DownloadControllerIsDownloadCompleteWithVerificationIssueRequest` (1204) | `BoolValue` | 1032-1034 |
| Événements | `DriveClientEnumerateEventsRequest` (1021 : `tree_event_scope_id`, `cursor_event_id`) | `yield_action` × `DriveEvent` (`node_updated`, `node_deleted`, `cursor_advanced`, `continuity_lost`, …) | 733-739, 756-786 |
| Déplacer / renommer | `DriveClientMoveNodesRequest` (1019) avec `NodeMoveItem{node_uid, current_parent_uid, current_name, target_name}` | `yield_action` × `NodeResultPair` | 617-637 |
| Corbeille | `DriveClientTrashNodesRequest` (1008), `…RestoreNodesRequest` (1012), `…DeleteNodesRequest` (1011), `…EnumerateTrashRequest` (1013), `…EmptyTrashRequest` (1014) | `NodeResultPair` / `StringValue` / vide | 610-615, 649-679 |
| Annulation | `CancellationTokenSourceCreateRequest` (100), `…CancelRequest` (101), `…FreeRequest` (102) | `Int64Value` / vide | 133-143 |
| Lire un flux du SDK | `StreamReadRequest` (200) | `Int32Value` | 189-193 |
| Journal | `LoggerProviderCreate` (300) | `Int64Value` | 146-148 |
| Appareils | `DriveClientEnumerateDevicesRequest` (1300), `…CreateDeviceRequest` (1301), `…RenameDeviceRequest` (1302), `…DeleteDeviceRequest` (1303) | `Device` | 795-833 |

[V] Décompte : 88 types de requêtes au total, dont 34 Photos (2000-2033) et 4 recherche (1400-1403). Hors Photos et recherche il en reste 50 ; un client de synchro minimal en utiliserait environ 27.

[V] Le type de retour de chaque requête n'est indiqué qu'en commentaire au-dessus du message (ex. `PROTO:504`, `:566`, `:600`).

---

## 2. Ce que l'hôte doit fournir

Le README racine le dit : le SDK n'inclut ni authentification, ni gestion de session, ni fournisseur d'adresses (`refs/sdk/README.md:77-81`). [V]

### 2.1 Client HTTP : obligatoire, et plus qu'un simple transport

[V] `DriveClientCreateRequest.http_client` porte quatre pointeurs (`PROTO:433-445`). `HandleCreate` les enveloppe sans alternative (`CEX/InteropProtonDriveClient.cs:37-44`) et leurs constructeurs refusent un pointeur nul (`CEX/InteropAction.cs:101-110`). Il n'existe pas de mode où .NET ferait lui-même le HTTP dans le chemin exports C.

[V] Le SDK émet un `HttpRequest{type, url, method, headers, sdk_content_handle, first_multipart_json_content}` (`PROTO:214-221`) avec une URL absolue (`CEX/InteropHttpClientFactory.cs:82-84`). `type` vaut `REGULAR_API`, `STORAGE_DOWNLOAD`, `STORAGE_UPLOAD` ou `SMALL_UPLOAD` (`PROTO:201-206`).

[V] Ce que le SDK met lui-même dans les en-têtes : `x-pm-drive-sdk-version: dotnet[-<bindings_language>]@<version>` (`SDK/Http/SdkHttpClientFactoryDecorator.cs:16-29`), `Accept: application/vnd.protonmail.api+json` (`SDK/Http/HttpRequestHeadersExtensions.cs:7-12`), `pm-storage-token` sur les blocs (`SDK/Api/Storage/StorageApiClient.cs:30`, `:42`). Il ajoute la base `drive/` à `base_url`, qui doit finir par `/` (`SDK/ProtonDriveDefaults.cs:7-9`, `CEX/InteropProtonDriveClient.cs:17-20`).

[V] Ce qui reste à la charge de l'hôte, parce que ce code vit dans le module Account (non exporté) et non dans le cœur :

- `x-pm-appversion` (`ACC/ProtonClientConfigurationExtensions.cs:127`) ;
- `x-pm-uid` et `Authorization: Bearer` (`ACC/Authentication/AuthorizationHandler.cs:11`, `:51`) ;
- le rafraîchissement de session : « The SDK never refreshes the session: a 401 is handed back to the caller » (`KTS/SdkHttpClient.kt:10-12`) ;
- **les réessais des appels API ordinaires**. Dans le cœur, `RetryPolicy` ne sert qu'aux transferts de blocs (`SDK/Api/Files/RegularRevisionUploadBackend.cs:197-210`, `SDK/Nodes/Download/BlockDownloader.cs:39-48`) ; un 429 sur un appel ordinaire lève simplement `TooManyRequestsException` (`PSDK/Api/Http/HttpResponseMessageExtensions.cs:39-50`). En C# natif, les réessais (délai exponentiel à partir de 1,75 s, 4 tentatives, respect de `Retry-After`, disjoncteur) sont dans le module Account (`ACC/ProtonClientConfigurationExtensions.cs:75-104`). Le binding Kotlin les réécrit de son côté (`KTS/internal/RetryAfterDelay.kt:11-53`, limité aux requêtes `REGULAR_API` : `KTS/internal/OutgoingRequest.kt:20`) ;
- le TLS, et l'épinglage de certificats si on le veut (`ACC/ProtonClientConfigurationExtensions.cs:48-59`).

[V] Dans le chemin exports C, la chaîne HTTP du SDK se réduit à `CryptographyTimeProvisionHandler` → `InteropHttpMessageHandler` (`CEX/InteropHttpClientFactory.cs:37-45`). Le premier règle l'horloge PGP sur l'en-tête `Date` des réponses (`PSDK/Cryptography/CryptographyTimeProvisionHandler.cs:13-17`) : l'hôte doit donc transmettre cet en-tête.

[V] Délais par défaut imposés par le SDK : 30 s pour l'API, 300 s pour le stockage (`PSDK/Api/ProtonApiDefaults.cs:5`, `SDK/ProtonDriveDefaults.cs:5`, `SDK/ProtonDriveClient.cs:397-401`), réglables par `ProtonDriveClientOptions` (`PROTO:447-458`).

### 2.2 Compte, adresses, clés : clés privées déverrouillées à travers la frontière

[V] `account_request_action` doit répondre à cinq demandes (`PROTO:259-291`, interface `SDK/IProtonAccountClient.cs:6-13`) : `GetAddress`, `GetDefaultAddress` → `Address` avec ses `AddressKey` ; `GetAddressPrimaryPrivateKey` → `BytesValue` ; `GetAddressPrivateKeys` → `RepeatedBytesValue` ; `GetAddressPublicKeys(email)` → `RepeatedBytesValue`.

[V] Les clés privées doivent arriver **déjà déverrouillées** : le SDK fait `PgpPrivateKey.Import(response.Value.Span)` (`CEX/InteropProtonAccountClient.cs:34`, `:42`), dont le paramètre s'appelle `unlockedKeyBytes` et dont le type est documenté « Represents an unlocked OpenPGP private key » (`DC/src/dotnet/Pgp/PgpPrivateKey.cs:7-9`, `:86-97`).

Conséquence : tout l'amorçage du compte est à écrire côté Rust. Ce que fait le module Account C# montre ce que cela recouvre [V] :

- connexion SRP (`ACC/ProtonApiSession.cs:109-123`), second facteur par code (`:269-275`), mode deux mots de passe (`:145-155`, `:277-292`) ;
- dérivation de la phrase secrète des clés par bcrypt à partir des sels (`:330-336`) ;
- déverrouillage des clés utilisateur (`ACC/ProtonAccountClient.cs:64-109`) ;
- déchiffrement **et vérification de signature** du jeton de chaque clé d'adresse, puis déverrouillage (`ACC/Addresses/AddressOperations.cs:165-173`, `:225-243`) ;
- récupération des clés publiques actives d'un e-mail (`:90-122`).

**L'option (c) ne dispense donc pas d'une pile SRP + OpenPGP côté Rust.** Elle ne délègue au SDK que la cryptographie des nœuds Drive.

[V] Le module Account C# (`refs/sdk/incubating/account/cs`, 83 fichiers) implémente tout cela, mais n'a aucun export C (aucune requête de login dans `PROTO:18-117`) et son README le déclare provisoire : « not planned to be published or promoted outside of the incubating directory », « might not have all the features required » (`refs/sdk/incubating/account/README.md:3-5`).

### 2.3 Cache : géré par le SDK, l'hôte donne un chemin et une clé

[V] Contrairement au SDK TS, l'hôte ne fournit pas d'implémentation de cache : il passe `cache_path` et, en option, `cache_encryption_key` de 32 octets (`PROTO:473`, `:484-486`). Le SDK ouvre lui-même une base SQLite (`CEX/InteropProtonDriveClient.cs:48-55`) en WAL (`PSDK/Caching/SqliteCacheRepository.cs:323-327`), plafonnée à 1 000 entrées avec éviction LRU (`:36-41`, `:158-178`).

[V] Ce cache contient des secrets : clés de partage et données d'opération des nœuds, dont clés et clés de session (`SDK/Caching/DriveCache.cs:58-83`). Sans `cache_encryption_key` ils sont en clair dans le fichier. Avec, chaque valeur est chiffrée en AES-GCM sous une clé dérivée par HKDF (`PSDK/Caching/EncryptedCacheRepository.cs:84-111`). Pour respecter la contrainte du brief (pas de clé lisible sur disque), il faut soit omettre `cache_path`, soit passer une clé tirée du trousseau.

[V] Ce cache est un cache de métadonnées et de secrets à 1 000 entrées, pas un état de synchronisation : la base d'état du démon reste entièrement à écrire.

### 2.4 Journalisation, métriques, feature flags

[V] Tous optionnels dans le code, à condition d'envoyer un `Telemetry{}` vide (§1.2) :

- journal : `log_action` ou `logger_provider_handle` (`PROTO:10-16`), messages `LogEvent{level, message, category_name}` (`PROTO:150-154`). `IsEnabled` retourne toujours `true` (`CEX/Logging/InteropLogger.cs:42-45`) : chaque trace est formatée, sérialisée et poussée à travers la frontière ; le filtrage est à faire côté hôte ;
- métriques : `record_metric_action` reçoit des `MetricEvent` (`PROTO:156-159`), ignorable ;
- feature flags : `feature_enabled_function`, un seul drapeau connu, `DriveSmallFileUpload` (`SDK/FeatureFlags.cs:5`) ; sans fonction, tout est désactivé (`CEX/InteropProtonDriveClient.cs:61-63`).

### 2.5 Comment les octets traversent la frontière

[V] Deux variantes par sens :

- **par flux** : `UploadFromStreamRequest.read_action` (le SDK tire le clair dans son tampon épinglé, l'hôte répond `Int32Value`) et `DownloadToStreamRequest.write_action` (le SDK pousse le clair, l'hôte répond vide), avec `seek_action`, `cancel_action`, `dispose_action` optionnels (`PROTO:534-544`, `:1003-1011`, `CEX/InteropStream.cs:91-120`, `:162-183`) ;
- **par chemin** : `UploadFromFileRequest.file_path` et `DownloadToFileRequest.file_path` (`PROTO:547-554`, `:1014-1019`). Le SDK ouvre alors le fichier lui-même : en lecture partagée pour l'upload (`SDK/Nodes/Upload/FileUploader.cs:67`), en `FileMode.Create` exclusif pour le download (`SDK/Nodes/Download/FileDownloader.cs:29`). Il écrit donc directement dans le chemin donné, sans fichier temporaire ni renommage atomique : c'est à l'hôte de viser un fichier temporaire.

[V] Dans les deux variantes, les **blocs chiffrés** traversent de toute façon la frontière, puisque le HTTP est côté hôte :

- envoi : l'hôte reçoit `HttpRequest.sdk_content_handle` et tire le corps par des `StreamReadRequest` successifs dans un tampon natif à lui (`CEX/InteropHttpClientFactory.cs:99-106`, `CEX/InteropStream.cs:66-75`) ;
- réception : l'hôte rend `HttpResponse.bindings_content_handle`, puis le SDK tire le corps par `response_content_read_action` et signale la fin par `response_content_dispose_action` (`CEX/InteropHttpClientFactory.cs:119-131`).

[V] Empreinte mémoire bornée : blocs de 4 MiB (`SDK/Nodes/Upload/RevisionWriter.cs:19`), 6 transferts de blocs en parallèle par défaut (`SDK/ProtonDriveClient.cs:28`, `SDK/Nodes/TransferQueue.cs:39-43`), tampons en mémoire via `RecyclableMemoryStream` (`SDK/IO/TransferBufferStreamProvider.cs:24-29`). Une option de compilation `EnableTransferStorageBuffer` remplace ces tampons par des fichiers temporaires `mkstemp` supprimés aussitôt (`SDK/Proton.Drive.Sdk.csproj:13-15`, `SDK/IO/TransferBufferStreamProvider.cs:31-60`, `SDK/IO/LibC.cs:7-14`).

---

## 3. Build

### 3.1 Cibles et NativeAOT

[V]

- Cible unique `net10.0` (`refs/sdk/config/cs/Build.props:4`), `PublishAotUsingRuntimePack` activé (`:10`). Passage à .NET 10 dans `cs/v0.14.0` du 2026-04-28 (`CHLOG:307-312`).
- `Proton.Drive.Sdk.CExports` : `PublishAot=true`, bibliothèque nommée `proton_drive_sdk`, crypto native nommée `proton_crypto` (`CEX/Proton.Drive.Sdk.CExports.csproj:4-8`). Le lock file fige `Microsoft.DotNet.ILCompiler` 10.0.14 (`CEX/packages.lock.json:17-21`).
- La solution publique ne contient que deux projets (`refs/sdk/Proton.Drive.Sdk.slnx:2-3`). Aucun projet de test C# ni fichier de CI dans le clone.

### 3.2 RID : `linux-x64` n'est ni exclu ni prévu explicitement

[V] Conditions présentes dans les fichiers de build :

- `linux-bionic*` (Android) : SONAME imposé et `DisableUnsupportedError` (`CEX/Proton.Drive.Sdk.CExports.csproj:33-40`) ;
- `ios*`, `osx*` : bibliothèque **statique** (`:43-45`), liens iOS (`:47-50`), SQLite du système (`PSDK/Proton.Sdk.csproj:24-27`) ;
- `win*` : constante `WINDOWS` (`refs/sdk/client/cs/Directory.Build.targets:7`) ;
- « tout le reste » (donc `linux-x64`) : bibliothèque partagée, SQLite par les paquets `SQLitePCLRaw.config.e_sqlite3` + `SQLite` (`PSDK/Proton.Sdk.csproj:19-22`).

Indices indirects que le C# tourne sur Linux glibc [V] : la bibliothèque crypto a des recettes `linux-x64` et `linux-arm64` (`DC/src/rust/proton-crypto-ffi/justfile:45-46`) ; un commentaire évoque des lock files différant « between Linux and macOS » et un CLI C# compilé en AOT (`refs/sdk/config/cs/Build.props:37-39`), CLI absent du miroir (le `cli/` public est en TypeScript).

Ce qui manque [V] : les consommateurs visibles des exports C sont Kotlin (`linux-bionic`) et Swift (`ios`/`osx`) ; aucun pour Linux de bureau. Les recettes de publication sont dans `internal/ci/just/client-cs.just` (cité par `Build.props:33`, `:54`), absent du clone, comme tout `internal/`. La condition `'$(_IsPublishing)' == 'yes'` de `Directory.Build.targets:5` suggère en outre des propriétés passées par cette CI interne [S].

[R] Binaires officiels publiés : Android sur Maven Central (`me.proton.drive:sdk`, jusqu'à `0.33.1` et `0.33.1-rust`, mis à jour le 2026-11-19), Apple sur GitHub (`ProtonDriveApps/sdk-swift`, `CProtonDriveSDK.xcframework.zip`). L'API GitHub ne liste aucune release pour `ProtonDriveApps/sdk`. **Aucun binaire `linux-x64` trouvé.**

[S] Par défaut, un projet bibliothèque avec `PublishAot` produit une bibliothèque partagée ; le commentaire « Produce a static link library by default only for Apple platforms » (`CEX/…csproj:42`) et la copie d'un `libproton_drive_sdk.so` par Gradle (`KT/sdk/build.gradle.kts:175-180`) vont dans ce sens.

### 3.3 Dépendances NuGet

[V] `refs/sdk/nuget.config:3-5` ne déclare que nuget.org, mais `:8-10` rattache `Proton.*` à une source nommée `Proton` qui n'est définie nulle part : c'est un flux privé.

[R] `Proton.Cryptography`, `Proton.Drive.Sdk` et `Proton.Sdk` n'existent pas sur nuget.org (HTTP 404 sur l'index de chaque paquet ; recherche sans résultat).

[V] Seul `Proton.Cryptography` est une dépendance externe du build (`PSDK/Proton.Sdk.csproj:16`) ; les deux autres sont des projets du dépôt. Les autres paquets sont publics : `Google.Protobuf` 3.35.1, `Grpc.Tools` 2.84.0, `Polly` 8.8.0, `Microsoft.Extensions.Http` 10.0.14, `Microsoft.IO.RecyclableMemoryStream` 3.0.1, `Microsoft.Data.Sqlite.Core` 10.0.14, `SQLitePCLRaw.config.e_sqlite3` 3.0.5, `SQLite` 3.54.0, `CommunityToolkit.HighPerformance` 8.4.2, `System.Numerics.Tensors` 10.0.14 (`refs/sdk/config/cs/Packages.props:12-37`, `refs/sdk/client/cs/Directory.Packages.props:4-6`).

[V] **Deux backends crypto** (`refs/sdk/config/cs/Packages.props:4-9`) : `CryptoBackend=go` par défaut → `Proton.Cryptography` 0.32.1 ; `CryptoBackend=rust` → 0.40.1. Le backend Go est en sursis : « The go backend has none [lock file] until it is removed » (`refs/sdk/config/cs/Build.props:30-33`). Le lock file public est celui du backend Rust (`CEX/packages.lock.json:248-256`).

[V] Le client Windows officiel référence `Proton.Drive.Sdk` version `0.32.1-rust` (`refs/windows-drive/sync/cs/Directory.Packages.props:24`) : Proton livre déjà le backend Rust en production, depuis son flux privé.

### 3.4 Dépendances natives

1. **`libproton_crypto.so`** : à construire depuis `dotnet-crypto` (§4). [V] Nom fixé par `DC/src/dotnet/Interop/Constants.cs:5`.
2. **`libe_sqlite3.so`** : [R] le paquet `SQLite` 3.54.0 de nuget.org (publié le 2026-10-12) contient `runtimes/linux-x64/native/libe_sqlite3.so` et `linux-arm64`. Pour Android, Proton le compile lui-même (`KT/scripts/build-sqlite.sh`).
3. **OpenSSL du système** : [V] le SDK utilise `System.Security.Cryptography` (`AesGcm`, `HKDF`, `IncrementalHash` : `PSDK/Caching/EncryptedCacheRepository.cs:88-101`, `SDK/Nodes/Upload/RevisionDraft.cs:38`), et Proton doit livrer `libcrypto.so`/`libssl.so` avec le binding Android (`KT/scripts/build-native-libs.sh:3-5`, `KT/scripts/build-openssl.sh:14`). [S] Sur Linux glibc, .NET charge l'OpenSSL du système à l'exécution.
4. **ICU** : [V] aucun `InvariantGlobalization` dans les fichiers de build (recherche sans résultat), et Swift lie `icucore` (`SW/Package.swift:48`). [S] Sur Linux, le runtime chargera `libicu` du système.
5. **Résolution des noms** : [V] `override_native_library_name` enregistre une table de substitution consultée par `ResolvingUnmanagedDll` (`CEX/NativeLibraryResolver.cs:14-33`) ; Kotlin s'en sert pour rediriger `proton_crypto` vers `gojni` (`KTS/ProtonDriveSdk.kt:125-134`). [S] On peut y passer un chemin absolu pour maîtriser l'emplacement des `.so`.

### 3.5 Recette reconstituée (non exécutée)

[S] Assemblage déduit des fichiers lus ; aucune étape n'a été lancée.

1. Dans `DC/src/rust/proton-crypto-ffi` : `just builder=cargo mode=release linux-x64` (`justfile:2-7`, `:17-20`, `:45`) → `bin/runtimes/linux-x64/native/libproton_crypto.{a,so}`. Requiert `cargo`, `just`, `jq` (`:1`).
2. `dotnet pack -c Release -p:Version=0.40.1 src/dotnet/Proton.Cryptography.csproj --output <flux local>` (`DC/README.md:57`) ; le projet embarque `../../bin/**` (`DC/src/dotnet/Proton.Cryptography.csproj:32-35`).
3. Déclarer un flux NuGet local nommé exactement `Proton` (`refs/sdk/nuget.config:8-10`).
4. `dotnet publish CEX/ -c Release -r linux-x64 -p:CryptoBackend=rust` → `libproton_drive_sdk.so`. Requiert le SDK .NET 10 et, [S], `clang` et les en-têtes zlib.
5. Livrer `libproton_drive_sdk.so`, `libproton_crypto.so`, `libe_sqlite3.so`.
6. Côté Rust : générer les types depuis `PROTO`, déclarer les trois `extern "C"`, écrire les callbacks.

Points d'accroche connus :

- [R] `dotnet-crypto` n'a aucun tag sur GitHub : impossible de savoir quel commit correspond à 0.40.1. [V] Contrôle ponctuel favorable : sept symboles utilisés par le SDK existent à HEAD (`PgpConfiguration.DefaultAeadStreamingChunkLength` et `GetAeadDecryptionMinimumInputLength` : `DC/src/dotnet/Pgp/PgpConfiguration.cs:9-14` ; `PgpProfile.ProtonAead` : `DC/src/dotnet/Pgp/PgpProfile.cs:6` ; `PgpSessionKey.IsAead` : `DC/src/dotnet/Pgp/PgpSessionKey.cs:123` ; `SrpClient.GetDefaultModulusVerificationKey` et `HashPassword` : `DC/src/dotnet/Srp/SrpClient.cs:88`, `:105`). Ce n'est pas une compilation.
- [V] `PROTO:1` est en `edition = "2023"` avec `features.utf8_validation = NONE` (`:4`). [S] La prise en charge des *editions* par l'outillage protobuf Rust est à vérifier.
- [V] Les configurations `*WithSearch` ne sont pas constructibles : elles référencent `incubating/search/…` (`SDK/Search.targets:4`, `CEX/Search.StaticLink.targets:5`), absent du clone. La configuration par défaut l'exclut (`refs/sdk/config/cs/Build.props:122-123`).

### 3.6 Taille attendue

Aucun artefact dans le dépôt, donc pas de mesure. Seul repère dur [R] : `CProtonDriveSDK.xcframework.zip` de `sdk-swift` pèse 83 475 054 octets (0.33.1, crypto Go fournie à part) et 104 320 278 octets (0.33.1-rust, crypto liée statiquement), pour plusieurs tranches Apple de bibliothèques statiques non liées.

[S] Estimation pour `linux-x64` lié et sans symboles : de l'ordre de 15 à 30 Mo pour `libproton_drive_sdk.so`, quelques Mo pour `libproton_crypto.so`, environ 1 à 2 Mo pour `libe_sqlite3.so`. À mesurer.

---

## 4. dotnet-crypto (`Proton.Cryptography`)

**Architecture.** [V] « wraps `proton-rpgp` and `proton-srp` for use in .NET projects » (`DC/README.md:5`). Deux couches :

- **C#** (`DC/src/dotnet`, 6 537 lignes) : types `PgpPrivateKey`, `PgpSessionKey`, `PgpEncrypter`, `PgpDecrypter`, flux de chiffrement, `SrpClient`… qui appellent la bibliothèque native par `LibraryImport("proton_crypto")` (`DC/src/dotnet/Interop/Constants.cs:5`, ex. `DC/src/dotnet/Pgp/PgpPrivateKey.cs:186-217`). `net10.0`, `DisableRuntimeMarshalling` (`DC/src/dotnet/Proton.Cryptography.csproj:4`, `:12`). 67 imports natifs.
- **Rust** (`DC/src/rust/proton-crypto-ffi`, 7 321 lignes) : crate `proton-crypto`, bibliothèque `proton_crypto` en `cdylib` et `staticlib` (`Cargo.toml:2`, `:6-8`), dépendant de `proton-rpgp = "0.9"` et `proton-srp = "0.8"` (`:15-16`). 67 points d'entrée `no_mangle`. Erreurs rendues en `InteropError{message, message_length}` avec interception des paniques (`src/interop.rs:27-32`, `:75-83`). Les flux tournent sur un fil fourni par l'hôte .NET (`src/worker.rs:16-27`, `DC/src/dotnet/Interop/WorkDispatcher.cs:9-25`) ou sur un fil créé par Rust (`src/worker.rs:32-45`).

**Plus de gopenpgp à ce commit.** [V] Aucune source Go dans le dépôt ; les seules traces sont l'installation de `golang` dans le Dockerfile (`DC/build/Dockerfile:35-39`) et deux commentaires. Le backend Go (0.32.x) vient donc d'un historique antérieur que le clone superficiel ne contient pas.

**D'où viennent `proton-rpgp` et `proton-srp`.** [V] `Cargo.toml:15-16` les demande au registre `proton`, soit `sparse+https://rust-registry.proton.me/index/` (`.cargo/config.toml:7-8`). [R] Cet index répond publiquement (HTTP 200 sur `config.json` et sur les entrées des deux crates, versions 0.9.0, 0.10.0 et 0.11.1 de `proton-rpgp` listées) ; le téléchargement d'une `.crate` n'a pas été testé. [R] Les deux crates sont aussi sur crates.io : `proton-rpgp` 0.9.0 et `proton-srp` 0.8.4, publiées le 2026-10-08. [V] Leurs sources sont dans `refs/proton-crypto-rs` (`proton-rpgp` 0.10.0, `proton-srp` 0.9.0 : `refs/proton-crypto-rs/Cargo.toml:82-101`) ; `proton-rpgp` est une surcouche de `rpgp` (`pgp = "0.21.0"`, `refs/proton-crypto-rs/proton-rpgp/Cargo.toml:10`).

**Build.** [V] Par `just` (`justfile`), avec `cross` par défaut et `cargo` en CI (`:4-5`). Cibles : `linux-x64`, `linux-arm64`, `linux-bionic-{x64,arm,arm64}`, `osx-{x64,arm64}`, `ios-arm64`, `iossimulator-arm64`, `win-{x64,arm64}` (`:45-59`) ; les cibles Apple exigent macOS (`:31`, `:39`). Profil release : LTO, une unité de génération, symboles retirés (`Cargo.toml:18-21`). L'image `cross` désignée est privée (`harbor.protontech.ch/drive/dotnet/build-crypto:latest`, `Cross.toml:1-2`) : hors de Proton il faut `builder=cargo`.

**Documentation en retard sur le code.** [V] Le README cite `build/build-rust.sh` (`DC/README.md:47`, `:52`), absent du dépôt (seul `build/Dockerfile` existe), demande `dotnet-sdk-9.0` (`:18`) alors que la cible est `net10.0`, et laisse un `#TODO Rust` (`:19`).

**Licence.** [V] MIT, © 2025 Proton AG (`DC/LICENSE.txt:1-3`). Le SDK est MIT (`refs/sdk/LICENSE.md:1-3`), `proton-crypto-rs` aussi (`refs/proton-crypto-rs/Cargo.toml:15`). « Contributions are not accepted at the moment » (`DC/README.md:75`). Proton précise pour `proton-crypto-rs` : « Not intended or vetted for general usage outside Proton » (`refs/proton-crypto-rs/README.md:4`).

**Conséquence pour l'option (c).** Avec le backend Rust, la chaîne est : démon Rust → FFI → .NET NativeAOT → P/Invoke → `libproton_crypto.so` (Rust). La brique cryptographique que (c) « apporte » est une crate qu'un projet Rust peut dépendre directement. Et comme l'amorçage du compte reste côté Rust (§2.2), le processus contiendrait deux exemplaires de cette crypto.

---

## 5. Bindings Kotlin et Swift

**État déclaré.** [V] « Koltin and Swift bindings are still in incubation and are not guaranteed to have stable interface across releases » (`refs/sdk/client/README.md:10`). « Incubating does **not** mean unfinished or unsuitable for production. Proton clients ship with these modules » mais « The API may change without prior announcement » (`refs/sdk/incubating/README.md:17-20`). « These bindings do not have the same interface yet and is still evolving » (`:28`).

**Publication.** [R] Alignée sur chaque version C#, en deux variantes de crypto : Maven Central `me.proton.drive:sdk` `0.33.1` et `0.33.1-rust` ; GitHub `sdk-swift` `0.33.1` et `0.33.1-rust` (2026-11-19). [V] Variante choisie par saveur Gradle (`KT/sdk/build.gradle.kts:47-61`) : `go` redirige `proton_crypto` vers `libgojni.so` de `me.proton.crypto:android-golib` (`KT/libs.versions.toml:11`, `KTS/ProtonDriveSdk.kt:125-134`) ; `rust` embarque `libproton_crypto.so` (`KT/sdk/build.gradle.kts:184-189`).

**Comment ils appellent la bibliothèque.**

- [V] **Kotlin** (7 802 lignes + 625 lignes de C JNI) : `System.loadLibrary("proton_drive_sdk_jni")` (`KTS/ProtonDriveSdk.kt:24-27`). Le JNI expose `handleRequest`/`handleResponse` (`KT/sdk/src/main/jni/proton_drive_sdk.c:11-48`) et treize trampolines C dont il rend l'adresse à Kotlin pour la placer dans les messages (`:137-226`). Chaque requête crée un objet `ProtonDriveSdkNativeClient` dont une référence faible sert de `bindings_handle` (`KTS/internal/ProtonDriveSdkNativeClient.kt:52`, `:74-79`) ; les envois sont sérialisés dans une file par objet (`KTS/internal/JniBaseProtonDriveSdk.kt:16`, `KTS/internal/TaskQueue.kt:12-13`).
- [V] **Swift** (9 458 lignes) : appel direct du C par un module `CProtonDriveSDK` (`refs/sdk/client/cs/headers/module.modulemap:1-4`, `SW/Sources/Plumbing/SDKRequestHandler.swift:98`), registre de handles de callbacks (`:95-96`), décodage de la réponse par inspection du type `Any` (`:106-238`). Liaison **statique** qui tire le runtime .NET : frameworks `GSS`, `sqlite3`, `icucore` et un objet d'amorçage `libbootstrapperdll` (`SW/Package.swift:44-61`). Binaire téléchargé (`:29-33`).

**Forme de l'API exposée.**

- [V] Kotlin : fonctions `suspend` et `Flow` (`KTS/ProtonDriveClient.kt:23-54`), `Uploader.uploadFromStream(channel)` (`KTS/Uploader.kt:7-15`), `DownloadController` avec `pause`/`tryResume` (`KTS/DownloadController.kt:6-15`). L'hôte fournit un `ClientHost{userId, httpClient, userAddressResolver, publicAddressResolver}` (`KTS/ClientHost.kt:4-9`), c'est-à-dire exactement le HTTP et le compte du §2.
- [V] Swift : fonctions `async` doublées d'un `cancelXxx(cancellationToken: UUID)` par opération (`SW/Sources/Client/ProtonDriveClient/ProtonDriveClient.swift:236-1166`). Son protocole HTTP se dit lui-même provisoire : « Temporary native-binding API pending a common HTTP-client interface » (`SW/Sources/Client/ProtonDriveClient/HttpClientProtocol.swift:22-26`).

**Ce qu'ils apprennent sur la stabilité de l'ABI.**

1. [V] L'en-tête C est stable parce qu'il est vide de sens : toute l'ABI est dans le `.proto` et dans des signatures de pointeurs non typées.
2. [V] Le binding est construit depuis le même commit que la bibliothèque : Gradle copie l'en-tête, le `.proto` et le `.so` depuis `client/cs` (`KT/sdk/build.gradle.kts:168-189`, `:228-236`). Aucune compatibilité entre versions n'est promise ni testable.
3. [V] Le schéma évolue sans précaution de compatibilité : étiquette 1006 disparue de `Request` sans `reserved` (`PROTO:33-34`), champ 6 sauté dans `UploadFromFileRequest` (`PROTO:551-553`) ; `reserved` n'apparaît que deux fois (`PROTO:1455`, `:1464`).
4. [V] Ruptures d'interop au fil du CHANGELOG : énumérations rendant des UID au lieu des métadonnées (`CHLOG:203`), SHA-1 passé de chaîne à octets (`:179`), type de nœud exigé pour le nom disponible (`:41`), résultats de déplacement et de corbeille rendus un par un (`:97`, `:129`), suppression de `getThumbnails` (`:368`), énumérations d'erreurs réalignées sur l'ordre du proto (`:212`).
5. [V] Le même CHANGELOG liste les bogues que cette frontière a coûtés à Proton : double libération d'un jeton d'annulation (`:769`), clients natifs ramassés par le GC pendant une requête longue (`:565`), fuite mémoire sur la fourniture du SHA-1 (`:340`), interblocage causé par la télémétrie (`:424`), sérialisation des requêtes contre la libération de leur handle (`:106`), fuite de jetons d'annulation (`:105`), fuite de références JNI (`:112`), mauvaise somme de contrôle sur lecture partielle (`:108`), flux de réponse HTTP libérés par détection de fin au lieu d'un signal explicite (`:141`).
6. [V] Les copies publiques sont partielles : `KT/settings.gradle.kts:49` inclut un module `:testapp` et `KT/sdk/build.gradle.kts:65` un répertoire `src/hostExample/kotlin`, absents du clone ; la cible Swift `TestingToolkit` (`SW/Package.swift:63-65`) l'est aussi. Il n'y a ni exemple d'hôte ni test à lire.

---

## 6. C# face au SDK TypeScript

### 6.1 Ce que le C# couvre

[V] API publique de `ProtonDriveClient` (`SDK/ProtonDriveClient.cs:142-373`), toute exposée par les exports C.

| Besoin d'un client de synchro | C# | Référence |
|---|---|---|
| Racine, nœud, nœuds par lot, enfants d'un dossier | oui (enfants : UID seulement) | `SDK/ProtonDriveClient.cs:142-165` |
| Événements de volume avec curseur | oui | `:332-338`, `SDK/Volumes/VolumeOperations.cs:169-214` |
| Upload d'un nouveau fichier | oui | `:190-204` |
| Upload d'une révision | oui, contre la dernière révision connue | `:218-229`, `SDK/Nodes/Upload/NewRevisionDraftProvider.cs:34-39` |
| Download vérifié | oui, par UID de révision | `:237-240`, `SDK/Nodes/Download/RevisionReader.cs:66-73` |
| Création de dossier | oui | `:157-160` |
| Déplacement et renommage | oui, par lots de 150 ; le renommage est un déplacement avec `TargetName` | `:255-261`, `SDK/Nodes/Move/NodeMoveOperation.cs:16`, `SDK/Nodes/Move/NodeMoveItem.cs:11-16` |
| Corbeille : mettre, restaurer, supprimer, lister, vider | oui | `:290-330` |
| Nom disponible (copies de conflit) | oui | `:243-246` |
| Appareils | oui (`DEVICE_TYPE_LINUX` existe) | `:346-373`, `PROTO:788-793` |

**Événements.** [V] `EnumerateEventsAsync` n'est pas un abonnement mais une énumération ponctuelle : sans curseur elle rend seulement le dernier identifiant (`SDK/Volumes/VolumeOperations.cs:175-180`) ; avec curseur elle pagine `v2/volumes/{id}/events/{curseur}` (`SDK/Api/Volumes/VolumesApiClient.cs:34-39`) jusqu'à épuisement. `Refresh` côté serveur donne `EventsContinuityLostEvent` : « mark their current state as stale and resync » (`SDK/Events/EventsContinuityLostEvent.cs:3-4`). L'identifiant de chaque événement est le curseur à persister (`SDK/Events/DriveEvent.cs:9-12`). La cadence de sondage et la persistance sont à la charge de l'hôte. Création, mise à jour et mise à jour de métadonnées sont fondues en un seul `NodeUpdatedEvent` (`SDK/Api/Volumes/Events/VolumeEventDtoExtensions.cs:19-24`). `SharedWithMeUpdatedEvent` et `EventsScopeAccessLostEvent` existent dans le modèle mais ne sont instanciés nulle part dans le cœur (recherche : seules les conversions `CEX/InteropConversionExtensions.cs:274-288`).

### 6.2 Ce que le TS a en plus

[V] D'après `refs/sdk/client/js/src/protonDriveClient.ts` : abonnements et ordonnanceur d'événements (`:412-442`), `renameNode` (`:603`), `copyNodes` (`:656`), révisions `iterateRevisions`/`restoreRevision`/`deleteRevision` (`:768-793`), `getNodeHierarchy` et `getFolderSize` (`:577-590`), gestion du partage, invitations, signets (`:877-1010`), `iterateFolderChildren` rendant des nœuds complets (`:516`), flux lisible à accès direct (`refs/sdk/client/js/src/interface/download.ts:58`), taille inconnue à l'upload (`refs/sdk/client/js/src/interface/upload.ts:24`), événements du SDK tels que `RequestsThrottled` (`refs/sdk/client/js/src/interface/events.ts:1-6`), distinction `NodeCreated`/`NodeUpdated` (`:72-80`). Rien de cela n'est indispensable au périmètre du brief, sauf à vouloir l'ordonnanceur d'événements tout fait.

### 6.3 Éléments du C# utiles à la synchro

[V] La plupart existent aussi côté TS (vérification de blocs, envoi rapide des petits fichiers, pause/reprise, SHA-1 attendu : fichiers `refs/sdk/client/js/src/internal/upload/{blockVerifier,smallFileUploader,controller}.ts`, `interface/upload.ts:34`). Ce que le code C# garantit :

- **Vérification de chaque bloc avant envoi** : déchiffrement du préfixe du paquet chiffré et comparaison aux 16 premiers octets du clair, puis jeton de vérification (`SDK/Nodes/Upload/Verification/BlockVerifierBase.cs:8-9`, `:20-46`) ; une nouvelle tentative de chiffrement en cas d'échec (`SDK/Api/Files/RegularRevisionUploadBackend.cs:28`, `:50-60`).
- **Contrôles d'intégrité à la clôture** : taille envoyée égale à la taille annoncée (`SDK/Nodes/Upload/RevisionWriter.cs:202-207`), SHA-1 attendu fourni par l'hôte (`:216-227`), manifeste des SHA-256 de blocs signé (`:168`, `:250`). Un fichier modifié pendant l'envoi est donc détecté.
- **Concurrence optimiste sur les révisions** : la création porte `CurrentRevisionId` (`SDK/Nodes/Upload/NewRevisionDraftProvider.cs:34-39`) ; un brouillon concurrent lève `RevisionDraftConflictException` (`:104-107`).
- **Nettoyage de ses propres brouillons orphelins**, reconnus par l'UID client (`:97-103`, `SDK/Nodes/Upload/NewFileDraftProvider.cs:172`). Il faut donc persister `ProtonDriveClientOptions.uid` (`PROTO:447-450`), sinon un brouillon laissé par un crash bloque le fichier.
- **Clôture tolérante** : sur `IncompatibleState`, vérifie si la révision est déjà scellée (`SDK/Api/Files/RegularRevisionUploadBackend.cs:150-165`).
- **Reprises sur blocs** : 4 tentatives en download (`SDK/Nodes/Download/BlockDownloader.cs:44`), 1 en upload plus rafraîchissement de la cible sur 404 (`SDK/Api/Files/RegularRevisionUploadBackend.cs:197-231`), respect de `Retry-After` (`:251-265`).
- **Download vérifié** : signature du manifeste contrôlée en fin de téléchargement (`SDK/Nodes/Download/RevisionReader.cs:66-73`, `:366-385`).

**La « reprise d'upload » n'est pas une reprise après redémarrage.** [V] L'état du brouillon (blocs lus, blocs envoyés) est en mémoire (`SDK/Nodes/Upload/RevisionDraft.cs:22-23`). `Resume()` relance la même fonction dans le même `UploadController` (`SDK/Nodes/Upload/UploadController.cs:65-79`, `:140-155`). Une erreur de lecture de la source rend le brouillon non reprenable (`SDK/Nodes/Upload/RevisionWriter.cs:448-451`, avec `// TODO: Seek the content stream and allow resuming the upload`). À la libération, le brouillon inachevé est supprimé côté serveur (`SDK/Nodes/Upload/RevisionDraft.cs:168-175`). Après un arrêt du démon, un gros fichier repart de zéro.

---

## 7. CHANGELOG C#

### 7.1 Versions et dates

[V] `CHLOG`, en tête : `cs/v0.33.1` (2026-11-18, `:3`), `v0.33.0` (2026-11-05, `:10`), `v0.32.1` (2026-10-23, `:21`), `v0.32.0` (2026-10-22, `:25`), `v0.31.1` (2026-10-09, `:32`), `v0.31.0` (2026-10-08, `:38`), `v0.30.0` (2026-10-02, `:48`), `v0.29.2` (2026-09-30, `:54`). Première entrée datée : `cs/v0.1.0-alpha.3` du 2025-10-14 (`:799`). Soit environ 33 versions mineures en 13 mois, toujours en 0.x, une à quatre publications par mois.

Jalons utiles à la synchro [V] : pause/reprise des uploads (`:663`, décembre 2025), vérification SHA-1 (`:521`), .NET 10 (`:312`), énumération des événements (`:245`, 2026-06-12) puis par l'interop (`:118`, 2026-08-26), appareils (`:199-201`), envoi rapide des petits fichiers (`:182`), déplacement (`:163`) puis par lots (`:99`), tampons de transfert sur disque (`:42`), « Resume upload on space available » (`:35`).

### 7.2 Nouveau modèle cryptographique, module de synchronisation, Linux

[V] **Aucune mention** de ces trois sujets dans `CHLOG` : recherche de `linux` sans résultat ; `sync` ne ressort que dans « asynchronous » et « synchronously » ; `crypto` ne ressort que pour des montées de version du paquet (`:238`, `:242`, `:729`), l'horloge (`:298`) et « Address security review of C# crypto » (`:746`). Le C# gère l'AEAD (`:756`, `SDK/Api/Files/RegularRevisionUploadBackend.cs:55`).

[V] Le changement est annoncé au niveau du dépôt : nouveau modèle visé pour « end of 2026/early 2027 », après quoi « any client that only implements the previous cryptography including older SDK releases will **not** interoperate » (`refs/sdk/README.md:23-28`). Le SDK TS en porte déjà des traces : télémétrie `cryptoModel: 'v1' | 'v1.5'` (`refs/sdk/client/js/src/interface/telemetry.ts:142`) et « The service owns the logic to switch between old and new crypto model » (`refs/sdk/client/js/src/internal/nodes/cryptoService.ts:65`). Rien d'équivalent dans le code C# (recherche de `crypto model`, `cryptoModel` sans résultat).

[V] Le README racine classe aussi le public : clients Proton d'abord ; projets personnels non commerciaux autorisés sous conditions ; usage tiers en production « not yet ready » (`refs/sdk/README.md:11-15`). Conditions pour un projet personnel : endpoints officiels, `x-pm-appversion` honnête au format `external-drive-{name}@{semver}-{channel}`, synchronisation par événements, pas de marque Proton, mention « third-party application » à la saisie des identifiants (`:40-71`).

### 7.3 Le module de synchronisation existe, ailleurs

[V] Le README annonce « Sync - Coming soon » (`refs/sdk/README.md:6`) et le clone ne contient aucun module de synchro. Mais le dépôt du client Windows contient sept projets `Proton.Drive.Sdk.Sync.{Agent,Adapter,Client,DataAccess,Engine,Shared,Windows}` (`refs/windows-drive/ProtonDrive.slnx:18-24`), en `net10.0` (`refs/windows-drive/sync/cs/Directory.Build.props:6`), bâtis sur le paquet `Proton.Drive.Sdk` (`refs/windows-drive/sync/cs/Directory.Packages.props:24`), avec des dossiers `ConflictResolution`, `Reconciliation`, `Propagation`, `UpdateDetection`. Ce dépôt est sous GPLv3 (`refs/windows-drive/README.md:7`). Hors de mon périmètre : non analysé ici. Il n'a pas d'export C, donc l'option (c) n'y donne pas accès.

---

## 8. Verdict factuel sur l'option (c)

### 8.1 Ce qu'elle apporte

- [V] La logique Drive maintenue par Proton : 23 017 lignes de C# (`Proton.Drive.Sdk` et `Proton.Sdk`, 507 fichiers) couvrant hiérarchie de clés, noms chiffrés et hachés, protocole d'upload avec vérification, download vérifié, événements, déplacements avec rechiffrement, corbeille.
- [V][R] Un code utilisé en production par Proton : Android et Apple par les bindings, Windows par le paquet NuGet.
- [V] Un rythme de correction soutenu (§7.1).
- [S] Le suivi de la migration cryptographique, **si** le SDK C# la reçoit à temps et si l'on rebâtit alors la bibliothèque : rien dans le code C# ne l'amorce à ce commit (§7.2).
- [V] Une identification reconnue : l'en-tête `x-pm-drive-sdk-version` et la catégorie `ITEM_CREATOR_THIRD_PARTY_WITH_SDK` (`PROTO:1481-1486`).

### 8.2 Ce qu'elle n'apporte pas

- [V] Authentification, session, second facteur, clés du compte : côté hôte, avec SRP et OpenPGP en Rust (§2.2).
- [V] Politique HTTP : en-têtes d'application et de session, réessais 429/5xx des appels ordinaires, rafraîchissement sur 401 (§2.1).
- [V] Ordonnancement des événements et état de synchronisation (§6.1, §2.3).
- [V] Reprise d'un transfert après redémarrage (§6.3).
- [V] Le moteur de synchro de Proton (§7.3).

### 8.3 Coûts

- **Chaîne de build.** [V][S] Trois outillages : Rust pour le démon ; SDK .NET 10 avec compilation AOT (et `clang`) ; à nouveau Rust avec `just` pour `libproton_crypto`. Plus un flux NuGet local nommé `Proton` et l'empaquetage manuel de `Proton.Cryptography`. Pas de Go si l'on prend le backend Rust. Aucune recette publique, aucun binaire `linux-x64` officiel (§3.2). Le brief interdit d'installer des paquets cette nuit et la présence de `dotnet` n'a pas pu être vérifiée : à porter dans `missing_tools.md` le cas échéant.
- **Binding à écrire.** [V] Ordre de grandeur donné par les bindings officiels : 7 800 lignes (Kotlin) et 9 500 (Swift) pour toute la surface. Un sous-ensemble Drive demande environ 27 types de requêtes, une dizaine de callbacks `extern "C"`, le pont HTTP en flux dans les deux sens avec annulation, la politique de réessai, et un pont entre fils .NET et l'exécuteur asynchrone Rust.
- **Maintenance.** [V] Chaque montée de version impose de rebâtir la bibliothèque, régénérer le protobuf et adapter le binding, sans compatibilité ascendante (§5). La migration crypto rendra cette montée obligatoire.
- **Distribution.** [V][S] Trois `.so` à livrer, plus OpenSSL et ICU du système (§3.4), et un runtime .NET avec son ramasse-miettes et son pool de fils dans le démon.

### 8.4 Risques

- **ABI informelle.** [V] Commentaires de signature faux, champs « optionnels » qui ne le sont pas, pas de négociation de version (§1.2, §1.4). La seule spécification fiable est le code des deux bindings officiels.
- **Sûreté.** [V] Handles = pointeurs bruts ; adresses mémoire transportées dans des messages protobuf ; durées de vie de tampons définies par convention (§1.3). [S] Une faute se traduit par un comportement indéfini ou par l'arrêt du processus (§1.5), non par un `Err`.
- **Secrets.** [V] Les clés privées déverrouillées traversent la frontière en `BytesValue` et sont copiées en mémoire managée (`CEX/InteropMessageHandler.cs:341`, `CEX/InteropProtonAccountClient.cs:32-34`). [S] Leur effacement n'est alors plus maîtrisable depuis Rust. Le cache SQLite du SDK contient des clés, en clair sans `cache_encryption_key` (§2.3).
- **Débogage inter-runtime.** [S] Trois mondes dans un processus (Rust, .NET AOT, Rust de la crypto), sans débogueur managé ; le runtime .NET installe ses propres gestionnaires de signaux. [V] Point favorable : les erreurs remontent avec la pile .NET dans `Error.context`.
- **Dépendance à un miroir partiel.** [V] Tests, CI, exemples d'hôte et module de recherche absents du dépôt public (§3.2, §5) : le build `linux-x64` des exports C ne serait validé par personne d'autre que le mainteneur.
- **Calendrier.** [V] SDK déclaré non prêt pour l'usage tiers en production, interface susceptible de changer, migration crypto dans les mois qui viennent (`refs/sdk/README.md:11-30`).

### 8.5 Lecture

Ceci est un jugement, pas un fait.

Pour un mainteneur seul, l'option (c) cumule les obligations d'hôte communes à tout usage d'un SDK Proton (HTTP et compte, donc SRP et OpenPGP en Rust de toute façon) avec la frontière la plus coûteuse à tenir : FFI `unsafe`, compilation AOT sans recette publique, deux runtimes dans le démon. Ce qu'elle apporte en propre face à (a) est la logique Drive maintenue par Proton ; face à (b), seulement l'absence de Node. Or la brique cryptographique qu'elle embarque est déjà du Rust publié (`proton-rpgp`, `proton-srp`), et la même logique Drive existe en TypeScript avec une surface plus large et un paquet npm public (`@protontech/drive-sdk`, `refs/sdk/client/README.md:5`).

Si l'on tient au C# pour bénéficier du code de Proton, une variante mérite d'être comparée avant (c) : un processus auxiliaire C# qui utilise le SDK managé et le module Account directement, sans exports C ni AOT. Elle garde la chaîne .NET mais supprime la frontière FFI et récupère login, second facteur, réessais et épinglage TLS tout faits (`ACC/ProtonApiSession.cs:94-158`, `ACC/ProtonClientConfigurationExtensions.cs:40-109`). Elle hérite du statut provisoire du module Account (§2.2). Non étudiée ici.

---

## Incertitudes

1. **Rien n'a été compilé.** La constructibilité de `Proton.Drive.Sdk.CExports` pour `linux-x64`, la recette du §3.5, la taille du §3.6 et le comportement à l'exécution sont non vérifiés.
2. **Outillage de la machine non inspecté** (refus du bac à sable) : présence et version de `dotnet` (10 requis), `clang`, `cargo`, `just`, `protoc`, et architecture réelle (`x64` ou `arm64`).
3. **Correspondance des versions crypto.** `dotnet-crypto` n'a aucun tag public ; rien ne dit que `fc2c1088` (2026-10-22) est la source de `Proton.Cryptography` 0.40.1 exigée par le SDK du 2026-11-19. Le contrôle sur sept symboles n'est pas une preuve.
4. **Registre cargo de Proton.** L'index répond publiquement ; le téléchargement effectif des crates et la pérennité de cet accès ne sont pas vérifiés. Repli : crates.io (0.9.0 et 0.8.4), au prix d'un correctif du `Cargo.toml`.
5. **Backend Go.** Sa source n'est pas dans le clone superficiel ; je n'ai pas vérifié s'il est constructible pour Linux ni quand il sera retiré.
6. **Comportements .NET marqués [S]** : bibliothèque partagée par défaut en AOT, chargement d'OpenSSL et d'ICU du système, arrêt du processus sur exception non rattrapée dans un export, gestionnaires de signaux, recherche des `.so` voisins, valeur `null` des sous-messages protobuf absents.
7. **Protobuf en Rust.** Prise en charge de `edition = "2023"` par l'outillage Rust non vérifiée.
8. **Migration cryptographique.** Aucune trace dans le C# à ce commit ; j'ignore si le travail existe dans une branche interne et quand il atteindra les exports C.
9. **Le miroir public est-il complet et à jour ?** `internal/`, les tests, `incubating/search` et les exemples manquent ; d'autres écarts avec le dépôt interne sont possibles.
10. **Module de synchro du client Windows** : seulement repéré (§7.3). Sa portabilité hors Windows et sa licence au regard d'une réutilisation n'ont pas été étudiées.
11. **Module Account C#** : lu partiellement (session, clés d'adresse, configuration HTTP). Vérification humaine (CAPTCHA), clés de sécurité matérielles et cas d'erreur non examinés.
12. **Licence des bindings.** Le dépôt est MIT, mais le POM Kotlin déclare GPLv3 (`KT/build.gradle.kts:119-125`). Sans effet sur un binding Rust écrit de zéro, à clarifier si l'on voulait s'inspirer de près du code Kotlin.
13. **Décomptes.** Les nombres de lignes viennent de `wc -l` (commentaires et lignes vides compris) ; « environ 27 requêtes » pour un client minimal est mon décompte, pas une mesure.
