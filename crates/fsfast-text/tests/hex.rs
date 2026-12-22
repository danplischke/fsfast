//! base16 against RFC 4648, 8.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_text::{DecodeError, hex};

// spec: RFC4648:10:10 RFC4648:10:11 RFC4648:10:12 RFC4648:10:13 RFC4648:10:14 RFC4648:10:15 RFC4648:10:16
// RFC 4648, 10 "Test Vectors": the seven base16 vectors, in both directions,
// in upper case as the RFC writes them and in lower case as we send them.
#[test]
fn the_test_vectors_of_the_rfc() {
    for (data, text) in [
        ("", ""),
        ("f", "66"),
        ("fo", "666F"),
        ("foo", "666F6F"),
        ("foob", "666F6F62"),
        ("fooba", "666F6F6261"),
        ("foobar", "666F6F626172"),
    ] {
        assert_eq!(hex::encode_upper(data), text);
        assert_eq!(hex::encode(data), text.to_ascii_lowercase());
        assert_eq!(hex::decode(text).unwrap(), data.as_bytes());
        assert_eq!(
            hex::decode(text.to_ascii_lowercase()).unwrap(),
            data.as_bytes()
        );
    }
}

// spec: RFC4648:8:2 RFC4648:8:3 RFC4648:8:4 RFC4648:3.4:1
// RFC 4648, 8, table 5: every octet is two characters, the high four bits
// first, from the table's alphabet. `encode` writes its lower-case form,
// which AWS and Google signatures are defined over.
#[test]
fn every_octet_is_two_digits_high_nibble_first() {
    let table = b"0123456789ABCDEF";
    let all: Vec<u8> = (0..=255).collect();
    let mut upper = String::new();
    for b in &all {
        upper.push(char::from(table[usize::from(b >> 4)]));
        upper.push(char::from(table[usize::from(b & 15)]));
    }
    assert_eq!(hex::encode_upper(&all), upper);
    assert_eq!(hex::encode(&all), upper.to_ascii_lowercase());
    assert_eq!(hex::decode(&upper).unwrap(), all);
}

// spec: RFC4648:8:1
// RFC 4648, 8: hex is case-insensitive; the cases may be mixed.
#[test]
fn the_decoder_ignores_case() {
    for text in ["abcdef09", "ABCDEF09", "aBcDEf09"] {
        assert_eq!(hex::decode(text).unwrap(), [0xab, 0xcd, 0xef, 0x09]);
    }
}

// spec: RFC4648:3.2:2 RFC4648:8:5 RFC4648:3.3:1 RFC4648:12:2
// RFC 4648, 3.2, 3.3, 8 and 12: base16 has no padding, and every byte that
// is not a digit is refused at both positions, "=" and NUL included.
#[test]
fn every_byte_that_is_no_digit_is_refused() {
    for c in 0..=255u8 {
        for i in 0..64 {
            let mut text = [b'7'; 64];
            text[i] = c;
            let mut out = [0; 32];
            let expected = if c.is_ascii_hexdigit() {
                Ok(())
            } else {
                Err(DecodeError::InvalidCharacter)
            };
            assert_eq!(hex::decode(text).map(drop), expected, "byte {c} at {i}");
            assert_eq!(hex::decode_to_slice(text, &mut out), expected);
        }
    }
    assert!(!hex::encode([0; 5]).contains('='));
}

// spec: RFC4648:12:1 RFC4648:8:2
// RFC 4648, 8 and 12: no write past the output. An odd number of digits and an
// output of another size than the text has bytes are errors.
#[test]
fn lengths_are_checked() {
    for text in ["1", "123", "zzz"] {
        assert_eq!(hex::decode(text), Err(DecodeError::InvalidLength));
        assert_eq!(
            hex::decode_to_slice(text, &mut [0; 1]),
            Err(DecodeError::InvalidLength)
        );
    }
    let mut out = [9; 2];
    for text in ["", "11", "112233"] {
        assert_eq!(
            hex::decode_to_slice(text, &mut out),
            Err(DecodeError::OutputLength)
        );
    }
    assert_eq!(out, [9; 2]);
    assert_eq!(hex::decode_to_slice("1122", &mut out), Ok(()));
    assert_eq!(out, [0x11, 0x22]);
}
