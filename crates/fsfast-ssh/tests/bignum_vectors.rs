//! `bignum` against Python's integers.
//!
//! The vectors of `data/bignum_modexp.txt`, `data/bignum_reduce.txt` and
//! `data/bignum_arith.txt` were written by `data/bignum_vectors.py` (Python
//! 3.15.3, `pow(b, e, m)`, `pow(a, -1, m)`, `*`, `+`, `-` and `%`, fixed
//! seeds). No specification defines these functions, so the tests
//! are tagged `spec: none`; the expectation is integer arithmetic as an
//! independent implementation computes it.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::ErrorKind;
use fsfast_ssh::bignum::{
    MAX_OPERAND_BYTES, Modulus, ct_in_open_interval, ct_less_than, mod_exp, reduce_mod_minus_one,
};

fn unhex(field: &str) -> Vec<u8> {
    if field == "-" {
        return Vec::new();
    }
    assert_eq!(field.len() % 2, 0, "odd hex field");
    (0..field.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&field[i..i + 2], 16).unwrap())
        .collect()
}

fn rows(text: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.split(' ').collect())
}

/// Runs every `modexp` vector whose label passes `wanted`; returns how many.
fn run_modexp(wanted: impl Fn(&str) -> bool) -> usize {
    let mut count = 0;
    for row in rows(include_str!("data/bignum_modexp.txt")) {
        let [label, base, exponent, modulus, expected] = row[..] else {
            panic!("malformed vector line");
        };
        if !wanted(label) {
            continue;
        }
        let modulus = unhex(modulus);
        let got = mod_exp(&unhex(base), &unhex(exponent), &modulus).unwrap();
        assert_eq!(got.len(), modulus.len(), "{label}: result length");
        assert_eq!(
            got,
            unhex(expected),
            "{label}: base {base} exponent {exponent}"
        );
        count += 1;
    }
    count
}

// spec: none
// Python's pow(b, e, m): moduli of one byte to one limb, with base 0, 1,
// m-1, m, m+1 and longer than m, and exponent empty, 0, 1, 2, with leading
// zero bytes, and m-1.
#[test]
fn mod_exp_matches_python_for_one_limb() {
    assert_eq!(run_modexp(|label| label == "one-limb"), 7 * 8 * 7);
}

// spec: none
// Python's pow(b, e, m): moduli of 63 to 257 bits, one bit either side of
// each limb boundary, including leading zero bytes in each operand.
#[test]
fn mod_exp_matches_python_at_limb_boundaries() {
    assert_eq!(
        run_modexp(|label| label.starts_with("boundary-")),
        12 * (3 * 7 + 5)
    );
}

// spec: none
// Python's pow(b, e, m): moduli whose limbs are all ones, or a single top
// and bottom bit, where every carry and the final subtraction are at their
// extremes.
#[test]
fn mod_exp_matches_python_for_extreme_limbs() {
    assert_eq!(
        run_modexp(|label| label.starts_with("extreme-")),
        4 * 3 * 4 * 2
    );
}

/// The limb counts of the "limbs-" vectors: between the boundary cases (up
/// to 5 limbs) and the sizes of the groups (multiples of 8 limbs).
const LIMBS: [usize; 9] = [6, 7, 9, 10, 11, 12, 13, 14, 15];

// spec: none
// Python's pow(b, e, m): moduli of 6, 7 and 9 to 15 limbs of 64 bits, the
// counts that are neither small nor a multiple of 8, where a loop working
// on blocks of limbs has a remainder. For each: random moduli with the
// base random, m-1, all ones and twice as long; the modulus all ones with
// the exponent all ones; the modulus 2^(64n-1)+1; and a modulus with one
// bit in its top limb.
#[test]
fn mod_exp_matches_python_for_6_7_and_9_to_15_limbs() {
    for limbs in LIMBS {
        let prefix = format!("limbs-{limbs}-");
        let plain = format!("limbs-{limbs}");
        assert_eq!(
            run_modexp(|label| label == plain || label.starts_with(&prefix)),
            3 * 4 + 4 * 2 + 3 + 1,
            "{limbs} limbs"
        );
    }
    // The vectors are of the lengths they are said to be, and the all-ones
    // operands are there.
    let mut all_ones = 0;
    for row in rows(include_str!("data/bignum_modexp.txt")) {
        let Some(rest) = row[0].strip_prefix("limbs-") else {
            continue;
        };
        let limbs: usize = rest.split('-').next().unwrap().parse().unwrap();
        let modulus = unhex(row[3]);
        assert_eq!(modulus.len().div_ceil(8), limbs, "{}", row[0]);
        all_ones += usize::from(modulus.iter().all(|b| *b == 0xff))
            + usize::from(unhex(row[1]) == vec![0xff; 8 * limbs])
            + usize::from(unhex(row[2]) == vec![0xff; 8 * limbs]);
    }
    assert!(all_ones >= LIMBS.len() * (8 + 3 + 4 + 3), "{all_ones}");
}

// spec: none
// Python's pow(b, e, m): 2048-bit moduli, the size of group 14.
#[test]
fn mod_exp_matches_python_for_2048_bits() {
    assert_eq!(run_modexp(|label| label.starts_with("size-2048")), 2 + 9);
}

// spec: none
// Python's pow(b, e, m): 4096-bit moduli, the size of group 16.
#[test]
fn mod_exp_matches_python_for_4096_bits() {
    assert_eq!(run_modexp(|label| label.starts_with("size-4096")), 2 + 9);
}

// spec: none
// Python's pow(b, e, m): 8192-bit moduli, the size of group 18.
#[test]
fn mod_exp_matches_python_for_8192_bits() {
    assert_eq!(run_modexp(|label| label.starts_with("size-8192")), 2 + 9);
}

// spec: none
// Our own limit, MAX_OPERAND_BYTES: operands of exactly 2048 bytes work
// (result from Python's pow) and one more byte in any operand is refused.
#[test]
fn mod_exp_works_at_the_limit_and_refuses_beyond() {
    assert_eq!(run_modexp(|label| label.starts_with("limit-")), 2);
    let at = vec![0xffu8; MAX_OPERAND_BYTES];
    let mut over = vec![0u8; MAX_OPERAND_BYTES + 1];
    over[MAX_OPERAND_BYTES] = 3;
    assert!(mod_exp(&at, &[1], &at).is_ok());
    for (base, exponent, modulus) in [
        (&over[..], &[1u8][..], &[7u8][..]),
        (&[2], &over, &[7]),
        (&[2], &[1], &over),
    ] {
        let err = mod_exp(base, exponent, modulus).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
}

// spec: none
// Our own contract: Montgomery arithmetic needs an odd modulus, and a
// modulus of 0 or 1 has no residues to speak of.
#[test]
fn mod_exp_refuses_even_and_tiny_moduli() {
    for modulus in [
        &[][..],
        &[0],
        &[0, 0, 0],
        &[1],
        &[0, 0, 1],
        &[2],
        &[4],
        &[0xff, 0xfe],
        &[1, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    ] {
        let err = mod_exp(&[2], &[3], modulus).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "modulus {modulus:?}");
    }
    assert_eq!(mod_exp(&[2], &[3], &[3]).unwrap(), [2]);
    assert_eq!(mod_exp(&[2], &[3], &[0, 3]).unwrap(), [0, 2]);
}

// spec: none
// Python's %: value mod (prime - 1) for moduli of 1 to 16384 bits, values
// below, at and above the modulus, multiples of it, and leading zero bytes
// in either operand; and primes of 6, 7 and 9 to 15 limbs (random, all
// ones, 2^(64n-1)+1, one bit in the top limb) with values that are random,
// all ones at the prime's length and at twice that, and one below a
// multiple of the modulus.
#[test]
fn reduce_mod_minus_one_matches_python() {
    let mut count = 0;
    for row in rows(include_str!("data/bignum_reduce.txt")) {
        let [label, value, prime, expected] = row[..] else {
            panic!("malformed vector line");
        };
        let prime = unhex(prime);
        let got = reduce_mod_minus_one(&unhex(value), &prime).unwrap();
        assert_eq!(got.len(), prime.len(), "{label}: result length");
        assert_eq!(got, unhex(expected), "{label}: value {value}");
        count += 1;
    }
    assert_eq!(
        count,
        11 * 13 + 10 * 9 + 2 + LIMBS.len() * (2 * 4 + 2 * 3 + 1)
    );
    for limbs in LIMBS {
        let prefix = format!("limbs-{limbs}-");
        let plain = format!("limbs-{limbs}");
        let lengths: Vec<usize> = rows(include_str!("data/bignum_reduce.txt"))
            .filter(|row| row[0] == plain || row[0].starts_with(&prefix))
            .map(|row| unhex(row[2]).len().div_ceil(8))
            .collect();
        assert_eq!(lengths, vec![limbs; 15], "{limbs} limbs");
    }
}

// spec: none
// Our own contract: prime - 1 must be a positive modulus, and operands
// have the limit MAX_OPERAND_BYTES.
#[test]
fn reduce_mod_minus_one_refuses_tiny_primes_and_oversize_operands() {
    for prime in [
        &[][..],
        &[0],
        &[1],
        &[0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        &[0; 20],
    ] {
        let err = reduce_mod_minus_one(&[5], prime).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "prime {prime:?}");
    }
    assert_eq!(reduce_mod_minus_one(&[5], &[2]).unwrap(), [0]);
    let over = vec![1u8; MAX_OPERAND_BYTES + 1];
    assert!(reduce_mod_minus_one(&over, &[7]).is_err());
    assert!(reduce_mod_minus_one(&[7], &over).is_err());
    let at = vec![1u8; MAX_OPERAND_BYTES];
    assert!(reduce_mod_minus_one(&at, &at).is_ok());
}

// spec: none
// Integer order, checked against u128 comparison for magnitudes of
// different lengths and with leading zero bytes.
#[test]
fn ct_less_than_is_integer_order() {
    let values: [u128; 12] = [
        0,
        1,
        2,
        0xff,
        0x100,
        0x101,
        0xffff,
        u64::MAX as u128,
        u64::MAX as u128 + 1,
        u128::MAX - 1,
        u128::MAX,
        0x8000_0000_0000_0000_0000,
    ];
    for a in values {
        for b in values {
            for (pad_a, pad_b) in [(0, 0), (3, 0), (0, 5), (16, 16)] {
                let mut a_bytes = vec![0u8; pad_a];
                a_bytes.extend(a.to_be_bytes().iter().skip_while(|x| **x == 0));
                let mut b_bytes = vec![0u8; pad_b];
                b_bytes.extend(b.to_be_bytes().iter().skip_while(|x| **x == 0));
                assert_eq!(
                    bool::from(ct_less_than(&a_bytes, &b_bytes)),
                    a < b,
                    "{a} < {b}"
                );
            }
        }
    }
    assert!(!bool::from(ct_less_than(&[], &[])));
    assert!(bool::from(ct_less_than(&[], &[1])));
}

// spec: none
// The definition 1 < x < m - 1 on small numbers, by enumeration, and at
// the ends for a multi-limb modulus; a modulus of 0, 1 or 2 has no such x.
#[test]
fn ct_in_open_interval_is_the_definition() {
    for m in 0u16..300 {
        for x in 0u16..310 {
            let expected = 1 < x && u32::from(x) + 1 < u32::from(m);
            let got = ct_in_open_interval(&x.to_be_bytes(), &m.to_be_bytes());
            assert_eq!(bool::from(got), expected, "1 < {x} < {m} - 1");
        }
    }
    let m = [0xffu8; 24];
    let mut m_minus_1 = m;
    m_minus_1[23] = 0xfe;
    let mut m_minus_2 = m;
    m_minus_2[23] = 0xfd;
    let mut m_plus_1 = vec![1u8];
    m_plus_1.extend([0u8; 24]);
    assert!(bool::from(ct_in_open_interval(&m_minus_2, &m)));
    assert!(bool::from(ct_in_open_interval(&[2], &m)));
    for x in [&[][..], &[0], &[1], &m_minus_1, &m, &m_plus_1] {
        assert!(!bool::from(ct_in_open_interval(x, &m)));
    }
}

// spec: none
// Python's a * b % m, (a + b) % m, (a - b) % m, a % m and pow(a, -1, m)
// (or its ValueError where a and m share a factor): moduli from one byte to
// 4096 bits and the 16384-bit limit, operands 0, 1, m-1, m, m+1, longer
// than m, empty and with leading zero bytes; and moduli of 6, 7 and 9 to 15
// limbs (random, all ones, 2^(64n-1)+1, one bit in the top limb) with
// operands that are random, m-1 and all ones. These are the steps of an RSA
// signature with the Chinese remainder theorem and blinding
// (keys::rsa_sha1).
#[test]
fn modular_arithmetic_and_inverse_match_python() {
    let mut count = 0;
    let mut without_inverse = 0;
    for row in rows(include_str!("data/bignum_arith.txt")) {
        let [label, a, b, m, product, sum, difference, reduced, inverse] = row[..] else {
            panic!("malformed vector line");
        };
        let (a, b, m) = (unhex(a), unhex(b), unhex(m));
        let modulus = Modulus::new(&m).unwrap();
        assert_eq!(modulus.mul(&a, &b).unwrap(), unhex(product), "{label}: mul");
        assert_eq!(modulus.mul(&b, &a).unwrap(), unhex(product), "{label}: mul");
        assert_eq!(modulus.add(&a, &b).unwrap(), unhex(sum), "{label}: add");
        assert_eq!(
            modulus.sub(&a, &b).unwrap(),
            unhex(difference),
            "{label}: sub"
        );
        assert_eq!(
            modulus.reduce(&a).unwrap(),
            unhex(reduced),
            "{label}: reduce"
        );
        let got = modulus.invert(&a).unwrap();
        if inverse == "none" {
            assert_eq!(got, None, "{label}: no inverse");
            without_inverse += 1;
        } else {
            assert_eq!(got, Some(unhex(inverse)), "{label}: inverse");
        }
        count += 1;
    }
    assert_eq!(count, 1002 + LIMBS.len() * (2 * 4 * 2 + 5 + 3 + 1));
    for limbs in LIMBS {
        let prefix = format!("limbs-{limbs}-");
        let plain = format!("limbs-{limbs}");
        let lengths: Vec<usize> = rows(include_str!("data/bignum_arith.txt"))
            .filter(|row| row[0] == plain || row[0].starts_with(&prefix))
            .map(|row| unhex(row[3]).len().div_ceil(8))
            .collect();
        assert_eq!(lengths, vec![limbs; 25], "{limbs} limbs");
    }
    assert!(without_inverse > 300, "{without_inverse}");
}

// spec: none
// Our own limit: an operand of more than MAX_OPERAND_BYTES is InvalidInput
// for each of the new functions, and one of exactly that length is taken.
#[test]
fn modular_arithmetic_refuses_operands_beyond_the_limit() {
    let modulus = Modulus::new(&[0xff; 32]).unwrap();
    let at = vec![1u8; MAX_OPERAND_BYTES];
    let over = vec![1u8; MAX_OPERAND_BYTES + 1];
    assert!(modulus.mul(&at, &at).is_ok());
    assert!(modulus.add(&at, &at).is_ok());
    assert!(modulus.sub(&at, &at).is_ok());
    assert!(modulus.reduce(&at).is_ok());
    assert!(modulus.invert(&at).is_ok());
    for result in [
        modulus.mul(&over, &at),
        modulus.mul(&at, &over),
        modulus.add(&over, &at),
        modulus.add(&at, &over),
        modulus.sub(&over, &at),
        modulus.sub(&at, &over),
        modulus.reduce(&over),
    ] {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
    }
    assert_eq!(
        modulus.invert(&over).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}
