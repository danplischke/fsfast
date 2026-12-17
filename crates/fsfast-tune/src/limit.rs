//! Loop 2, the per-endpoint limit controller (PLAN §4.9 loop 2).
//!
//! It steers by **delivered throughput**, not by latency: a BBR-style
//! STARTUP doubles the limit while the delivery rate keeps growing, and the
//! steady state is a throughput hill climb. It holds the limit, then probes
//! a larger one, and keeps the larger one only if the delivered rate rose;
//! otherwise it returns to the limit that was in place and waits twice as
//! long before the next probe. The controller never lowers the limit by
//! itself: cuts come from the limiter's own multiplicative decrease on
//! throttles and timeouts, and the controller then continues from the real
//! limit. So a shift in the mix of operations (which moves latency and rate
//! without any queueing) can neither collapse the limit nor stop it from
//! regrowing, and growth needs no first-byte samples.
//!
//! Pure state machine fed one [`LimitEpoch`] per epoch. Utilization-gated:
//! an unused limit never grows, and app-limited epochs change nothing.

use super::bounds::KnobBounds;
use super::decision::Reason;
use super::observe::Micros;

/// Controller constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimitCfg {
    /// Fewer first-byte samples than this make an epoch's median unusable
    /// for the readers of that median (the shell's carry logic). The limit
    /// controller itself does not look at them.
    pub min_ttfb_samples: u32,
    /// First probe size, as a fraction of the limit. Doubles (up to 1.0)
    /// after each accepted probe and resets after a rejected one.
    pub probe_step: f64,
    /// An upward probe is kept when the delivered rate rose by at least this
    /// fraction of the step it took (a 50% larger limit must buy 3.5%), but
    /// never by less than `min_gain_floor`. Small real gains count: a plain
    /// bigger limit would have collected them.
    pub min_gain_per_step: f64,
    /// The smallest gain an upward probe is kept for, as a factor.
    pub min_gain_floor: f64,
    /// A downward probe is kept when the delivered rate stayed at or above
    /// this fraction of the baseline: a lower limit that delivers the same
    /// is cheaper and queues less.
    pub down_keep: f64,
    /// Epochs ignored after a probe's limit takes effect.
    pub settle_epochs: u32,
    /// Epochs averaged to judge a probe, at least: a noisy endpoint is
    /// measured longer (see [`LimitCfg::target_se`]).
    pub measure_epochs: u32,
    /// The relative standard error a probe's mean aims for: the measure
    /// lasts `(cv / target_se)^2` epochs, within `measure_epochs` and
    /// `measure_max`.
    pub target_se: f64,
    /// Longest measure, in epochs.
    pub measure_max: u32,
    /// Epochs to wait before probing, after a change or an accepted probe.
    pub hold_min: u32,
    /// Longest wait: the wait doubles after each rejected probe.
    pub hold_max: u32,
}

impl Default for LimitCfg {
    fn default() -> Self {
        LimitCfg {
            min_ttfb_samples: 8,
            probe_step: 0.25,
            min_gain_per_step: 0.07,
            min_gain_floor: 1.02,
            down_keep: 0.98,
            settle_epochs: 2,
            measure_epochs: 4,
            target_se: 0.025,
            measure_max: 40,
            hold_min: 10,
            hold_max: 600,
        }
    }
}

/// What the controller sees of one epoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimitEpoch {
    /// The limit the real limiter has right now.
    pub limit_now: u32,
    /// Whether the limit was utilized (`in_flight x 2 >= limit`).
    pub utilized: bool,
    /// Fraction of the epoch that was backlogged (not app-limited).
    pub backlogged_fraction: f64,
    /// Useful units the application completed per second of the epoch's
    /// wall time (every completion, app-limited ones included).
    pub delivery_rate: Option<f64>,
    /// Whether the epoch saw a throttle or timeout.
    pub throttled: bool,
}

/// What [`LimitCtl::on_epoch`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitDecision {
    /// Leave the limit alone.
    Hold(Reason),
    /// Set the limit.
    Set {
        /// The new limit.
        limit: u32,
        /// Why.
        reason: Reason,
    },
}

/// The BBR RTprop stamp: the minimum RTT seen and when it was last set or
/// matched. The shell feeds it every bodyless TTFB and sizes the epoch and
/// the readahead formula from [`FloorClock::min`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FloorClock {
    floor: Option<(Micros, Micros)>,
}

impl FloorClock {
    /// A sample of `rtt` completed at `at`. A sample at or below the floor
    /// becomes the floor and refreshes the stamp.
    pub fn observe(&mut self, rtt: Micros, at: Micros) {
        match self.floor {
            Some((m, _)) if rtt > m => {}
            _ => self.floor = Some((rtt, at)),
        }
    }

    /// Replace the floor by `rtt` seen at `at`, even when it is higher
    /// (BBR sets RTprop to the minimum of a floor re-measurement).
    pub fn rebase(&mut self, rtt: Micros, at: Micros) {
        self.floor = Some((rtt, at));
    }

    /// The floor, if any sample was seen.
    pub fn min(&self) -> Option<Micros> {
        self.floor.map(|(m, _)| m)
    }

    /// Time since the floor was last set or matched (zero without a floor).
    pub fn age(&self, now: Micros) -> Micros {
        self.floor
            .map_or(Micros::ZERO, |(_, at)| now.saturating_sub(at))
    }
}

/// A probe starts only when this fraction of the epoch was backlogged: the
/// rate of mostly app-limited traffic says nothing about what a limit buys.
const PROBE_BACKLOG: f64 = 0.9;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Startup {
        flat: u32,
        last_rate: Option<f64>,
        /// The limit of the last epoch whose rate grew over its
        /// predecessor's: where to drain back to when growth stops.
        grown_at: Option<u32>,
        /// Sum of the rates of the epochs since the last growth (`flat` of
        /// them): whether the doubling lost anything, or only stopped
        /// gaining.
        flat_sum: f64,
    },
    Steady,
}

/// Epochs the baseline mean covers at most.
const BASE_WINDOW: u32 = 64;

/// Where the steady hill climb is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Wait; probe when `left` reaches one and a baseline exists.
    Hold { left: u32 },
    /// A probe's limit is out: ignore its transient.
    Settle { left: u32, from: u32, dir: Dir },
    /// Average the delivered rate at the probe's limit.
    Measure {
        left: u32,
        from: u32,
        dir: Dir,
        sum: f64,
        n: u32,
    },
}

/// Direction of a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
}

/// The limit controller.
#[derive(Debug, Clone)]
pub struct LimitCtl {
    cfg: LimitCfg,
    bounds: KnobBounds,
    mode: Mode,
    phase: Phase,
    /// Mean delivered rate at the held limit (over its last
    /// [`BASE_WINDOW`] epochs at most, so a drift is followed).
    base_rate: Option<f64>,
    /// Usable epochs behind `base_rate`.
    base_n: u32,
    /// EWMA of the squared relative deviation of an epoch's rate from
    /// `base_rate`: how noisy a single epoch is at this limit.
    base_var: f64,
    /// Epochs the probe in flight is measured for.
    measure_len: u32,
    /// Current wait between probes (doubles on a rejected probe).
    hold: u32,
    /// Current probe size, as a fraction of the limit.
    step: f64,
    /// The size of the probe in flight, as a fraction of the limit.
    probe_frac: f64,
    /// Direction of the next probe: it flips after each rejected probe.
    dir: Dir,
    /// The rate a chain of downward probes is compared with: the baseline
    /// when the chain began. Comparing each step with the one before would
    /// let small losses add up.
    down_ref: Option<f64>,
    /// The highest limit that was held and measured (zero: not yet known).
    /// Downward probes never go below half of it, so a rate that is flat for
    /// reasons other than saturation cannot walk the limit away.
    best: u32,
    /// A probe started, ended or was aborted since the last
    /// [`LimitCtl::take_probe_event`].
    probe_event: bool,
    /// The limit this controller left in place at the end of the last epoch:
    /// a different `limit_now` means the limiter moved it (an AIMD cut).
    expected: u32,
}

impl LimitCtl {
    /// Fewer TTFB samples than this in an epoch make its median unusable.
    pub fn min_ttfb_samples(&self) -> u32 {
        self.cfg.min_ttfb_samples
    }

    /// A controller for a limit currently at `start` within `bounds`.
    /// STARTUP runs only when `start` is below the ceiling.
    pub fn new(start: u32, bounds: KnobBounds, cfg: LimitCfg) -> Self {
        let mode = if u64::from(start) < bounds.hi {
            Mode::Startup {
                flat: 0,
                last_rate: None,
                grown_at: None,
                flat_sum: 0.0,
            }
        } else {
            Mode::Steady
        };
        LimitCtl {
            cfg,
            bounds,
            mode,
            phase: Phase::Hold { left: cfg.hold_min },
            base_rate: None,
            base_n: 0,
            base_var: 0.0,
            measure_len: 0,
            hold: cfg.hold_min,
            step: cfg.probe_step,
            probe_frac: cfg.probe_step,
            dir: Dir::Up,
            down_ref: None,
            best: 0,
            probe_event: false,
            expected: start,
        }
    }

    /// Whether a probe's limit is out and being judged. Epochs during it are
    /// moves by design: the stability detector must not read them.
    pub fn in_probe(&self) -> bool {
        matches!(self.phase, Phase::Settle { .. } | Phase::Measure { .. })
    }

    /// Whether a probe started, ended (kept or not) or was aborted since the
    /// last call: the next epochs still carry its transient.
    pub fn take_probe_event(&mut self) -> bool {
        std::mem::take(&mut self.probe_event)
    }

    /// Whether STARTUP is still running.
    pub fn in_startup(&self) -> bool {
        matches!(self.mode, Mode::Startup { .. })
    }

    fn clamp(&self, v: u64) -> u32 {
        u32::try_from(self.bounds.clamp(v)).unwrap_or(u32::MAX)
    }

    /// Forget the baseline and probe state: conditions changed.
    fn restart(&mut self) {
        self.phase = Phase::Hold {
            left: self.cfg.hold_min,
        };
        self.base_rate = None;
        self.base_n = 0;
        self.base_var = 0.0;
        self.hold = self.cfg.hold_min;
        self.step = self.cfg.probe_step;
        self.dir = Dir::Up;
        self.down_ref = None;
        self.best = 0;
    }

    /// One epoch.
    pub fn on_epoch(&mut self, e: &LimitEpoch, _now: Micros) -> LimitDecision {
        let before = (self.in_probe(),);
        let d = self.on_epoch_inner(e);
        if before.0
            || self.in_probe()
            || matches!(
                d,
                LimitDecision::Set {
                    reason: Reason::ProbeUp | Reason::ProbeDown | Reason::ProbeRevert,
                    ..
                }
            )
        {
            self.probe_event = true;
        }
        self.expected = match d {
            LimitDecision::Set { limit, .. } => limit,
            LimitDecision::Hold(_) => e.limit_now,
        };
        d
    }

    fn on_epoch_inner(&mut self, e: &LimitEpoch) -> LimitDecision {
        // 1. Pinned.
        if self.bounds.is_pinned() {
            return LimitDecision::Hold(Reason::Pinned);
        }
        // 2. App-limited: no state change, except that a probe in flight
        // cannot be judged (and its limit would then stay out unobserved):
        // back to the limit that was in place. One exception: an upward
        // probe that clears the queue turns the epochs app-limited while
        // the larger limit is still in use; the delivered rate then says
        // whether it bought anything, so it is measured like any other
        // epoch (a lull in demand shows as a lower rate, or as an unused
        // limit, and reverts it).
        let up_probe_in_use = e.utilized
            && !e.backlogged_fraction.is_nan()
            && matches!(
                self.phase,
                Phase::Settle { dir: Dir::Up, .. } | Phase::Measure { dir: Dir::Up, .. }
            );
        if (e.backlogged_fraction.is_nan() || e.backlogged_fraction < 0.5) && !up_probe_in_use {
            if let Phase::Settle { from, dir, .. } | Phase::Measure { from, dir, .. } = self.phase {
                // An interrupted probe taught nothing, but trying the same
                // direction again would only be interrupted again on a
                // bursty load: the next probe goes the other way.
                self.dir = match dir {
                    Dir::Up => Dir::Down,
                    Dir::Down => Dir::Up,
                };
                self.phase = Phase::Hold { left: self.hold };
                if from != e.limit_now {
                    return LimitDecision::Set {
                        limit: from,
                        reason: Reason::ProbeRevert,
                    };
                }
            }
            return LimitDecision::Hold(Reason::AppLimited);
        }
        // 3. STARTUP.
        if let Mode::Startup {
            flat,
            last_rate,
            grown_at,
            flat_sum,
        } = self.mode
        {
            return self.startup(e, flat, last_rate, grown_at, flat_sum);
        }
        // 4. Steady state.
        self.steady(e)
    }

    fn startup(
        &mut self,
        e: &LimitEpoch,
        flat: u32,
        last_rate: Option<f64>,
        grown_at: Option<u32>,
        flat_sum: f64,
    ) -> LimitDecision {
        if e.throttled {
            self.mode = Mode::Steady;
            self.restart();
            return LimitDecision::Hold(Reason::Throttle);
        }
        let grew = e.utilized
            // A zero rate (a stalled or all-failing endpoint) is no growth.
            && e.delivery_rate
                .is_some_and(|r| r.is_finite() && r > 0.0 && last_rate.is_none_or(|l| r >= 1.25 * l));
        if grew {
            let limit = self.clamp(u64::from(e.limit_now).saturating_mul(2));
            let at_ceiling = u64::from(limit) >= self.bounds.hi;
            if at_ceiling {
                self.mode = Mode::Steady;
                self.restart();
            } else {
                self.mode = Mode::Startup {
                    flat: 0,
                    last_rate: e.delivery_rate,
                    // The first epoch has nothing to grow over: only a
                    // confirmed growth marks a limit worth returning to.
                    grown_at: if last_rate.is_some() {
                        Some(e.limit_now)
                    } else {
                        grown_at
                    },
                    flat_sum: 0.0,
                };
            }
            if limit == e.limit_now {
                return LimitDecision::Hold(Reason::Startup);
            }
            return LimitDecision::Set {
                limit,
                reason: Reason::Startup,
            };
        }
        let flat = flat + 1;
        let rate = e.delivery_rate.filter(|r| e.utilized && r.is_finite());
        let flat_sum = flat_sum + rate.unwrap_or(0.0);
        if flat >= 3 {
            self.mode = Mode::Steady;
            self.restart();
            // Drain: the doublings after the last confirmed growth bought
            // nothing but queueing, so return to the limit that did. Only
            // when they bought (almost) nothing, though: growth is confirmed
            // against a single epoch, which may have read high, and a
            // doubling that still delivers clearly more (5%) than that is
            // worth keeping; the steady hill climb fine-tunes from there.
            // Draining it would put the limit below the demand, where the
            // load only queues.
            let flat_mean = flat_sum / f64::from(flat);
            let bought_nothing = last_rate.is_none_or(|l| flat_mean < 1.05 * l);
            if bought_nothing
                && let Some(back) = grown_at.map(|g| self.clamp(u64::from(g)))
                && back < e.limit_now
            {
                return LimitDecision::Set {
                    limit: back,
                    reason: Reason::Startup,
                };
            }
            return LimitDecision::Hold(Reason::Startup);
        }
        self.mode = Mode::Startup {
            flat,
            last_rate,
            grown_at,
            flat_sum,
        };
        LimitDecision::Hold(Reason::Startup)
    }

    /// Epochs a probe is measured for: enough for the mean to reach
    /// `target_se` at the noise seen at the held limit.
    fn measure_len(&self) -> u32 {
        let lo = self.cfg.measure_epochs.max(1);
        let hi = self.cfg.measure_max.max(lo);
        let want = self.base_var / (self.cfg.target_se * self.cfg.target_se);
        if !want.is_finite() {
            return hi;
        }
        (want.ceil() as u32).clamp(lo, hi)
    }

    /// The steady hill climb.
    fn steady(&mut self, e: &LimitEpoch) -> LimitDecision {
        let lim = e.limit_now;
        // A throttle, or a limit somebody else moved (an AIMD cut): the
        // baseline no longer describes this limit. Continue from the real
        // limit; the probes regrow it without needing latency samples.
        if e.throttled || lim != self.expected {
            self.restart();
            return LimitDecision::Hold(if e.throttled {
                Reason::Throttle
            } else {
                Reason::Steady
            });
        }
        let rate = e
            .delivery_rate
            .filter(|r| e.utilized && r.is_finite() && *r > 0.0);
        let hold = LimitDecision::Hold(Reason::Steady);
        match self.phase {
            Phase::Hold { left } => {
                if let Some(r) = rate {
                    // A plain mean, not a short EWMA: with few completions
                    // per epoch a single epoch varies by 10% to 25%, and a
                    // reference that noisy hides any gain worth having.
                    if let Some(b) = self.base_rate {
                        let d = (r - b) / b;
                        self.base_var = 0.8 * self.base_var + 0.2 * d * d;
                    }
                    let n = (self.base_n + 1).min(BASE_WINDOW);
                    self.base_rate = Some(self.base_rate.map_or(r, |b| b + (r - b) / f64::from(n)));
                    self.base_n += 1;
                    self.best = self.best.max(lim);
                }
                if left > 1 {
                    self.phase = Phase::Hold { left: left - 1 };
                    return hold;
                }
                // Due. A probe needs a utilized limit and a baseline;
                // otherwise stay due and look again next epoch.
                if !e.utilized || e.backlogged_fraction < PROBE_BACKLOG || self.base_n < 2 {
                    self.phase = Phase::Hold { left: 1 };
                    return hold;
                }
                let dir = self.dir;
                let frac = match dir {
                    Dir::Up => self.step,
                    // Down steps start half as large and never exceed half
                    // the limit.
                    Dir::Down => (self.step * 0.5).min(0.5),
                };
                let step = (f64::from(lim) * frac).round().max(1.0) as u64;
                self.probe_frac = step as f64 / f64::from(lim.max(1));
                let new = match dir {
                    Dir::Up => self.clamp(u64::from(lim).saturating_add(step)),
                    Dir::Down => {
                        let floor = self.clamp(u64::from(self.best / 2).max(1));
                        let down = self.clamp(u64::from(lim).saturating_sub(step)).max(floor);
                        // At a small limit the smallest step is a large cut
                        // (2 -> 1 halves the capacity) while the most it can
                        // save is a connection or two; on a lumpy endpoint
                        // such a probe stays on trial for its whole measure.
                        // No downward probe takes more than a third: cuts
                        // below that come from AIMD on throttles and
                        // timeouts.
                        if (u64::from(lim) - u64::from(down.min(lim))) * 3 > u64::from(lim) {
                            lim
                        } else {
                            down
                        }
                    }
                };
                let moves = match dir {
                    Dir::Up => new > lim,
                    Dir::Down => new < lim,
                };
                if !moves {
                    // Nowhere to go that way: try the other way next time.
                    self.dir = match dir {
                        Dir::Up => Dir::Down,
                        Dir::Down => Dir::Up,
                    };
                    self.phase = Phase::Hold { left: self.hold };
                    return hold;
                }
                // The anchor of downward probes only ever rises (until an
                // upward probe is kept, or the controller restarts): losses
                // too small to see in one step must not add up over many.
                if dir == Dir::Down
                    && let Some(b) = self.base_rate
                {
                    self.down_ref = Some(self.down_ref.map_or(b, |d| d.max(b)));
                }
                self.measure_len = self.measure_len();
                self.phase = Phase::Settle {
                    left: self.cfg.settle_epochs.max(1),
                    from: lim,
                    dir,
                };
                LimitDecision::Set {
                    limit: new,
                    reason: match dir {
                        Dir::Up => Reason::ProbeUp,
                        Dir::Down => Reason::ProbeDown,
                    },
                }
            }
            Phase::Settle { left, from, dir } => {
                self.phase = if left > 1 {
                    Phase::Settle {
                        left: left - 1,
                        from,
                        dir,
                    }
                } else {
                    Phase::Measure {
                        left: self.measure_len.max(1),
                        from,
                        dir,
                        sum: 0.0,
                        n: 0,
                    }
                };
                hold
            }
            Phase::Measure {
                left,
                from,
                dir,
                sum,
                n,
            } => {
                let (sum, n) = rate.map_or((sum, n), |r| (sum + r, n + 1));
                let mean = (n >= 2).then(|| sum / f64::from(n));
                let reference = match dir {
                    Dir::Up => self.base_rate,
                    Dir::Down => self.down_ref.or(self.base_rate),
                };
                let gain = mean.zip(reference).map(|(m, b)| m / b);
                let se = (self.base_var / f64::from(n.max(1))).sqrt();
                let need = match dir {
                    // A standard error of the probe's mean on top: a probe
                    // judged on noise alone would win one time in ten, and
                    // every such win ratchets the limit up a plateau.
                    Dir::Up => {
                        (1.0 + self.cfg.min_gain_per_step * self.probe_frac)
                            .max(self.cfg.min_gain_floor)
                            + se
                    }
                    // A smaller limit is kept only when the rate is above the
                    // tolerance by a standard error of the mean: with few
                    // completions per epoch (long round trips) a single
                    // reading varies by 10% or more, and a probe judged on
                    // noise walks the limit below the demand, where the
                    // load only queues. Keeping an excess limit costs far
                    // less, and the next probe tries again.
                    Dir::Down => self.cfg.down_keep + se,
                };
                // A probe that is clearly losing ends early (a sequential
                // test): a measure sized for a noisy endpoint can last 40
                // epochs, and a limit that halves the rate must not run
                // that long.
                let losing = n >= self.cfg.measure_epochs.max(2)
                    && gain.is_some_and(|g| g < need - 2.0 * se);
                if left > 1 && !losing {
                    self.phase = Phase::Measure {
                        left: left - 1,
                        from,
                        dir,
                        sum,
                        n,
                    };
                    return hold;
                }
                if let Some(g) = gain
                    && g >= need
                {
                    // Kept: probe further the same way, and faster.
                    self.base_rate = mean;
                    self.base_n = n;
                    if dir == Dir::Up {
                        // A new regime: the old anchor is out of date.
                        self.down_ref = None;
                    }
                    self.step = (self.step * 2.0).min(1.0);
                    // Only a clear climb resets the wait: a gain that noise
                    // can produce must not keep a plateau probed.
                    if dir == Dir::Up && gain.is_some_and(|g| g >= need + 0.05) {
                        self.hold = self.cfg.hold_min;
                    }
                    self.phase = Phase::Hold { left: 1 };
                    return hold;
                }
                // No gain, or nothing to judge by: back to the limit that
                // was in place, and wait twice as long next time.
                self.step = self.cfg.probe_step;
                self.dir = match dir {
                    Dir::Up => Dir::Down,
                    Dir::Down => Dir::Up,
                };
                self.hold = (self.hold * 2).min(self.cfg.hold_max);
                self.phase = Phase::Hold { left: self.hold };
                if from == lim {
                    return hold;
                }
                LimitDecision::Set {
                    limit: from,
                    reason: Reason::ProbeRevert,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proptest_cases;
    use crate::rng::TuneRng;

    const B: KnobBounds = KnobBounds { lo: 1, hi: 256 };

    fn steady_ctl(start: u32, bounds: KnobBounds) -> LimitCtl {
        // Reach the steady state without going through STARTUP.
        let mut c = LimitCtl::new(start, bounds, LimitCfg::default());
        c.mode = Mode::Steady;
        c
    }

    fn ep(limit_now: u32) -> LimitEpoch {
        LimitEpoch {
            limit_now,
            utilized: true,
            backlogged_fraction: 1.0,
            delivery_rate: Some(1e8),
            throttled: false,
        }
    }

    fn set_of(d: LimitDecision) -> u32 {
        match d {
            LimitDecision::Set { limit, .. } => limit,
            other => panic!("expected Set, got {other:?}"),
        }
    }

    #[test]
    fn no_growth_when_not_utilized() {
        let mut c = steady_ctl(64, B);
        let mut e = ep(64);
        e.utilized = false;
        for i in 0..100 {
            assert_eq!(
                c.on_epoch(&e, Micros(i * 1_000_000)),
                LimitDecision::Hold(Reason::Steady)
            );
        }
    }

    #[test]
    fn startup_doubles_to_ceiling_then_leaves() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        assert!(c.in_startup());
        let mut cur = 4;
        let mut rate = 1e6;
        let mut seen = vec![];
        for i in 0..20 {
            let mut e = ep(cur);
            e.delivery_rate = Some(rate);
            match c.on_epoch(&e, Micros(i)) {
                LimitDecision::Set { limit, reason } => {
                    assert_eq!(reason, Reason::Startup);
                    cur = limit;
                    seen.push(limit);
                    rate *= 1.6;
                }
                _ => break,
            }
        }
        assert_eq!(seen, vec![8, 16, 32, 64, 128, 256]);
        assert!(!c.in_startup());
        // Growth in steady state is the gradient's, not doubling.
        let d = c.on_epoch(&ep(256), Micros(99));
        assert_eq!(d, LimitDecision::Hold(Reason::Steady));
    }

    #[test]
    fn startup_leaves_after_three_epochs_without_growth() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let mut e = ep(4);
        e.delivery_rate = Some(1e6);
        assert_eq!(set_of(c.on_epoch(&e, Micros(0))), 8);
        e.limit_now = 8;
        e.delivery_rate = Some(1.1e6); // < 25% growth
        for i in 0..2 {
            assert_eq!(
                c.on_epoch(&e, Micros(1 + i)),
                LimitDecision::Hold(Reason::Startup)
            );
            assert!(c.in_startup());
        }
        assert_eq!(
            c.on_epoch(&e, Micros(3)),
            LimitDecision::Hold(Reason::Startup)
        );
        assert!(!c.in_startup());
    }

    #[test]
    fn startup_returns_to_the_last_limit_that_grew() {
        // The endpoint scales up to 32: rate = min(limit, 32). STARTUP
        // doubles while the rate grows and, once it stops, drains back to
        // the last limit whose rate had grown (BBR's drain), not the last
        // doubling that bought nothing.
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let mut cur = 4u32;
        let mut out = None;
        for i in 0..20 {
            let mut e = ep(cur);
            e.delivery_rate = Some(f64::from(cur.min(32)) * 1e6);
            match c.on_epoch(&e, Micros(i)) {
                LimitDecision::Set { limit, .. } => {
                    cur = limit;
                    out = Some(limit);
                }
                LimitDecision::Hold(_) => {}
            }
            if !c.in_startup() {
                break;
            }
        }
        assert!(!c.in_startup());
        assert_eq!(out, Some(32), "drained back to the knee");
    }

    #[test]
    fn floor_clock_can_be_rebased_above_the_old_floor() {
        let mut f = FloorClock::default();
        f.observe(Micros(50_000), Micros(1_000_000));
        f.observe(Micros(200_000), Micros(2_000_000));
        assert_eq!(f.min(), Some(Micros(50_000)));
        f.rebase(Micros(200_000), Micros(3_000_000));
        assert_eq!(f.min(), Some(Micros(200_000)));
        assert_eq!(f.age(Micros(4_000_000)), Micros(1_000_000));
    }

    #[test]
    fn throttle_ends_startup() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let mut e = ep(4);
        e.delivery_rate = Some(1e6);
        assert_eq!(set_of(c.on_epoch(&e, Micros(0))), 8);
        e.limit_now = 8;
        e.delivery_rate = Some(5e6);
        e.throttled = true;
        assert_eq!(
            c.on_epoch(&e, Micros(1)),
            LimitDecision::Hold(Reason::Throttle)
        );
        assert!(!c.in_startup());
        e.throttled = false;
        e.delivery_rate = Some(2e7);
        assert!(!matches!(
            c.on_epoch(&e, Micros(2)),
            LimitDecision::Set {
                reason: Reason::Startup,
                ..
            }
        ));
    }

    #[test]
    fn startup_needs_utilization() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let mut e = ep(4);
        e.utilized = false;
        for i in 0..3 {
            assert_eq!(
                c.on_epoch(&e, Micros(i)),
                LimitDecision::Hold(Reason::Startup)
            );
        }
        assert!(!c.in_startup());
    }

    #[test]
    fn startup_zero_delivery_rate_is_not_growth() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let mut e = ep(4);
        e.delivery_rate = Some(0.0);
        for i in 0..3 {
            assert_eq!(
                c.on_epoch(&e, Micros(i)),
                LimitDecision::Hold(Reason::Startup)
            );
        }
        assert!(!c.in_startup());
        // A first positive rate grows; a zero rate after it is flat.
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        e.delivery_rate = Some(1e6);
        assert_eq!(set_of(c.on_epoch(&e, Micros(0))), 8);
        e.limit_now = 8;
        e.delivery_rate = Some(0.0);
        assert_eq!(
            c.on_epoch(&e, Micros(1)),
            LimitDecision::Hold(Reason::Startup)
        );
    }

    #[test]
    fn floor_clock_ages_from_the_last_time_the_minimum_was_matched() {
        let mut f = FloorClock::default();
        assert_eq!(f.min(), None);
        assert_eq!(f.age(Micros(5)), Micros::ZERO);
        f.observe(Micros(40_000), Micros(1_000_000));
        assert_eq!(f.min(), Some(Micros(40_000)));
        // Inflated samples do not refresh it.
        f.observe(Micros(90_000), Micros(5_000_000));
        assert_eq!(f.age(Micros(12_000_000)), Micros(11_000_000));
        // Matching the minimum does; a lower value replaces it.
        f.observe(Micros(40_000), Micros(12_000_000));
        assert_eq!(f.age(Micros(12_500_000)), Micros(500_000));
        f.observe(Micros(30_000), Micros(13_000_000));
        assert_eq!(f.min(), Some(Micros(30_000)));
    }

    // ----- the steady controller steers by delivered throughput -----

    /// A plant whose delivered rate follows the limit up to a knee.
    struct Plant {
        per_conn: f64,
        cap: f64,
        /// Above this limit the rate falls by `slope` per knee of excess.
        decline_above: Option<(u32, f64)>,
    }

    impl Plant {
        fn knee(knee: u32) -> Self {
            Plant {
                per_conn: 1e6,
                cap: f64::from(knee) * 1e6,
                decline_above: None,
            }
        }

        fn rate(&self, l: u32) -> f64 {
            let mut r = (f64::from(l) * self.per_conn).min(self.cap);
            if let Some((k, slope)) = self.decline_above
                && l > k
            {
                r *= (1.0 - slope * f64::from(l - k) / f64::from(k)).max(0.1);
            }
            r
        }
    }

    struct Trace {
        limits: Vec<u32>,
        rates: Vec<f64>,
    }

    /// Closed loop: each epoch the plant reports its rate (3% noise) at the
    /// current limit; `hook` may rewrite the epoch or cut the limit (the
    /// limiter's own AIMD). Returns the limit and the ideal-rate series.
    fn run(
        c: &mut LimitCtl,
        plant: &Plant,
        start: u32,
        epochs: u64,
        seed: u64,
        mut hook: impl FnMut(u64, &mut LimitEpoch, &mut u32),
    ) -> Trace {
        let mut rng = TuneRng::new(seed);
        let mut cur = start;
        let mut t = Trace {
            limits: vec![],
            rates: vec![],
        };
        for i in 0..epochs {
            let mut e = ep(cur);
            hook(i, &mut e, &mut cur);
            e.limit_now = cur;
            let noise = 1.0 + 0.03 * crate::synth::gauss(&mut rng);
            let r = plant.rate(cur) * noise.max(0.1);
            e.delivery_rate.get_or_insert(r);
            if e.delivery_rate == Some(1e8) {
                e.delivery_rate = Some(r);
            }
            if let LimitDecision::Set { limit, .. } = c.on_epoch(&e, Micros(i * 100_000)) {
                cur = limit;
            }
            t.limits.push(cur);
            t.rates.push(plant.rate(cur));
        }
        t
    }

    fn no_hook(_: u64, _: &mut LimitEpoch, _: &mut u32) {}

    #[test]
    fn climbs_to_the_knee_and_holds() {
        for seed in 0..8 {
            let mut c = steady_ctl(4, B);
            let t = run(&mut c, &Plant::knee(40), 4, 1500, seed, no_hook);
            let last = *t.limits.last().unwrap();
            assert!((34..=80).contains(&last), "seed {seed}: ended at {last}");
            let low = t.limits[600..].iter().min().unwrap();
            assert!(*low >= 32, "seed {seed}: fell to {low}");
        }
    }

    #[test]
    fn startup_then_steady_reaches_the_knee() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let t = run(&mut c, &Plant::knee(40), 4, 1500, 3, no_hook);
        let last = *t.limits.last().unwrap();
        assert!((32..=80).contains(&last), "ended at {last}");
    }

    #[test]
    fn a_limit_of_two_is_never_probed_down() {
        // 2 -> 1 is the smallest downward step and halves the capacity.
        let mut c = steady_ctl(2, B);
        c.dir = Dir::Down;
        let t = run(&mut c, &Plant::knee(2), 2, 3000, 4, no_hook);
        let low = *t.limits.iter().min().unwrap();
        assert_eq!(low, 2, "probed down to {low}");
        // Three can still be probed down to two.
        let mut c = steady_ctl(3, B);
        c.dir = Dir::Down;
        let t = run(&mut c, &Plant::knee(2), 3, 3000, 4, no_hook);
        assert!(t.limits.contains(&2), "3 was never probed down");
    }

    #[test]
    fn a_clearly_losing_probe_ends_before_its_full_measure() {
        // A noisy endpoint (every epoch 25% off the mean) sizes the measure
        // at its 40-epoch maximum. A downward probe that halves the rate
        // must still revert within a few epochs.
        let mut c = steady_ctl(40, B);
        c.dir = Dir::Down;
        let rate_at = |l: u32, i: u64| {
            let wobble = if i.is_multiple_of(2) { 1.25 } else { 0.75 };
            (f64::from(l.min(40)) * 1e6 * wobble).max(1.0)
        };
        let mut cur = 40u32;
        let mut probe_at = None;
        for i in 0..400u64 {
            let mut e = ep(cur);
            e.delivery_rate = Some(rate_at(cur, i));
            if let LimitDecision::Set { limit, reason } = c.on_epoch(&e, Micros(i * 100_000)) {
                match reason {
                    Reason::ProbeDown => {
                        assert!(c.measure_len >= 30, "measure {}", c.measure_len);
                        probe_at = Some(i);
                    }
                    Reason::ProbeRevert => {
                        let at = probe_at.expect("a revert without a probe");
                        let took = i - at;
                        // Settle (2) plus the minimum measure (4), and a
                        // little slack.
                        assert!(took <= 8, "the losing probe ran {took} epochs");
                        return;
                    }
                    _ => {}
                }
                cur = limit;
            }
        }
        panic!("no downward probe was judged");
    }

    #[test]
    fn a_plateau_is_probed_ever_more_rarely_and_never_far() {
        let mut c = steady_ctl(40, B);
        let t = run(&mut c, &Plant::knee(40), 40, 4000, 5, no_hook);
        let max = *t.limits.iter().max().unwrap();
        assert!(max <= 80, "crept to {max}");
        let probes = |s: &[u32]| s.windows(2).filter(|w| w[1] > w[0]).count();
        let early = probes(&t.limits[..2000]);
        let late = probes(&t.limits[2000..]);
        assert!(
            late <= early,
            "probing did not back off: {early} then {late}"
        );
    }

    #[test]
    fn a_stationary_load_does_not_collapse_the_limit() {
        // F-a1a-5: a stationary mix of 5 ms and 60 ms operations made the
        // epoch's median TTFB jump 12x and collapsed the latency controller.
        // The controller reads no TTFB any more; at a stationary rate the
        // limit must still stay at the knee.
        for seed in 0..6 {
            let mut c = steady_ctl(64, B);
            let t = run(&mut c, &Plant::knee(64), 64, 1500, seed, no_hook);
            // Downward probes dip below the knee for a few epochs by design.
            let low = *t.limits.iter().min().unwrap();
            assert!(low >= 40, "seed {seed}: collapsed to {low}");
            let got: f64 = t.rates.iter().sum();
            assert!(got >= 0.95 * 64e6 * 1500.0, "seed {seed}: {got}");
        }
    }

    #[test]
    fn regrows_after_a_cut() {
        // F-a1a-7: long requests leave an epoch with no first-byte samples,
        // and the latency controller then never regrew after a cut. The
        // controller reads no TTFB any more; it must regrow on rate alone.
        let mut c = steady_ctl(40, B);
        let t = run(&mut c, &Plant::knee(40), 40, 700, 9, |i, _, cur| {
            if i == 50 {
                *cur = 1;
            }
        });
        let last = *t.limits.last().unwrap();
        assert!(last >= 32, "stuck at {last}");
    }

    #[test]
    fn a_cut_by_the_limiter_is_followed_not_fought() {
        let mut c = steady_ctl(100, B);
        let t = run(&mut c, &Plant::knee(100), 100, 80, 2, |i, _, cur| {
            if i == 30 {
                *cur = 20;
            }
        });
        // Right after the cut the controller never undoes it in one jump.
        assert!(
            t.limits[31..36].iter().all(|l| *l <= 40),
            "{:?}",
            &t.limits[28..40]
        );
        assert!(t.limits[31..].iter().all(|l| *l >= 20));
    }

    #[test]
    fn a_throttled_epoch_holds_and_pauses_probing() {
        let mut c = steady_ctl(40, B);
        for i in 0..4 {
            c.on_epoch(&ep(40), Micros(i));
        }
        let mut e = ep(40);
        e.throttled = true;
        assert_eq!(
            c.on_epoch(&e, Micros(10)),
            LimitDecision::Hold(Reason::Throttle)
        );
        for i in 0..5 {
            let d = c.on_epoch(&ep(40), Micros(11 + i));
            assert!(matches!(d, LimitDecision::Hold(_)), "probed at {i}: {d:?}");
        }
    }

    #[test]
    fn a_probe_that_loses_rate_is_reverted() {
        let plant = Plant {
            per_conn: 1e6,
            cap: 30e6,
            decline_above: Some((30, 0.5)),
        };
        let mut c = steady_ctl(30, B);
        let t = run(&mut c, &plant, 30, 1500, 4, no_hook);
        let last = *t.limits.last().unwrap();
        assert!((28..=33).contains(&last), "ended at {last}");
    }

    #[test]
    fn a_rate_drop_from_a_mix_shift_does_not_cut_the_limit() {
        let mut c = steady_ctl(40, B);
        let t = run(&mut c, &Plant::knee(40), 40, 900, 6, |i, e, _| {
            if i >= 300 {
                e.delivery_rate = Some(0.4 * 40e6);
            }
        });
        // The rate no longer depends on the limit, so a lower limit is as
        // good as the old one: it may walk down, but never below half.
        let at_shift = t.limits[299];
        let low = *t.limits[300..].iter().min().unwrap();
        assert!(low >= at_shift / 2, "cut from {at_shift} to {low}");
    }

    #[test]
    fn an_overshoot_is_walked_back_toward_the_knee() {
        // STARTUP can overshoot a knee when the ceiling is the next double.
        let mut c = steady_ctl(64, KnobBounds { lo: 1, hi: 64 });
        let t = run(&mut c, &Plant::knee(32), 64, 2000, 8, no_hook);
        let last = *t.limits.last().unwrap();
        assert!((32..=50).contains(&last), "ended at {last}");
        assert!(
            t.limits.iter().all(|l| *l >= 32),
            "went below half the best"
        );
    }

    #[test]
    fn a_downward_probe_that_loses_rate_is_reverted() {
        let mut c = steady_ctl(40, B);
        let t = run(&mut c, &Plant::knee(40), 40, 3000, 12, no_hook);
        let low = *t.limits[500..].iter().min().unwrap();
        assert!(low >= 34, "settled below the knee: {low}");
    }

    #[test]
    fn an_app_limited_epoch_ends_a_probe_at_the_old_limit() {
        let mut c = steady_ctl(40, B);
        let plant = Plant::knee(100);
        let mut cur = 40;
        let mut probed = false;
        for i in 0..100u64 {
            let mut e = ep(cur);
            e.delivery_rate = Some(plant.rate(cur));
            if probed {
                // The application goes quiet: nothing to judge the probe by.
                e.backlogged_fraction = 0.1;
                e.utilized = false;
            }
            if let LimitDecision::Set { limit, reason } = c.on_epoch(&e, Micros(i)) {
                if probed {
                    assert_eq!((limit, reason), (40, Reason::ProbeRevert));
                    return;
                }
                probed = limit > cur;
                cur = limit;
            }
        }
        panic!("no probe, or no revert");
    }

    #[test]
    fn a_probe_that_clears_the_backlog_is_kept() {
        // Demand of 60 units on a plant of 10 per connection: at 5 the load
        // queues, at 6 and above it no longer does (the epochs turn
        // app-limited, though the limit is still in use). The larger limit
        // delivers more: the probe is kept, not aborted.
        for seed in 0..6 {
            let mut c = steady_ctl(4, B);
            let mut rng = TuneRng::new(seed);
            let mut cur = 4u32;
            for i in 0..3000u64 {
                let mut e = ep(cur);
                let cap = 10.0 * f64::from(cur);
                let demand = 60.0;
                let noise = 1.0 + 0.03 * crate::synth::gauss(&mut rng);
                e.delivery_rate = Some(cap.min(demand) * noise);
                e.backlogged_fraction = if cap < demand { 1.0 } else { 0.3 };
                if let LimitDecision::Set { limit, .. } = c.on_epoch(&e, Micros(i * 100_000)) {
                    cur = limit;
                }
            }
            assert!(cur >= 6, "seed {seed}: stuck at {cur}, below the demand");
        }
    }

    #[test]
    fn startup_does_not_drain_below_a_limit_that_delivered_as_much() {
        // The rate grows to 4 and then hits demand: 8 delivers as much as 4
        // did (no growth, no loss). A noisy high reading at 4 must not send
        // the limit back to 4, where the load queues.
        let mut c = LimitCtl::new(2, B, LimitCfg::default());
        let rates = [(2u32, 60.0), (4, 160.0)];
        let mut cur = 2u32;
        for i in 0..20u64 {
            let mut e = ep(cur);
            let r = rates.iter().find(|(l, _)| *l == cur).map_or(170.0, |x| x.1);
            e.delivery_rate = Some(r);
            if let LimitDecision::Set { limit, .. } = c.on_epoch(&e, Micros(i * 100_000)) {
                cur = limit;
            }
            if !c.in_startup() {
                break;
            }
        }
        assert!(!c.in_startup());
        assert!(cur >= 8, "drained to {cur}");
    }

    #[test]
    fn a_chain_of_down_probes_cannot_lose_more_than_the_tolerance() {
        // Each step down loses less than the tolerance, but a chain of them
        // must not add up: the comparison stays with the rate at the start
        // of the chain.
        let plant = |l: u32| 100e6 * (f64::from(l) / 64.0).powf(0.05);
        let mut c = steady_ctl(64, B);
        let mut cur = 64u32;
        for i in 0..4000u64 {
            let mut e = ep(cur);
            e.delivery_rate = Some(plant(cur));
            if let LimitDecision::Set { limit, .. } = c.on_epoch(&e, Micros(i)) {
                cur = limit;
            }
        }
        assert!(plant(cur) >= 0.975 * plant(64), "walked down to {cur}");
    }

    #[test]
    fn probes_need_backlogged_traffic() {
        // Mostly app-limited traffic (not enough to stop the epoch counting)
        // cannot say anything about what a limit buys.
        let mut c = steady_ctl(40, B);
        let mut e = ep(40);
        e.backlogged_fraction = 0.7;
        for i in 0..500 {
            assert!(
                matches!(c.on_epoch(&e, Micros(i)), LimitDecision::Hold(_)),
                "probed on epoch {i}"
            );
        }
    }

    #[test]
    fn noise_accepted_probes_do_not_reset_the_backoff() {
        // A plateau with noise: accepted probes happen by chance, but the
        // wait between probes still grows.
        for seed in 0..6 {
            let mut c = steady_ctl(64, B);
            let t = run(&mut c, &Plant::knee(32), 64, 20000, seed, no_hook);
            let moves = |s: &[u32]| s.windows(2).filter(|w| w[0] != w[1]).count();
            let late = moves(&t.limits[10000..]);
            assert!(late <= 40, "seed {seed}: {late} moves in the second half");
        }
    }

    #[test]
    fn an_unused_limit_never_grows() {
        let mut c = steady_ctl(40, B);
        let t = run(&mut c, &Plant::knee(100), 40, 500, 1, |_, e, _| {
            e.utilized = false;
        });
        assert!(t.limits.iter().all(|l| *l == 40));
    }

    #[test]
    fn an_inconclusive_probe_is_reverted() {
        let mut c = steady_ctl(40, B);
        let plant = Plant::knee(100);
        let mut cur = 40;
        let mut probed_from = None;
        let mut reverted = false;
        for i in 0..200u64 {
            let mut e = ep(cur);
            e.limit_now = cur;
            e.delivery_rate = Some(plant.rate(cur));
            // Once a probe is out, the application goes quiet.
            if probed_from.is_some() {
                e.utilized = false;
            }
            match c.on_epoch(&e, Micros(i * 100_000)) {
                LimitDecision::Set { limit, .. } => {
                    if probed_from.is_none() && limit > cur {
                        probed_from = Some(cur);
                    } else if Some(limit) == probed_from {
                        reverted = true;
                        break;
                    }
                    cur = limit;
                }
                LimitDecision::Hold(_) => {}
            }
        }
        assert!(probed_from.is_some(), "never probed");
        assert!(reverted, "never reverted");
    }

    fn arb_epoch() -> impl Strategy<Value = LimitEpoch> {
        (
            0u32..600,
            any::<bool>(),
            0.0f64..1.0,
            proptest::option::of(0.0f64..1e10),
            any::<bool>(),
        )
            .prop_map(|(l, u, b, r, th)| LimitEpoch {
                limit_now: l,
                utilized: u,
                backlogged_fraction: b,
                delivery_rate: r,
                throttled: th,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(proptest_cases(256)))]

        #[test]
        fn pinned_limit_holds(
            v in 1u32..300,
            epochs in proptest::collection::vec(arb_epoch(), 1..30),
        ) {
            let mut c = LimitCtl::new(v, KnobBounds::exact(u64::from(v)), LimitCfg::default());
            for (i, e) in epochs.iter().enumerate() {
                prop_assert_eq!(
                    c.on_epoch(e, Micros(i as u64 * 1_000_000)),
                    LimitDecision::Hold(Reason::Pinned)
                );
            }
        }

        #[test]
        fn bounds_never_violated(
            lo in 1u64..64,
            span in 1u64..200,
            start in 1u32..300,
            epochs in proptest::collection::vec(arb_epoch(), 1..60),
        ) {
            let b = KnobBounds { lo, hi: lo + span };
            let mut c = LimitCtl::new(start, b, LimitCfg::default());
            for (i, e) in epochs.iter().enumerate() {
                if let LimitDecision::Set { limit, .. } =
                    c.on_epoch(e, Micros(i as u64 * 1_000_000))
                {
                    prop_assert!(b.contains(u64::from(limit)), "{limit} outside {b:?}");
                }
            }
        }

        #[test]
        fn app_limited_epochs_never_change_the_limit(
            start in 1u32..300,
            epochs in proptest::collection::vec(arb_epoch(), 1..40),
        ) {
            let mut c = LimitCtl::new(start, B, LimitCfg::default());
            for (i, e) in epochs.iter().enumerate() {
                let mut e = *e;
                e.backlogged_fraction = e.backlogged_fraction.min(0.499);
                prop_assert_eq!(
                    c.on_epoch(&e, Micros(i as u64 * 1_000_000)),
                    LimitDecision::Hold(Reason::AppLimited)
                );
            }
        }
    }
}
