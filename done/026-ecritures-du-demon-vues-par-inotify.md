# 026 — Les écritures locales du démon ne doivent pas se relire comme des changements

Depends on: 023

Ajouté le 01/12/2026 au ticket 023, après l'essai réel du démon (vu aussi contre le faux serveur).

## Constat

Quand une exécution écrit dans le dossier local (téléchargement publié depuis `.pdrive/tmp`,
déplacement local, mise à la corbeille XDG, dossier créé), inotify rapporte ces écritures au fil
de contrôle comme n'importe quel changement de l'utilisateur. Conséquences mesurées
(`crates/pdrive/tests/live_daemon.rs`, étape 7) :

- `pdrive status` passe de `Up to date` à `Syncing N files` pendant ~3 s (2 s de calme, puis une
  exécution) alors que rien n'est à faire ; le module de barre clignote de même ;
- une exécution de plus, qui ne trouve rien : 2 requêtes à Proton (page d'événements, relecture de
  la racine) après chaque groupe d'écritures locales.

Sans danger pour les données (l'exécution suivante compare au scan, rien n'est déduit des
événements inotify), mais du bruit pour Louis et des requêtes pour rien.

## Pistes (à trancher)

1. Le contrôle retient, pour chaque effet local d'une exécution, le chemin et l'identité écrite
   (`dev`/`ino`, taille, `mtime`) ; un événement inotify qui arrive ensuite sur ce chemin n'est
   « remarqué » que si `statx` montre autre chose. Ne jamais ignorer un chemin sans ce contrôle :
   l'utilisateur peut éditer le fichier juste après son téléchargement.
2. Ou : une exécution déclenchée seulement par des chemins locaux commence par le scan et ne va
   chez Proton que si le scan diffère de `synced` (plan local seul). Plus simple pour les
   requêtes, ne règle pas le `Syncing` transitoire.

## Critères d'acceptation

- Contre le faux serveur : après un téléchargement, aucune exécution de plus et aucun `Syncing`
  publié ; une édition faite juste après le téléchargement reste envoyée (test de course).
- `./gate.sh` vert. Pas d'essai réel nécessaire (le compte de requêtes se vérifie contre le faux).

## Notes d'implémentation

Fait (piste 1, avec la base `synced` pour mémoire de « l'identité écrite ») :

- `daemon/echo.rs` : fonction pure `seen(racine, enregistré, trouvé) -> Seen::{AsSynced, Changed}`.
  Un chemin rapporté par inotify n'est ignoré que si, composant par composant depuis la racine,
  le disque est exactement ce que `synced` enregistre : même dossier (identité), même fichier
  (identité, taille, `mtime` à la nanoseconde, un seul lien), ou rien là où aucune ligne
  n'existe ; et la racine est celle de la garde. Tout le reste est un changement, comme avant.
- `StateDb::recorded_along` (côté local des lignes `synced` le long du chemin, jusqu'à la
  première absente) et `scan::look_along` (chaque composant par descripteur, `O_NOFOLLOW`,
  classé comme le scan : lien, autre système de fichiers → `Other`) ; le fil de contrôle les
  appelle dans `handle` à la réception de `WatchSignal::Changed`, après la lecture de
  l'événement. Un lot entièrement ignoré : ni `noticed` (donc pas de `Syncing`), ni
  `local_changes` (donc pas d'exécution), une ligne `<7>N local event(s) showed only pdrive's
  own writes`.
- Erreur de base ou de disque, `.pdrive/`, nom non synchronisable, fichier mis de côté
  (`SetAside`), fichier à liens multiples : changement (la prudence d'avant).

Choix :

- Comparer à `synced` plutôt que tenir une liste des effets récents de l'exécution : l'état
  enregistré par l'exécution est déjà « l'identité écrite » (relevée sur le fichier temporaire
  avant publication, donc une édition après publication en diffère), il n'y a ni délai
  d'expiration à choisir ni effet oublié (corbeille, conflit), et le critère est celui du moteur
  (§ 6.2), en plus strict. Conséquence voulue : une édition de l'utilisateur déjà envoyée par
  l'exécution pendant laquelle son événement attendait ne relance plus d'exécution non plus.
- Piste 2 (scan d'abord, Proton seulement si le scan diffère) écartée : ne réglait pas le
  `Syncing` transitoire.
- `prepare` (et non `prepare_cached`) : le cache d'instructions de rusqlite n'est pas activé, et
  une préparation par chemin rapporté ne justifie pas une fonctionnalité de plus.

Tests :

- `daemon.rs::pdrives_own_local_writes_make_no_run_and_no_syncing` (faux serveur, `--stats`) :
  dossier créé + téléchargement, nouvelle version, déplacement local dans un dossier créé, dossier
  mis à la corbeille XDG ; après l'exécution de chaque effet : exactement une exécution, aucun
  `Status: Syncing`, la ligne « own writes » présente (les événements sont bien revenus), au plus
  une requête par sondage pendant 10 sondages. Échouait avant le correctif (`Syncing 1 file`
  puis une exécution de plus, 2 requêtes).
- `daemon.rs::an_edit_right_after_a_download_is_still_uploaded` : cinq tours, édition de **même
  taille** 0, 0, 30, 150 et 600 ms après l'apparition du fichier téléchargé ; chaque édition
  arrive dans Proton Drive, aucune copie de conflit, arbres égaux.
- `echo.rs` (5 tests unitaires de la comparaison), `scan.rs::a_path_is_looked_at_…` (lien non
  suivi, absent, fichier au milieu, liens multiples), `state.rs::the_local_side_is_read_along_…`.

Limites :

- Une édition qui garde la taille **et** le `mtime` à la nanoseconde (remise à l'heure délibérée)
  n'est pas vue : c'est déjà la limite du moteur (§ 6.2), pas une nouvelle.
- `live_daemon.rs` tolère toujours un `Syncing` pendant que l'exécution d'une étape finit ; son
  commentaire est mis à jour, l'essai réel n'est pas rejoué (le ticket ne le demande pas : compte
  de requêtes vérifié contre le faux). Ticket 024 mis à jour (la limite n'est plus à documenter).
