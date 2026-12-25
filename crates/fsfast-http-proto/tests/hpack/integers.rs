//! G1: the integers of RFC 7541, 5.1.

use bytes::BytesMut;
use fsfast_http_proto::hpack::DecodeError;
use fsfast_http_proto::hpack::primitive::{decode_integer, encode_integer};

fn written(pattern: u8, prefix: u8, value: u32) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode_integer(&mut out, pattern, prefix, value);
    out.to_vec()
}

fn read(src: &[u8], prefix: u8) -> Result<(u32, usize), DecodeError> {
    let mut rest = src;
    decode_integer(&mut rest, prefix).map(|v| (v, src.len() - rest.len()))
}

// plan: G1
// spec: RFC7541:C.1.1:1 RFC7541:C.1.2:1 RFC7541:C.1.3:1 RFC7541:5.1:5
// spec: RFC7541:5.1:7
// RFC 7541, C.1: 10 and 1337 with a 5-bit prefix, 42 with an 8-bit one.
#[test]
fn g1_the_examples_of_appendix_c_1() {
    for (prefix, value, octets) in [
        (5, 10, &[0b0_1010][..]),
        (5, 1337, &[0x1f, 0x9a, 0x0a]),
        (8, 42, &[0x2a]),
    ] {
        assert_eq!(written(0, prefix, value), octets);
        assert_eq!(read(octets, prefix), Ok((value, octets.len())));
    }
}

// plan: G1
// spec: RFC7541:5.1:1 RFC7541:5.1:2 RFC7541:5.1:3 RFC7541:5.1:4
// spec: RFC7541:5.1:6 RFC7541:5.1:8 RFC7541:1.2:3
// Every prefix length, around every boundary, with the bits above the prefix
// set and an octet behind the integer.
#[test]
fn g1_every_prefix_length() {
    for prefix in 1..=8_u8 {
        let max = (1_u32 << prefix) - 1;
        let pattern = !(max as u8);
        assert_eq!(
            written(pattern, prefix, max - 1),
            [pattern | (max - 1) as u8]
        );
        assert_eq!(written(pattern, prefix, max), [pattern | max as u8, 0]);
        assert_eq!(
            written(0, prefix, max + 127),
            [max as u8, 0x7f],
            "one continuation octet"
        );
        assert_eq!(written(0, prefix, max + 128), [max as u8, 0x80, 0x01]);
        for value in [0, 1, max, max + 1, 16_383, 1 << 31, u32::MAX - 1, u32::MAX] {
            let mut octets = written(pattern, prefix, value);
            let len = octets.len();
            octets.push(0xff);
            assert_eq!(read(&octets, prefix), Ok((value, len)), "{prefix} {value}");
            for cut in 0..len {
                assert_eq!(read(&octets[..cut], prefix), Err(DecodeError::Truncated));
            }
        }
    }
}

// plan: G1
// spec: RFC7541:5.1:9 RFC7541:5.1:10 RFC7541:7.4:2 RFC7541:7.4:1
// Plan 7.8: at most 5 continuation octets and at most 2^32-1.
#[test]
fn g1_an_integer_has_limits_in_value_and_length() {
    // 2^32-1 with a 8-bit prefix, and one more.
    assert_eq!(
        read(&[0xff, 0x80, 0xfe, 0xff, 0xff, 0x0f], 8),
        Ok((u32::MAX, 6))
    );
    assert_eq!(
        read(&[0xff, 0x81, 0xfe, 0xff, 0xff, 0x0f], 8),
        Err(DecodeError::IntegerOverflow)
    );
    // Zero-valued padding: five continuation octets pass, six do not.
    assert_eq!(read(&[0x1f, 0x80, 0x80, 0x80, 0x80, 0x00], 5), Ok((31, 6)));
    assert_eq!(
        read(&[0x1f, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], 5),
        Err(DecodeError::IntegerOverflow)
    );
    // A run that never ends stops at the limit.
    let mut run = vec![0x80; 10_000];
    run[0] = 0xff;
    assert_eq!(read(&run, 7), Err(DecodeError::IntegerOverflow));
}
