# Premier essai de `pdrive` sur ton compte

Pour Louis. Ce document te fait passer, seul et dans l'ordre, des opérations sans risque à l'usage
de tous les jours : connexion, lecture, un dossier de test, le démon, puis tout « Mes fichiers ».
Chaque étape dit quoi taper, ce que tu dois voir, et quoi faire si ce n'est pas le cas. Le détail
de chaque commande est dans le [guide d'utilisation](USER_GUIDE.md).

pdrive est une application tierce, non prise en charge par Proton.

Ce qui n'a jamais été essayé contre le vrai serveur : la connexion elle-même (`pdrive login` :
SRP, code TOTP, vérification humaine) et l'unité systemd. Tout le reste (lecture, envoi,
téléchargement, synchronisation, démon) a été essayé sur ton compte avec la session importée,
dans `proton-drive-linux-tests/` seulement (voir l'[annexe](#annexe--ce-qui-a-déjà-été-vérifié-sur-ton-compte)).

## Avant de commencer

- **Un moment calme, de jour**, une demi-heure, ton application TOTP à portée de main, un
  navigateur ouvert sur drive.proton.me.
- **Ta consigne vaut pour toi aussi** : ne répète pas une commande qui échoue en boucle. Sur une
  erreur que ce document ne prévoit pas, arrête-toi, note le message (il ne contient jamais de
  secret) dans un ticket de `todo/`, et reprends un autre jour.
- **Le filet** : `~/Backups/proton-drive/` est une copie complète de ton Drive au
  28/11. Ne la place jamais dans un dossier synchronisé, et ne synchronise jamais un dossier qui
  la contient.
- Rien n'est jamais supprimé définitivement par pdrive : une suppression va dans la corbeille de
  Proton Drive (d'où l'application web restaure), ou dans la corbeille de ton bureau (celle de
  Nautilus).

### Construire et installer

Depuis le dépôt :

```sh
cd ~/Work/proton-drive-linux
cargo install --path crates/pdrive --locked
pdrive --version
```

`cargo install` compile en mode optimisé (comme `cargo build --release`) et copie le binaire dans
`~/.cargo/bin/pdrive`. Tu dois voir `pdrive 0.1.0`. Si `pdrive` est introuvable, `~/.cargo/bin`
n'est pas dans ton `PATH` : tape `~/.cargo/bin/pdrive` à la place, ou ajoute-le au `PATH`.

### Où va quoi

| Quoi | Où |
| --- | --- |
| La session (jetons) et le mot de passe de clés | Ton trousseau (gnome-keyring), un élément `pdrive`. Jamais ton mot de passe. |
| La base d'état (ce qui est synchronisé, réglages) | `~/.local/state/pdrive/state.db` |
| Le verrou de session | `~/.local/state/pdrive/session.lock` (fichier vide, inoffensif) |
| Le socket du démon | `$XDG_RUNTIME_DIR/pdrive/control.sock` (`/run/user/1000/pdrive/`) |
| Dans le dossier synchronisé | `.pdrive/` : un marqueur (`root-id`) et les téléchargements en cours (`tmp/`). Jamais envoyé. |
| Le journal du démon | `journalctl --user -u pdrive` |

## Étape 1 — Se connecter (sans risque)

Rien n'est écrit dans ton Drive à cette étape.

```sh
pdrive login
```

Ce que tu dois voir, dans l'ordre :

1. `This is a third-party application not officially supported by Proton.`
2. `Username:` : ton nom d'utilisateur ou ton adresse.
3. `Password:` : ton mot de passe (rien ne s'affiche quand tu tapes, c'est normal). Il ne
   quitte jamais pdrive : la connexion se fait par SRP, comme dans les applications Proton.
4. `Two-factor code:` : le code à six chiffres de ton application TOTP (ou un code de
   récupération).
5. `Second password (mailbox password):` seulement si ton compte est en mode deux mots de passe.
6. Si ton trousseau est verrouillé, gnome-keyring ouvre sa fenêtre : déverrouille-le.
7. Pour finir : `Signed in as louis. The session is kept in the system keyring (never your
   password).`

Si quelque chose d'autre arrive :

- **`Proton asks you to prove that you are human…`** suivi d'une adresse `https://…proton.me/…` :
  ouvre-la dans ton navigateur, résous la vérification, reviens appuyer sur Entrée. pdrive rejoue
  la connexion une seule fois. Si Proton refuse encore, ne réessaie pas : attends 24 h.
- **Un message qui cite le code 2028** (compte ou application bloqués) : n'insiste pas, attends
  24 h sans aucun nouvel essai.
- **`Error: wrong username or password`** ou **`Error: wrong two-factor code; nothing was kept,
  run pdrive login again`** : rien n'a été gardé, tu peux recommencer une fois, calmement.
- **`… no access to Drive (no drive scope) …`** : Proton n'a pas donné l'accès Drive à une
  application tierce. Ce n'est pas ton compte qu'il faut changer mais pdrive (voir
  [Ce qui peut différer du faux serveur](#ce-qui-peut-différer-du-faux-serveur)). Note-le.
- **`another pdrive process (the daemon?) is using the session`** : un démon tourne déjà. Arrête-le
  (`pdrive stop`) et recommence.

Puis :

```sh
pdrive whoami
pdrive ls /
```

`pdrive whoami` doit afficher `Logged in as louis`, l'espace utilisé, `Keys unlocked: 1 user key,
5 address keys` et ta `Signing address`. `pdrive ls /` affiche les noms de la racine de « Mes
fichiers » (tes 5 fichiers et `proton-drive-linux-tests/`) ; rien n'est téléchargé.

Dernière vérification : dans account.proton.me, rubrique Sécurité, une session pdrive est apparue
(son nom vient de `external-drive-pdrive@0.1.0-alpha`).

## Étape 2 — Télécharger un fichier

Toujours sans rien écrire dans ton Drive : un fichier que pdrive a envoyé le 28/11 dans le dossier
de test.

```sh
pdrive get /proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/bonjour.txt /tmp/
cat /tmp/bonjour.txt
```

Tu dois voir `Downloaded /proton-drive-linux-tests/…/bonjour.txt to /tmp/bonjour.txt (354 B)`, puis
un court texte en français dont la dernière ligne commence par « Version 2 ». Le contenu est
vérifié (signature, taille, SHA-1) avant que le fichier ne prenne son nom ; `get` n'écrase jamais
un fichier existant.

## Étape 3 — Un dossier de test synchronisé

Ici pdrive écrit pour la première fois, mais seulement dans `proton-drive-linux-tests/`.
Attention : avec ta vraie connexion, c'est la commande `init` ci-dessous qui limite la
synchronisation au dossier de test ; aucun autre garde-fou ne l'y confine.

```sh
pdrive init --local ~/ProtonDriveTest --remote /proton-drive-linux-tests
pdrive sync --once
```

`init` doit répondre `pdrive will sync /home/alice/ProtonDriveTest with /proton-drive-linux-tests
in Proton Drive.` Le dossier local est créé s'il n'existe pas. `sync --once` synchronise dans les
deux sens puis s'arrête : une ligne par fichier (`Downloaded a-verifier-par-louis/…`), puis
`Up to date`.

### Vérifier dans l'application web

pdrive relit bien ce qu'il envoie ; reste à vérifier que les applications Proton le lisent aussi.
L'essai du 28/11 a laissé quatre fichiers dans
`proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/` :

| Fichier | Taille | Ce qu'il faut voir |
| --- | --- | --- |
| `bonjour.txt` | 354 octets (version 2) | Un court texte en français, accents et « guillemets » intacts, dont la dernière ligne commence par « Version 2 ». |
| `image.png` | 192 278 octets | Une image 320 × 200 : dégradé (sombre en haut à gauche, rouge vers la droite, vert vers le bas) barré de bandes blanches en diagonale. |
| `aleatoire-10Mio.bin` | 10 485 760 octets | Des octets pseudo-aléatoires, sans aperçu. |
| `aleatoire-10Mio.bin.sha256` | 86 octets | Le SHA-256 du précédent, au format de `sha256sum`. |

Dans l'application web, puis si tu veux dans l'application mobile :

1. **Ouvre** `bonjour.txt` et `image.png` : l'aperçu doit s'afficher. Les deux autres fichiers
   n'ont pas d'aperçu, c'est normal.
2. **Historique des versions** de `bonjour.txt` : deux versions ; l'ancienne (192 octets) n'a pas
   la ligne « Version 2 ».
3. **Télécharge** `aleatoire-10Mio.bin` et son `.sha256` dans un même dossier, puis
   `sha256sum -c aleatoire-10Mio.bin.sha256` doit répondre `aleatoire-10Mio.bin: OK`. Condensats
   attendus : `bdfb0972f8bf7c5add3f8752b445d89ea7be86a512ce11e78556434aa8ad01db`
   (`aleatoire-10Mio.bin`) et `dcf688109a2ebdadf77ad9ffa040c19d40f2f186bd1d92066995f6e16a0f9aff`
   (`image.png`).
4. Les mêmes fichiers, téléchargés par pdrive dans `~/ProtonDriveTest/a-verifier-par-louis/`,
   doivent donner les mêmes condensats : `sha256sum ~/ProtonDriveTest/a-verifier-par-louis/*/*`.

Un fichier illisible, une alerte de signature (« signature non vérifiée », auteur inconnu) ou un
historique faux seraient des bogues de format : note-les dans `todo/` et arrête l'essai ici.

### Scénario guidé

Lance `pdrive sync --once` après chaque point, et regarde ce qu'il affiche.

1. **Créer.** `mkdir ~/ProtonDriveTest/essai`, puis écris deux petits fichiers dedans,
   `notes.txt` et `a-supprimer.txt` (`echo bonjour > …`). pdrive affiche `Created folder essai in
   Proton Drive`, `Uploaded essai/notes.txt`, `Uploaded essai/a-supprimer.txt`. Ils apparaissent
   dans l'application web.
2. **Éditer.** Ajoute une ligne à `notes.txt`. pdrive affiche `Uploaded a new version of
   essai/notes.txt` ; l'application web montre deux versions.
3. **Renommer.** `mv ~/ProtonDriveTest/essai/notes.txt ~/ProtonDriveTest/essai/journal.txt`.
   pdrive affiche `Moved essai/notes.txt to essai/journal.txt in Proton Drive` : un renommage,
   pas un nouvel envoi.
4. **Changer côté web.** Dans l'application web, envoie un nouveau fichier dans `essai/`, par
   exemple `du-web.txt`. pdrive affiche `Downloaded essai/du-web.txt`.
5. **Conflit.** Modifie `journal.txt` ici **et**, avant de synchroniser, envoie depuis
   l'application web une autre version de `essai/journal.txt` (même nom, en remplaçant le
   fichier). pdrive affiche `Conflict: essai/journal.txt changed on both sides; this computer's
   version is now essai/journal (conflicted copy <ta machine> <date>).txt`. Les deux versions sont
   gardées : celle du web sous le nom d'origine, la tienne dans la copie de conflit, envoyée elle
   aussi.
6. **Supprimer ici.** `rm ~/ProtonDriveTest/essai/a-supprimer.txt`. pdrive affiche `Moved to
   Proton Drive's trash: essai/a-supprimer.txt (deleted here)`. Le fichier est dans la corbeille
   de l'application web ; restaure-le depuis là : le `sync --once` suivant le retélécharge
   (`Downloaded essai/a-supprimer.txt`).
7. **Supprimer sur le web.** Mets `essai/du-web.txt` à la corbeille dans l'application web.
   pdrive affiche `Moved to the trash: essai/du-web.txt (deleted in Proton Drive)` : la copie
   locale est dans la corbeille de Nautilus (Corbeille, dans le panneau de gauche), d'où tu peux
   la restaurer.
8. **Rien à faire.** Un dernier `pdrive sync --once` n'affiche que `Up to date`.

## Étape 4 — Le démon

Le démon fait la même chose en continu : un changement ici part vers Proton en quelques
secondes, un changement fait ailleurs arrive en 30 secondes environ.

Installer l'unité systemd (une fois) :

```sh
mkdir -p ~/.config/systemd/user
cp packaging/pdrive.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable pdrive.service
pdrive start
```

`enable` le fait démarrer à chaque connexion à ta session. `pdrive start` doit afficher
`Starting pdrive...` puis `Done!`. Ensuite :

```sh
pdrive status
pdrive filestatus ~/ProtonDriveTest/essai
```

`pdrive status` dit `Up to date` (ou `Syncing N files` pendant un transfert). `pdrive filestatus`
dit pour chaque chemin `up to date`, `syncing`, `conflict`, `excluded` ou `unsyncable (pourquoi)`.
Crée ou modifie un fichier dans `~/ProtonDriveTest` : `pdrive status` passe à `Syncing 1 file`,
puis revient à `Up to date` en quelques secondes ; le fichier est dans l'application web.

Les autres états possibles :

- `Offline` (avec la raison en dessous) : Proton ne répond pas, ou pas de réseau. Le démon
  réessaie seul, de plus en plus espacé (jusqu'à 5 minutes), et reprend dès que ça répond.
- `Error: Proton Drive: …` : Proton refuse (vérification humaine 9001, accès refusé). Même
  recul. Lis le journal, et note le message.
- `Needs attention: …` : il faut toi. Par exemple `Not signed in` (lance `pdrive login`), un
  trousseau verrouillé (déverrouille-le), ou le dossier local introuvable.
- `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)` : beaucoup de
  suppressions d'un coup (plus de 50, ou plus de 10 % des fichiers) ; rien n'a été supprimé.
  Vérifie que c'est voulu avant de confirmer.

Pendant que le démon tourne, `pdrive whoami`, `ls`, `get` et `login` sont refusés (le démon tient
la session) : `pdrive stop` d'abord.

Pour suspendre et reprendre : `pdrive pause`, `pdrive resume`.

### La barre Omarchy

Le greffon montre l'état de pdrive dans ta barre : une icône par état, une infobulle, et au clic un
panneau (fichiers en cours, problèmes, Pause/Reprendre, Démarrer, Ouvrir le dossier, Proton Drive).
Il lit `pdrive status --json --follow`. Installation (détails dans
[`packaging/omarchy-plugin/README.md`](../packaging/omarchy-plugin/README.md)) :

```sh
ln -s "$PWD/packaging/omarchy-plugin/louis-saglio.pdrive" ~/.config/omarchy/plugins/louis-saglio.pdrive
omarchy-shell shell rescanPlugins
omarchy plugin enable louis-saglio.pdrive
omarchy bar move louis-saglio.pdrive --section right
```

Si l'icône dit « pdrive introuvable », règle `binary` du greffon sur `~/.cargo/bin/pdrive`. Le
greffon n'a jamais été vu à l'écran (les tests le chargent hors écran) ; regarde :

- les sept icônes existent et se distinguent (à jour, synchronisation, en pause, hors ligne,
  attention, erreur, arrêté) : `pdrive pause` puis `pdrive resume`, `pdrive stop` puis
  `pdrive start` en montrent quatre ;
- attention et erreur prennent la couleur « urgente » du thème ;
- l'infobulle tient sur deux lignes ;
- le panneau : placement, défilement, actions au clavier (flèches puis Entrée) ;
- « Ouvrir le dossier » ouvre `~/ProtonDriveTest` dans Nautilus.

## Étape 5 — Tout « Mes fichiers » dans `~/ProtonDrive`

Seulement quand les étapes 1 à 4 se sont bien passées. pdrive ne synchronise qu'un dossier à la
fois : on met la configuration de test de côté, puis on en crée une nouvelle.

```sh
pdrive stop
mv ~/.local/state/pdrive ~/.local/state/pdrive-essai
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
pdrive start
```

- `mv` garde l'ancienne base intacte (rien n'est supprimé) ; pdrive repart sans configuration.
  Ta session reste dans le trousseau : pas besoin de te reconnecter.
- `init` répond `pdrive will sync /home/alice/ProtonDrive with / in Proton Drive.`
- La première synchronisation **fusionne** : tout ce qui est dans « Mes fichiers » est téléchargé,
  tout ce qui est déjà dans `~/ProtonDrive` (s'il existe) est envoyé. Rien n'est supprimé, ni ici
  ni dans Proton Drive. Deux fichiers de même nom et de contenus différents donnent une copie de
  conflit, jamais un écrasement.
- `~/ProtonDrive/proton-drive-linux-tests/` contiendra aussi le dossier de test.

Ce qu'il faut regarder :

- la sortie de `pdrive sync --once` : uniquement des `Downloaded …` (et des `Uploaded …` pour ce
  que `~/ProtonDrive` contenait), puis `Up to date`. Une ligne `Not synced: …` dit pourquoi un
  fichier n'a pas pu l'être ;
- tes 5 fichiers de la racine sont dans `~/ProtonDrive`, lisibles. Si tu veux, compare-les à
  ceux de la sauvegarde (`cmp` fichier par fichier, ou `diff -r` ; `.pdrive/` et le dossier de
  test n'existent que d'un côté) ;
- l'application web n'a rien perdu (et la corbeille de Proton Drive est inchangée) ;
- `pdrive status` dit `Up to date`.

Une fois cela vu, `~/ProtonDriveTest` et `~/.local/state/pdrive-essai` ne servent plus : tu peux
les mettre à la corbeille (ce qui est dans le dossier de test reste dans Proton Drive).

## Arrêter, revenir en arrière, signaler un problème

- **Suspendre** : `pdrive pause` (plus rien n'est envoyé ni téléchargé ; un transfert en cours
  finit d'abord). `pdrive resume` pour reprendre.
- **Arrêter le démon** : `pdrive stop`. Pour qu'il ne redémarre plus à la connexion :
  `systemctl --user disable pdrive.service`.
- **Se déconnecter** : `pdrive logout` révoque la session chez Proton et l'efface du trousseau.
  Tes fichiers locaux et ton Drive ne bougent pas.
- **Retrouver un fichier** : supprimé ici, il est dans la corbeille de Proton Drive ; supprimé sur
  le web, sa copie locale est dans la corbeille de Nautilus ; modifié des deux côtés, l'autre
  version est dans la copie de conflit ; une version antérieure est dans l'historique des
  versions de l'application web. En dernier recours : la sauvegarde du 28/11.
- **`pdrive reset`** : pdrive oublie ce qu'il croyait synchronisé et refusionne les deux côtés,
  sans rien supprimer (deux contenus différents donnent une copie de conflit). C'est la sortie de
  `Needs attention` quand le dossier local a été vidé ou remplacé, d'une confirmation de
  suppressions que tu refuses, ou d'une base d'état illisible (elle est alors déplacée de côté,
  jamais supprimée). Il marche démon arrêté comme démon en marche.
- **Revenir à l'essai** : `pdrive stop`, `mv ~/.local/state/pdrive ~/.local/state/pdrive-tout`,
  `mv ~/.local/state/pdrive-essai ~/.local/state/pdrive`, `pdrive start`.
- **Signaler un problème** : le journal du démon dit tout ce qu'il fait, sans aucun secret :

  ```sh
  journalctl --user -u pdrive --since today
  pdrive status --json
  ```

  Pour voir aussi ce que le démon coûte à Proton (requêtes, à chaque sondage et chaque
  exécution), lance-le à la main : `pdrive stop`, puis `pdrive daemon --stats` dans un terminal
  (Ctrl-C pour l'arrêter), puis `pdrive start`. Copie les lignes utiles dans un ticket de `todo/`.

## Ce qui peut différer du faux serveur

La connexion n'a été essayée que contre le faux serveur des tests, qui suit le code des clients
officiels. Trois points n'ont pas pu être vérifiés :

- **Le scope `drive`** est exigé après la connexion (règle reprise du client Windows). Si le vrai
  serveur ne le donne pas à une application `external-drive-*`, tu verras `no access to Drive (no
  drive scope)` : c'est ce contrôle de pdrive qu'il faudra assouplir.
- **Le code d'un mauvais mot de passe** (supposé 422 et 8002) et le nom du scope avant le second
  facteur ne sont pas documentés : un autre message que `wrong username or password` sur une
  faute de frappe est à noter.
- **La vérification humaine à chaque essai** : pdrive n'ouvre pas de session anonyme avant de
  se connecter (`POST auth/v4/sessions`, ce que font le client Windows et le web). Si Proton
  demande une vérification humaine à chaque connexion, c'est la piste à suivre.

## Annexe : ce qui a déjà été vérifié sur ton compte

Toujours avec la session importée (`/path/to/live-session.json`), jamais par
une nouvelle connexion. Aucun nom de fichier, aucun identifiant ni aucun jeton n'est consigné ici.

| Date | Ticket | Vérifié | Résultat |
| --- | --- | --- | --- |
| 28/11/2026 | 001 | `core/v4/users` avec la session importée ; premier rafraîchissement sous l'identité `external-drive-pdrive@0.1.0-alpha` | Accepté ; la session a été réécrite aussitôt (jetons tournants), la requête rejouée avec succès. |
| 28/11/2026 | 002 | Déverrouillage de la chaîne de clés avec le mot de passe de clés importé | Toutes les clés actives déverrouillées (1 clé utilisateur, 5 clés d'adresse sur 5 adresses), clé de signature présente. |
| 28/11/2026 | 004 | Lecture seule de bout en bout : identité, clés, amorçage de « Mes fichiers », listing de la racine | 5 nœuds (5 fichiers actifs), 0 erreur de déchiffrement, toutes les signatures valides. 9 requêtes, 0,6 s. |
| 28/11/2026 | 005 | Premières écritures : création de `proton-drive-linux-tests/` à la racine, puis dedans création, renommage, déplacement, corbeille et restauration de dossiers | Tout accepté du premier coup, chaque étape relue ; 19 s. |
| 28/11/2026 | 009 | Envoi et téléchargement de fichiers de 0 o à 20 Mio, nouvelle révision, envoi concurrent refusé, envois interrompus nettoyés ; puis `pdrive mkdir`, `put`, `get`, `put --replace`, `ls`, `rm` | Tout réussi du premier coup : chaque fichier relu identique (manifeste signé, taille et SHA-1 vérifiés). Envoi 2 à 4 Mio/s, téléchargement 4 à 9 Mio/s. |
| 28/11/2026 | 016 | `pdrive sync --once` dans les deux sens : envois, téléchargements, modifications de chaque côté, conflit, renommages, déplacements, suppressions vers chaque corbeille, restauration depuis la corbeille Proton | Tout réussi du premier coup ; chaque changement fait ailleurs vu dès la synchronisation suivante. Une synchronisation sans changement coûte 11 requêtes. |
| 01/12/2026 | 023 | Le démon (délais de production) : envoi au démarrage, repos, édition, renommage avec déplacement et suppression d'un dossier, arrêt par `SIGTERM` pendant des envois, changements faits pendant l'arrêt, redémarrage ; `status` et `filestatus` à chaque étape | Tout réussi du premier coup, 158 requêtes (budget de 200). Au repos, une requête par sondage, 1,9 par minute. Un changement fait ici part en 4 à 9 s ; ce qui a changé pendant l'arrêt est rattrapé 9 à 10 s après le redémarrage. (Le bref `Syncing` vu après un téléchargement est corrigé depuis le ticket 026.) |

Chaque essai a travaillé dans un sous-dossier horodaté de `proton-drive-linux-tests/`, remis à la
corbeille à la fin. En dehors de ce dossier, aucun contenu de fichier n'a été téléchargé ni
déchiffré : seuls les noms et métadonnées ont été lus.

Un des fichiers de la racine n'a pas d'attributs étendus (taille, date et SHA-1 non déclarés), sans
doute envoyé par un ancien client Proton. `pdrive ls --long /` le montre avec une taille `?` ; la
synchronisation ne suppose jamais que son contenu est connu.

Ces essais se relancent à la main, hors de la gate : voir le [guide du développeur](DEVELOPER_GUIDE.md#essais-sur-le-vrai-compte).
