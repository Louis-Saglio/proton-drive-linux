# 019 — Synchronisation sélective : `pdrive exclude add|remove|list`

Depends on: 018

## Objectif

Exclure des dossiers à la Dropbox : un dossier exclu reste dans le nuage et quitte le disque ; une
exclusion ne produit jamais de suppression distante.

## Contexte

- `ARCHITECTURE.md` § 6.5.
- Note 12 § 4.1 (B197 : ajouter un motif d'exclusion mettait la copie distante à la corbeille).
- Note 09 § 7 (sorties de `dropbox exclude`).

## Travail

1. Table `exclusion`, états `RemovingLocal` → `Active` ; reprise après crash entre les étapes.
2. `exclude add` : refus si le sous-arbre local n'est pas entièrement synchronisé (message clair) ;
   sinon transaction (exclusion + oubli des lignes `synced` du sous-arbre), puis dossier local vers la
   corbeille XDG.
3. Nœuds exclus : ni scannés, ni téléchargés, événements ignorés ; dossier local recréé sous un nom
   exclu → « selective sync conflict », ni envoyé ni supprimé.
4. `exclude remove` : téléchargement du sous-arbre, fusion si un dossier local de même nom existe.
5. Sorties : `Excluded:` + chemins triés, `No directories are being excluded.`,
   `No longer excluded:` ; chemins relatifs à la racine, dossiers uniquement.

## Critères d'acceptation

- Tests : add/list/remove ; add sur un sous-arbre avec un fichier non envoyé → refus, rien
  supprimé ; crash entre les deux étapes de add → reprise ; propriété (générateurs du ticket 011
  étendus) : aucune séquence d'exclusions et de changements ne produit de mise à la corbeille
  distante dans un sous-arbre exclu.
- `filestatus` d'un chemin exclu → `excluded`. `./gate.sh` vert.

## Fichiers concernés

`crates/engine/src/`, `crates/pdrive/src/{sync/,cli.rs,ipc.rs,state.rs}`.

## Hérité du ticket 018

- `filestatus` est décidé par `pdrive_engine::status::file_status` sur des `PathFacts` ;
  aujourd'hui seul `.pdrive` à la racine donne `Place::Reserved` → `excluded`
  (`daemon/serve.rs::place_of`). Une exclusion active doit y conduire aussi (un chemin sous un
  dossier exclu), et `FileStatus::Excluded` existe déjà. L'instantané (`serve::Snapshot`) est le
  lieu des exclusions si `filestatus` doit les voir sans lire la base ; sinon `StateReader` (lecture
  seule) peut lire la table `exclusion`.
- `exclude add|remove` passeront par le socket comme `reset` : drapeau `hold` puis message au
  contrôle, servi avant toute exécution (`Control::hold_while_paused`), réponse au client une fois
  fait ; démon arrêté : directement sur la base (voir `cli::reset`).

## Notes d'implémentation

Fait :

- **Moteur** (`crates/engine/src/exclusion.rs`, `delta.rs`, `reconcile.rs`, `status.rs`) :
  `Exclusions` (liens exclus) passé à `pair` et `reconcile`. Un nœud distant exclu ou sous un
  dossier exclu (`Anchoring::Excluded`) n'est apparié à rien, reste gelé et tient sa place : jamais
  téléchargé ni touché, et un dossier qui le contient n'est jamais mis à la corbeille Proton
  (`DeletionBlocked`). Un nœud synchronisé déplacé dans un dossier exclu par un autre client
  quitte la synchronisation (`DeletionProof::Excluded` : copie locale à la corbeille XDG si
  inchangée, sinon l'édition est renvoyée), sauf si ce qu'il est devenu ne se sait pas (nom
  indéchiffrable ou inapplicable : gelé et signalé, copie locale gardée). Une entrée locale à la
  place d'un dossier exclu : `SelectiveSyncConflict`, gelée, ni envoyée ni supprimée. Décisions
  pures `excludable` (ce que peut faire `exclude add`, refus détaillés `Pending`) et `removal` (ce
  qui reste d'une exclusion arrêtée à mi-chemin), `remote_path` (chemin actuel d'un dossier
  exclu), `Place::Excluded` pour `filestatus`.
- **Base** : schéma 6, table `exclusion` (`link_id`, `path`, `stage` `removing_local`/`active`),
  cause d'audit `excluded` ; `reset` garde les exclusions.
- **Orchestrateur** (`crates/pdrive/src/sync/exclusion.rs`) : `add` en deux étapes durables
  (exclusion `removing_local` ; puis dossier local à la corbeille XDG, revérifié contenu compris,
  et une transaction qui oublie les lignes, active l'exclusion et écrit l'audit), `remove`,
  `list`, `resume` (à la fin de `recover`) ; `sync_once` passe les exclusions actives au moteur ;
  une copie locale mise à la corbeille parce que son nœud est entré dans un dossier exclu a son
  propre message (`moved in Proton Drive into a folder excluded from the sync, where it stays`) et
  la cause d'audit `excluded`.
- **IPC, démon, CLI** (`ipc.rs`, `daemon/{mod,serve}.rs`, `exclude.rs`, `cli.rs`, `lib.rs`) :
  `pdrive exclude [list]|add|remove <dossier…>` ; requêtes `exclude_list` (servie depuis
  l'instantané), `exclude_add`, `exclude_remove` (drapeau `hold` puis contrôle, comme `reset`) ;
  démon arrêté : directement sur la base. Sorties à la Dropbox (`Excluded:`, `No directories are
  being excluded.`, `No longer excluded:`), chemins relatifs à la racine, refus sur la sortie
  d'erreur et code 1. `filestatus` d'un dossier exclu ou d'un chemin dessous : `excluded`.
- **Tests** : 22 scénarios du moteur (`crates/engine/tests/exclusion.rs`) ; une troisième
  propriété à graine (`exclusions_never_touch_an_excluded_folder_and_lose_nothing`, générateurs du
  ticket 011 étendus de `Exclude`, `Include`, `LocalAtExcluded`) : aucun plan n'agit sur un nœud
  exclu visible, chacun est encore dans Proton Drive après chaque cycle (ni lui ni un dossier
  au-dessus n'a été mis à la corbeille), et au repos les deux côtés sont égaux hors exclusions et
  rapports ; 11 tests de l'orchestrateur (`crates/pdrive/tests/exclude.rs` : add/list/remove,
  refus d'un dossier avec un fichier non envoyé sans rien enlever, arrêt avant la corbeille, après
  la corbeille, après la transaction, arrêt puis changement → abandon, dossier seulement distant,
  conflit de synchronisation sélective puis fusion, fichier déplacé dans un dossier exclu puis
  revenu à l'inclusion, `reset`) ; 2 scénarios bout en bout du binaire (`tests/cli_status.rs` :
  démon en marche — refus en pause, exclusion, `filestatus`, changements distants ignorés,
  conflit, inclusion et fusion, rien à la corbeille Proton ; démon arrêté — refus d'un fichier et
  d'un chemin hors du dossier, `sync --once` ne touche à rien, inclusion) ; essai réel
  `tests/live_exclude.rs`, dont la répétition contre le faux serveur est dans la gate. Gate :
  1 024 cas par propriété ; campagnes longues en release après les corrections ci-dessous, vertes :
  graine 19 × 30 000 cas et graine 2019 × 60 000 cas, les trois propriétés
  (`cargo --config 'env.PROPTEST_CASES="60000"' --config 'env.PROPTEST_RNG_SEED="2019"' test
  --release -p pdrive-engine --test properties`).

Choix :

- **Par lien, pas par chemin** : l'exclusion suit le dossier déplacé par un autre client et
  survit à corbeille + restauration ; le chemin enregistré ne sert qu'à l'affichage quand le miroir
  ne place plus le dossier.
- **Ordre des étapes inversé** par rapport au plan d'ARCHITECTURE (qui oubliait les lignes dès la
  première transaction) : les lignes `synced` sont gardées jusqu'à ce que la copie locale soit à la
  corbeille. Une reprise sait ainsi revérifier la copie locale, et un abandon (copie changée
  entre-temps, corbeille refusée) laisse la synchronisation exactement comme avant ; le moteur ne
  voit une exclusion qu'active. ARCHITECTURE § 6.5 est réécrit en conséquence.
- **Le miroir suit aussi les dossiers exclus** (rafraîchissement inchangé) : les « événements
  ignorés » le sont par le moteur. `exclude remove` est ainsi immédiat ; le coût est à mesurer au
  ticket 022 (noté dans ce ticket).
- **Refus strict** : tout changement local pas encore propagé, tout ce que pdrive ne synchronise
  pas (lien, nom non UTF-8, dossier illisible), tout nœud dessous que pdrive ne peut pas vérifier
  dans Proton Drive, un dossier (ou un ancêtre) déplacé d'un côté et pas encore synchronisé : la
  copie locale ne quitte le disque que si Proton Drive a la même. Une modification distante pas
  encore téléchargée n'empêche pas (la version la plus récente est dans le nuage).
- Un dossier déjà exclu (ou dessous) n'est pas une erreur (`AlreadyExcluded`, la liste est
  imprimée) ; les exclusions imbriquées sont gardées telles quelles.
- Un dossier local de même nom qu'un dossier exclu est gelé et signalé (pas renommé comme le fait
  Maestral) : rien n'y est touché, `exclude remove` le fusionne.
- Démon : `exclude add|remove` ouvre un `DiskFs` pour l'occasion et fait d'abord la reprise de
  démarrage si elle n'est pas faite ; sans démon, la CLI ne fait que la reprise des exclusions (le
  reste du journal revient à la prochaine synchronisation, qui hache ce qu'il a touché).

Défauts trouvés et corrigés en cours de route :

1. **Par la répétition de l'essai réel** (contre le faux serveur) : un fichier déplacé par un autre
   client dans un dossier exclu partait du disque, puis ne revenait jamais à l'inclusion : la
   transaction qui oublie une ligne `synced` effaçait aussi la ligne du miroir de son nœud, encore
   actif. Seuls les verdicts partent désormais avec une ligne oubliée (et ce que pdrive met
   lui-même à la corbeille Proton). Test en mémoire ajouté, qui échoue sans la correction.
2. **Par une campagne longue de la propriété** (graine 19, 30 000 cas, release) : un dossier
   synchronisé déplacé par un autre client et désigné par son nouveau chemin était pris pour un
   dossier « seulement dans Proton Drive » et exclu sans les vérifications de sa copie locale.
   Désormais refusé (`changed in Proton Drive`), comme un dossier distant qui contient un nœud
   synchronisé ; de même un dossier dont un ancêtre a bougé d'un côté.
3. **Même campagne** : un nœud synchronisé au nom indéchiffrable sous un dossier exclu quittait le
   disque ; il reste gelé (sa copie locale est peut-être la seule lisible, B212) et signalé sur sa
   ligne ; `exclude add` d'un dossier qui en contient un est refusé (`cannot be checked in Proton
   Drive`).
4. Le message `Moved to the trash: x (deleted in Proton Drive)` était faux pour un nœud entré dans
   un dossier exclu : message et cause d'audit propres.
5. Dans le harnais : l'invariant « rien au-dessus d'un dossier exclu n'est mis à la corbeille »
   jugeait sur l'état d'avant le plan, alors que le moteur peut légitimement déplacer d'abord le
   dossier exclu hors d'un dossier puis mettre ce dernier à la corbeille (l'action dépend du
   déplacement) : il vérifie maintenant, après chaque cycle, que chaque nœud exclu visible est
   encore dans Proton Drive. Mutants vérifiés : exclusion ignorée par l'appariement, dossier exclu
   qui ne bloque pas la corbeille de son parent (propriété) ; conflit de synchronisation sélective
   non gelé (scénarios) ; reprise au démarrage absente, ligne du miroir effacée (tests de
   l'orchestrateur).

Limites connues (aussi dans ARCHITECTURE § 6.5) :

- Le scan parcourt une entrée en conflit de synchronisation sélective (sans la synchroniser), et
  le miroir suit les sous-arbres exclus (coût à mesurer, ticket 022).
- Un dossier exclu dont un ancêtre manque au miroir sans preuve est vu orphelin (gelé, jamais
  supprimé) : sa place locale n'est plus réservée le temps que le miroir le retrouve ; un dossier
  local créé là serait envoyé puis refusé par Proton (2500), ce qui replanifie.
- Exclure pendant qu'un ancêtre est déplacé d'un côté demande d'attendre la synchronisation (refus
  explicite).
- Écart aux interdits, à signaler : un script d'édition (texte, aucun secret) a été écrit par
  erreur dans `/tmp/pdrive-edits/edit_props.py`, hors du dépôt ; sa suppression a été refusée par
  l'environnement. Tous les autres fichiers de travail sont dans `target/scratch/` (ignoré par
  git). À effacer : `rm -r /tmp/pdrive-edits`.

Essais réels (`tests/live_exclude.rs`, une fois, session importée, dossier
`/proton-drive-linux-tests/exclude-20261128T121343Z`, mis à la corbeille Proton à la fin) :
**réussis du premier coup**, 87 s, 0 rafraîchissement de session, aucune réponse inattendue.
Envoi de `keep.txt`, `big/x.txt`, `big/sub/y.txt` ; `exclude add big` refusé tant que
`big/pending.txt` n'était pas envoyé (rien d'enlevé), puis accepté : `big` dans la corbeille XDG
temporaire, `sync --once` « Up to date », `ls` distant intact ; `put` « ailleurs » de `big/z.txt` et
`other.txt` : seul `other.txt` téléchargé ; `mv` « ailleurs » de `keep.txt` dans `big` : `Moved to
the trash: keep.txt (moved in Proton Drive into a folder excluded from the sync, where it stays)`,
`ls` distant montre `keep.txt` dans `big` ; `exclude remove big` : `big` recréé et ses 5 fichiers
téléchargés, arbre local final exact. Coûts : 17 à 50 requêtes par exécution, 3 s d'attente de
relecture par exécution qui suit une écriture. L'essai a tourné avant les corrections 2 et 3 (cas
limites qu'il ne traverse pas) ; sa répétition contre le faux serveur, dans la gate, passe sur le
code final.
