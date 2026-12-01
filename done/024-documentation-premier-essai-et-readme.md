# 024 — Documentation : `docs/premier-essai.md` et `README.md`

Depends on: 020, 021, 023, 023a

## Objectif

Permettre à Louis de faire seul, demain, son premier essai réel avec sa propre connexion, en
commençant par les opérations sans risque, puis d'installer et d'utiliser `pdrive` au quotidien.

## Travail

1. `docs/premier-essai.md` (en français), complété à partir de ce que les tickets d'essais réels
   (004, 009, 016, 023) y ont déjà consigné :
   - prérequis, construction (`cargo build --release`), où va quoi (`~/.local/state/pdrive`,
     trousseau, `.pdrive/` dans le dossier) ;
   - étape 1, sans risque : `pdrive login` (SRP + TOTP ; quoi faire sur une demande de vérification
     humaine, sur un blocage 2028 : attendre 24 h sans réessayer), `pdrive whoami`, `pdrive ls /` ;
   - étape 2, lecture : `pdrive get` d'un fichier du dossier de test ;
   - étape 3, dossier de test : `pdrive init --local ~/ProtonDriveTest --remote
     /proton-drive-linux-tests`, `pdrive sync --once`, scénario guidé (créer, éditer, conflit,
     supprimer, retrouver dans la corbeille Proton et dans la corbeille de Nautilus) et ce qu'il faut
     vérifier dans l'application web (fichiers `a-verifier-par-louis/`, SHA-256) ;
   - étape 4, démon : unité systemd, `pdrive status`, greffon de la barre Omarchy ;
   - étape 5 seulement ensuite : synchronisation de tout « Mes fichiers » vers `~/ProtonDrive`
     (fusion, rien n'est supprimé ; ce qu'il faut regarder), avec la sauvegarde
     `~/Backups/proton-drive/` comme filet ;
   - comment arrêter, revenir en arrière, signaler un problème (journal :
     `journalctl --user -u pdrive`), `pdrive reset`.
2. `README.md` (en français) : ce que fait `pdrive` et ce qu'il ne fait pas, mention « application
   tierce, non prise en charge par Proton », installation, configuration, commandes, greffon de la barre Omarchy,
   sécurité (ce qui est stocké où), limites connues, liens vers `ARCHITECTURE.md`, `RESEARCH.md`.
3. Relire `ARCHITECTURE.md` et le mettre en accord avec ce qui a été réellement construit.

## Critères d'acceptation

- Chaque commande citée dans les deux documents existe et a été exécutée au moins une fois contre le
  faux serveur (un test de bout en bout parcourt les étapes 1 à 4 avec le faux serveur).
- `./gate.sh` vert.

## Fichiers concernés

`docs/premier-essai.md`, `README.md`, `ARCHITECTURE.md`, `crates/pdrive/tests/premier_essai.rs`.

## Hérité du ticket 020

- **Procédure de la première vraie connexion** (Louis, de jour ; rien de cela n'a été essayé
  contre le vrai serveur cette nuit, le brief l'interdisait) :
  1. démon arrêté (`pdrive stop`) : `pdrive login` est refusé tant qu'un autre processus tient la
     session ;
  2. `pdrive login` (ou `pdrive login --username louis`) : avertissement « application tierce »,
     puis `Username:`, `Password:` (sans écho), `Two-factor code:` (code de l'application TOTP ou
     code de récupération), `Second password (mailbox password):` seulement si le compte est en
     mode deux mots de passe. Le trousseau (gnome-keyring) peut ouvrir sa boîte de dialogue s'il
     est verrouillé ;
  3. si Proton demande une vérification humaine : pdrive affiche une URL `https://…proton.me/…`,
     l'ouvrir dans le navigateur, résoudre, revenir appuyer sur Entrée ; un seul rejeu. Un second
     refus : ne pas réessayer en boucle, attendre (même consigne que pour 2028 : 24 h) ;
  4. `Signed in as louis.` puis `pdrive whoami` (doit dire « Keys unlocked » et l'adresse de
     signature) et `pdrive ls /` ;
  5. vérifier dans account.proton.me → Sécurité → sessions qu'une session pdrive est apparue (son
     nom vient de `x-pm-appversion` : `external-drive-pdrive@0.1.0-alpha`) ;
  6. pour finir l'essai : `pdrive logout` révoque la session et l'efface du trousseau.
- **Ce qui peut différer du faux serveur** (à noter dans `docs/premier-essai.md`) : le scope
  `drive` est exigé après la connexion (pris du client Windows) ; si le vrai serveur ne le donne
  pas à une application `external-drive-*`, le message « no `drive` scope » apparaît — c'est le
  contrôle à assouplir, pas le compte à changer. Le statut exact d'un mauvais mot de passe (422 +
  8002 supposé) et le nom du scope avant le second facteur ne sont pas dans `refs/`. pdrive
  n'ouvre pas de session non authentifiée (`POST auth/v4/sessions`) avant `auth/v4/info` : si la
  vérification humaine revient à chaque essai, c'est la piste (route à ajouter à la liste
  blanche).
- Une session du trousseau n'est **pas** confinée au dossier de test (`Sandbox::Unrestricted`) :
  à l'étape 3, c'est le `--remote /proton-drive-linux-tests` de la commande qui limite l'essai au
  dossier de test, plus aucun garde-fou. Le démon prend la session du trousseau sans
  `--session-file`.
- Le verrou de session est `~/.local/state/pdrive/session.lock` (vide, 0600). Un fichier vide à cet
  endroit a été créé par erreur par un test le 28/11 (corrigé : les tests du binaire n'ont plus
  accès au vrai `HOME`) ; il est inoffensif et c'est de toute façon celui que pdrive utilisera.

## Hérité du ticket 021, revu par le ticket 023a

- Le ticket 023a a **retiré** `pdrive waybar` et `packaging/waybar-module.jsonc` (Louis n'a pas
  waybar) : la source d'état est `pdrive status --json --follow`, lue par le greffon
  `packaging/omarchy-plugin/louis-saglio.pdrive/`. Le README et l'étape 4 renvoient à
  `packaging/omarchy-plugin/README.md` (installation par lien symbolique, `omarchy-shell shell
  rescanPlugins`, `omarchy plugin enable`, `omarchy bar move … --section right`, réglage `binary`
  si `~/.cargo/bin` n'est pas dans le `PATH` de la session) ; waybar n'est plus cité.
- Points à regarder à l'écran la première fois (jamais vus : le test charge le greffon hors
  écran) : les sept glyphes (Material Design de la police de la barre) existent et se
  distinguent, la teinte `urgent` pour attention/erreur, l'infobulle sur deux lignes, le panneau
  (placement, défilement, actions au clavier : flèches puis Entrée), « Ouvrir le dossier ».

## Mise à jour du 01/12 (Hermes)

- **La barre de Louis n'est pas waybar** mais la barre Omarchy (Quickshell). Le ticket 023a livre
  un greffon Omarchy (`packaging/omarchy-plugin/`). Dans les deux documents, l'étape « module
  d'état » décrit ce greffon (installation par lien symbolique dans `~/.config/omarchy/plugins/`,
  `omarchy bar move …`), pas waybar ; waybar n'est cité que si 023a a gardé l'extrait.
- **Invoque le skill `documentation` (outil Skill)** avant d'écrire, et applique-le. Les deux
  livrables du ticket (`README.md`, `docs/premier-essai.md`) restent obligatoires : si le modèle du
  skill (guide utilisateur / guide développeur, changelog) suggère une autre organisation, fais
  coïncider les deux (par ex. README = guide utilisateur, ARCHITECTURE = guide développeur) et
  dis-le dans les notes. Style : phrases simples, pas de remplissage, pas de tournures « IA ».
- Louis fera la première vraie connexion lui-même (mot de passe + code 2FA) : la procédure doit
  pouvoir être suivie sans aide, étape par étape, avec ce qu'il doit voir à chaque étape.
- Ce qui reste de l'essai réel (connexion SRP jamais faite contre Proton) est dit clairement dans
  les limites connues du README.

## Hérité du ticket 023

- Essai réel du démon fait et consigné (`docs/premier-essai.md`, ligne 023 ; ARCHITECTURE § 14).
  À reprendre dans l'étape « démon » : une panne de Proton s'affiche `Offline`, un refus durable
  (9001, accès refusé) `Error: Proton Drive: …`. (Le `Syncing N files` ~3 s après un
  téléchargement est réglé au ticket 026 : ne plus le mentionner comme limite.)
- `pdrive daemon --stats` (et `init --stats`) existent pour le diagnostic : ce que le démon a coûté
  à Proton, journalisé après chaque sondage et chaque exécution (`journalctl --user -u pdrive`).

## Notes d'implémentation

Fait le 01/12/2026.

- **Organisation des documents** (skill `documentation` appliqué, accordé aux deux livrables du
  ticket) : `README.md` est la page d'accueil (ce que pdrive fait et ne fait pas, « application
  tierce », installation courte, sécurité, limites connues, liens) ; le détail de l'usage va dans
  `docs/USER_GUIDE.md` (notions, installation, connexion, configuration, toutes les commandes
  avec leurs sorties, barre Omarchy, problèmes courants, où sont les données) ;
  `docs/premier-essai.md` est la procédure pas à pas (étapes 1 à 5, arrêter et revenir en
  arrière, ce qui peut différer du faux serveur, annexe des essais réels déjà faits) ;
  `docs/DEVELOPER_GUIDE.md` (carte du dépôt, gate et outils requis par les tests, essais réels,
  déploiement, variables d'environnement, invariants, où changer quoi) renvoie à
  `ARCHITECTURE.md`, qui reste la référence des décisions ; `CHANGELOG.md` (`Unreleased`). Le
  README ne répète pas le guide : il résume et renvoie.
- **Étape 5** : pdrive ne synchronise qu'un dossier et `init` refuse une seconde configuration ;
  la procédure met l'ancienne de côté par `mv ~/.local/state/pdrive ~/.local/state/pdrive-essai`
  (démon arrêté, rien supprimé, session gardée dans le trousseau), puis `init --remote /`. Pas de
  commande dédiée (YAGNI) ; le test fait exactement ce `mv`.
- **Test** `crates/pdrive/tests/premier_essai.rs` (~4 s, dans la gate) : la procédure dans
  l'ordre, binaire contre le faux serveur et un trousseau privé : `--version`, `login` (TOTP),
  `whoami`, `ls`, `ls --long`, `get` (354 o, dernière ligne « Version 2 », rien écrit dans le
  Drive), `init`, `sync --once` et le scénario guidé (créer, éditer, renommer, fichier venu du
  web, conflit des deux côtés, suppression ici → corbeille Proton, suppression sur le web →
  corbeille XDG, exécution à vide, `--allow-deletions`, `--stats`), `start`/`stop` contre un faux
  `systemctl`, `status`, `filestatus` (texte et JSON, copie de conflit → `conflict`), envoi et
  téléchargement par le démon, outils directs refusés pendant qu'il tient la session,
  `status --follow` et `--json --follow`, `pause`/`resume`/`resume --allow-deletions`,
  `exclude list|add|remove`, `reset` en marche, `daemon --stats` à la main, étape 5, `reset`
  arrêté, `logout`, `login --username`, `mkdir`/`put`/`put --replace`/`mv`/`rm`. L'application
  web est jouée par une seconde session du compte (fichier importé, confiné au dossier de test).
  Puis **chaque commande `pdrive` citée** dans `README.md`, `CHANGELOG.md`, `docs/*.md` et le
  README du greffon (blocs de code, code en ligne, même sur plusieurs lignes) doit avoir été
  lancée, avec la même sous-commande et au moins les options citées ; les seules exceptions sont
  nommées (sorties citées : `pdrive will sync…`, `pdrive is…`, `pdrive isn't…`, `pdrive 0.1.0`, et
  `pdrive → …` du graphe des crates). Un test unitaire fixe l'extraction.
- Trousseau privé de `login.rs` déplacé dans `crates/pdrive/tests/common/mod.rs`, partagé.
- **ARCHITECTURE.md relu** et accordé : liste des documents en tête, § 1 (le dossier local est
  choisi par `init --local`, il n'a pas de défaut), § 12 (renvoi § 17), § 14 (Syncing après
  téléchargement réglé au ticket 026), § 15 (4 ter : le nouveau test), § 18 (connexion réelle,
  unité systemd et greffon jamais essayés). `packaging/pdrive.service` : commentaire d'avant le
  ticket 020 (session importée) remplacé par le comportement actuel (trousseau).
- Annexe de `docs/premier-essai.md` : le constat « Syncing ~3 s, à corriger » de 023 dit corrigé
  (026) ; la façon de relancer les essais réels est passée dans le guide du développeur.

Limites connues :

- Ce que les documents disent de **l'écran** (sorties de la vraie connexion, fenêtre du
  trousseau, page de vérification humaine, application web, Nautilus, greffon à l'écran) n'a pu
  être vérifié que contre le faux serveur et hors écran ; c'est l'objet du premier essai de
  Louis. Les noms de menus de l'application web sont décrits sans libellé exact.
- Le test ne restaure pas un fichier depuis la corbeille Proton (action de l'application web,
  sans commande pdrive) ; elle a été vérifiée en réel au ticket 016.
- Les commandes non-pdrive citées (`systemctl`, `omarchy …`, `journalctl`, `cargo install`)
  ne sont pas exécutées par le test (elles toucheraient la machine).

Essais réels : aucun (ticket de documentation ; aucun appel à Proton).
