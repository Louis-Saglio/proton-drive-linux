# 005 — Écritures de métadonnées et garde « bac à sable »

Depends on: 003

## Objectif

Créer un dossier, renommer, déplacer, mettre à la corbeille et restaurer, exactement comme les
clients officiels ; et la **garde bac à sable** qui, en mode essai, interdit localement toute
écriture hors de `proton-drive-linux-tests/`. Premier essai réel en écriture : créer ce dossier.

## Contexte

- `ARCHITECTURE.md` § 4.5, 14.
- Note 02 § 9 (payloads exacts : création de dossier — génération de la clé de nœud, phrase
  secrète, `NodeHashKey`, signatures ; renommage avec `OriginalHash` ; déplacement avec
  rechiffrement de la phrase secrète, nouveau `Hash`, `NameSignatureEmail` ; corbeille et
  restauration par lots, réponses 1001 par lien), § 12 (codes 2500, 2501, 2000).
- Note 12 § 4.3 (B46/B121 : renommer juste après un déplacement échoue si l'état local du nom est
  périmé ; un seul `move-multiple` portant le nom cible ; pas de remplacement atomique).
- Heure serveur pour dater les clés générées (ARCHITECTURE § 4.1).

## Travail

1. `create_folder(parent, nom)`, `rename(nœud, nouveau_nom)`, `move_node(nœud, nouveau_parent,
   nom_cible)`, `trash(nœuds)`, `restore(nœuds)`, avec erreurs typées (nom déjà pris → avec le
   `LinkID` en conflit si fourni ; parent introuvable ; désynchronisé 2000). Les résultats par lot
   sont rendus nœud par nœud. **Aucune** méthode de suppression définitive ni de vidage de
   corbeille.
2. Garde `Sandbox` : un `DriveClient` construit avec `Sandbox::TestFolder(link_id)` refuse, avant
   toute requête, une écriture dont la cible (ou la destination) n'a pas ce dossier pour ancêtre
   (vérifié en remontant les `parent_link_id` relus, jamais par nom) ; et refuse les téléchargements
   hors du dossier (utilisé à partir du ticket 006). La création du dossier de test lui-même à la
   racine est la seule exception, explicite et nommée.
3. Faux serveur : routes correspondantes, **strictes** : unicité des `Hash` dans un dossier (2500),
   `OriginalHash` obligatoire et vérifié (2000), signatures et e-mails présents, parent actif ;
   événements non requis ici.
4. CLI de diagnostic : `pdrive mkdir`, `pdrive mv`, `pdrive rm` (corbeille).
5. Essai réel `live_metadata.rs` (`#[ignore]`) : crée `proton-drive-linux-tests/` à la racine s'il
   n'existe pas ; dedans, crée `run-<horodatage>/a`, renomme `a` en `b`, crée `c`, déplace `b` dans
   `c`, met `c` à la corbeille, la restaure, puis remet `run-<horodatage>` à la corbeille (le
   dossier de test lui-même reste). Vérifie chaque étape par relecture.

## Critères d'acceptation

- Contre le faux serveur : chaque opération, ses cas d'erreur, un déplacement suivi d'un renommage
  immédiat, et la création d'un dossier relisible par la fabrique de comptes (preuve que clés,
  phrase secrète et signatures sont correctes).
- La garde refuse (test) : renommer un nœud de la racine, déplacer un nœud du dossier de test vers
  la racine, mettre à la corbeille la racine ou le dossier de test lui-même, télécharger hors du
  dossier — sans qu'aucune requête n'atteigne le faux serveur.
- Essai réel lancé une fois, résultat consigné (et, s'il a réussi, Louis pourra voir le dossier
  dans l'application web). `./gate.sh` vert.

## Fichiers concernés

`crates/proton/src/{drive.rs,crypto.rs,sandbox.rs}`, `crates/proton/tests/live_metadata.rs`,
`crates/fake-proton/src/`, `crates/pdrive/src/`.

## Hors périmètre

Envoi et téléchargement de contenu (006–008).

## Hérité du ticket 003

- `crypto::name_hash(&NameHashKey, nom)` (vérifié sur les vecteurs du SDK recalculés à part) ;
  la clé de hachage d'un dossier : `UnlockedFolder::hash_key()` (`Err(HashKeyError)` si absente
  ou indéchiffrable : refuser alors toute écriture dans ce dossier). La clé du dossier
  (`UnlockedFolder::key`, privée au crate) sert de clé parente pour chiffrer nom et phrase secrète.
- Les routes d'écriture s'ajoutent à `api::ALLOWED_ROUTES` avec `Effect::Writes` (jamais rejouées).
- Le faux serveur (`fake-proton/src/drive.rs`, `DriveBuilder`) calcule déjà `NameHash` avec son
  propre HMAC ; l'unicité des `Hash` par dossier reste à y faire respecter (2500).
- Les clés de session du nom et de la phrase secrète ne sont pas encore conservées (renommage et
  déplacement doivent réutiliser celle du nom, note 02 § 4.3) : `crypto::decrypt_and_verify` et
  `unlock_with_encrypted_passphrase` sont à compléter pour les rendre.

## Hérité du ticket 004

- Essai réel de lecture passé (28/11) : `proton-drive-linux-tests/` **n'existe pas** à la racine,
  aucun nœud de ce nom parmi les enfants listés (quel que soit son type ou son état). La racine ne
  contient que 5 fichiers, aucun dossier : la forme d'un **dossier enfant** réel (son `XAttr`,
  son `NodeHashKey`, `Folder.IsImported`…) n'a jamais été vue. Le test réel de ce ticket devrait
  relire le dossier créé et comparer sa forme à celle du faux serveur, avec les outils de
  `crates/proton/tests/live_read.rs` (`record_shape`, `compare_shapes` : noms de champs et types
  JSON, jamais les valeurs ; à déplacer dans `tests/common/` s'ils servent à plusieurs essais).
- Identifiants du faux serveur : `fake_proton::realistic_id` (88 caractères, `==` final, comme les
  vrais) ; le faux serveur refuse un `=` non encodé dans `AnchorID`. Faire de même pour tout
  nouvel identifiant fabriqué par le faux serveur.
- Le serveur réel répond `Code` 1000 au lot `links` ; `AnchorID` est présent même sur la dernière
  page. Racine de « Mes fichiers » : pas de `XAttr`, `Sharing` nul.
- `tests/live_read.rs::stop_on_request_error` est la règle d'arrêt (9001, 401 après
  rafraîchissement, réponse inattendue) ; la reprendre telle quelle.
