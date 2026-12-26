//! The data types of RFC 4251, section 5, that the key exchange methods and
//! key files need: `uint32`, `string` and `mpint`.

use crate::{Error, ErrorKind, Result};

/// Appends a `uint32`.
pub fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Appends a `string`: a `uint32` length and the bytes.
pub fn put_string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "string longer than 2^32 - 1 bytes"))?;
    put_u32(out, len);
    out.extend_from_slice(bytes);
    Ok(())
}

/// Appends an `mpint` holding the non-negative number whose big-endian
/// magnitude is `magnitude`. Leading zero bytes are removed, and one zero
/// byte is put in front when the top bit of the first byte is set, so that
/// the number is not read as negative.
///
/// The length of the encoding shows how many leading zero bytes the
/// magnitude had. That is what the protocol asks for: the shared secret is
/// hashed in this form.
pub fn put_mpint(out: &mut Vec<u8>, magnitude: &[u8]) -> Result<()> {
    let zeros = magnitude.iter().take_while(|b| **b == 0).count();
    let digits = magnitude.get(zeros..).unwrap_or_default();
    let pad = digits.first().is_some_and(|b| b & 0x80 != 0);
    let len = u32::try_from(digits.len() + usize::from(pad))
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "mpint longer than 2^32 - 1 bytes"))?;
    put_u32(out, len);
    if pad {
        out.push(0);
    }
    out.extend_from_slice(digits);
    Ok(())
}

/// Reads fields from the front of a byte slice.
#[derive(Clone)]
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl std::fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A reader walks over decrypted private keys and over payloads
        // with passwords as well as over public messages: how much is
        // left, never the bytes.
        f.debug_struct("Reader")
            .field("rest", &format_args!("<{} bytes>", self.rest.len()))
            .finish()
    }
}

impl<'a> Reader<'a> {
    /// A reader over `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    /// The bytes not read yet.
    pub fn rest(&self) -> &'a [u8] {
        self.rest
    }

    /// Whether everything was read.
    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .rest
            .split_at_checked(n)
            .ok_or_else(|| Error::new(ErrorKind::Malformed, "field is longer than the data"))?;
        self.rest = tail;
        Ok(head)
    }

    /// A `byte`.
    pub fn u8(&mut self) -> Result<u8> {
        let (first, tail) = self
            .rest
            .split_first()
            .ok_or_else(|| Error::new(ErrorKind::Malformed, "data ends before a byte"))?;
        self.rest = tail;
        Ok(*first)
    }

    /// A `uint32`.
    pub fn u32(&mut self) -> Result<u32> {
        let (head, tail) = self
            .rest
            .split_first_chunk::<4>()
            .ok_or_else(|| Error::new(ErrorKind::Malformed, "data ends inside a uint32"))?;
        self.rest = tail;
        Ok(u32::from_be_bytes(*head))
    }

    /// A `string`.
    pub fn string(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.u32()?)
            .map_err(|_| Error::new(ErrorKind::Malformed, "string length does not fit"))?;
        self.take(len)
    }

    /// An `mpint` that must not be negative: its magnitude, without the
    /// zero byte that keeps the top bit clear. A negative number, and a
    /// number with needless leading bytes, is refused.
    pub fn mpint(&mut self) -> Result<&'a [u8]> {
        let data = self.string()?;
        match data {
            [] => Ok(data),
            [first, ..] if first & 0x80 != 0 => {
                Err(Error::new(ErrorKind::Malformed, "negative mpint"))
            }
            [0] => Err(Error::new(
                ErrorKind::Malformed,
                "mpint zero with a data byte",
            )),
            [0, second, ..] if second & 0x80 == 0 => Err(Error::new(
                ErrorKind::Malformed,
                "mpint with a needless leading zero byte",
            )),
            [0, tail @ ..] => Ok(tail),
            _ => Ok(data),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Security review 2026-12-22, open item 1 (the sweep): a reader walks
    // over payloads and key files that hold secrets (a decrypted private
    // key, a password request); `{:?}` of it shows how much is left, not
    // the bytes.
    #[test]
    fn debug_output_of_a_reader_shows_no_bytes() {
        let secret = [0xa0u8, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5];
        let mut reader = Reader::new(&secret);
        reader.u8().unwrap();
        for text in [format!("{reader:?}"), format!("{reader:#?}")] {
            assert!(!text.contains("161"), "{text}");
            assert!(!text.to_lowercase().contains("a1"), "{text}");
            assert!(text.contains("<5 bytes>"), "{text}");
        }
    }

    fn mpint(magnitude: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        put_mpint(&mut out, magnitude).unwrap();
        out
    }

    // spec: RFC4251:5:9
    // RFC 4251, 5 "Data Type Representations Used in the SSH Protocols":
    // the example value of uint32.
    #[test]
    fn uint32_example_value() {
        let mut out = Vec::new();
        put_u32(&mut out, 699_921_578);
        assert_eq!(out, [0x29, 0xb7, 0xf4, 0xaa]);
        assert_eq!(Reader::new(&out).u32().unwrap(), 699_921_578);
    }

    // spec: RFC4251:5:22 RFC4251:5:24
    // RFC 4251, 5: the mpint examples; zero is the empty string.
    #[test]
    fn mpint_zero_is_the_empty_string() {
        assert_eq!(mpint(&[]), [0, 0, 0, 0]);
        assert_eq!(mpint(&[0, 0]), [0, 0, 0, 0]);
        assert_eq!(Reader::new(&[0, 0, 0, 0]).mpint().unwrap(), &[] as &[u8]);
    }

    // spec: RFC4251:5:25
    // RFC 4251, 5: the mpint examples; 9a378f9b2e332a7 needs no padding.
    #[test]
    fn mpint_with_a_clear_top_bit_has_no_padding() {
        let magnitude = [0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7];
        let wire = [0, 0, 0, 8, 0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7];
        assert_eq!(mpint(&magnitude), wire);
        assert_eq!(Reader::new(&wire).mpint().unwrap(), magnitude);
    }

    // spec: RFC4251:5:18 RFC4251:5:20 RFC4251:5:26
    // RFC 4251, 5: the mpint examples; 0x80 gets a leading zero byte.
    #[test]
    fn mpint_with_a_set_top_bit_gets_a_zero_byte() {
        assert_eq!(mpint(&[0x80]), [0, 0, 0, 2, 0, 0x80]);
        assert_eq!(Reader::new(&[0, 0, 0, 2, 0, 0x80]).mpint().unwrap(), [0x80]);
    }

    // spec: RFC4251:5:19 RFC4251:5:27 RFC4251:5:28
    // RFC 4251, 5: a set top bit in the first data byte means a negative
    // number; the two negative examples are refused, as nothing we read may
    // be negative.
    #[test]
    fn negative_mpints_are_refused() {
        for wire in [
            &[0, 0, 0, 2, 0xed, 0xcc][..],
            &[0, 0, 0, 5, 0xff, 0x21, 0x52, 0x41, 0x11][..],
        ] {
            let err = Reader::new(wire).mpint().unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Malformed);
        }
    }

    // spec: RFC4251:5:21
    // RFC 4251, 5 says unnecessary leading bytes "MUST NOT be included";
    // that binds the writer. Refusing them when reading is our choice (one
    // encoding per number), as OpenSSH's sshbuf_get_bignum2 does.
    #[test]
    fn needless_leading_bytes_are_removed_and_refused() {
        assert_eq!(mpint(&[0, 0, 0x7f]), [0, 0, 0, 1, 0x7f]);
        assert!(Reader::new(&[0, 0, 0, 2, 0, 0x7f]).mpint().is_err());
        assert!(Reader::new(&[0, 0, 0, 1, 0]).mpint().is_err());
    }

    // spec: none
    // Our own bound checks: a length beyond the data is an error, not a
    // panic or a short read.
    #[test]
    fn a_length_beyond_the_data_is_an_error() {
        assert!(Reader::new(&[0, 0, 0, 5, 1, 2]).string().is_err());
        assert!(Reader::new(&[0, 0, 0]).u32().is_err());
        let mut r = Reader::new(&[0, 0, 0, 1, 7, 9]);
        assert_eq!(r.string().unwrap(), [7]);
        assert_eq!(r.u8().unwrap(), 9);
        assert!(r.is_empty());
        assert!(r.u8().is_err());
    }

    // spec: RFC4251:5:1 RFC4251:5:2 RFC4251:5:7 RFC4251:5:8
    // RFC 4251, 5: "byte" is one octet and "byte[n]" n of them; a uint32 is
    // "Stored as four bytes in the order of decreasing significance". A
    // value that is not all there is an error.
    #[test]
    fn bytes_and_uint32() {
        let mut r = Reader::new(&[0xfe, 1, 2, 3, 0x0a, 0x0b, 0x0c, 0x0d]);
        assert_eq!(r.u8().unwrap(), 0xfe);
        assert_eq!(r.take(3).unwrap(), [1, 2, 3]);
        assert_eq!(r.u32().unwrap(), 0x0a0b_0c0d);
        assert!(r.u8().is_err());
        assert!(Reader::new(&[1, 2]).take(3).is_err());
        let mut out = Vec::new();
        put_u32(&mut out, u32::MAX - 1);
        assert_eq!(out, [0xff, 0xff, 0xff, 0xfe]);
    }

    // spec: RFC4251:5:12 RFC4251:5:13 RFC4251:5:14 RFC4251:5:17
    // RFC 4251, 5: a string holds arbitrary binary data, "stored as a
    // uint32 containing its length ... and zero (= empty string) or more
    // bytes", "Terminating null characters are not used"; the example
    // "testing".
    #[test]
    fn strings() {
        let mut out = Vec::new();
        put_string(&mut out, b"testing").unwrap();
        assert_eq!(out, b"\x00\x00\x00\x07testing");
        let all: Vec<u8> = (0..=255).chain([0]).collect();
        for value in [&all[..], &[], &[0]] {
            let mut out = Vec::new();
            put_string(&mut out, value).unwrap();
            assert_eq!(out.len(), 4 + value.len());
            let mut r = Reader::new(&out);
            assert_eq!(r.string().unwrap(), value);
            assert!(r.is_empty());
        }
    }
}
