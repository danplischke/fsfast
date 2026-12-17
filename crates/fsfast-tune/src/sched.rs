//! The scheduler's timescales and probe tokens (PLAN §4.9 "Timescales and
//! ownership"): time epochs, size epochs, and the single probe token that
//! rotates over the size knobs so that at most one is being probed at any
//! time. Pure: explicit [`Micros`] and [`TuneRng`].

use super::observe::Micros;
use super::rng::TuneRng;

/// Shortest time epoch.
pub const MIN_TIME_EPOCH: Micros = Micros(100_000);
/// A size epoch lasts at least this long ...
pub const SIZE_EPOCH_MIN: Micros = Micros(2_000_000);
/// ... and sees at least this many backlogged samples.
pub const SIZE_EPOCH_SAMPLES: u32 = 32;

/// The time epoch: `max(2 x min RTT, 100 ms)`; 100 ms until an RTT floor is
/// known.
pub fn time_epoch_len(min_rtt: Option<Micros>) -> Micros {
    let two = min_rtt.map_or(0, |m| m.0.saturating_mul(2));
    Micros(two.max(MIN_TIME_EPOCH.0))
}

/// The size-epoch clock: ready after [`SIZE_EPOCH_MIN`] and
/// [`SIZE_EPOCH_SAMPLES`] backlogged samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeEpoch {
    start: Micros,
    samples: u32,
}

impl SizeEpoch {
    /// A size epoch starting at `start`.
    pub fn new(start: Micros) -> Self {
        SizeEpoch { start, samples: 0 }
    }

    /// One backlogged (not app-limited) sample arrived.
    pub fn note_backlogged(&mut self) {
        self.samples = self.samples.saturating_add(1);
    }

    /// Backlogged samples so far.
    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// Whether the epoch can close at `now`.
    pub fn ready(&self, now: Micros) -> bool {
        now.saturating_sub(self.start) >= SIZE_EPOCH_MIN && self.samples >= SIZE_EPOCH_SAMPLES
    }

    /// Start the next epoch at `now`.
    pub fn restart(&mut self, now: Micros) {
        *self = SizeEpoch::new(now);
    }
}

/// The probe token: exactly one size knob holds it per size epoch,
/// round-robin from a seeded start (so tuners that start together do not
/// all probe the same knob first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeTokens {
    n: usize,
    start: usize,
}

impl ProbeTokens {
    /// Tokens over `n_knobs` knobs; the first holder is drawn from `rng`.
    pub fn new(n_knobs: usize, rng: &mut TuneRng) -> Self {
        let start = if n_knobs == 0 {
            0
        } else {
            usize::try_from(rng.below(n_knobs as u64)).unwrap_or(0)
        };
        ProbeTokens { n: n_knobs, start }
    }

    /// The knob index that holds the token in size epoch `size_epoch_index`:
    /// exactly one, round-robin, and `None` while `blocked` (a control
    /// round, a freeze or a fallback) or when there are no knobs.
    pub fn holder(&self, size_epoch_index: u64, blocked: bool) -> Option<usize> {
        if blocked || self.n == 0 {
            return None;
        }
        let n = self.n as u64;
        let i = (self.start as u64 + size_epoch_index % n) % n;
        usize::try_from(i).ok()
    }

    /// The seeded first holder.
    pub fn start(&self) -> usize {
        self.start
    }
}

/// A seeded offset in `[0, period)` for probe-cycle phases and the first
/// regret round.
pub fn seeded_phase(rng: &mut TuneRng, period: u64) -> u64 {
    rng.below(period)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn time_epoch_is_max_of_two_rtt_and_100ms() {
        assert_eq!(time_epoch_len(None), Micros(100_000));
        assert_eq!(time_epoch_len(Some(Micros(10_000))), Micros(100_000));
        assert_eq!(time_epoch_len(Some(Micros(50_000))), Micros(100_000));
        assert_eq!(time_epoch_len(Some(Micros(50_001))), Micros(100_002));
        assert_eq!(time_epoch_len(Some(Micros(300_000))), Micros(600_000));
        assert_eq!(
            time_epoch_len(Some(Micros(u64::MAX))),
            Micros(u64::MAX),
            "saturates"
        );
    }

    #[test]
    fn size_epoch_needs_two_seconds_and_32_backlogged_samples() {
        let mut e = SizeEpoch::new(Micros(1_000_000));
        // Time alone is not enough.
        assert!(!e.ready(Micros(10_000_000)));
        for _ in 0..31 {
            e.note_backlogged();
        }
        assert!(!e.ready(Micros(10_000_000)), "31 samples");
        e.note_backlogged();
        assert_eq!(e.samples(), 32);
        // 32 samples but only 1.999999 s.
        assert!(!e.ready(Micros(2_999_999)));
        assert!(e.ready(Micros(3_000_000)));
        e.restart(Micros(3_000_000));
        assert_eq!(e.samples(), 0);
        assert!(!e.ready(Micros(100_000_000)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn exactly_one_token_holder_per_size_epoch(
            seed in any::<u64>(),
            n in 1usize..16,
            first in 0u64..1_000_000,
        ) {
            let mut rng = TuneRng::new(seed);
            let t = ProbeTokens::new(n, &mut rng);
            prop_assert!(t.start() < n);
            let mut counts = vec![0u32; n];
            for idx in first..first + 10 * n as u64 {
                let h = t.holder(idx, false);
                prop_assert!(h.is_some_and(|h| h < n));
                // Round-robin: the next epoch's holder is the next knob.
                let next = t.holder(idx + 1, false).unwrap();
                prop_assert_eq!(next, (h.unwrap() + 1) % n);
                counts[h.unwrap()] += 1;
            }
            // Every knob held the token equally often over whole rounds.
            prop_assert!(counts.iter().all(|&c| c == 10));
        }
    }

    #[test]
    fn token_start_is_seeded() {
        let start = |seed: u64| ProbeTokens::new(1000, &mut TuneRng::new(seed)).start();
        assert_eq!(start(7), start(7));
        let starts: std::collections::BTreeSet<usize> = (0..32).map(start).collect();
        assert!(
            starts.len() > 8,
            "seeds spread the first holder: {starts:?}"
        );
        assert_ne!(start(1), start(2));
    }

    #[test]
    fn no_holder_while_blocked() {
        let t = ProbeTokens::new(3, &mut TuneRng::new(1));
        for idx in 0..20 {
            assert_eq!(t.holder(idx, true), None);
            assert!(t.holder(idx, false).is_some());
        }
        let none = ProbeTokens::new(0, &mut TuneRng::new(1));
        assert_eq!(none.holder(5, false), None);
    }

    #[test]
    fn seeded_phase_is_in_range_and_deterministic() {
        for seed in 0..64 {
            let p = seeded_phase(&mut TuneRng::new(seed), 300_000_000);
            assert!(p < 300_000_000);
            assert_eq!(p, seeded_phase(&mut TuneRng::new(seed), 300_000_000));
        }
        assert_eq!(seeded_phase(&mut TuneRng::new(1), 0), 0);
    }
}
