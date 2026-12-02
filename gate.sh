#!/usr/bin/env bash
# Full quality gate. Exits with an error as soon as a step fails.
# Usage: ./gate.sh
set -euo pipefail
cd "$(dirname "$0")"

step() { printf '\n== %s ==\n' "$*"; }

step "Formatting (cargo fmt --check)"
cargo fmt --all -- --check

step "Conformity to the rust-developer skill (conformity.sh)"
./conformity.sh

# `--locked`: the committed Cargo.lock must match the manifests, otherwise a dependency could
# change version without anyone having reviewed it.
step "Lint (clippy, warnings = errors, all targets)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "Build (all targets)"
cargo build --workspace --all-targets --locked

step "Tests"
cargo test --workspace --locked

# The two tests that load the bar plugin in Quickshell need Omarchy: ignored by default, run
# here where it is installed, and said to be skipped elsewhere.
if command -v qs >/dev/null && [[ -d /usr/share/omarchy/shell ]]; then
    step "Omarchy bar plugin, loaded by Quickshell"
    cargo test -p pdrive --test omarchy_plugin --locked -- --ignored
else
    step "Omarchy bar plugin in Quickshell: skipped (Omarchy is not installed here)"
fi

printf '\nGate green.\n'
