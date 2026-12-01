#!/usr/bin/env bash
# Contrôle de qualité complet. Sort en erreur dès qu'une étape échoue.
# Usage : ./gate.sh
set -euo pipefail
cd "$(dirname "$0")"

step() { printf '\n== %s ==\n' "$*"; }

step "Formatage (cargo fmt --check)"
cargo fmt --all -- --check

# `--locked` : le Cargo.lock commité doit correspondre aux manifestes, sinon une
# dépendance pourrait changer de version sans que personne ne l'ait relue.
step "Conformité au skill rust-developer (conformity.sh)"
./conformity.sh

step "Lint (clippy, warnings = erreurs, toutes cibles)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "Build (toutes cibles)"
cargo build --workspace --all-targets --locked

step "Tests"
cargo test --workspace --locked

printf '\nGate verte.\n'
