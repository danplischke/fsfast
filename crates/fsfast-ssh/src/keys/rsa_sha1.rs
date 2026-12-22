//! `ssh-rsa` signatures: RSASSA-PKCS1-v1_5 with SHA-1 (RFC 4253, section
//! 6.6; RFC 8017, section 8.2).
//!
//! **SHA-1 is weak**: collisions cost about 2^63 operations and chosen-prefix
//! collisions have been computed, which is why RFC 8332 replaced this
//! algorithm with `rsa-sha2-256` and `rsa-sha2-512` and OpenSSH disabled it
//! in 8.8. It is here for servers that accept an RSA key in no other way
//! (OpenSSH before 7.2, some appliances), and nothing uses it unless the
//! caller asks for it by name ([`super::PrivateKey::sign_ssh_rsa_sha1`];
//! the client's `allow_ssh_rsa_sha1`).
//!
//! # Why this is our own code
//!
//! aws-lc-rs signs PKCS#1 v1.5 with SHA-256, SHA-384 and SHA-512 only, has
//! no raw RSA private operation, and its PKCS#1 decryption removes the
//! padding of an encryption block (type 2), so it cannot be made to produce
//! a signature block (type 1). The private operation is therefore done on
//! [`crate::bignum`].
//!
//! # What is secret and what is public
//!
//! * Public: the modulus `n`, the public exponent `e`, the message, its
//!   encoding `EM` and the finished signature; every length.
//! * Secret: the primes `p` and `q`, the exponents `dP` and `dQ`, the
//!   coefficient `qInv`, the blinding factor and everything computed from
//!   them before the signature is checked. They are in buffers that are
//!   wiped on drop and exist only for the length of one signature: the key
//!   stays inside aws-lc, which exports it for the call.
//!
//! # The private operation
//!
//! RFC 8017, section 5.2.1, step 2.b (the Chinese remainder theorem), with
//! two additions:
//!
//! * **Blinding.** The message representative is multiplied by `r^e` for a
//!   fresh random `r`, and the result by `1/r`, so the numbers that go
//!   through the two exponentiations are unknown to anyone who chose the
//!   message. The signature is the same with every `r`.
//! * **A check before release.** The result is raised to `e` and compared
//!   with `EM` (RSAVP1, section 5.2.2). A miscalculation in one of the two
//!   halves (a hardware fault, a damaged key) would otherwise give a
//!   "signature" from which `n` can be factored (the Bellcore attack); it
//!   is refused instead and its bytes are wiped.
//!
//! Timing: [`Modulus::pow`], [`Modulus::mul`], [`Modulus::invert`] and the
//! rest take time that depends on the lengths of their operands only, and
//! setting up a [`Modulus`] for a prime reveals its length in bits, which
//! is half that of `n`. This is argued from the source of `bignum` (see
//! its documentation for what that rests on); it has not been measured.

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::rsa::KeyPair;
use sha1::{Digest, Sha1};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::der;
use crate::bignum::Modulus;
use crate::{Error, ErrorKind, Result};

/// The DER of `DigestInfo` for SHA-1 up to the hash value (RFC 8017,
/// section 9.2, note 1): `30 21 30 09 06 05 2b 0e 03 02 1a 05 00 04 14 ||
/// H`.
const SHA1_DIGEST_INFO: [u8; 15] = [
    0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
];

/// The length of a SHA-1 hash value.
const SHA1_LEN: usize = 20;

/// `tLen` of RFC 8017, section 9.2, for SHA-1: 35.
const T_LEN: usize = SHA1_DIGEST_INFO.len() + SHA1_LEN;

/// Random bytes beyond the length of the modulus from which the blinding
/// factor is reduced: with 64 bits more, the factor is uniform below `n`
/// to within 2^-64.
const BLINDING_EXTRA_BYTES: usize = 8;

fn failed() -> Error {
    Error::new(ErrorKind::Crypto, "signing failed")
}

/// What a signature needs of an RSA private key: the second form of RFC
/// 8017, section 3.2, a quintuple `(p, q, dP, dQ, qInv)`, with the public
/// key. All but `n` and `e` are secret and wiped on drop.
pub(super) struct Components {
    n: Vec<u8>,
    e: Vec<u8>,
    p: Zeroizing<Vec<u8>>,
    q: Zeroizing<Vec<u8>>,
    dp: Zeroizing<Vec<u8>>,
    dq: Zeroizing<Vec<u8>>,
    qinv: Zeroizing<Vec<u8>>,
}

impl Components {
    /// Takes the numbers out of a key that aws-lc holds and has checked
    /// (RFC 5208, section 5, around RFC 8017, appendix A.1.2). The copy
    /// aws-lc hands out is wiped when it is dropped at the end of this
    /// function.
    pub(super) fn from_key_pair(pair: &KeyPair) -> Result<Self> {
        let exported: Pkcs8V1Der<'static> = pair.as_der().map_err(|_| failed())?;
        Self::from_pkcs8(exported.as_ref())
    }

    fn from_pkcs8(input: &[u8]) -> Result<Self> {
        let mut outer = der::Reader::new(input);
        let mut info = outer.sequence()?;
        info.small()?;
        info.sequence()?;
        let mut private = der::Reader::new(info.octet_string()?);
        let mut key = private.sequence()?;
        if key.small()? != 0 {
            return Err(failed());
        }
        let n = key.unsigned()?.to_vec();
        let e = key.unsigned()?.to_vec();
        // d: not used; the Chinese remainder form needs less arithmetic.
        key.unsigned()?;
        let mut secret =
            || -> Result<Zeroizing<Vec<u8>>> { Ok(Zeroizing::new(key.unsigned()?.to_vec())) };
        Ok(Self {
            n,
            e,
            p: secret()?,
            q: secret()?,
            dp: secret()?,
            dq: secret()?,
            qinv: secret()?,
        })
    }
}

/// EMSA-PKCS1-v1_5-ENCODE with SHA-1 (RFC 8017, section 9.2): `0x00 ||
/// 0x01 || PS || 0x00 || T`, `em_len` bytes. Everything here is public.
pub(super) fn emsa_pkcs1_v1_5_sha1(message: &[u8], em_len: usize) -> Result<Vec<u8>> {
    // Step 3: "If emLen < tLen + 11, output 'intended encoded message
    // length too short'"; section 8.2.1 turns that into "RSA modulus too
    // short".
    let ps_len = em_len
        .checked_sub(T_LEN + 3)
        .filter(|ps_len| *ps_len >= 8)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "RSA modulus too short for a PKCS#1 v1.5 signature with SHA-1",
            )
        })?;
    // Step 1. SHA-1's own limit of 2^61 - 1 bytes ("message too long")
    // cannot be reached by a slice in memory.
    let hash = Sha1::digest(message);
    let mut em = Vec::with_capacity(em_len);
    em.extend_from_slice(&[0x00, 0x01]);
    em.resize(2 + ps_len, 0xff);
    em.push(0x00);
    em.extend_from_slice(&SHA1_DIGEST_INFO);
    em.extend_from_slice(&hash);
    Ok(em)
}

/// RSASSA-PKCS1-V1_5-SIGN with SHA-1 (RFC 8017, section 8.2.1): the
/// signature `S`, as long as the modulus.
pub(super) fn sign(key: &Components, message: &[u8]) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    sign_with(key, message, &mut |bytes| {
        rng.fill(bytes).map_err(|_| failed())
    })
}

/// [`sign`] with the source of the blinding factor's bytes given.
fn sign_with(
    key: &Components,
    message: &[u8],
    random: &mut dyn FnMut(&mut [u8]) -> Result<()>,
) -> Result<Vec<u8>> {
    // A number of a damaged key that cannot be a modulus is refused by
    // `Modulus::new`; say only that signing failed.
    let modulus = |number: &[u8]| Modulus::new(number).map_err(|_| failed());
    let n = modulus(&key.n)?;
    // Step 1: EM of k bytes, k the length of the modulus. Step 2.a, OS2IP:
    // the bytes are the big-endian integer m, which `bignum` takes as it
    // is. EM starts with a zero byte, so m < n (RSASP1, step 1).
    let em = emsa_pkcs1_v1_5_sha1(message, n.len())?;

    // Blinding: r uniform below n, m' = m * r^e.
    let mut seed = Zeroizing::new(vec![0u8; n.len() + BLINDING_EXTRA_BYTES]);
    random(&mut seed)?;
    let r = Zeroizing::new(n.reduce(&seed)?);
    // No inverse: r is zero or shares a prime with n, which random bytes
    // do with a probability near 2^-1000.
    let r_inverse = Zeroizing::new(n.invert(&r)?.ok_or_else(failed)?);
    let blinded = Zeroizing::new(n.mul(&em, &n.pow(&r, &key.e).map(Zeroizing::new)?)?);

    // RSASP1, step 2.b: s_1 = m^dP mod p, s_2 = m^dQ mod q,
    // h = (s_1 - s_2) * qInv mod p, s = s_2 + q * h.
    let p = modulus(&key.p)?;
    let q = modulus(&key.q)?;
    let s1 = Zeroizing::new(p.pow(&blinded, &key.dp)?);
    let s2 = Zeroizing::new(q.pow(&blinded, &key.dq)?);
    let difference = Zeroizing::new(p.sub(&s1, &s2)?);
    let h = Zeroizing::new(p.mul(&difference, &key.qinv)?);
    // q * h < q * p = n and the sum is below n too, so taking both modulo
    // n changes nothing.
    let product = Zeroizing::new(n.mul(&key.q, &h)?);
    let s_blinded = Zeroizing::new(n.add(&s2, &product)?);

    // Unblind: (m * r^e)^d = m^d * r. Step 2.c, I2OSP: `bignum` returns k
    // bytes.
    let s = Zeroizing::new(n.mul(&s_blinded, &r_inverse)?);

    // The check before release: RSAVP1, m = s^e mod n, must give EM back.
    let check = Zeroizing::new(n.pow(&s, &key.e)?);
    if !bool::from(check.ct_eq(&em)) {
        return Err(Error::new(
            ErrorKind::Crypto,
            "the RSA signature failed its check and was not released",
        ));
    }
    Ok(s.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{PrivateKey, Signer};

    const MESSAGE: &[u8] = include_bytes!("../../tests/data/keys/message.txt");

    fn components(file: &[u8]) -> Components {
        let key = PrivateKey::from_bytes(file, None).unwrap();
        let Signer::Rsa(pair) = &key.signer else {
            panic!("not an RSA key");
        };
        Components::from_key_pair(pair).unwrap()
    }

    fn pem_rsa_2048() -> Components {
        components(include_bytes!("../../tests/data/keys/pem_rsa_2048"))
    }

    /// A source of "random" bytes that repeats `byte`.
    fn constant(byte: u8) -> impl FnMut(&mut [u8]) -> Result<()> {
        move |bytes| {
            bytes.fill(byte);
            Ok(())
        }
    }

    // spec: RFC8017:9.2:3 RFC8017:9.2:4 RFC8017:9.2:6 RFC8017:9.2:7 RFC8017:9.2:8 RFC8017:9.2:10 RFC8017:9.2:12 RFC8017:9.2:13 RFC8017:9.2:15 RFC8017:9.2:16 RFC8017:5.2.1:2
    // RFC 8017, 9.2 "EMSA-PKCS1-v1_5": EM = 0x00 || 0x01 || PS || 0x00 || T
    // with PS of emLen - tLen - 3 bytes 0xff and, for SHA-1, T = 30 21 30
    // 09 06 05 2b 0e 03 02 1a 05 00 04 14 || H. The hash of "abc" is the
    // vector of FIPS 180 (a9993e36...), written out here.
    #[test]
    fn the_encoding_is_the_one_of_the_specification() {
        let h = [
            0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
            0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
        ];
        for em_len in [46usize, 47, 128, 256, 512] {
            let em = emsa_pkcs1_v1_5_sha1(b"abc", em_len).unwrap();
            assert_eq!(em.len(), em_len);
            let mut expected = vec![0x00, 0x01];
            expected.extend(std::iter::repeat_n(0xff, em_len - 35 - 3));
            expected.push(0x00);
            expected.extend_from_slice(&[
                0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
                0x14,
            ]);
            expected.extend_from_slice(&h);
            assert_eq!(em, expected, "{em_len}");
        }
    }

    // spec: RFC8017:9.2:2 RFC8017:9.2:8 RFC8017:9.2:9 RFC8017:9.2:11 RFC8017:8.2.1:3
    // RFC 8017, 9.2, step 3: "If emLen < tLen + 11, output 'intended
    // encoded message length too short'"; tLen is 35 for SHA-1, so 46 is
    // the shortest encoding (PS of 8 bytes) and 45 is refused. 8.2.1 calls
    // that "RSA modulus too short".
    #[test]
    fn an_encoding_shorter_than_46_bytes_is_refused() {
        assert_eq!(T_LEN, 35);
        let em = emsa_pkcs1_v1_5_sha1(b"abc", 46).unwrap();
        assert_eq!(em.iter().filter(|b| **b == 0xff).count(), 8);
        for em_len in [0usize, 1, 37, 38, 45] {
            let err = emsa_pkcs1_v1_5_sha1(b"abc", em_len).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{em_len}");
            assert!(err.message().contains("modulus too short"));
        }
    }

    // spec: none
    // Our own addition to RFC 8017, 5.2.1 (blinding): the signature does
    // not depend on the blinding factor. Three different factors, and the
    // system's random one, give the bytes `openssl dgst -sha1 -sign` wrote.
    #[test]
    fn blinding_does_not_change_the_signature() {
        let key = pem_rsa_2048();
        let expected = include_bytes!("../../tests/data/keys/pem_rsa_2048.ssh-rsa.sig");
        for byte in [0x01, 0x5a, 0xff] {
            let s = sign_with(&key, MESSAGE, &mut constant(byte)).unwrap();
            assert_eq!(s, expected, "blinding bytes {byte:#x}");
        }
        assert_eq!(sign(&key, MESSAGE).unwrap(), expected);
        // The source is asked once, for the length of the modulus and 8
        // bytes more.
        let mut asked = Vec::new();
        sign_with(&key, MESSAGE, &mut |bytes| {
            asked.push(bytes.len());
            bytes.fill(7);
            Ok(())
        })
        .unwrap();
        assert_eq!(asked, [256 + BLINDING_EXTRA_BYTES]);
    }

    // spec: none
    // Our own rule: a blinding factor without an inverse (zero here) and a
    // random source that fails end the signature with an error.
    #[test]
    fn an_unusable_blinding_factor_is_an_error() {
        let key = pem_rsa_2048();
        let err = sign_with(&key, MESSAGE, &mut constant(0)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Crypto);
        let err = sign_with(&key, MESSAGE, &mut |_| Err(failed())).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Crypto);
    }

    // spec: RFC8017:5.2.2:1 RFC8017:5.2.1:5 RFC8017:5.2.1:7 RFC8017:5.2.1:9
    // RFC 8017, 5.2.2 "RSAVP1": m = s^e mod n, used as the check before a
    // signature is released (the defence against the Bellcore fault
    // attack: a wrong half of the Chinese remainder computation gives a
    // value s' with gcd(s'^e - m, n) = p or q). One flipped bit in each
    // of dP, dQ, qInv, p and q in turn: no bytes come out, only the
    // error. With the right numbers the same call signs.
    #[test]
    fn a_damaged_private_number_is_caught_before_the_signature_is_released() {
        let flip = |number: &mut Zeroizing<Vec<u8>>| number[10] ^= 0x04;
        type Field = fn(&mut Components) -> &mut Zeroizing<Vec<u8>>;
        let damage: [(&str, Field); 5] = [
            ("dP", |k| &mut k.dp),
            ("dQ", |k| &mut k.dq),
            ("qInv", |k| &mut k.qinv),
            ("p", |k| &mut k.p),
            ("q", |k| &mut k.q),
        ];
        for (name, field) in damage {
            let mut key = pem_rsa_2048();
            flip(field(&mut key));
            let err = sign_with(&key, MESSAGE, &mut constant(0x33)).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Crypto, "{name}");
            assert!(
                err.message()
                    .contains("failed its check and was not released"),
                "{name}: {}",
                err.message()
            );
        }
        assert!(sign_with(&pem_rsa_2048(), MESSAGE, &mut constant(0x33)).is_ok());
        // A number that cannot be a modulus at all (an even "prime").
        let mut key = pem_rsa_2048();
        *key.p.last_mut().unwrap() &= 0xfe;
        let err = sign_with(&key, MESSAGE, &mut constant(0x33)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Crypto);
        assert_eq!(err.message(), "signing failed");
    }

    // spec: RFC8017:3.2:1 RFC8017:3.2:2 RFC8017:3.2:3 RFC8017:3.2:4 RFC8017:3.2:5 RFC8017:3.2:6 RFC8017:3.2:7 RFC8017:3.2:8 RFC8017:3.2:9 RFC8017:3.2:10 RFC8017:5.2.1:1
    // RFC 8017, 3.2 "RSA Private Key", the second representation: the
    // numbers aws-lc exports for a key satisfy what the section states,
    // checked with our own arithmetic: n = p * q, e * dP = 1 (mod p-1),
    // e * dQ = 1 (mod q-1) (shown as x^(e*dP) = x mod p for a base x),
    // q * qInv = 1 (mod p). For PKCS#1, PKCS#8 and OpenSSH key files of
    // 2048, 3072 and 4096 bits.
    #[test]
    fn the_exported_numbers_are_the_quintuple_of_the_specification() {
        for file in [
            &include_bytes!("../../tests/data/keys/pem_rsa_2048")[..],
            include_bytes!("../../tests/data/keys/openssl_pkcs8_rsa_2048"),
            include_bytes!("../../tests/data/keys/openssh_rsa_3072"),
            include_bytes!("../../tests/data/keys/openssh_rsa_4096"),
        ] {
            let key = components(file);
            let n = Modulus::new(&key.n).unwrap();
            let p = Modulus::new(&key.p).unwrap();
            let q = Modulus::new(&key.q).unwrap();
            // n = p * q: p * q mod n is zero, and p, q are below n and
            // above 1.
            assert!(n.mul(&key.p, &key.q).unwrap().iter().all(|b| *b == 0));
            assert_eq!(key.p.len() + key.q.len(), key.n.len());
            let one_mod = |m: &Modulus| {
                let mut one = vec![0u8; m.len()];
                *one.last_mut().unwrap() = 1;
                one
            };
            assert_eq!(p.mul(&key.q, &key.qinv).unwrap(), one_mod(&p));
            let x = [0x02u8, 0x03, 0x05, 0x07];
            for (m, d) in [(&p, &key.dp), (&q, &key.dq)] {
                let up = m.pow(&x, &key.e).unwrap();
                assert_eq!(m.pow(&up, d).unwrap(), m.reduce(&x).unwrap());
            }
        }
    }
}
