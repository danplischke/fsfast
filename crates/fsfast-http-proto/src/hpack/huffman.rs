//! The Huffman code of RFC 7541, Appendix B.

use bytes::{BufMut, BytesMut};

use super::DecodeError;

/// Code and length in bits of every octet, and of EOS (index 256). A test
/// compares them with the text of the RFC.
pub const CODES: [(u32, u8); 257] = [
    (0x1ff8, 13),
    (0x7fffd8, 23),
    (0xfffffe2, 28),
    (0xfffffe3, 28),
    (0xfffffe4, 28),
    (0xfffffe5, 28),
    (0xfffffe6, 28),
    (0xfffffe7, 28),
    (0xfffffe8, 28),
    (0xffffea, 24),
    (0x3ffffffc, 30),
    (0xfffffe9, 28),
    (0xfffffea, 28),
    (0x3ffffffd, 30),
    (0xfffffeb, 28),
    (0xfffffec, 28),
    (0xfffffed, 28),
    (0xfffffee, 28),
    (0xfffffef, 28),
    (0xffffff0, 28),
    (0xffffff1, 28),
    (0xffffff2, 28),
    (0x3ffffffe, 30),
    (0xffffff3, 28),
    (0xffffff4, 28),
    (0xffffff5, 28),
    (0xffffff6, 28),
    (0xffffff7, 28),
    (0xffffff8, 28),
    (0xffffff9, 28),
    (0xffffffa, 28),
    (0xffffffb, 28),
    (0x14, 6),
    (0x3f8, 10),
    (0x3f9, 10),
    (0xffa, 12),
    (0x1ff9, 13),
    (0x15, 6),
    (0xf8, 8),
    (0x7fa, 11),
    (0x3fa, 10),
    (0x3fb, 10),
    (0xf9, 8),
    (0x7fb, 11),
    (0xfa, 8),
    (0x16, 6),
    (0x17, 6),
    (0x18, 6),
    (0x0, 5),
    (0x1, 5),
    (0x2, 5),
    (0x19, 6),
    (0x1a, 6),
    (0x1b, 6),
    (0x1c, 6),
    (0x1d, 6),
    (0x1e, 6),
    (0x1f, 6),
    (0x5c, 7),
    (0xfb, 8),
    (0x7ffc, 15),
    (0x20, 6),
    (0xffb, 12),
    (0x3fc, 10),
    (0x1ffa, 13),
    (0x21, 6),
    (0x5d, 7),
    (0x5e, 7),
    (0x5f, 7),
    (0x60, 7),
    (0x61, 7),
    (0x62, 7),
    (0x63, 7),
    (0x64, 7),
    (0x65, 7),
    (0x66, 7),
    (0x67, 7),
    (0x68, 7),
    (0x69, 7),
    (0x6a, 7),
    (0x6b, 7),
    (0x6c, 7),
    (0x6d, 7),
    (0x6e, 7),
    (0x6f, 7),
    (0x70, 7),
    (0x71, 7),
    (0x72, 7),
    (0xfc, 8),
    (0x73, 7),
    (0xfd, 8),
    (0x1ffb, 13),
    (0x7fff0, 19),
    (0x1ffc, 13),
    (0x3ffc, 14),
    (0x22, 6),
    (0x7ffd, 15),
    (0x3, 5),
    (0x23, 6),
    (0x4, 5),
    (0x24, 6),
    (0x5, 5),
    (0x25, 6),
    (0x26, 6),
    (0x27, 6),
    (0x6, 5),
    (0x74, 7),
    (0x75, 7),
    (0x28, 6),
    (0x29, 6),
    (0x2a, 6),
    (0x7, 5),
    (0x2b, 6),
    (0x76, 7),
    (0x2c, 6),
    (0x8, 5),
    (0x9, 5),
    (0x2d, 6),
    (0x77, 7),
    (0x78, 7),
    (0x79, 7),
    (0x7a, 7),
    (0x7b, 7),
    (0x7ffe, 15),
    (0x7fc, 11),
    (0x3ffd, 14),
    (0x1ffd, 13),
    (0xffffffc, 28),
    (0xfffe6, 20),
    (0x3fffd2, 22),
    (0xfffe7, 20),
    (0xfffe8, 20),
    (0x3fffd3, 22),
    (0x3fffd4, 22),
    (0x3fffd5, 22),
    (0x7fffd9, 23),
    (0x3fffd6, 22),
    (0x7fffda, 23),
    (0x7fffdb, 23),
    (0x7fffdc, 23),
    (0x7fffdd, 23),
    (0x7fffde, 23),
    (0xffffeb, 24),
    (0x7fffdf, 23),
    (0xffffec, 24),
    (0xffffed, 24),
    (0x3fffd7, 22),
    (0x7fffe0, 23),
    (0xffffee, 24),
    (0x7fffe1, 23),
    (0x7fffe2, 23),
    (0x7fffe3, 23),
    (0x7fffe4, 23),
    (0x1fffdc, 21),
    (0x3fffd8, 22),
    (0x7fffe5, 23),
    (0x3fffd9, 22),
    (0x7fffe6, 23),
    (0x7fffe7, 23),
    (0xffffef, 24),
    (0x3fffda, 22),
    (0x1fffdd, 21),
    (0xfffe9, 20),
    (0x3fffdb, 22),
    (0x3fffdc, 22),
    (0x7fffe8, 23),
    (0x7fffe9, 23),
    (0x1fffde, 21),
    (0x7fffea, 23),
    (0x3fffdd, 22),
    (0x3fffde, 22),
    (0xfffff0, 24),
    (0x1fffdf, 21),
    (0x3fffdf, 22),
    (0x7fffeb, 23),
    (0x7fffec, 23),
    (0x1fffe0, 21),
    (0x1fffe1, 21),
    (0x3fffe0, 22),
    (0x1fffe2, 21),
    (0x7fffed, 23),
    (0x3fffe1, 22),
    (0x7fffee, 23),
    (0x7fffef, 23),
    (0xfffea, 20),
    (0x3fffe2, 22),
    (0x3fffe3, 22),
    (0x3fffe4, 22),
    (0x7ffff0, 23),
    (0x3fffe5, 22),
    (0x3fffe6, 22),
    (0x7ffff1, 23),
    (0x3ffffe0, 26),
    (0x3ffffe1, 26),
    (0xfffeb, 20),
    (0x7fff1, 19),
    (0x3fffe7, 22),
    (0x7ffff2, 23),
    (0x3fffe8, 22),
    (0x1ffffec, 25),
    (0x3ffffe2, 26),
    (0x3ffffe3, 26),
    (0x3ffffe4, 26),
    (0x7ffffde, 27),
    (0x7ffffdf, 27),
    (0x3ffffe5, 26),
    (0xfffff1, 24),
    (0x1ffffed, 25),
    (0x7fff2, 19),
    (0x1fffe3, 21),
    (0x3ffffe6, 26),
    (0x7ffffe0, 27),
    (0x7ffffe1, 27),
    (0x3ffffe7, 26),
    (0x7ffffe2, 27),
    (0xfffff2, 24),
    (0x1fffe4, 21),
    (0x1fffe5, 21),
    (0x3ffffe8, 26),
    (0x3ffffe9, 26),
    (0xffffffd, 28),
    (0x7ffffe3, 27),
    (0x7ffffe4, 27),
    (0x7ffffe5, 27),
    (0xfffec, 20),
    (0xfffff3, 24),
    (0xfffed, 20),
    (0x1fffe6, 21),
    (0x3fffe9, 22),
    (0x1fffe7, 21),
    (0x1fffe8, 21),
    (0x7ffff3, 23),
    (0x3fffea, 22),
    (0x3fffeb, 22),
    (0x1ffffee, 25),
    (0x1ffffef, 25),
    (0xfffff4, 24),
    (0xfffff5, 24),
    (0x3ffffea, 26),
    (0x7ffff4, 23),
    (0x3ffffeb, 26),
    (0x7ffffe6, 27),
    (0x3ffffec, 26),
    (0x3ffffed, 26),
    (0x7ffffe7, 27),
    (0x7ffffe8, 27),
    (0x7ffffe9, 27),
    (0x7ffffea, 27),
    (0x7ffffeb, 27),
    (0xffffffe, 28),
    (0x7ffffec, 27),
    (0x7ffffed, 27),
    (0x7ffffee, 27),
    (0x7ffffef, 27),
    (0x7fffff0, 27),
    (0x3ffffee, 26),
    (0x3fffffff, 30),
];

/// Bits that [`SHORT`] resolves at once. Every code of up to this length is
/// found by one load; the longer ones are rare in field values.
const SHORT_BITS: u8 = 10;

/// For every value of the next [`SHORT_BITS`] bits: the symbol and length of
/// the code they start with, or length 0 if that code is longer.
const SHORT: [(u8, u8); 1 << SHORT_BITS] = short_table();

/// The code is canonical: codes of one length are consecutive, in the order
/// of their symbols, and longer codes are numerically above shorter ones. So
/// a long code is found from the first code of each length.
struct Long {
    /// Symbols ordered by code length, then symbol.
    symbols: [u16; 257],
    /// Per length: one past the last code, left-aligned in 32 bits.
    end: [u64; 31],
    /// Per length: the first code.
    first: [u32; 31],
    /// Per length: the place of the first code in `symbols`.
    offset: [u16; 31],
}

const LONG: Long = long_table();

// Const evaluation: an index out of range would not compile.
#[allow(clippy::indexing_slicing)]
const fn short_table() -> [(u8, u8); 1 << SHORT_BITS] {
    let mut table = [(0, 0); 1 << SHORT_BITS];
    let mut symbol = 0;
    while symbol < 256 {
        let (code, len) = CODES[symbol];
        if len <= SHORT_BITS {
            let spare = SHORT_BITS - len;
            let start = (code << spare) as usize;
            let mut i = 0;
            while i < 1 << spare {
                table[start + i] = (symbol as u8, len);
                i += 1;
            }
        }
        symbol += 1;
    }
    table
}

#[allow(clippy::indexing_slicing)]
const fn long_table() -> Long {
    let mut long = Long {
        symbols: [0; 257],
        end: [0; 31],
        first: [0; 31],
        offset: [0; 31],
    };
    let mut place = 0;
    let mut len = 1;
    while len <= 30 {
        long.offset[len] = place as u16;
        let mut count = 0;
        let mut symbol = 0;
        while symbol < 257 {
            if CODES[symbol].1 as usize == len {
                if count == 0 {
                    long.first[len] = CODES[symbol].0;
                }
                long.symbols[place] = symbol as u16;
                place += 1;
                count += 1;
            }
            symbol += 1;
        }
        long.end[len] = if count == 0 {
            long.end[len - 1]
        } else {
            ((long.first[len] + count) as u64) << (32 - len)
        };
        len += 1;
    }
    long
}

/// The symbol and length of the code at the top of `bits`, when it is longer
/// than [`SHORT_BITS`].
// `len` is at most 30 and, since the code is complete (every 32-bit value is
// below `end[30]`), the place is below 257.
#[allow(clippy::indexing_slicing)]
fn long_code(bits: u64) -> (u16, u8) {
    let top = bits >> 32;
    let mut len = usize::from(SHORT_BITS) + 1;
    while len < 30 && top >= LONG.end[len] {
        len += 1;
    }
    let code = (top >> (32 - len)) as u32;
    let place = usize::from(LONG.offset[len]) + code.wrapping_sub(LONG.first[len]) as usize;
    let symbol = LONG.symbols.get(place).copied().unwrap_or(256);
    (symbol, len as u8)
}

/// The number of octets [`encode`] writes for `src`.
#[must_use]
// An octet indexes a table of 257.
#[allow(clippy::indexing_slicing)]
pub fn encoded_len(src: &[u8]) -> usize {
    let bits: u64 = src
        .iter()
        .map(|&b| u64::from(CODES[usize::from(b)].1))
        .sum();
    usize::try_from(bits.div_ceil(8)).unwrap_or(usize::MAX)
}

/// Appends the code of `src` to `out`, the last octet filled with the first
/// bits of EOS (RFC 7541, 5.2).
// An octet indexes a table of 257.
#[allow(clippy::indexing_slicing)]
pub fn encode(src: &[u8], out: &mut BytesMut) {
    // The low `held` bits of `acc` are still to be written; fewer than 32 of
    // them before a code of at most 30 is added.
    let mut acc: u64 = 0;
    let mut held: u32 = 0;
    for &b in src {
        let (code, len) = CODES[usize::from(b)];
        acc = (acc << len) | u64::from(code);
        held += u32::from(len);
        if held >= 32 {
            held -= 32;
            out.put_u32((acc >> held) as u32);
        }
    }
    while held >= 8 {
        held -= 8;
        out.put_u8((acc >> held) as u8);
    }
    if held > 0 {
        out.put_u8((acc << (8 - held)) as u8 | (0xff >> held));
    }
}

/// Appends the string that `src` codes to `out`, and says whether it fits in
/// `max` octets. If it does not, `out` gets at most `max` of them and the
/// rest of `src` is still checked: nothing is allocated for what a peer only
/// claims. After an error the end of `out` is unspecified.
pub fn decode(src: &[u8], max: usize, out: &mut BytesMut) -> Result<bool, DecodeError> {
    // The shortest code has 5 bits, so this holds every string that fits.
    // Writing into a slice keeps the loop free of growth checks.
    let start = out.len();
    out.resize(start + (src.len().saturating_mul(8) / 5).min(max), 0);
    let mut room = out.get_mut(start..).unwrap_or_default().iter_mut();
    let mut written = 0_usize;
    let mut fits = true;
    // The next `held` bits of the input, left-aligned; the rest is zero.
    let mut bits: u64 = 0;
    let mut held: u32 = 0;
    let mut input = src;
    loop {
        // Eight octets at once while there are so many; then one by one.
        if let Some((word, _)) = input.split_first_chunk::<8>() {
            let take = (63 - held) / 8;
            bits |= u64::from_be_bytes(*word) >> held;
            held += take * 8;
            // The bits of a partly taken octet are cleared again.
            bits &= !(u64::MAX >> held);
            input = input.get(take as usize..).unwrap_or_default();
        } else {
            while held <= 56 {
                let Some((&b, rest)) = input.split_first() else {
                    break;
                };
                bits |= u64::from(b) << (56 - held);
                held += 8;
                input = rest;
            }
        }
        // All codes that are complete in `bits`.
        let mut progressed = false;
        loop {
            // Ten bits: always inside the table.
            let short = SHORT
                .get((bits >> (64 - SHORT_BITS)) as usize)
                .copied()
                .unwrap_or_default();
            let (symbol, len) = if short.1 > 0 {
                (u16::from(short.0), u32::from(short.1))
            } else {
                let (symbol, len) = long_code(bits);
                (symbol, u32::from(len))
            };
            // More input is needed, or there is none: a code takes at least
            // 5 bits.
            if len > held {
                break;
            }
            let Ok(octet) = u8::try_from(symbol) else {
                return Err(DecodeError::HuffmanEos);
            };
            bits <<= len;
            held -= len;
            progressed = true;
            if let Some(slot) = room.next() {
                *slot = octet;
                written += 1;
            } else {
                fits = false;
            }
        }
        // Without a new symbol and with nothing left to load, only the
        // padding remains.
        if !progressed && input.is_empty() {
            break;
        }
    }
    out.truncate(start + written);
    // What is left is padding: at most 7 bits, all ones.
    if held > 7 || (held > 0 && bits >> (64 - held) != (1 << held) - 1) {
        return Err(DecodeError::HuffmanPadding);
    }
    Ok(fits)
}
