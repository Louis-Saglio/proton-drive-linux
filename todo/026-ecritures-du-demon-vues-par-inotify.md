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
