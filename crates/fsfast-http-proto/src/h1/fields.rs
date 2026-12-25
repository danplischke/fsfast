//! Field lines and the list-based fields that frame a message.

use super::DecodeError;
use crate::header::{CONNECTION, CONTENT_LENGTH, HeaderMap, HeaderName};
use crate::validate::{is_field_value, is_token};

pub(super) const TRANSFER_ENCODING: HeaderName = HeaderName::from_static("transfer-encoding");

/// `s` without SP and HTAB at its ends (`OWS`, RFC 9110, 5.6.3).
pub(super) fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

/// Split a field line, without its line end, into its name and its value
/// without the whitespace around it (RFC 9112, 5).
pub(super) fn field_line(line: &[u8]) -> Result<(&[u8], &[u8]), DecodeError> {
    let colon = line
        .iter()
        .position(|b| *b == b':')
        .ok_or(DecodeError::FieldLine)?;
    let (name, rest) = line.split_at_checked(colon).ok_or(DecodeError::FieldLine)?;
    if let [.., b' ' | b'\t'] = name {
        return Err(DecodeError::WhitespaceBeforeColon);
    }
    // `HeaderName` holds no more octets than this.
    if !is_token(name) || name.len() > usize::from(u16::MAX) {
        return Err(DecodeError::FieldName);
    }
    let value = trim_ows(rest.get(1..).unwrap_or_default());
    if !is_field_value(value) {
        return Err(DecodeError::FieldValue);
    }
    Ok((name, value))
}

/// The elements of all lines of `name`, without the empty ones (RFC 9110,
/// 5.6.1). The lists read here hold no quoted commas that matter: a coding or
/// option with one is none that is looked for.
fn elements<'a>(
    headers: &'a HeaderMap,
    name: &HeaderName,
) -> impl Iterator<Item = &'a [u8]> + use<'a> {
    headers
        .get_all(name)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b','))
        .map(trim_ows)
        .filter(|e| !e.is_empty())
}

/// Whether the `Connection` field lists `option`, in any case.
#[must_use]
pub fn has_option(headers: &HeaderMap, option: &str) -> bool {
    elements(headers, &CONNECTION).any(|e| e.eq_ignore_ascii_case(option.as_bytes()))
}

/// Whether there is a `Transfer-Encoding` field, and if there is, whether
/// `chunked`, without parameters, is its final coding.
#[must_use]
pub(super) fn chunked_is_final(headers: &HeaderMap) -> Option<bool> {
    headers.get(TRANSFER_ENCODING)?;
    let last = elements(headers, &TRANSFER_ENCODING).last();
    Some(last.is_some_and(|c| c.eq_ignore_ascii_case(b"chunked")))
}

/// The length the `Content-Length` lines state, if there are any. A list of
/// equal numbers is that number; anything else is an error (RFC 9112, 6.3).
pub(super) fn content_length(headers: &HeaderMap) -> Result<Option<u64>, DecodeError> {
    let mut length = None;
    for line in headers.get_all(CONTENT_LENGTH).iter() {
        for element in line.as_bytes().split(|b| *b == b',') {
            let n = decimal(trim_ows(element)).ok_or(DecodeError::ContentLength)?;
            if length.is_some_and(|l| l != n) {
                return Err(DecodeError::ContentLength);
            }
            length = Some(n);
        }
    }
    Ok(length)
}

/// `1*DIGIT` that fits into a `u64`.
fn decimal(digits: &[u8]) -> Option<u64> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0_u64, |n, b| {
        let digit = b.checked_sub(b'0').filter(|d| *d <= 9)?;
        n.checked_mul(10)?.checked_add(u64::from(digit))
    })
}
