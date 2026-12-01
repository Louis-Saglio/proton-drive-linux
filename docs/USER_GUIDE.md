# Guide d'utilisation de `pdrive`

`pdrive` garde un dossier de ton ordinateur synchronisé dans les deux sens avec un dossier de
Proton Drive, comme le client Dropbox le fait avec `~/Dropbox`. Ce guide dit comment l'installer,
le configurer et s'en servir. Pour un premier essai pas à pas, commence par
[`premier-essai.md`](premier-essai.md). Retour au [README](../README.md).

pdrive est une application tierce, non prise en charge par Proton.

## Notions

- **Le dossier synchronisé** : un dossier ordinaire (`~/ProtonDrive` en général), relié à un
  dossier de « Mes fichiers » (la racine en général). Un seul à la fois.
- **Le démon** (`pdrive daemon`, lancé par systemd) synchronise en continu : un changement local
  est vu tout de suite (inotify) et envoyé après 2 secondes de calme ; un changement fait ailleurs
  (web, mobile, autre ordinateur) est vu en 30 secondes environ. Il reprend seul après une coupure
  réseau, une mise en veille, un redémarrage ou un arrêt brutal.
- **Les conflits ne perdent rien.** Un fichier modifié des deux côtés garde la version de Proton
  Drive sous son nom ; la version de cet ordinateur devient
  `nom (conflicted copy <machine> <date>).ext`, envoyée elle aussi.
- **Les suppressions vont à la corbeille.** Un fichier supprimé ici va dans la corbeille de Proton
  Drive ; un fichier supprimé ailleurs va dans la corbeille de ton bureau (celle de Nautilus).
  pdrive ne supprime jamais rien définitivement.
- **Les garde-fous.** Si le dossier local disparaît, est vidé (disque non monté) ou remplacé, ou si
  le dossier distant est déplacé ou mis à la corbeille, pdrive s'arrête sans rien faire
  (`Needs attention`). Plus de 50 suppressions d'un coup (ou plus de 10 % des fichiers, au-delà de
  10) attendent ta confirmation ; le reste continue.
- **Ce qui n'est pas synchronisé** : les liens symboliques et fichiers spéciaux, les noms qui ne
  sont pas en UTF-8, les noms de Proton Drive impossibles sous Linux, le dossier `.pdrive/` à la
  racine (à pdrive). `pdrive status` les liste comme problèmes, avec la raison.
- **Le chiffrement** est celui des applications Proton : les fichiers envoyés par pdrive se
  lisent dans l'application web, et inversement.

## Installation

Il faut Rust (stable, 1.96 ou plus récent) et, à l'exécution, gnome-keyring (ou un autre
Secret Service) et systemd.

```sh
cargo install --path crates/pdrive --locked
pdrive --version
```

Le binaire va dans `~/.cargo/bin/pdrive`, qui doit être dans le `PATH`. Puis l'unité systemd, pour
que le démon démarre à chaque ouverture de session :

```sh
mkdir -p ~/.config/systemd/user
cp packaging/pdrive.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable pdrive.service
```

L'unité lance `~/.cargo/bin/pdrive daemon`. Pour un autre chemin, `systemctl --user edit
pdrive.service` et redéfinir `ExecStart`.

## Se connecter

```sh
pdrive login
```

pdrive demande le nom d'utilisateur (ou `pdrive login --username louis`), le mot de passe (sans
écho), le code à deux facteurs si le compte en a un, et le second mot de passe si le compte est en
mode deux mots de passe. Le mot de passe ne quitte jamais pdrive (connexion SRP) et n'est jamais
gardé. Si Proton demande une vérification humaine, pdrive affiche une adresse à ouvrir dans le
navigateur, puis attend Entrée ; il rejoue la connexion une seule fois.

```sh
pdrive whoami
pdrive logout
```

`whoami` montre le compte, l'espace utilisé, les clés déverrouillées et l'adresse de signature.
`logout` révoque la session chez Proton et l'efface du trousseau.

Les clés de sécurité seules (FIDO2) et la connexion SSO ne sont pas prises en charge : ajoute une
application TOTP au compte.

## Configurer la synchronisation

```sh
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
```

`init` relie un dossier local (créé s'il n'existe pas) à un dossier de « Mes fichiers » (`/` par
défaut). Un dossier local qui contient déjà des fichiers est **fusionné** : rien n'est supprimé, ni
d'un côté ni de l'autre, et deux contenus différents sous le même nom donnent une copie de
conflit. `sync --once` synchronise jusqu'à ce que les deux côtés soient d'accord, puis s'arrête,
en affichant une ligne par effet :

```text
Created folder Documents
Downloaded Documents/facture.pdf
Uploaded notes.txt
Uploaded a new version of journal.txt
Moved brouillon.txt to archives/brouillon.txt in Proton Drive
Moved to Proton Drive's trash: vieux.txt (deleted here)
Moved to the trash: ancien.txt (deleted in Proton Drive)
Conflict: plan.txt changed on both sides; this computer's version is now plan (conflicted copy portable 2026-12-02 093000).txt
Up to date
```

Pour changer de dossier : `pdrive stop`, mettre de côté l'ancienne configuration
(`mv ~/.local/state/pdrive ~/.local/state/pdrive-ancien`), puis `pdrive init` de nouveau. La
session, dans le trousseau, n'est pas touchée.

Ensuite, `pdrive start` lance le démon.

## Commandes

Codes de sortie : 0 succès, 1 échec, 2 ligne de commande invalide ; `status`, `filestatus`,
`pause` et `resume` rendent 3 si le démon ne tourne pas.

### Le démon

| Commande | Effet |
| --- | --- |
| `pdrive start` | Démarre le démon (`systemctl --user start pdrive.service`) : `Starting pdrive...` puis `Done!`. |
| `pdrive stop` | L'arrête (`pdrive daemon stopped.`). Un transfert en cours finit ou reprendra au redémarrage. |
| `pdrive status` | Ce que fait le démon, puis ce qu'il n'a pas pu synchroniser. |
| `pdrive status --json` | Le même état en une ligne JSON. |
| `pdrive status --json --follow` | Une ligne à chaque changement, jusqu'à ce que le lecteur s'en aille (la barre la lit). Sans `--json`, `pdrive status --follow` réimprime le texte. |
| `pdrive filestatus [chemin…]` | L'état de fichiers ou de dossiers (le dossier courant par défaut) ; `--json` pour un tableau JSON. |
| `pdrive pause` | Plus rien n'est envoyé, téléchargé ni demandé à Proton ; un transfert en cours finit d'abord. |
| `pdrive resume` | Reprend. |
| `pdrive resume --allow-deletions` | Reprend et confirme les suppressions retenues (elles vont à la corbeille de l'autre côté). |
| `pdrive daemon` | Le démon lui-même, lancé par systemd ; à la main pour le diagnostic (`pdrive daemon --stats` journalise ce qu'il coûte à Proton). |

États de `pdrive status` :

| État | Sens |
| --- | --- |
| `Up to date` | Les deux côtés sont d'accord. |
| `Syncing N files` | Des fichiers ou dossiers sont en cours. |
| `Paused` | `pdrive pause` ; `pdrive resume` pour reprendre. |
| `Offline` | Proton ne répond pas (raison en dessous) ; nouvel essai de plus en plus espacé, jusqu'à 5 minutes. |
| `Waiting: N deletions need confirmation (pdrive resume --allow-deletions)` | Trop de suppressions d'un coup ; rien n'a été supprimé. |
| `Synced, except N problems` | Tout est synchronisé sauf les chemins listés, avec la raison. |
| `Needs attention: …` | pdrive attend une action de ta part (voir [Problèmes courants](#problèmes-courants)). |
| `Error: …` | Une erreur de la base locale, du disque, ou un refus de Proton ; nouvel essai plus tard. |
| `Not running` | Le démon ne tourne pas. |

États de `pdrive filestatus` : `up to date`, `syncing`, `conflict` (une copie de conflit),
`excluded`, `unsyncable (raison)`, `unwatched` (hors du dossier synchronisé), `doesn't exist`.

```console
$ pdrive filestatus ~/ProtonDrive/notes.txt ~/ProtonDrive/Photos
/home/alice/ProtonDrive/notes.txt: up to date
/home/alice/ProtonDrive/Photos:    syncing
```

### Synchronisation sélective

| Commande | Effet |
| --- | --- |
| `pdrive exclude list` | Les dossiers exclus (aussi `pdrive exclude` seul). |
| `pdrive exclude add <dossier…>` | Le dossier reste dans Proton Drive et quitte cet ordinateur : sa copie locale va à la corbeille. Refusé si le dossier contient quelque chose de pas encore synchronisé. |
| `pdrive exclude remove <dossier…>` | Le dossier est de nouveau synchronisé (téléchargé). |

Les dossiers se donnent par leur chemin local, même une fois exclus. Une exclusion suit le
dossier s'il est déplacé ailleurs. Rien n'est jamais supprimé dans Proton Drive par une exclusion.

### Sans démon

| Commande | Effet |
| --- | --- |
| `pdrive sync --once` | Une synchronisation complète, puis s'arrête (démon arrêté). |
| `pdrive sync --once --allow-deletions` | Idem, en confirmant les suppressions retenues. |
| `pdrive reset` | Oublie ce qui était synchronisé et refusionne les deux côtés, sans rien supprimer. Voir plus bas. |

### Outils sur Proton Drive

Ils agissent directement sur « Mes fichiers », sans le dossier synchronisé, et refusent de tourner
pendant que le démon tient la session (`pdrive stop` d'abord). Les chemins partent de la racine de
« Mes fichiers ».

| Commande | Effet |
| --- | --- |
| `pdrive ls /Documents` | Les noms d'un dossier (dossiers suffixés de `/`) ; rien n'est téléchargé. `pdrive ls --long /` ajoute type, taille, date, SHA-1, révision et signatures. |
| `pdrive get /Documents/facture.pdf ~/Téléchargements/` | Télécharge un fichier, vérifié (signature, taille, SHA-1) avant de prendre son nom ; n'écrase jamais. |
| `pdrive put rapport.pdf /Documents/` | Envoie un fichier ; refusé si le nom est pris. `pdrive put --replace rapport.pdf /Documents/rapport.pdf` en envoie une nouvelle version (l'ancienne reste dans l'historique). |
| `pdrive mkdir /Documents/2027` | Crée un dossier. |
| `pdrive mv /Documents/a.txt /Archives/` | Déplace ou renomme, comme `mv`. |
| `pdrive rm /Documents/a.txt` | Met à la corbeille de Proton Drive. |

## La barre Omarchy

Le greffon `packaging/omarchy-plugin/louis-saglio.pdrive/` montre l'état dans la barre d'Omarchy :
une icône par état, l'état en infobulle, et au clic un panneau avec les fichiers en cours, les
problèmes, et les actions Pause/Reprendre, Démarrer, Ouvrir le dossier, Ouvrir Proton Drive. Il ne
propose rien de destructeur (`reset` et la confirmation des suppressions restent dans la CLI).
Installation et réglage : [`packaging/omarchy-plugin/README.md`](../packaging/omarchy-plugin/README.md).

## Problèmes courants

| Message | Que faire |
| --- | --- |
| `Not signed in: run pdrive login` | `pdrive stop`, `pdrive login`, `pdrive start`. Un démon qui attend une session la reprend seul dès que `pdrive login` l'a enregistrée. |
| `Signed out: the Proton session has expired or was revoked. Sign in again.` | La session a été fermée (depuis account.proton.me, ou par Proton) : `pdrive login`. |
| `another pdrive process (the daemon?) is using the session` | Le démon tourne : `pdrive stop`, puis la commande. |
| `Needs attention` avec un trousseau verrouillé | Déverrouille gnome-keyring ; le démon réessaie toutes les minutes, sans jamais ouvrir de fenêtre. |
| `Needs attention: the local folder …` (introuvable, vidé, remplacé) | Remets le dossier (disque monté, dossier restauré) : le démon reprend seul dans la minute. Si le changement est voulu, `pdrive reset`. |
| `Waiting: N deletions need confirmation …` | Vérifie que ces suppressions sont voulues, puis `pdrive resume --allow-deletions` ; sinon remets les fichiers, ou `pdrive reset`. |
| `Offline` | Rien à faire : pdrive reprend quand Proton répond, y compris après une coupure en plein envoi. |
| `Warning: the refreshed session could not be saved …` | La session renouvelée n'a pas pu être enregistrée (trousseau verrouillé, disque plein) : corrige la cause, puis `pdrive login`. |
| `Error: Proton Drive: …` | Proton refuse (vérification humaine, accès refusé) : ne relance pas en boucle, lis le journal. |
| `Not set up: run pdrive init …` | `pdrive init --local <dossier> --remote <chemin>`. |
| `pdrive is already set up: it syncs … with …` | Une configuration existe déjà ; voir « Pour changer de dossier ». |
| Un fichier `unsyncable (…)` | La raison est dite ; le plus souvent, renommer le fichier suffit. |

**`pdrive reset`** oublie ce que pdrive croyait synchronisé et refusionne les deux côtés : rien
n'est supprimé, deux contenus différents donnent une copie de conflit. C'est la sortie d'un
garde-fou (dossier vidé ou remplacé volontairement, suppressions retenues que tu refuses) et
d'une base d'état illisible, déplacée de côté (`state.db.<date>.bak`), jamais supprimée. Il marche
démon arrêté comme démon en marche.

**Le journal** du démon : `journalctl --user -u pdrive` (une ligne par effet, par problème
nouveau et par changement d'état ; jamais de secret).

## Où sont les données

| Quoi | Où |
| --- | --- |
| Session (jetons) et mot de passe de clés | Le trousseau (Secret Service), un élément `application = pdrive`. Le mot de passe du compte n'est jamais gardé. |
| Base d'état, réglages | `~/.local/state/pdrive/state.db` (0600 ; `$XDG_STATE_HOME/pdrive/`) |
| Verrou de session | `~/.local/state/pdrive/session.lock` |
| Socket du démon | `$XDG_RUNTIME_DIR/pdrive/control.sock`, réservé à ton utilisateur |
| Marqueur et téléchargements en cours | `.pdrive/` à la racine du dossier synchronisé, jamais envoyé |
| Fichiers supprimés ailleurs | La corbeille du bureau (`~/.local/share/Trash`, ou `.Trash-<uid>` d'un autre disque) |
| Fichiers supprimés ici | La corbeille de Proton Drive |
