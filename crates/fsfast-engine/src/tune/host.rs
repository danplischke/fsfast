//! [`HostTuner`]: the live shell around one host's [`TunerCore`] (PLAN
//! §4.9, decisions D-1, D-3, D-4, D-7).
//!
//! The core is pure; this is where it meets the world. The shell
//!
//! * reads the engine clock ([`fsfast_core::clock::monotonic_now`]) and
//!   converts it to the core's [`Micros`] since creation (D-1);
//! * calls the core inline on request issue and completion (no background
//!   task, D-3) and applies the [`Actions`] it returns: the limiter's limit
//!   and growth switch, the [`RateGate`] and the readahead maximum in
//!   [`LiveKnobs`];
//! * logs the decisions on target `fsfast::tune`: INFO for an accepted
//!   change (at most one per knob per 10 s), DEBUG for probes and control
//!   rounds, WARN for a freeze, fallback or regret revert.
//!
//! State is one mutex around the core. It is never held across an await,
//! and every call under it is non-blocking (atomics and the gate's own
//! short mutex).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use fsfast_core::clock::monotonic_now;
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::aimd::AimdLimiter;
use crate::stats::RequestRecord;

use super::bounds::KnobBounds;
use super::compare::Calibration;
use super::core::{Actions, KnobSpec, TunerConfig, TunerCore, TunerSnapshot};
use super::decision::{Decision, Reason};
use super::gate::RateGate;
use super::hints::LiveKnobs;
use super::observe::{Micros, Observation, Signal};
use super::options::AutotuneOptions;
use super::pins::{Knob, KnobSource};
use super::ra::ra_bounds;

const MIB: u64 = 1 << 20;
/// Longest the INFO log of one knob stays silent after a line.
const INFO_INTERVAL: Micros = Micros(10_000_000);
/// How long a pinned limit may sit below its pin, with no further cut,
/// before the shell puts it back. The limiter's own growth is off under the
/// tuner (D-7), so without this a throttle would take a pin down for good.
const PIN_RESTORE: Micros = Micros(2_000_000);

/// What a [`HostTuner`] is built from.
#[derive(Debug, Clone)]
pub struct TunerInit {
    /// The parsed `autotune*` options.
    pub options: AutotuneOptions,
    /// Where the readahead maximum is published.
    pub live: Arc<LiveKnobs>,
    /// The host's limiter (the tuner sets its limit and growth switch).
    pub limiter: AimdLimiter,
    /// Where the user's concurrency limit came from (a ceiling is already
    /// the limiter's maximum).
    pub limit_source: KnobSource,
    /// The wire request size in bytes (sizes the readahead default).
    pub request_size: u64,
    /// The slow start threshold the limiter would have without a tuner
    /// (the limiter itself runs with 0 under the tuner, D-7): the default
    /// the regret guard compares against reaches it.
    pub native_slow_start: usize,
    /// `scheme://host:port`, for logs.
    pub host: String,
}

/// Handed out by [`HostTuner::issue`], given back to
/// [`HostTuner::complete`].
#[derive(Debug, Clone, Copy)]
pub struct Ticket {
    issued_at: Micros,
}

/// What the tuner has been told so far, independent of the core (tests and
/// diagnostics: what the transport reported, byte for byte).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Observed {
    /// Completions reported (successful or not).
    pub completed: u64,
    /// Of those, the ones reported as failed.
    pub failed: u64,
    /// Response payload bytes reported.
    pub bytes_in: u64,
    /// Request payload bytes reported.
    pub bytes_out: u64,
}

struct State {
    seen: Observed,
    core: TunerCore,
    /// The last INFO line per knob (tuner clock).
    last_info: BTreeMap<Knob, Micros>,
    /// Decisions already logged.
    logged: u64,
    /// The latest decision that moved each knob (the decision ring keeps
    /// only 256, so "was it ever moved" cannot be read from it).
    last_change: BTreeMap<Knob, Decision>,
    /// A pinned limit seen below its pin: since when, and at which value
    /// (a further cut restarts the wait).
    pin_low: Option<(Micros, u64)>,
}

/// The tuner of one host.
pub struct HostTuner {
    host: String,
    origin: Instant,
    seed: u64,
    state: Mutex<State>,
    gate: RateGate,
    limiter: AimdLimiter,
    live: Arc<LiveKnobs>,
    /// This tuner's id in [`LiveKnobs`] (one instance, many hosts).
    writer: u64,
    /// The readahead maximum the readers use without a tuner: the tuner
    /// withdraws its value instead of publishing it, so the readers' own
    /// default applies.
    ra_default: u64,
    limit_pin: Option<u64>,
    /// The limit range stops below the limiter's own maximum: the
    /// limiter's native growth would pass it, so the tuner keeps growth.
    limit_capped: bool,
    /// Where the user's concurrency limit came from (the report keeps a
    /// ceiling labelled as one while the tuner moves within it).
    limit_source: KnobSource,
}

impl Drop for HostTuner {
    fn drop(&mut self) {
        // An evicted host no longer speaks for the readers.
        self.live.set_tuned_readahead_max(self.writer, None);
    }
}

impl std::fmt::Debug for HostTuner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostTuner")
            .field("host", &self.host)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}

/// The readahead default of a reader whose requests are `request_size`
/// bytes: 8 requests, within 1 to 128 MiB.
pub fn readahead_default(request_size: u64) -> u64 {
    request_size.saturating_mul(8).clamp(MIB, 128 * MIB)
}

impl HostTuner {
    /// A tuner for `init.limiter`, created at `now` (the origin of its
    /// clock). Takes growth away from the limiter (D-7) and, when the limit
    /// is pinned, sets it to the pin.
    pub fn new(init: &TunerInit, now: Instant) -> Arc<Self> {
        let o = &init.options;
        let lcfg = init.limiter.config();
        let seed = o.seed.unwrap_or_else(fsfast_core::entropy::u64);

        let start = init.limiter.limit() as u64;
        let default = lcfg
            .initial_limit
            .max(init.native_slow_start)
            .min(lcfg.max_limit) as u64;
        let mut lb = KnobBounds::resolve(
            Knob::EndpointConcurrency,
            lcfg.max_limit as u64,
            init.limit_source,
            o.bounds.get(&Knob::EndpointConcurrency).copied(),
            false,
        );
        // Never outside what the limiter itself allows (the user's ceiling).
        lb.hi = lb.hi.min(lcfg.max_limit as u64);
        lb.lo = lb.lo.max(lcfg.min_limit as u64).min(lb.hi);
        let limit_pin = lb.is_pinned().then_some(lb.lo);

        let ra_default = readahead_default(init.request_size);
        let ra_explicit = o.bounds.get(&Knob::ReadaheadMax).copied();
        let resolved = KnobBounds::resolve(
            Knob::ReadaheadMax,
            ra_default,
            KnobSource::Default,
            ra_explicit,
            false,
        );
        let ra = KnobSpec {
            start: ra_default,
            default: ra_default,
            bounds: ra_bounds(
                ra_default,
                init.request_size,
                o.objective.preset,
                ra_explicit.is_some(),
                resolved,
            ),
        };
        let cfg = TunerConfig {
            online: true,
            objective: o.objective.clone(),
            seed,
            limit: KnobSpec {
                start,
                default,
                bounds: lb,
            },
            readahead: Some(ra),
            request_size: init.request_size,
            calib: Calibration::DEFAULT,
        };
        init.limiter.set_external_growth(true);
        if let Some(pin) = limit_pin {
            init.limiter.set_limit(pin as usize);
        } else if start < lb.lo || start > lb.hi {
            // A range that does not hold the starting limit applies now.
            init.limiter.set_limit(start.clamp(lb.lo, lb.hi) as usize);
        }
        Arc::new(HostTuner {
            host: init.host.clone(),
            origin: now,
            seed,
            state: Mutex::new(State {
                seen: Observed::default(),
                core: TunerCore::new(cfg, Micros::ZERO),
                last_info: BTreeMap::new(),
                logged: 0,
                last_change: BTreeMap::new(),
                pin_low: None,
            }),
            gate: RateGate::new(),
            limiter: init.limiter.clone(),
            live: init.live.clone(),
            writer: init.live.new_writer(),
            ra_default,
            limit_pin,
            limit_capped: lb.hi < lcfg.max_limit as u64,
            limit_source: init.limit_source,
        })
    }

    /// The seed in use.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The tuner clock: microseconds since creation.
    fn now(&self) -> Micros {
        Micros::from_duration(monotonic_now().saturating_duration_since(self.origin))
    }

    /// Wait for the governor's slot (a rate cut or a `Retry-After`). One
    /// atomic load while the host was never throttled.
    pub async fn admit(&self) {
        self.gate.acquire().await;
    }

    /// The gate, for inspection.
    pub fn gate(&self) -> &RateGate {
        &self.gate
    }

    /// A request got its permit: count it, run due epochs, apply what the
    /// core asks.
    pub fn issue(&self) -> Ticket {
        let now = self.now();
        let mut st = self.state.lock();
        let a = st.core.on_issue(now, self.limit_now());
        self.apply(&a);
        self.restore_pin(&mut st, now);
        self.log_new(&mut st, now);
        Ticket { issued_at: now }
    }

    /// A request finished (head for writes and bodyless responses, body
    /// end or drop for reads).
    pub fn complete(
        &self,
        ticket: Ticket,
        record: &RequestRecord,
        signal: Signal,
        retry_after: Option<Duration>,
    ) {
        let now = self.now();
        let obs = Observation::from_record(
            record,
            ticket.issued_at,
            now,
            signal,
            retry_after.map(Micros::from_duration),
        );
        let mut st = self.state.lock();
        st.seen.completed += 1;
        st.seen.failed += u64::from(!record.ok);
        st.seen.bytes_in += record.bytes_in;
        st.seen.bytes_out += record.bytes_out;
        let a = st.core.observe(&obs, self.limit_now());
        self.apply(&a);
        self.restore_pin(&mut st, now);
        self.log_new(&mut st, now);
    }

    /// A pinned limit is exact: the limiter's multiplicative decrease may
    /// cut it on a throttle, and it returns to the pin once it has stayed
    /// at the cut value for [`PIN_RESTORE`] without a further cut.
    fn restore_pin(&self, st: &mut State, now: Micros) {
        let Some(pin) = self.limit_pin else { return };
        let cur = self.limiter.limit() as u64;
        if cur >= pin {
            st.pin_low = None;
            return;
        }
        match st.pin_low {
            Some((since, seen)) if seen == cur => {
                if now.saturating_sub(since) >= PIN_RESTORE {
                    self.limiter.set_limit(pin as usize);
                    st.pin_low = None;
                }
            }
            _ => st.pin_low = Some((now, cur)),
        }
    }

    fn limit_now(&self) -> u32 {
        u32::try_from(self.limiter.limit()).unwrap_or(u32::MAX)
    }

    /// Simulation hook: replace the limit controller with one that has
    /// gone wrong, so that a world can drive the regret guard's revert (a
    /// healthy controller corrects every start the world can draw).
    #[cfg(feature = "sim")]
    pub fn plant_limit_ctl(&self, ctl: super::limit::LimitCtl) {
        self.state.lock().core.replace_limit_ctl(ctl);
    }

    /// Apply the core's actions to the limiter, the gate and the live knobs.
    pub(crate) fn apply(&self, a: &Actions) {
        if let Some(on) = a.external_growth {
            // A pinned limit never grows past the pin, whatever the core
            // says (fallback gives growth back only for an unpinned limit).
            self.limiter
                .set_external_growth(on || self.limit_pin.is_some() || self.limit_capped);
        }
        if let Some(l) = a.set_limit {
            self.limiter.set_limit(l as usize);
        }
        if let Some(r) = a.set_rate {
            self.gate.set_rate(r);
        }
        if let Some(h) = a.hold_until {
            self.gate
                .hold_until(self.origin + Duration::from_micros(h.0));
        }
        if let Some(v) = a.set_readahead_max {
            // At the default: withdraw, so the readers' own default (which
            // depends on their request size) applies.
            self.live
                .set_tuned_readahead_max(self.writer, (v != self.ra_default).then_some(v));
        }
    }

    /// Log the decisions the last call added.
    fn log_new(&self, st: &mut State, now: Micros) {
        let total = st.core.decisions().total();
        if total == st.logged {
            return;
        }
        let new: Vec<Decision> = st
            .core
            .decisions()
            .iter()
            .filter(|d| d.seq >= st.logged)
            .cloned()
            .collect();
        st.logged = total;
        for d in &new {
            if d.from != d.to {
                st.last_change.insert(d.knob, d.clone());
            }
            self.log_decision(st, d, now);
        }
    }

    fn log_decision(&self, st: &mut State, d: &Decision, now: Micros) {
        let moved = d.from != d.to;
        macro_rules! emit {
            ($lvl:ident) => {
                tracing::$lvl!(
                    target: "fsfast::tune",
                    host = %self.host,
                    knob = d.knob.name(),
                    old = d.from,
                    new = d.to,
                    reason = d.reason.as_str(),
                    stat = ?d.stat,
                    log_ratio = ?d.log_ratio,
                    btlbw = ?d.est.btlbw,
                    rtprop = ?d.est.rtprop,
                    r1 = ?d.est.r1,
                    error_rate = d.est.error_rate,
                    seed = d.seed,
                    "autotune decision"
                )
            };
        }
        if d.is_warn() {
            emit!(warn);
        } else if moved
            && matches!(
                d.reason,
                Reason::Startup
                    | Reason::Gradient
                    | Reason::Throttle
                    | Reason::Recovery
                    | Reason::RetryAfter
                    | Reason::Formula
                    | Reason::ProbeUp
                    | Reason::ProbeDown
            )
            && self.info_due(st, d.knob, now)
        {
            emit!(info);
        } else {
            emit!(debug);
        }
    }

    /// Whether an INFO line for `knob` may be written at `now`; records it
    /// when so (at most one per knob per 10 s).
    fn info_due(&self, st: &mut State, knob: Knob, now: Micros) -> bool {
        match st.last_info.get(&knob) {
            Some(last) if now.saturating_sub(*last) < INFO_INTERVAL => false,
            _ => {
                st.last_info.insert(knob, now);
                true
            }
        }
    }

    /// A read-only view for `stats()`.
    pub fn snapshot(&self) -> TunerSnapshot {
        let mut snap = self.state.lock().core.snapshot();
        if self.limit_source == KnobSource::UserCeiling
            && let Some(k) = snap.knobs.get_mut(&Knob::EndpointConcurrency)
            && k.source == KnobSource::Online
        {
            // The tuner moves the limit, but only up to the user's ceiling,
            // and that is what the report says (as the top-level entry does).
            k.source = KnobSource::UserCeiling;
        }
        snap
    }

    /// The latest decision that moved each knob, kept for the life of the
    /// tuner (unlike [`HostTuner::decisions`], which is a bounded ring).
    pub fn last_changes(&self) -> BTreeMap<Knob, Decision> {
        self.state.lock().last_change.clone()
    }

    /// What was reported to this tuner so far.
    pub fn observed(&self) -> Observed {
        self.state.lock().seen
    }

    /// The retained decisions, oldest first.
    pub fn decisions(&self) -> Vec<Decision> {
        self.state.lock().core.decisions().iter().cloned().collect()
    }

    /// Equal across two runs iff they made the same decisions and ended in
    /// the same state (see [`TunerCore::trace_hash`]).
    pub fn trace_hash(&self) -> u64 {
        self.state.lock().core.trace_hash()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aimd::AimdConfig;
    use crate::stats::OpKind;
    use crate::tune::pins::KnobSource;

    fn limiter(initial: usize, max: usize) -> AimdLimiter {
        AimdLimiter::new(AimdConfig {
            min_limit: 1,
            initial_limit: initial,
            max_limit: max,
            backoff_ratio: 0.5,
            latency_tolerance: None,
            slow_start_threshold: 0,
            ..AimdConfig::default()
        })
    }

    struct Rig {
        t: Arc<HostTuner>,
        l: AimdLimiter,
        live: Arc<LiveKnobs>,
    }

    fn rig_with(initial: usize, max: usize, options: AutotuneOptions) -> Rig {
        let l = limiter(initial, max);
        let live = LiveKnobs::new();
        let t = HostTuner::new(
            &TunerInit {
                options,
                live: live.clone(),
                limiter: l.clone(),
                limit_source: KnobSource::Default,
                request_size: 8 * MIB,
                native_slow_start: 0,
                host: "http://h:80".into(),
            },
            monotonic_now(),
        );
        Rig { t, l, live }
    }

    fn online(seed: u64) -> AutotuneOptions {
        AutotuneOptions {
            mode: super::super::options::Mode::Online,
            seed: Some(seed),
            ..AutotuneOptions::default()
        }
    }

    fn rig() -> Rig {
        rig_with(4, 64, online(7))
    }

    /// A range for the limit that does not contain the limiter's starting
    /// limit applies at creation, not at the first epoch (found by the tune
    /// world: requests were issued at limit 16 under bounds `[1, 4]`).
    #[test]
    fn a_bounds_range_clamps_the_starting_limit() {
        let mut o = online(7);
        o.bounds.insert(Knob::EndpointConcurrency, (2, 6));
        let r = rig_with(16, 64, o.clone());
        assert_eq!(r.l.limit(), 6);
        let r = rig_with(1, 64, o);
        assert_eq!(r.l.limit(), 2);
    }

    fn rec(l: &AimdLimiter, bytes: u64, ttfb_ms: u64) -> RequestRecord {
        let mut r = RequestRecord::new(OpKind::Read, Duration::from_millis(ttfb_ms), true);
        r.ttfb = Some(Duration::from_millis(ttfb_ms));
        r.bytes_in = bytes;
        r.in_flight_at_issue = l.limit() as u32;
        r.limit_at_issue = l.limit() as u32;
        r.waiter = true;
        r
    }

    #[tokio::test(start_paused = true)]
    async fn creation_turns_external_growth_on() {
        let l = limiter(4, 64);
        assert!(!l.external_growth());
        let rig = rig_with(4, 64, online(1));
        assert!(rig.l.external_growth());
    }

    #[tokio::test(start_paused = true)]
    async fn throttle_sets_a_rate_and_is_logged_once_per_epoch() {
        let r = rig();
        let tickets: Vec<_> = (0..20).map(|_| r.t.issue()).collect();
        tokio::time::advance(Duration::from_millis(20)).await;
        for tk in tickets {
            let mut rc = rec(&r.l, 0, 20);
            rc.ok = false;
            r.t.complete(tk, &rc, Signal::Throttle, None);
        }
        assert!(r.t.gate().rate().is_some(), "the governor cut the rate");
        let cuts =
            r.t.decisions()
                .into_iter()
                .filter(|d| d.knob == Knob::RequestRate && d.reason == Reason::Throttle)
                .count();
        assert_eq!(cuts, 1, "one cut for 20 throttles of one epoch");
        assert_eq!(r.t.snapshot().counters.throttles, 20);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cluster_of_retry_after_responses_holds_admit() {
        let r = rig();
        let tickets: Vec<_> = (0..3).map(|_| r.t.issue()).collect();
        tokio::time::advance(Duration::from_millis(10)).await;
        let t0 = Instant::now();
        for tk in tickets {
            let mut rc = rec(&r.l, 0, 10);
            rc.ok = false;
            r.t.complete(tk, &rc, Signal::Throttle, Some(Duration::from_secs(3)));
        }
        r.t.admit().await;
        // Capped at the governor's 2 s: the retry layer already waits for
        // the whole hint on the failed requests themselves.
        assert!(Instant::now() - t0 >= Duration::from_secs(2));
        assert!(Instant::now() - t0 < Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn one_retry_after_response_does_not_stop_the_host() {
        let r = rig();
        let tk = r.t.issue();
        tokio::time::advance(Duration::from_millis(10)).await;
        let mut rc = rec(&r.l, 0, 10);
        rc.ok = false;
        let t0 = Instant::now();
        r.t.complete(tk, &rc, Signal::Throttle, Some(Duration::from_secs(15)));
        // The rate gate may pace, but nobody waits for the hint.
        r.t.admit().await;
        assert!(Instant::now() - t0 < Duration::from_secs(1));
    }

    /// Backlogged traffic whose TTFB grows with the limit past a knee:
    /// the tuner moves the limiter, and the snapshot agrees with it.
    #[tokio::test(start_paused = true)]
    async fn limit_decision_reaches_the_limiter() {
        let r = rig_with(2, 64, online(3));
        let start = r.l.limit();
        for _ in 0..4000 {
            let tk = r.t.issue();
            let limit = r.l.limit();
            // Capacity 12: latency doubles per request above it.
            let ttfb = 20 + 20 * limit.saturating_sub(12) as u64;
            tokio::time::advance(Duration::from_millis(ttfb.min(2000)) / limit.max(1) as u32).await;
            let bytes = 1 << 20;
            r.t.complete(tk, &rec(&r.l, bytes, ttfb), Signal::None, None);
        }
        let snap = r.t.snapshot();
        let ks = snap.knobs[&Knob::EndpointConcurrency];
        assert_eq!(
            ks.value as usize,
            r.l.limit(),
            "snapshot follows the limiter"
        );
        assert_ne!(r.l.limit(), start, "the tuner moved the limit");
        assert!(
            r.t.decisions()
                .iter()
                .any(|d| d.knob == Knob::EndpointConcurrency && d.from != d.to)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readahead_decision_reaches_live_knobs() {
        let r = rig();
        assert_eq!(r.live.readahead_max(), None);
        let g = r.live.generation();
        r.t.apply(&Actions {
            set_readahead_max: Some(96 * MIB),
            ..Actions::default()
        });
        assert_eq!(r.live.readahead_max(), Some(96 * MIB));
        assert!(r.live.generation() > g);
    }

    fn tuner_on(live: &Arc<LiveKnobs>, request_size: u64, host: &str) -> Arc<HostTuner> {
        HostTuner::new(
            &TunerInit {
                options: online(5),
                live: live.clone(),
                limiter: limiter(4, 64),
                limit_source: KnobSource::Default,
                request_size,
                native_slow_start: 0,
                host: host.into(),
            },
            monotonic_now(),
        )
    }

    /// The readahead default follows the backend's request size, and a
    /// return to it clears the published value so the readers' own default
    /// applies (not a number computed for another request size).
    #[tokio::test(start_paused = true)]
    async fn returning_to_the_readahead_default_leaves_live_unset() {
        let live = LiveKnobs::new();
        let t = tuner_on(&live, 5 * MIB, "http://a:80");
        let default = readahead_default(5 * MIB);
        assert_eq!(default, 40 * MIB);
        t.apply(&Actions {
            set_readahead_max: Some(96 * MIB),
            ..Actions::default()
        });
        assert_eq!(live.readahead_max(), Some(96 * MIB));
        t.apply(&Actions {
            set_readahead_max: Some(default),
            ..Actions::default()
        });
        assert_eq!(live.readahead_max(), None, "fallback publishes nothing");
        // At the default from the start: nothing is published either.
        t.apply(&Actions {
            set_readahead_max: Some(default),
            ..Actions::default()
        });
        assert_eq!(live.readahead_max(), None);
    }

    /// Several hosts, one instance: the largest value wins and a dropped
    /// (evicted) tuner withdraws its own.
    #[tokio::test(start_paused = true)]
    async fn hosts_share_the_instance_readahead_by_maximum() {
        let live = LiveKnobs::new();
        let a = tuner_on(&live, 8 * MIB, "http://a:80");
        let b = tuner_on(&live, 8 * MIB, "http://b:80");
        let set = |t: &HostTuner, v: u64| {
            t.apply(&Actions {
                set_readahead_max: Some(v),
                ..Actions::default()
            })
        };
        set(&a, 96 * MIB);
        set(&b, 80 * MIB);
        assert_eq!(live.readahead_max(), Some(96 * MIB));
        set(&a, 64 * MIB); // back to the default: withdraws
        assert_eq!(live.readahead_max(), Some(80 * MIB), "b's value remains");
        drop(b);
        assert_eq!(live.readahead_max(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn fallback_restores_default_limit_and_native_growth() {
        let r = rig();
        r.l.set_limit(30);
        r.t.apply(&Actions {
            set_limit: Some(4),
            external_growth: Some(false),
            ..Actions::default()
        });
        assert_eq!(r.l.limit(), 4);
        assert!(!r.l.external_growth(), "AIMD grows the limit again");
    }

    /// A range below the limiter's maximum keeps growth with the tuner when
    /// a freeze hands it back: the limiter's own growth would pass the
    /// range's top (found by the tune world: requests at limit 5 under
    /// bounds `[1, 4]`).
    #[tokio::test(start_paused = true)]
    async fn a_capped_range_keeps_growth_with_the_tuner() {
        let mut o = online(1);
        o.bounds.insert(Knob::EndpointConcurrency, (2, 6));
        let r = rig_with(4, 64, o);
        r.t.apply(&Actions {
            external_growth: Some(false),
            ..Actions::default()
        });
        assert!(r.l.external_growth());
    }

    #[tokio::test(start_paused = true)]
    async fn pinned_limit_is_applied_and_never_grows() {
        let mut o = online(1);
        o.bounds.insert(Knob::EndpointConcurrency, (4, 4));
        let r = rig_with(16, 64, o);
        assert_eq!(r.l.limit(), 4);
        r.t.apply(&Actions {
            external_growth: Some(false),
            ..Actions::default()
        });
        assert!(r.l.external_growth(), "a pin keeps growth off");
    }

    /// A throttle cuts a pinned limit (the limiter's own multiplicative
    /// decrease); clean traffic brings it back to the pin, and it never
    /// passes it.
    #[tokio::test(start_paused = true)]
    async fn pinned_limit_returns_to_the_pin_after_a_throttle() {
        let mut o = online(1);
        o.bounds.insert(Knob::EndpointConcurrency, (4, 4));
        let r = rig_with(4, 64, o);
        assert_eq!(r.l.limit(), 4);
        let tk = r.t.issue();
        r.l.try_acquire().unwrap().throttled();
        tokio::time::advance(Duration::from_millis(5)).await;
        let mut rc = rec(&r.l, 0, 5);
        rc.ok = false;
        r.t.complete(tk, &rc, Signal::Throttle, None);
        assert_eq!(r.l.limit(), 2, "the limiter cut it");
        for _ in 0..5000 {
            let tk = r.t.issue();
            r.l.try_acquire().unwrap().success();
            tokio::time::advance(Duration::from_millis(20)).await;
            r.t.complete(tk, &rec(&r.l, 1 << 20, 20), Signal::None, None);
            assert!(r.l.limit() <= 4, "never above the pin");
        }
        assert_eq!(
            r.l.limit(),
            4,
            "back at the pin after 100 s of clean traffic"
        );
        assert_eq!(r.l.available(), 4);
    }

    /// The seed is the option, else one draw from the entropy seam; the
    /// same seed gives the same trace.
    #[cfg(feature = "sim")]
    #[tokio::test(start_paused = true)]
    async fn seed_comes_from_option_else_entropy_seam() {
        use fsfast_core::entropy::{SeededEntropy, install_source};
        let mut o = online(0);
        o.seed = None;
        let run = |world: u64| {
            let src = Arc::new(SeededEntropy::new(world));
            let _g = install_source(src.clone());
            let r = rig_with(4, 64, o.clone());
            assert_eq!(src.draws(), 1, "exactly one draw");
            r.t.seed()
        };
        let (a, b, c) = (run(5), run(5), run(6));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(rig_with(4, 64, online(99)).t.seed(), 99, "the option wins");
    }

    #[tokio::test(start_paused = true)]
    async fn same_seed_same_trace_hash() {
        let go = || async {
            let r = rig_with(2, 64, online(11));
            for i in 0..600u64 {
                let tk = r.t.issue();
                tokio::time::advance(Duration::from_millis(5)).await;
                let sig = if i % 97 == 0 {
                    Signal::Throttle
                } else {
                    Signal::None
                };
                r.t.complete(tk, &rec(&r.l, 1 << 20, 30), sig, None);
            }
            r.t.trace_hash()
        };
        let (a, b) = (go().await, go().await);
        assert_eq!(a, b);
    }

    /// "Was this knob ever moved" must not depend on the decision ring: it
    /// holds 256 and the early move rotates out.
    #[tokio::test(start_paused = true)]
    async fn last_changes_outlive_the_decision_ring() {
        let r = rig();
        let tk = r.t.issue();
        tokio::time::advance(Duration::from_millis(10)).await;
        let mut rc = rec(&r.l, 0, 10);
        rc.ok = false;
        r.t.complete(tk, &rc, Signal::Throttle, None);
        let first = r.t.last_changes()[&Knob::RequestRate].clone();
        assert!(first.from != first.to);
        // Flood the ring with other decisions.
        for i in 0..3000u64 {
            let tk = r.t.issue();
            tokio::time::advance(Duration::from_millis(400)).await;
            let sig = if i % 3 == 0 {
                Signal::Throttle
            } else {
                Signal::None
            };
            let mut rc = rec(&r.l, 1 << 20, 30);
            rc.ok = sig == Signal::None;
            r.t.complete(tk, &rc, sig, None);
        }
        assert!(r.t.decisions().len() <= super::super::decision::LOG_CAPACITY);
        assert!(
            r.t.last_changes().contains_key(&Knob::RequestRate),
            "the knob's move is remembered"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn info_log_rate_limited_per_knob() {
        let r = rig();
        let mut st = r.t.state.lock();
        let s = Micros(1_000_000);
        assert!(r.t.info_due(&mut st, Knob::EndpointConcurrency, s));
        assert!(!r.t.info_due(&mut st, Knob::EndpointConcurrency, Micros(s.0 + 9_999_999)));
        assert!(
            r.t.info_due(&mut st, Knob::RequestRate, Micros(s.0 + 1)),
            "another knob has its own budget"
        );
        assert!(r.t.info_due(&mut st, Knob::EndpointConcurrency, Micros(s.0 + 10_000_000)));
    }
}
