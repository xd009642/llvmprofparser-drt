//! Generalizes the raw test builders in llvm-profparser's raw_profile.rs.
//! Layout follows llvm/include/llvm/ProfileData/InstrProfData.inc.
use crate::profile::{Level, Profile, Record, name_ref};
use flate2::{Compression, write::ZlibEncoder};
use std::io::{self, Write};

/// How the raw names section is split into string refs. LLVM and the parser
/// both loop over concatenated refs and skip zero padding, so the generator can
/// exercise that path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameBlocks {
    /// One string ref holding every name joined by `\x01`.
    Joined,
    /// One string ref per function, each followed by `pad` zero bytes.
    PerName { pad: usize },
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub is_32_bit: bool,
    pub big_endian: bool,
    pub compress: bool,
    pub counter_order: Vec<usize>,
    pub name_order: Vec<usize>,
    pub name_blocks: NameBlocks,
    /// Build IDs written to the raw binary-ID section (v7 and later). Each id
    /// is stored as a length-prefixed, 8-byte-aligned record.
    pub binary_ids: Vec<Vec<u8>>,
    /// Number of vtable records (v10 and later). No vtable names are written.
    pub vtables: usize,
    /// Write one GPU uniform counter per regular counter (v11).
    pub uniform_counters: bool,
}

fn version(major: u8) -> u64 {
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
    /// Append one string ref and `pad` trailing zero bytes.
    fn encode_names(&self, value: &str, out: &mut Vec<u8>, pad: usize) -> io::Result<()> {
        leb128::write::unsigned(out, value.len() as u64)?;
        if self.compress {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(value.as_bytes())?;
            let compressed = encoder.finish()?;
            leb128::write::unsigned(out, compressed.len() as u64)?;
            out.extend(compressed);
        } else {
            out.push(0);
            out.extend_from_slice(value.as_bytes());
        }
        out.resize(out.len() + pad, 0);
        Ok(())
    }

    fn names(&self, profile: &Profile) -> io::Result<Vec<u8>> {
        let ordered = self
            .name_order
            .iter()
            .map(|&i| profile.records[i].name.as_str())
            .collect::<Vec<_>>();
        let mut out = Vec::new();
        match self.name_blocks {
            NameBlocks::Joined => self.encode_names(&ordered.join("\x01"), &mut out, 0)?,
            NameBlocks::PerName { pad } => {
                for name in ordered {
                    self.encode_names(name, &mut out, pad)?;
                }
            }
        }
        Ok(out)
    }

    pub fn profraw(&self, major: u8, profile: &Profile) -> io::Result<Vec<u8>> {
        let v = version(major);
        let mut flags = match profile.level {
            Level::FrontEnd => 0u64,
            Level::Ir => 1 << 56,
            Level::CsIr => 3 << 56,
        };
        // VARIANT_MASK_INSTR_ENTRY (LLVM 12+).
        if profile.entry_first {
            flags |= 1 << 58;
        }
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
        assert!(
            v >= 10 || self.vtables == 0,
            "raw v{v} has no vtable section"
        );
        assert!(
            v >= 7 || self.binary_ids.is_empty(),
            "raw v{v} has no binary id section"
        );
        let mut binary_ids = Vec::new();
        for id in &self.binary_ids {
            binary_ids.extend(word(id.len() as u64));
            binary_ids.extend_from_slice(id);
            binary_ids.resize(binary_ids.len().next_multiple_of(8), 0);
        }
        let mut counters = Vec::new();
        let mut offsets = vec![0; n];
        for &i in &self.counter_order {
            offsets[i] = counters.len();
            counters.extend(profile.records[i].counts.iter().copied().flat_map(word));
        }
        // MC/DC bitmaps are per record and stay in record order. Raw v9
        // (LLVM 18) is the first version with a bitmap section.
        assert!(
            v >= 9 || profile.records.iter().all(|r| r.bitmap_bytes.is_empty()),
            "raw v{v} has no bitmap section"
        );
        let mut bitmaps = Vec::new();
        let mut bitmap_offsets = vec![0; n];
        for (i, record) in profile.records.iter().enumerate() {
            bitmap_offsets[i] = bitmaps.len();
            bitmaps.extend_from_slice(&record.bitmap_bytes);
        }
        let bitmap_padding = bitmaps.len().next_multiple_of(8) - bitmaps.len();
        // Bitmap pointers are relative to the bitmap section, which follows
        // the counter section.
        let bitmap_delta = delta + counters.len();
        // GPU uniform counters (v11) are one per regular counter, laid out in
        // record order after the bitmap section.
        let mut uniform = Vec::new();
        let mut uniform_offsets = vec![0; n];
        if v >= 11 && self.uniform_counters {
            for (i, record) in profile.records.iter().enumerate() {
                uniform_offsets[i] = uniform.len();
                uniform.extend(record.counts.iter().copied().flat_map(word));
            }
        }
        let num_uniform = uniform.len() / 8;
        let uniform_delta = delta + counters.len() + bitmaps.len() + bitmap_padding;

        let mut header = vec![magic, v | flags];
        if v >= 7 {
            header.push(binary_ids.len() as u64); // BinaryIdsSize
        }
        header.extend([n as u64, 0, (counters.len() / 8) as u64, 0]);
        if v >= 9 {
            header.extend([bitmaps.len() as u64, bitmap_padding as u64]);
        }
        if v >= 11 {
            header.extend([num_uniform as u64, 0, uniform_delta as u64]); // uniform counters
        }
        header.extend([names.len() as u64, delta as u64]);
        if v >= 9 {
            header.push(bitmap_delta as u64); // BitmapDelta
        }
        header.push(0); // NamesDelta
        if v >= 10 {
            header.extend([self.vtables as u64, 0]); // vtables and their names
        }
        header.push(if v >= 10 { 2 } else { 1 }); // ValueKindLast

        let mut out: Vec<_> = header.into_iter().flat_map(word).collect();
        out.extend(&binary_ids);
        let u32_bytes = |x: u32| {
            if self.big_endian {
                u32::to_be_bytes(x)
            } else {
                u32::to_le_bytes(x)
            }
        };
        let pointer = |x: u64| -> Vec<u8> {
            if self.is_32_bit {
                u32_bytes(u32::try_from(x).expect("bounded profile size")).to_vec()
            } else {
                word(x).to_vec()
            }
        };
        // Indirect targets are function addresses, truncated on 32-bit targets
        // exactly as the reader widens them back to u64.
        let address = |name: &str| -> u64 {
            let hash = name_ref(name);
            if self.is_32_bit {
                u64::from(hash as u32)
            } else {
                hash
            }
        };
        // A value-profile block: `total_size`, kind count, then per kind the
        // site count, one byte per site and the (value, count) pairs.
        let value_blob = |record: &Record| -> Vec<u8> {
            if record.indirect_callsites.is_empty() && record.mem_op_sizes.is_empty() {
                return Vec::new();
            }
            let mut body = Vec::new();
            body.extend(u32_bytes(
                (usize::from(!record.indirect_callsites.is_empty())
                    + usize::from(!record.mem_op_sizes.is_empty())) as u32,
            ));
            if !record.indirect_callsites.is_empty() {
                body.extend(u32_bytes(0)); // IPVK_IndirectCallTarget
                let counts: Vec<u8> = record
                    .indirect_callsites
                    .iter()
                    .map(|site| u8::try_from(site.len()).expect("bounded value entries"))
                    .collect();
                body.extend(u32_bytes(record.indirect_callsites.len() as u32));
                body.extend(&counts);
                body.resize(
                    body.len() + (counts.len().next_multiple_of(8) - counts.len()),
                    0,
                );
                for site in &record.indirect_callsites {
                    for entry in site {
                        let target = entry.name.as_deref().map(|name| address(name)).unwrap_or(0);
                        body.extend(word(target));
                        body.extend(word(entry.count));
                    }
                }
            }
            if !record.mem_op_sizes.is_empty() {
                body.extend(u32_bytes(1)); // IPVK_MemOPSize
                let counts: Vec<u8> = record
                    .mem_op_sizes
                    .iter()
                    .map(|site| u8::try_from(site.len()).expect("bounded value entries"))
                    .collect();
                body.extend(u32_bytes(record.mem_op_sizes.len() as u32));
                body.extend(&counts);
                body.resize(
                    body.len() + (counts.len().next_multiple_of(8) - counts.len()),
                    0,
                );
                for site in &record.mem_op_sizes {
                    for entry in site {
                        body.extend(word(entry.value));
                        body.extend(word(entry.count));
                    }
                }
            }
            let size = 4 + body.len();
            let mut blob = Vec::with_capacity(size);
            blob.extend(u32_bytes(size as u32));
            blob.extend(body);
            blob
        };
        for (i, record) in profile.records.iter().enumerate() {
            let start = out.len();
            out.extend(word(name_ref(&record.name)));
            out.extend(word(record.hash));
            // Before v8 CounterPtr was absolute. From v8 it is relative
            // to this record, while CountersDelta is relative to record 0.
            let base = if v >= 8 { (i * record_size) as u64 } else { 0 };
            out.extend(pointer(delta as u64 + offsets[i] as u64 - base));
            if v >= 11 {
                let ptr = if num_uniform == 0 {
                    0
                } else {
                    uniform_delta as u64 + uniform_offsets[i] as u64 - base
                };
                out.extend(pointer(ptr)); // UniformCounterPtr
            }
            if v >= 9 {
                // Functions without MC/DC have no usable bitmap pointer.
                let ptr = if record.bitmap_bytes.is_empty() {
                    0
                } else {
                    bitmap_delta as u64 + bitmap_offsets[i] as u64 - base
                };
                out.extend(pointer(ptr)); // BitmapPtr
            }
            out.extend(pointer(address(&record.name))); // FunctionPointer
            out.extend(pointer(0)); // Values
            out.extend(u32_bytes(
                record
                    .counts
                    .len()
                    .try_into()
                    .expect("bounded counter count"),
            ));
            // NumValueSites: indirect call sites, memory-operation sites,
            // vtable sites from v10, then the device wave size from v11.
            let u16_bytes = |x: u16| {
                if self.big_endian {
                    x.to_be_bytes()
                } else {
                    x.to_le_bytes()
                }
            };
            out.extend(u16_bytes(
                record
                    .indirect_callsites
                    .len()
                    .try_into()
                    .expect("bounded value sites"),
            ));
            out.extend(u16_bytes(
                record
                    .mem_op_sizes
                    .len()
                    .try_into()
                    .expect("bounded value sites"),
            ));
            if v >= 10 {
                out.extend(u16_bytes(0)); // Vtable sites
            }
            if v >= 11 {
                out.extend(u16_bytes(0)); // OffloadDeviceWaveSize
            }
            if v >= 9 {
                out.resize(out.len().next_multiple_of(4), 0);
                out.extend(u32_bytes(
                    record
                        .bitmap_bytes
                        .len()
                        .try_into()
                        .expect("bounded bitmap length"),
                ));
            }
            out.resize(start + record_size, 0);
        }
        out.extend(counters);
        if v >= 9 {
            out.extend(&bitmaps);
            out.resize(out.len() + bitmap_padding, 0);
        }
        if v >= 11 {
            out.extend(&uniform);
        }
        out.extend(names);
        out.resize(out.len().next_multiple_of(8), 0);
        // VTableProfileData: u64 name hash, pointer-sized vtable address, u32
        // size, padded to eight bytes. No vtable names follow.
        for _ in 0..self.vtables {
            out.extend(word(0));
            out.extend(pointer(0x1000));
            out.extend(u32_bytes(8));
            out.resize(out.len().next_multiple_of(8), 0);
        }
        for record in &profile.records {
            out.extend(value_blob(record));
        }
        out.resize(out.len().next_multiple_of(8), 0);
        Ok(out)
    }
}
