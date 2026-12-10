//! Old-versus-new equivalence of the extraction (docs/dst/concurrency.md).
//!
//! Each `old_*` module is a frozen copy of the logic as it was inside
//! `aimd.rs`, `budget.rs`, `reader/readahead.rs`, `retry.rs` and
//! `upload.rs` before the pure cores were extracted (taken from the tree
//! of 2026-12-10, autotuner accessors included), with only the I/O
//! replaced by recorders. The property tests drive the frozen copy and the
//! extracted core with the same random operation sequences and require the
//! same observable state and the same effects in the same order. They are
//! sequential: the interleavings are the models' job
//! (crates/fsfast-models).
//!
//! Never edit an `old_*` module to make a test pass: a difference is a
//! behaviour change of the extraction.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use proptest::prelude::*;

use super::backoff::{self, Step};
use super::budget::{BudgetCore, CHUNK};
use super::readahead::{RaWindow, plan_chunk};
use super::upload::{Reserve, reserve_step};
use super::window::{Window, ewma};
use crate::elastic::{ElasticSemaphore, MAX_PERMITS};

fn cases() -> ProptestConfig {
    ProptestConfig::with_cases(crate::proptest_cases(512))
}

/// A permit effect recorded instead of touching a semaphore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Give(usize),
    Take(usize),
}

// ---------------------------------------------------------------------------
// AIMD window
// ---------------------------------------------------------------------------

/// `aimd.rs` `Inner::{on_success (after the latency and utilization
/// checks), increase, decrease}` before the extraction, with `sem.give`
/// and `sem.take` recorded.
mod old_aimd {
    use super::*;

    pub(super) struct Inner {
        pub(super) min_limit: usize,
        pub(super) max_limit: usize,
        pub(super) backoff_ratio: f64,
        pub(super) limit: AtomicUsize,
        pub(super) epoch: AtomicU64,
        pub(super) successes: AtomicUsize,
        pub(super) effects: Vec<Effect>,
    }

    impl Inner {
        pub(super) fn counted_success(&mut self) {
            let limit = self.limit.load(Ordering::Acquire);
            if limit >= self.max_limit {
                return;
            }
            let s = self.successes.fetch_add(1, Ordering::AcqRel) + 1;
            if s >= limit
                && self
                    .successes
                    .compare_exchange(s, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                self.increase();
            }
        }

        fn increase(&mut self) {
            let mut cur = self.limit.load(Ordering::Acquire);
            while cur < self.max_limit {
                match self.limit.compare_exchange_weak(
                    cur,
                    cur + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.effects.push(Effect::Give(1));
                        return;
                    }
                    Err(actual) => cur = actual,
                }
            }
        }

        /// Returns whether the latency reset after the decrease ran.
        pub(super) fn decrease(&mut self, epoch: u64) -> bool {
            if self
                .epoch
                .compare_exchange(epoch, epoch + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return false;
            }
            let mut cur = self.limit.load(Ordering::Acquire);
            loop {
                let new = ((cur as f64 * self.backoff_ratio) as usize).max(self.min_limit);
                if new >= cur {
                    break;
                }
                match self.limit.compare_exchange_weak(
                    cur,
                    new,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.effects.push(Effect::Take(cur - new));
                        break;
                    }
                    Err(actual) => cur = actual,
                }
            }
            self.successes.store(0, Ordering::Release);
            true
        }
    }

    /// The old `ewma`.
    pub(super) fn ewma(cell: &AtomicU64, sample: f64, alpha: f64) -> f64 {
        let mut cur = cell.load(Ordering::Acquire);
        loop {
            let old = f64::from_bits(cur);
            let new = if cur == 0 {
                sample
            } else {
                old + alpha * (sample - old)
            };
            match cell.compare_exchange_weak(
                cur,
                new.to_bits(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return new,
                Err(actual) => cur = actual,
            }
        }
    }
}

proptest! {
    #![proptest_config(cases())]

    /// Any sequence of counted successes and decreases (with epochs from
    /// any earlier point, as a permit would carry) gives the same limit,
    /// epoch, success counter, latency-reset decisions and permit effects.
    #[test]
    fn aimd_window_matches_old(
        min in 1usize..5,
        initial in 1usize..40,
        max in 1usize..48,
        ratio in prop_oneof![Just(0.5), Just(0.7), 0.01f64..0.99],
        ops in prop::collection::vec((any::<bool>(), 0u64..4), 1..300),
    ) {
        let max = max.max(min);
        let initial = initial.clamp(min, max);
        let mut old = old_aimd::Inner {
            min_limit: min,
            max_limit: max,
            backoff_ratio: ratio,
            limit: AtomicUsize::new(initial),
            epoch: AtomicU64::new(0),
            successes: AtomicUsize::new(0),
            effects: Vec::new(),
        };
        let new = Window::new(initial);
        let mut effects = Vec::new();
        for (success, back) in ops {
            if success {
                old.counted_success();
                new.count_success(max, |_| effects.push(Effect::Give(1)));
            } else {
                // A permit acquired `back` epochs ago (stale ones lose).
                let epoch = new.epoch().saturating_sub(back);
                let a = old.decrease(epoch);
                let b = new.decrease(epoch, ratio, min, |from, to| {
                    effects.push(Effect::Take(from - to));
                });
                prop_assert_eq!(a, b);
            }
            prop_assert_eq!(old.limit.load(Ordering::Acquire), new.limit());
            prop_assert_eq!(old.epoch.load(Ordering::Acquire), new.epoch());
            prop_assert_eq!(old.successes.load(Ordering::Acquire), new.successes());
            prop_assert_eq!(&old.effects, &effects);
        }
    }

    /// The moved EWMA computes the same bits.
    #[test]
    fn ewma_matches_old(samples in prop::collection::vec(0.0f64..1e7, 1..50), alpha in 0.0f64..1.0) {
        let (a, b) = (AtomicU64::new(0), AtomicU64::new(0));
        for x in samples {
            prop_assert_eq!(old_aimd::ewma(&a, x, alpha).to_bits(), ewma(&b, x, alpha).to_bits());
            prop_assert_eq!(a.load(Ordering::Relaxed), b.load(Ordering::Relaxed));
        }
    }
}

// ---------------------------------------------------------------------------
// Memory budget
// ---------------------------------------------------------------------------

/// `budget.rs` before the extraction: the synchronous operations of
/// `MemoryBudget` on its `Inner` (guards replaced by byte counts, released
/// exactly where the guard would have been dropped).
mod old_budget {
    use super::*;

    pub(super) struct Inner {
        pub(super) sem: ElasticSemaphore,
        pub(super) capacity: AtomicUsize,
        resize_lock: parking_lot::Mutex<()>,
    }

    impl Inner {
        pub(super) fn new(bytes: usize) -> Self {
            let cap = bytes.clamp(1, MAX_PERMITS);
            Inner {
                sem: ElasticSemaphore::new(cap),
                capacity: AtomicUsize::new(cap),
                resize_lock: parking_lot::Mutex::new(()),
            }
        }

        pub(super) fn capacity(&self) -> usize {
            self.capacity.load(Ordering::Acquire)
        }

        pub(super) fn available(&self) -> usize {
            self.sem.available()
        }

        pub(super) fn in_use(&self) -> usize {
            (self.capacity() + self.sem.debt()).saturating_sub(self.sem.raw_available())
        }

        pub(super) fn resize(&self, bytes: usize) {
            let new = bytes.clamp(1, MAX_PERMITS);
            let _l = self.resize_lock.lock();
            let old = self.capacity.load(Ordering::Acquire);
            if new > old {
                self.sem.give(new - old);
            } else if new < old {
                self.sem.take(old - new);
            }
            self.capacity.store(new, Ordering::Release);
        }

        pub(super) fn try_acquire(&self, bytes: usize) -> Option<usize> {
            let want = bytes.min(self.capacity());
            if want <= CHUNK {
                return self.sem.try_acquire(want as u32).then_some(want);
            }
            let mut g = 0;
            while g < want {
                let c = (want - g).min(CHUNK);
                if !self.sem.try_acquire(c as u32) {
                    self.release(g); // the partial guard's drop
                    return None;
                }
                g += c;
            }
            Some(g)
        }

        pub(super) fn force_acquire(&self, bytes: usize) {
            self.sem.take(bytes);
        }

        /// `BudgetGuard::drop`.
        pub(super) fn release(&self, bytes: usize) {
            if bytes > 0 {
                self.sem.give(bytes);
            }
        }
    }
}

#[derive(Debug, Clone)]
enum BudgetOp {
    Try(usize),
    Force(usize),
    Release(usize),
    Resize(usize),
}

fn budget_op(big: bool) -> impl Strategy<Value = BudgetOp> {
    // `big` also exercises the multi-chunk path above `u32::MAX`.
    let size = if big {
        prop_oneof![0usize..64, (CHUNK - 4)..(CHUNK + 64), Just(3 * CHUNK)].boxed()
    } else {
        (0usize..64).boxed()
    };
    prop_oneof![
        size.clone().prop_map(BudgetOp::Try),
        size.clone().prop_map(BudgetOp::Force),
        (0usize..16).prop_map(BudgetOp::Release),
        size.prop_map(BudgetOp::Resize),
    ]
}

proptest! {
    #![proptest_config(cases())]

    /// Same capacity, availability, use and debt after every operation, and
    /// the same answer from every non-waiting acquisition.
    #[test]
    fn budget_matches_old(
        cap in prop_oneof![0usize..64, Just(2 * CHUNK + 7)],
        big in any::<bool>(),
        ops in prop::collection::vec(budget_op(true), 1..120),
    ) {
        let old = old_budget::Inner::new(cap);
        let new = BudgetCore::new(cap);
        let (mut held_old, mut held_new) = (Vec::new(), Vec::new());
        for op in ops {
            match op {
                BudgetOp::Try(n) if big || n < 64 => {
                    let (a, b) = (old.try_acquire(n), new.try_acquire(n));
                    prop_assert_eq!(a, b);
                    held_old.extend(a);
                    held_new.extend(b);
                }
                BudgetOp::Try(_) => {}
                BudgetOp::Force(n) => {
                    old.force_acquire(n);
                    new.force_acquire(n);
                    held_old.push(n);
                    held_new.push(n);
                }
                BudgetOp::Release(i) => {
                    if !held_old.is_empty() {
                        let i = i % held_old.len();
                        old.release(held_old.swap_remove(i));
                        new.release(held_new.swap_remove(i));
                    }
                }
                BudgetOp::Resize(n) => {
                    old.resize(n);
                    new.resize(n);
                }
            }
            prop_assert_eq!(old.capacity(), new.capacity());
            prop_assert_eq!(old.available(), new.available());
            prop_assert_eq!(old.in_use(), new.in_use());
            prop_assert_eq!(old.sem.debt(), new.debt());
            prop_assert_eq!(old.sem.raw_available(), new.raw_available());
        }
    }
}

// ---------------------------------------------------------------------------
// Readahead window
// ---------------------------------------------------------------------------

/// `reader/readahead.rs` before the extraction: the window fields, the
/// classification of a read (`observe`, with "the read is inside the
/// prefetched range" as an input instead of the chunk deque), the growth in
/// `after_read`, and the planning loop of `issue` (the budget's answer to a
/// speculative chunk as an input). `set_window` calls are recorded as the
/// stats saw them.
mod old_readahead {
    #[derive(Debug, Clone)]
    pub(super) struct Readahead {
        pub(super) window: u64,
        pub(super) last_end: Option<u64>,
        pub(super) consumed: u64,
        pub(super) min_window: u64,
        pub(super) max_window: u64,
        /// `(from, to)` of every `set_window`.
        pub(super) sets: Vec<(u64, u64)>,
    }

    impl Readahead {
        pub(super) fn new(min_window: u64, max_window: u64) -> Self {
            Readahead {
                window: 0,
                last_end: None,
                consumed: 0,
                min_window: min_window.clamp(1, max_window.max(1)),
                max_window: max_window.max(1),
                sets: Vec::new(),
            }
        }

        fn set_window(&mut self, w: u64) {
            self.sets.push((self.window, w));
            self.window = w;
        }

        pub(super) fn init_window(&self, n: usize) -> u64 {
            let req = (n as u64)
                .max(1)
                .checked_next_power_of_two()
                .unwrap_or(u64::MAX);
            let max = self.max_window;
            let w = if req <= max / 32 {
                req * 4
            } else if req <= max / 4 {
                req * 2
            } else {
                max
            };
            w.clamp(self.min_window, max)
        }

        pub(super) fn next_window(&self, cur: u64) -> u64 {
            let max = self.max_window;
            let w = if cur < max / 16 {
                cur.saturating_mul(4)
            } else if cur <= max / 2 {
                cur.saturating_mul(2)
            } else {
                max
            };
            w.min(max)
        }

        pub(super) fn observe(&mut self, pos: u64, n: usize, covered: bool) {
            if covered {
                if self.window == 0 {
                    self.set_window(self.init_window(n));
                }
                return;
            }
            let sequential = match self.last_end {
                Some(end) => end == pos,
                None => pos == 0,
            };
            if sequential {
                if self.window == 0 {
                    self.set_window(self.init_window(n));
                    self.consumed = 0;
                }
            } else {
                self.set_window(0);
                self.consumed = 0;
            }
        }

        fn chunk_size(&self, request_size: u64) -> u64 {
            request_size.min(self.window.max(self.min_window)).max(1)
        }

        /// The `issue` loop; returns the planned `(start, len, mandatory)`.
        #[allow(clippy::too_many_arguments)]
        pub(super) fn issue(
            &self,
            from: u64,
            need_until: u64,
            size: u64,
            request_size: u64,
            concurrency: usize,
            mut in_flight: usize,
            mut budget_ok: impl FnMut() -> bool,
        ) -> Vec<(u64, usize, bool)> {
            let mut out = Vec::new();
            let mut next = from;
            let ahead_until = need_until.saturating_add(self.window).min(size);
            let chunk = self.chunk_size(request_size);
            while next < ahead_until {
                let mandatory = next < need_until;
                if !mandatory && in_flight >= concurrency {
                    break;
                }
                let want = if mandatory {
                    chunk.max((need_until - next).min(request_size))
                } else {
                    chunk
                };
                let len = want.min(size - next) as usize;
                if !mandatory && !budget_ok() {
                    break;
                }
                out.push((next, len, mandatory));
                next += len as u64;
                in_flight += 1;
            }
            out
        }

        /// `after_read` without the top-up; returns whether it tops up.
        pub(super) fn after_read(&mut self, end: u64, n: u64) -> bool {
            self.last_end = Some(end);
            if self.window == 0 {
                return false;
            }
            self.consumed += n;
            if self.consumed >= self.window / 2 {
                let w = self.next_window(self.window);
                self.set_window(w);
                self.consumed = 0;
            }
            true
        }
    }
}

/// The new `issue` loop shape of `reader/readahead.rs`.
#[allow(clippy::too_many_arguments)]
fn new_issue(
    w: &RaWindow,
    from: u64,
    need_until: u64,
    size: u64,
    request_size: u64,
    concurrency: usize,
    mut in_flight: usize,
    mut budget_ok: impl FnMut() -> bool,
) -> Vec<(u64, usize, bool)> {
    let mut out = Vec::new();
    let mut next = from;
    let ahead_until = w.ahead_until(need_until, size);
    let chunk = w.chunk_size(request_size);
    while let Some(p) = plan_chunk(
        next,
        need_until,
        ahead_until,
        chunk,
        request_size,
        size,
        in_flight,
        concurrency,
    ) {
        if !p.mandatory && !budget_ok() {
            break;
        }
        out.push((next, p.len, p.mandatory));
        next += p.len as u64;
        in_flight += 1;
    }
    out
}

proptest! {
    #![proptest_config(cases())]

    /// Same window, same recorded sets (what the stats count), same
    /// top-up decisions and same planned chunks for any read sequence.
    #[test]
    fn readahead_matches_old(
        min in 0u64..5000,
        max in 0u64..(1 << 22),
        size in 1u64..(1 << 24),
        request_size in 1u64..(1 << 21),
        concurrency in 1usize..6,
        reads in prop::collection::vec(
            (any::<bool>(), any::<bool>(), 0u64..(1 << 24), 0usize..(1 << 20), 0usize..6, any::<u8>()),
            1..80,
        ),
    ) {
        let mut old = old_readahead::Readahead::new(min, max);
        let mut new = RaWindow::new(min, max);
        let mut new_sets = Vec::new();
        prop_assert_eq!(old.init_window(0), new.init_window(0));
        for (seq, covered, jump, n, in_flight, budget_bits) in reads {
            let pos = if seq { old.last_end.unwrap_or(0) } else { jump % size };
            old.observe(pos, n, covered);
            let set = if covered { new.on_hit(n) } else { new.on_miss(pos, n) };
            new_sets.extend(set.map(|s| (s.from, s.to)));
            prop_assert_eq!(old.window, new.window());
            prop_assert_eq!(&old.sets, &new_sets);
            // Planning from the read position (budget answers from bits).
            let need = pos.saturating_add(n as u64).min(size);
            let (mut i, mut j) = (0, 0);
            let a = old.issue(pos, need, size, request_size, concurrency, in_flight, || {
                i += 1;
                budget_bits >> (i % 8) & 1 == 1
            });
            let b = new_issue(&new, pos, need, size, request_size, concurrency, in_flight, || {
                j += 1;
                budget_bits >> (j % 8) & 1 == 1
            });
            prop_assert_eq!(a, b);
            let end = need;
            let top_old = old.after_read(end, end - pos);
            let (set, top_new) = new.after_read(end, end - pos);
            new_sets.extend(set.map(|s| (s.from, s.to)));
            prop_assert_eq!(top_old, top_new);
            prop_assert_eq!(old.window, new.window());
            prop_assert_eq!(old.last_end, new.last_end());
            prop_assert_eq!(&old.sets, &new_sets);
            prop_assert_eq!(old.next_window(old.window), new.next_window(new.window()));
        }
    }
}

proptest! {
    #![proptest_config(cases())]

    /// The sizing functions agree everywhere, including at each threshold
    /// (`max/32`, `max/16`, `max/4`, `max/2`) and one off it.
    #[test]
    fn readahead_sizing_matches_old(
        min in prop_oneof![0u64..64, any::<u64>()],
        max in prop_oneof![0u64..(1 << 24), any::<u64>()],
        pick in 0usize..12,
        n in any::<usize>(),
    ) {
        let old = old_readahead::Readahead::new(min, max);
        let new = RaWindow::new(min, max);
        let m = new.max_window();
        let cur = [m / 32, m / 16, m / 4, m / 2, m, 0]
            .map(|v| [v.saturating_sub(1), v.saturating_add(1)]);
        let cur = cur.as_flattened()[pick];
        prop_assert_eq!(old.next_window(cur), new.next_window(cur));
        prop_assert_eq!(old.next_window(n as u64), new.next_window(n as u64));
        let t = [m / 32, m / 16, m / 4, m / 2, m, 1].map(|v| [v, v.saturating_add(1)]);
        let req = t.as_flattened()[pick] as usize;
        prop_assert_eq!(old.init_window(req), new.init_window(req));
        prop_assert_eq!(old.init_window(n), new.init_window(n));
        for v in [m / 32, m / 16, m / 4, m / 2] {
            prop_assert_eq!(old.next_window(v), new.next_window(v));
            prop_assert_eq!(old.init_window(v as usize), new.init_window(v as usize));
        }
    }
}

// ---------------------------------------------------------------------------
// Retry backoff and the upload reservation policy
// ---------------------------------------------------------------------------

/// `retry.rs` before the extraction: `RetryPolicy::backoff_cap` and the
/// decision part of the `retry_notify` loop. The jitter draw, the hint and
/// the clock are recorded as calls.
mod old_retry {
    use super::*;

    pub(super) fn backoff_cap(base_delay: Duration, max_delay: Duration, retry: u32) -> Duration {
        let factor = 1u32.checked_shl(retry.min(31)).unwrap_or(u32::MAX);
        base_delay
            .checked_mul(factor)
            .unwrap_or(max_delay)
            .min(max_delay)
    }

    /// `None` = `return Err(err)`, `Some(delay)` = sleep and retry.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decide(
        attempt: u32,
        max_attempts: u32,
        retryable: bool,
        draw: &mut dyn FnMut(u32) -> Duration,
        hint: Option<Duration>,
        max_delay: Duration,
        deadline: Option<u64>,
        now: &mut dyn FnMut() -> u64,
    ) -> Option<Duration> {
        let max_attempts = max_attempts.max(1);
        if attempt >= max_attempts || !retryable {
            return None;
        }
        let mut delay = draw(attempt - 1);
        if let Some(hint) = hint {
            delay = delay.max(hint.min(max_delay));
        }
        if let Some(d) = deadline
            && now()
                .checked_add(u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX))
                .is_none_or(|wake| wake >= d)
        {
            return None;
        }
        Some(delay)
    }
}

fn dur() -> impl Strategy<Value = Duration> {
    prop_oneof![
        Just(Duration::ZERO),
        Just(Duration::MAX),
        (0u64..10_000_000_000).prop_map(Duration::from_nanos),
    ]
}

proptest! {
    #![proptest_config(cases())]

    /// Same cap; same decision; the jitter is drawn, the hint read and the
    /// clock consulted in the same cases and order.
    #[test]
    fn backoff_matches_old(
        base in dur(),
        max_delay in dur(),
        retry in 0u32..80,
        attempt in 1u32..8,
        max_attempts in 0u32..8,
        retryable in any::<bool>(),
        jitter in dur(),
        hint in prop::option::of(dur()),
        deadline in prop::option::of(0u64..20_000_000_000),
        now in 0u64..20_000_000_000,
    ) {
        prop_assert_eq!(old_retry::backoff_cap(base, max_delay, retry), backoff::backoff_cap(base, max_delay, retry));
        let calls_old = std::cell::RefCell::new(Vec::new());
        let a = old_retry::decide(
            attempt,
            max_attempts,
            retryable,
            &mut |r| { calls_old.borrow_mut().push(("draw", r as u64)); jitter },
            hint,
            max_delay,
            deadline,
            &mut || { calls_old.borrow_mut().push(("now", 0)); now },
        );
        let calls_new = std::cell::RefCell::new(Vec::new());
        let b = backoff::after_failure(
            attempt,
            max_attempts,
            retryable,
            |r| { calls_new.borrow_mut().push(("draw", r as u64)); jitter },
            || hint,
            max_delay,
            |delay| {
                deadline.is_some_and(|d| {
                    calls_new.borrow_mut().push(("now", 0));
                    now.checked_add(u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX))
                        .is_none_or(|wake| wake >= d)
                })
            },
        );
        let b = match b { Step::GiveUp => None, Step::Retry(d) => Some(d) };
        prop_assert_eq!(a, b);
        prop_assert_eq!(calls_old.into_inner(), calls_new.into_inner());
    }
}

/// `upload.rs` `reserve` before the extraction, over every input shape.
#[test]
fn upload_reserve_matches_old() {
    fn old(acquired: bool, in_flight_empty: bool) -> Reserve {
        if acquired {
            Reserve::Got
        } else if in_flight_empty {
            Reserve::Force
        } else {
            Reserve::Wait
        }
    }
    for acquired in [false, true] {
        for in_flight in 0..4 {
            assert_eq!(
                old(acquired, in_flight == 0),
                reserve_step(acquired, in_flight)
            );
        }
    }
}
