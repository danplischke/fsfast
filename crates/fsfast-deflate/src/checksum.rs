//! Adler-32 (RFC 1950, section 8.2 and 9) and CRC-32 (RFC 1952, section 8).
//!
//! The code in this file is the portable implementation: tables and
//! arithmetics, no hardware instructions and no `unsafe`. It is the
//! reference, and all there is on a CPU or a target without the kernels of
//! `simd.rs`, which take the long inputs where the CPU has the
//! instructions (carry-less multiplication and the CRC-32 instructions for
//! the CRC, NEON, SSSE3 or AVX2 for Adler-32).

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
        // The kernel takes the whole blocks and leaves the rest (or
        // everything, if there is no kernel) to the portable code.
        let (s1, s2, rest) =
            crate::simd::adler32(self.s1, self.s2, data).unwrap_or((self.s1, self.s2, data));
        (self.s1, self.s2) = adler32_portable(s1, s2, rest);
    }

    /// The checksum of everything added so far: `s2 * 65536 + s1`.
    pub fn value(&self) -> u32 {
        (self.s2 << 16) | self.s1
    }
}

/// The two sums after `data`, from the sums `s1` and `s2` (all four below
/// 65521): the portable implementation.
pub(crate) fn adler32_portable(mut s1: u32, mut s2: u32, data: &[u8]) -> (u32, u32) {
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
    (s1, s2)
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
        // Pre- and post-conditioning happen here, not in the caller.
        let c = self.value ^ 0xffff_ffff;
        let c = crate::simd::crc32(c, data).unwrap_or_else(|| crc32_portable(c, data));
        self.value = c ^ 0xffff_ffff;
    }

    /// The checksum of everything added so far.
    pub fn value(&self) -> u32 {
        self.value
    }
}

/// The CRC register after `data`, from the register `c` (both without the
/// conditioning): the portable implementation, slicing by sixteen.
pub(crate) fn crc32_portable(mut c: u32, data: &[u8]) -> u32 {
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
    c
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
    use crate::simd;

    impl Crc32 {
        /// `update` and `value` in one expression.
        fn update_value(mut self, data: &[u8]) -> u32 {
            self.update(data);
            self.value()
        }
    }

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
    /// xorshift64*: test data that is the same on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| (self.next() >> 32) as u8).collect()
        }
        /// A pair of Adler-32 sums as they stand between two updates.
        fn sums(&mut self) -> (u32, u32) {
            (self.below(65521) as u32, self.below(65521) as u32)
        }
    }

    /// The bytes Python made the values below from:
    /// `bytes(((i*7+3) ^ (i>>8)) & 0xff for i in range(n))`.
    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 7 + 3) ^ (i >> 8)) as u8).collect()
    }

    /// `(length, zlib.crc32, zlib.adler32)` of `pattern(length)`, from
    /// Python 3 with zlib 1.2.12.
    const KNOWN: [(usize, u32, u32); 7] = [
        (64, 0xcbd9_ecf0, 0x492d_1ce1),
        (255, 0x8af1_eb92, 0xc203_7e85),
        (256, 0x7882_5239, 0x4193_7f81),
        (4096, 0x0762_e9e3, 0xc615_f86a),
        (5552, 0x82f5_50cd, 0x4e07_cb3f),
        (100_000, 0x3f7d_7726, 0xf1dd_9a0f),
        (1 << 20, 0xe530_da0d, 0x47bc_7789),
    ];
    /// `zlib.crc32` and `zlib.adler32` of 2^20 bytes of FF.
    const KNOWN_FF: (u32, u32) = (0x956b_ac74, 0x8e88_ef11);

    /// A kernel's sums with the rest added by the portable code, as
    /// `Adler32::update` does; `None` if the kernel did not run.
    fn adler_with(kernel: simd::AdlerKernel, s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32)> {
        let (s1, s2, rest) = kernel(s1, s2, data)?;
        assert!(s1 < ADLER_BASE && s2 < ADLER_BASE, "sums are reduced");
        assert!(rest.len() < 32, "only less than a block is left");
        assert_eq!(
            rest.as_ptr_range().end,
            data.as_ptr_range().end,
            "the rest is the end of the data"
        );
        Some(adler32_portable(s1, s2, rest))
    }

    fn value(sums: (u32, u32)) -> u32 {
        (sums.1 << 16) | sums.0
    }

    /// What a kernel of `simd.rs` needs, written down a second time on
    /// purpose: whether this CPU has the features it asks for, and the
    /// shortest input it takes. `None` for a name this table does not know.
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    fn kernel_needs(name: &str) -> Option<(bool, usize)> {
        use std::arch::is_aarch64_feature_detected as detected;
        let pmull = detected!("neon") && detected!("aes") && detected!("crc");
        match name {
            "aarch64 crc" => Some((detected!("crc"), 0)),
            "aarch64 pmull, 4 lanes" => Some((pmull, 64)),
            "aarch64 pmull, 16 lanes" => Some((pmull, 256)),
            "aarch64 neon" => Some((detected!("neon"), 32)),
            _ => None,
        }
    }

    /// As above, for x86-64.
    #[cfg(target_arch = "x86_64")]
    fn kernel_needs(name: &str) -> Option<(bool, usize)> {
        use std::arch::is_x86_feature_detected as detected;
        let clmul = detected!("pclmulqdq") && detected!("sse2");
        match name {
            "x86_64 pclmulqdq, 4 lanes" => Some((clmul, 64)),
            "x86_64 pclmulqdq, 8 lanes" => Some((clmul, 128)),
            "x86_64 ssse3" => Some((detected!("ssse3"), 16)),
            "x86_64 avx2" => Some((detected!("avx2"), 32)),
            _ => None,
        }
    }

    /// Other architectures have no kernels.
    #[cfg(not(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        target_arch = "x86_64"
    )))]
    fn kernel_needs(_name: &str) -> Option<(bool, usize)> {
        None
    }

    /// The lengths a kernel with the shortest input `min` is asked about:
    /// exactly `min`, one more, some whole blocks more, and 4096.
    fn lengths_from(min: usize) -> [usize; 4] {
        [min, min + 1, min + 191, 4096]
    }

    // spec: none
    // The dispatch is ours (plan decision D14): a kernel runs when the CPU
    // has its features and the input is long enough, and says `None`
    // otherwise, and then the portable code does the work. A kernel that
    // never runs (a threshold too high, the name of another feature) gives
    // the right checksums all the same, so that it runs is asserted here:
    // for every kernel of this architecture, if the CPU has its features
    // (asked again here with `is_*_feature_detected!`), an input of the
    // kernel's shortest length or more gets `Some`, equal to the portable
    // result; a shorter input, or a CPU without the features, gets `None`.
    // Apple silicon has NEON, PMULL and the CRC-32 instructions in every
    // model (they are target features of aarch64-apple-darwin), so there
    // every aarch64 kernel must have run.
    #[test]
    fn kernels_of_this_cpu_run() {
        let data = pattern(4096);
        let mut ran = Vec::new();
        for (name, kernel) in simd::crc_kernels() {
            let (detected, min) =
                kernel_needs(name).unwrap_or_else(|| panic!("no expectations for {name}"));
            for len in lengths_from(min) {
                let data = &data[..len];
                let expected = detected.then(|| crc32_portable(0x1234_5678, data));
                assert_eq!(
                    kernel(0x1234_5678, data),
                    expected,
                    "{name}, {len} bytes, features detected: {detected}"
                );
            }
            if min > 0 {
                assert_eq!(kernel(0, &data[..min - 1]), None, "{name}, below {min}");
            }
            ran.push((*name, detected));
        }
        for (name, kernel) in simd::adler_kernels() {
            let (detected, min) =
                kernel_needs(name).unwrap_or_else(|| panic!("no expectations for {name}"));
            for len in lengths_from(min) {
                let data = &data[..len];
                let expected = detected.then(|| adler32_portable(1, 0, data));
                assert_eq!(
                    adler_with(*kernel, 1, 0, data),
                    expected,
                    "{name}, {len} bytes, features detected: {detected}"
                );
            }
            assert!(
                kernel(1, 0, &data[..min - 1]).is_none(),
                "{name}, below {min}"
            );
            ran.push((*name, detected));
        }
        println!("kernels (name, ran): {ran:?}");
        let (crc, adler) = (simd::crc_kernels().len(), simd::adler_kernels().len());
        if cfg!(all(target_arch = "aarch64", target_vendor = "apple")) {
            assert_eq!((crc, adler), (3, 1));
            assert!(ran.iter().all(|(_, ran)| *ran), "{ran:?}");
        }
        if cfg!(target_arch = "x86_64") {
            assert_eq!((crc, adler), (2, 2));
        }
    }

    // spec: RFC1952:8:9 RFC1952:8:5
    // RFC 1952, 8: "c = crc_table[(c ^ buf[n]) & 0xff] ^ (c >> 8);" per
    // byte, from a running crc. The recurrence itself (not our tables), the
    // portable code and every hardware kernel of this CPU give the same
    // register for every length 0..=4096, from a zero, an all-ones and a
    // random register.
    #[test]
    fn crc_kernels_are_the_recurrence_for_every_length() {
        let recurrence = |mut c: u32, data: &[u8]| {
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xedb8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            c
        };
        let mut rng = Rng(0x00c0_ffee);
        let data = rng.bytes(4096);
        for len in 0..=4096 {
            let data = &data[..len];
            for start in [0, 0xffff_ffff, rng.next() as u32] {
                let expected = recurrence(start, data);
                assert_eq!(crc32_portable(start, data), expected, "portable, {len}");
                for (name, kernel) in simd::crc_kernels() {
                    if let Some(c) = kernel(start, data) {
                        assert_eq!(c, expected, "{name}, length {len}, from {start:08x}");
                    }
                }
                assert_eq!(
                    Crc32::from_value(!start).update_value(data),
                    !expected,
                    "Crc32::update, length {len}"
                );
            }
        }
    }

    // spec: RFC1950:9:6 RFC1950:9:7 RFC1950:8.2:1
    // RFC 1950, 9: "s1 = (s1 + buf[n]) % BASE; s2 = (s2 + s1) % BASE;" per
    // byte, and 8.2: the modulo can be delayed for 5552 bytes. The
    // recurrence itself, the portable code and every hardware kernel of
    // this CPU give the same sums for every length 0..=4096 of random bytes
    // and of FF bytes, from the initial sums, from the largest ones (65520,
    // 65520: with FF bytes the largest values a kernel can hold before it
    // reduces) and from random ones.
    #[test]
    fn adler_kernels_are_the_recurrence_for_every_length() {
        let recurrence = |(mut s1, mut s2): (u32, u32), data: &[u8]| {
            for &b in data {
                s1 = (s1 + u32::from(b)) % 65_521;
                s2 = (s2 + s1) % 65_521;
            }
            (s1, s2)
        };
        let mut rng = Rng(0x0ad1_e432);
        let random = rng.bytes(4096);
        let ones = vec![0xffu8; 4096];
        for len in 0..=4096 {
            for data in [&random[..len], &ones[..len]] {
                for start in [(1, 0), (65_520, 65_520), rng.sums()] {
                    let expected = recurrence(start, data);
                    assert_eq!(
                        adler32_portable(start.0, start.1, data),
                        expected,
                        "portable, {len}"
                    );
                    for (name, kernel) in simd::adler_kernels() {
                        if let Some(sums) = adler_with(*kernel, start.0, start.1, data) {
                            assert_eq!(sums, expected, "{name}, length {len}, from {start:?}");
                        }
                    }
                    let mut a = Adler32::from_value(value(start));
                    a.update(data);
                    assert_eq!(a.value(), value(expected), "Adler32::update, length {len}");
                }
            }
        }
    }

    // spec: RFC1950:8.2:1
    // RFC 1950, 8.2: "The modulo on unsigned long accumulators can be
    // delayed for 5552 bytes". The kernels reduce after 5552 or 5536
    // bytes; inputs of FF bytes from the sums (65520, 65520), of lengths
    // around every multiple of both up to five and of a random length up
    // to 1 MiB, would overflow a kernel that waited longer or collected in
    // too narrow a lane. Random data of random lengths as well, for the
    // CRC kernels too (where long inputs take the sixteen lanes).
    #[test]
    fn kernels_are_the_portable_code_for_long_inputs() {
        let mut rng = Rng(0x10e6);
        let ones = vec![0xffu8; 1 << 20];
        let random = rng.bytes(1 << 20);
        let mut lengths: Vec<usize> = Vec::new();
        for multiple in 1..=5 {
            for base in [5536, 5552] {
                lengths.extend(base * multiple - 40..=base * multiple + 40);
            }
        }
        for _ in 0..60 {
            lengths.push(4096 + rng.below((1 << 20) - 4096));
        }
        lengths.push(1 << 20);
        for len in lengths {
            for data in [&ones[..len], &random[random.len() - len..]] {
                for start in [(65_520, 65_520), rng.sums()] {
                    let expected = adler32_portable(start.0, start.1, data);
                    for (name, kernel) in simd::adler_kernels() {
                        if let Some(sums) = adler_with(*kernel, start.0, start.1, data) {
                            assert_eq!(sums, expected, "{name}, length {len}, from {start:?}");
                        }
                    }
                }
                let start = rng.next() as u32;
                let expected = crc32_portable(start, data);
                for (name, kernel) in simd::crc_kernels() {
                    if let Some(c) = kernel(start, data) {
                        assert_eq!(c, expected, "{name}, length {len}");
                    }
                }
            }
        }
    }

    // spec: none
    // Memory safety and alignment are not in any RFC: a kernel must give
    // the portable code's result wherever its input starts. Every offset
    // 0..64 into a buffer (so every alignment of the first byte to 64
    // bytes, the widest vector and the cache line) with lengths that end
    // on, before and after block boundaries.
    #[test]
    fn kernels_do_not_depend_on_alignment() {
        let mut rng = Rng(0xa119);
        let buffer = rng.bytes(64 + 6000);
        for offset in 0..64 {
            for len in [
                0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 255, 256, 257, 511, 512, 513,
                1000, 4095, 4096, 5536, 5552, 5553, 6000,
            ] {
                let data = &buffer[offset..offset + len];
                let c = rng.next() as u32;
                let expected = crc32_portable(c, data);
                for (name, kernel) in simd::crc_kernels() {
                    if let Some(got) = kernel(c, data) {
                        assert_eq!(got, expected, "{name}, offset {offset}, length {len}");
                    }
                }
                let start = rng.sums();
                let expected = adler32_portable(start.0, start.1, data);
                for (name, kernel) in simd::adler_kernels() {
                    if let Some(sums) = adler_with(*kernel, start.0, start.1, data) {
                        assert_eq!(sums, expected, "{name}, offset {offset}, length {len}");
                    }
                }
            }
        }
    }

    // spec: RFC1952:8:5 RFC1950:9:4 RFC1950:9:5
    // RFC 1952, 8: "Update a running crc with the bytes buf[0..len-1] and
    // return the updated crc", and RFC 1950, 9, the same for Adler-32 from
    // the two halves of the running value. Through the public types (so
    // through whichever kernels this CPU has): a megabyte cut at random
    // points, in pieces from empty to 20 000 bytes, gives the portable
    // code's value of the whole, 200 times with different cuts.
    #[test]
    fn updates_at_random_points_give_the_value_of_the_whole() {
        let mut rng = Rng(0x5911_7000);
        let data = rng.bytes(1 << 20);
        let crc = !crc32_portable(!0, &data);
        let adler = value(adler32_portable(1, 0, &data));
        for round in 0..200 {
            // Small pieces in some rounds, so that updates below every
            // kernel's minimum are mixed with long ones.
            let largest = [20_000, 700, 70][round % 3];
            let mut c = Crc32::new();
            let mut a = Adler32::new();
            let mut rest = &data[..];
            while !rest.is_empty() {
                let (piece, after) = rest.split_at(rng.below(largest + 1).min(rest.len()));
                c.update(piece);
                a.update(piece);
                rest = after;
            }
            assert_eq!(c.value(), crc, "round {round}");
            assert_eq!(a.value(), adler, "round {round}");
        }
    }

    // spec: RFC1952:8:1 RFC1950:2.2:29
    // RFC 1952, 8, the CRC of gzip, and RFC 1950, 2.2, Adler-32: values
    // of an independent implementation (Python 3's zlib.crc32 and
    // zlib.adler32, zlib 1.2.12) for inputs long enough for every kernel,
    // from each kernel of this CPU alone and from the public functions,
    // also continued from a running value (zlib.crc32(d, 0xdeadbeef) and
    // zlib.adler32(d, 0xfff0fff0)).
    #[test]
    fn kernels_give_zlibs_values() {
        let ones = vec![0xffu8; 1 << 20];
        let mut inputs: Vec<(Vec<u8>, u32, u32)> = KNOWN
            .iter()
            .map(|&(n, crc, adler)| (pattern(n), crc, adler))
            .collect();
        inputs.push((ones, KNOWN_FF.0, KNOWN_FF.1));
        for (data, crc, adler) in &inputs {
            let len = data.len();
            assert_eq!(crc32(data), *crc, "crc32, length {len}");
            assert_eq!(adler32(data), *adler, "adler32, length {len}");
            for (name, kernel) in simd::crc_kernels() {
                if let Some(c) = kernel(0xffff_ffff, data) {
                    assert_eq!(!c, *crc, "{name}, length {len}");
                }
            }
            for (name, kernel) in simd::adler_kernels() {
                if let Some(sums) = adler_with(*kernel, 1, 0, data) {
                    assert_eq!(value(sums), *adler, "{name}, length {len}");
                }
            }
        }
        let data = pattern(100_000);
        assert_eq!(
            Crc32::from_value(0xdead_beef).update_value(&data),
            0xda52_0388
        );
        let mut a = Adler32::from_value(0xfff0_fff0);
        a.update(&data);
        assert_eq!(a.value(), 0xe46f_9a0d);
        for (name, kernel) in simd::crc_kernels() {
            if let Some(c) = kernel(!0xdead_beef, &data) {
                assert_eq!(!c, 0xda52_0388, "{name}");
            }
        }
        for (name, kernel) in simd::adler_kernels() {
            if let Some(sums) = adler_with(*kernel, 0xfff0, 0xfff0, &data) {
                assert_eq!(value(sums), 0xe46f_9a0d, "{name}");
            }
        }
    }

    // spec: RFC1952:8:1 RFC1950:2.2:29
    // The same values of zlib from the portable code alone, called
    // directly: this is the path of a CPU without the instructions and of
    // every target that has no kernels, whatever the machine of the test
    // has.
    #[test]
    fn the_portable_fallback_alone_gives_zlibs_values() {
        for (n, crc, adler) in KNOWN {
            let data = pattern(n);
            assert_eq!(!crc32_portable(!0, &data), crc, "length {n}");
            assert_eq!(value(adler32_portable(1, 0, &data)), adler, "length {n}");
        }
        let ones = vec![0xffu8; 1 << 20];
        assert_eq!(!crc32_portable(!0, &ones), KNOWN_FF.0);
        assert_eq!(value(adler32_portable(1, 0, &ones)), KNOWN_FF.1);
        assert_eq!(!crc32_portable(!0, b"123456789"), 0xcbf4_3926);
        assert_eq!(value(adler32_portable(1, 0, b"Wikipedia")), 0x11e6_0398);
        let data = pattern(100_000);
        assert_eq!(!crc32_portable(!0xdead_beef, &data), 0xda52_0388);
        assert_eq!(value(adler32_portable(0xfff0, 0xfff0, &data)), 0xe46f_9a0d);
    }
}
