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
The generator covers front-end, IR and context-sensitive IR counters.
It does not generate value sites, sample or memory profiles, byte coverage,
MC/DC bitmaps or GPU uniform counters.

## Regression benchmark

`scripts/regression.sh` runs every scenario and instrumentation level against
each installed LLVM major for a fixed seed and compares the pass/fail matrix
with `scripts/expected-failures.txt`. It exits non-zero on any deviation and
writes the matrix to `target/regression-results.txt`. Keep the expected-failure
file empty while the checker is green; add an entry only while a parser bug is
being fixed, and the script will complain once it starts passing again.

```sh
scripts/regression.sh
LLVMS=11,23 CASES=3 scripts/regression.sh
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
only the last case per major in `DIR/llvm-N`, with all three profiles and
their corresponding `*.llvm.txt` exports.

## Historical findings

The checker found a series of parser bugs that are now fixed. The table keeps
them as documentation of the bug classes and the flags that expose them; every
row passes against llvm-profparser `04a5a45` and is guarded by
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
