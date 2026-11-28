# Outils manquants

Journal daté des outils qui auraient été utiles et qui n'étaient pas disponibles (pas de sudo,
pas d'installation de paquets système, pas d'écriture hors du dépôt). Chaque entrée dit ce qui
a été fait à la place, pour que rien ne soit abandonné en silence.

| Date | Outil | Pourquoi il était voulu | Ce qui a été fait à la place |
| --- | --- | --- | --- |
| 2026-11-27 | `shellcheck` | Linter `gate.sh` et les futurs scripts shell. | Scripts gardés minimaux (`set -euo pipefail`, aucune logique), relus à la main. |
| 2026-11-27 | `cargo-deny`, `cargo-audit` | Contrôler automatiquement dans la gate les licences et les avis de sécurité des dépendances (important : le protocole et la crypto reposent sur des crates tiers). `cargo install` écrirait dans `~/.cargo/bin`, hors du dépôt. | Licences relevées à la main avec `cargo info` (tableau dans `RESEARCH.md`). À installer par Louis s'il le souhaite : `cargo install cargo-deny cargo-audit`, puis ajouter l'étape à `gate.sh`. |
| 2026-11-27 | `waybar` | Tester visuellement le module d'état demandé par le brief. Le binaire est absent du `PATH` et `~/.config/waybar/` n'existe pas : la barre de cette machine ne semble pas être waybar. | Le module d'état produira le JSON du protocole « custom module » de waybar, vérifié par des tests sur sa sortie ; l'intégration réelle à la barre est à faire par Louis (voir le ticket du module d'état). Fait au ticket 021 (2026-11-28) : sortie testée ligne à ligne contre le faux serveur, extrait `packaging/waybar-module.jsonc` vérifié par un test (il se lit, ses icônes couvrent chaque `alt`) ; jamais lancé sous un vrai waybar. |
| 2026-11-28 | Écriture de `.cargo/config.toml` | Déclarer le registre cargo officiel de Proton (`rust-registry.proton.me`), plus à jour que le miroir GitHub. L'environnement de la nuit refuse d'écrire ce fichier (« fichier sensible »). | Dépendance git épinglée sur le miroir officiel `ProtonMail/proton-crypto-rs` (vérifiée : se compile sans configuration). Bascule décrite dans `ARCHITECTURE.md` § 2. |
| 2026-11-27 | Épinglage de la toolchain Rust (`rust-toolchain.toml`) | Empêcher qu'une mise à jour de clippy ne fasse passer la gate au rouge sans changement de code. Épingler `1.98.1` fait installer par rustup une seconde toolchain dans `~/.rustup` (constaté puis annulé cette nuit : doublon désinstallé). | Pas d'épinglage : le projet utilise la toolchain `stable` déjà installée (1.98.1). Si une mise à jour de Rust casse la gate, corriger les nouveaux lints ou décider d'épingler. |
