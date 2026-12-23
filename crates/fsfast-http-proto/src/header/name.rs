//! Field names.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use bytes::Bytes;

use crate::types::error;
use crate::validate::{is_tchar, is_token};

/// The longest name: the limit of the `http` crate.
const MAX_LEN: usize = u16::MAX as usize;

error!(
    /// The octets are no field name: they are not a `token`, or too many.
    InvalidHeaderName,
    "invalid HTTP header name"
);

/// The name of a header field (RFC 9110, 5.1): a token.
///
/// Names are compared without case. The text is kept in lower case, which is
/// the form HTTP/2 demands and the one that is written to the wire.
#[derive(Clone)]
pub struct HeaderName(Repr);

#[derive(Clone)]
enum Repr {
    /// A constant.
    Static(&'static str),
    /// Tokens in lower case, so always ASCII. `Bytes`, so that the names of
    /// a response can share one buffer.
    Shared(Bytes),
}

impl HeaderName {
    /// The name `text`, which must be a token in lower case.
    ///
    /// # Panics
    ///
    /// If it is not; in a constant that is a compile-time error.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Self {
        let mut rest = text.as_bytes();
        assert!(
            !rest.is_empty() && rest.len() <= MAX_LEN,
            "invalid header name"
        );
        while let [b, tail @ ..] = rest {
            assert!(
                is_tchar(*b) && !b.is_ascii_uppercase(),
                "invalid header name"
            );
            rest = tail;
        }
        HeaderName(Repr::Static(text))
    }

    /// The name spelled by `src` in any case, which must be a token.
    pub fn from_bytes(src: &[u8]) -> Result<Self, InvalidHeaderName> {
        if src.len() > MAX_LEN || !is_token(src) {
            return Err(InvalidHeaderName::new());
        }
        Ok(HeaderName(Repr::Shared(src.to_ascii_lowercase().into())))
    }

    /// As [`HeaderName::from_bytes`], without a copy if `src` is in lower
    /// case.
    pub fn from_shared(src: Bytes) -> Result<Self, InvalidHeaderName> {
        if src.iter().any(u8::is_ascii_uppercase) {
            return Self::from_bytes(&src);
        }
        if src.len() > MAX_LEN || !is_token(&src) {
            return Err(InvalidHeaderName::new());
        }
        Ok(HeaderName(Repr::Shared(src)))
    }

    /// For the response parser, which has checked that `src` is a token of
    /// at most `MAX_LEN` octets and has put it into lower case.
    pub(crate) fn from_checked(src: Bytes) -> Self {
        debug_assert!(is_token(&src) && !src.iter().any(u8::is_ascii_uppercase));
        HeaderName(Repr::Shared(src))
    }

    /// The name in lower case.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Static(text) => text,
            // A token is ASCII, so this never falls back.
            Repr::Shared(text) => std::str::from_utf8(text).unwrap_or_default(),
        }
    }

    /// The octets of the name in lower case.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Repr::Static(text) => text.as_bytes(),
            Repr::Shared(text) => text,
        }
    }

    /// The text of a name made by [`HeaderName::from_static`].
    #[must_use]
    pub fn as_static(&self) -> Option<&'static str> {
        match self.0 {
            Repr::Static(text) => Some(text),
            Repr::Shared(_) => None,
        }
    }
}

impl PartialEq for HeaderName {
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for HeaderName {}

impl Hash for HeaderName {
    // Through the text, as `Borrow<str>` requires.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Borrow<str> for HeaderName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for HeaderName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Without case.
impl PartialEq<str> for HeaderName {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes().eq_ignore_ascii_case(other.as_bytes())
    }
}

/// Without case.
impl PartialEq<&str> for HeaderName {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}

impl FromStr for HeaderName {
    type Err = InvalidHeaderName;

    fn from_str(s: &str) -> Result<Self, InvalidHeaderName> {
        HeaderName::from_bytes(s.as_bytes())
    }
}

impl TryFrom<&str> for HeaderName {
    type Error = InvalidHeaderName;

    fn try_from(s: &str) -> Result<Self, InvalidHeaderName> {
        HeaderName::from_bytes(s.as_bytes())
    }
}
