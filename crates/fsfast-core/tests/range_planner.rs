//! ADR-0004 step 2: the one range planner (`plan_ranges` + `RangePolicy`)
//! produces exactly what the two historical coalescing rules produced.
//!
//! The oracles below are verbatim copies of the functions the planner
//! replaced (`fsfast_core::coalesce_ranges` and fsfast-py's private
//! `ops::plan_ranges`, as of the commit before ADR-0004 step 2), with one
//! instrumented change in the fsfast-py copy: `*useful + want` and
//! `*useful += want` use `checked_add` and the oracle returns `None` when
//! they overflow. The old code panicked there in debug builds and wrapped
//! in release builds (F-a0-015); the planner saturates instead, so the two
//! are compared on every input on which the old code did not overflow, and
//! the overflow inputs are pinned by unit tests at the bottom.

use std::ops::Range;

use fsfast_core::fs::IoHints;
use fsfast_core::{
    AmplificationGuard, CoalescedRange, EmptyRanges, RangePolicy, coalesce_ranges, plan_ranges,
};
use proptest::prelude::*;

// ---- oracles: the pre-planner functions --------------------------------

/// Verbatim copy of `fsfast_core::coalesce_ranges` before step 2.
fn old_coalesce_ranges(ranges: &[Range<u64>], max_gap: u64, max_len: u64) -> Vec<CoalescedRange> {
    let mut order: Vec<usize> = (0..ranges.len())
        .filter(|&i| ranges[i].end > ranges[i].start)
        .collect();
    order.sort_by_key(|&i| (ranges[i].start, ranges[i].end));

    let mut out: Vec<CoalescedRange> = Vec::new();
    for i in order {
        let r = &ranges[i];
        if let Some(last) = out.last_mut() {
            let gap_ok = r.start <= last.range.end.saturating_add(max_gap);
            let new_end = last.range.end.max(r.end);
            let len_ok = new_end - last.range.start <= max_len;
            if gap_ok && len_ok {
                last.range.end = new_end;
                last.members.push(i);
                continue;
            }
        }
        out.push(CoalescedRange {
            range: r.clone(),
            members: vec![i],
        });
    }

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
    out
}

const MIN_BRIDGED_GAP: u64 = 64 << 10;

/// Copy of fsfast-py's `ops::plan_ranges` before step 2; `None` where the
/// original overflowed `useful + want` (see the module doc).
fn old_py_plan_ranges(
    ranges: &[Range<u64>],
    gap: u64,
    max_len: u64,
) -> Option<Vec<(Range<u64>, Vec<usize>)>> {
    let mut order: Vec<usize> = (0..ranges.len())
        .filter(|&i| ranges[i].end > ranges[i].start)
        .collect();
    order.sort_by_key(|&i| (ranges[i].start, ranges[i].end));
    let max_len = max_len.max(1);
    // (range, members, requested bytes)
    let mut out: Vec<(Range<u64>, Vec<usize>, u64)> = Vec::new();
    for i in order {
        let r = &ranges[i];
        let want = r.end - r.start;
        if let Some((g, members, useful)) = out.last_mut() {
            let hole = r.start.saturating_sub(g.end);
            let new_end = g.end.max(r.end);
            // `&&` short-circuits exactly as the original did.
            let bridged =
                hole <= gap && hole <= useful.checked_add(want)?.max(MIN_BRIDGED_GAP.min(gap));
            if bridged && new_end - g.start <= max_len {
                g.end = new_end;
                members.push(i);
                *useful = useful.checked_add(want)?;
                continue;
            }
        }
        out.push((r.clone(), vec![i], want));
    }
    Some(out.into_iter().map(|(r, m, _)| (r, m)).collect())
}

fn hints(gap: u64, max: u64) -> IoHints {
    IoHints {
        coalesce_gap: gap,
        max_coalesced: max,
        ..IoHints::default()
    }
}

fn as_pairs(g: Vec<CoalescedRange>) -> Vec<(Range<u64>, Vec<usize>)> {
    g.into_iter().map(|c| (c.range, c.members)).collect()
}

// ---- generators --------------------------------------------------------

/// One range: small offsets (dense, overlapping, duplicates), large
/// offsets, empty and inverted ranges, and `u64::MAX`-ended ranges.
fn range() -> impl Strategy<Value = Range<u64>> {
    prop_oneof![
        4 => (0u64..200, 0u64..40).prop_map(|(s, l)| s..s + l),
        3 => (0u64..(64 << 20), 0u64..(4 << 20)).prop_map(|(s, l)| s..s + l),
        1 => (0u64..200).prop_map(|s| s..s),
        1 => (1u64..200, 0u64..200).prop_map(|(s, e)| s..e.min(s - 1)),
        1 => (0u64..200).prop_map(|s| s..u64::MAX),
        1 => (0u64..4).prop_map(|d| u64::MAX - d..u64::MAX),
        1 => any::<(u64, u64)>().prop_map(|(a, b)| a..b),
    ]
}

fn ranges() -> impl Strategy<Value = Vec<Range<u64>>> {
    prop::collection::vec(range(), 0..24)
}

fn gap() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0u64),
        0u64..64,
        Just(MIN_BRIDGED_GAP),
        Just(MIN_BRIDGED_GAP + 1),
        Just(1 << 20),
        0u64..(8 << 20),
        Just(u64::MAX),
    ]
}

fn max_len() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0u64),
        Just(1u64),
        1u64..200,
        Just(150_000u64),
        Just(32 << 20),
        1u64..(64 << 20),
        Just(u64::MAX),
    ]
}

// ---- structural properties (ADR-0004 section 3) ------------------------

/// The properties both rules guarantee; `guard` adds the bridged-bytes
/// bound. Returns a description of the first violation.
fn check_structure(
    ranges: &[Range<u64>],
    groups: &[CoalescedRange],
    p: &RangePolicy,
) -> Result<(), String> {
    let mut seen = vec![0u32; ranges.len()];
    let mut prev_start = 0u64;
    for (gi, g) in groups.iter().enumerate() {
        if g.range.start < prev_start {
            return Err(format!("group {gi} not sorted by start"));
        }
        prev_start = g.range.start;
        let live: Vec<usize> = g
            .members
            .iter()
            .copied()
            .filter(|&i| ranges[i].end > ranges[i].start)
            .collect();
        for &i in &g.members {
            seen[i] += 1;
        }
        if live.len() > 1 && g.range.end - g.range.start > p.max_len {
            return Err(format!("group {gi} longer than max_len"));
        }
        // Members are pushed in sorted order; walk them as the planner did.
        let mut end = 0;
        let mut useful = 0u64;
        for (k, &i) in live.iter().enumerate() {
            let r = &ranges[i];
            if r.start < g.range.start || r.end > g.range.end {
                return Err(format!("member {i} outside group {gi}"));
            }
            if k > 0 {
                let hole = r.start.saturating_sub(end);
                if hole > p.gap {
                    return Err(format!("hole {hole} > gap in group {gi}"));
                }
                if let AmplificationGuard::BridgedBytes { min_bridged } = p.guard {
                    let want = r.end - r.start;
                    if hole > useful.saturating_add(want).max(min_bridged.min(p.gap)) {
                        return Err(format!("guard violated in group {gi}"));
                    }
                }
                end = end.max(r.end);
                useful = useful.saturating_add(r.end - r.start);
            } else {
                end = r.end;
                useful = r.end - r.start;
            }
        }
        if let Some(&first) = live.first()
            && (g.range.start != ranges[first].start || g.range.end != end)
        {
            return Err(format!("group {gi} range is not its members' hull"));
        }
    }
    for (i, r) in ranges.iter().enumerate() {
        let want = match (r.end > r.start, p.empties) {
            (true, _) => 1,
            (false, EmptyRanges::AttachToFirst) => 1,
            (false, EmptyRanges::Drop) => 0,
        };
        if seen[i] != want {
            return Err(format!("index {i} in {} groups, want {want}", seen[i]));
        }
    }
    Ok(())
}

proptest! {
    // Rejections: `guarded_equals_old_py` discards the inputs on which the
    // old function overflowed (about a third: every open-ended range that
    // shares a group with another range); the rest still reach 4096 cases.
    #![proptest_config(ProptestConfig {
        cases: 4096,
        max_global_rejects: 1 << 16,
        ..ProptestConfig::default()
    })]

    /// `coalesce_ranges` (now the wrapper) is the old function, for every
    /// `max_len` including 0.
    #[test]
    fn coalesce_wrapper_equals_old(r in ranges(), g in gap(), m in max_len()) {
        prop_assert_eq!(coalesce_ranges(&r, g, m), old_coalesce_ranges(&r, g, m));
    }

    /// `RangePolicy::plain(h)` is exactly what the core default
    /// `read_ranges`, GCS, local and fsfast-py's plain count computed:
    /// `coalesce_ranges(r, gap, max_coalesced.max(1))`.
    #[test]
    fn plain_equals_old_call_sites(r in ranges(), g in gap(), m in max_len()) {
        let h = hints(g, m);
        prop_assert_eq!(
            plan_ranges(&r, &RangePolicy::plain(&h)),
            old_coalesce_ranges(&r, h.coalesce_gap, h.max_coalesced.max(1))
        );
    }

    /// `RangePolicy::guarded(h)` is fsfast-py's old `plan_ranges` wherever
    /// that did not overflow.
    #[test]
    fn guarded_equals_old_py(r in ranges(), g in gap(), m in max_len()) {
        let h = hints(g, m);
        let old = old_py_plan_ranges(&r, h.coalesce_gap, h.max_coalesced);
        prop_assume!(old.is_some());
        prop_assert_eq!(as_pairs(plan_ranges(&r, &RangePolicy::guarded(&h))), old.unwrap());
    }

    /// The section 3 properties of both rules (and not the false "guarded
    /// groups lie within plain groups" invariant, F-a0-003).
    #[test]
    fn structure_holds(r in ranges(), g in gap(), m in max_len(), guarded: bool, drop: bool) {
        let p = RangePolicy {
            gap: g,
            max_len: m,
            guard: if guarded {
                AmplificationGuard::BridgedBytes { min_bridged: MIN_BRIDGED_GAP }
            } else {
                AmplificationGuard::Off
            },
            empties: if drop { EmptyRanges::Drop } else { EmptyRanges::AttachToFirst },
        };
        let out = plan_ranges(&r, &p);
        if let Err(e) = check_structure(&r, &out, &p) {
            return Err(TestCaseError::fail(format!("{e}: {out:?}")));
        }
    }

    /// When `gap <= min_bridged` the guard never binds: the guarded plan is
    /// the plain plan without the empty ranges.
    #[test]
    fn small_gap_guard_is_plain(r in ranges(), g in 0u64..=MIN_BRIDGED_GAP, m in max_len()) {
        let h = hints(g, m);
        let mut plain = plan_ranges(&r, &RangePolicy::plain(&h));
        for c in &mut plain {
            c.members.retain(|&i| r[i].end > r[i].start);
        }
        plain.retain(|c| !c.members.is_empty());
        prop_assert_eq!(plan_ranges(&r, &RangePolicy::guarded(&h)), plain);
    }
}

#[test]
fn max_len_zero_never_merges() {
    let r = [0..1, 0..1, 1..2];
    let out = coalesce_ranges(&r, 10, 0);
    assert_eq!(out.len(), 3);
    assert_eq!(out, old_coalesce_ranges(&r, 10, 0));
    // The hint constructors clamp to 1: two identical 1-byte ranges merge.
    let p = RangePolicy::plain(&hints(10, 0));
    assert_eq!(p.max_len, 1);
    assert_eq!(plan_ranges(&r[..2], &p).len(), 1);
}

#[test]
fn f_a0_003_guarded_may_cross_plain_groups() {
    let h = hints(1 << 20, 150_000);
    let r = [0..1, 100_000..100_001, 140_000..160_000];
    let members =
        |g: Vec<CoalescedRange>| -> Vec<Vec<usize>> { g.into_iter().map(|c| c.members).collect() };
    assert_eq!(
        members(plan_ranges(&r, &RangePolicy::plain(&h))),
        vec![vec![0, 1], vec![2]]
    );
    assert_eq!(
        members(plan_ranges(&r, &RangePolicy::guarded(&h))),
        vec![vec![0], vec![1, 2]]
    );
}

/// F-a0-015: the old fsfast-py planner computed `useful + want` with plain
/// `+`. Two open-ended ranges (`end == u64::MAX`, what `cat_ranges` gets
/// for `end=None`) overflow it: a debug build panicked inside
/// `read_ranges_guarded` before it even checked for open-ended ranges.
#[test]
fn f_a0_015_open_ended_ranges_do_not_overflow() {
    let h = hints(1 << 20, 32 << 20);
    let r = [0..u64::MAX, 0..u64::MAX];
    assert_eq!(
        old_py_plan_ranges(&r, h.coalesce_gap, h.max_coalesced),
        None
    );
    let out = plan_ranges(&r, &RangePolicy::guarded(&h));
    assert_eq!(
        as_pairs(out),
        vec![(0..u64::MAX, vec![0]), (0..u64::MAX, vec![1])]
    );
}

/// F-a0-015: where the old code wrapped (release builds), a group whose
/// requested bytes exceed `u64::MAX` got a tiny budget and refused a hole
/// the rule bridges; the planner saturates. Only reachable with `max_len`
/// near 2^63, which no backend's hints use.
#[test]
fn f_a0_015_saturating_budget() {
    let big = (1u64 << 63) + 1;
    let r = [0..big, 0..big, big + 1_000_000..big + 1_000_001];
    let p = RangePolicy::guarded(&hints(1 << 20, u64::MAX));
    let out = plan_ranges(&r, &p);
    assert_eq!(out.len(), 1, "{out:?}");
    // The release-build (wrapping) result split it in two.
    assert_eq!(old_py_plan_ranges(&r, 1 << 20, u64::MAX), None);
}
