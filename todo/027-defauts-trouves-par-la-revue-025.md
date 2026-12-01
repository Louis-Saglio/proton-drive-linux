# 027 — Défauts trouvés par la revue du ticket 025, hors mise en conformité

Depends on: 025

Ajouté le 01/12/2026 au ticket 025. La revue en lecture seule de tout le code (un relecteur par
crate) a trouvé des défauts de correction dont le correctif touche le schéma de la base, le moteur
ou un comportement produit : trop risqués pour une refonte qui ne devait rien changer d'observable.
Ils sont rangés ici, du plus grave au moins grave. Chacun se prouve d'abord par un test qui échoue.

## Moteur (`pdrive-engine`)

1. **Restauration héritée perdue après une exécution interrompue** (revue E1, `reconcile.rs`
   ~1464-1494, `delta.rs` ~459-476 et ~538-539). L'héritage `RestoreCause::Inherited` ne vit que
   tant que le dossier parent est « à restaurer » dans le même plan. Si la restauration s'arrête
   (transfert en échec, arrêt) après que `CreateRemoteFolder`/`CreateLocalFolder` a réécrit la
   ligne du parent, l'enfant pas encore restauré change de sens au cycle suivant (lien distant
   encore `Trashed` → `Deleted(Remote)` ; absent d'un dossier local `Complete` →
   `AbsentFromCompleteFolder`), puis `Candidate` → `Gone` : mis à la corbeille au lieu d'être
   restauré. « Un déplacement bat une suppression » est violé ; rien n'est détruit (corbeille XDG
   ou Proton), mais l'utilisateur doit aller l'y chercher. `assert_nothing_lost`
   (`tests/common/mod.rs` ~1745) compte les deux corbeilles comme présentes : le critère des tests
   d'interruption doit refuser tout passage par une corbeille dans ces scénarios.
   Piste : généraliser « place vacante du fait de pdrive » (`LocalFileBinding::SetAside`) aux
   dossiers et au côté distant, marqué dans la transaction de la création qui restaure.
   Investigation du ticket 025 : voir « Reproduction » plus bas.
2. **Absence prouvée malgré un dossier illisible ailleurs** (revue E2, `delta.rs` ~459-470) : un
   fichier déplacé dans un dossier `Unknown` (illisible) est lu comme supprimé de son dossier
   `Complete` → `TrashRemote`. Piste : retenir les `TrashRemote` tant que l'observation contient un
   dossier `Unknown` (cause dédiée, montrée à l'utilisateur).
3. **Garage exécuté alors que la corbeille qu'il prépare est retenue** (revue E3, `guards.rs`
   ~225-238, `reconcile.rs` ~2399-2469) : en attente de confirmation, le dossier de l'utilisateur
   reste caché sous `.pdrive-swap-N-…`. Retenir aussi le garage, avec la même cause.
4. **Appariement de dossiers par la place sans preuve** (revue E5, `delta.rs` ~342-349) : même
   mécanique que 1 ; à régler avec lui.
5. **Lien qui passerait de fichier à dossier** inséré `Folder(Complete)` sans listing (revue E6,
   `remote_decision.rs` ~633). Inatteignable si Proton ne change jamais le type d'un lien ; le
   traiter comme un nouveau nœud (`Unknown` + `Deep`).

## `pdrive` (disque)

6. **Remplacement : l'ancienne version supprimée sur la seule signature** (ARCHITECTURE § 8.2) :
   une édition qui garde la taille et remet le `mtime` d'origine (`cp -p`, `touch -r`) serait
   supprimée définitivement. Durcissement proposé : comparer le SHA-1 de la version sortie avec
   celui de la ligne avant l'`unlink`. Décision produit (coût d'un hachage à chaque
   remplacement) : à trancher avec Louis.
7. **Surveillance perdue sans le dire** (revue B6, `local/watch.rs` ~109-134) : un `add_watch`
   refusé pour une autre raison que la limite (EACCES, ENOMEM) laisse un dossier non surveillé
   avec une couverture `Complete` ; après un `chmod +r`, il n'est jamais resurveillé. Ses
   changements ne sont vus qu'au rescan de 6 h.
7 bis. **Échec signalé pour un effet qui a eu lieu** (revues B2, B4, B11, `local/fs.rs`) : après
   l'échange `RENAME_EXCHANGE` de `replace`, un `fsync` ou un `statx` raté rend
   `ReplaceError::Io` alors que le téléchargement est en place, et l'ancienne version (peut-être
   éditée) reste dans `.pdrive/tmp/swap-*` jusqu'au prochain démarrage, sans
   `LeftInTemporaries` ; même chose pour `publish_new`/`PartFile::publish` (un `pdrive get` relancé
   se voit refuser « target exists ») ; et `let _ = remove_temporary(&swap)` après un échange raté
   laisse le téléchargement dans `swap-*`, que le nettoyage du démarrage envoie dans la corbeille
   XDG. Passé le renommage, ne plus rendre `Err` : la durabilité ratée devient un avertissement.
   Le test demande un double capable de faire échouer `fsync`/`statx` après coup.
7 ter. **Message faux** (revue B5) : une version sortie *inchangée* dont la suppression échoue
   donne `PreviousVersion::LeftInTemporaries`, lu « the version edited during its download… could
   not be kept ». Variante distincte.
7 quater. **Lecture du disque en échec prise pour un fichier qui change** (revue B9,
   `remote/proton.rs` ~604, ~669-673) : `AbortCause::Read` (un vrai EIO) devient `SourceChanged`,
   donc une replanification, puis « KeptChanging » après trois essais. Ne classer `SourceChanged`
   que la lecture déchirée de `DiskSource`.
8. **Arbre de plus de 64 dossiers non encore déverrouillés** (revue B8, `remote/proton.rs`
   ~220-248) : tout est classé hors de la racine à chaque appel. Déverrouiller par tranches.

8 bis. **`pdrive login` refusé pendant que le démon déconnecté interroge le trousseau** (revue
   A6, `daemon/mod.rs` ~376-386, `login.rs` ~109) : le démon tient `session.lock` le temps d'un
   aller-retour D-Bus (jusqu'à 10 s) à chaque nouvel essai ; un `pdrive login` lancé à ce moment
   lit « another pdrive process (the daemon?) is using the session; stop it first », conseil faux
   puisque le démon attend justement ce login. Réessayer `acquire` sur `Busy` une quinzaine de
   secondes.

## `pdrive-proton`

9. **Manifeste signé par une ancienne clé d'adresse** (revue P2, `drive/download.rs` ~287-299 et
   ~594-598, `account.rs` ~550-555) : seules les clés d'adresse actives et déverrouillées servent à
   vérifier ; un fichier signé par une clé inactive (après une réinitialisation du mot de passe) ne
   se télécharge jamais. Garder les parties publiques de toutes les clés d'adresse.
10. **Deux définitions du brouillon** (revue P4/P5, `drive.rs`, `drive/upload.rs`) : un fichier
    sans révision active est un brouillon pour le listing, mais `delete_own_draft` et
    `read_back_commit` exigent `State` 0. Une seule fonction de classement `(NodeKind, NodeState)`
    décodée à la lecture, utilisée partout.
11. **401 du stockage pris pour une fin de session** (revue P1, `session.rs` ~767-803) : décision
    documentée (les en-têtes de session accompagnent les blocs, comme les clients Go), jamais
    observée en réel. Si un essai réel montre un 401 du stockage, ne plus marquer la session
    `Expired` sur un 401 venu du stockage.
12. **Clé primaire d'adresse** (revue P23, `account.rs` ~285-296) : « la première active » ;
    go-proton-api lit le champ `Primary`. Le lire et le préférer.

13. **Secrets du fichier de session gardés en mémoire sans effacement** (revue P3,
    `session.rs` ~302-303, ~392-393, ~481-499) : `FileSessionStore.document` garde jetons et mot
    de passe de clés (base64) dans un `serde_json::Map` jamais effacé, cloné à chaque `save`.
    Retirer les champs secrets après lecture et ne les remettre que dans la copie sérialisée,
    effacée après écriture. Laissé hors du ticket 025 pour ne pas toucher à la réécriture de
    `live-session.json` dans une refonte ; à faire avec ses tests de réécriture atomique.

## Reproduction (ticket 025)

Reproduits par des scénarios jetables du harnais du moteur (`crates/engine/tests`, ticket 011),
retirés ensuite pour garder la gate verte sans test ignoré. Tous partent de deux fichiers
synchronisés `docs/a.txt` et `docs/b.txt`, et font échouer le premier transfert.

- **1, corbeille distante** : déplacement local `docs` → `archive`, `docs` mis à la corbeille
  Proton. Premier plan : `mkdir-remote archive`, `upload archive/a.txt`, `upload archive/b.txt`.
  L'envoi de `a.txt` échoue : le plan suivant est `trash-local archive/a.txt`.
- **1, suppression locale** : `rm -rf docs` en local, `docs` renommé `docs2` sur Proton. Premier
  plan : `mkdir-local docs2`, `download docs2/a.txt`, `download docs2/b.txt`. Le téléchargement de
  `a.txt` échoue : le plan suivant est `trash-remote docs2/a.txt`.
- Dans les deux cas `assert_nothing_lost` passe, parce qu'il compte les corbeilles.
- Cause : `decide_liveness` ne laisse un enfant hériter d'une restauration (`Inherited`) que tant
  que le parent est restauré dans le même plan ; une fois sa ligne réécrite par la création du
  dossier, le parent paraît inchangé des deux côtés et l'enfant passe `Candidate` puis `Gone`.
- Piste : rendre durable la restauration en attente des enfants dans la transaction même qui
  réécrit la ligne du parent (l'action qui crée le dossier porte la liste des lignes qu'elle
  restaure ; l'exécuteur les marque « à restaurer côté X », comme `SetAside` en local, plus un
  équivalent distant) ; le delta les lit comme une place vacante du fait de pdrive, jamais comme
  une suppression.
- **2** : `docs/a.txt` et un dossier `locked` synchronisés ; `a.txt` déplacé dans `locked/`, puis
  `locked` rendu illisible. Plan : `trash-remote docs/a.txt` (plus le signalement de `locked`).
  Même chose avec un nouveau dossier local `private` : `mkdir-remote private`,
  `trash-remote docs/a.txt`. Piste : tant que l'observation contient un dossier illisible,
  l'absence ne prouve pas une suppression (le nœud attend en `Unknown`) ; coût : un dossier
  durablement illisible gèle les suppressions locales. Variante plus fine : garder la preuve tant
  que chaque dossier illisible a encore le mtime enregistré (y déplacer une entrée le change), ce
  qui demande les mtimes de dossiers dans le scan et dans `synced`.
