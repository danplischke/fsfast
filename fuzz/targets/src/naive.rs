//! Big integers the slow, plain way, for oracles only: schoolbook
//! multiplication, long division (Knuth, TAOCP volume 2, 4.3.1,
//! algorithm D) and left-to-right square-and-multiply.
//!
//! `fsfast_ssh::bignum` computes with Montgomery multiplication in
//! constant time; this file shares neither code nor method with it, so
//! that "K is f^x mod p" compares two computations and not one with
//! itself. Nothing here is constant time, and nothing here may be used
//! outside an oracle.

/// Little-endian 32-bit limbs without leading zero limbs.
type Limbs = Vec<u32>;

fn from_be(bytes: &[u8]) -> Limbs {
    let mut out: Limbs = bytes
        .rchunks(4)
        .map(|chunk| chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)))
        .collect();
    trim(&mut out);
    out
}

/// Big-endian bytes, exactly `len` of them (the value must fit).
fn to_be(limbs: &[u32], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for (i, byte) in out.iter_mut().rev().enumerate() {
        let limb = limbs.get(i / 4).copied().unwrap_or(0);
        *byte = (limb >> (8 * (i % 4))) as u8;
    }
    let bits = match limbs.iter().rposition(|l| *l != 0) {
        Some(top) => (top + 1) * 32 - limbs[top].leading_zeros() as usize,
        None => 0,
    };
    assert!(bits <= len * 8, "the value does not fit {len} bytes");
    out
}

fn trim(limbs: &mut Limbs) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

fn mul(a: &[u32], b: &[u32]) -> Limbs {
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, y) in b.iter().enumerate() {
            let t = u64::from(*x) * u64::from(*y) + u64::from(out[i + j]) + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        out[i + b.len()] = carry as u32;
    }
    trim(&mut out);
    out
}

fn shl(limbs: &[u32], bits: u32, len: usize) -> Limbs {
    let mut out = vec![0u32; len];
    for (i, limb) in limbs.iter().enumerate() {
        let wide = u64::from(*limb) << bits;
        out[i] |= wide as u32;
        if (wide >> 32) != 0 {
            out[i + 1] |= (wide >> 32) as u32;
        }
    }
    out
}

/// `u mod v`, `v` not zero.
fn rem(u: &[u32], v: &[u32]) -> Limbs {
    let n = v.len();
    assert!(n > 0, "division by zero");
    if n == 1 {
        let d = u64::from(v[0]);
        let r = u
            .iter()
            .rev()
            .fold(0u64, |r, limb| (r << 32 | u64::from(*limb)) % d);
        let mut out = vec![r as u32];
        trim(&mut out);
        return out;
    }
    if u.len() < n {
        return u.to_vec();
    }
    // D1: normalise, so that the divisor's top limb has its top bit set.
    let shift = v[n - 1].leading_zeros();
    let v = shl(v, shift, n);
    let mut u = shl(u, shift, u.len() + 1);
    let m = u.len() - 1 - n;
    const BASE: u64 = 1 << 32;
    for j in (0..=m).rev() {
        // D3: estimate the quotient digit from the top two limbs, and
        // correct it with the third.
        let top = u64::from(u[j + n]) << 32 | u64::from(u[j + n - 1]);
        let mut qhat = top / u64::from(v[n - 1]);
        let mut rhat = top % u64::from(v[n - 1]);
        while qhat >= BASE || qhat * u64::from(v[n - 2]) > (rhat << 32 | u64::from(u[j + n - 2])) {
            qhat -= 1;
            rhat += u64::from(v[n - 1]);
            if rhat >= BASE {
                break;
            }
        }
        // D4: multiply and subtract.
        let mut carry = 0u64;
        let mut borrow = 0i64;
        for i in 0..n {
            let p = qhat * u64::from(v[i]) + carry;
            carry = p >> 32;
            let t = i64::from(u[i + j]) - borrow - (p & 0xffff_ffff) as i64;
            u[i + j] = t as u32;
            borrow = i64::from(t < 0);
        }
        let t = i64::from(u[j + n]) - borrow - carry as i64;
        u[j + n] = t as u32;
        // D6: the estimate was one too large (rare): add the divisor back.
        if t < 0 {
            let mut carry = 0u64;
            for i in 0..n {
                let s = u64::from(u[i + j]) + u64::from(v[i]) + carry;
                u[i + j] = s as u32;
                carry = s >> 32;
            }
            u[j + n] = u[j + n].wrapping_add(carry as u32);
        }
    }
    // D8: undo the normalisation.
    let mut out = vec![0u32; n];
    for i in 0..n {
        let wide = (u64::from(u[i + 1]) << 32 | u64::from(u[i])) >> shift;
        out[i] = wide as u32;
    }
    trim(&mut out);
    out
}

/// `base^exponent mod modulus`, all big-endian; the result has the
/// modulus's length. The modulus must not be zero.
pub fn mod_exp(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Vec<u8> {
    let m = from_be(modulus);
    let base = rem(&from_be(base), &m);
    let mut acc: Limbs = rem(&[1], &m);
    for byte in exponent {
        for bit in (0..8).rev() {
            acc = rem(&mul(&acc, &acc), &m);
            if byte >> bit & 1 == 1 {
                acc = rem(&mul(&acc, &base), &m);
            }
        }
    }
    to_be(&acc, modulus.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `b^e mod m` in `u128`, for moduli below 2^64.
    fn small(b: u64, e: u64, m: u64) -> u64 {
        let m = u128::from(m);
        let mut acc = 1 % m;
        let mut base = u128::from(b) % m;
        let mut e = e;
        while e > 0 {
            if e & 1 == 1 {
                acc = acc * base % m;
            }
            base = base * base % m;
            e >>= 1;
        }
        acc as u64
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    // The oracle's own arithmetic against the machine's: products and
    // remainders of up to 128 bits, and powers modulo numbers of up to 64
    // bits.
    #[test]
    fn agrees_with_machine_arithmetic() {
        let mut state = 0x9e37_79b9_7f4a_7c15;
        for round in 0..4000 {
            let a = xorshift(&mut state) >> (round % 40);
            let b = xorshift(&mut state) >> (round % 23);
            let m = (xorshift(&mut state) >> (round % 61)) | 1;
            let product = u128::from(a) * u128::from(b);
            assert_eq!(
                to_be(
                    &mul(&from_be(&a.to_be_bytes()), &from_be(&b.to_be_bytes())),
                    16
                ),
                product.to_be_bytes()
            );
            let wide = product ^ u128::from(xorshift(&mut state)) << 64;
            assert_eq!(
                to_be(
                    &rem(&from_be(&wide.to_be_bytes()), &from_be(&m.to_be_bytes())),
                    8
                ),
                ((wide % u128::from(m)) as u64).to_be_bytes(),
                "{wide} mod {m}"
            );
            assert_eq!(
                mod_exp(&a.to_be_bytes(), &b.to_be_bytes(), &m.to_be_bytes()),
                small(a, b, m).to_be_bytes(),
                "{a}^{b} mod {m}"
            );
        }
    }

    // Division where the quotient estimate must be corrected and added
    // back (Knuth's step D6): divisors with a top limb of 0x80000000 and
    // dividends of all ones, checked by multiplying back in `u128`.
    #[test]
    fn long_division_at_its_hard_cases() {
        for (u, v) in [
            (u128::MAX, 0x8000_0000_0000_0001u128),
            (u128::MAX, 0x8000_0000_ffff_ffff),
            (
                0x7fff_ffff_8000_0000_0000_0000_0000_0000,
                0x8000_0000_0000_0001,
            ),
            (0x8000_0000_0000_0000_0000_0003, 0x2_0000_0000_0000_0003),
            (u128::MAX - 1, 0xffff_ffff_ffff_ffff_ffff),
            (5, 0xffff_ffff_ffff_ffff_ffff),
        ] {
            assert_eq!(
                to_be(
                    &rem(&from_be(&u.to_be_bytes()), &from_be(&v.to_be_bytes())),
                    16
                ),
                (u % v).to_be_bytes(),
                "{u:#x} mod {v:#x}"
            );
        }
    }

    // A value with a published answer: Fermat's little theorem for the
    // prime 2^127 - 1, and 2^(2^k) by squaring.
    #[test]
    fn known_powers() {
        let p = (u128::MAX >> 1).to_be_bytes();
        let exponent = ((u128::MAX >> 1) - 1).to_be_bytes();
        let mut one = [0u8; 16];
        one[15] = 1;
        for base in [2u8, 3, 0xfe] {
            assert_eq!(mod_exp(&[base], &exponent, &p), one);
        }
        // 2^200 mod 2^127 - 1 = 2^73.
        let mut expected = [0u8; 16];
        expected[15 - 9] = 2;
        assert_eq!(mod_exp(&[2], &[200], &p), expected);
    }
}
