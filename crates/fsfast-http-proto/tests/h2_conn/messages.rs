//! H11, H12, H16: what a response may hold and what a request is written as.

use bytes::Bytes;
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{Event, FailureKind, SendError, Violation, limits};
use fsfast_http_proto::h2::frame::ErrorCode;
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use fsfast_http_proto::hpack::Decoder;

use crate::support::{Peer, request};
use crate::wire::*;

/// Play a response to stream 1 while stream 3 has a healthy one, and say
/// whether stream 1 was delivered.
fn delivered(method: &Method, response: &[u8]) -> bool {
    let mut peer = Peer::new();
    let first = peer.open_with(method, &HeaderMap::new(), true);
    let second = peer.get();
    peer.server(response).unwrap();
    peer.server(&ok(3, true)).unwrap();
    assert!(peer.complete(second), "the other stream is not touched");
    if !peer.complete(first) {
        let failure = peer.failure(first).unwrap();
        let FailureKind::Local { code, violation } = failure.kind else {
            panic!("{failure:?}")
        };
        assert_eq!(code, ErrorCode::PROTOCOL_ERROR, "{violation}");
        assert!(matches!(violation, Violation::Malformed(_)), "{violation}");
        assert_eq!(peer.resets(1), [code.0]);
        assert!(!failure.may_resend());
        return false;
    }
    true
}

fn head(fields: &[(&str, &str)]) -> Vec<u8> {
    headers(1, true, fields)
}

fn with(name: &str, value: &str) -> Vec<u8> {
    head(&[(":status", "200"), (name, value)])
}

// spec: RFC9113:8.1.1:1, RFC9113:8.1.1:6, RFC9113:8.1.1:8, RFC9113:8.2.1:2, RFC9113:8.2.1:3
// spec: RFC9113:8.2.1:4, RFC9113:8.2.1:5, RFC9113:8.2.1:7, RFC9113:8.2.2:3, RFC9113:8.3:9
// spec: RFC9113:8.3:11, RFC9113:8.3.2:1, RFC9113:8.3.2:2, RFC9113:8.1:8, RFC9113:5.4:4
// spec: RFC9113:8.2.1:1, RFC9113:8.2.1:8, RFC9113:8.3:7
// RFC 9113, 8: a malformed response is a stream error PROTOCOL_ERROR, is not
// handed out, and the connection goes on.
#[test]
fn h11_a_malformed_response_is_a_stream_error() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("upper case", with("X-A", "1")),
        ("space in a name", with("a b", "1")),
        ("control in a name", with("a\x01", "1")),
        ("DEL in a name", with("a\x7f", "1")),
        ("high octet in a name", with("a\u{e9}", "1")),
        ("colon in a name", with("a:b", "1")),
        ("delimiter in a name", with("a(b", "1")),
        ("empty name", with("", "1")),
        ("NUL in a value", with("a", "1\0")),
        ("LF in a value", with("a", "1\n2")),
        ("CR in a value", with("a", "1\r")),
        ("control in a value", with("a", "\x01")),
        ("connection", with("connection", "close")),
        ("keep-alive", with("keep-alive", "1")),
        ("proxy-connection", with("proxy-connection", "1")),
        ("transfer-encoding", with("transfer-encoding", "chunked")),
        ("upgrade", with("upgrade", "h2c")),
        ("te other than trailers", with("te", "gzip")),
        ("unknown pseudo", with(":foo", "1")),
        ("two :status", with(":status", "200")),
        (
            "request pseudo twice",
            head(&[(":status", "200"), (":path", "/"), (":path", "/")]),
        ),
        (
            "pseudo after a field",
            head(&[("a", "1"), (":status", "200")]),
        ),
        ("no :status", head(&[("a", "1")])),
        ("two digits", head(&[(":status", "20")])),
        ("four digits", head(&[(":status", "0200")])),
        ("not digits", head(&[(":status", "2x0")])),
        ("1xx that ends the stream", head(&[(":status", "100")])),
        ("content-length not a number", with("content-length", "x")),
        ("signed content-length", with("content-length", "+0")),
        (
            "two lengths",
            head(&[
                (":status", "200"),
                ("content-length", "0"),
                ("content-length", "1"),
            ]),
        ),
        ("a list of lengths", with("content-length", "0, 0")),
    ];
    for (name, response) in cases {
        assert!(!delivered(&Method::GET, &response), "{name}");
    }
    // DATA before the head, a second head, a trailer section that does not
    // end the stream.
    let trailers_open = [ok(1, false), headers(1, false, &[("x", "1")])].concat();
    for response in [
        data(1, true, b"a"),
        [ok(1, false), ok(1, false)].concat(),
        trailers_open,
    ] {
        assert!(!delivered(&Method::GET, &response));
    }
}

// spec: RFC9113:8.1:15, RFC9113:8.3:8
// RFC 9113, 8.1: after the final head only a trailer section may follow, and
// only with END_STREAM.
#[test]
fn h11_a_second_head_without_end_stream() {
    let mut peer = Peer::new();
    let id = peer.get();
    peer.server(&[ok(1, false), headers(1, false, &[("x", "1")])].concat())
        .unwrap();
    assert!(peer.failure(id).is_some());
}

// spec: none
// Plan O16 line 12 (as today): what RFC 9113 calls malformed and h2 takes is
// taken: a request's pseudo-header field, te: trailers, a name with a quote
// (line 14: left out), whitespace at the ends of a value.
#[test]
fn h11_what_today_takes_is_taken() {
    for response in [
        with(":path", "/"),
        with("te", "trailers"),
        with("a\"b", "1"),
        with("a", " 1\t"),
        [ok(1, false), headers(1, true, &[(":status", "200")])].concat(),
        [headers(1, false, &[(":status", "101")]), ok(1, true)].concat(),
    ] {
        assert!(delivered(&Method::GET, &response), "{response:?}");
    }
    let mut peer = Peer::new();
    let id = peer.get();
    peer.server(&head(&[(":status", "200"), ("a\"b", "1"), ("c", "2")]))
        .unwrap();
    let Some(Event::Response { headers, .. }) = peer.events.first() else {
        panic!("no response")
    };
    assert_eq!(headers.len(), 1);
    assert!(peer.complete(id));
}

// spec: RFC9113:8.1.1:2, RFC9113:8.1.1:3, RFC9113:8.1.1:4, RFC9113:8.1:3, RFC9113:8.1:4
// spec: RFC9113:8.1:9, RFC9113:8.8.4:1, RFC9113:8.8.2:1
// RFC 9113, 8.1.1: content-length equals the DATA octets, except where a
// response has no content.
#[test]
fn h11_content_length_and_the_data() {
    let body = |length: &str, chunks: &[&[u8]]| {
        let mut out = headers(1, false, &[(":status", "200"), ("content-length", length)]);
        for (i, chunk) in chunks.iter().enumerate() {
            out.extend(data(1, i + 1 == chunks.len(), chunk));
        }
        out
    };
    assert!(delivered(&Method::GET, &body("3", &[b"a", b"bc"])));
    assert!(delivered(&Method::GET, &body("3", &[b"abc", b""])));
    assert!(!delivered(&Method::GET, &body("3", &[b"ab"])));
    assert!(!delivered(&Method::GET, &body("3", &[b"abcd", b""])));
    assert!(!delivered(&Method::GET, &body("3", &[b"ab", b"cd"])));
    assert!(!delivered(&Method::GET, &with("content-length", "3")));
    for status in ["204", "304"] {
        let response = head(&[(":status", status), ("content-length", "3")]);
        assert!(delivered(&Method::GET, &response), "{status}");
    }
    assert!(delivered(&Method::HEAD, &with("content-length", "3")));
    let content = [ok(1, false), data(1, true, b"abc")].concat();
    assert!(!delivered(&Method::HEAD, &content), "HEAD has no content");
}

// spec: RFC9113:8.1:5, RFC9113:8.1:7, RFC9113:8.1:12, RFC9113:4.3:2, RFC9113:6.2:2
// spec: RFC9113:8.8.5:1, RFC9113:8.8.5:2, RFC9113:8.8.5:3, RFC9113:5.1:3, RFC9113:5.1:4
// spec: RFC9113:8.1:2
// RFC 9113, 8.1: interim responses, then the head, content and a trailer
// section, which is dropped.
#[test]
fn h16_interim_responses_and_trailers() {
    let mut peer = Peer::new();
    let id = peer.put();
    let octets = [
        headers(1, false, &[(":status", "100")]),
        headers(1, false, &[(":status", "103"), ("link", "</a>")]),
        headers(1, false, &[(":status", "200"), ("a", "1")]),
        data(1, false, b"abc"),
        headers(1, true, &[("x-checksum", "1")]),
    ]
    .concat();
    peer.server(&octets).unwrap();
    assert_eq!(peer.status(id), Some(200));
    assert_eq!(peer.body(id), b"abc");
    assert!(peer.ended(id) && peer.failure(id).is_none());
    let responses = peer
        .events
        .iter()
        .filter(|e| matches!(e, Event::Response { .. }))
        .count();
    assert_eq!(responses, 1);
}

// spec: none
// Plan 7.8: at most 1,000 interim responses.
#[test]
fn i_interim_responses_are_counted() {
    let interim = headers(1, false, &[(":status", "102")]);
    for (n, fine) in [
        (limits::MAX_INTERIM, true),
        (limits::MAX_INTERIM + 1, false),
    ] {
        let mut peer = Peer::new();
        let id = peer.get();
        for _ in 0..n {
            peer.server(&interim).unwrap();
        }
        peer.server(&ok(1, true)).unwrap();
        assert_eq!(peer.complete(id), fine);
        if !fine {
            let FailureKind::Local { violation, .. } = peer.failure(id).unwrap().kind else {
                panic!("not ours")
            };
            assert_eq!(violation, Violation::InterimResponses);
        }
    }
}

/// The fields of the first block we wrote for `stream`, in order.
fn written_fields(peer: &Peer, stream: u32) -> Vec<(String, String)> {
    let mut decoder = Decoder::new();
    decoder.set_max_header_list_size(1 << 20);
    let mut out = Vec::new();
    let mut block = Vec::new();
    for f in peer.frames() {
        if f.kind != HEADERS && f.kind != CONTINUATION {
            continue;
        }
        block.extend_from_slice(&f.payload);
        if f.flags & END_HEADERS != 0 {
            let octets = Bytes::from(std::mem::take(&mut block));
            let mut fields = Vec::new();
            decoder
                .decode(&octets, |field| {
                    fields.push((
                        String::from_utf8(field.name.to_vec()).unwrap(),
                        String::from_utf8(field.value.to_vec()).unwrap(),
                    ));
                })
                .unwrap();
            if f.stream == stream {
                out = fields;
            }
        }
    }
    out
}

fn map(fields: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in fields {
        map.append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_bytes(value.as_bytes()).unwrap(),
        );
    }
    map
}

// spec: RFC9113:8.2:2, RFC9113:8.2.2:1, RFC9113:8.2.2:2, RFC9113:8.2.2:4, RFC9113:8.2.2:5
// spec: RFC9113:8.3:1, RFC9113:8.3:2, RFC9113:8.3:3, RFC9113:8.3:5, RFC9113:8.3:8
// spec: RFC9113:8.3:10, RFC9113:8.3.1:1, RFC9113:8.3.1:2, RFC9113:8.3.1:4, RFC9113:8.3.1:6
// spec: RFC9113:8.3.1:8, RFC9113:8.3.1:16, RFC9113:8.3.1:22, RFC9113:4.3:1, RFC9113:4.3:3
// spec: RFC9113:8.1:1
// RFC 9113, 8.3: the pseudo-header fields first and once; no Host, no
// connection-specific field, no whitespace around a value; a Host field
// becomes :authority.
#[test]
fn h12_what_a_request_is_written_as() {
    let mut peer = Peer::new();
    let headers = map(&[
        ("Host", "other.example:8443"),
        ("Connection", "keep-alive, x-hop"),
        ("X-Hop", "1"),
        ("Keep-Alive", "timeout=5"),
        ("Proxy-Connection", "keep-alive"),
        ("Transfer-Encoding", "chunked"),
        ("Upgrade", "h2c"),
        ("TE", "gzip"),
        ("Accept", "  a \t"),
        ("X-Many", "1"),
        ("X-Many", "2"),
    ]);
    let id = peer.open_with(&Method::GET, &headers, true);
    let want = [
        (":method", "GET"),
        (":scheme", "https"),
        (":authority", "other.example:8443"),
        (":path", "/x"),
        ("accept", "a"),
        ("x-many", "1"),
        ("x-many", "2"),
    ];
    let got = written_fields(&peer, id.get());
    let got: Vec<(&str, &str)> = got.iter().map(|(n, v)| (&**n, &**v)).collect();
    assert_eq!(got, want);

    let te = peer.open_with(&Method::GET, &map(&[("te", "trailers")]), true);
    let got = written_fields(&peer, te.get());
    assert!(got.contains(&("te".into(), "trailers".into())));
}

// spec: RFC9113:8.3.1:15, RFC9113:8.3.1:18, RFC9113:8.3.1:17, RFC9113:10.3:2, RFC9113:10.3:3
// RFC 9113, 8.3.1: a request that cannot be written so is not written.
#[test]
fn h12_what_cannot_be_written() {
    let mut peer = Peer::new();
    let headers = HeaderMap::new();
    let before = peer.written.len();
    let base = request(&Method::GET, &headers, true);
    let mut refused = Vec::new();
    for authority in ["", "user@example.com", "a/b", "a b"] {
        let mut r = base;
        r.authority = authority;
        refused.push(peer.conn.open(&r));
    }
    for path in ["", "x", "*", "/a b", "/a#b"] {
        let mut r = base;
        r.path = path;
        refused.push(peer.conn.open(&r));
    }
    let mut r = base;
    r.scheme = "ftp";
    refused.push(peer.conn.open(&r));
    let connect = Method::CONNECT;
    refused.push(peer.conn.open(&request(&connect, &headers, true)));
    for bad in [
        map(&[("host", "a"), ("host", "b")]),
        map(&[("content-length", "x")]),
        map(&[("content-length", "3")]),
    ] {
        refused.push(peer.conn.open(&request(&Method::PUT, &bad, true)));
    }
    for result in refused {
        assert!(matches!(result, Err(SendError::Invalid(_))), "{result:?}");
    }
    peer.flush();
    assert_eq!(peer.written.len(), before);

    let options = Method::OPTIONS;
    let mut r = request(&options, &headers, true);
    r.path = "*";
    assert!(peer.conn.open(&r).is_ok());
}

// spec: none
// Plan 7.9 row 1: content of another length than declared is not sent.
#[test]
fn h12_content_has_the_declared_length() {
    let headers = map(&[("content-length", "3")]);
    let mut peer = Peer::new();
    let id = peer.open_with(&Method::PUT, &headers, false);
    let mut long = Bytes::from_static(b"abcd");
    assert_eq!(
        peer.conn.send_data(id, &mut long, false),
        Err(SendError::BodyLength)
    );
    let mut short = Bytes::from_static(b"ab");
    assert_eq!(
        peer.conn.send_data(id, &mut short, true),
        Err(SendError::BodyLength)
    );
    assert_eq!(peer.upload(id, &mut short, false), 2);
    let mut rest = Bytes::from_static(b"c");
    assert_eq!(peer.upload(id, &mut rest, true), 1);
    assert_eq!(peer.sent(DATA).pop().unwrap().flags, END_STREAM);
}

// spec: RFC9113:4.1:4, RFC9113:6.5.2:25, RFC9113:4.3:11, RFC9113:6.2:1, RFC9113:8.1:11
// RFC 9113, 4.2: no frame longer than the server's SETTINGS_MAX_FRAME_SIZE,
// 16,384 until it says otherwise; a body is never chunked.
#[test]
fn h12_frames_are_cut_to_the_servers_size() {
    let big = map(&[("x-big", &"v".repeat(40_000))]);
    for (entries, max) in [(&[][..], 16_384), (&[(5_u16, 1_u32 << 16)][..], 1 << 16)] {
        let mut peer = Peer::hello(Default::default(), entries);
        let id = peer.open_with(&Method::PUT, &big, false);
        let mut content = Bytes::from(vec![0; 100_000]);
        peer.server(&[window_update(0, 1 << 20), window_update(id.get(), 1 << 20)].concat())
            .unwrap();
        assert_eq!(peer.upload(id, &mut content, true), 100_000);
        let frames = peer.frames();
        assert!(frames.iter().all(|f| f.payload.len() <= max), "{max}");
        assert!(frames.iter().any(|f| f.payload.len() == max));
        assert_eq!(written_fields(&peer, id.get()).len(), 5);
        let octets: Vec<u8> = peer
            .sent(DATA)
            .iter()
            .flat_map(|f| f.payload.clone())
            .collect();
        assert_eq!(octets.len(), 100_000);
    }
}

// spec: RFC9113:4.3.1:3, RFC9113:4.3.1:4, RFC9113:4.3.1:5, RFC9113:4.3.1:6, RFC9113:4.3.1:7
// spec: RFC9113:6.5.2:1, RFC9113:6.5.2:2, RFC9113:6.5.2:3, RFC9113:4.3.1:1, RFC7541:4.2:1
// spec: RFC7541:4.2:4
// RFC 9113, 4.3.1: our table is at most 4,096 whatever the server allows, and
// a smaller setting is announced in the first block after its
// acknowledgement.
#[test]
fn i13_the_servers_table_size() {
    let first_block = |peer: &Peer| peer.sent(HEADERS).pop().unwrap().payload;
    for (size, start) in [
        (0, &[0x20][..]),
        (100, &[0x3f, 69][..]),
        (65_536, &[0x82][..]),
        (u32::MAX, &[0x82][..]),
    ] {
        let mut peer = Peer::new();
        peer.server(&settings(&[(1, size)])).unwrap();
        peer.get();
        let block = first_block(&peer);
        assert!(block.starts_with(start), "{size}: {block:02x?}");
        // The acknowledgement is written before the block.
        let kinds: Vec<_> = peer.frames().iter().map(|f| (f.kind, f.flags)).collect();
        let ack = kinds.iter().rposition(|k| *k == (SETTINGS, ACK)).unwrap();
        assert!(ack < kinds.len() - 1);
        if size == 0 {
            // Nothing enters a table of 0: the same request is as long again.
            peer.get();
            assert_eq!(first_block(&peer).len(), block.len() - 1);
        }
    }
}

// spec: RFC9113:4.3.1:2, RFC7541:6.3:6, RFC9113:6.5.3:6
// RFC 7541, 6.3: the server may grow the table only after it acknowledged our
// larger setting.
#[test]
fn h5_our_table_size_takes_effect_when_acknowledged() {
    let config = fsfast_http_proto::h2::conn::Config {
        header_table_size: 8192,
        ..Default::default()
    };
    // A size update to 8192, then `:status: 200`.
    let block = [0x3f, 0xe1, 0x3f, 0x88];
    let response = |peer: &mut Peer| peer.server(&frame(HEADERS, END_HEADERS, 1, &block));
    let mut peer = Peer::with(config.clone());
    assert_eq!(peer.frames()[0].payload[..6], [0, 1, 0, 0, 0x20, 0]);
    peer.server(&settings(&[])).unwrap();
    peer.get();
    assert!(response(&mut peer).is_err(), "not acknowledged yet");

    let mut peer = Peer::hello(config, &[]);
    peer.get();
    assert!(response(&mut peer).is_ok());
}
