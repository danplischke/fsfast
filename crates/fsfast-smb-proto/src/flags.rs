//! [`flag_set!`]: the bit-flag types of the protocol's structures.
//!
//! A flag set is its integer, nothing else. A peer may set bits this crate
//! has no name for, so every bit is kept: `from_bits_retain(x).bits() == x`
//! for every `x`, no operation drops or refuses an unknown bit, and `Debug`
//! shows what no name covers as a hexadecimal rest.

/// Define a set of named bits over an unsigned integer.
///
/// ```text
/// flag_set! {
///     /// Documentation of the type.
///     pub struct LockFlags: u32 {
///         /// Documentation of the flag.
///         const SHARED_LOCK = 0x0000_0001;
///     }
/// }
/// ```
///
/// The type gets the methods and operators this workspace uses, with the
/// meaning they have in the `bitflags` crate (the oracle of the tests below).
/// Add one here when a caller needs it, and to the comparison.
macro_rules! flag_set {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident: $Bits:ty {
            $(
                $(#[$flag_meta:meta])*
                const $FLAG:ident = $value:expr;
            )*
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
        #[repr(transparent)]
        pub struct $Name($Bits);

        impl $Name {
            $(
                $(#[$flag_meta])*
                pub const $FLAG: Self = Self($value);
            )*

            /// No bit set.
            #[inline]
            pub const fn empty() -> Self {
                Self(0)
            }

            /// Every named bit set.
            #[inline]
            pub const fn all() -> Self {
                Self(0 $(| $value)*)
            }

            /// Whether no bit is set, named or not.
            #[inline]
            pub const fn is_empty(&self) -> bool {
                self.0 == 0
            }

            /// The raw value, with the bits that have no name.
            #[inline]
            pub const fn bits(&self) -> $Bits {
                self.0
            }

            /// The set with exactly these bits, named or not.
            #[inline]
            pub const fn from_bits_retain(bits: $Bits) -> Self {
                Self(bits)
            }

            /// Whether every bit of `other` is set (true for an empty
            /// `other`).
            #[inline]
            pub const fn contains(&self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }

            /// Whether any bit of `other` is set.
            #[inline]
            pub const fn intersects(&self, other: Self) -> bool {
                self.0 & other.0 != 0
            }

            /// Set the bits of `other`.
            #[inline]
            pub const fn insert(&mut self, other: Self) {
                self.0 |= other.0;
            }

            /// Clear the bits of `other`.
            #[inline]
            pub const fn remove(&mut self, other: Self) {
                self.0 &= !other.0;
            }

            /// Set the bits of `other` if `on`, else clear them.
            #[inline]
            pub const fn set(&mut self, other: Self, on: bool) {
                if on {
                    self.insert(other);
                } else {
                    self.remove(other);
                }
            }
        }

        impl ::core::ops::BitOr for $Name {
            type Output = Self;

            #[inline]
            fn bitor(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }
        }

        /// The bits of the left operand that are not in the right one.
        impl ::core::ops::Sub for $Name {
            type Output = Self;

            #[inline]
            fn sub(self, other: Self) -> Self {
                Self(self.0 & !other.0)
            }
        }

        impl ::core::ops::BitOrAssign for $Name {
            #[inline]
            fn bitor_assign(&mut self, other: Self) {
                self.insert(other);
            }
        }

        impl ::core::fmt::Debug for $Name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                let names: &[(&str, u64)] =
                    &[$((stringify!($FLAG), Self::$FLAG.0 as u64)),*];
                $crate::flags::debug(f, stringify!($Name), names, self.0 as u64)
            }
        }

        #[cfg(test)]
        impl $Name {
            /// Compare this type with the one `bitflags` makes of the same
            /// definition, for every value `values` gives.
            pub(crate) fn matches_oracle() {
                mod oracle {
                    ::bitflags::bitflags! {
                        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
                        pub struct $Name: $Bits {
                            $(const $FLAG = $value;)*
                        }
                    }
                }
                $crate::flags::tests::compare!($Name, oracle::$Name, $Bits, [$($FLAG),*]);
            }
        }
    };
}
pub(crate) use flag_set;

/// `Name(A | B | 0x80)`: the names in the order of their definition, then the
/// bits that none of them covers; `Name(0x0)` for the empty set.
///
/// A name is printed when all its bits are set and at least one of them is
/// not covered by an earlier name, so a flag of several bits (a mask) is not
/// repeated after the flags inside it.
pub(crate) fn debug(
    f: &mut std::fmt::Formatter<'_>,
    type_name: &str,
    names: &[(&str, u64)],
    bits: u64,
) -> std::fmt::Result {
    let set = std::fmt::from_fn(|f| {
        let mut rest = bits;
        let mut separator = "";
        for &(name, flag) in names {
            if bits & flag == flag && rest & flag != 0 {
                write!(f, "{separator}{name}")?;
                separator = " | ";
                rest &= !flag;
            }
        }
        if rest != 0 || bits == 0 {
            write!(f, "{separator}{rest:#x}")?;
        }
        Ok(())
    });
    f.debug_tuple(type_name).field(&set).finish()
}

#[cfg(test)]
mod spec_tests;

#[cfg(test)]
pub(crate) mod tests {
    use crate::auth::ntlm::NegotiateFlags;
    use crate::fscc::{
        AccessMask, CreateOptions, DispositionFlags, FileAttributes, FsAttributes, RenameFlags,
        ShareAccess,
    };
    use crate::header::HeaderFlags;
    use crate::msg::*;
    use crate::types::{Capabilities, SecurityMode};

    /// Values of a `width`-bit set: all of them up to 16 bits; else 0, the
    /// full set, every pair of bits and its complement, and 2,000 values of a
    /// linear congruential sequence (Knuth's MMIX constants, high bits).
    pub(crate) fn values(width: u32) -> Vec<u64> {
        if width <= 16 {
            return (0..1u64 << width).collect();
        }
        let mask = u64::MAX >> (64 - width);
        let mut v = vec![0, mask];
        for a in 0..width {
            for b in a..width {
                let pair = 1u64 << a | 1u64 << b;
                v.extend([pair, mask & !pair]);
            }
        }
        let mut x = 1u64;
        v.extend((0..2000).map(|_| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            x >> (64 - width)
        }));
        v
    }

    macro_rules! compare {
        ($Ours:ty, $Oracle:ty, $Bits:ty, [$($FLAG:ident),*]) => {{
            type Ours = $Ours;
            type Oracle = $Oracle;
            assert_eq!(Ours::empty().bits(), Oracle::empty().bits());
            assert_eq!(Ours::default().bits(), Oracle::default().bits());
            assert_eq!(Ours::all().bits(), Oracle::all().bits());
            // The other operand: each named flag, nothing, and bits without a
            // name together with bits that have one.
            let mut operands: Vec<$Bits> = vec![0, <$Bits>::MAX, <$Bits>::MAX / 3];
            $(
                assert_eq!(Ours::$FLAG.bits(), Oracle::$FLAG.bits());
                operands.push(Oracle::$FLAG.bits());
            )*
            for v in $crate::flags::tests::values(<$Bits>::BITS) {
                let v = <$Bits>::try_from(v).unwrap();
                let (ours, oracle) = (Ours::from_bits_retain(v), Oracle::from_bits_retain(v));
                assert_eq!(ours.bits(), v);
                assert_eq!(ours.is_empty(), oracle.is_empty(), "{v:#x}");
                assert_eq!(format!("{ours:?}"), format!("{oracle:?}"));
                assert_eq!(format!("{ours:#?}"), format!("{oracle:#?}"));
                for &w in &operands {
                    let (a, b) = (Ours::from_bits_retain(w), Oracle::from_bits_retain(w));
                    assert_eq!(ours.contains(a), oracle.contains(b), "{v:#x} contains {w:#x}");
                    assert_eq!(ours.intersects(a), oracle.intersects(b), "{v:#x} intersects {w:#x}");
                    assert_eq!(ours == a, oracle == b, "{v:#x} == {w:#x}");
                    assert_eq!((ours | a).bits(), (oracle | b).bits(), "{v:#x} | {w:#x}");
                    assert_eq!((ours - a).bits(), (oracle - b).bits(), "{v:#x} - {w:#x}");
                    let apply = |f: fn(&mut Ours, Ours), g: fn(&mut Oracle, Oracle), op| {
                        let (mut x, mut y) = (ours, oracle);
                        f(&mut x, a);
                        g(&mut y, b);
                        assert_eq!(x.bits(), y.bits(), "{v:#x} {op} {w:#x}");
                    };
                    apply(Ours::insert, Oracle::insert, "insert");
                    apply(|x, a| *x |= a, |y, b| *y |= b, "|=");
                    apply(Ours::remove, Oracle::remove, "remove");
                    apply(|x, a| x.set(a, true), |y, b| y.set(b, true), "set");
                    apply(|x, a| x.set(a, false), |y, b| y.set(b, false), "unset");
                }
            }
        }};
    }
    pub(crate) use compare;

    // spec: none
    // The behaviour of the `bitflags` crate, which these types used before. A
    // type missing here fails the build: its `matches_oracle` is dead code.
    #[test]
    fn every_flag_type_behaves_like_bitflags() {
        NegotiateFlags::matches_oracle();
        HeaderFlags::matches_oracle();
        SecurityMode::matches_oracle();
        Capabilities::matches_oracle();
        RenameFlags::matches_oracle();
        DispositionFlags::matches_oracle();
        FsAttributes::matches_oracle();
        FileAttributes::matches_oracle();
        AccessMask::matches_oracle();
        ShareAccess::matches_oracle();
        CreateOptions::matches_oracle();
        ReadFlags::matches_oracle();
        WriteFlags::matches_oracle();
        CloseFlags::matches_oracle();
        LockFlags::matches_oracle();
        LeaseState::matches_oracle();
        QueryDirectoryFlags::matches_oracle();
        CompletionFilter::matches_oracle();
        SessionSetupRequestFlags::matches_oracle();
        SessionFlags::matches_oracle();
        TreeConnectFlags::matches_oracle();
        ShareFlags::matches_oracle();
        ShareCapabilities::matches_oracle();
    }

    // spec: none
    // The text the logs show, written out (the oracle checks the rest).
    #[test]
    fn debug_shows_the_bits_without_a_name() {
        let show = |bits| format!("{:?}", HeaderFlags::from_bits_retain(bits));
        assert_eq!(show(0), "HeaderFlags(0x0)");
        assert_eq!(show(0x9), "HeaderFlags(SERVER_TO_REDIR | SIGNED)");
        assert_eq!(show(0x8000_0008), "HeaderFlags(SIGNED | 0x80000000)");
        // Part of a mask is not the mask.
        assert_eq!(show(0x10), "HeaderFlags(0x10)");
    }
}
