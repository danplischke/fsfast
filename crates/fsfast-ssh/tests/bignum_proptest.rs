//! `bignum` against a slow reference written here: numbers are vectors of
//! bits, addition and subtraction are ripple-carry, multiplication is
//! double-and-add, reduction is one conditional subtraction per doubling.
//! Nothing is shared with the implementation (no limbs, no Montgomery
//! form), so a mistake in a carry or in the reduction shows up as a
//! disagreement.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::bignum::{ct_in_open_interval, ct_less_than, mod_exp, reduce_mod_minus_one};
use proptest::prelude::*;

/// A number as bits, least significant first, of a fixed width.
type Bits = Vec<bool>;

fn to_bits(bytes: &[u8], width: usize) -> Bits {
    let mut bits: Bits = bytes
        .iter()
        .rev()
        .flat_map(|byte| (0..8).map(move |i| (byte >> i) & 1 == 1))
        .collect();
    assert!(bits.iter().skip(width).all(|bit| !bit), "width too small");
    bits.resize(width, false);
    bits
}

fn to_bytes(bits: &[bool], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for (i, bit) in bits.iter().enumerate() {
        if *bit {
            assert!(i / 8 < len, "value does not fit");
            out[len - 1 - i / 8] |= 1 << (i % 8);
        }
    }
    out
}

fn less(a: &[bool], b: &[bool]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return b[i];
        }
    }
    false
}

fn sub(a: &[bool], b: &[bool]) -> Bits {
    let mut borrow = false;
    let mut out = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        let (x, y) = (a[i] as u8, b[i] as u8 + borrow as u8);
        out.push((x + 2 - y) % 2 == 1);
        borrow = x < y;
    }
    assert!(!borrow);
    out
}

/// `(a + b) mod m` for `a, b < m`; the width has one spare bit.
fn add_mod(a: &[bool], b: &[bool], m: &[bool]) -> Bits {
    let mut carry = 0u8;
    let mut sum = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        let s = a[i] as u8 + b[i] as u8 + carry;
        sum.push(s % 2 == 1);
        carry = s / 2;
    }
    assert_eq!(carry, 0);
    if less(&sum, m) { sum } else { sub(&sum, m) }
}

/// `value mod m` for a value of any size: Horner's rule on its bits.
fn reduce(value: &[bool], m: &[bool]) -> Bits {
    let mut r = vec![false; m.len()];
    for bit in value.iter().rev() {
        r = add_mod(&r, &r, m);
        if *bit {
            let mut one = vec![false; m.len()];
            one[0] = true;
            let one = if less(&one, m) {
                one
            } else {
                vec![false; m.len()]
            };
            r = add_mod(&r, &one, m);
        }
    }
    r
}

/// `a * b mod m` for `a, b < m`: double-and-add.
fn mul_mod(a: &[bool], b: &[bool], m: &[bool]) -> Bits {
    let mut r = vec![false; m.len()];
    for bit in b.iter().rev() {
        r = add_mod(&r, &r, m);
        if *bit {
            r = add_mod(&r, a, m);
        }
    }
    r
}

/// `base ^ exponent mod m`: square-and-multiply on the reference above.
fn reference_mod_exp(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Vec<u8> {
    let width = modulus.len() * 8 + 1;
    let m = to_bits(modulus, width);
    let b = reduce(&to_bits(base, base.len() * 8), &m);
    let mut r = reduce(&[true], &m);
    for bit in to_bits(exponent, exponent.len() * 8).iter().rev() {
        r = mul_mod(&r, &r, &m);
        if *bit {
            r = mul_mod(&r, &b, &m);
        }
    }
    to_bytes(&r, modulus.len())
}

fn odd_modulus(max_len: usize) -> impl Strategy<Value = Vec<u8>> {
    (prop::collection::vec(any::<u8>(), 1..=max_len), 0usize..3).prop_filter_map(
        "modulus must be above 1",
        |(mut bytes, zeros)| {
            *bytes.last_mut().unwrap() |= 1;
            if bytes.iter().rev().skip(1).all(|b| *b == 0) && bytes[bytes.len() - 1] == 1 {
                return None;
            }
            let mut out = vec![0u8; zeros];
            out.extend(bytes);
            Some(out)
        },
    )
}

/// Bytes that are often all ones, all zeros or have leading zeros: the
/// values where carries and the final subtraction go wrong.
fn operand(max_len: usize) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => prop::collection::vec(any::<u8>(), 0..=max_len),
        1 => prop::collection::vec(prop_oneof![Just(0u8), Just(0xff), Just(1), Just(0x80)], 0..=max_len),
        1 => (0..=max_len).prop_map(|n| vec![0xff; n]),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(160))]

    // spec: none
    // The schoolbook reference above: square-and-multiply over
    // double-and-add, for odd moduli of up to 33 bytes (5 limbs).
    #[test]
    fn mod_exp_agrees_with_the_schoolbook_reference(
        base in operand(70),
        exponent in operand(12),
        modulus in odd_modulus(33),
    ) {
        let got = mod_exp(&base, &exponent, &modulus).unwrap();
        prop_assert_eq!(got, reference_mod_exp(&base, &exponent, &modulus));
    }

    // spec: none
    // The schoolbook reference above: Horner's rule on the bits of the
    // value with the modulus prime - 1, of either parity.
    #[test]
    fn reduce_mod_minus_one_agrees_with_the_schoolbook_reference(
        value in operand(80),
        prime in operand(33).prop_filter("prime above 1", |p| {
            p.iter().rev().skip(1).any(|b| *b != 0) || p.last().is_some_and(|b| *b > 1)
        }),
    ) {
        let width = prime.len() * 8 + 1;
        let mut one = vec![false; width];
        one[0] = true;
        let m = sub(&to_bits(&prime, width), &one);
        let expected = to_bytes(&reduce(&to_bits(&value, value.len() * 8), &m), prime.len());
        prop_assert_eq!(reduce_mod_minus_one(&value, &prime).unwrap(), expected);
    }

    // spec: none
    // The same reference for primes of up to 121 bytes (15 limbs and a
    // byte), so that every limb count from 1 to 16 is drawn, with values of
    // up to twice that.
    #[test]
    fn reduce_mod_minus_one_agrees_with_the_reference_up_to_16_limbs(
        value in operand(242),
        prime in operand(121).prop_filter("prime above 1", |p| {
            p.iter().rev().skip(1).any(|b| *b != 0) || p.last().is_some_and(|b| *b > 1)
        }),
    ) {
        let width = prime.len() * 8 + 1;
        let mut one = vec![false; width];
        one[0] = true;
        let m = sub(&to_bits(&prime, width), &one);
        let expected = to_bytes(&reduce(&to_bits(&value, value.len() * 8), &m), prime.len());
        prop_assert_eq!(reduce_mod_minus_one(&value, &prime).unwrap(), expected);
    }

    // spec: none
    // Integer order by the reference comparison on bits.
    #[test]
    fn comparisons_agree_with_the_schoolbook_reference(a in operand(20), b in operand(20)) {
        let width = 8 * 20 + 1;
        let (x, y) = (to_bits(&a, width), to_bits(&b, width));
        prop_assert_eq!(bool::from(ct_less_than(&a, &b)), less(&x, &y));
        let mut one = vec![false; width];
        one[0] = true;
        let inside = less(&one, &x) && less(&one, &y) && less(&x, &sub(&y, &one));
        prop_assert_eq!(bool::from(ct_in_open_interval(&a, &b)), inside);
    }
}

proptest! {
    // The reference multiplies bit by bit: a case with a 960-bit modulus
    // costs about a hundred times one with 264 bits, so there are fewer
    // cases and the exponent is short.
    #![proptest_config(ProptestConfig::with_cases(24))]

    // spec: none
    // The schoolbook reference for odd moduli of 34 to 121 bytes: 5 to 16
    // limbs, the counts the test above does not reach (the known answers
    // of bignum_vectors.rs cover 6, 7 and 9 to 15 limbs with long
    // exponents).
    #[test]
    fn mod_exp_agrees_with_the_schoolbook_reference_up_to_16_limbs(
        base in operand(130),
        exponent in operand(2),
        modulus in odd_modulus(121).prop_filter("more than 33 bytes", |m| m.len() > 33),
    ) {
        let got = mod_exp(&base, &exponent, &modulus).unwrap();
        prop_assert_eq!(got, reference_mod_exp(&base, &exponent, &modulus));
    }
}
