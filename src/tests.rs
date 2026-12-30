use super::*;
use crate::profile::{IndirectEntry, Record, ValueEntry};
use crate::raw::NameBlocks;
use hegel::{TestCase, generators as gs};

/// Every exported name, structural hash and ordered counter vector must be
/// recoverable, including two distinct variants of a single function.
#[hegel::test(test_cases = 2000)]
fn text_round_trip(tc: TestCase) {
    let major = tc.draw(gs::integers::<u8>().min_value(11).max_value(23));
    let (profile, _) = generate::draw(&tc, major, Scenario::SharedName, None);
    let text = profile.proftext();
    let parsed = llvm_profparser::parse_bytes(text.as_bytes()).expect("generated proftext");
    let decoded = Profile::from_parser(&parsed).expect("counter profile");
    assert_eq!(decoded, profile);
}

/// Memory-operation value sites, including empty sites, must survive the text
/// reader and come back in LLVM's canonical order.
#[hegel::test(test_cases = 2000)]
fn text_round_trip_value_sites(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::ValueSites, None);
    let text = profile.proftext();
    let parsed = llvm_profparser::parse_bytes(text.as_bytes()).expect("generated proftext");
    let decoded = Profile::from_parser(&parsed).expect("counter profile");
    assert_eq!(decoded, profile);
}

#[hegel::test(test_cases = 2000)]
fn generated_hashes_respect_context_flag(tc: TestCase) {
    let (p, _) = generate::draw(&tc, 23, Scenario::SharedName, None);
    for r in &p.records {
        assert!(r.hash >> 60 == 0 || (r.hash >> 60 == 1 && p.level == Level::CsIr));
    }
    // Structural variants of one function keep distinct hashes.
    for (i, a) in p.records.iter().enumerate() {
        for b in &p.records[i + 1..] {
            if a.name == b.name {
                assert_ne!(a.hash, b.hash);
            }
        }
    }
}

/// LLVM may reorder records but must preserve multiplicity and structural variants.
#[hegel::test(test_cases = 2000)]
fn record_multiset(tc: TestCase) {
    let (mut profile, _) = generate::draw(&tc, 23, Scenario::SharedName, None);
    profile.records.push(profile.records[0].clone());
    let mut permuted = Profile {
        level: profile.level,
        entry_first: profile.entry_first,
        records: tc.draw(gs::permutations(&profile.records)),
    };
    profile
        .compare(&permuted)
        .expect("equivalent visiting order");
    permuted.records.pop();
    assert!(profile.compare(&permuted).is_err());
}

#[hegel::test(test_cases = 2000)]
fn counter_positions_matter(tc: TestCase) {
    let (mut profile, _) = generate::draw(&tc, 23, Scenario::Standard, None);
    let first = profile.records[0].counts[0];
    profile.records[0].counts.push(first ^ 1);
    let mut other = profile.clone();
    other.records[0].counts.rotate_left(1);
    assert!(profile.compare(&other).is_err());
}

#[hegel::test(test_cases = 2000)]
fn level_matters(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::Standard, None);
    let mut other = profile.clone();
    other.level = match profile.level {
        Level::FrontEnd => Level::Ir,
        Level::Ir => Level::CsIr,
        Level::CsIr => Level::FrontEnd,
    };
    assert!(profile.compare(&other).is_err());
}

/// A flag that changes counter interpretation must survive projection.
#[hegel::test(test_cases = 2000)]
fn entry_first_is_preserved(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::Standard, Some(Level::FrontEnd));
    let mut clean = profile.clone();
    clean.level = Level::FrontEnd;
    clean.entry_first = false;
    let text = format!(":ir\n:entry_first\n{}", clean.proftext());
    let parsed = llvm_profparser::parse_bytes(text.as_bytes()).expect("entry-first IR profile");
    let decoded = Profile::from_parser(&parsed).expect("counter profile");
    assert!(decoded.entry_first);
}

/// A truncated LLVM export must never be accepted as a shorter vector.
#[hegel::test(test_cases = 2000)]
fn truncated_export(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::Standard, None);
    let text = profile.proftext();
    let (truncated, _) = text.trim_end().rsplit_once('\n').expect("final count");
    assert!(Profile::from_llvm(truncated).is_err());
}

/// A missing name must not be treated as an empty or filtered-out record.
#[hegel::test(test_cases = 2000)]
fn unresolved_name(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::Standard, None);
    let mut parsed =
        llvm_profparser::parse_bytes(profile.proftext().as_bytes()).expect("valid text");
    let mut unnamed = parsed.records()[0].clone();
    unnamed.name = None;
    parsed.push_record(unnamed);
    assert!(Profile::from_parser(&parsed).is_err());
}

/// The raw writer must agree with the actual ABI even if the parser under
/// test disagrees. Exercise padding, ULEB128 length transitions, unequal
/// counter groups and independent layout changes on every installed major.
#[test]
fn llvm_reads_raw_layouts() -> Result<()> {
    let tools = llvm::discover(&[])?;
    ensure!(!tools.is_empty(), "need llvm-profdata for the raw ABI test");
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.profraw");
    for (major, binary) in &tools {
        let llvm = Llvm {
            major: *major,
            binary,
        };
        for is_32_bit in [false, true] {
            for big_endian in [false, true] {
                for compress in [false, true] {
                    for len in [126, 127, 128] {
                        let model = Profile {
                            level: Level::CsIr,
                            entry_first: false,
                            records: vec![
                                Record {
                                    name: "a".repeat(len - 2),
                                    hash: 0,
                                    counts: vec![0, 1 << 56],
                                    bitmap_bytes: Vec::new(),
                                    mem_op_sizes: Vec::new(),
                                    indirect_callsites: Vec::new(),
                                },
                                Record {
                                    name: "b".into(),
                                    hash: (1 << 61) - 1,
                                    counts: vec![7],
                                    bitmap_bytes: Vec::new(),
                                    mem_op_sizes: Vec::new(),
                                    indirect_callsites: Vec::new(),
                                },
                            ],
                        };
                        let layout = Layout {
                            is_32_bit,
                            big_endian,
                            compress,
                            counter_order: vec![1, 0],
                            name_order: if len == 126 { vec![0, 1] } else { vec![1, 0] },
                            name_blocks: NameBlocks::Joined,
                            binary_ids: Vec::new(),
                            vtables: 0,
                            uniform_counters: false,
                        };
                        fs::write(&path, layout.profraw(*major, &model)?)?;
                        let observed = llvm.read(&path, &dir.path().join("export"))?;
                        model
                            .compare(&observed)
                            .with_context(|| format!("LLVM {major}, {layout:?}, length {len}"))?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Raw MC/DC bitmaps live in their own section behind record-relative
/// pointers. Cover unequal lengths, an empty bitmap and reordered groups.
#[test]
fn llvm_reads_raw_bitmaps() -> Result<()> {
    let tools = llvm::discover(&[])?;
    ensure!(
        tools.keys().any(|major| *major >= 18),
        "need llvm-profdata 18 or later for the raw bitmap test"
    );
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bitmap.profraw");
    for (major, binary) in tools.iter().filter(|(major, _)| **major >= 18) {
        let llvm = Llvm {
            major: *major,
            binary,
        };
        let model = Profile {
            level: Level::Ir,
            entry_first: false,
            records: vec![
                Record {
                    name: "a".into(),
                    hash: 1,
                    counts: vec![0, 1 << 56],
                    bitmap_bytes: vec![0x29, 0x04],
                    mem_op_sizes: Vec::new(),
                    indirect_callsites: Vec::new(),
                },
                Record {
                    name: "b".into(),
                    hash: 2,
                    counts: vec![7],
                    bitmap_bytes: vec![0x80],
                    mem_op_sizes: Vec::new(),
                    indirect_callsites: Vec::new(),
                },
                Record {
                    name: "c".into(),
                    hash: 3,
                    counts: vec![8, 9],
                    bitmap_bytes: Vec::new(),
                    mem_op_sizes: Vec::new(),
                    indirect_callsites: Vec::new(),
                },
            ],
        };
        for is_32_bit in [false, true] {
            for big_endian in [false, true] {
                let layout = Layout {
                    is_32_bit,
                    big_endian,
                    compress: false,
                    counter_order: vec![2, 0, 1],
                    name_order: vec![1, 2, 0],
                    name_blocks: NameBlocks::Joined,
                    binary_ids: Vec::new(),
                    vtables: 0,
                    uniform_counters: false,
                };
                fs::write(&path, layout.profraw(*major, &model)?)?;
                let observed = llvm.read(&path, &dir.path().join("bitmap-export"))?;
                model
                    .compare(&observed)
                    .with_context(|| format!("LLVM {major}, {layout:?}"))?;
            }
        }
    }
    Ok(())
}

/// Raw value-profile blocks follow the names section, with an empty site and
/// a populated site on one function and no value data on the next.
#[test]
fn llvm_reads_raw_value_sites() -> Result<()> {
    let tools = llvm::discover(&[])?;
    ensure!(
        !tools.is_empty(),
        "need llvm-profdata for the raw value test"
    );
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("values.profraw");
    for (major, binary) in &tools {
        let llvm = Llvm {
            major: *major,
            binary,
        };
        let model = Profile {
            level: Level::Ir,
            entry_first: false,
            records: vec![
                Record {
                    name: "a".into(),
                    hash: 1,
                    counts: vec![3, 4],
                    bitmap_bytes: Vec::new(),
                    mem_op_sizes: vec![
                        Vec::new(),
                        vec![ValueEntry {
                            value: 16,
                            count: 4,
                        }],
                    ],
                    indirect_callsites: vec![vec![
                        IndirectEntry {
                            // LLVM 11-17 cannot resolve big-endian raw targets.
                            name: (*major >= 18).then(|| "b".into()),
                            count: 2,
                        },
                        IndirectEntry {
                            name: None,
                            count: 1,
                        },
                    ]],
                },
                Record {
                    name: "b".into(),
                    hash: 2,
                    counts: vec![5],
                    bitmap_bytes: Vec::new(),
                    mem_op_sizes: Vec::new(),
                    indirect_callsites: Vec::new(),
                },
            ],
        };
        for is_32_bit in [false, true] {
            for big_endian in [false, true] {
                let layout = Layout {
                    is_32_bit,
                    big_endian,
                    compress: false,
                    counter_order: vec![1, 0],
                    name_order: vec![0, 1],
                    name_blocks: NameBlocks::Joined,
                    binary_ids: Vec::new(),
                    vtables: 0,
                    uniform_counters: false,
                };
                fs::write(&path, layout.profraw(*major, &model)?)?;
                let observed = llvm.read(&path, &dir.path().join("value-export"))?;
                model
                    .compare(&observed)
                    .with_context(|| format!("LLVM {major}, {layout:?}"))?;
            }
        }
    }
    Ok(())
}

/// At scale a single long counter vector must remain ordered and complete.
#[test]
fn long_counter_vector() -> Result<()> {
    let model = Profile {
        level: Level::FrontEnd,
        entry_first: false,
        records: vec![Record {
            name: "large".into(),
            hash: 4,
            counts: (0..200_000).collect(),
            bitmap_bytes: Vec::new(),
            mem_op_sizes: Vec::new(),
            indirect_callsites: Vec::new(),
        }],
    };
    let layout = Layout {
        is_32_bit: false,
        big_endian: true,
        compress: true,
        counter_order: vec![0],
        name_order: vec![0],
        name_blocks: NameBlocks::Joined,
        binary_ids: Vec::new(),
        vtables: 0,
        uniform_counters: false,
    };
    let raw = layout.profraw(23, &model)?;
    let parsed = llvm_profparser::parse_bytes(&raw)?;
    model.compare(&Profile::from_parser(&parsed)?)?;
    assert_eq!(Profile::from_llvm(&model.proftext())?, model);
    Ok(())
}
