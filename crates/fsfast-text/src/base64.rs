//! base64 and base64url (RFC 4648, sections 4 and 5).
//!
//! The decoders are strict: the padding is as the codec's name says, the
//! unused bits are zero, and every other byte (line breaks too) is an error.
//!
//! Characters are computed, not looked up: keys pass through here, and the
//! compiler turns the arithmetic into vector code.

use crate::{DecodeError, ascii_string, mask};

/// One of the base64 encodings. Use the constants of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base64 {
    /// The characters of the values 62 and 63.
    c62: u8,
    c63: u8,
    padded: bool,
}

/// base64 with padding (RFC 4648, 4): what HTTP headers, PEM files and
/// `known_hosts` use.
pub const STANDARD: Base64 = Base64 {
    c62: b'+',
    c63: b'/',
    padded: true,
};

/// base64 without padding.
pub const STANDARD_NO_PAD: Base64 = Base64 {
    padded: false,
    ..STANDARD
};

/// base64url with padding (RFC 4648, 5).
pub const URL_SAFE: Base64 = Base64 {
    c62: b'-',
    c63: b'_',
    padded: true,
};

/// base64url without padding: the segments of a JSON Web Token (RFC 7515).
pub const URL_SAFE_NO_PAD: Base64 = Base64 {
    padded: false,
    ..URL_SAFE
};

impl Base64 {
    /// Encodes `data`, without line breaks.
    pub fn encode(&self, data: impl AsRef<[u8]>) -> String {
        let data = data.as_ref();
        let (groups, tail) = data.as_chunks::<3>();
        // A slice has at most isize::MAX bytes, so neither product
        // overflows; saturating would fail the allocation, not shorten it.
        let whole = groups.len().saturating_mul(4);
        let mut out = Vec::with_capacity(data.len().div_ceil(3).saturating_mul(4));
        out.resize(whole, 0);
        // Two passes, because the compiler vectorises the second one.
        for (group, values) in groups.iter().zip(out.as_chunks_mut::<4>().0) {
            *values = split(*group);
        }
        for c in &mut out {
            *c = self.character(*c);
        }
        match *tail {
            [a] => {
                let [c0, c1, ..] = split([a, 0, 0]).map(|v| self.character(v));
                out.extend_from_slice(&[c0, c1]);
                if self.padded {
                    out.extend_from_slice(b"==");
                }
            }
            [a, b] => {
                let [c0, c1, c2, _] = split([a, b, 0]).map(|v| self.character(v));
                out.extend_from_slice(&[c0, c1, c2]);
                if self.padded {
                    out.push(b'=');
                }
            }
            _ => {}
        }
        ascii_string(out)
    }

    /// Decodes `text`. The result is allocated once, at its final size.
    pub fn decode(&self, text: impl AsRef<[u8]>) -> Result<Vec<u8>, DecodeError> {
        let mut body = text.as_ref();
        if self.padded {
            if !body.len().is_multiple_of(4) {
                return Err(DecodeError::InvalidLength);
            }
            // At most two pad characters; a third is left in the body, where
            // it is a character outside the alphabet.
            for _ in 0..2 {
                body = body.strip_suffix(b"=").unwrap_or(body);
            }
        }
        let (groups, tail) = body.as_chunks::<4>();
        let whole = groups.len().saturating_mul(3);
        let mut out = Vec::with_capacity(whole.saturating_add(tail.len().saturating_sub(1)));
        out.resize(whole, 0);
        // Collected over the whole text and looked at once, at the end.
        let mut invalid = 0u8;
        // Sixteen characters at a time, which the compiler maps in vector
        // registers for short text too, then the groups that are left.
        let (blocks, rest) = groups.as_chunks::<4>();
        let (block_bytes, rest_bytes) = out.as_chunks_mut::<3>().0.as_chunks_mut::<4>();
        for (chars, bytes) in blocks.iter().zip(block_bytes) {
            invalid |= self.join(chars, bytes);
        }
        for (chars, bytes) in rest.iter().zip(rest_bytes) {
            invalid |= self.join(std::array::from_ref(chars), std::array::from_mut(bytes));
        }
        let mut pad_bits = 0u8;
        match *tail {
            [] => {}
            [c0, c1] => {
                let (v0, v1) = (self.value(c0), self.value(c1));
                invalid |= v0 | v1;
                pad_bits = v1 & 0x0f;
                out.push((v0 << 2) | (v1 >> 4));
            }
            [c0, c1, c2] => {
                let (v0, v1, v2) = (self.value(c0), self.value(c1), self.value(c2));
                invalid |= v0 | v1 | v2;
                pad_bits = v2 & 0x03;
                out.extend_from_slice(&[(v0 << 2) | (v1 >> 4), (v1 << 4) | (v2 >> 2)]);
            }
            // One character is six bits: not a byte.
            _ => return Err(DecodeError::InvalidLength),
        }
        if invalid & INVALID != 0 {
            return Err(DecodeError::InvalidCharacter);
        }
        if pad_bits != 0 {
            return Err(DecodeError::NonZeroPadBits);
        }
        Ok(out)
    }

    /// Decodes whole groups; [`INVALID`] is set in the result if one of the
    /// characters is.
    #[inline(always)]
    fn join<const N: usize>(&self, chars: &[[u8; 4]; N], bytes: &mut [[u8; 3]; N]) -> u8 {
        let mut values = *chars;
        for v in values.as_flattened_mut() {
            *v = self.value(*v);
        }
        for ([v0, v1, v2, v3], bytes) in values.iter().zip(bytes) {
            *bytes = [(v0 << 2) | (v1 >> 4), (v1 << 4) | (v2 >> 2), (v2 << 6) | v3];
        }
        values.as_flattened().iter().fold(0, |all, v| all | v)
    }

    /// The character of a value below 64.
    #[inline(always)]
    fn character(&self, v: u8) -> u8 {
        // Each range of the alphabet is the previous one shifted: letters
        // from "A", 6 more from "a", 75 less from "0" (so 62 would be ":").
        v.wrapping_add(b'A')
            .wrapping_add(mask(v > 25) & 6)
            .wrapping_sub(mask(v > 51) & 75)
            .wrapping_add(mask(v == 62) & self.c62.wrapping_sub(b':'))
            .wrapping_add(mask(v == 63) & self.c63.wrapping_sub(b';'))
    }

    /// The value of a character, or [`INVALID`].
    #[inline(always)]
    fn value(&self, c: u8) -> u8 {
        let upper = c.wrapping_sub(b'A');
        let lower = c.wrapping_sub(b'a');
        let digit = c.wrapping_sub(b'0');
        let (is_upper, is_lower, is_digit) = (mask(upper < 26), mask(lower < 26), mask(digit < 10));
        let (is_62, is_63) = (mask(c == self.c62), mask(c == self.c63));
        (is_upper & upper)
            | (is_lower & lower.wrapping_add(26))
            | (is_digit & digit.wrapping_add(52))
            | (is_62 & 62)
            | (is_63 & 63)
            | (!(is_upper | is_lower | is_digit | is_62 | is_63) & INVALID)
    }
}

/// The four 6-bit values of three bytes, the first in the highest bits.
#[inline(always)]
fn split([a, b, c]: [u8; 3]) -> [u8; 4] {
    [
        a >> 2,
        ((a << 4) | (b >> 4)) & 0x3f,
        ((b << 2) | (c >> 6)) & 0x3f,
        c & 0x3f,
    ]
}

/// The bit [`Base64::value`] sets for a character outside the alphabet; no
/// 6-bit value has it.
const INVALID: u8 = 0x80;
