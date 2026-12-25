//! G4: string literals and Huffman padding (RFC 7541, 5.2).

use bytes::BytesMut;
use fsfast_http_proto::hpack::{DecodeError, Decoder, Encoder, FieldRef, HuffmanUse, huffman};

use crate::{decode, encode, owned};

fn huff(coded: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out = BytesMut::new();
    assert!(huffman::decode(coded, 1 << 20, &mut out)?);
    Ok(out.to_vec())
}

fn refused(coded: &[u8]) -> Result<bool, DecodeError> {
    huffman::decode(coded, 1 << 20, &mut BytesMut::new())
}

/// `bits` (a text of 0 and 1, spaces ignored) in octets, filled with `fill`.
fn bits(bits: &str, fill: char) -> Vec<u8> {
    let mut bits: String = bits.chars().filter(|c| *c != ' ').collect();
    while !bits.len().is_multiple_of(8) {
        bits.push(fill);
    }
    (0..bits.len())
        .step_by(8)
        .map(|i| u8::from_str_radix(&bits[i..i + 8], 2).unwrap())
        .collect()
}

// plan: G4
// spec: RFC7541:5.2:10 RFC7541:5.2:11 RFC7541:5.2:12 RFC7541:8.2:5
// "0" is 00000 and "/" is 011000: padding of up to 7 one-bits is dropped, 8
// are an error, and so is a zero among them.
#[test]
fn g4_padding_is_up_to_seven_one_bits() {
    assert_eq!(huff(&[0x63]).unwrap(), b"/");
    assert_eq!(huff(&bits("00000", '1')).unwrap(), b"0");
    // A "0" is 5 bits, so `n` of them leave every count of padding from 0
    // to 7.
    for n in 0..16 {
        let text = "00000".repeat(n);
        assert_eq!(huff(&bits(&text, '1')).unwrap(), vec![b'0'; n]);
    }
    // 8 bits of padding and more, short of the 30 that are EOS.
    for extra in 1..4 {
        let mut coded = bits("00000", '1');
        coded.extend(std::iter::repeat_n(0xff, extra));
        assert_eq!(refused(&coded), Err(DecodeError::HuffmanPadding), "{extra}");
    }
    // A string of only padding.
    assert_eq!(refused(&[0xff]), Err(DecodeError::HuffmanPadding));
    // Padding with a zero in it: "0" then 110, "/" then 10.
    assert_eq!(
        refused(&bits("00000 110", '1')),
        Err(DecodeError::HuffmanPadding)
    );
    assert_eq!(
        refused(&bits("00000", '0')),
        Err(DecodeError::HuffmanPadding)
    );
    assert_eq!(
        refused(&bits("011000", '0')),
        Err(DecodeError::HuffmanPadding)
    );
}

// plan: G4
// spec: RFC7541:5.2:13
// EOS is thirty one-bits: inside a string and at its end.
#[test]
fn g4_the_eos_symbol_is_an_error() {
    let eos = "1".repeat(30);
    for text in [eos.clone(), format!("00000{eos}"), format!("{eos}00000")] {
        assert_eq!(refused(&bits(&text, '1')), Err(DecodeError::HuffmanEos));
    }
    // Also where the string is too long to keep.
    let coded = bits(&format!("0000000000{eos}"), '1');
    assert_eq!(
        huffman::decode(&coded, 1, &mut BytesMut::new()),
        Err(DecodeError::HuffmanEos)
    );
}

// plan: G4
// spec: none
// A string longer than the caller keeps is checked but not stored.
#[test]
fn g4_a_string_above_the_maximum_is_not_stored() {
    let mut coded = BytesMut::new();
    huffman::encode(&[b'a'; 1000], &mut coded);
    for max in [0, 1, 63, 64, 65, 999] {
        let mut out = BytesMut::new();
        assert_eq!(huffman::decode(&coded, max, &mut out), Ok(false));
        assert!(out.len() <= max);
    }
    let mut out = BytesMut::new();
    assert_eq!(huffman::decode(&coded, 1000, &mut out), Ok(true));
    assert_eq!(out[..], [b'a'; 1000]);
}

// plan: G4
// spec: RFC7541:5.2:1 RFC7541:5.2:2 RFC7541:5.2:3 RFC7541:5.2:4
// spec: RFC7541:5.2:5 RFC7541:7.4:3
// The literal: H, a 7-bit length of the octets on the wire, the octets. A
// length beyond the block is an error before anything is allocated.
#[test]
fn g4_a_string_literal_is_raw_or_coded() {
    let raw = b"\x00\x01a\x01b";
    let coded = [0x00, 0x81, 0x1f, 0x81, 0x8f];
    let mut decoder = Decoder::new();
    assert_eq!(decode(&mut decoder, raw), Ok(owned(&[("a", "b")])));
    assert_eq!(decode(&mut decoder, &coded), Ok(owned(&[("a", "b")])));
    // Empty strings in both forms.
    assert_eq!(
        decode(&mut decoder, b"\x00\x00\x80"),
        Ok(owned(&[("", "")]))
    );
    for lies in [
        &b"\x00\x02a"[..],
        b"\x00\x01a\x7f\x80\xff\xff\xff\x0f",
        b"\x00\xff\x80\xff\xff\xff\x0f",
    ] {
        assert_eq!(
            decode(&mut Decoder::new(), lies),
            Err(DecodeError::Truncated)
        );
    }
    let mut encoder = Encoder::new();
    let field = |v| [FieldRef::new(b"a", v)];
    // "b" is one octet either way: raw. "aaaa" is shorter coded.
    assert_eq!(encode(&mut encoder, &field(b"b")), b"\x40\x01a\x01b");
    let block = encode(&mut encoder, &field(b"aaaaaaaa"));
    assert_eq!(block, [0x7e, 0x85, 0x18, 0xc6, 0x31, 0x8c, 0x63]);
    encoder.set_huffman(HuffmanUse::Never);
    assert_eq!(encode(&mut encoder, &field(b"cccc")), b"\x7e\x04cccc");
}
