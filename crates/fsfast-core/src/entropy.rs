//! The entropy seam: randomness used by fsfast's own code (retry jitter,
//! unique names and ids, nonces).
//!
//! Determinism contract (docs/dst/contract.md): production code does not
//! draw from `fastrand`'s global generator, `rand::rng()`, `getrandom`,
//! `aws_lc_rs::rand`, or a `RandomState` hasher used as a random source. It
//! uses this module, which a simulator can replace per world with a seeded
//! source.
//!
//! Production defaults:
//! * [`u64`], [`u64_in`], [`fill`]: fastrand's thread-local generator (not
//!   cryptographic; exactly what the engine's jitter used before this seam).
//! * [`fill_secure`]: the operating system's CSPRNG through `getrandom`.
//!
//! Under simulation every function, [`fill_secure`] included, draws from the
//! installed [`EntropySource`]: cryptographic randomness is then *not*
//! cryptographic, by design (docs/DST_PLAN.md section 4.3).
//!
//! Cost: without the `sim` feature each function inlines to the fastrand or
//! getrandom call. With the feature, one thread-local read first; no
//! allocation and no lock.

use std::ops::RangeBounds;

/// A uniformly random `u64`.
#[inline]
pub fn u64() -> u64 {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        return s.next_u64();
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    fastrand::u64(..)
}

/// A uniformly random `u64` in `range`.
///
/// # Panics
/// If `range` is empty (like `fastrand::u64`).
#[inline]
pub fn u64_in(range: impl RangeBounds<u64>) -> u64 {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        return sim_impl::map_into(s.next_u64(), range);
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    fastrand::u64(range)
}

/// Fill `buf` with random bytes (not cryptographically secure; use
/// [`fill_secure`] for keys, nonces and challenges).
#[inline]
pub fn fill(buf: &mut [u8]) {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        s.fill_bytes(buf);
        return;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    fastrand::fill(buf)
}

/// Fill `buf` from the operating system's cryptographically secure random
/// number generator (or the simulator's seeded source when one is
/// installed). Fails only if the OS source fails.
pub fn fill_secure(buf: &mut [u8]) -> crate::Result<()> {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        s.fill_bytes(buf);
        return Ok(());
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    getrandom::fill(buf).map_err(|e| {
        crate::Error::new(
            crate::ErrorKind::Other,
            format!("operating system random source failed: {e}"),
        )
    })
}

#[cfg(feature = "sim")]
pub use sim_impl::{EntropySource, SeededEntropy, install_source};

#[cfg(feature = "sim")]
mod slot {
    crate::sim::hook_slot!(super::EntropySource);
}

/// Whether a simulator installed this seam's hook on the current thread
/// (`sim::in_world`).
#[cfg(feature = "sim")]
pub(crate) fn sim_installed() -> bool {
    slot::current().is_some()
}

#[cfg(feature = "sim")]
mod sim_impl {
    use std::ops::{Bound, RangeBounds};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::sim::HookGuard;

    /// A simulated random source (feature `sim`). Implementations are
    /// shared by the threads of one world, hence `&self` and `Sync`.
    pub trait EntropySource: Send + Sync + 'static {
        /// The next value of the stream.
        fn next_u64(&self) -> u64;

        /// Fill `buf` from the stream (default: 8 bytes per
        /// [`next_u64`](Self::next_u64), little-endian).
        fn fill_bytes(&self, buf: &mut [u8]) {
            for chunk in buf.chunks_mut(8) {
                let v = self.next_u64().to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
        }
    }

    /// Make the entropy functions draw from `source` on this thread until
    /// the guard is dropped.
    pub fn install_source(source: Arc<dyn EntropySource>) -> HookGuard {
        super::slot::install_slot(Some(source))
    }

    /// Map a uniform `u64` into `range` (multiply-shift; the bias of at most
    /// `span / 2^64` is irrelevant for simulation).
    pub(super) fn map_into(x: u64, range: impl RangeBounds<u64>) -> u64 {
        let lo = match range.start_bound() {
            Bound::Included(&v) => v,
            Bound::Excluded(&v) => v.checked_add(1).expect("empty range"),
            Bound::Unbounded => 0,
        };
        let hi = match range.end_bound() {
            Bound::Included(&v) => v,
            Bound::Excluded(&v) => v.checked_sub(1).expect("empty range"),
            Bound::Unbounded => u64::MAX,
        };
        assert!(lo <= hi, "empty range");
        match (hi - lo).checked_add(1) {
            None => x, // the full range
            Some(span) => lo + ((u128::from(x) * u128::from(span)) >> 64) as u64,
        }
    }

    /// A small seeded generator (SplitMix64) that counts its draws: enough
    /// for unit tests and as a simulator's per-world stream.
    #[derive(Debug)]
    pub struct SeededEntropy {
        state: AtomicU64,
        draws: AtomicU64,
    }

    impl SeededEntropy {
        /// A stream determined by `seed`.
        pub fn new(seed: u64) -> Self {
            SeededEntropy {
                state: AtomicU64::new(seed),
                draws: AtomicU64::new(0),
            }
        }

        /// How many values were drawn so far (folded into a world's trace
        /// hash, docs/DST_PLAN.md section 4.7).
        pub fn draws(&self) -> u64 {
            self.draws.load(Ordering::Relaxed)
        }
    }

    impl EntropySource for SeededEntropy {
        fn next_u64(&self) -> u64 {
            const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
            self.draws.fetch_add(1, Ordering::Relaxed);
            let mut z = self
                .state
                .fetch_add(GAMMA, Ordering::Relaxed)
                .wrapping_add(GAMMA);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_defaults_produce_values_in_range() {
        for _ in 0..1000 {
            let v = u64_in(10..=20);
            assert!((10..=20).contains(&v));
            assert_eq!(u64_in(5..=5), 5);
        }
        let mut a = [0u8; 64];
        fill(&mut a);
        let mut b = [0u8; 64];
        fill_secure(&mut b).unwrap();
        // 2^-512 chance of a false failure each.
        assert_ne!(a, [0u8; 64]);
        assert_ne!(b, [0u8; 64]);
        assert_ne!(u64(), u64());
    }

    #[test]
    #[should_panic(expected = "empty")]
    fn empty_range_panics_like_fastrand() {
        #[allow(clippy::reversed_empty_ranges)]
        let _ = u64_in(5..5);
    }

    #[cfg(feature = "sim")]
    #[test]
    fn installed_source_is_used_and_reproducible() {
        use std::sync::Arc;
        let draw = |seed| {
            let src = Arc::new(SeededEntropy::new(seed));
            let _g = install_source(src.clone());
            let mut buf = [0u8; 13];
            fill(&mut buf);
            let mut sec = [0u8; 5];
            fill_secure(&mut sec).unwrap();
            let v = (u64(), u64_in(100..200), u64_in(..), buf, sec);
            assert!((100..200).contains(&v.1));
            // 2 for the 13 bytes, 1 for the 5, then 3 values.
            assert_eq!(src.draws(), 6);
            v
        };
        assert_eq!(draw(7), draw(7));
        assert_ne!(draw(7), draw(8));
    }

    #[cfg(feature = "sim")]
    #[test]
    fn range_mapping_covers_the_bounds() {
        use super::sim_impl::map_into;
        assert_eq!(map_into(0, 3..=9), 3);
        assert_eq!(map_into(u64::MAX, 3..=9), 9);
        assert_eq!(map_into(u64::MAX, 3..10), 9);
        assert_eq!(map_into(12345, ..), 12345);
        assert_eq!(map_into(u64::MAX, 0..=u64::MAX - 1), u64::MAX - 1);
    }
}
