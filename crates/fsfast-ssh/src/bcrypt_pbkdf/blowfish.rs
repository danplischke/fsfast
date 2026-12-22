//! Blowfish, as far as `bcrypt_pbkdf` needs it: the key schedule (plain and
//! salted, the latter is bcrypt's "expensive key setup") and encryption of
//! one block. There is no decryption and no mode of operation: nothing here
//! is used as a cipher for data.
//!
//! Everything in a [`Blowfish`] is secret once a key went in: the P-array
//! and the S-boxes are functions of the key. The S-box lookups of the round
//! function index a table with bytes that depend on the key; that is the
//! algorithm (see the module documentation of `bcrypt_pbkdf`).

use zeroize::Zeroize;

use super::pi::{INITIAL_P, INITIAL_S};

/// Words in the P-array: 16 rounds plus two for the output whitening.
const P_WORDS: usize = 18;

/// A Blowfish key schedule. Wiped on drop.
pub(super) struct Blowfish {
    /// Secret after keying.
    p: [u32; P_WORDS],
    /// Secret after keying.
    s: [[u32; 256]; 4],
}

impl Drop for Blowfish {
    fn drop(&mut self) {
        self.p.zeroize();
        self.s.zeroize();
    }
}

/// The 18 words that a key contributes to the P-array: the key's bytes,
/// repeated as often as needed, read as big-endian words
/// (`Blowfish_stream2word` over a cyclic key). Secret if the key is. An empty
/// key gives zeros (the C code would read out of bounds; our callers never
/// pass one).
pub(super) fn key_words(key: &[u8]) -> [u32; P_WORDS] {
    let mut stream = key.iter().copied().cycle();
    let mut words = [0u32; P_WORDS];
    for word in &mut words {
        *word = next_word(&mut stream);
    }
    words
}

/// The next four bytes of a byte stream as a big-endian word; a stream that
/// ends reads as zeros.
#[inline]
fn next_word(stream: &mut impl Iterator<Item = u8>) -> u32 {
    let mut word = 0u32;
    for _ in 0..4 {
        word = (word << 8) | u32::from(stream.next().unwrap_or(0));
    }
    word
}

/// One S-box lookup. A byte cannot be out of range for 256 entries, so the
/// fallback is never taken and the compiler drops the check; written with
/// `get` because production code of this crate does not index. Measured
/// against the same code with `sbox[usize::from(index)]` (Apple M1 Max,
/// release with thin LTO, 16 rounds and 48 bytes, 30 interleaved runs): 118 ms
/// at best with `get`, 119 ms with indexing, that is no difference.
#[inline(always)]
fn lookup(sbox: &[u32; 256], index: u8) -> u32 {
    sbox.get(usize::from(index)).copied().unwrap_or(0)
}

impl Blowfish {
    /// The initial state: the digits of pi, no key yet
    /// (`Blowfish_initstate`).
    pub(super) fn new() -> Self {
        Self {
            p: INITIAL_P,
            s: INITIAL_S,
        }
    }

    /// The round function F.
    #[inline(always)]
    fn f(&self, x: u32) -> u32 {
        let [a, b, c, d] = x.to_be_bytes();
        let [s0, s1, s2, s3] = &self.s;
        (lookup(s0, a).wrapping_add(lookup(s1, b)) ^ lookup(s2, c)).wrapping_add(lookup(s3, d))
    }

    /// Encrypts one block given as two words (`Blowfish_encipher`).
    #[inline]
    pub(super) fn encipher(&self, left: u32, right: u32) -> (u32, u32) {
        let [first, rounds @ .., last] = &self.p;
        let mut l = left ^ first;
        let mut r = right;
        // 16 rounds, two per step; `rounds` has 16 entries, so no remainder.
        for [even, odd] in rounds.as_chunks::<2>().0 {
            r ^= self.f(l) ^ even;
            l ^= self.f(r) ^ odd;
        }
        (r ^ last, l)
    }

    /// XORs the key's words into the P-array: the first half of both key
    /// schedules.
    #[inline]
    fn mix_key(&mut self, key: &[u32; P_WORDS]) {
        for (p, k) in self.p.iter_mut().zip(key) {
            *p ^= k;
        }
    }

    /// Replaces the P-array and the S-boxes, two words at a time, by
    /// successive encryptions; `feed` is XORed into the block before each
    /// encryption (zeros for the plain key schedule, the salt stream for the
    /// salted one). Each encryption uses the state as modified so far, which
    /// is why this cannot iterate over the tables it writes.
    #[inline(always)]
    fn regenerate(&mut self, mut feed: impl FnMut() -> (u32, u32)) {
        let (mut l, mut r) = (0u32, 0u32);
        for i in 0..P_WORDS / 2 {
            let (fl, fr) = feed();
            (l, r) = self.encipher(l ^ fl, r ^ fr);
            if let Some([a, b]) = self.p.get_mut(2 * i..2 * i + 2) {
                *a = l;
                *b = r;
            }
        }
        for sbox in 0..4 {
            for i in 0..128 {
                let (fl, fr) = feed();
                (l, r) = self.encipher(l ^ fl, r ^ fr);
                if let Some([a, b]) = self
                    .s
                    .get_mut(sbox)
                    .and_then(|s| s.get_mut(2 * i..2 * i + 2))
                {
                    *a = l;
                    *b = r;
                }
            }
        }
    }

    /// The plain key schedule on the current state
    /// (`Blowfish_expand0state`); `key` comes from [`key_words`].
    pub(super) fn expand_key(&mut self, key: &[u32; P_WORDS]) {
        self.mix_key(key);
        self.regenerate(|| (0, 0));
    }

    /// The salted key schedule (`Blowfish_expandstate`): as
    /// [`Self::expand_key`], and the bytes of `salt`, repeated as often as
    /// needed, are XORed into each block before it is encrypted. An empty
    /// salt reads as zeros.
    pub(super) fn expand_key_salted(&mut self, salt: &[u8], key: &[u32; P_WORDS]) {
        self.mix_key(key);
        let mut stream = salt.iter().copied().cycle();
        self.regenerate(|| {
            let l = next_word(&mut stream);
            let r = next_word(&mut stream);
            (l, r)
        });
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2), "odd hex length: {s}");
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Standard Blowfish (`blf_key` then `blf_ecb_encrypt` of one block).
    fn ecb_encrypt(key: &[u8], block: &[u8]) -> Vec<u8> {
        let mut state = Blowfish::new();
        state.expand_key(&key_words(key));
        let l = u32::from_be_bytes(block[..4].try_into().unwrap());
        let r = u32::from_be_bytes(block[4..8].try_into().unwrap());
        let (l, r) = state.encipher(l, r);
        [l.to_be_bytes(), r.to_be_bytes()].concat()
    }

    // spec: none
    // Schneier's paper defines the initial subkeys as the hexadecimal digits
    // of pi's fraction. The digest is of the 1042 words as big-endian bytes,
    // P-array first, computed without our table by an arbitrary-precision
    // library:
    //   python -c "from mpmath import mp; import hashlib; n=32*1042;
    //     mp.prec=n+64; print(hashlib.sha256(int(mp.floor((mp.pi-3)*2**n))
    //     .to_bytes(n//8,'big')).hexdigest())"
    // (mpmath 1.4.1). The same digest comes out of the constants of OpenSSH
    // 10.0p2's openbsd-compat/blowfish.c read in the order P, S.
    #[test]
    fn initial_tables_are_the_digits_of_pi() {
        let mut hasher = Sha256::new();
        for word in INITIAL_P.iter().chain(INITIAL_S.iter().flatten()) {
            hasher.update(word.to_be_bytes());
        }
        assert_eq!(
            hasher.finalize().as_slice(),
            hex("b5643208907b11b20e499a42187dc921f9579d28dadfccbe69a5ce232a55952f")
        );
        assert_eq!(INITIAL_P[0], 0x243f_6a88, "pi = 3.243f6a88...");
    }

    // spec: none
    // Eric Young's Blowfish test vectors, "ecb test data (taken from the DES
    // validation tests)", all 34, as published by Bruce Schneier:
    // https://www.schneier.com/wp-content/uploads/2015/12/vectors-2.txt
    #[test]
    fn eric_young_ecb_vectors() {
        // key bytes, clear bytes, cipher bytes
        const VECTORS: &[(&str, &str, &str)] = &[
            ("0000000000000000", "0000000000000000", "4EF997456198DD78"),
            ("FFFFFFFFFFFFFFFF", "FFFFFFFFFFFFFFFF", "51866FD5B85ECB8A"),
            ("3000000000000000", "1000000000000001", "7D856F9A613063F2"),
            ("1111111111111111", "1111111111111111", "2466DD878B963C9D"),
            ("0123456789ABCDEF", "1111111111111111", "61F9C3802281B096"),
            ("1111111111111111", "0123456789ABCDEF", "7D0CC630AFDA1EC7"),
            ("0000000000000000", "0000000000000000", "4EF997456198DD78"),
            ("FEDCBA9876543210", "0123456789ABCDEF", "0ACEAB0FC6A0A28D"),
            ("7CA110454A1A6E57", "01A1D6D039776742", "59C68245EB05282B"),
            ("0131D9619DC1376E", "5CD54CA83DEF57DA", "B1B8CC0B250F09A0"),
            ("07A1133E4A0B2686", "0248D43806F67172", "1730E5778BEA1DA4"),
            ("3849674C2602319E", "51454B582DDF440A", "A25E7856CF2651EB"),
            ("04B915BA43FEB5B6", "42FD443059577FA2", "353882B109CE8F1A"),
            ("0113B970FD34F2CE", "059B5E0851CF143A", "48F4D0884C379918"),
            ("0170F175468FB5E6", "0756D8E0774761D2", "432193B78951FC98"),
            ("43297FAD38E373FE", "762514B829BF486A", "13F04154D69D1AE5"),
            ("07A7137045DA2A16", "3BDD119049372802", "2EEDDA93FFD39C79"),
            ("04689104C2FD3B2F", "26955F6835AF609A", "D887E0393C2DA6E3"),
            ("37D06BB516CB7546", "164D5E404F275232", "5F99D04F5B163969"),
            ("1F08260D1AC2465E", "6B056E18759F5CCA", "4A057A3B24D3977B"),
            ("584023641ABA6176", "004BD6EF09176062", "452031C1E4FADA8E"),
            ("025816164629B007", "480D39006EE762F2", "7555AE39F59B87BD"),
            ("49793EBC79B3258F", "437540C8698F3CFA", "53C55F9CB49FC019"),
            ("4FB05E1515AB73A7", "072D43A077075292", "7A8E7BFA937E89A3"),
            ("49E95D6D4CA229BF", "02FE55778117F12A", "CF9C5D7A4986ADB5"),
            ("018310DC409B26D6", "1D9D5C5018F728C2", "D1ABB290658BC778"),
            ("1C587F1C13924FEF", "305532286D6F295A", "55CB3774D13EF201"),
            ("0101010101010101", "0123456789ABCDEF", "FA34EC4847B268B2"),
            ("1F1F1F1F0E0E0E0E", "0123456789ABCDEF", "A790795108EA3CAE"),
            ("E0FEE0FEF1FEF1FE", "0123456789ABCDEF", "C39E072D9FAC631D"),
            ("0000000000000000", "FFFFFFFFFFFFFFFF", "014933E0CDAFF6E4"),
            ("FFFFFFFFFFFFFFFF", "0000000000000000", "F21E9A77B71C49BC"),
            ("0123456789ABCDEF", "0000000000000000", "245946885754369A"),
            ("FEDCBA9876543210", "FFFFFFFFFFFFFFFF", "6B5C5A9C5D9E0A5A"),
        ];
        assert_eq!(VECTORS.len(), 34);
        for (key, clear, cipher) in VECTORS {
            assert_eq!(
                ecb_encrypt(&hex(key), &hex(clear)),
                hex(cipher),
                "key {key} clear {clear}"
            );
        }
    }

    // spec: none
    // Eric Young's "set_key test data" from the same file: one block,
    // FEDCBA9876543210, under the first 1 to 24 bytes of one key. This is
    // what exercises the cyclic reading of a key whose length is not a
    // multiple of four.
    #[test]
    fn eric_young_set_key_vectors() {
        let key = hex("F0E1D2C3B4A5968778695A4B3C2D1E0F0011223344556677");
        let block = hex("FEDCBA9876543210");
        const CIPHER: [&str; 24] = [
            "F9AD597C49DB005E",
            "E91D21C1D961A6D6",
            "E9C2B70A1BC65CF3",
            "BE1E639408640F05",
            "B39E44481BDB1E6E",
            "9457AA83B1928C0D",
            "8BB77032F960629D",
            "E87A244E2CC85E82",
            "15750E7A4F4EC577",
            "122BA70B3AB64AE0",
            "3A833C9AFFC537F6",
            "9409DA87A90F6BF2",
            "884F80625060B8B4",
            "1F85031C19E11968",
            "79D9373A714CA34F",
            "93142887EE3BE15C",
            "03429E838CE2D14B",
            "A4299E27469FF67B",
            "AFD5AED1C1BC96A8",
            "10851C0E3858DA9F",
            "E6F51ED79B9DB21F",
            "64A6E14AFD36B46F",
            "80C7D7D45A5479AD",
            "05044B62FA52D080",
        ];
        for (len, cipher) in (1..=24).zip(CIPHER) {
            assert_eq!(
                ecb_encrypt(&key[..len], &block),
                hex(cipher),
                "key length {len}"
            );
        }
    }

    // spec: none
    // OpenBSD's blowfish.c: Blowfish_expandstate with an all-zero salt XORs
    // nothing, so it must give the state of Blowfish_expand0state. Pins that
    // the salted schedule differs from the plain one only by the salt.
    #[test]
    fn a_zero_salt_is_the_plain_key_schedule() {
        let key = key_words(b"some key");
        let mut plain = Blowfish::new();
        plain.expand_key(&key);
        let mut salted = Blowfish::new();
        salted.expand_key_salted(&[0u8; 16], &key);
        assert_eq!(plain.p, salted.p);
        assert_eq!(plain.s, salted.s);
        let mut other = Blowfish::new();
        other.expand_key_salted(&[1u8; 16], &key);
        assert_ne!(plain.p, other.p);
    }
}
