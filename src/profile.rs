//! The instrumentation data common to all three representations.
use anyhow::{Context, Result, ensure};
use llvm_profparser::instrumentation_profile::types::InstrumentationProfile;
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Level {
    FrontEnd,
    Ir,
    #[value(name = "csir")]
    CsIr,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Record {
    pub name: String,
    pub hash: u64,
    pub counts: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub level: Level,
    pub records: Vec<Record>,
}

pub fn name_ref(name: &str) -> u64 {
    let digest = md5::compute(name);
    u64::from_le_bytes(digest[..8].try_into().expect("MD5 has 16 bytes"))
}

impl Profile {
    pub fn proftext(&self) -> String {
        let mut out = String::from(match self.level {
            Level::FrontEnd => "",
            Level::Ir => ":ir\n",
            Level::CsIr => ":csir\n",
        });
        for Record { name, hash, counts } in &self.records {
            writeln!(out, "{name}\n{hash}\n{}", counts.len()).expect("write to String");
            for count in counts {
                writeln!(out, "{count}").expect("write to String");
            }
            out.push('\n');
        }
        out
    }

    /// Decode llvm-profdata merge -text independently of the parser under test.
    /// The generator emits only counter profiles, so unexpected sections are errors.
    pub fn from_llvm(text: &str) -> Result<Self> {
        let mut lines = text
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .peekable();
        let level = match lines.peek() {
            Some(&":ir") => {
                lines.next();
                Level::Ir
            }
            Some(&":csir") => {
                lines.next();
                Level::CsIr
            }
            _ => Level::FrontEnd,
        };
        let mut records = Vec::new();
        while let Some(name) = lines.next() {
            ensure!(!name.starts_with(':'), "unexpected LLVM tag {name}");
            let hash = lines.next().context("missing hash")?.parse()?;
            let n: usize = lines.next().context("missing counter length")?.parse()?;
            let mut counts = Vec::new();
            for _ in 0..n {
                counts.push(lines.next().context("missing counter")?.parse()?);
            }
            ensure!(n > 0, "empty counter vector for {name}");
            records.push(Record {
                name: name.into(),
                hash,
                counts,
            });
        }
        ensure!(!records.is_empty(), "LLVM produced no records");
        Ok(Self { level, records })
    }

    pub fn from_parser(parsed: &InstrumentationProfile) -> Result<Self> {
        ensure!(
            !parsed.is_entry_first()
                && !parsed.has_memory_profile()
                && !parsed.is_byte_coverage()
                && !parsed.fn_entry_only(),
            "unexpected instrumentation flags"
        );
        let level = match (
            parsed.is_ir_level_profile(),
            parsed.has_csir_level_profile(),
        ) {
            (false, false) => Level::FrontEnd,
            (true, false) => Level::Ir,
            (true, true) => Level::CsIr,
            (false, true) => anyhow::bail!("CSIR without IR flag"),
        };
        let mut records = Vec::new();
        for record in parsed.records() {
            let name = record.name().context("unresolved function name")?;
            ensure!(
                record.name_hash == Some(name_ref(name)),
                "incorrect name hash for {name:?}"
            );
            ensure!(
                record.record.data.is_none(),
                "unexpected value data for {name:?}"
            );
            records.push(Record {
                name: name.into(),
                hash: record.hash.context("missing function hash")?,
                counts: record.counts().to_vec(),
            });
        }
        Ok(Self { level, records })
    }

    /// Indexed files are hash tables. Preserve duplicate records and counter order
    /// while ignoring the order in which functions were visited.
    pub fn compare(&self, actual: &Profile) -> Result<()> {
        ensure!(
            self.level == actual.level,
            "expected {:?}, got {:?}",
            self.level,
            actual.level
        );
        let mut expected = self.records.iter().collect::<Vec<_>>();
        expected.sort_unstable();
        let mut observed = actual.records.iter().collect::<Vec<_>>();
        observed.sort_unstable();
        for i in 0..expected.len().max(actual.records.len()) {
            let want = expected.get(i).copied();
            let got = observed.get(i).copied();
            ensure!(want == got, "record {i}: expected {want:?}, got {got:?}");
        }
        Ok(())
    }
}
