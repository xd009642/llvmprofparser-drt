//! Synthetic `__llvm_covmap` / `__llvm_covfun` / `__llvm_prf_names` sections.
//!
//! The coverage-mapping reader in llvm-profparser resolves region counters
//! against an `InstrumentationProfile`, so a case pairs a generated profile
//! with an object file carrying these sections.

use crate::profile::{Profile, name_ref};
use anyhow::Result;
use object::write::{Object, SectionKind};
use object::{Architecture, BinaryFormat, Endianness};

fn leb(n: u64, out: &mut Vec<u8>) {
    leb128::write::unsigned(out, n).expect("write uleb");
}

/// Compilation directory. The first entry of every filename table is the
/// directory; region file ids index the resolved list, so files start at 1.
pub const DIRECTORY: &str = "/work";

/// Coverage format version written into the filename table.
const COVMAP_VERSION: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExprKind {
    Subtract,
    Add,
}

/// A counter used by a region or an expression operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CounterRef {
    Zero,
    Instrumentation(usize),
    Expression(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoverageExpression {
    pub kind: ExprKind,
    pub lhs: CounterRef,
    pub rhs: CounterRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Code,
    Branch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageRegion {
    pub kind: RegionKind,
    /// Primary counter, or the true side of a branch.
    pub count: CounterRef,
    /// False side of a branch (ignored for code regions).
    pub false_count: CounterRef,
    pub line_start: u64,
    pub line_end: u64,
    pub column_start: u64,
    pub column_end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageFunction {
    /// Index into `Profile::records`.
    pub record: usize,
    /// Index into `CoverageModel::files`.
    pub file: usize,
    pub expressions: Vec<CoverageExpression>,
    pub regions: Vec<CoverageRegion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageModel {
    pub files: Vec<String>,
    pub functions: Vec<CoverageFunction>,
}

impl CoverageFunction {
    /// Evaluate a counter against a record's profile counts, mirroring the
    /// parser's saturating expression arithmetic and `as u64` truncation.
    pub fn evaluate(&self, counter: CounterRef, counts: &[u64]) -> u64 {
        match counter {
            CounterRef::Zero => 0,
            CounterRef::Instrumentation(id) => counts[id],
            CounterRef::Expression(index) => {
                let expression = self.expressions[index];
                let lhs = self.evaluate(expression.lhs, counts) as i128;
                let rhs = self.evaluate(expression.rhs, counts) as i128;
                let value = match expression.kind {
                    ExprKind::Subtract => lhs - rhs,
                    ExprKind::Add => lhs + rhs,
                };
                value as u64
            }
        }
    }
}

/// Encode a counter. The tag on an expression reference also fixes the kind of
/// the expression it points at, matching `RawCoverageMappingReader`.
fn encode_counter(counter: CounterRef, expressions: &[CoverageExpression], out: &mut Vec<u8>) {
    match counter {
        CounterRef::Zero => leb(0, out),
        CounterRef::Instrumentation(id) => leb(((id as u64) << 2) | 1, out),
        CounterRef::Expression(index) => {
            let tag = match expressions[index].kind {
                ExprKind::Subtract => 2,
                ExprKind::Add => 3,
            };
            leb(((index as u64) << 2) | tag, out);
        }
    }
}

impl CoverageModel {
    fn path_list(&self) -> Vec<u8> {
        let mut strings = Vec::new();
        for path in std::iter::once(DIRECTORY).chain(self.files.iter().map(String::as_str)) {
            leb(path.len() as u64, &mut strings);
            strings.extend_from_slice(path.as_bytes());
        }
        let mut out = Vec::new();
        leb((self.files.len() + 1) as u64, &mut out);
        leb(strings.len() as u64, &mut out);
        leb(0, &mut out);
        out.extend(strings);
        out
    }

    /// Serialize one `__llvm_covmap` filename table and return its hash.
    fn covmap(&self) -> (Vec<u8>, u64) {
        let path_list = self.path_list();
        let mut table = Vec::new();
        table.extend_from_slice(&0i32.to_le_bytes());
        table.extend_from_slice(&(path_list.len() as i32).to_le_bytes());
        table.extend_from_slice(&0i32.to_le_bytes());
        table.extend_from_slice(&COVMAP_VERSION.to_le_bytes());
        table.extend_from_slice(&path_list);
        table.resize(table.len().next_multiple_of(8), 0);
        let hash = {
            let digest = md5::compute(&path_list);
            u64::from_le_bytes(digest[..8].try_into().expect("MD5 has 16 bytes"))
        };
        (table, hash)
    }

    /// Serialize `__llvm_covfun`: one record per function.
    fn covfun(&self, profile: &Profile, table_hash: u64) -> Vec<u8> {
        let mut out = Vec::new();
        for function in &self.functions {
            let record = &profile.records[function.record];
            let mut payload = Vec::new();
            leb(1, &mut payload); // one filename index
            leb((function.file + 1) as u64, &mut payload);
            leb(function.expressions.len() as u64, &mut payload);
            for expression in &function.expressions {
                encode_counter(expression.lhs, &function.expressions, &mut payload);
                encode_counter(expression.rhs, &function.expressions, &mut payload);
            }
            leb(function.regions.len() as u64, &mut payload);
            let mut last_line = 0u64;
            for region in &function.regions {
                match region.kind {
                    RegionKind::Code => {
                        encode_counter(region.count, &function.expressions, &mut payload);
                    }
                    RegionKind::Branch => {
                        // Zero counter with the branch kind in the upper bits,
                        // then the true and false counters.
                        leb(4 << 3, &mut payload);
                        encode_counter(region.count, &function.expressions, &mut payload);
                        encode_counter(region.false_count, &function.expressions, &mut payload);
                    }
                }
                leb(region.line_start - last_line, &mut payload);
                leb(region.column_start, &mut payload);
                leb(region.line_end - region.line_start, &mut payload);
                leb(region.column_end, &mut payload);
                last_line = region.line_start;
            }
            out.extend_from_slice(&name_ref(&record.name).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&record.hash.to_le_bytes());
            out.extend_from_slice(&table_hash.to_le_bytes());
            out.extend_from_slice(&payload);
            out.resize(out.len().next_multiple_of(8), 0);
        }
        out
    }

    fn prf_names(&self, profile: &Profile) -> Vec<u8> {
        let names = self
            .functions
            .iter()
            .map(|function| profile.records[function.record].name.as_str())
            .collect::<Vec<_>>()
            .join("\x01");
        let mut out = Vec::new();
        leb(names.len() as u64, &mut out);
        out.push(0); // uncompressed
        out.extend_from_slice(names.as_bytes());
        out
    }

    /// Build an ELF carrying the coverage sections. No profile sections are
    /// written: `CoverageMapping` takes counters from the parsed profile.
    pub fn object(&self, profile: &Profile) -> Result<Vec<u8>> {
        let (covmap, hash) = self.covmap();
        let sections = [
            (b"__llvm_covmap".to_vec(), covmap),
            (b"__llvm_covfun".to_vec(), self.covfun(profile, hash)),
            (b"__llvm_prf_names".to_vec(), self.prf_names(profile)),
        ];
        let mut object = Object::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
        for (name, data) in sections {
            let id = object.add_section(Vec::new(), name, SectionKind::ReadOnlyData);
            object.section_mut(id).set_data(data, 1);
        }
        Ok(object.write()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Level, Record};
    use llvm_profparser::CoverageMapping;

    fn record(name: &str, hash: u64, counts: Vec<u64>) -> Record {
        Record {
            name: name.into(),
            hash,
            counts,
            bitmap_bytes: Vec::new(),
            mem_op_sizes: Vec::new(),
            indirect_callsites: Vec::new(),
        }
    }

    fn code(counter: CounterRef, line: u64) -> CoverageRegion {
        CoverageRegion {
            kind: RegionKind::Code,
            count: counter,
            false_count: CounterRef::Zero,
            line_start: line,
            line_end: line,
            column_start: 1,
            column_end: 10,
        }
    }

    fn report(object: &std::path::Path, profile: &Profile) -> llvm_profparser::CoverageReport {
        let parsed = llvm_profparser::parse_bytes(profile.proftext().as_bytes()).unwrap();
        let objects = [object.to_path_buf()];
        CoverageMapping::new(&objects, &parsed, false)
            .unwrap()
            .generate_report()
            .unwrap()
    }

    fn write_object(
        dir: &std::path::Path,
        model: &CoverageModel,
        profile: &Profile,
    ) -> std::path::PathBuf {
        let object = dir.join("coverage.o");
        std::fs::write(&object, model.object(profile).unwrap()).unwrap();
        object
    }

    /// The parser must recover each region's execution count from the profile
    /// counter the generated coverage function references.
    #[test]
    fn parser_resolves_generated_region_counts() -> Result<()> {
        let profile = Profile {
            level: Level::Ir,
            entry_first: false,
            records: vec![record("foo", 0x1234, vec![7, 9])],
        };
        let model = CoverageModel {
            files: vec!["src/lib.rs".into()],
            functions: vec![CoverageFunction {
                record: 0,
                file: 0,
                expressions: Vec::new(),
                regions: vec![
                    code(CounterRef::Instrumentation(0), 1),
                    code(CounterRef::Instrumentation(1), 2),
                ],
            }],
        };
        let dir = tempfile::tempdir()?;
        let object = write_object(dir.path(), &model, &profile);
        let report = report(&object, &profile);
        let file = report
            .files
            .iter()
            .find(|(path, _)| path.ends_with("src/lib.rs"))
            .map(|(_, file)| file)
            .expect("mapped source file");
        assert!(file.hits.values().any(|&count| count == 7));
        assert!(file.hits.values().any(|&count| count == 9));
        Ok(())
    }

    /// Expression regions and branch regions resolve to the derived counts.
    #[test]
    fn parser_resolves_expressions_and_branches() -> Result<()> {
        let profile = Profile {
            level: Level::Ir,
            entry_first: false,
            records: vec![record("foo", 0x1234, vec![10, 4, 2])],
        };
        let model = CoverageModel {
            files: vec!["src/lib.rs".into()],
            functions: vec![CoverageFunction {
                record: 0,
                file: 0,
                expressions: vec![CoverageExpression {
                    kind: ExprKind::Subtract,
                    lhs: CounterRef::Instrumentation(0),
                    rhs: CounterRef::Instrumentation(1),
                }],
                regions: vec![
                    code(CounterRef::Expression(0), 1),
                    CoverageRegion {
                        kind: RegionKind::Branch,
                        count: CounterRef::Instrumentation(1),
                        false_count: CounterRef::Instrumentation(2),
                        line_start: 2,
                        line_end: 2,
                        column_start: 1,
                        column_end: 20,
                    },
                ],
            }],
        };
        let dir = tempfile::tempdir()?;
        let object = write_object(dir.path(), &model, &profile);
        let report = report(&object, &profile);
        let file = report.files.values().next().expect("mapped source file");
        assert!(file.hits.values().any(|&count| count == 6));
        assert_eq!(file.branches.len(), 1);
        assert_eq!(file.branches[0].true_count, Some(4));
        assert_eq!(file.branches[0].false_count, Some(2));
        Ok(())
    }
}
