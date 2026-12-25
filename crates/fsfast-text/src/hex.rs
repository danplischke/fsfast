//! Hexadecimal text, base16 (RFC 4648, section 8).
//!
//! Digits are computed, not looked up, as in [`crate::base64`].

use crate::{DecodeError, ascii_string, mask};

/// Lower-case hex: what AWS and Google signatures and ETags are written in.
pub fn encode(data: impl AsRef<[u8]>) -> String {
    encode_with::<b'a'>(data.as_ref())
}

/// Upper-case hex, the alphabet of RFC 4648.
pub fn encode_upper(data: impl AsRef<[u8]>) -> String {
    encode_with::<b'A'>(data.as_ref())
}

/// Decodes digits of either case.
pub fn decode(text: impl AsRef<[u8]>) -> Result<Vec<u8>, DecodeError> {
    let text = text.as_ref();
    let mut out = vec![0; text.len() / 2];
    decode_to_slice(text, &mut out)?;
    Ok(out)
}

/// Decodes into `out`, which must have exactly half the length of `text`.
/// After an error about a character `out` holds unspecified bytes.
pub fn decode_to_slice(text: impl AsRef<[u8]>, out: &mut [u8]) -> Result<(), DecodeError> {
    let (pairs, odd) = text.as_ref().as_chunks::<2>();
    if !odd.is_empty() {
        return Err(DecodeError::InvalidLength);
    }
    if pairs.len() != out.len() {
        return Err(DecodeError::OutputLength);
    }
    let mut invalid = 0u8;
    for ([high, low], byte) in pairs.iter().zip(out) {
        let (h, l) = (value(*high), value(*low));
        invalid |= h | l;
        *byte = (h << 4) | (l & 0x0f);
    }
    if invalid & INVALID != 0 {
        return Err(DecodeError::InvalidCharacter);
    }
    Ok(())
}

/// The two digits of `byte`, the high half first; `TEN` is the digit ten.
#[inline(always)]
pub(crate) fn digits<const TEN: u8>(byte: u8) -> [u8; 2] {
    [byte >> 4, byte & 0x0f].map(|v| {
        // The letters follow the digits after a gap.
        let gap = mask(v > 9) & TEN.wrapping_sub(b'0' + 10);
        v.wrapping_add(b'0').wrapping_add(gap)
    })
}

/// The byte of two digits of either case.
#[inline]
pub(crate) fn pair(high: u8, low: u8) -> Option<u8> {
    let (h, l) = (value(high), value(low));
    ((h | l) & INVALID == 0).then_some((h << 4) | l)
}

fn encode_with<const TEN: u8>(data: &[u8]) -> String {
    // Cannot overflow: a slice has at most isize::MAX bytes.
    let mut out = vec![0; data.len().saturating_mul(2)];
    for (byte, chars) in data.iter().zip(out.as_chunks_mut::<2>().0) {
        *chars = digits::<TEN>(*byte);
    }
    ascii_string(out)
}

/// The bit [`value`] sets for a character that is no digit.
const INVALID: u8 = 0x80;

/// The value of a digit, or [`INVALID`].
#[inline(always)]
fn value(c: u8) -> u8 {
    let digit = c.wrapping_sub(b'0');
    // Setting bit 5 makes a letter lower-case and moves nothing else into
    // the range a to f.
    let letter = (c | 0x20).wrapping_sub(b'a');
    let (is_digit, is_letter) = (mask(digit < 10), mask(letter < 6));
    (is_digit & digit) | (is_letter & letter.wrapping_add(10)) | (!(is_digit | is_letter) & INVALID)
}
