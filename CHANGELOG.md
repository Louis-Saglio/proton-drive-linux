# Journal des changements

Ce qui change pour l'utilisateur de pdrive, version par version. Rien n'a encore été publié.

## Unreleased

### Ajouté

- Synchronisation continue dans les deux sens d'un dossier local avec un dossier de « Mes
  fichiers » (`pdrive daemon`, unité systemd `packaging/pdrive.service`) : inotify pour les
  changements locaux, flux d'événements de Proton Drive pour les autres, reprise après coupure,
  veille et arrêt brutal.
- Synchronisation ponctuelle (`pdrive sync --once`) et configuration (`pdrive init`).
- Conflits sans perte (copies « conflicted copy »), suppressions vers les corbeilles (Proton Drive
  et bureau), garde-fous (dossier local disparu ou vidé, suppressions en masse à confirmer par
  `pdrive resume --allow-deletions`), `pdrive reset` pour refusionner sans rien supprimer.
- CLI d'état à la Dropbox : `pdrive status` (aussi `--json` et `--follow`), `pdrive filestatus`,
  `pdrive pause`, `pdrive resume`, `pdrive start`, `pdrive stop`.
- Synchronisation sélective : `pdrive exclude add`, `pdrive exclude remove`, `pdrive exclude list`.
- Connexion au compte : `pdrive login` (SRP, TOTP, deux mots de passe, vérification humaine),
  `pdrive logout`, `pdrive whoami` ; session dans le trousseau du système.
- Outils directs sur Proton Drive : `pdrive ls`, `pdrive get`, `pdrive put`, `pdrive mkdir`,
  `pdrive mv`, `pdrive rm`.
- Greffon de la barre Omarchy (`packaging/omarchy-plugin/`).
- Documentation : README, guide d'utilisation, guide du développeur, procédure du premier essai.

### Corrigé

- Juste après un téléchargement, `pdrive status` ne dit plus `Syncing` pendant quelques secondes :
  les écritures du démon ne lui reviennent plus comme des changements (ticket 026).
- Une coupure réseau pendant un envoi, un téléchargement, un déplacement ou une mise à la
  corbeille donne `Offline` et la synchronisation reprend dès le retour du réseau. Avant, chaque
  action restante passait en `Error` et attendait jusqu'à une heure avant un nouvel essai
  (ticket 025).
- `pdrive exclude add` ne peut plus mettre à la corbeille de Proton Drive le dossier exclu quand
  la corbeille locale rapporte une erreur après l'avoir déjà reçu : l'exclusion est menée à bout
  (ticket 025).
- Un fichier remplacé par un autre de même taille et de même date (`cp -p`, `rsync -t`) est
  reconnu à son contenu : une nouvelle version venue de Proton Drive ne l'écrase plus sans l'avoir
  envoyé (ticket 025).
- Une commande ponctuelle (`ls`, `get`, `put`, `sync`…) dont la session rafraîchie n'a pas pu être
  enregistrée réessaie une fois, puis avertit (`Warning: the refreshed session could not be
  saved…; sign in again with pdrive login`) au lieu de perdre la session en silence (ticket 025).
- Un dossier de test introuvable, en double ou qui n'est pas un dossier donne `Needs attention`
  et non plus `Offline` ; `pdrive stop` pendant que le démon attend de pouvoir enregistrer la
  session l'arrête aussitôt ; `pdrive reset` et `pdrive exclude` fonctionnent sans démon même
  avec un `XDG_RUNTIME_DIR` relatif ; une session expirée se lit de la même façon dans toutes
  les commandes ; une réponse trop grosse de Proton n'est plus prise pour une coupure réseau ;
  les copies de conflit d'une machine dont le nom contient `)` sont reconnues par
  `pdrive filestatus` (ticket 025).

### Sécurité

- Le texte d'une erreur renvoyée par Proton est filtré (caractères de contrôle et bidi retirés)
  avant d'être affiché : un serveur ne peut plus injecter de séquences d'échappement dans le
  terminal (ticket 025).
