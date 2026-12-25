//! The entropy seam: randomness used by fsfast's own code (retry jitter,
//! unique names and ids, nonces).
//!
//! Determinism contract (docs/dst/contract.md): production code does not
//! draw from `fastrand`'s or `rand`'s global generator, `getrandom`,
//! `aws_lc_rs::rand`, or a `RandomState` hasher used as a random source. It
//! uses this module, which a simulator can replace per world with a seeded
//! source.
//!
//! Production defaults:
//! * [`u64`], [`u64_in`], [`fill`]: one [`Rng`] per thread, seeded from the
//!   operating system on the thread's first draw. Not cryptographic: for
//!   jitter, tuning seeds and unique names.
//! * [`fill_secure`]: the operating system's CSPRNG through `getrandom`.
//!
//! Under simulation every function, [`fill_secure`] included, draws from the
//! installed [`EntropySource`]: cryptographic randomness is then *not*
//! cryptographic, by design (docs/DST_PLAN.md section 4.3).
//!
//! A forked child inherits the generator of the thread that called `fork`, so
//! that thread would go on with the numbers its parent and the parent's other
//! children draw too: whoever forks calls [`forget_after_fork`] in the child
//! (the Python extension does). Threads the child starts seed themselves
//! afresh. The OS source of [`fill_secure`] is not affected.
//!
//! Cost: without the `sim` feature each function inlines to the generator's
//! step (a multiplication, on a thread-local word) or the getrandom call.
//! With the feature, one thread-local read first; no allocation and no lock.

use std::cell::Cell;
use std::ops::{Bound, RangeBounds};

/// A small seeded generator: the same seed gives the same values on every
/// platform and in every release, which is what benchmark data needs.
///
/// **Not for secrets**: one output reveals the whole sequence. Keys, nonces,
/// salts and challenges come from [`fill_secure`].
///
/// The algorithm is Wang Yi's `wyrand`, from the final version (4.2) of
/// [wyhash](https://github.com/wangyi-fudan/wyhash): a 64-bit counter whose
/// steps are mixed by one 64x64 to 128-bit multiplication. The `fastrand`
/// crate, which this replaces, uses the same one, so seeds keep their
/// meaning; it is the oracle of this module's tests.
#[derive(Debug)]
pub struct Rng(u64);

impl Rng {
    /// The generator whose sequence is determined by `seed`.
    pub const fn with_seed(seed: u64) -> Self {
        Rng(seed)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        // The first two of wyhash's default secret, `_wyp`.
        const P0: u64 = 0x2d35_8dcc_aa6c_78a5;
        const P1: u64 = 0x8bb8_4b93_962e_acc9;
        self.0 = self.0.wrapping_add(P0);
        let t = u128::from(self.0) * u128::from(self.0 ^ P1);
        (t as u64) ^ (t >> 64) as u64
    }

    /// A uniformly random `u64` in `range`, without bias.
    ///
    /// # Panics
    /// If `range` is empty.
    #[inline]
    pub fn u64(&mut self, range: impl RangeBounds<u64>) -> u64 {
        let (low, high) = inclusive(range);
        match (high - low).checked_add(1) {
            None => self.next_u64(), // the full range
            Some(n) => low + self.below(n),
        }
    }

    /// A uniformly random value in `0..n`, for `n > 0`.
    ///
    /// Lemire's method (<https://lemire.me/blog/2016/06/30/fast-random-shuffling/>;
    /// `wy2u0k` in wyhash.h is the same without the rejection): the high half of `x * n` is the value, and the `2^64 mod n`
    /// lowest low halves are drawn again, which leaves every value the same
    /// number of `x`. The division happens only when a rejection is possible.
    #[inline]
    fn below(&mut self, n: u64) -> u64 {
        let mut t = u128::from(self.next_u64()) * u128::from(n);
        if (t as u64) < n {
            let reject = n.wrapping_neg() % n;
            while (t as u64) < reject {
                t = u128::from(self.next_u64()) * u128::from(n);
            }
        }
        (t >> 64) as u64
    }

    /// Fill `buf` with random bytes, eight per step (little-endian).
    #[inline]
    pub fn fill(&mut self, buf: &mut [u8]) {
        let (words, rest) = buf.as_chunks_mut::<8>();
        for word in words {
            *word = self.next_u64().to_le_bytes();
        }
        if !rest.is_empty() {
            let last = self.next_u64().to_le_bytes();
            for (to, from) in rest.iter_mut().zip(last) {
                *to = from;
            }
        }
    }
}

/// The first and last value of `range`; panics if there is none.
#[inline]
fn inclusive(range: impl RangeBounds<u64>) -> (u64, u64) {
    let low = match range.start_bound() {
        Bound::Included(&v) => Some(v),
        Bound::Excluded(&v) => v.checked_add(1),
        Bound::Unbounded => Some(0),
    };
    let high = match range.end_bound() {
        Bound::Included(&v) => Some(v),
        Bound::Excluded(&v) => v.checked_sub(1),
        Bound::Unbounded => Some(u64::MAX),
    };
    match (low, high) {
        (Some(low), Some(high)) if low <= high => (low, high),
        _ => empty_range(range.start_bound(), range.end_bound()),
    }
}

#[cold]
#[inline(never)]
fn empty_range(start: Bound<&u64>, end: Bound<&u64>) -> ! {
    panic!("empty range: {start:?}..{end:?}")
}

thread_local! {
    /// The state of this thread's [`Rng`].
    // `None` until the first draw, and again in a forked child.
    static STATE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Run `f` on this thread's generator.
#[inline]
fn with_thread_rng<R>(f: impl FnOnce(&mut Rng) -> R) -> R {
    STATE.with(|state| {
        let mut rng = Rng(state.get().unwrap_or_else(|| thread_seed(getrandom_seed())));
        let out = f(&mut rng);
        state.set(Some(rng.0));
        out
    })
}

/// In a forked child, on the thread that called `fork`: seed this thread's
/// generator again before its next number, which would otherwise be one its
/// parent draws too. One store, so it may be called from a `pthread_atfork`
/// handler; the seed is drawn later.
pub fn forget_after_fork() {
    STATE.set(None);
}

fn getrandom_seed() -> Option<u64> {
    #[allow(clippy::disallowed_methods)] // this is the seam
    getrandom::u64().ok()
}

/// The seed of a new thread's generator. If the operating system has no
/// random bytes to give, that must not take down a retry or a rename: the
/// seed is then a hash of what tells threads apart (time, process, thread),
/// which is unique in practice though guessable. The values were never fit
/// for secrets, and [`fill_secure`] reports the same failure as an error.
///
/// getrandom(2): a read of at most 256 bytes is complete and is not
/// interrupted by a signal; it blocks only until the kernel's pool has been
/// initialised once, early in the boot.
#[cold]
fn thread_seed(os: Option<u64>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    os.unwrap_or_else(|| {
        let mut h = DefaultHasher::new();
        #[allow(clippy::disallowed_methods)] // this is the seam
        (std::time::Instant::now(), std::process::id()).hash(&mut h);
        std::thread::current().id().hash(&mut h);
        h.finish()
    })
}

/// A uniformly random `u64`.
#[inline]
pub fn u64() -> u64 {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        return s.next_u64();
    }
    with_thread_rng(Rng::next_u64)
}

/// A uniformly random `u64` in `range`.
///
/// # Panics
/// If `range` is empty.
#[inline]
pub fn u64_in(range: impl RangeBounds<u64>) -> u64 {
    #[cfg(feature = "sim")]
    if let Some(s) = slot::current() {
        return sim_impl::map_into(s.next_u64(), range);
    }
    with_thread_rng(|rng| rng.u64(range))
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
    with_thread_rng(|rng| rng.fill(buf));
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
    use std::ops::RangeBounds;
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
        let (lo, hi) = super::inclusive(range);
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

    // spec: none
    // Two processes that go on from the same state must not draw the same
    // names: once told of the fork, one of them starts from a new seed.
    #[test]
    fn a_forked_child_does_not_repeat_its_parents_numbers() {
        STATE.set(Some(42));
        let parent = [(); 4].map(|()| u64());
        STATE.set(Some(42));
        assert_eq!([(); 4].map(|()| u64()), parent, "the state decides");
        STATE.set(Some(42));
        forget_after_fork();
        let child = [(); 4].map(|()| u64());
        STATE.set(Some(42));
        forget_after_fork();
        let sibling = [(); 4].map(|()| u64());
        assert!(child != parent && sibling != parent && child != sibling);
    }

    const SEEDS: [u64; 6] = [0, 1, 42, u64::MAX, 1 << 63, 0x2d35_8dcc_aa6c_78a5];

    // spec: none
    // `wyrand` of wyhash.h, final version 4.2: the first outputs of the C
    // function for the seeds 0, 1 and 2^64 - 1, printed by a program compiled
    // from the author's file (github.com/wangyi-fudan/wyhash, master).
    #[test]
    fn a_seed_gives_the_values_of_the_reference_implementation() {
        let reference = [
            (
                0,
                [
                    0x9a45_cd88_8d59_f0d6,
                    0x0144_5b6a_1896_63f5,
                    0x1842_218b_97e7_a496,
                    0x4dda_1bc7_277a_55f9,
                ],
            ),
            (
                1,
                [
                    0xa833_bdcd_b6d1_beb1,
                    0x88dc_97e5_aab5_fe3d,
                    0x3d58_bb03_f31a_4686,
                    0xc763_de76_4d6f_e1b0,
                ],
            ),
            (
                u64::MAX,
                [
                    0x10ba_1525_e333_549e,
                    0x205f_b8bd_5917_10a9,
                    0x9fda_ea1b_39c1_49ae,
                    0x2fed_759e_1831_4395,
                ],
            ),
        ];
        for (seed, values) in reference {
            let mut rng = Rng::with_seed(seed);
            assert_eq!([(); 4].map(|()| rng.u64(..)), values, "seed {seed}");
        }
    }

    // spec: none
    // `fastrand` 2, which this generator replaces: a seed that gave some
    // benchmark data gives the same data now.
    #[test]
    fn a_seed_gives_the_values_fastrand_gives() {
        for seed in SEEDS {
            let (mut ours, mut oracle) = (Rng::with_seed(seed), fastrand::Rng::with_seed(seed));
            for _ in 0..1000 {
                assert_eq!(ours.u64(..), oracle.u64(..));
            }
            for len in (0..100).chain([4096, 65_537]) {
                let (mut a, mut b) = (vec![0; len], vec![0; len]);
                ours.fill(&mut a);
                oracle.fill(&mut b);
                assert!(a == b, "seed {seed}, {len} bytes");
            }
            assert_eq!(ours.u64(..), oracle.u64(..), "one draw per started 8 bytes");
        }
    }

    // spec: none
    // As above. The spans above 2^63 reject up to half of the draws, so a
    // method that skips or misplaces the rejection leaves the oracle's
    // sequence; the bias itself is far too small to see for small spans.
    #[test]
    fn ranges_give_the_values_fastrand_gives() {
        for seed in SEEDS {
            let (mut ours, mut oracle) = (Rng::with_seed(seed), fastrand::Rng::with_seed(seed));
            for _ in 0..500 {
                let (a, b) = (oracle.u64(..), oracle.u64(..));
                assert_eq!((ours.u64(..), ours.u64(..)), (a, b));
                let (lo, hi) = (a.min(b), a.max(b).max(1));
                assert_eq!(ours.u64(lo..=hi), oracle.u64(lo..=hi));
                assert_eq!(ours.u64(..hi), oracle.u64(..hi));
                assert_eq!(ours.u64(lo..), oracle.u64(lo..));
                let after = (Bound::Excluded(0), Bound::Excluded(u64::MAX));
                assert_eq!(ours.u64(after), oracle.u64(after));
                for n in [1, 2, 3, 6, 1000, 1 << 32, (1 << 63) + 1, u64::MAX] {
                    assert_eq!(ours.u64(0..n), oracle.u64(0..n), "0..{n}");
                }
            }
        }
    }

    // spec: none
    // A property of the result, whatever the oracle does.
    #[test]
    fn large_ranges_have_no_modulo_bias() {
        let n = 3u64 << 62; // three quarters of 2^64
        let mut rng = Rng::with_seed(7);
        // Without rejection `x * n >> 64` gives each multiple of three for
        // two values of `x`, the others for one.
        let hits = (0..30_000)
            .filter(|_| rng.u64(..n).is_multiple_of(3))
            .count();
        // Mean 10,000, standard deviation 82; biased it would be 15,000.
        assert!((9_500..10_500).contains(&hits), "{hits}");
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn empty_ranges_panic_like_fastrand() {
        fn message(f: impl FnOnce() -> u64 + std::panic::UnwindSafe) -> String {
            let e = std::panic::catch_unwind(f).expect_err("an empty range");
            *e.downcast::<String>().expect("a formatted message")
        }
        type R = (Bound<u64>, Bound<u64>);
        use Bound::{Excluded, Included, Unbounded};
        let ranges: [R; 5] = [
            (Included(5), Excluded(5)),
            (Included(6), Included(5)),
            (Unbounded, Excluded(0)),
            (Excluded(u64::MAX), Unbounded),
            (Excluded(5), Excluded(6)),
        ];
        for r in ranges {
            let oracle = message(move || fastrand::u64(r));
            assert_eq!(message(move || u64_in(r)), oracle);
            // The panic left this thread's generator usable.
            assert_ne!(u64(), u64());
        }
    }

    // spec: none
    // Threads must not share a sequence, also when the OS gives no seed
    // (then the threads of a process differ by id even at the same instant).
    #[test]
    fn every_thread_has_its_own_sequence() {
        let on_threads = |f: fn() -> u64| {
            let all: Vec<_> = (0..64).map(|_| std::thread::spawn(f)).collect();
            let mut all: Vec<_> = all.into_iter().map(|t| t.join().unwrap()).collect();
            all.sort_unstable();
            all.dedup();
            all.len()
        };
        assert_eq!(on_threads(u64), 64);
        assert_eq!(on_threads(|| thread_seed(None)), 64);
        assert_eq!(thread_seed(Some(9)), 9);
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
