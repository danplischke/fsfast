//! The AIMD window: limit, decrease epoch and success counter of an
//! [`AimdLimiter`](crate::aimd::AimdLimiter), and the lock-free latency
//! average.
//!
//! This is the part of the limiter that several threads update at once
//! without a lock: two compare-and-swap loops on the limit, one CAS on the
//! epoch (one decrease per epoch), and a fetch-add/CAS pair on the success
//! counter (one increase per window of successes). The limiter
//! (`aimd.rs`) adds the permits (an elastic semaphore), the clock and the
//! configuration; it passes the permit changes as callbacks, which run
//! exactly where the CAS succeeded, so the order of effects is the one the
//! limiter had before the extraction.
//!
//! Self-contained (see `sm/mod.rs`): `crates/fsfast-models` includes this
//! file with the atomics rewritten to loom's and shuttle's.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Limit, epoch and success counter of an AIMD limiter.
#[derive(Debug)]
pub(crate) struct Window {
    limit: AtomicUsize,
    /// Incremented on every decrease; permits remember the epoch they were
    /// acquired in.
    epoch: AtomicU64,
    successes: AtomicUsize,
}

impl Window {
    /// A window at `initial` (already normalised by the caller).
    pub(crate) fn new(initial: usize) -> Self {
        Window {
            limit: AtomicUsize::new(initial),
            epoch: AtomicU64::new(0),
            successes: AtomicUsize::new(0),
        }
    }

    /// Current limit.
    pub(crate) fn limit(&self) -> usize {
        self.limit.load(Ordering::Acquire)
    }

    /// Current decrease epoch (decreases so far).
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Successes counted toward the next increase.
    pub(crate) fn successes(&self) -> usize {
        self.successes.load(Ordering::Acquire)
    }

    /// Count one success of a utilized request. After `limit` of them (one
    /// window), the limit grows by one, unless it is at `max_limit`.
    /// `on_grow(new_limit)` runs once per increase, right after the limit's
    /// CAS succeeded (the limiter adds one permit there).
    pub(crate) fn count_success(&self, max_limit: usize, on_grow: impl FnOnce(usize)) {
        let limit = self.limit.load(Ordering::Acquire);
        if limit >= max_limit {
            return;
        }
        let s = self.successes.fetch_add(1, Ordering::AcqRel) + 1;
        // Only the thread whose CAS resets the counter increases: two
        // threads that both see `s >= limit` cannot both grow the limit.
        if s >= limit
            && self
                .successes
                .compare_exchange(s, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            self.increase(max_limit, on_grow);
        }
    }

    /// Grow the limit by one (up to `max_limit`); `on_grow(new_limit)` runs
    /// once, after the CAS that grew it.
    pub(crate) fn increase(&self, max_limit: usize, on_grow: impl FnOnce(usize)) {
        let mut cur = self.limit.load(Ordering::Acquire);
        while cur < max_limit {
            match self.limit.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    on_grow(cur + 1);
                    return;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// Multiplicative decrease for a request acquired in `epoch`. Only the
    /// first decrease of an epoch has an effect: requests issued before the
    /// last decrease reflect the old limit and must not shrink it again.
    ///
    /// Returns whether this call won the epoch (then the success counter
    /// was reset). `on_shrink(from, to)` runs right after the limit's CAS
    /// succeeded, at most once (not at all when the limit is already at
    /// `min_limit`); the limiter removes `from - to` permits there.
    pub(crate) fn decrease(
        &self,
        epoch: u64,
        backoff_ratio: f64,
        min_limit: usize,
        on_shrink: impl FnOnce(usize, usize),
    ) -> bool {
        if self
            .epoch
            .compare_exchange(epoch, epoch + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let mut cur = self.limit.load(Ordering::Acquire);
        loop {
            let new = ((cur as f64 * backoff_ratio) as usize).max(min_limit);
            if new >= cur {
                break;
            }
            match self
                .limit
                .compare_exchange_weak(cur, new, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    on_shrink(cur, new);
                    break;
                }
                Err(actual) => cur = actual,
            }
        }
        self.successes.store(0, Ordering::Release);
        true
    }
}

/// Lock-free exponentially weighted moving average over the f64 bits in
/// `cell` (0 = no sample yet: the first sample is taken as is). Returns the
/// new average.
pub(crate) fn ewma(cell: &AtomicU64, sample: f64, alpha: f64) -> f64 {
    let mut cur = cell.load(Ordering::Acquire);
    loop {
        let old = f64::from_bits(cur);
        let new = if cur == 0 {
            sample
        } else {
            old + alpha * (sample - old)
        };
        match cell.compare_exchange_weak(cur, new.to_bits(), Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return new,
            Err(actual) => cur = actual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_once_per_window_and_stops_at_max() {
        let w = Window::new(2);
        let mut grown = Vec::new();
        for _ in 0..2 {
            w.count_success(3, |n| grown.push(n));
        }
        assert_eq!((w.limit(), grown.as_slice()), (3, &[3][..]));
        for _ in 0..10 {
            w.count_success(3, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 3, "capped");
        assert_eq!(grown, [3]);
    }

    #[test]
    fn one_decrease_per_epoch() {
        let w = Window::new(16);
        let mut shrunk = Vec::new();
        assert!(w.decrease(0, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert!(!w.decrease(0, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert_eq!(w.limit(), 8);
        assert!(w.decrease(1, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert!(w.decrease(2, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert!(w.decrease(3, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert_eq!(w.limit(), 2);
        assert_eq!(
            shrunk,
            [(16, 8), (8, 4), (4, 2)],
            "no callback at the floor"
        );
        assert_eq!(w.epoch(), 4);
    }

    #[test]
    fn decrease_resets_successes() {
        let w = Window::new(4);
        w.count_success(10, |_| {});
        assert_eq!(w.successes(), 1);
        w.decrease(0, 0.5, 1, |_, _| {});
        assert_eq!(w.successes(), 0);
    }

    #[test]
    fn ewma_starts_at_first_sample() {
        let c = AtomicU64::new(0);
        assert_eq!(ewma(&c, 10.0, 0.5), 10.0);
        assert_eq!(ewma(&c, 20.0, 0.5), 15.0);
    }
}
