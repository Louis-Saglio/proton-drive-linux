# 007 — Envoi d'un nouveau fichier (`pdrive put`)

Depends on: 006

## Objectif

Envoyer un nouveau fichier exactement au format des clients officiels actuels (« crypto 1.5 » :
PKESK v6, SEIPDv2 AES-GCM), en flux et en mémoire bornée, avec jeton de vérification par bloc,
manifeste signé et attributs étendus ; le fichier doit être relisible par notre téléchargement **et**
par les clients officiels.

## Contexte

- `ARCHITECTURE.md` § 4.4, 4.5, 8.2.
- Note 03 : § 2 (qui chiffre et signe quoi), § 3 (séquence complète), § 4 (blocs, jeton de
  vérification), § 5 (miniatures : facultatives), § 6 (validation, manifeste, xattr), § 9, § 12,
  § 13, § 14 (divergences JS/C#), § 15.
- Note 06 § 1.3 (AEAD dans `proton-rpgp` : `HAZARD_AEAD_PROFILE`, `SessionKey::generate_for_seipdv2`,
  signature détachée chiffrée partageant la clé de session), § 3 (table des opérations), pièges
  (heure serveur − 60 s pour les clés).
- Note 08 § 5.1 (contrôles du serveur à reproduire, lignes 9–28) ; issue SDK #74 (bloc refusé sans
  jeton de vérification).
- RESEARCH § 2.2 : rclone a produit des fichiers illisibles par le web en se trompant de format.

## Travail

1. `upload_new(parent, nom, source: impl Read, taille, mtime) -> UploadedFile { link_id,
   revision_id, sha1 }` : génération de la clé de nœud (profil AEAD, datée à l'heure serveur − 60 s),
   phrase secrète chiffrée pour la clé du parent et signée, nom chiffré et `Hash`, clé de contenu
   SEIPDv2, `ContentKeyPacket` et sa signature, brouillon avec notre `ClientUID`, code de
   vérification, blocs de 4 Mio chiffrés et signés (au plus deux en vol), jeton de vérification,
   URLs de stockage, `POST` multipart avec `pm-storage-token`, validation avec manifeste signé et
   xattr (taille, mtime, tailles de blocs, SHA-1 calculé pendant la lecture).
2. Échec en cours d'envoi (avant validation) : supprimer **notre** brouillon (au mieux), rendre une
   erreur typée. Réponse de validation perdue : ne **pas** rejouer ; relire le nœud et dire
   « validé » ou « non validé » (l'appelant décide).
3. Faux serveur, strict : jeton de vérification exigé et vérifié, index de blocs consécutifs depuis 1,
   SHA-256 des blocs recalculés et comparés au manifeste, `ManifestSignature` non vide, unicité du
   `Hash` y compris des brouillons (2500 avec `Details`), taille de bloc maximale, bloc vide refusé.
4. Test d'interopérabilité croisée : un fichier envoyé par nous est relu par la fabrique de comptes du
   faux serveur (implémentation indépendante sur `proton-rpgp`) : clé de nœud, nom, contenu,
   manifeste, xattr.
5. `pdrive put <fichier_local> /dossier/distant` (garde bac à sable respectée en mode essai).

## Critères d'acceptation

- Contre le faux serveur : tailles 0, 1, 4 Mio, 4 Mio + 1, 10 Mio ; aller-retour `put` puis `get`
  identique octet pour octet ; nom déjà pris → erreur typée ; coupure pendant un bloc → brouillon
  nettoyé, aucun fichier visible ; réponse de validation perdue → pas de doublon.
- Le paquet de clé de contenu est un PKESK v6 et les blocs sont en SEIPDv2 (test sur les paquets).
- Mémoire bornée sur un fichier de 64 Mio (comme en 006).
- `./gate.sh` vert. (Essai réel au ticket 009.)

## Fichiers concernés

`crates/proton/src/{upload.rs,crypto.rs,drive.rs}`, `crates/fake-proton/src/`, `crates/pdrive/src/`.

## Hors périmètre

Nouvelle révision d'un fichier existant (008), miniatures, chemin « petit fichier » en une requête.

## Hérité du ticket 005

- Primitives en place dans `crypto.rs` : `generate_node_key` (P1+P2+P3, datée heure serveur −60 s,
  sans préférence AEAD : la clé d'un **fichier** doit, elle, annoncer AEAD — ajouter une variante,
  note 02 § 3.2), `encrypt_signed` (P4), `encrypt_with_detached_signature` (P5),
  `session_key_of` (P6), `random_passphrase` (P1). Signataire : `share_signer` (`drive.rs`, clé
  primaire de l'adresse du partage) ; e-mail en `SignatureAddress` pour un fichier (note 02 § 9.1).
- Chaque écriture passe par `DriveClient` et sa garde (`precheck_destination` puis
  `check_sandbox`) ; l'envoi doit faire de même (destination `Reach::BelowOrSelf`).
- Le faux serveur vérifie la forme des écritures (`fake-proton/src/writes.rs` : champs inconnus
  refusés, armures, e-mails du compte, unicité des `Hash` y compris brouillons) et
  `fake_proton::inspect_node` relit un nœud avec `proton_rpgp` seul : l'étendre au paquet de clé
  de contenu et aux xattr de révision.

## Hérité du ticket 006

- Le téléchargement vérifié existe (`DriveClient::download`, `crates/proton/src/drive/download.rs`)
  et sert d'oracle à l'aller-retour `put` puis `get` : il exige un manifeste signé valide
  (miniatures triées par type puis blocs par indice), des indices consécutifs depuis 1, et compare
  taille et SHA-1 aux xattr. Ce que l'envoi écrit doit passer par lui sans avertissement
  (`DownloadReport` : `declared_size`/`declared_sha1` = `Matched`, `content_key_signature` =
  `Valid`).
- Côté crypto, seules les opérations de lecture existent (`decrypt_content_key`,
  `verify_content_key`, `decrypt_block`). Les appels `proton-rpgp` de l'écriture sont déjà
  exercés par la fabrique du faux serveur (`fake-proton/src/drive.rs`, `file_node`) :
  `SessionKey::generate_for_seipdv2(AES256, …)`, `Encryptor::encrypt_session_key` (PKESK v6 même
  vers une clé v4), signature détachée de `export_bytes()` par la clé du fichier,
  `Encryptor::with_session_key(..).encrypt_raw(bloc, Unarmored)` (paquet de données seul).
- Le faux serveur sert déjà la lecture (`GET …/revisions/{r}` paginé, `storage/blocks` avec
  `pm-storage-token`, 404 sur jeton expiré) ; l'envoi y ajoute `POST drive/blocks`, le `POST`
  multipart vers le stockage et la validation, et doit remplir les mêmes `FakeRevision.blocks`
  (condensat = SHA-256 calculé par le serveur à la réception) pour que `get` relise ce que `put`
  a écrit. `FakeProton::change_drive` et `change_drive_at_fetch` permettent les injections.
- Mémoire : le test `crates/proton/tests/download_memory.rs` (pic de RSS remis à zéro par
  `/proc/self/clear_refs`, seul dans son binaire) sert de modèle pour la borne de l'envoi ; le
  téléchargement mesure ≈ 25 Mio, faux serveur compris.
- Garde du stockage : `api::BlockUrl` (HTTPS `*.proton.me`, ou la base du faux serveur) vaut aussi
  pour les URLs d'envoi.

## À faire d'abord (ajouté par Hermes, 28/11 02:45)
Le gate est passé au ROUGE une fois après le ticket 006 : `crates/proton/tests/download_memory.rs` a mesuré une croissance de 35 952 Kio pour une borne de 32 Mio, alors qu'il passe 3 fois sur 3 lancé seul et que le gate complet est repassé vert. La machine est très chargée cette nuit (une dizaine d'agents). Un test mesuré sur le RSS du processus est instable. Rends-le déterministe, par exemple en comptant les octets alloués avec un allocateur global de test plutôt que le RSS, et garde une borne qui prouve bien « quelques blocs au plus ». Ne te contente pas d'élargir la borne.

## Notes d'implémentation

### Fait d'abord : test de mémoire déterministe
- `download_memory.rs` ne mesure plus le RSS mais les **octets du tas** : allocateur global de
  test `peak_alloc` (0.3, MIT, sans dépendance, dev-dependency de `pdrive-proton` ; l'écrire
  nous-mêmes demandait `unsafe`, interdit). Pic remis à zéro juste avant le transfert. Mesuré :
  20 801 Kio pour 64 Mio, **identique à l'octet près** d'un essai à l'autre (faux serveur compris :
  sa copie du bloc servi compte). Borne : 6 blocs (24 Mio), soit « quelques blocs » ; tenir le
  fichier en prendrait 64.

### Envoi (`crates/proton/src/drive/upload.rs`)
- `DriveClient::upload_new(dossier, nom, source: impl Read, taille, mtime, &ClientUid) ->
  UploadedFile { link_id, revision_id, size, sha1, blocks, confirmed }`. Séquence et règles :
  ARCHITECTURE § 4.5. Format : clé de fichier v4 qui annonce `SEIPDv2` (`HAZARD_AEAD_PROFILE`),
  clé de contenu `SEIPDv2` AES-256-GCM dans un PKESK v6, blocs = paquet de données seul, signature
  détachée par la clé d'adresse, `EncSignature` à la C# (clé de session neuve, non AEAD), manifeste
  signé, xattr compressés et signés.
- Chaque bloc est **déchiffré avant envoi** avec la clé de contenu rendue par le serveur
  (`/verification`) et comparé au clair lu (contrôle du SDK JS) ; un écart → rechiffré une fois,
  puis arrêt.
- Échec avant validation (ou validation refusée par un 4xx) → suppression de **notre** brouillon,
  seulement s'il est relu comme brouillon (`DraftCleanup`). Réponse de validation perdue →
  relecture : `Ok(confirmed: ReadBack)` si notre révision est active, sinon
  `CommitUnconfirmed { NotCommitted | Unknown }`, brouillon laissé, rien n'est rejoué.
- Décision d'architecture : `delete_multiple` (suppression définitive) n'entre **pas** dans la
  liste blanche : `Route::new` le refuse toujours (le test existant est inchangé) ; seul
  `Route::delete_own_drafts`, `pub(crate)`, le construit, pour ce seul usage.
- Envoi au stockage (`api::MultipartBlock`) : bloc chiffré écrit directement dans le corps
  multipart (aucune copie), réessayé comme une lecture (mêmes octets, même case), 404 → nouvelle
  URL une fois par bloc. `POST drive/blocks` et la validation ne sont jamais rejoués.
- `ModificationTime::from_unix` / `to_rfc3339` (format `toISOString`).
- `pdrive put <local> </distant>` : comme cp(1), jamais sur un nom pris, bac à sable en session
  importée, `fstat` avant/après pour signaler un fichier modifié pendant l'envoi.

### Faux serveur (`crates/fake-proton/src/upload.rs`)
- Brouillon, vérification (code aléatoire par brouillon), `drive/blocks` (`Verifier` exigé),
  stockage (jeton vérifié 200501, bloc vide 2003, taille max, cohérence PKESK v6 ↔ SEIPD v2),
  validation (blocs annoncés = reçus, consécutifs depuis 1, **signature du manifeste vérifiée** avec
  la clé publique de l'adresse sur les SHA-256 calculés à la réception), `delete_multiple` réservé
  aux brouillons. Chaque règle porte sa source (`[V]`/`[R]`/`[S]`, numéros du tableau 5.1 de la
  note 08) et a son test unitaire.
- `inspect_file` : relecture indépendante (proton-rpgp seul) de tout ce que pdrive écrit.
- `Fault::AnswerLate`, `fault_matching`, `discard_uploaded_content`.

### Tests (critères d'acceptation)
- `tests/upload.rs` : tailles 0, 1, 4 Mio, 4 Mio + 1, 10 Mio, aller-retour `upload_new` puis
  `download` identique (rapport `Matched`/`Matched`/`Valid`) ; relecture indépendante ; PKESK v6
  et blocs SEIPDv2 sur les octets ; nom pris (fichier et brouillon) → `AlreadyExists` ; coupure
  pendant le 2e bloc → brouillon supprimé, rien de visible ; fichier qui change pendant la lecture
  (plus court, plus long, erreur de lecture) → rien de validé ; réponse de validation perdue →
  relue, une seule validation, pas de doublon ; validation perdue avant d'avoir eu lieu →
  `NotCommitted` ; URL expirée renouvelée une fois ; bac à sable.
- `tests/upload_memory.rs` : 64 Mio envoyés, 20 856 Kio de pic de tas (borne 6 blocs).
- `pdrive/tests/cli.rs` : `put` puis `get` identique ; refus hors du dossier de test, nom pris,
  dossier local, fichier absent.
- `./gate.sh` vert.

### Limites connues
- **Pas d'essai réel** (prévu au ticket 009 par ce ticket) : rien n'a été envoyé au compte de
  Louis cette nuit ; points à observer listés dans `todo/009` (« Hérité du ticket 007 »).
- Séquentiel (un bloc à la fois) ; parallélisme au ticket 022. Pas de miniatures, pas de chemin
  « petit fichier », `MIMEType` toujours `application/octet-stream`.
- `ClientUid` de `pdrive put` aléatoire à chaque appel (pas de base d'état) ; un brouillon
  orphelin (crash, `DraftUnknown`, `CommitUnconfirmed`) bloque le nom jusqu'au ticket 008, qui en
  hérite (avec le décodage des `Details` de brouillon dans `ApiFailure`).
- `ChecksumVerified` toujours `false` (le SHA-1 vient de la lecture même).
- `XAttr` limité à 65 535 octets : `BlockSizes` d'un fichier de plus de ~30 Gio à vérifier (022).
