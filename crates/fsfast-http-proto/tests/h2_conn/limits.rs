//! I1 to I7 and I12: each limit of plan 7.8 cuts a flood off, and the
//! legitimate traffic that looks like it passes. The memory these cost is
//! bounded in `tests/bounds/h2.rs`.

use bytes::Bytes;
use fsfast_http_proto::h2::conn::{Config, ConnectionError, FailureKind, Violation, limits};
use fsfast_http_proto::h2::frame::ErrorCode;

use crate::support::Peer;
use crate::wire::*;

const CALM: ErrorCode = ErrorCode::ENHANCE_YOUR_CALM;

fn calm(violation: Violation) -> ConnectionError {
    ConnectionError::Local {
        code: CALM,
        violation,
    }
}

/// Feed `octets` again and again until the connection ends; how often it went
/// well.
fn until_refused(peer: &mut Peer, octets: &[u8], most: u32) -> (u32, ConnectionError) {
    for n in 0..most {
        if let Err(error) = peer.server(octets) {
            return (n, error);
        }
    }
    panic!("accepted {most} times");
}

// spec: RFC9113:10.5.1:1, RFC9113:10.5.1:2, RFC9113:10.5.1:3, RFC9113:10.5.1:4, RFC9113:10.5.1:5
// spec: RFC9113:6.5.2:29, RFC9113:6.5.2:30
// RFC 9113, 10.5.1: we advertise 16,384 octets of header list, counting 32 a
// field; a longer one fails its request, and its block is still decoded.
#[test]
fn i1_a_header_list_above_the_limit() {
    // `:status` costs 42, `k: v` 34, and `a` its name, value and 32.
    let fits = "x".repeat(16_383 - 42 - 34 - 33);
    let over = "x".repeat(16_383 - 42 - 34 - 32);
    for (value, fine) in [(&fits, true), (&over, false)] {
        for split in [false, true] {
            let mut peer = Peer::new();
            let (a, b) = (peer.get(), peer.get());
            let fields = block(&[(":status", "200"), ("a", value)]);
            // A literal that enters the table, decoded after the limit.
            let mut tail = fields.clone();
            tail.extend([0x40, 1, b'k', 1, b'v']);
            if split {
                peer.server(&frame(HEADERS, END_STREAM, 1, &tail[..5]))
                    .unwrap();
                peer.server(&frame(CONTINUATION, END_HEADERS, 1, &tail[5..]))
                    .unwrap();
            } else {
                peer.server(&frame(HEADERS, END_HEADERS | END_STREAM, 1, &tail))
                    .unwrap();
            }
            // The next block names the table's entry.
            peer.server(&frame(HEADERS, END_HEADERS | END_STREAM, 3, &[0x88, 0xbe]))
                .unwrap();
            assert!(peer.complete(b));
            assert_eq!(peer.complete(a), fine, "{split}");
            if !fine {
                let FailureKind::Local { code, violation } = peer.failure(a).unwrap().kind else {
                    panic!("not ours")
                };
                assert_eq!(violation, Violation::HeaderListSize);
                assert_eq!(code, ErrorCode::PROTOCOL_ERROR);
                assert!(!peer.failure(a).unwrap().may_resend());
                assert!(violation.to_string().contains("16384"));
            }
        }
    }
    assert!(
        Peer::new().frames()[0]
            .payload
            .ends_with(&[0, 6, 0, 0, 0x40, 0])
    );
}

// spec: RFC9113:10.5:16, RFC9113:10.5:17, RFC9113:10.5:1, RFC9113:7:14
// Plan 7.8 and I2: a field block of CONTINUATION frames without end is cut off
// at 64 frames or 262,144 octets, and empty frames cost the allowance.
#[test]
fn i2_continuation_flood() {
    let open = frame(HEADERS, 0, 1, &[0x88]);
    for chunk in [1_usize, 16_384, 0] {
        let mut peer = Peer::new();
        peer.get();
        peer.server(&open).unwrap();
        let more = frame(CONTINUATION, 0, 1, &vec![0; chunk]);
        let (n, error) = until_refused(&mut peer, &more, 2000);
        assert_eq!(error, calm(Violation::FieldBlockSize), "{chunk}");
        let most = match chunk {
            16_384 => (limits::MAX_FIELD_BLOCK - 1) / 16_384,
            _ => limits::MAX_CONTINUATIONS as usize,
        };
        assert_eq!(n as usize, most, "{chunk}");
        assert_eq!(peer.goaway(), Some((0, CALM.0)));
    }
}

// spec: RFC9113:10.5:8, RFC9113:5.4.2:9, RFC9113:5.4.1:7
// Plan 7.8 and I3: we answer the server's errors with at most 1,024
// RST_STREAM over the connection's life, and a reset with none.
#[test]
fn i3_reset_flood() {
    let mut peer = Peer::new();
    for i in 0..limits::MAX_ERROR_RESETS {
        let id = peer.get().get();
        peer.server(&headers(id, true, &[(":status", "200"), ("X", "1")]))
            .unwrap();
        assert_eq!(id, 2 * i + 1);
    }
    let id = peer.get().get();
    let error = peer.server(&headers(id, true, &[("X", "1")])).unwrap_err();
    assert_eq!(error, calm(Violation::ResetFlood));
    assert_eq!(peer.sent(RST_STREAM).len() as u32, limits::MAX_ERROR_RESETS);

    let mut peer = Peer::new();
    for _ in 0..5_000 {
        let id = peer.get().get();
        peer.server(&rst(id, 2)).unwrap();
    }
    assert!(peer.sent(RST_STREAM).is_empty());
    assert_eq!(peer.conn.error(), None);
    assert_eq!(peer.conn.active_streams(), 0);
}

// spec: RFC9113:10.5:7, RFC9113:10.5:9, RFC9113:10.5:12, RFC9113:10.5:14, RFC9113:10.5:4
// Plan I4 and I7: acknowledgements owed are bounded, and a flood of table size
// updates costs a connection error.
#[test]
fn i4_settings_and_ping_floods_while_nothing_is_written() {
    for frame_ in [settings(&[]), ping(false, [0; 8])] {
        let mut peer = Peer::new();
        let mut buf = bytes::BytesMut::new();
        for _ in 0..1000 {
            buf.extend_from_slice(&frame_);
        }
        let error = peer.conn.receive(&mut buf).unwrap_err();
        assert_eq!(error, calm(Violation::Acknowledgements));
    }
    // Read and written in turn, neither is a flood.
    let mut peer = Peer::new();
    for _ in 0..10_000 {
        peer.server(&[settings(&[]), ping(false, [0; 8])].concat())
            .unwrap();
    }
    // A third size update in one block is refused.
    let mut peer = Peer::new();
    peer.get();
    let updates = [0x20, 0x20, 0x20, 0x88];
    assert!(
        peer.server(&frame(HEADERS, END_HEADERS, 1, &updates))
            .is_err()
    );
}

// spec: RFC9113:10.5:10, RFC9113:10.5:13, RFC9113:10.5:17
// Plan I5 and I12: more than 1,024 frames that do no work, without responses
// in between, end the connection; each kind.
#[test]
fn i5_frames_that_do_no_work() {
    let closed = |peer: &mut Peer| {
        peer.get();
        peer.server(&ok(1, true)).unwrap();
    };
    let open = |peer: &mut Peer| {
        peer.get();
        peer.server(&ok(1, false)).unwrap();
    };
    let block_open = |peer: &mut Peer| {
        peer.get();
        peer.server(&frame(HEADERS, 0, 1, &[0x88])).unwrap();
    };
    type Setup<'a> = &'a dyn Fn(&mut Peer);
    let cases: [(&str, Setup, Vec<u8>); 7] = [
        ("empty DATA", &open, data(1, false, b"")),
        ("PRIORITY", &open, frame(PRIORITY, 0, 1, &[0; 5])),
        ("unknown on 0", &open, unknown(0)),
        ("unknown on a closed stream", &closed, unknown(1)),
        (
            "WINDOW_UPDATE on a closed stream",
            &closed,
            window_update(1, 1),
        ),
        ("RST_STREAM on a closed stream", &closed, rst(1, 0)),
        (
            "empty CONTINUATION",
            &block_open,
            frame(CONTINUATION, 0, 1, b""),
        ),
    ];
    for (name, setup, octets) in cases {
        let mut peer = Peer::new();
        setup(&mut peer);
        let (n, error) = until_refused(&mut peer, &octets, 2000);
        if name == "empty CONTINUATION" {
            // The count of CONTINUATION frames comes first.
            assert_eq!(n, limits::MAX_CONTINUATIONS, "{name}");
        } else {
            // A finished response before it may have filled it up.
            assert_eq!(n, limits::ALLOWANCE, "{name}");
            assert_eq!(error, calm(Violation::Useless), "{name}");
        }
    }
}

// spec: RFC9113:10.5:11
// RFC 9113, 10.5: empty DATA at the end, late WINDOW_UPDATE and RST_STREAM,
// small frames read promptly, unknown frames beside each response: all
// legitimate, 10,000 times over on one connection.
#[test]
fn i5_legitimate_small_frames_pass() {
    let mut peer = Peer::new();
    for _ in 0..10_000 {
        let id = peer.get().get();
        peer.server(&[ok(id, false), data(id, true, b"")].concat())
            .unwrap();
        peer.events.clear();
    }
    assert_eq!(peer.conn.error(), None);

    let mut peer = Peer::new();
    for _ in 0..10_000 {
        let id = peer.put();
        let mut content = Bytes::from_static(b"abc");
        peer.upload(id, &mut content, true);
        peer.server(&ok(id.get(), true)).unwrap();
        peer.server(&[window_update(id.get(), 3), rst(id.get(), 0)].concat())
            .unwrap();
        peer.events.clear();
        peer.written.clear();
    }
    assert_eq!(peer.conn.error(), None);

    let mut peer = Peer::new();
    let piece = [0_u8; 100];
    for _ in 0..10_000 {
        let id = peer.get();
        let n = id.get();
        let mut octets = ok(n, false);
        for i in 0..100 {
            octets.extend(data(n, i == 99, &piece));
        }
        peer.server(&octets).unwrap();
        peer.conn.consume(id, 10_000);
        peer.events.clear();
        peer.written.clear();
    }
    assert_eq!(peer.conn.error(), None);

    let mut peer = Peer::new();
    for _ in 0..10_000 {
        let id = peer.get().get();
        let mut octets = ok(id, false);
        for _ in 0..16 {
            octets.extend(unknown(0));
        }
        octets.extend(data(id, true, b"x"));
        peer.server(&octets).unwrap();
        peer.events.clear();
        peer.written.clear();
    }
    assert_eq!(peer.conn.error(), None);
}

// spec: none
// Plan 7.8, as h2: small DATA frames that are not read cost 256 less their
// length, up to half the connection window.
#[test]
fn i5_small_frames_to_a_reader_that_stopped() {
    let config = Config {
        connection_window: 65_535,
        ..Config::default()
    };
    let mut peer = Peer::hello(config, &[]);
    let id = peer.get();
    peer.server(&ok(1, false)).unwrap();
    let octet = data(1, false, b"x");
    // 32,767 / 255.
    let fit = 128;
    for _ in 0..fit {
        peer.server(&octet).unwrap();
    }
    // Read, they are free again.
    peer.conn.consume(id, fit);
    for _ in 0..fit {
        peer.server(&octet).unwrap();
    }
    let (n, error) = until_refused(&mut peer, &octet, 2);
    assert_eq!((n, error), (0, calm(Violation::SmallData)));
}

// spec: none
// Plan 7.8: HEADERS, RST_STREAM and WINDOW_UPDATE that cross our reset are
// free three times a stream, so cancelling is no flood.
#[test]
fn i5_frames_that_cross_our_reset() {
    let mut peer = Peer::new();
    for _ in 0..5_000 {
        let id = peer.put();
        let n = id.get();
        peer.conn.cancel(id);
        peer.server(&[ok(n, false), window_update(n, 1), rst(n, 8)].concat())
            .unwrap();
        peer.events.clear();
        peer.written.clear();
    }
    assert_eq!(peer.conn.error(), None);
    assert!(peer.conn.tracked_streams() <= limits::RESET_MEMORY);
}
