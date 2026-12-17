//! Estimators (PLAN §4.9 "Estimators"): a bottleneck-bandwidth estimate
//! from backlogged samples only, the propagation delay, the single-stream
//! rate r1, an error-rate EWMA, and the per-epoch accumulator the
//! controllers read.
//!
//! The estimators follow BBR's app-limited rule: an observation that was
//! issued app-limited ([`Observation::app_limited`]) never raises or lowers
//! the bandwidth estimate.

use std::collections::{BTreeMap, VecDeque};

use super::objective::EpochCost;
use super::observe::{Micros, Observation, Signal};
use crate::stats::{OpKind, PriceClass};

/// Epochs the windowed max (BtlBw, r1) remembers.
pub const MAX_WINDOW_EPOCHS: u64 = 10;
/// Time window of the RTprop minimum.
pub const RTPROP_WINDOW: Micros = Micros(10_000_000);
/// Smallest body that gives an r1 sample.
pub const R1_MIN_BODY: u64 = 1 << 20;
/// Largest in-flight count (counting the request itself) that still gives
/// an r1 sample outside a probe-RTT phase.
pub const R1_MAX_IN_FLIGHT: u32 = 2;
/// Capacity of the per-epoch TTFB reservoir.
pub const TTFB_RESERVOIR: usize = 64;
/// EWMA weight of the app-limited fraction.
pub const EWMA_ALPHA: f64 = 0.1;
/// EWMA weight of the failure rates: about the last hundred requests, so
/// one failure moves them by 1% and the controllers' 1% thresholds mean
/// something.
pub const ERROR_ALPHA: f64 = 0.01;
/// Default length of a rate bucket.
pub const DEFAULT_EPOCH: Micros = Micros(1_000_000);

/// Closed buckets the BtlBw maximum looks at.
const RING_BUCKETS: usize = 10;
const MAX_INTERVALS: usize = 256;

/// Maximum over the last `window` epochs, keyed by epoch index.
#[derive(Debug, Clone)]
pub struct WindowedMax {
    window: u64,
    q: VecDeque<(u64, f64)>,
}

impl WindowedMax {
    /// A filter that forgets samples `window` epochs old.
    pub fn new(window: u64) -> Self {
        WindowedMax {
            window,
            q: VecDeque::new(),
        }
    }

    /// Add `v` as a sample of `epoch` (non-finite values are ignored).
    pub fn push(&mut self, epoch: u64, v: f64) {
        if !v.is_finite() {
            return;
        }
        while self.q.back().is_some_and(|&(_, b)| b <= v) {
            self.q.pop_back();
        }
        self.q.push_back((epoch, v));
        while self
            .q
            .front()
            .is_some_and(|&(e, _)| e.saturating_add(self.window) <= epoch)
        {
            self.q.pop_front();
        }
    }

    /// The maximum of the samples younger than `window` epochs at `now`.
    pub fn max(&self, now: u64) -> Option<f64> {
        self.q
            .iter()
            .find(|&&(e, _)| e.saturating_add(self.window) > now)
            .map(|&(_, v)| v)
    }
}

/// Minimum over a sliding time window (a monotone deque).
#[derive(Debug, Clone)]
pub struct WindowedMin {
    window: Micros,
    q: VecDeque<(Micros, f64)>,
}

impl WindowedMin {
    /// A filter that forgets samples older than `window`.
    pub fn new(window: Micros) -> Self {
        WindowedMin {
            window,
            q: VecDeque::new(),
        }
    }

    /// Add `v` observed at `at` (non-finite values are ignored).
    pub fn push(&mut self, at: Micros, v: f64) {
        if !v.is_finite() {
            return;
        }
        while self.q.back().is_some_and(|&(_, b)| b >= v) {
            self.q.pop_back();
        }
        self.q.push_back((at, v));
        while self
            .q
            .front()
            .is_some_and(|&(t, _)| t.saturating_add(self.window) <= at)
        {
            self.q.pop_front();
        }
    }

    fn live(&self, now: Micros) -> Option<&(Micros, f64)> {
        self.q
            .iter()
            .find(|&&(t, _)| t.saturating_add(self.window) > now)
    }

    /// The minimum of the samples inside the window ending at `now`.
    pub fn min(&self, now: Micros) -> Option<f64> {
        self.live(now).map(|&(_, v)| v)
    }

    /// How long ago the current minimum was observed.
    pub fn age(&self, now: Micros) -> Option<Micros> {
        self.live(now).map(|&(t, _)| now.saturating_sub(t))
    }
}

/// Most buckets one transfer is credited into (older ones are dropped).
const MAX_SPAN_BUCKETS: u64 = 4096;

/// Delivered bytes per time bucket. A transfer's bytes are credited
/// uniformly over its whole body interval, however many buckets that spans,
/// so a transfer much longer than the BtlBw window neither spikes one bucket
/// nor goes missing from the buckets it covered.
#[derive(Debug, Clone)]
pub struct RateRing {
    epoch: Micros,
    /// Bucket index to (bytes credited, flagged backlogged).
    buckets: BTreeMap<u64, (f64, bool)>,
    /// Buckets below this index are forgotten.
    floor: u64,
}

impl RateRing {
    /// A ring of buckets of length `epoch` (at least 1 microsecond).
    pub fn new(epoch: Micros) -> Self {
        RateRing {
            epoch: Micros(epoch.0.max(1)),
            buckets: BTreeMap::new(),
            floor: 0,
        }
    }

    fn slot(&mut self, idx: u64) -> Option<&mut (f64, bool)> {
        if idx < self.floor {
            return None;
        }
        Some(self.buckets.entry(idx).or_insert((0.0, false)))
    }

    fn advance_floor(&mut self, newest: u64) {
        let floor = newest.saturating_sub(MAX_SPAN_BUCKETS);
        if floor > self.floor {
            self.floor = floor;
            self.buckets = self.buckets.split_off(&floor);
        }
    }

    /// Credit `bytes` uniformly over `[start, end]`.
    pub fn credit(&mut self, start: Micros, end: Micros, bytes: u64) {
        let e = self.epoch.0;
        let end = end.max(start);
        let (first, last) = (start.0 / e, end.0 / e);
        let span = end.0 - start.0;
        self.advance_floor(last);
        if span == 0 {
            if let Some(s) = self.slot(last) {
                s.0 += bytes as f64;
            }
            return;
        }
        for idx in first.max(self.floor)..=last {
            let lo = start.0.max(idx * e);
            let hi = end.0.min((idx + 1) * e);
            if hi > lo
                && let Some(s) = self.slot(idx)
            {
                s.0 += bytes as f64 * (hi - lo) as f64 / span as f64;
            }
        }
    }

    /// Flag every bucket that the body interval `[start, end]` covers as
    /// backlogged.
    pub fn set_backlogged(&mut self, start: Micros, end: Micros) {
        let e = self.epoch.0;
        let first = start.0 / e;
        let last = end.0.saturating_sub(1).max(start.0) / e;
        for idx in first.max(last.saturating_sub(MAX_SPAN_BUCKETS))..=last {
            if let Some(s) = self.slot(idx) {
                s.1 = true;
            }
        }
    }

    /// Bytes credited to bucket `idx` (zero if it has aged out).
    pub fn bytes_in_bucket(&self, idx: u64) -> f64 {
        self.buckets.get(&idx).map_or(0.0, |s| s.0)
    }

    /// The best rate in bytes per second of a bucket flagged backlogged
    /// among the ten closed before `horizon`'s bucket. The caller sets the
    /// horizon far enough behind the newest completion that every transfer
    /// covering those buckets has been credited.
    pub fn btlbw(&self, horizon: Micros) -> Option<f64> {
        let cur = horizon.0 / self.epoch.0;
        let secs = self.epoch.as_secs_f64();
        self.buckets
            .range(cur.saturating_sub(RING_BUCKETS as u64)..cur)
            .filter(|(_, s)| s.1)
            .map(|(_, s)| s.0 / secs)
            .fold(None, |m: Option<f64>, r| Some(m.map_or(r, |m| m.max(r))))
    }
}

/// Union of intervals kept sorted and disjoint; bounded by merging the two
/// neighbours with the smallest gap (which slightly overstates coverage).
fn add_interval(v: &mut Vec<(u64, u64)>, mut s: u64, mut e: u64) {
    if e <= s {
        return;
    }
    let i = v.partition_point(|&(_, ve)| ve < s);
    let mut j = i;
    while j < v.len() && v[j].0 <= e {
        s = s.min(v[j].0);
        e = e.max(v[j].1);
        j += 1;
    }
    v.splice(i..j, [(s, e)]);
    while v.len() > MAX_INTERVALS {
        let k = (0..v.len() - 1)
            .min_by_key(|&k| v[k + 1].0 - v[k].1)
            .unwrap_or(0);
        v[k].1 = v[k + 1].1;
        v.remove(k + 1);
    }
}

fn quantile(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    Some(sorted[rank - 1])
}

/// What one epoch looked like, from [`EpochAcc::close`].
#[derive(Debug, Clone, PartialEq)]
pub struct EpochSummary {
    /// Epoch start.
    pub start: Micros,
    /// Epoch end.
    pub end: Micros,
    /// Requests issued.
    pub issued: u64,
    /// Requests completed.
    pub completed: u64,
    /// Completed requests that were not app-limited.
    pub backlogged: u64,
    /// Completed requests that were app-limited.
    pub app_limited: u64,
    /// Useful units of every completed request, app-limited ones included:
    /// what the application got done in the epoch.
    pub completed_units: u64,
    /// Completed requests by price class.
    pub by_class: [u64; PriceClass::COUNT],
    /// Failed requests by [`Signal`] (index `Signal::index`).
    pub errors: [u64; Signal::COUNT],
    /// Share of the epoch's wall time covered by backlogged requests.
    pub backlogged_fraction: f64,
    /// Whether any request saw the endpoint at least half full.
    pub utilized: bool,
    /// Median TTFB of backlogged bodyless requests, seconds.
    pub ttfb_median: Option<f64>,
    /// p99 TTFB of the same requests, seconds.
    pub ttfb_p99: Option<f64>,
    /// Cost components of the epoch: backlogged requests only, so the
    /// numerator (backlogged time) and the denominator agree. `by_class`
    /// and `completed` count every request.
    pub cost: EpochCost,
}

/// Accumulates one epoch of observations.
#[derive(Debug, Clone)]
pub struct EpochAcc {
    start: Micros,
    issued: u64,
    completed: u64,
    backlogged: u64,
    app_limited: u64,
    completed_units: u64,
    by_class: [u64; PriceClass::COUNT],
    /// Requests by class that count towards the cost (backlogged only).
    cost_by_class: [u64; PriceClass::COUNT],
    errors: [u64; Signal::COUNT],
    useful_units: u64,
    useful_bytes: u64,
    fetched_bytes: u64,
    utilized: bool,
    intervals: Vec<(u64, u64)>,
    ttfbs: Vec<f64>,
    ttfb_seen: usize,
}

impl EpochAcc {
    /// When the epoch being accumulated started.
    pub fn start(&self) -> Micros {
        self.start
    }

    /// An empty accumulator for an epoch starting at `start`.
    pub fn new(start: Micros) -> Self {
        EpochAcc {
            start,
            issued: 0,
            completed: 0,
            backlogged: 0,
            app_limited: 0,
            completed_units: 0,
            by_class: [0; PriceClass::COUNT],
            cost_by_class: [0; PriceClass::COUNT],
            errors: [0; Signal::COUNT],
            useful_units: 0,
            useful_bytes: 0,
            fetched_bytes: 0,
            utilized: false,
            intervals: Vec::new(),
            ttfbs: Vec::new(),
            ttfb_seen: 0,
        }
    }

    /// Count a request that was issued.
    pub fn note_issued(&mut self) {
        self.issued += 1;
    }

    /// Fold in a completed request.
    pub fn observe(&mut self, o: &Observation) {
        self.completed += 1;
        self.completed_units += o.useful_units();
        self.by_class[o.class as usize] += 1;
        if !o.ok || o.signal != Signal::None {
            self.errors[o.signal.index()] += 1;
        }
        if o.limit_at_issue > 0
            && u64::from(o.in_flight_at_issue) * 2 >= u64::from(o.limit_at_issue)
        {
            self.utilized = true;
        }
        if o.app_limited() {
            // App-limited requests never enter the cost: its numerator is
            // backlogged time, so counting their units or requests would make
            // any epoch with spare traffic look cheaper (PLAN: cost is
            // "computed from requests issued while backlogged").
            self.app_limited += 1;
            return;
        }
        self.backlogged += 1;
        self.cost_by_class[o.class as usize] += 1;
        self.useful_units += o.useful_units();
        if o.ok {
            self.useful_bytes += o.payload_bytes();
        }
        self.fetched_bytes += o.bytes_in;
        add_interval(&mut self.intervals, o.issued_at.0.max(self.start.0), o.at.0);
        if o.bytes_out == 0
            && let Some(t) = o.ttfb
        {
            let v = t.as_secs_f64();
            if self.ttfbs.len() < TTFB_RESERVOIR {
                self.ttfbs.push(v);
            } else {
                // Ring of the most recent samples: deterministic, bounded.
                self.ttfbs[self.ttfb_seen % TTFB_RESERVOIR] = v;
            }
            self.ttfb_seen += 1;
        }
    }

    /// Close the epoch at `end`.
    pub fn close(self, end: Micros) -> EpochSummary {
        let (s, e) = (self.start.0, end.0.max(self.start.0));
        let covered: u64 = self
            .intervals
            .iter()
            .map(|&(a, b)| b.min(e).saturating_sub(a.max(s)))
            .sum();
        let wall = e - s;
        let backlogged_secs = Micros(covered).as_secs_f64();
        let mut sorted = self.ttfbs;
        sorted.sort_by(f64::total_cmp);
        let ttfb_median = quantile(&sorted, 0.5);
        let ttfb_p99 = quantile(&sorted, 0.99);
        EpochSummary {
            start: self.start,
            end: Micros(e),
            issued: self.issued,
            completed: self.completed,
            backlogged: self.backlogged,
            app_limited: self.app_limited,
            completed_units: self.completed_units,
            by_class: self.by_class,
            errors: self.errors,
            backlogged_fraction: if wall == 0 {
                0.0
            } else {
                covered as f64 / wall as f64
            },
            utilized: self.utilized,
            ttfb_median,
            ttfb_p99,
            cost: EpochCost {
                useful_units: self.useful_units,
                backlogged_secs,
                requests: self.cost_by_class,
                fetched_bytes: self.fetched_bytes,
                useful_bytes: self.useful_bytes,
                p99_ttfb_secs: ttfb_p99,
            },
        }
    }
}

/// A read-out of the [`Estimators`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstimatorSnapshot {
    /// Bottleneck bandwidth, bytes per second.
    pub btlbw: Option<f64>,
    /// Propagation delay (windowed minimum TTFB), seconds.
    pub rtprop: Option<f64>,
    /// How old the RTprop sample is.
    pub rtprop_age: Option<Micros>,
    /// Single-stream rate, bytes per second.
    pub r1: Option<f64>,
    /// How old the r1 sample is.
    pub r1_age: Option<Micros>,
    /// Whether at least one valid r1 sample exists.
    pub r1_confident: bool,
    /// EWMA of the failure rate (all failures).
    pub error_rate: f64,
    /// EWMA of the share of requests that were throttled.
    pub throttle_rate: f64,
    /// EWMA of the share of requests that failed for another reason.
    pub other_error_rate: f64,
    /// EWMA of the app-limited share of requests.
    pub app_limited_fraction: f64,
}

/// The estimators of one endpoint.
#[derive(Debug, Clone)]
pub struct Estimators {
    epoch: Micros,
    ring: RateRing,
    /// Time of the newest backlogged observation: the BtlBw clock. App
    /// limited observations never advance it.
    btlbw_clock: Micros,
    rtprop: WindowedMin,
    r1: WindowedMax,
    /// The newest valid r1 sample and when it was taken: the cache the
    /// snapshot falls back to when the windowed maximum has expired.
    r1_last: Option<(Micros, f64)>,
    longest: WindowedMin,
    now: Micros,
    error_rate: f64,
    throttle_rate: f64,
    other_error_rate: f64,
    app_limited_fraction: f64,
}

impl Estimators {
    /// Estimators with rate buckets and r1 epochs of length `epoch`.
    pub fn new(epoch: Micros) -> Self {
        let epoch = Micros(epoch.0.max(1));
        Estimators {
            epoch,
            ring: RateRing::new(epoch),
            btlbw_clock: Micros::ZERO,
            rtprop: WindowedMin::new(RTPROP_WINDOW),
            r1: WindowedMax::new(MAX_WINDOW_EPOCHS),
            r1_last: None,
            longest: WindowedMin::new(RTPROP_WINDOW),
            now: Micros::ZERO,
            error_rate: 0.0,
            throttle_rate: 0.0,
            other_error_rate: 0.0,
            app_limited_fraction: 0.0,
        }
    }

    /// Fold in a completed request; `probe_rtt_phase` is true while the
    /// scheduler holds the endpoint nearly idle to measure RTprop and r1.
    pub fn observe(&mut self, o: &Observation, probe_rtt_phase: bool) {
        self.now = self.now.max(o.at);
        let al = o.app_limited();
        let throttled = !o.ok && o.signal == Signal::Throttle;
        self.error_rate += ERROR_ALPHA * (f64::from(u8::from(!o.ok)) - self.error_rate);
        self.throttle_rate += ERROR_ALPHA * (f64::from(u8::from(throttled)) - self.throttle_rate);
        self.other_error_rate +=
            ERROR_ALPHA * (f64::from(u8::from(!o.ok && !throttled)) - self.other_error_rate);
        self.app_limited_fraction +=
            EWMA_ALPHA * (f64::from(u8::from(al)) - self.app_limited_fraction);

        if o.ok
            && o.bytes_out == 0
            && let Some(t) = o.ttfb
        {
            // The sample is the moment the first byte arrived.
            self.rtprop
                .push(o.issued_at.saturating_add(t), t.as_secs_f64());
        }

        if o.ok
            && o.op == OpKind::Read
            && o.bytes_in >= R1_MIN_BODY
            && let Some(ttfb) = o.ttfb
            && ((1..=R1_MAX_IN_FLIGHT).contains(&o.in_flight_at_issue) || probe_rtt_phase)
        {
            let body =
                o.at.saturating_sub(o.issued_at.saturating_add(ttfb))
                    .as_secs_f64();
            if body > 0.0 {
                let rate = o.bytes_in as f64 / body;
                self.r1.push(o.at.0 / self.epoch.0, rate);
                self.r1_last = Some((o.at, rate));
            }
        }

        if al {
            return;
        }
        self.btlbw_clock = self.btlbw_clock.max(o.at);
        if !o.ok {
            return;
        }
        let (start, bytes) = match o.op {
            OpKind::Read => (
                o.issued_at.saturating_add(o.ttfb.unwrap_or_default()),
                o.bytes_in,
            ),
            OpKind::Write => (o.issued_at, o.bytes_out),
            _ => return,
        };
        if bytes > 0 {
            self.ring.credit(start, o.at, bytes);
            self.ring.set_backlogged(start, o.at);
            self.longest
                .push(o.at, -o.at.saturating_sub(start).as_secs_f64());
        }
    }

    /// Whether at least one valid r1 sample exists.
    pub fn r1_confident(&self) -> bool {
        self.r1_last.is_some()
    }

    /// The current estimates.
    pub fn snapshot(&self) -> EstimatorSnapshot {
        // A bucket is settled once every transfer that can cover it has
        // completed: the clock minus the longest recent body.
        let longest = self
            .longest
            .min(self.btlbw_clock) // not `now`: app-limited samples must not move BtlBw
            .map_or(Micros::ZERO, |v| Micros((-v * 1e6).round() as u64));
        let horizon = self.btlbw_clock.saturating_sub(longest);
        let windowed = self.r1.max(self.now.0 / self.epoch.0);
        let (r1, r1_age) = match (windowed, self.r1_last) {
            (Some(v), Some((t, _))) => (Some(v), Some(self.now.saturating_sub(t))),
            // r1 is a cached rate, refreshed only when a low-concurrency
            // sample comes along: keep the newest one past the window.
            (None, Some((t, v))) => (Some(v), Some(self.now.saturating_sub(t))),
            (_, None) => (None, None),
        };
        EstimatorSnapshot {
            btlbw: self.ring.btlbw(horizon),
            rtprop: self.rtprop.min(self.now),
            rtprop_age: self.rtprop.age(self.now),
            r1,
            r1_age,
            r1_confident: self.r1_last.is_some(),
            error_rate: self.error_rate,
            throttle_rate: self.throttle_rate,
            other_error_rate: self.other_error_rate,
            app_limited_fraction: self.app_limited_fraction,
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::objective::Objective;
    use super::*;

    const S: u64 = 1_000_000;

    fn obs(issued: u64, at: u64) -> Observation {
        Observation {
            issued_at: Micros(issued),
            at: Micros(at),
            op: OpKind::Read,
            class: PriceClass::Get,
            ok: true,
            signal: Signal::None,
            retry_after: None,
            ttfb: Some(Micros(10_000)),
            bytes_in: 4 << 20,
            bytes_out: 0,
            in_flight_at_issue: 8,
            limit_at_issue: 8,
            waiter: true,
        }
    }

    #[test]
    fn windowed_max_forgets_after_ten_epochs() {
        let mut m = WindowedMax::new(10);
        assert_eq!(m.max(0), None);
        m.push(0, 5.0);
        assert_eq!(m.max(9), Some(5.0));
        assert_eq!(m.max(10), None);
        m.push(3, 2.0);
        m.push(4, 1.0);
        assert_eq!(m.max(9), Some(5.0));
        assert_eq!(m.max(10), Some(2.0));
        assert_eq!(m.max(13), Some(1.0));
        assert_eq!(m.max(14), None);
        m.push(20, f64::NAN);
        assert_eq!(m.max(20), None);
        m.push(20, 3.0);
        m.push(21, 7.0);
        assert_eq!(m.max(21), Some(7.0));
    }

    #[test]
    fn windowed_min_expires_after_window_and_reports_age() {
        let mut m = WindowedMin::new(Micros(10 * S));
        m.push(Micros(S), 0.5);
        m.push(Micros(2 * S), 0.7);
        assert_eq!(m.min(Micros(3 * S)), Some(0.5));
        assert_eq!(m.age(Micros(3 * S)), Some(Micros(2 * S)));
        // The minimum expires at 11 s; the later, larger sample remains.
        assert_eq!(m.min(Micros(10 * S)), Some(0.5));
        assert_eq!(m.min(Micros(11 * S)), Some(0.7));
        assert_eq!(m.age(Micros(11 * S)), Some(Micros(9 * S)));
        assert_eq!(m.min(Micros(12 * S)), None);
        assert_eq!(m.age(Micros(12 * S)), None);
        // A new smaller sample replaces older larger ones.
        m.push(Micros(13 * S), 0.9);
        m.push(Micros(14 * S), 0.2);
        assert_eq!(m.min(Micros(14 * S)), Some(0.2));
        assert_eq!(m.age(Micros(14 * S)), Some(Micros::ZERO));
    }

    #[test]
    fn rate_ring_spreads_a_transfer_over_its_body_interval() {
        let mut r = RateRing::new(Micros(S));
        // 3000 bytes over [0.5 s, 3.5 s]: 500, 1000, 1000, 500.
        r.credit(Micros(S / 2), Micros(3 * S + S / 2), 3000);
        let b: Vec<f64> = (0..4).map(|i| r.bytes_in_bucket(i)).collect();
        for (got, want) in b.iter().zip([500.0, 1000.0, 1000.0, 500.0]) {
            assert!((got - want).abs() < 1e-6, "{b:?}");
        }
        assert_eq!(r.btlbw(Micros(5 * S)), None, "nothing flagged");
        r.set_backlogged(Micros(2 * S + 1), Micros(2 * S + 2));
        // Bucket 2 closed at 3 s: 1000 B/s. Bucket 3 is still open.
        assert_eq!(r.btlbw(Micros(3 * S)), Some(1000.0));
        r.set_backlogged(Micros(3 * S + 1), Micros(3 * S + 2));
        assert_eq!(
            r.btlbw(Micros(3 * S + 2)),
            Some(1000.0),
            "open bucket ignored"
        );
        assert_eq!(r.btlbw(Micros(4 * S)), Some(1000.0));
        // Ages out after ten buckets.
        assert_eq!(
            r.btlbw(Micros(13 * S)),
            Some(500.0),
            "bucket 3 is the oldest left"
        );
        assert_eq!(r.btlbw(Micros(14 * S)), None);
        // A zero-length transfer lands in one bucket.
        let mut z = RateRing::new(Micros(S));
        z.credit(Micros(2 * S), Micros(2 * S), 10);
        assert_eq!(z.bytes_in_bucket(2), 10.0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn app_limited_samples_never_change_btlbw(
            base in proptest::collection::vec((0u64..20, 1u64..5, 1u64..16), 1..12),
            extra in proptest::collection::vec(
                (0u64..40, 0u64..5, 0u64..64, 1u32..9, any::<bool>(), any::<bool>(), any::<bool>()),
                0..30,
            ),
        ) {
            let mut e = Estimators::new(Micros(S));
            for &(at, dur, mib) in &base {
                let at = (at + dur) * S;
                let mut o = obs(at - dur * S, at);
                o.bytes_in = mib << 20;
                e.observe(&o, false);
            }
            let before = e.snapshot().btlbw;
            for &(at, dur, mib, in_flight, waiter, ok, write) in &extra {
                let at = (at + dur) * S;
                let mut o = obs(at.saturating_sub(dur * S), at);
                o.bytes_in = mib << 20;
                o.ok = ok;
                if write {
                    o.op = OpKind::Write;
                    o.bytes_out = mib << 20;
                    o.bytes_in = 0;
                }
                o.in_flight_at_issue = in_flight;
                o.limit_at_issue = 16; // in_flight < limit: app-limited
                o.waiter = waiter;
                prop_assert!(o.app_limited());
                e.observe(&o, false);
                prop_assert_eq!(e.snapshot().btlbw, before);
            }
            // Non-waiting requests are app-limited whatever the limit.
            let mut o = obs(0, 100 * S);
            o.waiter = false;
            e.observe(&o, false);
            prop_assert_eq!(e.snapshot().btlbw, before);
        }
    }

    #[test]
    fn backlogged_samples_drive_btlbw() {
        let mut e = Estimators::new(Micros(S));
        assert_eq!(e.snapshot().btlbw, None);
        // 8 MiB over exactly one body second, ending in bucket 1.
        let mut o = obs(0, S + 10_000);
        o.bytes_in = 8 << 20;
        o.ttfb = Some(Micros(10_000));
        e.observe(&o, false);
        // Bucket 1 is still open at its own completion time.
        assert_eq!(e.snapshot().btlbw, None);
        let mut o2 = obs(S, 2 * S + 5);
        o2.bytes_in = 1 << 20;
        e.observe(&o2, false);
        let bw = e.snapshot().btlbw.unwrap();
        assert!(bw > 0.0 && bw <= (8 << 20) as f64, "{bw}");
    }

    #[test]
    fn r1_needs_few_in_flight_or_probe_rtt() {
        let mut e = Estimators::new(Micros(S));
        let mut o = obs(0, S);
        o.bytes_in = 10 << 20;
        o.ttfb = Some(Micros(0));
        o.in_flight_at_issue = 8;
        e.observe(&o, false);
        assert!(!e.r1_confident());
        assert_eq!(e.snapshot().r1, None);
        e.observe(&o, true);
        assert!(e.r1_confident());
        assert_eq!(e.snapshot().r1, Some((10 << 20) as f64));
        let mut e2 = Estimators::new(Micros(S));
        o.in_flight_at_issue = 2;
        e2.observe(&o, false);
        assert!(e2.snapshot().r1_confident);
        // Failed reads give no sample.
        let mut e3 = Estimators::new(Micros(S));
        o.ok = false;
        e3.observe(&o, true);
        assert!(!e3.r1_confident());
    }

    /// Sixteen backlogged streams of 10 MiB/s each, staggered, each
    /// transfer's body `body_us` long: the true aggregate is 160 MiB/s.
    fn staggered_btlbw(bucket_us: u64, body_us: u64) -> f64 {
        let rate = 10u64 << 20;
        let total = 60 * S;
        let mut v = Vec::new();
        for s in 0..16u64 {
            let mut start = s * body_us / 16;
            while start + body_us + 1000 <= total {
                let at = start + 1000 + body_us;
                v.push((at, start));
                start = at;
            }
        }
        v.sort_unstable();
        let mut e = Estimators::new(Micros(bucket_us));
        for (at, issued) in v {
            let mut o = obs(issued, at);
            o.ttfb = Some(Micros(1000));
            o.bytes_in = rate * body_us / S;
            o.in_flight_at_issue = 16;
            o.limit_at_issue = 16;
            e.observe(&o, false);
        }
        e.snapshot().btlbw.expect("btlbw")
    }

    #[test]
    fn btlbw_is_independent_of_transfer_length_relative_to_the_ring() {
        let truth = (160u64 << 20) as f64;
        for mult in [2u64, 16, 32] {
            let bw = staggered_btlbw(100_000, mult * 100_000);
            assert!(
                (bw / truth - 1.0).abs() < 0.10,
                "body {mult}x bucket: {bw} vs {truth}"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn app_limited_requests_never_change_epoch_cost(
            base in proptest::collection::vec((0u64..8, 1u64..3, 1u64..16), 1..8),
            extra in proptest::collection::vec(
                (0u64..9, 1u64..3, 0u64..64, 1u32..9, any::<bool>(), any::<bool>()),
                0..30,
            ),
        ) {
            let make = |with_extra: bool| {
                let mut acc = EpochAcc::new(Micros(0));
                for &(at, dur, mib) in &base {
                    let at = (at + dur) * S;
                    let mut o = obs(at - dur * S, at);
                    o.bytes_in = mib << 20;
                    acc.observe(&o);
                }
                if with_extra {
                    for &(at, dur, mib, in_flight, waiter, ok) in &extra {
                        let at = (at + dur) * S;
                        let mut o = obs(at - dur * S, at);
                        o.bytes_in = mib << 20;
                        o.ok = ok;
                        o.in_flight_at_issue = in_flight;
                        o.limit_at_issue = 16;
                        o.waiter = waiter;
                        prop_assert!(o.app_limited());
                        acc.observe(&o);
                    }
                }
                Ok(acc.close(Micros(12 * S)))
            };
            let a = make(false)?;
            let b = make(true)?;
            prop_assert_eq!(a.cost, b.cost);
            prop_assert_eq!(
                Objective::default().cost(&a.cost),
                Objective::default().cost(&b.cost)
            );
            prop_assert_eq!(b.completed, a.completed + extra.len() as u64);
        }
    }

    #[test]
    fn r1_survives_ten_seconds_without_low_concurrency_samples() {
        let mut e = Estimators::new(Micros(100_000));
        let mut o = obs(0, 100_000);
        o.bytes_in = 4 << 20;
        o.ttfb = Some(Micros(0));
        o.in_flight_at_issue = 1;
        e.observe(&o, false);
        let want = e.snapshot().r1.expect("r1");
        for i in 1..=100u64 {
            // Busy traffic: no sample qualifies.
            e.observe(&obs(i * 100_000, (i + 1) * 100_000), false);
        }
        let s = e.snapshot();
        assert!(s.r1_confident);
        assert_eq!(s.r1, Some(want), "the cached r1 stays");
        assert!(s.r1_age.unwrap() >= Micros(10 * S));
        // A fresh sample refreshes it.
        let mut fresh = obs(10_200_000, 10_300_000);
        fresh.bytes_in = 8 << 20;
        fresh.ttfb = Some(Micros(0));
        fresh.in_flight_at_issue = 1;
        e.observe(&fresh, false);
        let s = e.snapshot();
        assert_eq!(s.r1, Some((8 << 20) as f64 / 0.1));
        assert_eq!(s.r1_age, Some(Micros::ZERO));
    }

    #[test]
    fn r1_needs_known_concurrency_and_a_ttfb() {
        let mut o = obs(0, S);
        o.bytes_in = 10 << 20;
        o.ttfb = Some(Micros(0));
        // Unknown in-flight count (0) is not a low-concurrency sample.
        let mut e = Estimators::new(Micros(S));
        o.in_flight_at_issue = 0;
        o.limit_at_issue = 0;
        e.observe(&o, false);
        assert!(!e.r1_confident());
        // No TTFB: the body time is unknown.
        o.in_flight_at_issue = 1;
        o.ttfb = None;
        e.observe(&o, false);
        assert!(!e.r1_confident());
        o.ttfb = Some(Micros(0));
        e.observe(&o, false);
        assert!(e.r1_confident());
    }

    #[test]
    fn r1_ignores_small_bodies() {
        let mut e = Estimators::new(Micros(S));
        let mut o = obs(0, S);
        o.bytes_in = (1 << 20) - 1;
        o.in_flight_at_issue = 1;
        e.observe(&o, true);
        assert!(!e.r1_confident());
        o.bytes_in = 1 << 20;
        e.observe(&o, true);
        assert!(e.r1_confident());
        // The windowed max keeps the best of the recent epochs.
        let mut fast = obs(S, S + 100_000);
        fast.bytes_in = 4 << 20;
        fast.ttfb = Some(Micros(0));
        fast.in_flight_at_issue = 1;
        e.observe(&fast, false);
        assert_eq!(e.snapshot().r1, Some((4 << 20) as f64 / 0.1));
    }

    #[test]
    fn rtprop_is_windowed_min_of_ttfb() {
        let mut e = Estimators::new(Micros(S));
        let mut a = obs(0, S);
        a.ttfb = Some(Micros(30_000));
        e.observe(&a, false);
        let mut b = obs(S, 2 * S);
        b.ttfb = Some(Micros(12_000));
        e.observe(&b, false);
        let mut w = obs(2 * S, 3 * S);
        w.bytes_out = 1 << 20; // an upload's TTFB includes the body
        w.ttfb = Some(Micros(1_000));
        e.observe(&w, false);
        let s = e.snapshot();
        assert_eq!(s.rtprop, Some(0.012));
        // Timestamped when the first byte arrived (issued + ttfb).
        assert_eq!(s.rtprop_age, Some(Micros(2 * S - 12_000)));
        // App-limited samples feed RTprop too (min filter).
        let mut c = obs(3 * S, 4 * S);
        c.waiter = false;
        c.ttfb = Some(Micros(5_000));
        e.observe(&c, false);
        assert_eq!(e.snapshot().rtprop, Some(0.005));
    }

    #[test]
    fn epoch_acc_flags_backlogged_fraction_and_utilization() {
        let mut acc = EpochAcc::new(Micros(0));
        acc.note_issued();
        acc.note_issued();
        acc.note_issued();
        acc.note_issued();
        // Backlogged [0, 2] and [1, 4] cover 4 s of the 10 s epoch.
        acc.observe(&obs(0, 2 * S));
        acc.observe(&obs(S, 4 * S));
        // An app-limited request adds no backlogged time.
        let mut al = obs(5 * S, 9 * S);
        al.in_flight_at_issue = 1;
        acc.observe(&al);
        let mut failed = obs(6 * S, 7 * S);
        failed.ok = false;
        failed.signal = Signal::Throttle;
        failed.bytes_in = 0;
        failed.waiter = false;
        acc.observe(&failed);
        let s = acc.close(Micros(10 * S));
        assert_eq!(
            (s.issued, s.completed, s.backlogged, s.app_limited),
            (4, 4, 2, 2)
        );
        assert!((s.backlogged_fraction - 0.4).abs() < 1e-12);
        assert!(s.utilized);
        assert_eq!(s.errors[Signal::Throttle.index()], 1);
        assert_eq!(s.by_class[PriceClass::Get as usize], 4);
        let mut backlogged_classes = [0; PriceClass::COUNT];
        backlogged_classes[PriceClass::Get as usize] = 2;
        assert_eq!(s.cost.requests, backlogged_classes);
        assert_eq!(s.cost.useful_units, 2 * (4 << 20) as u64);
        assert!((s.cost.backlogged_secs - 4.0).abs() < 1e-12);
        assert_eq!(s.cost.fetched_bytes, 2 * (4 << 20) as u64);

        // Spare capacity everywhere: not utilized.
        let mut idle = EpochAcc::new(Micros(0));
        let mut o = obs(0, S);
        o.in_flight_at_issue = 1;
        idle.observe(&o);
        let s = idle.close(Micros(10 * S));
        assert!(!s.utilized);
        assert_eq!(s.backlogged_fraction, 0.0);
        assert_eq!(
            EpochAcc::new(Micros(5))
                .close(Micros(5))
                .backlogged_fraction,
            0.0
        );
    }

    #[test]
    fn epoch_acc_clips_intervals_to_the_epoch() {
        let mut acc = EpochAcc::new(Micros(10 * S));
        acc.observe(&obs(5 * S, 12 * S));
        let s = acc.close(Micros(20 * S));
        assert!((s.cost.backlogged_secs - 2.0).abs() < 1e-12);
    }

    #[test]
    fn ttfb_reservoir_only_bodyless_backlogged_requests() {
        let mut acc = EpochAcc::new(Micros(0));
        for ms in 1..=100u64 {
            let mut o = obs(0, S);
            o.ttfb = Some(Micros(ms * 1000));
            acc.observe(&o);
        }
        // Writes, app-limited and TTFB-less requests are excluded.
        let mut w = obs(0, S);
        w.bytes_out = 1 << 20;
        w.ttfb = Some(Micros(900_000));
        acc.observe(&w);
        let mut a = obs(0, S);
        a.waiter = false;
        a.ttfb = Some(Micros(800_000));
        acc.observe(&a);
        let mut n = obs(0, S);
        n.ttfb = None;
        acc.observe(&n);
        let s = acc.close(Micros(2 * S));
        // The reservoir keeps the newest 64: 37..=100 ms.
        let med = s.ttfb_median.unwrap();
        assert!((0.037..=0.100).contains(&med), "{med}");
        assert_eq!(s.ttfb_p99, Some(0.100));
        assert_eq!(s.cost.p99_ttfb_secs, Some(0.100));

        let mut small = EpochAcc::new(Micros(0));
        for ms in [10u64, 20, 30] {
            let mut o = obs(0, S);
            o.ttfb = Some(Micros(ms * 1000));
            small.observe(&o);
        }
        let s = small.close(Micros(S));
        assert_eq!(s.ttfb_median, Some(0.020));
        assert_eq!(s.ttfb_p99, Some(0.030));
        assert_eq!(EpochAcc::new(Micros(0)).close(Micros(S)).ttfb_median, None);
    }

    #[test]
    fn error_rate_ewma() {
        let mut e = Estimators::new(Micros(S));
        assert_eq!(e.snapshot().error_rate, 0.0);
        let mut bad = obs(0, S);
        bad.ok = false;
        for n in 1..=5 {
            e.observe(&bad, false);
            let want = 1.0 - (1.0 - ERROR_ALPHA).powi(n);
            assert!((e.snapshot().error_rate - want).abs() < 1e-12);
        }
        let before = e.snapshot().error_rate;
        e.observe(&obs(0, S), false);
        assert!((e.snapshot().error_rate - before * (1.0 - ERROR_ALPHA)).abs() < 1e-12);
        // 8/8 in flight is backlogged, so no app-limited share yet.
        assert_eq!(e.snapshot().app_limited_fraction, 0.0);
        let mut al = obs(0, S);
        al.waiter = false;
        e.observe(&al, false);
        assert!((e.snapshot().app_limited_fraction - EWMA_ALPHA).abs() < 1e-12);
    }

    #[test]
    fn throttles_and_other_failures_are_tracked_apart() {
        let mut e = Estimators::new(Micros(S));
        let mut throttled = obs(0, S);
        throttled.ok = false;
        throttled.signal = Signal::Throttle;
        e.observe(&throttled, false);
        let s = e.snapshot();
        assert!((s.throttle_rate - ERROR_ALPHA).abs() < 1e-12);
        assert_eq!(s.other_error_rate, 0.0);
        let mut timeout = obs(0, S);
        timeout.ok = false;
        timeout.signal = Signal::Timeout;
        e.observe(&timeout, false);
        let s = e.snapshot();
        assert!((s.other_error_rate - ERROR_ALPHA).abs() < 1e-12);
        assert!(s.throttle_rate < ERROR_ALPHA);
        // One failure in a hundred stays far below a 1% step-down threshold
        // only once it has aged; a single failure is 1%, not 10%.
        assert!(s.error_rate < 0.02);
    }

    #[test]
    fn interval_union_is_bounded() {
        let mut v = Vec::new();
        for i in 0..1000u64 {
            add_interval(&mut v, i * 10, i * 10 + 5);
        }
        assert!(v.len() <= MAX_INTERVALS);
        add_interval(&mut v, 0, 100_000);
        assert_eq!(v, vec![(0, 100_000)]);
    }
}
