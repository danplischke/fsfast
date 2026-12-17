//! The composed pure tuner (PLAN §4.9 "Structure"): `(state, Observation)
//! -> (state, Decision)`. [`TunerCore`] wires the estimators, the throttle
//! governor (loop 1), the limit controller (loop 2), the readahead maximum
//! (loop 7), the scheduler, the instability detector and the regret guard.
//!
//! It is pure: time is the `now` the caller passes (the live shell converts
//! the engine clock to [`Micros`], decision D-1), randomness is the seeded
//! [`TuneRng`], and no task runs in the background: epochs advance inline
//! in [`TunerCore::on_issue`] and [`TunerCore::observe`] (D-3). It returns
//! [`Actions`] that the shell applies to the limiter, the governor and the
//! readahead reader.

use std::collections::{BTreeMap, VecDeque};

use super::bounds::KnobBounds;
use super::compare::Calibration;
use super::decision::{Decision, DecisionLog, Fnv, Reason, hash_estimators};
use super::estimate::{DEFAULT_EPOCH, EpochAcc, EpochSummary, EstimatorSnapshot, Estimators};
use super::governor::{GovDecision, Governor, GovernorCfg, GovernorSnapshot};
use super::limit::{FloorClock, LimitCfg, LimitCtl, LimitDecision, LimitEpoch};
use super::objective::{Objective, ProbeLedger, RequestBound};
use super::observe::{Micros, Observation, Signal};
use super::pins::{Knob, KnobSource, KnobState};
use super::probe::{ProbeCycle, ProbeDecision, SubEpoch};
use super::ra::{RaDecision, ReadaheadCtl};
use super::regret::{Config, RegretGuard, RegretStep, RoundVerdict};
use super::rng::TuneRng;
use super::sched::{ProbeTokens, SizeEpoch, time_epoch_len};
use super::stability::{Freeze, FreezeLedger, FreezeOutcome, Oscillation};

/// Issue times kept for the measured request rate.
const ISSUE_RING: usize = 512;
/// Issues behind the measured request rate ...
const RATE_ISSUES: usize = 16;
/// ... looked up no further back than this.
const RATE_LOOKBACK: Micros = Micros(2_000_000);
/// Fork labels of the sub-streams of the seed.
const FORK_GOVERNOR: u64 = 1;
const FORK_TOKENS: u64 = 2;
const FORK_REGRET: u64 = 3;
/// Knobs the probed cycles of [`TunerCore::with_probed_knobs`] stand for.
const PROBED_KNOBS: [Knob; 4] = [
    Knob::RequestSize,
    Knob::PartSize,
    Knob::CoalesceGap,
    Knob::MaxCoalesced,
];
/// Epochs to sit out after a STARTUP doubling and after a floor
/// re-measurement (an epoch is 2 x RTT, so the first one after a switch
/// still holds requests issued under the old limit).
/// Backlogged samples an epoch needs before its cost enters the
/// oscillation detector.
const MIN_EPOCH_SAMPLES: u64 = 8;
/// Epochs an unreadable epoch (too few TTFB samples) may be carried over,
/// at most (see `close_epoch`).
const MAX_CARRY_EPOCHS: u64 = 16;
/// Requests a timeout is judged against: it reaches the governor only when
/// at least [`TIMEOUTS_TO_THROTTLE`] of the last this many requests timed
/// out (an explicit throttle always does). An endpoint with 1% stray
/// timeouts was rate limited to a fraction of its demand by a cut at every
/// one (F-a1a-1); at 1% three in fifty is a 1% event.
const TIMEOUT_WINDOW: usize = 50;
/// Timeouts within [`TIMEOUT_WINDOW`] requests that count as a throttle.
const TIMEOUTS_TO_THROTTLE: usize = 3;
/// Age after which an unmatched RTT floor is replaced by the lowest later sample.
const FLOOR_MAX_AGE: Micros = Micros(10_000_000);
/// How far above the floor the lowest recent sample must sit to replace it.
const FLOOR_RISE: f64 = 1.5;
/// Epochs the stability detector skips after a probe move.
const OSC_COOL_EPOCHS: u8 = 3;
const SETTLE_STARTUP: u8 = 1;
const SETTLE_PROBE_END: u8 = 2;
/// Token holders remembered for inspection.
const HOLDER_HISTORY: usize = 64;

/// One knob change to log.
#[derive(Debug, Clone, Copy)]
struct Change {
    knob: Knob,
    from: u64,
    to: u64,
    reason: Reason,
    stat: Option<f64>,
    log_ratio: Option<f64>,
}

/// A probed knob's decision waiting to be logged.
type PendingLog = (Knob, u64, u64, Reason, Option<f64>, Option<f64>);

/// Start value, default and bounds of a knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnobSpec {
    /// Where the tuner starts.
    pub start: u64,
    /// What the backend does without a tuner (regret control and the
    /// fallback use it).
    pub default: u64,
    /// What the tuner may choose (a pin has `lo == hi`).
    pub bounds: KnobBounds,
}

/// Everything a [`TunerCore`] needs to know.
#[derive(Debug, Clone)]
pub struct TunerConfig {
    /// Whether the loops run. When `false` the core never emits an action
    /// and logs nothing.
    pub online: bool,
    /// What "better" means.
    pub objective: Objective,
    /// The seed of every random choice.
    pub seed: u64,
    /// The per-endpoint concurrency limit (loop 2).
    pub limit: KnobSpec,
    /// The readahead maximum in bytes (loop 7), if there is a reader.
    pub readahead: Option<KnobSpec>,
    /// The wire request size. Not read yet: no A1a knob depends on it (the
    /// part-size and request-size loops of A1b will).
    pub request_size: u64,
    /// Test calibration (deadband, SPRT).
    pub calib: Calibration,
}

/// What the shell must do after a call. Every field is "no change" by
/// default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Actions {
    /// Set the endpoint concurrency limit.
    pub set_limit: Option<u32>,
    /// Set the governor's request rate (`Some(None)`: unlimited).
    pub set_rate: Option<Option<f64>>,
    /// Do not issue before this time (a `Retry-After` hold).
    pub hold_until: Option<Micros>,
    /// Set the readahead maximum, in bytes.
    pub set_readahead_max: Option<u64>,
    /// Switch the limiter's own additive increase and slow start off
    /// (`true`: the tuner owns growth) or back on.
    pub external_growth: Option<bool>,
    /// Decisions logged by this call.
    pub logged: u32,
}

impl Actions {
    /// Whether nothing is asked of the shell.
    pub fn is_noop(&self) -> bool {
        self.set_limit.is_none()
            && self.set_rate.is_none()
            && self.hold_until.is_none()
            && self.set_readahead_max.is_none()
            && self.external_growth.is_none()
    }
}

/// Event counters of `stats()`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Decisions logged.
    pub decisions: u64,
    /// Size epochs in which a probe token was held.
    pub probes: u64,
    /// Requests spent on probes (stays 0 in A1a: no knob probed live).
    pub probe_requests: u64,
    /// Regret reverts.
    pub reverts: u64,
    /// Freezes.
    pub freezes: u64,
    /// Fallbacks.
    pub fallbacks: u64,
    /// Control rounds started.
    pub control_rounds: u64,
    /// Requests issued.
    pub requests: u64,
    /// Requests the default plan would have issued
    /// (`requests - probe_requests`: no A1a knob changes request sizes).
    pub default_plan_requests: u64,
    /// R_max for `default_plan_requests`.
    pub r_max: u64,
    /// Throttle or timeout observations.
    pub throttles: u64,
}

/// A read-only view of the tuner for `stats()`; one knob's state is a
/// [`KnobState`].
#[derive(Debug, Clone, PartialEq)]
pub struct TunerSnapshot {
    /// `"startup"`, `"steady"`, `"probe_rtt"`, `"control"`, `"frozen"`,
    /// `"fallback"` or `"reverted"`.
    pub state: &'static str,
    /// The seed in use.
    pub seed: u64,
    /// The estimators.
    pub estimators: EstimatorSnapshot,
    /// The throttle governor.
    pub governor: GovernorSnapshot,
    /// The knobs the tuner owns.
    pub knobs: BTreeMap<Knob, KnobState>,
    /// The counters.
    pub counters: Counters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Frozen { until: Micros, value: u64 },
    Fallback,
    Reverted,
}

/// The accumulator of the running control-round sub-epoch.
#[derive(Debug, Clone)]
struct SubAcc {
    /// Started at the first completion of a request that waited for a
    /// permit and was issued inside the sub-epoch (see [`SubAcc::fold`]).
    acc: Option<EpochAcc>,
    start: Micros,
    backlogged: u32,
}

impl SubAcc {
    fn new(start: Micros) -> Self {
        SubAcc {
            acc: None,
            start,
            backlogged: 0,
        }
    }

    /// Fold in a completed request. Only requests issued inside the
    /// sub-epoch count (one issued before the switch ran under the other
    /// configuration), and the clock starts at the first of them to
    /// complete: until then the window holds time in which no request of
    /// this configuration could have finished, which would inflate the cost
    /// by about latency / window and make a configuration with a longer
    /// latency look worse at the same throughput. That first request only
    /// starts the clock.
    fn fold(&mut self, obs: &Observation) {
        if obs.issued_at < self.start {
            return;
        }
        let backlogged = !obs.app_limited();
        match self.acc.as_mut() {
            Some(acc) => {
                acc.observe(obs);
                if backlogged {
                    self.backlogged += 1;
                }
            }
            None if backlogged => self.acc = Some(EpochAcc::new(obs.at)),
            None => {}
        }
    }
}

/// The tuner's pure core.
#[derive(Debug, Clone)]
pub struct TunerCore {
    online: bool,
    objective: Objective,
    seed: u64,
    limit_spec: KnobSpec,
    ra_spec: Option<KnobSpec>,
    bound: RequestBound,
    started: bool,
    /// Whether the tuner told the shell to switch the limiter's own growth
    /// off (it must not when the limit is pinned: AIMD then keeps growing
    /// it).
    growth_owned: bool,
    /// Whether each of the last [`TIMEOUT_WINDOW`] requests ended in a
    /// timeout (a lone timeout is not a throttle).
    recent_timeouts: VecDeque<bool>,
    now: Micros,
    // Estimation.
    est: Estimators,
    floor: FloorClock,
    /// Lowest bodyless TTFB seen since the floor was last matched: where the
    /// floor moves to when it expires (a lasting RTT rise). Passive: the
    /// limit is no longer halved to re-measure it.
    floor_window_min: Option<Micros>,
    /// When that window started.
    floor_window_start: Micros,
    /// Epochs the stability detector skips after a probe move.
    osc_cool: u8,
    /// When the running floor re-measurement halved the limit, and the
    /// lowest TTFB of the requests issued since (BBR sets RTprop to it).
    probe_since: Option<Micros>,
    /// Set once the re-measurement ended: requests issued before it
    /// (halved limit) may still be in flight and complete after it.
    probe_until: Option<Micros>,
    probe_min: Option<Micros>,
    /// Epochs the limit controller sits out after a configuration switch:
    /// their completions were issued under the old limit.
    settle: u8,
    epoch_start: Micros,
    acc: EpochAcc,
    ttfb_n: u32,
    /// EWMA of the duration of successful requests (microseconds).
    req_dur: f64,
    size: SizeEpoch,
    size_acc: EpochAcc,
    size_index: u64,
    issue_ring: VecDeque<Micros>,
    // Loops.
    gov: Governor,
    gov_rng: TuneRng,
    rate_set: Option<f64>,
    rate_active: bool,
    reported_hold: Option<Micros>,
    limit_ctl: LimitCtl,
    ra_cur: u64,
    tokens: ProbeTokens,
    probed: Vec<ProbeCycle>,
    holders: VecDeque<Option<usize>>,
    /// For each remembered size epoch: whether the token was blocked
    /// (control round, freeze, fallback or revert).
    holders_blocked: VecDeque<bool>,
    // Safety.
    osc: Oscillation,
    freezes: FreezeLedger,
    regret: RegretGuard,
    mode: Mode,
    sub: Option<SubAcc>,
    in_control: bool,
    requests_since_round: u64,
    round_samples: [u32; 3],
    // Values.
    tuned_limit: u32,
    // Bookkeeping.
    ledger: ProbeLedger,
    log: DecisionLog,
    counters: Counters,
}

fn milli(rate: Option<f64>) -> u64 {
    rate.map_or(0, |r| (r * 1000.0).round().max(0.0) as u64)
}

fn clamp_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

impl TunerCore {
    /// A core created at `now` (normally `Micros::ZERO`).
    pub fn new(cfg: TunerConfig, now: Micros) -> Self {
        let base = TuneRng::new(cfg.seed);
        let mut regret_rng = base.fork(FORK_REGRET);
        let mut token_rng = base.fork(FORK_TOKENS);
        let limit_start = clamp_u32(cfg.limit.bounds.clamp(cfg.limit.start));
        let ra_cur = cfg.readahead.map_or(0, |s| s.bounds.clamp(s.start));
        TunerCore {
            online: cfg.online,
            bound: cfg.objective.request_bound(),
            objective: cfg.objective,
            seed: cfg.seed,
            limit_spec: cfg.limit,
            ra_spec: cfg.readahead,
            started: false,
            growth_owned: false,
            recent_timeouts: VecDeque::new(),
            now,
            est: Estimators::new(DEFAULT_EPOCH),
            floor: FloorClock::default(),
            floor_window_min: None,
            floor_window_start: Micros::ZERO,
            osc_cool: 0,
            probe_since: None,
            probe_until: None,
            probe_min: None,
            settle: 0,
            epoch_start: now,
            acc: EpochAcc::new(now),
            ttfb_n: 0,
            req_dur: 0.0,
            size: SizeEpoch::new(now),
            size_acc: EpochAcc::new(now),
            size_index: 0,
            issue_ring: VecDeque::with_capacity(ISSUE_RING),
            gov: Governor::new(GovernorCfg::default()),
            gov_rng: base.fork(FORK_GOVERNOR),
            rate_set: None,
            rate_active: false,
            reported_hold: None,
            limit_ctl: LimitCtl::new(limit_start, cfg.limit.bounds, LimitCfg::default()),
            ra_cur,
            tokens: ProbeTokens::new(0, &mut token_rng),
            probed: Vec::new(),
            holders: VecDeque::new(),
            holders_blocked: VecDeque::new(),
            osc: Oscillation::new(cfg.calib.deadband),
            freezes: FreezeLedger::new(),
            regret: RegretGuard::new(cfg.calib.deadband, &mut regret_rng),
            mode: Mode::Normal,
            sub: None,
            in_control: false,
            requests_since_round: 0,
            round_samples: [0; 3],
            tuned_limit: limit_start,
            ledger: ProbeLedger::new(),
            log: DecisionLog::new(),
            counters: Counters::default(),
        }
    }

    /// Test hook: probe cycles for knobs the live tuner does not probe yet,
    /// so the token rotation can be exercised. Production passes none.
    #[cfg(test)]
    pub(crate) fn with_probed_knobs(mut self, cycles: Vec<ProbeCycle>) -> Self {
        let mut rng = TuneRng::new(self.seed).fork(FORK_TOKENS);
        self.tokens = ProbeTokens::new(cycles.len(), &mut rng);
        self.probed = cycles;
        self
    }

    /// Test hook: replace the limit controller (to plant a controller that
    /// has gone wrong). Also under feature `sim`, for the tune world.
    #[cfg(any(test, feature = "sim"))]
    pub fn replace_limit_ctl(&mut self, ctl: LimitCtl) {
        self.limit_ctl = ctl;
    }

    /// Token holders of the last size epochs (oldest first).
    #[cfg(test)]
    pub(crate) fn holder_history(&self) -> Vec<Option<usize>> {
        self.holders.iter().copied().collect()
    }

    /// Whether the token was blocked in each remembered size epoch.
    #[cfg(test)]
    pub(crate) fn blocked_history(&self) -> Vec<bool> {
        self.holders_blocked.iter().copied().collect()
    }

    /// Backlogged samples of the three sub-epochs of the last control round.
    #[cfg(test)]
    pub(crate) fn round_samples(&self) -> [u32; 3] {
        self.round_samples
    }

    /// When the first regret round is due by time.
    #[cfg(test)]
    pub(crate) fn regret_first_due(&self) -> Micros {
        self.regret.first_due()
    }

    /// The probed cycles (tests).
    #[cfg(test)]
    pub(crate) fn probed(&self) -> &[ProbeCycle] {
        &self.probed
    }

    /// The decisions logged so far (the last 256).
    pub fn decisions(&self) -> &DecisionLog {
        &self.log
    }

    fn epoch_len(&self) -> Micros {
        time_epoch_len(self.floor.min())
    }

    fn limit_pinned(&self) -> bool {
        self.limit_spec.bounds.is_pinned()
    }

    fn ra_pinned(&self) -> bool {
        self.ra_spec.is_none_or(|s| s.bounds.is_pinned())
    }

    fn limit_default(&self) -> u32 {
        clamp_u32(self.limit_spec.bounds.clamp(self.limit_spec.default))
    }

    fn ra_default(&self) -> u64 {
        self.ra_spec.map_or(0, |s| s.bounds.clamp(s.default))
    }

    /// Whether every knob the tuner may move sits at its default.
    fn tuned_equals_defaults(&self) -> bool {
        let limit_eq = self.limit_pinned() || self.tuned_limit == self.limit_default();
        let ra_eq = self.ra_pinned() || self.ra_cur == self.ra_default();
        limit_eq && ra_eq
    }

    fn log_change(&mut self, at: Micros, c: Change, a: &mut Actions) {
        let Change {
            knob,
            from,
            to,
            reason,
            stat,
            log_ratio,
        } = c;
        let d = Decision {
            seq: self.log.total(),
            at,
            knob,
            from,
            to,
            reason,
            stat,
            log_ratio,
            est: self.est.snapshot(),
            seed: self.seed,
        };
        // No tracing here: the core is pure. The shell logs every decision
        // (`fsfast::tune`, WARN for `Decision::is_warn`, rate-limited INFO
        // for the rest) from the records, and it has the endpoint key.
        self.log.push(d);
        self.counters.decisions = self.log.total();
        a.logged += 1;
    }

    /// The issue rate over the last time epoch, in requests per second (the
    /// governor's contract). A session that is younger than the window, or
    /// that was idle before a burst, is measured over the burst itself: a
    /// fixed window would dilute the rate and the first cut would land far
    /// below 0.7 x the rate the throttle happened at.
    fn measured_rate(&self, now: Micros) -> f64 {
        // The last RATE_ISSUES issues within RATE_LOOKBACK: at a low rate a
        // window of one time epoch holds one issue or none and the "rate"
        // is quantised to 10 to 40 per second (review S5), far above the
        // real traffic, so the cut would do nothing.
        let mut n = 0u32;
        let mut oldest = now;
        for &t in self.issue_ring.iter().rev() {
            if now.saturating_sub(t) > RATE_LOOKBACK || n as usize >= RATE_ISSUES {
                break;
            }
            n += 1;
            oldest = t;
        }
        if n == 0 {
            return 0.0;
        }
        // At least 10 ms: a handful of issues in the same millisecond is
        // not a rate.
        let span = now.saturating_sub(oldest).max(Micros(10_000));
        f64::from(n) / span.as_secs_f64().max(1e-6)
    }

    /// First call: take over growth and move to the start values.
    fn begin(&mut self, limit_now: u32, a: &mut Actions) {
        if self.started {
            return;
        }
        self.started = true;
        if !self.limit_pinned() {
            a.external_growth = Some(true);
            self.growth_owned = true;
            if self.tuned_limit != limit_now {
                a.set_limit = Some(self.tuned_limit);
            }
        }
        if let Some(s) = self.ra_spec
            && !s.bounds.is_pinned()
            && self.ra_cur != s.default
        {
            a.set_readahead_max = Some(self.ra_cur);
        }
    }

    /// A request is about to be issued at `now` while `limit_now` is the
    /// limiter's limit: counts it and runs due epoch boundaries.
    pub fn on_issue(&mut self, now: Micros, limit_now: u32) -> Actions {
        let mut a = Actions::default();
        if !self.online {
            return a;
        }
        self.begin(limit_now, &mut a);
        let now = now.max(self.now);
        self.advance(now, limit_now, &mut a);
        self.counters.requests += 1;
        self.requests_since_round += 1;
        self.ledger.note_requests(now, 1);
        self.counters.probe_requests = self.ledger.spent();
        self.counters.default_plan_requests = self
            .counters
            .requests
            .saturating_sub(self.counters.probe_requests);
        self.counters.r_max = self.bound.r_max(self.counters.default_plan_requests);
        if self.issue_ring.len() == ISSUE_RING {
            self.issue_ring.pop_front();
        }
        self.issue_ring.push_back(now);
        self.acc.note_issued();
        a
    }

    /// A request completed. A throttle or timeout cuts the governor's rate
    /// at once, not at the end of the epoch.
    pub fn observe(&mut self, obs: &Observation, limit_now: u32) -> Actions {
        let mut a = Actions::default();
        if !self.online {
            return a;
        }
        self.begin(limit_now, &mut a);
        let now = obs.at.max(self.now);
        self.advance(now, limit_now, &mut a);

        let probe_rtt = self.limit_ctl.in_probe_rtt();
        self.est.observe(obs, probe_rtt);
        if obs.ok
            && obs.bytes_out == 0
            && let Some(t) = obs.ttfb
        {
            // The window is the last `FLOOR_MAX_AGE`: samples from before a
            // lasting rise must not hold the minimum down.
            if obs.at.saturating_sub(self.floor_window_start) > FLOOR_MAX_AGE {
                self.floor_window_min = None;
                self.floor_window_start = obs.at;
            }
            if self.floor.min().is_none_or(|m| t <= m) {
                self.floor_window_min = None;
                self.floor_window_start = obs.at;
            } else {
                self.floor_window_min = Some(self.floor_window_min.map_or(t, |m| m.min(t)));
            }
            self.floor.observe(t, obs.issued_at.saturating_add(t));
            if let Some(since) = self.probe_since
                && obs.issued_at >= since
            {
                match self.probe_until {
                    Some(until) if obs.issued_at >= until => {
                        // Past the window: nothing more to learn from it.
                        self.probe_since = None;
                        self.probe_until = None;
                        self.probe_min = None;
                    }
                    until => {
                        let m = self.probe_min.map_or(t, |m| m.min(t));
                        self.probe_min = Some(m);
                        // A request issued during the halving can finish
                        // after the re-measurement ended (the hold is one
                        // old RTT, the RTT may have risen): rebase on
                        // arrival. (BBR sets RTprop to this minimum, even
                        // when it is higher than the old floor.)
                        if until.is_some() {
                            self.floor.rebase(m, obs.at);
                        }
                    }
                }
            }
        }
        if obs.ok {
            let d = obs.at.saturating_sub(obs.issued_at).0 as f64;
            self.req_dur = if self.req_dur == 0.0 {
                d
            } else {
                0.95 * self.req_dur + 0.05 * d
            };
        }
        self.acc.observe(obs);
        let backlogged = !obs.app_limited();
        if backlogged {
            self.size.note_backlogged();
            if obs.bytes_out == 0 && obs.ttfb.is_some() {
                self.ttfb_n += 1;
            }
        }
        self.size_acc.observe(obs);
        // Control sub-epochs count only requests issued inside them: a
        // request issued before the configuration switched ran under the
        // other configuration.
        if let Some(sub) = self.sub.as_mut() {
            sub.fold(obs);
        }

        self.recent_timeouts
            .push_back(obs.signal == Signal::Timeout);
        if self.recent_timeouts.len() > TIMEOUT_WINDOW {
            self.recent_timeouts.pop_front();
        }
        if obs.signal == Signal::Throttle {
            self.on_throttle(obs, now, &mut a);
        } else if obs.signal == Signal::Timeout {
            let clustered =
                self.recent_timeouts.iter().filter(|t| **t).count() >= TIMEOUTS_TO_THROTTLE;
            if clustered {
                self.on_throttle(obs, now, &mut a);
            } else {
                self.counters.throttles += 1;
            }
        }
        a
    }

    fn on_throttle(&mut self, obs: &Observation, now: Micros, a: &mut Actions) {
        self.counters.throttles += 1;
        let len = self.epoch_len();
        let measured = self.measured_rate(now);
        let d = self
            .gov
            .on_throttle(now, len, measured, obs.retry_after, &mut self.gov_rng);
        if let GovDecision::Cut { from, to } = d {
            a.set_rate = Some(Some(to));
            self.rate_set = Some(to);
            self.rate_active = true;
            self.log_change(
                now,
                Change {
                    knob: Knob::RequestRate,
                    from: milli(from),
                    to: milli(Some(to)),
                    reason: Reason::Throttle,
                    stat: None,
                    log_ratio: None,
                },
                a,
            );
        }
        let hold = self.gov.hold_until();
        if hold != self.reported_hold {
            self.reported_hold = hold;
            a.hold_until = hold;
        }
    }

    /// Close every epoch that ended by `now`.
    fn advance(&mut self, now: Micros, limit_now: u32, a: &mut Actions) {
        self.now = now;
        let len = self.epoch_len();
        let end = self.epoch_start.saturating_add(len);
        if now < end {
            return;
        }
        let carried = self.close_epoch(end, limit_now, a);
        // A long gap without traffic is one empty epoch, not thousands. A
        // carried epoch keeps its samples (review S11): when completions
        // are sparser than one per epoch the carry would otherwise be wiped
        // before it ever reaches the sample count, and no epoch would ever
        // decide.
        let len = self.epoch_len();
        if now >= self.epoch_start.saturating_add(len) {
            self.epoch_start = now;
            if !carried {
                self.acc = EpochAcc::new(now);
                self.ttfb_n = 0;
            }
        }
        if self.size.ready(now) {
            self.close_size_epoch(now, a);
        }
    }

    /// Returns whether the epoch was carried into the next one (its samples
    /// are kept in the accumulator).
    fn close_epoch(&mut self, end: Micros, limit_now: u32, a: &mut Actions) -> bool {
        // An epoch the limit controller cannot read (fewer TTFB samples than
        // it needs) is carried into the next one instead of being dropped:
        // when requests take much longer than an epoch, no epoch alone ever
        // holds enough, the tuner (which owns growth) would hold on
        // `NoSamples` for ever and the limiter's cuts would ratchet the
        // limit down (F-a1a-1). The carry is bounded, so a quiet endpoint
        // still closes epochs.
        if self.mode == Mode::Normal
            && self.sub.is_none()
            && !self.limit_ctl.in_probe_rtt()
            && self.ttfb_n < self.limit_ctl.min_ttfb_samples()
            && end.saturating_sub(self.acc.start())
                < Micros(self.epoch_len().0.saturating_mul(MAX_CARRY_EPOCHS))
        {
            self.epoch_start = end;
            self.governor_epoch(end, a);
            return true;
        }
        let acc = std::mem::replace(&mut self.acc, EpochAcc::new(end));
        let ttfb_n = std::mem::take(&mut self.ttfb_n);
        let summary = acc.close(end);
        self.epoch_start = end;
        self.governor_epoch(end, a);
        match self.mode {
            Mode::Fallback | Mode::Reverted => {}
            Mode::Frozen { until, value } => {
                if end >= until {
                    self.mode = Mode::Normal;
                    if !self.limit_pinned() && !self.growth_owned {
                        self.growth_owned = true;
                        a.external_growth = Some(true);
                    }
                    self.osc.clear();
                    self.settle = SETTLE_PROBE_END;
                    self.log_change(
                        end,
                        Change {
                            knob: Knob::EndpointConcurrency,
                            from: value,
                            to: value,
                            reason: Reason::Unfreeze,
                            stat: None,
                            log_ratio: None,
                        },
                        a,
                    );
                } else if !self.limit_pinned() {
                    let now_v = u64::from(limit_now);
                    if now_v < value {
                        // Below the frozen value only a loss cut of the
                        // limiter can have taken it (its growth is ours):
                        // continue from the cut instead of undoing it, but
                        // never from below the configured range.
                        let kept = self.limit_spec.bounds.clamp(now_v);
                        self.mode = Mode::Frozen { until, value: kept };
                        self.tuned_limit = clamp_u32(kept);
                        if kept != now_v {
                            a.set_limit = Some(clamp_u32(kept));
                        }
                    } else if now_v > value {
                        a.set_limit = Some(clamp_u32(value));
                    }
                }
            }
            Mode::Normal => {
                if self.sub.is_some() {
                    self.regret_tick(end, limit_now, a);
                } else {
                    self.limit_epoch(&summary, ttfb_n, limit_now, end, a);
                    if self.mode == Mode::Normal
                        && !self.limit_ctl.in_probe_rtt()
                        && self.regret.due(
                            end,
                            self.requests_since_round,
                            self.tuned_equals_defaults(),
                        )
                    {
                        self.regret.start(end);
                        self.counters.control_rounds += 1;
                        self.sub = Some(SubAcc::new(end));
                    }
                }
            }
        }
        false
    }

    /// Governor housekeeping each epoch: follow the recovery curve and lift
    /// the rate limit once the curve is well past the old rate.
    fn governor_epoch(&mut self, end: Micros, a: &mut Actions) {
        if !self.rate_active {
            return;
        }
        let Some(last) = self.gov.snapshot().last_cut else {
            return;
        };
        let k = self.gov.recovery_secs().max(1.0);
        if end.saturating_sub(last).as_secs_f64() >= 2.0 * k {
            self.rate_active = false;
            let from = milli(self.rate_set);
            self.rate_set = None;
            a.set_rate = Some(None);
            self.log_change(
                end,
                Change {
                    knob: Knob::RequestRate,
                    from,
                    to: 0,
                    reason: Reason::Recovery,
                    stat: None,
                    log_ratio: None,
                },
                a,
            );
            return;
        }
        let measured = self.measured_rate(end);
        if let Some(r) = self.gov.rate_at(end, measured) {
            let changed = self
                .rate_set
                .is_none_or(|cur| (r - cur).abs() > 0.02 * cur.max(1e-9));
            if changed {
                self.rate_set = Some(r);
                a.set_rate = Some(Some(r));
            }
        }
    }

    fn limit_epoch(
        &mut self,
        s: &EpochSummary,
        ttfb_n: u32,
        limit_now: u32,
        end: Micros,
        a: &mut Actions,
    ) {
        let bounds = self.limit_spec.bounds;
        if !self.limit_ctl.in_probe_rtt() && !self.limit_ctl.in_probe() {
            // A loss cut can have taken the limit below the range: the
            // limit the tuner would restore after a control round stays
            // inside it.
            self.tuned_limit = clamp_u32(bounds.clamp(u64::from(limit_now)));
        }
        // The limit climbs on what the application gets done per second of
        // wall time, every completion included. The backlogged-only rate the
        // cost objective uses would hide exactly the gain a higher limit
        // buys: requests that stop waiting for a permit become app-limited
        // and leave its numerator while their time still overlaps it (a
        // closed-loop load just above the limit reads slower at a limit that
        // serves it). A lull in demand lowers this rate too, which only
        // makes a probe look worse: the gate below keeps such epochs out.
        let wall = s.end.0.saturating_sub(s.start.0);
        let delivery_rate = (wall > 0 && s.completed_units > 0)
            .then(|| s.completed_units as f64 / Micros(wall).as_secs_f64());
        // A floor that no sample has matched for `FLOOR_MAX_AGE` moves to the
        // lowest sample since: after a lasting RTT rise the epoch length and
        // the readahead formula must not stay on the old floor.
        if self.floor.age(end) > FLOOR_MAX_AGE
            && let Some(m) = self.floor_window_min
            && let Some(f) = self.floor.min()
            && m.0 as f64 >= FLOOR_RISE * f.0 as f64
        {
            // Only a clear rise: a little queueing at the limit puts every
            // sample slightly above the floor and is not a new floor.
            self.floor_window_min = None;
            self.floor.rebase(m, end);
        }
        let e = LimitEpoch {
            limit_now,
            utilized: s.utilized,
            // Wall coverage of the backlogged requests, scaled by their share
            // of the epoch's requests: a few long backlogged requests among
            // many app-limited ones leave the epoch mostly app-limited.
            backlogged_fraction: s.backlogged_fraction * {
                let total = s.backlogged + s.app_limited;
                if total == 0 {
                    1.0
                } else {
                    s.backlogged as f64 / total as f64
                }
            },
            // `LimitEpoch` wants microseconds; the epoch summary is in seconds.
            ttfb_short: s.ttfb_median.map(|v| v * 1e6),
            ttfb_samples: ttfb_n,
            delivery_rate,
            min_rtt: self.floor.min(),
            min_rtt_age: self.floor.age(end),
            // One throttle or timeout in fifty requests is the endpoint's
            // noise (the governor still sees every one): only a larger
            // share stops the growth and ends STARTUP.
            throttled: {
                let failed = s.errors[Signal::Throttle.index()] + s.errors[Signal::Timeout.index()];
                failed > 0 && failed * 50 > s.completed
            },
        };
        // STARTUP's doubling is growth, not oscillation: its epochs differ in
        // cost by construction, so they must not reach the detector (the
        // CoV rule fired on the first ramp-up).
        if self.settle > 0 && !self.limit_ctl.in_probe_rtt() {
            self.settle -= 1;
            return;
        }
        let was_startup = self.limit_ctl.in_startup();
        let was_probe = self.limit_ctl.in_probe_rtt();
        let dec = self.limit_ctl.on_epoch(&e, end);
        let is_probe = self.limit_ctl.in_probe_rtt();
        if !was_probe && is_probe {
            self.probe_since = Some(end);
            self.probe_until = None;
            self.probe_min = None;
        } else if was_probe && !is_probe {
            // The limit was halved: the lowest TTFB since is the unqueued
            // floor, even when it is higher than the old one (a lasting RTT
            // rise must not leave the epoch length on a stale floor).
            if let Some(m) = self.probe_min {
                self.floor.rebase(m, end);
            }
            self.probe_until = Some(end);
        }
        match dec {
            LimitDecision::Set {
                reason: Reason::Startup,
                ..
            } => self.settle = SETTLE_STARTUP,
            LimitDecision::Set {
                reason: Reason::ProbeRttEnd,
                ..
            }
            | LimitDecision::Hold(Reason::ProbeRttEnd) => self.settle = SETTLE_PROBE_END,
            _ => {}
        }
        let mut probing = self.limit_ctl.in_probe_rtt()
            || self.limit_ctl.in_probe()
            || was_startup
            || self.limit_ctl.in_startup();
        match dec {
            LimitDecision::Hold(r) => {
                probing |= matches!(r, Reason::ProbeRtt | Reason::ProbeRttEnd);
            }
            LimitDecision::Set { limit, reason } => {
                probing |= matches!(
                    reason,
                    Reason::ProbeRtt
                        | Reason::ProbeRttEnd
                        | Reason::ProbeUp
                        | Reason::ProbeDown
                        | Reason::ProbeRevert
                );
                let to = clamp_u32(bounds.clamp(u64::from(limit)));
                if to != limit_now {
                    a.set_limit = Some(to);
                    self.log_change(
                        end,
                        Change {
                            knob: Knob::EndpointConcurrency,
                            from: u64::from(limit_now),
                            to: u64::from(to),
                            reason,
                            stat: None,
                            log_ratio: None,
                        },
                        a,
                    );
                }
                // A probe's limit is on trial, not the held configuration.
                if reason != Reason::ProbeRtt
                    && !matches!(reason, Reason::ProbeUp | Reason::ProbeDown)
                {
                    self.tuned_limit = to;
                }
            }
        }
        // The first epochs after a probe started, ended or was aborted still
        // carry its transient.
        if self.limit_ctl.take_probe_event() {
            // A deliberate move is a regime change, not an oscillation: the
            // detector starts a fresh history.
            self.osc.clear();
            self.osc_cool = OSC_COOL_EPOCHS;
        }
        if probing || bounds.is_pinned() {
            return;
        }
        if self.osc_cool > 0 {
            self.osc_cool -= 1;
            return;
        }
        // An epoch with few backlogged samples is too noisy to judge.
        if s.backlogged < MIN_EPOCH_SAMPLES {
            return;
        }
        if let Some(cost) = self.objective.cost(&s.cost)
            && let Some(f) = self.osc.push(u64::from(limit_now), cost)
        {
            // Freezing a knob that never moved changes nothing, and counting
            // it would walk a stationary endpoint into the permanent
            // fallback: a swing of the cost at one value is the endpoint's.
            if !self.osc.last_fire_was_constant() {
                self.on_freeze(f, end, a.set_limit.unwrap_or(limit_now), a);
            }
        }
    }

    fn on_freeze(&mut self, f: Freeze, end: Micros, limit_now: u32, a: &mut Actions) {
        self.counters.freezes += 1;
        match self.freezes.on_freeze(end) {
            FreezeOutcome::Hold { until } => {
                let value = self.limit_spec.bounds.clamp(f.value);
                self.mode = Mode::Frozen { until, value };
                self.tuned_limit = clamp_u32(value);
                if self.growth_owned {
                    // The limiter regrows to the frozen value after a loss
                    // cut; the tuner takes growth back at the unfreeze.
                    self.growth_owned = false;
                    a.external_growth = Some(false);
                }
                if u64::from(limit_now) != value {
                    a.set_limit = Some(clamp_u32(value));
                }
                self.log_change(
                    end,
                    Change {
                        knob: Knob::EndpointConcurrency,
                        from: u64::from(limit_now),
                        to: value,
                        reason: Reason::Freeze,
                        stat: None,
                        log_ratio: None,
                    },
                    a,
                );
            }
            FreezeOutcome::Fallback => {
                self.counters.fallbacks += 1;
                self.stop_loops(Mode::Fallback, Reason::Fallback, end, limit_now, a);
            }
        }
    }

    /// Fallback or revert: back to the defaults, loops 2 and 7 stop for the
    /// session (the governor keeps running).
    fn stop_loops(
        &mut self,
        mode: Mode,
        reason: Reason,
        end: Micros,
        limit_now: u32,
        a: &mut Actions,
    ) {
        self.mode = mode;
        self.sub = None;
        self.in_control = false;
        let default = self.limit_default();
        if !self.limit_pinned() {
            a.set_limit = Some(default);
        }
        if self.ra_spec.is_some() && !self.ra_pinned() {
            let d = self.ra_default();
            self.ra_cur = d;
            a.set_readahead_max = Some(d);
        }
        if self.growth_owned {
            self.growth_owned = false;
            a.external_growth = Some(false);
        }
        let from = u64::from(if self.limit_pinned() {
            limit_now
        } else {
            self.tuned_limit
        });
        self.tuned_limit = if self.limit_pinned() {
            self.tuned_limit
        } else {
            default
        };
        self.log_change(
            end,
            Change {
                knob: Knob::EndpointConcurrency,
                from,
                to: u64::from(default),
                reason,
                stat: None,
                log_ratio: None,
            },
            a,
        );
    }

    fn apply_config(&mut self, cfg: Config, end: Micros, limit_now: u32, a: &mut Actions) {
        match cfg {
            Config::Defaults => {
                self.in_control = true;
                let d = self.limit_default();
                if !self.limit_pinned() && d != limit_now {
                    a.set_limit = Some(d);
                    self.log_change(
                        end,
                        Change {
                            knob: Knob::EndpointConcurrency,
                            from: u64::from(limit_now),
                            to: u64::from(d),
                            reason: Reason::Control,
                            stat: None,
                            log_ratio: None,
                        },
                        a,
                    );
                }
                if self.ra_spec.is_some() && !self.ra_pinned() && self.ra_cur != self.ra_default() {
                    a.set_readahead_max = Some(self.ra_default());
                }
            }
            Config::Tuned => {
                self.in_control = false;
                // The control configuration ran at the default: a limit
                // below it can only be a loss cut of the limiter during the
                // round. Continue from the cut instead of undoing it.
                if !self.limit_pinned() && limit_now < self.limit_default() {
                    self.tuned_limit = clamp_u32(
                        self.limit_spec
                            .bounds
                            .clamp(u64::from(self.tuned_limit.min(limit_now))),
                    );
                }
                if !self.limit_pinned() && self.tuned_limit != limit_now {
                    a.set_limit = Some(self.tuned_limit);
                    self.log_change(
                        end,
                        Change {
                            knob: Knob::EndpointConcurrency,
                            from: u64::from(limit_now),
                            to: u64::from(self.tuned_limit),
                            reason: Reason::Control,
                            stat: None,
                            log_ratio: None,
                        },
                        a,
                    );
                }
                if self.ra_spec.is_some() && !self.ra_pinned() && self.ra_cur != self.ra_default() {
                    a.set_readahead_max = Some(self.ra_cur);
                }
            }
        }
    }

    fn regret_tick(&mut self, end: Micros, limit_now: u32, a: &mut Actions) {
        let len = self.epoch_len();
        let (elapsed, backlogged) = match &self.sub {
            Some(s) => (end.saturating_sub(s.start), s.backlogged),
            None => return,
        };
        let cap = super::regret::sub_epoch_cap(Micros(self.req_dur as u64), limit_now);
        if !self
            .regret
            .sub_epoch_done_within(elapsed, len, backlogged, cap)
        {
            return;
        }
        let Some(sub) = self.sub.take() else {
            return;
        };
        let stage = self.regret.stage().unwrap_or(0).min(2);
        self.round_samples[stage] = sub.backlogged;
        let cost = match sub.acc {
            Some(acc) if sub.backlogged >= super::regret::SUB_EPOCH_SAMPLES => {
                self.objective.cost(&acc.close(end).cost)
            }
            _ => None,
        };
        match self.regret.on_sub_epoch(cost) {
            RegretStep::Apply(cfg) => {
                self.apply_config(cfg, end, limit_now, a);
                self.sub = Some(SubAcc::new(end));
            }
            RegretStep::Verdict(v) => {
                if self.in_control {
                    self.apply_config(Config::Tuned, end, limit_now, a);
                }
                // The epochs right after the round drain requests issued
                // under the other configuration.
                self.settle = SETTLE_PROBE_END;
                if let RoundVerdict::Fail { log_ratio } = v {
                    self.log_change(
                        end,
                        Change {
                            knob: Knob::EndpointConcurrency,
                            from: u64::from(self.tuned_limit),
                            to: u64::from(self.tuned_limit),
                            reason: Reason::ControlFail,
                            stat: None,
                            log_ratio: Some(log_ratio),
                        },
                        a,
                    );
                }
                self.regret.round_finished(end);
                self.requests_since_round = 0;
            }
            RegretStep::Revert => {
                self.regret.round_finished(end);
                self.requests_since_round = 0;
                self.counters.reverts += 1;
                self.stop_loops(Mode::Reverted, Reason::RegretRevert, end, limit_now, a);
            }
        }
    }

    fn close_size_epoch(&mut self, now: Micros, a: &mut Actions) {
        let acc = std::mem::replace(&mut self.size_acc, EpochAcc::new(now));
        let sum = acc.close(now);
        self.size.restart(now);
        let idx = self.size_index;
        self.size_index += 1;
        let active = self.mode == Mode::Normal && self.sub.is_none();
        let holder = self.tokens.holder(idx, !active);
        if self.holders.len() == HOLDER_HISTORY {
            self.holders.pop_front();
            self.holders_blocked.pop_front();
        }
        self.holders.push_back(holder);
        self.holders_blocked.push_back(!active);
        if holder.is_some() {
            self.counters.probes += 1;
        }
        let est = self.est.snapshot();
        let cost = self.objective.cost(&sum.cost);
        let delivery_rate = (sum.cost.backlogged_secs > 0.0 && sum.cost.useful_units > 0)
            .then(|| sum.cost.useful_units as f64 / sum.cost.backlogged_secs);
        let sub = SubEpoch {
            cost,
            delivery_rate,
            app_limited: sum.backlogged_fraction < 0.5,
            mem_fail_frac: 0.0,
            error_rate: est.other_error_rate,
            baseline_error_rate: est.other_error_rate,
        };
        let mut logs: Vec<PendingLog> = Vec::new();
        for (i, cycle) in self.probed.iter_mut().enumerate() {
            let knob = PROBED_KNOBS[i % PROBED_KNOBS.len()];
            match cycle.on_sub_epoch(sub, holder == Some(i)) {
                ProbeDecision::Keep {
                    from,
                    to,
                    stat,
                    log_ratio,
                    reason,
                } => logs.push((knob, from, to, reason, Some(stat), Some(log_ratio))),
                ProbeDecision::Revert { from, to, reason } => {
                    logs.push((knob, from, to, reason, None, None));
                }
                ProbeDecision::Hold | ProbeDecision::Apply(_) => {}
            }
        }
        for (knob, from, to, reason, stat, lr) in logs {
            self.log_change(
                now,
                Change {
                    knob,
                    from,
                    to,
                    reason,
                    stat,
                    log_ratio: lr,
                },
                a,
            );
        }
        // Loop 7: formula-driven, not probed, and not while a control round
        // or a fallback owns the configuration.
        if let Some(spec) = self.ra_spec
            && active
        {
            let r1 = est.r1.filter(|_| est.r1_confident);
            let d = ReadaheadCtl::on_size_epoch(self.ra_cur, r1, self.floor.min(), spec.bounds);
            if let RaDecision::Set { to, reason } = d {
                let from = self.ra_cur;
                self.ra_cur = to;
                a.set_readahead_max = Some(to);
                self.log_change(
                    now,
                    Change {
                        knob: Knob::ReadaheadMax,
                        from,
                        to,
                        reason,
                        stat: None,
                        log_ratio: None,
                    },
                    a,
                );
            }
        }
    }

    /// The state label of `snapshot()`.
    fn state_label(&self) -> &'static str {
        match self.mode {
            Mode::Frozen { .. } => "frozen",
            Mode::Fallback => "fallback",
            Mode::Reverted => "reverted",
            Mode::Normal => {
                if self.in_control {
                    "control"
                } else if self.limit_ctl.in_probe_rtt() {
                    "probe_rtt"
                } else if self.limit_ctl.in_startup() {
                    "startup"
                } else {
                    "steady"
                }
            }
        }
    }

    /// A read-only view for `stats()`.
    pub fn snapshot(&self) -> TunerSnapshot {
        let source = |b: KnobBounds| {
            if !self.online {
                KnobSource::Default
            } else if b.is_pinned() {
                KnobSource::UserPinned
            } else {
                KnobSource::Online
            }
        };
        let mut knobs = BTreeMap::new();
        let l = self.limit_spec;
        knobs.insert(
            Knob::EndpointConcurrency,
            KnobState {
                value: u64::from(self.tuned_limit),
                default: l.default,
                source: source(l.bounds),
                lo: l.bounds.lo,
                hi: l.bounds.hi,
            },
        );
        if let Some(r) = self.ra_spec {
            knobs.insert(
                Knob::ReadaheadMax,
                KnobState {
                    value: self.ra_cur,
                    default: r.default,
                    source: source(r.bounds),
                    lo: r.bounds.lo,
                    hi: r.bounds.hi,
                },
            );
        }
        let mut counters = self.counters;
        counters.decisions = self.log.total();
        TunerSnapshot {
            state: self.state_label(),
            seed: self.seed,
            estimators: self.est.snapshot(),
            governor: self.gov.snapshot(),
            knobs,
            counters,
        }
    }

    /// The decision log's hash folded with the snapshot numbers: equal
    /// across two runs iff they made the same decisions and ended in the
    /// same state.
    pub fn trace_hash(&self) -> u64 {
        let s = self.snapshot();
        let mut h = Fnv::new();
        h.u64(self.log.fold_hash());
        h.u64(s.seed);
        h.str(s.state);
        hash_estimators(&mut h, &s.estimators);
        h.opt_f64(s.governor.rate);
        h.f64(s.governor.w_max);
        h.u64(u64::from(s.governor.cuts));
        h.opt_u64(s.governor.last_cut.map(|m| m.0));
        for (k, v) in &s.knobs {
            h.str(k.name());
            h.u64(v.value);
            h.u64(v.default);
            h.u64(v.lo);
            h.u64(v.hi);
        }
        let c = s.counters;
        for v in [
            c.decisions,
            c.probes,
            c.probe_requests,
            c.reverts,
            c.freezes,
            c.fallbacks,
            c.control_rounds,
            c.requests,
            c.default_plan_requests,
            c.r_max,
            c.throttles,
        ] {
            h.u64(v);
        }
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::synth::{Driver, SynthEndpoint};
    use super::*;
    use crate::stats::{OpKind, PriceClass};
    use crate::tune::probe::Ladder;

    const MIB: u64 = 1 << 20;
    const DB: f64 = 0.048_790_164_169_432_01;

    fn spec(start: u64, default: u64, lo: u64, hi: u64) -> KnobSpec {
        KnobSpec {
            start,
            default,
            bounds: KnobBounds { lo, hi },
        }
    }

    fn cfg(seed: u64) -> TunerConfig {
        TunerConfig {
            online: true,
            objective: Objective::default(),
            seed,
            limit: spec(4, 32, 1, 64),
            readahead: None,
            request_size: 8 * MIB,
            calib: Calibration::DEFAULT,
        }
    }

    fn ep(capacity: u32) -> SynthEndpoint {
        SynthEndpoint::new(capacity, Micros(50_000))
    }

    fn secs(s: u64) -> Micros {
        Micros(s * 1_000_000)
    }

    fn mk_obs(issued: u64, at: u64, ok: bool, signal: Signal, limit: u32) -> Observation {
        Observation {
            issued_at: Micros(issued),
            at: Micros(at),
            op: OpKind::Read,
            class: PriceClass::Get,
            ok,
            signal,
            retry_after: None,
            ttfb: Some(Micros(at - issued)),
            bytes_in: if ok { MIB } else { 0 },
            bytes_out: 0,
            in_flight_at_issue: limit,
            limit_at_issue: limit,
            waiter: true,
        }
    }

    fn count(core: &TunerCore, knob: Knob, reason: Reason) -> usize {
        core.decisions()
            .iter()
            .filter(|d| d.knob == knob && d.reason == reason)
            .count()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(24)))]

        #[test]
        fn offline_core_emits_nothing(
            seed in any::<u64>(),
            capacity in 1u32..64,
            throttle in proptest::option::of(1u32..64),
            think_ms in 0u64..50,
        ) {
            let mut c = cfg(seed);
            c.online = false;
            c.readahead = Some(spec(64 * MIB, 64 * MIB, 8 * MIB, 128 * MIB));
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut e = ep(capacity);
            e.throttle_above = throttle;
            e.think_time = Micros(think_ms * 1000);
            let mut d = Driver::new(e, 8, seed);
            d.run(Some(&mut core), secs(20));
            prop_assert!(d.log.issued > 0);
            prop_assert!(d.log.set_limit.is_empty());
            prop_assert!(d.log.set_rate.is_empty());
            prop_assert!(d.log.set_readahead.is_empty());
            prop_assert!(d.log.external_growth.is_empty());
            prop_assert_eq!(core.decisions().total(), 0);
            prop_assert_eq!(core.snapshot().counters.requests, 0);
            prop_assert_eq!(d.limit, 8);
            prop_assert_eq!(d.rate, None);
        }

        #[test]
        fn pinned_knobs_never_move(
            seed in any::<u64>(),
            capacity in 1u32..64,
            throttle in proptest::option::of(1u32..64),
            rate_cap in proptest::option::of(5.0f64..500.0),
            think_ms in 0u64..30,
            pin in 1u64..64,
        ) {
            let mut c = cfg(seed);
            c.limit = spec(pin, 32, pin, pin);
            c.readahead = Some(spec(32 * MIB, 64 * MIB, 32 * MIB, 32 * MIB));
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut e = ep(capacity);
            e.throttle_above = throttle;
            e.rate_cap = rate_cap;
            e.think_time = Micros(think_ms * 1000);
            let mut d = Driver::new(e, pin as u32, seed);
            d.run(Some(&mut core), secs(30));
            prop_assert!(d.log.issued > 0);
            prop_assert!(d.log.set_limit.is_empty(), "{:?}", d.log.set_limit);
            prop_assert!(d.log.set_readahead.is_empty(), "{:?}", d.log.set_readahead);
            prop_assert!(d.log.external_growth.is_empty(), "{:?}", d.log.external_growth);
            let snap = core.snapshot();
            prop_assert_eq!(snap.knobs[&Knob::EndpointConcurrency].value, pin);
            prop_assert_eq!(snap.knobs[&Knob::ReadaheadMax].value, 32 * MIB);
        }

        #[test]
        fn bounds_never_violated(
            seed in any::<u64>(),
            capacity in 1u32..128,
            throttle in proptest::option::of(1u32..64),
            rate_cap in proptest::option::of(5.0f64..500.0),
            lo in 1u64..16,
            span in 1u64..48,
            think_ms in 0u64..30,
        ) {
            let hi = lo + span;
            let mut c = cfg(seed);
            c.limit = spec(lo, hi, lo, hi);
            c.readahead = Some(spec(16 * MIB, 64 * MIB, 8 * MIB, 128 * MIB));
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut e = ep(capacity);
            e.throttle_above = throttle;
            e.rate_cap = rate_cap;
            e.think_time = Micros(think_ms * 1000);
            let mut d = Driver::new(e, lo as u32, seed);
            d.run(Some(&mut core), secs(40));
            for &(_, l) in &d.log.set_limit {
                prop_assert!((lo..=hi).contains(&u64::from(l)), "limit {l} outside {lo}..={hi}");
            }
            for &r in &d.log.set_readahead {
                prop_assert!((8 * MIB..=128 * MIB).contains(&r), "readahead {r}");
            }
            for dec in core.decisions().iter() {
                match dec.knob {
                    Knob::EndpointConcurrency => {
                        prop_assert!((lo..=hi).contains(&dec.to) || dec.reason == Reason::Unfreeze);
                    }
                    Knob::ReadaheadMax => prop_assert!((8 * MIB..=128 * MIB).contains(&dec.to)),
                    _ => {}
                }
            }
        }

        #[test]
        fn throttles_always_cut_at_most_once_per_time_epoch(
            seed in any::<u64>(),
            gaps in proptest::collection::vec(0u64..300_000, 1..200),
        ) {
            let mut core = TunerCore::new(cfg(seed), Micros::ZERO);
            let mut t = 1_000u64;
            let mut last_cut: Option<u64> = None;
            for g in gaps {
                t += g;
                let before = count(&core, Knob::RequestRate, Reason::Throttle);
                let o = mk_obs(t.saturating_sub(500), t, false, Signal::Throttle, 8);
                core.observe(&o, 8);
                let after = count(&core, Knob::RequestRate, Reason::Throttle);
                // No RTT floor is known (no successful request), so the
                // time epoch is 100 ms.
                let expect = last_cut.is_none_or(|l| t - l >= 100_000);
                prop_assert_eq!(after - before, usize::from(expect), "t={}, last={:?}", t, last_cut);
                if expect {
                    last_cut = Some(t);
                }
            }
        }

        #[test]
        fn app_limited_traffic_never_lowers_btlbw_or_moves_a_knob(
            seed in any::<u64>(),
            capacity in 4u32..64,
            think_ms in 20u64..400,
            clients in 1u32..12,
        ) {
            let mut c = cfg(seed);
            c.limit = spec(32, 32, 1, 64);
            c.readahead = Some(spec(16 * MIB, 16 * MIB, 8 * MIB, 128 * MIB));
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut e = ep(capacity);
            e.clients = clients;
            e.think_time = Micros(think_ms * 1000);
            let mut d = Driver::new(e, 32, seed);
            d.run(Some(&mut core), secs(40));
            prop_assert!(d.log.issued > 20);
            prop_assert!(d.log.set_limit.is_empty(), "{:?}", d.log.set_limit);
            prop_assert!(d.log.set_readahead.is_empty());
            let s = core.snapshot();
            prop_assert_eq!(s.estimators.btlbw, None);
            prop_assert_eq!(s.knobs[&Knob::EndpointConcurrency].value, 32);
        }

        #[test]
        fn requests_never_exceed_r_max(
            seed in any::<u64>(),
            capacity in 1u32..64,
            throttle in proptest::option::of(1u32..64),
            rate_cap in proptest::option::of(5.0f64..500.0),
        ) {
            let mut core = TunerCore::new(cfg(seed), Micros::ZERO);
            let mut e = ep(capacity);
            e.throttle_above = throttle;
            e.rate_cap = rate_cap;
            let mut d = Driver::new(e, 4, seed);
            d.run(Some(&mut core), secs(30));
            let c = core.snapshot().counters;
            prop_assert!(c.requests > 0);
            prop_assert_eq!(c.requests, d.log.issued);
            prop_assert_eq!(c.probe_requests, 0);
            prop_assert_eq!(c.default_plan_requests, c.requests);
            prop_assert_eq!(c.r_max, RequestBound { slack: 0.03 }.r_max(c.default_plan_requests));
            prop_assert!(c.requests <= c.r_max);
        }
    }

    #[test]
    fn throttle_acts_immediately_not_at_epoch_end() {
        let mut core = TunerCore::new(cfg(1), Micros::ZERO);
        // A throttle 10 ms into the first 100 ms epoch.
        let mut o = mk_obs(2_000, 10_000, false, Signal::Throttle, 8);
        o.retry_after = Some(Micros(2_000_000));
        let a = core.observe(&o, 8);
        let rate = a.set_rate.expect("cut at once").expect("a finite rate");
        assert!(rate > 0.0);
        assert_eq!(a.hold_until, None, "one Retry-After does not hold the host");
        assert_eq!(a.logged, 1);
        let d = core.decisions().iter().next().unwrap();
        assert_eq!((d.knob, d.reason), (Knob::RequestRate, Reason::Throttle));
        assert_eq!(d.from, 0, "unlimited before the first cut");
        assert_eq!(d.at, Micros(10_000));
        // A timeout counts too, but inside the dedup window it only extends
        // the hold.
        let o = mk_obs(3_000, 20_000, false, Signal::Timeout, 8);
        let a = core.observe(&o, 8);
        assert_eq!(a.set_rate, None);
        assert_eq!(core.snapshot().counters.throttles, 2);
        // Other failures never reach the governor.
        let o = mk_obs(3_000, 500_000, false, Signal::Error, 8);
        core.observe(&o, 8);
        assert_eq!(core.snapshot().counters.throttles, 2);
    }

    #[test]
    fn app_limited_phase_keeps_btlbw() {
        let mut c = cfg(5);
        c.limit = spec(32, 32, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut d = Driver::new(ep(32), 32, 5);
        d.run(Some(&mut core), secs(30));
        assert!(
            core.snapshot().estimators.btlbw.is_some_and(|b| b > 0.0),
            "no BtlBw"
        );
        // The clients now think for half a second, and the limit sits above
        // the number of clients (as a user raising it would leave it): no
        // request waits for a permit any more.
        d.ep.think_time = Micros(500_000);
        d.limit = 64;
        d.run(Some(&mut core), secs(45));
        let before = core.snapshot().estimators.btlbw;
        let moves = d.log.set_limit.len();
        d.run(Some(&mut core), secs(120));
        let after = core.snapshot().estimators.btlbw;
        assert_eq!(after, before, "app-limited samples never move BtlBw");
        assert_eq!(
            d.log.set_limit.len(),
            moves,
            "no knob moved while app-limited"
        );
    }

    /// A limit controller that never grows (start 2, hard ceiling 2).
    fn stuck_ctl() -> LimitCtl {
        LimitCtl::new(2, KnobBounds { lo: 1, hi: 2 }, LimitCfg::default())
    }

    fn planted_core(seed: u64) -> TunerCore {
        let mut c = cfg(seed);
        c.limit = spec(2, 32, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        core.replace_limit_ctl(stuck_ctl());
        core
    }

    #[test]
    fn regret_guard_reverts_a_planted_bad_start() {
        let mut core = planted_core(3);
        let mut d = Driver::new(ep(32), 2, 3);
        d.run(Some(&mut core), secs(1500));
        let snap = core.snapshot();
        assert_eq!(snap.state, "reverted", "{snap:?}");
        assert_eq!(d.limit, 32, "back at the default");
        assert_eq!(snap.knobs[&Knob::EndpointConcurrency].value, 32);
        let reverts: Vec<_> = core
            .decisions()
            .iter()
            .filter(|x| x.reason == Reason::RegretRevert)
            .collect();
        assert_eq!(reverts.len(), 1);
        assert!(reverts[0].is_warn());
        assert_eq!((reverts[0].from, reverts[0].to), (2, 32));
        assert_eq!(snap.counters.reverts, 1);
        assert!(snap.counters.control_rounds >= 3);
        // The loops stopped: nothing moved the limit after the revert.
        let at = reverts[0].at;
        assert!(
            d.log
                .set_limit
                .iter()
                .all(|&(t, _)| t <= at.saturating_add(Micros(100_000)))
        );
        assert_eq!(d.log.external_growth, vec![true, false]);
    }

    #[test]
    fn good_start_is_not_reverted() {
        // The tuner starts at the default of 8 and finds 64 is better on an
        // endpoint that scales that far: control rounds pass.
        let mut c = cfg(11);
        c.limit = spec(8, 8, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut d = Driver::new(ep(64), 8, 11);
        d.run(Some(&mut core), secs(900));
        let snap = core.snapshot();
        assert_ne!(snap.state, "reverted", "{snap:?}");
        assert_ne!(snap.state, "fallback", "{snap:?}");
        assert!(snap.counters.control_rounds >= 1, "{:?}", snap.counters);
        assert_eq!(
            count(&core, Knob::EndpointConcurrency, Reason::RegretRevert),
            0
        );
        assert!(snap.knobs[&Knob::EndpointConcurrency].value > 8);
        assert!(d.limit > 8);
    }

    #[test]
    fn control_samples_are_attributed_by_issue_time() {
        let mut core = planted_core(3);
        let mut d = Driver::new(ep(32), 2, 3);
        d.record = true;
        // Stop right after the first round, so `round_samples()` is its.
        let mut t = 0;
        while core.snapshot().counters.control_rounds < 1
            || core.snapshot().state == "control"
            || core
                .decisions()
                .iter()
                .all(|x| !(x.reason == Reason::Control && (x.from, x.to) == (32, 2)))
        {
            t += 100_000;
            assert!(t < 900_000_000, "no control round completed");
            d.run(Some(&mut core), Micros(t));
        }
        assert_eq!(core.snapshot().counters.control_rounds, 1);
        let controls: Vec<&Decision> = core
            .decisions()
            .iter()
            .filter(|x| x.reason == Reason::Control && x.knob == Knob::EndpointConcurrency)
            .collect();
        let first = controls
            .iter()
            .position(|x| (x.from, x.to) == (2, 32))
            .expect("control started");
        let t0 = controls[first].at;
        let t1 = controls[first + 1..]
            .iter()
            .find(|x| (x.from, x.to) == (32, 2))
            .expect("control ended")
            .at;
        let samples = core.round_samples();
        let completed_in: Vec<&Observation> = d
            .log
            .observations
            .iter()
            .filter(|o| o.at > t0 && o.at <= t1.saturating_add(Micros(5_000)))
            .collect();
        let stale = completed_in.iter().filter(|o| o.issued_at < t0).count();
        assert!(
            stale >= 1,
            "the test needs requests that straddle the switch"
        );
        // Exactly the requests issued inside the sub-epoch that had to wait
        // for a permit (those issued while the new limit was still filling
        // had spare ones: app-limited, so part of no cost) and completed
        // before it closed at `t1`.
        let own = d
            .log
            .observations
            .iter()
            .filter(|o| o.issued_at >= t0 && o.at < t1 && !o.app_limited())
            .count() as u32;
        let (own_lo, own_hi) = (own.saturating_sub(1), own);
        // The request that starts the sub-epoch's clock is not counted.
        assert!(
            (own_lo.saturating_sub(1)..=own_hi).contains(&samples[1]),
            "control sub-epoch counted {} samples, expected {own_lo}..={own_hi} (stale {stale})",
            samples[1]
        );
        assert!(samples[1] < completed_in.len() as u32);
    }

    /// Feed one backlogged epoch of `n` requests ending at `end`, with the
    /// caller's claimed limit.
    fn feed_epoch(core: &mut TunerCore, end: u64, limit_now: u32, n: u64) -> Actions {
        feed_epoch_ttfb(core, end, limit_now, n, 50_000)
    }

    fn feed_epoch_ttfb(
        core: &mut TunerCore,
        end: u64,
        limit_now: u32,
        n: u64,
        ttfb: u64,
    ) -> Actions {
        let mut last = Actions::default();
        for i in 0..n {
            let at = end - (n - i) * 1_000;
            let o = mk_obs(at - ttfb, at, true, Signal::None, limit_now);
            let a = core.on_issue(Micros(at - ttfb), limit_now);
            merge(&mut last, a);
            let a = core.observe(&o, limit_now);
            merge(&mut last, a);
        }
        last
    }

    fn merge(into: &mut Actions, a: Actions) {
        into.set_limit = a.set_limit.or(into.set_limit);
        into.set_rate = a.set_rate.or(into.set_rate);
        into.hold_until = a.hold_until.or(into.hold_until);
        into.set_readahead_max = a.set_readahead_max.or(into.set_readahead_max);
        into.external_growth = a.external_growth.or(into.external_growth);
        into.logged += a.logged;
    }

    /// F-a1a-1: when requests take much longer than an epoch
    /// (`max(2 x minRTT, 100 ms)`), an epoch never holds the limit
    /// controller's minimum of TTFB samples, so after a loss cut to a low
    /// limit the tuner (which owns growth) never grew it back and the
    /// limiter's cuts ratcheted the limit down to 1 or 2. The accumulators
    /// carry over until the minimum is met.
    #[test]
    fn slow_requests_at_a_low_limit_grow_back_after_a_cut() {
        let mut c = cfg(5);
        c.limit = spec(16, 16, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut limit = 16u32;
        // Steady state at limit 16: 120 ms requests, many per epoch (the
        // same latency as after the cut: a rise of the TTFB would be a
        // queue, which the controller rightly answers with a shrink).
        let mut t = 240_000u64;
        while t < 20_000_000 {
            let a = feed_epoch_ttfb(&mut core, t, limit, 16, 120_000);
            if let Some(l) = a.set_limit {
                limit = l;
            }
            t += 240_000;
        }
        // A loss cut takes the limiter to 2 (the tuner does not own cuts).
        limit = 2;
        let cut_at = t;
        // `limit` lanes, each completing one 120 ms request after another:
        // an epoch of 240 ms holds about `2 x limit` completions, below the
        // 8 samples the controller wants.
        while t < cut_at + 40_000_000 {
            let lanes = u64::from(limit);
            for lane in 0..lanes {
                let at = t + 120_000 + lane * 120_000 / lanes;
                let a = core.on_issue(Micros(at - 120_000), limit);
                if let Some(l) = a.set_limit {
                    limit = l;
                }
                let o = mk_obs(at - 120_000, at, true, Signal::None, limit);
                let a = core.observe(&o, limit);
                if let Some(l) = a.set_limit {
                    limit = l;
                }
            }
            t += 120_000;
        }
        assert!(
            limit >= 8,
            "the limit is {limit} 40 s after a cut to 2; state {}",
            core.snapshot().state
        );
    }

    #[test]
    fn freeze_then_fallback_stops_loops_but_not_the_governor() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        c.readahead = Some(spec(64 * MIB, 64 * MIB, 8 * MIB, 128 * MIB));
        let mut core = TunerCore::new(c, Micros::ZERO);
        // A shell that keeps flipping the limit: the oscillation detector
        // sees reversals every epoch.
        let mut t = 100_000u64;
        let mut k = 0u64;
        let mut fallback_actions = None;
        while t < 40 * 60 * 1_000_000 && core.snapshot().state != "fallback" {
            let limit_now = if k.is_multiple_of(2) { 10 } else { 40 };
            let a = feed_epoch(&mut core, t, limit_now, 9);
            if core.snapshot().state == "fallback" {
                fallback_actions = Some(a);
            }
            t += 100_000;
            k += 1;
        }
        let snap = core.snapshot();
        assert_eq!(snap.state, "fallback");
        assert_eq!(snap.counters.freezes, 3);
        assert_eq!(snap.counters.fallbacks, 1);
        assert_eq!(count(&core, Knob::EndpointConcurrency, Reason::Freeze), 2);
        assert_eq!(count(&core, Knob::EndpointConcurrency, Reason::Fallback), 1);
        let a = fallback_actions.expect("the fallback epoch emitted actions");
        assert_eq!(a.set_limit, Some(16));
        assert_eq!(a.set_readahead_max, Some(64 * MIB));
        assert_eq!(a.external_growth, Some(false));
        // Loops 2 and 7 are stopped for the session.
        for _ in 0..400 {
            let a = feed_epoch(&mut core, t, 16, 9);
            assert_eq!(a.set_limit, None);
            assert_eq!(a.set_readahead_max, None);
            t += 100_000;
        }
        assert_eq!(core.snapshot().state, "fallback");
        // The governor still cuts.
        let o = mk_obs(t, t + 10_000, false, Signal::Throttle, 16);
        let a = core.observe(&o, 16);
        assert!(matches!(a.set_rate, Some(Some(r)) if r > 0.0));
    }

    #[test]
    fn a_freeze_holds_the_value_for_60_seconds_then_releases() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut t = 100_000u64;
        let mut k = 0u64;
        while core.snapshot().state != "frozen" && t < 120_000_000 {
            feed_epoch(&mut core, t, if k.is_multiple_of(2) { 10 } else { 40 }, 9);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "frozen");
        let frozen_at = t;
        let value = core.snapshot().knobs[&Knob::EndpointConcurrency].value;
        // Still frozen 59 seconds later, and the value is re-asserted when
        // the shell disagrees.
        let mut asked = false;
        while t < frozen_at + 59_000_000 {
            let a = feed_epoch(&mut core, t, 12, 9);
            asked |= a.set_limit == Some(value as u32);
            assert_eq!(core.snapshot().state, "frozen", "t={t}");
            t += 100_000;
        }
        assert!(asked);
        while t < frozen_at + 62_000_000 {
            feed_epoch(&mut core, t, value as u32, 9);
            t += 100_000;
        }
        assert_ne!(core.snapshot().state, "frozen");
        assert_eq!(count(&core, Knob::EndpointConcurrency, Reason::Unfreeze), 1);
    }

    /// A frozen limit is a ceiling the limiter's own AIMD growth regrows
    /// to after a loss cut (the tuner, which owns growth, holds the value
    /// and so would leave every cut standing: a throttle burst walked a
    /// frozen limit down to 1 or 2 and held it there for the minute).
    #[test]
    fn a_freeze_hands_growth_to_the_limiter_until_it_releases() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut growth = Vec::new();
        let mut t = 100_000u64;
        let mut k = 0u64;
        while core.snapshot().state != "frozen" && t < 120_000_000 {
            let a = feed_epoch(&mut core, t, if k.is_multiple_of(2) { 10 } else { 40 }, 9);
            growth.extend(a.external_growth);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "frozen");
        assert_eq!(growth.last(), Some(&false), "{growth:?}");
        let frozen_at = t;
        let value = core.snapshot().knobs[&Knob::EndpointConcurrency].value;
        while t < frozen_at + 62_000_000 {
            let a = feed_epoch(&mut core, t, value as u32, 9);
            growth.extend(a.external_growth);
            t += 100_000;
        }
        assert_ne!(core.snapshot().state, "frozen");
        assert_eq!(growth.last(), Some(&true), "{growth:?}");
    }

    /// A loss cut of the limiter during a freeze can take the limit below
    /// the configured range (`autotune_bounds`): the tuner continues from the
    /// cut, but never from a value outside the range, and puts the limit back
    /// inside it (the `tune` world saw 2 under `[4, 12]`).
    #[test]
    fn a_cut_below_the_range_during_a_freeze_is_lifted_into_it() {
        let mut c = cfg(9);
        c.limit = spec(12, 12, 4, 12);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut t = 100_000u64;
        let mut k = 0u64;
        while core.snapshot().state != "frozen" && t < 120_000_000 {
            feed_epoch(&mut core, t, if k.is_multiple_of(2) { 6 } else { 12 }, 9);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "frozen");
        let mut limit = 2u32;
        let mut lifted = false;
        for _ in 0..20 {
            let a = feed_epoch(&mut core, t, limit, 9);
            t += 100_000;
            if let Some(l) = a.set_limit {
                assert!((4..=12).contains(&l), "set_limit {l} outside [4, 12]");
                limit = l;
                lifted = true;
            }
        }
        assert!(lifted, "the limit stayed at {limit}");
        for d in core.decisions().iter() {
            if d.knob == Knob::EndpointConcurrency && d.reason != Reason::Unfreeze {
                assert!((4..=12).contains(&d.to), "{d:?}");
            }
        }
    }

    /// A loss cut can take the limit below the range in any mode, not only
    /// in a freeze: the tuner then neither remembers the cut value as its own
    /// (a control round restored it, `6 -> 1` under `[2, 6]`) nor leaves the
    /// limit there.
    #[test]
    fn a_cut_below_the_range_is_never_adopted_as_the_tuned_limit() {
        let mut c = cfg(9);
        c.limit = spec(6, 6, 2, 6);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut limit = 1u32;
        let mut t = 100_000u64;
        let mut lifted = false;
        for _ in 0..3 {
            feed_epoch(&mut core, t, limit, 9);
            t += 100_000;
            assert!(
                (2..=6).contains(&core.tuned_limit),
                "the tuned limit is {}, outside [2, 6]",
                core.tuned_limit
            );
        }
        while t < 200_000_000 {
            let a = feed_epoch(&mut core, t, limit, 9);
            t += 100_000;
            if let Some(l) = a.set_limit {
                assert!((2..=6).contains(&l), "set_limit {l} outside [2, 6]");
                lifted |= limit < 2;
                limit = l;
            }
        }
        assert!(lifted, "the limit stayed at {limit}");
        for d in core.decisions().iter() {
            if d.knob == Knob::EndpointConcurrency {
                assert!((2..=6).contains(&d.to), "{d:?}");
            }
        }
    }

    /// F-a1a-1 (timeouts): one stray timeout in an epoch of fifty requests
    /// is the endpoint's noise, not a throttle: it must not stop the growth
    /// the limiter's AIMD would have made (every epoch of a 1% timeout
    /// endpoint had one, so a limit cut by a timeout never regrew).
    #[test]
    fn a_stray_timeout_does_not_stop_growth() {
        let mut c = cfg(5);
        c.limit = spec(4, 16, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut limit = 4u32;
        let mut t = 200_000u64;
        while t < 40_000_000 {
            // The delivered rate follows the limit up to 16.
            // One timeout in fifty requests at most (not yet a throttle).
            let n = 50 * u64::from(limit.min(16)) / 4;
            let gap = 100_000 / n;
            for i in 0..n {
                let at = t - (n - i) * gap;
                let o = if i == 0 {
                    mk_obs(at - 50_000, at, false, Signal::Timeout, limit)
                } else {
                    mk_obs(at - 50_000, at, true, Signal::None, limit)
                };
                for a in [
                    core.on_issue(Micros(at - 50_000), limit),
                    core.observe(&o, limit),
                ] {
                    if let Some(l) = a.set_limit {
                        limit = l;
                    }
                }
            }
            t += 100_000;
        }
        assert!(
            limit >= 8,
            "the limit is {limit}; state {}",
            core.snapshot().state
        );
    }

    /// A stray timeout among healthy requests is not a throttle (it counts,
    /// the governor does not cut); a third within fifty requests is.
    #[test]
    fn a_lone_timeout_does_not_cut_the_rate() {
        let mut core = TunerCore::new(cfg(3), Micros::ZERO);
        let mut t = 1_000_000u64;
        for _ in 0..30 {
            let o = mk_obs(t, t + 50_000, true, Signal::None, 8);
            core.observe(&o, 8);
            t += 1_000;
        }
        let o = mk_obs(t, t + 10_000_000, false, Signal::Timeout, 8);
        let a = core.observe(&o, 8);
        assert_eq!(a.set_rate, None, "one timeout");
        assert_eq!(core.snapshot().governor.cuts, 0);
        for k in 0..2 {
            for _ in 0..5 {
                t += 1_000;
                let o = mk_obs(t, t + 50_000, true, Signal::None, 8);
                core.observe(&o, 8);
            }
            let o = mk_obs(t, t + 10_000_000, false, Signal::Timeout, 8);
            let a = core.observe(&o, 8);
            if k == 0 {
                assert_eq!(a.set_rate, None, "two timeouts");
            } else {
                assert!(
                    matches!(a.set_rate, Some(Some(_))),
                    "three within 50: {a:?}"
                );
            }
        }
        assert_eq!(core.snapshot().counters.throttles, 3);
    }

    #[test]
    fn token_rotates_over_probed_knobs() {
        let cycle = |off| {
            ProbeCycle::new(
                16,
                KnobBounds { lo: 1, hi: 64 },
                Ladder::default(),
                off,
                Calibration::DEFAULT,
            )
        };
        let mut c2 = cfg(4);
        c2.limit = spec(32, 32, 1, 64);
        let mut core2 =
            TunerCore::new(c2, Micros::ZERO).with_probed_knobs(vec![cycle(0), cycle(1), cycle(2)]);
        let mut d = Driver::new(ep(32), 32, 4);
        d.run(Some(&mut core2), secs(120));
        let h = core2.holder_history();
        let some: Vec<usize> = h.iter().flatten().copied().collect();
        assert!(some.len() >= 8, "{h:?}");
        let mut seen = std::collections::BTreeSet::new();
        for w in h.windows(2) {
            if let (Some(a), Some(b)) = (w[0], w[1]) {
                assert_eq!(b, (a + 1) % 3, "{h:?}");
            }
        }
        seen.extend(some.iter().copied());
        assert_eq!(seen.len(), 3, "every knob held the token");
        assert_eq!(core2.snapshot().counters.probes as usize, some.len());
        // Production passes no probed knobs: nobody ever holds the token.
        let mut core = TunerCore::new(cfg(4), Micros::ZERO);
        let mut d = Driver::new(ep(32), 4, 4);
        d.run(Some(&mut core), secs(60));
        assert!(core.probed().is_empty());
        assert!(core.holder_history().iter().all(Option::is_none));
        assert_eq!(core.snapshot().counters.probes, 0);
    }

    fn run_hash(core_seed: u64, driver_seed: u64) -> (u64, TunerSnapshot) {
        let mut core = TunerCore::new(cfg(core_seed), Micros::ZERO);
        let mut e = ep(32);
        e.throttle_above = Some(48);
        e.rate_cap = Some(400.0);
        let mut d = Driver::new(e, 4, driver_seed);
        d.run(Some(&mut core), secs(120));
        (core.trace_hash(), core.snapshot())
    }

    #[test]
    fn same_seed_same_decision_hash() {
        let (a, sa) = run_hash(7, 70);
        let (b, sb) = run_hash(7, 70);
        assert_eq!(a, b);
        assert_eq!(sa, sb);
        assert!(sa.counters.decisions > 3, "{:?}", sa.counters);
        // Same observations, different tuner seed: a different trace.
        let (c, _) = run_hash(8, 70);
        assert_ne!(a, c);
    }

    #[test]
    fn different_seed_changes_phase_not_bounds() {
        let mk = |seed| {
            let mut c = cfg(seed);
            c.readahead = Some(spec(64 * MIB, 64 * MIB, 8 * MIB, 128 * MIB));
            TunerCore::new(c, Micros::ZERO)
        };
        let (a, b) = (mk(1), mk(2));
        assert_ne!(a.regret_first_due(), b.regret_first_due());
        assert_ne!(a.snapshot().seed, b.snapshot().seed);
        assert_eq!(
            a.snapshot().knobs,
            b.snapshot().knobs,
            "bounds do not depend on the seed"
        );
        assert_eq!(mk(1).regret_first_due(), a.regret_first_due());
    }

    /// Cost (seconds per useful unit) of the tuned run over a window,
    /// against the best static limit.
    #[test]
    fn limit_converges_on_synth_endpoint() {
        let total = secs(120);
        let (from, to) = (secs(80), secs(120));
        let mut core = TunerCore::new(cfg(21), Micros::ZERO);
        let mut d = Driver::new(ep(32), 4, 21);
        d.run(Some(&mut core), total);
        let tuned = d.units_between(from, to) as f64;
        assert!(tuned > 0.0);
        let mut best = 0.0f64;
        for l in [4u32, 8, 16, 32, 64] {
            let mut s = Driver::new(ep(32), l, 21);
            s.run(None, total);
            best = best.max(s.units_between(from, to) as f64);
        }
        // Cost per unit is the inverse of the throughput of a saturated
        // endpoint: within 10% of the best static limit.
        assert!(
            best / tuned <= 1.10,
            "tuned {tuned} vs best static {best}: limit {} state {}",
            d.limit,
            core.snapshot().state
        );
        // Throughput is flat above capacity, so the cost alone cannot tell a
        // limit of 32 from one of 64: the limit itself must sit near it. (With
        // the ceiling at 64 STARTUP ends there and the steady controller
        // shrinks until TTFB is at most 1.5x its reference: about 48.)
        let v = core.snapshot().knobs[&Knob::EndpointConcurrency].value;
        assert!((24..=50).contains(&v), "settled at {v}, capacity is 32");
    }

    #[test]
    fn no_oscillation_after_convergence() {
        let total = secs(120);
        let mut core = TunerCore::new(cfg(21), Micros::ZERO);
        let mut d = Driver::new(ep(32), 4, 21);
        d.run(Some(&mut core), total);
        let cut = Micros(total.0 * 6 / 10);
        for dec in core.decisions().iter().filter(|x| x.at >= cut) {
            // Control rounds swap in the defaults on purpose (bounded by the
            // regret guard's own tests) and the floor re-measurement halves
            // the limit for max(RTT, 200 ms) every 10 s by design; neither
            // is oscillation.
            let by_design = matches!(
                dec.reason,
                Reason::Control
                    | Reason::ProbeRtt
                    | Reason::ProbeRttEnd
                    | Reason::ProbeUp
                    | Reason::ProbeDown
                    | Reason::ProbeRevert
            );
            if dec.knob == Knob::EndpointConcurrency && !by_design {
                let lr = (dec.to as f64 / dec.from as f64).ln();
                assert!(lr.abs() <= DB, "late move {dec:?}");
            }
            assert_ne!(dec.reason, Reason::Freeze, "{dec:?}");
        }
        assert_eq!(core.snapshot().counters.freezes, 0);
    }

    /// Median TTFB of the observations completed in `[from, to)`.
    fn median_ttfb(d: &Driver, from: Micros, to: Micros) -> f64 {
        let mut v: Vec<f64> = d
            .log
            .observations
            .iter()
            .filter(|o| o.at >= from && o.at < to)
            .filter_map(|o| o.ttfb.map(|t| t.0 as f64))
            .collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    }

    #[test]
    fn limit_settles_near_capacity_when_the_ceiling_is_far_away() {
        // Production's hard cap is 256: the limit must find the knee at 32,
        // not run to the ceiling (throughput is flat above it, latency is
        // not).
        for seed in [21u64, 1, 2] {
            let mut c = cfg(seed);
            c.limit = spec(4, 32, 1, 256);
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut d = Driver::new(ep(32), 4, seed);
            d.record = true;
            d.run(Some(&mut core), secs(120));
            let v = core.snapshot().knobs[&Knob::EndpointConcurrency].value;
            assert!((28..=40).contains(&v), "seed {seed}: limit {v}");
            let m = median_ttfb(&d, secs(80), secs(120));
            assert!(m <= 1.5 * 50_000.0, "seed {seed}: median ttfb {m} us");
        }
    }

    #[test]
    fn the_floor_follows_a_lasting_rtt_rise() {
        // After the endpoint gets 4x slower for good, the floor must follow
        // (a floor that never expires would keep the epoch length and the
        // readahead formula on the old 50 ms).
        let mut c = cfg(5);
        c.limit = spec(32, 32, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut d = Driver::new(ep(32), 32, 5);
        d.run(Some(&mut core), secs(30));
        assert!(core.floor.min().is_some_and(|m| m <= Micros(60_000)));
        d.ep.rtt = Micros(200_000);
        d.run(Some(&mut core), secs(200));
        let m = core.floor.min().expect("floor");
        assert!(
            m >= Micros(150_000),
            "floor stuck at {m:?}, window {:?}, age {:?}",
            core.floor_window_min,
            core.floor.age(core.now)
        );
    }

    /// A stationary endpoint, long enough for dozens of floor
    /// re-measurements and control rounds.
    fn stationary(seed: u64, capacity: u32, rtt: Micros, total: Micros) -> (TunerCore, Driver) {
        let mut c = cfg(seed);
        c.limit = spec(4, capacity.into(), 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut d = Driver::new(SynthEndpoint::new(capacity, rtt), 4, seed);
        d.run(Some(&mut core), total);
        (core, d)
    }

    #[test]
    fn a_stationary_endpoint_never_freezes_or_falls_back() {
        // Latencies from 50 ms to 1 s, 30 virtual minutes, several seeds: a
        // single outlier epoch (the first one after a floor re-measurement or
        // a control round) must not count as instability, and three of them
        // must never disable the tuner for good.
        for (capacity, rtt) in [
            (8u32, Micros(50_000)),
            (16, Micros(300_000)),
            (16, Micros(1_000_000)),
        ] {
            for seed in [1u64, 2, 3] {
                let (core, _) = stationary(seed, capacity, rtt, secs(1800));
                let snap = core.snapshot();
                let ctx = format!(
                    "cap {capacity} rtt {rtt:?} seed {seed}: {:?}",
                    snap.counters
                );
                assert_eq!(snap.counters.freezes, 0, "{ctx}");
                assert_eq!(snap.counters.fallbacks, 0, "{ctx}");
                assert_ne!(snap.state, "fallback", "{ctx}");
                assert_ne!(snap.state, "frozen", "{ctx}");
            }
        }
    }

    /// A core whose limit controller is stuck at `at` (so the tuned value is
    /// that value, for as long as the test runs), with `default` as the
    /// control configuration.
    fn core_stuck_at(seed: u64, at: u32, default: u32, hi: u32) -> TunerCore {
        let mut c = cfg(seed);
        c.limit = spec(at.into(), default.into(), 1, hi.into());
        let mut core = TunerCore::new(c, Micros::ZERO);
        core.replace_limit_ctl(LimitCtl::new(
            at,
            KnobBounds {
                lo: at.into(),
                hi: at.into(),
            },
            LimitCfg::default(),
        ));
        core
    }

    fn failed_rounds(core: &TunerCore) -> usize {
        core.decisions()
            .iter()
            .filter(|x| x.reason == Reason::ControlFail)
            .count()
    }

    #[test]
    fn equal_throughput_at_twice_the_latency_passes_the_regret_guard() {
        // Capacity 8: a limit of 16 delivers what 8 does, at twice the
        // latency. The guard compares cost per unit, not latency: a round
        // must not fail on the window clipping the longer requests.
        for seed in [1u64, 2, 3] {
            let mut core = core_stuck_at(seed, 16, 8, 16);
            let mut d = Driver::new(ep(8), 16, seed);
            d.run(Some(&mut core), secs(1800));
            let snap = core.snapshot();
            assert!(
                snap.counters.control_rounds >= 4,
                "seed {seed}: {:?}",
                snap.counters
            );
            // A 400 ms sub-epoch is noisy (about 2.5% per sub-epoch against a
            // 5% deadband), so a round fails now and then; a bias of
            // latency / window (a third here) would fail every round.
            assert!(
                failed_rounds(&core) as u64 * 4 <= snap.counters.control_rounds,
                "seed {seed}: {} failed of {:?}",
                failed_rounds(&core),
                snap.counters
            );
            assert_eq!(snap.state, "steady", "seed {seed}: {:?}", snap.counters);
        }
    }

    #[test]
    fn a_tuned_value_that_is_truly_worse_still_fails_at_half_the_latency() {
        // Capacity 8, default 16 (twice the latency, full throughput): a
        // tuned 7 has half the latency but 12% less throughput.
        for seed in [1u64, 2, 3] {
            let mut core = core_stuck_at(seed, 7, 16, 16);
            let mut d = Driver::new(ep(8), 7, seed);
            d.run(Some(&mut core), secs(1800));
            let snap = core.snapshot();
            assert_eq!(snap.state, "reverted", "seed {seed}: {:?}", snap.counters);
            assert!(failed_rounds(&core) >= 2, "seed {seed}");
        }
    }

    #[test]
    fn a_start_above_capacity_through_the_real_controller_is_not_reverted() {
        // Loop 2 starts at 64 on a capacity-32 endpoint (default 32, ceiling
        // 64): the controller drains it and the guard must never revert.
        for seed in [21u64, 1, 2, 3, 4] {
            let mut c = cfg(seed);
            c.limit = spec(64, 32, 1, 64);
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut d = Driver::new(SynthEndpoint::new(32, Micros(50_000)), 64, seed);
            d.run(Some(&mut core), secs(600));
            let snap = core.snapshot();
            assert_ne!(snap.state, "reverted", "seed {seed}: {:?}", snap.counters);
        }
    }

    /// Issue `n` requests 1 ms apart from `t0`, then a throttle completes.
    fn throttle_after_burst(core: &mut TunerCore, t0: u64, n: u64) -> Option<f64> {
        for i in 0..n {
            core.on_issue(Micros(t0 + i * 1_000), 8);
        }
        let at = t0 + n * 1_000;
        let a = core.observe(&mk_obs(at - 5_000, at, false, Signal::Throttle, 8), 8);
        a.set_rate.flatten()
    }

    #[test]
    fn the_first_cut_is_about_07_of_the_measured_rate() {
        // 1,000 requests per second for the first 100 ms of the session: a
        // 503 now cuts to ~700, not to a rate diluted by a 1 s window.
        let mut core = TunerCore::new(cfg(1), Micros::ZERO);
        let r = throttle_after_burst(&mut core, 0, 100).expect("a cut");
        assert!((630.0..=770.0).contains(&r), "cut to {r}");
        // The same after 20 idle seconds (fresh core: the first cut).
        let mut core = TunerCore::new(cfg(1), Micros::ZERO);
        core.on_issue(Micros(1_000), 8);
        let r = throttle_after_burst(&mut core, 20_000_000, 50).expect("a cut");
        assert!((630.0..=770.0).contains(&r), "cut to {r} after an idle gap");
    }

    /// A minimal shell: applies `set_limit` of the actions it sees.
    struct Shell {
        limit: u32,
        asked: Vec<u32>,
    }

    impl Shell {
        fn epoch(&mut self, core: &mut TunerCore, end: u64) {
            let a = feed_epoch(core, end, self.limit, 9);
            if let Some(l) = a.set_limit {
                self.limit = l;
                self.asked.push(l);
            }
        }
    }

    #[test]
    fn a_pinned_limit_never_takes_over_growth() {
        let mut c = cfg(5);
        c.limit = spec(16, 32, 16, 16);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let a = core.on_issue(Micros(1_000), 16);
        assert_eq!(
            a.external_growth, None,
            "AIMD must keep growing a pinned limit"
        );
        let mut d = Driver::new(ep(32), 16, 5);
        d.run(Some(&mut core), secs(30));
        assert!(
            d.log.external_growth.is_empty(),
            "{:?}",
            d.log.external_growth
        );
    }

    #[test]
    fn a_loss_cut_during_a_freeze_is_not_undone() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut sh = Shell {
            limit: 16,
            asked: vec![],
        };
        let (mut t, mut k) = (100_000u64, 0u64);
        while core.snapshot().state != "frozen" && t < 120_000_000 {
            // The shell's limit flips, as in the freeze test.
            let a = feed_epoch(&mut core, t, if k.is_multiple_of(2) { 10 } else { 40 }, 9);
            sh.limit = a.set_limit.unwrap_or(sh.limit);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "frozen");
        let value = core.snapshot().knobs[&Knob::EndpointConcurrency].value as u32;
        assert!(value >= 4, "{value}");
        // AIMD halves the limiter during the freeze.
        let cut = value / 2;
        sh.limit = cut;
        sh.asked.clear();
        for _ in 0..50 {
            t += 100_000;
            sh.epoch(&mut core, t);
        }
        assert_eq!(core.snapshot().state, "frozen");
        assert!(
            sh.asked.iter().all(|&l| l <= cut),
            "a freeze raised the limit over an AIMD cut: {:?}",
            sh.asked
        );
        assert_eq!(sh.limit, cut);
    }

    #[test]
    fn a_loss_cut_during_a_control_round_is_not_undone() {
        // Tuned 64, default 32. During the control sub-epoch AIMD cuts the
        // limiter to 10: the round must end at 10, not jump back to 64.
        let mut core = core_stuck_at(7, 64, 32, 64);
        let mut sh = Shell {
            limit: 64,
            asked: vec![],
        };
        let mut t = 100_000u64;
        while core.snapshot().state != "control" {
            sh.epoch(&mut core, t);
            t += 100_000;
            assert!(t < 900_000_000, "no control round");
        }
        assert_eq!(sh.limit, 32, "control runs the default");
        sh.limit = 10;
        sh.asked.clear();
        while core.snapshot().state == "control" {
            sh.epoch(&mut core, t);
            t += 100_000;
            assert!(t < 900_000_000, "control round never ended");
        }
        assert!(
            sh.asked.iter().all(|&l| l <= 10),
            "the round restored the tuned limit over a loss cut: {:?}",
            sh.asked
        );
    }

    #[test]
    fn control_verdicts_and_moves_have_distinct_reasons_and_consistent_froms() {
        // A planted bad start fails rounds: those records say so (and are
        // not moves), every real move says where the limit really was.
        let mut core = planted_core(3);
        let mut d = Driver::new(ep(32), 2, 3);
        d.run(Some(&mut core), secs(1500));
        let mut last_to: Option<u64> = None;
        for x in core
            .decisions()
            .iter()
            .filter(|x| x.knob == Knob::EndpointConcurrency)
        {
            if x.reason == Reason::Control {
                assert_ne!(x.from, x.to, "a Control record is a move: {x:?}");
            }
            if x.reason == Reason::ControlFail {
                assert_eq!(x.from, x.to, "{x:?}");
                assert!(x.log_ratio.is_some());
            }
            if let Some(prev) = last_to {
                assert_eq!(x.from, prev, "decision chain broke at {x:?}");
            }
            last_to = Some(x.to);
        }
        // The third failed round is the revert itself.
        assert!(count(&core, Knob::EndpointConcurrency, Reason::ControlFail) >= 2);
    }

    fn probe_cycle(off: u8) -> ProbeCycle {
        ProbeCycle::new(
            16,
            KnobBounds { lo: 1, hi: 64 },
            Ladder::default(),
            off,
            Calibration::DEFAULT,
        )
    }

    fn assert_blocked_means_no_holder(core: &TunerCore) -> usize {
        let (h, b) = (core.holder_history(), core.blocked_history());
        assert_eq!(h.len(), b.len());
        for (i, (holder, blocked)) in h.iter().zip(&b).enumerate() {
            assert!(
                !*blocked || holder.is_none(),
                "size epoch {i} held a token while blocked: {h:?}"
            );
        }
        b.iter().filter(|&&x| x).count()
    }

    #[test]
    fn no_token_is_held_during_a_control_round() {
        // A tuned value above the default makes the guard run rounds.
        let mut c = cfg(4);
        c.limit = spec(48, 32, 1, 64);
        let mut core =
            TunerCore::new(c, Micros::ZERO).with_probed_knobs(vec![probe_cycle(0), probe_cycle(1)]);
        core.replace_limit_ctl(LimitCtl::new(
            48,
            KnobBounds { lo: 48, hi: 48 },
            LimitCfg::default(),
        ));
        let mut d = Driver::new(ep(48), 48, 4);
        d.run(Some(&mut core), secs(900));
        assert!(core.snapshot().counters.control_rounds >= 1);
        // Size epochs that overlapped a round exist, and none held a token.
        assert!(assert_blocked_means_no_holder(&core) >= 1);
        assert!(core.holder_history().iter().any(Option::is_some));
    }

    #[test]
    fn no_token_is_held_while_frozen_or_after_a_fallback() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        let mut core =
            TunerCore::new(c, Micros::ZERO).with_probed_knobs(vec![probe_cycle(0), probe_cycle(1)]);
        let (mut t, mut k) = (100_000u64, 0u64);
        let mut frozen_epochs = 0;
        while t < 40 * 60 * 1_000_000 && core.snapshot().state != "fallback" {
            feed_epoch(&mut core, t, if k.is_multiple_of(2) { 10 } else { 40 }, 9);
            frozen_epochs += usize::from(core.snapshot().state == "frozen");
            assert_blocked_means_no_holder(&core);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "fallback");
        assert!(frozen_epochs > 0);
        for _ in 0..400 {
            feed_epoch(&mut core, t, 16, 9);
            t += 100_000;
        }
        let blocked = assert_blocked_means_no_holder(&core);
        assert!(blocked >= 10, "{blocked} blocked size epochs");
        assert!(
            core.blocked_history().last().copied().unwrap_or(false),
            "the fallback keeps the token blocked"
        );
    }

    #[test]
    fn no_control_round_runs_when_tuned_equals_defaults() {
        // Start, default and ceiling at 32 on a capacity-32 endpoint: the
        // tuned configuration is the default, so there is nothing to compare.
        let mut c = cfg(6);
        c.limit = spec(32, 32, 1, 32);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let mut d = Driver::new(ep(32), 32, 6);
        d.run(Some(&mut core), secs(900));
        let snap = core.snapshot();
        assert_eq!(snap.knobs[&Knob::EndpointConcurrency].value, 32);
        assert_eq!(snap.counters.control_rounds, 0, "{:?}", snap.counters);
    }

    /// An observation of a big, single-connection read: a confident r1.
    fn r1_obs(end: u64) -> Observation {
        let mut o = mk_obs(end - 150_000, end, true, Signal::None, 16);
        o.ttfb = Some(Micros(50_000));
        o.bytes_in = 8 * MIB;
        o.in_flight_at_issue = 1;
        o.limit_at_issue = 16;
        o
    }

    #[test]
    fn loops_two_and_seven_stay_stopped_even_with_something_to_do() {
        let mut c = cfg(9);
        c.limit = spec(16, 16, 1, 64);
        c.readahead = Some(spec(64 * MIB, 64 * MIB, 8 * MIB, 128 * MIB));
        // A live twin that is never stopped, to prove the stimulus below
        // really makes loops 2 and 7 act.
        let mut live = TunerCore::new(c.clone(), Micros::ZERO);
        let mut core = TunerCore::new(c, Micros::ZERO);
        let (mut t, mut k) = (100_000u64, 0u64);
        while t < 40 * 60 * 1_000_000 && core.snapshot().state != "fallback" {
            feed_epoch(&mut core, t, if k.is_multiple_of(2) { 10 } else { 40 }, 9);
            t += 100_000;
            k += 1;
        }
        assert_eq!(core.snapshot().state, "fallback");
        let (mut stopped, mut alive) = (Actions::default(), Actions::default());
        let t0 = t;
        for _ in 0..600 {
            // Warm epochs with a flat TTFB and a fully used limit: the
            // controller would grow; plus a confident r1 that sets a
            // readahead target far from the current one.
            merge(&mut stopped, feed_epoch(&mut core, t, 16, 12));
            merge(&mut stopped, core.observe(&r1_obs(t), 16));
            merge(&mut alive, feed_epoch(&mut live, t - t0 + 200_000, 16, 12));
            merge(&mut alive, live.observe(&r1_obs(t - t0 + 200_000), 16));
            t += 100_000;
        }
        assert!(
            alive.set_limit.is_some(),
            "the stimulus never moves the limit"
        );
        assert!(
            alive.set_readahead_max.is_some(),
            "the stimulus never moves readahead"
        );
        assert_eq!(stopped.set_limit, None);
        assert_eq!(stopped.set_readahead_max, None);
    }

    /// Useful units per second of a fixed-limit run (what a plain limiter
    /// without a loss reaches).
    fn fixed_rate(ep: SynthEndpoint, limit: u32, seed: u64, from: Micros, to: Micros) -> f64 {
        let mut d = Driver::new(ep, limit, seed);
        d.run(None, to);
        d.units_between(from, to) as f64 / ((to.0 - from.0) as f64 / 1e6)
    }

    #[test]
    fn a_loss_cut_regrows_when_requests_are_longer_than_an_epoch() {
        // F-a1a-1/4 (review S11): the limiter cut the limit to 2 and the
        // tuner owns growth, but with requests of 0.3 to 2 s fewer than 8
        // TTFB samples land in one time epoch; the carry was wiped by the
        // gap branch of `advance`, no epoch ever decided and the limit
        // stayed cut for ever.
        for (rtt_ms, cut) in [(300u64, 2u32), (1000, 2), (1000, 4), (2000, 8), (4000, 16)] {
            let mut c = cfg(5);
            c.limit = spec(16, 64, 1, 64);
            let mut core = TunerCore::new(c, Micros::ZERO);
            let mut d = Driver::new(SynthEndpoint::new(64, Micros(rtt_ms * 1000)), 16, 5);
            d.run(Some(&mut core), secs(60));
            d.limit = cut;
            d.run(Some(&mut core), secs(1800));
            assert!(
                d.limit >= 32,
                "rtt {rtt_ms} ms cut to {cut}: limit still {} ({:?})",
                d.limit,
                core.snapshot().counters
            );
        }
    }

    #[test]
    fn ttfb_dispersion_alone_does_not_collapse_the_limit() {
        // Review S1/S2c: TTFB independent of concurrency (capacity 64), so
        // 64 is optimal; per-request noise must not read as queueing.
        for jitter in [0.5f64, 0.8, 1.0] {
            for seed in [1u64, 2, 3, 4] {
                let mut ep = SynthEndpoint::new(64, Micros(50_000));
                ep.sigma = jitter;
                let mut c = cfg(seed);
                c.limit = spec(16, 64, 1, 64);
                let mut core = TunerCore::new(c, Micros::ZERO);
                let mut d = Driver::new(ep.clone(), 16, seed);
                d.run(Some(&mut core), secs(600));
                let tuned = d.units_between(secs(60), secs(600)) as f64 / 540.0;
                let base = fixed_rate(ep, 64, seed, secs(60), secs(600));
                let snap = core.snapshot();
                assert!(
                    tuned >= 0.9 * base,
                    "jitter {jitter} seed {seed}: {tuned:.0}/s vs {base:.0}/s, limit {} {:?}",
                    d.limit,
                    snap.counters
                );
                assert_ne!(snap.state, "fallback", "jitter {jitter} seed {seed}");
            }
        }
    }

    #[test]
    fn sparse_completions_accumulate_across_time_epochs() {
        // A fast request set the floor (a 5 ms RTT, so epochs are 100 ms),
        // then 300 ms requests at a limit of 2 complete every ~150 ms: no
        // single epoch holds 8 TTFB samples. The carry must accumulate
        // across epochs even though every next event is more than one
        // epoch away; the old gap branch wiped it, no epoch ever decided
        // and the limit stayed at 2.
        let mut c = cfg(9);
        c.limit = spec(2, 64, 1, 64);
        let mut core = TunerCore::new(c, Micros::ZERO);
        core.observe(&mk_obs(1_000, 6_000, true, Signal::None, 2), 2);
        let mut d = Driver::new(SynthEndpoint::new(64, Micros(300_000)), 2, 9);
        d.run(Some(&mut core), secs(8));
        assert!(
            d.limit > 2,
            "limit still {} ({:?})",
            d.limit,
            core.snapshot().counters
        );
    }

    #[test]
    fn a_collapsed_limit_with_long_requests_is_judged_and_reverted() {
        // Review S10: a controller stuck below the default with requests of
        // seconds never delivered 8 samples in a fixed 2 s sub-epoch, so
        // every round was inconclusive and the guard never fired.
        for (stuck, rtt_ms) in [(8u32, 3000u64), (2, 1000), (4, 600)] {
            let mut core = core_stuck_at(3, stuck, 64, 64);
            let mut d = Driver::new(SynthEndpoint::new(64, Micros(rtt_ms * 1000)), stuck, 3);
            d.run(Some(&mut core), secs(3 * 3600));
            let snap = core.snapshot();
            assert_eq!(
                snap.state, "reverted",
                "stuck {stuck} rtt {rtt_ms} ms: {:?}",
                snap.counters
            );
        }
    }

    #[test]
    fn a_throttle_at_a_low_request_rate_cuts_to_about_07_of_it() {
        // Review S5: at 8 requests/s the 100 ms window held one issue, the
        // "measured rate" read 10 to 40/s and the cut landed above the real
        // traffic, i.e. did nothing.
        for per_sec in [2u64, 8, 30] {
            let mut core = TunerCore::new(cfg(1), Micros::ZERO);
            // A known floor, so the time epoch is 100 ms.
            core.observe(&mk_obs(1_000, 6_000, true, Signal::None, 16), 16);
            let step = 1_000_000 / per_sec;
            let mut t = 10_000_000u64;
            for _ in 0..40 {
                core.on_issue(Micros(t), 16);
                t += step;
            }
            let o = mk_obs(t - 500, t, false, Signal::Throttle, 16);
            let a = core.observe(&o, 16);
            let rate = a.set_rate.expect("a cut").expect("finite");
            let want = 0.7 * per_sec as f64;
            assert!(
                (rate - want).abs() <= 0.2 * want,
                "{per_sec}/s: cut to {rate}, want about {want}"
            );
        }
    }
}
