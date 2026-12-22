//! Adler-32 (RFC 1950, section 8.2 and 9) and CRC-32 (RFC 1952, section 8).
//!
//! Both are plain table/arithmetics implementations: no hardware
//! instructions and no `unsafe`.

use std::sync::LazyLock;

/// The modulus of both Adler-32 sums: the largest prime below 65536.
const ADLER_BASE: u32 = 65521;
/// The number of bytes after which the sums must be reduced: the largest n
/// with `255 * n * (n + 1) / 2 + (n + 1) * (BASE - 1) < 2^32` (RFC 1950,
/// 8.2: "the modulo ... can be delayed for 5552 bytes").
const ADLER_NMAX: usize = 5552;

/// How often each byte of a block of 16 is added to s2.
const ADLER_WEIGHTS: [u8; 16] = [16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1];

/// A running Adler-32 checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adler32 {
    s1: u32,
    s2: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// The checksum of no data: 1.
    pub fn new() -> Self {
        Self { s1: 1, s2: 0 }
    }

    /// Continues from a checksum value returned by [`Adler32::value`].
    pub fn from_value(value: u32) -> Self {
        Self {
            s1: value & 0xffff,
            s2: (value >> 16) & 0xffff,
        }
    }

    /// Adds `data` to the checksum.
    pub fn update(&mut self, data: &[u8]) {
        let (mut s1, mut s2) = (self.s1, self.s2);
        for chunk in data.chunks(ADLER_NMAX) {
            // 16 bytes at a time: s1 grows by their sum, and s2 by 16
            // times the old s1 plus the bytes weighted 16, 15, ... 1.
            // Both sums fit 16 bits (at most 255 * 136) and have no
            // dependency from byte to byte, which the compiler turns into
            // vector code; a byte at a time is a chain of two additions
            // per byte.
            let (blocks, tail) = chunk.as_chunks::<64>();
            for block in blocks {
                // Four blocks of 16 whose sums do not depend on each
                // other; a byte of block k is added 16 * (3 - k) times
                // more often than its weight in the block says.
                let (quarters, _) = block.as_chunks::<16>();
                let mut sum = 0u32;
                let mut weighted = 0u32;
                for quarter in quarters {
                    let mut q_sum = 0u16;
                    let mut q_weighted = 0u16;
                    for (&b, weight) in quarter.iter().zip(ADLER_WEIGHTS) {
                        q_sum += u16::from(b);
                        q_weighted += u16::from(b) * u16::from(weight);
                    }
                    weighted += 16 * sum + u32::from(q_weighted);
                    sum += u32::from(q_sum);
                }
                s2 += 64 * s1 + weighted;
                s1 += sum;
            }
            for &b in tail {
                s1 += u32::from(b);
                s2 += s1;
            }
            s1 %= ADLER_BASE;
            s2 %= ADLER_BASE;
        }
        self.s1 = s1;
        self.s2 = s2;
    }

    /// The checksum of everything added so far: `s2 * 65536 + s1`.
    pub fn value(&self) -> u32 {
        (self.s2 << 16) | self.s1
    }
}

/// The Adler-32 checksum of `data`.
pub fn adler32(data: &[u8]) -> u32 {
    let mut a = Adler32::new();
    a.update(data);
    a.value()
}

/// The reflected CRC-32 polynomial of ISO 3309 / ITU-T V.42 (RFC 1952,
/// section 8).
const CRC_POLY: u32 = 0xedb8_8320;

type CrcTables = [[u32; 256]; 16];

/// Slicing-by-16 tables. Table 0 is the table of RFC 1952 section 8 (the CRC
/// of each 8-bit message); table k is table 0 advanced by k more zero bytes,
/// so that sixteen input bytes are folded with sixteen lookups that do not
/// depend on each other instead of sixteen chained ones (measured on an M1:
/// 1.7 GiB/s with eight tables, which is one chain step per eight bytes).
static CRC_TABLES: LazyLock<Box<CrcTables>> = LazyLock::new(|| {
    let mut tables: Box<CrcTables> = Box::new([[0; 256]; 16]);
    let mut first = [0u32; 256];
    for (n, slot) in (0u32..).zip(first.iter_mut()) {
        let mut c = n;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                CRC_POLY ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut previous = first;
    for (k, table) in tables.iter_mut().enumerate() {
        if k > 0 {
            for slot in &mut previous {
                *slot = lookup(&first, *slot as u8) ^ (*slot >> 8);
            }
        }
        *table = previous;
    }
    tables
});

/// `table[byte]`. A `u8` is always in range of 256 entries, so this compiles
/// to a plain load.
#[inline(always)]
fn lookup(table: &[u32; 256], byte: u8) -> u32 {
    table.get(usize::from(byte)).copied().unwrap_or_default()
}

/// A running CRC-32 (IEEE 802.3, the one of gzip and PNG).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crc32 {
    /// The conditioned value (what [`Crc32::value`] returns).
    value: u32,
}

impl Crc32 {
    /// The checksum of no data: 0.
    pub fn new() -> Self {
        Self { value: 0 }
    }

    /// Continues from a checksum value returned by [`Crc32::value`].
    pub fn from_value(value: u32) -> Self {
        Self { value }
    }

    /// Adds `data` to the checksum.
    pub fn update(&mut self, data: &[u8]) {
        let [
            t0,
            t1,
            t2,
            t3,
            t4,
            t5,
            t6,
            t7,
            t8,
            t9,
            t10,
            t11,
            t12,
            t13,
            t14,
            t15,
        ] = &**CRC_TABLES;
        // Pre- and post-conditioning happen here, not in the caller.
        let mut c = self.value ^ 0xffff_ffff;
        let (words, tail) = data.as_chunks::<16>();
        for w in words {
            let [
                b0,
                b1,
                b2,
                b3,
                b4,
                b5,
                b6,
                b7,
                b8,
                b9,
                b10,
                b11,
                b12,
                b13,
                b14,
                b15,
            ] = *w;
            let [c0, c1, c2, c3] = (c ^ u32::from_le_bytes([b0, b1, b2, b3])).to_le_bytes();
            c = lookup(t15, c0)
                ^ lookup(t14, c1)
                ^ lookup(t13, c2)
                ^ lookup(t12, c3)
                ^ lookup(t11, b4)
                ^ lookup(t10, b5)
                ^ lookup(t9, b6)
                ^ lookup(t8, b7)
                ^ lookup(t7, b8)
                ^ lookup(t6, b9)
                ^ lookup(t5, b10)
                ^ lookup(t4, b11)
                ^ lookup(t3, b12)
                ^ lookup(t2, b13)
                ^ lookup(t1, b14)
                ^ lookup(t0, b15);
        }
        for &b in tail {
            c = lookup(t0, (c as u8) ^ b) ^ (c >> 8);
        }
        self.value = c ^ 0xffff_ffff;
    }

    /// The checksum of everything added so far.
    pub fn value(&self) -> u32 {
        self.value
    }
}

/// The CRC-32 of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(data);
    c.value()
}

/// Entry `n` of the byte-at-a-time table (test access to the table of RFC
/// 1952 section 8).
#[cfg(test)]
pub(crate) fn crc_table_entry(n: u8) -> u32 {
    let [t0, ..] = &**CRC_TABLES;
    lookup(t0, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: RFC1952:8:3 RFC1952:8:4
    // RFC 1952, 8: "Table of CRCs of all 8-bit messages", made with
    // c = 0xedb88320L ^ (c >> 1) eight times per entry. Entries 0, 1 and
    // 255 as that construction gives them and as every published table
    // has them.
    #[test]
    fn crc_table_is_the_construction_of_the_sample_code() {
        let make = |n: u32| {
            let mut c = n;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            c
        };
        for n in 0..=255u8 {
            assert_eq!(crc_table_entry(n), make(u32::from(n)));
        }
        assert_eq!(crc_table_entry(0), 0);
        assert_eq!(crc_table_entry(1), 0x7707_3096);
        assert_eq!(crc_table_entry(255), 0x2d02_ef8d);
    }
}
