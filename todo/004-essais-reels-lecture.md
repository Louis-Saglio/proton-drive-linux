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
