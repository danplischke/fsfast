//! A strict base64 decoder (RFC 4648, section 4) for the bodies of key
//! files.
//!
//! The text of a private key file is secret, so the value of a character is
//! computed with arithmetic: no table is indexed by it and no branch depends
//! on it. What is public: the length of the text, how many pad characters it
//! ends with, and whether it is valid at all.

use zeroize::Zeroizing;

use crate::{Error, ErrorKind, Result};

/// All ones when `lo <= c <= hi`, else zero, without a branch on `c`.
fn in_range(c: u8, lo: u8, hi: u8) -> i32 {
    let c = i32::from(c);
    // Both differences are non-negative exactly when `c` is in the range;
    // the sign bit of their union, spread by the shift, is the complement.
    !(((c - i32::from(lo)) | (i32::from(hi) - c)) >> 31)
}

/// The 6-bit value of a character of the base64 alphabet (RFC 4648, table
/// 1), or a negative number for any other byte.
fn value(c: u8) -> i32 {
    let c32 = i32::from(c);
    let upper = in_range(c, b'A', b'Z');
    let lower = in_range(c, b'a', b'z');
    let digit = in_range(c, b'0', b'9');
    let plus = in_range(c, b'+', b'+');
    let slash = in_range(c, b'/', b'/');
    let valid = upper | lower | digit | plus | slash;
    let v = (upper & (c32 - 65))
        | (lower & (c32 - 71))
        | (digit & (c32 + 4))
        | (plus & 62)
        | (slash & 63);
    // `valid` is all ones (keep `v`) or zero (give -1).
    (v & valid) | !valid
}

/// Decodes base64 text that has no line breaks left in it.
///
/// Refused: a byte outside the alphabet, a length that is not a multiple of
/// four, missing or surplus pad characters, a pad character anywhere but at
/// the end, and pad bits that are not zero.
pub(crate) fn decode(text: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let bad = |what: &str| Error::new(ErrorKind::Malformed, format!("base64: {what}"));
    if !text.len().is_multiple_of(4) {
        return Err(bad("the length is not a multiple of four"));
    }
    // The number of pad characters is public (it is the length modulo 3).
    let pad = text
        .iter()
        .rev()
        .take(2)
        .take_while(|c| **c == b'=')
        .count();
    let body = text
        .split_at_checked(text.len() - pad)
        .map_or(text, |(body, _)| body);
    let mut out = Zeroizing::new(Vec::with_capacity(body.len() / 4 * 3 + 2));
    // Collects the sign bit of every character value, and the pad bits that
    // must be zero; looked at once, at the end.
    let mut invalid = 0i32;
    let (quads, tail) = body.as_chunks::<4>();
    for quad in quads {
        let mut n = 0i32;
        for c in quad {
            let v = value(*c);
            invalid |= v;
            n = (n << 6) | (v & 0x3f);
        }
        let [_, a, b, c] = n.to_be_bytes();
        out.extend_from_slice(&[a, b, c]);
    }
    match *tail {
        [] => {}
        [c0, c1] => {
            let (v0, v1) = (value(c0), value(c1));
            invalid |= v0 | v1;
            // 12 bits for one byte: the low four must be zero.
            invalid |= -(v1 & 0x0f);
            let n = ((v0 & 0x3f) << 6) | (v1 & 0x3f);
            let [.., lo] = (n >> 4).to_be_bytes();
            out.push(lo);
        }
        [c0, c1, c2] => {
            let (v0, v1, v2) = (value(c0), value(c1), value(c2));
            invalid |= v0 | v1 | v2;
            // 18 bits for two bytes: the low two must be zero.
            invalid |= -(v2 & 0x03);
            let n = ((v0 & 0x3f) << 12) | ((v1 & 0x3f) << 6) | (v2 & 0x3f);
            let [_, _, hi, lo] = (n >> 2).to_be_bytes();
            out.extend_from_slice(&[hi, lo]);
        }
        _ => return Err(bad("one character cannot encode a byte")),
    }
    if invalid < 0 {
        return Err(bad(
            "a character outside the alphabet, a misplaced pad character or non-zero pad bits",
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Vec<u8> {
        decode(text.as_bytes()).unwrap().to_vec()
    }

    fn refused(text: &str) {
        let err = decode(text.as_bytes()).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Malformed, "{text:?}");
    }

    // spec: RFC4648:10:1 RFC4648:10:2 RFC4648:10:3 RFC4648:10:4 RFC4648:10:5 RFC4648:10:6 RFC4648:10:7
    // RFC 4648, 10 "Test Vectors": the seven base64 vectors, decoded.
    #[test]
    fn the_test_vectors_of_the_rfc_decode() {
        assert_eq!(ok(""), b"");
        assert_eq!(ok("Zg=="), b"f");
        assert_eq!(ok("Zm8="), b"fo");
        assert_eq!(ok("Zm9v"), b"foo");
        assert_eq!(ok("Zm9vYg=="), b"foob");
        assert_eq!(ok("Zm9vYmE="), b"fooba");
        assert_eq!(ok("Zm9vYmFy"), b"foobar");
    }

    // spec: RFC4648:4:5
    // RFC 4648, 4 "Base 64 Encoding", table 1: each of the 64 characters
    // has the value of its position, so the alphabet in order decodes to the
    // 6-bit numbers 0 to 63 packed together.
    #[test]
    fn every_character_of_the_alphabet_has_its_value() {
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut expected = Vec::new();
        for quad in (0u32..64).collect::<Vec<_>>().chunks(4) {
            let n = (quad[0] << 18) | (quad[1] << 12) | (quad[2] << 6) | quad[3];
            expected.extend_from_slice(&n.to_be_bytes()[1..]);
        }
        assert_eq!(ok(alphabet), expected);
        for (i, c) in alphabet.bytes().enumerate() {
            assert_eq!(value(c), i as i32);
        }
    }

    // spec: RFC4648:3.3:1
    // RFC 4648, 3.3 "Interpretation of Non-Alphabet Characters in Encoded
    // Data": every byte outside the alphabet is refused, the URL-safe
    // characters and line breaks included (the PEM layer removes line
    // breaks before this decoder sees the text).
    #[test]
    fn every_byte_outside_the_alphabet_is_refused() {
        for c in 0u8..=255 {
            let inside = c.is_ascii_alphanumeric() || c == b'+' || c == b'/';
            assert_eq!(value(c) >= 0, inside, "byte {c}");
            let text = [b'Z', b'm', c, b'v'];
            assert_eq!(decode(&text).is_ok(), inside, "byte {c}");
        }
        for text in ["Zm9v\n", "Zm9-", "Zm9_", "Zm 9", "Zm9v\0\0\0\0"] {
            refused(text);
        }
    }

    // spec: RFC4648:3.3:2 RFC4648:3.3:3
    // RFC 4648, 3.3: the permission to ignore pad characters that are not
    // at the end, or that are surplus, is not taken.
    #[test]
    fn pad_characters_only_end_the_data() {
        for text in [
            "Zg==Zg==", "Z=g=", "=Zg=", "Zg=v", "Zg===", "Zm9v=", "Zm9v====", "====",
        ] {
            refused(text);
        }
    }

    // spec: RFC4648:4:10 RFC4648:4:11
    // RFC 4648, 4: a final quantum of one or two bytes is two or three
    // characters followed by the pad characters; text without them, and a
    // lone character, is refused.
    #[test]
    fn missing_padding_is_refused() {
        for text in ["Zg", "Zm8", "Zm9vYg", "Z", "Zm9vY"] {
            refused(text);
        }
    }

    // spec: RFC4648:3.5:2
    // RFC 4648, 3.5 "Canonical Encoding": the pad bits must be zero; a
    // decoder may refuse an encoding where they are not, and this one does.
    #[test]
    fn non_zero_pad_bits_are_refused() {
        assert_eq!(ok("Zg=="), b"f");
        for text in ["Zh==", "Zi==", "Zo==", "Zm9=", "Zm+=", "Zm/="] {
            refused(text);
        }
        assert_eq!(ok("Zm8="), b"fo");
    }
}
