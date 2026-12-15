//! Adaptive concurrency limiting (AIMD).
//!
//! An [`AimdLimiter`] bounds the number of requests in flight to an endpoint
//! and adapts the bound to what the endpoint tolerates:
//!
//! * **Additive increase**: after `limit` successful requests (about one
//!   round trip's worth) the limit grows by one, but only while the limiter is
//!   actually utilized (at least half the permits in use when the request
//!   started), so an idle limiter does not drift to its maximum.
//! * **Slow start** (optional, [`AimdConfig::slow_start_threshold`]): until
//!   the first decrease, and while the limit is below the threshold
//!   (TCP's ssthresh), every utilized success grows the limit by one, so it
//!   doubles per window instead of growing by one. A fresh limiter that
//!   starts below the threshold reaches it in a few round trips instead of
//!   hundreds of requests. From the threshold on, or after the first
//!   decrease, growth is additive.
//! * **Multiplicative decrease**: a throttling signal ([`Outcome::Throttled`],
//!   e.g. HTTP 503 SlowDown / 429) or latency inflation (short-term latency
//!   average above `latency_tolerance` times the long-term average)
//!   multiplies the limit by `backoff_ratio`. Only requests started *after*
//!   the last decrease can trigger another one, so a burst of throttles from
//!   one window shrinks the limit once, not once per request.
//!
//! The fast path is lock-free: permits come from a tokio semaphore, and the
//! limit, epoch and latency averages are atomics. Shrinking while permits are
//! held is handled by the internal elastic semaphore's debt counter.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use fsfast_core::{ErrorKind, Result};
use tokio::time::Instant;

use crate::elastic::{ElasticSemaphore, MAX_PERMITS};
use crate::sm::window::{Window, ewma};

/// Smoothing factor of the short-term latency average.
const ALPHA_SHORT: f64 = 0.2;
/// Smoothing factor of the long-term latency average.
const ALPHA_LONG: f64 = 0.02;

/// Configuration of an [`AimdLimiter`].
#[derive(Debug, Clone, PartialEq)]
pub struct AimdConfig {
    /// Lower bound of the limit (at least 1).
    pub min_limit: usize,
    /// Starting limit (clamped to `[min_limit, max_limit]`).
    pub initial_limit: usize,
    /// Upper bound of the limit.
    pub max_limit: usize,
    /// Factor applied on a congestion signal, in `(0, 1)`.
    pub backoff_ratio: f64,
    /// Treat a request as a congestion signal when the short-term latency
    /// average exceeds this multiple of the long-term average. `None`
    /// disables latency-based decrease (useful when request sizes vary
    /// wildly).
    pub latency_tolerance: Option<f64>,
    /// Latency inflation must also exceed the long-term average by at least
    /// this much (ignores jitter on sub-millisecond requests).
    pub latency_floor: Duration,
    /// Samples needed before latency inflation is evaluated.
    pub latency_warmup: u32,
    /// Slow start threshold: while the limit is below it and no decrease
    /// has happened, grow the limit by one per utilized success (doubling
    /// per window); from it on, or after the first decrease, additively.
    /// Slow start never steps past `min(threshold, max_limit)`. `0` (the
    /// default) turns slow start off: the behaviour before it existed.
    ///
    /// Keep it at a limit the path is known to sustain: the limiter
    /// decreases only on throttling, timeouts and (optionally) latency
    /// inflation, so exponential growth into a saturated link is not
    /// stopped by queueing or loss there.
    pub slow_start_threshold: usize,
}

impl Default for AimdConfig {
    /// `1..=256`, starting at 16, backoff 0.7, latency tolerance 2x (1 ms
    /// floor, 20 samples warm-up), no slow start.
    fn default() -> Self {
        AimdConfig {
            min_limit: 1,
            initial_limit: 16,
            max_limit: 256,
            backoff_ratio: 0.7,
            latency_tolerance: Some(2.0),
            latency_floor: Duration::from_millis(1),
            latency_warmup: 20,
            slow_start_threshold: 0,
        }
    }
}

impl AimdConfig {
    fn normalized(mut self) -> Self {
        self.min_limit = self.min_limit.clamp(1, MAX_PERMITS);
        self.max_limit = self.max_limit.clamp(self.min_limit, MAX_PERMITS);
        self.initial_limit = self.initial_limit.clamp(self.min_limit, self.max_limit);
        if !(self.backoff_ratio > 0.0 && self.backoff_ratio < 1.0) {
            self.backoff_ratio = AimdConfig::default().backoff_ratio;
        }
        if let Some(t) = self.latency_tolerance
            && !(t.is_finite() && t > 1.0)
        {
            self.latency_tolerance = None;
        }
        self
    }
}

/// How a request guarded by an [`AimdPermit`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Completed normally; counts toward additive increase and latency tracking.
    Success,
    /// The endpoint signalled overload (throttling, timeout): multiplicative
    /// decrease.
    Throttled,
    /// No signal about load (cancelled, or failed for an unrelated reason such
    /// as `NotFound`): the limit is unchanged. This is the default when a
    /// permit is dropped without reporting.
    Dropped,
}

impl Outcome {
    /// Classify a request result: `Ok` is a success, `Throttled` and
    /// `Timeout` errors are congestion signals, anything else is neutral.
    pub fn from_result<T>(r: &Result<T>) -> Outcome {
        match r {
            Ok(_) => Outcome::Success,
            Err(e) if matches!(e.kind(), ErrorKind::Throttled | ErrorKind::Timeout) => {
                Outcome::Throttled
            }
            Err(_) => Outcome::Dropped,
        }
    }
}

struct Inner {
    cfg: AimdConfig,
    sem: ElasticSemaphore,
    /// Limit, decrease epoch and success counter (`sm/window.rs`, the
    /// lock-free part checked by the loom and shuttle models).
    window: Window,
    in_flight: AtomicUsize,
    /// f64 bits of the latency averages in microseconds; 0 = no sample yet.
    lat_short: AtomicU64,
    lat_long: AtomicU64,
    samples: AtomicU32,
    /// While set, an outside controller (the autotuner) owns growth:
    /// successes neither add to the limit nor run slow start. Decreases
    /// on throttle or timeout are unaffected.
    external_growth: AtomicBool,
}

/// Adaptive concurrency limiter. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct AimdLimiter {
    inner: Arc<Inner>,
}

impl fmt::Debug for AimdLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AimdLimiter")
            .field("limit", &self.limit())
            .field("in_flight", &self.in_flight())
            .finish()
    }
}

impl Default for AimdLimiter {
    fn default() -> Self {
        AimdLimiter::new(AimdConfig::default())
    }
}

impl AimdLimiter {
    /// Build a limiter; out-of-range configuration values are clamped.
    pub fn new(cfg: AimdConfig) -> Self {
        let cfg = cfg.normalized();
        let initial = cfg.initial_limit;
        AimdLimiter {
            inner: Arc::new(Inner {
                sem: ElasticSemaphore::new(initial),
                window: Window::with_slow_start(initial, cfg.slow_start_threshold),
                in_flight: AtomicUsize::new(0),
                lat_short: AtomicU64::new(0),
                lat_long: AtomicU64::new(0),
                samples: AtomicU32::new(0),
                external_growth: AtomicBool::new(false),
                cfg,
            }),
        }
    }

    /// The (normalized) configuration.
    pub fn config(&self) -> &AimdConfig {
        &self.inner.cfg
    }

    /// Current concurrency limit.
    pub fn limit(&self) -> usize {
        self.inner.window.limit()
    }

    /// Whether the limiter is in slow start: below
    /// [`AimdConfig::slow_start_threshold`] and not decreased yet.
    pub fn in_slow_start(&self) -> bool {
        self.inner.window.in_slow_start()
    }

    /// Requests currently holding a permit (may briefly exceed the limit
    /// right after a decrease).
    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::Acquire)
    }

    /// Permits that can be acquired without waiting.
    pub fn available(&self) -> usize {
        self.inner.sem.available()
    }

    /// Wait for a permit (FIFO-fair, cancellation-safe).
    pub async fn acquire(&self) -> AimdPermit {
        self.inner.sem.acquire(1).await;
        self.permit()
    }

    /// A permit if one is available right now.
    pub fn try_acquire(&self) -> Option<AimdPermit> {
        self.inner.sem.try_acquire(1).then(|| self.permit())
    }

    fn permit(&self) -> AimdPermit {
        let inner = &self.inner;
        let in_flight = inner.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        let limit = inner.window.limit();
        AimdPermit {
            inner: inner.clone(),
            epoch: inner.window.epoch(),
            start: Instant::now(),
            utilized: in_flight * 2 >= limit,
            in_flight_at_issue: in_flight,
            limit_at_issue: limit,
        }
    }

    /// Move the limit to `target` (clamped to the configured
    /// `[min_limit, max_limit]`), adding or removing permits to match: an
    /// outside controller's decision, not a congestion signal, so the
    /// decrease epoch is untouched. Shrinking below the permits in flight
    /// never over-admits (the removal becomes debt, see [`ElasticSemaphore`]).
    /// Returns the limit now in force.
    pub fn set_limit(&self, target: usize) -> usize {
        let inner = &self.inner;
        inner.window.set_limit(
            target,
            inner.cfg.min_limit,
            inner.cfg.max_limit,
            |delta| inner.sem.give(delta),
            |delta| inner.sem.take(delta),
        )
    }

    /// Hand growth to an outside controller (`true`): successes then neither
    /// raise the limit additively nor run slow start. Multiplicative
    /// decrease on throttle, timeout or latency inflation is unchanged.
    pub fn set_external_growth(&self, on: bool) {
        self.inner.external_growth.store(on, Ordering::Release);
    }

    /// Whether an outside controller owns growth.
    pub fn external_growth(&self) -> bool {
        self.inner.external_growth.load(Ordering::Acquire)
    }

    /// Handles currently referring to the limiter's state (clones and
    /// permits). The endpoint registry compares it with the references it
    /// holds itself (its own, and the tuner's).
    pub fn handles(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Whether this handle is the only one referring to the limiter's state
    /// (no clone and no permit outstanding). The endpoint registry evicts a
    /// limiter only then, so a task waiting in [`AimdLimiter::acquire`] keeps
    /// its limiter registered (ADR-0004 §4, F-a0-002).
    pub fn is_unshared(&self) -> bool {
        Arc::strong_count(&self.inner) == 1
    }

    /// The learned state worth keeping when the limiter is dropped (the
    /// endpoint registry's cold store).
    pub fn learned(&self) -> AimdLearned {
        AimdLearned {
            limit: self.limit(),
            decreases: self.inner.window.epoch(),
            successes: self.inner.window.successes(),
            slow_start_over: self.inner.window.epoch() > 0
                || self.inner.cfg.slow_start_threshold == 0,
        }
    }

    /// Run `fut` under a permit and report its outcome via
    /// [`Outcome::from_result`].
    pub async fn run<T, Fut>(&self, fut: Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let permit = self.acquire().await;
        let res = fut.await;
        permit.record(&res);
        res
    }
}

impl Inner {
    fn on_success(&self, epoch: u64, latency: Duration, utilized: bool) {
        if self.latency_inflated(latency) {
            self.decrease(epoch, "latency inflation");
            return;
        }
        if !utilized || self.external_growth.load(Ordering::Acquire) {
            return;
        }
        self.window.count_success(self.cfg.max_limit, |limit| {
            self.sem.give(1);
            tracing::trace!(limit, "aimd increase");
        });
    }

    fn decrease(&self, epoch: u64, reason: &'static str) {
        // Only one decrease per epoch (`Window::decrease`); the permits
        // above the new limit are removed right after its CAS.
        let won = self.window.decrease(
            epoch,
            self.cfg.backoff_ratio,
            self.cfg.min_limit,
            |from, to| {
                self.sem.take(from - to);
                tracing::debug!(from, to, reason, "aimd decrease");
            },
        );
        if !won {
            return;
        }
        // New latency evidence must accumulate before the next latency-based
        // decrease.
        self.lat_short
            .store(self.lat_long.load(Ordering::Acquire), Ordering::Release);
    }

    /// Update the latency averages; true when the sample indicates inflation.
    fn latency_inflated(&self, latency: Duration) -> bool {
        let Some(tol) = self.cfg.latency_tolerance else {
            return false;
        };
        let us = latency.as_secs_f64() * 1e6;
        let n = self
            .samples
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .map_or(u32::MAX, |n| n + 1);
        let long = ewma(&self.lat_long, us, ALPHA_LONG);
        let short = ewma(&self.lat_short, us, ALPHA_SHORT);
        let floor = self.cfg.latency_floor.as_secs_f64() * 1e6;
        n >= self.cfg.latency_warmup && short > long * tol && short - long > floor
    }
}

/// What an [`AimdLimiter`] has learned, kept by the endpoint registry when
/// the limiter is evicted ([`AimdLimiter::learned`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AimdLearned {
    /// The limit at eviction.
    pub limit: usize,
    /// Decreases so far (the decrease epoch).
    pub decreases: u64,
    /// Successes counted toward the next increase.
    pub successes: usize,
    /// Slow start is over for good: this limiter decreased, or it was built
    /// without slow start (`slow_start_threshold == 0`, which the endpoint
    /// registry also sets for a host restored after a decrease). Unlike
    /// `decreases` (this limiter's own epoch, 0 again after a restore) it
    /// survives any number of evict/restore cycles, so a host that once
    /// congested never doubles again.
    pub slow_start_over: bool,
}

/// A slot in an [`AimdLimiter`]. Report how the request ended with one of
/// the consuming methods; dropping it without reporting counts as
/// [`Outcome::Dropped`].
#[must_use = "a permit is released as soon as it is dropped"]
pub struct AimdPermit {
    inner: Arc<Inner>,
    epoch: u64,
    start: Instant,
    utilized: bool,
    in_flight_at_issue: usize,
    limit_at_issue: usize,
}

impl fmt::Debug for AimdPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AimdPermit")
            .field("epoch", &self.epoch)
            .field("elapsed", &self.start.elapsed())
            .finish()
    }
}

impl AimdPermit {
    /// Requests holding a permit of this limiter right after this one was
    /// granted (counting itself).
    pub fn in_flight_at_issue(&self) -> usize {
        self.in_flight_at_issue
    }

    /// The limiter's limit when this permit was granted.
    pub fn limit_at_issue(&self) -> usize {
        self.limit_at_issue
    }

    /// When the permit was granted (tokio's clock).
    pub fn issued_at(&self) -> Instant {
        self.start
    }

    /// The request succeeded; latency is measured from acquisition.
    pub fn success(self) {
        let latency = self.start.elapsed();
        self.success_with_latency(latency);
    }

    /// The request succeeded with the given latency (e.g. time to first byte).
    pub fn success_with_latency(self, latency: Duration) {
        self.inner.on_success(self.epoch, latency, self.utilized);
    }

    /// The endpoint signalled overload.
    pub fn throttled(self) {
        self.inner.decrease(self.epoch, "throttled");
    }

    /// No load signal (cancelled or unrelated failure).
    pub fn dropped(self) {}

    /// Report an explicit outcome.
    pub fn report(self, outcome: Outcome) {
        match outcome {
            Outcome::Success => self.success(),
            Outcome::Throttled => self.throttled(),
            Outcome::Dropped => self.dropped(),
        }
    }

    /// Report the outcome of `res` via [`Outcome::from_result`].
    pub fn record<T>(self, res: &Result<T>) {
        self.report(Outcome::from_result(res));
    }
}

impl Drop for AimdPermit {
    fn drop(&mut self) {
        self.inner.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.inner.sem.give(1);
    }
}

#[cfg(test)]
mod tests {
    use fsfast_core::Error;

    use super::*;

    fn cfg(min: usize, initial: usize, max: usize) -> AimdConfig {
        AimdConfig {
            min_limit: min,
            initial_limit: initial,
            max_limit: max,
            backoff_ratio: 0.5,
            latency_tolerance: None,
            ..AimdConfig::default()
        }
    }

    #[test]
    fn normalizes_config() {
        let l = AimdLimiter::new(AimdConfig {
            min_limit: 0,
            initial_limit: 1000,
            max_limit: 10,
            backoff_ratio: 7.0,
            latency_tolerance: Some(0.5),
            ..AimdConfig::default()
        });
        let c = l.config();
        assert_eq!((c.min_limit, c.initial_limit, c.max_limit), (1, 10, 10));
        assert_eq!(c.backoff_ratio, 0.7);
        assert_eq!(c.latency_tolerance, None);
        assert_eq!(l.limit(), 10);
        assert_eq!(l.available(), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn enforces_limit() {
        let l = AimdLimiter::new(cfg(1, 2, 10));
        let a = l.acquire().await;
        let b = l.acquire().await;
        assert!(l.try_acquire().is_none());
        let l2 = l.clone();
        let waiter = tokio::spawn(async move { l2.acquire().await.dropped() });
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(!waiter.is_finished());
        assert_eq!(l.in_flight(), 2);
        a.dropped();
        waiter.await.unwrap();
        b.dropped();
        assert_eq!(l.in_flight(), 0);
        assert_eq!(l.available(), 2);
    }

    #[tokio::test]
    async fn additive_increase_needs_utilization() {
        let l = AimdLimiter::new(cfg(1, 4, 6));
        // Fully utilized: hold all permits, complete them, repeat. Permits
        // acquired while less than half the limit is in use do not count, so
        // 3 of every 4 successes count here and the limit grows in round 2.
        for _ in 0..2 {
            let permits: Vec<_> = (0..l.limit()).map(|_| l.try_acquire().unwrap()).collect();
            for p in permits {
                p.success();
            }
        }
        assert_eq!(l.limit(), 5);
        // Capped at max.
        for _ in 0..10 {
            let permits: Vec<_> = (0..l.limit()).map(|_| l.try_acquire().unwrap()).collect();
            permits.into_iter().for_each(AimdPermit::success);
        }
        assert_eq!(l.limit(), 6);
        assert_eq!(l.available(), 6);

        // Under-utilized (one request at a time with limit 6): no growth.
        let l = AimdLimiter::new(cfg(1, 6, 100));
        for _ in 0..100 {
            l.acquire().await.success();
        }
        assert_eq!(l.limit(), 6);
    }

    /// Hold every permit, then complete them all as successes (a fully
    /// utilized round trip).
    fn full_round(l: &AimdLimiter) {
        let permits: Vec<_> = (0..l.limit()).map(|_| l.try_acquire().unwrap()).collect();
        permits.into_iter().for_each(AimdPermit::success);
    }

    #[test]
    fn slow_start_is_off_by_default() {
        assert_eq!(AimdConfig::default().slow_start_threshold, 0);
        let l = AimdLimiter::new(cfg(1, 4, 64));
        assert!(!l.in_slow_start());
        full_round(&l);
        assert_eq!(l.limit(), 4, "additive: 3 counted successes < 4");
    }

    /// Slow start until the first decrease, then additive increase; the
    /// limit never passes `max_limit` and the permits follow it.
    #[tokio::test]
    async fn slow_start_until_the_first_decrease() {
        let l = AimdLimiter::new(AimdConfig {
            slow_start_threshold: usize::MAX,
            ..cfg(1, 4, 64)
        });
        assert!(l.in_slow_start());
        // Holding all 4: permits 2..=4 are utilized (in_flight * 2 >=
        // limit), each adds one.
        full_round(&l);
        assert_eq!(l.limit(), 7);
        let mut rounds = 1;
        while l.limit() < 64 {
            full_round(&l);
            rounds += 1;
            assert!(
                rounds <= 8,
                "slow start too slow: {} after {rounds}",
                l.limit()
            );
        }
        // 4 -> 7 -> 11 -> 17 -> 26 -> 40 -> 61 -> 64 (capped).
        assert_eq!(rounds, 7);
        full_round(&l);
        assert_eq!((l.limit(), l.available()), (64, 64), "capped at max");

        l.try_acquire().unwrap().throttled();
        assert_eq!(l.limit(), 32);
        assert!(!l.in_slow_start());
        // Additive now: a round counts 17 (permits 16..=32) < 32.
        full_round(&l);
        assert_eq!(l.limit(), 32);
        full_round(&l);
        assert_eq!(l.limit(), 33);
        assert_eq!(l.available(), 33);
    }

    /// Slow start stops at the threshold even when the maximum is higher
    /// (the S3 case: start 64, maximum 256): from there, additive.
    #[tokio::test]
    async fn slow_start_hands_over_at_the_threshold() {
        let l = AimdLimiter::new(AimdConfig {
            slow_start_threshold: 16,
            ..cfg(1, 4, 256)
        });
        // 4 -> 7 -> 11 -> 16 (17 without the threshold).
        for _ in 0..3 {
            full_round(&l);
        }
        assert_eq!(l.limit(), 16);
        assert!(!l.in_slow_start());
        // Additive: a full round counts 9 (permits 8..=16) < 16.
        full_round(&l);
        assert_eq!(l.limit(), 16);
        full_round(&l);
        assert_eq!(l.limit(), 17);
        // A start at or above the threshold never slow-starts.
        let l = AimdLimiter::new(AimdConfig {
            slow_start_threshold: 4,
            ..cfg(1, 4, 256)
        });
        assert!(!l.in_slow_start());
        full_round(&l);
        assert_eq!(l.limit(), 4);
    }

    /// An app that keeps few requests in flight does not slow-start the
    /// limit far above them (the utilization gate still applies).
    #[tokio::test]
    async fn slow_start_needs_utilization() {
        let l = AimdLimiter::new(AimdConfig {
            slow_start_threshold: usize::MAX,
            ..cfg(1, 6, 256)
        });
        // One round first: only slow start reaches 10 here (permits 3..=6
        // are utilized and each adds one; additive growth would count 4 < 6
        // and stay at 6), so the test also fails if slow start is broken,
        // not only if the utilization gate is.
        let held: Vec<_> = (0..6).map(|_| l.try_acquire().unwrap()).collect();
        held.into_iter().for_each(AimdPermit::success);
        assert_eq!(l.limit(), 10, "slow start: 6 + 4 utilized successes");
        for _ in 0..1000 {
            let held: Vec<_> = (0..6).map(|_| l.try_acquire().unwrap()).collect();
            held.into_iter().for_each(AimdPermit::success);
        }
        // 6 -> 10 -> 12 -> 13; at 13, 6 * 2 < 13: no permit counts.
        assert_eq!(
            l.limit(),
            13,
            "6 in flight count only up to limit 2 * 6 + 1"
        );
    }

    #[tokio::test]
    async fn multiplicative_decrease_once_per_epoch() {
        let l = AimdLimiter::new(cfg(2, 16, 64));
        let old: Vec<_> = (0..4).map(|_| l.try_acquire().unwrap()).collect();
        let mut old = old.into_iter();
        old.next().unwrap().throttled();
        assert_eq!(l.limit(), 8);
        // Other requests from the same window do not shrink it again.
        old.next().unwrap().throttled();
        old.next().unwrap().report(Outcome::Throttled);
        assert_eq!(l.limit(), 8);
        // A request started after the decrease does.
        l.try_acquire().unwrap().throttled();
        assert_eq!(l.limit(), 4);
        l.try_acquire().unwrap().throttled();
        l.try_acquire().unwrap().throttled();
        l.try_acquire().unwrap().throttled();
        assert_eq!(l.limit(), 2, "never below min");
        old.next().unwrap().dropped();
        assert_eq!(l.in_flight(), 0);
        assert_eq!(l.available(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn decrease_while_permits_are_held() {
        let l = AimdLimiter::new(cfg(1, 8, 8));
        let mut held: Vec<_> = (0..8).map(|_| l.try_acquire().unwrap()).collect();
        assert!(l.try_acquire().is_none());
        // A fresh-epoch throttle from one of the held permits halves the limit.
        held.pop().unwrap().throttled();
        assert_eq!(l.limit(), 4);
        // 7 still in flight against a limit of 4: nothing new may start until
        // in_flight drops below 4.
        for _ in 0..3 {
            held.pop().unwrap().dropped();
            assert!(l.try_acquire().is_none(), "in flight {}", l.in_flight());
        }
        assert_eq!(l.in_flight(), 4);
        held.pop().unwrap().dropped();
        let p = l.try_acquire().expect("below the limit again");
        drop(p);
        drop(held);
        assert_eq!(l.in_flight(), 0);
        assert_eq!(l.available(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn latency_inflation_decreases() {
        let l = AimdLimiter::new(AimdConfig {
            min_limit: 1,
            initial_limit: 10,
            max_limit: 10,
            backoff_ratio: 0.5,
            latency_tolerance: Some(2.0),
            latency_floor: Duration::from_millis(1),
            latency_warmup: 10,
            slow_start_threshold: 0,
        });
        for _ in 0..50 {
            l.acquire()
                .await
                .success_with_latency(Duration::from_millis(10));
        }
        assert_eq!(l.limit(), 10);
        // Latency jumps 5x: the short-term average crosses 2x quickly.
        let mut decreased_after = None;
        for i in 0..20 {
            l.acquire()
                .await
                .success_with_latency(Duration::from_millis(50));
            if l.limit() < 10 {
                decreased_after = Some(i);
                break;
            }
        }
        assert!(
            decreased_after.is_some_and(|i| i < 10),
            "{decreased_after:?}"
        );
        assert_eq!(l.limit(), 5);

        // Disabled tolerance: no decrease.
        let l = AimdLimiter::new(cfg(1, 10, 10));
        for _ in 0..50 {
            l.acquire()
                .await
                .success_with_latency(Duration::from_millis(10));
        }
        for _ in 0..50 {
            l.acquire()
                .await
                .success_with_latency(Duration::from_secs(5));
        }
        assert_eq!(l.limit(), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn measured_latency_uses_tokio_clock() {
        let l = AimdLimiter::new(AimdConfig {
            latency_warmup: 1,
            ..cfg(1, 4, 4)
        });
        let p = l.acquire().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        p.success();
        assert_eq!(l.limit(), 4);
    }

    #[tokio::test]
    async fn run_classifies_results() {
        let l = AimdLimiter::new(cfg(1, 8, 8));
        assert_eq!(l.run(async { Ok(1) }).await.unwrap(), 1);
        assert_eq!(l.limit(), 8);
        let e = l
            .run(async { Err::<(), _>(Error::not_found("x")) })
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(l.limit(), 8, "neutral errors do not decrease");
        let _ = l.run(async { Err::<(), _>(Error::timeout("t")) }).await;
        assert_eq!(l.limit(), 4);
        let _ = l
            .run(async { Err::<(), _>(Error::new(ErrorKind::Throttled, "slow")) })
            .await;
        assert_eq!(l.limit(), 2);
        assert_eq!(l.in_flight(), 0);
        assert_eq!(Outcome::from_result::<()>(&Ok(())), Outcome::Success);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_stress_keeps_accounting_consistent() {
        let l = AimdLimiter::new(cfg(2, 8, 32));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for t in 0..16 {
            let l = l.clone();
            let max_seen = max_seen.clone();
            tasks.push(tokio::spawn(async move {
                for i in 0..300u32 {
                    let p = l.acquire().await;
                    max_seen.fetch_max(l.in_flight(), Ordering::Relaxed);
                    tokio::task::yield_now().await;
                    match (i + t) % 50 {
                        0 => p.throttled(),
                        1 => p.dropped(),
                        _ => p.success(),
                    }
                }
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(l.in_flight(), 0);
        let limit = l.limit();
        assert!((2..=32).contains(&limit));
        assert_eq!(l.available(), limit);
        assert!(max_seen.load(Ordering::Relaxed) <= 32);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(crate::proptest_cases(256)))]

        /// Under any sequence of acquisitions and outcomes the limit stays in
        /// `[min, max]`, a throttle never raises it, no new permit is handed
        /// out while `limit` or more are held (also right after a decrease),
        /// and once everything is released exactly `limit` permits are free.
        #[test]
        fn accounting_survives_any_outcome_sequence(
            min in 1usize..4,
            initial in 1usize..20,
            max in 1usize..24,
            steps in proptest::collection::vec((0u8..6, 0usize..8), 1..200),
        ) {
            let l = AimdLimiter::new(cfg(min, initial, max));
            let c = l.config().clone();
            let mut held: Vec<AimdPermit> = Vec::new();
            for (action, n) in steps {
                match action {
                    0 | 1 => {
                        while let Some(p) = l.try_acquire() {
                            held.push(p);
                            if held.len() > n { break; }
                        }
                    }
                    _ if held.is_empty() => {}
                    2 => held.remove(n % held.len()).success(),
                    3 => {
                        let before = l.limit();
                        held.remove(n % held.len()).throttled();
                        proptest::prop_assert!(l.limit() >= c.min_limit);
                        proptest::prop_assert!(l.limit() <= before);
                    }
                    4 => held.remove(n % held.len()).dropped(),
                    _ => drop(held.remove(n % held.len())),
                }
                let limit = l.limit();
                proptest::prop_assert!((c.min_limit..=c.max_limit).contains(&limit));
                proptest::prop_assert_eq!(l.in_flight(), held.len());
                // New permits only while below the limit.
                if l.try_acquire().is_some() {
                    proptest::prop_assert!(held.len() < limit, "{} held, limit {}", held.len(), limit);
                }
            }
            drop(held);
            proptest::prop_assert_eq!(l.in_flight(), 0);
            proptest::prop_assert_eq!(l.available(), l.limit());
        }
    }

    /// Shrinking below the permits in flight never over-admits: the removal
    /// is debt, repaid as permits return, and `available()` recovers to the
    /// new limit afterwards.
    #[test]
    fn set_limit_while_permits_held_uses_debt() {
        let l = AimdLimiter::new(cfg(1, 8, 16));
        let mut held: Vec<_> = (0..8).map(|_| l.try_acquire().unwrap()).collect();
        assert_eq!(l.set_limit(3), 3);
        assert_eq!(l.limit(), 3);
        assert!(l.try_acquire().is_none());
        // 8 in flight against 3: nothing new until in_flight drops below 3.
        while held.len() > 3 {
            held.pop().unwrap().dropped();
            assert!(l.try_acquire().is_none(), "in flight {}", l.in_flight());
        }
        held.pop().unwrap().dropped();
        let p = l.try_acquire().expect("below the limit again");
        assert_eq!(l.in_flight(), 3);
        assert!(l.try_acquire().is_none(), "never above the new limit");
        drop(p);
        drop(held);
        assert_eq!((l.in_flight(), l.available()), (0, 3));
        // And growing again hands the permits back.
        assert_eq!(l.set_limit(10), 10);
        assert_eq!(l.available(), 10);
    }

    /// While an outside controller owns growth, utilized successes leave the
    /// limit alone: no additive increase and no slow start, whether the
    /// limit is below or above the slow-start threshold.
    #[test]
    fn external_growth_stops_additive_increase_and_slow_start() {
        for threshold in [0usize, 16, usize::MAX] {
            for start in [4usize, 20] {
                let l = AimdLimiter::new(AimdConfig {
                    slow_start_threshold: threshold,
                    ..cfg(1, start, 256)
                });
                l.set_external_growth(true);
                assert!(l.external_growth());
                for _ in 0..10 {
                    full_round(&l);
                }
                assert_eq!(
                    l.limit(),
                    start,
                    "threshold {threshold}, start {start}: limit moved on success"
                );
                assert_eq!(l.available(), start);
            }
        }
        // Control: native growth does move it (so the loop above could fail).
        let l = AimdLimiter::new(AimdConfig {
            slow_start_threshold: usize::MAX,
            ..cfg(1, 4, 256)
        });
        full_round(&l);
        assert!(l.limit() > 4);
        // Giving growth back resumes it.
        let l = AimdLimiter::new(cfg(1, 4, 256));
        l.set_external_growth(true);
        full_round(&l);
        l.set_external_growth(false);
        for _ in 0..3 {
            full_round(&l);
        }
        assert!(l.limit() > 4);
    }

    /// Throttle decreases are untouched by external growth.
    #[test]
    fn external_growth_keeps_throttle_decrease() {
        let l = AimdLimiter::new(cfg(1, 8, 64));
        l.set_external_growth(true);
        l.try_acquire().unwrap().throttled();
        assert_eq!(l.limit(), 4);
        assert_eq!(l.available(), 4);
        // Still no growth afterwards.
        for _ in 0..5 {
            full_round(&l);
        }
        assert_eq!(l.limit(), 4);
    }

    /// `set_limit` is a deliberate move, not a congestion signal: a permit
    /// issued before it can still decrease the limit once.
    #[test]
    fn set_limit_does_not_bump_the_epoch() {
        let l = AimdLimiter::new(cfg(1, 8, 64));
        let before = l.try_acquire().unwrap();
        assert_eq!(l.set_limit(16), 16);
        before.throttled();
        assert_eq!(l.limit(), 8, "the pre-move permit still decreases once");
        // A second throttle from the same (now older) epoch does not.
        let again = l.try_acquire().unwrap();
        again.throttled();
        assert_eq!(l.limit(), 4, "new epoch after the first decrease");
        // Control: epoch moves only on decrease, so permits acquired after a
        // pure set_limit share the epoch of those acquired before it.
        let l = AimdLimiter::new(cfg(1, 8, 64));
        let a = l.try_acquire().unwrap();
        l.set_limit(12);
        let b = l.try_acquire().unwrap();
        a.throttled();
        assert_eq!(l.limit(), 6);
        b.throttled();
        assert_eq!(l.limit(), 6, "same epoch: one decrease only");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(crate::proptest_cases(256)))]

        /// After any mix of `set_limit`, increases (successes) and
        /// decreases (throttles), once everything is released exactly
        /// `limit` permits are free and the limit is inside the bounds.
        #[test]
        fn permits_equal_limit_after_any_sequence_of_set_increase_decrease(
            initial in 1usize..16,
            steps in proptest::collection::vec((0u8..5, 0usize..40), 1..150),
        ) {
            let l = AimdLimiter::new(cfg(2, initial.max(2), 24));
            let c = l.config().clone();
            let mut held: Vec<AimdPermit> = Vec::new();
            for (action, n) in steps {
                match action {
                    0 => { l.set_limit(n); }
                    1 => { if let Some(p) = l.try_acquire() { held.push(p); } }
                    2 if !held.is_empty() => {
                        let before = l.limit();
                        held.remove(n % held.len()).success();
                        if l.external_growth() {
                            proptest::prop_assert!(l.limit() <= before, "grew on success under external growth");
                        }
                    }
                    3 if !held.is_empty() => held.remove(n % held.len()).throttled(),
                    _ => l.set_external_growth(n % 2 == 0),
                }
                let limit = l.limit();
                proptest::prop_assert!((c.min_limit..=c.max_limit).contains(&limit));
                proptest::prop_assert_eq!(l.in_flight(), held.len());
            }
            drop(held);
            proptest::prop_assert_eq!(l.in_flight(), 0);
            proptest::prop_assert_eq!(l.available(), l.limit());
        }
    }

    #[test]
    fn permit_is_send() {
        fn check<T: Send + Sync + 'static>() {}
        check::<AimdPermit>();
        check::<AimdLimiter>();
    }
}
