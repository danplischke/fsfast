//! Percent-encoding (RFC 3986, section 2).
//!
//! The encoders take text that is not encoded yet and escape everything but
//! the unreserved characters (`A-Za-z0-9-._~`), each octet of the UTF-8 form
//! as `%XX` with upper-case digits. This is what the signatures of AWS and
//! Google are computed over and what Python's `urllib.parse.quote` with an
//! empty `safe` writes.
//!
//! The decoders leave a `%` that two hexadecimal digits do not follow as it
//! is, like Python's `unquote`.

use std::borrow::Cow;

use crate::{ascii_string, hex};

/// Escapes everything but unreserved characters, `/` included: a query name
/// or value, or a name that is one path segment.
pub fn encode(text: &str) -> Cow<'_, str> {
    encode_keeping(text, unreserved)
}

/// Like [`encode`], but keeps `/`: an object key as the path of a URL.
pub fn encode_path(text: &str) -> Cow<'_, str> {
    encode_keeping(text, |b| unreserved(b) || b == b'/')
}

/// Like [`encode`], but writes a space as `+`: a name or value of an
/// `application/x-www-form-urlencoded` body, as Python's `quote_plus` does.
pub fn encode_form(text: &str) -> String {
    encode_keeping(text, |b| unreserved(b) || b == b' ').replace(' ', "+")
}

/// Decodes `%XX`; `+` stays `+`. Never longer than `text`.
pub fn decode(text: &str) -> Cow<'_, [u8]> {
    if !text.bytes().any(|b| b == b'%') {
        return Cow::Borrowed(text.as_bytes());
    }
    Cow::Owned(decode_owned(text.as_bytes(), b'+'))
}

/// Decodes `%XX`, and `+` as a space. Never longer than `text`.
pub fn decode_form(text: &str) -> Cow<'_, [u8]> {
    if !text.bytes().any(|b| b == b'%' || b == b'+') {
        return Cow::Borrowed(text.as_bytes());
    }
    Cow::Owned(decode_owned(text.as_bytes(), b' '))
}

/// [`decode_form`] as text; octets that are not UTF-8 are replaced by
/// U+FFFD, as Python's `unquote_plus` does.
pub fn decode_form_lossy(text: &str) -> Cow<'_, str> {
    match decode_form(text) {
        Cow::Borrowed(_) => Cow::Borrowed(text),
        Cow::Owned(bytes) => Cow::Owned(match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }),
    }
}

/// RFC 3986, 2.3.
#[inline(always)]
fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// `keep` must hold for ASCII characters only.
#[inline]
fn encode_keeping(text: &str, keep: impl Fn(u8) -> bool) -> Cow<'_, str> {
    // Counting first gives an exact allocation, and most keys need none.
    let escapes = text.bytes().filter(|b| !keep(*b)).count();
    if escapes == 0 {
        return Cow::Borrowed(text);
    }
    let mut out = Vec::with_capacity(text.len().saturating_add(escapes.saturating_mul(2)));
    // Whole runs are copied at once. Each ends with the octet to escape,
    // except the last one.
    for run in text.as_bytes().split_inclusive(|b| !keep(*b)) {
        match run {
            [kept @ .., last] if !keep(*last) => {
                let [high, low] = hex::digits::<b'A'>(*last);
                out.extend_from_slice(kept);
                out.extend_from_slice(&[b'%', high, low]);
            }
            _ => out.extend_from_slice(run),
        }
    }
    Cow::Owned(ascii_string(out))
}

fn decode_owned(mut rest: &[u8], plus: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(rest.len());
    while let [first, tail @ ..] = rest {
        rest = tail;
        out.push(match (first, tail) {
            (b'%', [high, low, after @ ..]) => match hex::pair(*high, *low) {
                Some(byte) => {
                    rest = after;
                    byte
                }
                None => b'%',
            },
            (b'+', _) => plus,
            (other, _) => *other,
        });
    }
    out
}
