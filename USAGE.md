# Differential testing for llvm-profparser

Build alongside `../llvm-profparser`. The Rust binding links libhegel into
the tool. It discovers `llvm-profdata[-N]` on PATH and in rustup toolchains
with `llvm-tools-preview`, and verifies each major with `merge --version`.
No toolchains are installed automatically.

```sh
cargo run --locked -- --list
cargo run --locked -- --level front-end --cases 100 --seed 20261215
cargo run --locked -- --llvm 18,19,20,21,22,23 --cases 1000
cargo run --locked -- --llvm 23 --profdata /path/to/llvm-profdata --scenario raw32
cargo run --locked -- --llvm 23 --inputs 3 --cases 20
cargo run --locked -- --llvm 23 --scenario value-sites --cases 20
cargo run --locked -- --coverage --cases 100 --llvm 23
```

The default run requires LLVM 11–23 and tries 100 cases per major.
Use `--llvm` for a subset. The CLI test uses whichever majors are installed
and skips when none are present. The raw layout test in
`cargo test --bin llvmprofparser-drt` uses each available major and requires
at least one.

## What gets checked

Each case starts from one set of instrumentation records. The tool writes
`.proftext` and version-specific `.profraw` directly. It uses the selected
LLVM's indexed writer to turn the text into `.profdata`. For each of the
three files it independently decodes `llvm-profdata merge -text`, compares
that to the generated model, and checks `llvm_profparser::parse` against
LLVM. A mismatch, parser error, panic or LLVM diagnostic fails the run.
Later LLVM majors still run after a counterexample.

Record order can change in an indexed hash table. Function names, structural
hashes, record multiplicity, counter order and values, and instrumentation
level must match. Each parser name reference must match LLVM's MD5 convention.
The generator covers front-end, IR and context-sensitive IR counters, MC/DC
bitmaps on LLVM 18 and later (raw v9, indexed v11), and memory-operation and
indirect-call value sites under `--scenario value-sites`. Bitmap bytes and
value entries are compared directly; the bitmap compact/truth-table storage
encoding is a version detail and is not compared. Indirect targets name other
generated functions or an unknown external callee; internal targets are
skipped for big-endian raw on LLVM 11-17, which cannot resolve them. It does
not generate sample or memory profiles, byte coverage, vtables, binary IDs or
GPU uniform counters. The model carries entry-first and the tool compares it,
but generation is disabled until llvm-profparser reads the variant bit (see
Open findings).

With `--inputs N` (N>1) each case instead generates N raw profiles over the
same functions, with per-input layouts and counters. LLVM merges them to a
`.profdata` and the tool compares `llvm-profparser::merge_profiles` against
LLVM's answer. Counter sums stay far from the saturation boundary so a
disagreement is structural rather than a saturation-policy difference.

## Coverage mapping

`--coverage` generates an ELF object carrying synthetic `__llvm_covmap`,
`__llvm_covfun` and `__llvm_prf_names` sections plus a matching profile, then
checks every generated region's execution count from
`CoverageMapping::generate_report` against the model. On LLVM 23 and later the
same object and a merged profdata are also cross-checked with `llvm-cov
export`. Older `llvm-cov` releases crash inside LLVM on minimal synthetic
objects, so their export is skipped and only the model check runs.

```sh
cargo run --locked -- --coverage --cases 100 --llvm 23
```

## Regression benchmark

`scripts/regression.sh` runs every scenario and instrumentation level, as both
single-file (`single`) and merged multi-file (`merge`) cases, against each
installed LLVM major for a fixed seed and compares the pass/fail matrix with
`scripts/expected-failures.txt`. It exits non-zero on any deviation and writes
the matrix to `target/regression-results.txt`. Expected-failure entries are
`<scenario> <level> <mode> <major>`. Keep the file empty while the checker is
green; add an entry only while a parser bug is being fixed, and the script will
complain once it starts passing again.

```sh
scripts/regression.sh
LLVMS=11,23 CASES=3 scripts/regression.sh
CASES=1 scripts/regression.sh   # quick full matrix
```

## Reproducing a failure

Hegel shrinks failures by default. Pass the string printed inside
`#[hegel::reproduce_failure("…")]` to `--replay` with the same scenario,
level selection and failing major. For example, this replays a one-counter
IR profile with the pinned generator. This blob was captured against
`eda7eaf`, so it now reports a replay error rather than a counterexample;
use it only to see the invocation shape.

```sh
cargo run --locked -- --llvm 11 --replay AXic42QAAi5GIMEIpVgY4EIMjIwwBhgCAAcgAEE= --save example
```

Use `--seed` to repeat a campaign after a fix. Hegel treats a replay blob
that no longer fails as a replay error. Use `--no-shrink` to see the first
failure quickly. The tool runs one LLVM process at a time with one merge
thread and disables Hegel's example database. Temporary files are removed
after the run. With `--save DIR` the tool requires a new directory and keeps
only the last case per major in `DIR/llvm-N`, with the generated profiles and
their corresponding `*.llvm.txt` exports.

## Historical findings

The checker found a series of parser bugs. The table keeps them as
documentation of the bug classes and the flags that expose them; every row
passes against the current llvm-profparser and is guarded by
`scripts/regression.sh`. Each row gives flags to add to
`cargo run --locked -- --seed 1 --cases 10 --no-shrink`; the ranges are the LLVM
majors where the disagreement was observed.

| Flags | LLVM majors | Observed disagreement |
| --- | --- | --- |
| `--level ir` or `--level csir` | 11–17 | The parser rejects an LLVM-written indexed profile with `Nom(Eof)`. |
| `--level front-end --scenario raw32` | 11–17 | The parser loses names or rejects 32-bit raw records. |
| `--level front-end --scenario counter-order` | 11–13 | Raw counters are attributed to the wrong functions when groups move. |
| `--level front-end --scenario name-order` | 11–23 | Raw names no longer match the records' name references when the names block moves independently. |
| `--level front-end --scenario shared-name` | 11–23 | The indexed parser drops a structural variant of a function. |

## Open findings

`FINDINGS.md` collects these as standalone reports and `scripts/findings.sh`
reproduces them.

These reproduce against the current llvm-profparser but are not fixed, so they
are not drawn by the default generator and the regression stays green. Flip
`ENABLE_ENTRY_FIRST` in `src/generate.rs` once the parser side lands.

### entry-first is lost on raw and indexed profiles

LLVM writes `VARIANT_MASK_INSTR_ENTRY` (version bit 58) for raw and indexed
profiles from LLVM 12 on, and the text reader already preserves
`:entry_first`. The raw and indexed readers ignore the bit, so a `.profraw` or
`.profdata` built from an entry-first text profile parses as
`entry_first = false`.

Reproduce with LLVM 23:

```sh
printf ':entry_first\nfoo\n123\n1\n5\n\n' > entry.first
llvm-profdata-23 merge -num-threads=1 -binary -o entry.profdata entry.first
# entry.profdata now contains bit 58; llvm-profparser reports entry_first=false.
```

Parser fix (llvm-profparser side): add
`pub(crate) const VARIANT_MASK_INSTR_ENTRY: u64 = 1u64 << 58;` to `types.rs`,
set `result.is_entry_first` from the bit in the raw reader, and pass it to
`InstrumentationProfile::new` in the indexed reader. Then set
`ENABLE_ENTRY_FIRST = true` here.

### Indexed profiles discard value-profile data

`llvm-profparser` decodes value sites from text and raw profiles, but its
indexed reader skips the per-function value block and leaves `data = None`. A
`.profdata` written by LLVM from a profile with memory-operation or
indirect-call value sites therefore reports `mem_op_sizes = []` and
`indirect_callsites = []` where the matching `.proftext` and `.profraw` report
the observations. The `value-sites` scenario catches this on every LLVM major
11–23; text and raw agree with LLVM.

```sh
cargo run --locked -- --llvm 23 --scenario value-sites --cases 1 --seed 1 --no-shrink --level front-end
# case.profdata: llvm-profparser disagrees with LLVM: expected ... mem_op_sizes: [...]
# got ... mem_op_sizes: []
```

### A negative coverage expression wraps instead of clamping

A subtract expression whose left counter is smaller than its right counter
produces a huge wrapped count in `CoverageMapping::generate_report`. LLVM
clamps the region count: for counters `4` and `10`, `llvm-cov export` reports
`9223372036854775807` (the exported `functions[].regions` count) while the
parser reports `18446744073709551610`. The generated `--coverage` cases keep
subtraction operands ordered so the default run does not hit this; a case with
reversed operands reproduces it.
