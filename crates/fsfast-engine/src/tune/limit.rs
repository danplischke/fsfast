//! Loop 2, the per-endpoint limit controller (PLAN §4.9 loop 2): a
//! Gradient2-style controller on TTFB, a BBR-style STARTUP, and floor
//! re-measurement ("ProbeRtt"). Utilization-gated: an unused limit never
//! creeps upwards, and app-limited epochs change nothing.
//!
//! Pure state machine fed one [`LimitEpoch`] per epoch. It always starts
//! from the limit the real limiter reports (`limit_now`): AIMD may have cut
//! it since the last epoch.

use super::bounds::KnobBounds;
use super::decision::Reason;
use super::observe::Micros;

/// Controller constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimitCfg {
    /// Short-over-long TTFB ratio tolerated before the limit shrinks.
    pub tolerance: f64,
    /// Weight of the new value in `limit' = (1 - s) x limit + s x new`.
    pub smoothing: f64,
    /// EWMA weight of the short TTFB in the long-term TTFB.
    pub long_alpha: f64,
    /// Fewer TTFB samples than this in an epoch decide nothing.
    pub min_ttfb_samples: u32,
    /// Floor re-measurement when the min RTT is older than this.
    pub rtprop_max_age: Micros,
    /// The limit stays halved for at least this long.
    pub probe_rtt_min: Micros,
    /// The steady controller grows the limit only while the short-term
    /// TTFB is within this factor of the floor: above it there is a queue,
    /// and a larger limit buys latency, not throughput. (The long-term
    /// TTFB drifts up with the queue, so the gradient alone never stops
    /// the growth.)
    pub growth_slack: f64,
    /// The steady controller shrinks the limit when the short-term TTFB
    /// exceeds the reference by more than this factor (the reference is the
    /// lowest epoch median seen, re-measured while the limit is halved).
    pub shrink_slack: f64,
}

impl Default for LimitCfg {
    fn default() -> Self {
        LimitCfg {
            tolerance: 2.0,
            smoothing: 0.2,
            long_alpha: 0.1,
            min_ttfb_samples: 8,
            rtprop_max_age: Micros(10_000_000),
            probe_rtt_min: Micros(200_000),
            growth_slack: 1.1,
            shrink_slack: 1.5,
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
    /// Median TTFB of the epoch, in microseconds.
    pub ttfb_short: Option<f64>,
    /// Number of TTFB samples behind `ttfb_short`.
    pub ttfb_samples: u32,
    /// Backlogged delivery rate of the epoch.
    pub delivery_rate: Option<f64>,
    /// The minimum RTT (the floor). `None` when no bodyless request has
    /// completed yet; floor re-measurement is then skipped.
    pub min_rtt: Option<Micros>,
    /// Time since the floor was last set **or matched** by a sample (BBR's
    /// RTprop stamp; see [`FloorClock`]), not the age of the minimum inside
    /// the estimator's 10 s window: that window forgets a stale minimum on
    /// its own, so its age never exceeds the window and could never reach
    /// [`LimitCfg::rtprop_max_age`]. Pass [`Micros::ZERO`] when there is no
    /// floor yet.
    pub min_rtt_age: Micros,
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
/// matched. The shell feeds it every bodyless TTFB and passes
/// [`FloorClock::min`] and [`FloorClock::age`] as `min_rtt` and
/// `min_rtt_age` of [`LimitEpoch`].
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

/// The mode to return to after a floor re-measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Resume {
    Startup {
        flat: u32,
        last_rate: Option<f64>,
        grown_at: Option<u32>,
    },
    Steady,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Startup {
        flat: u32,
        last_rate: Option<f64>,
        /// The limit of the last epoch whose rate grew over its
        /// predecessor's: where to drain back to when growth stops.
        grown_at: Option<u32>,
    },
    Steady,
    ProbeRtt {
        until: Micros,
        /// The limit before the halving.
        restore: u32,
        /// The halved limit that was published.
        halved: u32,
        resume: Resume,
    },
}

/// The limit controller.
#[derive(Debug, Clone)]
pub struct LimitCtl {
    cfg: LimitCfg,
    bounds: KnobBounds,
    mode: Mode,
    /// Fractional limit state of the steady controller.
    limit_f: f64,
    /// Long-term TTFB in microseconds.
    long: Option<f64>,
    /// The lowest epoch-median TTFB seen (microseconds): what the endpoint
    /// does without a queue. Compared with epoch medians, so a heavy tail
    /// does not read as queueing.
    ref_ttfb: Option<f64>,
    /// The lowest epoch median seen during the running floor re-measurement.
    probe_ref: Option<f64>,
    /// EWMA of the epoch medians (the reference is the minimum of this, so
    /// that noise in one epoch does not set a record low).
    smooth: Option<f64>,
    /// EWMA of `|ln(median / smoothed median)|`: how much the epoch
    /// medians scatter without any change of the limit. The queueing
    /// slacks are widened by it, so that noise (or a stationary mix of fast
    /// and slow requests) is not read as a queue.
    disp: f64,
    /// The scatter including the latest epoch (used from the next one).
    disp_next: f64,
    /// The previous epoch's TTFB shift is explained (STARTUP, a floor
    /// re-measurement or a large limit move): it is no scatter.
    skip_dev: bool,
    /// The previous epoch's raw median.
    prev_raw: Option<f64>,
    /// When the last floor re-measurement ended: the next one waits for
    /// `rtprop_max_age` after it, as BBR refreshes its stamp on exit.
    last_probe_end: Option<Micros>,
}

impl LimitCtl {
    /// Fewer TTFB samples than this in an epoch decide nothing.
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
            }
        } else {
            Mode::Steady
        };
        LimitCtl {
            cfg,
            bounds,
            mode,
            limit_f: f64::from(start),
            long: None,
            ref_ttfb: None,
            probe_ref: None,
            smooth: None,
            disp: 0.0,
            disp_next: 0.0,
            skip_dev: false,
            prev_raw: None,
            last_probe_end: None,
        }
    }

    /// Whether floor re-measurement is in progress.
    pub fn in_probe_rtt(&self) -> bool {
        matches!(self.mode, Mode::ProbeRtt { .. })
    }

    /// Whether STARTUP is still running.
    pub fn in_startup(&self) -> bool {
        matches!(self.mode, Mode::Startup { .. })
    }

    fn clamp(&self, v: u64) -> u32 {
        u32::try_from(self.bounds.clamp(v)).unwrap_or(u32::MAX)
    }

    /// One epoch.
    pub fn on_epoch(&mut self, e: &LimitEpoch, now: Micros) -> LimitDecision {
        let d = self.on_epoch_inner(e, now);
        self.skip_dev = !matches!(self.mode, Mode::Steady)
            || matches!(d, LimitDecision::Set { limit, .. }
            if {
                let r = f64::from(limit) / f64::from(e.limit_now.max(1));
                !(0.9..=1.1).contains(&r)
            });
        d
    }

    fn on_epoch_inner(&mut self, e: &LimitEpoch, now: Micros) -> LimitDecision {
        // 1. Pinned.
        if self.bounds.is_pinned() {
            return LimitDecision::Hold(Reason::Pinned);
        }
        let short_valid = e
            .ttfb_short
            .filter(|s| e.ttfb_samples >= self.cfg.min_ttfb_samples && s.is_finite() && *s > 0.0)
            .map(|s| {
                // The scatter used for this epoch's decision excludes this
                // epoch: a step to a queued level must not widen its own
                // slack.
                self.disp = self.disp_next;
                // Epoch to epoch change of the raw median (not its distance
                // to the smoothed value, which lags a real shift for many
                // epochs and would read it as scatter).
                if let Some(m) = self.prev_raw.filter(|_| !self.skip_dev) {
                    self.disp_next = 0.8 * self.disp_next + 0.2 * 0.7 * (s / m).ln().abs();
                }
                self.prev_raw = Some(s);
                let v = self.smooth.map_or(s, |m| 0.7 * m + 0.3 * s);
                self.smooth = Some(v);
                (s, v)
            });
        // 2. Floor re-measurement in progress.
        if let Mode::ProbeRtt {
            until,
            restore,
            halved,
            resume,
        } = self.mode
        {
            // The raw median: two epochs are too few for the smoothed value,
            // which would still carry the queue from before the halving.
            if let Some((raw, _)) = short_valid {
                self.probe_ref = Some(self.probe_ref.map_or(raw, |p| p.min(raw)));
            }
            if now >= until {
                // With the limit halved the endpoint is as close to unqueued
                // as it gets: that median is the new reference (the old one
                // may be stale after a lasting latency change).
                if let Some(p) = self.probe_ref.take() {
                    self.ref_ttfb = Some(p);
                }
                self.mode = match resume {
                    Resume::Startup {
                        flat,
                        last_rate,
                        grown_at,
                    } => Mode::Startup {
                        flat,
                        last_rate,
                        grown_at,
                    },
                    Resume::Steady => Mode::Steady,
                };
                self.last_probe_end = Some(now);
                // The limiter was cut below the halved value (AIMD) or the
                // epoch saw a throttle: undoing that would fight the cut.
                // Continue from the real limit.
                if e.throttled || e.limit_now < halved {
                    self.limit_f = f64::from(e.limit_now);
                    return LimitDecision::Hold(Reason::ProbeRttEnd);
                }
                let limit = self.clamp(u64::from(restore));
                self.limit_f = f64::from(limit);
                if limit == e.limit_now {
                    return LimitDecision::Hold(Reason::ProbeRttEnd);
                }
                return LimitDecision::Set {
                    limit,
                    reason: Reason::ProbeRttEnd,
                };
            }
            return LimitDecision::Hold(Reason::ProbeRtt);
        }
        // 3. App-limited: no state change.
        if e.backlogged_fraction.is_nan() || e.backlogged_fraction < 0.5 {
            return LimitDecision::Hold(Reason::AppLimited);
        }
        if let Some((_, sv)) = short_valid {
            // The reference is a low quantile of the smoothed medians, not
            // their all-time minimum: it creeps up (0.1% per epoch) so that
            // a lucky run of epochs does not set a record that every later
            // epoch then reads as queueing.
            self.ref_ttfb = Some(self.ref_ttfb.map_or(sv, |r| (r * 1.001).min(sv)));
        }
        // 4. Stale floor: halve for max(1 RTT, 200 ms). Needs a floor, and
        // not again within `rtprop_max_age` of the last re-measurement even
        // if the shell keeps reporting a stale age.
        if let Some(min_rtt) = e.min_rtt
            && e.min_rtt_age > self.cfg.rtprop_max_age
            && self
                .last_probe_end
                .is_none_or(|t| now.saturating_sub(t) >= self.cfg.rtprop_max_age)
        {
            let dur = min_rtt.max(self.cfg.probe_rtt_min);
            let halved = self.clamp(u64::from(e.limit_now / 2));
            let resume = match self.mode {
                Mode::Startup {
                    flat,
                    last_rate,
                    grown_at,
                } => Resume::Startup {
                    flat,
                    last_rate,
                    grown_at,
                },
                _ => Resume::Steady,
            };
            self.probe_ref = None;
            self.mode = Mode::ProbeRtt {
                until: now.saturating_add(dur),
                restore: e.limit_now,
                halved,
                resume,
            };
            self.limit_f = f64::from(halved);
            return if halved == e.limit_now {
                LimitDecision::Hold(Reason::ProbeRtt)
            } else {
                LimitDecision::Set {
                    limit: halved,
                    reason: Reason::ProbeRtt,
                }
            };
        }
        // 5. STARTUP.
        if let Mode::Startup {
            flat,
            last_rate,
            grown_at,
        } = self.mode
        {
            return self.startup(e, flat, last_rate, grown_at);
        }
        // 6. Steady state.
        self.steady(e, short_valid.map(|(_, v)| v))
    }

    fn startup(
        &mut self,
        e: &LimitEpoch,
        flat: u32,
        last_rate: Option<f64>,
        grown_at: Option<u32>,
    ) -> LimitDecision {
        if e.throttled {
            self.leave_startup(e);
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
                };
            }
            self.limit_f = f64::from(limit);
            if limit == e.limit_now {
                return LimitDecision::Hold(Reason::Startup);
            }
            return LimitDecision::Set {
                limit,
                reason: Reason::Startup,
            };
        }
        let flat = flat + 1;
        if flat >= 3 {
            self.leave_startup(e);
            // Drain: the doublings after the last confirmed growth bought
            // nothing but queueing, so return to the limit that did.
            if let Some(back) = grown_at.map(|g| self.clamp(u64::from(g)))
                && back < e.limit_now
            {
                self.limit_f = f64::from(back);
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
        };
        LimitDecision::Hold(Reason::Startup)
    }

    fn leave_startup(&mut self, e: &LimitEpoch) {
        self.mode = Mode::Steady;
        self.limit_f = f64::from(e.limit_now);
    }

    fn steady(&mut self, e: &LimitEpoch, smoothed: Option<f64>) -> LimitDecision {
        let raw = match e.ttfb_short {
            Some(s) if e.ttfb_samples >= self.cfg.min_ttfb_samples && s.is_finite() && s > 0.0 => s,
            _ => return LimitDecision::Hold(Reason::NoSamples),
        };
        // Smoothed against smoothed: a raw median compared with a (smoothed)
        // reference reads noise as queueing.
        let short = smoothed.unwrap_or(raw);
        // Slack widened by the measured scatter of the epoch medians.
        let scatter = self.disp.exp();
        // The real limiter may have moved (AIMD cut): start from it, but
        // keep the fraction while nobody else has touched the limit.
        if self.limit_f.round() as u64 != u64::from(e.limit_now) {
            self.limit_f = f64::from(e.limit_now);
        }
        let mut long = match self.long {
            None => short,
            Some(l) => (1.0 - self.cfg.long_alpha) * l + self.cfg.long_alpha * short,
        };
        if long / short > self.cfg.tolerance {
            long *= 0.95;
        }
        self.long = Some(long);
        let reference = self.ref_ttfb.unwrap_or(short);
        // The long-term value drifts up with a standing queue, so on its own
        // the gradient never sees one: anchor to the unqueued reference too.
        let gradient = (self.cfg.tolerance * long / short)
            .min(self.cfg.shrink_slack * scatter * reference / short)
            .clamp(0.5, 1.0);
        let limit = self.limit_f;
        // No growth in an epoch that saw a throttle: it would work against
        // the AIMD cut and the governor.
        let queueing = short > self.cfg.growth_slack * scatter * reference;
        let growth = if e.utilized && !e.throttled && !queueing {
            limit.sqrt()
        } else {
            0.0
        };
        let new = limit * gradient + growth;
        self.limit_f = (1.0 - self.cfg.smoothing) * limit + self.cfg.smoothing * new;
        let published = self.clamp(self.limit_f.round() as u64);
        self.limit_f = self
            .limit_f
            .clamp(self.bounds.lo as f64, self.bounds.hi as f64);
        if published == e.limit_now {
            LimitDecision::Hold(Reason::Gradient)
        } else {
            LimitDecision::Set {
                limit: published,
                reason: Reason::Gradient,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proptest_cases;
    use crate::tune::rng::TuneRng;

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
            ttfb_short: Some(50_000.0),
            ttfb_samples: 100,
            delivery_rate: Some(1e8),
            min_rtt: Some(Micros(40_000)),
            min_rtt_age: Micros(1_000_000),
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
                LimitDecision::Hold(Reason::Gradient)
            );
        }
    }

    #[test]
    fn sqrt_growth_when_utilized_and_ttfb_flat() {
        let mut c = steady_ctl(100, B);
        // limit' = 0.8 L + 0.2 (L + sqrt L) = L + 0.2 sqrt L = 102 at L = 100.
        let d = c.on_epoch(&ep(100), Micros(0));
        assert_eq!(
            d,
            LimitDecision::Set {
                limit: 102,
                reason: Reason::Gradient
            }
        );
        // Keeps climbing while flat.
        let mut cur = 102;
        for i in 1..20 {
            let d = c.on_epoch(&ep(cur), Micros(i * 1_000_000));
            if let LimitDecision::Set { limit, .. } = d {
                assert!(limit > cur);
                cur = limit;
            }
        }
        assert!(cur > 110);
    }

    #[test]
    fn gradient_halves_at_most_per_epoch() {
        let mut c = steady_ctl(100, B);
        // Warm the long-term TTFB at 50 ms, then a 100x spike.
        for i in 0..10 {
            c.on_epoch(&ep(100), Micros(i));
        }
        let mut e = ep(100);
        e.ttfb_short = Some(5_000_000.0);
        e.utilized = false;
        let l = set_of(c.on_epoch(&e, Micros(100)));
        // new >= 0.5 L, smoothing 0.2: limit' >= 0.9 L.
        assert!((90..100).contains(&l), "{l}");
    }

    #[test]
    fn ttfb_inflation_above_tolerance_shrinks_the_limit() {
        let mut c = steady_ctl(100, B);
        for i in 0..20 {
            c.on_epoch(&ep(100), Micros(i));
        }
        let mut cur = 100;
        let mut e = ep(cur);
        e.ttfb_short = Some(250_000.0); // 5x the long-term value
        e.utilized = false;
        for i in 0..10 {
            e.limit_now = cur;
            let d = c.on_epoch(&e, Micros(1000 + i));
            if let LimitDecision::Set { limit, .. } = d {
                assert!(limit < cur);
                cur = limit;
            }
        }
        assert!(cur < 90, "{cur}");
        // Inflation below the tolerance (1.5x) does not shrink.
        let mut c = steady_ctl(100, B);
        for i in 0..20 {
            c.on_epoch(&ep(100), Micros(i));
        }
        let mut e = ep(100);
        e.ttfb_short = Some(75_000.0);
        e.utilized = false;
        assert_eq!(
            c.on_epoch(&e, Micros(99)),
            LimitDecision::Hold(Reason::Gradient)
        );
    }

    #[test]
    fn needs_eight_ttfb_samples() {
        let mut c = steady_ctl(100, B);
        let mut e = ep(100);
        e.ttfb_samples = 7;
        assert_eq!(
            c.on_epoch(&e, Micros(0)),
            LimitDecision::Hold(Reason::NoSamples)
        );
        e.ttfb_samples = 8;
        assert!(matches!(
            c.on_epoch(&e, Micros(1)),
            LimitDecision::Set { .. }
        ));
        e.ttfb_short = None;
        assert_eq!(
            c.on_epoch(&e, Micros(2)),
            LimitDecision::Hold(Reason::NoSamples)
        );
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
        assert_eq!(d, LimitDecision::Hold(Reason::Gradient));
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
    fn steady_does_not_grow_when_ttfb_is_inflated_over_the_reference() {
        let mut c = steady_ctl(100, B);
        // Unqueued: 40 ms.
        let mut e = ep(100);
        e.ttfb_short = Some(40_000.0);
        c.on_epoch(&e, Micros(0));
        // Now the median is at 2x: there is a queue.
        e.ttfb_short = Some(80_000.0);
        let mut cur = 100;
        for i in 1..30 {
            e.limit_now = cur;
            let d = c.on_epoch(&e, Micros(i * 1_000_000));
            if let LimitDecision::Set { limit, .. } = d {
                assert!(limit < cur, "grew at epoch {i}: {d:?}");
                cur = limit;
            }
        }
        assert!(cur < 100, "a standing queue shrinks the limit: {cur}");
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
    fn stale_min_rtt_halves_for_at_least_200ms_then_restores() {
        let mut c = steady_ctl(64, B);
        let mut e = ep(64);
        e.min_rtt_age = Micros(10_000_001);
        e.min_rtt = Some(Micros(30_000));
        let t0 = Micros(50_000_000);
        assert_eq!(
            c.on_epoch(&e, t0),
            LimitDecision::Set {
                limit: 32,
                reason: Reason::ProbeRtt
            }
        );
        assert!(c.in_probe_rtt());
        // Still halved before 200 ms are over, whatever the epoch says.
        e.limit_now = 32;
        e.backlogged_fraction = 0.0;
        assert_eq!(
            c.on_epoch(&e, Micros(t0.0 + 199_999)),
            LimitDecision::Hold(Reason::ProbeRtt)
        );
        assert_eq!(
            c.on_epoch(&e, Micros(t0.0 + 200_000)),
            LimitDecision::Set {
                limit: 64,
                reason: Reason::ProbeRttEnd
            }
        );
        assert!(!c.in_probe_rtt());
        // A long RTT stretches the hold.
        let mut c = steady_ctl(64, B);
        let mut e = ep(64);
        e.min_rtt_age = Micros(11_000_000);
        e.min_rtt = Some(Micros(500_000));
        c.on_epoch(&e, t0);
        e.limit_now = 32;
        assert_eq!(
            c.on_epoch(&e, Micros(t0.0 + 499_999)),
            LimitDecision::Hold(Reason::ProbeRtt)
        );
        assert!(matches!(
            c.on_epoch(&e, Micros(t0.0 + 500_000)),
            LimitDecision::Set { limit: 64, .. }
        ));
    }

    #[test]
    fn halving_respects_the_floor() {
        let b = KnobBounds { lo: 8, hi: 256 };
        let mut c = steady_ctl(10, b);
        let mut e = ep(10);
        e.min_rtt_age = Micros(20_000_000);
        assert_eq!(
            c.on_epoch(&e, Micros(0)),
            LimitDecision::Set {
                limit: 8,
                reason: Reason::ProbeRtt
            }
        );
    }

    #[test]
    fn starts_from_the_real_limit_after_an_aimd_cut() {
        let mut c = steady_ctl(100, B);
        let d = c.on_epoch(&ep(100), Micros(0));
        assert_eq!(set_of(d), 102);
        // AIMD halves the limiter; the controller continues from 51, not 102.
        let d = c.on_epoch(&ep(51), Micros(1));
        let l = set_of(d);
        assert!((51..=52).contains(&l), "{l}");
    }

    #[test]
    fn app_limited_epoch_holds_before_the_stale_rtt_rule() {
        let mut c = steady_ctl(64, B);
        let mut e = ep(64);
        e.backlogged_fraction = 0.49;
        e.min_rtt_age = Micros(99_000_000);
        assert_eq!(
            c.on_epoch(&e, Micros(0)),
            LimitDecision::Hold(Reason::AppLimited)
        );
        assert!(!c.in_probe_rtt());
    }

    #[test]
    fn stable_under_noise() {
        let mut rng = TuneRng::new(11);
        let mut c = steady_ctl(256, B);
        let mut cur = 256u32;
        for i in 0..1000u64 {
            let mut e = ep(cur);
            let noise = 1.0 + 0.1 * super::super::synth::gauss(&mut rng);
            e.ttfb_short = Some(50_000.0 * noise.max(0.05));
            if let LimitDecision::Set { limit, .. } = c.on_epoch(&e, Micros(i * 100_000)) {
                let ratio = (f64::from(limit) / f64::from(cur)).ln().abs();
                assert!(ratio < 1.05f64.ln(), "{cur} -> {limit}");
                cur = limit;
            }
        }
    }

    fn stale(mut e: LimitEpoch) -> LimitEpoch {
        e.min_rtt_age = Micros(20_000_000);
        e
    }

    #[test]
    fn probe_rtt_runs_at_most_once_per_max_age_even_if_the_age_stays_stale() {
        let mut c = steady_ctl(64, B);
        let mut cur = 64u32;
        let mut entries = 0;
        let mut below = 0;
        // 100 ms epochs for 30 s with a permanently stale floor.
        for i in 0..300u64 {
            let mut e = stale(ep(cur));
            e.ttfb_samples = 0;
            match c.on_epoch(&e, Micros(50_000_000 + i * 100_000)) {
                LimitDecision::Set { limit, reason } => {
                    if reason == Reason::ProbeRtt {
                        entries += 1;
                    }
                    cur = limit;
                }
                LimitDecision::Hold(_) => {}
            }
            if cur < 64 {
                below += 1;
            }
        }
        // 30 s at one probe per 10 s: at most 3 entries (the first at once),
        // each 200 ms, so at most ~6 epochs below the limit per probe.
        assert!(entries <= 3, "{entries} ProbeRtt entries");
        assert!(below <= 3 * 3, "{below} epochs below 64");
        assert_eq!(cur, 64);
    }

    #[test]
    fn stale_age_without_a_min_rtt_never_probes() {
        let mut c = steady_ctl(64, B);
        for i in 0..50u64 {
            let mut e = stale(ep(64));
            e.min_rtt = None;
            assert!(!matches!(
                c.on_epoch(&e, Micros(i * 1_000_000)),
                LimitDecision::Set {
                    reason: Reason::ProbeRtt,
                    ..
                }
            ));
            assert!(!c.in_probe_rtt());
        }
    }

    fn enter_probe_rtt(c: &mut LimitCtl, limit: u32, t0: Micros) {
        let d = c.on_epoch(&stale(ep(limit)), t0);
        assert_eq!(
            d,
            LimitDecision::Set {
                limit: limit / 2,
                reason: Reason::ProbeRtt
            }
        );
    }

    #[test]
    fn probe_rtt_end_keeps_an_aimd_cut_made_during_the_probe() {
        let mut c = steady_ctl(64, B);
        let t0 = Micros(50_000_000);
        enter_probe_rtt(&mut c, 64, t0);
        // AIMD cut the limiter to 8 while probing, and the epoch saw a throttle.
        let mut e = ep(8);
        e.throttled = true;
        let d = c.on_epoch(&e, Micros(t0.0 + 300_000));
        assert_eq!(d, LimitDecision::Hold(Reason::ProbeRttEnd));
        assert!(!c.in_probe_rtt());
        // Steady state continues from the real limit.
        let l = match c.on_epoch(&ep(8), Micros(t0.0 + 400_000)) {
            LimitDecision::Set { limit, .. } => limit,
            LimitDecision::Hold(_) => 8,
        };
        assert!((8..=9).contains(&l), "{l}");
    }

    #[test]
    fn probe_rtt_end_does_not_restore_over_a_throttled_epoch() {
        let mut c = steady_ctl(64, B);
        let t0 = Micros(50_000_000);
        enter_probe_rtt(&mut c, 64, t0);
        let mut e = ep(32);
        e.throttled = true;
        assert_eq!(
            c.on_epoch(&e, Micros(t0.0 + 300_000)),
            LimitDecision::Hold(Reason::ProbeRttEnd)
        );
    }

    #[test]
    fn probe_rtt_end_with_the_limit_already_restored_holds() {
        let mut c = steady_ctl(64, B);
        let t0 = Micros(50_000_000);
        enter_probe_rtt(&mut c, 64, t0);
        assert_eq!(
            c.on_epoch(&ep(64), Micros(t0.0 + 300_000)),
            LimitDecision::Hold(Reason::ProbeRttEnd)
        );
    }

    #[test]
    fn probe_rtt_during_startup_returns_to_startup() {
        let mut c = LimitCtl::new(4, B, LimitCfg::default());
        let t0 = Micros(50_000_000);
        // A stale floor on the very first epoch: halve (4 -> 2) ...
        assert_eq!(
            c.on_epoch(&stale(ep(4)), t0),
            LimitDecision::Set {
                limit: 2,
                reason: Reason::ProbeRtt
            }
        );
        // ... restore at the end ...
        assert_eq!(
            c.on_epoch(&ep(2), Micros(t0.0 + 300_000)),
            LimitDecision::Set {
                limit: 4,
                reason: Reason::ProbeRttEnd
            }
        );
        // ... and STARTUP is still running.
        assert!(c.in_startup());
        let mut e = ep(4);
        e.delivery_rate = Some(1e6);
        assert_eq!(set_of(c.on_epoch(&e, Micros(t0.0 + 400_000))), 8);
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
    fn no_growth_in_an_epoch_with_a_throttle() {
        let mut c = steady_ctl(100, B);
        let mut e = ep(100);
        e.throttled = true;
        // Flat TTFB, utilized, but throttled: no sqrt growth.
        match c.on_epoch(&e, Micros(0)) {
            LimitDecision::Hold(_) => {}
            LimitDecision::Set { limit, .. } => assert!(limit <= 100, "{limit}"),
        }
    }

    // ----- the min-RTT age contract -----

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

    #[test]
    fn floor_remeasurement_happens_after_ten_seconds_of_inflated_rtt() {
        use crate::stats::{OpKind, PriceClass};
        use crate::tune::estimate::Estimators;
        use crate::tune::observe::{Observation, Signal};
        let head = |issued: u64, ttfb: u64| Observation {
            issued_at: Micros(issued),
            at: Micros(issued + ttfb),
            op: OpKind::Info,
            class: PriceClass::Get,
            ok: true,
            signal: Signal::None,
            retry_after: None,
            ttfb: Some(Micros(ttfb)),
            bytes_in: 0,
            bytes_out: 0,
            in_flight_at_issue: 8,
            limit_at_issue: 8,
            waiter: true,
        };
        let mut est = Estimators::new(Micros(100_000));
        let mut floor = FloorClock::default();
        let mut c = steady_ctl(64, B);
        // One uncongested sample, then 15 s of queue-inflated ones.
        est.observe(&head(0, 20_000), false);
        floor.observe(Micros(20_000), Micros(20_000));
        let mut probed_at = None;
        for i in 1..150u64 {
            let t = i * 100_000;
            est.observe(&head(t, 80_000), false);
            floor.observe(Micros(80_000), Micros(t + 80_000));
            let now = Micros(t + 80_000);
            let snap = est.snapshot();
            // The windowed estimator forgets the old floor: its age never
            // exceeds its 10 s window, so it cannot drive ProbeRtt itself.
            assert!(snap.rtprop_age.unwrap() <= Micros(10_000_000));
            let mut e = ep(64);
            e.min_rtt = floor.min();
            e.min_rtt_age = floor.age(now);
            if let LimitDecision::Set {
                reason: Reason::ProbeRtt,
                ..
            } = c.on_epoch(&e, now)
            {
                probed_at = Some(now);
                break;
            }
        }
        let at = probed_at.expect("no floor re-measurement");
        assert!(at > Micros(10_020_000), "{at:?}");
        assert!(at < Micros(10_300_000), "{at:?}");
    }

    fn arb_epoch() -> impl Strategy<Value = LimitEpoch> {
        (
            0u32..600,
            any::<bool>(),
            0.0f64..1.0,
            proptest::option::of(1.0f64..1e7),
            0u32..50,
            proptest::option::of(0.0f64..1e10),
            proptest::option::of(0u64..1_000_000),
            0u64..30_000_000,
            any::<bool>(),
        )
            .prop_map(|(l, u, b, t, n, r, m, a, th)| LimitEpoch {
                limit_now: l,
                utilized: u,
                backlogged_fraction: b,
                ttfb_short: t,
                ttfb_samples: n,
                delivery_rate: r,
                min_rtt: m.map(Micros),
                min_rtt_age: Micros(a),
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
