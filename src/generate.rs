use crate::{
    covmap::{
        CounterRef, CoverageExpression, CoverageFunction, CoverageModel, CoverageRegion, ExprKind,
        RegionKind,
    },
    profile::{
        IndirectEntry, Level, Profile, Record, ValueEntry, canonicalize_indirect, canonicalize_site,
    },
    raw::{Layout, NameBlocks},
};
use clap::ValueEnum;
use hegel::{TestCase, generators as gs};

/// VARIANT_MASK_INSTR_ENTRY is not read by llvm-profparser yet, so drawing
/// entry-first fails every LLVM 12+ case. Set `DRT_ENTRY_FIRST=1` to generate
/// the disagreements; see FINDINGS.md.
fn entry_first_enabled() -> bool {
    std::env::var_os("DRT_ENTRY_FIRST").is_some()
}

/// Lengths at the word-packing and alignment boundaries of the raw and indexed
/// bitmap sections. LLVM's text reader rejects 256 or more bytes per function.
const BITMAP_LENGTHS: [usize; 19] = [
    1, 2, 3, 7, 8, 9, 16, 31, 32, 33, 63, 64, 65, 127, 128, 129, 200, 254, 255,
];

/// MC/DC bitmaps landed in LLVM 18 (raw v9, indexed v11). Earlier majors cannot
/// represent them, so the length stays zero there.
fn draw_bitmap_len(tc: &TestCase, major: u8) -> usize {
    if major < 18 || !tc.draw(gs::booleans()) {
        return 0;
    }
    tc.draw(gs::sampled_from(&BITMAP_LENGTHS))
}

fn draw_bitmap(tc: &TestCase, major: u8) -> Vec<u8> {
    let len = draw_bitmap_len(tc, major);
    if len == 0 {
        Vec::new()
    } else {
        tc.draw(gs::vecs(gs::integers::<u8>()).min_size(len).max_size(len))
    }
}

/// Counter counts around the raw counter-section and value-block alignment sizes.
const COUNTER_LENGTHS: [usize; 11] = [1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32];

/// Suffix lengths around the ULEB128 and zlib boundaries of the raw names block.
const NAME_LENGTHS: [usize; 15] = [0, 1, 2, 7, 8, 9, 31, 63, 64, 100, 120, 126, 127, 128, 200];

/// A non-numeric suffix keeps the text reader from mistaking the function name
/// for the optional value-profile section.
fn draw_name_suffix(tc: &TestCase) -> String {
    let size = tc.draw(gs::sampled_from(&NAME_LENGTHS));
    tc.draw(
        gs::text()
            .alphabet("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.$:-/")
            .max_size(size),
    )
}

fn draw_name_blocks(tc: &TestCase) -> NameBlocks {
    if tc.draw(gs::booleans()) {
        NameBlocks::Joined
    } else {
        NameBlocks::PerName {
            pad: tc.draw(gs::integers::<usize>().max_value(3)),
        }
    }
}

/// Mix exact counter boundaries with uniform values so the top of the legal
/// range is exercised rather than left to chance.
fn draw_count(tc: &TestCase, max_count: u64) -> u64 {
    if tc.draw(gs::booleans()) {
        tc.draw(gs::sampled_from(&[
            0,
            1,
            2,
            max_count / 2,
            max_count - 1,
            max_count,
        ]))
    } else {
        tc.draw(gs::integers::<u64>().max_value(max_count))
    }
}

/// GPU uniform counters exist from raw v11 (LLVM 23).
fn draw_uniform_counters(tc: &TestCase, major: u8) -> bool {
    major >= 23 && tc.draw(gs::booleans())
}

/// Raw vtable records exist from raw v10 (LLVM 19).
fn draw_vtables(tc: &TestCase, major: u8) -> usize {
    if major < 19 || !tc.draw(gs::booleans()) {
        return 0;
    }
    tc.draw(gs::integers::<usize>().max_value(3))
}

/// Raw binary IDs (build IDs) exist from raw v7 (LLVM 13).
fn draw_binary_ids(tc: &TestCase, major: u8) -> Vec<Vec<u8>> {
    if major < 13 || !tc.draw(gs::booleans()) {
        return Vec::new();
    }
    let count = tc.draw(gs::integers::<usize>().max_value(2));
    (0..count)
        .map(|_| tc.draw(gs::vecs(gs::integers::<u8>()).min_size(1).max_size(32)))
        .collect()
}

/// Memory-operation value sites: each site holds zero or more observed sizes.
fn draw_value_sites(tc: &TestCase) -> Vec<Vec<ValueEntry>> {
    let sites = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
    (0..sites)
        .map(|_| {
            let entries = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
            let mut site = (0..entries)
                .map(|_| ValueEntry {
                    value: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                    count: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                })
                .collect::<Vec<_>>();
            // A site is a histogram: one entry per observed value.
            site.sort_unstable_by_key(|entry| entry.value);
            site.dedup_by_key(|entry| entry.value);
            canonicalize_site(&mut site);
            site
        })
        .collect()
}

/// Indirect-call sites reference other generated functions, or an unknown
/// external callee with no instrumentation record.
fn draw_indirect_calls(
    tc: &TestCase,
    names: &[String],
    allow_internal: bool,
) -> Vec<Vec<IndirectEntry>> {
    let sites = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
    (0..sites)
        .map(|_| {
            let entries = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
            let mut site = (0..entries)
                .map(|_| {
                    let name = if allow_internal && tc.draw(gs::booleans()) {
                        let target = tc.draw(
                            gs::integers::<usize>()
                                .min_value(0)
                                .max_value(names.len() - 1),
                        );
                        Some(names[target].clone())
                    } else {
                        None
                    };
                    IndirectEntry {
                        name,
                        count: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                    }
                })
                .collect::<Vec<_>>();
            // One entry per callee; the value profiles are histograms.
            site.sort_unstable_by_key(|entry| entry.name.clone());
            site.dedup_by_key(|entry| entry.name.clone());
            canonicalize_indirect(&mut site);
            site
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, ValueEnum, PartialEq, Eq)]
pub enum Scenario {
    /// 64-bit raw profiles with ordinary compiler ordering.
    #[default]
    Standard,
    /// Use 32-bit pointer fields in raw metadata.
    Raw32,
    /// Permute raw counter groups independently of the records.
    CounterOrder,
    /// Permute the raw names block independently of the records.
    NameOrder,
    /// Include structural variants of the same function.
    SharedName,
    /// Include memory-operation value sites.
    #[value(name = "value-sites")]
    ValueSites,
}

/// Draw a profile and a coverage mapping that references its counters. Each
/// function's regions sit on distinct line ranges so the report has one count
/// per generated region.
pub fn draw_coverage(tc: &TestCase) -> (Profile, CoverageModel) {
    let level = tc.draw(gs::sampled_from(&[Level::FrontEnd, Level::Ir, Level::CsIr]));
    let files = (0..tc.draw(gs::integers::<usize>().min_value(1).max_value(2)))
        .map(|i| format!("src/file{i}.rs"))
        .collect::<Vec<_>>();
    let n = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));
    let mut records = Vec::new();
    let mut functions = Vec::new();
    for i in 0..n {
        let name = format!("f{i}_{}", draw_name_suffix(tc));
        let mut hash = tc.draw(gs::integers::<u64>().max_value((1 << 60) - 1));
        if level == Level::CsIr && tc.draw(gs::booleans()) {
            hash |= 1 << 60;
        }
        let counter_len = tc.draw(gs::integers::<usize>().min_value(1).max_value(6));
        let counts = (0..counter_len)
            .map(|_| tc.draw(gs::integers::<u64>().max_value(1 << 20)))
            .collect::<Vec<_>>();
        // An expression over two counters. Subtraction keeps the larger side on
        // the left so the expected value stays non-negative; `DRT_NEGATIVE_EXPRESSIONS`
        // forces a negative subtract instead, see FINDINGS.md.
        let negative = std::env::var_os("DRT_NEGATIVE_EXPRESSIONS").is_some();
        let mut expressions = Vec::new();
        if counter_len >= 2 && tc.draw(gs::booleans()) {
            let a = tc.draw(gs::integers::<usize>().max_value(counter_len - 1));
            let b = tc.draw(gs::integers::<usize>().max_value(counter_len - 1));
            let (lhs, rhs) = if (counts[a] >= counts[b]) != negative {
                (a, b)
            } else {
                (b, a)
            };
            let kind = if negative || tc.draw(gs::booleans()) {
                ExprKind::Subtract
            } else {
                ExprKind::Add
            };
            expressions.push(CoverageExpression {
                kind,
                lhs: CounterRef::Instrumentation(lhs),
                rhs: CounterRef::Instrumentation(rhs),
            });
        }
        records.push(Record {
            name,
            hash,
            counts,
            bitmap_bytes: Vec::new(),
            mem_op_sizes: Vec::new(),
            indirect_callsites: Vec::new(),
        });
        let file = tc.draw(gs::integers::<usize>().max_value(files.len() - 1));
        let region_count = tc.draw(gs::integers::<usize>().max_value(3));
        let mut regions = Vec::new();
        let mut line = (i as u64) * 1000 + 1;
        for _ in 0..region_count {
            let span = u64::try_from(tc.draw(gs::integers::<usize>().max_value(2))).expect("small");
            let kind = if tc.draw(gs::booleans()) {
                RegionKind::Code
            } else {
                RegionKind::Branch
            };
            let (count, false_count) = match kind {
                RegionKind::Code => {
                    let counter = if !expressions.is_empty() && tc.draw(gs::booleans()) {
                        CounterRef::Expression(0)
                    } else {
                        CounterRef::Instrumentation(
                            tc.draw(gs::integers::<usize>().max_value(counter_len - 1)),
                        )
                    };
                    (counter, CounterRef::Zero)
                }
                RegionKind::Branch => (
                    CounterRef::Instrumentation(
                        tc.draw(gs::integers::<usize>().max_value(counter_len - 1)),
                    ),
                    CounterRef::Instrumentation(
                        tc.draw(gs::integers::<usize>().max_value(counter_len - 1)),
                    ),
                ),
            };
            regions.push(CoverageRegion {
                kind,
                count,
                false_count,
                line_start: line,
                line_end: line + span,
                column_start: 1,
                column_end: tc.draw(gs::integers::<u64>().min_value(2).max_value(40)),
            });
            line += span + 1;
        }
        functions.push(CoverageFunction {
            record: i,
            file,
            expressions,
            regions,
        });
    }
    (
        Profile {
            level,
            entry_first: false,
            records,
        },
        CoverageModel { files, functions },
    )
}

pub fn draw(
    tc: &TestCase,
    major: u8,
    scenario: Scenario,
    level: Option<Level>,
) -> (Profile, Layout) {
    let level = level
        .unwrap_or_else(|| tc.draw(gs::sampled_from(&[Level::FrontEnd, Level::Ir, Level::CsIr])));
    let big_endian = tc.draw(gs::booleans());
    // LLVM only understands the entry-first variant bit from LLVM 12 on.
    let entry_first = entry_first_enabled() && major >= 12 && tc.draw(gs::booleans());
    // RawInstrProfReader::MaxCounterValue in LLVM 18+ rejects larger counts.
    // getInstrMaxCountValue reserves the top two values on older releases.
    let max_count = if major >= 18 { 1 << 56 } else { u64::MAX - 2 };
    let minimum = match scenario {
        Scenario::NameOrder | Scenario::CounterOrder => 2,
        _ => 1,
    };
    let n = tc.draw(gs::integers::<usize>().min_value(minimum).max_value(16));
    let value_sites = || {
        if scenario == Scenario::ValueSites {
            draw_value_sites(tc)
        } else {
            Vec::new()
        }
    };
    let mut records = Vec::new();
    for i in 0..n {
        // A nonnumeric prefix avoids the optional value-profile grammar and
        // gives unrelated records distinct names even during shrinking.
        let suffix = draw_name_suffix(tc);
        let name = format!("f{i}_{suffix}");
        // NamedInstrProfRecord reserves the top four bits for flags.
        let mut hash = tc.draw(gs::integers::<u64>().max_value((1 << 60) - 1));
        if level == Level::CsIr && tc.draw(gs::booleans()) {
            hash |= 1 << 60;
        }
        let counts = || {
            let len = tc.draw(gs::sampled_from(&COUNTER_LENGTHS));
            (0..len)
                .map(|_| draw_count(tc, max_count))
                .collect::<Vec<_>>()
        };
        records.push(Record {
            name: name.clone(),
            hash,
            counts: counts(),
            bitmap_bytes: draw_bitmap(tc, major),
            mem_op_sizes: value_sites(),
            indirect_callsites: Vec::new(),
        });
        if scenario == Scenario::SharedName && tc.draw(gs::booleans()) {
            records.push(Record {
                name,
                hash: hash ^ 1,
                counts: counts(),
                bitmap_bytes: draw_bitmap(tc, major),
                mem_op_sizes: value_sites(),
                indirect_callsites: Vec::new(),
            });
        }
    }
    if scenario == Scenario::ValueSites {
        // LLVM 11-17 cannot resolve indirect targets in big-endian raw
        // profiles, so only external callees are drawn there.
        let allow_internal = major >= 18 || !big_endian;
        let names: Vec<String> = records.iter().map(|record| record.name.clone()).collect();
        for record in &mut records {
            record.indirect_callsites = draw_indirect_calls(tc, &names, allow_internal);
        }
    }
    let order: Vec<_> = (0..records.len()).collect();
    // Shrink towards a real reorder, including for two functions.
    let reordered = || {
        let mut shuffled = tc.draw(gs::permutations(&order));
        if shuffled == order {
            shuffled.swap(0, 1);
        }
        shuffled
    };
    let layout = Layout {
        is_32_bit: scenario == Scenario::Raw32 || tc.draw(gs::booleans()),
        big_endian,
        compress: tc.draw(gs::booleans()),
        counter_order: if scenario == Scenario::CounterOrder {
            reordered()
        } else {
            order.clone()
        },
        name_order: if scenario == Scenario::NameOrder {
            reordered()
        } else {
            order
        },
        name_blocks: draw_name_blocks(tc),
        binary_ids: draw_binary_ids(tc, major),
        vtables: draw_vtables(tc, major),
        uniform_counters: draw_uniform_counters(tc, major),
    };
    (
        Profile {
            level,
            entry_first,
            records,
        },
        layout,
    )
}

/// Draw several profiles over one function set so merging them must combine
/// the same names, structural hashes and counters. Counters and raw layouts
/// vary per input; the level, entry-first flag and counter lengths do not.
/// A single-failure merge (e.g. a counter-length mismatch) is a separate test.
pub fn draw_merge(
    tc: &TestCase,
    major: u8,
    scenario: Scenario,
    level: Option<Level>,
    inputs: usize,
) -> (Vec<Profile>, Vec<Layout>) {
    let level = level
        .unwrap_or_else(|| tc.draw(gs::sampled_from(&[Level::FrontEnd, Level::Ir, Level::CsIr])));
    let entry_first = entry_first_enabled() && major >= 12 && tc.draw(gs::booleans());
    // Keep sums far from the saturation boundary so merge semantics do not
    // depend on the LLVM release's MaxCounterValue.
    let max_count = 1u64 << 32;
    let minimum = match scenario {
        Scenario::NameOrder | Scenario::CounterOrder => 2,
        _ => 1,
    };
    let n = tc.draw(gs::integers::<usize>().min_value(minimum).max_value(8));
    let mut shapes = Vec::new();
    for i in 0..n {
        let suffix = draw_name_suffix(tc);
        let name = format!("f{i}_{suffix}");
        let mut hash = tc.draw(gs::integers::<u64>().max_value((1 << 60) - 1));
        if level == Level::CsIr && tc.draw(gs::booleans()) {
            hash |= 1 << 60;
        }
        let counter_len = tc.draw(gs::sampled_from(&COUNTER_LENGTHS));
        // Bitmap lengths must match across inputs for merge; content varies.
        let bitmap_len = draw_bitmap_len(tc, major);
        // Value site counts must line up across inputs; entries merge per site.
        let value_sites = if scenario == Scenario::ValueSites {
            tc.draw(gs::integers::<usize>().min_value(0).max_value(3))
        } else {
            0
        };
        shapes.push((name.clone(), hash, counter_len, bitmap_len, value_sites));
        if scenario == Scenario::SharedName && tc.draw(gs::booleans()) {
            shapes.push((name, hash ^ 1, counter_len, bitmap_len, value_sites));
        }
    }
    let order: Vec<_> = (0..shapes.len()).collect();
    let layouts = (0..inputs)
        .map(|_| {
            // Shrink towards a real reorder, including for two functions.
            let reordered = || {
                let mut shuffled = tc.draw(gs::permutations(&order));
                if shuffled == order {
                    shuffled.swap(0, 1);
                }
                shuffled
            };
            Layout {
                is_32_bit: scenario == Scenario::Raw32 || tc.draw(gs::booleans()),
                big_endian: tc.draw(gs::booleans()),
                compress: tc.draw(gs::booleans()),
                counter_order: if scenario == Scenario::CounterOrder {
                    reordered()
                } else {
                    order.clone()
                },
                name_order: if scenario == Scenario::NameOrder {
                    reordered()
                } else {
                    order.clone()
                },
                name_blocks: draw_name_blocks(tc),
                binary_ids: draw_binary_ids(tc, major),
                vtables: draw_vtables(tc, major),
                uniform_counters: draw_uniform_counters(tc, major),
            }
        })
        .collect::<Vec<_>>();
    // LLVM 11-17 cannot resolve internal indirect targets in big-endian raw
    // profiles. Every input's targets must be shared, so fall back to external
    // callees if any input is big-endian.
    let allow_internal = major >= 18 || layouts.iter().all(|layout| !layout.big_endian);
    // Target structure is shared across inputs; the counts vary per input.
    let indirect_shape: Vec<Vec<Vec<Option<usize>>>> = if scenario == Scenario::ValueSites {
        shapes
            .iter()
            .map(|_| {
                let sites = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
                (0..sites)
                    .map(|_| {
                        let entries = tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
                        let mut targets: Vec<Option<usize>> = (0..entries)
                            .map(|_| {
                                if allow_internal && tc.draw(gs::booleans()) {
                                    Some(
                                        tc.draw(
                                            gs::integers::<usize>()
                                                .min_value(0)
                                                .max_value(shapes.len() - 1),
                                        ),
                                    )
                                } else {
                                    None
                                }
                            })
                            .collect();
                        // One entry per callee; the value profiles are histograms.
                        targets.sort_unstable();
                        targets.dedup();
                        targets
                    })
                    .collect()
            })
            .collect()
    } else {
        vec![Vec::new(); shapes.len()]
    };
    let profiles = (0..inputs)
        .map(|_| Profile {
            level,
            entry_first,
            records: shapes
                .iter()
                .enumerate()
                .map(
                    |(i, (name, hash, counter_len, bitmap_len, value_sites))| Record {
                        name: name.clone(),
                        hash: *hash,
                        counts: tc.draw(
                            gs::vecs(gs::integers::<u64>().max_value(max_count))
                                .min_size(*counter_len)
                                .max_size(*counter_len),
                        ),
                        bitmap_bytes: if *bitmap_len == 0 {
                            Vec::new()
                        } else {
                            tc.draw(
                                gs::vecs(gs::integers::<u8>())
                                    .min_size(*bitmap_len)
                                    .max_size(*bitmap_len),
                            )
                        },
                        mem_op_sizes: (0..*value_sites)
                            .map(|_| {
                                let entries =
                                    tc.draw(gs::integers::<usize>().min_value(0).max_value(3));
                                let mut site = (0..entries)
                                    .map(|_| ValueEntry {
                                        value: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                                        count: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                                    })
                                    .collect::<Vec<_>>();
                                // A site is a histogram: one entry per observed value.
                                site.sort_unstable_by_key(|entry| entry.value);
                                site.dedup_by_key(|entry| entry.value);
                                canonicalize_site(&mut site);
                                site
                            })
                            .collect(),
                        indirect_callsites: indirect_shape[i]
                            .iter()
                            .map(|targets| {
                                targets
                                    .iter()
                                    .map(|target| IndirectEntry {
                                        name: target.map(|target| shapes[target].0.clone()),
                                        count: tc.draw(gs::integers::<u64>().max_value(1 << 16)),
                                    })
                                    .collect()
                            })
                            .collect(),
                    },
                )
                .collect(),
        })
        .collect();
    (profiles, layouts)
}
