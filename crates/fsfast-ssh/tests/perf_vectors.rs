//! The fast paths of `bignum` and `kex::KeyDeriver` against independent
//! implementations.
//!
//! `perf_vectors.txt` was written by `perf_vectors.py` (Python 3.15.3:
//! `pow(b, e, m)`, `%` and hashlib, fixed seed). Each path that was added
//! for speed has to give what Python gives: the window of every width, the
//! word-sized public base, the comb of a fixed base, the multiplication
//! and squaring kernels at every shape of limb count, the long division of
//! `reduce_mod_minus_one`, and the key derivation from a kept hash state.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as tests/bignum_vectors.rs does).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::ErrorKind;
use fsfast_ssh::bignum::{FixedBase, MAX_OPERAND_BYTES, Modulus, mod_exp, reduce_mod_minus_one};
use fsfast_ssh::kex::{HashAlg, KeyDeriver, KeyUse, MAX_DERIVED_KEY_LEN, derive_key};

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

/// The rows of one kind, without the kind.
fn rows(kind: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
    include_str!("perf_vectors.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.split(' ').collect::<Vec<_>>())
        .filter(move |row| row[0] == kind)
        .map(|row| row[1..].to_vec())
}

/// A `pow` row: label, base, exponent, modulus, expected.
struct PowRow {
    label: &'static str,
    base: Vec<u8>,
    exponent: Vec<u8>,
    modulus: Vec<u8>,
    expected: Vec<u8>,
}

fn pow_rows() -> impl Iterator<Item = PowRow> {
    rows("pow").map(|row| {
        let [label, base, exponent, modulus, expected] = row[..] else {
            panic!("malformed pow line");
        };
        PowRow {
            label,
            base: unhex(base),
            exponent: unhex(exponent),
            modulus: unhex(modulus),
            expected: unhex(expected),
        }
    })
}

/// A deterministic generator for the tests that compare two of our paths
/// (xorshift64*; no claim beyond "different inputs each call").
struct Rng(u64);

impl Rng {
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| {
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
            })
            .collect()
    }
}

// spec: none
// Python's pow(b, e, m). The windowed path (secret base): exponents of 0 to
// 2048 bytes on both sides of every change of window width (1 bit for an
// empty exponent, 2 from 1 byte, 3 from 4, 4 from 13, 5 from 43, 6 from
// 122), each as zero, one, all ones, all ones under a zero top window, and
// random; moduli of 1 to 33 limbs, so that the kernels end in a block of
// eight, a block of four and one to three single limbs.
#[test]
fn the_windowed_power_matches_python_at_every_window_width() {
    let mut widths = std::collections::BTreeSet::new();
    let mut count = 0;
    for row in pow_rows() {
        let modulus = Modulus::new(&row.modulus).unwrap();
        assert_eq!(modulus.len(), row.modulus.len(), "{}", row.label);
        let got = modulus.pow(&row.base, &row.exponent).unwrap();
        assert_eq!(got, row.expected, "{}: Modulus::pow", row.label);
        let got = mod_exp(&row.base, &row.exponent, &row.modulus).unwrap();
        assert_eq!(got, row.expected, "{}: mod_exp", row.label);
        if let Some(width) = row.label.split('/').find_map(|part| part.strip_prefix('w')) {
            widths.insert(width);
        }
        count += 1;
    }
    assert_eq!(
        widths.into_iter().collect::<Vec<_>>(),
        ["1", "2", "3", "4", "5", "6"],
        "a window width has no vector"
    );
    assert!(count > 1200, "only {count} vectors ran");
}

// spec: none
// Python's pow(b, e, m). The public-base path: bases that fit a word go
// bit by bit (empty, 0, 1, 2, 3, 5, 7, 0x80, 0xff, with leading zero
// bytes, and above a modulus of one byte); 0x100 and longer bases fall to
// the windowed path. The same rows as the windowed power, so both paths
// are pinned to the same numbers.
#[test]
fn the_public_base_power_matches_python() {
    let (mut small, mut large) = (0, 0);
    for row in pow_rows() {
        let modulus = Modulus::new(&row.modulus).unwrap();
        let got = modulus.pow_public_base(&row.base, &row.exponent).unwrap();
        assert_eq!(got, row.expected, "{}: base {:02x?}", row.label, row.base);
        if row.base.iter().skip_while(|byte| **byte == 0).count() <= 1 {
            small += 1;
        } else {
            large += 1;
        }
    }
    assert!(small > 700 && large > 300, "{small} small, {large} large");
}

// spec: none
// Python's pow(b, e, m). The comb of a fixed base, a new one for each row
// (so every row builds its tables): exponents of 0 to 256 bytes, which
// need 0 to 16 tables, with the edges on both sides of a table (16, 17
// bytes). Bases are the small generators and numbers as long as the
// modulus.
#[test]
fn the_fixed_base_power_matches_python() {
    let mut tables = std::collections::BTreeSet::new();
    for row in pow_rows() {
        if row.exponent.len() > FixedBase::MAX_EXPONENT_BYTES {
            continue;
        }
        let fixed = FixedBase::new(&row.base, &row.modulus).unwrap();
        let got = fixed.pow(&row.exponent).unwrap();
        assert_eq!(got, row.expected, "{}: base {:02x?}", row.label, row.base);
        assert_eq!(fixed.modulus().len(), row.modulus.len());
        tables.insert(row.exponent.len().div_ceil(16));
    }
    for needed in [0, 1, 2, 3, 4, 8, 16] {
        assert!(tables.contains(&needed), "no vector with {needed} tables");
    }
}

// spec: none
// The fixed-base path against the generic one (which the vectors above pin
// to Python) on random exponents of every length from 0 to 256 bytes, with
// one FixedBase kept for all of them: tables made for one exponent serve
// the next, whether it is longer or shorter. Group 14's prime would do no
// more than these moduli of 5 and 16 limbs: the code never looks at which
// prime it is.
#[test]
fn a_kept_fixed_base_agrees_with_the_generic_power_on_random_exponents() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (limbs, base) in [(5usize, vec![2u8]), (16, vec![5]), (3, vec![0xAB; 24])] {
        let mut modulus = rng.bytes(limbs * 8);
        modulus[0] |= 0x80;
        *modulus.last_mut().unwrap() |= 1;
        let generic = Modulus::new(&modulus).unwrap();
        let fixed = FixedBase::new(&base, &modulus).unwrap();
        // Long first (all tables are built at once), then short, then up
        // again; a second FixedBase grows its tables one length at a time.
        let growing = FixedBase::new(&base, &modulus).unwrap();
        let lengths = [256usize, 1, 0, 64, 17, 16, 255, 33];
        for len in lengths.into_iter().chain((0..=256).step_by(7)) {
            let exponent = rng.bytes(len);
            let expected = generic.pow(&base, &exponent).unwrap();
            assert_eq!(
                fixed.pow(&exponent).unwrap(),
                expected,
                "{limbs} limbs, {len} bytes"
            );
        }
        for len in (0..=256).step_by(5) {
            let exponent = rng.bytes(len);
            let expected = generic.pow(&base, &exponent).unwrap();
            assert_eq!(
                growing.pow(&exponent).unwrap(),
                expected,
                "{limbs} limbs, {len} bytes"
            );
            assert_eq!(
                generic.pow_public_base(&base, &exponent).unwrap(),
                expected,
                "{limbs} limbs, {len} bytes"
            );
        }
    }
}

// spec: none
// Our own limits. FixedBase::MAX_EXPONENT_BYTES (256 bytes, 2048 bits: four
// times the longest exponent a group of RFC 3526 gets): 256 bytes are
// taken, 257 are InvalidInput. Modulus::pow and pow_public_base take a base
// and an exponent of MAX_OPERAND_BYTES (2048) and refuse one byte more; a
// modulus is refused as mod_exp refuses it (even, 1, 0, empty, too long).
#[test]
fn the_limits_of_the_new_entry_points() {
    let modulus = [0xFFu8, 0xFF, 0xFF, 0xFB];
    let fixed = FixedBase::new(&[2], &modulus).unwrap();
    let at = vec![0xFFu8; FixedBase::MAX_EXPONENT_BYTES];
    assert_eq!(FixedBase::MAX_EXPONENT_BYTES, 256);
    assert_eq!(
        fixed.pow(&at).unwrap(),
        mod_exp(&[2], &at, &modulus).unwrap()
    );
    let over = vec![0xFFu8; FixedBase::MAX_EXPONENT_BYTES + 1];
    assert_eq!(
        fixed.pow(&over).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );

    let general = Modulus::new(&modulus).unwrap();
    let at = vec![1u8; MAX_OPERAND_BYTES];
    let over = vec![1u8; MAX_OPERAND_BYTES + 1];
    assert_eq!(
        general.pow(&at, &[3]).unwrap(),
        mod_exp(&at, &[3], &modulus).unwrap()
    );
    assert!(general.pow(&[3], &at).is_ok());
    assert!(general.pow_public_base(&at, &[3]).is_ok());
    assert!(general.pow_public_base(&[3], &at).is_ok());
    for result in [
        general.pow(&over, &[3]),
        general.pow(&[3], &over),
        general.pow_public_base(&over, &[3]),
        general.pow_public_base(&[3], &over),
        FixedBase::new(&over, &modulus).map(|_| Vec::new()),
    ] {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
    }
    assert!(FixedBase::new(&at, &modulus).is_ok());

    for bad in [&[4u8][..], &[1], &[0], &[], &over] {
        assert_eq!(
            Modulus::new(bad).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            FixedBase::new(&[2], bad).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    assert!(Modulus::new(&vec![0xFFu8; MAX_OPERAND_BYTES]).is_ok());
}

// spec: none
// Python's `%`. The long division by words: rows in which the estimate of
// a quotient word is exact, one too large and two too large (Knuth, TAOCP
// 4.3.1, theorem B: never more), rows in which a partial remainder has the
// divisor's top limb (the estimate is then the largest word), operands of
// odd lengths with leading zero bytes, and d and a prime of RSA keys of
// 2048 to 4096 bits and of the largest operand. The generator sorted the
// rows into these cases by running the division on integers.
#[test]
fn the_long_division_matches_python_in_every_case_of_the_estimate() {
    let mut cases = std::collections::BTreeMap::new();
    for row in rows("reduce") {
        let [label, value, prime, expected] = row[..] else {
            panic!("malformed reduce line");
        };
        let prime = unhex(prime);
        let got = reduce_mod_minus_one(&unhex(value), &prime).unwrap();
        assert_eq!(got.len(), prime.len(), "{label}: result length");
        assert_eq!(
            got,
            unhex(expected),
            "{label}: {value} mod ({prime:02x?} - 1)"
        );
        *cases.entry(label).or_insert(0) += 1;
    }
    for case in ["exact", "plus1", "plus2", "equal"] {
        assert_eq!(cases.get(case), Some(&40), "{case}");
    }
    assert!(cases.contains_key("limit") && cases.contains_key("rsa4096"));
}

// spec: RFC4253:7.2:13 RFC4253:7.2:14 RFC4253:7.2:15 RFC4253:7.2:16 RFC4253:7.2:17 RFC4253:7.2:18
// RFC 4253, 7.2, computed with Python's hashlib: K1 = HASH(K || H || X ||
// session_id), K2 = HASH(K || H || K1), K3 = HASH(K || H || K1 || K2), the
// key the first bytes of K1 || K2 || K3 ... KeyDeriver continues every
// hash from one that has absorbed K || H, and derive_key takes that hash
// itself when one digest is enough; both must give what hashing the whole
// input gives, for keys below, at and above one and two digests and at
// the longest key, with a K that ends inside a block and one that spans
// several.
#[test]
fn keys_from_a_kept_hash_state_match_hashlib() {
    let mut count = 0;
    let mut deriver: Option<(Vec<u8>, KeyDeriver)> = None;
    for row in rows("kdf") {
        let [hash, k, h, letter, session, len, expected] = row[..] else {
            panic!("malformed kdf line");
        };
        let hash = match hash {
            "sha1" => HashAlg::Sha1,
            "sha256" => HashAlg::Sha256,
            "sha384" => HashAlg::Sha384,
            "sha512" => HashAlg::Sha512,
            other => panic!("unknown hash {other}"),
        };
        let key_use = match letter {
            "A" => KeyUse::IvClientToServer,
            "B" => KeyUse::IvServerToClient,
            "C" => KeyUse::EncryptionClientToServer,
            "D" => KeyUse::EncryptionServerToClient,
            "E" => KeyUse::IntegrityClientToServer,
            "F" => KeyUse::IntegrityServerToClient,
            other => panic!("unknown letter {other}"),
        };
        let (k, h, session) = (unhex(k), unhex(h), unhex(session));
        let len: usize = len.parse().unwrap();
        let expected = unhex(expected);
        // One KeyDeriver for all the keys of a K and H, as a key exchange
        // uses it: a key must not depend on the keys derived before it.
        let id = [k.as_slice(), h.as_slice()].concat();
        if deriver.as_ref().is_none_or(|(kept, _)| *kept != id) {
            deriver = Some((id, KeyDeriver::new(hash, &k, &h)));
        }
        let kept = &deriver.as_ref().unwrap().1;
        let got = kept.derive(key_use, &session, len).unwrap();
        assert_eq!(got.as_bytes(), expected, "KeyDeriver, {letter}, {len}");
        let got = derive_key(hash, &k, &h, key_use, &session, len).unwrap();
        assert_eq!(got.as_bytes(), expected, "derive_key, {letter}, {len}");
        count += 1;
    }
    assert_eq!(count, 192);
}

// spec: none
// Our own limit, as derive_key has it: a derived key has 1 to
// MAX_DERIVED_KEY_LEN (256) bytes.
#[test]
fn a_key_deriver_refuses_lengths_outside_the_limit() {
    let deriver = KeyDeriver::new(HashAlg::Sha256, &[0, 0, 0, 1, 1], b"h");
    let derive = |len| deriver.derive(KeyUse::IvClientToServer, b"s", len);
    assert_eq!(derive(1).unwrap().len(), 1);
    assert_eq!(
        derive(MAX_DERIVED_KEY_LEN).unwrap().len(),
        MAX_DERIVED_KEY_LEN
    );
    for len in [0, MAX_DERIVED_KEY_LEN + 1] {
        assert_eq!(derive(len).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
    // The state is secret: Debug shows no byte of it.
    assert!(!format!("{deriver:?}").contains("01"));
}
