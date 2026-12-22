//! Big-number arithmetic for finite-field Diffie-Hellman and RSA key files.
//!
//! The kept cryptography crates have no modular arithmetic on integers of
//! 2048 to 8192 bits, so it is here. Numbers cross the API as big-endian
//! magnitudes (the digits of an SSH `mpint`); inside they are little-endian
//! vectors of 64-bit limbs, and products are taken in `u128`.
//!
//! # What is secret and what is public
//!
//! * [`Modulus::pow`]: the **modulus is public**; the base,
//!   the exponent and the result are secret. Everything derived from the
//!   modulus alone (its limb count, its bit length, `-1/n mod 2^64`,
//!   `R mod n`, `R^2 mod n`) is public and may be computed in variable
//!   time. The **length** of the exponent in bytes is public and picks the
//!   width of the window.
//! * [`Modulus::pow_public_base`] and [`FixedBase`]: the modulus **and the
//!   base** are public (the prime and the generator of a Diffie-Hellman
//!   group); the exponent and the result are secret. The base steers the
//!   code (whether it fits a word, how many bits it has) and the comb
//!   tables made from it are public; no bit of the exponent does.
//! * [`Modulus::mul`], [`Modulus::add`], [`Modulus::sub`],
//!   [`Modulus::reduce`] and [`Modulus::invert`]: the operands and the
//!   result are secret, the modulus is as for [`Modulus::pow`].
//! * **A modulus that is a secret prime** (the `p` and `q` of an RSA key,
//!   for a signature with the Chinese remainder theorem in
//!   `keys::rsa_sha1`): setting up a [`Modulus`] reveals its length in
//!   bytes and in bits and that it is odd and above 1, and nothing else:
//!   the set-up doubles and multiplies with masked selects only, a number
//!   of times fixed by the bit length. The two primes of an RSA key have
//!   half the bits of the public modulus each, so that length is public.
//!   What a [`Modulus`] holds is wiped when it is dropped.
//! * [`reduce_mod_minus_one`]: **both inputs are secret**, the modulus
//!   included, so it cannot use Montgomery arithmetic set up from a public
//!   modulus; it is a long division by words in which every step always
//!   runs.
//! * [`ct_less_than`] and [`ct_in_open_interval`] are constant time for all
//!   their inputs, so they serve for public values (`e`, `f`) and secret
//!   ones (`K`) alike.
//!
//! "Constant time" means here: the sequence of operations, the branches and
//! the memory addresses touched depend only on the **lengths in bytes** of
//! the inputs as given, never on their values. Leading zero bytes of a
//! secret are processed like any other byte. Lengths are public.
//!
//! The guarantee is at the level of this source: no branch and no index
//! depends on a secret, table entries are picked by scanning the whole
//! table with `subtle`, and the final subtraction of each Montgomery
//! reduction is always computed and then selected. It relies on two things
//! this code cannot enforce: that the compiler does not turn the masked
//! selects of `subtle` into branches, and that the CPU multiplies 64-bit
//! words in time independent of the operands (true of the x86-64 and
//! AArch64 cores wheels are built for; on a 32-bit target the 64x64-bit
//! product is a library call, which is not known to be variable time but
//! was not examined).
//!
//! Every intermediate that depends on a secret is wiped when it is dropped
//! (`zeroize`). The returned `Vec<u8>` is the caller's to wipe.
//!
//! # Limits
//!
//! Every operand is at most [`MAX_OPERAND_BYTES`] bytes (16384 bits, the
//! largest RSA modulus OpenSSH accepts, twice the largest group of RFC
//! 3526); a longer one is [`ErrorKind::InvalidInput`]. The length counts
//! the bytes as given, leading zeros included.

use std::iter;
use std::sync::OnceLock;

use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, ErrorKind, Result};

/// The longest operand any function of this module takes, in bytes.
pub const MAX_OPERAND_BYTES: usize = 2048;

/// [`MAX_OPERAND_BYTES`] in bits.
pub const MAX_OPERAND_BITS: usize = MAX_OPERAND_BYTES * 8;

/// The widest window of the exponent [`Modulus::pow`] takes per step; the
/// table of powers then has 64 entries.
const MAX_WINDOW_BITS: usize = 6;

/// A base that [`Modulus::pow_public_base`] multiplies by directly has at
/// most this many bits.
const SMALL_BASE_BITS: u32 = 8;

/// Rows of a comb table of [`FixedBase`]: the table has `2^4` entries and
/// one multiplication takes four bits of the exponent.
const COMB_ROWS: usize = 4;

/// Columns of a comb table: the squarings of one [`FixedBase::pow`]. The
/// rows are then the 32-bit words of the exponent.
const COMB_COLUMNS: usize = 32;

/// Entries of a comb table.
const COMB_ENTRIES: usize = 1 << COMB_ROWS;

/// Bytes of the exponent one comb table covers.
const COMB_TABLE_BYTES: usize = COMB_ROWS * COMB_COLUMNS / 8;

/// Comb tables a [`FixedBase`] holds at most.
const COMB_TABLES: usize = 16;

/// Bytes per limb.
const LIMB_BYTES: usize = 8;

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

fn check_len(len: usize, message: &'static str) -> Result<()> {
    if len > MAX_OPERAND_BYTES {
        return Err(invalid(message));
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Limbs
// ---------------------------------------------------------------------

/// Loads a big-endian magnitude into little-endian limbs. Limbs beyond the
/// bytes become zero; the caller gives enough limbs. What is done depends
/// on the two lengths only.
fn load_be(limbs: &mut [u64], bytes: &[u8]) {
    let mut chunks = bytes.rchunks(LIMB_BYTES);
    for limb in limbs.iter_mut() {
        *limb = chunks.next().map_or(0, |chunk| {
            chunk
                .iter()
                .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
        });
    }
}

/// Stores little-endian limbs as a big-endian magnitude that fills `out`.
/// Bytes of `out` beyond the limbs become zero; limbs beyond `out` must be
/// zero and are not written.
fn store_be(out: &mut [u8], limbs: &[u64]) {
    out.fill(0);
    for (chunk, limb) in out.rchunks_mut(LIMB_BYTES).zip(limbs) {
        for (byte, value) in chunk.iter_mut().rev().zip(limb.to_le_bytes()) {
            *byte = value;
        }
    }
}

/// `t + a * b + carry` as (low word, high word). Cannot overflow:
/// `(2^64-1)^2 + 2 * (2^64-1) = 2^128 - 1`.
///
/// Written as two additions with their carries, `t` first, instead of one
/// 128-bit sum: `carry` is the value that comes from the limb before, and
/// this way only one addition and one increment lie between it and the
/// high word that goes to the limb after. The 128-bit sum compiled to
/// three steps on that path (AArch64, rustc 1.100), and the path is what
/// bounds the speed of a row.
#[inline(always)]
fn mul_add(t: u64, a: u64, b: u64, carry: u64) -> (u64, u64) {
    let product = u128::from(a) * u128::from(b);
    let (low, over) = (product as u64).overflowing_add(t);
    // The high word of a product is at most 2^64 - 2.
    let high = ((product >> 64) as u64).wrapping_add(u64::from(over));
    let (low, over) = low.overflowing_add(carry);
    (low, high.wrapping_add(u64::from(over)))
}

/// `a + b + carry` as (sum, carry out); `carry` is 0 or 1.
#[inline(always)]
fn add_carry(a: u64, b: u64, carry: u64) -> (u64, u64) {
    let wide = u128::from(a) + u128::from(b) + u128::from(carry);
    (wide as u64, (wide >> 64) as u64)
}

/// `a - b - borrow` as (difference, borrow out); `borrow` is 0 or 1.
#[inline(always)]
fn sub_borrow(a: u64, b: u64, borrow: u64) -> (u64, u64) {
    let wide = u128::from(a)
        .wrapping_sub(u128::from(b))
        .wrapping_sub(u128::from(borrow));
    (wide as u64, (wide >> 127) as u64)
}

/// What two rows of a product carry from one block of limbs to the next:
/// see [`addmul_2_block`]. Secret when the factors are.
#[derive(Clone, Copy, Default)]
struct RowCarries {
    /// The last limb of the multiplicand passed: the second row is one limb
    /// behind the first, which is its weight of `2^64`.
    prev: u64,
    /// The high words of the last products of the first and second row.
    high0: u64,
    high1: u64,
    /// The bits that left the four passes of additions.
    bits: [bool; 4],
}

/// `N` limbs of [`addmul_2`] at once: `t += x * b0 + (prev, x) * b1` plus
/// the carries, which are left in `state` for the limbs that follow.
///
/// All `4 N` words of the products are computed first, then added to `t`
/// in four passes, each one unbroken chain of additions with carry: the
/// low words of the first row, its high words (one limb up, so the first
/// comes from the block before and the last goes to the next), and the
/// same for the second row. Written so, a pass compiles to `N` `adcs`
/// (AArch64) or `adc` (x86-64) instructions in a row; the bit that leaves
/// a pass is kept as a `bool` between blocks. The form with one carry word
/// per limb costs four flag-setting or flag-reading instructions per
/// product against a little more than two here, and those, not the
/// multiplications, were what the processor ran out of. Measured on an
/// Apple M1, rustc 1.100, per product and addition: 0.69 ns one row at a
/// time, 0.56 ns two rows with a carry word each, 0.39 ns this with
/// `N = 8` (and 0.35 ns for the multiplications alone).
///
/// Constant time: a fixed sequence of multiplications and additions.
#[inline(always)]
fn addmul_2_block<const N: usize>(
    t: &mut [u64; N],
    x: &[u64; N],
    b0: u64,
    b1: u64,
    state: RowCarries,
) -> RowCarries {
    let RowCarries {
        mut prev,
        high0: mut carry0,
        high1: mut carry1,
        bits: [bit0, bit1, bit2, bit3],
    } = state;
    let (mut low0, mut high0) = ([0u64; N], [0u64; N]);
    let (mut low1, mut high1) = ([0u64; N], [0u64; N]);
    let words = low0
        .iter_mut()
        .zip(high0.iter_mut())
        .zip(low1.iter_mut().zip(high1.iter_mut()));
    for (limb, ((l0, h0), (l1, h1))) in x.iter().zip(words) {
        let product = u128::from(*limb) * u128::from(b0);
        *l0 = product as u64;
        *h0 = carry0;
        carry0 = (product >> 64) as u64;
        let product = u128::from(prev) * u128::from(b1);
        *l1 = product as u64;
        *h1 = carry1;
        carry1 = (product >> 64) as u64;
        prev = *limb;
    }
    let bit0 = add_words(t, &low0, bit0);
    let bit1 = add_words(t, &high0, bit1);
    let bit2 = add_words(t, &low1, bit2);
    let bit3 = add_words(t, &high1, bit3);
    RowCarries {
        prev,
        high0: carry0,
        high1: carry1,
        bits: [bit0, bit1, bit2, bit3],
    }
}

/// `t += words + carry`; returns the bit that carries out. One chain of
/// additions with carry.
#[inline(always)]
fn add_words<const N: usize>(t: &mut [u64; N], words: &[u64; N], mut carry: bool) -> bool {
    for (limb, word) in t.iter_mut().zip(words) {
        (*limb, carry) = limb.carrying_add(*word, carry);
    }
    carry
}

/// `acc += vec * (b0 + b1 * 2^64) + carry_in * 2^(64 * vec.len())`, two
/// rows of a product in one pass. `acc` has one or two limbs more than
/// `vec`; returns what carries out of its top (0 or 1 when `acc` has two
/// more limbs; with one more limb `b1` must be zero).
///
/// Why two rows at once: a row is a chain of carries from limb to limb
/// that the processor cannot overlap with itself, but two rows have
/// independent chains, and a core runs them side by side. Eight limbs at a
/// time go through [`addmul_2_block`], then four, then the last three or
/// fewer one by one.
///
/// Constant time: the same operations for every value; the trip counts
/// are the length of `vec`.
#[inline(always)]
fn addmul_2(acc: &mut [u64], vec: &[u64], b0: u64, b1: u64, carry_in: u64) -> u64 {
    let Some((body, tail)) = acc.split_at_mut_checked(vec.len()) else {
        return 0;
    };
    let mut state = RowCarries::default();
    let (blocks, body) = body.as_chunks_mut::<8>();
    let (vec_blocks, vec) = vec.as_chunks::<8>();
    for (t, x) in blocks.iter_mut().zip(vec_blocks) {
        state = addmul_2_block(t, x, b0, b1, state);
    }
    let (blocks, body) = body.as_chunks_mut::<4>();
    let (vec_blocks, vec) = vec.as_chunks::<4>();
    for (t, x) in blocks.iter_mut().zip(vec_blocks) {
        state = addmul_2_block(t, x, b0, b1, state);
    }
    // The bits that left the passes belong to the next limb, as the two
    // carry words do. Each sum is what a row carries, which fits a word.
    let [bit0, bit1, bit2, bit3] = state.bits;
    let mut c0 = state.high0 + u64::from(bit0) + u64::from(bit1);
    let mut c1 = state.high1 + u64::from(bit2) + u64::from(bit3);
    let mut prev = state.prev;
    for (t, x) in body.iter_mut().zip(vec) {
        let (low, high) = mul_add(*t, *x, b0, c0);
        c0 = high;
        let (low, high) = mul_add(low, prev, b1, c1);
        c1 = high;
        *t = low;
        prev = *x;
    }
    let mut tail = tail.iter_mut();
    let Some(t) = tail.next() else {
        return 0;
    };
    let (sum, carry) = add_carry(*t, c0, carry_in);
    let (low, high) = mul_add(sum, prev, b1, c1);
    *t = low;
    match tail.next() {
        Some(t) => {
            let (sum, carry) = add_carry(*t, high, carry);
            *t = sum;
            carry
        }
        // Only for the last, single row of an odd number of rows, where
        // b1 = 0 and so high = 0.
        None => high + carry,
    }
}

/// `out = a - b` over the common length; returns the borrow (0 or 1).
/// Four limbs at a time so that the borrows are one chain of
/// subtractions with borrow.
#[inline]
fn sub_into(out: &mut [u64], a: &[u64], b: &[u64]) -> u64 {
    let mut borrow = false;
    let (out_blocks, out) = out.as_chunks_mut::<4>();
    let (a_blocks, a) = a.as_chunks::<4>();
    let (b_blocks, b) = b.as_chunks::<4>();
    for ((o, x), y) in out_blocks.iter_mut().zip(a_blocks).zip(b_blocks) {
        for ((o, x), y) in o.iter_mut().zip(x).zip(y) {
            (*o, borrow) = x.borrowing_sub(*y, borrow);
        }
    }
    for ((o, x), y) in out.iter_mut().zip(a).zip(b) {
        (*o, borrow) = x.borrowing_sub(*y, borrow);
    }
    u64::from(borrow)
}

/// Replaces `out` by `other` where `take_other` is set, without a branch.
#[inline]
fn select_into(out: &mut [u64], other: &[u64], take_other: Choice) {
    for (o, x) in out.iter_mut().zip(other) {
        o.conditional_assign(x, take_other);
    }
}

/// `out += other & mask` over the common length, for a mask of all ones
/// or zero; returns the carry out (0 or 1).
#[inline]
fn add_masked(out: &mut [u64], other: &[u64], mask: u64) -> u64 {
    let mut carry = 0;
    for (o, x) in out.iter_mut().zip(other) {
        (*o, carry) = add_carry(*o, *x & mask, carry);
    }
    carry
}

/// Exchanges `a` and `b` where `swap` is set, without a branch.
#[inline]
fn swap_where(a: &mut [u64], b: &mut [u64], swap: Choice) {
    for (x, y) in a.iter_mut().zip(b.iter_mut()) {
        u64::conditional_swap(x, y, swap);
    }
}

/// `x = (carry * 2^(64k) + x) / 2`: one bit to the right, with `carry` (0
/// or 1) coming in at the top. The bit shifted out is dropped.
#[inline]
fn shift_right_one(x: &mut [u64], mut carry: u64) {
    for limb in x.iter_mut().rev() {
        let out = *limb & 1;
        *limb = (*limb >> 1) | (carry << 63);
        carry = out;
    }
}

/// A `Choice` from a word that is 0 or 1.
#[inline]
fn choice(bit: u64) -> Choice {
    Choice::from((bit & 1) as u8)
}

/// `r = (2 * r + bit) mod m`, for `r < m` on entry. `diff` is scratch of
/// the same length. Constant time in `r`, `bit` and `m`.
#[inline]
fn double_add_bit_mod(r: &mut [u64], bit: u64, m: &[u64], diff: &mut [u64]) {
    let mut carry = bit & 1;
    for limb in r.iter_mut() {
        let out = *limb >> 63;
        *limb = (*limb << 1) | carry;
        carry = out;
    }
    // The value is carry * 2^(64k) + r < 2m. It is at least m when the
    // shift carried out or the subtraction does not borrow; then the
    // wrapped difference is the reduced value.
    let borrow = sub_into(diff, r, m);
    select_into(r, diff, choice(carry | (borrow ^ 1)));
}

/// `out = (out & !mask) | (entry & mask)` limb by limb, accumulated with
/// OR: with `mask` all ones for one entry of a table and zero for the
/// others, `out` (zero at first) ends as that entry.
#[inline]
fn or_masked(out: &mut [u64], entry: &[u64], mask: u64) {
    for (o, x) in out.iter_mut().zip(entry) {
        *o |= *x & mask;
    }
}

/// Entry `index` of a table of numbers of `k` limbs, for a public index.
/// Empty when there is no such entry.
fn table_entry(entries: &[u64], k: usize, index: usize) -> &[u64] {
    entries
        .chunks_exact(k.max(1))
        .nth(index)
        .unwrap_or_default()
}

/// Reads entry `index` of a table of `entries.len() / k` numbers of `k`
/// limbs into `out`. `index` is secret: every entry is read, and the one
/// wanted is kept with a mask that `subtle` makes from the comparison of
/// the indexes. An `index` beyond the table gives zero.
fn table_select(out: &mut [u64], entries: &[u64], k: usize, index: u64) {
    out.fill(0);
    for (position, entry) in (0u64..).zip(entries.chunks_exact(k.max(1))) {
        let mask = u64::conditional_select(&0, &u64::MAX, position.ct_eq(&index));
        or_masked(out, entry, mask);
    }
}

// ---------------------------------------------------------------------
// Montgomery arithmetic for a public, odd modulus
// ---------------------------------------------------------------------

/// An odd modulus `n` of `k` limbs with what Montgomery multiplication
/// needs. `R = 2^(64k)`. The modulus is public for Diffie-Hellman and for
/// an RSA modulus, and secret when it is a prime of an RSA key; the fields
/// are wiped on drop for that case.
struct Montgomery {
    /// The modulus, little-endian, without leading zero limbs.
    n: Vec<u64>,
    /// `-1/n mod 2^64`.
    n0_neg_inv: u64,
    /// `R mod n`: the Montgomery form of 1.
    one: Vec<u64>,
    /// `R^2 mod n`: multiplying by it converts into Montgomery form.
    rr: Vec<u64>,
}

impl Drop for Montgomery {
    fn drop(&mut self) {
        self.n.zeroize();
        self.n0_neg_inv.zeroize();
        self.one.zeroize();
        self.rr.zeroize();
    }
}

impl Montgomery {
    /// Sets up for `modulus` (big-endian). Refuses a modulus that is even
    /// or not above 1. What is done depends on the length of the modulus
    /// in bytes and in bits and on those two refusals, not on its other
    /// bits: the doublings and multiplications below select with masks.
    fn new(modulus: &[u8]) -> Result<Self> {
        let zeros = modulus.iter().take_while(|byte| **byte == 0).count();
        let digits = modulus.get(zeros..).unwrap_or_default();
        let (Some(first), Some(last)) = (digits.first(), digits.last()) else {
            return Err(invalid("the modulus is zero"));
        };
        if last & 1 == 0 {
            return Err(invalid("the modulus is even"));
        }
        if digits.len() == 1 && *first == 1 {
            return Err(invalid("the modulus is one"));
        }
        let k = digits.len().div_ceil(LIMB_BYTES);
        let mut n = vec![0u64; k];
        load_be(&mut n, digits);

        // -1/n mod 2^64 by Newton's iteration: x = n is correct to 3 bits
        // (n * n = 1 mod 8 for odd n) and each step doubles that.
        let n0 = n.first().copied().unwrap_or(1);
        let mut inverse = n0;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(n0.wrapping_mul(inverse)));
        }
        let n0_neg_inv = inverse.wrapping_neg();

        // R mod n: 2^(bits-1) is below n; double it up to 2^(64k).
        let bits = digits.len() * 8 - first.leading_zeros() as usize;
        let top = bits - 1;
        let mut one = vec![0u64; k];
        for (i, limb) in one.iter_mut().enumerate() {
            if i == top / 64 {
                *limb = 1 << (top % 64);
            }
        }
        let mut scratch = Zeroizing::new(vec![0u64; k]);
        for _ in top..64 * k {
            double_add_bit_mod(&mut one, 0, &n, &mut scratch);
        }

        let mut this = Self {
            n,
            n0_neg_inv,
            one,
            rr: Vec::new(),
        };

        // R^2 mod n is the Montgomery form of R = 2^(64k): raise the
        // Montgomery form of 2 to the public power 64k, square and multiply.
        let mut two = Zeroizing::new(this.one.clone());
        double_add_bit_mod(&mut two, 0, &this.n, &mut scratch);
        let mut acc = Zeroizing::new(this.one.clone());
        let mut t = Zeroizing::new(vec![0u64; 2 * k]);
        let power = 64 * k;
        for bit in (0..usize::BITS - power.leading_zeros()).rev() {
            this.sqr(&mut scratch, &acc, &mut t);
            std::mem::swap(&mut acc, &mut scratch);
            if (power >> bit) & 1 == 1 {
                this.mul(&mut scratch, &acc, &two, &mut t);
                std::mem::swap(&mut acc, &mut scratch);
            }
        }
        this.rr = std::mem::take(&mut *acc);
        Ok(this)
    }

    /// Limbs of the modulus.
    fn limbs(&self) -> usize {
        self.n.len()
    }

    /// Montgomery reduction: `out = t / R mod n` for `t < n * R` in `2k`
    /// limbs; `t` is overwritten. Always the same rows, two at a time, and
    /// one subtraction, whose result is selected, not branched on.
    fn redc(&self, t: &mut [u64], out: &mut [u64]) {
        let k = self.limbs();
        let n0 = self.n.first().copied().unwrap_or(0);
        let n1 = self.n.get(1).copied().unwrap_or(0);
        let mut top = 0;
        for i in (0..k).step_by(2) {
            let row = t.get_mut(i..).unwrap_or_default();
            let r0 = row.first().copied().unwrap_or(0);
            let r1 = row.get(1).copied().unwrap_or(0);
            // The multiple of n that clears limb i, and the one that clears
            // limb i + 1 as it will be once the first is added.
            let m0 = r0.wrapping_mul(self.n0_neg_inv);
            let (_, carry) = mul_add(r0, m0, n0, 0);
            let (next, _) = mul_add(r1, m0, n1, carry);
            // An odd number of limbs leaves a last row alone (the number is
            // public).
            let m1 = if i + 1 < k {
                next.wrapping_mul(self.n0_neg_inv)
            } else {
                0
            };
            top = addmul_2(row, &self.n, m0, m1, top);
        }
        // The quotient is top * 2^(64k) + t[k..] < 2n. Keep t[k..] only
        // when that is already below n: no top bit and the subtraction
        // borrows.
        let high = t.get(k..).unwrap_or_default();
        let borrow = sub_into(out, high, &self.n);
        select_into(out, high, choice(borrow & (top ^ 1)));
    }

    /// `out = a * b / R mod n`; `t` is scratch of `2k` limbs.
    fn mul(&self, out: &mut [u64], a: &[u64], b: &[u64], t: &mut [u64]) {
        t.fill(0);
        for (i, pair) in b.chunks(2).enumerate() {
            let b0 = pair.first().copied().unwrap_or(0);
            let b1 = pair.get(1).copied().unwrap_or(0);
            let row = t.get_mut(2 * i..).unwrap_or_default();
            addmul_2(row, a, b0, b1, 0);
        }
        self.redc(t, out);
    }

    /// `out = a * a / R mod n`; `t` is scratch of `2k` limbs. Each product
    /// of two different limbs is computed once and doubled, which saves
    /// about a quarter of a multiplication. Which of `mul` and `sqr` runs
    /// is decided by the position in the exponent, never by a value.
    fn sqr(&self, out: &mut [u64], a: &[u64], t: &mut [u64]) {
        let k = a.len();
        t.fill(0);
        // The products a[i] * a[j] for i < j, rows i and i + 1 together:
        // what follows the first product of row i, a[i] * a[i + 2..] from
        // limb 2i + 2, and the whole of row i + 1, a[i + 1] * a[i + 2..]
        // from limb 2i + 3, are one `addmul_2`. The sum of the rows so far
        // ends where this one ends, so nothing carries out.
        for i in (0..k.saturating_sub(2)).step_by(2) {
            let rest = a.get(i + 2..).unwrap_or_default();
            let a0 = a.get(i).copied().unwrap_or(0);
            let a1 = a.get(i + 1).copied().unwrap_or(0);
            let row = t.get_mut(2 * i + 2..).unwrap_or_default();
            addmul_2(row, rest, a0, a1, 0);
        }
        // One pass over four limbs of t and two of a at a time does the
        // rest: add the first product of row i, a[i] * a[i + 1] at limb
        // 2i + 1 (i even), double, and add the squares a[i]^2 at limb 2i.
        // Two chains of carries, of the first products and of the squares,
        // and the bit the doubling shifts from one block to the next.
        let (quads, last) = t.as_chunks_mut::<4>();
        let (pairs, odd) = a.as_chunks::<2>();
        let (mut first_carry, mut carry, mut shifted) = (false, false, 0);
        for (quad, [x, y]) in quads.iter_mut().zip(pairs) {
            let first = u128::from(*x) * u128::from(*y);
            let first = [0, first as u64, (first >> 64) as u64, 0];
            first_carry = add_words(quad, &first, first_carry);
            let [t0, t1, t2, t3] = *quad;
            let doubled = [
                (t0 << 1) | shifted,
                (t1 << 1) | (t0 >> 63),
                (t2 << 1) | (t1 >> 63),
                (t3 << 1) | (t2 >> 63),
            ];
            shifted = t3 >> 63;
            let (x2, y2) = (
                u128::from(*x) * u128::from(*x),
                u128::from(*y) * u128::from(*y),
            );
            let squares = [x2 as u64, (x2 >> 64) as u64, y2 as u64, (y2 >> 64) as u64];
            *quad = doubled;
            carry = add_words(quad, &squares, carry);
        }
        // An odd number of limbs: the last limb has no row of its own.
        if let ([t0, t1], [x]) = (last, odd) {
            let (low, bit) = t0.carrying_add(0, first_carry);
            let (high, _) = t1.carrying_add(0, bit);
            let x2 = u128::from(*x) * u128::from(*x);
            let doubled_low = (low << 1) | shifted;
            let doubled_high = (high << 1) | (low >> 63);
            let (low, bit) = doubled_low.carrying_add(x2 as u64, carry);
            *t0 = low;
            (*t1, _) = doubled_high.carrying_add((x2 >> 64) as u64, bit);
        }
        self.redc(t, out);
    }
}

// ---------------------------------------------------------------------
// Exponentiation
// ---------------------------------------------------------------------

/// The window, in bits, that costs the fewest multiplications for an
/// exponent of `bits` bits (public): `ceil(bits / w)` multiplications by a
/// table entry and about `2^w` to build the table. In bytes of exponent:
/// 2 bits from 1, 3 from 4, 4 from 13, 5 from 43 and 6 from 122; 2048-bit
/// exponents would still not pay for 7.
fn window_bits(bits: usize) -> usize {
    (1..=MAX_WINDOW_BITS)
        .min_by_key(|w| bits.div_ceil(*w) + (1usize << w))
        .unwrap_or(1)
}

/// `width` bits of a secret exponent from bit `position` up. The exponent
/// is little-endian limbs; bits beyond them are zero. `position` and
/// `width` (at most 63) are public, so the limbs touched are too.
fn window(exponent: &[u64], position: usize, width: usize) -> u64 {
    let (limb, shift) = (position / 64, position % 64);
    let low = exponent.get(limb).copied().unwrap_or(0) >> shift;
    // The bits of the next limb that reach into the window; a shift by 64,
    // which Rust does not define, is done as two shifts.
    let high = (exponent.get(limb + 1).copied().unwrap_or(0) << 1) << (63 - shift);
    (low | high) & ((1u64 << width) - 1)
}

/// An odd modulus greater than 1, prepared for exponentiation: use it when
/// several powers are taken modulo the same number, as the two of a
/// Diffie-Hellman exchange are. The modulus is public, or a secret prime
/// of an RSA key (see the module's documentation for what its set-up
/// reveals); what this value holds is wiped on drop.
pub struct Modulus {
    montgomery: Montgomery,
    /// The length of the modulus as given, leading zero bytes included:
    /// the length of every result.
    len: usize,
}

impl std::fmt::Debug for Modulus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Modulus")
            .field("limbs", &self.montgomery.limbs())
            .finish_non_exhaustive()
    }
}

impl Modulus {
    /// Prepares `modulus` (big-endian, at most [`MAX_OPERAND_BYTES`]).
    /// Refuses one that is even or not greater than 1. The time depends on
    /// the length of the modulus in bytes and in bits only.
    pub fn new(modulus: &[u8]) -> Result<Self> {
        check_len(modulus.len(), "the modulus is longer than 2048 bytes")?;
        Ok(Self {
            montgomery: Montgomery::new(modulus)?,
            len: modulus.len(),
        })
    }

    /// The length in bytes of the modulus as it was given, which is the
    /// length of every result.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the modulus was given as no bytes; never true, as that is
    /// refused. Here because clippy asks for it next to a public `len`
    /// (`len_without_is_empty`).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `base mod n` in Montgomery form. The base is secret and may be
    /// longer than the modulus; `t` is scratch of `2k` limbs.
    fn montgomery_form(&self, base: &[u8], t: &mut [u64]) -> Zeroizing<Vec<u64>> {
        let m = &self.montgomery;
        let k = m.limbs();
        let mut acc = Zeroizing::new(vec![0u64; k]);
        let mut tmp = Zeroizing::new(vec![0u64; k]);
        // base mod n, k limbs at a time from the top: acc = acc * R + chunk.
        // That is the 2k-limb number (acc, chunk) < n * R; reducing it
        // gives it divided by R, and multiplying by R^2 restores it.
        for chunk in base.rchunks(LIMB_BYTES * k).rev() {
            if let Some((low, high)) = t.split_at_mut_checked(k) {
                load_be(low, chunk);
                high.copy_from_slice(&acc);
            }
            m.redc(t, &mut tmp);
            m.mul(&mut acc, &tmp, &m.rr, t);
        }
        m.mul(&mut tmp, &acc, &m.rr, t);
        tmp
    }

    /// A number in Montgomery form as big-endian bytes of the length of
    /// the modulus; `t` is scratch of `2k` limbs.
    fn plain_bytes(&self, value: &[u64], t: &mut [u64]) -> Vec<u8> {
        let k = self.montgomery.limbs();
        // Reduce (0, value).
        if let Some((low, high)) = t.split_at_mut_checked(k) {
            low.copy_from_slice(value);
            high.fill(0);
        }
        let mut plain = Zeroizing::new(vec![0u64; k]);
        self.montgomery.redc(t, &mut plain);
        let mut out = vec![0u8; self.len];
        store_be(&mut out, &plain);
        out
    }

    /// `value mod n` as plain limbs (not Montgomery form). The value is
    /// secret and may be longer than the modulus; `t` is scratch of `2k`
    /// limbs.
    fn reduced_limbs(&self, value: &[u8], t: &mut [u64]) -> Zeroizing<Vec<u64>> {
        let k = self.montgomery.limbs();
        let form = self.montgomery_form(value, t);
        if let Some((low, high)) = t.split_at_mut_checked(k) {
            low.copy_from_slice(&form);
            high.fill(0);
        }
        let mut plain = Zeroizing::new(vec![0u64; k]);
        self.montgomery.redc(t, &mut plain);
        plain
    }

    /// `value mod n`, big-endian, as long as the modulus was given. The
    /// value is secret and may be longer than the modulus (at most
    /// [`MAX_OPERAND_BYTES`]); the time depends on its length only.
    pub fn reduce(&self, value: &[u8]) -> Result<Vec<u8>> {
        check_len(value.len(), "the value is longer than 2048 bytes")?;
        let mut t = Zeroizing::new(vec![0u64; 2 * self.montgomery.limbs()]);
        let plain = self.reduced_limbs(value, &mut t);
        let mut out = vec![0u8; self.len];
        store_be(&mut out, &plain);
        Ok(out)
    }

    /// The two operands of [`Self::mul`], [`Self::add`] and [`Self::sub`]
    /// in Montgomery form, and scratch of `2k` limbs.
    fn operands(&self, a: &[u8], b: &[u8]) -> Result<[Zeroizing<Vec<u64>>; 3]> {
        check_len(a.len(), "an operand is longer than 2048 bytes")?;
        check_len(b.len(), "an operand is longer than 2048 bytes")?;
        let mut t = Zeroizing::new(vec![0u64; 2 * self.montgomery.limbs()]);
        let x = self.montgomery_form(a, &mut t);
        let y = self.montgomery_form(b, &mut t);
        Ok([x, y, t])
    }

    /// `a * b mod n`, big-endian, as long as the modulus was given. **Both
    /// factors and the product are secret**; the time depends on their
    /// lengths only. Each may be larger or longer than the modulus (at
    /// most [`MAX_OPERAND_BYTES`]).
    pub fn mul(&self, a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
        let [x, y, mut t] = self.operands(a, b)?;
        let mut product = Zeroizing::new(vec![0u64; self.montgomery.limbs()]);
        self.montgomery.mul(&mut product, &x, &y, &mut t);
        Ok(self.plain_bytes(&product, &mut t))
    }

    /// `a + b mod n`; otherwise as [`Self::mul`].
    pub fn add(&self, a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
        let [mut x, y, mut t] = self.operands(a, b)?;
        let m = &self.montgomery;
        // Both are below n, so the sum is below 2n: one subtraction of n,
        // kept when the addition carried out or it does not borrow.
        let mut carry = 0;
        for (limb, other) in x.iter_mut().zip(y.iter()) {
            (*limb, carry) = add_carry(*limb, *other, carry);
        }
        let mut diff = Zeroizing::new(vec![0u64; m.limbs()]);
        let borrow = sub_into(&mut diff, &x, &m.n);
        select_into(&mut x, &diff, choice(carry | (borrow ^ 1)));
        Ok(self.plain_bytes(&x, &mut t))
    }

    /// `a - b mod n`; otherwise as [`Self::mul`].
    pub fn sub(&self, a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
        let [x, y, mut t] = self.operands(a, b)?;
        let m = &self.montgomery;
        let mut diff = Zeroizing::new(vec![0u64; m.limbs()]);
        let borrow = sub_into(&mut diff, &x, &y);
        // Negative by less than n: add n back under a mask.
        add_masked(&mut diff, &m.n, borrow.wrapping_neg());
        Ok(self.plain_bytes(&diff, &mut t))
    }

    /// The inverse of `value` modulo `n`: the `x` below `n` with `value *
    /// x = 1 (mod n)`, big-endian, as long as the modulus was given; or
    /// `None` when there is none (`value` and `n` have a common factor;
    /// zero has none). **The value and the result are secret**: the time
    /// depends on the length of the value and on the modulus only. That an
    /// inverse exists is revealed.
    ///
    /// Method: the binary extended Euclidean algorithm with a fixed number
    /// of rounds, `2 * 64k`. It keeps `a = u * value` and `b = v * value`
    /// (mod `n`), with `b` odd, from `a = value, u = 1, b = n, v = 0`. A
    /// round makes `a` even (where it is odd: the smaller of the two goes
    /// to `b`, and `b` is subtracted from `a`, `v` from `u`), then halves
    /// `a` and `u`. The bits of `a` and `b` together shrink by at least
    /// one per round while `a` is not zero, so after `2 * 64k` rounds `a`
    /// is zero, `b` is the greatest common divisor and, where that is 1,
    /// `v` is the inverse. Every round does all of its steps and selects
    /// with masks. Cost: `2 * 64k` rounds of some ten passes over `k`
    /// limbs, far below one exponentiation.
    pub fn invert(&self, value: &[u8]) -> Result<Option<Vec<u8>>> {
        check_len(value.len(), "the value is longer than 2048 bytes")?;
        let m = &self.montgomery;
        let k = m.limbs();
        // Secret from here on: everything but n.
        let mut t = Zeroizing::new(vec![0u64; 2 * k]);
        let mut a = self.reduced_limbs(value, &mut t);
        let mut b = Zeroizing::new(m.n.clone());
        let mut u = Zeroizing::new(vec![0u64; k]);
        if let Some(lowest) = u.first_mut() {
            *lowest = 1;
        }
        let mut v = Zeroizing::new(vec![0u64; k]);
        let mut diff = Zeroizing::new(vec![0u64; k]);
        for _ in 0..2 * 64 * k {
            let odd = a.first().copied().unwrap_or(0) & 1;
            // a < b where a - b borrows.
            let smaller = sub_into(&mut diff, &a, &b);
            let swap = choice(odd & smaller);
            swap_where(&mut a, &mut b, swap);
            swap_where(&mut u, &mut v, swap);
            // Where a is odd: a -= b (now a >= b, both odd: the
            // difference is even) and u -= v mod n.
            let odd = choice(odd);
            sub_into(&mut diff, &a, &b);
            select_into(&mut a, &diff, odd);
            let borrow = sub_into(&mut diff, &u, &v);
            add_masked(&mut diff, &m.n, borrow.wrapping_neg());
            select_into(&mut u, &diff, odd);
            // a /= 2, and u /= 2 mod n: an odd u becomes even by adding
            // n, and the sum's carry is the top bit after the shift.
            shift_right_one(&mut a, 0);
            let low = u.first().copied().unwrap_or(0) & 1;
            let carry = add_masked(&mut u, &m.n, low.wrapping_neg());
            shift_right_one(&mut u, carry);
        }
        let mut above = 0;
        for limb in b.iter().skip(1) {
            above |= *limb;
        }
        let is_one = b.first().copied().unwrap_or(0).ct_eq(&1) & above.ct_eq(&0);
        if !bool::from(is_one) {
            return Ok(None);
        }
        let mut out = vec![0u8; self.len];
        store_be(&mut out, &v);
        Ok(Some(out))
    }

    /// `base ^ exponent mod n`, big-endian, as long as the modulus was
    /// given. **The base, the exponent and the result are secret**: the
    /// time taken depends on their lengths only.
    ///
    /// The base may be larger or longer than the modulus; it is reduced
    /// first. An empty or zero exponent gives 1, also for base 0 (as
    /// Python's `pow`). Base and exponent are at most
    /// [`MAX_OPERAND_BYTES`] long.
    ///
    /// Method: Montgomery multiplication and a fixed window whose width is
    /// chosen from the length of the exponent (public), 5 bits for the 512
    /// and 6 for the 1024 of a Diffie-Hellman exchange. Every window,
    /// those of leading zero bytes included, costs as many squarings as it
    /// has bits and one multiplication, whose factor is taken from the
    /// table of the powers `base^0 .. base^(2^w - 1)` by reading all of
    /// the table and keeping one entry with a mask. For a 512-bit
    /// exponent: 525 squarings and 117 multiplications (15 and 15 of
    /// them for the table).
    pub fn pow(&self, base: &[u8], exponent: &[u8]) -> Result<Vec<u8>> {
        check_len(base.len(), "the base is longer than 2048 bytes")?;
        check_len(exponent.len(), "the exponent is longer than 2048 bytes")?;
        let m = &self.montgomery;
        let k = m.limbs();

        // Secret from here on: everything derived from base or exponent.
        let mut t = Zeroizing::new(vec![0u64; 2 * k]);
        let base_mont = self.montgomery_form(base, &mut t);
        let mut limbs = Zeroizing::new(vec![0u64; exponent.len().div_ceil(LIMB_BYTES)]);
        load_be(&mut limbs, exponent);

        let bits = exponent.len() * 8;
        let width = window_bits(bits);
        let windows = bits.div_ceil(width);

        // The table: base^0 .. base^(2^width - 1) in Montgomery form, one
        // after the other. An even power is the square of the power half
        // as high, an odd one the power before times the base: the same
        // operations whatever the base.
        let mut table = Zeroizing::new(vec![0u64; k << width]);
        for index in 0..1usize << width {
            let Some((done, rest)) = table.split_at_mut_checked(index * k) else {
                break;
            };
            let Some(entry) = rest.get_mut(..k) else {
                break;
            };
            match index {
                0 => entry.copy_from_slice(&m.one),
                1 => entry.copy_from_slice(&base_mont),
                _ if index % 2 == 0 => m.sqr(entry, table_entry(done, k, index / 2), &mut t),
                _ => m.mul(entry, table_entry(done, k, index - 1), &base_mont, &mut t),
            }
        }

        let mut acc = Zeroizing::new(m.one.clone());
        let mut tmp = Zeroizing::new(vec![0u64; k]);
        let mut factor = Zeroizing::new(vec![0u64; k]);
        for index in (0..windows).rev() {
            table_select(&mut factor, &table, k, window(&limbs, index * width, width));
            if index + 1 == windows {
                // The top window: 1 times the entry is the entry.
                acc.copy_from_slice(&factor);
                continue;
            }
            for _ in 0..width {
                m.sqr(&mut tmp, &acc, &mut t);
                std::mem::swap(&mut acc, &mut tmp);
            }
            m.mul(&mut tmp, &acc, &factor, &mut t);
            std::mem::swap(&mut acc, &mut tmp);
        }
        Ok(self.plain_bytes(&acc, &mut t))
    }

    /// `base ^ exponent mod n` for a **public base**, as the generator of
    /// a Diffie-Hellman group is. The exponent and the result are secret;
    /// the time depends on the length of the exponent and on the base.
    /// Otherwise as [`Self::pow`].
    ///
    /// A base below 256 (generators are 2 or 5) takes no table and no
    /// multiplications: each bit of the exponent is one squaring and a
    /// multiplication by a single word, the base or 1, followed by as
    /// many conditional subtractions of a multiple of the modulus as the
    /// base has bits. That is 512 squarings for a 512-bit exponent against
    /// 525 squarings and 117 multiplications. A larger base goes to
    /// [`Self::pow`].
    pub fn pow_public_base(&self, base: &[u8], exponent: &[u8]) -> Result<Vec<u8>> {
        check_len(base.len(), "the base is longer than 2048 bytes")?;
        check_len(exponent.len(), "the exponent is longer than 2048 bytes")?;
        // Public: the base and so what is done with it.
        let zeros = base.iter().take_while(|byte| **byte == 0).count();
        let small = match base.get(zeros..).unwrap_or_default() {
            [] => 0u64,
            [byte] => u64::from(*byte),
            _ => return self.pow(base, exponent),
        };
        let m = &self.montgomery;
        let k = m.limbs();
        // acc * small < small * n <= 2^steps * n: subtracting n * 2^j
        // where it fits, for j from steps - 1 down to 0, leaves less than
        // n. The multiples have k + 1 limbs; all public.
        let steps = u64::BITS - small.saturating_sub(1).leading_zeros();
        debug_assert!(steps <= SMALL_BASE_BITS);
        let multiples: Vec<Vec<u64>> = (0..steps)
            .map(|shift| {
                let mut below = 0u64;
                let mut multiple: Vec<u64> =
                    m.n.iter()
                        .map(|limb| {
                            let shifted = (limb << shift) | ((below >> 1) >> (63 - shift));
                            below = *limb;
                            shifted
                        })
                        .collect();
                multiple.push((below >> 1) >> (63 - shift));
                multiple
            })
            .collect();

        // Secret from here on.
        let mut t = Zeroizing::new(vec![0u64; 2 * k]);
        let mut acc = Zeroizing::new(m.one.clone());
        let mut tmp = Zeroizing::new(vec![0u64; k]);
        let mut wide = Zeroizing::new(vec![0u64; k + 1]);
        let mut diff = Zeroizing::new(vec![0u64; k + 1]);
        for byte in exponent {
            for shift in (0..8).rev() {
                m.sqr(&mut tmp, &acc, &mut t);
                // The factor: the base where the bit is set, else 1. In
                // Montgomery form a product with a plain word needs no
                // reduction by R.
                let bit = Choice::from((byte >> shift) & 1);
                let word = u64::conditional_select(&1, &small, bit);
                let mut carry = 0;
                // tmp has k limbs and wide k + 1: the last takes the carry.
                for (w, limb) in wide.iter_mut().zip(tmp.iter().chain(&[0])) {
                    (*w, carry) = mul_add(0, *limb, word, carry);
                }
                for multiple in multiples.iter().rev() {
                    let borrow = sub_into(&mut diff, &wide, multiple);
                    select_into(&mut wide, &diff, choice(borrow ^ 1));
                }
                for (a, w) in acc.iter_mut().zip(wide.iter()) {
                    *a = *w;
                }
            }
        }
        Ok(self.plain_bytes(&acc, &mut t))
    }
}

/// One comb table of a [`FixedBase`]: for a base `b` (the base of the
/// whole raised to `2^(128 * t)` for table `t`) the 16 products of the
/// subsets of `b, b^(2^32), b^(2^64), b^(2^96)`, entry `i` holding the
/// powers whose bits are set in `i`. Public.
struct CombTable {
    /// The entries in Montgomery form, one after the other.
    entries: Vec<u64>,
    /// `b^(2^128)`: the base of the next table.
    next_base: Vec<u64>,
}

/// A **public base and modulus** prepared for many powers with secret
/// exponents: the generator and prime of a fixed Diffie-Hellman group.
///
/// Method: a comb (Lim and Lee). The exponent is cut into 32-bit words;
/// four of them share a table of 16 numbers, the products of the subsets
/// of `g^(2^(32 i))` for the four `i` they stand at. Then `g^x` is, for
/// each of the 32 bit positions from the top, one squaring and one
/// multiplication per table by the entry that the four bits at that
/// position of its four words select. For a 512-bit exponent that is four
/// tables, 31 squarings and 128 multiplications (32 positions times four
/// tables; the first multiplies 1 and is done like the others), against 525
/// squarings and 117 multiplications of [`Modulus::pow`] or 512 squarings
/// of [`Modulus::pow_public_base`]: a third of the time.
///
/// The price is the tables. Each has 16 numbers as long as the modulus (4
/// KiB for a 2048-bit modulus, 16 KiB for 8192 bits) and takes 128
/// squarings and 11 multiplications to build; the four of a 512-bit
/// exponent together cost about as much as one [`Modulus::pow`]. They are
/// built when an exponent first needs them and kept: a table is public (it
/// depends on the base and the modulus only), so it is not wiped. Wider
/// combs were weighed: with 64 entries per table the multiplications drop
/// by a third, but the tables are four times as large and reading all of a
/// table for each multiplication, which is what keeps the index secret,
/// then costs a fifth of a 2048-bit multiplication.
///
/// The exponent and the result are secret. The time depends on the length
/// of the exponent in bytes, rounded up to 16, and on which tables exist
/// already; every table entry is selected by reading its whole table.
pub struct FixedBase {
    modulus: Modulus,
    /// The base in Montgomery form.
    base: Vec<u64>,
    tables: [OnceLock<CombTable>; COMB_TABLES],
}

impl std::fmt::Debug for FixedBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedBase")
            .field("modulus", &self.modulus)
            .finish_non_exhaustive()
    }
}

impl FixedBase {
    /// The longest exponent [`Self::pow`] takes, in bytes: 2048 bits.
    pub const MAX_EXPONENT_BYTES: usize = COMB_TABLES * COMB_TABLE_BYTES;

    /// Prepares `base` and `modulus` (big-endian, public). The modulus is
    /// as for [`Modulus::new`]. No table is built yet.
    pub fn new(base: &[u8], modulus: &[u8]) -> Result<Self> {
        check_len(base.len(), "the base is longer than 2048 bytes")?;
        let modulus = Modulus::new(modulus)?;
        let mut t = vec![0u64; 2 * modulus.montgomery.limbs()];
        let base = modulus.montgomery_form(base, &mut t).to_vec();
        Ok(Self {
            modulus,
            base,
            tables: [const { OnceLock::new() }; COMB_TABLES],
        })
    }

    /// The modulus, for powers of other bases.
    pub fn modulus(&self) -> &Modulus {
        &self.modulus
    }

    /// Builds the table whose first power is `base` (Montgomery form).
    /// Public values only.
    fn build_table(&self, base: &[u64]) -> CombTable {
        let m = &self.modulus.montgomery;
        let k = m.limbs();
        let mut t = vec![0u64; 2 * k];
        let mut tmp = vec![0u64; k];
        // The four powers the table combines, and the next table's base.
        let mut power = base.to_vec();
        let mut powers = Vec::with_capacity(COMB_ROWS);
        for _ in 0..COMB_ROWS {
            powers.push(power.clone());
            for _ in 0..COMB_COLUMNS {
                m.sqr(&mut tmp, &power, &mut t);
                std::mem::swap(&mut power, &mut tmp);
            }
        }
        let mut entries = vec![0u64; COMB_ENTRIES * k];
        for index in 0..COMB_ENTRIES {
            let Some((done, rest)) = entries.split_at_mut_checked(index * k) else {
                break;
            };
            let Some(entry) = rest.get_mut(..k) else {
                break;
            };
            // The entry without its lowest power, times that power.
            let lowest = powers.get(index.trailing_zeros() as usize);
            let others = index & index.wrapping_sub(1);
            match lowest {
                None => entry.copy_from_slice(&m.one),
                Some(lowest) if others == 0 => entry.copy_from_slice(lowest),
                Some(lowest) => m.mul(entry, table_entry(done, k, others), lowest, &mut t),
            }
        }
        CombTable {
            entries,
            next_base: power,
        }
    }

    /// `base ^ exponent mod modulus`, big-endian, as long as the modulus
    /// was given. The exponent (big-endian, at most
    /// [`Self::MAX_EXPONENT_BYTES`]) and the result are secret. An empty
    /// or zero exponent gives 1.
    pub fn pow(&self, exponent: &[u8]) -> Result<Vec<u8>> {
        if exponent.len() > Self::MAX_EXPONENT_BYTES {
            return Err(invalid("the exponent is longer than 256 bytes"));
        }
        let m = &self.modulus.montgomery;
        let k = m.limbs();
        // The tables this length needs (public), built in order: each
        // starts where the one before ended.
        let needed = exponent.len().div_ceil(COMB_TABLE_BYTES);
        let mut tables = Vec::with_capacity(needed);
        let mut base = self.base.as_slice();
        for slot in self.tables.iter().take(needed) {
            let table = slot.get_or_init(|| self.build_table(base));
            base = &table.next_base;
            tables.push(table);
        }

        // Secret from here on: the exponent as 32-bit words, least
        // significant first, four for each table.
        let mut words = Zeroizing::new(vec![0u32; needed * COMB_ROWS]);
        for (word, chunk) in words.iter_mut().zip(exponent.rchunks(4)) {
            *word = chunk
                .iter()
                .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte));
        }
        let mut t = Zeroizing::new(vec![0u64; 2 * k]);
        let mut acc = Zeroizing::new(m.one.clone());
        let mut tmp = Zeroizing::new(vec![0u64; k]);
        let mut factor = Zeroizing::new(vec![0u64; k]);
        for column in (0..COMB_COLUMNS).rev() {
            // Nothing to square before the first column: acc is 1.
            if column + 1 != COMB_COLUMNS {
                m.sqr(&mut tmp, &acc, &mut t);
                std::mem::swap(&mut acc, &mut tmp);
            }
            for (table, rows) in tables.iter().zip(words.as_chunks::<COMB_ROWS>().0) {
                // Bit `column` of each of the four words: the index.
                let index = rows.iter().rev().fold(0u64, |acc, word| {
                    (acc << 1) | u64::from((word >> column) & 1)
                });
                table_select(&mut factor, &table.entries, k, index);
                m.mul(&mut tmp, &acc, &factor, &mut t);
                std::mem::swap(&mut acc, &mut tmp);
            }
        }
        Ok(self.modulus.plain_bytes(&acc, &mut t))
    }
}

/// `base ^ exponent mod modulus`, all big-endian magnitudes. The result has
/// the length of `modulus`. The modulus must be odd and is public; the time
/// taken must not depend on the values of `base` and `exponent`, only on
/// their lengths.
///
/// The modulus must also be greater than 1. The base may be larger or
/// longer than the modulus; it is reduced first. An empty or zero exponent
/// gives 1, also for base 0 (as Python's `pow`). Each operand is at most
/// [`MAX_OPERAND_BYTES`] long.
///
/// This is [`Modulus::new`] and [`Modulus::pow`], which says how it is
/// computed and what it costs; keep the [`Modulus`] when there is more
/// than one power to take.
// Not part of the documented API: the crate itself always keeps a
// `Modulus`. It stays public for the callers that want one power of
// arbitrary operands in one call: the tests against Python and the
// reference (tests/bignum_vectors.rs, bignum_proptest.rs, perf_vectors.rs,
// dh_timing.rs) and the fuzz targets (fuzz/targets/src/ssh.rs).
#[doc(hidden)]
pub fn mod_exp(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Result<Vec<u8>> {
    check_len(base.len(), "the base is longer than 2048 bytes")?;
    check_len(exponent.len(), "the exponent is longer than 2048 bytes")?;
    Modulus::new(modulus)?.pow(base, exponent)
}

// ---------------------------------------------------------------------
// Division by a secret modulus
// ---------------------------------------------------------------------

/// The number of leading zero bits of a secret word (64 for zero), by
/// halving: no branch, and no reliance on how `leading_zeros` compiles.
fn ct_leading_zeros(word: u64) -> u64 {
    let mut word = word;
    let mut zeros = 0;
    for step in [32u32, 16, 8, 4, 2, 1] {
        let top_is_zero = (word >> (64 - step)).ct_eq(&0);
        zeros += u64::conditional_select(&0, &u64::from(step), top_is_zero);
        word = u64::conditional_select(&word, &(word << step), top_is_zero);
    }
    zeros + u64::from(word.ct_eq(&0).unwrap_u8())
}

/// `out = x << amount` for a public `amount` that is below 64 or a
/// multiple of 64; what is shifted out of the top is lost.
fn shift_left_public(out: &mut [u64], x: &[u64], amount: usize) {
    let (limbs, bits) = (amount / 64, amount % 64);
    out.fill(0);
    let mut below = 0u64;
    for (o, limb) in out.iter_mut().skip(limbs).zip(x) {
        // (below >> 1) >> (63 - bits) is below >> (64 - bits), also for
        // bits = 0, where a single shift by 64 is not defined.
        *o = (limb << bits) | ((below >> 1) >> (63 - bits));
        below = *limb;
    }
}

/// `out = x >> amount`, as [`shift_left_public`].
fn shift_right_public(out: &mut [u64], x: &[u64], amount: usize) {
    let (limbs, bits) = (amount / 64, amount % 64);
    out.fill(0);
    let mut above = 0u64;
    for (o, limb) in out.iter_mut().rev().skip(limbs).zip(x.iter().rev()) {
        *o = (limb >> bits) | ((above << 1) << (63 - bits));
        above = *limb;
    }
}

/// Shifts `x` by the **secret** number of bits `amount`, which is below
/// `limit` (public), to the left or to the right: for each bit of
/// `amount` the shift by that power of two is computed and then kept or
/// dropped by a mask, so the same passes run for every amount.
fn shift_secret(x: &mut [u64], amount: u64, limit: usize, left: bool, scratch: &mut [u64]) {
    let bits = usize::BITS - limit.saturating_sub(1).leading_zeros();
    for bit in 0..bits {
        if left {
            shift_left_public(scratch, x, 1 << bit);
        } else {
            shift_right_public(scratch, x, 1 << bit);
        }
        select_into(x, scratch, choice(amount >> bit));
    }
}

/// The quotient of `high * 2^64 + low` by `divisor`, for `high < divisor`
/// (so that it fits a word). All three are secret: 64 rounds of shift,
/// subtract and masked select, never the processor's division, whose time
/// depends on its operands.
fn div_wide(high: u64, low: u64, divisor: u64) -> u64 {
    let (mut high, mut low, mut quotient) = (high, low, 0u64);
    for _ in 0..64 {
        let out = high >> 63;
        high = (high << 1) | (low >> 63);
        low <<= 1;
        let (difference, borrow) = high.borrowing_sub(divisor, false);
        // The remainder so far, with the bit shifted out, is at least the
        // divisor: subtract.
        let fits = choice(out | (u64::from(borrow) ^ 1));
        high = u64::conditional_select(&high, &difference, fits);
        quotient = (quotient << 1) | u64::from(fits.unwrap_u8());
    }
    quotient
}

/// The quotient of `high * 2^64 + low` by `divisor`, as [`div_wide`], from
/// `reciprocal = floor((2^128 - 1) / divisor) - 2^64`: two multiplications
/// and two corrections under masks instead of 64 rounds (Moeller and
/// Granlund, "Improved division by invariant integers", 2011, algorithm
/// 4). The divisor has its top bit set and `high < divisor`. All secret.
fn div_wide_by_reciprocal(high: u64, low: u64, divisor: u64, reciprocal: u64) -> u64 {
    // (q1, q0) = reciprocal * high + (high, low), modulo 2^128.
    let product = (u128::from(reciprocal) * u128::from(high))
        .wrapping_add((u128::from(high) << 64) | u128::from(low));
    let q0 = product as u64;
    let q1 = ((product >> 64) as u64).wrapping_add(1);
    let remainder = low.wrapping_sub(q1.wrapping_mul(divisor));
    // One too many where the remainder is above q0: take one back.
    let (_, above) = q0.borrowing_sub(remainder, false);
    let above = choice(u64::from(above));
    let q1 = u64::conditional_select(&q1, &q1.wrapping_sub(1), above);
    let remainder = u64::conditional_select(&remainder, &remainder.wrapping_add(divisor), above);
    // One too few where the remainder is still not below the divisor.
    let (_, below) = remainder.borrowing_sub(divisor, false);
    q1.wrapping_add(u64::from(below) ^ 1)
}

/// `value mod (prime - 1)`, big-endian, as long as `prime`: the exponents
/// dP and dQ of an RSA private key from d and a prime. Both inputs are
/// secret; the time taken must depend only on their lengths.
///
/// Method: long division by words (Knuth, The Art of Computer Programming,
/// volume 2, 4.3.1, algorithm D) with every data-dependent step replaced
/// by one that always runs:
///
/// * the modulus is shifted left until its top bit is set, and the value
///   by as much, with [`shift_secret`]: the number of leading zero bits
///   is secret (leading zero bytes of either input are processed like any
///   others);
/// * each quotient word is estimated from the two top words of the
///   remainder and the top word of the modulus, by multiplying with that
///   word's reciprocal ([`div_wide_by_reciprocal`]; the reciprocal itself
///   is one [`div_wide`]); the estimate is the true word or one or two
///   more (Knuth's theorem B);
/// * the estimate times the modulus is subtracted, and the modulus added
///   back twice under a mask, whether needed or not.
///
/// Cost: one round per 64-bit limb of the value and of the prime, each 64
/// scalar steps and three passes over the limbs of the prime. For a
/// 2048-bit `value` and a 1024-bit `prime`, 48 rounds; the bit-by-bit
/// division this replaces took 2048 rounds of three passes (measured:
/// 52 microseconds then, 5 now, on an Apple M1).
///
/// `prime` must be greater than 1 (the modulus would be zero or negative);
/// that one fact about it is revealed by the error. Each operand is at most
/// [`MAX_OPERAND_BYTES`] long.
pub fn reduce_mod_minus_one(value: &[u8], prime: &[u8]) -> Result<Vec<u8>> {
    check_len(value.len(), "the value is longer than 2048 bytes")?;
    check_len(prime.len(), "the prime is longer than 2048 bytes")?;
    let k = prime.len().div_ceil(LIMB_BYTES);

    // Secret: m = prime - 1, the remainder, the scratch.
    let mut m = Zeroizing::new(vec![0u64; k]);
    load_be(&mut m, prime);
    let mut borrow = 1;
    let mut any = 0;
    for limb in m.iter_mut() {
        (*limb, borrow) = sub_borrow(*limb, 0, borrow);
        any |= *limb;
    }
    // prime = 0 borrows out of the top; prime = 1 leaves zero.
    let usable = !choice(borrow) & !any.ct_eq(&0);
    if !bool::from(usable) {
        return Err(invalid("the prime is not greater than 1"));
    }

    // Normalise: shift the modulus left by its leading zero bits (fewer
    // than 64k, as it is not zero), and the value with it, which then
    // needs k limbs more.
    let mut zeros = 0u64;
    let mut all_zero_above = Choice::from(1);
    for limb in m.iter().rev() {
        zeros += u64::conditional_select(&0, &ct_leading_zeros(*limb), all_zero_above);
        all_zero_above &= limb.ct_eq(&0);
    }
    let value_limbs = value.len().div_ceil(LIMB_BYTES) + k;
    let mut scratch = Zeroizing::new(vec![0u64; value_limbs.max(k)]);
    let mut dividend = Zeroizing::new(vec![0u64; value_limbs]);
    load_be(&mut dividend, value);
    shift_secret(&mut dividend, zeros, 64 * k, true, &mut scratch);
    shift_secret(
        &mut m,
        zeros,
        64 * k,
        true,
        scratch.get_mut(..k).unwrap_or_default(),
    );
    // The top word of the modulus and floor((2^128 - 1) / top) - 2^64,
    // with which every round divides by it.
    let top = m.last().copied().unwrap_or(u64::MAX);
    let reciprocal = div_wide(!top, u64::MAX, top);

    // The remainder so far in the low k limbs of `window`, below the
    // modulus; each round shifts it up one limb, brings the next limb of
    // the value in at the bottom and reduces the k + 1 limbs.
    let mut window = Zeroizing::new(vec![0u64; k + 1]);
    for limb in dividend.iter().rev() {
        window.copy_within(..k, 1);
        if let Some(lowest) = window.first_mut() {
            *lowest = *limb;
        }
        // The estimate from the two top limbs; where the top one equals
        // the modulus's (it cannot be more), the largest word.
        let mut two = window.iter().rev();
        let high = two.next().copied().unwrap_or(0);
        let low = two.next().copied().unwrap_or(0);
        let (_, below) = high.borrowing_sub(top, false);
        let below = choice(u64::from(below));
        let high = u64::conditional_select(&0, &high, below);
        let estimate = div_wide_by_reciprocal(high, low, top, reciprocal);
        let estimate = u64::conditional_select(&u64::MAX, &estimate, below);
        // window -= estimate * m.
        let (mut carry, mut borrow) = (0, false);
        for (w, limb) in window.iter_mut().zip(m.iter().chain(&[0])) {
            let product;
            (product, carry) = mul_add(0, *limb, estimate, carry);
            (*w, borrow) = w.borrowing_sub(product, borrow);
        }
        // Negative by at most twice the modulus: add it back twice, each
        // time only where the window is still negative.
        let mut negative = u64::from(borrow);
        for _ in 0..2 {
            let mask = u64::conditional_select(&0, &u64::MAX, choice(negative));
            let mut carry = false;
            for (w, limb) in window.iter_mut().zip(m.iter().chain(&[0])) {
                (*w, carry) = w.carrying_add(*limb & mask, carry);
            }
            negative &= u64::from(carry) ^ 1;
        }
    }

    // Undo the shift; the remainder is in the low k limbs.
    let remainder = window.get_mut(..k).unwrap_or_default();
    shift_secret(
        remainder,
        zeros,
        64 * k,
        false,
        scratch.get_mut(..k).unwrap_or_default(),
    );
    let mut out = vec![0u8; prime.len()];
    store_be(&mut out, remainder);
    Ok(out)
}

/// Whether `a < b`, as big-endian magnitudes of any lengths. Constant time
/// in both values; the time depends on the longer length.
pub fn ct_less_than(a: &[u8], b: &[u8]) -> Choice {
    let len = a.len().max(b.len());
    let a_digits = a.iter().rev().copied().chain(iter::repeat(0));
    let b_digits = b.iter().rev().copied().chain(iter::repeat(0));
    // a - b from the least significant byte; a < b when it borrows.
    let mut borrow = 0u16;
    for (x, y) in a_digits.zip(b_digits).take(len) {
        let diff = u16::from(x).wrapping_sub(u16::from(y)).wrapping_sub(borrow);
        borrow = diff >> 15;
    }
    Choice::from(borrow as u8)
}

/// Whether `1 < value < modulus - 1`, as big-endian magnitudes of any
/// lengths: the range of a Diffie-Hellman public value or shared secret
/// modulo `modulus`. False for a modulus of zero.
///
/// Constant time in both values (the time depends on their lengths), so it
/// may be used on the shared secret as well as on the public values `e`
/// and `f`. Turning the answer into a `bool` and branching on it reveals
/// that one bit, which is what a caller that refuses the value does anyway.
pub fn ct_in_open_interval(value: &[u8], modulus: &[u8]) -> Choice {
    let mut upper = Zeroizing::new(modulus.to_vec());
    let mut borrow = 1u16;
    for byte in upper.iter_mut().rev() {
        let diff = u16::from(*byte).wrapping_sub(borrow);
        *byte = diff as u8;
        borrow = diff >> 15;
    }
    let modulus_is_zero = Choice::from(borrow as u8);
    ct_less_than(&[1], value) & ct_less_than(value, &upper) & !modulus_is_zero
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Our own representation: big-endian bytes and little-endian limbs
    // must agree for lengths that are not a multiple of the limb size.
    #[test]
    fn bytes_and_limbs_round_trip_at_odd_lengths() {
        for len in 0..40usize {
            let bytes: Vec<u8> = (1..=len).map(|i| (i * 37 % 251) as u8).collect();
            let mut limbs = vec![0u64; len.div_ceil(8) + 1];
            load_be(&mut limbs, &bytes);
            let mut back = vec![0xaau8; len + 3];
            store_be(&mut back, &limbs);
            assert_eq!(&back[..3], [0, 0, 0]);
            assert_eq!(&back[3..], &bytes[..]);
        }
    }

    // spec: none
    // The dedicated squaring must equal the general multiplication; the
    // expectation is the identity a * a = a^2.
    #[test]
    fn squaring_equals_multiplying_by_itself() {
        for k in [1usize, 2, 3, 5, 8] {
            let mut modulus = vec![0xffu8; k * 8];
            modulus[0] = 0xc3;
            let m = Montgomery::new(&modulus).unwrap();
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            for _ in 0..50 {
                let mut a = vec![0u64; k];
                for limb in a.iter_mut() {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    *limb = seed;
                }
                // Bring it below n.
                a[k - 1] &= 0x7fff_ffff_ffff_ffff;
                a[k - 1] %= 0xc300_0000_0000_0000;
                let mut t = vec![0u64; 2 * k];
                let (mut s, mut p) = (vec![0u64; k], vec![0u64; k]);
                m.sqr(&mut s, &a, &mut t);
                m.mul(&mut p, &a, &a, &mut t);
                assert_eq!(s, p);
            }
        }
    }

    // spec: none
    // -1/n mod 2^64 by definition: n * n' = -1 mod 2^64.
    #[test]
    fn the_word_inverse_is_an_inverse() {
        for low in [1u8, 3, 5, 0x7f, 0xff, 0xab] {
            let modulus = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, low];
            let m = Montgomery::new(&modulus).unwrap();
            assert_eq!(m.n[0].wrapping_mul(m.n0_neg_inv), u64::MAX);
        }
    }
}
