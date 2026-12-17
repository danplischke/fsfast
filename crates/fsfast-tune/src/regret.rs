//! The regret guard (PLAN §4.9 safety rule 7, decision D-9): every so often
//! the tuner compares its tuned configuration with the defaults in a
//! Tuned, Control, Tuned round of short sub-epochs. Three failed rounds in
//! a row revert to the defaults for the rest of the session. Rounds are
//! rare enough that control time stays near 2% of wall time. Pure.

use super::observe::Micros;
use super::rng::TuneRng;
use super::sched::seeded_phase;

/// A round starts at least this long after the previous one ended ...
pub const ROUND_EVERY: Micros = Micros(300_000_000);
/// ... or after this many requests ...
pub const ROUND_REQUESTS: u64 = 1_000;
/// ... provided it is at least this many round lengths after it ended.
pub const ROUND_SPACING: u64 = 50;
/// A sub-epoch lasts at least this many time epochs ...
pub const SUB_EPOCH_EPOCHS: u64 = 4;
/// ... and until this many backlogged samples arrived ...
pub const SUB_EPOCH_SAMPLES: u32 = 8;
/// ... but never longer than this.
pub const SUB_EPOCH_MAX: Micros = Micros(2_000_000);
/// The longest a sub-epoch may be stretched for slow requests.
pub const SUB_EPOCH_STRETCH_MAX: Micros = Micros(60_000_000);

/// The cap of a sub-epoch for requests of `request_dur` at `limit` in
/// flight: the time to complete [`SUB_EPOCH_SAMPLES`] requests issued inside
/// it (1.5 x the expected, plus a ramp-up), within [`SUB_EPOCH_MAX`] and
/// [`SUB_EPOCH_STRETCH_MAX`].
pub fn sub_epoch_cap(request_dur: Micros, limit: u32) -> Micros {
    let l = f64::from(limit.max(1));
    // One extra duration: the requests issued while a switch to a larger
    // limit ramps up are tagged app-limited and do not count.
    let want = request_dur.0 as f64 * (2.0 + f64::from(SUB_EPOCH_SAMPLES) / l) * 1.5;
    Micros((want as u64).clamp(SUB_EPOCH_MAX.0, SUB_EPOCH_STRETCH_MAX.0))
}

/// Failed rounds in a row that revert.
pub const FAILS_TO_REVERT: u8 = 3;

/// Which configuration a sub-epoch runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Config {
    /// The tuned values.
    Tuned,
    /// The defaults.
    Defaults,
}

/// The outcome of one round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoundVerdict {
    /// The tuned configuration is not worse than the defaults.
    Pass,
    /// It is: `ln(C_tuned / C_control)` exceeded the deadband.
    Fail {
        /// `ln(C_tuned / C_control)`.
        log_ratio: f64,
    },
    /// A sub-epoch had no usable cost (app-limited, too few samples).
    Inconclusive,
}

/// What to do after a sub-epoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RegretStep {
    /// Run the next sub-epoch with this configuration.
    Apply(Config),
    /// The round is over (the tuned configuration is in force again).
    Verdict(RoundVerdict),
    /// The third failed round in a row: use the defaults for the session.
    Revert,
}

#[derive(Debug, Clone, Copy)]
struct Round {
    started: Micros,
    stage: u8,
    tuned1: f64,
    control: f64,
}

/// The guard.
#[derive(Debug, Clone)]
pub struct RegretGuard {
    deadband: f64,
    #[cfg(test)]
    first_due: Micros,
    next_due: Micros,
    last_end: Micros,
    last_len: Micros,
    round: Option<Round>,
    fails: u8,
    reverted: bool,
}

impl RegretGuard {
    /// A guard; the first round is due at a seeded point in the first five
    /// minutes (so tuners that start together do not take their control
    /// samples together).
    pub fn new(deadband: f64, rng: &mut TuneRng) -> Self {
        let first = Micros(seeded_phase(rng, ROUND_EVERY.0));
        RegretGuard {
            deadband,
            #[cfg(test)]
            first_due: first,
            next_due: first,
            last_end: Micros::ZERO,
            last_len: Micros::ZERO,
            round: None,
            fails: 0,
            reverted: false,
        }
    }

    /// When the first round is due by time alone.
    #[cfg(test)]
    pub fn first_due(&self) -> Micros {
        self.first_due
    }

    /// Whether a round should start now: five minutes since the last one
    /// ended, or [`ROUND_REQUESTS`] requests and at least
    /// [`ROUND_SPACING`] round lengths since. Never while a round runs,
    /// after the revert, or when the tuned configuration equals the
    /// defaults.
    pub fn due(&self, now: Micros, requests_since_last: u64, tuned_equals_defaults: bool) -> bool {
        if tuned_equals_defaults || self.reverted || self.round.is_some() {
            return false;
        }
        if now >= self.next_due {
            return true;
        }
        let spaced =
            now.saturating_sub(self.last_end).0 >= self.last_len.0.saturating_mul(ROUND_SPACING);
        requests_since_last >= ROUND_REQUESTS && spaced
    }

    /// Begin a round: its first sub-epoch is the tuned configuration, which
    /// is already in force.
    pub fn start(&mut self, now: Micros) {
        self.round = Some(Round {
            started: now,
            stage: 0,
            tuned1: 0.0,
            control: 0.0,
        });
    }

    /// Whether a round is running.
    #[cfg(test)]
    pub fn in_round(&self) -> bool {
        self.round.is_some()
    }

    /// The configuration of the running sub-epoch (`Tuned` outside rounds).
    #[cfg(test)]
    pub fn config(&self) -> Config {
        match self.round {
            Some(Round { stage: 1, .. }) => Config::Defaults,
            _ => Config::Tuned,
        }
    }

    /// The running sub-epoch's index in the round (0, 1 or 2).
    pub fn stage(&self) -> Option<usize> {
        self.round.map(|r| usize::from(r.stage))
    }

    /// Whether the running sub-epoch is over: `elapsed` since it started,
    /// the time epoch length and the backlogged samples seen. It ends after
    /// max(4 time epochs, the time to see 8 backlogged samples), but no
    /// later than 2 s.
    #[cfg(test)]
    pub fn sub_epoch_done(&self, elapsed: Micros, epoch_len: Micros, backlogged: u32) -> bool {
        self.sub_epoch_done_within(elapsed, epoch_len, backlogged, SUB_EPOCH_MAX)
    }

    /// [`Self::sub_epoch_done`] with a cap of `max` instead of 2 s: a limit
    /// of L with requests of D seconds completes only about L x (T - D) / D
    /// samples in T seconds, so a fixed 2 s cap never judges a low limit
    /// with requests of a second or more (review S10).
    pub fn sub_epoch_done_within(
        &self,
        elapsed: Micros,
        epoch_len: Micros,
        backlogged: u32,
        max: Micros,
    ) -> bool {
        if elapsed >= max.max(SUB_EPOCH_MAX) {
            return true;
        }
        elapsed.0 >= epoch_len.0.saturating_mul(SUB_EPOCH_EPOCHS) && backlogged >= SUB_EPOCH_SAMPLES
    }

    /// Feed the cost of the sub-epoch that just ended (`None`: no usable
    /// samples).
    pub fn on_sub_epoch(&mut self, cost: Option<f64>) -> RegretStep {
        let Some(mut r) = self.round else {
            return RegretStep::Verdict(RoundVerdict::Inconclusive);
        };
        let cost = cost.filter(|c| c.is_finite() && *c > 0.0);
        let Some(c) = cost else {
            return RegretStep::Verdict(RoundVerdict::Inconclusive);
        };
        match r.stage {
            0 => {
                r.tuned1 = c;
                r.stage = 1;
                self.round = Some(r);
                RegretStep::Apply(Config::Defaults)
            }
            1 => {
                r.control = c;
                r.stage = 2;
                self.round = Some(r);
                RegretStep::Apply(Config::Tuned)
            }
            _ => {
                let tuned = (r.tuned1 + c) / 2.0;
                let lr = (tuned / r.control).ln();
                // The two tuned sub-epochs ran the same configuration: their
                // difference is a free measure of this round's noise. A fail
                // needs the excess over the deadband plus that noise, so a
                // noisy endpoint (an 8-sample sub-epoch is far noisier than
                // the sweep's whole-run sigma) does not read three noisy
                // rounds in a row as a regression (review S6).
                let noise = (c / r.tuned1).ln().abs();
                if lr > self.deadband + 3.0 * noise {
                    self.fails += 1;
                    if self.fails >= FAILS_TO_REVERT {
                        self.reverted = true;
                        return RegretStep::Revert;
                    }
                    RegretStep::Verdict(RoundVerdict::Fail { log_ratio: lr })
                } else {
                    self.fails = 0;
                    RegretStep::Verdict(RoundVerdict::Pass)
                }
            }
        }
    }

    /// The round ended (after a `Verdict` or `Revert`) at `now`.
    pub fn round_finished(&mut self, now: Micros) {
        if let Some(r) = self.round.take() {
            self.last_len = now.saturating_sub(r.started);
            self.last_end = now;
            self.next_due = now.saturating_add(ROUND_EVERY);
        }
    }

    /// Failed rounds in a row.
    #[cfg(test)]
    pub fn fails(&self) -> u8 {
        self.fails
    }

    /// Whether the guard reverted for the session.
    #[cfg(test)]
    pub fn reverted(&self) -> bool {
        self.reverted
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const DB: f64 = 0.048_790_164_169_432_01;
    const MIN: u64 = 60_000_000;

    fn guard() -> RegretGuard {
        RegretGuard::new(DB, &mut TuneRng::new(1))
    }

    /// Run one round with the given costs.
    fn run_round(g: &mut RegretGuard, t: u64, costs: [Option<f64>; 3]) -> Vec<RegretStep> {
        g.start(Micros(t));
        let mut steps = Vec::new();
        for c in costs {
            let s = g.on_sub_epoch(c);
            steps.push(s);
            if !matches!(s, RegretStep::Apply(_)) {
                break;
            }
        }
        g.round_finished(Micros(t + 3_000_000));
        steps
    }

    #[test]
    fn not_due_when_tuned_equals_defaults() {
        let g = guard();
        assert!(!g.due(Micros(100 * MIN), 1_000_000, true));
        assert!(g.due(Micros(100 * MIN), 0, false));
    }

    #[test]
    fn due_after_five_minutes_or_1000_requests() {
        let mut g = guard();
        // Before the seeded first time, requests alone trigger it (the
        // spacing rule is vacuous before any round).
        assert!(!g.due(Micros(0), 999, false) || g.first_due() == Micros(0));
        assert!(g.due(Micros(1), 1000, false));
        // After a round of 3 s: not due 4 minutes later with few
        // requests; due at five minutes; 1000 requests need 50 x 3 s = 150 s.
        let t0 = 10 * MIN;
        g.start(Micros(t0));
        g.round_finished(Micros(t0 + 3_000_000));
        let end = t0 + 3_000_000;
        assert!(!g.due(Micros(end + 4 * MIN), 10, false));
        assert!(g.due(Micros(end + 5 * MIN), 10, false));
        assert!(
            !g.due(Micros(end + 100_000_000), 5000, false),
            "too soon after a round"
        );
        assert!(g.due(Micros(end + 150_000_000), 1000, false));
        assert!(!g.due(Micros(end + 150_000_000), 999, false));
    }

    #[test]
    fn first_round_phase_is_seeded() {
        let first = |seed: u64| RegretGuard::new(DB, &mut TuneRng::new(seed)).first_due();
        assert_eq!(first(5), first(5));
        let set: std::collections::BTreeSet<Micros> = (0..32).map(first).collect();
        assert!(set.len() > 16);
        assert!(set.iter().all(|m| m.0 < 5 * MIN));
        let g = RegretGuard::new(DB, &mut TuneRng::new(5));
        let f = g.first_due();
        assert!(!g.due(Micros(f.0.saturating_sub(1)), 0, false) || f.0 == 0);
        assert!(g.due(f, 0, false));
    }

    #[test]
    fn round_is_tuned_control_tuned() {
        let mut g = guard();
        g.start(Micros(0));
        assert_eq!(g.config(), Config::Tuned);
        assert_eq!(g.stage(), Some(0));
        assert_eq!(
            g.on_sub_epoch(Some(1.0)),
            RegretStep::Apply(Config::Defaults)
        );
        assert_eq!(g.config(), Config::Defaults);
        assert_eq!(g.on_sub_epoch(Some(1.0)), RegretStep::Apply(Config::Tuned));
        assert_eq!(g.config(), Config::Tuned);
        assert_eq!(
            g.on_sub_epoch(Some(1.0)),
            RegretStep::Verdict(RoundVerdict::Pass)
        );
        g.round_finished(Micros(5));
        assert!(!g.in_round());
    }

    #[test]
    fn a_round_fails_only_beyond_the_deadband() {
        let mut g = guard();
        // Tuned 4% worse: inside the deadband.
        let s = run_round(&mut g, 0, [Some(1.04), Some(1.0), Some(1.04)]);
        assert_eq!(s[2], RegretStep::Verdict(RoundVerdict::Pass));
        // Tuned 6% worse: fail, with the log ratio.
        let s = run_round(&mut g, 0, [Some(1.06), Some(1.0), Some(1.06)]);
        match s[2] {
            RegretStep::Verdict(RoundVerdict::Fail { log_ratio }) => {
                assert!((log_ratio - 1.06f64.ln()).abs() < 1e-12);
            }
            other => panic!("{other:?}"),
        }
        // The mean of the two tuned sub-epochs counts (here 20% worse,
        // and the two agree).
        let mut g = guard();
        let s = run_round(&mut g, 0, [Some(1.18), Some(1.0), Some(1.22)]);
        assert!(matches!(
            s[2],
            RegretStep::Verdict(RoundVerdict::Fail { .. })
        ));
        // Two tuned sub-epochs that disagree by 20% say the round is noise:
        // the excess of their mean over the control must clear the
        // deadband plus three times that disagreement.
        let mut g = guard();
        let s = run_round(&mut g, 0, [Some(1.0), Some(1.0), Some(1.2)]);
        assert_eq!(s[2], RegretStep::Verdict(RoundVerdict::Pass));
    }

    #[test]
    fn three_failed_rounds_in_a_row_revert() {
        let mut g = guard();
        let bad = [Some(2.0), Some(1.0), Some(2.0)];
        assert!(matches!(
            run_round(&mut g, 0, bad)[2],
            RegretStep::Verdict(RoundVerdict::Fail { .. })
        ));
        assert!(matches!(
            run_round(&mut g, 0, bad)[2],
            RegretStep::Verdict(RoundVerdict::Fail { .. })
        ));
        assert_eq!(run_round(&mut g, 0, bad)[2], RegretStep::Revert);
        assert!(g.reverted());
        // Permanent: never due again.
        assert!(!g.due(Micros(u64::MAX / 2), u64::MAX, false));
    }

    #[test]
    fn a_pass_resets_the_streak() {
        let mut g = guard();
        let bad = [Some(2.0), Some(1.0), Some(2.0)];
        let good = [Some(1.0), Some(1.0), Some(1.0)];
        run_round(&mut g, 0, bad);
        run_round(&mut g, 0, bad);
        assert_eq!(
            run_round(&mut g, 0, good)[2],
            RegretStep::Verdict(RoundVerdict::Pass)
        );
        assert_eq!(g.fails(), 0);
        run_round(&mut g, 0, bad);
        run_round(&mut g, 0, bad);
        assert!(!g.reverted());
        assert_eq!(run_round(&mut g, 0, bad)[2], RegretStep::Revert);
    }

    #[test]
    fn inconclusive_round_keeps_the_streak() {
        let mut g = guard();
        let bad = [Some(2.0), Some(1.0), Some(2.0)];
        run_round(&mut g, 0, bad);
        run_round(&mut g, 0, bad);
        assert_eq!(g.fails(), 2);
        // No cost in any of the three sub-epochs.
        for stage in 0..3 {
            let mut costs = [Some(2.0), Some(1.0), Some(2.0)];
            costs[stage] = None;
            let s = run_round(&mut g, 0, costs);
            assert_eq!(
                *s.last().unwrap(),
                RegretStep::Verdict(RoundVerdict::Inconclusive),
                "stage {stage}"
            );
            assert_eq!(g.fails(), 2, "streak unchanged");
            assert!(!g.reverted());
        }
        // The next real failure still reverts.
        assert_eq!(run_round(&mut g, 0, bad)[2], RegretStep::Revert);
    }

    #[test]
    fn sub_epoch_length_rule() {
        let g = guard();
        let e = Micros(100_000);
        // 4 epochs and 8 samples.
        assert!(!g.sub_epoch_done(Micros(399_999), e, 100));
        assert!(!g.sub_epoch_done(Micros(400_000), e, 7));
        assert!(g.sub_epoch_done(Micros(400_000), e, 8));
        // Capped at 2 s whatever the samples.
        assert!(g.sub_epoch_done(Micros(2_000_000), e, 0));
        // Long epochs: 4 x 1 s is above the cap.
        assert!(g.sub_epoch_done(Micros(2_000_000), Micros(1_000_000), 0));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(64)))]

        #[test]
        fn control_time_stays_under_two_percent(
            seed in any::<u64>(),
            rate in 0.5f64..5000.0,
            epoch_ms in 100u64..1500,
        ) {
            let mut g = RegretGuard::new(DB, &mut TuneRng::new(seed));
            let epoch = Micros(epoch_ms * 1000);
            let step = 10_000u64; // 10 ms
            let horizon = 4 * 3600 * 1_000_000u64;
            let mut now = 0u64;
            let mut requests = 0.0f64;
            let mut round_time = 0u64;
            let mut sub_start = 0u64;
            let mut round_start = 0u64;
            let mut rounds = 0;
            while now < horizon {
                now += step;
                requests += rate * step as f64 / 1e6;
                if !g.in_round() {
                    if g.due(Micros(now), requests as u64, false) {
                        g.start(Micros(now));
                        round_start = now;
                        sub_start = now;
                    }
                    continue;
                }
                let elapsed = Micros(now - sub_start);
                let backlogged = (rate * elapsed.as_secs_f64()) as u32;
                if !g.sub_epoch_done(elapsed, epoch, backlogged) {
                    continue;
                }
                sub_start = now;
                match g.on_sub_epoch(Some(1.0)) {
                    RegretStep::Apply(_) => {}
                    _ => {
                        g.round_finished(Micros(now));
                        round_time += now - round_start;
                        requests = 0.0;
                        rounds += 1;
                    }
                }
            }
            prop_assert!(rounds > 10);
            let frac = round_time as f64 / horizon as f64;
            // 50 round lengths between rounds: at most 1/51 of the time.
            prop_assert!(frac <= 0.0205, "round time fraction {frac}");
        }
    }

    /// Rounds of lognormal sub-epoch costs: `tuned_ln` is the true log cost
    /// of the tuned configuration relative to the defaults.
    fn reverts_within(rounds: usize, sigma: f64, tuned_ln: f64, seed: u64) -> bool {
        use crate::synth::gauss;
        let mut rng = TuneRng::new(seed);
        let mut g = RegretGuard::new(DB, &mut TuneRng::new(seed ^ 0x55));
        for i in 0..rounds {
            let t = (i as u64) * 300_000_000;
            g.start(Micros(t));
            let mut n = |ln: f64| Some((ln + sigma * gauss(&mut rng)).exp());
            let costs = [n(tuned_ln), n(0.0), n(tuned_ln)];
            for c in costs {
                match g.on_sub_epoch(c) {
                    RegretStep::Revert => return true,
                    RegretStep::Apply(_) => {}
                    RegretStep::Verdict(_) => break,
                }
            }
            g.round_finished(Micros(t + 3_000_000));
        }
        false
    }

    #[test]
    fn noisy_rounds_of_an_equal_configuration_do_not_revert_in_a_day() {
        // 288 rounds is 24 h at one round per 5 minutes.
        for sigma in [0.05, 0.10] {
            let reverts = (0..200u64)
                .filter(|s| reverts_within(288, sigma, 0.0, *s))
                .count();
            assert!(reverts <= 20, "sigma {sigma}: {reverts} of 200 reverted");
        }
    }

    #[test]
    fn a_truly_worse_configuration_still_reverts_under_noise() {
        // 25% worse at a sub-epoch sigma of 0.1.
        let reverts = (0..200u64)
            .filter(|s| reverts_within(288, 0.10, 0.25f64.ln_1p(), *s))
            .count();
        assert!(reverts >= 190, "{reverts} of 200 reverted");
    }
}
