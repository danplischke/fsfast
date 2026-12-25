//! Field values.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use bytes::Bytes;

use crate::types::error;
use crate::validate::is_field_value;

error!(
    /// The octets are no field value: one of them is a control character.
    InvalidHeaderValue,
    "failed to parse header value"
);
error!(
    /// The value is no text: it holds octets above 0x7F.
    ToStrError,
    "failed to convert header to a str"
);

/// Visible ASCII, SP and HTAB: what [`HeaderValue::to_str`] returns.
const fn is_text(b: u8) -> bool {
    matches!(b, b'\t' | 0x20..=0x7e)
}

/// The value of a header field (RFC 9110, 5.5): any octets but control
/// characters. Octets above 0x7F are opaque data.
///
/// Whitespace around a value is kept as given. A clone shares the octets.
#[derive(Clone)]
pub struct HeaderValue {
    octets: Bytes,
    sensitive: bool,
}

impl HeaderValue {
    const fn new(octets: Bytes) -> Self {
        HeaderValue {
            octets,
            sensitive: false,
        }
    }

    /// The value `text`, which must be visible ASCII, SP and HTAB.
    ///
    /// # Panics
    ///
    /// If it is not; in a constant that is a compile-time error.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Self {
        let mut rest = text.as_bytes();
        while let [b, tail @ ..] = rest {
            assert!(is_text(*b), "invalid header value");
            rest = tail;
        }
        Self::new(Bytes::from_static(text.as_bytes()))
    }

    /// The value of the octets `src`, which are copied.
    pub fn from_bytes(src: &[u8]) -> Result<Self, InvalidHeaderValue> {
        if !is_field_value(src) {
            return Err(InvalidHeaderValue::new());
        }
        Ok(Self::new(Bytes::copy_from_slice(src)))
    }

    /// The value of the octets `src`, which are not copied.
    pub fn from_shared(src: Bytes) -> Result<Self, InvalidHeaderValue> {
        if !is_field_value(&src) {
            return Err(InvalidHeaderValue::new());
        }
        Ok(Self::new(src))
    }

    /// The value of `src`, which is copied. Also there as [`FromStr`].
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(src: &str) -> Result<Self, InvalidHeaderValue> {
        Self::from_bytes(src.as_bytes())
    }

    /// The value as text, if it is visible ASCII, SP and HTAB.
    pub fn to_str(&self) -> Result<&str, ToStrError> {
        if !self.octets.iter().all(|b| is_text(*b)) {
            return Err(ToStrError::new());
        }
        std::str::from_utf8(&self.octets).map_err(|_| ToStrError::new())
    }

    /// The octets of the value.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.octets
    }

    /// The octets of the value, shared with it.
    ///
    /// They do not carry the mark of [`HeaderValue::set_sensitive`]: the
    /// `Debug` form of the `Bytes` prints a secret.
    #[must_use]
    pub fn to_shared(&self) -> Bytes {
        self.octets.clone()
    }

    /// The number of octets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.octets.len()
    }

    /// Whether there are no octets.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.octets.is_empty()
    }

    /// Marks the value as a secret, or not: `Debug` prints a secret as
    /// `Sensitive`, and HTTP/2 does not put it into its compression tables.
    /// The mark goes with clones and is ignored by comparisons.
    pub fn set_sensitive(&mut self, sensitive: bool) {
        self.sensitive = sensitive;
    }

    /// Whether the value is marked as a secret.
    #[must_use]
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write;
        if self.sensitive {
            return f.write_str("Sensitive");
        }
        f.write_char('"')?;
        for &b in &self.octets {
            match b {
                b'"' => f.write_str("\\\"")?,
                b if is_text(b) => f.write_char(char::from(b))?,
                b => write!(f, "\\x{b:x}")?,
            }
        }
        f.write_char('"')
    }
}

impl PartialEq for HeaderValue {
    fn eq(&self, other: &Self) -> bool {
        self.octets == other.octets
    }
}

impl Eq for HeaderValue {}

impl Hash for HeaderValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.octets.hash(state);
    }
}

impl PartialEq<str> for HeaderValue {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for HeaderValue {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}

impl PartialEq<String> for HeaderValue {
    fn eq(&self, other: &String) -> bool {
        *self == **other
    }
}

impl FromStr for HeaderValue {
    type Err = InvalidHeaderValue;

    fn from_str(s: &str) -> Result<Self, InvalidHeaderValue> {
        HeaderValue::from_bytes(s.as_bytes())
    }
}

impl TryFrom<&str> for HeaderValue {
    type Error = InvalidHeaderValue;

    fn try_from(s: &str) -> Result<Self, InvalidHeaderValue> {
        HeaderValue::from_bytes(s.as_bytes())
    }
}

/// Without a copy.
impl TryFrom<String> for HeaderValue {
    type Error = InvalidHeaderValue;

    fn try_from(s: String) -> Result<Self, InvalidHeaderValue> {
        HeaderValue::from_shared(s.into())
    }
}

/// Without a copy.
impl TryFrom<Vec<u8>> for HeaderValue {
    type Error = InvalidHeaderValue;

    fn try_from(v: Vec<u8>) -> Result<Self, InvalidHeaderValue> {
        HeaderValue::from_shared(v.into())
    }
}

/// The number in decimal digits.
impl From<u64> for HeaderValue {
    fn from(n: u64) -> Self {
        Self::new(n.to_string().into())
    }
}
