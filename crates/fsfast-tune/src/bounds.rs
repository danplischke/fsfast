//! Per-knob bounds: the hard safety caps, user pins and ceilings, and the
//! `autotune_bounds` override (PLAN §4.9 safety rules 1 and 2, ADR-0004 §6).

use super::pins::{Knob, KnobSource};

const MIB: u64 = 1 << 20;

/// The hard caps `(lo, hi)` the tuner never leaves for `knob`, if it has
/// any (safety rule 2). A knob without hard caps is only tunable through
/// explicit bounds.
pub fn hard_caps(knob: Knob) -> Option<(u64, u64)> {
    match knob {
        Knob::EndpointConcurrency => Some((1, 256)),
        Knob::RequestSize => Some((4 * MIB, 64 * MIB)),
        Knob::CoalesceGap => Some((0, 8 * MIB)),
        Knob::ReadaheadMax => Some((MIB, 128 * MIB)),
        Knob::SftpMaxInflight => Some((2, 256)),
        _ => None,
    }
}

/// The closed interval `[lo, hi]` the tuner may choose a knob's value in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnobBounds {
    /// Lowest allowed value.
    pub lo: u64,
    /// Highest allowed value.
    pub hi: u64,
}

impl KnobBounds {
    /// Bounds that allow exactly `value`.
    pub fn exact(value: u64) -> Self {
        KnobBounds {
            lo: value,
            hi: value,
        }
    }

    /// Whether the tuner may not move the knob at all.
    pub fn is_pinned(&self) -> bool {
        self.lo == self.hi
    }

    /// `v` limited to `[lo, hi]`.
    pub fn clamp(&self, v: u64) -> u64 {
        v.max(self.lo).min(self.hi)
    }

    /// Whether `v` is inside the bounds.
    pub fn contains(&self, v: u64) -> bool {
        (self.lo..=self.hi).contains(&v)
    }

    /// The bounds of `knob` whose current (user or default) value is
    /// `value`, set by `source`:
    ///
    /// * `kill` (autotune off) or [`KnobSource::UserPinned`]: exactly `value`;
    /// * [`KnobSource::UserCeiling`]: `[min(hard lo, value), value]`; a user
    ///   value above the hard cap is honoured as the ceiling;
    /// * otherwise the hard caps, or exactly `value` for a knob without any;
    /// * `explicit` (`autotune_bounds`) replaces all of these except `kill`
    ///   and is used as given (swapped if `lo > hi`).
    pub fn resolve(
        knob: Knob,
        value: u64,
        source: KnobSource,
        explicit: Option<(u64, u64)>,
        kill: bool,
    ) -> KnobBounds {
        if kill {
            return KnobBounds::exact(value);
        }
        if let Some((lo, hi)) = explicit {
            return KnobBounds {
                lo: lo.min(hi),
                hi: lo.max(hi),
            };
        }
        match source {
            KnobSource::UserPinned => KnobBounds::exact(value),
            KnobSource::UserCeiling => {
                let lo = hard_caps(knob).map_or(value, |(lo, _)| lo.min(value));
                KnobBounds { lo, hi: value }
            }
            KnobSource::Default | KnobSource::Profile | KnobSource::Online => match hard_caps(knob)
            {
                Some((lo, hi)) => KnobBounds { lo, hi },
                None => KnobBounds::exact(value),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn hard_caps_table() {
        assert_eq!(hard_caps(Knob::EndpointConcurrency), Some((1, 256)));
        assert_eq!(hard_caps(Knob::RequestSize), Some((4 * MIB, 64 * MIB)));
        assert_eq!(hard_caps(Knob::CoalesceGap), Some((0, 8 * MIB)));
        assert_eq!(hard_caps(Knob::ReadaheadMax), Some((MIB, 128 * MIB)));
        assert_eq!(hard_caps(Knob::SftpMaxInflight), Some((2, 256)));
        assert_eq!(hard_caps(Knob::PartSize), None);
    }

    #[test]
    fn pinned_and_kill_are_exact() {
        let p = KnobBounds::resolve(
            Knob::RequestSize,
            8 * MIB,
            KnobSource::UserPinned,
            None,
            false,
        );
        assert_eq!(p, KnobBounds::exact(8 * MIB));
        assert!(p.is_pinned());
        for src in [
            KnobSource::Default,
            KnobSource::Profile,
            KnobSource::Online,
            KnobSource::UserCeiling,
            KnobSource::UserPinned,
        ] {
            let k = KnobBounds::resolve(Knob::EndpointConcurrency, 32, src, Some((2, 64)), true);
            assert_eq!(k, KnobBounds::exact(32), "{src:?}");
        }
        let d = KnobBounds::resolve(
            Knob::EndpointConcurrency,
            32,
            KnobSource::Default,
            None,
            false,
        );
        assert_eq!(d, KnobBounds { lo: 1, hi: 256 });
        assert!(!d.is_pinned());
        // A knob without hard caps stays exact.
        let n = KnobBounds::resolve(Knob::PartSize, 8 * MIB, KnobSource::Online, None, false);
        assert_eq!(n, KnobBounds::exact(8 * MIB));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn ceiling_never_exceeds_user_value(idx in 0usize..Knob::ALL.len(), value in 0u64..1_000_000_000) {
            let knob = Knob::ALL[idx];
            let b = KnobBounds::resolve(knob, value, KnobSource::UserCeiling, None, false);
            prop_assert_eq!(b.hi, value);
            prop_assert!(b.lo <= b.hi);
            prop_assert!(b.contains(b.clamp(u64::MAX)));
            prop_assert!(b.clamp(u64::MAX) <= value);
        }

        #[test]
        fn clamp_stays_inside(
            idx in 0usize..Knob::ALL.len(),
            value in 0u64..1_000_000_000,
            v in any::<u64>(),
            src in 0usize..5,
            explicit in proptest::option::of((0u64..1000, 0u64..1000)),
            kill in any::<bool>(),
        ) {
            let source = [
                KnobSource::Default,
                KnobSource::Profile,
                KnobSource::Online,
                KnobSource::UserPinned,
                KnobSource::UserCeiling,
            ][src];
            let b = KnobBounds::resolve(Knob::ALL[idx], value, source, explicit, kill);
            prop_assert!(b.lo <= b.hi);
            let c = b.clamp(v);
            prop_assert!(b.contains(c));
            prop_assert_eq!(b.clamp(c), c);
        }
    }

    #[test]
    fn user_value_outside_cap_is_honoured() {
        // 512 connections is above the hard cap of 256: the user's value is
        // the ceiling, the floor stays the hard floor.
        let b = KnobBounds::resolve(
            Knob::EndpointConcurrency,
            512,
            KnobSource::UserCeiling,
            None,
            false,
        );
        assert_eq!(b, KnobBounds { lo: 1, hi: 512 });
        // Below the hard floor: the floor drops to the value.
        let b = KnobBounds::resolve(Knob::RequestSize, MIB, KnobSource::UserCeiling, None, false);
        assert_eq!(b, KnobBounds::exact(MIB));
        // Exactly pinned values outside the caps are honoured too.
        let b = KnobBounds::resolve(
            Knob::ReadaheadMax,
            256 * MIB,
            KnobSource::UserPinned,
            None,
            false,
        );
        assert_eq!(b, KnobBounds::exact(256 * MIB));
    }

    #[test]
    fn explicit_bounds_override() {
        let e = Some((4, 16));
        for src in [
            KnobSource::Default,
            KnobSource::UserPinned,
            KnobSource::UserCeiling,
            KnobSource::Online,
        ] {
            let b = KnobBounds::resolve(Knob::EndpointConcurrency, 32, src, e, false);
            assert_eq!(b, KnobBounds { lo: 4, hi: 16 }, "{src:?}");
        }
        // Equal bounds pin the knob.
        let b = KnobBounds::resolve(
            Knob::CoalesceGap,
            0,
            KnobSource::Default,
            Some((7, 7)),
            false,
        );
        assert!(b.is_pinned());
        // Used as given even outside the hard caps.
        let b = KnobBounds::resolve(
            Knob::EndpointConcurrency,
            8,
            KnobSource::Default,
            Some((1, 1000)),
            false,
        );
        assert_eq!(b.hi, 1000);
    }

    #[test]
    fn knob_from_name_round_trips() {
        for k in Knob::ALL {
            assert_eq!(Knob::from_name(k.name()), Some(k));
        }
    }
}
