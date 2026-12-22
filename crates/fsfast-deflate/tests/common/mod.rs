//! Helpers shared by the integration tests.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::io::{Read, Write};

/// Writes DEFLATE bit streams by hand: fields from the least significant
/// bit, Huffman codes from the most significant (RFC 1951, 3.1.1).
#[derive(Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    fn bit(&mut self, bit: u32) {
        if self.used.is_multiple_of(8) {
            self.bytes.push(0);
        }
        *self.bytes.last_mut().unwrap() |= ((bit & 1) as u8) << (self.used % 8);
        self.used += 1;
    }

    /// A data element other than a Huffman code: least significant bit
    /// first.
    pub fn bits(&mut self, value: u32, n: u32) -> &mut Self {
        for i in 0..n {
            self.bit((u64::from(value) >> i) as u32);
        }
        self
    }

    /// A Huffman code of `n` bits: most significant bit first.
    pub fn code(&mut self, code: u32, n: u32) -> &mut Self {
        for i in (0..n).rev() {
            self.bit(code >> i);
        }
        self
    }

    /// Pads with zero bits to the next byte boundary.
    pub fn align(&mut self) -> &mut Self {
        self.used = self.used.div_ceil(8) * 8;
        self
    }

    /// Whole bytes; the writer must be at a byte boundary.
    pub fn bytes(&mut self, data: &[u8]) -> &mut Self {
        assert_eq!(self.used % 8, 0);
        self.bytes.extend_from_slice(data);
        self.used += 8 * data.len() as u32;
        self
    }

    /// A block header: BFINAL then BTYPE.
    pub fn header(&mut self, last: bool, btype: u32) -> &mut Self {
        self.bits(u32::from(last), 1).bits(btype, 2)
    }

    /// The fixed Huffman code of literal/length symbol `sym` (3.2.6).
    pub fn fixed(&mut self, sym: u32) -> &mut Self {
        match sym {
            0..=143 => self.code(0b0011_0000 + sym, 8),
            144..=255 => self.code(0b1_1001_0000 + (sym - 144), 9),
            256..=279 => self.code(sym - 256, 7),
            _ => self.code(0b1100_0000 + (sym - 280), 8),
        }
    }

    /// A fixed-code distance symbol: 5 bits.
    pub fn fixed_dist(&mut self, sym: u32) -> &mut Self {
        self.code(sym, 5)
    }

    pub fn finish(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

/// A deterministic generator (xorshift64*), so that test data is the same
/// on every run and system.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 32) as u8).collect()
    }
}

/// `n` bytes of the given kind: 0 random, 1 text-like (words from a small
/// vocabulary), 2 long runs, 3 a mix with repeats from far back, 4 a small
/// alphabet.
pub fn sample(kind: u8, n: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(n + 64);
    match kind % 5 {
        0 => out = rng.bytes(n),
        1 => {
            let words: Vec<Vec<u8>> = (0..200)
                .map(|_| {
                    let len = 2 + rng.below(9);
                    (0..len).map(|_| b'a' + rng.below(26) as u8).collect()
                })
                .collect();
            while out.len() < n {
                out.extend_from_slice(&words[rng.below(words.len())]);
                out.push(if rng.below(12) == 0 { b'\n' } else { b' ' });
            }
        }
        2 => {
            while out.len() < n {
                let byte = rng.next() as u8;
                let run = 1 + rng.below(700);
                out.extend(std::iter::repeat_n(byte, run));
            }
        }
        3 => {
            while out.len() < n {
                if out.len() > 16 && rng.below(3) > 0 {
                    let back = 1 + rng.below(out.len().min(40_000));
                    let len = 3 + rng.below(300);
                    let from = out.len() - back;
                    for i in 0..len {
                        out.push(out[from + i]);
                    }
                } else {
                    let len = 1 + rng.below(50);
                    out.extend(rng.bytes(len));
                }
            }
        }
        _ => {
            while out.len() < n {
                out.push(b"ACGT"[rng.below(4)]);
            }
        }
    }
    out.truncate(n);
    out
}

/// Raw DEFLATE from flate2 (miniz_oxide) at `level` (0..=9).
pub fn flate2_deflate(data: &[u8], level: u32) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(level));
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// Inflates raw DEFLATE with flate2.
pub fn flate2_inflate(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

/// The number of cases of a property test: `default`, or what the
/// environment variable `PROPTEST_CASES` says (for a longer soak).
pub fn cases(default: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
