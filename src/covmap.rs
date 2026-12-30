//! Synthetic `__llvm_covmap` / `__llvm_covfun` / `__llvm_prf_names` sections.
//!
//! The coverage-mapping reader in llvm-profparser resolves region counters
//! against an `InstrumentationProfile`, so a case pairs a generated profile
//! with an object file carrying these sections. Only code regions and
//! instrumentation counters are emitted for now.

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageRegion {
    /// Index into the function record's counter vector.
    pub counter: usize,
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
    pub regions: Vec<CoverageRegion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageModel {
    pub files: Vec<String>,
    pub functions: Vec<CoverageFunction>,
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
        table.extend_from_slice(&6u32.to_le_bytes()); // format version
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
            leb(0, &mut payload); // no expressions
            leb(function.regions.len() as u64, &mut payload);
            let mut last_line = 0u64;
            for region in &function.regions {
                // Instrumentation counter: tag 1, id shifted into the upper bits.
                leb(((region.counter as u64) << 2) | 1, &mut payload);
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
                regions: vec![
                    CoverageRegion {
                        counter: 0,
                        line_start: 1,
                        line_end: 1,
                        column_start: 1,
                        column_end: 10,
                    },
                    CoverageRegion {
                        counter: 1,
                        line_start: 2,
                        line_end: 3,
                        column_start: 1,
                        column_end: 5,
                    },
                ],
            }],
        };

        let dir = tempfile::tempdir()?;
        let object = dir.path().join("coverage.o");
        std::fs::write(&object, model.object(&profile)?)?;
        let parsed = llvm_profparser::parse_bytes(profile.proftext().as_bytes())?;
        let objects = [object];
        let report = CoverageMapping::new(&objects, &parsed, false)?.generate_report()?;

        let file = report
            .files
            .iter()
            .find(|(path, _)| path.ends_with("src/lib.rs"))
            .map(|(_, file)| file)
            .expect("mapped source file");
        assert_eq!(file.hits.values().copied().max(), Some(9));
        assert!(file.hits.values().any(|&count| count == 7));
        assert!(file.hits.values().any(|&count| count == 9));
        Ok(())
    }
}
