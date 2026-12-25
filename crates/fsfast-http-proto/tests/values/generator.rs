//! A deterministic generator for the property tests: every failure names
//! the seed that produced it.

/// xorshift64*.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A number below `n`.
    pub fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 16) % n as u64) as usize
    }

    pub fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    /// `len` octets, each one of `from`.
    pub fn octets(&mut self, from: &[u8], len: usize) -> Vec<u8> {
        (0..len).map(|_| from[self.below(from.len())]).collect()
    }
}

/// RFC 9110, 5.6.2, written out: the 15 symbols, the digits, the letters.
pub fn tchars() -> Vec<u8> {
    let mut v = b"!#$%&'*+-.^_`|~".to_vec();
    v.extend(b'0'..=b'9');
    v.extend(b'A'..=b'Z');
    v.extend(b'a'..=b'z');
    v
}
