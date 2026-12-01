# 023a — Module d'état pour la barre Omarchy (Quickshell)

Depends on: 018, 021

Ajouté le 01/12/2026 par Hermes, à la demande de Louis (« termine-le complètement »).

## Objectif

Afficher l'état de `pdrive` dans la vraie barre de Louis. Sa barre n'est **pas waybar** (absent de
la machine, voir `missing_tools.md`) : c'est la barre d'Omarchy, un processus **Quickshell**
(`quickshell -p /usr/share/omarchy/shell`) qui charge des greffons QML. Le ticket 021 a construit
`pdrive waybar` (une ligne JSON par changement d'état) : ce ticket le branche sur un greffon
Omarchy de type `bar-widget`, l'équivalent de l'icône Dropbox dans la zone de notification.

## Contexte à lire

- Documentation d'Omarchy, en lecture seule (ne jamais rien y écrire, ne rien y exécuter) :
  `/usr/share/omarchy/shell/README.md`, `/usr/share/omarchy/shell/plugins/README.md`,
  `/usr/share/omarchy/shell/plugins/bar/README.md`, et les greffons livrés sous
  `/usr/share/omarchy/shell/plugins/` (par ex. `panels/tailscale/`, `agents/`) pour la forme d'un
  `manifest.json`, d'un `Panel.qml`/`BarWidget.qml`, des composants `qs.Ui` (`KeyboardPanel`,
  `PopupCard`, `Button`), de `qs.Commons` (`Style`, `Translations`, `I18n`) et de la façon dont un
  greffon lance un processus (`Quickshell.Io` : `Process`, `SplitParser`).
- Exemples de greffons tiers installés chez Louis (lecture seule) :
  `~/.config/omarchy/plugins/josh2c.protonpass/` (avec `tests/`),
  `~/.config/omarchy/plugins/superwhisper-panel/`, `~/.config/omarchy/plugins/io.github.grichard99.omaproton-vpn/`.
- Le guide Omarchy des greffons, résumé ici car il fait foi :
  - **sécurité** : un greffon tourne dans le shell, sans bac à sable. Tout texte venu de `pdrive`
    (noms de fichiers, messages d'erreur) est non fiable : chaque `Text` qui l'affiche a
    `textFormat: Text.PlainText` ; jamais de valeur interpolée dans une commande shell (arguments
    passés en liste à `Process.command`) ; longueur des chaînes bornée avant affichage ;
  - **animations** : durées en `Style.duration(ms)` (0 quand l'utilisateur coupe les animations),
    `Style.easeOut`/`Easing.OutCubic`, < 300 ms, jamais d'échelle depuis 0 ; s'appuyer sur
    `KeyboardPanel`/`PopupCard` plutôt que d'animer soi-même ;
  - **traductions** : catalogues `i18n/en.json` (obligatoire) et `i18n/fr.json` lus par
    `Commons.Translations` ; pluriels par `strings.tn(clé, n)` ; nombres par
    `Commons.I18n.formatNumber` ; chaînes entières avec `%1`, jamais de fragments recollés.
- `crates/pdrive/src/waybar.rs`, `packaging/waybar-module.jsonc`, notes des tickets 018 et 021.

## Travail

1. **Source d'état** : le greffon lit une seule commande longue durée, comme waybar
   (`pdrive waybar` ou un nom neutre si tu juges que `waybar` induit en erreur pour un usage
   Quickshell : décide, garde une seule commande, YAGNI, et mets la CLI, les tests et
   `ARCHITECTURE.md` d'accord). Il relance la commande si elle s'arrête (recul de quelques
   secondes, pas de boucle serrée) et montre « arrêté » si `pdrive` est introuvable. Le chemin du
   binaire est un réglage du widget (`schema` du manifeste), par défaut `pdrive` (cherché dans le
   `PATH`) ; Louis l'installera par `cargo install --path crates/pdrive` (`~/.cargo/bin`).
2. **Widget de barre** (`packaging/omarchy-plugin/<id>/`, id du type `louis-saglio.pdrive`) :
   - une icône (glyphe de la police de la barre, comme les autres widgets d'Omarchy) par état :
     à jour, synchronisation en cours (animation discrète seulement si elle respecte les règles
     ci-dessus), en pause, hors ligne, attention (confirmation de suppressions en attente,
     problèmes), erreur, arrêté ; classes/couleurs prises du thème Omarchy (`qs.Commons`), jamais
     codées en dur ;
   - infobulle : la phrase d'état (`Up to date`, `Syncing 3 files`…) ;
   - clic : un panneau (`KeyboardPanel` ou `PopupCard`, comme les panneaux livrés) avec l'état
     détaillé (ce que `pdrive status` montre : en-tête, problèmes, fichiers en cours), et des
     actions : **Pause/Reprendre** (`pdrive pause` / `pdrive resume`), **Ouvrir le dossier**
     (`xdg-open` sur la racine locale, lue par la commande d'état, pas devinée),
     **Ouvrir Proton Drive dans le navigateur** (`https://drive.proton.me`), **Démarrer** quand le
     démon est arrêté (`pdrive start`). Aucune action destructrice dans le panneau (pas de `reset`,
     pas de `resume --allow-deletions`) : celles-là restent dans la CLI ;
   - si l'état publié par le démon ne contient pas ce dont le panneau a besoin (racine locale,
     liste des problèmes), l'ajouter au protocole JSON côté Rust, avec ses tests.
3. **Tests** :
   - côté Rust : la sortie JSON consommée par le greffon (champs, échappement, chaque état) ;
   - côté QML : au minimum, la logique pure du greffon (correspondance état → icône/texte, bornage
     des chaînes, rejet du balisage) isolée dans un fichier `.js` ou un composant testable, et un
     test qui l'exerce sans afficher de fenêtre sur l'écran de Louis (`QT_QPA_PLATFORM=offscreen`,
     `qs`/`quickshell` sur un harnais de test dans le dépôt, à la manière de
     `josh2c.protonpass/tests/`). Si aucun moyen de charger le QML hors écran ne marche, le noter
     dans `missing_tools.md` et tester au moins le `.js` par `node`/`qs` s'il est présent ;
   - un test vérifie que le `manifest.json` se lit et que chaque clé de traduction utilisée existe
     dans `en.json` et `fr.json`.
4. `packaging/omarchy-plugin/README.md` court (en français) : installation par lien symbolique
   `ln -s <dépôt>/packaging/omarchy-plugin/<id> ~/.config/omarchy/plugins/<id>`, puis
   `omarchy bar move <id> --section right` (ou l'ajout dans `bar.layout` de
   `~/.config/omarchy/shell.json`). **Ne fais pas l'installation toi-même** : écrire hors du dépôt
   est interdit ; Hermes l'installera et la vérifiera à l'écran après la boucle.
5. Décider du sort de `packaging/waybar-module.jsonc` (Louis n'a pas waybar) : le garder s'il ne
   coûte rien et reste testé, sinon le retirer ; le dire dans les notes.

## Critères d'acceptation

- Le greffon existe dans le dépôt, se charge hors écran sans erreur QML dans le test (ou l'écart
  est documenté), sa logique est testée, son manifeste et ses traductions sont vérifiés par un test.
- Aucun `Text` du greffon n'affiche du texte venu de `pdrive` sans `Text.PlainText`.
- `./gate.sh` vert (le test QML entre dans la gate s'il est rapide et sans dépendance à l'écran ;
  sinon `#[ignore]`/script à part, documenté).

## Fichiers concernés

`packaging/omarchy-plugin/`, `crates/pdrive/src/waybar.rs` (ou son successeur), `crates/pdrive/src/ipc.rs`,
`crates/pdrive/tests/`, `ARCHITECTURE.md` § 12, `missing_tools.md`.

## Notes d'implémentation

Fait :

- **Source d'état : `pdrive status --json --follow`** (`crates/pdrive/src/follow.rs`, successeur de
  `waybar.rs`). `pdrive waybar` induisait en erreur et son format (`{text, alt, tooltip, class}`
  échappé pour Pango) ne portait pas ce dont le panneau a besoin : la commande neutre imprime la
  ligne même de `pdrive status --json` à chaque changement (sans `--json`, le texte de
  `pdrive status`). Inchangé de 021 : abonnement sans sondage, `not_running` puis nouvel essai
  toutes les 5 s sans démon, `poll(2)` sur le socket et sur la sortie standard (fin dès que le
  lecteur part). Socket injoignable pour une autre raison : un état `error` dont la raison est le
  message. `cli::Rendering` (enum `Text`/`Json`) remplace le booléen de `cli::status`.
- **Protocole** (`ipc::StatusView`) : `local_root` (dossier synchronisé, absolu, s'il est UTF-8 ;
  `null` sans démon : le dossier à ouvrir est dit par le démon, pas deviné) et `in_progress`
  (`IN_PROGRESS_SHOWN` = 10 premiers chemins avec du travail restant, union triée de `noticed` et
  `planned` ; borné car un abonné reçoit tout l'état à chaque changement). `Snapshot::view` prend la
  racine. `StatusState::ALL`, tenu complet par un `match` exhaustif dans un test.
- **Greffon** `packaging/omarchy-plugin/louis-saglio.pdrive/` : `manifest.json` (`bar-widget`, un
  réglage `binary`, `pdrive` par défaut), `Model.js` (logique pure), `Panel.qml` (`Panel` +
  `BarIconButton` + `KeyboardPanel` au contenu paresseux), `i18n/en.json` et `fr.json`.
  Sept icônes (glyphes Material Design de la police de la barre), teinte `urgent` du thème pour
  attention/erreur (`active`), atténuée (`dimmed`) pour arrêté/pause/hors ligne ; infobulle =
  en-tête traduit (+ raison) ; panneau : en-tête, raison, fichiers en cours, problèmes (10 + « … et
  N autres »), actions Pause/Reprendre, Démarrer (démon arrêté), Ouvrir le dossier synchronisé
  (`xdg-open <local_root>`), Ouvrir Proton Drive dans le navigateur, au clavier (flèches, Entrée,
  Échap, Tab vers le panneau voisin) et à la souris ; mention « application tierce ».
  Aucune action destructrice. Commande suivie relancée après 2, 5, 10 puis 30 s ; jamais démarrée
  → « pdrive introuvable (chemin) ». `packaging/omarchy-plugin/README.md` : installation par lien
  symbolique, `rescanPlugins`, `plugin enable`, `bar move … --section right`. Rien n'a été installé
  hors du dépôt.
- **Waybar retiré** : `packaging/waybar-module.jsonc` et `pdrive waybar` supprimés (Louis n'a pas
  waybar ; garder l'extrait aurait imposé un second format à tenir et à tester). Ticket 024 mis à
  jour en conséquence (README et étape 4 renvoient au greffon, points à vérifier à l'écran),
  `docs/premier-essai.md` et `missing_tools.md` aussi ; `ARCHITECTURE.md` § 12 réécrit (« État dans
  la barre »), § 1, § 3 et tableau des commandes ajustés.

Choix :

- Textes venus de pdrive : `Model.parse` vérifie chaque champ et rejette toute ligne qui n'est pas
  un état (JSON invalide, état inconnu, compteur négatif ou fractionnaire, champ du mauvais type,
  ligne > 1 Mio) ; `Model.plain` retire les caractères de contrôle et de bidirectionnalité (un
  nom `‮…` retournerait la suite), remplace les sauts de ligne, borne à 240 caractères ; le
  balisage n'est ni interprété ni retiré : montré tel quel, chaque `Text` étant en
  `Text.PlainText` (l'infobulle partagée de la barre l'est aussi). Seule une racine absolue est
  ouverte (`--help` serait une option pour xdg-open). Toute commande est une liste d'arguments.
- **Défaut trouvé par le test** : le moteur JavaScript de Qt (V4) découpe `Array.from(chaîne)` par
  unité UTF-16 ; le bornage coupait un émoji en deux. `Model.codePoints` garde les paires de
  substitution ensemble.
- En-têtes traduits depuis l'état et les compteurs (`strings.tn`, `I18n.formatNumber`) ; raisons et
  problèmes restent en anglais (ils viennent de pdrive).
- Pas d'animation de synchronisation : une pulsation permanente dans la barre distrait, et la
  règle d'Omarchy (< 300 ms) ne s'y prête pas ; l'icône `syncing` suffit.
- Clic (tous boutons) : ouvre/ferme le panneau ; pas de raccourci pause au clic droit (non demandé).
- `license` du manifeste : `UNLICENSED` (le projet n'a pas encore de licence ; à fixer par Louis).

Tests :

- `follow.rs` (4) : chaque état → une ligne JSON qui relit le même `StatusView` avec exactement ses
  huit champs ; `not_running` et injoignable ; textes transportés tels quels (balisage, saut de
  ligne échappé par JSON, bidi), forme texte = `pdrive status` ; seule une différence change la
  ligne. `serve.rs` : racine (absente si non UTF-8), `in_progress` trié, sans doublon, borné.
  `ipc.rs` : `StatusState::ALL` complet.
- `tests/cli_status.rs` (bout en bout, vrai binaire, faux serveur) : les deux tests waybar devenus
  `follow_…` : `not_running` identique à `pdrive status --json`, puis `up_to_date` avec
  `local_root`, pause en < 2 s, `syncing` nommant le fichier écrit, `not_running` en < 2 s à
  l'arrêt ; fin quand le lecteur part, avec ou sans démon.
- `tests/omarchy_plugin.rs` (dans la gate, ~9 s) : manifeste et fichiers du greffon (sans lien) ;
  clés utilisées = clés de `en.json` = clés de `fr.json`, pluriels `one`/`other`, `%1` là où il
  faut ; chaque bloc `Text` en `PlainText`, ni `RichText` ni shell ni `bar.run` ; états de
  `Model.js` = `StatusState::ALL` ; le double de `KeyboardPanel` n'a que des membres du vrai ; et
  **Quickshell hors écran** (`qs`, `QT_QPA_PLATFORM=offscreen`, environnement vidé : ni Wayland ni
  Hyprland ni D-Bus de la session, dossiers temporaires) charge le vrai `Panel.qml` dans une copie
  de `Commons`/`Ui` d'Omarchy : `harness.qml` exécute `model-checks.js` (≈ 90 vérifications de
  `Model.js`, dont la première ligne du **vrai** `pdrive status --json --follow`), puis pdrive
  introuvable (pas plus de 2 essais en 3 s), un faux pdrive (lignes rejetées, noms et racine
  hostiles), sa fin et sa relance après ≥ 1,5 s, Pause et Ouvrir le dossier (la racine
  `… $(touch pwned); rm -rf ~` arrive en un seul argument au faux xdg-open, rien n'est exécuté),
  panneau ouvert : chaque texte venu de pdrive est en `PlainText` à l'exécution, compteurs « … and
  2 more ». Aucun avertissement QML hors les deux attendus (Hyprland absent, pdrive introuvable).
  Vérifié par mutation : un `Text` sans `PlainText` fait échouer le test statique et le harnais.
- `./gate.sh` vert.

Limites :

- `KeyboardPanel` est une `PanelWindow` layer-shell, impossible hors écran (« No PanelWindow
  backend loaded ») : dans la copie privée du test seulement, il est remplacé par un double sans
  fenêtre au même contrat (`packaging/omarchy-plugin/tests/KeyboardPanel.qml`, membres vérifiés
  contre le vrai). Le contenu du panneau est construit et inspecté, jamais dessiné ; noté dans
  `missing_tools.md`.
- Jamais vu à l'écran : glyphes (existence dans la police, distinction), couleurs, placement et
  défilement du panneau sont à vérifier après installation (Hermes, liste dans le ticket 024).
- Le test du greffon exige `qs` et `/usr/share/omarchy/shell` (livrés par Omarchy) : sur une
  machine sans Omarchy il échoue en le disant, il ne se saute pas.
- Pas d'essai réel : ni le greffon ni `status --follow` ne parlent à Proton (seulement au démon
  local).
