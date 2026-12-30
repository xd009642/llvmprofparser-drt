#!/usr/bin/env bash
# Regression benchmark for the differential checker.
#
# Runs every generator scenario and instrumentation level, both as single-file
# cases and as merged multi-file cases, against each installed LLVM major at a
# fixed seed. Compares the pass/fail matrix with scripts/expected-failures.txt.
# Exits non-zero on any deviation, so a parser regression is visible, and a
# stale expected-failure entry is flagged once it starts passing.
#
# Usage:
#   scripts/regression.sh                     # discover majors, 10 cases, seed 1
#   LLVMS=11,23 CASES=3 scripts/regression.sh
#   BIN=target/release/llvmprofparser-drt scripts/regression.sh
#
# Environment:
#   BIN           prebuilt tool; skips `cargo build`
#   LLVMS         comma-separated majors (default: every installed major)
#   CASES         cases per scenario/level/mode/major (default: 10)
#   MERGE_INPUTS  profiles per merged case (default: 3)
#   SEED          Hegel seed (default: 1)
#   RESULTS       matrix output path (default: target/regression-results.txt)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

bin="${BIN:-}"
if [[ -z "$bin" ]]; then
    cargo build --locked --quiet
    bin="target/debug/llvmprofparser-drt"
fi

cases="${CASES:-10}"
seed="${SEED:-1}"
merge_inputs="${MERGE_INPUTS:-3}"
expected="scripts/expected-failures.txt"
results="${RESULTS:-target/regression-results.txt}"

# `--list` reports "LLVM <major>  missing" for majors without an executable.
if [[ -n "${LLVMS:-}" ]]; then
    llvms="$LLVMS"
else
    llvms="$("$bin" --list | awk '$1 == "LLVM" && $3 != "missing" { printf "%s%s", sep, $2; sep="," }')"
fi
if [[ -z "$llvms" ]]; then
    echo "regression: no llvm-profdata majors found; set LLVMS or install toolchains" >&2
    exit 1
fi

# Normalized expected-failure keys: `<scenario> <level> <mode> <major>`.
expected_keys="$(mktemp)"
trap 'rm -f "$expected_keys"' EXIT
if [[ -f "$expected" ]]; then
    sed -e 's/#.*//' -e 's/[[:space:]]\+$//' -e '/^$/d' "$expected" > "$expected_keys"
fi

mkdir -p "$(dirname "$results")"
: > "$results"

scenarios=(standard raw32 counter-order name-order shared-name)
levels=(random front-end ir csir)
modes=(single merge)

failures=0
checked=0
for scenario in "${scenarios[@]}"; do
    for level in "${levels[@]}"; do
        for mode in "${modes[@]}"; do
            args=(--llvm "$llvms" --cases "$cases" --seed "$seed" --no-shrink --scenario "$scenario")
            if [[ "$level" != "random" ]]; then
                args+=(--level "$level")
            fi
            if [[ "$mode" == "merge" ]]; then
                args+=(--inputs "$merge_inputs")
            fi
            # A failing major aborts before printing its "passed" line, and the
            # process still exits non-zero after exercising the remaining majors.
            output="$("$bin" "${args[@]}" 2>&1)" || true
            for major in ${llvms//,/ }; do
                checked=$((checked + 1))
                if grep -qE "^LLVM ${major} passed " <<<"$output"; then
                    actual=pass
                elif grep -qE "^LLVM ${major} failed" <<<"$output"; then
                    actual=fail
                else
                    actual=missing
                fi
                if grep -qxF "$scenario $level $mode $major" "$expected_keys"; then
                    want=fail
                else
                    want=pass
                fi
                if [[ "$actual" == "$want" ]]; then
                    note=""
                else
                    note="  UNEXPECTED (expected $want)"
                    failures=$((failures + 1))
                fi
                printf '%-14s %-10s %-6s LLVM %-2s %-7s%s\n' \
                    "$scenario" "$level" "$mode" "$major" "$actual" "$note"
                printf '%s %s %s %s %s\n' \
                    "$scenario" "$level" "$mode" "$major" "$actual" >> "$results"
            done
        done
    done
done

echo
if ((failures)); then
    echo "regression: $failures of $checked combinations deviated from $expected" >&2
    echo "matrix written to $results" >&2
    exit 1
fi
echo "regression: $checked combinations match $expected"
