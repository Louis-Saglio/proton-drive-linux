# 012 — Base d'état SQLite et scan local

Depends on: 010

## Objectif

Persister l'état synchronisé, le miroir distant et le journal d'intentions dans SQLite avec des
transactions sûres, et observer le dossier local de façon complète et honnête (présent / absent
prouvé / inconnu).

## Contexte

- `ARCHITECTURE.md` § 5 (schéma), § 6.1–6.2, § 7.1, § 9.
- Note 12 § 4.1 (B55, B196, B217, B221 : scans incomplets lus comme suppressions), B229
  (`synchronous=FULL`), B216 (ne jamais recréer en silence une base endommagée).

## Travail

1. Module `state` dans `pdrive` : ouverture (`$XDG_STATE_HOME/pdrive/state.db`, 0600, WAL,
   `synchronous=FULL`, `foreign_keys=ON`), verrou d'instance `flock`, schéma § 5 créé à l'ouverture
   (une version de schéma différente → erreur explicite demandant `pdrive reset`, jamais de
   suppression silencieuse), lecture/écriture des tables, transactions explicites, conversion vers
   et depuis les types de `pdrive-engine`.
2. Module `local::scan` : parcours de la racine sans suivre les liens, sans traverser d'autre
   système de fichiers ; pour chaque entrée : type, `dev`/`ino`, `nlink`, taille, `mtime_ns`,
   `ctime` ; noms non UTF-8 et types spéciaux signalés inapplicables ; dossier illisible →
   `Unknown(raison)` pour son sous-arbre seulement ; racine illisible → erreur ; `.pdrive/` ignoré ;
   SHA-1 calculé à la demande en flux (seulement si la signature rapide a changé).
3. Marqueur de racine `.pdrive/root-id` (identifiant aléatoire enregistré dans `settings`) et
   vérification d'identité de la racine (garde § 6.7).

## Critères d'acceptation

- Tests (dossiers temporaires) : aller-retour de chaque table ; transaction annulée → rien écrit ;
  deux ouvertures simultanées → la seconde échoue sur le verrou ; base de schéma différent → erreur
  explicite, base intacte.
- Scan : arbre avec lien symbolique, FIFO, nom non UTF-8, dossier sans droit de lecture (`chmod
  000`) → chaque cas classé correctement, le dossier illisible est `Unknown` et le reste est
  `Complete` ; renommage d'un fichier entre deux scans → même `ino`.
- Scan de 50 000 fichiers (générés en test « lent », `#[ignore]` si > 10 s) : durée et mémoire notées.
- `./gate.sh` vert.

## Fichiers concernés

`crates/pdrive/Cargo.toml` (rusqlite, rustix), `crates/pdrive/src/{state.rs,local/scan.rs}`.

## Hérité du ticket 010

- Types à persister et à produire : ceux de `pdrive_engine::model`. Ligne `synced` d'un fichier :
  soit liée (`LocalFileBinding::Bound` : `dev`, `ino`, taille, `mtime` en secondes **et**
  nanosecondes), soit **mise de côté** (`SetAside`, sans identité locale) ; `sha1`, `revision_id`.
- Contrat de `LocalObservation::new` : entrées **en préordre** (parent avant enfants), la racine
  n'est pas une entrée (racine illisible → erreur du scan), `.pdrive` à la racine jamais listé,
  noms non UTF-8 en `LocalName::NotUtf8`, types spéciaux et points de montage en `Unsupported`,
  dossier illisible en `Folder(Unknown(raison))` sans ses enfants, `HardLinks::Multiple` si
  `nlink > 1`. SHA-1 : calculé quand la signature diffère de celle de `synced` pour le même inode
  **ou** quand le plan précédent l'a demandé (`Plan::hash_requests`, chemin et état attendu) ;
  sinon `None` (le moteur demande ce qui lui manque).
- `RemoteObservation::new(racine, nœuds, disparus)` : chaque nœud disparu porte sa preuve
  (`RemoteGone`) ; un nœud absent sans preuve n'est jamais une suppression.
