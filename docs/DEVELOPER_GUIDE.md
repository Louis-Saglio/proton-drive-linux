# Guide du développeur de `pdrive`

Pour qui maintient pdrive (humain ou agent). Les décisions, leurs raisons et le détail des
algorithmes sont dans [`ARCHITECTURE.md`](../ARCHITECTURE.md), la référence ; le protocole de
Proton et les leçons des autres clients dans [`RESEARCH.md`](../RESEARCH.md) et
[`recherche/`](recherche/). Ce guide dit où sont les choses et comment les changer sans rien
casser. Retour au [README](../README.md).

## Carte du dépôt

| Chemin | Rôle |
| --- | --- |
| `crates/engine/` (`pdrive-engine`) | Le domaine, pur : réconciliation des trois états (synchronisé, local, distant), conflits, décisions sur les événements distants, garde-fous, agrégation de l'état affiché. Aucune E/S, aucune dépendance de production. |
| `crates/proton/` (`pdrive-proton`) | Le seul crate qui parle à Proton : HTTP (liste blanche des routes, débit, reprises), session, crypto (seul module qui importe `proton_rpgp`/`proton_srp`), compte et connexion SRP, Drive (nœuds, envoi, téléchargement, événements), garde « bac à sable ». |
| `crates/fake-proton/` | Faux serveur Proton en mémoire (HTTP sur la boucle locale) et fabrique de comptes, pour les tests seulement. Plus strict que le vrai serveur ; chaque écart découvert en réel y devient une règle. |
| `crates/pdrive/` | Le binaire : CLI (`lib.rs`, `cli.rs`, `login.rs`), démon (`daemon/`), base d'état SQLite (`state.rs`), disque local (`local/` : scan, inotify, écritures atomiques, corbeille XDG), orchestrateur (`sync/`), ports `LocalFs`/`RemoteDrive` et leurs doubles en mémoire, IPC (`ipc.rs`), Secret Service (`secret_store.rs`), `status --follow` (`follow.rs`). |
| `packaging/pdrive.service` | L'unité systemd utilisateur. |
| `packaging/omarchy-plugin/` | Le greffon de la barre Omarchy (QML) et son banc de test. |
| `docs/` | [Guide d'utilisation](USER_GUIDE.md), [premier essai](premier-essai.md), ce guide, notes de recherche. |
| `todo/`, `done/` | Tickets à faire et faits ; chaque ticket fait finit par ses notes d'implémentation. |
| `refs/` | Clones tiers (SDK et clients officiels…) en lecture seule : du code non fiable, à lire, jamais à exécuter ni à compiler. |

Dépendances entre crates : `pdrive → pdrive-engine, pdrive-proton` ; `fake-proton` n'est qu'une
dépendance de test. Chaque dépendance externe est justifiée par un commentaire dans le
`Cargo.toml` qui l'introduit (tableau dans ARCHITECTURE § 2).

## Construire et tester

```sh
cargo build --release      # target/release/pdrive
./gate.sh                  # formatage, conformité, clippy -D warnings, build, tous les tests
```

`./gate.sh` doit être vert avant tout commit ; on n'affaiblit jamais un test, une règle de lint ni
un compteur pour y arriver. Les lints du workspace (`Cargo.toml`) interdisent `unsafe`, `unwrap`,
`expect`, `panic` et l'indexation en production ; `clippy.toml` les permet dans les tests.
`./conformity.sh` (lancé par la gate) compte dans le code de production les `Result<…, String>`,
les `unwrap`/`expect` sans `#[expect(…, reason = …)]` et les fonctions publiques qui prennent un
`bool` : tous doivent rester à zéro. Le code suit le skill `rust-developer` de Louis : une erreur
dédiée par fonction faillible, définie juste au-dessus d'elle, avec les seules exceptions
d'ARCHITECTURE § 16.

Rien dans la gate ne touche le réseau, le vrai trousseau ni le dossier personnel : dossiers
temporaires, faux serveur, magasins en mémoire. Certains tests lancent des programmes de la
machine :

- `crates/pdrive/tests/login.rs` et `premier_essai.rs` : `dbus-daemon`, `gnome-keyring-daemon`,
  `busctl` et `secret-tool`, pour un trousseau privé sur un bus privé (`tests/common/mod.rs`) ;
- `crates/pdrive/tests/omarchy_plugin.rs` : `qs` et `/usr/share/omarchy/shell`, livrés par Omarchy.

Le binaire n'accepte d'autre serveur que Proton que sur `127.0.0.1` (`PDRIVE_API_URL`), et
n'ouvre alors le trousseau que sur le bus privé que le test a nommé.

`crates/pdrive/tests/premier_essai.rs` parcourt les étapes 1 à 5 de
[`premier-essai.md`](premier-essai.md) contre le faux serveur, et vérifie que **chaque commande
`pdrive` citée** dans `README.md`, `CHANGELOG.md` et `docs/*.md` a été exécutée (avec les mêmes
options). Une commande ajoutée à un document sans l'être au test fait échouer la gate.

## Essais sur le vrai compte

Hors de la gate, à la main, jamais en parallèle, **une seule fois par ticket**, selon la section
« Essais sur le vrai compte de Louis » de [`BRIEF.md`](../BRIEF.md) (session importée, écritures
limitées à `proton-drive-linux-tests/`, budget indicatif de 200 requêtes, arrêt au premier 429,
9001, 2028 ou réponse inattendue) :

```sh
cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
    test -p pdrive --test live_daemon -- --ignored --test-threads=1 --nocapture
```

| Test | Ce qu'il essaie |
| --- | --- |
| `pdrive-proton` `live_whoami`, `live_keys`, `live_read` | Session, clés, lecture de la racine (noms et métadonnées seulement). |
| `pdrive-proton` `live_metadata` | Dossiers : création, renommage, déplacement, corbeille, restauration. |
| `pdrive-proton` `live_transfer` | Envoi et téléchargement (~50 Mio dans chaque sens). |
| `pdrive` `live_cli` | Les outils `mkdir`, `put`, `get`, `ls`, `rm` du binaire. |
| `pdrive` `live_sync` | `pdrive sync --once`, scénario complet (~4 min). |
| `pdrive` `live_exclude` | La synchronisation sélective. |
| `pdrive` `live_daemon` | Le démon aux délais de production (~4 min, < 200 requêtes). |

Chacun travaille dans un dossier horodaté de `proton-drive-linux-tests/` et le remet à la
corbeille ; il n'imprime que des comptes, des types et des formes de réponse, jamais un jeton ni
un nom de fichier de Louis. Pour regarder le dossier de test avec la session importée :
`pdrive ls --long --session-file <fichier> /proton-drive-linux-tests`. Les résultats se notent
dans le ticket, dans ARCHITECTURE § 14 et dans l'annexe de [`premier-essai.md`](premier-essai.md).

## Déployer

Sur la machine de Louis : `cargo install --path crates/pdrive --locked`, l'unité
`packaging/pdrive.service` dans `~/.config/systemd/user/`, le greffon lié dans
`~/.config/omarchy/plugins/` (procédure dans le [guide d'utilisation](USER_GUIDE.md#installation)
et dans `packaging/omarchy-plugin/README.md`). Pas de paquet ni de publication pour l'instant.

L'unité : `Type=notify` (`READY=1` quand la base est ouverte), `Restart=on-failure` sauf sur le
code 2 (non configuré, ligne de commande invalide), `TimeoutStopSec=30` (10 s de grâce après
`SIGTERM`, puis arrêt où qu'il en soit : la reprise repart du journal d'intentions),
`WantedBy=default.target`.

Variables d'environnement lues par le binaire :

| Variable | Usage |
| --- | --- |
| `XDG_STATE_HOME` | Base d'état et verrou de session (`$XDG_STATE_HOME/pdrive/`, sinon `~/.local/state/pdrive/`). |
| `XDG_DATA_HOME` | La corbeille du bureau (`$XDG_DATA_HOME/Trash`, sinon `~/.local/share/Trash`). |
| `XDG_RUNTIME_DIR` | Le socket du démon (`$XDG_RUNTIME_DIR/pdrive/control.sock`). |
| `NOTIFY_SOCKET` | Fourni par systemd (`Type=notify`). |
| `PDRIVE_SESSION_FILE` | Session importée (format rclone) au lieu du trousseau : essais réels ; écritures confinées au dossier de test. |
| `PDRIVE_API_URL` | Tests : le faux serveur, accepté seulement sur `http://127.0.0.1:<port>/`. |
| `PDRIVE_DAEMON_TIMINGS` | Tests : délais du démon raccourcis, seulement avec `PDRIVE_API_URL`. |
| `PDRIVE_SYSTEMCTL` | Tests : remplace `systemctl` pour `start`/`stop`, seulement avec `PDRIVE_API_URL`. |
| `PDRIVE_TEST_KEYRING_BUS` | Tests : le bus privé sur lequel le trousseau est permis contre le faux serveur. |

## Changer le code sans rien casser

- **Conventions** : celles de `CLAUDE.md` et du skill `rust-developer` (une erreur dédiée par
  fonction faillible, définie juste au-dessus ; pas de panique en production ; types enveloppes ;
  `enum` plutôt que booléens ou chaînes ; E/S aux frontières). Commentaires : le pourquoi. Code
  en anglais, documents en français, sorties de la CLI en anglais, à la Dropbox.
- **Invariants qui ne se voient pas dans le code** : rien n'est jamais supprimé hors de
  `.pdrive/tmp/`, sauf le socket du démon (vérifié sur les sources par `tests/no_deletion.rs`) ; toute écriture locale est
  atomique ; toute suppression va dans une corbeille ; une intention est journalisée avant chaque
  effet et le démon peut être tué n'importe où ; le fil de contrôle du démon est le seul écrivain
  de la base ; aucun secret dans une sortie, un journal ou une erreur ; aucun test de charge
  contre Proton et aucun transfert parallèle vers Proton (consigne de Louis).
- **Une route Proton de plus** : la liste blanche de `crates/proton/src/api.rs`, le faux serveur,
  et la note de recherche qui la justifie.
- **Une décision de synchronisation** : dans `pdrive-engine` (pur), avec un scénario et les tests
  de propriétés (`crates/engine/tests/properties.rs`) ; l'orchestrateur (`crates/pdrive/src/sync/`)
  ne fait qu'exécuter le plan.
- **Une commande ou une sortie de la CLI** : `Command` dans `crates/pdrive/src/lib.rs`, son test de
  bout en bout, le [guide d'utilisation](USER_GUIDE.md) et, si elle y est citée,
  `tests/premier_essai.rs`.
- **Une décision d'architecture** : `ARCHITECTURE.md` dans le même commit ; un changement visible
  de l'utilisateur : [`CHANGELOG.md`](../CHANGELOG.md).
- **Un ticket** : lu dans `todo/`, fermé par une section `## Notes d'implémentation`, déplacé dans
  `done/` par `git mv`, un commit local `NNN: …`. Jamais de `git push`.
