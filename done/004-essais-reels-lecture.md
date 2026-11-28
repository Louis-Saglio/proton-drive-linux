# 004 — Essais réels : lecture (identité, clés, listing de la racine)

Depends on: 003

## Objectif

Valider sur le vrai compte de Louis, en lecture seule, toute la chaîne 001–003 : session importée,
rafraîchissement, clés, amorçage du Drive, listing de la racine de « Mes fichiers » avec noms et
métadonnées. Corriger le code et durcir le faux serveur avec tout écart constaté.

## Règles (BRIEF.md, section « Essais sur le vrai compte de Louis » — à relire avant de commencer)

- Session : `PDRIVE_LIVE_SESSION=$HOME/.config/hermes-proton-drive/live-session.json`. Jamais de
  connexion SRP, jamais de nouvelle session. Le fichier est réécrit à chaque rafraîchissement.
- **Lecture seule dans ce ticket.** Lister les noms et métadonnées de la racine est permis ;
  **ne télécharger, ne déchiffrer et n'afficher le contenu d'aucun fichier.** (Les noms ne sont
  affichés que dans le rapport de test local, pas dans les notes commitées : n'écrire dans les notes
  que des comptes et des types.)
- N'afficher aucun jeton, aucune clé, rien du contenu de `live-session.json`.
- Arrêt immédiat des essais réels sur : 9001, 401 après rafraîchissement, réponse inattendue. Le
  noter dans ce ticket (section « Résultats des essais réels ») et continuer le travail contre le
  faux serveur.
- Tests `#[ignore]`, hors `gate.sh`, `--test-threads=1`.

## Travail

1. Test `crates/proton/tests/live_read.rs` : identité, clés, amorçage, listing de la racine ;
   vérifie que chaque nœud a un nom déchiffré ou une erreur explicite, un type, et pour un fichier
   un `RevisionID` ; compte les signatures valides/invalides ; vérifie l'existence (ou non) de
   `proton-drive-linux-tests/` (sans le créer : c'est le ticket 005).
2. Chaque écart avec le faux serveur (forme d'une réponse, champ manquant, code d'erreur, en-tête)
   devient une correction du faux serveur **et** un test hors ligne qui l'aurait détecté.
3. Ajouter en tête de `docs/premier-essai.md` (créer le fichier si besoin, il sera complété par le
   ticket 024) une section « Ce qui a été vérifié sur le vrai compte » datée.

## Critères d'acceptation

- L'essai réel passe, ou son échec est documenté précisément (étape, code, sans secret) avec la
  décision prise.
- Le résultat est consigné : nombre de nœuds listés, nombre d'erreurs de déchiffrement, signatures,
  refresh observé ou non, temps total.
- Les écarts découverts sont couverts par des tests hors ligne. `./gate.sh` vert.

## Fichiers concernés

`crates/proton/tests/live_read.rs`, `crates/proton/src/`, `crates/fake-proton/src/`,
`docs/premier-essai.md`.

## Hérité du ticket 003

- `pdrive ls [--long] [/chemin]` et `drive::{open_my_files, list_folder, resolve_path}` existent ;
  le test réel peut s'appuyer sur ces fonctions (et `pdrive ls --long /` donne une vue d'ensemble,
  mais ses noms ne vont pas dans les notes commitées).
- Hypothèses à confronter au vrai serveur (chacune est une règle `[S]` du faux serveur ou un refus
  strict du client) : identifiants dans `[A-Za-z0-9_=-]{1,256}` (sinon la réponse est refusée) ;
  `AnchorID` accepté encodé `%3D` ; taille réelle des pages de `children` (faux : 150) ; présence ou
  non des enfants à la corbeille et des brouillons dans `children` ; seuls `State` 0/1/2 et `Type`
  1/2 rencontrés (un autre fait échouer le listing) ; `NodeHashKey` présent sur chaque dossier ;
  forme de `my-files` (racine dans `Link`, `ParentLinkID` nul) ; `SignatureEmail` des nœuds de
  Louis = une de ses adresses (sinon signatures `unknown signer`).
- Le limiteur (10 requêtes/s, rafales de 20) s'applique : un listing de la racine fait 1 page +
  1 lot, soit une poignée de requêtes avec l'identité, les clés et l'amorçage.

## Notes d'implémentation

Fait (28/11) :

- **`crates/proton/tests/live_read.rs`** : l'essai réel `reading_my_files_on_the_real_account`
  (`#[ignore]`) enchaîne `core/v4/users`, déverrouillage des clés, `open_my_files`, `list_folder`
  de la racine, puis trois sondes brutes en lecture (`my-files`, `children`, `links` des enfants
  listés) et, en **dernière** requête, une sonde `AnchorID` (= premier enfant, encodé `%3D`). Il
  compte par nœud type, état, erreurs de nom / clé / attributs / clé de hachage, révision, champs
  d'attributs connus, et les signatures par partie (valide, invalide, non signée, signataire
  inconnu, absente) ; il cherche `proton-drive-linux-tests` par nom exact, sans rien créer. Il
  n'imprime ni nom, ni identifiant, ni jeton : des comptes, des types, et la **forme** de chaque
  réponse (chemins des champs et types JSON, jamais les valeurs), comparée à celle d'un faux
  serveur de référence (dossier, sous-dossier, deux fichiers). Arrêt au premier 9001, 401 après
  rafraîchissement ou réponse inattendue (`stop_on_request_error`, repris de `live_keys`).
- **Répétition dans la gate** : le même rapport tourne contre le faux serveur
  (`rehearsal_against_the_fake_server`, `the_sandbox_is_found_by_exact_name_only`,
  `shapes_name_paths_and_types_without_values`) : l'essai réel n'a lieu qu'une fois par ticket,
  il ne devait pas être perdu sur un bogue du test lui-même.
- **Faux serveur durci** d'après les écarts constatés (règles marquées `[O]`, nouvelle étiquette
  « observé par nos essais réels », documentée en tête de `fake-proton/src/lib.rs`) :
  identifiants à la forme des vrais (`realistic_id` : 88 caractères, `==` final) ; `AnchorID`
  présent aussi sur la dernière page ; `AnchorID` non encodé (`=` brut) refusé `[S]` ; racine
  sans `XAttr` ; `Sharing` nul ; `InviteeSharePassphraseSessionKeySignature` et
  `InviterSharePassphraseKeyPacketSignature` nuls sur le partage ; `Photo` nul sur la révision ;
  `DriveBuilder::file_without_attributes` (révision sans `XAttr`).
- **Tests hors ligne qui auraient détecté chaque écart** (`crates/proton/tests/drive.rs`) :
  `every_page_of_children_is_read` (exactement 5 pages : un client qui suivrait l'`AnchorID` de
  la dernière page en enverrait une 6e ; ancres encodées `%3D%3D`, aucun `=` brut),
  `a_single_page_with_an_anchor_but_no_more_is_the_whole_listing`,
  `a_file_without_extended_attributes_is_listed_with_its_metadata_unknown`,
  `the_root_of_my_files_has_no_extended_attributes_like_the_real_one` ; et dans `fake-proton`,
  `realistic_ids_look_like_the_real_ones`. Le client n'avait besoin d'aucune correction : il
  s'arrêtait déjà sur `More`, encodait déjà `=` et rendait déjà des attributs absents comme
  inconnus ; ces tests le verrouillent.
- **`docs/premier-essai.md`** créé, avec la section datée « Ce qui a été vérifié sur le vrai
  compte » (tickets 001, 002, 004) ; le ticket 024 le complétera.

## Résultats des essais réels

Lancé une fois, le 28/11, commande de `CLAUDE.md` avec `--nocapture` : **réussi**.

- Clés : 1 clé utilisateur, 5 clés d'adresse sur 5 adresses, 0 échec.
- « Mes fichiers » : signature du partage valide ; racine = dossier actif, nom, clé et clé de
  hachage déchiffrés, signatures valides (clé, nom, clé de hachage), sans attributs étendus.
- Racine : **5 nœuds listés**, tous des fichiers actifs, chacun avec une révision ; **0 erreur de
  déchiffrement** (noms, clés, attributs) ; signatures : clés de nœud 5/5 valides, noms 5/5
  valides, attributs 4 valides + 1 absent (le fichier sans `XAttr`), 0 invalide, 0 signataire
  inconnu (`SignatureEmail` = une adresse du compte, hypothèse confirmée). Taille, SHA-1 et date
  connus pour 4 fichiers sur 5.
- `proton-drive-linux-tests/` : **absent**.
- Page brute de `children` : 5 identifiants de 88 caractères, tous terminés par `=`,
  `More = false`, `AnchorID` **présent** malgré tout ; `Code` 1000 sur `my-files`, `children` et
  `links`.
- `AnchorID` = premier enfant, encodé `%3D` : accepté, page = les enfants suivants (sémantique
  « après cet ID », celle du faux serveur).
- **Aucun rafraîchissement** (le jeton d'accès était valide) ; 9 requêtes ; **0,6 s** au total.
- Aucun 429, aucun 9001, aucune réponse inattendue.
- Écarts de forme relevés (tous traités ci-dessus, sauf mention) : `my-files` — `Link.Folder.XAttr`
  nul, `Link.Sharing` nul, deux champs de signature d'invitation nuls ; `children` — `AnchorID`
  chaîne sur la dernière page ; `links` — `File.ContentKeyPacket`, `File.ContentKeyPacketSignature`,
  `ActiveRevision.ManifestSignature` (**reportés au ticket 006**, qui fabriquera de vrais paquets de
  clé et manifestes), `ActiveRevision.Photo` nul, `ActiveRevision.XAttr` parfois nul. Les écarts
  restants (`Folder.*` dans `links`) viennent seulement de l'absence de dossier à la racine.

Hypothèses du ticket 003 : confirmées — format des identifiants, `AnchorID` encodé `%3D`, forme de
`my-files` (racine dans `Link`, `ParentLinkID` nul), `NodeHashKey` sur la racine, seuls `Type` 1/2
et `State` 1 rencontrés, `SignatureEmail` du compte, limiteur (9 requêtes, aucune attente
visible). **Non vérifiables sur ce compte** (racine de 5 fichiers sans dossier, sans brouillon ni
corbeille visibles) : taille réelle des pages de `children`, présence des enfants à la corbeille et
des brouillons, `NodeHashKey` d'un dossier enfant. Le faux serveur garde pour elles ses règles
`[S]` (plus strictes) ; le ticket 005 verra la forme d'un dossier réel.

Choix :

- La sonde `AnchorID` est la dernière requête : si le serveur l'avait refusée, rien d'autre ne
  serait parti après (règle d'arrêt du BRIEF), et le refus aurait été rapporté, pas paniqué.
- Les noms des fichiers de Louis ne sont imprimés nulle part, même dans le rapport local : la
  recherche du dossier de test se fait par comparaison, le reste n'en a pas besoin.
- L'essai n'a pas été relancé après le durcissement du faux serveur (une fois par ticket) ; la
  répétition hors ligne garantit que le rapport fonctionne toujours.
- Fichier sans SHA-1 distant : décision écrite dans ARCHITECTURE § 6.2 (une révision différente
  compte comme un changement de contenu ; jamais « même contenu » déduit d'une absence) ; la
  vérification de son téléchargement est à décider au ticket 006 (proposition dans le ticket).

Limites :

- Aucune pagination réelle observée (5 enfants) : la taille des pages reste inconnue.
- `pdrive ls` n'a pas été lancé sur le vrai compte (il passe par les mêmes fonctions que l'essai,
  et ses noms n'auraient rien appris de plus).

ARCHITECTURE.md mis à jour (§ 4.5 constats réels, § 6.2 SHA-1 distant inconnu, § 14 résultat de
l'essai, § 15 étiquette `[O]`, identifiants réalistes et comparaison de forme). Tickets 005 et 006
complétés d'une section « Hérité du ticket 004 ».
