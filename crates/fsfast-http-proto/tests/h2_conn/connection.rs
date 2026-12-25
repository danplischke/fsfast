//! H4, H5, H10, H15: the preface, `SETTINGS`, field blocks and the frames
//! that change nothing.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{
    Config, Connection, ConnectionError, Event, FailureKind, PREFACE, SendError, Violation, limits,
};
use fsfast_http_proto::h2::frame::ErrorCode;

use crate::support::{Peer, request};
use crate::wire::{self, *};

fn local(code: ErrorCode, violation: Violation) -> ConnectionError {
    ConnectionError::Local { code, violation }
}

// spec: RFC9113:3.4:1, RFC9113:3.4:2, RFC9113:3.4:3, RFC9113:3.4:4, RFC9113:3.4:5
// spec: RFC9113:3.4:7, RFC9113:3.2:4, RFC9113:8.4:1, RFC9113:6.5:3, RFC9113:6.9.2:4
// spec: RFC9113:5.1.1:4, RFC9113:8.4.2:2
// RFC 9113, 3.4: the client's preface is the 24 octets and a SETTINGS frame;
// ours disables push and asks for the windows of the plan, 7.7.
#[test]
fn h4_the_preface_is_first() {
    let peer = Peer::with(Config::default());
    let hex = "505249202a20485454502f322e300d0a0d0a534d0d0a0d0a";
    let octets: Vec<u8> = (0..24)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    assert_eq!(&peer.written[..24], &octets[..]);
    assert_eq!(&PREFACE[..], b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    let frames = peer.frames();
    let expected = [
        settings(&[(2, 0), (4, 16 << 20), (6, 16_384)]),
        window_update(0, (64 << 20) - 65_535),
    ]
    .concat();
    assert_eq!(peer.written[24..], expected[..]);
    assert_eq!(frames.len(), 2);
}

// spec: RFC9113:3.4:9, RFC9113:3.4:10, RFC9113:3.4:11
// RFC 9113, 3.4: a request goes out behind our preface without waiting; the
// server's SETTINGS is acknowledged once it is read.
#[test]
fn h4_a_request_does_not_wait_for_the_servers_settings() {
    let mut peer = Peer::with(Config::default());
    peer.get();
    let kinds: Vec<_> = peer
        .frames()
        .iter()
        .map(|f| (f.kind, f.flags & ACK))
        .collect();
    assert_eq!(kinds, [(SETTINGS, 0), (WINDOW_UPDATE, 0), (HEADERS, 1)]);
    peer.server(&settings(&[])).unwrap();
    let last = peer.frames().pop().unwrap();
    assert_eq!(
        (last.kind, last.flags, last.payload.len()),
        (SETTINGS, ACK, 0)
    );
}

// spec: RFC9113:3.4:12, RFC9113:3.4:13
// RFC 9113, 3.4: a server that does not begin with its SETTINGS is a
// connection error PROTOCOL_ERROR; no GOAWAY is needed.
#[test]
fn h4_a_server_that_does_not_begin_with_settings() {
    for first in [
        ok(1, true),
        settings_ack(),
        ping(false, [0; 8]),
        b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
    ] {
        let mut peer = Peer::with(Config::default());
        let id = peer.get();
        let error = local(ErrorCode::PROTOCOL_ERROR, Violation::Preface);
        assert_eq!(peer.server(&first), Err(error), "{first:?}");
        assert_eq!(
            peer.failure(id).unwrap().kind,
            FailureKind::Connection(error)
        );
        assert_eq!(peer.goaway(), None);
    }
}

// spec: RFC9113:6.5:5, RFC9113:6.5:6, RFC9113:6.5.3:1, RFC9113:6.5.3:2, RFC9113:6.5.3:3
// spec: RFC9113:6.5.3:5, RFC9113:5.5:2, RFC9113:6.5:4
// RFC 9113, 6.5.3: every SETTINGS is applied in order and acknowledged once,
// with the last of two values; unknown parameters are ignored.
#[test]
fn h5_every_settings_frame_is_acknowledged_once() {
    let mut peer = Peer::new();
    let frames = [
        settings(&[(3, 7), (0x99, 5), (3, 1)]),
        settings(&[(0x8, 1)]),
    ]
    .concat();
    peer.server(&frames).unwrap();
    let acks = peer
        .sent(SETTINGS)
        .iter()
        .filter(|f| f.flags == ACK)
        .count();
    assert_eq!(acks, 3, "one for the hello, one for each of the two");
    assert_eq!(peer.conn.max_streams(), 1);
}

// spec: RFC9113:6.5.2:4, RFC9113:6.5.2:7, RFC9113:8.4:9, RFC9113:8.4.1:5
// RFC 9113, 6.5.2 and 8.4: a server may not set ENABLE_PUSH to anything but
// 0; we never send PUSH_PROMISE and disable push.
#[test]
fn h5_enable_push_from_a_server() {
    Peer::new().server(&settings(&[(2, 0)])).unwrap();
    for value in [1, 2, u32::MAX] {
        let mut peer = Peer::new();
        let error = peer.server(&settings(&[(2, value)])).unwrap_err();
        assert!(matches!(
            error,
            ConnectionError::Local {
                code: ErrorCode::PROTOCOL_ERROR,
                ..
            }
        ));
        assert_eq!(peer.goaway(), Some((0, 1)));
    }
}

// spec: RFC9113:6.5.3:7, RFC9113:7:7
// RFC 9113, 6.5.3: a server that does not acknowledge our SETTINGS may be cut
// off with SETTINGS_TIMEOUT; only when the caller sets a timeout.
#[test]
fn i10_settings_that_are_never_acknowledged() {
    let config = Config {
        settings_timeout: Some(Duration::from_secs(5)),
        ..Config::default()
    };
    let mut peer = Peer::with(config);
    let id = peer.get();
    peer.server(&settings(&[])).unwrap();
    let deadline = peer.conn.poll_timeout().unwrap();
    assert_eq!(deadline, peer.now + Duration::from_secs(5));
    peer.conn
        .handle_timeout(deadline - Duration::from_millis(1));
    assert_eq!(peer.conn.error(), None);
    peer.conn.handle_timeout(deadline);
    peer.flush();
    assert_eq!(peer.goaway(), Some((0, ErrorCode::SETTINGS_TIMEOUT.0)));
    while let Some(event) = peer.conn.poll_event() {
        assert!(matches!(event, Event::Failed { stream, .. } if stream == id));
    }
    let headers = fsfast_http_proto::header::HeaderMap::new();
    let again = peer.conn.open(&request(&Method::GET, &headers, true));
    assert_eq!(again.unwrap_err(), SendError::Closed);
}

// spec: none
// Plan I10: a PING that is not answered ends the connection; an answer in time
// clears the deadline, another payload does not.
#[test]
fn i10_a_ping_that_is_not_answered() {
    let mut peer = Peer::new();
    let id = peer.get();
    assert!(peer.conn.ping(peer.now));
    assert!(!peer.conn.ping(peer.now), "one at a time");
    peer.flush();
    let payload: [u8; 8] = peer.sent(PING)[0].payload.clone().try_into().unwrap();
    peer.server(&ping(true, [0xff; 8])).unwrap();
    let deadline = peer.conn.poll_timeout().unwrap();
    assert_eq!(deadline, peer.now + Config::default().ping_timeout);
    peer.server(&ping(true, payload)).unwrap();
    assert_eq!(peer.conn.poll_timeout(), None);

    assert!(peer.conn.ping(peer.now));
    let deadline = peer.conn.poll_timeout().unwrap();
    peer.conn.handle_timeout(deadline);
    assert_eq!(peer.conn.error(), Some(ConnectionError::PingTimeout));
    while let Some(event) = peer.conn.poll_event() {
        let Event::Failed { stream, failure } = event else {
            panic!("{event:?}")
        };
        assert_eq!(stream, id);
        assert!(!failure.may_resend());
    }
    assert!(!peer.conn.can_open());
}

// spec: RFC9113:6.7:2, RFC9113:6.7:7, RFC9113:6.7:8, RFC9113:6.7:10, RFC9113:6.7:11
// spec: RFC9113:6.7:1, RFC9113:10.5:6
// RFC 9113, 6.7: a PING is answered with its payload and the ACK flag, ahead
// of content; an answer is not answered.
#[test]
fn h15_a_ping_is_answered_and_an_answer_is_not() {
    let mut peer = Peer::new();
    let id = peer.put();
    let mut data = Bytes::from_static(b"abc");
    let _ = peer.server(&ping(false, *b"12345678"));
    let _ = peer.server(&ping(true, *b"abcdefgh"));
    peer.upload(id, &mut data, true);
    let frames = peer.frames();
    let pings: Vec<_> = frames.iter().filter(|f| f.kind == PING).collect();
    assert_eq!(pings.len(), 1);
    assert_eq!(
        (pings[0].flags, &pings[0].payload[..]),
        (ACK, &b"12345678"[..])
    );
    let at = |kind| frames.iter().position(|f| f.kind == kind).unwrap();
    assert!(at(PING) < at(DATA));
}

// spec: RFC9113:4.3:8, RFC9113:5.1:2, RFC9113:5.5:4, RFC9113:6.2:17, RFC9113:6.10:6
// spec: RFC9113:6.10:11, RFC9113:8.1:10, RFC9113:5.4.1:1, RFC9113:6.3:10
// RFC 9113, 6.10: nothing may stand between a HEADERS without END_HEADERS and
// its CONTINUATION frames, not even a frame of an unknown type.
#[test]
fn h10_nothing_stands_between_the_parts_of_a_block() {
    let open = frame(HEADERS, 0, 1, &block(&[(":status", "200")]));
    for between in [
        ping(false, [0; 8]),
        unknown(1),
        unknown(0),
        data(1, false, b"a"),
        frame(PRIORITY, 0, 1, &[0; 5]),
        frame(CONTINUATION, END_HEADERS, 3, b""),
        window_update(0, 1),
    ] {
        let mut peer = Peer::new();
        peer.get();
        peer.get();
        let octets = [open.clone(), between.clone()].concat();
        assert_eq!(
            peer.server(&octets),
            Err(local(ErrorCode::PROTOCOL_ERROR, Violation::FieldBlock)),
            "{between:?}"
        );
    }
    // A CONTINUATION without a block.
    let mut peer = Peer::new();
    peer.get();
    assert!(
        peer.server(&frame(CONTINUATION, END_HEADERS, 1, b""))
            .is_err()
    );
}

// spec: RFC9113:4.3:5, RFC9113:4.3:6, RFC9113:4.3:7, RFC9113:6.2:19, RFC9113:6.10:2
// spec: RFC9113:6.10:7, RFC9113:8.8.3:2, RFC9113:5.1:2
// RFC 9113, 4.3: a block in one frame, or spread over many, empty ones too,
// is the same response; it is delivered only when complete.
#[test]
fn h10_a_block_is_decoded_when_it_is_complete() {
    let fields = block(&[(":status", "200"), ("x-a", "0123456789")]);
    for parts in [1, 2, 7, fields.len()] {
        let mut peer = Peer::new();
        let id = peer.get();
        let size = fields.len().div_ceil(parts);
        let chunks: Vec<&[u8]> = fields.chunks(size).collect();
        peer.server(&frame(HEADERS, END_STREAM, 1, chunks[0]))
            .unwrap();
        for (i, chunk) in chunks.iter().enumerate().skip(1) {
            assert!(peer.status(id).is_none());
            peer.server(&frame(CONTINUATION, 0, 1, b"")).unwrap();
            let flags = if i + 1 == chunks.len() {
                END_HEADERS
            } else {
                0
            };
            peer.server(&frame(CONTINUATION, flags, 1, chunk)).unwrap();
        }
        if chunks.len() == 1 {
            peer.server(&frame(CONTINUATION, END_HEADERS, 1, b""))
                .unwrap();
        }
        assert!(peer.complete(id), "{parts}");
        let Some(Event::Response { headers, .. }) = peer.events.first() else {
            panic!("no response")
        };
        assert_eq!(headers.get("x-a").unwrap().as_bytes(), b"0123456789");
    }
}

// spec: RFC9113:4.3:12, RFC9113:4.3:13, RFC9113:5.1:49, RFC9113:5.1:50, RFC9113:5.1:51
// spec: RFC9113:10.5.1:5, RFC9113:6.2:23
// RFC 9113, 4.3: the block of a stream we reset is still decoded, so that
// what it put into the table can be named by the next one.
#[test]
fn h13_the_tables_stay_in_step_for_a_reset_stream() {
    let mut peer = Peer::new();
    let (first, second) = (peer.get(), peer.get());
    peer.conn.cancel(first);
    peer.flush();
    // `:status: 200` indexed, and a literal that enters the table.
    let mut block = vec![0x88, 0x40, 1, b'x', 1, b'y'];
    peer.server(&frame(HEADERS, END_HEADERS | END_STREAM, 1, &block))
        .unwrap();
    // Index 62: the first entry of the dynamic table.
    block = vec![0x88, 0xbe];
    peer.server(&frame(HEADERS, END_HEADERS | END_STREAM, 3, &block))
        .unwrap();
    assert!(peer.complete(second));
    let headers = peer.events.iter().find_map(|e| match e {
        Event::Response { headers, .. } => Some(headers),
        _ => None,
    });
    assert_eq!(headers.unwrap().get("x").unwrap().as_bytes(), b"y");
}

// spec: RFC9113:4.3:14, RFC9113:5.4.1:4, RFC9113:7:12
// RFC 9113, 4.3: every decoding error is a connection error COMPRESSION_ERROR.
#[test]
fn h10_a_block_that_does_not_decode_ends_the_connection() {
    // Index 0, index past the tables, a cut integer, a size update above
    // 4,096, one after a field, EOS in a string.
    let bad: [&[u8]; 6] = [
        &[0x80],
        &[0xff, 0x7f],
        &[0x7f],
        &[0x3f, 0xe2, 0x1f],
        &[0x88, 0x20],
        &[0x40, 0x84, 0xff, 0xff, 0xff, 0xff, 0],
    ];
    for block in bad {
        let mut peer = Peer::new();
        peer.get();
        let error = peer
            .server(&frame(HEADERS, END_HEADERS, 1, block))
            .unwrap_err();
        assert!(
            matches!(
                error,
                ConnectionError::Local {
                    code: ErrorCode::COMPRESSION_ERROR,
                    violation: Violation::Compression(_)
                }
            ),
            "{block:?}: {error}"
        );
        assert_eq!(peer.goaway(), Some((0, 9)));
    }
}

// spec: RFC9113:5.4.1:2, RFC9113:5.4.1:3, RFC9113:5.4.1:8, RFC9113:5.4.2:4, RFC9113:5.4:1
// spec: RFC9113:5.4:10, RFC9113:6.8:13, RFC9113:5.4:7
// RFC 9113, 5.4.1: after a connection error we write GOAWAY with the code and
// last stream 0, and nothing else; every call says why.
#[test]
fn nothing_follows_the_goaway_of_a_connection_error() {
    let mut peer = Peer::new();
    let (a, b) = (peer.put(), peer.get());
    let error = peer.server(&data(5, false, b"x")).unwrap_err();
    assert_eq!(error, local(ErrorCode::PROTOCOL_ERROR, Violation::State));
    assert_eq!(peer.goaway(), Some((0, 1)));
    for id in [a, b] {
        assert_eq!(
            peer.failure(id).unwrap().kind,
            FailureKind::Connection(error)
        );
        assert!(!peer.failure(id).unwrap().unprocessed);
    }
    let written = peer.written.len();
    let mut data_ = Bytes::from_static(b"abc");
    assert_eq!(
        peer.conn.send_data(a, &mut data_, true),
        Err(SendError::Closed)
    );
    peer.conn.cancel(b);
    peer.conn.consume(a, 10);
    peer.conn.close();
    peer.conn.eof();
    assert!(!peer.conn.ping(peer.now));
    assert_eq!(peer.server(&ping(false, [0; 8])), Err(error));
    assert_eq!(peer.written.len(), written);
    assert_eq!(peer.conn.active_streams(), 0);
}

// spec: RFC9113:4.1:7, RFC9113:5.5:1, RFC9113:5.5:3, RFC9113:5.1:59, RFC9113:5.1:36
// spec: RFC9113:5.1:58, RFC9113:6.3:2, RFC9113:6.3:9, RFC9113:5.3.2:1, RFC9113:5.3.2:2
// spec: RFC9113:4.1:15
// RFC 9113, 5.5 and 6.3: unknown frames and PRIORITY are discarded in every
// state, on stream 0 and on idle and closed streams, and change nothing.
#[test]
fn h15_frames_that_change_nothing() {
    let mut peer = Peer::new();
    let id = peer.get();
    let priority = |stream| frame(PRIORITY, 0, stream, &[0; 5]);
    let noise = |stream: u32| [unknown(stream), priority(stream.max(1))].concat();
    peer.server(&[noise(0), noise(1), noise(99), noise(2)].concat())
        .unwrap();
    peer.server(&ok(1, false)).unwrap();
    peer.server(&[noise(1), data(1, true, b"abc"), noise(1)].concat())
        .unwrap();
    assert!(peer.complete(id));
    assert_eq!(peer.body(id), b"abc");
    assert_eq!(peer.conn.error(), None);
}

// spec: RFC9113:6.5:14
// RFC 9113, 6.5 and 6.6: a PUSH_PROMISE is a connection error, as we disable
// push; so is SETTINGS that is not well formed.
#[test]
fn h15_push_promise_and_bad_settings() {
    for bad in [
        frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2]),
        frame(SETTINGS, 0, 0, &[0; 5]),
    ] {
        let mut peer = Peer::new();
        peer.get();
        assert!(peer.server(&bad).is_err());
        assert!(peer.goaway().is_some());
    }
}

// spec: RFC9113:5.4.1:6
// RFC 9113, 5.4.1: the end of the transport fails what is not answered.
#[test]
fn the_end_of_the_transport() {
    let mut peer = Peer::new();
    let (answered, open) = (peer.put(), peer.get());
    peer.server(&ok(1, true)).unwrap();
    peer.conn.eof();
    while let Some(event) = peer.conn.poll_event() {
        peer.events.push(event);
    }
    assert!(
        peer.events
            .iter()
            .any(|e| matches!(e, Event::StopSending { stream } if *stream == answered))
    );
    let failure = peer.failure(open).unwrap();
    assert_eq!(
        failure.kind,
        FailureKind::Connection(ConnectionError::Closed)
    );
    assert!(!failure.unprocessed);
}

// spec: none
// Plan 7.8: at most 64 answers wait before the reader stops, so a peer that
// does not read cannot make us queue without bound.
#[test]
fn i4_reading_stops_while_answers_wait() {
    let mut conn = Connection::new(Config::default(), std::time::Instant::now());
    let mut out = BytesMut::new();
    conn.take_output(&mut out);
    let mut buf = BytesMut::from(&hello(&[])[..]);
    for _ in 0..20 {
        buf.extend_from_slice(&settings(&[]));
        buf.extend_from_slice(&ping(false, [0; 8]));
    }
    for _ in 0..30 {
        buf.extend_from_slice(&ping(false, [0; 8]));
    }
    buf.extend_from_slice(&settings(&[]));
    assert_eq!(
        conn.receive(&mut buf),
        Err(local(
            ErrorCode::ENHANCE_YOUR_CALM,
            Violation::Acknowledgements
        ))
    );

    let mut conn = Connection::new(Config::default(), std::time::Instant::now());
    let mut buf = BytesMut::from(&hello(&[])[..]);
    for _ in 0..31 {
        buf.extend_from_slice(&settings(&[]));
        buf.extend_from_slice(&ping(false, [0; 8]));
    }
    for _ in 0..2 {
        buf.extend_from_slice(&ping(false, [0; 8]));
    }
    buf.extend_from_slice(&settings(&[]));
    assert_eq!(conn.receive(&mut buf), Ok(true));
    assert!(!buf.is_empty());
    let mut out = BytesMut::new();
    conn.take_output(&mut out);
    assert_eq!(conn.receive(&mut buf), Ok(false));
    assert!(buf.is_empty());
    assert!(wire::frames(&out).len() >= limits::MAX_CONTROL_QUEUE as usize);
}
