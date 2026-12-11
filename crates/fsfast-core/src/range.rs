//! Byte ranges and range coalescing.

use std::ops::Range;

use crate::fs::IoHints;
use crate::{Error, Result};

/// A byte range request in the shapes remote protocols can express directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteRange {
    /// The whole object.
    Full,
    /// `[start, end)`.
    Bounded { start: u64, end: u64 },
    /// From `start` to the end of the object.
    From(u64),
    /// The last `n` bytes (HTTP `bytes=-n`).
    Suffix(u64),
}

impl ByteRange {
    /// Translate fsspec's `cat_file(path, start, end)` arguments.
    ///
    /// fsspec semantics: `start`/`end` follow Python slice rules — negative
    /// values count from the end of the file, `end` is exclusive, `None` means
    /// "from the beginning" / "to the end".
    ///
    /// `size` is only consulted when the request cannot be expressed without
    /// knowing the object size (a negative `end`, or a negative `start`
    /// combined with an explicit `end`). Use [`ByteRange::fsspec_needs_size`]
    /// to decide whether to look the size up first.
    pub fn from_fsspec(start: Option<i64>, end: Option<i64>, size: Option<u64>) -> Result<Self> {
        match (start, end) {
            (None | Some(0), None) => Ok(ByteRange::Full),
            (Some(s), None) if s > 0 => Ok(ByteRange::From(s as u64)),
            (Some(s), None) => Ok(ByteRange::Suffix(s.unsigned_abs())),
            (s, Some(e)) => {
                let s = s.unwrap_or(0);
                if s >= 0 && e >= 0 {
                    let (s, e) = (s as u64, e as u64);
                    return Ok(ByteRange::Bounded {
                        start: s,
                        end: e.max(s),
                    });
                }
                let size = size.ok_or_else(|| {
                    Error::invalid_input("object size is required to resolve a negative range")
                })?;
                let abs = |v: i64| -> u64 {
                    if v < 0 {
                        size.saturating_sub(v.unsigned_abs())
                    } else {
                        (v as u64).min(size)
                    }
                };
                let (s, e) = (abs(s), abs(e));
                Ok(ByteRange::Bounded {
                    start: s,
                    end: e.max(s),
                })
            }
        }
    }

    /// Whether [`ByteRange::from_fsspec`] needs the object size for these arguments.
    pub fn fsspec_needs_size(start: Option<i64>, end: Option<i64>) -> bool {
        match (start, end) {
            (_, Some(e)) if e < 0 => true,
            (Some(s), Some(_)) if s < 0 => true,
            _ => false,
        }
    }

    /// Resolve against a known object size, clamping to `[0, size]`.
    pub fn resolve(self, size: u64) -> Range<u64> {
        match self {
            ByteRange::Full => 0..size,
            ByteRange::Bounded { start, end } => {
                let s = start.min(size);
                s..end.min(size).max(s)
            }
            ByteRange::From(s) => s.min(size)..size,
            ByteRange::Suffix(n) => size.saturating_sub(n)..size,
        }
    }

    /// True when the range is known to select zero bytes without a request.
    pub fn is_empty(self) -> bool {
        matches!(self, ByteRange::Bounded { start, end } if end <= start)
            || matches!(self, ByteRange::Suffix(0))
    }

    /// Render as an HTTP `Range` header value, or `None` for the full object.
    pub fn to_http_header(self) -> Option<String> {
        match self {
            ByteRange::Full => None,
            ByteRange::Bounded { start, end } => Some(format!(
                "bytes={}-{}",
                start,
                end.saturating_sub(1).max(start)
            )),
            ByteRange::From(s) => Some(format!("bytes={s}-")),
            ByteRange::Suffix(n) => Some(format!("bytes=-{n}")),
        }
    }
}

impl From<Range<u64>> for ByteRange {
    fn from(r: Range<u64>) -> Self {
        ByteRange::Bounded {
            start: r.start,
            end: r.end,
        }
    }
}

/// A merged read that satisfies one or more requested ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedRange {
    /// The range actually fetched.
    pub range: Range<u64>,
    /// Indices into the original request slice served by this fetch.
    pub members: Vec<usize>,
}

/// Merge `ranges` whose gaps are at most `max_gap` bytes, without letting a
/// merged range exceed `max_len` bytes (a single requested range larger than
/// `max_len` is kept as-is; splitting large ranges is the caller's job).
///
/// Input order is arbitrary and may contain overlaps/duplicates; every input
/// index appears in exactly one output member list. Empty ranges are attached
/// to the first output (or produce an empty fetch if all are empty) so callers
/// can return empty buffers for them without special casing.
///
/// This is [`plan_ranges`] with [`RangePolicy::coalesce`]; `max_len` is used
/// as given (`0` never merges).
pub fn coalesce_ranges(ranges: &[Range<u64>], max_gap: u64, max_len: u64) -> Vec<CoalescedRange> {
    plan_ranges(ranges, &RangePolicy::coalesce(max_gap, max_len))
}

/// Gaps up to this size are always bridged by [`RangePolicy::guarded`]
/// (within the policy's `gap`): below it, a separate request costs more
/// than the bytes.
pub const GUARD_MIN_BRIDGED: u64 = 64 << 10;

/// The read-amplification guard of a [`RangePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmplificationGuard {
    /// Bridge any hole `<= gap` (the [`coalesce_ranges`] rule).
    Off,
    /// Bridge a hole only if it is `<= gap` and also no larger than the
    /// requested bytes of the group plus the joining range, or at most
    /// `min(min_bridged, gap)`. Requested bytes are counted per member, so
    /// overlapping members count twice (fsfast-py's historical rule).
    BridgedBytes {
        /// Holes up to `min(min_bridged, gap)` are always bridged.
        min_bridged: u64,
    },
}

/// What [`plan_ranges`] does with empty ranges (`end <= start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyRanges {
    /// Attach them to the first group, or to one `0..0` group when no range
    /// is non-empty (the [`coalesce_ranges`] rule).
    AttachToFirst,
    /// Leave them out of every group.
    Drop,
}

/// How [`plan_ranges`] groups ranges into fetches (ADR-0004 section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangePolicy {
    /// Largest hole between two ranges that one fetch may bridge.
    pub gap: u64,
    /// Largest merged fetch; a single range longer than this stays whole.
    /// Used as given (`0` never merges); the hint constructors clamp to 1.
    pub max_len: u64,
    /// Read-amplification guard.
    pub guard: AmplificationGuard,
    /// Treatment of empty ranges.
    pub empties: EmptyRanges,
}

impl RangePolicy {
    /// Exactly `coalesce_ranges(r, gap, max_len)`.
    pub const fn coalesce(gap: u64, max_len: u64) -> Self {
        RangePolicy {
            gap,
            max_len,
            guard: AmplificationGuard::Off,
            empties: EmptyRanges::AttachToFirst,
        }
    }

    /// The plain rule with a backend's hints: exactly
    /// `coalesce_ranges(r, h.coalesce_gap, h.max_coalesced.max(1))`, what
    /// every coalescing `read_ranges` did before the planner existed.
    pub fn plain(h: &IoHints) -> Self {
        Self::coalesce(h.coalesce_gap, h.max_coalesced.max(1))
    }

    /// The guarded rule with a backend's hints (fsfast-py's `cat_ranges`
    /// planner): bridged holes bounded by the requested bytes, with
    /// `min_bridged` = [`GUARD_MIN_BRIDGED`], empty ranges dropped.
    pub fn guarded(h: &IoHints) -> Self {
        RangePolicy {
            gap: h.coalesce_gap,
            max_len: h.max_coalesced.max(1),
            guard: AmplificationGuard::BridgedBytes {
                min_bridged: GUARD_MIN_BRIDGED,
            },
            empties: EmptyRanges::Drop,
        }
    }
}

/// Group `ranges` into fetches under `policy`.
///
/// Non-empty ranges are visited in `(start, end)` order (stable for equal
/// keys); each joins the current group if the hole to it is bridged (see
/// [`AmplificationGuard`]) and the grown group spans at most
/// `policy.max_len` bytes, else it starts a new group. Every non-empty input
/// index is in exactly one group's `members`, each member lies within its
/// group's `range`, and groups are sorted by start (they may overlap when
/// `max_len` splits overlapping ranges). Empty ranges follow
/// `policy.empties`.
pub fn plan_ranges(ranges: &[Range<u64>], policy: &RangePolicy) -> Vec<CoalescedRange> {
    let mut order: Vec<usize> = (0..ranges.len())
        .filter(|&i| ranges[i].end > ranges[i].start)
        .collect();
    order.sort_by_key(|&i| (ranges[i].start, ranges[i].end));

    let mut out: Vec<CoalescedRange> = Vec::new();
    // Requested bytes of the current group (members counted separately, so
    // overlaps count twice); only the guard reads it. Saturating: lengths
    // near `u64::MAX` must not wrap into a small budget (F-a0-015).
    let mut useful: u64 = 0;
    for i in order {
        let r = &ranges[i];
        let want = r.end - r.start;
        if let Some(last) = out.last_mut() {
            // `hole <= gap` is the same test as the historical
            // `start <= end.saturating_add(gap)`.
            let hole = r.start.saturating_sub(last.range.end);
            let bridged = hole <= policy.gap
                && match policy.guard {
                    AmplificationGuard::Off => true,
                    AmplificationGuard::BridgedBytes { min_bridged } => {
                        hole <= useful.saturating_add(want).max(min_bridged.min(policy.gap))
                    }
                };
            let new_end = last.range.end.max(r.end);
            if bridged && new_end - last.range.start <= policy.max_len {
                last.range.end = new_end;
                last.members.push(i);
                useful = useful.saturating_add(want);
                continue;
            }
        }
        out.push(CoalescedRange {
            range: r.clone(),
            members: vec![i],
        });
        useful = want;
    }

    if policy.empties == EmptyRanges::AttachToFirst {
        let empties: Vec<usize> = (0..ranges.len())
            .filter(|&i| ranges[i].end <= ranges[i].start)
            .collect();
        if !empties.is_empty() {
            match out.first_mut() {
                Some(first) => first.members.extend(empties),
                None => out.push(CoalescedRange {
                    range: 0..0,
                    members: empties,
                }),
            }
        }
    }
    out
}

/// Split `range` into consecutive chunks of at most `chunk` bytes.
pub fn split_range(range: Range<u64>, chunk: u64) -> Vec<Range<u64>> {
    let chunk = chunk.max(1);
    let mut out = Vec::new();
    let mut s = range.start;
    while s < range.end {
        let e = (s + chunk).min(range.end);
        out.push(s..e);
        s = e;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsspec_translation() {
        assert_eq!(
            ByteRange::from_fsspec(None, None, None).unwrap(),
            ByteRange::Full
        );
        assert_eq!(
            ByteRange::from_fsspec(Some(10), None, None).unwrap(),
            ByteRange::From(10)
        );
        assert_eq!(
            ByteRange::from_fsspec(Some(-10), None, None).unwrap(),
            ByteRange::Suffix(10)
        );
        assert_eq!(
            ByteRange::from_fsspec(Some(5), Some(9), None).unwrap(),
            ByteRange::Bounded { start: 5, end: 9 }
        );
        assert_eq!(
            ByteRange::from_fsspec(None, Some(-2), Some(10)).unwrap(),
            ByteRange::Bounded { start: 0, end: 8 }
        );
        assert_eq!(
            ByteRange::from_fsspec(Some(-4), Some(-1), Some(10)).unwrap(),
            ByteRange::Bounded { start: 6, end: 9 }
        );
        assert!(ByteRange::from_fsspec(None, Some(-2), None).is_err());
        assert!(ByteRange::fsspec_needs_size(None, Some(-1)));
        assert!(!ByteRange::fsspec_needs_size(Some(-1), None));
        // start beyond end selects nothing
        assert!(
            ByteRange::from_fsspec(Some(9), Some(5), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn resolve_and_header() {
        assert_eq!(ByteRange::Suffix(4).resolve(10), 6..10);
        assert_eq!(ByteRange::Suffix(40).resolve(10), 0..10);
        assert_eq!(ByteRange::Bounded { start: 8, end: 20 }.resolve(10), 8..10);
        assert_eq!(
            ByteRange::Bounded { start: 0, end: 10 }
                .to_http_header()
                .unwrap(),
            "bytes=0-9"
        );
        assert_eq!(ByteRange::Suffix(5).to_http_header().unwrap(), "bytes=-5");
        assert_eq!(ByteRange::Full.to_http_header(), None);
    }

    #[test]
    fn coalesce_basic() {
        let r = vec![0..10, 100..110, 12..20, 15..18, 5..5];
        let c = coalesce_ranges(&r, 4, 1 << 20);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].range, 0..20);
        assert_eq!(c[0].members, vec![0, 2, 3, 4]);
        assert_eq!(c[1].range, 100..110);
    }

    #[test]
    fn coalesce_respects_max_len() {
        let r = vec![0..10, 10..20, 20..30];
        let c = coalesce_ranges(&r, 0, 20);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].range, 0..20);
        assert_eq!(c[1].range, 20..30);
    }

    #[test]
    fn split() {
        assert_eq!(split_range(0..10, 4), vec![0..4, 4..8, 8..10]);
        assert!(split_range(5..5, 4).is_empty());
    }
}

/// Kani proof harnesses for [`plan_ranges`] (ADR-0004 section 9, step 2;
/// `docs/verification/kani.md`). Compiled only under `cargo kani`. For
/// every input of up to [`kani_proofs::N`] fully symbolic ranges and
/// every symbolic policy they prove: no panic or arithmetic overflow;
/// every non-empty index is in exactly one group and every empty index in
/// exactly one group under `AttachToFirst` and in none under `Drop`; each
/// member lies within its group; groups are sorted by start; a group of
/// more than one non-empty range spans at most `max_len`.
#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Ranges per input. Three is the smallest size with a merge followed
    /// by a decision on a third range (F-a0-003 needs three).
    pub(super) const N: usize = 3;

    fn any_range() -> Range<u64> {
        kani::any::<u64>()..kani::any::<u64>()
    }

    fn any_policy() -> RangePolicy {
        RangePolicy {
            gap: kani::any(),
            max_len: kani::any(),
            guard: if kani::any() {
                AmplificationGuard::Off
            } else {
                AmplificationGuard::BridgedBytes {
                    min_bridged: kani::any(),
                }
            },
            empties: if kani::any() {
                EmptyRanges::AttachToFirst
            } else {
                EmptyRanges::Drop
            },
        }
    }

    fn check(ranges: &[Range<u64>], p: &RangePolicy) {
        let out = plan_ranges(ranges, p);
        let mut seen = [0u8; N];
        let mut prev_start = 0u64;
        for g in &out {
            assert!(g.range.start >= prev_start, "groups sorted by start");
            prev_start = g.range.start;
            let mut live = 0usize;
            for &i in &g.members {
                assert!(i < ranges.len());
                seen[i] += 1;
                let r = &ranges[i];
                if r.end > r.start {
                    live += 1;
                    assert!(g.range.start <= r.start && r.end <= g.range.end);
                }
            }
            assert!(!g.members.is_empty());
            if live > 1 {
                assert!(g.range.end - g.range.start <= p.max_len);
            }
        }
        for (i, r) in ranges.iter().enumerate() {
            let want = if r.end > r.start || p.empties == EmptyRanges::AttachToFirst {
                1
            } else {
                0
            };
            assert!(seen[i] == want, "each index in exactly one group");
        }
        kani::cover!(out.iter().any(|g| g.members.len() > 1), "a merge");
        kani::cover!(out.len() > 1, "a split");
        kani::cover!(
            p.guard != AmplificationGuard::Off
                && out.len() > 1
                && out.iter().any(|g| g.members.len() > 1),
            "guarded merge and split"
        );
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn plan_ranges_three() {
        let ranges = [any_range(), any_range(), any_range()];
        check(&ranges, &any_policy());
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn plan_ranges_two() {
        let ranges = [any_range(), any_range()];
        check(&ranges, &any_policy());
    }
}
