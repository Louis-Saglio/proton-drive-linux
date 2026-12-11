#!/usr/bin/env bash
# Full quality gate. Exits with an error as soon as a step fails.
# Usage: ./gate.sh
set -euo pipefail
cd "$(dirname "$0")"

step() { printf '\n== %s ==\n' "$*"; }

step "Formatting (cargo fmt --check)"
cargo fmt --all -- --check

step "Conformity to the Rust conventions (conformity.sh)"
./conformity.sh

# `--locked`: the committed Cargo.lock must match the manifests, otherwise a dependency could
# change version without anyone having reviewed it.
step "Lint (clippy, warnings = errors, all targets)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "Build (all targets)"
cargo build --workspace --all-targets --locked

# The test steps run on a tmpfs, and why: docs/DEVELOPER_GUIDE.md § Building and testing.
# A candidate must hold what the tests write (about 200 MB, 50 000 files in `scan_large`) and let
# them run the scripts they write (`noexec` would not), with a margin.
MIN_FREE_BYTES=$((1024 * 1024 * 1024))
MIN_FREE_INODES=200000
test_tmpdir=""
for candidate in "${XDG_RUNTIME_DIR:-}" /dev/shm; do
    if [[ -z $candidate || ! -d $candidate || ! -w $candidate ]]; then
        continue
    fi
    read -r type free_blocks block_size free_inodes \
        < <(stat --file-system --format='%T %a %S %d' "$candidate")
    if [[ $type == tmpfs ]] \
        && ((free_blocks * block_size >= MIN_FREE_BYTES && free_inodes >= MIN_FREE_INODES)) \
        && [[ ,$(findmnt --noheadings --output OPTIONS --target "$candidate"), != *,noexec,* ]]
    then
        test_tmpdir=$(mktemp --directory "$candidate/pdrive-gate.XXXXXX")
        # Some tests take their permissions away from folders; a failing one may leave them so.
        trap '{ chmod -R u+rwx -- "$test_tmpdir" || true; } 2>/dev/null; rm -rf -- "$test_tmpdir"' EXIT
        break
    fi
done
if [[ -n $test_tmpdir ]]; then
    test_env=(env "TMPDIR=$test_tmpdir")
    where="on a tmpfs, $test_tmpdir"
else
    test_env=(env)
    where="on the default TMPDIR (${TMPDIR:-/tmp}): no usable tmpfs among \$XDG_RUNTIME_DIR and /dev/shm"
fi

step "Tests ($where)"
"${test_env[@]}" cargo test --workspace --locked

# The two tests that load the bar plugin in Quickshell need Omarchy: ignored by default, run
# here where it is installed, and said to be skipped elsewhere.
if command -v qs >/dev/null && [[ -d /usr/share/omarchy/shell ]]; then
    step "Omarchy bar plugin, loaded by Quickshell ($where)"
    "${test_env[@]}" cargo test -p pdrive --test omarchy_plugin --locked -- --ignored
else
    step "Omarchy bar plugin in Quickshell: skipped (Omarchy is not installed here)"
fi

printf '\nGate green.\n'
