//! Loop 1, the throttle governor (PLAN §4.9 loop 1): a token-bucket rate
//! that is unlimited until the first throttle, cut by `beta` at most once
//! per time epoch, and recovered along a CUBIC curve (botocore's adaptive
//! rate limiter is the model) with a seeded jitter on the curve.
//!
//! Pure state machine: time is an explicit [`Micros`], randomness an
//! explicit [`TuneRng`]. A timeout counts as a throttle; other errors and
//! mid-body failures never reach it.

use super::observe::Micros;
use super::rng::TuneRng;

/// Governor constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GovernorCfg {
    /// Multiplicative decrease factor.
    pub beta: f64,
    /// CUBIC scaling constant `c`.
    pub cubic_c: f64,
    /// Relative jitter on the recovery time `K`.
    pub jitter: f64,
    /// The rate (requests per second) never goes below this.
    pub min_rate: f64,
    /// A `Retry-After` never holds the endpoint longer than this. The
    /// engine's retry path already delays the failed request itself by the
    /// whole hint; the host-wide hold is only for an endpoint that keeps
    /// asking for silence, so it is short (review: one response with a
    /// 20 s hint used to stop every request to the host).
    pub max_hold: Micros,
    /// Distinct `Retry-After` reports within [`GovernorCfg::hold_window`]
    /// before the host is held at all.
    pub hold_reports: usize,
    /// The window in which [`GovernorCfg::hold_reports`] must arrive.
    pub hold_window: Micros,
}

impl Default for GovernorCfg {
    fn default() -> Self {
        GovernorCfg {
            beta: 0.7,
            cubic_c: 0.4,
            jitter: 0.10,
            min_rate: 0.5,
            max_hold: Micros(2_000_000),
            hold_reports: 3,
            hold_window: Micros(2_000_000),
        }
    }
}

/// What [`Governor::on_throttle`] did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GovDecision {
    /// The rate was cut.
    Cut {
        /// The rate in force before the cut (`None`: unlimited).
        from: Option<f64>,
        /// The rate after the cut.
        to: f64,
    },
    /// The throttle fell into the dedup window of the last cut.
    Deduped,
}

/// A read-only view of the governor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GovernorSnapshot {
    /// The rate right after the last cut (`None`: never throttled).
    pub rate: Option<f64>,
    /// The rate the recovery curve heads for.
    pub w_max: f64,
    /// Cuts so far.
    pub cuts: u32,
    /// When the last cut happened.
    pub last_cut: Option<Micros>,
}

/// The throttle governor.
#[derive(Debug, Clone)]
pub struct Governor {
    cfg: GovernorCfg,
    /// Rate right after the last cut.
    cut_rate: Option<f64>,
    w_max: f64,
    /// Seconds from the cut to `w_max` on the cubic curve (jittered).
    k: f64,
    /// Unjittered `K0`: the cubic's own time to climb from the cut rate.
    k0: f64,
    /// `1 + jitter`: stretches the time axis of the curve, so that the
    /// curve starts exactly at the cut rate and reaches `w_max` at `k`.
    stretch: f64,
    cuts: u32,
    last_cut: Option<Micros>,
    hold_until: Option<Micros>,
    /// Times of the recent `Retry-After` reports.
    ra_reports: std::collections::VecDeque<Micros>,
}

impl Governor {
    /// A governor that has not seen a throttle: unlimited.
    pub fn new(cfg: GovernorCfg) -> Self {
        Governor {
            cfg,
            cut_rate: None,
            w_max: 0.0,
            k: 0.0,
            k0: 0.0,
            stretch: 1.0,
            cuts: 0,
            last_cut: None,
            hold_until: None,
            ra_reports: std::collections::VecDeque::new(),
        }
    }

    /// A throttle (or timeout) completed at `now`. `epoch_len` is the time
    /// epoch (`max(2 x min RTT, 100 ms)`), `measured_rate` the requests per
    /// second issued over the last time epoch. A `Retry-After` extends the
    /// hold even when the cut itself is deduplicated.
    pub fn on_throttle(
        &mut self,
        now: Micros,
        epoch_len: Micros,
        measured_rate: f64,
        retry_after: Option<Micros>,
        rng: &mut TuneRng,
    ) -> GovDecision {
        if let Some(ra) = retry_after {
            self.ra_reports.push_back(now);
            while self
                .ra_reports
                .front()
                .is_some_and(|t| now.saturating_sub(*t) > self.cfg.hold_window)
            {
                self.ra_reports.pop_front();
            }
            // One response is the retry layer's business (it waits for the
            // hint itself); only a cluster stops the host.
            if self.ra_reports.len() >= self.cfg.hold_reports {
                let until = now.saturating_add(ra.min(self.cfg.max_hold));
                self.hold_until = Some(self.hold_until.map_or(until, |h| h.max(until)));
            }
        }
        if let Some(last) = self.last_cut
            && now.saturating_sub(last) < epoch_len
        {
            return GovDecision::Deduped;
        }
        let measured = if measured_rate.is_finite() && measured_rate > 0.0 {
            measured_rate
        } else {
            0.0
        };
        let from = self.rate_at(now, measured);
        // The rate the throttle happened at: what is really being issued,
        // never more than the curve allows (botocore: min(measured, fill
        // rate)). The curve alone may sit far above the issue rate.
        let w_max = match from {
            None => measured.max(self.cfg.min_rate),
            Some(cur) if measured > 0.0 => cur.min(measured).max(self.cfg.min_rate),
            Some(cur) => cur.max(self.cfg.min_rate),
        };
        let to = (self.cfg.beta * w_max).max(self.cfg.min_rate);
        // CUBIC: the curve passes through (K, w_max); K is the time the
        // cubic needs to climb from the cut rate back to w_max, jittered so
        // that workers sharing a prefix do not recover in step. The jitter
        // stretches the time axis rather than K inside the cubic, so the
        // curve still starts at the reported cut rate.
        let climb = (w_max - to).max(0.0);
        self.k0 = (climb / self.cfg.cubic_c).cbrt();
        self.stretch = 1.0 + rng.jitter(self.cfg.jitter);
        self.k = self.k0 * self.stretch;
        self.w_max = w_max;
        self.cut_rate = Some(to);
        self.last_cut = Some(now);
        self.cuts = self.cuts.saturating_add(1);
        GovDecision::Cut { from, to }
    }

    /// The rate limit at `now`: `None` (unlimited) until the first throttle;
    /// afterwards the CUBIC curve, capped at twice `measured_rate` (when
    /// positive: a limit far above what is being issued does nothing) but
    /// never below the rate of the last cut.
    pub fn rate_at(&self, now: Micros, measured_rate: f64) -> Option<f64> {
        let cut = self.cut_rate?;
        let last = self.last_cut?;
        let t = now.saturating_sub(last).as_secs_f64();
        let mut r = self.cfg.cubic_c * (t / self.stretch - self.k0).powi(3) + self.w_max;
        if measured_rate.is_finite() && measured_rate > 0.0 {
            r = r.min(2.0 * measured_rate);
        }
        Some(r.max(cut))
    }

    /// Until when a `Retry-After` asks for silence.
    pub fn hold_until(&self) -> Option<Micros> {
        self.hold_until
    }

    /// The recovery time `K` of the last cut, in seconds.
    pub fn recovery_secs(&self) -> f64 {
        self.k
    }

    /// A snapshot for `stats()`.
    pub fn snapshot(&self) -> GovernorSnapshot {
        GovernorSnapshot {
            rate: self.cut_rate,
            w_max: self.w_max,
            cuts: self.cuts,
            last_cut: self.last_cut,
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proptest_cases;

    const EPOCH: Micros = Micros(100_000);

    fn gov() -> Governor {
        Governor::new(GovernorCfg::default())
    }

    fn secs(s: f64) -> Micros {
        Micros((s * 1e6) as u64)
    }

    #[test]
    fn unlimited_until_first_throttle() {
        let g = gov();
        assert_eq!(g.rate_at(Micros(0), 100.0), None);
        assert_eq!(g.rate_at(secs(1000.0), 0.0), None);
        assert_eq!(g.hold_until(), None);
        assert_eq!(g.snapshot().cuts, 0);
    }

    #[test]
    fn first_throttle_cuts_to_70_percent_of_measured_rate() {
        let mut g = gov();
        let mut rng = TuneRng::new(1);
        let d = g.on_throttle(secs(5.0), EPOCH, 200.0, None, &mut rng);
        match d {
            GovDecision::Cut { from, to } => {
                assert_eq!(from, None);
                assert!((to - 140.0).abs() < 1e-9, "{to}");
            }
            other => panic!("{other:?}"),
        }
        let s = g.snapshot();
        assert_eq!(s.cuts, 1);
        assert_eq!(s.last_cut, Some(secs(5.0)));
        assert!((s.w_max - 200.0).abs() < 1e-9);
        assert!(g.rate_at(secs(5.0), 200.0).unwrap() >= 140.0);
    }

    #[test]
    fn second_cut_starts_from_the_current_rate() {
        let mut g = gov();
        let mut rng = TuneRng::new(2);
        g.on_throttle(Micros(0), EPOCH, 100.0, None, &mut rng);
        let now = secs(30.0);
        // A measured rate far above the curve: the current rate is the
        // lower of the two and so the curve itself.
        let cur = g.rate_at(now, 1e9).unwrap();
        match g.on_throttle(now, EPOCH, 1e9, None, &mut rng) {
            GovDecision::Cut { from, to } => {
                assert_eq!(from, Some(cur));
                assert!((to - (0.7 * cur).max(0.5)).abs() < 1e-9);
                assert!((g.snapshot().w_max - cur).abs() < 1e-9);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn later_cut_lands_below_the_measured_rate() {
        let mut g = gov();
        let mut rng = TuneRng::new(9);
        g.on_throttle(Micros(0), EPOCH, 100.0, None, &mut rng);
        // Long after: the curve is capped at 2 x measured = 200, but only
        // 100 requests per second are really being issued.
        let late = secs(600.0);
        assert!((g.rate_at(late, 100.0).unwrap() - 200.0).abs() < 1e-9);
        match g.on_throttle(late, EPOCH, 100.0, None, &mut rng) {
            GovDecision::Cut { to, .. } => {
                assert!((to - 70.0).abs() < 1e-9, "{to}");
                assert!(to < 100.0);
            }
            other => panic!("{other:?}"),
        }
        assert!((g.snapshot().w_max - 100.0).abs() < 1e-9);
        // A second throttle one epoch later keeps cutting below measured.
        match g.on_throttle(Micros(late.0 + EPOCH.0), EPOCH, 100.0, None, &mut rng) {
            GovDecision::Cut { to, .. } => assert!(to < 70.0 + 1e-9, "{to}"),
            other => panic!("{other:?}"),
        }
        // Unknown measured rate (0): the current rate decides, as before.
        let mut g = gov();
        g.on_throttle(Micros(0), EPOCH, 100.0, None, &mut rng);
        let cur = g.rate_at(late, 0.0).unwrap();
        match g.on_throttle(late, EPOCH, 0.0, None, &mut rng) {
            GovDecision::Cut { to, .. } => assert!((to - 0.7 * cur).abs() < 1e-6),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rate_right_after_a_cut_is_the_reported_rate_for_every_seed() {
        for seed in 0..200u64 {
            let mut g = gov();
            let mut rng = TuneRng::new(seed);
            let at = secs(3.0);
            let GovDecision::Cut { to, .. } = g.on_throttle(at, EPOCH, 200.0, None, &mut rng)
            else {
                panic!("no cut");
            };
            let r = g.rate_at(at, 200.0).unwrap();
            assert!((r - to).abs() < 1e-9, "seed {seed}: {r} vs {to}");
            // And the curve still reaches w_max at K.
            let k = g.recovery_secs();
            let at_k = g.rate_at(Micros(at.0 + (k * 1e6) as u64), 1e9).unwrap();
            assert!((at_k - 200.0).abs() / 200.0 < 0.01, "seed {seed}: {at_k}");
        }
    }

    #[test]
    fn retry_after_hold_is_capped() {
        let mut g = gov();
        let mut rng = TuneRng::new(10);
        let hour = Micros(3_600_000_000);
        let cap = GovernorCfg::default().max_hold;
        assert_eq!(cap, Micros(2_000_000));
        g.on_throttle(Micros(1_000), EPOCH, 100.0, Some(hour), &mut rng);
        g.on_throttle(Micros(1_500), EPOCH, 100.0, Some(hour), &mut rng);
        assert_eq!(g.hold_until(), None, "two reports are not a cluster");
        g.on_throttle(Micros(2_000), EPOCH, 100.0, Some(hour), &mut rng);
        assert_eq!(g.hold_until(), Some(Micros(2_000 + cap.0)));
        // Also when deduped.
        g.on_throttle(Micros(2_500), EPOCH, 100.0, Some(hour), &mut rng);
        assert_eq!(g.hold_until(), Some(Micros(2_500 + cap.0)));
    }

    #[test]
    fn one_retry_after_does_not_hold_the_host() {
        let mut g = gov();
        let mut rng = TuneRng::new(10);
        g.on_throttle(
            Micros(1_000),
            EPOCH,
            100.0,
            Some(Micros(15_000_000)),
            &mut rng,
        );
        assert_eq!(g.hold_until(), None);
        // Reports further apart than the window never add up.
        for i in 1..10u64 {
            g.on_throttle(
                Micros(i * 3_000_000),
                EPOCH,
                100.0,
                Some(Micros(15_000_000)),
                &mut rng,
            );
        }
        assert_eq!(g.hold_until(), None);
    }

    #[test]
    fn burst_of_503s_counts_once() {
        let mut g = gov();
        let mut rng = TuneRng::new(3);
        let first = g.on_throttle(Micros(1_000_000), EPOCH, 100.0, None, &mut rng);
        assert!(matches!(first, GovDecision::Cut { .. }));
        for i in 1..50 {
            let d = g.on_throttle(Micros(1_000_000 + i * 1_000), EPOCH, 100.0, None, &mut rng);
            assert_eq!(d, GovDecision::Deduped);
        }
        assert_eq!(g.snapshot().cuts, 1);
        // Exactly one epoch later a new cut is allowed again.
        let d = g.on_throttle(Micros(1_000_000 + 100_000), EPOCH, 100.0, None, &mut rng);
        assert!(matches!(d, GovDecision::Cut { .. }));
        assert_eq!(g.snapshot().cuts, 2);
    }

    #[test]
    fn recovery_follows_cubic_towards_w_max() {
        let mut g = gov();
        let mut rng = TuneRng::new(4);
        g.on_throttle(Micros(0), EPOCH, 400.0, None, &mut rng);
        let k = g.recovery_secs();
        assert!(k > 0.0);
        let mut prev = 0.0;
        let big = 1e9; // measured rate high enough not to cap
        for i in 0..=((k * 4.0 * 10.0) as u64 + 10) {
            let r = g.rate_at(Micros(i * 100_000), big).unwrap();
            assert!(r >= prev - 1e-9, "not monotone at {i}: {r} < {prev}");
            prev = r;
        }
        let at_k = g.rate_at(secs(k), big).unwrap();
        assert!((at_k - 400.0).abs() / 400.0 < 0.01, "{at_k}");
        // And it keeps growing beyond w_max (probing for the new limit).
        assert!(g.rate_at(secs(k + 5.0), big).unwrap() > 400.0);
    }

    #[test]
    fn recovery_jitter_is_seeded() {
        let k_of = |seed: u64| {
            let mut g = gov();
            let mut rng = TuneRng::new(seed);
            g.on_throttle(Micros(0), EPOCH, 400.0, None, &mut rng);
            g.recovery_secs()
        };
        assert_eq!(k_of(7), k_of(7));
        assert_ne!(k_of(7), k_of(8));
        // Within +-10% of the unjittered K.
        let k0 = (400.0f64 * 0.3 / 0.4).cbrt();
        for seed in 0..64 {
            let k = k_of(seed);
            assert!((k / k0 - 1.0).abs() <= 0.1 + 1e-9, "{k} vs {k0}");
        }
    }

    #[test]
    fn retry_after_extends_hold_even_when_deduped() {
        let mut g = gov();
        let mut rng = TuneRng::new(5);
        g.on_throttle(Micros(0), EPOCH, 100.0, Some(Micros(500_000)), &mut rng);
        g.on_throttle(Micros(5_000), EPOCH, 100.0, Some(Micros(500_000)), &mut rng);
        g.on_throttle(Micros(8_000), EPOCH, 100.0, Some(Micros(500_000)), &mut rng);
        assert_eq!(g.hold_until(), Some(Micros(508_000)));
        let d = g.on_throttle(
            Micros(10_000),
            EPOCH,
            100.0,
            Some(Micros(1_500_000)),
            &mut rng,
        );
        assert_eq!(d, GovDecision::Deduped);
        assert_eq!(g.hold_until(), Some(Micros(1_510_000)));
        // A shorter Retry-After never shortens the hold.
        g.on_throttle(Micros(20_000), EPOCH, 100.0, Some(Micros(10)), &mut rng);
        assert_eq!(g.hold_until(), Some(Micros(1_510_000)));
    }

    #[test]
    fn rate_capped_at_twice_measured() {
        let mut g = gov();
        let mut rng = TuneRng::new(6);
        g.on_throttle(Micros(0), EPOCH, 100.0, None, &mut rng);
        let late = secs(600.0);
        assert!(g.rate_at(late, 1e9).unwrap() > 1000.0);
        assert!((g.rate_at(late, 100.0).unwrap() - 200.0).abs() < 1e-9);
        // A zero measured rate means "unknown": no cap.
        assert!(g.rate_at(late, 0.0).unwrap() > 1000.0);
    }

    #[test]
    fn rate_never_below_min_rate() {
        let mut g = gov();
        let mut rng = TuneRng::new(7);
        let mut t = 0u64;
        for _ in 0..40 {
            t += EPOCH.0;
            g.on_throttle(Micros(t), EPOCH, 0.0, None, &mut rng);
            assert!(g.rate_at(Micros(t), 0.0).unwrap() >= 0.5);
            assert!(g.rate_at(Micros(t), 0.001).unwrap() >= 0.5);
        }
        assert_eq!(g.snapshot().rate, Some(0.5));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(proptest_cases(256)))]

        #[test]
        fn throttles_always_cut_at_most_once_per_time_epoch(
            seed in any::<u64>(),
            epoch_us in 1_000u64..2_000_000,
            gaps in proptest::collection::vec(0u64..3_000_000, 1..60),
            measured in 0.0f64..5_000.0,
        ) {
            let mut g = gov();
            let mut rng = TuneRng::new(seed);
            let epoch = Micros(epoch_us);
            let mut now = 0u64;
            let mut cut_times: Vec<u64> = Vec::new();
            for gap in gaps {
                now += gap;
                let before = g.rate_at(Micros(now), measured);
                let last = g.snapshot().last_cut;
                let inside = last.is_some_and(|l| Micros(now).saturating_sub(l) < epoch);
                match g.on_throttle(Micros(now), epoch, measured, None, &mut rng) {
                    GovDecision::Deduped => prop_assert!(inside),
                    GovDecision::Cut { from, to } => {
                        prop_assert!(!inside);
                        prop_assert_eq!(from, before);
                        prop_assert!(to >= 0.5);
                        if let Some(f) = from {
                            prop_assert!(to < f || (to - 0.5).abs() < 1e-12);
                        }
                        cut_times.push(now);
                    }
                }
            }
            for w in cut_times.windows(2) {
                prop_assert!(w[1] - w[0] >= epoch_us);
            }
        }

        #[test]
        fn rate_is_floored_and_monotone_between_cuts(
            seed in any::<u64>(),
            measured in 1.0f64..5_000.0,
            ts in proptest::collection::vec(0u64..120_000_000, 2..20),
        ) {
            let mut g = gov();
            let mut rng = TuneRng::new(seed);
            g.on_throttle(Micros(0), EPOCH, measured, None, &mut rng);
            let mut ts = ts;
            ts.sort_unstable();
            let mut prev = 0.0;
            for t in ts {
                let r = g.rate_at(Micros(t), measured).unwrap();
                prop_assert!(r >= 0.5 && r >= g.snapshot().rate.unwrap());
                prop_assert!(r >= prev - 1e-9);
                prev = r;
            }
        }
    }
}
