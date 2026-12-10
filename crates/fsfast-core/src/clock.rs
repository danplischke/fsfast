//! The clock seam: wall-clock and monotonic time for fsfast's own code.
//!
//! Determinism contract (docs/dst/contract.md): production code never calls
//! `std::time::SystemTime::now()` or `std::time::Instant::now()` directly.
//!
//! * **Wall clock** (timestamps that go on the wire or into metadata:
//!   request signing dates, token expiry, `modified` of created files):
//!   [`wall_now`].
//! * **Monotonic clock** (deadlines, timeouts, rate measurement): tokio's
//!   [`tokio::time::Instant`], which follows tokio's paused clock under
//!   simulation and is `std::time::Instant` otherwise. [`monotonic_now`] is
//!   the same call under a name that is easy to find.
//!
//! Cost: without the `sim` feature [`wall_now`] is `SystemTime::now()` and
//! inlines to it. With the feature it adds one thread-local read (an empty
//! slot in every non-simulated thread) before the same call; no allocation
//! and no lock.

use std::time::SystemTime;

/// The current wall-clock time: `SystemTime::now()`, unless a simulator
/// installed a [`WallClock`] on this thread (feature `sim`).
#[inline]
pub fn wall_now() -> SystemTime {
    #[cfg(feature = "sim")]
    if let Some(c) = slot::current() {
        return c.now();
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    SystemTime::now()
}

/// The current monotonic time on tokio's clock (virtual when the runtime's
/// clock is paused, `std::time::Instant::now()` otherwise).
#[inline]
pub fn monotonic_now() -> tokio::time::Instant {
    tokio::time::Instant::now()
}

#[cfg(feature = "sim")]
pub use sim_impl::*;

#[cfg(feature = "sim")]
mod slot {
    crate::sim::hook_slot!(super::WallClock);
}

/// Whether a simulator installed this seam's hook on the current thread
/// (`sim::in_world`).
#[cfg(feature = "sim")]
pub(crate) fn sim_installed() -> bool {
    slot::current().is_some()
}

#[cfg(feature = "sim")]
mod sim_impl {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{Duration, SystemTime};

    use crate::sim::HookGuard;

    /// A simulated wall clock (feature `sim`).
    pub trait WallClock: Send + Sync + 'static {
        /// The current wall-clock time.
        fn now(&self) -> SystemTime;
    }

    /// Make [`super::wall_now`] read `clock` on this thread until the guard
    /// is dropped.
    pub fn install_wall_clock(clock: Arc<dyn WallClock>) -> HookGuard {
        super::slot::install_slot(Some(clock))
    }

    /// A wall clock driven by tokio's (virtual) monotonic clock: `base` at
    /// construction, advancing with [`tokio::time::Instant`] (so with the
    /// paused clock of a simulated runtime), plus an adjustable skew that may
    /// be negative (a client clock behind or ahead of the servers').
    #[derive(Debug)]
    pub struct VirtualWallClock {
        base: SystemTime,
        /// `None`: frozen at `base` (plus skew).
        origin: Option<tokio::time::Instant>,
        skew_nanos: AtomicI64,
    }

    impl VirtualWallClock {
        /// A clock reading `base` now and following tokio's clock from here.
        /// Construct it inside the world's runtime so that its origin is on
        /// the virtual timeline.
        pub fn new(base: SystemTime) -> Self {
            VirtualWallClock {
                base,
                origin: Some(tokio::time::Instant::now()),
                skew_nanos: AtomicI64::new(0),
            }
        }

        /// A clock that always reads `at` (plus skew).
        pub fn frozen(at: SystemTime) -> Self {
            VirtualWallClock {
                base: at,
                origin: None,
                skew_nanos: AtomicI64::new(0),
            }
        }

        /// Set the skew in nanoseconds (positive: ahead).
        pub fn set_skew_nanos(&self, nanos: i64) {
            self.skew_nanos.store(nanos, Ordering::Relaxed);
        }

        /// The current skew in nanoseconds.
        pub fn skew_nanos(&self) -> i64 {
            self.skew_nanos.load(Ordering::Relaxed)
        }
    }

    impl WallClock for VirtualWallClock {
        fn now(&self) -> SystemTime {
            let elapsed = self.origin.map(|o| o.elapsed()).unwrap_or_default();
            let t = self.base + elapsed;
            let skew = self.skew_nanos();
            if skew >= 0 {
                t + Duration::from_nanos(skew.unsigned_abs())
            } else {
                t.checked_sub(Duration::from_nanos(skew.unsigned_abs()))
                    .unwrap_or(SystemTime::UNIX_EPOCH)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[allow(clippy::disallowed_methods)] // compares against the real clock
    fn production_default_is_the_system_clock() {
        let before = SystemTime::now();
        let t = wall_now();
        let after = SystemTime::now();
        assert!(before <= t && t <= after);
    }

    #[tokio::test(start_paused = true)]
    async fn monotonic_follows_tokio_paused_clock() {
        let a = monotonic_now();
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(monotonic_now() - a, Duration::from_secs(3600));
    }

    #[cfg(feature = "sim")]
    #[tokio::test(start_paused = true)]
    async fn installed_virtual_clock_is_used_and_follows_virtual_time() {
        use std::sync::Arc;
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let clock = Arc::new(VirtualWallClock::new(base));
        let g = install_wall_clock(clock.clone());
        assert_eq!(wall_now(), base);
        tokio::time::sleep(Duration::from_secs(900)).await;
        assert_eq!(wall_now(), base + Duration::from_secs(900));
        clock.set_skew_nanos(-1_000_000_000);
        assert_eq!(wall_now(), base + Duration::from_secs(899));
        drop(g);
        // Uninstalled: back to the real clock (far from the 2023 base + 15 min).
        assert!(wall_now() > base + Duration::from_secs(86_400 * 365));
    }
}
