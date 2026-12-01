# 025 — Mise en conformité de tout le code avec le skill `rust-developer`

Depends on: 024

Ajouté le 01/12/2026 par Hermes. Louis l'avait demandé le 28/11 : « la mise en conformité avec
`rust-developer` se fera une fois le dernier ticket fini ».

## Pourquoi

Les tickets 001-021 ont été écrits sans que le prompt nomme le skill `rust-developer` : la moitié
des sessions ne l'ont pas chargé, et le code s'en écarte sur ses règles les plus importantes alors
que la gate est restée verte. Relevé du 01/12 (grep grossier, à refaire proprement) : 28
`Result<_, String>` hors tests, ~300 `unwrap()`/`expect(` (tests intégrés compris, à trier).
Louis lit le code que les agents écrivent pour lui : la conformité au skill fait partie de
« terminé ».

## Travail

1. **Invoque le skill `rust-developer` (outil Skill) avant tout**, puis relis `CLAUDE.md`
   (conventions du projet).
2. **Revue, en lecture seule**, par crate (`engine`, `proton`, `fake-proton`, `pdrive`) : un
   sous-agent (Task) par crate, chacun invoquant d'abord le skill, avec ce format par écart : ID,
   gravité, `[bug]` si c'est un défaut de correction, fichier:ligne, règle du skill citée,
   problème, correction, risque de la correction. Plus une section « Conflits avec les conventions
   du projet » (une décision documentée dans `ARCHITECTURE.md`/`CLAUDE.md` l'emporte sur un défaut
   du skill : signaler, ne pas corriger) et une liste « Vérifié et conforme ».
3. **Tri** (toi) : corriger les bugs et les écarts au risque faible ou moyen, en priorité les
   règles dures du skill — une erreur dédiée par fonction faillible, définie juste au-dessus
   d'elle, jamais partagée ; aucun `Result<_, String>` ; aucun `unwrap`/`expect`/`panic!`/indexation
   en production sauf sous `#[expect(…, reason = "…")]` qui démontre l'infaillibilité ; types
   enveloppes pour les concepts du domaine ; `enum` plutôt que `bool` ou chaînes dans les signatures
   publiques ; fonctions pures, E/S aux frontières ; dépendances justifiées dans le `Cargo.toml`.
   Écarts laissés de côté : seulement avec leur raison, dans les notes (décision produit, conflit
   documenté, risque disproportionné pour la fiabilité de la synchro).
4. **Corriger** crate par crate, `./gate.sh` vert après chaque crate. Aucun test affaibli, supprimé
   ou ignoré pour passer ; un comportement observable qui change est un bug de la refonte.
5. **Garde-fou mécanique dans `gate.sh`** : un script court (dans le dépôt) qui compte, dans le
   code de production (`crates/*/src`, hors `#[cfg(test)]` et hors `fake-proton` si le skill
   l'autorise pour du code de test), les `Result<…, String>`, les `.unwrap()`/`.expect(` sans
   `#[expect` au-dessus, et les `pub fn` qui prennent un `bool` ; la gate échoue si un compteur
   dépasse sa valeur après ce ticket (idéalement 0). Il doit rester simple et lisible.
6. `ARCHITECTURE.md` mis à jour si un type ou un module change de forme.

## Critères d'acceptation

- Rapport de revue consigné dans les notes (compteurs avant/après, écarts corrigés, écarts laissés
  et pourquoi).
- Compteurs du garde-fou à la valeur visée, vérifiés par la gate.
- Comportement inchangé : toute la suite de tests verte, sans modification d'assertion autre que
  les types d'erreur renommés.
- `./gate.sh` vert.

## Fichiers concernés

Tout `crates/`, `gate.sh`, `ARCHITECTURE.md`, `CLAUDE.md` (si une convention change).

## Notes d'implémentation

### Déroulé

- Skill `rust-developer` invoqué, puis revue en lecture seule par cinq sous-agents (chacun ayant
  d'abord chargé le skill) : `engine`, `proton`, `fake-proton`, et `pdrive` en deux moitiés
  (application : CLI, démon, IPC, connexion ; synchro : `sync/`, `local/`, `state.rs`, `remote/`).
  Environ 130 écarts relevés, dont une trentaine de défauts de correction.
- Tri, puis corrections crate par crate par des sous-agents successifs, chacun avec une liste
  fermée (à faire / à laisser et pourquoi) et la consigne de ne toucher aucune assertion hors
  renommage de type d'erreur. Chaque passe s'est terminée avec fmt, clippy et la suite entière
  verts. Ordre suivi : `fake-proton`, puis `engine` (dans un worktree, en parallèle), `proton`,
  `pdrive` synchro, `pdrive` application.
- Garde-fou `conformity.sh` (bash pur, une passe ligne à ligne, appuyé sur la forme que donne
  `cargo fmt`), lancé par `gate.sh` juste après le formatage. Il saute les éléments sous
  `#[cfg(test)]`. Vérifié en injectant une fonction fautive et un module de test fautif : les trois
  compteurs l'attrapent, le module de test est ignoré.

### Compteurs (code de production, `crates/*/src`, `fake-proton` compris)

| Compteur | Avant | Après (limite de la gate) |
|---|---|---|
| `Result<…, String>` | 37 | 0 |
| `.unwrap()`/`.expect(` sans `#[expect]` | 0 (clippy les refusait déjà) | 0 |
| `pub fn` qui prend un `bool` | 4 | 0 |

Hors compteurs : environ 60 types d'erreur partagés par plusieurs fonctions ont été scindés (un
par fonction, juste au-dessus d'elle, sources typées au lieu de `to_string()`). Exemples :
`KeyFactoryError(String)` de `fake-proton` (28 fonctions), `StartError`, `DownloadError`,
`UploadRevisionError`, `SandboxRefusal`, `InvalidId` (un par type d'identifiant),
`SecretServiceError`, `ExchangeError`, `OpenStateError`, `Fetch`, `NotExcludable`. Erreurs
déplacées juste au-dessus de leur fonction. Booléens et chaînes devenus des enums (`Reach`, `Mount`,
`Watching`, `PauseState`, `FileState`, `NotifyState`, `UnitAction`, `ListingFormat`,
`UploadedContent`, `Compression`, `ExcludeCommand`, codes d'API nommés). Types enveloppes
(`DelaySeconds` partout dans `remote_decision`, `RemoteIndex`, `AddressId`, `NameDefect`).
`#[expect(clippy::expect_used, reason = …)]` démontrés pour les sérialisations infaillibles et les
bornes de dates, à la place de replis silencieux.

### Exceptions décidées (ARCHITECTURE § 16)

Seules exceptions admises à « une erreur par fonction » : les erreurs des ports (`RemoteDrive`,
`LocalFs`, `SessionStore`) rendues par leurs adaptateurs ; les erreurs de transport
(`api::SendError`, `session::RequestError`, `RunError` de la CLI) ; l'accumulateur de
l'orchestrateur (`Halt`, `Effecting`) ; `Result<_, Reply>` des aides de route du faux serveur ; les
fonctions qui n'enveloppent qu'un appel système (`Errno`), et les méthodes de `Read`/`Write`.

### Défauts de correction corrigés (chacun prouvé par un test qui échoue sans lui)

- **Moteur** : un nouvel inode sous le nom synchronisé, de même taille et de même mtime
  (`cp -p`, `rsync -t`), passait pour inchangé, et une révision distante pouvait écraser un
  contenu jamais envoyé : il est maintenant jugé sur son SHA-1. Copies de conflit d'une machine
  dont le nom contient `)` non reconnues. Inode partagé par un dossier ou un fichier à lien unique
  accepté. Identifiant inventé (`SyncedId(0)`) dans l'erreur de cycle. Le scan refait son parcours
  si le moteur refuse un inode partagé (lien dur créé pendant le parcours) au lieu d'échouer.
- **`pdrive`, synchro** : `exclude add` pouvait mettre à la corbeille de Proton le dossier exclu
  quand la corbeille XDG rapportait une erreur après l'avoir reçu (réexamen par `removal()`, et
  une exécution termine ou abandonne d'abord une exclusion laissée `removing_local`). Coupure
  réseau pendant une écriture : `Offline` sans entrée `retry`, au lieu d'`Error` avec un recul
  jusqu'à 1 h (l'intention est fermée et les liens marqués à relire, aucun doublon). Un ID invalide
  dans une relecture n'est plus lu comme une absence. Entrées `retry` d'un sujet disparu effacées.
- **`pdrive`, application** : le démon classait l'erreur du dossier de test par comparaison de
  chaînes (un dossier en double donnait `Offline`) ; une session rafraîchie mais non enregistrée
  était perdue en silence par les commandes ponctuelles ; un `stop` pendant `keep_until_saved`
  était perdu ; repli sans socket raté avec un `XDG_RUNTIME_DIR` relatif ; JSON invalide en repli
  de `json_line` ; décalages de fuseau non bornés (débordement) ; ordre de `init` (marqueur avant
  l'identité de la racine, sans test : pas de moyen de faire échouer l'un sans l'autre) ; session
  expirée rendue de la même façon partout.
- **`pdrive-proton`** : une réponse plus grosse que la limite était classée « sans réponse »
  (affichée hors ligne) : `SendError::ResponseTooLarge`, refusée, jamais relancée. Texte d'erreur
  du serveur filtré (contrôle et bidi) avant affichage. Copies du jeton d'accès et des preuves SRP
  effacées (`Zeroizing`). Causes gardées au lieu d'être avalées (`KeptReason`, `UnknownCommit`,
  `BlockCheck`, `ReadBackError`).
- **`fake-proton`** : les blocs d'une révision devenue obsolète pendant un téléchargement étaient
  servis en 404 (le vrai serveur les sert) ; un bloc renvoyé comptait deux fois dans la taille
  chiffrée ; les commandes de test sans compte de connexion ou sans Drive ne faisaient rien en
  silence (elles rendent une erreur) ; une requête au corps illisible n'était pas journalisée.

### Écarts laissés, et pourquoi

- **Défauts dont le correctif touche le schéma, le moteur ou une décision produit** : rangés dans
  `todo/027-defauts-trouves-par-la-revue-025.md`, avec leur reproduction. Le plus grave :
  **restauration héritée perdue après une exécution interrompue** (déplacement d'un côté,
  suppression de l'autre, puis un transfert en échec : les enfants pas encore restaurés partent à la
  corbeille au lieu d'être restaurés), **reproduit dans les deux sens**. Rien n'est détruit (corbeille
  XDG ou Proton), mais « un déplacement bat une suppression » est violé. Aussi : absence prouvée
  malgré un dossier illisible ailleurs (reproduit), garage exécuté alors que la corbeille qu'il
  prépare est retenue, durabilité des renommages de `replace`/`publish`, surveillance perdue sur
  EACCES, clés de signature inactives, définition du brouillon, 401 du stockage, `login` refusé
  pendant que le démon interroge le trousseau.
- **Booléens rendus** (`is_signed_out`, `has_unsaved_session`, `server_proof_matches`,
  `has_pending`, `is_conflict_copy_name`) : prédicats nommés en questions, et les changer
  modifierait des assertions de tests, ce que le ticket interdit.
- **Champs entiers ou booléens publics du faux serveur** (`FakeLink.state`, types d'événements…) :
  ils reflètent le format de l'API, et des assertions les comparent.
- **Champs publics des identifiants du moteur** (`LinkId(pub Arc<str>)`…) et `ConflictTime::new` à
  six entiers : refonte mécanique de tout le workspace pour un gain faible.
- **Chaînes dans les erreurs des ports et dans `Halt`/`SyncError`** : exception documentée.
- **`Box<dyn Error>` des erreurs du magasin de session** : le port est dans `pdrive-proton`,
  l'adaptateur du trousseau dans `pdrive` ; un type associé rendrait le client générique partout.
- **`UnknownReason(String)`** : stocké dans la base ; l'enum demanderait de changer le schéma.
- **Effacement du document de session en mémoire** (secrets dans un `serde_json::Map`) : rangé dans
  027 avec les autres durcissements, pour ne pas toucher à la réécriture de `live-session.json`
  dans cette refonte.

### Tests et comportement

- Aucun test supprimé ni ignoré (0 `#[test]`/`#[ignore]` retiré, aucun `#[ignore]` ajouté),
  24 tests ajoutés. Assertions touchées seulement pour suivre un type : erreurs renommées ou
  imbriquées (`DownloadError::Seen(DownloadSeenError::…)`), `plus(DelaySeconds(3))`,
  `NotifyState`, `open_top`, `NameDefect`, et huit `assert_eq!(x, DraftCleanup::Deleted)` /
  `CommitReadBack::NotCommitted` devenus `assert!(matches!(…))` (leurs raisons typées
  contiennent des erreurs non comparables ; les variantes vérifiées sont unitaires, donc la
  vérification est aussi stricte).
- Sorties de la CLI inchangées octet pour octet, sauf les corrections voulues : les raisons du
  dossier de test et de la racine ne commencent plus par `Error: ` dans l'état du démon ; une
  session expirée se lit `Signed out…` dans `mkdir`, `mv`, `get`, `put`, `rm` ; la réponse trop
  grosse ; le nouvel avertissement de session non enregistrée ; un avertissement si la révocation
  de la session remplacée échoue au `login`. Le JSON de l'IPC et de `status --json` est identique,
  vérifié par un test.
- Documentation : ARCHITECTURE (§ 3, 4, 6, 9, 10, 11, 15, 16), CLAUDE.md (gate, exceptions),
  guide du développeur (gate, conformité), guide d'utilisation (`Offline`, avertissement de
  session), CHANGELOG.

### Essais réels

Aucun. Cette refonte ne change rien à ce que pdrive envoie à Proton, et toute la suite tourne contre
le faux serveur. Le prochain essai réel confirmera la session, l'envoi et le téléchargement après
refonte.

### Limites

- `conformity.sh` est un relevé ligne à ligne, pas un analyseur : il suppose le code formaté par
  `cargo fmt` (la gate formate avant). Une fonction publique qui prend un `bool` sous un alias de
  type, ou un `Result<_, String>` sous un alias, lui échapperait.
- Le worktree temporaire de l'agent du moteur (`.claude/worktrees/`, branche
  `worktree-agent-ade63780994775e38`) n'a pas pu être retiré (commande refusée) : il est ignoré par
  git (`.gitignore`) et peut être supprimé par `git worktree remove --force
  .claude/worktrees/agent-ade63780994775e38 && git branch -D worktree-agent-ade63780994775e38`.
