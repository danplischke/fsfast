//! The generic size-knob controller (PLAN §4.9 "States", "Comparison and
//! hysteresis", "Bounds", "Memory", "Instability" last sentence): BBR-like
//! STARTUP followed by a probe cycle that judges every candidate with an
//! A/B/A paired sequential test. No production knob uses it in A1a; it is
//! the framework for A1b.
//!
//! Pure state machine fed one [`SubEpoch`] at a time. After every call
//! [`ProbeCycle::value`] is the value to run the *next* sub-epoch with.
//!
//! ## Cycle
//!
//! The cruise cycle has 8 epochs, started at a seeded phase offset: phase 0
//! probes UP (x1.25), phase 1 probes DOWN (x0.8), phases 2-7 hold. A hold
//! epoch is one sub-epoch at the current value. A probe epoch is three
//! sub-epochs A (current), B (candidate), A (current); the first A is the
//! observation that arrives at the probe phase, since every idle epoch runs
//! at the current value. The triple gives one pair
//! `ln(mean(A1, A2) / B)` for the direction's [`Sprt`].
//!
//! ## Verdicts
//!
//! A direction's test persists across cycles until it reaches a verdict.
//! `Better` on UP keeps the candidate at once; DOWN needs two `Better`
//! verdicts in a row. `NotBetter` and `Inconclusive` close the direction
//! until the value changes (or [`ProbeCycle::reopen`] is called by the
//! shell on a regime change): with alpha 0.001, re-testing a flat surface
//! forever would accept a "gain" every few hundred tests, so a closed
//! direction is not probed again until something changes. An error revert
//! is different: it only pauses the direction for a bounded number of
//! cycles.

// No production knob constructs a cycle yet (the size-knob prober stays
// unwired until A1b, owner decision 2026-12-15): only the tests do.
#![cfg_attr(not(test), allow(dead_code))]

use super::bounds::KnobBounds;
use super::compare::{Calibration, Sprt, Verdict, aba_pair};
use super::decision::Reason;

/// Epochs per cruise cycle.
const CYCLE: u8 = 8;
/// STARTUP leaves after this many epochs without growth.
const STARTUP_FLAT_EPOCHS: u32 = 3;
/// STARTUP continues while the rate grows at least this much per epoch.
const STARTUP_GROWTH: f64 = 1.25;
/// More failed buffer acquisitions than this during B stops raising.
const MEM_FAIL_LIMIT: f64 = 0.10;
/// Cycles for which raising stays off after memory pressure.
///
/// 9, not 8: the cycle in which the pressure is seen ends (and decrements the
/// counter) before its next UP phase, so 9 skips exactly 8 UP phases.
const MEM_PAUSE_CYCLES: u8 = 9;
/// A baseline error rate below this is treated as this when judging whether
/// B doubled the errors (one failure is already 1% in the engine's EWMA), so
/// a single failed request cannot revert a probe on a clean endpoint.
const ERROR_FLOOR: f64 = 0.01;
/// Cycles a direction stays unprobed after an error revert (the counter is
/// decremented at the end of each cycle, so this skips 7 or 8 phases).
const ERROR_PAUSE_CYCLES: u8 = 9;

/// The ladder the knob moves on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ladder {
    /// Factor of an UP probe (1.25).
    pub up: f64,
    /// Factor of a DOWN probe (0.8).
    pub down: f64,
    /// Candidates are rounded to a multiple of this (at least 1).
    pub quantum: u64,
}

impl Default for Ladder {
    fn default() -> Self {
        Ladder {
            up: 1.25,
            down: 0.8,
            quantum: 1,
        }
    }
}

/// What the shell measured in one sub-epoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubEpoch {
    /// Cost per unit of useful work (lower is better); `None`: no usable
    /// samples.
    pub cost: Option<f64>,
    /// Backlogged delivery rate (for STARTUP).
    pub delivery_rate: Option<f64>,
    /// Whether the sub-epoch was mostly app-limited.
    pub app_limited: bool,
    /// Fraction of buffer acquisitions that failed for budget pressure.
    pub mem_fail_frac: f64,
    /// Non-throttle error rate during the sub-epoch.
    pub error_rate: f64,
    /// The error rate before the probe.
    pub baseline_error_rate: f64,
}

/// What [`ProbeCycle::on_sub_epoch`] decided.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProbeDecision {
    /// Nothing changes; [`ProbeCycle::value`] is unchanged.
    Hold,
    /// Run the next sub-epoch at this value (STARTUP doubling, the B
    /// candidate of a probe, or the return to A after B).
    Apply(u64),
    /// A probe won: the candidate becomes the value.
    Keep {
        /// The previous value.
        from: u64,
        /// The new value.
        to: u64,
        /// The sequential test's log likelihood ratio.
        stat: f64,
        /// Mean log cost ratio of the pairs behind the verdict.
        log_ratio: f64,
        /// [`Reason::ProbeUp`] or [`Reason::ProbeDown`].
        reason: Reason,
    },
    /// A probe was undone: the value goes back.
    Revert {
        /// The value that was being probed.
        from: u64,
        /// The value restored.
        to: u64,
        /// Why.
        reason: Reason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
}

/// One direction's persistent test.
#[derive(Debug, Clone)]
struct DirTest {
    sprt: Sprt,
    sum: f64,
    /// `Better` verdicts in a row (DOWN needs two).
    wins: u8,
    /// A `NotBetter`/`Inconclusive` verdict: not probed until reopened.
    closed: bool,
    /// Cycles left during which an error revert keeps this direction off.
    paused: u8,
}

impl DirTest {
    fn new(cal: &Calibration) -> Self {
        DirTest {
            sprt: Sprt::new(cal),
            sum: 0.0,
            wins: 0,
            closed: false,
            paused: 0,
        }
    }

    fn fresh_sprt(&mut self, cal: &Calibration) {
        self.sprt = Sprt::new(cal);
        self.sum = 0.0;
    }
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    /// Between probes: every sub-epoch runs at the current value.
    Idle,
    /// B is running at `cand`; `a1` is the first A cost.
    B { dir: Dir, cand: u64, a1: f64 },
    /// The second A is running.
    A2 {
        dir: Dir,
        cand: u64,
        a1: f64,
        b: f64,
    },
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Startup {
        last_rate: Option<f64>,
        flat: u32,
        /// The value before the last doubling.
        prev: Option<u64>,
    },
    Cruise,
}

/// The probe-cycle controller for one size knob.
#[derive(Debug, Clone)]
pub struct ProbeCycle {
    bounds: KnobBounds,
    ladder: Ladder,
    cal: Calibration,
    /// The committed value (what A runs at).
    base: u64,
    /// The value for the next sub-epoch.
    next: u64,
    phase: Phase,
    stage: Stage,
    /// Position in the 8-epoch cycle of the epoch about to run.
    pos: u8,
    offset: u8,
    up: DirTest,
    down: DirTest,
    /// Cycles left during which raising is off.
    no_raise: u8,
}

impl ProbeCycle {
    /// A controller starting at `start` (clamped into `bounds`) in STARTUP.
    /// `phase_offset` (0..8, seeded by the caller) is where in the cruise
    /// cycle the first epoch falls.
    pub fn new(
        start: u64,
        bounds: KnobBounds,
        ladder: Ladder,
        phase_offset: u8,
        calib: Calibration,
    ) -> Self {
        let value = bounds.clamp(start);
        let offset = phase_offset % CYCLE;
        ProbeCycle {
            bounds,
            ladder: Ladder {
                quantum: ladder.quantum.max(1),
                ..ladder
            },
            cal: calib,
            base: value,
            next: value,
            phase: Phase::Startup {
                last_rate: None,
                flat: 0,
                prev: None,
            },
            stage: Stage::Idle,
            pos: offset,
            offset,
            up: DirTest::new(&calib),
            down: DirTest::new(&calib),
            no_raise: 0,
        }
    }

    /// The value to apply in the next sub-epoch.
    pub fn value(&self) -> u64 {
        self.next
    }

    /// The committed value (what A sub-epochs run at).
    pub fn committed(&self) -> u64 {
        self.base
    }

    /// Whether STARTUP is still running.
    pub fn in_startup(&self) -> bool {
        matches!(self.phase, Phase::Startup { .. })
    }

    /// The seeded phase offset the cruise cycle started at.
    pub fn phase_offset(&self) -> u8 {
        self.offset
    }

    /// Forget closed verdicts and partial tests (the shell calls this when
    /// the workload or the regime changed).
    pub fn reopen(&mut self) {
        self.up = DirTest::new(&self.cal);
        self.down = DirTest::new(&self.cal);
    }

    /// Replace the bounds (the memory-derived ceiling moves, an explicit
    /// range arrives, a pin appears): the committed value is clamped into
    /// the new bounds, a probe in progress is abandoned and the tests
    /// restart.
    pub fn set_bounds(&mut self, bounds: KnobBounds) {
        self.bounds = bounds;
        let v = bounds.clamp(self.base);
        self.base = v;
        self.next = v;
        self.stage = Stage::Idle;
        self.reopen();
    }

    /// Move the committed value from outside (a freeze or a fallback): the
    /// probe in progress is abandoned and the tests restart.
    pub fn force(&mut self, value: u64) {
        let v = self.bounds.clamp(value);
        self.base = v;
        self.next = v;
        self.stage = Stage::Idle;
        self.reopen();
    }

    fn candidate(&self, dir: Dir) -> Option<u64> {
        let q = self.ladder.quantum;
        let v = self.base;
        let c = match dir {
            Dir::Up => {
                let raw = (v as f64 * self.ladder.up / q as f64).round() as u64;
                raw.saturating_mul(q).max(v.saturating_add(q))
            }
            Dir::Down => {
                let raw = (v as f64 * self.ladder.down / q as f64).round() as u64;
                raw.saturating_mul(q).min(v.saturating_sub(q))
            }
        };
        // Clamping may leave the grid: step back onto it inside the bounds
        // (down for UP, up for DOWN), or give up when no grid point fits.
        let c = self.bounds.clamp(c);
        let c = if c.is_multiple_of(q) {
            c
        } else {
            match dir {
                Dir::Up => c / q * q,
                Dir::Down => c.div_ceil(q).saturating_mul(q),
            }
        };
        if !self.bounds.contains(c) {
            return None;
        }
        let ok = match dir {
            Dir::Up => c > v,
            Dir::Down => c < v,
        };
        ok.then_some(c)
    }

    fn set_value(&mut self, v: u64) {
        self.base = v;
        self.next = v;
        self.reopen();
    }

    fn advance(&mut self) {
        self.pos += 1;
        if self.pos >= CYCLE {
            self.pos = 0;
            self.no_raise = self.no_raise.saturating_sub(1);
            self.up.paused = self.up.paused.saturating_sub(1);
            self.down.paused = self.down.paused.saturating_sub(1);
        }
    }

    /// Feed the sub-epoch that just ended; returns what to do next.
    /// `has_token` says whether a probe token is available (probe phases
    /// are skipped without one).
    pub fn on_sub_epoch(&mut self, s: SubEpoch, has_token: bool) -> ProbeDecision {
        if self.bounds.is_pinned() {
            self.base = self.bounds.lo;
            self.next = self.bounds.lo;
            return ProbeDecision::Hold;
        }
        match self.stage {
            Stage::Idle => match self.phase {
                Phase::Startup { .. } => self.startup(s, has_token),
                Phase::Cruise => self.idle(s, has_token),
            },
            Stage::B { dir, cand, a1 } => self.after_b(s, dir, cand, a1),
            Stage::A2 { dir, cand, a1, b } => self.after_a2(s, dir, cand, a1, b),
        }
    }

    /// STARTUP doublings are gated on the probe token like any other size
    /// change (only one size knob per endpoint moves in an epoch); without
    /// it the epoch is a no-op and STARTUP waits.
    fn startup(&mut self, s: SubEpoch, has_token: bool) -> ProbeDecision {
        let Phase::Startup {
            last_rate,
            flat,
            prev,
        } = self.phase
        else {
            return ProbeDecision::Hold;
        };
        if s.app_limited {
            return ProbeDecision::Hold;
        }
        if s.mem_fail_frac > MEM_FAIL_LIMIT {
            // The last doubling hit the buffer budget: undo it and stop
            // raising for a while.
            self.no_raise = MEM_PAUSE_CYCLES;
            self.leave_startup();
            return match prev {
                Some(p) if p < self.base => {
                    let from = self.base;
                    self.base = p;
                    self.next = p;
                    ProbeDecision::Revert {
                        from,
                        to: p,
                        reason: Reason::MemoryPressure,
                    }
                }
                _ => ProbeDecision::Hold,
            };
        }
        let Some(rate) = s.delivery_rate.filter(|r| r.is_finite()) else {
            return ProbeDecision::Hold;
        };
        // A zero rate (a stalled or all-failing endpoint) is no growth.
        let grew = rate > 0.0 && last_rate.is_none_or(|l| rate >= STARTUP_GROWTH * l);
        if grew {
            if !has_token {
                return ProbeDecision::Hold;
            }
            if self.base >= self.bounds.hi || self.no_raise > 0 {
                self.leave_startup();
                return ProbeDecision::Hold;
            }
            let to = self.bounds.clamp(self.base.saturating_mul(2));
            let before = self.base;
            self.base = to;
            self.next = to;
            self.phase = Phase::Startup {
                last_rate: Some(rate),
                flat: 0,
                prev: Some(before),
            };
            return ProbeDecision::Apply(to);
        }
        let flat = flat + 1;
        if flat >= STARTUP_FLAT_EPOCHS {
            self.leave_startup();
        } else {
            self.phase = Phase::Startup {
                last_rate,
                flat,
                prev,
            };
        }
        ProbeDecision::Hold
    }

    fn leave_startup(&mut self) {
        self.phase = Phase::Cruise;
        self.pos = self.offset;
        self.reopen();
    }

    fn usable(s: &SubEpoch) -> Option<f64> {
        if s.app_limited {
            return None;
        }
        s.cost.filter(|c| c.is_finite() && *c > 0.0)
    }

    fn idle(&mut self, s: SubEpoch, has_token: bool) -> ProbeDecision {
        // An unusable epoch (app-limited, or no samples) does not consume
        // the phase.
        let Some(cost) = Self::usable(&s) else {
            return ProbeDecision::Hold;
        };
        let dir = match self.pos {
            0 => Some(Dir::Up),
            1 => Some(Dir::Down),
            _ => None,
        };
        let Some(dir) = dir else {
            self.advance();
            return ProbeDecision::Hold;
        };
        let test_closed = match dir {
            Dir::Up => self.up.closed || self.up.paused > 0 || self.no_raise > 0,
            Dir::Down => self.down.closed || self.down.paused > 0,
        };
        let cand = if has_token && !test_closed {
            self.candidate(dir)
        } else {
            None
        };
        match cand {
            Some(cand) => {
                self.stage = Stage::B {
                    dir,
                    cand,
                    a1: cost,
                };
                self.next = cand;
                ProbeDecision::Apply(cand)
            }
            None => {
                self.advance();
                ProbeDecision::Hold
            }
        }
    }

    fn abort_to_idle(&mut self, reason: Reason, from: u64) -> ProbeDecision {
        self.stage = Stage::Idle;
        let to = self.base;
        self.next = to;
        if from == to {
            ProbeDecision::Hold
        } else {
            ProbeDecision::Revert { from, to, reason }
        }
    }

    fn after_b(&mut self, s: SubEpoch, dir: Dir, cand: u64, a1: f64) -> ProbeDecision {
        // Safety first: a probe that doubles the error rate is undone at
        // once; memory pressure stops raising.
        if s.error_rate > 2.0 * s.baseline_error_rate.max(ERROR_FLOOR) {
            // Pause the direction for a bounded number of cycles: a single
            // bad probe must not close it for good.
            match dir {
                Dir::Up => self.up.paused = ERROR_PAUSE_CYCLES,
                Dir::Down => self.down.paused = ERROR_PAUSE_CYCLES,
            }
            self.advance();
            return self.abort_to_idle(Reason::ProbeRevert, cand);
        }
        if cand > self.base && s.mem_fail_frac > MEM_FAIL_LIMIT {
            self.no_raise = MEM_PAUSE_CYCLES;
            self.advance();
            return self.abort_to_idle(Reason::MemoryPressure, cand);
        }
        let Some(b) = Self::usable(&s) else {
            // Discard the pair; the phase is not consumed.
            let reason = if s.app_limited {
                Reason::AppLimited
            } else {
                Reason::NoSamples
            };
            return self.abort_to_idle(reason, cand);
        };
        self.stage = Stage::A2 { dir, cand, a1, b };
        self.next = self.base;
        ProbeDecision::Apply(self.base)
    }

    fn after_a2(&mut self, s: SubEpoch, dir: Dir, cand: u64, a1: f64, b: f64) -> ProbeDecision {
        self.stage = Stage::Idle;
        let Some(a2) = Self::usable(&s) else {
            // Discard the pair; the phase is not consumed.
            return ProbeDecision::Hold;
        };
        let x = aba_pair(a1, b, a2);
        let cal = self.cal;
        let t = match dir {
            Dir::Up => &mut self.up,
            Dir::Down => &mut self.down,
        };
        let before = t.sprt.pairs();
        let verdict = t.sprt.push(x);
        if t.sprt.pairs() > before {
            t.sum += x;
        }
        let stat = t.sprt.llr();
        let log_ratio = if t.sprt.pairs() > 0 {
            t.sum / f64::from(t.sprt.pairs())
        } else {
            0.0
        };
        let mut keep = false;
        match verdict {
            Verdict::Continue => {}
            Verdict::Better => {
                t.wins += 1;
                if dir == Dir::Up || t.wins >= 2 {
                    keep = true;
                } else {
                    t.fresh_sprt(&cal);
                }
            }
            Verdict::NotBetter | Verdict::Inconclusive => {
                t.wins = 0;
                t.closed = true;
                t.fresh_sprt(&cal);
            }
        }
        self.advance();
        if keep {
            let from = self.base;
            self.set_value(cand);
            return ProbeDecision::Keep {
                from,
                to: cand,
                stat,
                log_ratio,
                reason: match dir {
                    Dir::Up => Reason::ProbeUp,
                    Dir::Down => Reason::ProbeDown,
                },
            };
        }
        // Back to A: the next sub-epoch runs at the committed value, which
        // `after_b` already applied.
        ProbeDecision::Hold
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proptest_cases;
    use crate::rng::TuneRng;
    use crate::synth::Surface;

    fn cal() -> Calibration {
        Calibration::DEFAULT
    }

    fn mk(start: u64, lo: u64, hi: u64, offset: u8) -> ProbeCycle {
        ProbeCycle::new(
            start,
            KnobBounds { lo, hi },
            Ladder::default(),
            offset,
            cal(),
        )
    }

    fn quiet(cost: f64) -> SubEpoch {
        SubEpoch {
            cost: Some(cost),
            delivery_rate: Some(1.0 / cost),
            app_limited: false,
            mem_fail_frac: 0.0,
            error_rate: 0.0,
            baseline_error_rate: 0.0,
        }
    }

    /// Skip STARTUP (a flat rate leaves it) and return to the starting
    /// value, with the cruise cycle at its seeded offset.
    fn leave_startup(c: &mut ProbeCycle) {
        let start = c.committed();
        let mut guard = 0;
        while c.in_startup() {
            c.on_sub_epoch(quiet(1.0), true);
            guard += 1;
            assert!(guard < 100);
        }
        c.force(start);
    }

    /// Run one full probe epoch (A1, B, A2) with the costs given as a
    /// function of the value in force; returns the last decision.
    fn run_epoch(c: &mut ProbeCycle, cost_of: &dyn Fn(u64) -> f64) -> ProbeDecision {
        let mut d = ProbeDecision::Hold;
        for _ in 0..3 {
            let v = c.value();
            d = c.on_sub_epoch(quiet(cost_of(v)), true);
            if matches!(d, ProbeDecision::Keep { .. }) {
                break;
            }
        }
        d
    }

    /// Burn the hold epochs until the next probe phase starts (the next call
    /// would be A1 of a probe).
    fn to_phase(c: &mut ProbeCycle, phase: u8) {
        let mut guard = 0;
        while c.pos != phase {
            c.on_sub_epoch(quiet(1.0), true);
            guard += 1;
            assert!(guard < 20);
        }
    }

    // ----- STARTUP -----

    #[test]
    fn startup_doubles_while_rate_grows_and_leaves_after_three_flat_epochs() {
        let mut c = mk(4, 1, 1024, 0);
        assert!(c.in_startup());
        let mut rate = 100.0;
        let mut applied = vec![];
        for _ in 0..4 {
            let mut s = quiet(1.0);
            s.delivery_rate = Some(rate);
            match c.on_sub_epoch(s, true) {
                ProbeDecision::Apply(v) => applied.push(v),
                other => panic!("{other:?}"),
            }
            assert_eq!(c.value(), *applied.last().unwrap());
            if applied.len() < 4 {
                rate *= 1.3; // at least 25%
            }
        }
        assert_eq!(applied, vec![8, 16, 32, 64]);
        // Growth below 25% three times in a row: leave, without doubling.
        for i in 0..3 {
            assert!(c.in_startup(), "left early at {i}");
            let mut s = quiet(1.0);
            s.delivery_rate = Some(rate * 1.01);
            assert_eq!(c.on_sub_epoch(s, true), ProbeDecision::Hold);
        }
        assert!(!c.in_startup());
        assert_eq!(c.value(), 64);
    }

    #[test]
    fn startup_never_passes_the_ceiling() {
        let mut c = mk(100, 1, 300, 0);
        let mut rate = 1.0;
        for _ in 0..10 {
            let mut s = quiet(1.0);
            s.delivery_rate = Some(rate);
            c.on_sub_epoch(s, true);
            assert!(c.value() <= 300);
            rate *= 2.0;
        }
        assert_eq!(c.value(), 300);
        assert!(!c.in_startup());
    }

    #[test]
    fn flat_epochs_in_startup_must_be_consecutive_growth_resets_the_count() {
        let mut c = mk(4, 1, 1024, 0);
        let rate = |r: f64| SubEpoch {
            delivery_rate: Some(r),
            ..quiet(1.0)
        };
        c.on_sub_epoch(rate(100.0), true); // 8
        c.on_sub_epoch(rate(101.0), true); // flat 1
        c.on_sub_epoch(rate(102.0), true); // flat 2
        assert!(c.in_startup());
        assert_eq!(c.on_sub_epoch(rate(200.0), true), ProbeDecision::Apply(16));
        c.on_sub_epoch(rate(201.0), true);
        c.on_sub_epoch(rate(202.0), true);
        assert!(c.in_startup());
    }

    #[test]
    fn startup_zero_delivery_rate_is_not_growth() {
        let mut c = mk(4, 1, 1024, 0);
        let zero = SubEpoch {
            delivery_rate: Some(0.0),
            ..quiet(1.0)
        };
        for _ in 0..3 {
            assert_eq!(c.on_sub_epoch(zero, true), ProbeDecision::Hold);
            assert_eq!(c.value(), 4);
        }
        assert!(!c.in_startup());
        // A positive rate first grows; a zero rate afterwards is flat.
        let mut c = mk(4, 1, 1024, 0);
        let r = |x: f64| SubEpoch {
            delivery_rate: Some(x),
            ..quiet(1.0)
        };
        assert_eq!(c.on_sub_epoch(r(10.0), true), ProbeDecision::Apply(8));
        assert_eq!(c.on_sub_epoch(r(0.0), true), ProbeDecision::Hold);
        assert_eq!(c.value(), 8);
    }

    #[test]
    fn startup_doubling_needs_the_token() {
        let mut c = mk(4, 1, 1024, 0);
        let mut rate = 1.0;
        for _ in 0..20 {
            let s = SubEpoch {
                delivery_rate: Some(rate),
                ..quiet(1.0)
            };
            assert_eq!(c.on_sub_epoch(s, false), ProbeDecision::Hold);
            assert_eq!(c.value(), 4);
            rate *= 2.0;
        }
        // The token arrives: STARTUP resumes where it was.
        let s = SubEpoch {
            delivery_rate: Some(rate),
            ..quiet(1.0)
        };
        assert_eq!(c.on_sub_epoch(s, true), ProbeDecision::Apply(8));
    }

    #[test]
    fn a_single_error_below_the_floor_does_not_revert() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5);
        s.baseline_error_rate = 0.0;
        s.error_rate = 0.0001;
        assert_eq!(c.on_sub_epoch(s, true), ProbeDecision::Apply(100));
    }

    #[test]
    fn error_revert_pauses_the_direction_for_a_bounded_number_of_cycles() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5);
        s.error_rate = 0.05;
        assert!(matches!(
            c.on_sub_epoch(s, true),
            ProbeDecision::Revert {
                reason: Reason::ProbeRevert,
                ..
            }
        ));
        // UP is probed again after the pause, not never.
        let mut ups_at = None;
        for i in 0..(12 * 8) {
            if let ProbeDecision::Apply(x) = c.on_sub_epoch(quiet(1.0), true)
                && x > c.committed()
            {
                ups_at = Some(i);
                break;
            }
        }
        let i = ups_at.expect("UP never probed again");
        assert!(i > 8, "pause too short: {i}");
        // And on a surface where UP is twice as cheap it is then kept.
        let cost = |v: u64| if v > 100 { 0.5 } else { 1.0 };
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        c.on_sub_epoch(quiet(1.0), true);
        c.on_sub_epoch(s, true);
        let mut kept = false;
        for _ in 0..400 {
            if matches!(run_epoch(&mut c, &cost), ProbeDecision::Keep { .. }) {
                kept = true;
                break;
            }
        }
        assert!(kept);
    }

    #[test]
    fn memory_pause_skips_exactly_eight_up_phases() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5);
        s.mem_fail_frac = 0.2;
        c.on_sub_epoch(s, true);
        let mut skipped = 0;
        for _ in 0..400 {
            if c.pos == 0 {
                if c.no_raise > 0 {
                    skipped += 1;
                } else {
                    break;
                }
            }
            c.on_sub_epoch(quiet(1.0), true);
        }
        assert_eq!(skipped, 8);
    }

    #[test]
    fn candidates_are_quantum_aligned_even_when_clamped() {
        let b = KnobBounds { lo: 8, hi: 1001 };
        let l = Ladder {
            quantum: 8,
            ..Ladder::default()
        };
        let mut c = ProbeCycle::new(900, b, l, 0, cal());
        leave_startup(&mut c);
        // 900 x 1.25 = 1125 clamps to 1001, which is aligned down to 1000.
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(1000));
        // DOWN near a floor that is not a multiple: rounded up inside bounds.
        let b = KnobBounds { lo: 9, hi: 1000 };
        let mut c = ProbeCycle::new(16, b, l, 1, cal());
        leave_startup(&mut c);
        match c.on_sub_epoch(quiet(1.0), true) {
            ProbeDecision::Apply(v) => assert!(v % 8 == 0 && b.contains(v), "{v}"),
            ProbeDecision::Hold => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn set_bounds_clamps_and_reopens() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        c.set_bounds(KnobBounds { lo: 200, hi: 400 });
        assert_eq!(c.committed(), 200);
        assert_eq!(c.value(), 200);
        c.set_bounds(KnobBounds { lo: 50, hi: 150 });
        assert_eq!(c.committed(), 150);
        // A probe in progress is abandoned.
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert!(matches!(
            c.on_sub_epoch(quiet(1.0), true),
            ProbeDecision::Apply(125)
        ));
        c.set_bounds(KnobBounds { lo: 1, hi: 110 });
        assert_eq!(c.value(), 100);
        // Pinning stops it.
        c.set_bounds(KnobBounds::exact(100));
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Hold);
    }

    #[test]
    fn a_moved_optimum_is_followed_after_reopen() {
        // Direction closure is permanent until `reopen()` (the shell's
        // regime-change trigger); with it the knob follows a moved optimum.
        let b = KnobBounds {
            lo: 50,
            hi: 500_000,
        };
        for seed in 0..8u64 {
            let mut rng = TuneRng::new(seed);
            let mut c = ProbeCycle::new(300, b, Ladder::default(), (seed % 8) as u8, cal());
            let first = Surface::new(1000.0, 0.04);
            for _ in 0..200 * 12 {
                let s = first.sub_epoch(c.value(), &mut rng);
                c.on_sub_epoch(s, true);
            }
            let second = Surface::new(8000.0, 0.04);
            c.reopen();
            for _ in 0..400 * 12 {
                let s = second.sub_epoch(c.value(), &mut rng);
                c.on_sub_epoch(s, true);
            }
            let ratio = (c.committed() as f64 / 8000.0).ln().abs();
            assert!(
                ratio <= 1.25f64.ln() + 1e-9,
                "seed {seed}: {}",
                c.committed()
            );
        }
    }

    // ----- cruise basics -----

    #[test]
    fn no_probe_without_token() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        let v = c.value();
        for _ in 0..200 {
            assert_eq!(c.on_sub_epoch(quiet(1.0), false), ProbeDecision::Hold);
            assert_eq!(c.value(), v);
        }
        // With a token the probe starts at the phase that is due.
        let mut applied = false;
        for _ in 0..8 {
            if matches!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(_)) {
                applied = true;
                break;
            }
        }
        assert!(applied);
    }

    #[test]
    fn increase_needs_one_win() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        // B (125) is 30% cheaper.
        let cost = |v: u64| if v > 100 { 0.7 } else { 1.0 };
        let mut kept = None;
        for _ in 0..40 {
            if let ProbeDecision::Keep {
                from,
                to,
                reason,
                log_ratio,
                ..
            } = run_epoch(&mut c, &cost)
            {
                kept = Some((from, to, reason, log_ratio));
                break;
            }
            // skip the hold epochs
            to_phase(&mut c, 0);
        }
        let (from, to, reason, lr) = kept.expect("UP never kept");
        assert_eq!((from, to), (100, 125));
        assert_eq!(reason, Reason::ProbeUp);
        assert!(lr > 0.3 && lr < 0.4, "{lr}");
        assert_eq!(c.value(), 125);
        assert_eq!(c.committed(), 125);
    }

    #[test]
    fn decrease_needs_two_wins_in_a_row() {
        let mut c = mk(100, 1, 10_000, 1);
        leave_startup(&mut c);
        // Lower values are cheaper; UP must not win (higher is dearer).
        let cost = |v: u64| if v < 100 { 0.7 } else { 1.0 };
        let mut keeps = vec![];
        let mut wins_before_keep = 0;
        for _ in 0..400 {
            if c.pos == 1 {
                let d = run_epoch(&mut c, &cost);
                if let ProbeDecision::Keep {
                    from, to, reason, ..
                } = d
                {
                    keeps.push((from, to, reason));
                    break;
                }
                wins_before_keep = c.down.wins;
            }
            c.on_sub_epoch(quiet(1.0), true);
        }
        assert_eq!(keeps, vec![(100, 80, Reason::ProbeDown)]);
        // The first Better verdict alone did not keep: one win was recorded
        // before the second one kept it.
        assert_eq!(wins_before_keep, 1);
    }

    #[test]
    fn a_failed_comparison_resets_the_down_streak() {
        let mut c = mk(100, 1, 10_000, 1);
        leave_startup(&mut c);
        let good = |v: u64| if v < 100 { 0.7 } else { 1.0 };
        let bad = |_v: u64| 1.0;
        // Win once ...
        let mut guard = 0;
        while c.down.wins == 0 {
            to_phase(&mut c, 1);
            run_epoch(&mut c, &good);
            guard += 1;
            assert!(guard < 50);
        }
        assert_eq!(c.down.wins, 1);
        // ... then lose: streak back to zero, direction closed, no Keep.
        guard = 0;
        while !c.down.closed {
            to_phase(&mut c, 1);
            assert!(!matches!(
                run_epoch(&mut c, &bad),
                ProbeDecision::Keep { .. }
            ));
            guard += 1;
            assert!(guard < 60);
        }
        assert_eq!(c.down.wins, 0);
        assert_eq!(c.value(), 100);
    }

    #[test]
    fn phase_offset_shifts_the_cycle() {
        let first_probe_call = |offset: u8| -> usize {
            let mut c = mk(100, 1, 10_000, offset);
            leave_startup(&mut c);
            for i in 0..16 {
                if matches!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(_)) {
                    return i;
                }
            }
            panic!("no probe");
        };
        // Phase 0 probes UP on the first epoch; phase 2 has to wait six hold
        // epochs for the next cycle's phase 0.
        assert_eq!(first_probe_call(0), 0);
        assert_eq!(first_probe_call(1), 0); // DOWN first
        assert_eq!(first_probe_call(2), 6);
        assert_eq!(first_probe_call(7), 1);
        assert_eq!(first_probe_call(10), 6); // offsets wrap modulo 8
        let mut c = mk(100, 1, 10_000, 3);
        assert_eq!(c.phase_offset(), 3);
        leave_startup(&mut c);
        assert_eq!(c.pos, 3);
    }

    #[test]
    fn down_probe_goes_first_at_offset_one() {
        let mut c = mk(100, 1, 10_000, 1);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(80));
    }

    // ----- safety -----

    #[test]
    fn memory_pressure_stops_raising() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5);
        s.mem_fail_frac = 0.11;
        assert_eq!(
            c.on_sub_epoch(s, true),
            ProbeDecision::Revert {
                from: 125,
                to: 100,
                reason: Reason::MemoryPressure
            }
        );
        assert_eq!(c.value(), 100);
        // No UP probe for the next 8 cycles; DOWN probes still run.
        let mut ups = 0;
        let mut downs = 0;
        for _ in 0..(8 * 8 * 3) {
            let d = c.on_sub_epoch(quiet(1.0), true);
            if let ProbeDecision::Apply(x) = d {
                if x > c.committed() {
                    ups += 1;
                }
                if x < c.committed() {
                    downs += 1;
                }
            }
            // stop once the pause is over
            if c.no_raise == 0 {
                break;
            }
        }
        assert_eq!(ups, 0);
        assert!(downs >= 1);
        // Afterwards raising resumes.
        let mut resumed = false;
        for _ in 0..40 {
            if let ProbeDecision::Apply(x) = c.on_sub_epoch(quiet(1.0), true)
                && x > c.committed()
            {
                resumed = true;
                break;
            }
        }
        assert!(resumed);
    }

    #[test]
    fn memory_pressure_ignored_when_the_candidate_is_lower() {
        let mut c = mk(100, 1, 10_000, 1);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(80));
        let mut s = quiet(1.0);
        s.mem_fail_frac = 0.5;
        assert_eq!(c.on_sub_epoch(s, true), ProbeDecision::Apply(100));
        assert_eq!(c.no_raise, 0);
    }

    #[test]
    fn error_rate_doubling_reverts_at_once() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5); // even though it is cheaper
        s.baseline_error_rate = 0.01;
        s.error_rate = 0.0201;
        assert_eq!(
            c.on_sub_epoch(s, true),
            ProbeDecision::Revert {
                from: 125,
                to: 100,
                reason: Reason::ProbeRevert
            }
        );
        assert_eq!(c.value(), 100);
        // Exactly 2x is tolerated.
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        c.on_sub_epoch(quiet(1.0), true);
        let mut s = quiet(0.5);
        s.baseline_error_rate = 0.01;
        s.error_rate = 0.02;
        assert_eq!(c.on_sub_epoch(s, true), ProbeDecision::Apply(100));
    }

    #[test]
    fn app_limited_probe_epoch_discards_the_pair_and_keeps_the_phase() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
        let mut s = quiet(0.5);
        s.app_limited = true;
        assert_eq!(
            c.on_sub_epoch(s, true),
            ProbeDecision::Revert {
                from: 125,
                to: 100,
                reason: Reason::AppLimited
            }
        );
        assert_eq!(c.pos, 0);
        assert_eq!(c.up.sprt.pairs(), 0);
        // The same phase is probed again.
        assert_eq!(c.on_sub_epoch(quiet(1.0), true), ProbeDecision::Apply(125));
    }

    #[test]
    fn tests_persist_across_cycles_until_a_verdict() {
        let mut c = mk(100, 1, 10_000, 0);
        leave_startup(&mut c);
        let cost = |v: u64| if v > 100 { 0.97 } else { 1.0 };
        for i in 1..=3 {
            to_phase(&mut c, 0);
            let d = run_epoch(&mut c, &cost);
            assert!(!matches!(d, ProbeDecision::Keep { .. }));
            assert_eq!(c.up.sprt.pairs(), i);
        }
    }

    // ----- properties -----

    fn run_surface(
        surface: &Surface,
        start: u64,
        bounds: KnobBounds,
        offset: u8,
        seed: u64,
        cycles: usize,
        mut each: impl FnMut(&ProbeCycle, &ProbeDecision),
    ) -> ProbeCycle {
        let mut rng = TuneRng::new(seed);
        let mut c = ProbeCycle::new(start, bounds, Ladder::default(), offset, cal());
        for _ in 0..cycles * 12 {
            let s = surface.sub_epoch(c.value(), &mut rng);
            let d = c.on_sub_epoch(s, true);
            each(&c, &d);
        }
        c
    }

    #[test]
    fn noise_below_deadband_causes_zero_changes() {
        let flat = Surface::flat(0.04);
        for seed in 0..64u64 {
            let b = KnobBounds {
                lo: 16,
                hi: 1 << 20,
            };
            let start = 1 << 12;
            let mut keeps = 0;
            let mut moves = 0;
            // STARTUP may legitimately double on a rate that happens to
            // grow; judge the cruise phase only.
            run_surface(&flat, start, b, (seed % 8) as u8, seed, 2000, |c, d| {
                if c.in_startup() {
                    return;
                }
                match d {
                    ProbeDecision::Keep { .. } => keeps += 1,
                    ProbeDecision::Revert { .. } => moves += 1,
                    _ => {}
                }
            });
            assert_eq!(keeps, 0, "seed {seed}: {keeps} Keep on a flat surface");
            assert_eq!(moves, 0, "seed {seed}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(proptest_cases(256)))]

        #[test]
        fn converges_on_unimodal_surfaces(
            log_opt in 4.0f64..13.0,
            log_start in 4.0f64..13.0,
            offset in 0u8..8,
            seed in any::<u64>(),
        ) {
            let b = KnobBounds { lo: 50, hi: 500_000 };
            let opt = log_opt.exp().clamp(50.0, 500_000.0);
            let start = log_start.exp() as u64;
            let surface = Surface::new(opt, 0.04);
            let c = run_surface(&surface, start, b, offset, seed, 400, |_, _| {});
            let ratio = (c.committed() as f64 / opt).ln().abs();
            prop_assert!(
                ratio <= 1.25f64.ln() + 1e-9,
                "opt {opt:.0} start {start} ended at {} (ratio {:.3})",
                c.committed(),
                ratio.exp()
            );
        }

        #[test]
        fn bounds_never_violated(
            lo in 1u64..1000,
            span in 1u64..100_000,
            start in 0u64..200_000,
            offset in 0u8..8,
            steps in proptest::collection::vec(
                (
                    proptest::option::of(0.0f64..1e6),
                    proptest::option::of(0.0f64..1e6),
                    any::<bool>(),
                    0.0f64..1.0,
                    0.0f64..0.5,
                    0.0f64..0.5,
                    any::<bool>(),
                ),
                1..300,
            ),
        ) {
            let b = KnobBounds { lo, hi: lo + span };
            let mut c = ProbeCycle::new(start, b, Ladder::default(), offset, cal());
            prop_assert!(b.contains(c.value()));
            for (cost, rate, al, mem, err, base, tok) in steps {
                let s = SubEpoch {
                    cost,
                    delivery_rate: rate,
                    app_limited: al,
                    mem_fail_frac: mem,
                    error_rate: err,
                    baseline_error_rate: base,
                };
                let d = c.on_sub_epoch(s, tok);
                prop_assert!(b.contains(c.value()), "{} outside {b:?}", c.value());
                prop_assert!(b.contains(c.committed()));
                match d {
                    ProbeDecision::Apply(v) => prop_assert!(b.contains(v)),
                    ProbeDecision::Keep { from, to, .. } | ProbeDecision::Revert { from, to, .. } => {
                        prop_assert!(b.contains(from) && b.contains(to));
                    }
                    ProbeDecision::Hold => {}
                }
            }
        }

        #[test]
        fn pinned_knob_never_moves(
            v in 1u64..100_000,
            offset in 0u8..8,
            steps in proptest::collection::vec(
                (proptest::option::of(0.001f64..1e3), proptest::option::of(0.0f64..1e6), any::<bool>(), 0.0f64..1.0, any::<bool>()),
                1..200,
            ),
        ) {
            let mut c = ProbeCycle::new(v, KnobBounds::exact(v), Ladder::default(), offset, cal());
            for (cost, rate, al, mem, tok) in steps {
                let s = SubEpoch {
                    cost,
                    delivery_rate: rate,
                    app_limited: al,
                    mem_fail_frac: mem,
                    error_rate: 0.0,
                    baseline_error_rate: 0.0,
                };
                prop_assert_eq!(c.on_sub_epoch(s, tok), ProbeDecision::Hold);
                prop_assert_eq!(c.value(), v);
            }
        }

        #[test]
        fn app_limited_sub_epochs_never_move_the_knob(
            start in 1u64..100_000,
            offset in 0u8..8,
            steps in proptest::collection::vec(
                (proptest::option::of(0.001f64..1e3), proptest::option::of(0.0f64..1e6), 0.0f64..1.0, 0.0f64..1.0, 0.0f64..1.0, any::<bool>()),
                1..300,
            ),
        ) {
            let b = KnobBounds { lo: 1, hi: 200_000 };
            let mut c = ProbeCycle::new(start, b, Ladder::default(), offset, cal());
            let v0 = c.value();
            for (cost, rate, mem, err, base, tok) in steps {
                let s = SubEpoch {
                    cost,
                    delivery_rate: rate,
                    app_limited: true,
                    mem_fail_frac: mem,
                    error_rate: err,
                    baseline_error_rate: base,
                };
                prop_assert_eq!(c.on_sub_epoch(s, tok), ProbeDecision::Hold);
                prop_assert_eq!(c.value(), v0);
            }
        }
    }
}
