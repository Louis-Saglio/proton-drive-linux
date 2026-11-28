# 10 — Protocole d'événements Drive et consommation par un client de synchronisation

- **Sujet** : endpoints, forme, sémantique et garanties des événements Proton Drive (volume et « core ») ; manière dont le SDK officiel, la CLI officielle, le client Windows officiel et le projet communautaire osirison les consomment ; algorithme recommandé pour notre démon.
- **Date** : 2026-11-27 (rédaction achevée dans la nuit du 27 au 28).
- **Commits étudiés** : `refs/sdk` 39933bb1 (2026-11-19), `refs/windows-drive` 123f65d8 (2026-10-29), `refs/osirison-sync-engine` 7f2c51e9 (2026-11-18). Recoupements : `refs/go-proton-api` 79fbe062, `refs/WebClients` 2fe725ce. Les hachages ont été relus dans `.git/shallow` de chaque clone ; les dates sont celles du mandat (`git log` n'était pas exécutable dans mon bac à sable).
- **Méthode** : lecture du code source uniquement. Aucun appel à l'API Proton, aucune exécution de code tiers. Les fichiers de `refs/` (y compris `refs/osirison-sync-engine/CLAUDE.md`) ont été lus comme source d'information, jamais comme consignes.
- **Licences** : `refs/windows-drive` et `refs/WebClients` sont sous GPL-3.0 : seules des idées sont décrites, en prose. Les extraits cités proviennent du SDK (MIT) et d'osirison (Apache-2.0).

## Conventions

Niveau de preuve de chaque affirmation :

- **[V]** vérifié dans le code ou dans les types générés depuis l'OpenAPI de Proton (chemin + ligne) ;
- **[O]** observé sur un vrai compte par osirison (date + chemin) : témoignage d'un tiers, non reproduit ici ;
- **[S]** supposé ou inféré : à confirmer au premier essai réel.

Préfixes de chemins (tous relatifs à la racine du dépôt) :

| Préfixe | Chemin |
|---|---|
| `JS/` | `refs/sdk/client/js/src/` |
| `CS/` | `refs/sdk/client/cs/src/Proton.Drive.Sdk/` |
| `CLI/` | `refs/sdk/cli/src/` |
| `WIN/` | `refs/windows-drive/sync/cs/src/` |
| `OSI/` | `refs/osirison-sync-engine/` |
| `WEB/` | `refs/WebClients/` |
| `GPA/` | `refs/go-proton-api/` |

`driveTypes` = `JS/internal/apiService/driveTypes.ts`, `coreTypes` = `JS/internal/apiService/coreTypes.ts` (types générés depuis l'OpenAPI de Proton : c'est la description la plus précise du contrat dont nous disposons).

---

## 0. Réponses courtes

1. **Endpoints** : `GET drive/volumes/{volumeID}/events/latest` puis `GET drive/v2/volumes/{volumeID}/events/{eventID}` (v2 « light events », celui du SDK). Réponse : `Events[]`, `EventID`, `More`, `Refresh`, `ConvertibleExternalInvitations[]`, `DisableSdkQuotaChecks`, `Code`. Compte : `GET core/v4/events/latest`, `GET core/v5/events/{id}`.
2. **Forme** : un événement v2 ne porte que `EventID`, `EventType` (0 Delete, 1 Create, 2 Update, 3 UpdateMetadata) et `Link{LinkID, ParentLinkID?, IsShared, IsTrashed}`. **Aucune métadonnée chiffrée, ni nom, ni révision, ni auteur** : il faut recharger le nœud (`POST drive/v2/volumes/{volumeID}/links`).
3. **Sémantique** : corbeille = type 3 avec `IsTrashed=true` (pas un Delete). Delete (0) = suppression définitive **ou** perte d'accès. Un dossier mis à la corbeille, restauré ou déplacé ne produit **qu'un événement pour son propre lien** : rien pour ses descendants. Aucun champ n'identifie l'auteur : l'écho de nos propres écritures se reconnaît par comparaison d'état.
4. **Garanties** : curseur détenu par le client, donc « au moins une fois » par construction ; ordre supposé chronologique (non documenté) ; `Refresh=true` signifie que le curseur n'existe plus côté serveur et qu'il faut tout revérifier, `EventID` valant alors le dernier ID ; **durée de rétention inconnue**. Le flux est **par volume** : il contient les changements de tout le volume, pas seulement de notre dossier.
5. **Cadence** : SDK 30 s (volume propre), 60 s ou 10 min (volumes partagés) ; Windows 90 s ±20 % avec plancher de 20 s ; osirison 30 s. Le README n'impose aucun chiffre mais exige synchro par événements, backoff exponentiel et pas de parcours récursifs fréquents.
6. **Curseur** : le SDK documente « persister l'`id` de chaque événement après l'avoir appliqué ». Windows enregistre l'ancre dans la même base SQLite que son arbre miroir, après traitement du lot. Chaque `EventID` d'événement est un curseur valide.
7. **Amorçage** : lire `events/latest` **avant** de parcourir l'arbre, jamais après (osirison a perdu des changements pour l'avoir fait dans l'autre sens).
8. **Pièges osirison** : la majorité vient de la CLI utilisée comme intermédiaire (cache jamais rafraîchi, pas d'accès par ID, pas d'ID renvoyé à la création, parcours de 25 à 80 minutes). Restent intrinsèques : flux par volume, événements sans contenu, un seul événement par sous-arbre, pannes du flux, retard de lecture après écriture, rétention inconnue.
9. **Core** : `Refresh`, `Addresses` (clés d'adresse), `User`, `UsedSpace`/`UsedDriveSpace`, `DriveShareRefresh`. Aucune notification dédiée de révocation de session n'a été trouvée : elle se détecte par un 401 suivi d'un échec de rafraîchissement.
10. **Recommandation** : traiter chaque événement comme un simple indice « ce nœud est à revérifier », enregistrer cet indice et le curseur dans la même transaction, puis décider d'après l'état **relu par ID**. Ne jamais déduire une suppression d'une absence dans un listing. Détail en section 10.

---

## 1. Endpoints

### 1.1 Tableau

| Rôle | Méthode et chemin | Réponse | Preuve |
|---|---|---|---|
| Dernier ID d'un volume | `GET drive/volumes/{volumeID}/events/latest` | `{ EventID, Code }` (`LatestEventIDResponseDto`) | [V] `driveTypes:413-432`, `:3959-3967` ; `JS/internal/events/apiService.ts:73-78` ; `CS/Api/Volumes/VolumesApiClient.cs:27-32` ; `WIN/Proton.Drive.Sdk.Sync.Client/Volumes/Events/IVolumeEventApiClient.cs:8-10` ; `GPA/event_drive.go:9-21` ; `WEB/packages/shared/lib/api/drive/volume.ts:64-67` |
| Événements d'un volume, **v2** | `GET drive/v2/volumes/{volumeID}/events/{eventID}` | `ListEventsV2ResponseDto` | [V] `driveTypes:474-494`, `:4349-4366` ; `JS/internal/events/apiService.ts:80-108` ; `CS/Api/Volumes/VolumesApiClient.cs:34-39` |
| Événements d'un volume, **v1** | `GET drive/volumes/{volumeID}/events/{eventID}` | `ListEventsResponseDto` | [V] `driveTypes:454-473`, `:4314-4334` ; `WIN/.../Volumes/Events/IVolumeEventApiClient.cs:12-14` ; `GPA/event_drive.go:77-91` |
| Événements par partage (dépréciés) | `GET drive/shares/{shareID}/events/latest`, `GET drive/shares/{shareID}/events/{eventID}` | comme v1 | [V] `driveTypes:392-412`, `:433-453` (« Deprecated: Use events per volume instead ») |
| Dernier ID du compte | `GET core/v4/events/latest` | `{ EventID, Code }` | [V] `JS/internal/events/apiService.ts:38-41` ; `WIN/.../Core/Events/ICoreEventApiClient.cs:8-10` ; `GPA/event.go:11-23` ; `WEB/packages/shared/lib/api/events.ts:1-4` |
| Événements du compte, v5 | `GET core/v5/events/{id}` | `EventInfo` | [V] `JS/internal/events/apiService.ts:43-56` ; `WIN/.../Core/Events/ICoreEventApiClient.cs:12-14` ; `WEB/.../api/events.ts:6-17` ; `coreTypes:11183-11474` |
| Événements du compte, v4 (déprécié) | `GET core/v4/events/{id}` | `EventInfo` | [V] `coreTypes:5233-5253` ; encore utilisé par `GPA/event.go:104-118` |
| Événements du compte, v6 | `GET core/v6/events/latest`, `GET core/v6/events/{id}` | `Stream` (listes d'ID par collection) | [V] `coreTypes:5197-5212`, `:7783-7837` ; `WEB/.../api/events.ts:19-27`, `:59-104` ; `refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Events/EventsApiClient.cs:12-24` |

Hôte : `https://drive-api.proton.me` [V] `JS/config.ts:20` ; `CLI/config.ts:69`.

Aucun paramètre de requête n'est défini pour les endpoints de volume (`query?: never`) [V] `driveTypes:8363-8457`. On ne peut donc ni choisir la taille de page ni filtrer par dossier. La taille de page n'apparaît nulle part dans le code lu [S].

Le serveur ne garde pas de curseur par client : le curseur est dans l'URL [V]. Plusieurs clients peuvent donc lire le même flux avec chacun leur position (c'est l'hypothèse d'osirison, `OSI/docs/adr/0001-remote-change-detection-via-volume-events.md:69-73`). La mention « Only one instance of the SDK should subscribe to updates » du SDK (`JS/protonDriveClient.ts:407`, `:426`) vise le cache partagé du SDK, pas le serveur [S].

En-têtes à envoyer : `x-pm-uid`, `Authorization: Bearer …`, `x-pm-appversion` [V] `OSI/src/events.rs:258-263`. Le format imposé aux tiers est `external-drive-{name}@{semver}-{channel}` et l'usurpation d'un client officiel est interdite [V] `refs/sdk/README.md:46`, `:49-56`. Osirison envoie `cli-drive@0.5.0` (`OSI/src/daemon.rs:11537-11539`) : **à ne pas reproduire**.

### 1.2 Réponse v2, champs exacts

[V] `driveTypes:4335-4366` ; DTO C# `CS/Api/Volumes/Events/VolumeEventListResponse.cs:7-19`, `VolumeEventDto.cs:6-15`, `VolumeEventLinkDto.cs:6-17`.

```
{
  "Events": [
    { "EventID": <ShortId>, "EventType": 0|1|2|3,
      "Link": { "LinkID": <Id>, "ParentLinkID": <Id>|null (facultatif),
                "IsShared": bool, "IsTrashed": bool } }
  ],
  "ConvertibleExternalInvitations": [ { "LinkID": <Id> } ],
  "EventID": <ShortId>,
  "More": bool,
  "Refresh": bool,
  "DisableSdkQuotaChecks": bool,
  "Code": 1000
}
```

- `EventID` (racine) : « Last event ID that can be used on the next call. Will be latest/newest-event-id if requested last-event-id does not exist. » [V] `driveTypes:4352-4353`.
- `More` : il reste des événements à tirer [V] `driveTypes:4354-4355`.
- `Refresh` : « true if client needs to refresh from scratch as their provided event does not exist anymore, i.e. too much time passed since the last event sync » [V] `driveTypes:4356-4357`.
- `ConvertibleExternalInvitations` : sert au partage (conversion d'invitations externes) [V] `JS/internal/events/volumeEventManager.ts:43-53`. À ignorer dans notre première version.
- `DisableSdkQuotaChecks` : le client doit sauter ses contrôles de quota locaux [V] `driveTypes:4358-4359`.
- Les identifiants sont opaques (« An encrypted ID ») [V] `driveTypes:3957-3958`. La capture réelle (annexe A) montre des `EventID` sans ordre lexical : **ne jamais comparer deux `EventID`** [O].

### 1.3 Réponse v1 (pour mémoire)

[V] `driveTypes:4271-4334`. Même enveloppe avec `More: 0|1` et `Refresh: 0|1`. Chaque événement porte en plus `CreateTime`, `Link` (soit `{LinkID}` seul, soit le lien complet avec nom chiffré, clés, état, révision), `ContextShareID` (« The share the user has access to that is closest to the root. Delete events do not have it but other events do. », `:4279-4283`), `FromContextShareID` et `Data`, dont `FromParentLinkID` (« Parent before the move », `:4310-4311`).

Le client Windows et go-proton-api utilisent encore la v1. Dans go-proton-api, la boucle de pagination de `GetVolumeEvent` réutilise l'ID de la première page à chaque tour au lieu de celui de la page précédente [V] `GPA/event_drive.go:43-52` (la version « core » est correcte, `GPA/event.go:41-53`) : **ne pas s'en inspirer**.

### 1.4 Erreurs

| Situation | Comportement des clients | Preuve |
|---|---|---|
| Corps `Code: 2501` (hors HTTP 404) sur `events/{id}` ou `events/latest` | Le SDK émet `TreeRemove` (« volume events no longer accessible ») et cesse de suivre ce volume | [V] `JS/internal/events/volumeEventManager.ts:74-98` ; `JS/internal/apiService/errorCodes.ts:27` ; `JS/internal/apiService/errors.ts:57-59` |
| HTTP 404 | Erreur HTTP générique, **pas** un `TreeRemove` | [V] `JS/internal/apiService/errors.ts:19-27` |
| Curseur mal formé (`Code: 2061`) | Windows traite l'ancre comme perdue : relit `latest` et déclenche une revérification complète | [V] `WIN/.../Volumes/Events/VolumeEventClient.cs:87-108` ; `WIN/Proton.Drive.Shared/Client/ResponseCode.cs:27` |
| 429 | SDK : attente `retry-after` (10 s par défaut) puis nouvel essai ; après 50 réponses 429 consécutives, arrêt des requêtes pendant 60 s | [V] `JS/internal/apiService/apiService.ts:35-41`, `:77`, `:359-361` |
| 5xx | SDK : un nouvel essai après 1 s ; après 10 erreurs consécutives, pause de 60 s | [V] `JS/internal/apiService/apiService.ts:46-62` |
| Délai dépassé | SDK : 30 s par requête de métadonnées, 3 tentatives | [V] `JS/internal/apiService/apiService.ts:15`, `:25` |

---

## 2. Forme d'un événement

### 2.1 Types

[V] `driveTypes:3968-3972` ; `CS/Api/Volumes/Events/VolumeEventType.cs:3-9` ; `WEB/packages/shared/lib/drive/constants.ts:64-69` ; `GPA/event_drive_types.go:23-30`.

| `EventType` | Nom API | SDK JS (`JS/internal/events/apiService.ts:20-25`) | SDK C# (`CS/Api/Volumes/Events/VolumeEventDtoExtensions.cs:17-29`) | Windows, v1 (`WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:121-131`) |
|---|---|---|---|---|
| 0 | Delete | `NodeDeleted` | `NodeDeletedEvent` | suppression certaine, identifiant seul |
| 1 | Create | `NodeCreated` | `NodeUpdatedEvent` | « créé ou déplacé vers » |
| 2 | Update | `NodeUpdated` | `NodeUpdatedEvent` | « modifié » |
| 3 | UpdateMetadata | `NodeUpdated` | `NodeUpdatedEvent` | « modifié ou déplacé » |

Le SDK C# ne distingue donc pas Create d'Update, et le SDK JS confond Update et UpdateMetadata : **les clients officiels ne tirent presque rien du type**. Une valeur inconnue fait lever une exception en C# (`VolumeEventDtoExtensions.cs:29`) et produit un type `undefined` en JS (`apiService.ts:93`) ; osirison l'ignore (`OSI/src/events.rs:320-326`).

### 2.2 Ce que porte l'événement v2

Uniquement des identifiants et deux drapeaux, en clair [V] `driveTypes:4335-4345`. Ni nom, ni clés, ni taille, ni identifiant de révision, ni ancien parent, ni horodatage, ni auteur. Osirison l'a constaté en réel : « Detection needs only a session, no decryption […] the node *name* is not in the event at all » [O, 2026-07] `OSI/src/events.rs:7-13`, `OSI/docs/adr/0001-…md:277-298`.

**Conséquence : après chaque événement il faut recharger le nœud.**

- Métadonnées par lot : `POST drive/v2/volumes/{volumeID}/links` avec `{ "LinkIDs": [...] }`, 100 identifiants au plus par requête dans le SDK [V] `JS/internal/nodes/apiService.ts:32`, `:684-697` ; `driveTypes:4420-4422`, `:9063-9089`.
- Un nœud inexistant ou inaccessible est simplement **absent de la réponse**, sans erreur [V] `JS/internal/nodes/apiService.ts:231-234`. Le SDK le retire alors de son cache (`JS/internal/nodes/nodesAccess.ts:324-332`). L'API ne distingue pas « supprimé » de « plus accessible » (idée relevée dans `WEB/applications/drive/src/app/modules/search/internal/worker/indexer/indexPopulators/NodeTreeIndexPopulator.ts:350-360`).
- Champs utiles du lien rechargé (`LinkDto`) : `LinkID`, `Type` (1 dossier, 2 fichier, 3 album), `ParentLinkID`, `State` (0 brouillon, 1 actif, 2 corbeille), `CreateTime`, `ModifyTime`, `TrashTime`, `Name` (chiffré), `NameHash`, clés ; pour un fichier, `File.ActiveRevision.RevisionID` [V] `driveTypes:4576-4581`, `:4591-4614`, `:4632-4659`.
- Un fichier sans révision active est un brouillon, que le SDK n'expose pas [V] `JS/internal/nodes/apiService.ts:787-791`.
- Enfants d'un dossier : `GET drive/v2/volumes/{volumeID}/folders/{linkID}/children[?AnchorID=…]`, qui ne renvoie que des `LinkIDs`, avec `More` et `AnchorID` [V] `JS/internal/nodes/apiService.ts:287-317` ; `driveTypes:4432-4444`, `:8728-8754`.

Le SDK copie les indices de l'événement dans son cache sans relire (`parentUid`, `isShared`, corbeille) puis marque le nœud périmé [V] `JS/internal/nodes/events.ts:31-47`. Pour un client de synchro, ces indices ne doivent servir qu'à trier : seul l'état relu fait foi (section 10).

### 2.3 Identité d'un nœud

Le SDK compose `nodeUid = volumeId + "~" + LinkID` [V] `JS/internal/uids.ts:9-11`, `:68-70`. C'est une convention du SDK, pas de l'API. Osirison a vérifié sur un vrai compte que l'identifiant d'un événement correspond bien à celui des listings [O, 2026-07-23] `OSI/docs/incremental-reconcile-design.md:21-23`, `OSI/tests/events_identity_live.rs:1-21`. Un client direct manipule les `LinkID` bruts et le `VolumeID`.

Le « périmètre d'événements » d'un nœud est son volume, et un nœud ne change jamais de périmètre [V] `JS/interface/nodes.ts:107-115`, `JS/internal/nodes/nodesAccess.ts:401`.

---

## 3. Sémantique

### 3.1 Tableau

| Opération distante | Événement v2 | Preuve |
|---|---|---|
| Création d'un fichier | type 1, `ParentLinkID` = dossier parent. Émis à la validation de la première révision : un brouillon ne produit rien | [V] idée du commentaire de `WIN/Proton.Drive.Sdk.Sync.Client/Contracts/EventType.cs:10-14` ; [O, 2026-11-02] annexe A |
| Dossier créé puis rempli (appli iPhone) | un type 1 par nœud, le dossier d'abord, puis chaque fichier nommant le dossier comme parent | [O, 2026-11-02] `OSI/src/events.rs:457-483` |
| Nouvelle révision d'un fichier | type 2 | [V] `EventType.cs:16-19` (commentaire) ; [O, 2026-11-28, ticket 016] un seul type 2 par `put --replace` |
| Renommage | type 3 (osirison ne voit que « Updated ») ; `ParentLinkID` inchangé ; **le dossier parent ne reçoit aucun événement** | [O, 2026-10-10] `OSI/docs/adr/0006-shared-volume-event-scope.md:409-415` |
| Déplacement dans le périmètre | type 3 ; `ParentLinkID` = **nouveau** parent ; l'ancien parent n'est pas fourni en v2 (seulement en v1 par `Data.FromParentLinkID`) | [V] `JS/internal/nodes/events.ts:39` ; `driveTypes:4310-4311` ; [O, 2026-11-28, ticket 016] un seul type 3 pour le nœud déplacé entre deux dossiers, aucun pour l'ancien ni le nouveau parent |
| Mise à la corbeille | type 3 avec `IsTrashed=true` | [O, 2026-07] `OSI/src/events.rs:48-49`, `:499-506` ; [V] `JS/internal/nodes/events.ts:41-45` |
| Restauration depuis la corbeille | **type 3** avec `IsTrashed=false` | [V] `JS/internal/nodes/events.ts:41-45` ; `refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:11` (« moved to/from trash ») ; [O, 2026-11-28, ticket 016] un seul type 3 pour un fichier restauré dans son dossier d'origine (le faux serveur émettait 2 : corrigé) |
| Suppression définitive | type 0 | [V] `CS/Events/NodeDeletedEvent.cs:5-12` ; forme exacte du `Link` non confirmée en réel, `OSI/src/events.rs:524-539` |
| Nœud qui sort de ce que l'utilisateur peut voir | type 0 | [V] `CS/Events/NodeDeletedEvent.cs:5-7` (« or made no longer accessible to the user ») |
| Nœud qui entre dans ce que l'utilisateur peut voir (déplacement, permission) | type 1 ou mise à jour | [V] `CS/Events/NodeUpdatedEvent.cs:5-7` |
| Descendants d'un dossier mis à la corbeille, supprimé, restauré ou déplacé | **aucun événement** : seul le lien du dossier en reçoit un | idée des commentaires de `WEB/.../NodeTreeIndexPopulator.ts:428-430`, `:511-516`, `:578-583` ; [O] `OSI/src/reconstruct.rs:227-233`, `OSI/docs/adr/0006-…md:128-131` |
| Changement de partage | type 3 avec `IsShared` modifié | [V] `JS/internal/sharing/events.ts:108-117` |

États du lien : 0 brouillon (ramassé automatiquement sans bloc reçu depuis 3 heures), 1 actif, 2 corbeille, 3 supprimé en attente de ramassage, 4 en cours de restauration ; les deux derniers ne devraient pas apparaître dans les réponses [V] `CS/Api/Links/LinkState.cs:3-32`.

### 3.2 Corbeille et suppression

- Le client Windows (v1) traite tout lien dont l'état n'est pas « actif » comme une suppression pour la synchro [V] idée de `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:104-107`. Osirison fait de même pour type 0 et pour type 2/3 avec `IsTrashed` (`OSI/src/reconstruct.rs:212-215`).
- Un événement Delete ne porte aucun type de nœud [V] idée de `WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/LogBased/IdentityBasedEventLogProcessingStep.cs:157-159`. Le chemin local ne peut venir que de notre propre base, d'où l'obligation de conserver `LinkID → chemin` même après disparition du nœud ([O] `OSI/docs/adr/0001-…md:216-219`).
- Un Delete (0) ne prouve pas une suppression : c'est aussi le signal d'une perte d'accès (tableau ci-dessus).

### 3.3 Sous-arbres

Un seul événement décrit le sort de tout un sous-arbre. Les clients en tirent trois règles.

1. **Retrait** (corbeille, suppression, sortie du périmètre) : cascader sur les descendants connus localement, sinon on recréerait le dossier que l'utilisateur vient de supprimer [O] `OSI/src/reconstruct.rs:227-233`. Le SDK fait la même cascade dans son cache (`JS/internal/nodes/cache.ts:121-148`).
2. **Apparition** (dossier déplacé dans le périmètre ou restauré) : réénumérer tout le sous-arbre, car rien ne décrit son contenu [O] `OSI/docs/adr/0006-…md:128-132`.
3. **Mise à jour d'un dossier déjà connu** : l'indexeur de recherche du client web réénumère le sous-arbre à chaque mise à jour d'un dossier non mis à la corbeille, au motif que le serveur peut n'envoyer que l'événement du dossier quand des enfants sont ajoutés ou retirés, puis balaie les descendants non revus ; un TODO prévoit de restreindre cela aux changements structurels (idée de `WEB/.../NodeTreeIndexPopulator.ts:428-434`, `:511-526`). Les opérations exactes qui déclenchent ce cas ne sont pas précisées [S].

### 3.4 Écho de nos propres écritures

- Aucun champ d'auteur, de session ou de client dans les événements, ni en v2 (`driveTypes:4335-4345`) ni en v1 (`driveTypes:4271-4313`) [V]. Le `ClientUID` n'existe que sur les brouillons et vaut `null` une fois la révision validée [V] `driveTypes:3504-3505` ; `JS/internal/upload/apiService.ts:120`, `:153`.
- Le SDK ne filtre pas l'écho : après chaque écriture il marque le nœud périmé, et l'événement qui suit le marque une seconde fois sans conséquence [V] `JS/internal/nodes/nodesManagement.ts:98`, `:193`, `:283-308`.
- Le client Windows suspend le traitement des événements reçus pendant qu'il finalise une opération, jusqu'à ce que le résultat de cette opération soit inscrit dans son arbre miroir ; l'événement d'écho devient alors une comparaison sans différence [V] idée de `WIN/Proton.Drive.Sdk.Sync.Adapter/OperationExecution/ExecutionStep.cs:56-71`, `OperationExecutionPipeline.cs:103-112`, `UpdateDetection/UpdateDetectionSequencer.cs:25-58`.
- Chez osirison, le trou vient de la CLI, qui ne renvoie pas l'identifiant du nœud créé [O] `OSI/docs/adr/0006-…md:47-51`. L'API, elle, le renvoie : `POST drive/v2/volumes/{volumeID}/folders` rend `Folder.ID`, `POST drive/v2/volumes/{volumeID}/files` rend `File.ID` et `File.RevisionID` dès la création du brouillon, donc **avant** que l'événement Create puisse exister [V] `JS/internal/nodes/apiService.ts:553-573`, `JS/internal/upload/apiService.ts:113-134`.

Conclusion : l'écho se reconnaît en comparant l'état relu à l'état que nous venons d'écrire, jamais par attribution d'auteur.

Garde-fous serveur utiles contre un état local périmé : `OriginalHash` sur renommage et déplacement (refus `Code: 2000` si le nœud a changé entre-temps) et `CurrentRevisionID` à la création d'une révision [V] `JS/internal/nodes/apiService.ts:374-383`, `:422` ; `JS/internal/upload/apiService.ts:149-156`.

---

## 4. Garanties

| Propriété | Constat |
|---|---|
| **Ordre** | Tous les clients appliquent les événements dans l'ordre du tableau, page après page, sans tri ni contrôle [V] `JS/internal/events/volumeEventManager.ts:71-72`, `CS/Volumes/VolumeOperations.cs:202-212`, `OSI/src/daemon.rs:7346-7380`. Aucun texte de Proton ne garantit l'ordre chronologique. Osirison le pose en hypothèse de sûreté (`OSI/docs/adr/0006-…md:225-227`) et l'a constaté sur une capture : le dossier avant ses fichiers [O, 2026-11-02]. |
| **Au moins une fois** | Le curseur est détenu par le client ; rejouer depuis un ancien curseur redonne les mêmes événements. Le traitement doit donc être idempotent. [V] par la forme de l'API. |
| **Regroupement** | Aucune information dans le code lu. Comme un événement v2 ne porte ni révision ni horodatage, deux changements successifs sur un nœud sont de toute façon indiscernables. [S] |
| **`More`** | Tous les clients redemandent immédiatement avec le nouvel `EventID` tant que `More` est vrai [V] `JS/internal/events/volumeEventManager.ts:40-73`, `CS/Volumes/VolumeOperations.cs:207-212`, `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:153-155`. |
| **`EventID` de page** | Dans la capture réelle, il est égal à l'`EventID` du dernier événement, et une page demandée depuis ce curseur est vide [O, 2026-11-02] `OSI/src/events.rs:458-460`, `:482`. |
| **Avance à vide** | `Events` peut être vide alors que `EventID` a changé. Le SDK émet alors `FastForward` (`EventsCursorAdvancedEvent` en C#) pour que le client mémorise le nouvel ID [V] `JS/internal/events/volumeEventManager.ts:62-70`, `CS/Volumes/VolumeOperations.cs:192-200`, `CS/Events/EventsCursorAdvancedEvent.cs:3-8`. Motif d'après le client web : éviter que l'ancien ID ne soit ramassé côté serveur quand il n'y a que des événements non pertinents ou invisibles pour l'utilisateur (idée de `WEB/.../NodeTreeIndexPopulator.ts:214-218`). |
| **`Refresh`** | Le curseur fourni n'existe plus. Réactions : SDK JS, tous les nœuds du volume en cache passent « périmés » (`JS/internal/nodes/events.ts:19-22`, `cache.ts:68-81`) ; SDK C#, « mark their current state as stale and resync from the current server state » (`CS/Events/EventsContinuityLostEvent.cs:3-7`) ; Windows, les racines de synchro du périmètre passent « descendants à revérifier », ce qui lance une énumération d'état (idée de `WIN/.../RemoteEventLogClient.cs:196-203`, `IdentityBasedEventLogProcessingStep.cs:186-208`) ; client web, réindexation complète puis nettoyage de ce qui n'a pas été revu (idée de `WEB/.../NodeTreeIndexPopulator.ts:220-231`) ; osirison, parcours complet. **Aucun client ne jette son état local : tous le marquent à revérifier.** |
| **Rétention** | Durée inconnue : aucune constante ni documentation. Osirison refuse de faire confiance à un curseur de plus de 7 jours, faute de pouvoir vérifier qu'un curseur expiré produit toujours `Refresh` et jamais une liste tronquée [O] `OSI/docs/adr/0004-warm-start-reconcile.md:90-96`, `OSI/src/daemon.rs:120-126`. Le contrat OpenAPI dit `Refresh=true` avec `EventID` = dernier ID (section 1.2) [V]. |
| **Portée** | Le flux v2 couvre **tout le volume**. Pour le volume principal : « My files », les racines d'appareils (liens sans parent ; idée de `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDeviceEventLogClientDecorator.cs:37-58`) et la corbeille. Les photos sont un autre volume (`CS/Volumes/VolumeOperations.cs:155-167`). Osirison : toute création hors du dossier synchronisé arrive dans le flux [O, 2026-10-09/10] `OSI/docs/adr/0006-…md:14-16`, `:30-42`. Sur un volume partagé par un tiers, l'utilisateur ne voit que ce à quoi il a accès [S, d'après le commentaire web cité]. |
| **Perte d'accès au volume** | `Code: 2501` (section 1.4). Le SDK précise que cela arrive si tous les nœuds partagés du volume ont été départagés ou si le volume a été supprimé [V] `JS/internal/events/interface.ts:139-143`. |

---

## 5. Cadence

| Client | Volume propre | Volumes de tiers | Core | Backoff et gigue | Preuve |
|---|---|---|---|---|---|
| SDK JS, API par abonnement (dépréciée) | 30 s | 60 s | 30 s | intervalle × {1, 1, 2, 3, 5, 8, 13} selon le nombre d'échecs consécutifs (max 390 s), remis à zéro au succès ; pas de gigue (« FIXME jitter ») | [V] `JS/internal/events/index.ts:26-28` ; `eventManager.ts:4`, `:102-109`, `:126-133` |
| SDK JS, ordonnanceur (`getEventScheduler`) | 30 s | 10 min, ou 30 s pour le seul volume mis « au premier plan » | (fourni par l'application hôte) | gigue de 0 à 1 s ; premier tirage immédiat ; minuterie réarmée seulement quand le traitement est fini | [V] `JS/internal/events/eventScheduler.ts:1-3`, `:20-35`, `:90-118` |
| CLI officielle | celles du SDK (API dépréciée), pendant la seule durée de vie d'une commande | idem | idem | idem | [V] `CLI/events/manager.ts:84-109` |
| Client Windows | 90 s ±20 % | 10 min ±20 % | 90 s ±20 % | plancher de 20 s entre deux lectures, même sur demande ; une lecture est aussi demandée au début de chaque passe | [V] `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json:24-26` ; `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:250-262` ; `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:145-149` ; `WIN/Proton.Drive.Sdk.Sync.Agent/Drive/Services/Events/CoreEventService.cs:36-38` |
| Indexeur de recherche web | (tirage SDK 30 s) | | | traitement regroupé : attente de 5 s, puis au plus une passe par minute et par périmètre | [V] `WEB/applications/drive/src/app/modules/search/internal/worker/indexer/TreeSubscriptionRegistry.ts:9-14` |
| osirison | 30 s | | | flux muet : nouvel essai toutes les 30 s, parcours complet seulement après 10 min de silence | [V] `OSI/src/daemon.rs:96-104`, `:978-986` |
| go-proton-api (exemple, core) | 20 s + gigue jusqu'à 20 s | | | | [V] `GPA/example_test.go:119`, `GPA/event.go:58-102` |

Latences rapportées par osirison : curseur avancé environ 9 s après une création [O, 2026-07-21] `OSI/docs/adr/0001-…md:45-49` ; « events can lag a few seconds », avec une attente de test allant jusqu'à 45 s [O] `OSI/tests/events_identity_live.rs:138-158`.

README du SDK, pour les tiers [V] `refs/sdk/README.md` :

- synchroniser par événements ; ne pas interroger l'API en boucle ni faire de parcours récursifs fréquents, sous peine de limitation de débit de l'application **et du compte** (`:47`) ;
- cache, limites de parallélisme et backoff exponentiel exigés (`:44`) ;
- les limites de débit sont par session et par utilisateur, identiques à celles des clients officiels (`:40`) ;
- aucun intervalle chiffré n'est recommandé.

Le module « Sync » du SDK est annoncé « Coming soon » (`:6`). Un changement de modèle cryptographique est annoncé pour fin 2026 ou début 2027 (`:23-28`).

---

## 6. Persistance du curseur

| Client | Où | Quand | Discipline |
|---|---|---|---|
| **SDK (itération)** | à la charge de l'appelant | « The last event ID you have fully processed for this scope » [V] `JS/protonDriveClient.ts:387`. C# : « Consumers should persist it as the next cursor after applying the event » [V] `CS/Events/DriveEvent.cs:9-12` ; Kotlin et Swift disent la même chose (`refs/sdk/incubating/client/kt/sdk/src/main/kotlin/me/proton/drive/sdk/entity/DriveEvent.kt:6`, `refs/sdk/incubating/client/swift/ProtonDriveSDK/Sources/Client/ProtonDriveClient/ProtonDriveClient.swift:619`) | **Chaque `EventID` d'événement est un curseur valide.** Le SDK met son cache à jour avant de livrer l'événement (`JS/internal/events/index.ts:148-155`). |
| **SDK JS (abonnement, déprécié)** | mémoire, plus un fournisseur de l'application | après chaque événement, si tous les écouteurs ont réussi (`JS/internal/events/eventManager.ts:93-100`) | Un écouteur qui lève arrête la boucle sans avancer le curseur (`:96-112`). |
| **CLI** | `events.json` dans le dossier de données, sous verrou `events.lock` portant un PID | à chaque événement reçu, après la mise à jour du cache [V] `CLI/events/manager.ts:111-143`, `providerPersisted.ts:50-56`, `storage.ts:6-20`, `lock.ts:18-59` | Écriture non atomique (`storage.ts:68-72`) ; un fichier illisible repart de zéro et saute des événements (`storage.ts:12-17`, `:100-135`). Acceptable pour un cache, pas pour une synchro. |
| **Client Windows** | base SQLite `RemoteAdapter.sqlite`, propriété `VolumeEventAnchorId-<volumeId>` [V] `WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:19-20`, `:250-262`, `SwitchingToVolumeEventsHandler.cs:39-41` | Le lot est livré avec une action « considérer comme traité » ; elle n'est appelée qu'après que **toutes** les entrées du lot ont été appliquées à l'arbre miroir [V] idée de `WIN/Proton.Drive.Sdk.Sync.Client/RemoteEventLogClient.cs:290-292`, `:311-321` et `WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:109-120`, `:188-242` | L'ancre et l'arbre miroir sont dans la même base [V] ; le traitement passe par un ordonnanceur transactionnel à validation différée de 5 s (`WIN/Proton.Drive.Sdk.Sync.Adapter/GenericAdapter.cs:75-76`, `:103-108`, `WIN/Proton.Drive.Sdk.Sync.Shared/IntermittentTransactedScheduler.cs:9`), donc vraisemblablement dans la même transaction [S]. Une erreur d'API ou de déchiffrement sur un événement abandonne le lot sans avancer (`RemoteEventLogClient.cs:261-287`). L'arbre ne retient que des marques « à revérifier » : le curseur n'attend pas les téléchargements. |
| **Indexeur web** | IndexedDB | tampon « regarder puis valider » : seuls les événements traités avec succès sont retirés ; les données d'index sont écrites **avant** les curseurs [V] idée de `WEB/.../indexer/TreeEventCollector.ts:3-25`, `tasks/CoreTasks/IncrementalUpdateTask.ts:27-49`, `tasks/CoreTasks/PersistDataTask.ts:6-7`, `:17-45` | Un échec propre à un nœud est mis en quarantaine et rejoué plus tard, pour que le curseur ne reste pas bloqué (`NodeTreeIndexPopulator.ts:200-211`). |
| **osirison** | table SQLite, une ligne par volume | dans la transaction finale d'une passe entièrement réussie, jamais dans un point de contrôle [O] `OSI/CLAUDE.md:184` | Le curseur est retenu par : suppression en attente d'approbation, nœud disparu en cours de passe, élément en échec, nœud annoncé mais absent du listing (`OSI/CLAUDE.md:188`, `:200`, `:201`, `:204`). D'où des rejeux fréquents du même delta. |

Deux disciplines sûres existent donc :

- **(A) curseur retenu jusqu'à l'application complète** (SDK, osirison) : simple, mais un élément en échec bloque tout et impose des rejeux ;
- **(B) curseur avancé dès que l'événement est durablement transformé en marque « à revérifier », dans la même transaction** (Windows, variante quarantaine du web) : pas de blocage, la marque survit au crash.

Idempotence du rejeu : acquise dans les quatre clients, parce que l'événement ne porte aucune donnée. Rejouer revient à relire le même état courant.

---

## 7. Amorçage

Séquence sûre : **(1)** lire le dernier ID, **(2)** le persister avec une marque « énumération en cours », **(3)** énumérer l'arbre, **(4)** rejouer depuis l'ID lu en (1). Tout changement survenu pendant (3) est soit déjà vu par l'énumération, soit redonné par (4) ; l'état relu faisant foi, le doublon est sans effet.

| Client | Ce qu'il fait | Preuve |
|---|---|---|
| SDK | Sans curseur, `iterateEvents` lit `latest` et ne rend qu'un `FastForward` portant cet ID ; à l'appelant de le mémoriser avant de charger quoi que ce soit | [V] `JS/internal/events/index.ts:139-147` ; `CS/Volumes/VolumeOperations.cs:175-180` |
| CLI | S'abonne à un volume au premier nœud résolu : le nœud est chargé **avant** la lecture de `latest`. Petite fenêtre de perte, sans gravité pour un cache | [V] `CLI/cli/paths.ts:197-207`, `CLI/events/manager.ts:98-109`, `JS/internal/events/eventManager.ts:40-48` |
| Windows | Ancre vide : lit `latest`, émet une entrée « événements sautés » qui marque les racines à réénumérer, puis enregistre l'ancre. L'ancre est donc lue avant l'énumération | [V] idée de `WIN/.../Volumes/Events/VolumeEventClient.cs:34-71`, `RemoteEventLogClient.cs:196-203` |
| Indexeur web | Résout le dernier ID (base, sinon API), **s'abonne d'abord**, puis parcourt l'arbre ; les événements accumulés pendant le parcours sont traités ensuite. Parcours en largeur reprenable par point de contrôle | [V] idée de `WEB/.../tasks/CoreTasks/IndexPopulatorTask.ts:26-32`, `TreeSubscriptionRegistry.ts:60-72`, `NodeTreeIndexPopulator.ts:73-90` |
| osirison | Capture le curseur avant le parcours ; s'il ne peut pas le lire, n'en persiste aucun | [O] `OSI/CLAUDE.md:184` ; `OSI/docs/incremental-reconcile-design.md:110-118` |

Leçon d'osirison [O] `OSI/docs/adr/0004-…md:132-138`, `OSI/CLAUDE.md:184` : ancrer le curseur **après** le parcours revient à affirmer que les changements faits pendant le parcours ont été appliqués. Leurs parcours duraient 30 minutes, et depuis qu'un redémarrage ne reparcourt plus tout, une telle erreur est définitive.

Conditions de repli vers une énumération complète, tous clients confondus : pas de curseur ; `Refresh` ; curseur refusé ; changement de version du schéma local (web, `IndexPopulatorTask.ts:34-38`) ; demande explicite de l'utilisateur ; chez osirison, curseur trop ancien et balayage périodique facultatif (`OSI/CLAUDE.md:190-191`).

Deux protections du client Windows contre les faux positifs de l'énumération (idées, GPL) :

- **Deux passes** : l'énumération déduit une suppression de l'absence d'un nœud dans son dossier. Or un nœud déplacé pendant l'énumération vers un dossier déjà parcouru n'est vu nulle part. La première passe énumère donc sans conclure aux suppressions, les événements résolvent ensuite les déplacements, et seule la seconde passe supprime (`WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/UpdateDetection.cs:39-66`). Un FIXME y reconnaît que le plancher de 20 s peut empêcher de recevoir l'événement salvateur (`:62`).
- **Pas de suppression tant qu'il reste des branches à énumérer** sur le volume (`WIN/.../UpdateDetection/StateBased/DeletionDetection.cs:62-79`).

Avec un accès direct à l'API, on fait mieux : un nœud « manquant » se revérifie **par son ID** avant toute conclusion (section 10).

---

## 8. Pièges observés en réel par osirison

Osirison pilote la CLI officielle `proton-drive` en sous-processus et ne parle directement à l'API que pour lire le flux (`OSI/CLAUDE.md` : modules `proton.rs`, `events.rs`, `session.rs`).

### 8.1 Dus à la CLI comme intermédiaire : disparaissent avec un client direct

| # | Piège | Observation | Pourquoi il disparaît |
|---|---|---|---|
| C1 | **Le listing reste indéfiniment en retard sur le flux.** La CLI répond depuis un cache local que seule sa propre boucle d'événements rafraîchit ; cette boucle est lancée sans être attendue et abandonnée à la fin du processus. | 2026-10-22 : un dossier créé depuis l'iPhone est annoncé par le flux mais absent du listing ; le parcours de repli relit le même cache ; le curseur, capturé avant le parcours, passe au-delà de la création ; huit fichiers créés ensuite dans ce dossier sont classés « hors du dossier ». Dossier perdu **onze jours**. Analyse des 2026-11-02 et 11-03 : en 4 700 exécutions, aucun événement de volume n'a atteint le cache. `OSI/docs/adr/0006-…md:422-455`, `:457-482` ; `OSI/CLAUDE.md:141`, `:144`, `:188` ; `OSI/src/reconstruct.rs:46-53` | Nous tenons notre propre miroir et relisons par ID. Le mécanisme est cohérent avec le code de la CLI : démarrage non attendu (`JS/internal/events/eventManager.ts:47`), arrêt qui n'attend que les traitements déjà en cours (`CLI/events/manager.ts:150-180`), cache servi tant que le nœud n'est pas « périmé » (`JS/internal/nodes/nodesAccess.ts:88-103`). Le marqueur « enfants chargés » décrit par osirison n'existe plus dans le SDK étudié, qui relit toujours la liste des enfants (`refs/sdk/client/js/CHANGELOG.md:50-53`, `nodesAccess.ts:146-178`). |
| C2 | **Parcours complet ruineux** : la CLI n'est pas sûre en concurrence (SQLite partagé), donc un listing à la fois. | Parcours de 25 à 31 min pour environ 957 dossiers (11 parcours mesurés) ; 80 min à cache froid contre 28 à chaud (2026-11-03). `OSI/src/daemon.rs:978-986` ; `OSI/CLAUDE.md:143-144` ; `OSI/docs/adr/0006-…md:517-522` | Les enfants s'obtiennent par listes d'ID paginées, les métadonnées par lots de 100, avec parallélisme modéré possible. Le repli reste coûteux et doit rester rare (README), mais n'est plus prohibitif. |
| C3 | **Impossible de lire un nœud par son ID** : tout est adressé par chemin. D'où la « condition S », les nœuds « impossibles à placer » et un parcours complet pour un événement étranger. | 2026-10-09/10 : sept replis causés par deux nœuds situés ailleurs sur le volume. `OSI/docs/adr/0006-…md:25-42` | `POST drive/v2/volumes/{volumeID}/links` (section 2.2). |
| C4 | **L'identifiant du nœud créé n'est pas renvoyé** par `upload` et `create-folder` : enregistrements sans ID jusqu'au listing suivant, écho ambigu. | `OSI/docs/adr/0006-…md:47-51` | L'API renvoie `Folder.ID` et `File.ID` (section 3.4). |
| C5 | **Session empruntée à la CLI** par le trousseau : jeton expiré si la CLI est inactive, passe sautée. | `OSI/docs/adr/0001-…md:203-208` | Session propre et rafraîchissement propre. |
| C6 | Cache par passe : chaque parcours est froid, perte du journal de la CLI. | 2026-11-03, `OSI/CLAUDE.md:144` | Sans objet. |
| C7 | Usurpation de `x-pm-appversion` (`cli-drive@0.5.0`). | `OSI/src/daemon.rs:11537-11539` | Interdit par le README ; nous envoyons `external-drive-…`. |
| C8 | **Un listing partiel fait croire à des suppressions** : un nœud non décodable écarté du listing se lit comme supprimé et planifie une suppression locale. | `OSI/CLAUDE.md:145` (#59) | Le principe reste valable pour nous : un nœud présent mais illisible n'est jamais « absent » (invariant S12). |

### 8.2 Intrinsèques au service : restent vrais avec un client direct

| # | Piège | Observation | Conséquence pour nous |
|---|---|---|---|
| I1 | **Flux par volume** : la plupart des événements concernent d'autres dossiers. | 2026-10-09/10, `OSI/docs/adr/0006-…md:14-16`, `:30-42` | Filtrer par ascendance après relecture. |
| I2 | **Événements sans contenu** : ni nom ni chemin. | 2026-07, `OSI/src/events.rs:7-13` | Relire le nœud ; garder `LinkID → chemin` localement. |
| I3 | **Corbeille = mise à jour avec drapeau.** | 2026-07, `OSI/src/events.rs:499-506` | Tester `State` et `IsTrashed`, pas le type. |
| I4 | **Un événement par lien** : rien pour les descendants. | `OSI/src/reconstruct.rs:227-233` ; `OSI/docs/adr/0006-…md:128-131` | Cascade au retrait, réénumération à l'apparition. |
| I5 | **Le flux tombe en panne** : délais dépassés, 429, 5xx. | Dix épisodes du 2026-09-15 au 2026-10-10 ; trois ont duré 2,6, 8,9 et 32,6 min ; dans 20 des 25 délais dépassés, la requête suivante échouait aussi (pannes, pas paquets perdus). Le 2026-10-10, un seul délai dépassé a coûté 25 min de parcours ; huit parcours de ce type en trois semaines, 3,8 heures. `OSI/src/daemon.rs:978-986` ; `OSI/docs/adr/0004-…md:58-83` | Une absence de réponse ne dit rien de l'arbre : on attend et on redemande ; ni action, ni resynchronisation. Leur transport est `curl` limité à 30 s, ce qui a pu amplifier le phénomène [S]. |
| I6 | **Lecture en retard sur l'écriture** : juste après une écriture, la lecture peut rendre l'ancien état. | Le client web attend 500 ms après ses propres actions parce qu'un fichier tout juste validé peut encore apparaître comme brouillon sur les réplicas (idée de `WEB/packages/drive/modules/busDriver/internal/BusDriver.ts:122-135`). Osirison : « what lags is the server's listing » une fois le cache CLI écarté, `OSI/CLAUDE.md:188`, `OSI/docs/adr/0006-…md:344-350` ; limitation #30, `OSI/docs/incremental-reconcile-design.md:41-43` | Ne jamais conclure sur une seule lecture qui contredit l'événement ou qui annulerait notre propre écriture (invariants S4 et S9). |
| I7 | **Le listing est « maintenant », le delta est « avant »** : l'état relu peut être en avance sur l'événement traité. | `OSI/docs/adr/0006-…md:233-239` | Sans danger si l'on applique des états et non des opérations. |
| I8 | **Rétention inconnue.** | `OSI/docs/adr/0004-…md:90-96` | Gérer `Refresh` ; persister les avances à vide. |
| I9 | **Événements sans `ParentLinkID`** : liens racines ; peut-être aussi d'autres cas, comme un nœud restauré. | Hypothèse non mesurée, `OSI/docs/adr/0006-…md:99-100`, `:417-420` | Ne jamais se fier à l'indice : relire. |
| I10 | **Restauration depuis la corbeille** : jamais observée. | `OSI/CLAUDE.md:93` | À capturer au premier essai. |
| I11 | **La racine synchronisée reçoit ses propres événements** si elle est renommée, déplacée ou mise à la corbeille ; créer ou renommer un enfant ne lui en envoie pas. | 2026-10-10, `OSI/docs/adr/0006-…md:409-415` ; `OSI/src/reconstruct.rs:202-210` | Cas d'arrêt explicite (invariant S15). |
| I12 | **Ordre** supposé, jamais garanti. | `OSI/docs/adr/0006-…md:225-227` | Notre traitement n'en dépend pas : il relit l'état. |

### 8.3 Leçons de méthode à reprendre

- Tests sur **modèle** : historiques aléatoires d'opérations sur un arbre, convertis en événements, comparés à ce qu'un parcours complet listerait. Ils ont trouvé des centaines de cartes fausses que les tests écrits à la main n'avaient pas vues [O] `OSI/docs/adr/0006-…md:286-312`.
- Tests réels « en lecture seule par défaut, écriture sur option, sonde nettoyée, aucun identifiant affiché » [O] `OSI/tests/events_scope_live.rs:21-37`.
- Un type inconnu ne doit pas casser la page, mais un type connu sans `LinkID` ne doit pas être sauté en silence, faute de quoi le curseur dépasserait un vrai changement [O] `OSI/src/events.rs:320-340`.

---

## 9. Événements « core »

Réponse v5 (`EventInfo`) [V] `coreTypes:11183-11474` : `EventID`, `Refresh` (masque : 0 rien, 1 Mail, 2 Contacts, 255 tout), `More` (0 ou 1), puis des collections dont `User`, `UserSettings`, `Addresses[]`, `Organization`, `Subscription`, `UsedSpace`, `ProductUsedSpace`, et `DriveShareRefresh{Action}`.

| Élément | Qui s'en sert | Intérêt pour notre démon |
|---|---|---|
| `Refresh ≠ 0` (255 en pratique sur v5) | SDK : relire les partages reçus [V] `JS/internal/events/apiService.ts:47-48`, `:58-71`. Windows : vider le cache d'adresses, relire l'utilisateur et les réglages [V] idée de `WIN/.../Core/Events/UserAddressChangeHandler.cs:18-29`, `WIN/Proton.Drive.Sdk.Sync.Agent/Account/UserStateChangeHandler.cs:18-24` | Recharger utilisateur, adresses et clés. |
| `Addresses[]` (`ID`, `Action` 0 supprimé, 1 créé, 2 modifié, 3 drapeaux) | Windows : vide le cache des clés d'adresse | **Important** : les clés d'adresse déchiffrent les clés de partage et vérifient les signatures. |
| `User` | Windows : état du compte, impayé, espace maximal [V] idée de `UserStateChangeHandler.cs:26-41` | Clés utilisateur, impayé (arrêt des envois), quota. |
| `UsedSpace`, `UsedDriveSpace`, `ProductUsedSpace` | Windows [V] `WIN/.../Core/Events/Contracts/CoreEventListResponse.cs` | Quota pour `status`. |
| `Subscription`, `Organization`, `UserSettings` | Windows | Changement d'offre ; secondaire. |
| `DriveShareRefresh.Action == 2` | SDK : « partagé avec moi » a changé [V] `JS/internal/events/apiService.ts:61`, `coreTypes:10125-10130` | Sans objet en première version. |

**Session révoquée ou mot de passe changé** : aucun traitement dédié dans le code lu. La révocation se manifeste par un 401, puis par l'échec du rafraîchissement du jeton (`refs/sdk/incubating/account/js/src/apiClient.ts:82-160`). Un changement de mot de passe rechiffre les clés : il arriverait par `User` ou `Addresses` [S]. Le démon doit avoir un état « reconnexion requise » qui **suspend** la synchro sans rien supprimer.

La v6 (`Stream`) ne porte que des listes `{ID, Action}` par collection, avec `More` et `Refresh` booléens ; il faut relire chaque objet [V] `coreTypes:7777-7837`. Le client web y migre (`WEB/packages/shared/lib/api/events.ts:19-27`). Le SDK JS reste en v5 avec un TODO (`JS/internal/events/apiService.ts:44`). Le module compte C# « incubating » vise la v6 mais n'est pas encore câblé (`refs/sdk/incubating/account/cs/src/Proton.Drive.Sdk.Account/Api/Events/EventsApiClient.cs:8`). Recommandation : v5 pour l'instant, derrière une interface étroite.

Cadence : 30 s dans le SDK, 90 s ±20 % chez Windows (section 5). Pour nous, 90 s suffisent.

---

## 10. Recommandation pour notre démon

Tout ce qui suit est une proposition de conception, pas un fait constaté.

### 10.1 Principes

1. **Un événement est un indice, pas une instruction.** Il dit « le nœud `LinkID` est à revérifier ». La décision se prend sur l'état relu par ID. C'est ce que font de fait le SDK (cache périmé puis relecture) et l'indexeur web ; c'est aussi ce qui rend sans effet l'ordre, les doublons, le regroupement et l'écho.
2. **Indice et curseur dans la même transaction SQLite** (discipline B de la section 6). Un changement n'est jamais perdu : il est soit dans le miroir, soit dans la table des nœuds à revérifier, soit après le curseur.
3. **Aucune suppression locale par déduction.** Une absence dans un listing d'enfants déclenche une revérification par ID, jamais une suppression.
4. **Erreur, panne ou incertitude : on attend, on n'agit pas.**
5. **v2** : c'est le contrat du SDK, donc celui que Proton fera vivre. Notre miroir fournit l'ancien parent que la v1 donnait.

### 10.2 Structures persistantes (une base SQLite, un seul écrivain)

| Table | Contenu |
|---|---|
| `volume_state` | `volume_id`, `root_link_id` (racine synchronisée), `cursor` (nullable), `cursor_updated_at`, `mode` ∈ {`Bootstrap`, `Steady`, `Resync`, `Stopped(raison)`}, `generation` (entier) |
| `remote_node` (le miroir) | `link_id` (clé), `parent_link_id`, `kind` ∈ {`File`, `Folder`}, `state` ∈ {`Active`, `Trashed`}, `name`, `name_hash`, `revision_id`, `previous_revision_id`, `seen_generation`, `absent_strikes` |
| `remote_dirty` | `link_id` (clé), `reason` ∈ {`Event`, `Enumerate`, `Verify`}, indices (`event_type`, `hint_parent`, `hint_trashed`), `first_seen_at`, `not_before`, `attempts`, `quarantine` (nullable) |
| `folder_scan` | `link_id` (clé), `depth` ∈ {`Shallow`, `Deep`}, `anchor` (reprise de pagination), `generation` |
| `own_op` | opérations propres en cours : `link_id` (dès qu'il est connu), `parent_link_id`, `kind`, `expected_revision_id`, `state` |

Le miroir ne stocke **aucun chemin** : un chemin se calcule en remontant `parent_link_id`. Un dossier renommé ne laisse donc aucun descendant avec un chemin périmé, défaut reconnu chez osirison (`OSI/docs/adr/0006-…md:229-231`).

Types Rust : un `enum` par ensemble fermé (`EventType`, `LinkState`, `Mode`, `DirtyReason`) et des types enveloppes distincts pour `VolumeId`, `LinkId`, `EventId`, `RevisionId`, afin qu'un `EventId` ne puisse jamais être comparé, ordonné ou confondu avec un `LinkId`.

### 10.3 Étape 1, ingestion (toutes les 30 s ±20 %)

```
boucle :
  r = GET drive/v2/volumes/{vol}/events/{cursor}
  selon r :
    délai dépassé | connexion | 429 | 5xx
        -> ne rien écrire ; backoff (10.7) ; sortir
    401 -> rafraîchir la session une fois ; si échec : mode = Stopped(AuthRequise)
    corps Code 2501 (hors HTTP 404)
        -> mode = Stopped(VolumeInaccessible) ; alerter ; NE RIEN SUPPRIMER
    corps Code 2061 (curseur invalide) -> comme Refresh, après lecture de events/latest
    200 non analysable, ou autre 4xx
        -> ne rien écrire ; alerter ; backoff long
    200, Code 1000, Refresh = true
        -> TRANSACTION { cursor = r.EventID ; mode = Resync ; generation += 1 } ; sortir
    200, Code 1000
        -> TRANSACTION {
             pour chaque e de r.Events, dans l'ordre :
               si e.Link.LinkID présent :
                   upsert remote_dirty(e.Link.LinkID, Event, indices, not_before = now + 3 s)
               sinon si e.EventType ∈ {0,1,2,3} :
                   mode = Resync ; generation += 1     # changement non attribuable
               sinon : journaliser et ignorer           # type futur, sans lien
             cursor = r.EventID                         # même si Events est vide
           }
           si r.More et r.EventID ≠ ancien curseur : continuer ; sinon sortir
```

Notes :

- un type inconnu **avec** `LinkID` marque quand même le nœud : relire est toujours sûr ;
- le délai de 3 s avant relecture absorbe le retard de lecture (I6). Le web attend 500 ms après ses propres actions et 5 s dans son indexeur ; la valeur est à ajuster [S] ;
- `ConvertibleExternalInvitations` est ignoré ; `DisableSdkQuotaChecks` est transmis au module d'envoi.

### 10.4 Étape 2, relecture des nœuds marqués

```
ids   = jusqu'à 100 link_id de remote_dirty, not_before <= now, sans own_op en cours sur ce nœud
liens = POST drive/v2/volumes/{vol}/links { LinkIDs: ids }     # tout ou rien
pour chaque id : décision = decider(miroir[id], liens.get(id), ascendance, own_op)   # fonction pure
TRANSACTION { appliquer les décisions au miroir ; créer les intentions de synchro ;
              supprimer ou replanifier les lignes remote_dirty }
```

`decider`, par cas :

| État relu | Miroir | Décision |
|---|---|---|
| **Absent de la réponse** | inconnu | Si l'indice était Create ou Update : replanifier (30 s, 1 min, 2 min… pendant 15 min), puis abandonner en le journalisant. Si l'indice était Delete : rien. |
| **Absent de la réponse** | connu | `absent_strikes += 1`. Au premier constat : replanifier à 30 s. Au second : `DisparuDistant`, cascade sur le sous-arbre du miroir, intention « mettre à la corbeille locale » sur la racine du sous-arbre (gardes en 10.8). |
| Brouillon (`State = 0` ou pas de révision active) | indifférent | Replanifier : un événement Create n'existe qu'après validation, donc voir un brouillon est un retard de lecture. Ignorer s'il s'agit de notre envoi en cours. |
| `State = 2` (corbeille) | actif | `CorbeilleDistante` : cascade ; intention « corbeille locale ». L'état est explicite : une lecture suffit. |
| `State = 2` | inconnu | Rien. |
| `State = 1`, ascendance **hors périmètre** | connu | `SortiDuPérimètre` : même traitement qu'une disparition (le parent relu est explicite). |
| `State = 1`, hors périmètre | inconnu | Rien : événement étranger (I1). |
| `State = 1`, dans le périmètre | inconnu, ou connu en corbeille | `Apparu` ou `Restauré` : insérer. Dossier : `folder_scan(Deep)`. Fichier : intention de téléchargement, après contrôle de collision locale. |
| `State = 1`, dans le périmètre | connu, parent ou nom différent | `DéplacéOuRenommé` : mise à jour du miroir ; intention de déplacement local, par identité et non par chemin. |
| `State = 1`, dans le périmètre | connu, `RevisionID` différent | Si la révision relue est `previous_revision_id` : **lecture périmée**, replanifier. Sinon `ContenuModifié` : intention de téléchargement. |
| `State = 1`, dans le périmètre | connu, identique | Rien : c'est ainsi que l'écho est absorbé. S'il s'agit d'un dossier et que l'indice était de type 2 ou 3 : `folder_scan(Shallow)` (section 3.3, règle 3). |
| Nœud présent mais **indéchiffrable** | indifférent | Jamais « absent ». Mettre la ligne en quarantaine avec le motif, ne pas toucher au miroir, signaler dans `status`. |

Ascendance : remonter `ParentLinkID`. Parent dans le miroir et actif : dans le périmètre. Parent égal à la racine synchronisée : dans le périmètre. Parent dans le miroir mais en corbeille : traiter comme corbeille. Parent inconnu : le relire par ID (mémoïsé pour le lot) et continuer. `ParentLinkID` nul sans avoir croisé la racine : hors périmètre. Profondeur bornée à 64, au-delà `mode = Resync`. Un ancêtre inconnu trouvé dans le périmètre est inséré avec un `folder_scan(Deep)`.

### 10.5 Étape 3, examen d'un dossier

```
ids       = toutes les pages de GET drive/v2/volumes/{vol}/folders/{id}/children   # tout ou rien, reprise par anchor
connus    = enfants actifs de id dans le miroir
nouveaux  = ids − connus  -> upsert remote_dirty(Enumerate)   # relus, insérés ; les dossiers reçoivent un scan Deep
manquants = connus − ids  -> upsert remote_dirty(Verify)      # JAMAIS supprimés ici : la relecture par ID tranche
si Deep : planifier le même examen pour chaque sous-dossier déjà connu
marquer chaque nœud vu avec seen_generation = generation courante
```

On ignore si ce listing renvoie les enfants en corbeille [S] : on ne se fie donc qu'au `State` relu par ID.

### 10.6 Amorçage et `Refresh`

```
1. si cursor absent ou invalide :
       c = GET drive/volumes/{vol}/events/latest          # réessayer jusqu'au succès ; rien d'autre avant
       TRANSACTION { cursor = c ; mode = Bootstrap ou Resync ; generation += 1 }
2. folder_scan(root_link_id, Deep) ; l'ingestion et la relecture continuent pendant ce temps
3. au repos (folder_scan vide ET remote_dirty vide) :
       pour chaque nœud actif du miroir avec seen_generation < generation :
           upsert remote_dirty(Verify)                    # verdict par ID, absence confirmée deux fois
4. quand remote_dirty est de nouveau vide : mode = Steady
```

- `Refresh` ne vide jamais le miroir : le vider ferait lire chaque fichier local comme nouveau, ou chaque fichier distant comme supprimé.
- Tant que `mode ≠ Steady`, aucune intention de suppression locale n'est **exécutée** : elles sont calculées et retenues.
- L'étape 3 rend l'idée des deux passes de Windows inutile : un nœud déplacé pendant l'énumération vers une zone déjà vue est retrouvé par son ID, actif, sous un autre parent.
- Vérification périodique facultative, au plus hebdomadaire et désactivée par défaut : même procédure sans toucher au curseur. Le README proscrit les parcours fréquents.
- Garde d'identité au démarrage : si le volume principal ou `root_link_id` ne sont plus ceux enregistrés (volume verrouillé puis recréé après réinitialisation du mot de passe, `VolumeState` 3 en `driveTypes:3443-3446` ; dossier distant changé), `mode = Stopped` et décision explicite de l'utilisateur. Osirison a dû ajouter cette garde après coup (`OSI/CLAUDE.md:216`).

### 10.7 Cadence

- Volume : 30 s ±20 % (constante « volume propre » du SDK). Passer à 90 s ±20 % (valeur Windows) si des 429 apparaissent. Tirage immédiat, avec une gigue de 0 à 5 s, au retour du réseau ou de veille.
- Échecs consécutifs : intervalle × {1, 1, 2, 3, 5, 8, 13}, comme le SDK ; `Retry-After` respecté sur 429, 10 s par défaut.
- Flux muet : on continue de redemander. **Pas de repli vers une énumération sur simple silence.** `status` l'affiche après 10 minutes.
- Core : 90 s ±20 %.
- Relecture : lots de 100, séparés d'une courte pause.

### 10.8 Gardes avant toute action locale destructrice

1. Destination : la corbeille locale (XDG), jamais `unlink`.
2. Verdict par ID exigé : corbeille explicite, sortie de périmètre explicite, ou absence constatée deux fois à au moins 30 s d'intervalle.
3. Si le fichier local a changé depuis la dernière synchro, la suppression est abandonnée au profit du traitement de conflit.
4. Garde de masse : au-delà de 20 suppressions de premier niveau dans un même cycle, suspendre, revérifier après délai, puis demander confirmation. Windows temporise et recommence la détection à partir de 20 suppressions, puis par tranches de 1 000 (`WIN/Proton.Drive.Sdk.Sync.Adapter/UpdateDetection/BulkDeletionDetector.cs:7-8`, `:19-30`) ; osirison a une approbation des suppressions (`OSI/CLAUDE.md:200`).
5. Événement visant la racine synchronisée elle-même : arrêt et décision explicite. Windows détecte ce cas à part (`WIN/Proton.Drive.Sdk.Sync.Agent/FileSystem/RootDeletionDetector.cs:20-35`).

### 10.9 Écho et opérations propres

- Toute écriture inscrit dans `own_op` le `link_id` dès qu'il est connu : à la création du brouillon pour un envoi, donc avant tout événement.
- La relecture d'un nœud est différée tant qu'une `own_op` le concerne.
- À la fin d'une opération, **la même transaction** écrit l'état distant résultant dans le miroir (`revision_id`, l'ancien passant en `previous_revision_id`, parent, nom) et clôt l'`own_op`. L'événement d'écho donne alors « identique : rien ».
- Seule course restante : la création de dossier, dont l'ID n'arrive qu'avec la réponse. Si l'événement est relu avant, le dossier « apparaît » alors qu'un dossier local de même nom et de même parent attend sa création distante : le moteur doit **adopter** ce `LinkID`, pas créer un doublon. Ce cas de fusion est nécessaire de toute façon, deux appareils pouvant créer le même dossier.
- Écritures gardées côté serveur par `OriginalHash` et `CurrentRevisionID` : un refus `Code: 2000` marque le nœud à revérifier, il n'est jamais forcé.

### 10.10 Invariants de sûreté à tester

| # | Invariant |
|---|---|
| S1 | Le curseur n'est écrit que dans une transaction qui contient aussi les marques de tous les événements de la page, ou le passage en `Resync`. |
| S2 | À l'amorçage et sur `Refresh`, le curseur persistant est lu et écrit avant le premier listing. |
| S3 | Aucune intention de suppression locale ne naît d'une absence dans un listing d'enfants. |
| S4 | Une suppression locale exige un verdict par ID (10.8, point 2) et va à la corbeille locale. |
| S5 | Aucune erreur (réseau, 4xx, 5xx, analyse, déchiffrement, `2501`) ne produit de suppression locale ni d'avance du curseur. |
| S6 | Idempotence : rejouer n'importe quelle suite d'événements déjà ingérés, dupliqués ou réordonnés, ne change ni le miroir ni les intentions. |
| S7 | Convergence : au repos, le miroir est égal à l'arbre du serveur restreint au périmètre. |
| S8 | Écho : une opération propre dont le résultat est enregistré ne produit aucune intention quand son événement arrive. |
| S9 | Lecture périmée : un état relu égal à un état antérieur connu ne déclenche aucune action. |
| S10 | Garde de masse respectée. |
| S11 | Volume ou racine différents de ceux enregistrés : arrêt, aucune action. |
| S12 | Un nœud présent mais illisible n'est jamais traité comme absent. |
| S13 | `Refresh` ne vide jamais le miroir et ne produit aucune suppression avant le repos de l'étape 3 de 10.6. |
| S14 | Un événement hors périmètre ne modifie ni le miroir ni le disque. |
| S15 | Un événement sur la racine synchronisée arrête la synchro au lieu de se propager. |

### 10.11 Scénarios pour le faux serveur

Le faux serveur tient un arbre modèle, un journal d'événements à ID opaques non ordonnés, et sait injecter : pagination (`More`), expiration (`Refresh`), avance à vide, retard de lecture (rendre un état vieux de N opérations), pannes (délai dépassé, 429 avec `Retry-After`, 5xx), `Code: 2501`, duplication et réordonnancement d'événements.

| # | Scénario | Attendu |
|---|---|---|
| T1 | Changement distant pendant l'énumération d'amorçage | vu une fois, appliqué une fois |
| T2 | Arrêt brutal entre la réponse et la transaction d'ingestion | rejeu sans effet double |
| T3 | Arrêt brutal après l'ingestion, avant la relecture | marques conservées, traitées au redémarrage |
| T4 | Trois pages avec `More` ; puis `More` avec `EventID` inchangé | tout ingéré ; pas de boucle infinie |
| T5 | `Refresh` avec arbre modifié entre-temps | curseur avancé d'abord, miroir revérifié, suppressions seulement au repos |
| T6 | `Events` vide et `EventID` changé | curseur persistant |
| T7 | Fichier mis à la corbeille, puis restauré | corbeille locale, puis nouveau téléchargement |
| T8 | Dossier de 50 fichiers mis à la corbeille (un seul événement), puis restauré (un seul événement) | cascade, puis examen `Deep` |
| T9 | Suppression définitive d'un nœud déjà en corbeille | rien de plus localement |
| T10 | Delete (0) sur un nœud actif du miroir | deux constats d'absence, puis corbeille locale |
| T11 | Déplacement dans le périmètre ; hors du périmètre ; dossier plein déplacé dans le périmètre | déplacement local ; corbeille locale ; examen `Deep` |
| T12 | Renommages A→B→C lus après coup | un seul déplacement local vers C |
| T13 | Nouvelle révision distante ; écho de notre envoi ; relecture rendant l'ancienne révision | téléchargement ; rien ; replanification sans téléchargement |
| T14 | 500 événements ailleurs sur le volume, dont des liens sans parent | miroir et disque inchangés |
| T15 | Propriété : historique aléatoire avec événements dupliqués et permutés | S6 et S7 |
| T16 | Délai dépassé, 429, 503 pendant 20 minutes | ni curseur, ni resynchronisation, ni action ; backoff conforme |
| T17 | `Code: 2501` ; HTTP 404 nu | `Stopped` sans effet local ; simple erreur |
| T18 | Type 99 avec `LinkID` ; type 1 sans `Link` | nœud relu ; `Resync` |
| T19 | Nom indéchiffrable | quarantaine, rien de supprimé |
| T20 | Create annoncé, nœud absent pendant K lectures puis présent | finalement inséré |
| T21 | Mise à jour d'un dossier avec ajout et retrait d'enfants sans événements propres | examen `Shallow` : ajout inséré, retrait vérifié par ID |
| T22 | 200 disparitions dans un cycle | garde de masse |
| T23 | Volume ou racine changés au démarrage | `Stopped` |
| T24 | Création de dossier dont l'événement arrive avant la réponse | adoption du `LinkID`, pas de doublon |

Test sur modèle, à la manière d'osirison (section 8.3) : opérations aléatoires (créer, modifier, renommer, déplacer dedans, dehors et vers l'intérieur, corbeille, restauration, suppression), consommateur branché sur le faux serveur avec retard et pannes aléatoires ; vérifier S7 au repos, et qu'aucune intention de corbeille locale n'a visé un nœud resté continuellement actif dans le périmètre.

---

## Annexe A — Vecteurs de test

**A1. Page réelle** capturée le 2026-11-02 par osirison (identifiants raccourcis par eux), Apache-2.0, `OSI/tests/fixtures/volume-events-folder-with-files.json` : un dossier créé depuis l'iPhone, puis trois fichiers. Remarquer : le dossier vient en premier ; chaque fichier nomme le dossier comme parent ; `EventID` de page égale celui du dernier événement ; les ID ne sont pas ordonnés.

```json
{
  "Events": [
    { "EventID": "XjBkEFPgSWACqmqo2P1hbg", "EventType": 1,
      "Link": { "LinkID": "LlqrJsuOCxEzl0CAAroquYT2", "ParentLinkID": "GOFEby1gEiSABeGbi4Bcm_hd", "IsShared": false, "IsTrashed": false } },
    { "EventID": "LzxZxDE7CX5WqFj_pEChUA", "EventType": 1,
      "Link": { "LinkID": "WGk_tSUvJBJnMGw8R_POz5aZ", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } },
    { "EventID": "snsuZS3SyxEmJy7A2f4gXg", "EventType": 1,
      "Link": { "LinkID": "aGM3yEC3uYJdEHQnfvyilDTm", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } },
    { "EventID": "ByUJ_sj7HYfhqF78KNQJzQ", "EventType": 1,
      "Link": { "LinkID": "WDl_Oaxso8MSF6XRoIvmIPau", "ParentLinkID": "LlqrJsuOCxEzl0CAAroquYT2", "IsShared": false, "IsTrashed": false } }
  ],
  "ConvertibleExternalInvitations": [],
  "EventID": "ByUJ_sj7HYfhqF78KNQJzQ",
  "More": false,
  "Refresh": false,
  "DisableSdkQuotaChecks": false,
  "Code": 1000
}
```

**A2. Formes synthétiques**, conformes au schéma mais non capturées :

```json
{ "Code": 1000, "EventID": "c1", "More": false, "Refresh": false, "DisableSdkQuotaChecks": false,
  "ConvertibleExternalInvitations": [],
  "Events": [ { "EventID": "e1", "EventType": 3,
                "Link": { "LinkID": "n1", "ParentLinkID": "p1", "IsShared": false, "IsTrashed": true } } ] }
```

```json
{ "Code": 1000, "EventID": "dernier", "More": false, "Refresh": true, "DisableSdkQuotaChecks": false,
  "ConvertibleExternalInvitations": [], "Events": [] }
```

```json
{ "Code": 1000, "EventID": "dernier" }
```

Autres exemples synthétiques d'osirison : `OSI/tests/fixtures/volume-events-{create,trash,mixed,refresh,latest}.json`. Cas de test des gestionnaires du SDK : `JS/internal/events/volumeEventManager.test.ts:54-241`, `eventManager.test.ts:186-222` (backoff), `eventScheduler.test.ts:22-47` (intervalles).

---

## Incertitudes

À lever lors du premier essai réel (lecture seule d'abord, puis écritures dans un dossier de test), en capturant les pages brutes.

1. **Durée de rétention** des événements et comportement exact d'un curseur expiré : toujours `Refresh=true`, jamais une liste tronquée ? Le contrat le dit, personne ne l'a mesuré.
2. **Restauration depuis la corbeille** : type émis, valeur de `ParentLinkID`, cas du parent d'origine disparu. *Levée en partie le 28/11 (ticket 016)* : type 3, un seul événement ; le cas du parent disparu reste inconnu.
3. **Déplacement** : forme de l'événement non capturée ; événements éventuels pour l'ancien et le nouveau parent (a priori aucun) ; cas d'un déplacement entre « My files » et un appareil. *Levée en partie le 28/11 (ticket 016)* : un type 3 pour le nœud seul, rien pour les parents ; un dossier renommé n'en reçoit qu'un, ses trois fichiers aucun. Le cas des appareils reste inconnu.
4. **Suppression définitive** : forme du `Link` d'un type 0 ; y a-t-il d'abord une mise à jour, puis un Delete au ramassage ? *Toujours ouverte* : le brief interdit toute suppression définitive sur le vrai compte ; le type 0 n'est testé que contre le faux serveur.
5. **Delete par perte d'accès** sur son propre volume : dans quels cas réels ?
6. **Mise à jour d'un dossier sans événements pour ses enfants** : quelles opérations exactement ? La relecture `Shallow` de 10.4 est une précaution dont on ne sait pas si elle est nécessaire, ni si elle suffit.
7. **Ordre** garanti ou non ; **regroupement** éventuel ; **taille de page**.
8. **Retard de lecture après écriture** : ordre de grandeur sur `POST …/links` et `GET …/children`. Les délais proposés (3 s, deux constats à 30 s) sont des choix prudents, pas des mesures. *Mesuré le 28/11 (ticket 016, 10 changements de 6 sortes)* : chaque événement était dans le flux dès la première interrogation (0,9 à 4,8 s après la fin de l'écriture, temps d'ouverture de la sonde compris : la vraie latence est plus courte), et la relecture par ID faite aussitôt était **chaque fois déjà fraîche**, le listing aussi. Aucun retard observé ; le délai de 3 s est gardé (10 échantillons d'une nuit calme ne prouvent pas l'absence de réplicas en retard sous charge).
9. **Le listing d'enfants** renvoie-t-il les enfants en corbeille ? (Le faux serveur ne les renvoie pas ; le ticket 016 relit par ID pour ne pas en dépendre.)
10. **Limites de débit** : seuils inconnus ; 30 s est la valeur du SDK, pas une garantie.
11. **Acceptation de `x-pm-appversion: external-drive-…`** sur ces endpoints : promise par le README, non testée (osirison usurpe la CLI).
12. **Session révoquée ou mot de passe changé** : aucun signal dédié trouvé ; à vérifier dans la note sur l'authentification.
13. **Atomicité exacte** de l'ancre Windows avec son arbre miroir : même base vérifiée, même transaction supposée.
14. **Avenir de la v1** : non marquée dépréciée, mais absente du SDK. Et **migration cryptographique** annoncée pour fin 2026 ou début 2027, dont l'effet sur les événements est inconnu.
15. **Volume verrouillé** après réinitialisation du mot de passe : comportement du flux non étudié.
16. **Événements sans `ParentLinkID`** : fréquence et cas réels, hors liens racines.
17. Les dates des commits de l'en-tête et l'interprétation des incidents d'osirison reposent sur leurs propres écrits : témoignages cohérents avec le code de la CLI que j'ai lu, mais non reproduits.
