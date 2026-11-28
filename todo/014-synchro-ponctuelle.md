# 014 — Synchronisation ponctuelle (`pdrive init`, `pdrive sync --once`)

Depends on: 008, 011, 013

## Objectif

Premier produit utilisable : `pdrive sync --once` fait converger le dossier local et le dossier
distant configuré, dans les deux sens, avec conflits, corbeilles, garde-fous et reprise après crash.

## Contexte

- `ARCHITECTURE.md` § 3 (ports), § 6, § 8, § 9, § 11 (`init`).
- Note 10 § 10.10 (invariants S3–S5, S11).
- Note 12 § 4.1–4.3.

## Travail

1. `pdrive init --local <dossier> [--remote </chemin>]` : enregistre la configuration (racine
   locale créée si absente, marqueur `.pdrive/root-id`, dossier distant résolu par `link_id`,
   `ClientUID` de ce poste).
2. Port `RemoteDrive` (dans `pdrive`) et son adaptateur sur `pdrive-proton` ; implémentation en
   mémoire pour les tests.
3. Miroir distant pour ce ticket : listing complet du dossier synchronisé (acceptable pour une
   commande ponctuelle) ; un nœud de `synced` absent du listing est **relu par ID** : corbeille
   explicite → preuve de suppression ; absent de la relecture → `Unknown` (aucune suppression dans
   ce ticket ; les absences confirmées arriveront avec les événements, 015).
4. Orchestrateur : observer → réconcilier → exécuter action par action avec préconditions, journal
   d'intentions (§ 9 : intention → effet → transaction qui met à jour `synced`/miroir et clôt
   l'intention), échecs par élément (`retry`), garde-fous (attente de confirmation, rien supprimé).
5. Reprise : au démarrage, intentions restantes → nœuds à revérifier, nettoyage de `.pdrive/tmp/`.
6. Injection de crash : l'orchestrateur testé avec `LocalFs` et `RemoteDrive` en mémoire, interrompu
   à chaque frontière (avant/après effet, avant/après transaction), rechargé depuis la base, relancé.

## Critères d'acceptation

- Scénarios de bout en bout (binaire + faux serveur + dossier temporaire) : premier envoi d'un arbre ;
  premier téléchargement d'un arbre ; fusion de deux arbres non vides (aucune suppression) ; édition
  locale ; édition distante ; conflit d'édition (copie créée et envoyée, nom distant conservé) ;
  renommage et déplacement de chaque côté ; suppression de chaque côté (corbeille Proton / XDG) ;
  édition contre suppression ; racine locale vidée → arrêt sans rien supprimer ; 100 suppressions
  locales → attente de confirmation.
- Propriété avec injection de crash : après reprise, mêmes invariants qu'au ticket 011 (convergence,
  aucune perte, pas de doublon).
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/src/{sync/,remote.rs,cli.rs,config.rs}`, `crates/pdrive/tests/sync_once.rs`.

## Hérité du ticket 008

- Le `ClientUID` n'est plus dans la configuration (`settings`) : il vit avec la session
  (`AuthenticatedClient::client_uid`, ARCHITECTURE § 4.2) ; ne pas en créer un second.
- Envoi d'une édition locale : `DriveClient::upload_revision(fichier, parent, synced.revision_id,
  …)`, avec la révision **de `synced`**, jamais celle d'un listing récent. Résultats à traduire en
  décisions : `RevisionChanged` → les deux côtés ont changé (conflit d'édition, ou pseudo-conflit
  si le SHA-1 distant égale le local, B298) ; `DraftByOtherClient` → réessayer plus tard
  (`retry`), rien d'autre ; `Changed` (déplacé, à la corbeille) → replanifier ;
  `CommitUnconfirmed` → relire au cycle suivant, jamais renvoyer à l'aveugle ; `UploadedRevision`
  → `synced` reçoit **ce qui a été envoyé** (`revision_id`, `sha1`, `size`), jamais une relecture
  (B250/B254).
- Création distante : `UploadError::DraftByOtherClient` (un autre client envoie le même nom) →
  réessayer plus tard ; `AlreadyExists` → fusion ou conflit selon § 6.4.

## Hérité du ticket 010

- Un cycle : `guards::check_roots` → observation (avec les hachages demandés au cycle précédent) →
  `reconcile` → `guards::hold_deletions(plan, synced, mode, autorisation)` → exécution **dans
  l'ordre**, en sautant toute action dont une dépendance (`depends_on`) a échoué ou a été retenue.
  Un plan avec des `hash_requests` : hacher, puis réconcilier à nouveau avant d'exécuter (les nœuds
  concernés sont absents du plan).
- `UploadRevision.expected_revision` est la révision de `synced`, ou la révision courante quand
  le moteur a prouvé (même SHA-1) qu'elle porte le contenu synchronisé — jamais une autre.
- `ConflictLabel` : nom d'hôte (`DeviceName`, ≤ 64 octets, sans `/`) et date-heure **locale**
  (`ConflictTime`) fournis par l'orchestrateur ; sans bibliothèque de dates : lire le fuseau
  (`/etc/localtime`, format TZif) ou écrire l'heure UTC — décision à prendre et noter ici.
- Lignes « mises de côté » et lignes à nom caché `.pdrive-swap-N-…` : états transitoires normaux
  de `synced`, que le cycle suivant résorbe ; ne pas les « réparer ».
- `ReportUnsyncable` alimente `status` / `filestatus` (« unsyncable », « deletion blocked »,
  « name taken ») ; `GuardedPlan::mass_deletion` alimente « N suppressions en attente ».
- Les suites d'interruption du moteur (`crates/engine/tests/interruptions.rs`) sont le modèle de
  l'injection de crash demandée ici : mêmes scénarios, avec la vraie base et les ports en mémoire.

## Hérité du ticket 012

- Base : `StateDb::open(&state::state_directory(XDG_STATE_HOME, HOME)?)` (à lire dans `main.rs`
  et à passer par `Environment`, comme les autres variables) ; `OpenStateError::Locked` → « another
  pdrive is already using … » ; `SchemaMismatch`/`Damaged`/`NotPdrive` → afficher l'erreur telle
  quelle et s'arrêter (jamais recréer).
- `pdrive init` : `local::scan::create_root_marker(racine)` puis `save_settings` avec l'identité
  de la racine (`dev`, `ino` lus après la création du marqueur), le marqueur, le volume, le partage,
  le lien et le chemin d'affichage du dossier distant, et le `DeviceName`.
- Observation locale : `scan(racine, &HashPolicy::new(&synced, &plan.hash_requests))` ;
  `ScanError::RootMissing` → `LocalRootState::Missing` pour `check_roots` ; sinon
  `LocalScan::root_state()`. `ScanError::KeptChanging` (des entrées bougeaient pendant chaque
  parcours) : ne rien faire ce cycle, réessayer plus tard (message « … kept changing … »), jamais
  une observation partielle. `LocalScan::hash_failures` : fichiers illisibles, à signaler.
- Miroir : `save_mirror_node` / `load_mirror`, puis `state::remote_observation(racine, &miroir)`.
  Un nœud relu par ID et trouvé à la corbeille reste dans le miroir avec
  `MirrorPresence::Gone(RemoteGone::Trashed)` tant qu'une ligne `synced` le nomme (c'est la preuve
  de suppression du moteur) ; sa ligne de miroir s'efface quand la ligne `synced` est oubliée.
- La table `retry` n'existe pas encore : l'ajouter (et incrémenter `SCHEMA_VERSION`).
