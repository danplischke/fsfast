//! The tuner's only source of randomness: a seeded SplitMix64 (PLAN goal
//! 6, decision D-2). Same seed, same stream, on every platform.

const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A seeded SplitMix64 generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuneRng {
    state: u64,
}

impl TuneRng {
    /// A generator that starts from `seed`.
    pub fn new(seed: u64) -> Self {
        TuneRng { state: seed }
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(GAMMA);
        mix(self.state)
    }

    /// A float in `[0, 1)` with 53 random bits.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// An integer in `[0, n)` (`0` when `n == 0`), without modulo bias
    /// worth caring about (multiply-shift).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// A float in `[-frac, +frac]`.
    pub fn jitter(&mut self, frac: f64) -> f64 {
        (self.unit() * 2.0 - 1.0) * frac
    }

    /// An independent generator derived from this one's current state and
    /// `label`; does not advance `self`, so forks are stable under
    /// reordering of other draws.
    pub fn fork(&self, label: u64) -> TuneRng {
        TuneRng::new(mix(self.state ^ mix(label.wrapping_add(GAMMA))))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn same_seed_same_stream() {
        let mut a = TuneRng::new(42);
        let mut b = TuneRng::new(42);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        // The published SplitMix64 reference vector for seed 0.
        assert_eq!(TuneRng::new(0).next_u64(), 0xE220_A839_7B1D_CDAF);
    }

    #[test]
    fn different_seeds_differ() {
        let mut a = TuneRng::new(1);
        let mut b = TuneRng::new(2);
        let xs: Vec<u64> = (0..8).map(|_| a.next_u64()).collect();
        let ys: Vec<u64> = (0..8).map(|_| b.next_u64()).collect();
        assert_ne!(xs, ys);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn unit_in_range_and_jitter_bounds(seed in any::<u64>(), frac in 0.0f64..2.0, n in 0u64..1_000_000) {
            let mut r = TuneRng::new(seed);
            for _ in 0..32 {
                let u = r.unit();
                prop_assert!((0.0..1.0).contains(&u));
                let j = r.jitter(frac);
                prop_assert!((-frac..=frac).contains(&j));
                let b = r.below(n);
                prop_assert!(b < n.max(1));
            }
        }
    }

    #[test]
    fn fork_is_deterministic_and_independent() {
        let mut a = TuneRng::new(7);
        let b = a.clone();
        let mut f1 = a.fork(1);
        let mut f1b = b.fork(1);
        let mut f2 = a.fork(2);
        let x1 = f1.next_u64();
        assert_eq!(x1, f1b.next_u64());
        assert_ne!(x1, f2.next_u64());
        // Forking does not advance the parent.
        assert_eq!(a, b);
        // The fork's stream differs from the parent's.
        assert_ne!(a.next_u64(), x1);
    }
}
