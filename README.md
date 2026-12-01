# pdrive

Un client de synchronisation Proton Drive pour Linux, qui fait ce que le client Dropbox fait avec
`~/Dropbox` : un démon garde un dossier local (`~/ProtonDrive`) synchronisé dans les deux sens avec
Proton Drive, en continu. Un seul binaire en Rust (démon et CLI), lancé par systemd.

**pdrive est une application tierce, non prise en charge par Proton.** Elle utilise l'API de
Proton Drive et le chiffrement de bout en bout des applications officielles : ce que pdrive envoie
se lit dans l'application web, et inversement.

## Ce qu'il fait

- Synchronisation continue dans les deux sens d'un dossier local avec un dossier de « Mes
  fichiers » : changements locaux vus aussitôt (inotify), changements distants en 30 secondes
  environ ; reprise après une coupure réseau, une mise en veille, un redémarrage ou un arrêt
  brutal.
- Aucune perte de données : les conflits gardent les deux versions
  (`nom (conflicted copy <machine> <date>).ext`), les suppressions vont dans la corbeille de
  l'autre côté (Proton Drive ou la corbeille du bureau), les écritures locales sont atomiques,
  et des garde-fous arrêtent tout si le dossier local disparaît ou si trop de suppressions
  arrivent d'un coup.
- Une CLI à la Dropbox : `pdrive status`, `pdrive filestatus`, `pdrive exclude` (synchronisation
  sélective), `pdrive start`, `pdrive stop`, `pdrive pause`, `pdrive resume`, `pdrive login`.
- Connexion par mot de passe (SRP), code TOTP et comptes à deux mots de passe ; la session est
  gardée dans le trousseau du système.
- Un greffon pour la barre d'Omarchy, qui montre l'état et offre pause, reprise et ouverture du
  dossier.

## Ce qu'il ne fait pas

Pas de fichiers à la demande (tout est téléchargé), un seul dossier synchronisé et un seul compte,
pas de partage, ni photos, ni appareils (« Computers »), ni dossiers partagés avec moi ; pas de
clé de sécurité seule (FIDO2) ni de SSO à la connexion ; pas d'icône de zone de notification ni
d'emblèmes dans Nautilus ; pas de transferts parallèles ni de reprise d'un transfert au milieu
d'un fichier. Les documents Proton Docs ne sont pas synchronisés.

## Installer et démarrer

Il faut Rust stable (1.96 ou plus), gnome-keyring et systemd.

```sh
cargo install --path crates/pdrive --locked
pdrive login
pdrive init --local ~/ProtonDrive --remote /
pdrive sync --once
```

Puis l'unité systemd (`packaging/pdrive.service`, à copier dans `~/.config/systemd/user/`) et
`pdrive start`. Le détail, la configuration et toutes les commandes sont dans le
[guide d'utilisation](docs/USER_GUIDE.md) ; un premier essai prudent, étape par étape, dans
[`docs/premier-essai.md`](docs/premier-essai.md). Le greffon de la barre Omarchy s'installe selon
[`packaging/omarchy-plugin/README.md`](packaging/omarchy-plugin/README.md).

## Sécurité : ce qui est stocké où

- Ton mot de passe n'est jamais stocké ni envoyé (SRP). La session (jetons) et le mot de passe
  qui déverrouille tes clés sont dans le trousseau (Secret Service), jamais dans un fichier.
- La base d'état (`~/.local/state/pdrive/state.db`, 0600) contient les noms et tailles des fichiers
  synchronisés, comme ton disque ; aucun secret.
- Le socket de commande du démon (`$XDG_RUNTIME_DIR/pdrive/`) n'accepte que ton utilisateur.
- Aucun journal, aucune sortie, aucun message d'erreur ne contient de jeton ni de clé.
- pdrive n'appelle que les routes de Proton Drive dont il a besoin (liste blanche) ; il ne touche
  ni au courrier, ni aux contacts, ni aux paramètres du compte.

## Limites connues

- **La connexion (`pdrive login`) n'a jamais été essayée contre le vrai serveur de Proton**,
  seulement contre le faux serveur des tests, qui suit le code des clients officiels. Lecture,
  envoi, téléchargement, synchronisation et démon ont été essayés sur un vrai compte, avec une
  session importée et dans un dossier de test ; la connexion, l'unité systemd et le greffon de la
  barre (jamais vu à l'écran) restent à essayer : c'est l'objet de
  [`docs/premier-essai.md`](docs/premier-essai.md).
- Version alpha, jamais publiée ; aucune compatibilité de la base d'état n'est garantie d'une
  version à l'autre.
- Un transfert à la fois ; un gros fichier interrompu repart de zéro.
- Sur un très grand arbre, si inotify manque de surveillances, les dossiers non surveillés sont
  rescannés toutes les 5 minutes.

## Documentation

- [Guide d'utilisation](docs/USER_GUIDE.md) : installation, configuration, commandes, problèmes
  courants.
- [Premier essai](docs/premier-essai.md) : la procédure pas à pas sur un vrai compte.
- [Guide du développeur](docs/DEVELOPER_GUIDE.md) : carte du code, tests, déploiement.
- [Journal des changements](CHANGELOG.md).
- [`ARCHITECTURE.md`](ARCHITECTURE.md) : décisions et algorithmes ; [`RESEARCH.md`](RESEARCH.md) :
  le protocole de Proton et les autres clients.
