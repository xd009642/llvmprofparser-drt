//! Generalizes the raw test builders in llvm-profparser's raw_profile.rs.
//! Layout follows llvm/include/llvm/ProfileData/InstrProfData.inc.
use crate::profile::{Level, Profile, name_ref};
use flate2::{Compression, write::ZlibEncoder};
use std::io::{self, Write};

#[derive(Clone, Debug)]
pub struct Layout {
    pub is_32_bit: bool,
    pub big_endian: bool,
    pub compress: bool,
    pub counter_order: Vec<usize>,
    pub name_order: Vec<usize>,
}

pub fn version(major: u8) -> u64 {
    match major {
        11 | 12 => 5,
        13 => 7,
        14..=17 => 8,
        18 => 9,
        19..=22 => 10,
        23 => 11,
        _ => unreachable!("unsupported LLVM major"),
    }
}

impl Layout {
    fn names(&self, profile: &Profile) -> io::Result<Vec<u8>> {
        let names = self
            .name_order
            .iter()
            .map(|&i| profile.records[i].name.as_str())
            .collect::<Vec<_>>()
            .join("\x01");
        let mut out = Vec::new();
        leb128::write::unsigned(&mut out, names.len() as u64)?;
        if self.compress {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(names.as_bytes())?;
            let compressed = encoder.finish()?;
            leb128::write::unsigned(&mut out, compressed.len() as u64)?;
            out.extend(compressed);
        } else {
            out.push(0);
            out.extend_from_slice(names.as_bytes());
        }
        Ok(out)
    }

    pub fn profraw(&self, major: u8, profile: &Profile) -> io::Result<Vec<u8>> {
        let v = version(major);
        let flags = match profile.level {
            Level::FrontEnd => 0,
            Level::Ir => 1 << 56,
            Level::CsIr => 3 << 56,
        };
        let magic = u64::from_be_bytes(if self.is_32_bit {
            *b"\xfflprofR\x81"
        } else {
            *b"\xfflprofr\x81"
        });
        let word = |n: u64| {
            if self.big_endian {
                n.to_be_bytes()
            } else {
                n.to_le_bytes()
            }
        };
        let record_size = match (v, self.is_32_bit) {
            (5..=8, true) => 40,
            (5..=8, false) | (9..=10, true) => 48,
            (9..=10, false) => 64,
            (11, true) => 56,
            (11, false) => 72,
            _ => unreachable!("unknown raw version"),
        };
        let n = profile.records.len();
        let delta = n * record_size;
        let names = self.names(profile)?;
        let mut counters = Vec::new();
        let mut offsets = vec![0; n];
        for &i in &self.counter_order {
            offsets[i] = counters.len();
            counters.extend(profile.records[i].counts.iter().copied().flat_map(word));
        }

        let mut header = vec![magic, v | flags];
        if v >= 7 {
            header.push(0);
        } // BinaryIdsSize
        header.extend([n as u64, 0, (counters.len() / 8) as u64, 0]);
        if v >= 9 {
            header.extend([0; 2]);
        } // bitmap size and padding
        if v >= 11 {
            header.extend([0; 3]);
        } // uniform counters
        header.extend([names.len() as u64, delta as u64]);
        if v >= 9 {
            header.push(0);
        } // BitmapDelta
        header.push(0); // NamesDelta
        if v >= 10 {
            header.extend([0; 2]);
        } // vtables and their names
        header.push(if v >= 10 { 2 } else { 1 }); // ValueKindLast

        let mut out: Vec<_> = header.into_iter().flat_map(word).collect();
        for (i, record) in profile.records.iter().enumerate() {
            let start = out.len();
            out.extend(word(name_ref(&record.name)));
            out.extend(word(record.hash));
            // Before v8 CounterPtr was absolute. From v8 it is relative
            // to this record, while CountersDelta is relative to record 0.
            let base = if v >= 8 { i * record_size } else { 0 };
            let ptr = delta + offsets[i] - base;
            let u32_bytes = |x| {
                if self.big_endian {
                    u32::to_be_bytes(x)
                } else {
                    u32::to_le_bytes(x)
                }
            };
            if self.is_32_bit {
                out.extend(u32_bytes(ptr.try_into().expect("bounded profile size")));
            } else {
                out.extend(word(ptr as u64));
            }
            // Optional uniform/bitmap pointers, FunctionPointer and Values.
            let pointers = 2 + usize::from(v >= 9) + usize::from(v >= 11);
            out.resize(out.len() + pointers * if self.is_32_bit { 4 } else { 8 }, 0);
            out.extend(u32_bytes(
                record
                    .counts
                    .len()
                    .try_into()
                    .expect("bounded counter count"),
            ));
            // Zero value sites, device wave size, bitmap length and ABI padding.
            out.resize(start + record_size, 0);
        }
        out.extend(counters);
        out.extend(names);
        out.resize(out.len().next_multiple_of(8), 0);
        Ok(out)
    }
}
