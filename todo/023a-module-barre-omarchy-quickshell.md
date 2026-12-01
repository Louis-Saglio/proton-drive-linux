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
