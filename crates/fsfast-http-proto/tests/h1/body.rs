//! Where a response body ends (C6, C7, C10, C14).

use bytes::BytesMut;
use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{BodyDecoder, BodyKind, DecodeError, Decoded};

use super::{End, every_split, get, run};

const NEXT: &[u8] = b"HTTP/1.1 200 OK\r\n";

/// The response to `method` with `head` and `body`, followed by the next
/// response's octets: what is taken as the body, and what stays.
fn framed(method: &Method, status: &str, head: &str, body: &[u8]) -> super::Outcome {
    let wire = [
        format!("HTTP/1.1 {status}\r\n{head}\r\n").as_bytes(),
        body,
        NEXT,
    ]
    .concat();
    every_split(method, &wire)
}

fn assert_empty(out: &super::Outcome, what: &str) {
    assert_eq!(out.kind(), BodyKind::Empty, "{what}");
    assert_eq!(out.body, b"", "{what}");
    assert_eq!(out.end, End::Complete, "{what}");
    assert_eq!(out.rest, NEXT, "{what}");
    assert!(out.persistent(), "{what}");
}

const FRAMING: [&str; 5] = [
    "Content-Length: 5\r\n",
    "Content-Length: x\r\n",
    "Transfer-Encoding: chunked\r\n",
    "Transfer-Encoding: gzip\r\n",
    "",
];

// plan: C6
// spec: RFC9112:6.3:1 RFC9112:6:4 RFC9110:6:1 RFC9110:6.4.1:1 RFC9112:6.1:8 RFC9110:8.6:7 RFC9110:9.3.2:1 RFC9112:6.2:2
// RFC 9112, 6.3 case 1: the response to HEAD ends with its header section,
// whatever its fields say, and the fields stay as received.
#[test]
fn c6_a_response_to_head_has_no_body() {
    for head in FRAMING {
        assert_empty(&framed(&Method::HEAD, "200 OK", head, b""), head);
    }
    let out = framed(&Method::HEAD, "200 OK", "Content-Length: 5\r\n", b"");
    assert_eq!(out.fields, ["content-length: 5"]);
}

// plan: C6
// spec: RFC9110:15.3.5:2
// spec: RFC9112:6.3:2 RFC9112:6.3:3 RFC9110:6.4.1:3 RFC9110:15.4.5:5 RFC9110:8.6:9 RFC9110:8.6:11
// RFC 9112, 6.3 case 1: 204 and 304 have no body whatever the fields say.
#[test]
fn c6_204_and_304_have_no_body() {
    for status in ["204 No Content", "304 Not Modified"] {
        for head in FRAMING {
            assert_empty(&framed(&Method::GET, status, head, b""), head);
        }
    }
}

// plan: C6
// spec: RFC9112:6.3:4 RFC9112:6.3:5 RFC9110:6.4.1:2 RFC9110:9.3.6:10 RFC9110:9.3.6:11 RFC9110:9.3.6:18 RFC9112:4:5
// RFC 9112, 6.3 case 2: after a 2xx to CONNECT the connection is a tunnel;
// the fields that would frame a body are ignored and the octets after the
// head belong to the tunnel.
#[test]
fn c6_a_2xx_to_connect_is_a_tunnel() {
    for status in ["200 OK", "204 x", "299 x"] {
        for head in FRAMING {
            let out = framed(&Method::CONNECT, status, head, b"");
            assert_eq!(out.kind(), BodyKind::Tunnel, "{status} {head}");
            assert_eq!(out.body, b"");
            assert_eq!(out.end, End::Complete);
            assert_eq!(out.rest, NEXT);
            assert!(!out.persistent(), "a tunnel is not pooled");
        }
    }
    let out = run(&Method::CONNECT, &[b"HTTP/1.0 200 OK\r\n\r\n\x16\x03"]);
    assert_eq!(
        (out.kind(), out.rest.as_slice()),
        (BodyKind::Tunnel, &b"\x16\x03"[..])
    );
    // Any other status is a response like any other.
    let out = framed(&Method::CONNECT, "407 x", "Content-Length: 2\r\n", b"no");
    assert_eq!(
        (out.kind(), out.body.as_slice()),
        (BodyKind::Length(2), &b"no"[..])
    );
    let out = framed(&Method::CONNECT, "300 x", "Content-Length: 0\r\n", b"");
    assert_eq!(out.kind(), BodyKind::Length(0));
}

// plan: C6
// spec: RFC9112:C.3:3
// spec: RFC9112:6.3:6 RFC9112:6.1:14 RFC9112:6.3:9
// RFC 9112, 6.3 case 3: Transfer-Encoding overrides Content-Length. The
// response is delivered and the connection is not used again.
#[test]
fn c6_transfer_encoding_overrides_content_length() {
    for fields in [
        "Content-Length: 3\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: 3\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: nonsense\r\n",
    ] {
        let out = framed(&Method::GET, "200 OK", fields, b"2\r\nok\r\n0\r\n\r\n");
        assert_eq!(out.kind(), BodyKind::Chunked, "{fields}");
        assert_eq!((out.body.as_slice(), out.end), (&b"ok"[..], End::Complete));
        assert_eq!(out.rest, NEXT);
        assert!(!out.persistent(), "{fields}");
        // As today's client: the field that was overridden is not passed on.
        assert_eq!(out.fields, ["transfer-encoding: chunked"], "{fields}");
    }
    for (method, coding) in [(Method::GET, "gzip"), (Method::HEAD, "chunked")] {
        let wire =
            format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: {coding}\r\n\r\n");
        let out = every_split(&method, wire.as_bytes());
        assert_eq!(out.fields, [format!("transfer-encoding: {coding}")]);
        assert!(!out.persistent() || method == Method::HEAD);
    }
    let out = framed(
        &Method::GET,
        "200 OK",
        "Transfer-Encoding: chunked\r\n",
        b"0\r\n\r\n",
    );
    assert!(out.persistent());
}

// plan: C6
// plan: C14
// spec: RFC9112:6.3:10 RFC9112:6.1:1 RFC9112:7:1
// RFC 9112, 6.3 case 4: a final coding other than chunked reads to the close
// (and O16 line 6). Names are matched without case, over all lines.
#[test]
fn c6_a_final_coding_other_than_chunked_reads_to_the_close() {
    for fields in [
        "Transfer-Encoding: gzip\r\n",
        "Transfer-Encoding: chunked, gzip\r\n",
        "Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n",
        "Transfer-Encoding: gzip\r\nContent-Length: 2\r\n",
        "Transfer-Encoding: identity\r\n",
        "Transfer-Encoding:\r\n",
        "Transfer-Encoding: ,\r\n",
        "Transfer-Encoding: xchunked\r\n",
    ] {
        let wire = format!("HTTP/1.1 200 OK\r\n{fields}\r\n2\r\nok\r\n0\r\n\r\n");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(out.kind(), BodyKind::UntilClose, "{fields}");
        assert_eq!(out.body, b"2\r\nok\r\n0\r\n\r\n", "as received");
        assert_eq!(out.end, End::More);
        assert!(!out.persistent());
    }
}

// plan: C14
// spec: RFC9112:6.1:2 RFC9112:7:1 RFC9112:6.3:9 RFC9110:5.6.1.2:2 RFC9110:7.6.1:2 RFC9112:6.1:7 RFC9112:13.2:1
// Plan C14: with chunked as the final coding its framing is removed and the
// rest is delivered undecoded, as today (O16 line 7).
#[test]
fn c14_chunked_as_the_final_coding_is_removed() {
    for fields in [
        "Transfer-Encoding: chunked\r\n",
        "Transfer-Encoding: CHUNKED\r\n",
        "Transfer-Encoding: Chunked\r\n",
        "Transfer-Encoding: gzip, chunked\r\n",
        "Transfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: gzip ,\tchunked\t\r\n",
        "Transfer-Encoding: chunked, ,\r\n",
        "Transfer-Encoding: chunked\r\nTransfer-Encoding:\r\n",
        // RFC 9112, 7.2 says a parameter on a compression coding SHOULD be
        // an error; the coding is passed through like any other.
        "Transfer-Encoding: gzip;q=1, chunked\r\n",
    ] {
        let out = framed(
            &Method::GET,
            "200 OK",
            fields,
            b"2\r\n\x1f\x8b\r\n0\r\n\r\n",
        );
        assert_eq!(out.kind(), BodyKind::Chunked, "{fields}");
        assert_eq!(out.body, b"\x1f\x8b", "{fields}");
        assert_eq!(out.rest, NEXT);
        assert!(out.persistent());
    }
}

// plan: C14
// spec: RFC9110:5.6.1.2:2
// RFC 9110, 5.6.1.2: empty elements are ignored, and RFC 9110, 5.5 makes
// obs-text opaque, so chunked is the final coding of all three. Today's
// client, hyper 1.13.1, was run on them: it looks at the text after the last
// comma of the last line and reads all three to the close.
#[test]
fn c14_empty_elements_and_obs_text_do_not_hide_chunked() {
    for coding in [
        &b"Transfer-Encoding: chunked, ,\r\n"[..],
        b"Transfer-Encoding: chunked\r\nTransfer-Encoding:\r\n",
        b"Transfer-Encoding: \xff, chunked\r\n",
    ] {
        let wire = [b"HTTP/1.1 200 OK\r\n", coding, b"\r\n2\r\nok\r\n0\r\n\r\n"].concat();
        let out = every_split(&Method::GET, &wire);
        assert_eq!(out.kind(), BodyKind::Chunked, "{}", super::show(coding));
        assert_eq!((out.body.as_slice(), out.end), (&b"ok"[..], End::Complete));
    }
}

// plan: C6
// spec: none
// RFC 9112, 7.1 says a parameter on chunked SHOULD be an error. Today's
// client takes it for another coding and reads to the close, undecoded; so
// do we (O16 line 6): a deviation.
#[test]
fn c6_chunked_with_a_parameter_is_another_coding() {
    let out = get(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked;q=1\r\n\r\n0\r\n\r\n");
    assert_eq!(out.kind(), BodyKind::UntilClose);
    assert_eq!(out.body, b"0\r\n\r\n");
    assert!(!out.persistent());
}

// plan: C6
// spec: RFC9112:6.1:17
// RFC 9112, 6.1: an HTTP/1.0 message with Transfer-Encoding has faulty
// framing. Refused, as today; without a body it is taken and not reused.
#[test]
fn c6_transfer_encoding_in_http_1_0_is_refused() {
    for fields in [
        "Transfer-Encoding: chunked\r\n",
        "Transfer-Encoding: gzip\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: 2\r\nConnection: keep-alive\r\n",
    ] {
        let wire = format!("HTTP/1.0 200 OK\r\n{fields}\r\n0\r\n\r\n");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(
            out.refused(),
            DecodeError::TransferEncodingInHttp10,
            "{fields}"
        );
        assert_eq!(out.head, None);
    }
    let out = run(
        &Method::HEAD,
        &[b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n"],
    );
    assert_eq!(out.kind(), BodyKind::Empty);
    assert!(!out.persistent());
}

// plan: C6
// spec: RFC9112:6.3:13 RFC9112:6.3:17 RFC9110:8.6:3 RFC9110:8.6:14 RFC9110:8.6:18 RFC9112:6.2:1 RFC9110:8.6:1 RFC9110:6.5.1:1
// RFC 9112, 6.3 cases 5 and 6: equal values in a list are one value, which
// is the number of body octets.
#[test]
fn c6_equal_content_lengths_are_one() {
    for fields in [
        "Content-Length: 2\r\n",
        "Content-Length: 002\r\n",
        "Content-Length: 2, 2\r\n",
        "Content-Length: 2,2 ,\t2\r\n",
        "Content-Length: 2\r\ncontent-length: 2\r\n",
        "Content-Length: 2\r\nContent-Length: 02\r\n",
    ] {
        let out = framed(&Method::GET, "200 OK", fields, b"ok");
        assert_eq!(out.kind(), BodyKind::Length(2), "{fields}");
        assert_eq!((out.body.as_slice(), out.end), (&b"ok"[..], End::Complete));
        assert_eq!(out.rest, NEXT);
        assert!(out.persistent());
    }
    let out = get(b"HTTP/1.1 200 OK\r\nContent-Length: 3495\r\n\r\n");
    assert_eq!(out.kind(), BodyKind::Length(3495));
    let out = framed(&Method::GET, "200 OK", "Content-Length: 0\r\n", b"");
    assert_eq!((out.kind(), out.end), (BodyKind::Length(0), End::Complete));
    assert_eq!(out.rest, NEXT);
}

// plan: C7
// spec: RFC9112:6.3:12 RFC9110:8.6:15
// RFC 9112, 6.3 case 5: every other value is an error that yields no
// response (O16 line 3).
#[test]
fn c7_an_invalid_content_length_is_refused() {
    for fields in [
        "Content-Length: +5\r\n",
        "Content-Length: -5\r\n",
        "Content-Length: 5 5\r\n",
        "Content-Length: 5\t5\r\n",
        "Content-Length: 0x5\r\n",
        "Content-Length: 5.0\r\n",
        "Content-Length: 5;\r\n",
        "Content-Length:\r\n",
        "Content-Length: \r\n",
        "Content-Length: ,\r\n",
        "Content-Length: 5,\r\n",
        "Content-Length: ,5\r\n",
        "Content-Length: 5,,5\r\n",
        "Content-Length: \"5\"\r\n",
        "Content-Length: 5\u{a0}\r\n",
        "Content-Length: 18446744073709551616\r\n",
        "Content-Length: 99999999999999999999999\r\n",
        "Content-Length: 2, 3\r\n",
        "Content-Length: 2\r\nContent-Length: 3\r\n",
        "Content-Length: 2\r\nContent-Length: x\r\n",
        "Content-Length: 2\r\nContent-Length:\r\n",
    ] {
        let wire = format!("HTTP/1.1 200 OK\r\n{fields}\r\nhello");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(out.refused(), DecodeError::ContentLength, "{fields}");
        assert_eq!(out.head, None, "{fields}");
    }
    let out = get(b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\nx");
    assert_eq!(out.kind(), BodyKind::Length(u64::MAX));
    assert_eq!((out.body.as_slice(), out.end), (&b"x"[..], End::More));
}

fn feed(kind: BodyKind, wire: &[u8]) -> (BodyDecoder, Vec<u8>) {
    let mut decoder = BodyDecoder::new(kind);
    let mut buf = BytesMut::from(wire);
    let mut body = Vec::new();
    while let Decoded::Data(d) = decoder.decode(&mut buf).unwrap() {
        body.extend_from_slice(&d);
    }
    (decoder, body)
}

// plan: C7
// plan: C10
// spec: RFC9112:8:5 RFC9110:6.1:1 RFC9112:8:2 RFC9112:6.3:6
// RFC 9112, 6.3 case 6: an end before the last octet is an incomplete
// message, never a short success; also a clean close.
#[test]
fn c10_a_length_delimited_body_cut_off_is_incomplete() {
    for clean in [true, false] {
        for n in 0..5 {
            let (mut decoder, body) = feed(BodyKind::Length(5), &b"hello"[..n]);
            assert_eq!(body, &b"hello"[..n]);
            assert!(!decoder.is_end());
            decoder.eof(clean);
            assert_eq!(
                decoder.decode(&mut BytesMut::new()),
                Err(DecodeError::Incomplete),
                "{n}"
            );
            let mut more = BytesMut::from(&b"hello"[n..]);
            assert_eq!(
                decoder.decode(&mut more),
                Err(DecodeError::Incomplete),
                "an error is final"
            );
        }
        // Complete: how the connection ends afterwards does not matter.
        let (mut decoder, _) = feed(BodyKind::Length(5), b"hello");
        assert!(decoder.is_end());
        decoder.eof(clean);
        assert_eq!(decoder.decode(&mut BytesMut::new()), Ok(Decoded::End));
    }
}

// plan: C10
// spec: RFC9112:8:4 RFC9110:6.1:1
// RFC 9112, 8: a chunked body without its terminating chunk and empty line is
// incomplete, at every place it can be cut.
#[test]
fn c10_a_chunked_body_cut_off_is_incomplete() {
    let wire: &[u8] = b"3;a=1\r\nabc\r\n2\r\nde\r\n0\r\nT: v\r\n\r\n";
    for clean in [true, false] {
        for n in 0..wire.len() {
            let (mut decoder, _) = feed(BodyKind::Chunked, &wire[..n]);
            decoder.eof(clean);
            assert_eq!(
                decoder.decode(&mut BytesMut::new()),
                Err(DecodeError::Incomplete),
                "{n}"
            );
        }
        let (mut decoder, body) = feed(BodyKind::Chunked, wire);
        assert_eq!(body, b"abcde");
        decoder.eof(clean);
        assert_eq!(decoder.decode(&mut BytesMut::new()), Ok(Decoded::End));
    }
}

// plan: C10
// spec: RFC9112:6.3:20 RFC9112:6:1 RFC9110:6.4.1:4 RFC9112:8:6 RFC9110:6.1:2
// RFC 9112, 6.3 case 8 and section 8: without a length the body is what
// comes before the close; it is complete after a clean end (FIN, or
// close_notify over TLS) and incomplete after any other.
#[test]
fn c10_a_close_delimited_body_needs_a_clean_end() {
    let wire = b"HTTP/1.1 200 OK\r\n\r\nall\r\n0\r\n\r\n\x00\xff";
    let out = every_split(&Method::GET, wire);
    assert_eq!(out.kind(), BodyKind::UntilClose);
    assert_eq!(out.body, b"all\r\n0\r\n\r\n\x00\xff");
    assert!(!out.persistent());
    let (mut decoder, _) = feed(BodyKind::UntilClose, b"abc");
    decoder.eof(true);
    assert_eq!(decoder.decode(&mut BytesMut::new()), Ok(Decoded::End));
    let (mut decoder, _) = feed(BodyKind::UntilClose, b"abc");
    decoder.eof(false);
    assert_eq!(
        decoder.decode(&mut BytesMut::new()),
        Err(DecodeError::Incomplete)
    );
}

// plan: C10
// spec: none
// What was read before the connection ended is content: eof does not decide
// anything while octets are still in the buffer.
#[test]
fn c10_the_end_of_the_connection_drops_no_buffered_octet() {
    let chunks = &b"2\r\nok\r\n0\r\n\r\n"[..];
    for (kind, wire, content) in [
        (BodyKind::UntilClose, &b"the end"[..], &b"the end"[..]),
        (BodyKind::Length(7), b"the end", b"the end"),
        (BodyKind::Chunked, chunks, b"ok"),
    ] {
        for clean in [true, false] {
            let mut decoder = BodyDecoder::new(kind);
            let mut buf = BytesMut::from(wire);
            decoder.eof(clean);
            let mut got = Vec::new();
            let end = loop {
                match decoder.decode(&mut buf) {
                    Ok(Decoded::Data(d)) => got.extend_from_slice(&d),
                    Ok(Decoded::More) => panic!("nothing more will come"),
                    other => break other,
                }
            };
            assert_eq!(got, content, "{kind:?}");
            let complete = clean || kind != BodyKind::UntilClose;
            assert_eq!(end.is_ok(), complete, "{kind:?} {clean}");
        }
    }
}

// plan: C6
// spec: RFC9112:6:1 RFC9112:B.2:1
// Body octets are passed on unchanged, as slices of the read buffer.
#[test]
fn c6_body_octets_are_slices_of_the_read_buffer() {
    let octets = b"\r\n\n\r\r\n\x00\xff";
    for (kind, wire) in [
        (BodyKind::Length(8), octets.to_vec()),
        (BodyKind::UntilClose, octets.to_vec()),
        (
            BodyKind::Chunked,
            [b"8\r\n".as_slice(), octets, b"\r\n0\r\n\r\n"].concat(),
        ),
    ] {
        let mut buf = BytesMut::from(&wire[..]);
        let start = buf.as_ptr() as usize + if kind == BodyKind::Chunked { 3 } else { 0 };
        let mut decoder = BodyDecoder::new(kind);
        let Ok(Decoded::Data(data)) = decoder.decode(&mut buf) else {
            panic!("{kind:?}")
        };
        assert_eq!(&data[..], octets);
        assert_eq!(data.as_ptr() as usize, start, "{kind:?}: copied");
    }
}
