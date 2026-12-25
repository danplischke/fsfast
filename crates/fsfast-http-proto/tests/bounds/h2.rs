//! I1, I2, I4, I5, I7, I11, I12: what a hostile server can make the
//! connection hold.

use std::time::Instant;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{Config, Connection, Event, Request};
use fsfast_http_proto::header::HeaderMap;
use fsfast_testkit::alloc::{installed, measure};

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend([kind, flags]);
    out.extend(stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// `:status: 200`, indexed, with `END_HEADERS`.
fn ok(stream: u32) -> Vec<u8> {
    frame(1, 4, stream, &[0x88])
}

/// A connection with `streams` requests open and the server's `SETTINGS` read.
fn connection(streams: u32) -> Connection {
    let mut conn = Connection::new(Config::default(), Instant::now());
    let mut buf = BytesMut::from(&[frame(4, 0, 0, &[]), frame(4, 1, 0, &[])].concat()[..]);
    conn.receive(&mut buf).unwrap();
    let headers = HeaderMap::new();
    for _ in 0..streams {
        conn.open(&Request {
            method: &Method::GET,
            scheme: "https",
            authority: "example.com",
            path: "/",
            headers: &headers,
            end_stream: true,
        })
        .unwrap();
    }
    conn
}

/// Give `octets` to the connection in reads of 16 KiB, dropping what comes
/// out; the octets given until it ended, if it did.
fn feed(conn: &mut Connection, octets: &[u8]) -> Option<usize> {
    let mut buf = BytesMut::new();
    let mut out = BytesMut::new();
    let mut given = 0;
    for piece in octets.chunks(16 * 1024) {
        buf.extend_from_slice(piece);
        given += piece.len();
        loop {
            let result = conn.receive(&mut buf);
            while conn.poll_event().is_some() {}
            out.clear();
            conn.take_output(&mut out);
            match result {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => return Some(given),
            }
        }
    }
    None
}

/// The peak of live bytes while `octets`, made beforehand, are fed.
fn peak(mut conn: Connection, octets: &[u8]) -> (bool, usize) {
    assert!(installed());
    let (ended, peak) = measure(|| feed(&mut conn, octets).is_some());
    (ended, peak)
}

const KIB: usize = 1024;

// plan: I1
// spec: RFC9113:10.5.1:1
#[test]
fn i1_a_header_list_above_the_limit_is_not_kept() {
    // One entry of 4,000 octets, then 100,000 references: 400 MB.
    let mut block = vec![0x88, 0x40, 1, b'a', 127, 0xa1, 0x1e];
    block.extend_from_slice(&[b'v'; 4000]);
    block.resize(block.len() + 100_000, 0xbe);
    let mut octets = frame(1, 0, 1, &block[..16_384]);
    let mut rest = block[16_384..].chunks(16_384).peekable();
    while let Some(chunk) = rest.next() {
        let flags = if rest.peek().is_none() { 4 } else { 0 };
        octets.extend(frame(9, flags, 1, chunk));
    }
    let (ended, peak) = peak(connection(1), &octets);
    assert!(!ended);
    assert!(peak < 512 * KIB, "{peak}");
}

// plan: I2
// spec: RFC9113:10.5:16
#[test]
fn i2_a_continuation_flood_holds_one_block() {
    for chunk in [16_384, 1, 0] {
        let mut octets = frame(1, 0, 1, &[0x88]);
        for _ in 0..200 {
            octets.extend(frame(9, 0, 1, &vec![0; chunk]));
        }
        let (ended, peak) = peak(connection(1), &octets);
        assert!(ended);
        assert!(peak < 640 * KIB, "{chunk}: {peak}");
    }
}

// plan: I4, I5, I12
// spec: RFC9113:10.5:9, RFC9113:10.5:10
#[test]
fn i4_i5_i12_floods_hold_nothing() {
    for flood in [
        frame(4, 0, 0, &[]),
        frame(6, 0, 0, &[0; 8]),
        frame(0x42, 0, 0, &[0; 100]),
        frame(2, 0, 1, &[0; 5]),
        frame(0, 0, 1, &[]),
    ] {
        let mut octets = ok(1);
        for _ in 0..100_000 {
            octets.extend_from_slice(&flood);
        }
        let (_, peak) = peak(connection(1), &octets);
        assert!(peak < 128 * KIB, "{:?}: {peak}", &flood[..5]);
    }
}

// plan: I11
// spec: RFC9113:10.5:1
// Small payloads are copied out, so that each does not keep a read buffer of
// 256 KiB alive; the octets arrive as sent.
#[test]
fn i11_small_payloads_do_not_pin_read_buffers() {
    let streams = 16;
    let mut conn = connection(streams);
    for i in 0..streams {
        feed(&mut conn, &ok(2 * i + 1));
    }
    let mut queued: Vec<Bytes> = Vec::with_capacity(1600);
    let (_, peak) = measure(|| {
        for round in 0..100_u8 {
            for i in 0..streams {
                let mut buf = BytesMut::with_capacity(256 * KIB);
                buf.extend_from_slice(&frame(0, 0, 2 * i + 1, &[round]));
                buf.extend_from_slice(&frame(6, 1, 0, &[0; 8]));
                buf.extend_from_slice(&frame(0x42, 0, 0, &[0; 8]));
                // The allowance ends the connection; refill it with work.
                buf.extend_from_slice(&frame(0, 0, 2 * i + 1, &[0; 16_384]));
                conn.receive(&mut buf).unwrap();
                while let Some(event) = conn.poll_event() {
                    if let Event::Data { stream, data } = event {
                        if data.len() == 1 {
                            queued.push(data);
                        } else {
                            conn.consume(stream, data.len());
                        }
                    }
                }
                buf.clear();
                conn.take_output(&mut buf);
            }
        }
    });
    assert_eq!(queued.len(), 1600);
    assert_eq!(queued[1599].as_ref(), [99]);
    assert!(peak < 2 * 1024 * KIB, "{peak}");
}

// plan: I5
// spec: RFC9113:10.5:4
// Cancelling for ever: what is kept for closed streams is bounded.
#[test]
fn closed_streams_are_not_kept() {
    let mut conn = connection(0);
    let headers = HeaderMap::new();
    let mut out = BytesMut::new();
    let (_, peak) = measure(|| {
        for _ in 0..100_000 {
            let id = conn
                .open(&Request {
                    method: &Method::GET,
                    scheme: "https",
                    authority: "example.com",
                    path: "/",
                    headers: &headers,
                    end_stream: true,
                })
                .unwrap();
            conn.cancel(id);
            out.clear();
            conn.take_output(&mut out);
        }
    });
    assert!(conn.tracked_streams() <= 1024);
    assert!(peak < 256 * KIB, "{peak}");
}
