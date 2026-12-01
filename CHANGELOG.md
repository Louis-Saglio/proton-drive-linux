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
