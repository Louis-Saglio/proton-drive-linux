# Premier essai de `pdrive` sur ton compte

Document pour Louis. Il sera complété par le ticket 024 (connexion SRP + 2FA réelle, puis usage
normal : `pdrive login`, `init`, démon, `status`, greffon de la barre Omarchy). Pour l'instant, il dit ce qui a déjà été
vérifié sur ton vrai compte pendant la nuit, avec la session importée, et comment le refaire.

## Ce qui a été vérifié sur le vrai compte

Toujours avec la session importée (`/path/to/live-session.json`), jamais par
une nouvelle connexion. Aucun nom de fichier, aucun identifiant ni aucun jeton n'est consigné ici.

| Date | Ticket | Vérifié | Résultat |
| --- | --- | --- | --- |
| 28/11/2026 | 001 | `core/v4/users` avec la session importée ; premier rafraîchissement sous l'identité `external-drive-pdrive@0.1.0-alpha` | Accepté ; la session a été réécrite aussitôt (jetons tournants), la requête rejouée avec succès. |
| 28/11/2026 | 002 | Déverrouillage de la chaîne de clés avec le mot de passe de clés importé | Toutes les clés actives déverrouillées (1 clé utilisateur, 5 clés d'adresse sur 5 adresses), clé de signature présente. |
| 28/11/2026 | 004 | Lecture seule de bout en bout : identité, clés, amorçage de « Mes fichiers », listing de la racine | 5 nœuds (5 fichiers actifs), 0 erreur de déchiffrement (noms, clés, attributs), toutes les signatures valides (clé de partage, racine, 5 clés de nœud, 5 noms, 4 attributs ; le 5e fichier n'a pas d'attributs étendus, voir plus bas). Aucun rafraîchissement nécessaire, 9 requêtes, 0,6 s. Le dossier `proton-drive-linux-tests/` n'existe pas encore (le ticket 005 le crée). |

| 28/11/2026 | 005 | Premières écritures : création de `proton-drive-linux-tests/` à la racine, puis dedans création, renommage, déplacement, corbeille et restauration de dossiers | Tout accepté du premier coup, chaque étape relue ; 0 rafraîchissement, 19 s. |
| 28/11/2026 | 009 | Envoi et téléchargement de contenu dans `proton-drive-linux-tests/run-20261128T024649Z/` : fichiers de 0 o à 20 Mio, nouvelle révision, envoi concurrent refusé, envois interrompus nettoyés ; puis `pdrive mkdir`, `put`, `get`, `put --replace`, `ls`, `rm` depuis le binaire | Tout réussi du premier coup : chaque fichier relu identique (manifeste signé, taille et SHA-1 vérifiés) ; le serveur refuse lui-même une révision partie d'une version périmée ; 0 rafraîchissement, 0 CAPTCHA. Débits (version de test non optimisée, un bloc à la fois) : envoi 2 à 4 Mio/s, téléchargement 4 à 9 Mio/s. Le dossier `run-…` est à la corbeille. |
| 28/11/2026 | 016 | Synchronisation dans les deux sens (`pdrive sync --once`) d'un dossier local temporaire avec `proton-drive-linux-tests/run-20261128T093101Z/` : envois, téléchargements, modifications de chaque côté, conflit, renommages, déplacements, suppressions vers chaque corbeille, restauration depuis la corbeille Proton | Tout réussi du premier coup ; chaque changement fait « ailleurs » vu dès la synchronisation suivante ; une copie de conflit nommée `a (conflicted copy <nom de ta machine> <date>).txt` a été créée dans ce dossier (comme Dropbox). Une synchronisation sans changement coûte 11 requêtes, moins d'une seconde à 4 s. Le dossier `run-…` est à la corbeille. |
| 01/12/2026 | 023 | Le vrai démon (`pdrive daemon`, délais de production) sur `proton-drive-linux-tests/daemon-20261201T175240Z/` : envoi au démarrage, repos, édition, renommage avec déplacement et suppression d'un dossier pendant qu'il tourne, arrêt par `SIGTERM` pendant des envois, changements faits pendant l'arrêt, redémarrage ; `pdrive status` et `filestatus` à chaque étape | Tout réussi du premier coup, en un seul passage et 158 requêtes (budget de 200 fixé par ta consigne du 01/12). Au repos, une requête par sondage, 1,9 par minute. Un changement fait ici part vers Proton en 4 à 9 s ; ce qui a changé pendant l'arrêt est rattrapé 9 à 10 s après le redémarrage. Juste après un téléchargement, `pdrive status` dit `Syncing` pendant ~3 s (les écritures de pdrive lui reviennent par inotify ; sans conséquence, à corriger). Le dossier `daemon-…` est à la corbeille. |

En dehors de `proton-drive-linux-tests/`, aucun contenu de fichier n'a été téléchargé ni
déchiffré : seuls les noms et métadonnées ont été lus, comme le permet le brief. Dans ce dossier,
pdrive n'a relu que des fichiers qu'il venait d'envoyer lui-même.

À savoir : un des fichiers de la racine n'a pas d'attributs étendus (taille, date et SHA-1 non
déclarés), sans doute parce qu'il a été envoyé par un ancien client Proton. `pdrive ls --long` le
montre avec une taille `?` ; la synchronisation ne supposera jamais que son contenu est connu.

## À vérifier par toi dans l'application web

pdrive relit correctement ce qu'il envoie ; reste à vérifier que **les clients officiels** le
lisent aussi (même format de chiffrement que les applications Proton actuelles : clé de fichier v4
AEAD, contenu `SEIPDv2`). L'essai du 28/11 a laissé, exprès, quatre fichiers dans
**`proton-drive-linux-tests/a-verifier-par-louis/run-20261128T024649Z/`** :

| Fichier | Taille | Ce qu'il faut voir |
| --- | --- | --- |
| `bonjour.txt` | 354 octets (version 2) | Un court texte en français, accents et « guillemets » intacts, dont la dernière ligne commence par « Version 2 ». |
| `image.png` | 192 278 octets | Une image 320 × 200 : dégradé (sombre en haut à gauche, rouge vers la droite, vert vers le bas) barré de bandes blanches en diagonale. |
| `aleatoire-10Mio.bin` | 10 485 760 octets | Des octets pseudo-aléatoires, sans aperçu : à télécharger et comparer. |
| `aleatoire-10Mio.bin.sha256` | 86 octets | Le SHA-256 du précédent, au format de `sha256sum`. |

Dans l'application web (drive.proton.me), puis si tu veux dans l'application mobile :

1. **Ouvrir** `bonjour.txt` et `image.png` : l'aperçu doit s'afficher (pdrive envoie le type
   MIME d'après l'extension : `text/plain` et `image/png` ; l'application web ne prévisualise que
   d'après ce type). Les deux autres fichiers partent en `application/octet-stream`, comme chez les
   clients officiels pour une extension inconnue : pas d'aperçu, c'est normal.
2. **Historique des versions** de `bonjour.txt` (clic droit → « Historique des versions ») : deux
   versions ; l'ancienne (192 octets) n'a pas la ligne « Version 2 ».
3. **Télécharger** `aleatoire-10Mio.bin` et `aleatoire-10Mio.bin.sha256` dans un même dossier,
   puis lancer `sha256sum -c aleatoire-10Mio.bin.sha256`, qui doit répondre
   `aleatoire-10Mio.bin: OK`. Condensats attendus :
   `bdfb0972f8bf7c5add3f8752b445d89ea7be86a512ce11e78556434aa8ad01db` (`aleatoire-10Mio.bin`) et
   `dcf688109a2ebdadf77ad9ffa040c19d40f2f186bd1d92066995f6e16a0f9aff` (`image.png`).
4. Noter ce que tu vois (dans `todo/`) : un fichier illisible, une alerte de signature
   (« signature non vérifiée », auteur inconnu) ou un historique faux seraient des bogues de
   format à corriger avant toute synchronisation.

Ensuite, tu peux mettre `a-verifier-par-louis/` à la corbeille : rien n'en dépend.

## Refaire ces vérifications

Elles ne tournent jamais dans `./gate.sh` ; à lancer à la main, une à la fois :

```text
cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
    test -p pdrive-proton --test live_read -- --ignored --test-threads=1 --nocapture
```

Même chose pour l'envoi et le téléchargement (`--test live_transfer`, environ une minute, ~50 Mio
dans chaque sens) pour le binaire (`-p pdrive --test live_cli`), pour la synchronisation (`-p pdrive --test
live_sync`, environ 4 minutes) et pour le démon (`-p pdrive --test live_daemon`, environ 4 minutes,
un peu moins de 200 requêtes : `pdrive daemon --stats` journalise ce que le démon a coûté après
chaque sondage et chaque exécution). Chacun crée un nouveau dossier
horodaté dans `proton-drive-linux-tests/` et le remet à la corbeille à la fin ; `live_transfer`
ajoute en plus un sous-dossier dans `a-verifier-par-louis/`.

Le rapport n'imprime que des comptes, des types et la forme des réponses (noms de champs, jamais
leurs valeurs). Pour voir tes fichiers : `pdrive ls --long --session-file <fichier> /`.
