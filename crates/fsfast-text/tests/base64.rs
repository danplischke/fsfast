//! base64 and base64url against RFC 4648.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_text::DecodeError;
use fsfast_text::base64::{Base64, STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const ALL: [Base64; 4] = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD];

/// `n` bytes that are not all the same (an LCG, no meaning).
fn bytes(n: usize) -> Vec<u8> {
    let mut x = 12345u32;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (x >> 16) as u8
        })
        .collect()
}

// spec: RFC4648:10:1 RFC4648:10:2 RFC4648:10:3 RFC4648:10:4 RFC4648:10:5 RFC4648:10:6 RFC4648:10:7
// RFC 4648, 10 "Test Vectors": the seven base64 vectors, in both directions.
#[test]
fn the_test_vectors_of_the_rfc() {
    for (data, text) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(STANDARD.encode(data), text);
        assert_eq!(STANDARD.decode(text).unwrap(), data.as_bytes(), "{text}");
        let bare = text.trim_end_matches('=');
        assert_eq!(STANDARD_NO_PAD.encode(data), bare);
        assert_eq!(STANDARD_NO_PAD.decode(bare).unwrap(), data.as_bytes());
    }
}

// spec: RFC4648:9:1 RFC4648:9:3 RFC4648:9:4 RFC4648:9:5 RFC4648:4:3 RFC4648:4:4 RFC4648:4:9 RFC4648:4:10 RFC4648:4:11
// RFC 4648, 9 "Illustrations and Examples": the three examples fix the
// order of the bits (first octet in the most significant bits, characters
// from left to right) and the padding of the three cases of section 4.
#[test]
fn the_examples_of_section_9() {
    let data = [0x14, 0xfb, 0x9c, 0x03, 0xd9, 0x7e];
    for (n, text) in [(6, "FPucA9l+"), (5, "FPucA9k="), (4, "FPucAw==")] {
        assert_eq!(STANDARD.encode(&data[..n]), text);
        assert_eq!(STANDARD.decode(text).unwrap(), &data[..n]);
    }
}

// spec: RFC4648:4:5 RFC4648:4:8 RFC4648:5:3 RFC4648:5:4
// RFC 4648, 4 table 1 and 5 table 2: the 6-bit numbers 0 to 63, packed,
// encode to the alphabet in order; the two alphabets differ in 62 and 63
// only; the pad character is "=".
#[test]
fn both_alphabets_value_by_value() {
    let mut data = Vec::new();
    for q in (0u32..64).collect::<Vec<_>>().chunks(4) {
        let n = (q[0] << 18) | (q[1] << 12) | (q[2] << 6) | q[3];
        data.extend_from_slice(&n.to_be_bytes()[1..]);
    }
    assert_eq!(STANDARD.encode(&data), ALPHABET);
    assert_eq!(URL_SAFE.encode(&data), URL_ALPHABET);
    assert_eq!(STANDARD.decode(ALPHABET).unwrap(), data);
    assert_eq!(URL_SAFE.decode(URL_ALPHABET).unwrap(), data);
    // Section 10 has no base64url vectors: inputs with the values 62 and 63.
    for (data, standard, url) in [
        (&[0xfb, 0xff][..], "+/8=", "-_8="),
        (&[0xff, 0xef], "/+8=", "_-8="),
        (&[0xfb, 0xef, 0xff], "++//", "--__"),
    ] {
        assert_eq!(STANDARD.encode(data), standard);
        assert_eq!(URL_SAFE.encode(data), url);
        assert_eq!(URL_SAFE_NO_PAD.encode(data), url.trim_end_matches('='));
        assert_eq!(URL_SAFE.decode(url).unwrap(), data);
    }
}

// spec: RFC4648:3.1:1 RFC4648:4:1 RFC4648:4:2 RFC4648:4:6
// RFC 4648, 3.1 and 4: no line feed is added however long the output is;
// only characters of the alphabet and the pad occur; the output is whole
// groups of four characters.
#[test]
fn output_is_alphabet_and_padding_in_groups_of_four() {
    for n in 0..400 {
        let text = STANDARD.encode(bytes(n));
        assert_eq!(text.len(), n.div_ceil(3) * 4);
        let body = text.trim_end_matches('=');
        assert_eq!(body.len(), (n * 8).div_ceil(6));
        assert!(body.chars().all(|c| ALPHABET.contains(c)), "{text}");
    }
    let long = STANDARD.encode(bytes(100_000));
    assert!(!long.contains(['\r', '\n']));
}

// spec: RFC4648:3.2:1 RFC4648:5:1 RFC4648:4:2
// RFC 4648, 3.2 and 4: the encoders pad; only the forms that say so in their name
// (JWT segments, RFC 7515) do not. Each decoder takes the form its encoder
// writes: with the padding missing, or there against the name, it refuses.
#[test]
fn padding_is_written_and_required_unless_the_name_says_otherwise() {
    assert_eq!(URL_SAFE.encode("f"), "Zg==");
    assert_eq!(URL_SAFE_NO_PAD.encode("f"), "Zg");
    for text in ["Zg", "Zm8", "Zm9vYg", "Zg="] {
        assert_eq!(STANDARD.decode(text), Err(DecodeError::InvalidLength));
    }
    for text in ["Zg==", "Zm8=", "Zg="] {
        assert!(STANDARD_NO_PAD.decode(text).is_err(), "{text}");
        assert!(URL_SAFE_NO_PAD.decode(text).is_err(), "{text}");
    }
    for codec in ALL {
        for text in ["Z", "Zm9vY"] {
            assert_eq!(codec.decode(text), Err(DecodeError::InvalidLength));
        }
    }
}

// spec: RFC4648:3.5:1 RFC4648:4:7
// RFC 4648, 3.5 and 4: the unused bits of the last character are zero, for
// every value of the last octet.
#[test]
fn the_encoder_writes_zero_pad_bits() {
    let value = |c: char| ALPHABET.find(c).unwrap();
    for a in 0..=255u8 {
        let text = STANDARD_NO_PAD.encode([a]);
        assert_eq!(value(text.chars().last().unwrap()) & 0x0f, 0);
        assert_eq!(STANDARD_NO_PAD.decode(&text).unwrap(), [a]);
        for b in 0..=255u8 {
            let text = STANDARD_NO_PAD.encode([a, b]);
            assert_eq!(value(text.chars().last().unwrap()) & 0x03, 0);
            assert_eq!(STANDARD_NO_PAD.decode(&text).unwrap(), [a, b]);
        }
    }
}

// spec: RFC4648:3.5:2
// RFC 4648, 3.5: a decoder may refuse pad bits that are not zero; this one
// does.
#[test]
fn non_zero_pad_bits_are_refused() {
    for text in ["Zh==", "Zi==", "Zo==", "Zm9=", "Zm+=", "Zm/="] {
        assert_eq!(STANDARD.decode(text), Err(DecodeError::NonZeroPadBits));
        let bare = text.trim_end_matches('=');
        assert_eq!(
            STANDARD_NO_PAD.decode(bare),
            Err(DecodeError::NonZeroPadBits)
        );
    }
}

// spec: RFC4648:3.3:1 RFC4648:5:2 RFC4648:12:2
// RFC 4648, 3.3, 5 and 12: every byte outside the alphabet is refused at
// every position of a group and of the last, short group (NUL, line breaks
// and non-ASCII bytes included); no decoder takes both alphabets.
#[test]
fn every_byte_outside_the_alphabet_is_refused() {
    for (codec, alphabet) in [(STANDARD, ALPHABET), (URL_SAFE, URL_ALPHABET)] {
        // Long enough that the bad byte also falls into whole groups.
        let good = codec.encode(bytes(97));
        assert!(good.ends_with("=="));
        for c in 0..=255u8 {
            let inside = alphabet.as_bytes().contains(&c);
            for i in 0..good.len() - 2 {
                let mut text = good.clone().into_bytes();
                text[i] = c;
                match codec.decode(&text) {
                    Ok(_) => assert!(inside, "byte {c} at {i}"),
                    // The last character has four pad bits.
                    Err(DecodeError::NonZeroPadBits) => {
                        assert!(inside && i == good.len() - 3, "byte {c} at {i}");
                    }
                    Err(e) => {
                        assert_eq!(e, DecodeError::InvalidCharacter);
                        assert!(!inside, "byte {c} at {i}");
                    }
                }
            }
        }
    }
}

// spec: RFC4648:3.3:2 RFC4648:3.3:3
// RFC 4648, 3.3: the permission to ignore pad characters before the end, or
// more of them than the last group needs, is not taken.
#[test]
fn pad_characters_only_end_the_data() {
    for text in [
        "Zg==Zg==",
        "Z=g=",
        "=Zg=",
        "Zg=v",
        "Zg===",
        "Zm9v=",
        "Zm9v====",
        "====",
        "=",
        "==",
        "Z===",
        "Zg==\n",
        "Zm9v\0\0\0\0",
    ] {
        for codec in ALL {
            assert!(codec.decode(text).is_err(), "{text:?}");
        }
    }
}

// spec: none
// Our own rule: a refused text may be a private key or an account key, so
// the error does not quote it.
#[test]
fn errors_do_not_quote_the_input() {
    for text in ["SECRET#K", "SECRETKEYx", "SECRETKEYSECRETKEYSECRETZh=="] {
        let e = STANDARD.decode(text).unwrap_err();
        let said = format!("{e} {e:?}");
        for part in ["SECRET", "#", "35", "Zh"] {
            assert!(!said.contains(part), "{said}");
        }
    }
}
