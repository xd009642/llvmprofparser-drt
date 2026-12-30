# Differential findings

Disagreements between llvm-profparser and LLVM that the checker reproduces on
demand. Each switch is off by default, so `scripts/regression.sh` stays green.
`scripts/findings.sh` runs all three.

The default feature set is otherwise in agreement: 2 x 30-case campaigns across
all 13 LLVM majors and the 520-combination regression pass without a mismatch.

## 1. Indexed profiles drop value-profile data

Affected: every LLVM major, 11-23.

```sh
cargo run --locked -- --llvm 23 --scenario value-sites --cases 1 --seed 1 --no-shrink --level front-end
```

```
case.profdata: llvm-profparser disagrees with LLVM: expected ...
  mem_op_sizes: [[ValueEntry { value: 2225, count: 2115 }]],
  indirect_callsites: [[IndirectEntry { name: Some("f2_..."), count: 7 }]]
got ... mem_op_sizes: [], indirect_callsites: []
```

The text and raw readers decode both value kinds. The indexed reader skips the
per-function value block and leaves `data = None`, so `.profdata` reports no
observations. Root cause is `read_record` in
`llvm-profparser/src/hash_table.rs`. Mirror
`raw_profile.rs::read_value_profiling_data` when parsing the indexed record.

## 2. `entry_first` (variant bit 58) is ignored

Affected: LLVM 12-23. LLVM 11 has no entry-first flag.

```sh
DRT_ENTRY_FIRST=1 cargo run --locked -- --llvm 23 --cases 5 --seed 1 --no-shrink --level front-end
```

```
case.profdata: llvm-profparser disagrees with LLVM: expected entry-first true, got false
case.profraw: llvm-profparser disagrees with LLVM: expected entry-first true, got false
```

LLVM writes `VARIANT_MASK_INSTR_ENTRY` (`1 << 58`) for raw and indexed profiles
and the text reader already preserves `:entry_first`. Add the constant, set
`result.is_entry_first` from the bit in `raw_profile.rs`, and pass it to
`InstrumentationProfile::new` in `indexed_profile.rs`. Then set
`DRT_ENTRY_FIRST` generation on by default.

## 3. A negative coverage expression wraps instead of clamping

Affected: every LLVM major; reproduced against the LLVM 23 `llvm-cov` oracle.

```sh
DRT_NEGATIVE_EXPRESSIONS=1 cargo run --locked -- --coverage --cases 20 --seed 1 --no-shrink --llvm 23
```

```
llvm-cov f0_True region SourceLocation { line_start: 3, column_start: 1, line_end: 4, column_end: 12 }:
  expected 18446744073708813761, got Some(9223372036854775807)
```

For `4 - 10`, `llvm-cov export` reports `9223372036854775807` while the parser
reports `18446744073709551610`. `insert_function` in
`coverage_mapping.rs` evaluates expressions in `i128` and then does
`as u64`, so a negative result wraps. Clamp/saturate the region count the way
LLVM does.

## Reproducing

`DRT_ENTRY_FIRST=1` makes the generator include entry-first profiles;
`DRT_NEGATIVE_EXPRESSIONS=1` reverses subtract operands so the expression is
negative; `--scenario value-sites` generates memory-operation and indirect-call
value sites. All three are standalone switches, so each issue can be bisected
without changing the source.
