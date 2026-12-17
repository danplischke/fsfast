//! Loop 7, the readahead maximum (PLAN §4.9 loop 7, decision D-8).
//!
//! Formula-driven, not probed: the target window is `2 x r1 x TTFB`
//! (twice the bandwidth-delay product of one connection), rounded up to
//! MiB. Readahead fetches are speculative and so app-limited by the A0b
//! rule; the transport-level paired test cannot judge them. A window below
//! `request_size` would also shrink chunks and break R_max, so in A1a the
//! lower bound is today's default (see [`ra_bounds`]): the loop only raises
//! readahead on long fat links.

use super::bounds::KnobBounds;
use super::decision::Reason;
use super::objective::Preset;
use super::observe::Micros;

const MIB: u64 = 1 << 20;

/// One-step hysteresis: the target must differ from the current value by
/// more than this factor (a ladder step).
const HYSTERESIS: f64 = 1.25;

/// What [`ReadaheadCtl::on_size_epoch`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaDecision {
    /// Leave the maximum where it is.
    Hold(Reason),
    /// Move the maximum.
    Set {
        /// The new maximum, in bytes.
        to: u64,
        /// Always [`Reason::Formula`].
        reason: Reason,
    },
}

/// The readahead-maximum controller (stateless: the formula is a function of
/// the estimators).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadaheadCtl;

impl ReadaheadCtl {
    /// `2 x r1 x ttfb_min` bytes, rounded up to a whole MiB and clamped to
    /// `bounds`. `r1` is the single-connection rate in bytes per second.
    pub fn target(r1_bytes_per_sec: f64, ttfb_min: Micros, bounds: KnobBounds) -> u64 {
        let raw = 2.0 * r1_bytes_per_sec * ttfb_min.as_secs_f64();
        let mibs = if raw > 0.0 {
            (raw / MIB as f64).ceil() as u64
        } else {
            0
        };
        bounds.clamp(mibs.saturating_mul(MIB).max(MIB))
    }

    /// One size epoch. `r1` must be a confident single-connection rate.
    pub fn on_size_epoch(
        cur: u64,
        r1: Option<f64>,
        ttfb_min: Option<Micros>,
        bounds: KnobBounds,
    ) -> RaDecision {
        if bounds.is_pinned() {
            return RaDecision::Hold(Reason::Pinned);
        }
        let (Some(r1), Some(ttfb)) = (r1, ttfb_min) else {
            return RaDecision::Hold(Reason::NoSamples);
        };
        let to = Self::target(r1, ttfb, bounds);
        if to == cur {
            return RaDecision::Hold(Reason::Formula);
        }
        // A value outside the bounds (a ceiling or floor that moved) is
        // pulled in whatever the hysteresis says.
        if cur > 0 && bounds.contains(cur) {
            let ratio = to as f64 / cur as f64;
            if ratio.ln().abs() <= HYSTERESIS.ln() {
                return RaDecision::Hold(Reason::Formula);
            }
        }
        RaDecision::Set {
            to,
            reason: Reason::Formula,
        }
    }
}

/// The bounds loop 7 works in. `resolved` are the bounds of
/// [`Knob::ReadaheadMax`] from [`KnobBounds::resolve`]; the lower bound is
/// raised to `default` (to `max(1 MiB, request_size)` under
/// [`Preset::Cost`]) so the tuner never shrinks readahead below today's
/// value or below one request. A pinned knob, and bounds from an explicit
/// `autotune_bounds` (`explicit`), are returned as given. The raised lower
/// bound never exceeds `resolved.hi`.
pub fn ra_bounds(
    default: u64,
    request_size: u64,
    preset: Option<Preset>,
    explicit: bool,
    resolved: KnobBounds,
) -> KnobBounds {
    if resolved.is_pinned() || explicit {
        return resolved;
    }
    let floor = if preset == Some(Preset::Cost) {
        MIB.max(request_size)
    } else {
        default
    };
    KnobBounds {
        lo: floor.max(resolved.lo).min(resolved.hi),
        hi: resolved.hi,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proptest_cases;

    const B: KnobBounds = KnobBounds {
        lo: MIB,
        hi: 128 * MIB,
    };

    #[test]
    fn formula_is_2_r1_ttfb_rounded_to_mib() {
        // 100 MB/s x 50 ms x 2 = 10 MB = 9.54 MiB -> 10 MiB.
        let t = ReadaheadCtl::target(100e6, Micros(50_000), B);
        assert_eq!(t, 10 * MIB);
        // Exactly 8 MiB stays 8 MiB.
        let t = ReadaheadCtl::target(8.0 * MIB as f64 / 2.0, Micros(1_000_000), B);
        assert_eq!(t, 8 * MIB);
        // Just above rounds up.
        let t = ReadaheadCtl::target(8.0 * MIB as f64 / 2.0 + 1.0, Micros(1_000_000), B);
        assert_eq!(t, 9 * MIB);
    }

    #[test]
    fn clamped_to_bounds() {
        assert_eq!(ReadaheadCtl::target(1e12, Micros(1_000_000), B), 128 * MIB);
        assert_eq!(ReadaheadCtl::target(1.0, Micros(1), B), MIB);
        assert_eq!(ReadaheadCtl::target(f64::NAN, Micros(1), B), MIB);
        assert_eq!(
            ReadaheadCtl::target(f64::INFINITY, Micros(10), B),
            128 * MIB
        );
        let nb = KnobBounds {
            lo: 16 * MIB,
            hi: 32 * MIB,
        };
        assert_eq!(ReadaheadCtl::target(1e6, Micros(1_000), nb), 16 * MIB);
    }

    #[test]
    fn holds_without_confident_r1() {
        let cur = 64 * MIB;
        assert_eq!(
            ReadaheadCtl::on_size_epoch(cur, None, Some(Micros(50_000)), B),
            RaDecision::Hold(Reason::NoSamples)
        );
        assert_eq!(
            ReadaheadCtl::on_size_epoch(cur, Some(1e9), None, B),
            RaDecision::Hold(Reason::NoSamples)
        );
    }

    #[test]
    fn one_step_hysteresis() {
        let cur = 64 * MIB;
        // target 64 MiB * 1.25 exactly: hold; just above: set.
        let r1_for = |bytes: f64| bytes / 2.0; // ttfb = 1 s
        let hold = ReadaheadCtl::on_size_epoch(
            cur,
            Some(r1_for(80.0 * MIB as f64)),
            Some(Micros(1_000_000)),
            B,
        );
        assert_eq!(hold, RaDecision::Hold(Reason::Formula));
        let set = ReadaheadCtl::on_size_epoch(
            cur,
            Some(r1_for(81.0 * MIB as f64)),
            Some(Micros(1_000_000)),
            B,
        );
        assert_eq!(
            set,
            RaDecision::Set {
                to: 81 * MIB,
                reason: Reason::Formula
            }
        );
        // Down is symmetric: 64 / 1.25 = 51.2 MiB.
        let down = ReadaheadCtl::on_size_epoch(
            cur,
            Some(r1_for(51.0 * MIB as f64)),
            Some(Micros(1_000_000)),
            B,
        );
        assert!(matches!(down, RaDecision::Set { to, .. } if to == 51 * MIB));
        let hold = ReadaheadCtl::on_size_epoch(
            cur,
            Some(r1_for(52.0 * MIB as f64)),
            Some(Micros(1_000_000)),
            B,
        );
        assert_eq!(hold, RaDecision::Hold(Reason::Formula));
    }

    #[test]
    fn never_below_default_except_under_cost() {
        let default = 64 * MIB;
        for preset in [
            None,
            Some(Preset::Balanced),
            Some(Preset::Throughput),
            Some(Preset::Latency),
        ] {
            let b = ra_bounds(default, 8 * MIB, preset, false, B);
            assert_eq!(b.lo, default, "{preset:?}");
            assert_eq!(b.hi, 128 * MIB);
        }
        let b = ra_bounds(default, 8 * MIB, Some(Preset::Cost), false, B);
        assert_eq!(b.lo, 8 * MIB);
        // A tiny sample does not pull the value below the default.
        let b = ra_bounds(default, 8 * MIB, None, false, B);
        assert_eq!(
            ReadaheadCtl::on_size_epoch(100 * MIB, Some(1.0), Some(Micros(1)), b),
            RaDecision::Set {
                to: default,
                reason: Reason::Formula
            }
        );
        // A user ceiling below the default wins.
        let ceil = KnobBounds {
            lo: MIB,
            hi: 16 * MIB,
        };
        assert_eq!(ra_bounds(default, 8 * MIB, None, false, ceil).lo, 16 * MIB);
        // Explicit bounds are respected as given.
        let explicit = KnobBounds {
            lo: 2 * MIB,
            hi: 32 * MIB,
        };
        assert_eq!(ra_bounds(default, 8 * MIB, None, true, explicit), explicit);
    }

    #[test]
    fn explicit_range_with_a_one_mib_floor_is_kept() {
        let explicit = KnobBounds {
            lo: MIB,
            hi: 32 * MIB,
        };
        assert_eq!(ra_bounds(64 * MIB, 8 * MIB, None, true, explicit), explicit);
        assert_eq!(
            ra_bounds(64 * MIB, 8 * MIB, Some(Preset::Cost), true, explicit),
            explicit
        );
        // The same numbers as a default or ceiling are raised to the default
        // (here capped by the ceiling).
        assert_eq!(
            ra_bounds(64 * MIB, 8 * MIB, None, false, explicit),
            KnobBounds {
                lo: 32 * MIB,
                hi: 32 * MIB
            }
        );
    }

    #[test]
    fn a_current_value_outside_the_bounds_is_pulled_in() {
        let strong = Some(1e12);
        let ttfb = Some(Micros(1_000_000));
        let b = KnobBounds {
            lo: MIB,
            hi: 60 * MIB,
        };
        assert_eq!(
            ReadaheadCtl::on_size_epoch(64 * MIB, strong, ttfb, b),
            RaDecision::Set {
                to: 60 * MIB,
                reason: Reason::Formula
            }
        );
        let b = KnobBounds {
            lo: 64 * MIB,
            hi: 128 * MIB,
        };
        // Target equals the floor-clamped value; 60 MiB is below the floor
        // and within hysteresis of nothing useful.
        assert_eq!(
            ReadaheadCtl::on_size_epoch(60 * MIB, Some(1.0), Some(Micros(1)), b),
            RaDecision::Set {
                to: 64 * MIB,
                reason: Reason::Formula
            }
        );
        // Inside the bounds the hysteresis still applies.
        let b = KnobBounds {
            lo: MIB,
            hi: 128 * MIB,
        };
        assert_eq!(
            ReadaheadCtl::on_size_epoch(64 * MIB, Some(40.0 * MIB as f64), ttfb, b),
            RaDecision::Hold(Reason::Formula)
        );
    }

    #[test]
    fn never_below_request_size_under_cost() {
        let b = ra_bounds(8 * MIB, 4 * MIB, Some(Preset::Cost), false, B);
        assert_eq!(b.lo, 4 * MIB);
        let b = ra_bounds(8 * MIB, 0, Some(Preset::Cost), false, B);
        assert_eq!(b.lo, MIB);
        let b = ra_bounds(8 * MIB, 64 * MIB, Some(Preset::Cost), false, B);
        assert_eq!(b.lo, 64 * MIB);
        // Never above the ceiling.
        let b = ra_bounds(8 * MIB, 200 * MIB, Some(Preset::Cost), false, B);
        assert_eq!(b.lo, 128 * MIB);
    }

    #[test]
    fn pinned_holds() {
        let p = KnobBounds::exact(32 * MIB);
        assert_eq!(
            ReadaheadCtl::on_size_epoch(32 * MIB, Some(1e12), Some(Micros(1_000_000)), p),
            RaDecision::Hold(Reason::Pinned)
        );
        assert_eq!(ra_bounds(64 * MIB, 8 * MIB, None, false, p), p);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(proptest_cases(256)))]

        #[test]
        fn decisions_stay_in_bounds(
            cur in 0u64..(1u64 << 40),
            r1 in proptest::option::of(0.0f64..1e12),
            ttfb in proptest::option::of(0u64..60_000_000),
            lo in 1u64..(64 * MIB),
            span in 0u64..(64 * MIB),
        ) {
            let b = KnobBounds { lo, hi: lo + span };
            if let RaDecision::Set { to, .. } =
                ReadaheadCtl::on_size_epoch(cur, r1, ttfb.map(Micros), b)
            {
                prop_assert!(b.contains(to));
            }
        }
    }
}
