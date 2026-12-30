//! The instrumentation data common to all three representations.
use anyhow::{Context, Result, bail, ensure};
use llvm_profparser::instrumentation_profile::types::InstrumentationProfile;
use std::fmt::Write;

/// Spelling LLVM uses for an indirect-call target with no known function.
const EXTERNAL_SYMBOL: &str = "** External Symbol **";

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Level {
    FrontEnd,
    Ir,
    #[value(name = "csir")]
    CsIr,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ValueEntry {
    pub value: u64,
    pub count: u64,
}

/// One indirect-call target observation. `name` is `None` for an external
/// callee that has no instrumentation record in the profile.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndirectEntry {
    pub name: Option<String>,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Record {
    pub name: String,
    pub hash: u64,
    pub counts: Vec<u64>,
    /// MC/DC test-vector bytes, empty when the function has no bitmap.
    pub bitmap_bytes: Vec<u8>,
    /// One entry list per memory-operation value site; empty without value data.
    pub mem_op_sizes: Vec<Vec<ValueEntry>>,
    /// One entry list per indirect-call value site; empty without value data.
    pub indirect_callsites: Vec<Vec<IndirectEntry>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub level: Level,
    /// The first counter is the function-entry block (LLVM 12+).
    pub entry_first: bool,
    pub records: Vec<Record>,
}

pub fn name_ref(name: &str) -> u64 {
    let digest = md5::compute(name);
    u64::from_le_bytes(digest[..8].try_into().expect("MD5 has 16 bytes"))
}

/// Parse a counter, bitmap length or bitmap byte. LLVM writes lengths in
/// decimal and bytes as `0x..`; the parser's text reader also accepts other
/// radixes, so mirror that tolerance in the independent decoder.
/// LLVM orders a value site by count descending, then value ascending.
pub fn canonicalize_site(site: &mut [ValueEntry]) {
    site.sort_unstable_by_key(|entry| (std::cmp::Reverse(entry.count), entry.value));
}

/// Indirect sites order by count descending, then target name hash ascending.
pub fn canonicalize_indirect(site: &mut [IndirectEntry]) {
    site.sort_unstable_by_key(|entry| {
        let value = entry.name.as_deref().map(name_ref).unwrap_or(0);
        (std::cmp::Reverse(entry.count), value)
    });
}

fn parse_uint(text: &str) -> Result<u64> {
    let text = text.trim();
    let (radix, digits) =
        if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (16, digits)
        } else if let Some(digits) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
            (2, digits)
        } else if let Some(digits) = text.strip_prefix("0o") {
            (8, digits)
        } else {
            (10, text)
        };
    u64::from_str_radix(digits, radix).with_context(|| format!("invalid integer {text:?}"))
}

impl Profile {
    pub fn proftext(&self) -> String {
        let mut out = String::new();
        if self.entry_first {
            out.push_str(":entry_first\n");
        }
        out.push_str(match self.level {
            Level::FrontEnd => "",
            Level::Ir => ":ir\n",
            Level::CsIr => ":csir\n",
        });
        for Record {
            name,
            hash,
            counts,
            bitmap_bytes,
            mem_op_sizes,
            indirect_callsites,
        } in &self.records
        {
            writeln!(out, "{name}\n{hash}\n{}", counts.len()).expect("write to String");
            for count in counts {
                writeln!(out, "{count}").expect("write to String");
            }
            if !bitmap_bytes.is_empty() {
                writeln!(out, "${}", bitmap_bytes.len()).expect("write to String");
                for byte in bitmap_bytes {
                    writeln!(out, "0x{byte:02x}").expect("write to String");
                }
            }
            let kinds =
                usize::from(!indirect_callsites.is_empty()) + usize::from(!mem_op_sizes.is_empty());
            if kinds > 0 {
                // Indirect call sites are kind 0, memory-operation sizes kind 1.
                writeln!(out, "{kinds}").expect("write to String");
                if !indirect_callsites.is_empty() {
                    writeln!(out, "0").expect("write to String");
                    writeln!(out, "{}", indirect_callsites.len()).expect("write to String");
                    for site in indirect_callsites {
                        writeln!(out, "{}", site.len()).expect("write to String");
                        for entry in site {
                            let target = entry.name.as_deref().unwrap_or(EXTERNAL_SYMBOL);
                            writeln!(out, "{target}:{}", entry.count).expect("write to String");
                        }
                    }
                }
                if !mem_op_sizes.is_empty() {
                    writeln!(out, "1").expect("write to String");
                    writeln!(out, "{}", mem_op_sizes.len()).expect("write to String");
                    for site in mem_op_sizes {
                        writeln!(out, "{}", site.len()).expect("write to String");
                        for entry in site {
                            writeln!(out, "{}:{}", entry.value, entry.count)
                                .expect("write to String");
                        }
                    }
                }
            }
            out.push('\n');
        }
        out
    }

    /// Decode llvm-profdata merge -text independently of the parser under test.
    /// The generator emits counter and MC/DC sections, so other sections are errors.
    pub fn from_llvm(text: &str) -> Result<Self> {
        let mut lines = text
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .peekable();
        let mut level = Level::FrontEnd;
        let mut entry_first = false;
        while let Some(&tag) = lines.peek() {
            match tag {
                ":ir" => {
                    lines.next();
                    level = Level::Ir;
                }
                ":csir" => {
                    lines.next();
                    level = Level::CsIr;
                }
                ":entry_first" => {
                    lines.next();
                    entry_first = true;
                }
                ":not_entry_first" => {
                    lines.next();
                    entry_first = false;
                }
                _ if tag.starts_with(':') => bail!("unexpected LLVM tag {tag}"),
                _ => break,
            }
        }
        let mut records = Vec::new();
        while let Some(name) = lines.next() {
            ensure!(!name.starts_with(':'), "unexpected LLVM tag {name}");
            let hash = lines.next().context("missing hash")?.parse()?;
            let n: usize = lines.next().context("missing counter length")?.parse()?;
            let mut counts = Vec::new();
            for _ in 0..n {
                counts.push(parse_uint(lines.next().context("missing counter")?)?);
            }
            ensure!(n > 0, "empty counter vector for {name}");
            let mut bitmap_bytes = Vec::new();
            if let Some(len) = lines.peek().and_then(|line| line.strip_prefix('$')) {
                lines.next();
                let len =
                    usize::try_from(parse_uint(len)?).context("bitmap length out of range")?;
                for _ in 0..len {
                    let byte = lines.next().context("missing bitmap byte")?;
                    bitmap_bytes
                        .push(u8::try_from(parse_uint(byte)?).context("bitmap byte out of range")?);
                }
            }
            let mut indirect_callsites = Vec::new();
            let mut mem_op_sizes = Vec::new();
            if lines
                .peek()
                .is_some_and(|line| line.starts_with(|c: char| c.is_ascii_digit()))
            {
                let kinds = usize::try_from(parse_uint(lines.next().expect("value kind count"))?)
                    .context("value kind count out of range")?;
                for _ in 0..kinds {
                    let kind = parse_uint(lines.next().context("missing value kind")?)?;
                    let sites = usize::try_from(parse_uint(
                        lines.next().context("missing value site count")?,
                    )?)
                    .context("value site count out of range")?;
                    for _ in 0..sites {
                        let entries = usize::try_from(parse_uint(
                            lines.next().context("missing value entry count")?,
                        )?)
                        .context("value entry count out of range")?;
                        match kind {
                            0 => {
                                let mut site = Vec::with_capacity(entries);
                                for _ in 0..entries {
                                    let entry = lines.next().context("missing value entry")?;
                                    let (target, count) = entry
                                        .rsplit_once(':')
                                        .context("value entry is not `target:count`")?;
                                    let name =
                                        (target != EXTERNAL_SYMBOL).then(|| target.to_string());
                                    site.push(IndirectEntry {
                                        name,
                                        count: parse_uint(count)?,
                                    });
                                }
                                canonicalize_indirect(&mut site);
                                indirect_callsites.push(site);
                            }
                            1 => {
                                let mut site = Vec::with_capacity(entries);
                                for _ in 0..entries {
                                    let entry = lines.next().context("missing value entry")?;
                                    let (value, count) = entry
                                        .split_once(':')
                                        .context("value entry is not `value:count`")?;
                                    site.push(ValueEntry {
                                        value: parse_uint(value)?,
                                        count: parse_uint(count)?,
                                    });
                                }
                                canonicalize_site(&mut site);
                                mem_op_sizes.push(site);
                            }
                            other => bail!("unexpected value kind {other}"),
                        }
                    }
                }
            }
            records.push(Record {
                name: name.into(),
                hash,
                counts,
                bitmap_bytes,
                mem_op_sizes,
                indirect_callsites,
            });
        }
        ensure!(!records.is_empty(), "LLVM produced no records");
        Ok(Self {
            level,
            entry_first,
            records,
        })
    }

    pub fn from_parser(parsed: &InstrumentationProfile) -> Result<Self> {
        ensure!(
            !parsed.has_memory_profile() && !parsed.is_byte_coverage() && !parsed.fn_entry_only(),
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
            let mut mem_op_sizes = Vec::new();
            let mut indirect_callsites = Vec::new();
            if let Some(data) = &record.record.data {
                mem_op_sizes = data
                    .mem_op_sizes
                    .iter()
                    .map(|site| {
                        let mut entries: Vec<ValueEntry> = site
                            .iter()
                            .map(|entry| ValueEntry {
                                value: entry.value,
                                count: entry.count,
                            })
                            .collect();
                        canonicalize_site(&mut entries);
                        entries
                    })
                    .collect();
                for site in &data.indirect_callsites {
                    let mut entries = Vec::with_capacity(site.len());
                    for entry in site {
                        let target = if entry.value == 0 {
                            None
                        } else {
                            Some(
                                parsed
                                    .symtab
                                    .get(entry.value)
                                    .with_context(|| {
                                        format!("unresolved indirect target for {name:?}")
                                    })?
                                    .to_string(),
                            )
                        };
                        entries.push(IndirectEntry {
                            name: target,
                            count: entry.count,
                        });
                    }
                    canonicalize_indirect(&mut entries);
                    indirect_callsites.push(entries);
                }
            }
            records.push(Record {
                name: name.into(),
                hash: record.hash.context("missing function hash")?,
                counts: record.counts().to_vec(),
                bitmap_bytes: record.record.bitmap_bytes.clone(),
                mem_op_sizes,
                indirect_callsites,
            });
        }
        Ok(Self {
            level,
            entry_first: parsed.is_entry_first(),
            records,
        })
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
        ensure!(
            self.entry_first == actual.entry_first,
            "expected entry-first {}, got {}",
            self.entry_first,
            actual.entry_first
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
