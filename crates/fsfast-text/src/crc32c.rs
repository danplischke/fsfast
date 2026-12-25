//! CRC-32C (Castagnoli), the checksum of iSCSI and of Google Cloud Storage
//! (RFC 7143, 13.1).
//!
//! [`checksum`] and [`append`] use the CPU's CRC-32C instructions where it
//! has them (the module `hw`, the only one of the crate with `unsafe`) and
//! tables where it does not. [`combine`] joins the checksums of two adjacent
//! pieces without their bytes, so that pieces can be hashed in parallel.
//!
//! # The arithmetic
//!
//! A CRC is the remainder of a polynomial over GF(2) modulo the generator.
//! CRC-32C is "reflected": the lowest bit of a byte is the highest power of
//! x, so a 32-bit value holds the coefficient of x^i in bit 31 - i.
//! Appending n zero bytes to a message multiplies its remainder by x^(8n),
//! and remainders are linear. That one operation, [`times`] with a power
//! from [`x_to_the_bytes`], is what [`combine`], the shift tables of the
//! hardware path and the lookup tables here are made of.

mod hw;
#[cfg(test)]
mod tests;

/// The generator of RFC 7143, 13.1 without its x^32 term.
const GENERATOR: u32 = 0x1edc_6f41;
/// The same in the bit order of the register.
const REFLECTED: u32 = GENERATOR.reverse_bits();
/// The polynomial 1.
const ONE: u32 = 1 << 31;

/// The CRC-32C of `data`.
///
/// ```
/// // The check value GCS reports for the object `hello world`.
/// let crc = fsfast_text::crc32c::checksum(b"hello world");
/// assert_eq!(fsfast_text::base64::STANDARD.encode(crc.to_be_bytes()), "yZRlqg==");
/// ```
#[inline]
pub fn checksum(data: &[u8]) -> u32 {
    append(0, data)
}

/// The CRC-32C of some bytes followed by `data`, where `crc` is the CRC-32C
/// of those bytes (0 for none).
#[inline]
pub fn append(crc: u32, data: &[u8]) -> u32 {
    // RFC 7143, 13.1 complements the first 32 bits of the message and the
    // remainder; between two pieces the complements cancel out.
    let register = !crc;
    !hw::update(register, data).unwrap_or_else(|| table_update(register, data))
}

/// The CRC-32C of two pieces of data in a row, from the CRC-32C of each and
/// the length of the second in bytes.
///
/// ```
/// use fsfast_text::crc32c::{checksum, combine};
/// let joined = combine(checksum(b"hello "), checksum(b"world"), 5);
/// assert_eq!(joined, checksum(b"hello world"));
/// ```
pub fn combine(first: u32, second: u32, second_len: u64) -> u32 {
    times(x_to_the_bytes(second_len), first) ^ second
}

/// The product of two polynomials of degree below 32, modulo the generator.
const fn times(a: u32, mut b: u32) -> u32 {
    let mut product = 0;
    let mut bit = ONE;
    while bit != 0 {
        if a & bit != 0 {
            product ^= b;
        }
        b = times_x(b);
        bit >>= 1;
    }
    product
}

/// `a` times x, modulo the generator.
const fn times_x(a: u32) -> u32 {
    (a >> 1) ^ if a & 1 != 0 { REFLECTED } else { 0 }
}

/// x^(8n) modulo the generator: what n zero bytes multiply a remainder by.
/// Square and multiply, at most 64 rounds.
const fn x_to_the_bytes(mut n: u64) -> u32 {
    let mut result = ONE;
    // x^8, squared in each round.
    let mut power = ONE >> 8;
    while n != 0 {
        if n & 1 != 0 {
            result = times(power, result);
        }
        n >>= 1;
        if n != 0 {
            power = times(power, power);
        }
    }
    result
}

/// `table[b]` is `b`, taken as the low byte of a register shifted left by
/// `shift` bits, times `factor`.
const fn byte_table(factor: u32, shift: u32) -> [u32; 256] {
    let mut table = [0; 256];
    let mut b = 0;
    let mut slots = table.as_mut_slice();
    while let [slot, rest @ ..] = slots {
        *slot = times(factor, b << shift);
        b += 1;
        slots = rest;
    }
    table
}

/// `table[byte]`. A `u8` is always in range of 256 entries, so this compiles
/// to a plain load.
#[inline(always)]
fn lookup(table: &[u32; 256], byte: u8) -> u32 {
    table.get(usize::from(byte)).copied().unwrap_or_default()
}

/// Table k takes a byte that k more bytes follow in its block, so that
/// sixteen bytes are sixteen lookups that do not wait for each other (on a
/// Xeon a fifth faster than the usual eight).
static TABLES: [[u32; 256]; 16] = [
    byte_table(x_to_the_bytes(1), 0),
    byte_table(x_to_the_bytes(2), 0),
    byte_table(x_to_the_bytes(3), 0),
    byte_table(x_to_the_bytes(4), 0),
    byte_table(x_to_the_bytes(5), 0),
    byte_table(x_to_the_bytes(6), 0),
    byte_table(x_to_the_bytes(7), 0),
    byte_table(x_to_the_bytes(8), 0),
    byte_table(x_to_the_bytes(9), 0),
    byte_table(x_to_the_bytes(10), 0),
    byte_table(x_to_the_bytes(11), 0),
    byte_table(x_to_the_bytes(12), 0),
    byte_table(x_to_the_bytes(13), 0),
    byte_table(x_to_the_bytes(14), 0),
    byte_table(x_to_the_bytes(15), 0),
    byte_table(x_to_the_bytes(16), 0),
];

/// The register after `data`, for a CPU without CRC-32C instructions.
fn table_update(mut register: u32, data: &[u8]) -> u32 {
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
    ] = &TABLES;
    let (blocks, tail) = data.as_chunks::<16>();
    for &[
        a0,
        a1,
        a2,
        a3,
        a4,
        a5,
        a6,
        a7,
        a8,
        a9,
        a10,
        a11,
        a12,
        a13,
        a14,
        a15,
    ] in blocks
    {
        let [r0, r1, r2, r3] = (register ^ u32::from_le_bytes([a0, a1, a2, a3])).to_le_bytes();
        register = lookup(t15, r0)
            ^ lookup(t14, r1)
            ^ lookup(t13, r2)
            ^ lookup(t12, r3)
            ^ lookup(t11, a4)
            ^ lookup(t10, a5)
            ^ lookup(t9, a6)
            ^ lookup(t8, a7)
            ^ lookup(t7, a8)
            ^ lookup(t6, a9)
            ^ lookup(t5, a10)
            ^ lookup(t4, a11)
            ^ lookup(t3, a12)
            ^ lookup(t2, a13)
            ^ lookup(t1, a14)
            ^ lookup(t0, a15);
    }
    for &b in tail {
        register = lookup(t0, (register as u8) ^ b) ^ (register >> 8);
    }
    register
}
