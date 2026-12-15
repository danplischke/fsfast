//! The AIMD window: limit, decrease epoch and success counter of an
//! [`AimdLimiter`](crate::aimd::AimdLimiter), and the lock-free latency
//! average.
//!
//! This is the part of the limiter that several threads update at once
//! without a lock: two compare-and-swap loops on the limit, one CAS on the
//! epoch (one decrease per epoch), and a fetch-add/CAS pair on the success
//! counter (one increase per window of successes; in slow start, one
//! increase per success, so the limit doubles per window). The limiter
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
    /// Slow start threshold (0 = none): while the limit is below it and no
    /// decrease has happened (epoch 0), one increase per counted success
    /// instead of one per window. Fixed at construction; the phase ends
    /// when the limit reaches the threshold or `epoch` leaves 0, so it
    /// needs no state of its own and no extra atomic on the hot path.
    slow_start_until: usize,
}

impl Window {
    /// An additive window at `initial` (already normalised by the caller).
    /// The limiter uses [`Window::with_slow_start`]; this is the window of
    /// before, kept for the equivalence proptest and the loom/shuttle
    /// models (`crates/fsfast-models`), which copy this file.
    #[allow(dead_code)]
    pub(crate) fn new(initial: usize) -> Self {
        Window::with_slow_start(initial, 0)
    }

    /// A window at `initial` in slow start while its limit is below
    /// `slow_start_until` (0: never) and it has not decreased (see
    /// [`Window::count_success`]).
    pub(crate) fn with_slow_start(initial: usize, slow_start_until: usize) -> Self {
        Window {
            limit: AtomicUsize::new(initial),
            epoch: AtomicU64::new(0),
            successes: AtomicUsize::new(0),
            slow_start_until,
        }
    }

    /// Whether the window is in slow start: below the threshold and no
    /// decrease has happened yet.
    pub(crate) fn in_slow_start(&self) -> bool {
        self.limit() < self.slow_start_until && self.epoch() == 0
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
    ///
    /// In slow start (below the threshold, until the first decrease) every
    /// counted success grows the limit by one, as TCP's slow start grows
    /// its window per ACK: `limit` successes double it. Growth is still
    /// one CAS and one permit at a time, bounded by `min(threshold,
    /// max_limit)`, so the limit and the permits stay in step exactly as in
    /// the additive phase and neither the threshold nor `max_limit` (the
    /// user's ceiling) is passed, however many successes race. A success
    /// that read epoch 0 just before a concurrent decrease may still add
    /// its one (as a stale additive window can): bounded the same way and
    /// harmless to the accounting.
    pub(crate) fn count_success(&self, max_limit: usize, on_grow: impl FnOnce(usize)) {
        let limit = self.limit.load(Ordering::Acquire);
        if limit >= max_limit {
            return;
        }
        if limit < self.slow_start_until && self.epoch() == 0 {
            self.increase(max_limit.min(self.slow_start_until), on_grow);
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

    /// Move the limit to `target`, clamped to `[min, max]`, for an outside
    /// controller (the autotuner). One CAS loop, like [`Window::increase`]
    /// and [`Window::decrease`]; returns the limit now in force.
    /// `on_grow(delta)` / `on_shrink(delta)` run once, right after the CAS
    /// that added / removed `delta` permits' worth of limit, so the permits
    /// follow the limit exactly as on the AIMD paths. The success counter
    /// restarts (a window is defined by the limit it counts toward). The
    /// decrease epoch is **not** bumped: this is a deliberate move, not a
    /// congestion signal, so requests in flight may still report one.
    pub(crate) fn set_limit(
        &self,
        target: usize,
        min: usize,
        max: usize,
        on_grow: impl FnOnce(usize),
        on_shrink: impl FnOnce(usize),
    ) -> usize {
        let target = target.clamp(min, max.max(min));
        let mut cur = self.limit.load(Ordering::Acquire);
        loop {
            if cur == target {
                return cur;
            }
            match self
                .limit
                .compare_exchange_weak(cur, target, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    if target > cur {
                        on_grow(target - cur);
                    } else {
                        on_shrink(cur - target);
                    }
                    self.successes.store(0, Ordering::Release);
                    return target;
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

    /// Slow start: every counted success adds one, so the limit doubles
    /// per window of `limit` successes (4 -> 8 -> 16), one permit per
    /// increase.
    #[test]
    fn slow_start_doubles_per_window() {
        let w = Window::with_slow_start(4, usize::MAX);
        assert!(w.in_slow_start());
        let mut grown = Vec::new();
        for _ in 0..4 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 8, "one window of 4 doubles 4");
        assert_eq!(grown, [5, 6, 7, 8], "one callback (one permit) per step");
        for _ in 0..8 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 16, "one window of 8 doubles 8");
        assert_eq!(w.successes(), 0, "slow start does not use the counter");
    }

    /// The first decrease ends slow start for good: growth is additive
    /// afterwards, also once the limit is back above where it was.
    #[test]
    fn slow_start_stops_at_first_decrease() {
        let w = Window::with_slow_start(4, usize::MAX);
        for _ in 0..4 {
            w.count_success(100, |_| {});
        }
        assert_eq!(w.limit(), 8);
        assert!(w.decrease(0, 0.5, 1, |_, _| {}));
        assert_eq!(w.limit(), 4);
        assert!(!w.in_slow_start());
        let mut grown = Vec::new();
        for _ in 0..4 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!((w.limit(), grown.as_slice()), (5, &[5][..]), "additive");
        for _ in 0..4 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 5, "a window is now `limit` successes");
        w.count_success(100, |n| grown.push(n));
        assert_eq!(w.limit(), 6);
    }

    /// A decrease that cannot shrink (limit at the floor) still ends slow
    /// start: the endpoint signalled overload.
    #[test]
    fn slow_start_stops_at_a_decrease_at_the_floor() {
        let w = Window::with_slow_start(2, usize::MAX);
        let mut shrunk = Vec::new();
        assert!(w.decrease(0, 0.5, 2, |a, b| shrunk.push((a, b))));
        assert!(shrunk.is_empty());
        assert!(!w.in_slow_start());
        for _ in 0..2 {
            w.count_success(100, |_| {});
        }
        assert_eq!(w.limit(), 3, "additive: 2 -> 3, not 2 -> 4");
    }

    /// Slow start never passes `max_limit` (the user's ceiling): growth
    /// stops exactly at it, with one callback per permit added.
    #[test]
    fn slow_start_is_capped_at_max() {
        let w = Window::with_slow_start(4, usize::MAX);
        let mut grown = Vec::new();
        for _ in 0..50 {
            w.count_success(6, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 6);
        assert_eq!(grown, [5, 6]);
        // Starting at the cap: nothing to do.
        let w = Window::with_slow_start(6, usize::MAX);
        w.count_success(6, |_| panic!("grew past the cap"));
        assert_eq!(w.limit(), 6);
    }

    /// TCP's ssthresh: slow start only while the limit is below the
    /// threshold; from there growth is additive (one per window), also
    /// when the maximum is higher. Slow start never steps past it.
    #[test]
    fn slow_start_hands_over_to_additive_at_the_threshold() {
        let w = Window::with_slow_start(4, 6);
        let mut grown = Vec::new();
        for _ in 0..2 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 6);
        assert!(!w.in_slow_start(), "at the threshold");
        for _ in 0..5 {
            w.count_success(100, |n| grown.push(n));
        }
        assert_eq!(w.limit(), 6, "additive: a window is 6 successes");
        w.count_success(100, |n| grown.push(n));
        assert_eq!(w.limit(), 7);
        assert_eq!(grown, [5, 6, 7]);
        // Starting at or above the threshold: additive from the start.
        let w = Window::with_slow_start(6, 6);
        assert!(!w.in_slow_start());
        for _ in 0..6 {
            w.count_success(100, |_| {});
        }
        assert_eq!(w.limit(), 7);
    }

    /// `Window::new` and `with_slow_start(_, 0)` are the additive
    /// window of before (the equivalence proptest checks `new` in depth).
    #[test]
    fn slow_start_off_is_additive() {
        for w in [Window::new(4), Window::with_slow_start(4, 0)] {
            assert!(!w.in_slow_start());
            for _ in 0..4 {
                w.count_success(100, |_| {});
            }
            assert_eq!(w.limit(), 5);
        }
    }

    #[test]
    fn set_limit_moves_permits_with_the_limit() {
        let w = Window::new(4);
        let (mut grown, mut shrunk) = (Vec::new(), Vec::new());
        assert_eq!(
            w.set_limit(10, 1, 100, |d| grown.push(d), |d| shrunk.push(d)),
            10
        );
        assert_eq!(
            w.set_limit(3, 1, 100, |d| grown.push(d), |d| shrunk.push(d)),
            3
        );
        assert_eq!(
            w.set_limit(3, 1, 100, |d| grown.push(d), |d| shrunk.push(d)),
            3
        );
        assert_eq!(
            (grown, shrunk),
            (vec![6], vec![7]),
            "no callback when unchanged"
        );
        assert_eq!(w.limit(), 3);
    }

    #[test]
    fn set_limit_clamps_to_min_and_max() {
        let w = Window::new(8);
        assert_eq!(w.set_limit(1000, 2, 16, |_| {}, |_| {}), 16);
        assert_eq!(w.set_limit(0, 2, 16, |_| {}, |_| {}), 2);
        assert_eq!(w.limit(), 2);
    }

    #[test]
    fn set_limit_resets_successes_but_not_the_epoch() {
        let w = Window::new(8);
        w.count_success(100, |_| {});
        assert_eq!(w.successes(), 1);
        w.set_limit(4, 1, 100, |_| {}, |_| {});
        assert_eq!((w.successes(), w.epoch()), (0, 0));
    }

    #[test]
    fn ewma_starts_at_first_sample() {
        let c = AtomicU64::new(0);
        assert_eq!(ewma(&c, 10.0, 0.5), 10.0);
        assert_eq!(ewma(&c, 20.0, 0.5), 15.0);
    }
}
