//! Reads that jump through a file in a repeating pattern.
//!
//! A program that takes a few columns out of a table reads one piece per
//! column and then jumps to the same columns of the next group of rows, over
//! and over. Often it cannot ask for two pieces at once (pyarrow locks a
//! Python file for every read), so each piece costs a round trip.
//!
//! [`Jumps`] looks for such a pattern in the last reads: up to [`PHASES`]
//! pieces of similar length that come back after the same distance, the
//! period. The reads need not arrive in order, because the threads of such a
//! program take turns as they please. Once two rounds agree it says where the
//! next pieces should be. Pieces of compressed data differ a little in size,
//! so a forecast gets a margin on both sides, at most a quarter of its length.
//!
//! `reader/jumps.rs` owns the requests. Nothing here is shared between
//! threads. Self-contained (see `sm/mod.rs`).

use std::collections::{BTreeSet, VecDeque};

/// The most pieces in one period.
const PHASES: usize = 4;
/// Forecasts on their way at first; every one that comes true doubles it.
const FIRST: usize = 4;
/// So many reads away from the pattern end it.
const STRIKES: u32 = 3;
/// So many patterns that ended early end the search in this file.
const FAILURES: u32 = 2;
/// The smallest margin.
const MARGIN: u64 = 4 << 10;

/// A piece of the file that should be read soon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Forecast {
    /// Number of the piece, counted from the first one of the pattern.
    pub(crate) piece: u64,
    pub(crate) start: u64,
    pub(crate) end: u64,
}

/// One of the pieces of a period, as last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Phase {
    round: u64,
    offset: u64,
    len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pattern {
    period: u64,
    /// The most a distance differed from what the period says.
    wobble: u64,
    phases: Vec<Phase>,
    /// The next piece to forecast, and the ones after it that were read.
    next: u64,
    read: BTreeSet<u64>,
    ahead: usize,
    strikes: u32,
}

/// The state of one file; see the module docs.
#[derive(Debug, Clone, Default)]
pub(crate) struct Jumps {
    recent: VecDeque<(u64, u64)>,
    pattern: Option<Pattern>,
    failures: u32,
}

impl Jumps {
    /// A read of `len` bytes at `offset`. Returns the piece of the pattern
    /// it is, if any.
    pub(crate) fn observe(&mut self, offset: u64, len: u64) -> Option<u64> {
        if let Some(pattern) = &mut self.pattern {
            let piece = pattern.observe(offset, len);
            if piece.is_some() || pattern.strikes < STRIKES {
                return piece;
            }
            self.pattern = None;
            self.failures += 1;
            self.recent.clear();
        }
        if self.failures < FAILURES {
            if self.recent.len() == 2 * PHASES {
                self.recent.pop_front();
            }
            self.recent.push_back((offset, len));
            self.pattern = self.search();
        }
        None
    }

    /// Whether there is a pattern at the moment.
    pub(crate) fn found(&self) -> bool {
        self.pattern.is_some()
    }

    /// How many forecasts may be on their way.
    pub(crate) fn ahead(&self) -> usize {
        self.pattern.as_ref().map_or(0, |pattern| pattern.ahead)
    }

    /// A forecast came true.
    pub(crate) fn confirm(&mut self) {
        if let Some(pattern) = &mut self.pattern {
            pattern.ahead = pattern.ahead.saturating_mul(2);
        }
    }

    /// The next forecast in a file of `size` bytes; `take` moves on from it.
    pub(crate) fn forecast(&mut self, size: u64) -> Option<Forecast> {
        self.pattern.as_mut()?.forecast(size)
    }

    /// The forecast was used.
    pub(crate) fn take(&mut self) {
        if let Some(pattern) = &mut self.pattern {
            pattern.next += 1;
        }
    }

    fn search(&self) -> Option<Pattern> {
        (1..=PHASES).find_map(|phases| {
            // Two rounds; with one piece a round, that is no evidence yet.
            let needed = (2 * phases).max(3);
            let skip = self.recent.len().checked_sub(needed)?;
            let mut reads: Vec<_> = self.recent.iter().skip(skip).copied().collect();
            reads.sort_unstable();
            Pattern::from_reads(&reads, phases)
        })
    }
}

/// Whether two lengths can be those of the same column.
fn similar(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= a.max(b) / 4
}

impl Pattern {
    /// The pattern with `phases` pieces a round in `reads` (by offset).
    fn from_reads(reads: &[(u64, u64)], phases: usize) -> Option<Pattern> {
        let apart = reads.windows(2).all(|w| match w {
            [(a, len), (b, _)] => a + len <= *b,
            _ => true,
        });
        let rounds = || reads.iter().zip(reads.iter().skip(phases));
        if !apart || !rounds().all(|((_, a), (_, b))| similar(*a, *b)) {
            return None;
        }
        let count = rounds().count() as u128;
        let total: u128 = rounds().map(|((a, _), (b, _))| u128::from(b - a)).sum();
        let period = u64::try_from(total.checked_div(count)?).ok()?;
        let wobble = rounds().map(|((a, _), (b, _))| (b - a).abs_diff(period));
        let wobble = wobble.max()?;
        let shortest = reads.iter().map(|(_, len)| *len).min()?;
        if wobble > shortest / 8 {
            return None;
        }
        // The last round; `reads` holds whole rounds.
        let round = (reads.len() / phases - 1) as u64;
        let last = reads.iter().skip(reads.len() - phases);
        let phase = |&(offset, len): &(u64, u64)| Phase { round, offset, len };
        Some(Pattern {
            period,
            wobble,
            phases: last.map(phase).collect(),
            next: reads.len() as u64,
            read: BTreeSet::new(),
            ahead: FIRST,
            strikes: 0,
        })
    }

    fn observe(&mut self, offset: u64, len: u64) -> Option<u64> {
        let period = self.period;
        let per_round = self.phases.len() as u64;
        let nearest = self.phases.iter_mut().zip(0u64..).filter_map(|(phase, n)| {
            // The round in which this piece is closest to `offset`.
            let origin = i128::from(phase.offset) - i128::from(phase.round) * i128::from(period);
            let past = u64::try_from(i128::from(offset) - origin + i128::from(period / 2)).ok()?;
            let round = past.checked_div(period)?;
            let expected = origin + i128::from(round) * i128::from(period);
            let off_by = u64::try_from((i128::from(offset) - expected).abs()).ok()?;
            (off_by <= len / 4 && similar(len, phase.len)).then_some((off_by, round, n, phase))
        });
        let Some((off_by, round, n, phase)) = nearest.min_by_key(|(off_by, ..)| *off_by) else {
            self.strikes += 1;
            return None;
        };
        self.strikes = 0;
        // How much that is per round.
        let rounds = round.abs_diff(phase.round).max(1);
        self.wobble = self.wobble.max(off_by / rounds);
        *phase = Phase { round, offset, len };
        let piece = round * per_round + n;
        if piece >= self.next {
            self.read.insert(piece);
        }
        Some(piece)
    }

    fn forecast(&mut self, size: u64) -> Option<Forecast> {
        while self.read.remove(&self.next) {
            self.next += 1;
        }
        let per_round = self.phases.len() as u64;
        let round = self.next / per_round;
        let phase = self.phases.get((self.next % per_round) as usize)?;
        let rounds = i128::from(round) - i128::from(phase.round);
        let offset = i128::from(phase.offset) + rounds * i128::from(self.period);
        let offset = u64::try_from(offset).ok()?;
        if offset.checked_add(phase.len)? > size {
            return None;
        }
        let drift = u64::try_from(rounds.abs()).ok()?;
        let margin = MARGIN.saturating_add(self.wobble.saturating_mul(2 * drift));
        let margin = margin.min(phase.len / 4);
        Some(Forecast {
            piece: self.next,
            start: offset.saturating_sub(margin),
            end: (offset + phase.len + margin).min(size),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn forecasts(jumps: &mut Jumps, n: usize, size: u64) -> Vec<Forecast> {
        let next = |_| {
            let forecast = jumps.forecast(size)?;
            jumps.take();
            Some(forecast)
        };
        (0..n).map_while(next).collect()
    }

    /// The reads of `pandas.read_parquet` with 2 of 20 columns, recorded.
    const PANDAS: [u64; 20] = [
        603350, 7625624, 21270340, 28292614, 41937321, 124605277, 131627551, 145272261, 152294535,
        165939231, 103938289, 110960563, 193628494, 62604316, 69626590, 83271298, 90293572,
        172961505, 186606220, 48959595,
    ];
    const COLUMN: u64 = 1003182;

    #[test]
    fn finds_the_columns_of_a_table() {
        let mut jumps = Jumps::default();
        for (n, offset) in PANDAS.into_iter().take(4).enumerate() {
            assert!(!jumps.found(), "after {n} reads");
            assert_eq!(jumps.observe(offset, COLUMN), None);
        }
        assert!(jumps.found());
        // Every later read is one of the forecasts, and each is read once.
        let all = forecasts(&mut jumps, 100, 206_695_880);
        assert_eq!(all.len(), 16);
        for offset in PANDAS.into_iter().skip(4) {
            let piece = jumps.observe(offset, COLUMN).unwrap();
            let f = all.iter().find(|f| f.piece == piece).unwrap();
            assert!(f.start <= offset && offset + COLUMN <= f.end, "{offset}");
        }
    }

    #[test]
    fn the_order_within_the_first_rounds_does_not_matter() {
        for order in [[3, 2, 1, 0], [1, 0, 3, 2], [2, 0, 3, 1]] {
            let mut jumps = Jumps::default();
            for n in order {
                jumps.observe(PANDAS[n], COLUMN);
            }
            let next = jumps.forecast(1 << 30).unwrap();
            assert!(next.start <= PANDAS[4] && PANDAS[4] + COLUMN <= next.end);
        }
    }

    #[test]
    fn a_piece_that_was_read_is_not_forecast() {
        let mut jumps = Jumps::default();
        for n in [0, 1, 2, 4] {
            jumps.observe(n * 10 * MIB, MIB);
        }
        let pieces = forecasts(&mut jumps, 3, 1 << 30);
        let starts: Vec<_> = pieces.iter().map(|f| f.start.div_ceil(10 * MIB)).collect();
        assert_eq!(starts, [3, 5, 6]);
    }

    #[test]
    fn the_margin_follows_what_was_seen() {
        let mut jumps = Jumps::default();
        // Every period is up to 20 KiB off.
        for offset in [0, 10 * MIB + (20 << 10), 20 * MIB] {
            jumps.observe(offset, MIB);
        }
        let f = jumps.forecast(1 << 30).unwrap();
        assert!(f.start + (40 << 10) <= 30 * MIB, "{f:?}");
        assert!(f.end - f.start <= MIB + MIB / 2, "{f:?}");
    }

    #[test]
    fn no_pattern_in_scattered_or_adjacent_reads() {
        let mut jumps = Jumps::default();
        let mut x = 7u64;
        for _ in 0..10_000 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            jumps.observe((x >> 20) % (1 << 36), 64 << 10);
            assert!(!jumps.found());
        }
        // The same place again is no pattern either.
        let mut jumps = Jumps::default();
        for _ in 0..20 {
            jumps.observe(5 * MIB, MIB);
            assert!(!jumps.found());
        }
    }

    #[test]
    fn wrong_forecasts_end_it() {
        let mut jumps = Jumps::default();
        let mut base = 0;
        for failure in 1..=3 {
            for n in 0..3 {
                jumps.observe(base + n * 10 * MIB, MIB);
            }
            assert_eq!(jumps.found(), failure <= 2, "{failure}");
            for offset in [33, 47, 104] {
                jumps.observe(base + offset * MIB, MIB);
            }
            assert!(!jumps.found());
            base += 1 << 32;
        }
    }

    #[test]
    fn nothing_is_forecast_past_the_end() {
        let mut jumps = Jumps::default();
        for n in 0..3 {
            jumps.observe(n * 10 * MIB, MIB);
        }
        let all = forecasts(&mut jumps, 100, 50 * MIB + MIB);
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].end, 51 * MIB);
    }

    proptest::proptest! {
        /// Any reads: no panic, and a forecast lies in the file.
        #[test]
        fn any_reads_are_fine(reads in proptest::collection::vec((0u64..=u64::MAX / 2, 1u64..1 << 40), 0..40),
                              period in 1u64..1 << 40, size in 0u64..=u64::MAX / 2) {
            for regular in [false, true] {
                let mut jumps = Jumps::default();
                for (n, (offset, len)) in (0u64..).zip(&reads) {
                    let offset = if regular { n * period } else { *offset };
                    let len = if regular { period / 2 + 1 } else { *len };
                    jumps.observe(offset, len);
                    for f in forecasts(&mut jumps, 3, size) {
                        proptest::prop_assert!(f.start < f.end && f.end <= size);
                    }
                }
            }
        }
    }
}
