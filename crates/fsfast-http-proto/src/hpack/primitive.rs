//! The integers of RFC 7541, 5.1.

use bytes::{BufMut, BytesMut};

use super::{DecodeError, limits};

/// Writes `value` with a prefix of `prefix` bits (1 to 8). `pattern` holds
/// the bits of the first octet above the prefix.
///
/// A `prefix` outside 1 to 8 is read as the nearest of the two.
pub fn encode_integer(out: &mut BytesMut, pattern: u8, prefix: u8, value: u32) {
    let max = prefix_max(prefix);
    if value < max {
        // `value < max <= 255`.
        out.put_u8(pattern | value as u8);
        return;
    }
    out.put_u8(pattern | max as u8);
    let mut rest = value - max;
    while rest >= 0x80 {
        out.put_u8(rest as u8 | 0x80);
        rest >>= 7;
    }
    out.put_u8(rest as u8);
}

/// Reads an integer with a prefix of `prefix` bits from the start of `src`,
/// and leaves `src` at the octet after it.
pub fn decode_integer(src: &mut &[u8], prefix: u8) -> Result<u32, DecodeError> {
    let max = prefix_max(prefix);
    let (&first, mut rest) = src.split_first().ok_or(DecodeError::Truncated)?;
    let mut value = u64::from(u32::from(first) & max);
    if value == u64::from(max) {
        let mut shift = 0;
        loop {
            if shift == 7 * limits::MAX_INTEGER_CONTINUATIONS {
                return Err(DecodeError::IntegerOverflow);
            }
            let (&octet, tail) = rest.split_first().ok_or(DecodeError::Truncated)?;
            rest = tail;
            // At most 5 groups of 7 bits on an 8-bit start: no overflow.
            value += u64::from(octet & 0x7f) << shift;
            shift += 7;
            if octet & 0x80 == 0 {
                break;
            }
        }
    }
    *src = rest;
    u32::try_from(value).map_err(|_| DecodeError::IntegerOverflow)
}

fn prefix_max(prefix: u8) -> u32 {
    (1 << prefix.clamp(1, 8)) - 1
}
