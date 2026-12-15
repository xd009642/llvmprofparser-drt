use super::*;
use crate::profile::Record;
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

#[hegel::test(test_cases = 2000)]
fn generated_hashes_respect_context_flag(tc: TestCase) {
    let (p, _) = generate::draw(&tc, 23, Scenario::SharedName, None);
    for r in &p.records {
        assert!(r.hash >> 60 == 0 || (r.hash >> 60 == 1 && p.level == Level::CsIr));
    }
    assert_ne!(p.records[0].hash, p.records[1].hash);
}

/// LLVM may reorder records but must preserve multiplicity and structural variants.
#[hegel::test(test_cases = 2000)]
fn record_multiset(tc: TestCase) {
    let (mut profile, _) = generate::draw(&tc, 23, Scenario::SharedName, None);
    profile.records.push(profile.records[0].clone());
    let mut permuted = Profile {
        level: profile.level,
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

/// A flag that changes counter interpretation cannot disappear in projection.
#[hegel::test(test_cases = 2000)]
fn unexpected_entry_first(tc: TestCase) {
    let (profile, _) = generate::draw(&tc, 23, Scenario::Standard, Some(Level::FrontEnd));
    let text = format!(":ir\n:entry_first\n{}", profile.proftext());
    let parsed = llvm_profparser::parse_bytes(text.as_bytes()).expect("entry-first IR profile");
    assert!(Profile::from_parser(&parsed).is_err());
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
                            records: vec![
                                Record {
                                    name: "a".repeat(len - 2),
                                    hash: 0,
                                    counts: vec![0, 1 << 56],
                                },
                                Record {
                                    name: "b".into(),
                                    hash: (1 << 61) - 1,
                                    counts: vec![7],
                                },
                            ],
                        };
                        let layout = Layout {
                            is_32_bit,
                            big_endian,
                            compress,
                            counter_order: vec![1, 0],
                            name_order: if len == 126 { vec![0, 1] } else { vec![1, 0] },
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

/// At scale a single long counter vector must remain ordered and complete.
#[test]
fn long_counter_vector() -> Result<()> {
    let model = Profile {
        level: Level::FrontEnd,
        records: vec![Record {
            name: "large".into(),
            hash: 4,
            counts: (0..200_000).collect(),
        }],
    };
    let layout = Layout {
        is_32_bit: false,
        big_endian: true,
        compress: true,
        counter_order: vec![0],
        name_order: vec![0],
    };
    let raw = layout.profraw(23, &model)?;
    let parsed = llvm_profparser::parse_bytes(&raw)?;
    model.compare(&Profile::from_parser(&parsed)?)?;
    assert_eq!(Profile::from_llvm(&model.proftext())?, model);
    Ok(())
}
