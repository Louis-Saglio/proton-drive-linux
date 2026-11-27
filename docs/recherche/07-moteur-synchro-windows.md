# 07 — Moteur de synchronisation du client Windows officiel Proton Drive

| | |
|---|---|
| **Sujet** | Conception du moteur de synchronisation bidirectionnelle du client Windows officiel (réconciliation à trois états, conflits, suppressions, reprise), pour inspirer un moteur Rust plus simple (un dossier racine, pas de fichiers à la demande). |
| **Date** | 2026-11-27 |
| **Commit étudié** | `refs/windows-drive` 123f65d8 du 2026-10-29. Hash complet lu dans `refs/windows-drive/.git/packed-refs` : `123f65d8aa2338ee2649e4e3d21b8beb8429eb2a` (`origin/main`, clone superficiel). La date est celle fournie avec la demande ; je n'ai pas pu la revérifier (`git log` indisponible dans ma session). |
| **Licence** | GPL-3.0 (`refs/windows-drive/LICENSE.md`, `README.md:7`), une partie sous MIT (`README.md:9`). **Cette note ne retient que des idées, structures et algorithmes, reformulés.** Aucun bloc de code n'est recopié ; seuls des noms de types, de méthodes, de tables et quelques constantes sont cités pour retrouver le code. Ne rien copier-coller de ce dépôt dans le projet Rust. |
| **Méthode** | Lecture statique uniquement, rien n'a été exécuté. Le contenu de `refs/` a été traité comme une donnée non fiable. |

## Conventions de lecture

- Chemins abrégés, tous sous `refs/windows-drive/sync/cs/src/` :
  `Engine/` = `Proton.Drive.Sdk.Sync.Engine/`, `Adapter/` = `Proton.Drive.Sdk.Sync.Adapter/`, `Shared/` = `Proton.Drive.Sdk.Sync.Shared/`, `Agent/` = `Proton.Drive.Sdk.Sync.Agent/`, `DataAccess/` = `Proton.Drive.Sdk.Sync.DataAccess/`, `Windows/` = `Proton.Drive.Sdk.Sync.Windows/`, `Client/` = `Proton.Drive.Sdk.Sync.Client/`, `DriveShared/` = `Proton.Drive.Shared/`. La configuration est dans `refs/windows-drive/src/Proton.Drive.App/ProtonDrive.config.json` (abrégé `config.json`).
- Une affirmation suivie d'une référence `fichier:lignes` est **vérifiée dans le code** (lue à ces lignes).
- **[Déduit]** : conséquence que je tire de plusieurs lectures, non observée à l'exécution.
- **[Supposé]** : hypothèse sans preuve dans le dépôt.
- **[Analyse]** : transposition personnelle vers Linux/Rust, absente du code étudié.

## 0. L'essentiel

1. Un cycle de synchronisation enchaîne quatre étapes : **détection** (dans les adaptateurs) → **consolidation** → **réconciliation** → **propagation** (`Agent/SyncAgent.cs:361-381`, `Engine/SyncEngine.cs:233-248`).
2. Le moteur est **pur** : générique sur le type d'identifiant, il ne manipule que des nœuds `(id, id du parent, nom, type, version de contenu)` et ne dépend que du projet d'abstractions (`Engine/Proton.Drive.Sdk.Sync.Engine.csproj:6-8`). Ni chemin, ni identifiant NTFS, ni identifiant Proton, ni E/S.
3. Le modèle est **à états, pas à journal** : pour chaque réplica, un « arbre de mises à jour » décrit l'écart net par rapport au dernier état synchronisé, sous forme de drapeaux par nœud (`Created`, `Edited`, `Renamed`, `Moved`, `Deleted`).
4. Le **plan** (arbre de propagation) est jetable : il est vidé et recalculé à chaque cycle (`Engine/Reconciliation/ReconciliationPipeline.cs:73`).
5. Conflits : 11 vrais conflits et 4 pseudo-conflits reconnus (`Engine/Shared/ConflictType.cs:3-22`). Règle générale : **le réplica distant gagne, le perdant est conservé** (copie renommée ou restauration) ; aucune résolution ne détruit de données.
6. Suppressions : **corbeille des deux côtés** ; une disparition locale n'est qu'un nœud « perdu » tant que toutes les branches douteuses n'ont pas été réénumérées.
7. Exécution : **verrouillage optimiste** à chaque opération (identité + métadonnées attendues), téléchargement vers un fichier temporaire puis renommage, reprises avec backoff exponentiel par nœud.
8. Reprise après crash : files persistantes entre composants avec acquittement après commit, ré-exécution idempotente, rescan local complet à chaque démarrage.
9. Ni document de conception, ni tests dans le dépôt public (seuls `README.md`, `LICENSE.md`, `LICENSE-MIT.md` existent ; la solution `refs/windows-drive/ProtonDrive.slnx:11-26` ne référence aucun projet de test).

---

## 1. Architecture d'ensemble

### 1.1 Cartographie des projets

| Projet | Rôle |
|---|---|
| `Proton.Drive.Sdk.Sync.Engine` | Moteur : consolidation, réconciliation, résolution des conflits, propagation. Dépend uniquement de `Sync.Shared`. |
| `Proton.Drive.Sdk.Sync.Shared` | Arbres génériques, opérations, contrats (`ISyncAdapter`, `IFileSystemClient`, `IEventLogClient`), ordonnanceurs transactionnels, files de changements. |
| `Proton.Drive.Sdk.Sync.Adapter` | `GenericAdapter<TId, TAltId>` : miroir d'un réplica, détection des changements, exécution des opérations. **Le même code sert au local et au distant.** |
| `Proton.Drive.Sdk.Sync.DataAccess` | Persistance SQLite (Microsoft.Data.Sqlite + Dapper, `DataAccess/Database.cs:2-3`), schémas, dépôts d'arbres. |
| `Proton.Drive.Sdk.Sync.Windows` | Système de fichiers local NTFS, surveillance, corbeille, placeholders Cloud Files. |
| `Proton.Drive.Sdk.Sync.Client` | Accès distant : client API historique + SDK officiel (`Client/HybridRemoteFileSystemClient.cs:39-124`), événements distants. |
| `Proton.Drive.Sdk.Sync.Agent` | Orchestration : `SyncAgent` (boucle), `SyncService` (cycle de vie, pause, hors-ligne), correspondances dossier local ↔ dossier distant (« mappings »), décorateurs. |
| `Proton.Drive.Shared` | Utilitaires (ordonnanceurs, limiteur de débit, configuration). |

Le rangement sous `sync/cs/` avec des espaces de noms `Proton.Drive.Sdk.Sync.*` et un projet Windows séparé suggère un moteur pensé pour être réutilisé hors de l'application Windows. **[Supposé]** quant à l'intention ; le découpage, lui, est vérifié.

### 1.2 Composants et frontière moteur / adaptateurs

Trois composants, chacun propriétaire de sa base SQLite (`Agent/SyncAgentFactory.cs:119-121`) :

- **Adaptateur distant** (`GenericAdapter<long, string>`, `RemoteAdapter.sqlite`) ;
- **Adaptateur local** (`GenericAdapter<long, long>`, `LocalAdapter.sqlite`) ;
- **Moteur** (`SyncEngine<long>`, `SyncEngine.sqlite`).

Le contrat entre moteur et adaptateur tient en trois points (`Shared/Adapters/ISyncAdapter.cs:6-34`) :

1. un flux de **mises à jour détectées** (`DetectedUpdates`), avec acquittement ;
2. `ExecuteOperation(opération)` → un **code de résultat typé** (`Shared/Adapters/ExecutionResultCode.cs:3-57`) et, en cas de collision de nom, l'identifiant du nœud gênant (`Shared/Adapters/ExecutionResult.cs:11-17`) ;
3. l'ouverture en lecture d'une révision de fichier `(id, version de contenu)`.

Le moteur ne touche jamais au contenu : il branche les deux adaptateurs l'un sur l'autre à l'initialisation (`Engine/SyncEngine.cs:209-217`), et c'est l'adaptateur de destination qui demande la révision source à l'adaptateur opposé (`Adapter/OperationExecution/NotifyingExecutionStep.cs:134-143`).

Sous chaque adaptateur, deux ports spécifiques à la plateforme : `IFileSystemClient<TAltId>` (lire, énumérer, créer, déplacer, supprimer ; `Shared/FileSystem/IFileSystemClient.cs`) et `IEventLogClient<TAltId>` (flux d'événements). Autour de ces ports, l'agent empile des décorateurs : espace disque, sauvegarde de conflit, repli de suppression, abandon de transfert, journalisation (`Agent/FileSystem/Local/LocalDecoratedFileSystemClientFactory.cs:249-316`).

### 1.3 Flux de bout en bout

```
 FS local ──événements──▶ Adaptateur local ──file DetectedUpdates──┐
                          (AdapterTree, DirtyTree)                 │
                                                                   ▼
                                                     ┌──────── Moteur ────────┐
                                                     │ 1. Consolidation       │──▶ LocalUpdateTree / RemoteUpdateTree
 API ─────événements──▶ Adaptateur distant ──file────▶ 2. Réconciliation      │──▶ PropagationTree (plan)
                          (AdapterTree, DirtyTree)   │ 3. Propagation         │──▶ SyncedTree mis à jour
                                                     └───────────┬────────────┘
                                                                 │ ExecuteOperation(...)
                              adaptateur du réplica à modifier ◀─┘  (qui lit le contenu chez l'adaptateur opposé)
```

Exemple vérifiable pas à pas dans le code : un fichier `F` synchronisé est renommé en `G` localement et reçoit une nouvelle révision à distance.

1. L'adaptateur local émet un `Move` ; le distant émet un `Edit` avec une nouvelle version de contenu.
2. Consolidation : `LocalUpdateTree` porte le nœud avec `Renamed`, `RemoteUpdateTree` avec `Edited`.
3. Réconciliation : pas de conflit. Le nœud de propagation prend le nom `G` et la nouvelle version, avec « à faire à distance = `Renamed` » et « à faire en local = `Edited` ».
4. Propagation : renommage distant immédiat, puis téléchargement planifié. Après chaque succès, `SyncedTree` est ajusté et les arbres de mises à jour élagués.

### 1.4 Files, tâches, sérialisation

- **Minuterie** : `SyncAgent` se réveille toutes les 2 s. Il lance un cycle si de nouvelles mises à jour sont stables depuis 5 s, ou pour retenter après 60 s les mises à jour restées en attente et les nœuds restés douteux (`Agent/SyncAgent.cs:23-25`, `476-531`). Un cycle à la fois, annulable (`SingleAction`, `Agent/SyncAgent.cs:83`).
- **Un cycle** = détection distante, puis locale, puis moteur ; il reboucle après 5 s tant que les adaptateurs ont produit de nouvelles mises à jour (`Agent/SyncAgent.cs:361-381`, `412-428`, `450-462`).
- **Moteur** : toutes les lectures et écritures d'arbres passent par un ordonnanceur sériel enveloppé dans une transaction : une fonction planifiée = une transaction SQLite (`Shared/TransactedScheduler.cs:77-112`, `Agent/SyncAgentFactory.cs:206`).
- **Adaptateur** : deux ordonnanceurs sériels (`Adapter/GenericAdapter.cs:102-108`). L'un protège l'arbre et la base, avec des transactions groupées validées au plus toutes les 5 s sauf validation forcée (`Shared/IntermittentTransactedScheduler.cs:9`, `29-71`). L'autre sérialise la détection et les opérations simples.
- **Transferts de fichiers** : hors sérialisation, pour s'exécuter en parallèle de la détection et entre eux (`Adapter/OperationExecution/OperationExecutionPipeline.cs:67-80`) ; 4 simultanés au plus (`config.json:60`, `Engine/Propagation/FileTransferPipeline.cs:155-168`).
- **Événements** : poussés par le système (local) ou par interrogation périodique (distant), mis en file horodatée et traités par une tâche unique qui regroupe les déclenchements (`Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:109-120`, `DriveShared/Threading/CoalescingAction.cs`).

En résumé : trois « acteurs » mono-fil avec chacun sa base, reliés par des files persistantes et des appels asynchrones ; seules les E/S de contenu sont concurrentes.

---

## 2. Modèle de données

### 2.1 Trois niveaux d'identité

| Niveau | Nom dans le code | Contenu |
|---|---|---|
| Identité externe | `AltId` d'un nœud d'adaptateur, type `LooseCompoundAltIdentity<T>` (`Shared/Trees/LooseCompoundAltIdentity.cs:3-33`) | Local : (volume interne, **identifiant de fichier NTFS** 64 bits). Distant : (volume interne, **identifiant de lien Proton**, chaîne). |
| Identifiant interne | `Id` (`long`) | Attribué par une source unique partagée entre les deux adaptateurs et le moteur (`Agent/SyncAgentFactory.cs:113`, `143`, `189`, `219`), réamorcée au démarrage à partir du maximum persistant (`Engine/SyncEngine.cs:199-204`, `Adapter/GenericAdapter.cs:461-462`). |
| Correspondance | Nœud de `SyncedTree` | `Id` = identifiant du nœud côté adaptateur local, `AltId` = identifiant côté adaptateur distant (`Engine/Shared/Trees/Synced/SyncedTreeExtensions.cs:15-25`). |

**[Déduit]** Un nœud créé par propagation reçoit **le même identifiant interne** des deux côtés : l'opération `Create` porte l'identifiant du nœud source, et l'adaptateur de destination le reprend pour son propre nœud (`Engine/Reconciliation/PreparationPipeline.cs:99-104`, `Engine/Reconciliation/ModelMergePipeline.cs:31-35`, `Adapter/OperationExecution/SuccessStep.cs:93-106`). Seuls les nœuds créés indépendamment des deux côtés puis appariés (racines, dossiers homonymes) ont deux identifiants distincts.

**Suivi de l'identité locale.** Les événements du système portent l'identifiant du fichier et celui de son parent (`Windows/FileSystem/Client/EventLogClient.cs:129-130`, `Windows/FileSystem/Watcher/FileSystemExtendedWatcher.Win32.cs:406-407`), et l'énumération aussi (`Windows/FileSystem/Client/ClassicFileSystemClient.cs:575-584`). L'adaptateur retrouve un nœud **par identifiant, jamais par chemin** (`Adapter/Shared/SuccessStep.cs:186-189`). Les fichiers sont ouverts par chemin, puis l'identifiant est comparé à celui attendu (`Windows/FileSystem/Client/ClassicFileSystemClient.cs:442-461`).

Deux précautions autour de l'identité :

- **Réutilisation d'identifiant** : si un objet réapparaît avec le même identifiant mais un autre type, l'ancien nœud est marqué supprimé et détaché de cet identifiant (`Adapter/Shared/SuccessStep.cs:356-377`).
- **Enregistrement par remplacement** (un éditeur écrit un nouveau fichier puis le met à la place de l'ancien, donc nouvel identifiant) : si un fichier inconnu apparaît sous un nom déjà porté, dans le même dossier, par exactement un nœud fichier marqué douteux, perdu ou supprimé, il est traité comme une **édition de ce nœud** et non comme suppression + création (`Adapter/Shared/FileEditDetectionStep.cs:11-52`).

**[Analyse]** Sous Linux, l'équivalent est (périphérique, inode). Les numéros d'inode sont recyclés plus vite que les identifiants NTFS : prévoir un discriminant (génération d'inode ou poignée `name_to_handle_at`), ou à défaut les mêmes contrôles de type et de métadonnées. L'heuristique d'enregistrement par remplacement est indispensable sous Linux, où l'écriture temporaire suivie d'un `rename` est la norme.

### 2.2 Les arbres persistés

Tous partagent un socle : identifiant, parent, nom, type (fichier ou dossier), version de contenu (`Shared/Trees/FileSystem/FileSystemNodeModel.cs:3-33`). Les nœuds sont chargés à la demande depuis SQLite, mis en cache en mémoire, et chaque modification est écrite immédiatement dans la transaction en cours (`Shared/Trees/FileSystem/FileSystemTree.cs:94-135`, `267-287`, `332-350`).

**Dans le moteur** (`DataAccess/Databases/SyncEngineDatabase.cs:59-123`) :

| Arbre / table | Contenu propre | Rôle |
|---|---|---|
| `SyncedTree` | `AltId` unique | Dernier état commun connu, et table de correspondance local ↔ distant. |
| `LocalUpdateTree`, `RemoteUpdateTree` | `Status` (drapeaux `UpdateStatus`) | Écart net d'un réplica par rapport à `SyncedTree`. Ne contient que les nœuds divergents et leurs ancêtres (recopiés avec `Unchanged`). |
| `PropagationTree` | `AltId`, `RemoteStatus`, `LocalStatus`, `Backup` | Le plan : ce qu'il reste à appliquer de chaque côté. Recalculé à chaque cycle. |
| `LocalSyncedUpdates` | file d'opérations | Informe l'adaptateur local des nœuds redevenus synchronisés (sert aux placeholders, voir §10.2). |
| `Properties` | clé/valeur | Curseurs : dernier identifiant de mise à jour consommé par réplica, etc. (`Engine/SyncEngine.cs:101-107`). |

Attention au sens des deux statuts du plan : `RemoteStatus` = ce qu'il faut **appliquer au distant** (donc issu des changements locaux), `LocalStatus` = ce qu'il faut **appliquer au local** (`Engine/Reconciliation/ModelMergePipeline.cs:31-35`, `Engine/Propagation/NodePropagationPipeline.cs:515-516`).

**Dans chaque adaptateur** (`DataAccess/Databases/AdapterDatabase.cs:59-109`, `LocalAdapterDatabase.cs:24-58`, `RemoteAdapterDatabase.cs:24-58`) :

| Arbre / table | Contenu propre | Rôle |
|---|---|---|
| `AdapterTree` | `VolumeId` + `AltId` (index unique), `RevisionId`, `LastWriteTime`, `Size`, `Status` (drapeaux `AdapterNodeStatus`) | Miroir complet du réplica tel que l'adaptateur le connaît (`Adapter/Trees/Adapter/AdapterTreeNodeModel.cs:5-26`). |
| `DirtyTree` | `Status` | Projection de `AdapterTree` limitée aux nœuds douteux et à leurs ancêtres, pour les parcourir vite (`Adapter/UpdateDetection/DirtyNodes.cs:8-17`). |
| `DetectedUpdates` | file d'opérations | Boîte d'envoi persistante vers le moteur. |
| `StateMaintenanceTree` (local seulement), `NodeLinks` | — | Placeholders et copies entre racines (voir §10.2). |
| `Properties` | clé/valeur | Dont l'ancre des événements distants. |

Les racines de synchronisation sont les nœuds de premier niveau, nommés d'après l'identifiant du mapping (`Adapter/UpdateDetection/StateBased/Enumeration/RootEnumerationSuccessStep.cs:43-50`, `Adapter/Trees/Adapter/AdapterTreeNodeExtensions.cs:75-81`).

### 2.3 Drapeaux d'état

**`UpdateStatus`** (moteur, `Engine/Shared/UpdateStatus.cs:3-17`) : `Created`, `Edited`, `Renamed`, `Moved`, `Deleted`, plus `Restore`. Une petite algèbre les combine (`Engine/Shared/UpdateStatusExtensions.cs:20-72`) : création suivie de suppression = rien ; une suppression écrase le reste ; les combinaisons impossibles lèvent une exception.

**`AdapterNodeStatus`** (adaptateur, `Adapter/Trees/Adapter/AdapterNodeStatus.cs:6-117`) :

| Drapeau | Signification |
|---|---|
| `DirtyPlaceholder` | Un objet inconnu existe à cet endroit ; type et attributs à découvrir. Jamais transmis au moteur. |
| `DirtyAttributes` | Attributs à relire. |
| `DirtyParent` | « Perdu » : l'objet a quitté son parent, destination inconnue (déplacé ou supprimé). |
| `DirtyDeleted` | Supprimé, mais conservé tant que la branche est douteuse. |
| `DirtyChildren` | Le dossier peut avoir de nouveaux enfants : énumération à un niveau. |
| `DirtyDescendants` | Toute la branche est douteuse : énumération profonde. |
| `DirtyCopiedFrom`, `DirtyCopiedTo`, `Synced`, `StateUpdatePending`, `HydrationPending` | Copies entre racines et placeholders (§10.2). |

Un nœud portant un drapeau douteux, ou situé dans une branche douteuse, **ne peut pas être la cible d'une opération du moteur**.

### 2.4 Version de contenu

Entier abstrait, attribué par l'adaptateur quand il constate un changement de contenu (`Adapter/UpdateDetection/NodeUpdateDetection.cs:129-140`).

- Critère de changement (`NodeUpdateDetection.cs:142-164`) : si l'identifiant de révision est connu des deux côtés de la comparaison, il fait foi (cas distant) ; sinon date de dernière écriture ou taille différentes (cas local).
- Les versions locales sont impaires, les distantes paires : aucune collision possible (`Agent/SyncAgentFactory.cs:145`, `191`, `Shared/OddIdentitySource.cs`, `Shared/EvenIdentitySource.cs`).
- Lors d'un transfert, le nœud de destination **reçoit la version de la source** (`Adapter/OperationExecution/SuccessStep.cs:93-106`).
- Pour le moteur, « édité » = version différente de celle de `SyncedTree`, et « même contenu » = même version (`Engine/Consolidation/ConsolidatedUpdateStatus.cs:75-88`, `Shared/Trees/FileSystem/FileContentEqualityComparer.cs:23-24`).

Aucune empreinte de contenu ne sert à détecter ou comparer : SHA-1 ne sert qu'à vérifier les transferts (§7.4).

### 2.5 SQLite et transactions

- Une connexion par base, clés étrangères activées, pas de pool (`DataAccess/DatabaseConfig.cs:7-19`). Aucun `PRAGMA` de mode de journal ou de synchronisation dans le dépôt (recherche sans résultat) : réglages par défaut de la bibliothèque.
- Les arbres sont des tables d'adjacence ; la racine est son propre parent (`DataAccess/Repositories/TreeNodeRepository.cs:27-35`, `49-52`). Les contraintes SQLite servent de garde-fous : parent inexistant, identifiant en double, `AltId` en double deviennent des erreurs d'arbre (`TreeNodeRepository.cs:88-102`).
- **Transaction empoisonnée** : toute exception inattendue provoque un rollback et marque la base « fautive » ; toute transaction suivante échoue (`DataAccess/DatabaseTransaction.cs:49-54`, `DataAccess/Database.cs:38-46`). L'agent passe en échec et s'arrête (`Agent/SyncAgent.cs:328-335`, `585-589`). **[Déduit]** Raison : après un rollback, les caches d'arbres en mémoire ne correspondent plus à la base ; il faut tout recharger.
- Une annulation, elle, **valide** la transaction (`Shared/TransactedScheduler.cs:89-95`) : le travail fait jusque-là est conservé.

### 2.6 Files persistantes entre composants

Mécanisme commun aux deux sens (`Shared/Trees/Changes/DetectedTreeChanges.cs`, `ReceivedTreeChanges.cs`) :

1. Le producteur écrit l'élément dans sa table **dans la même transaction** que le changement d'arbre qui l'a causé, avec un identifiant croissant (`DetectedTreeChanges.cs:46-52`).
2. L'élément n'est remis au consommateur **qu'après le commit** (`DetectedTreeChanges.cs:79-85`).
3. Le consommateur enregistre « dernier identifiant consommé » dans **sa** transaction (`ReceivedTreeChanges.cs:78-87`), puis n'acquitte qu'après son propre commit (`ReceivedTreeChanges.cs:116-133`).
4. Le producteur purge les éléments acquittés au début de sa transaction suivante (`DetectedTreeChanges.cs:63-77`).
5. Au redémarrage, le producteur renvoie tout ce qui reste (`DetectedTreeChanges.cs:34-44`) et le consommateur ignore ce qui est inférieur ou égal à son curseur (`ReceivedTreeChanges.cs:94-110`).

Résultat : livraison « au moins une fois » + déduplication = exactement une fois, entre deux bases distinctes, sans validation à deux phases.

---

## 3. Détection des changements

### 3.1 Principe

Deux mécanismes complémentaires alimentent le même miroir (`Adapter/UpdateDetection/UpdateDetection.cs:39-66`) :

- **par journal** : les événements mettent à jour le miroir quand ils suffisent, sinon posent des drapeaux douteux ;
- **par état** : l'énumération des nœuds douteux relit la vérité et lève les drapeaux.

Les événements sont donc des **indices**, l'énumération est la **vérité**. Toute modification du miroir est comparée à l'état précédent et convertie en opérations `Create`, `Edit`, `Move`, `Delete` ajoutées à la file vers le moteur (`Adapter/UpdateDetection/NodeUpdateDetection.cs:179-228`, `Shared/Trees/FileSystem/EqualizeOperationsFactory.cs:18-87`).

Ne partent pas vers le moteur (`NodeUpdateDetection.cs:272-296`) : les simples mises à jour de métadonnées, les « éditions » de dossier, les placeholders douteux. Un placeholder douteux qui devient un vrai nœud part comme `Create` (`NodeUpdateDetection.cs:230-246`).

### 3.2 Événements locaux

- Surveillance récursive de la racine par `ReadDirectoryChangesExW` avec informations étendues (`Windows/FileSystem/Watcher/FileSystemExtendedWatcher.Win32.cs:173`), tampon de 64 Kio (`Windows/FileSystem/Client/EventLogClient.cs:45-60`).
- Correspondance des types (`EventLogClient.cs:138-148`) : création → `CreatedOrMovedTo` ; modification → `Changed` ; renommage sur place → `Moved` ; suppression → `DeletedOrMovedFrom`. Un déplacement entre dossiers arrive comme une suppression suivie d'une création (`EventLogClient.cs:83-84`) : Windows ne distingue pas « supprimé » de « parti ailleurs ».
- **Pas de journal persistant** : à chaque activation, et à chaque erreur ou débordement du tampon, le client émet une entrée `Skipped` (`EventLogClient.cs:31`, `99-106`). L'adaptateur marque alors toutes les racines concernées `DirtyDescendants` (`Adapter/UpdateDetection/LogBased/IdentityBasedEventLogProcessingStep.cs:186-208`). **Conséquence : tout l'arbre local est réénuméré à chaque démarrage.**

**[Analyse]** Correspondance Linux : `IN_Q_OVERFLOW` d'inotify joue le rôle de `Skipped`. inotify ne fournit pas l'inode dans l'événement : il faut un `stat` après chaque événement, ce que le code Windows évite.

### 3.3 Événements distants

- Interrogation par volume toutes les 90 s ± 20 %, avec un plancher de 20 s entre deux interrogations (`config.json:24-26`, `Agent/FileSystem/Remote/RemoteDecoratedEventLogClientFactory.cs:250-262`, `Client/RemoteEventLogClient.cs:145-149`). Chaque cycle déclenche aussi une interrogation (`Adapter/UpdateDetection/LogBased/LogBasedUpdateDetection.cs:100-107`).
- Correspondance (`RemoteEventLogClient.cs:104-131`, `231-240`) : `Create` → `CreatedOrMovedTo` ; `Update` → `Changed` ; `UpdateMetadata` → `ChangedOrMoved` ; `Delete` → `Deleted`. Un lien dont l'état n'est plus actif (mis à la corbeille) est traduit en `Deleted` (`RemoteEventLogClient.cs:107`).
- **L'ancre du flux n'est enregistrée qu'une fois le lot traité**, par un rappel exécuté dans la transaction de l'adaptateur (`RemoteEventLogClient.cs:311-321`, `LogBasedUpdateDetection.cs:228`) : curseur et miroir avancent atomiquement.
- Ancre inconnue ou perdue, ou serveur demandant un rafraîchissement : nouvelle ancre + entrée `Skipped`, donc réénumération complète du distant (`Client/Volumes/Events/VolumeEventClient.cs:34-71`, `RemoteEventLogClient.cs:196-203`).
- Échec de déchiffrement d'un événement : entrée `Error`, lot abandonné, ancre inchangée (`RemoteEventLogClient.cs:274-287`).

### 3.4 Normalisation par identité

Un seul traitement pour les deux flux (`IdentityBasedEventLogProcessingStep.cs:57-138`), toujours par identifiant :

- **Changement ou arrivée** (`210-249`) : le nœud est cherché par identifiant, le parent aussi. Trouvé → comparaison avec le miroir (d'où `Edit`, `Move` ou rien). Inconnu → création ; s'il s'agit d'un dossier, il est marqué `DirtyDescendants` car il peut arriver déjà rempli (`Adapter/Shared/SuccessStep.cs:120-130`).
- **Suppression certaine** (`Deleted`) : nœud marqué `DirtyDeleted`. **Départ ambigu** (`DeletedOrMovedFrom`) : nœud marqué `DirtyParent` (`153-184`). Dans les deux cas, rien n'est encore annoncé au moteur.
- **Déplacement inattendu** — parent différent sans « départ » préalable, signe d'événements désordonnés : le nœud est marqué douteux et un placeholder douteux est posé à la destination, à énumérer (`Adapter/Shared/SuccessStep.cs:90-108`).
- **Déplacement cyclique** détecté à ce niveau : tous les nœuds du chemin sont marqués douteux (`SuccessStep.cs:132-153`).
- Les événements visant une racine de synchronisation sont ignorés (`IdentityBasedEventLogProcessingStep.cs:82-87`).

### 3.5 Énumération des nœuds douteux

`StateBasedUpdateDetection` parcourt `DirtyTree` en profondeur (`Adapter/UpdateDetection/StateBased/StateBasedUpdateDetection.cs:66-104`, `DirtyNodesTraversal.cs:30-47`). Pour chaque nœud douteux :

1. **Relecture du nœud** : ses informations sont redemandées (chemin + identifiant attendu), le miroir est mis à jour, les drapeaux du nœud levés (`Enumeration/NodeEnumeration.cs:36-64`, `NodeEnumerationSuccessStep.cs`).
2. **Énumération des enfants** si `DirtyChildren` (`Enumeration/ChildrenEnumeration.cs:42-79`) :
   - avant : tous les enfants connus reçoivent `DirtyAttributes` (`ChildrenEnumerationPreparationStep.cs:17-46`) ;
   - pendant : chaque enfant listé est rapproché par identifiant et mis à jour, ou créé (`ChildrenEnumerationSuccessStep.cs:30-94`) ;
   - après : les enfants connus **non listés** et non rafraîchis entre-temps par un événement reçoivent `DirtyParent` — perdus, pas supprimés (`ChildrenEnumerationCompletionStep.cs:17-67`).

Robustesse :

- Si l'arbre a changé pendant une énumération (nœud supprimé, branche devenue instable), le résultat est abandonné (`EscapeException`, `ChildrenEnumeration.cs:113-143`, `DirtyNodeUpdateDetection.cs:50-54`).
- **Une erreur d'énumération ne déduit jamais une suppression.** Elle pose un drapeau douteux plus haut (parent ou grand-parent) selon le code d'erreur, pour élargir la relecture au prochain passage (`Enumeration/EnumerationFailureStep.cs:72-157`).

### 3.6 Détection des suppressions

`DeletionDetection` (`Adapter/UpdateDetection/StateBased/DeletionDetection.cs:62-79`) : par volume, **s'il reste la moindre branche à énumérer, aucune suppression n'est prononcée**. Sinon, tous les nœuds perdus ou supprimés sont retirés du miroir des feuilles vers la racine, ce qui émet enfin les `Delete` vers le moteur (`101-122`, `DirtyNodesTraversal.cs:59-70`).

Deux compléments :

- **Détection en deux passes** (désactivable par drapeau distant) : journal → état sans suppressions → journal → état avec suppressions. But expliqué en commentaire : un nœud déplacé vers un dossier déjà parcouru pendant l'énumération ne doit pas être pris pour une suppression (`Adapter/UpdateDetection/UpdateDetection.cs:51-65`). Un commentaire signale une limite connue côté distant, due au plancher d'interrogation (`UpdateDetection.cs:62`).
- **Regroupement des suppressions massives** (local seulement, `Adapter/GenericAdapter.cs:341-354`) : si une passe détecte au moins 20 suppressions, la détection reboucle en attendant 5 s, tant que chaque passe en trouve au moins 1000 de plus (`BulkDeletionDetector.cs:7-30`, `BulkDeletionDetectingUpdateDetectorDecorator.cs:23-56`). C'est un regroupement, pas une demande de confirmation.

### 3.7 Fichiers en cours d'écriture

Cinq mécanismes s'additionnent :

1. **Délai de stabilité global** : un cycle ne démarre que 5 s après l'apparition de nouvelles mises à jour (`Agent/SyncAgent.cs:517-518`).
2. **Âge minimal** : un fichier local dont la dernière écriture date de moins de 4 s n'est pas lu ; l'opération est reportée (`Adapter/FileRevisionProvider.cs:181-186`, `config.json:39`, `Adapter/OperationExecution/FailureStep.cs:39-41`).
3. **Abandon en cours d'envoi** : un événement sur un fichier en cours de lecture annule le transfert ; en fin de lecture, taille et date sont revérifiées (`Agent/FileSystem/Local/FileTransferAbortingEventLogClientDecorator.cs:42-56`, `TransferAbortionCapableFileSystemClientDecorator.cs:160-174`, `Windows/FileSystem/Client/LocalFileRevision.cs:95-110`).
4. **Frein aux révisions répétées** : limiteur par fichier pour les envois de nouvelles révisions, de 5 s à 8 min, avec décroissance (`Adapter/Shared/FileSystemAccessRateLimiter.cs:17-24`, `DriveShared/RateLimiterWithRecovery.cs`, `config.json:38`).
5. **Fichier verrouillé** : ouverture en lecture partagée, plus lecture d'essai d'un octet ; une violation de partage donne « nœud douteux », retenté plus tard (`ClassicFileSystemClient.cs:121-125`, `LocalFileRevision.cs:39-45`, `FailureStep.cs:185-190`).

### 3.8 Filtre d'exclusion

`ItemExclusionFilter` (`Adapter/UpdateDetection/ItemExclusionFilter.cs:8-23`, `45-89`) ignore : points d'analyse qui ne sont pas des placeholders (donc **liens symboliques et jonctions**), périphériques, attribut temporaire, fichiers système, dossiers système cachés, fichiers temporaires Office et LibreOffice (préfixes `~$`, `.~`, `~…tmp`), extensions de téléchargement partiel (`.crdownload`, `.part`, `.partial`, `.download`, `.tmp`, `.temp`, `.~tmp`), dossiers temporaires de Google Drive, et les dossiers spéciaux de l'application à la racine.

**Piège** : un élément ignoré est traité comme inexistant. Un nœud **déjà connu** qui devient ignoré (renommé en `.tmp` par exemple) est marqué supprimé (`Adapter/Shared/SuccessStep.cs:303-349`, `IdentityBasedEventLogProcessingStep.cs:226-231`) : la suppression sera donc propagée.

### 3.9 Énumération initiale

- À la première connexion, chaque racine est créée dans le miroir avec `DirtyDescendants` (`RootEnumerationSuccessStep.cs:43-50`) : énumération complète des deux côtés. Côté distant, les enfants d'un dossier sont listés par pages de 150 (`Client/RemoteFileSystemClient.cs:19`, `104-131`).
- Les deux adaptateurs annoncent leur racine comme un dossier créé, de même nom. Le moteur les apparie par le pseudo-conflit création/création (§5). **[Déduit]** C'est ce mécanisme qui relie les racines, puis les dossiers homonymes.
- **Le client refuse de configurer la correspondance principale si le dossier local et le dossier distant sont tous deux non vides** (`Agent/Mapping/Setup/CloudFiles/CloudFilesMappingFoldersSetupStep.cs:146-170`). Ce contrôle ne s'exécute qu'à la première configuration (`Agent/Mapping/Setup/MappingFoldersSetupDispatcher.cs:36-39`). Le nom de la méthode distante appelée est trompeur : elle renvoie vrai quand le dossier est vide (`Agent/Drive/Services/RemoteFolderService.cs:34-43`).
- **[Déduit]** Le moteur n'a donc jamais à fusionner deux arborescences peuplées. S'il le devait, deux fichiers homonymes créés indépendamment auraient des versions de contenu différentes (impaire/paire) : ils ne seraient pas appariés et l'un serait renommé en copie de conflit, même à contenu identique.

---

## 4. Réconciliation

### 4.1 Consolidation : du flux d'opérations à l'écart net

Pour chaque mise à jour détectée, dans l'ordre, distant puis local (`Engine/Consolidation/ConsolidationPipeline.cs:52-64`, `UpdateConsolidationPipeline.cs:50-80`) :

1. **Cohérence** : une opération visant un nœud ou un parent inconnu à la fois de `SyncedTree` et de l'arbre de mises à jour est ignorée avec un avertissement — typiquement une opération dans une branche déjà supprimée (`StateConsistencyGuard.cs:30-61`).
2. **Nouveau statut**, calculé par comparaison avec `SyncedTree` (`ConsolidatedUpdateStatus.cs:38-106`) :
   - `Create` → `Created` ;
   - `Edit` → `Edited` si la version diffère de la version synchronisée, sinon le drapeau est retiré (une édition annulée disparaît) ;
   - `Move` → `Renamed` si le nom diffère, `Moved` si le parent diffère, sinon drapeaux retirés (un aller-retour disparaît) ;
   - `Delete` → `Deleted`.
3. **Filtre des opérations sans effet** (`EffectiveOperationFilter.cs:15-46`).
4. **Suppression d'une branche**, des feuilles vers la racine (`DeletionOperationsFactory.cs:41-82`) : un nœud `Created` est simplement retiré ; un nœud `Moved` est ramené à son parent d'origine puis marqué `Deleted`, ou retiré si ce parent est lui-même supprimé ; les autres deviennent `Deleted`.
5. **Ancêtres manquants** recopiés depuis `SyncedTree` avec `Unchanged` (`MissingUpdateTreeAncestorsFactory.cs:34-94`), et **élagage** des feuilles `Unchanged` en remontant (`Shared/Trees/LeavesRemovalOperationsFactory.cs:34-51`).

Tout le lot, y compris le curseur « dernier identifiant consommé », est validé dans une seule transaction (`ConsolidationPipeline.cs:46`, `60`).

### 4.2 Réconciliation : fusion des deux écarts en un plan

`ReconciliationPipeline.Execute` (`Engine/Reconciliation/ReconciliationPipeline.cs:68-80`) :

1. **Vider** `PropagationTree`.
2. **Recopier** les mises à jour distantes dans le plan, traduites en identifiants locaux quand la correspondance existe (`109-139`, `371-386`).
3. **Fusionner les mises à jour locales une à une** : elles sont retirées de `LocalUpdateTree` et gardées en mémoire, dans l'ordre « tout sauf les suppressions de dossiers, en préordre, puis les suppressions de dossiers » (`215-247`, `286-296`), puis réinsérées et fusionnées (`303-324`). En cas d'annulation, celles qui restent sont remises dans l'arbre, puisque la transaction sera validée (`141-158`, `329-362`).

La fusion d'un nœud suit toujours la même chaîne (`Engine/Reconciliation/UpdateMergePipeline.cs:116-138`) :

| Étape | Rôle | Référence |
|---|---|---|
| Préparation | Construire la paire (vue distante, vue locale). Si un côté n'a rien : copie de l'état synchronisé, marquée `Deleted` si un ancêtre est supprimé de ce côté (suppression indirecte). | `PreparationPipeline.cs:27-126` |
| Pseudo-conflits | Reconnaître les changements identiques des deux côtés et les absorber. | `UpdateMergePipeline.cs:157-202` |
| Conflits indirects | Parent de destination supprimé, création sous un parent supprimé, cycle. | `ConflictDetectionPipeline.cs:36-60` |
| Conflit de déplacement | Renommés ou déplacés différemment des deux côtés. | `62-88` |
| Conflit d'édition | Édités des deux côtés. | `90-105` |
| Fusion des modèles | Un seul nœud de plan : attributs, nom, parent pris du côté qui a changé. | `ModelMergePipeline.cs:27-80` |
| Conflits de suppression | Supprimé d'un côté, modifié de l'autre. | `ConflictDetectionPipeline.cs:107-136` |
| Collision de noms | Un autre nœud vise le même parent et le même nom. | `138-176` |
| Ajustement des statuts | Recalcule `Renamed`/`Moved` de chaque côté par rapport au résultat final ; retire le `Deleted` d'un nœud dont un ancêtre est déjà supprimé. | `StatusAdjustmentPipeline.cs:42-70` |
| Application | Écrit le nœud dans le plan avec ses ancêtres, élague. | `ApplyToPropagationTreePipeline.cs:42-128` |

**Suppression de dossier.** Quand un dossier est supprimé d'un côté, la fusion est relancée pour tous ses enfants connus de `SyncedTree` et pour les enfants créés de l'autre côté (`UpdateMergePipeline.cs:271-324`, `347-428`). C'est ce qui fait apparaître les conflits « quelque chose de vivant dans un dossier supprimé ». Un enfant sorti de la branche par un déplacement du même côté survit, et ses descendants ne sont pas revisités (`361-381`).

**[Supposé]** La raison du retrait puis de la réinsertion des mises à jour locales n'est pas documentée. Effet observable : chaque mise à jour locale est fusionnée contre un plan contenant toutes les mises à jour distantes et les locales déjà traitées, dans un ordre déterministe.

### 4.3 Propagation : ordre et dépendances

`TreePropagationPipeline.Execute` (`Engine/Propagation/TreePropagationPipeline.cs:115-134`) :

- **Première passe** : parcours en profondeur, **parents avant enfants**, de tout sauf les suppressions de dossiers (`173-181`, `355-361`). Les opérations simples (création de dossier, renommage, déplacement, suppression de fichier) s'exécutent immédiatement, dans l'ordre du parcours ; les transferts sont mis en file et exécutés en parallèle (`149-156`, `317-326`).
- **Attente** de la fin des transferts.
- **Seconde passe** : suppressions de dossiers, **seulement s'il ne reste aucun déplacement non propagé** sur ce réplica — un dossier à supprimer peut encore contenir un nœud à déplacer (`186-201`, `376-409`).

Pour un nœud, l'ordre est : renommage/déplacement (une seule opération), création, édition, suppression (`Engine/Propagation/NodePropagationPipeline.cs:495-503`).

**Échecs et élagage** (`TreePropagationPipeline.cs:328-353`) : après un échec, l'autre réplica n'est pas tenté pour ce nœud ; selon le code, le parcours saute les enfants, tous les frères restants (branche douteuse) ou toute la racine (hors-ligne). Rien n'est perdu : les arbres de mises à jour gardent l'écart, le cycle suivant recalcule le plan.

**Collisions de noms à l'exécution.** Si l'adaptateur répond « nom déjà pris » en désignant le nœud gênant, et que ce nœud a lui-même une suppression, un renommage ou un déplacement en attente sur ce réplica, le moteur le **renomme temporairement** puis réessaie (`NodePropagationPipeline.cs:205-226`, `NameConflictResolutionPipeline.cs:89-119`). Cela résout les échanges de noms et « supprimer X puis créer X » sans graphe de dépendances.

**Cycles** : défense en profondeur. Détection à la réconciliation (`Engine/Shared/Trees/CyclicMove.cs:19-56`), avant d'ajuster `SyncedTree` (`NodePropagationPipeline.cs:243-306`), dans les préconditions de l'adaptateur (`Adapter/OperationExecution/PreconditionsValidationStep.cs:369-391`) et dans l'arbre lui-même (`Shared/Trees/FileSystem/FileSystemTree.cs:352-376`).

**Après chaque succès**, dans une seule transaction (`NodePropagationPipeline.cs:127-141`) : `SyncedTree` reçoit les changements désormais communs (`308-353`), l'arbre de mises à jour du côté source perd le drapeau propagé et est élagué (`355-389`), celui du côté destination enregistre l'écart résiduel éventuel (`391-454`), le plan perd le statut exécuté (`456-469`).

Deux verrous légers : un nœud ne peut subir deux propagations simultanées (`Engine/Propagation/PropagatingNodes.cs`, `NodePropagationPipeline.cs:71-84`), et un dossier dont un transfert a signalé une branche douteuse voit ses autres transferts abandonnés pour ce cycle (`FileTransferPipeline.cs:135-138`, `159-163`).

### 4.4 Idempotence

- **Détection** : rejouer un événement ou une énumération ne produit rien si le miroir est déjà à jour, puisque les opérations naissent d'une comparaison.
- **Consolidation** : les opérations sans effet sont filtrées ; les éléments déjà consommés sont écartés par leur identifiant (§2.6).
- **Réconciliation** : repart de zéro à chaque cycle.
- **Exécution** : créer un nœud déjà présent dans le miroir, ou supprimer un nœud absent, réussit silencieusement (`PreconditionsValidationStep.cs:84-112`).

---

## 5. Conflits

Vocabulaire : « racine » désigne la racine de synchronisation (dossier de premier niveau, `Engine/Shared/Trees/Synced/SyncedTreeNodeExtensions.cs:7-12`, `Engine/ConflictResolution/SyncRootLocator.cs:19-55`).

### 5.1 Pseudo-conflits (même résultat des deux côtés)

| Type | Détection | Résolution |
|---|---|---|
| `CreateCreatePseudo` | Créés des deux côtés, même parent, même nom exact, même type. Dossiers : toujours. Fichiers : seulement si même version de contenu (`Engine/Reconciliation/PseudoConflictDetectionPipeline.cs:35-76`, `137-147`). | Les deux nœuds sont appariés dans `SyncedTree`, les drapeaux retirés (`Engine/ConflictResolution/PseudoConflictResolutionPipeline.cs:82-137`). |
| `EditEditPseudo` | Édités des deux côtés vers la même version (`87-92`). | `SyncedTree` mis à jour, drapeaux retirés. |
| `MoveMovePseudo` | Renommés vers le même nom et/ou déplacés vers le même parent (`94-109`). | Différé à la propagation (`UpdateMergePipeline.cs:169-176`, `Engine/Propagation/PseudoConflictPropagationPipeline.cs:38-116`). |
| `DeleteDeletePseudo` | Supprimés des deux côtés (`111-115`). | Différé à la propagation, idem. |

### 5.2 Vrais conflits

| Type | Situation | Résolution | Qui gagne |
|---|---|---|---|
| `EditEdit` | Fichier édité des deux côtés, versions différentes (`ConflictDetectionPipeline.cs:90-105`). | L'édition locale est retirée du plan, la version distante sera téléchargée avec `Backup` : le fichier local est d'abord **renommé** en copie « Edit conflict » (`EditConflictResolutionPipeline.cs:28-46`, §7.4). **[Déduit]** La copie est ensuite un nouveau fichier local ordinaire, donc envoyée au distant. | Distant ; le local est conservé en copie. |
| `MoveMoveSource` | Renommé des deux côtés vers des noms différents, ou déplacé vers des parents différents (`62-88`). | Le parent et le nom locaux sont remplacés par ceux du distant (`MoveConflictResolutionPipeline.cs:28-44`). | Distant ; le déplacement local est annulé, sans copie. |
| `MoveMoveCycle` | Le déplacement placerait le nœud sous son propre descendant, compte tenu des déplacements déjà dans le plan (`53-57`). | Déplacement annulé (retour au parent et au nom synchronisés) ; si impossible, racine + nom « Delete conflict » (`IndirectConflictResolutionPipeline.cs:56-68`). | **[Déduit]** En pratique le distant, déjà dans le plan. |
| `MoveParentDeleteDest` | Renommé ou déplacé alors que le parent de destination est supprimé de l'autre côté (`40-45`). | Annulation du déplacement ; si l'origine est supprimée, cyclique ou occupée, racine + nom « Delete conflict » (`56-77`). | La suppression du dossier a lieu ; le nœud est sauvé. |
| `CreateParentDelete` | Créé dans un dossier supprimé de l'autre côté (`47-51`). | Déplacé à la racine avec un nom « Delete conflict » (`70-77`). | Idem. |
| `EditDelete` | Édité d'un côté, supprimé lui-même de l'autre (`122-133`). | Le côté qui a supprimé reçoit une recréation (`Created` + `Restore`) ; rien à faire de l'autre (`DeleteConflictResolutionPipeline.cs:54-58`, `75-85`). | L'édition. |
| `MoveDelete` | Renommé ou déplacé d'un côté, supprimé de l'autre (`113-120`). | Idem. Pour un dossier, les enfants supprimés avec lui sont restaurés de proche en proche à mesure que les dossiers sont recréés (`Engine/Propagation/DeletedChildrenRestorationPipeline.cs:45-77`, `NodePropagationPipeline.cs:228-236`). | Le déplacement. |
| `EditParentDelete` | Édité d'un côté, un **ancêtre** supprimé de l'autre (`125-129`, `196-222`). | Restauré **et** déplacé à la racine avec un nom « Delete conflict » (`60-73`). | L'édition ; le dossier est quand même supprimé. |
| `CreateCreate` | Deux nœuds créés visent le même parent et le même nom, sans être fusionnables (`138-153`). | Le perdant est renommé en copie « Name clash » (`NameClashConflictResolutionPipeline.cs:43-54`, `107-113`). | Voir règle ci-dessous. |
| `MoveCreate` | Un nœud créé et un nœud renommé ou déplacé visent le même emplacement (`155-170`). | Idem. | Idem. |
| `MoveMoveDest` | Deux nœuds différents renommés ou déplacés vers le même emplacement (`172`). | Idem. | Idem. |

La valeur `ConflictType.MoveMove` existe dans l'énumération mais n'est produite nulle part (recherche sans résultat dans le moteur).

**Règle du gagnant en collision de noms** (`NameClashConflictResolutionPipeline.cs:56-105`), dans l'ordre : un nœud existant sans changement garde son nom ; un nœud créé à distance gagne ; un nœud créé localement perd ; un nœud déjà créé, renommé ou déplacé à distance garde son nom ; sinon l'existant gagne. Le commentaire résume : le changement distant gagne toujours.

**Règle d'ensemble [Déduit].** Tout ce qui est « vivant » d'un côté (créé, édité, renommé, déplacé) dans un dossier supprimé de l'autre est évacué — vers son origine si elle est encore valide, sinon vers la racine avec un nom « Delete conflict » — et la suppression du dossier se poursuit. Une suppression ne l'emporte jamais sur une édition ou un déplacement.

### 5.3 Casse et caractères invalides

- **Casse.** La recherche d'un homonyme parmi les enfants est **insensible à la casse** (`Shared/Trees/FileSystem/FileSystemTree.cs:38`, `FileSystemNode.cs:82-97`), alors que la détection d'un renommage compare les noms exactement (`ConsolidatedUpdateStatus.cs:96`). Donc : un renommage qui ne change que la casse est un renommage normal ; deux frères qui ne diffèrent que par la casse sont une collision, et l'un est renommé en copie « Name clash ». **[Déduit]** Le renommage s'applique des deux côtés : ce client renomme donc aussi, à distance, des fichiers légitimes ne différant que par la casse.
- **Caractères invalides.** Aucune résolution automatique. Le client local valide le nom avant création ou déplacement — vide, plus de 255 caractères, caractère interdit, espace ou point final, nom réservé (`Windows/FileSystem/FileSystemObject.cs:158-196`, `Windows/FileSystem/Client/NodeInfoExtensions.cs:373-390`). L'échec est classé en erreur simple (`Adapter/OperationExecution/FailureStep.cs:54-56`) : l'élément reste non synchronisé, retenté avec backoff et signalé à l'interface.

### 5.4 Format des noms de copies

Fabrique unique paramétrée par un motif (`Shared/FileNameFactory{TId}.cs:19-51`), motifs dans `Agent/SyncAgentFactory.cs:28-33` :

| Usage | Forme |
|---|---|
| Édition concurrente | `<nom> (# Edit conflict <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Collision de noms | `<nom> (# Name clash <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Conflit de suppression | `<nom> (# Delete conflict <AAAA-MM-JJ> <6 car.>C #)<.ext>` |
| Renommage temporaire (échanges de noms) | `<nom> (# Temporary renamed <AAAA-MM-JJ> <6 car.>R #)<.ext>` |
| Dossier mis à la corbeille locale de repli | `<nom><.ext> (# Deleted <AAAA-MM-JJ> <6 car.>D #)` |
| Fichier temporaire de téléchargement | `.~<nom>-Temp-<6 car.>.tmp` |

Date locale du jour, suffixe aléatoire de 6 caractères (chiffres et minuscules), nom d'origine tronqué pour rester sous 255 caractères, extension conservée pour les fichiers (`Shared/FileNameFactory.cs:5-13`).

---

## 6. Suppressions

### 6.1 Vers le distant

Une suppression propagée au distant est une **mise à la corbeille** (`Client/RemoteFileSystemClient.cs:417-428`). La suppression définitive n'est pas implémentée côté distant (`430-433`). Avant d'agir, le lien est relu et comparé à l'état attendu : parent, nom, révision active (`423-425`, `Client/RemoteFileSystemClientBase.cs:193-237`).

### 6.2 Vers le local

- **Corbeille du système**, sans interface (`Windows/FileSystem/Client/FileSystemClientBase.cs:8-15`, `Windows/FileSystem/RecycleBin.cs:21-62`), après vérification du type, de l'identité, de la date de dernière écriture et de la taille (`FileSystemClientBase.cs:38-42`, `Windows/FileSystem/Client/FileSystemExtensions.cs:331-365`).
- **Repli** si la corbeille échoue (`Agent/FileSystem/Local/PermanentDeletionFallbackFileSystemClientDecorator.cs:46-102`) : un fichier est supprimé définitivement ; un dossier est déplacé dans un dossier caché sous la racine (`$Temp/Trash`, `config.json:53-54`), vidé en arrière-plan toutes les 5 minutes (`Agent/FileSystem/Local/SpecialFolders/LocalTrash.cs:73-94`, `LocalDecoratedFileSystemClientFactory.cs:289-295`).
- Un dossier dont la branche contient des nœuds douteux ou perdus n'est pas supprimé (`Adapter/OperationExecution/PreconditionsValidationStep.cs:339-367`).

### 6.3 Suppression contre édition concurrente

Deux lignes de défense :

1. **À la réconciliation** : `EditDelete`, `MoveDelete`, `EditParentDelete` (§5.2) — la suppression perd.
2. **À l'exécution** : si le fichier a changé depuis la décision sans que la détection l'ait encore vu, la vérification de métadonnées échoue, le nœud est marqué douteux, l'opération renvoie « nœud douteux » (`FailureStep.cs:159-166`). Le cycle suivant voit l'édition et retombe sur le cas 1. **[Déduit]**

### 6.4 Garde-fous contre les suppressions massives

| Garde-fou | Référence |
|---|---|
| Une absence constatée ne donne qu'un nœud « perdu » ; la suppression n'est prononcée qu'après énumération de toutes les branches douteuses du volume. | `DeletionDetection.cs:62-79` |
| Une erreur d'énumération ou d'accès ne déduit jamais de suppression. Si la racine elle-même est introuvable, seul un avertissement est émis. | `EnumerationFailureStep.cs:72-157`, `FailureStep.cs:110-115` |
| Détection en deux passes contre les déplacements pris pour des suppressions. | `UpdateDetection.cs:51-65` |
| La racine n'est jamais une cible : événements ignorés, opérations refusées. | `IdentityBasedEventLogProcessingStep.cs:82-87`, `PreconditionsValidationStep.cs:114-136` |
| **Identité de la racine vérifiée à la configuration** : identifiant du dossier racine et numéro de série du volume doivent correspondre à ceux enregistrés. Sinon la correspondance passe en erreur et son client est remplacé par un client « hors-ligne ». | `Agent/Mapping/Setup/LocalFolderIdentityValidator.cs:30-57`, `LocalFolderValidationStep.cs:120-160`, `LocalDecoratedFileSystemClientFactory.cs:126-132` |
| Suppression ou déplacement de la racine vu dans le flux d'événements : la correspondance est invalidée et reconfigurée. | `Agent/FileSystem/RootDeletionDetector.cs:19-35`, `Agent/Mapping/MappingSetupService.cs:111-116`, `179-187` |
| Le dossier surveillé est ouvert dans un mode de partage qui empêche de le renommer ou de le supprimer. | `EventLogClient.cs:24-27`, `57-59` |
| Volumes amovibles et réseau refusés, NTFS obligatoire. | `Agent/Mapping/LocalSyncFolderValidator.cs:75-96`, `LocalDecoratedFileSystemClientFactory.cs:253-256` |
| Corbeille des deux côtés : même une suppression massive erronée reste récupérable. | §6.1, §6.2 |

**Ce qui n'existe pas** : aucun seuil du type « plus de N suppressions → demander à l'utilisateur ». À partir de 1000 suppressions détectées sur une racine, le code journalise un avertissement et envoie un rapport, sans bloquer (`DeletionDetection.cs:124-153`). Des types `BulkDeletionState` et `BulkDeletionStatus` (`Detected`, `Deleting`, `Restoring`) existent dans `Shared/` mais ne sont alimentés nulle part dans ce commit (seule la valeur vide est utilisée, `Shared/SyncState.cs:26`).

---

## 7. Exécution et robustesse

### 7.1 Préconditions vérifiées sur le miroir

Avant toute E/S, `PreconditionsValidationStep.Execute` (`Adapter/OperationExecution/PreconditionsValidationStep.cs:41-58`) renvoie directement un résultat si :

| Situation | Résultat |
|---|---|
| Création d'un nœud déjà présent ; suppression d'un nœud absent. | Succès silencieux (`84-112`) |
| Opération sur une racine, ou visant le niveau des racines. | Refus (`114-136`) |
| Racine désactivée. | Hors-ligne (`138-184`) |
| Nœud ou parent inexistant, branche douteuse, perdue ou supprimée. | Branche douteuse (`186-222`) |
| Nœud à relire, perdu ou supprimé, **ou ayant des mises à jour détectées que le moteur n'a pas encore consommées**. | Nœud douteux (`248-283`) |
| Destination d'un déplacement inexistante ou douteuse ; déplacement cyclique. | Destination douteuse (`285-317`, `369-391`) |
| Suppression d'un dossier dont la branche contient du douteux. | Nœud douteux (`339-367`) |

La ligne en gras est la réponse à « le fichier a-t-il changé depuis la décision ? » au niveau de l'arbre : si l'adaptateur sait déjà quelque chose que le moteur ignore, il refuse d'agir. Certaines vérifications sont refaites après l'E/S, avant d'appliquer le résultat au miroir (`60-70`, `OperationExecutionPipeline.cs:183-186`).

### 7.2 Vérifications au niveau du système de fichiers

**Local** : parent ouvert par chemin et son identifiant comparé (`ClassicFileSystemClient.cs:373-394`), objet ouvert et son identifiant comparé (`442-461`), puis date de dernière écriture et, pour un fichier, taille comparées à celles du miroir (`493-520`). Tout écart devient une erreur typée : chemin introuvable, identité différente, métadonnées différentes.

**Distant** : lien relu, puis parent, nom, révision active, taille comparés (`RemoteFileSystemClientBase.cs:193-272`). L'envoi d'une nouvelle révision exige de connaître la révision active attendue (`Client/SdkFileSystemClient.cs:197-229`).

**En cas d'échec**, `FailureStep` traduit l'erreur en code de résultat **et répare le miroir en posant le bon drapeau douteux** (`Adapter/OperationExecution/FailureStep.cs:104-217`) : chemin introuvable → enfants du parent à réénumérer ; identité différente → idem ; métadonnées différentes → nœud à relire ; violation de partage ou accès refusé → rien à réparer, nœud douteux.

### 7.3 Suppression de l'écho

Deux mécanismes empêchent de prendre ses propres écritures pour des changements :

- **Séquenceur** : juste avant de finaliser un transfert, le traitement des événements **reçus après cet instant** est suspendu jusqu'à ce que le résultat soit inscrit dans le miroir (`Adapter/OperationExecution/ExecutionStep.cs:56-71`, `Adapter/UpdateDetection/UpdateDetectionSequencer.cs:30-57`, `LogBasedUpdateDetection.cs:197-200`).
- **Table de correspondance des versions** : après un transfert, (nœud, date, taille) → version de contenu. Quand l'événement d'écho arrive avec la même date et la même taille, cette version est réutilisée au lieu d'en créer une nouvelle (`Adapter/UpdateDetection/FileVersionMapping.cs:12-36`, `IdentityBasedEventLogProcessingStep.cs:256-259`).

Par ailleurs, le résultat d'une opération est appliqué au miroir sans générer de mise à jour détectée (`Adapter/OperationExecution/SuccessStep.cs:78-84`, `113-116`).

### 7.4 Téléchargement

**Nouveau fichier** (`ClassicFileSystemClient.cs:166-242`) :

1. Vérifier que le nom final est libre (création puis suppression immédiate d'un fichier témoin).
2. Créer un fichier temporaire **caché, dans le même dossier**.
3. Réserver l'espace à la taille attendue, écrire, tronquer à la taille réellement écrite (`Windows/FileSystem/Client/ClassicRevisionCreationProcess.cs:51-76`, `140-144`).
4. Poser la date de dernière écriture et les attributs, vérifier le SHA-1 si l'attendu est connu et la vérification activée (`146-149`, `195-218`).
5. Renommer vers le nom final, **sans remplacement** (`189`).

**Nouvelle révision d'un fichier existant** (`ClassicFileSystemClient.cs:244-311`) : avant d'écrire, l'original est ouvert et ses métadonnées comparées à l'attendu (`267-272`). À la fin, **l'original est rouvert et revérifié** (`ClassicRevisionCreationProcess.cs:160-170`). Ensuite, soit il est renommé en copie « Edit conflict » si une sauvegarde est demandée (`176-181`, `Agent/FileSystem/Local/BackingUpFileSystemClientDecorator.cs:27-73`), soit le temporaire le remplace par renommage (`189`).

En cas d'échec ou d'annulation, le temporaire est supprimé (`105-116`). Les temporaires sont invisibles pour la détection (préfixe `.~`, extension `.tmp`). L'espace disque libre est contrôlé avant de commencer (`Agent/FileSystem/Local/LocalSpaceCheckingFileSystemClientDecorator.cs:71-80`).

### 7.5 Envoi

- Révision source demandée à l'adaptateur local avec la version attendue : refus si la version du miroir a divergé, si la branche est supprimée, ou si le fichier est trop récent (`Adapter/FileRevisionProvider.cs:145-187`).
- SHA-1 du fichier local calculé avant l'envoi et fourni au SDK pour vérification (`ExecutionStep.cs:150-152`, `Client/FileUploading/SdkRemoteRevisionCreationProcess.cs:52-67`).
- Transfert confié au SDK officiel, avec 5 reprises espacées d'une minute (`SdkRemoteRevisionCreationProcess.cs:69-77`, `config.json:22-23`).
- Quota : réservation d'espace sur l'estimation de la taille chiffrée, partagée entre envois simultanés (`Agent/FileSystem/Remote/RemoteSpaceCheckingFileSystemClientDecorator.cs:87-123`).

### 7.6 Échecs partiels, reprises, backoff

- Un échec ne touche que son nœud et sa descendance (§4.3) ; le reste du plan continue.
- **Limiteur par nœud et par parent** : après un échec, la prochaine tentative attend un délai qui croît exponentiellement de 5 s jusqu'à 10 min (local) ou 30 min (distant), en six paliers au plus ; remise à zéro au succès (`Adapter/Shared/FileSystemAccessRateLimiter.cs:12-83`, `DriveShared/RateLimiter.cs:28-70`, `config.json:36-37`). Le limiteur « parent » ne joue que pour l'erreur « trop d'enfants » (`92-95`).
- Nouvelle tentative globale des mises à jour en attente toutes les 60 s (`Agent/SyncAgent.cs:520-521`). Les compteurs sont remis à zéro à la mise en pause (`541-555`).
- Statistiques : les refus attendus (douteux, hors-ligne, annulé) sont comptés « ignorés », le reste « échoués » (`NodePropagationPipeline.cs:151-167`). Chaque opération publie un état d'activité (étape, progression, code d'erreur) pour l'interface (`Shared/SyncActivity/SyncActivityItem.cs:7-24`).

### 7.7 Pause, reprise, hors-ligne

- Mettre en pause annule le cycle en cours ; l'annulation est coopérative et les transactions ouvertes sont validées (`Agent/SyncAgent.cs:118-136`).
- Le service met l'agent en pause pour deux raisons, pause utilisateur ou perte de connexion, et distingue les deux dans l'état affiché (`Agent/SyncService.cs:439-456`, `488-507`). Pause temporisée avec reprise automatique vérifiée chaque minute (`Agent/SyncResumptionHandler.cs:12`, `70-87`).
- Hors-ligne par racine : un client factice répond « hors-ligne » à tout (`Agent/FileSystem/OfflineFileSystemClient.cs`) ; la propagation saute alors toute la racine.
- Pendant une pause, les adaptateurs restent connectés et la détection par événements continue d'alimenter les miroirs et les files. **[Déduit]**

### 7.8 Reprise après crash

Ordre de durabilité d'une opération : (1) effet de bord, (2) validation forcée de l'adaptateur (`OperationExecutionPipeline.cs:107-112`), (3) validation du moteur (`NodePropagationPipeline.cs:127-141`).

| Moment du crash | État au redémarrage | Rattrapage |
|---|---|---|
| Pendant la détection, avant la validation de l'adaptateur (jusqu'à 5 s de lot). | Miroir en retard sur le réel. | Local : rescan complet au démarrage. Distant : l'ancre n'a pas avancé (même transaction), les événements sont relus. |
| Après validation de l'adaptateur, avant consommation par le moteur. | Éléments en table `DetectedUpdates`. | Renvoyés à l'initialisation, dédupliqués par identifiant (§2.6). |
| Pendant la consolidation ou la réconciliation. | Transaction non validée, annulée par SQLite. | L'étape repart ; le plan est de toute façon reconstruit. |
| Entre (1) et (2). | Le réel a changé, pas le miroir. | Le changement est redécouvert comme venant de ce réplica. **[Déduit]** Peut produire une copie « Name clash » plutôt qu'une perte, car la version de contenu redécouverte ne correspond pas à celle de la source. |
| Entre (2) et (3). | Miroir à jour, moteur encore « à faire ». | L'opération est réémise : création d'un existant ou suppression d'un absent = succès silencieux, puis le moteur ajuste ses arbres. **[Déduit]** Un déplacement ou un transfert est simplement rejoué. |
| Pendant un téléchargement. | Fichier temporaire caché orphelin. | Ignoré par le filtre ; le transfert repart de zéro. Je n'ai pas trouvé de nettoyage de ces orphelins. |

**Contrôle de cohérence au démarrage** (`Agent/Health/SyncEngineStateConsistencyGuard.cs:54-138`, appelé par `Agent/SyncAgent.cs:171`) : un nœud `Created` ne doit pas avoir de correspondant dans `SyncedTree`, tout autre nœud doit en avoir un. Seule réparation : un nœud `Moved` sans correspondant devient `Created` + `Restore`. Sinon la branche est ignorée avec une erreur journalisée.

**Remise à zéro** : au changement de compte, toutes les bases sont supprimées (`Agent/SyncStateClearingService.cs:47-55`).

---

## 8. Cas limites

| Cas | Comportement | Référence |
|---|---|---|
| Nom invalide pour le système local | Échec de l'opération, retenté avec backoff ; pas de renommage automatique. | §5.3 |
| Longueur | Nom limité à 255 caractères ; copies de conflit tronquées. Chemins longs gérés par un préfixe étendu propre à Windows. | `FileSystemObject.cs:165-168`, `FileNameFactory{TId}.cs:24-37`, `Windows/FileSystem/Internal/PathInternal.Windows.cs:84` |
| Liens symboliques, jonctions, périphériques | Ignorés à la détection ; jamais suivis ni synchronisés. | `ItemExclusionFilter.cs:47-49` |
| Fichiers système, temporaires | Ignorés (§3.8). | `ItemExclusionFilter.cs:50-88` |
| Fichier verrouillé | Violation de partage → nœud douteux, avertissement, nouvelle tentative. | `FailureStep.cs:185-190`, `NotifyingExecutionStep.cs:87-90` |
| Fichier en lecture seule à remplacer | L'attribut est retiré de l'original avant remplacement. | `ClassicRevisionCreationProcess.cs:162`, `182-186` |
| Casse | Collision insensible à la casse → copie « Name clash ». | §5.3 |
| Très gros fichiers | Flux, jamais chargés en mémoire ; espace réservé à l'avance ; contrôle d'espace local et de quota distant ; double lecture à l'envoi (SHA-1 puis transfert) ; 4 transferts simultanés. Pas de reprise d'un transfert après redémarrage du processus trouvée dans ce dépôt. | §7.4, §7.5 |
| Quota dépassé | Erreur « espace insuffisant », par contrôle préalable ou par réponse de l'API ; classée erreur simple, retentée avec backoff. | `RemoteSpaceCheckingFileSystemClientDecorator.cs:100-108`, `Client/ExceptionMapping.cs:141-142` |
| Trop d'enfants dans un dossier distant | Erreur dédiée ; backoff sur le parent. | `FailureStep.cs:58-60`, `FileSystemAccessRateLimiter.cs:92-95` |
| Échec d'intégrité d'un transfert | Nœud douteux, nouvelle tentative. | `FailureStep.cs:206-210` |
| Documents Proton Docs et Sheets | Le nom local reçoit une extension dédiée (`.protondoc`, `.protonsheet`), retirée dans l'autre sens. | `Client/RemoteNodes/RemoteFile.cs:30-61` |
| Synchronisation sélective | **Absente du moteur.** Le choix se fait au niveau des correspondances (quels dossiers synchroniser). Le filtre d'exclusion est fixe, et « exclure » un élément connu revient à le supprimer (§3.8). | — |
| Déplacement entre deux racines | Remplacé par copie + suppression quand les racines n'ont pas la même portée de déplacement. | `Adapter/Shared/SuccessStep.cs:110-117`, `SuccessStep.NodeCopying.cs:17-75` |

---

## 9. Tests

**Vérifié** : le dépôt public ne contient aucun test. La solution ne liste que les projets applicatifs (`refs/windows-drive/ProtonDrive.slnx:11-26`) ; aucune classe ni attribut de test n'apparaît à la recherche ; aucun document de conception non plus.

**Ce que les fichiers de projet révèlent** : les déclarations d'assemblages amis nomment des projets non publiés — `Proton.Drive.Sdk.Sync.Engine.Tests`, **`Proton.Drive.Sdk.Sync.Engine.RandomTest`**, `Proton.Drive.Sdk.Sync.Tests.Shared`, `…Adapter.Tests`, `…Agent.Tests`, etc., ainsi que l'assemblage dynamique utilisé par les bibliothèques de simulacres (`Engine/Proton.Drive.Sdk.Sync.Engine.csproj:10-15`, `Adapter/Proton.Drive.Sdk.Sync.Adapter.csproj:12-14`). **[Déduit]** Il existe des tests unitaires avec simulacres, une bibliothèque de test partagée entre moteur et adaptateur, et un banc de **tests aléatoires** du moteur. Leur contenu m'est inconnu.

**Dispositions pour le test visibles dans le code** :

- Le moteur ne dépend que d'abstractions injectées : adaptateurs, dépôts d'arbres, fournisseur de transactions, source d'identifiants, fabriques de noms, ordonnanceur (`Engine/SyncEngine.cs:53-70`). Il peut tourner entièrement en mémoire.
- Ses quatre arbres sont exposés en visibilité interne (`Engine/SyncEngine.cs:190-193`) : un test peut en vérifier le contenu après chaque cycle.
- L'adaptateur est paramétré par les deux ports (système de fichiers, flux d'événements) : le même code peut tourner contre un système de fichiers simulé pour les deux réplicas.
- Horloge injectée dans les limiteurs et ordonnanceurs (`DriveShared/RateLimiter.cs:12`, `Shared/IntermittentTransactedScheduler.cs:20`) : temps déterministe.
- Les arbres lèvent des exceptions sur tout état impossible (parent absent, cycle, doublon, combinaison de statuts invalide) : ce sont des oracles naturels pour des tests aléatoires.

**Idées réutilisables [Analyse]** :

1. **Test aléatoire à modèle** : deux systèmes de fichiers en mémoire, un générateur d'opérations des deux côtés (y compris sur les mêmes nœuds), des cycles jusqu'au repos, puis des invariants — convergence des deux arbres, aucun contenu perdu sans suppression explicite non contredite, un cycle de plus ne fait rien.
2. **Injection de crash** entre chaque étape : jeter l'état mémoire, recharger depuis la base, continuer, revérifier les invariants.
3. **Injection de pannes** dans les adaptateurs : chaque code de résultat (§1.2), à chaque opération.
4. **Table de scénarios** : un test nommé par type de conflit du §5.
5. **Propriétés** sur l'algèbre des statuts (création puis suppression = neutre, etc.).

---

## 10. À retenir pour un moteur Rust plus simple

### 10.1 Les dix décisions de conception les plus importantes

| # | Décision | Piège évité |
|---|---|---|
| 1 | **Moteur pur, sur identifiants internes, sans chemin ni E/S** ; la plateforme derrière deux ports (système de fichiers, flux d'événements). | Un état indexé par chemin se casse à chaque renommage de dossier ; un moteur mêlé d'E/S est intestable. |
| 2 | **Identité stable par nœud des deux côtés + table de correspondance** ; nœuds retrouvés par identifiant, ouverts par chemin puis vérifiés ; heuristique d'enregistrement par remplacement. | Renommages vus comme suppression + création : perte de l'historique des révisions, retéléchargements, faux conflits. |
| 3 | **Trois états persistés (synchronisé, écart local, écart distant) et un plan jetable**, recalculé à chaque cycle ; écarts nets, pas de journal. | Rejouer un journal contenant des états intermédiaires ; plan périmé après un crash. |
| 4 | **Version de contenu abstraite**, décidée par l'adaptateur, recopiée à l'identique sur la destination ; écho de ses propres écritures neutralisé. | Boucles de synchronisation (son propre téléchargement pris pour une édition locale) ; comparaisons fragiles de dates dans le moteur. |
| 5 | **Événements = indices, énumération = vérité** : drapeaux douteux par nœud, réénumération ciblée, rescan complet au démarrage et après tout débordement. | Faire confiance à un flux qui perd, réordonne ou fusionne des événements. |
| 6 | **Suppression déduite prudemment** : « perdu » d'abord, « supprimé » seulement après énumération complète ; jamais sur erreur ; identité de la racine vérifiée ; corbeille des deux côtés. | Suppression massive quand un volume est démonté, qu'un scan est incomplet ou qu'un déplacement est vu comme un départ. |
| 7 | **Vérifier avant d'agir** : chaque opération porte l'état attendu ; refus typé (nœud, branche, destination douteux, nom pris, hors-ligne) ; le refus marque le nœud à relire ; refus aussi quand l'adaptateur sait des choses que le moteur ignore encore. | Écraser un fichier modifié entre la décision et l'exécution. |
| 8 | **Écritures atomiques et sauvegarde par renommage** : temporaire caché dans le même dossier, vérifications, renommage ; l'original en conflit est renommé, jamais écrasé. | Fichiers partiels visibles, perte de la version locale lors d'un conflit d'édition. |
| 9 | **Politique de conflits fixe : le distant gagne, le perdant est conservé** ; une édition ou un déplacement bat toujours une suppression ; pseudo-conflits absorbés sans bruit. | Décisions interactives impossibles pour un démon ; copies de conflit inutiles quand les deux côtés ont fait la même chose. |
| 10 | **Ordre par parcours d'arbre en deux passes, élagage sur échec, backoff par nœud** ; durabilité « effet de bord → miroir → moteur » avec ré-exécution idempotente ; état mémoire tenu pour corrompu après un rollback. | Graphe de dépendances global, blocage de tout le plan par un fichier verrouillé, doublons ou pertes après crash. |

### 10.2 Ce qui n'existe que pour les fichiers à la demande ou le multi-racines

À ignorer pour un client à un seul dossier racine sans placeholders :

**Fichiers à la demande (placeholders Windows)**

- `Adapter/OnDemandHydration/` en entier, `IFileHydrationDemandHandler`, `MetadataOnlySourceRevision`, `GetMetadataOnlyRevisionAsync`, `HydrateFileAsync`, `SetInSyncState`, la propriété `ImmediateHydrationRequired`.
- `StateMaintenanceTree`, `Adapter/SyncStateMaintenance/` (`SyncedStateHandler`, `FileSyncStateHandler`, `StateMaintenanceTreeHandler`), les drapeaux `Synced`, `StateUpdatePending`, `HydrationPending` — ce dernier groupe n'est actif que pour une racine à la demande (`Adapter/Shared/SyncStateMaintenanceExtensions.cs:14-19`).
- La file `LocalSyncedUpdates` du moteur et son alimentation (`Engine/Shared/Trees/Changes/DetectedTreeChangesExtensions.cs:11-27`). L'idée d'un flux « ce nœud est redevenu synchronisé » pourrait toutefois servir à un `filestatus` ou à des emblèmes. **[Analyse]**
- `PlaceholderState`, `Windows/FileSystem/Client/CloudFiles/`, `OnDemandHydrationFileSystemClient`, `Windows/FileSystem/OnDemand/`, l'étape d'« optimisation du stockage ».
- `PseudoUpdateTrigger` (forcer une réédition fictive).

**Plusieurs racines, plusieurs volumes, partages**

- Le niveau « racines de synchronisation » des arbres, `RootInfo`, portées d'événements et de déplacement, le volume dans l'identité externe, la migration de racine.
- `Adapter/NodeCopying/`, la table `NodeLinks`, les drapeaux `DirtyCopiedFrom`/`DirtyCopiedTo`, `CopySourceRevisionProvider`.
- Clients répartiteurs et agrégateurs, racines virtuelles pour fichiers partagés isolés, décorateurs lecture seule et protection par permissions NTFS, toute la machinerie de configuration et de démontage des correspondances.

**Hors sujet**

- Photos, albums, vignettes, extraction de métadonnées, télémétrie, migration des événements par partage vers les événements par volume.
- `Agent/Health/FileConsistency/` : vérificateur de cohérence activé à distance et limité aux installations antérieures à une date (`Agent/Health/FileConsistency/FileConsistencyGuardApplicabilityVerifier.cs:76-92`, `config.json:63`). **[Supposé]** Outil de réparation consécutif à un incident passé.

**À garder malgré les apparences** : l'indicateur `Backup` des opérations et le décorateur de sauvegarde — c'est la copie de conflit d'édition, pas une fonction des placeholders.

### 10.3 Simplifications et écarts à envisager [Analyse]

Rien dans cette section ne vient du code étudié.

1. **Une seule base, une seule transaction par étape.** Les trois bases et les files inter-composants existent parce que trois composants ont chacun leur ordonnanceur. Un démon mono-racine peut garder le principe (écrire le fait et le curseur ensemble) dans une seule base SQLite.
2. **Réconciliation comme fonction pure** `(état synchronisé, écart local, écart distant) → plan`, synchrone et déterministe ; l'asynchrone confiné aux adaptateurs. Le moteur Windows a déjà cette forme, masquée par les mutations d'arbres.
3. **Statuts par type somme plutôt que par drapeaux.** L'algèbre de `UpdateStatus` lève des exceptions sur les combinaisons invalides ; une énumération à trois cas (créé, supprimé, modifié avec trois booléens édité/renommé/déplacé) rend ces états impossibles à construire.
4. **Types dédiés** pour l'identifiant de nœud, l'identité locale, l'identifiant de lien distant, la version de contenu : le code Windows utilise le même entier pour les quatre premiers niveaux et s'appuie sur des conventions (`Id` contre `AltId`).
5. **Fusion initiale par empreinte.** Le client Windows contourne le problème en refusant deux côtés non vides (§3.9). Un client Linux rencontrera ce cas (réinstallation, base d'état perdue). Étendre le pseudo-conflit création/création aux fichiers de même nom **et de même contenu** (taille puis empreinte, quand le distant la fournit) évite de dupliquer tout l'arbre.
6. **Synchronisation sélective.** Ne pas la réaliser par le filtre d'exclusion : un élément connu qui devient ignoré est supprimé de l'autre côté (§3.8). Il faut un état explicite « exclu » que le moteur ne traduit pas en suppression.
7. **Casse.** La comparaison insensible à la casse est un choix Windows. Sur un système de fichiers Linux sensible à la casse, une comparaison exacte évite de renommer à distance des fichiers légitimes.
8. **Garde-fou de suppression massive.** Le client Windows n'en a pas au-delà de la corbeille. Un seuil avec mise en pause et message dans `status` est peu coûteux à ajouter au moment où l'adaptateur prononce les suppressions.
9. **Nettoyage des temporaires orphelins** au démarrage : leur motif de nom les rend reconnaissables.

---

## Incertitudes

1. **Date du commit** non revérifiée (seul le hash l'a été).
2. **Aucune exécution.** Tout ce qui est marqué [Déduit] repose sur la lecture croisée de plusieurs fichiers ; les enchaînements subtils (fenêtres de crash du §7.8, sort de la copie « Edit conflict », restauration récursive d'un dossier, gagnant d'un cycle de déplacements) n'ont pas été observés.
3. **Tests invisibles.** L'existence d'un banc de tests aléatoires est déduite d'un nom d'assemblage ; sa méthode et ses invariants sont inconnus.
4. **Origine théorique.** La taxonomie (pseudo-conflits, conflits « source », « destination », « cycle », « parent supprimé », arbres de mises à jour) ressemble fortement à celle de l'algorithme Syncpal (thèse de Marius Shekow). **[Supposé]** : aucune référence bibliographique dans le dépôt (recherche sans résultat) ; je cite de mémoire, à vérifier avant de s'y fier.
5. **Rôle exact du drapeau `Restore`** et de la branche « nœud supprimé restauré » de `ModelMergePipeline.cs:67-77`, qui me paraît inatteignable telle qu'écrite ; je n'ai tracé `Restore` que pour `MoveDelete`, `EditDelete`, `EditParentDelete` et la réparation au démarrage.
6. **Raison du retrait puis de la réinsertion des mises à jour locales** pendant la réconciliation (§4.2) : non documentée.
7. **Comportement du SDK** (hors dépôt) : reprise par blocs, brouillons de révision, contrôle de concurrence côté serveur à la validation d'une révision. La note ne couvre que ce que ce dépôt lui demande.
8. **Premier démarrage côté distant** : l'enchaînement « ancre absente → rafraîchissement → `Skipped` → énumération » est lu dans `VolumeEventClient.cs`, mais l'ordre réel par rapport à la création des racines n'a pas été tracé.
9. **Nettoyage des fichiers temporaires orphelins** et **reprise d'un transfert interrompu** : non trouvés, ce qui ne prouve pas leur absence ailleurs (application, SDK).
10. **Types `BulkDeletion*`** : présents mais inutilisés dans ce commit ; fonction en préparation ou retirée, je ne sais pas.
11. **Réglages SQLite** : absence de `PRAGMA` constatée par recherche ; les valeurs par défaut effectives de la bibliothèque n'ont pas été vérifiées.
12. **Transpositions Linux** ([Analyse]) : recyclage des inodes, inotify, sensibilité à la casse — à valider par les notes dédiées et par des essais.
