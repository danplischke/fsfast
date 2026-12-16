//! Instability detection and the freeze ledger (PLAN §4.9 "Instability",
//! safety rule 6): a knob that oscillates or whose cost swings is frozen at
//! its best value for 60 s; three freezes within ten minutes make the tuner
//! fall back to the defaults for the rest of the session. Pure.

use std::collections::{BTreeMap, VecDeque};

use super::observe::Micros;

/// Epochs the oscillation detector remembers.
pub const WINDOW: usize = 8;
/// Direction reversals within the window that count as oscillation.
pub const REVERSALS: u32 = 4;
/// Turning points of the value series (peak-to-trough swings of more than
/// twice the deadband) that count as oscillation when they fall within
/// this many epochs: the controller's own sawtooth takes tens of epochs
/// per swing and never reverses twice within [`WINDOW`].
pub const TURN_WINDOW: u64 = 200;
/// Coefficient of variation of the epoch means above which the knob is
/// unstable.
pub const COV_LIMIT: f64 = 0.30;
/// The most the log cost may move per unit of log value change for the
/// move to be put down to the knob (a cost that scales with 1/value has
/// elasticity 1; throttling cliffs a few times that).
const ELASTICITY: f64 = 4.0;
/// How long a freeze lasts.
pub const FREEZE_FOR: Micros = Micros(60_000_000);
/// The window in which freezes are counted.
pub const LEDGER_WINDOW: Micros = Micros(600_000_000);
/// Freezes within [`LEDGER_WINDOW`] that cause the fallback.
pub const FALLBACK_AFTER: usize = 3;

/// Whether the CoV of `costs` exceeds [`COV_LIMIT`].
fn cov_above(costs: &[f64]) -> bool {
    let n = costs.len() as f64;
    let mean = costs.iter().sum::<f64>() / n;
    if !mean.is_finite() || mean <= 0.0 {
        return false;
    }
    let var = costs.iter().map(|c| (c - mean) * (c - mean)).sum::<f64>() / n;
    var.sqrt() / mean > COV_LIMIT
}

/// "Freeze the knob at this value."
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Freeze {
    /// The value to hold.
    pub value: u64,
}

/// The oscillation detector for one knob: the last [`WINDOW`] pairs of
/// (value in effect, mean cost of that epoch).
#[derive(Debug, Clone)]
pub struct Oscillation {
    deadband: f64,
    window: VecDeque<(u64, f64)>,
    constant: bool,
    /// Epochs pushed so far (the clock of the turning points).
    epoch: u64,
    /// The zigzag of the value series: the running extreme and the
    /// direction of the swing (`0`: unknown).
    ext: Option<u64>,
    dir: i8,
    /// Epochs at which the swing direction turned.
    turns: VecDeque<u64>,
    turn_window: u64,
}

impl Oscillation {
    /// A detector that ignores moves of at most `deadband` in log space.
    pub fn new(deadband: f64) -> Self {
        Oscillation {
            deadband,
            window: VecDeque::with_capacity(WINDOW),
            constant: false,
            epoch: 0,
            ext: None,
            dir: 0,
            turns: VecDeque::new(),
            turn_window: TURN_WINDOW,
        }
    }

    /// Forget the history (after a freeze ends, so it does not re-fire).
    pub fn clear(&mut self) {
        self.window.clear();
        self.ext = None;
        self.dir = 0;
        self.turns.clear();
    }

    /// Track the zigzag of the value series; whether it has turned
    /// [`REVERSALS`] times within [`TURN_WINDOW`] epochs.
    fn turning_points(&mut self, value: u64) -> bool {
        self.epoch += 1;
        if value == 0 {
            return false;
        }
        let thr = 2.0 * self.deadband;
        let Some(ext) = self.ext else {
            self.ext = Some(value);
            return false;
        };
        let up = (value as f64 / ext as f64).ln();
        if self.dir >= 0 && up > 0.0 {
            self.ext = Some(value);
            self.dir = 1;
        } else if self.dir <= 0 && up < 0.0 {
            self.ext = Some(value);
            self.dir = -1;
        } else if up.abs() > thr {
            // A swing against the current direction beyond the threshold.
            if self.dir != 0 {
                self.turns.push_back(self.epoch);
            }
            self.dir = if up > 0.0 { 1 } else { -1 };
            self.ext = Some(value);
        }
        while self
            .turns
            .front()
            .is_some_and(|&t| self.epoch - t > self.turn_window)
        {
            self.turns.pop_front();
        }
        self.turn_window > 0 && self.turns.len() as u32 >= REVERSALS
    }

    /// Epochs remembered.
    pub fn len(&self) -> usize {
        self.window.len()
    }

    /// Whether the history is empty.
    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    /// Record one epoch. Fires when the direction reversed [`REVERSALS`]
    /// times in the window (only moves larger than the deadband count), or
    /// the CoV of the epoch means over a full window exceeds [`COV_LIMIT`].
    /// Firing clears the history.
    pub fn push(&mut self, value: u64, cost: f64) -> Option<Freeze> {
        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back((value, cost));
        let turned = self.turning_points(value);
        if turned || self.reversals() >= REVERSALS || self.cov_exceeded() {
            let f = Freeze {
                value: self.best_value(),
            };
            self.constant = self.window.iter().all(|&(v, _)| v == f.value);
            self.window.clear();
            return Some(f);
        }
        None
    }

    /// Whether the last firing saw one value throughout: freezing it at
    /// that value changes nothing, so the caller should not count it.
    pub fn last_fire_was_constant(&self) -> bool {
        self.constant
    }

    fn reversals(&self) -> u32 {
        let mut last_dir = 0i8;
        let mut n = 0;
        for (a, b) in self.window.iter().zip(self.window.iter().skip(1)) {
            if a.0 == 0 || b.0 == 0 {
                continue;
            }
            let d = (b.0 as f64 / a.0 as f64).ln();
            if d.abs() <= self.deadband {
                continue;
            }
            let dir = if d > 0.0 { 1 } else { -1 };
            if last_dir != 0 && dir != last_dir {
                n += 1;
            }
            last_dir = dir;
        }
        n
    }

    fn cov_exceeded(&self) -> bool {
        if self.window.len() < WINDOW {
            return false;
        }
        let costs: Vec<f64> = self.window.iter().map(|&(_, c)| c).collect();
        if !cov_above(&costs) {
            return false;
        }
        // Robust to one outlier: drop the epoch farthest from the median
        // (the first epoch after a configuration switch drains requests of
        // the old configuration) and ask again.
        let mut sorted = costs.clone();
        sorted.sort_by(f64::total_cmp);
        let med = (sorted[WINDOW / 2 - 1] + sorted[WINDOW / 2]) / 2.0;
        let far = costs
            .iter()
            .enumerate()
            .max_by(|a, b| (a.1 - med).abs().total_cmp(&(b.1 - med).abs()))
            .map_or(0, |(i, _)| i);
        let rest: Vec<f64> = costs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != far)
            .map(|(_, &c)| c)
            .collect();
        if !cov_above(&rest) {
            return false;
        }
        // Costs that swing while the value stands still are the workload's
        // (alternating fast and slow operations), not the knob's: when the
        // cost of one value alone already varies beyond the limit, the
        // swing between values proves nothing. A window of one value is
        // left to fire (the caller does not count it: freezing a constant
        // changes nothing).
        let distinct: std::collections::BTreeSet<u64> =
            self.window.iter().map(|&(v, _)| v).collect();
        if distinct.len() > 1 {
            let mut by_value: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
            for &(v, c) in &self.window {
                by_value.entry(v).or_default().push(c);
            }
            if by_value.values().any(|cs| cs.len() >= 2 && cov_above(cs)) {
                return false;
            }
            // A cost shift far larger than the value change can explain (a
            // 3x swing across a 6% change of the limit) is the workload's.
            let med: Vec<(u64, f64)> = by_value
                .iter()
                .map(|(&v, cs)| {
                    let mut c = cs.clone();
                    c.sort_by(f64::total_cmp);
                    (v, c[c.len() / 2])
                })
                .collect();
            for (i, &(va, ca)) in med.iter().enumerate() {
                for &(vb, cb) in &med[i + 1..] {
                    if va == 0 || vb == 0 || !(ca > 0.0 && cb > 0.0) {
                        continue;
                    }
                    let dv = (vb as f64 / va as f64).ln().abs();
                    let dc = (cb / ca).ln().abs();
                    if dc > ELASTICITY * dv + 0.26 {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// The value with the lowest median cost among those seen in the
    /// window (ties: the smaller value); the median value when no cost is
    /// finite.
    fn best_value(&self) -> u64 {
        let mut by_value: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
        for &(v, c) in &self.window {
            if c.is_finite() {
                by_value.entry(v).or_default().push(c);
            }
        }
        let mut best: Option<(f64, u64)> = None;
        for (v, mut costs) in by_value {
            costs.sort_by(f64::total_cmp);
            let m = costs.len() / 2;
            let med = if costs.len() % 2 == 1 {
                costs[m]
            } else {
                (costs[m - 1] + costs[m]) / 2.0
            };
            if best.is_none_or(|(b, _)| med < b) {
                best = Some((med, v));
            }
        }
        match best {
            Some((_, v)) => v,
            None => {
                let mut vs: Vec<u64> = self.window.iter().map(|&(v, _)| v).collect();
                vs.sort_unstable();
                vs.get(vs.len() / 2).copied().unwrap_or(0)
            }
        }
    }
}

/// What a freeze means for the tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeOutcome {
    /// Hold the value until then.
    Hold {
        /// End of the freeze.
        until: Micros,
    },
    /// Too many freezes: fall back to the defaults, permanently.
    Fallback,
}

/// Freezes in the last [`LEDGER_WINDOW`].
#[derive(Debug, Clone, Default)]
pub struct FreezeLedger {
    times: VecDeque<Micros>,
    fell_back: bool,
}

impl FreezeLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        FreezeLedger::default()
    }

    /// A freeze happens at `now`: a 60 s hold, or the permanent fallback
    /// when it is the [`FALLBACK_AFTER`]th within ten minutes.
    pub fn on_freeze(&mut self, now: Micros) -> FreezeOutcome {
        if self.fell_back {
            return FreezeOutcome::Fallback;
        }
        while self
            .times
            .front()
            .is_some_and(|&t| now.saturating_sub(t) > LEDGER_WINDOW)
        {
            self.times.pop_front();
        }
        self.times.push_back(now);
        if self.times.len() >= FALLBACK_AFTER {
            self.fell_back = true;
            return FreezeOutcome::Fallback;
        }
        FreezeOutcome::Hold {
            until: now.saturating_add(FREEZE_FOR),
        }
    }

    /// Freezes currently counted.
    pub fn recent(&self) -> usize {
        self.times.len()
    }

    /// Whether the fallback happened.
    pub fn fell_back(&self) -> bool {
        self.fell_back
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: f64 = 0.048_790_164_169_432_01;

    fn push_all(o: &mut Oscillation, seq: &[(u64, f64)]) -> Vec<Option<Freeze>> {
        seq.iter().map(|&(v, c)| o.push(v, c)).collect()
    }

    #[test]
    fn four_reversals_in_eight_epochs_freeze() {
        let mut o = Oscillation::new(DB);
        // 10 -> 20 -> 10 -> 20 -> 10 -> 20: 5 moves, 4 reversals.
        let seq = [
            (10, 1.0),
            (20, 1.0),
            (10, 1.0),
            (20, 1.0),
            (10, 1.0),
            (20, 1.0),
        ];
        let r = push_all(&mut o, &seq);
        assert!(r[..5].iter().all(Option::is_none), "{r:?}");
        assert!(r[5].is_some());
        assert!(o.is_empty(), "firing clears the history");
        // Three reversals are not enough.
        let mut o = Oscillation::new(DB);
        let r = push_all(
            &mut o,
            &[
                (10, 1.0),
                (20, 1.0),
                (10, 1.0),
                (20, 1.0),
                (10, 1.0),
                (10, 1.0),
                (10, 1.0),
                (10, 1.0),
            ],
        );
        assert!(r.iter().all(Option::is_none), "{r:?}");
    }

    #[test]
    fn reversals_older_than_eight_epochs_do_not_count() {
        // The consecutive-epoch rule alone: the turning-point rule has a
        // longer horizon (see `the_controllers_sawtooth_is_oscillation`).
        let mut o = Oscillation::new(DB);
        o.turn_window = 0;
        let mut seq = vec![(10, 1.0), (20, 1.0), (10, 1.0), (20, 1.0)]; // 3 reversals
        seq.extend(std::iter::repeat_n((20, 1.0), 8));
        seq.extend([(10, 1.0), (20, 1.0)]);
        let r = push_all(&mut o, &seq);
        assert!(r.iter().all(Option::is_none), "{r:?}");
    }

    #[test]
    fn moves_inside_the_deadband_are_not_reversals() {
        let mut o = Oscillation::new(DB);
        // 100 <-> 104 is a 3.9% move: inside the 5% deadband.
        let mut seq = Vec::new();
        for i in 0..40 {
            seq.push((if i % 2 == 0 { 100 } else { 104 }, 1.0));
        }
        assert!(push_all(&mut o, &seq).iter().all(Option::is_none));
        // 100 <-> 106 is outside it.
        let mut o = Oscillation::new(DB);
        let mut seq = Vec::new();
        for i in 0..8 {
            seq.push((if i % 2 == 0 { 100 } else { 106 }, 1.0));
        }
        assert!(push_all(&mut o, &seq).iter().any(Option::is_some));
    }

    #[test]
    fn cov_of_epoch_means_above_30_percent_freezes() {
        let mut o = Oscillation::new(DB);
        // Constant value, costs 1 and 2 alternately: CoV = 0.5 / 1.5 = 0.33.
        let seq: Vec<(u64, f64)> = (0..8)
            .map(|i| (16, if i % 2 == 0 { 1.0 } else { 2.0 }))
            .collect();
        let r = push_all(&mut o, &seq);
        assert!(r[..7].iter().all(Option::is_none), "needs a full window");
        assert_eq!(r[7], Some(Freeze { value: 16 }));
        // CoV 0.2 does not fire.
        let mut o = Oscillation::new(DB);
        let seq: Vec<(u64, f64)> = (0..40)
            .map(|i| (16, if i % 2 == 0 { 1.0 } else { 1.5 }))
            .collect();
        assert!(push_all(&mut o, &seq).iter().all(Option::is_none));
    }

    #[test]
    fn one_outlier_epoch_does_not_fire_the_cov_rule() {
        // Seven flat epochs and one at 2x: CoV 0.31, but a single epoch
        // (the first after a configuration switch) is not instability.
        let mut o = Oscillation::new(DB);
        let mut seq: Vec<(u64, f64)> = vec![(16, 1.0); 7];
        seq.push((16, 2.0));
        assert!(push_all(&mut o, &seq).iter().all(Option::is_none));
        // Slide the outlier through the window: it never fires.
        for _ in 0..8 {
            assert!(o.push(16, 1.0).is_none());
        }
        // Two outliers do.
        let mut o = Oscillation::new(DB);
        let mut seq: Vec<(u64, f64)> = vec![(16, 1.0); 6];
        seq.extend([(16, 2.5), (16, 2.5)]);
        assert!(push_all(&mut o, &seq).last().is_some_and(Option::is_some));
        // A single low outlier does not either.
        let mut o = Oscillation::new(DB);
        let mut seq: Vec<(u64, f64)> = vec![(16, 3.0); 7];
        seq.push((16, 0.1));
        assert!(push_all(&mut o, &seq).iter().all(Option::is_none));
    }

    #[test]
    fn a_firing_over_a_constant_value_is_marked() {
        let mut o = Oscillation::new(DB);
        let seq: Vec<(u64, f64)> = (0..8)
            .map(|i| (16, if i % 2 == 0 { 1.0 } else { 2.0 }))
            .collect();
        assert!(push_all(&mut o, &seq)[7].is_some());
        assert!(o.last_fire_was_constant(), "freezing 16 -> 16 does nothing");
        let mut o = Oscillation::new(DB);
        let seq = [
            (10, 1.0),
            (20, 1.0),
            (10, 1.0),
            (20, 1.0),
            (10, 1.0),
            (20, 1.0),
        ];
        assert!(push_all(&mut o, &seq)[5].is_some());
        assert!(!o.last_fire_was_constant());
    }

    #[test]
    fn freeze_picks_best_median_value() {
        let mut o = Oscillation::new(DB);
        // 8 and 32 alternate; 32 is cheaper (median 1.0 against 3.0). One
        // outlier at 32 must not hide that: the median, not the mean.
        let seq = [
            (8, 3.0),
            (32, 1.0),
            (8, 3.0),
            (32, 9.0),
            (8, 3.0),
            (32, 1.0),
            (8, 3.0),
            (32, 1.0),
        ];
        let r = push_all(&mut o, &seq);
        let f = r.into_iter().flatten().next();
        assert_eq!(f, Some(Freeze { value: 32 }));
        // Ties go to the smaller value; non-finite costs fall back to the
        // median value.
        let mut o = Oscillation::new(DB);
        let r = push_all(
            &mut o,
            &[
                (10, f64::NAN),
                (20, f64::NAN),
                (10, f64::NAN),
                (20, f64::NAN),
                (10, f64::NAN),
                (20, f64::NAN),
            ],
        );
        assert_eq!(r.into_iter().flatten().next(), Some(Freeze { value: 20 }));
    }

    #[test]
    fn freeze_lasts_60s() {
        let mut l = FreezeLedger::new();
        assert_eq!(
            l.on_freeze(Micros(5_000_000)),
            FreezeOutcome::Hold {
                until: Micros(65_000_000)
            }
        );
        assert_eq!(l.recent(), 1);
    }

    #[test]
    fn three_freezes_in_ten_minutes_fall_back() {
        let mut l = FreezeLedger::new();
        assert!(matches!(l.on_freeze(Micros(0)), FreezeOutcome::Hold { .. }));
        assert!(matches!(
            l.on_freeze(Micros(100_000_000)),
            FreezeOutcome::Hold { .. }
        ));
        assert_eq!(l.on_freeze(Micros(600_000_000)), FreezeOutcome::Fallback);
        assert!(l.fell_back());
        // Permanent for the session, however late.
        assert_eq!(
            l.on_freeze(Micros(100_000_000_000)),
            FreezeOutcome::Fallback
        );
    }

    #[test]
    fn freezes_older_than_ten_minutes_expire() {
        let mut l = FreezeLedger::new();
        assert!(matches!(l.on_freeze(Micros(0)), FreezeOutcome::Hold { .. }));
        assert!(matches!(
            l.on_freeze(Micros(300_000_000)),
            FreezeOutcome::Hold { .. }
        ));
        // The first one is 600.000001 s old: it no longer counts.
        assert!(matches!(
            l.on_freeze(Micros(600_000_001)),
            FreezeOutcome::Hold { .. }
        ));
        assert_eq!(l.recent(), 2);
        assert!(!l.fell_back());
    }

    #[test]
    fn the_controllers_sawtooth_is_oscillation() {
        // Review S9: shrink 10% per epoch from 64 to 8, then grow by
        // 0.2 x sqrt(limit) per epoch back to 64, cost proportional to
        // 1/limit. Reversals are 8 or more epochs apart and growth steps
        // are below the deadband, so the consecutive-epoch rule never saw
        // it; the turning points do.
        let mut o = Oscillation::new(DB);
        let mut limit = 64.0f64;
        let mut down = true;
        let mut fired = None;
        for i in 0..600 {
            if let Some(f) = o.push(limit.round() as u64, 100.0 / limit) {
                fired = Some((i, f));
                break;
            }
            if down {
                limit *= 0.9;
                if limit <= 8.0 {
                    down = false;
                }
            } else {
                limit += 0.2 * limit.sqrt();
                if limit >= 64.0 {
                    down = true;
                }
            }
        }
        let (at, _) = fired.expect("the sawtooth must freeze");
        assert!(at < 400, "fired only after {at} epochs");
    }

    #[test]
    fn workload_variance_alone_is_not_instability() {
        // Review S2: the limit wiggles by one while the epoch costs swing
        // with the workload (alternating fast and slow operations).
        let mut o = Oscillation::new(DB);
        for i in 0..5000u64 {
            let slow = (i / 6) % 2 == 0;
            let value = if (i / 17) % 2 == 0 { 15 } else { 16 };
            let cost = if slow { 3.0 } else { 1.0 } * (1.0 + 0.01 * (i % 3) as f64);
            // A window of one value may fire; the caller does not count it.
            if o.push(value, cost).is_some() {
                assert!(o.last_fire_was_constant(), "fired at epoch {i}");
            }
        }
    }
}
