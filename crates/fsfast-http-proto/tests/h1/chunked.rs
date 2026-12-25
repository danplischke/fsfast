//! Chunked transfer coding, both directions (C8, C9).

use bytes::BytesMut;
use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{
    BodyDecoder, BodyKind, CHUNK_END, ChunkedEncoder, DecodeError, Decoded, EncodeError, limits,
};

use super::reference::decode as reference;
use super::{End, every_split, show};

/// The response with `body` as its chunked coding.
fn chunked(body: &[u8]) -> super::Outcome {
    let wire = [
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nETag: \"a\"\r\n\r\n".as_slice(),
        body,
    ]
    .concat();
    every_split(&Method::GET, &wire)
}

fn ok(wire: &[u8], content: &[u8]) {
    let out = chunked(&[wire, b"NEXT"].concat());
    assert_eq!(out.end, End::Complete, "{}", show(wire));
    assert_eq!(out.body, content, "{}", show(wire));
    assert_eq!(out.rest, b"NEXT", "{}", show(wire));
    assert_eq!(
        out.fields,
        ["transfer-encoding: chunked", "etag: \"a\""],
        "trailers are not merged"
    );
    let (body, taken) = reference(wire).expect("the reference decoder");
    assert_eq!(
        (body.as_slice(), taken),
        (content, wire.len()),
        "{}",
        show(wire)
    );
}

fn bad(wire: &[u8], error: DecodeError) {
    let out = chunked(wire);
    assert_eq!(out.refused(), error, "{}", show(wire));
}

// plan: C8
// spec: RFC9112:7.1:2 RFC9112:7.1:3 RFC9112:7.1:4 RFC9112:7.1:5 RFC9112:7.1:6 RFC9112:7.1:7 RFC9112:7.1:1 RFC9112:6.1:2 RFC9112:7.1:8 RFC9112:6.3:9 RFC9110:6.4:1 RFC9112:7.1.3:1 RFC9112:12.3:1
// RFC 9112, 7.1: chunked-body = *chunk last-chunk trailer-section CRLF, with
// the size in hex and 1*("0") for the last chunk.
#[test]
fn c8_chunks_are_decoded() {
    ok(b"0\r\n\r\n", b"");
    ok(b"000\r\n\r\n", b"");
    ok(b"5\r\nhello\r\n0\r\n\r\n", b"hello");
    ok(b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n", b"Wikipedia");
    ok(
        b"a\r\n0123456789\r\nA\r\n0123456789\r\n0\r\n\r\n",
        b"01234567890123456789",
    );
    ok(b"0005\r\n\r\n0\r\n\r\n0;x\r\n\r\n", b"\r\n0\r\n");
    ok(
        b"1f\r\n0123456789012345678901234567890\r\n00\r\n\r\n",
        b"0123456789012345678901234567890",
    );
    let big = vec![b'x'; 0xabcde];
    let wire = [b"aBcDe\r\n".as_slice(), &big, b"\r\n0\r\n\r\n"].concat();
    ok(&wire, &big);
}

// plan: C8
// spec: RFC9112:7.1.1:1 RFC9112:7.1.1:2 RFC9112:7.1.1:3 RFC9112:7.1.1:4 RFC9112:7.1:5 RFC9112:C.3:4 RFC9110:5.6.3:12 RFC9112:1.2:3 RFC9110:5.6.3:7 RFC9110:5.6.3:8
// RFC 9112, 7.1.1: chunk-ext = *( BWS ";" BWS name [ BWS "=" BWS value ] ),
// a token or a quoted string as value. All are ignored.
#[test]
fn c8_chunk_extensions_are_ignored() {
    for ext in [
        ";a",
        ";a=b",
        ";a=b;c;d=e",
        " ; a = b ",
        "\t;\ta\t=\t\"q\"",
        ";a=\"x;y=z\"",
        ";a=\"quote \\\" inside\"",
        ";a=\"\u{e9}\"",
        " ",
        "  \t",
        // Outside the grammar, and taken by today's client: any octet but CR
        // and LF once past the ";".
        ";a=\x00",
        ";\x01\x7f",
        ";;;",
    ] {
        ok(format!("2{ext}\r\nok\r\n0{ext}\r\n\r\n").as_bytes(), b"ok");
    }
}

// plan: C8
// spec: RFC9112:7.1:4 RFC9112:2.2:5 RFC9112:2.2:3 RFC9112:7.1.1:3
// Plan C4 and C8: the size is 1*HEXDIG, lines of the chunked coding end in
// CRLF (a bare LF does not end them), and no quoted string hides a line end.
#[test]
fn c8_malformed_chunk_framing_is_refused() {
    for wire in [
        "\r\n",
        ";a\r\n",
        " 2\r\nok\r\n",
        "+2\r\nok\r\n",
        "-2\r\nok\r\n",
        "0x2\r\nok\r\n",
        "g\r\n",
        "2 2\r\nok\r\n",
        "2,\r\nok\r\n",
    ] {
        bad(wire.as_bytes(), DecodeError::ChunkSize);
    }
    for wire in [
        "2\nok\r\n0\r\n\r\n",
        "2;a\nok\r\n0\r\n\r\n",
        "2;a=\"x\ny\"\r\nok\r\n0\r\n\r\n",
        "2;a=\"x\ry\"\r\nok\r\n0\r\n\r\n",
        "2\rok\r\n0\r\n\r\n",
        "2\r\r\nok\r\n0\r\n\r\n",
        "2\r\nok\n0\r\n\r\n",
        "2\r\nok0\r\n\r\n",
        "2\r\nokk\r\n0\r\n\r\n",
        "2\r\nok\rx0\r\n\r\n",
        "0\n\r\n",
        "0\r\n\n",
        "0\r\nT: v\n\r\n",
        "0\r\nT: v\r\n\n",
    ] {
        bad(wire.as_bytes(), DecodeError::ChunkFraming);
        assert!(
            reference(wire.as_bytes()).is_none(),
            "{}",
            show(wire.as_bytes())
        );
    }
}

// plan: C8
// spec: RFC9112:7.1:9
// RFC 9112, 7.1: no overflow. 2^64 and above, which would wrap to a small
// number, is refused.
#[test]
fn c8_a_chunk_size_does_not_overflow() {
    assert_eq!(limits::MAX_CHUNK_SIZE_DIGITS, 16);
    for size in [
        "10000000000000000",
        "10000000000000002",
        "fffffffffffffffff",
    ] {
        let out = chunked(format!("{size}\r\nok\r\n0\r\n\r\n").as_bytes());
        assert_eq!(out.body, b"");
        assert_eq!(
            out.refused().to_string(),
            "chunk size of more than 16 hex digits (limit)"
        );
    }
    // The largest size there is is a size: its octets are awaited.
    let out = chunked(b"ffffffffffffffff\r\nok");
    assert_eq!((out.body.as_slice(), out.end), (&b"ok"[..], End::More));
}

// plan: C8
// spec: RFC9112:7.1.2:1 RFC9112:7.1.2:2 RFC9112:7.1.2:4 RFC9112:C.3:5 RFC9110:6.5:1 RFC9110:6.5.1:3 RFC9110:6.5.1:1 RFC9110:6.6.2:3
// RFC 9112, 7.1.2: trailer-section = *( field-line CRLF ), with the rules of
// the header section; we discard the fields and never merge them.
#[test]
fn c8_trailers_are_checked_and_dropped() {
    // An announced trailer need not come.
    let out =
        super::get(b"HTTP/1.1 200 OK\r\nTrailer: X\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
    assert_eq!(out.end, End::Complete);
    ok(
        b"2\r\nok\r\n0\r\nContent-Length: 9\r\netag: b\r\nX:\r\n folded\r\n\r\n",
        b"ok",
    );
    for (wire, error) in [
        ("0\r\nno colon\r\n\r\n", DecodeError::FieldLine),
        ("0\r\nX : 1\r\n\r\n", DecodeError::WhitespaceBeforeColon),
        ("0\r\na b: 1\r\n\r\n", DecodeError::FieldName),
        ("0\r\nX: \x01\r\n\r\n", DecodeError::FieldValue),
        ("0\r\n X: 1\r\n\r\n", DecodeError::LeadingWhitespace),
        ("0\r\nX: a\rb\r\n\r\n", DecodeError::BareCr),
        ("0\r\nX: 1\r\n \x01\r\n\r\n", DecodeError::FieldValue),
        ("0\r\nX: 1\r\n\ta\x00\r\n\r\n", DecodeError::FieldValue),
    ] {
        bad(wire.as_bytes(), error);
    }
}

// plan: C8
// spec: none
// Differential with the reference decoder on generated and mutated bodies:
// we accept what it accepts, with the same content, and the reverse except
// for what the trailer field rules refuse.
#[test]
fn c8_the_decoder_agrees_with_the_reference_decoder() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % (n as u64)).unwrap()
    };
    let (mut accepted, mut refused) = (0, 0);
    for _ in 0..50_000 {
        let mut wire = Vec::new();
        for _ in 0..next(4) {
            let n = 1 + next(20);
            wire.extend_from_slice(format!("{n:x}{}\r\n", ["", ";a", " "][next(3)]).as_bytes());
            wire.extend((0..n).map(|_| b"a\r\n0; "[next(6)]));
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"0\r\n\r\n");
        if next(2) == 0 {
            let at = next(wire.len());
            wire[at] = b"\r\n0 ;:af1\x00"[next(10)];
        }
        let mut decoder = BodyDecoder::new(BodyKind::Chunked);
        let mut buf = BytesMut::from(&wire[..]);
        let mut body = Vec::new();
        let ours = loop {
            match decoder.decode(&mut buf) {
                Ok(Decoded::Data(d)) => body.extend_from_slice(&d),
                Ok(Decoded::End) => break Some(Ok(wire.len() - buf.len())),
                Ok(Decoded::More) => break None,
                Err(e) => break Some(Err(e)),
            }
        };
        match (ours, reference(&wire)) {
            (Some(Ok(taken)), Some((want, n))) => {
                assert_eq!((body, taken), (want, n), "{}", show(&wire));
                accepted += 1;
            }
            (Some(Ok(_)), None) => panic!("we alone accept {}", show(&wire)),
            (other, Some(_)) => {
                assert!(
                    matches!(
                        other,
                        Some(Err(DecodeError::FieldLine | DecodeError::LeadingWhitespace))
                    ),
                    "they alone accept {}: {other:?}",
                    show(&wire)
                );
            }
            (_, None) => refused += 1,
        }
    }
    assert!(accepted > 10_000 && refused > 5_000, "{accepted} {refused}");
}

// plan: C8
// spec: RFC9110:2.1:2 RFC9112:1.2:2 RFC9110:8.6:3
// RFC 9112, 1.2 takes the core rules of RFC 5234: HEXDIG in a chunk size and
// DIGIT in a length are exactly those, over all 256 octets.
#[test]
fn c8_digits_are_the_core_rules() {
    for b in 0..=255_u8 {
        let out = chunked(&[&[b], &b"\r\n"[..]].concat());
        let hex = b"0123456789abcdefABCDEF".contains(&b);
        assert_eq!(matches!(out.end, End::Refused(_)), !hex, "{b:#x}");
        if b != b'\r' && b != b'\n' {
            let wire = [
                &b"HTTP/1.1 200 OK\r\nContent-Length: 1"[..],
                &[b],
                b"0\r\n\r\n",
            ]
            .concat();
            let out = super::get(&wire);
            assert_eq!(out.head.is_some(), b.is_ascii_digit(), "{b:#x}");
        }
    }
}

fn encode(pieces: &[&[u8]]) -> Vec<u8> {
    let mut encoder = ChunkedEncoder::new();
    let mut wire = Vec::new();
    for piece in pieces {
        if let Some(head) = encoder.chunk(piece.len()).unwrap() {
            wire.extend_from_slice(head.as_bytes());
            wire.extend_from_slice(piece);
            wire.extend_from_slice(CHUNK_END);
        }
    }
    wire.extend_from_slice(encoder.finish().unwrap());
    wire
}

// plan: C9
// spec: RFC9112:7.1:2 RFC9112:7.1:3 RFC9112:7.1:5 RFC9112:7.1:10 RFC9112:6.1:3 RFC9112:6.1:4 RFC9110:6.5.1:2 RFC9110:5.6.3:6
// RFC 9112, 7.1: each piece is one chunk (size in hex, CRLF, data, CRLF),
// then 0 CRLF CRLF. An empty piece is no chunk, which would end the body.
#[test]
fn c9_a_stream_is_encoded_as_chunks() {
    assert_eq!(encode(&[]), b"0\r\n\r\n");
    assert_eq!(
        encode(&[b"Wiki", b"", b"pedia"]),
        b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"
    );
    let long = vec![0x0d_u8; 0x1234ab];
    let wire = encode(&[&long, b"x"]);
    assert!(wire.starts_with(b"1234ab\r\n"));
    let (body, taken) = reference(&wire).unwrap();
    assert_eq!((body.len(), taken), (0x1234ac, wire.len()));
    let mut encoder = ChunkedEncoder::new();
    let head = encoder.chunk(usize::MAX).unwrap().unwrap();
    assert_eq!(head.as_bytes(), format!("{:x}\r\n", usize::MAX).as_bytes());
}

// plan: C9
// spec: RFC9112:7.1:2
// Plan C9: the terminating chunk is written once and nothing after it.
#[test]
fn c9_the_last_chunk_is_written_once() {
    let mut encoder = ChunkedEncoder::new();
    assert_eq!(encoder.finish(), Ok(&b"0\r\n\r\n"[..]));
    assert_eq!(encoder.finish(), Err(EncodeError::ChunkAfterEnd));
    assert_eq!(
        encoder.chunk(1).map(|_| ()),
        Err(EncodeError::ChunkAfterEnd)
    );
    assert_eq!(
        encoder.chunk(0).map(|_| ()),
        Err(EncodeError::ChunkAfterEnd)
    );
}
