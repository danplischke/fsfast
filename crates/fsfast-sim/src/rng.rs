//! Seeded random streams.
//!
//! One world seed is expanded into independent named streams (workload,
//! schedule, latency, faults, data, the fsfast entropy seam, the dependency
//! entropy behind the interposer, swarm configuration). Independence matters
//! for shrinking: removing an operation changes the workload draws only, not
//! the fault or latency draws of the remaining operations
//! (docs/DST_PLAN.md section 4.1).
//!
//! Streams are SplitMix64 generators whose state is an atomic, so one stream
//! can be shared by hooks that must be `Send + Sync` (spawn hook, poll
//! gates, blocking hook). A world runs on one thread, so the order of draws,
//! and therefore every value, is deterministic.

use std::sync::atomic::{AtomicU64, Ordering};

const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// The SplitMix64 output function.
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// FNV-1a over `bytes`, starting from `h` (use [`FNV_OFFSET`] to start).
pub fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// FNV-1a offset basis.
pub const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// Derive the seed of a named sub-stream from a parent seed.
pub fn derive(seed: u64, name: &str) -> u64 {
    mix64(fnv1a(FNV_OFFSET ^ mix64(seed), name.as_bytes()))
}

/// A seeded random stream that counts its draws.
#[derive(Debug)]
pub struct SimRng {
    state: AtomicU64,
    draws: AtomicU64,
}

impl SimRng {
    /// A stream determined by `seed`.
    pub fn new(seed: u64) -> Self {
        SimRng {
            state: AtomicU64::new(seed),
            draws: AtomicU64::new(0),
        }
    }

    /// The next value.
    pub fn next_u64(&self) -> u64 {
        self.draws.fetch_add(1, Ordering::Relaxed);
        mix64(
            self.state
                .fetch_add(GAMMA, Ordering::Relaxed)
                .wrapping_add(GAMMA),
        )
    }

    /// A value in `0..n` (`0` when `n == 0`).
    pub fn below(&self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// A value in `lo..=hi`.
    pub fn range(&self, lo: u64, hi: u64) -> u64 {
        assert!(lo <= hi, "empty range");
        lo + self.below(hi - lo + 1)
    }

    /// `true` with probability `p` (0.0..=1.0).
    pub fn chance(&self, p: f64) -> bool {
        if p <= 0.0 {
            return false;
        }
        if p >= 1.0 {
            return true;
        }
        // 53 random bits as a fraction in [0, 1).
        ((self.next_u64() >> 11) as f64 / (1u64 << 53) as f64) < p
    }

    /// One element of `items` (panics when empty).
    pub fn pick<'a, T>(&self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }

    /// Index chosen with the given weights (all zero: index 0).
    pub fn weighted(&self, weights: &[u32]) -> usize {
        let total: u64 = weights.iter().map(|w| u64::from(*w)).sum();
        if total == 0 {
            return 0;
        }
        let mut x = self.below(total);
        for (i, w) in weights.iter().enumerate() {
            let w = u64::from(*w);
            if x < w {
                return i;
            }
            x -= w;
        }
        weights.len() - 1
    }

    /// Fill `buf` with random bytes.
    pub fn fill(&self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let v = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }

    /// `n` random bytes.
    pub fn bytes(&self, n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        self.fill(&mut v);
        v
    }

    /// How many values were drawn.
    pub fn draws(&self) -> u64 {
        self.draws.load(Ordering::Relaxed)
    }

    /// A new independent stream seeded from this one (one draw).
    pub fn fork(&self) -> SimRng {
        SimRng::new(mix64(self.next_u64() ^ 0x5eed))
    }
}

/// The named streams of one world.
#[derive(Debug)]
pub struct Streams {
    /// Operation generation (each client forks its own stream from it).
    pub workload: SimRng,
    /// Poll perturbation, blocking-job ordering, cancellation points.
    pub schedule: SimRng,
    /// Network and peer latency.
    pub latency: SimRng,
    /// Fault injection.
    pub faults: SimRng,
    /// Payload bytes.
    pub data: SimRng,
    /// Swarm configuration (drawn once at world start).
    pub swarm: SimRng,
}

impl Streams {
    /// Expand `seed` into the streams.
    pub fn new(seed: u64) -> Self {
        Streams {
            workload: SimRng::new(derive(seed, "workload")),
            schedule: SimRng::new(derive(seed, "schedule")),
            latency: SimRng::new(derive(seed, "latency")),
            faults: SimRng::new(derive(seed, "faults")),
            data: SimRng::new(derive(seed, "data")),
            swarm: SimRng::new(derive(seed, "swarm")),
        }
    }

    /// `(name, draws)` per stream, folded into the trace hash at the end of
    /// a run (docs/DST_PLAN.md section 4.7).
    pub fn draw_counts(&self) -> [(&'static str, u64); 6] {
        [
            ("workload", self.workload.draws()),
            ("schedule", self.schedule.draws()),
            ("latency", self.latency.draws()),
            ("faults", self.faults.draws()),
            ("data", self.data.draws()),
            ("swarm", self.swarm.draws()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_are_reproducible_and_independent() {
        let a = Streams::new(1);
        let b = Streams::new(1);
        assert_eq!(a.workload.next_u64(), b.workload.next_u64());
        assert_ne!(a.workload.next_u64(), a.faults.next_u64());
        // Drawing from one stream does not move another.
        let c = Streams::new(1);
        for _ in 0..10 {
            c.workload.next_u64();
        }
        assert_eq!(c.faults.next_u64(), Streams::new(1).faults.next_u64());
        assert_ne!(
            Streams::new(1).data.next_u64(),
            Streams::new(2).data.next_u64()
        );
    }

    #[test]
    fn helpers_stay_in_bounds() {
        let r = SimRng::new(9);
        for _ in 0..1000 {
            assert!(r.below(7) < 7);
            let v = r.range(3, 5);
            assert!((3..=5).contains(&v));
            assert!(r.weighted(&[0, 5, 0, 1]) % 2 == 1);
        }
        assert!(!r.chance(0.0));
        assert!(r.chance(1.0));
        assert_eq!(r.bytes(13).len(), 13);
    }
}
