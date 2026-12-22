//! A minimal, strict reader and writer of DER (ITU-T X.690), for the PEM
//! key formats.
//!
//! Only what key files need: definite lengths in their shortest form,
//! single-byte tags, and the types SEQUENCE, INTEGER, OCTET STRING, BIT
//! STRING, OBJECT IDENTIFIER, NULL and context-specific tags. Anything else
//! is refused, never skipped.
//!
//! The contents may be secret (private exponents, primes). The reader looks
//! only at tags and lengths, and at the first two bytes of an INTEGER to
//! check its sign and minimal form, which shows how many leading zero bytes
//! a secret number has and nothing else.
//!
//! The writer ([`put_unsigned`]) branches on the same two things of a
//! secret number (d, p and q of an RSA key written for aws-lc): its leading
//! zero bytes are removed and a zero byte is put in front when its top bit
//! is set. That is DER itself, whose output has the number's length in it;
//! nothing below the top byte is looked at.

use zeroize::Zeroizing;

use crate::{Error, ErrorKind, Result};

/// How deeply constructed values may nest. The deepest structure we read,
/// an encrypted PKCS#8 file, has five levels.
pub(crate) const MAX_DEPTH: u8 = 8;

/// The most bytes a length may be written in after the first one: lengths
/// up to 2^32 - 1. Every length is also checked against the input, which is
/// at most [`super::MAX_KEY_FILE_LEN`] bytes.
pub(crate) const MAX_LENGTH_BYTES: usize = 4;

/// Tag of INTEGER.
pub(crate) const INTEGER: u8 = 0x02;
/// Tag of BIT STRING.
pub(crate) const BIT_STRING: u8 = 0x03;
/// Tag of OCTET STRING.
pub(crate) const OCTET_STRING: u8 = 0x04;
/// Tag of NULL.
pub(crate) const NULL: u8 = 0x05;
/// Tag of OBJECT IDENTIFIER.
pub(crate) const OID: u8 = 0x06;
/// Tag of SEQUENCE.
pub(crate) const SEQUENCE: u8 = 0x30;

/// The tag of the constructed context-specific value `[n]`.
pub(crate) const fn context(n: u8) -> u8 {
    0xa0 | n
}

fn bad(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, format!("DER: {what}"))
}

/// Reads values from the front of a DER encoding.
#[derive(Clone)]
pub(crate) struct Reader<'a> {
    rest: &'a [u8],
    depth: u8,
}

impl<'a> Reader<'a> {
    /// A reader over `bytes`.
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            rest: bytes,
            depth: 0,
        }
    }

    /// Whether everything was read.
    pub(crate) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    /// Fails when bytes are left: a structure with fields we do not know.
    pub(crate) fn finish(&self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(bad("bytes after the last field"))
        }
    }

    /// The tag of the next value, if there is one.
    pub(crate) fn peek_tag(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    /// The next value: its tag and its contents.
    pub(crate) fn any(&mut self) -> Result<(u8, &'a [u8])> {
        let (tag, after_tag) = self
            .rest
            .split_first()
            .ok_or_else(|| bad("the data ends before a tag"))?;
        if tag & 0x1f == 0x1f {
            return Err(bad("a tag number above 30"));
        }
        let (first, after_first) = after_tag
            .split_first()
            .ok_or_else(|| bad("the data ends before a length"))?;
        let (len, after_len) = if first & 0x80 == 0 {
            (usize::from(*first), after_first)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 {
                return Err(bad("an indefinite length"));
            }
            if count > MAX_LENGTH_BYTES {
                return Err(bad("a length of more than four bytes"));
            }
            let (digits, after_digits) = after_first
                .split_at_checked(count)
                .ok_or_else(|| bad("the data ends inside a length"))?;
            if digits.first() == Some(&0) {
                return Err(bad("a length with a leading zero byte"));
            }
            let len = digits
                .iter()
                .fold(0u64, |acc, digit| (acc << 8) | u64::from(*digit));
            if len < 0x80 {
                return Err(bad("a long length for a value below 128"));
            }
            let len = usize::try_from(len).map_err(|_| bad("a length that does not fit"))?;
            (len, after_digits)
        };
        let (content, tail) = after_len
            .split_at_checked(len)
            .ok_or_else(|| bad("a value longer than the data"))?;
        self.rest = tail;
        Ok((*tag, content))
    }

    /// The contents of the next value, which must have this tag.
    pub(crate) fn expect(&mut self, tag: u8) -> Result<&'a [u8]> {
        match self.any()? {
            (found, content) if found == tag => Ok(content),
            _ => Err(bad("a value of another type than expected")),
        }
    }

    /// A reader over the contents of the next value, which must be
    /// constructed and have this tag.
    pub(crate) fn nested(&mut self, tag: u8) -> Result<Reader<'a>> {
        let content = self.expect(tag)?;
        let depth = self.depth + 1;
        if depth > MAX_DEPTH {
            return Err(bad("values nested too deeply"));
        }
        Ok(Reader {
            rest: content,
            depth,
        })
    }

    /// A reader over the next SEQUENCE.
    pub(crate) fn sequence(&mut self) -> Result<Reader<'a>> {
        self.nested(SEQUENCE)
    }

    /// The magnitude of the next INTEGER, which must not be negative,
    /// without the zero byte that keeps its top bit clear. Zero is one zero
    /// byte. An empty INTEGER and one with needless leading bytes are
    /// refused.
    pub(crate) fn unsigned(&mut self) -> Result<&'a [u8]> {
        let content = self.expect(INTEGER)?;
        match content {
            [] => Err(bad("an INTEGER without contents")),
            [first, ..] if first & 0x80 != 0 => Err(bad("a negative INTEGER")),
            [0, second, ..] if second & 0x80 == 0 => {
                Err(bad("an INTEGER with a needless leading zero byte"))
            }
            [0, tail @ ..] if !tail.is_empty() => Ok(tail),
            _ => Ok(content),
        }
    }

    /// The next INTEGER as a number, which must fit 32 bits: versions and
    /// counts.
    pub(crate) fn small(&mut self) -> Result<u32> {
        let digits = self.unsigned()?;
        if digits.len() > 4 {
            return Err(bad("a number that does not fit 32 bits"));
        }
        Ok(digits
            .iter()
            .fold(0u32, |acc, digit| (acc << 8) | u32::from(*digit)))
    }

    /// The contents of the next OCTET STRING.
    pub(crate) fn octet_string(&mut self) -> Result<&'a [u8]> {
        self.expect(OCTET_STRING)
    }

    /// The contents of the next OBJECT IDENTIFIER.
    pub(crate) fn oid(&mut self) -> Result<&'a [u8]> {
        let content = self.expect(OID)?;
        if content.is_empty() {
            return Err(bad("an OBJECT IDENTIFIER without contents"));
        }
        Ok(content)
    }

    /// The next value must be NULL.
    pub(crate) fn null(&mut self) -> Result<()> {
        if self.expect(NULL)?.is_empty() {
            Ok(())
        } else {
            Err(bad("a NULL with contents"))
        }
    }

    /// The bytes of a BIT STRING (primitive, with tag `tag`) that must hold
    /// a whole number of bytes: its first byte, the count of unused bits,
    /// must be zero.
    pub(crate) fn bit_string_bytes(&mut self, tag: u8) -> Result<&'a [u8]> {
        match self.expect(tag)? {
            [0, bytes @ ..] => Ok(bytes),
            _ => Err(bad("a BIT STRING that is not a whole number of bytes")),
        }
    }
}

/// Appends the tag, the shortest length and the contents of one value.
pub(crate) fn put(out: &mut Zeroizing<Vec<u8>>, tag: u8, content: &[u8]) {
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        // Checked above: fits seven bits.
        out.push(len.to_be_bytes().last().copied().unwrap_or(0));
    } else {
        let bytes = len.to_be_bytes();
        let zeros = bytes.iter().take_while(|b| **b == 0).count();
        let digits = bytes.get(zeros..).unwrap_or_default();
        out.push(0x80 | digits.len().to_be_bytes().last().copied().unwrap_or(0));
        out.extend_from_slice(digits);
    }
    out.extend_from_slice(content);
}

/// Appends an INTEGER holding the non-negative number with this big-endian
/// magnitude: leading zero bytes removed, one put in front when the top bit
/// is set, and zero written as one zero byte.
pub(crate) fn put_unsigned(out: &mut Zeroizing<Vec<u8>>, magnitude: &[u8]) {
    let zeros = magnitude.iter().take_while(|b| **b == 0).count();
    let digits = magnitude.get(zeros..).unwrap_or_default();
    let mut content = Zeroizing::new(Vec::with_capacity(digits.len() + 1));
    if digits.first().is_none_or(|b| b & 0x80 != 0) {
        content.push(0);
    }
    content.extend_from_slice(digits);
    put(out, INTEGER, &content);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(bytes: &[u8]) {
        let err = Reader::new(bytes).any().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Malformed, "{bytes:02x?}");
    }

    // spec: none
    // ITU-T X.690, 8.1.3 (the text is not in the tree): a length below 128
    // is one byte, a longer one is a count byte and the digits.
    #[test]
    fn short_and_long_lengths_are_read() {
        assert_eq!(Reader::new(&[0x04, 0]).any().unwrap(), (0x04, &[][..]));
        assert_eq!(
            Reader::new(&[0x04, 2, 7, 9]).any().unwrap(),
            (0x04, &[7, 9][..])
        );
        let mut long = vec![0x04, 0x81, 0x80];
        long.extend_from_slice(&[5; 128]);
        assert_eq!(Reader::new(&long).any().unwrap(), (0x04, &[5u8; 128][..]));
        let mut longer = vec![0x04, 0x82, 0x01, 0x00];
        longer.extend_from_slice(&[6; 256]);
        let mut reader = Reader::new(&longer);
        assert_eq!(reader.any().unwrap().1.len(), 256);
        assert!(reader.is_empty());
    }

    // spec: none
    // ITU-T X.690, 10.1 (DER): "the definite form of length encoding shall
    // be used, encoded in the minimum number of octets". A long form for a
    // value below 128, a leading zero digit and the indefinite form are
    // refused.
    #[test]
    fn lengths_that_are_not_minimal_are_refused() {
        let mut padded = vec![0x04, 0x81, 0x7f];
        padded.extend_from_slice(&[0; 127]);
        refused(&padded);
        let mut zero_digit = vec![0x04, 0x82, 0x00, 0x80];
        zero_digit.extend_from_slice(&[0; 128]);
        refused(&zero_digit);
        refused(&[0x30, 0x80, 0x00, 0x00]);
        refused(&[0x04, 0x81, 0x00]);
    }

    // spec: none
    // Our limits: a length of more than MAX_LENGTH_BYTES bytes and a length
    // beyond the data are errors; nothing is allocated from a length.
    #[test]
    fn oversize_lengths_are_refused() {
        assert_eq!(MAX_LENGTH_BYTES, 4);
        refused(&[0x04, 0x85, 1, 0, 0, 0, 0]);
        refused(&[0x04, 0x84, 0xff, 0xff, 0xff, 0xff, 1, 2, 3]);
        refused(&[0x04, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        refused(&[0x04, 0x05, 1, 2, 3, 4]);
        refused(&[0x04, 0x82, 0x01]);
        refused(&[0x04]);
        refused(&[]);
        // At the limit: four length bytes are read (and then found longer
        // than the data, not refused for their count).
        let err = Reader::new(&[0x04, 0x84, 0x01, 0, 0, 0]).any().unwrap_err();
        assert!(err.message().contains("longer than the data"), "{err}");
    }

    // spec: none
    // ITU-T X.690, 8.1.2.4: tag numbers above 30 use more bytes; no key
    // format has one, so they are refused.
    #[test]
    fn high_tag_numbers_are_refused() {
        refused(&[0x1f, 0x81, 0x00, 0x00]);
        refused(&[0xbf, 0x21, 0x00]);
    }

    // spec: none
    // ITU-T X.690, 8.3: an INTEGER is two's complement in the fewest
    // bytes. We read only non-negative numbers.
    #[test]
    fn integer_sign_and_minimal_form() {
        let unsigned = |bytes: &[u8]| Reader::new(bytes).unsigned().map(<[u8]>::to_vec);
        assert_eq!(unsigned(&[2, 1, 0]).unwrap(), [0]);
        assert_eq!(unsigned(&[2, 1, 0x7f]).unwrap(), [0x7f]);
        assert_eq!(unsigned(&[2, 2, 0, 0x80]).unwrap(), [0x80]);
        assert_eq!(unsigned(&[2, 3, 1, 0, 1]).unwrap(), [1, 0, 1]);
        for bad in [
            &[2, 0][..],
            &[2, 1, 0x80],
            &[2, 2, 0xff, 0x7f],
            &[2, 2, 0, 0x7f],
            &[2, 2, 0, 0],
            &[4, 1, 1],
        ] {
            assert!(unsigned(bad).is_err(), "{bad:02x?}");
        }
        assert_eq!(Reader::new(&[2, 3, 1, 0, 0]).small().unwrap(), 65536);
        assert_eq!(
            Reader::new(&[2, 5, 0, 0xff, 0xff, 0xff, 0xff])
                .small()
                .unwrap(),
            u32::MAX
        );
        assert!(Reader::new(&[2, 5, 1, 0, 0, 0, 0]).small().is_err());
    }

    // spec: none
    // Our limit MAX_DEPTH: eight nested values are read, nine are refused.
    #[test]
    fn nesting_is_limited() {
        fn wrap(levels: usize) -> Vec<u8> {
            let mut value = vec![0x05, 0x00];
            for _ in 0..levels {
                let mut outer = Zeroizing::new(Vec::new());
                put(&mut outer, SEQUENCE, &value);
                value = outer.to_vec();
            }
            value
        }
        fn descend(bytes: &[u8], levels: usize) -> Result<()> {
            let mut reader = Reader::new(bytes);
            for _ in 0..levels {
                reader = reader.sequence()?;
            }
            reader.null()
        }
        let limit = usize::from(MAX_DEPTH);
        assert!(descend(&wrap(limit), limit).is_ok());
        let err = descend(&wrap(limit + 1), limit + 1).unwrap_err();
        assert!(err.message().contains("nested too deeply"), "{err}");
    }

    // spec: none
    // The writer gives what the reader takes: the shortest length, and
    // INTEGERs with the sign rules (checked against bytes written by hand
    // from X.690's rules, not only against our reader).
    #[test]
    fn the_writer_emits_minimal_encodings() {
        let mut out = Zeroizing::new(Vec::new());
        put_unsigned(&mut out, &[]);
        put_unsigned(&mut out, &[0, 0, 0x7f]);
        put_unsigned(&mut out, &[0x80]);
        assert_eq!(out.as_slice(), [2, 1, 0, 2, 1, 0x7f, 2, 2, 0, 0x80]);
        let mut out = Zeroizing::new(Vec::new());
        put(&mut out, OCTET_STRING, &[1; 127]);
        assert_eq!(out[..2], [4, 127]);
        let mut out = Zeroizing::new(Vec::new());
        put(&mut out, OCTET_STRING, &[1; 128]);
        assert_eq!(out[..3], [4, 0x81, 128]);
        let mut out = Zeroizing::new(Vec::new());
        put(&mut out, SEQUENCE, &[1; 300]);
        assert_eq!(out[..4], [0x30, 0x82, 1, 44]);
        assert_eq!(Reader::new(&out).sequence().unwrap().rest.len(), 300);
    }

    // spec: none
    // Bytes after the last field of a structure are an error for the
    // caller that asks (`finish`); a BIT STRING must be whole bytes.
    #[test]
    fn trailing_bytes_and_bit_strings() {
        let mut reader = Reader::new(&[5, 0, 5, 0]);
        reader.null().unwrap();
        assert!(reader.finish().is_err());
        reader.null().unwrap();
        assert!(reader.finish().is_ok());
        assert!(Reader::new(&[5, 1, 0]).null().is_err());
        assert_eq!(
            Reader::new(&[3, 2, 0, 9])
                .bit_string_bytes(BIT_STRING)
                .unwrap(),
            [9]
        );
        assert!(
            Reader::new(&[3, 2, 1, 8])
                .bit_string_bytes(BIT_STRING)
                .is_err()
        );
        assert!(Reader::new(&[3, 0]).bit_string_bytes(BIT_STRING).is_err());
        assert_eq!(Reader::new(&[0xa0, 0]).peek_tag(), Some(context(0)));
    }
}
