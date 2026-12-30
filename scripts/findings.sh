#!/usr/bin/env bash
# Reproduce the current differential findings (see FINDINGS.md).
#
# Environment:
#   BIN   prebuilt tool (skips `cargo build`)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

bin="${BIN:-}"
if [[ -z "$bin" ]]; then
    cargo build --locked --quiet
    bin="target/debug/llvmprofparser-drt"
fi

# Each campaign exits non-zero on a mismatch; only the disagreement lines are
# wanted here.
show() {
    local label="$1"
    shift
    echo "== $label =="
    "$@" 2>&1 | grep -E '^(case\.(profraw|profdata): llvm-profparser|llvm-cov .* region)' | sort -u || true
    echo
}

echo "Differential findings"
echo

show "1. indexed profiles drop value-profile data" \
    "$bin" --llvm 23 --scenario value-sites --cases 1 --seed 1 --no-shrink --level front-end

DRT_ENTRY_FIRST=1 show "2. entry_first variant bit ignored" \
    "$bin" --llvm 23 --cases 5 --seed 1 --no-shrink --level front-end

DRT_NEGATIVE_EXPRESSIONS=1 show "3. negative coverage expression wraps" \
    "$bin" --coverage --cases 20 --seed 1 --no-shrink --llvm 23
