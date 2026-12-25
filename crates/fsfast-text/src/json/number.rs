//! The numbers of a tree.

use std::fmt;

/// A JSON number: exact when it is an integer that fits `u64` or `i64`, else
/// an `f64`. It is never NaN or infinite, which JSON cannot write (RFC 8259,
/// 6).
///
/// `1` and `1.0` are different numbers, and `-0` is a float: an integer has
/// no negative zero.
#[derive(Clone, Copy, PartialEq)]
pub struct Number(pub(super) Repr);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Repr {
    /// Zero and above.
    Pos(u64),
    /// Below zero.
    Neg(i64),
    /// Finite.
    Float(f64),
}

impl Number {
    /// The number `value`, or `None` when it is NaN or infinite.
    pub fn from_f64(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self(Repr::Float(value)))
    }

    /// The value, when it is an integer that fits.
    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            Repr::Pos(n) => Some(n),
            Repr::Neg(_) | Repr::Float(_) => None,
        }
    }

    /// The value, when it is an integer that fits.
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            Repr::Pos(n) => i64::try_from(n).ok(),
            Repr::Neg(n) => Some(n),
            Repr::Float(_) => None,
        }
    }

    /// The value as the nearest `f64`. Always `Some`, which is the signature
    /// callers of `serde_json` expect.
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self.0 {
            Repr::Pos(n) => n as f64,
            Repr::Neg(n) => n as f64,
            Repr::Float(f) => f,
        })
    }
}

impl From<u64> for Number {
    fn from(n: u64) -> Self {
        Self(Repr::Pos(n))
    }
}

impl From<i64> for Number {
    fn from(n: i64) -> Self {
        Self(u64::try_from(n).map_or(Repr::Neg(n), Repr::Pos))
    }
}

/// The JSON text: decimal digits for an integer, and the shortest text that
/// reads back as the same value for a float, which always has a point or an
/// exponent.
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&super::to_string(&(*self).into()))
    }
}

/// The kind only, as for [`Value`](super::Value).
impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Repr::Pos(_) | Repr::Neg(_) => "Number(integer)",
            Repr::Float(_) => "Number(float)",
        })
    }
}
