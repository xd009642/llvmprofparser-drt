use crate::{
    profile::{Level, Profile, Record},
    raw::Layout,
};
use clap::ValueEnum;
use hegel::{TestCase, generators as gs};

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
}

pub fn draw(
    tc: &TestCase,
    major: u8,
    scenario: Scenario,
    level: Option<Level>,
) -> (Profile, Layout) {
    let level = level
        .unwrap_or_else(|| tc.draw(gs::sampled_from(&[Level::FrontEnd, Level::Ir, Level::CsIr])));
    // RawInstrProfReader::MaxCounterValue in LLVM 18+ rejects larger counts.
    // getInstrMaxCountValue reserves the top two values on older releases.
    let max_count = if major >= 18 { 1 << 56 } else { u64::MAX - 2 };
    let minimum = match scenario {
        Scenario::NameOrder | Scenario::CounterOrder => 2,
        _ => 1,
    };
    let n = tc.draw(gs::integers::<usize>().min_value(minimum).max_value(10));
    let mut records = Vec::new();
    for i in 0..n {
        // A nonnumeric prefix avoids the optional value-profile grammar and
        // gives unrelated records distinct names even during shrinking.
        let suffix = tc.draw(
            gs::text()
                .alphabet("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.$:-/")
                .max_size(48),
        );
        let name = format!("f{i}_{suffix}");
        // NamedInstrProfRecord reserves the top four bits for flags.
        let mut hash = tc.draw(gs::integers::<u64>().max_value((1 << 60) - 1));
        if level == Level::CsIr && tc.draw(gs::booleans()) {
            hash |= 1 << 60;
        }
        let counts = || {
            gs::vecs(gs::integers::<u64>().max_value(max_count))
                .min_size(1)
                .max_size(16)
        };
        records.push(Record {
            name: name.clone(),
            hash,
            counts: tc.draw(counts()),
        });
        if scenario == Scenario::SharedName && i == 0 {
            records.push(Record {
                name,
                hash: hash ^ 1,
                counts: tc.draw(counts()),
            });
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
        is_32_bit: scenario == Scenario::Raw32,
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
            order
        },
    };
    (Profile { level, records }, layout)
}
