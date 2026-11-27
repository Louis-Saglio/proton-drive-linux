# 024 — Documentation : `docs/premier-essai.md` et `README.md`

Depends on: 020, 021, 023

## Objectif

Permettre à Louis de faire seul, demain, son premier essai réel avec sa propre connexion, en
commençant par les opérations sans risque, puis d'installer et d'utiliser `pdrive` au quotidien.

## Travail

1. `docs/premier-essai.md` (en français), complété à partir de ce que les tickets d'essais réels
   (004, 009, 016, 023) y ont déjà consigné :
   - prérequis, construction (`cargo build --release`), où va quoi (`~/.local/state/pdrive`,
     trousseau, `.pdrive/` dans le dossier) ;
   - étape 1, sans risque : `pdrive login` (SRP + TOTP ; quoi faire sur une demande de vérification
     humaine, sur un blocage 2028 : attendre 24 h sans réessayer), `pdrive whoami`, `pdrive ls /` ;
   - étape 2, lecture : `pdrive get` d'un fichier du dossier de test ;
   - étape 3, dossier de test : `pdrive init --local ~/ProtonDriveTest --remote
     /proton-drive-linux-tests`, `pdrive sync --once`, scénario guidé (créer, éditer, conflit,
     supprimer, retrouver dans la corbeille Proton et dans la corbeille de Nautilus) et ce qu'il faut
     vérifier dans l'application web (fichiers `a-verifier-par-louis/`, SHA-256) ;
   - étape 4, démon : unité systemd, `pdrive status`, module waybar ;
   - étape 5 seulement ensuite : synchronisation de tout « Mes fichiers » vers `~/ProtonDrive`
     (fusion, rien n'est supprimé ; ce qu'il faut regarder), avec la sauvegarde
     `~/Backups/proton-drive/` comme filet ;
   - comment arrêter, revenir en arrière, signaler un problème (journal :
     `journalctl --user -u pdrive`), `pdrive reset`.
2. `README.md` (en français) : ce que fait `pdrive` et ce qu'il ne fait pas, mention « application
   tierce, non prise en charge par Proton », installation, configuration, commandes, waybar,
   sécurité (ce qui est stocké où), limites connues, liens vers `ARCHITECTURE.md`, `RESEARCH.md`.
3. Relire `ARCHITECTURE.md` et le mettre en accord avec ce qui a été réellement construit.

## Critères d'acceptation

- Chaque commande citée dans les deux documents existe et a été exécutée au moins une fois contre le
  faux serveur (un test de bout en bout parcourt les étapes 1 à 4 avec le faux serveur).
- `./gate.sh` vert.

## Fichiers concernés

`docs/premier-essai.md`, `README.md`, `ARCHITECTURE.md`, `crates/pdrive/tests/premier_essai.rs`.
