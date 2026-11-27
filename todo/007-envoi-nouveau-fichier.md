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
