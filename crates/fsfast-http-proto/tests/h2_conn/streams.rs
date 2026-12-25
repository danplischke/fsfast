//! H6, H7, H13, H14, I9: stream states and identifiers, resets, `GOAWAY` and
//! the number of streams.

use bytes::Bytes;
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{
    Config, ConnectionError, Event, Failure, FailureKind, SendError, limits,
};
use fsfast_http_proto::h2::frame::{ErrorCode, StreamId};
use fsfast_http_proto::header::HeaderMap;

use crate::support::{Peer, request};
use crate::wire::*;

/// The server's frames that a stream can get, each as one octet string.
fn frames_for(stream: u32) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("headers", ok(stream, false)),
        ("data", data(stream, false, b"x")),
        ("rst", rst(stream, 8)),
        ("window", window_update(stream, 1)),
        ("priority", frame(PRIORITY, 0, stream, &[0; 5])),
    ]
}

/// What a frame does to the connection and to the stream.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Act {
    Ignored,
    Connection,
    Stream(u32),
    Failed,
}

fn act(peer: &mut Peer, stream: u32, octets: &[u8]) -> Act {
    let resets = peer.resets(stream).len();
    let failures = peer.events.len();
    if peer.server(octets).is_err() {
        return Act::Connection;
    }
    if let Some(code) = peer.resets(stream).get(resets) {
        return Act::Stream(*code);
    }
    let failed = peer.events[failures..]
        .iter()
        .any(|e| matches!(e, Event::Failed { .. }));
    if failed { Act::Failed } else { Act::Ignored }
}

/// Stream 1 brought into a state.
fn in_state(state: &str) -> Peer {
    let mut peer = Peer::new();
    match state {
        // We still send.
        "open" => {
            peer.put();
        }
        // We are done, the server is not.
        "half-closed (local)" => {
            peer.get();
            peer.server(&ok(1, false)).unwrap();
        }
        // The server is done, we are not.
        "half-closed (remote)" => {
            peer.put();
            peer.server(&ok(1, true)).unwrap();
        }
        "closed" => {
            peer.get();
            peer.server(&ok(1, true)).unwrap();
        }
        "reset" => {
            let id = peer.put();
            peer.conn.cancel(id);
            peer.flush();
        }
        _ => {}
    }
    peer
}

// spec: RFC9113:5.1:5, RFC9113:5.1:13, RFC9113:5.1:14, RFC9113:5.1:26, RFC9113:5.1:33
// spec: RFC9113:5.1:39, RFC9113:5.1:47, RFC9113:5.1:48, RFC9113:5.1:57, RFC9113:6.1:17
// spec: RFC9113:6.4:7, RFC9113:6.4:11, RFC9113:5.1:35, RFC9113:6.9:14, RFC9113:6.9:15
// spec: RFC9113:5.4.2:5, RFC9113:5.4.2:6, RFC9113:5.4.2:9, RFC9113:5.1:1, RFC9113:5:4
// RFC 9113, 5.1: what each frame does in each state of a client's stream.
#[test]
fn h6_every_frame_in_every_state() {
    use Act::{Connection, Failed, Ignored, Stream};
    let closed = ErrorCode::STREAM_CLOSED.0;
    let protocol = ErrorCode::PROTOCOL_ERROR.0;
    // headers, data, rst, window_update, priority
    let table: [(&str, [Act; 5]); 6] = [
        (
            "idle",
            [Connection, Connection, Connection, Connection, Ignored],
        ),
        // A response head opens nothing new; DATA before it is malformed.
        (
            "open",
            [Ignored, Stream(protocol), Failed, Ignored, Ignored],
        ),
        (
            "half-closed (local)",
            [Stream(protocol), Ignored, Failed, Ignored, Ignored],
        ),
        (
            "half-closed (remote)",
            [Stream(closed), Stream(closed), Ignored, Ignored, Ignored],
        ),
        (
            "closed",
            [Stream(closed), Stream(closed), Ignored, Ignored, Ignored],
        ),
        ("reset", [Ignored, Ignored, Ignored, Ignored, Ignored]),
    ];
    for (state, expected) in table {
        for ((name, octets), want) in frames_for(1).into_iter().zip(expected) {
            let mut peer = in_state(state);
            assert_eq!(act(&mut peer, 1, &octets), want, "{name} in {state}");
            if want == Connection {
                let code = peer.goaway().map(|(_, code)| code);
                assert_eq!(code, Some(protocol), "{name} in {state}");
            }
        }
    }
}

// spec: RFC9113:5.1:6, RFC9113:5.1:7, RFC9113:5.1:28, RFC9113:5.1:29, RFC9113:5.1:32
// spec: RFC9113:5.1:42, RFC9113:5.1:43, RFC9113:5.1:44, RFC9113:5.1:45, RFC9113:6.1:11
// spec: RFC9113:8.1:17, RFC9113:8.1:18, RFC9113:6.1:15, RFC9113:5.1:31, RFC9113:5.1:40
// spec: RFC9113:8.8.1:1, RFC9113:8.8.3:1
// RFC 9113, 5.1: END_STREAM of both sides, or a reset, closes a stream.
#[test]
fn h6_the_ends_of_a_stream() {
    let mut peer = Peer::new();
    let bodyless = peer.get();
    assert_eq!(peer.sent(HEADERS)[0].flags, END_STREAM | END_HEADERS);
    let upload = peer.put();
    assert_eq!(peer.sent(HEADERS)[1].flags, END_HEADERS);
    assert_eq!(peer.conn.active_streams(), 2);
    // Half-closed (local): no more content may be sent.
    let mut late = Bytes::from_static(b"abc");
    assert!(peer.conn.send_data(bodyless, &mut late, true).is_err());
    peer.flush();
    assert!(peer.sent(DATA).is_empty());
    peer.server(&ok(1, true)).unwrap();
    peer.server(&ok(3, true)).unwrap();
    assert_eq!(peer.conn.active_streams(), 1, "3 is still sending");
    let mut content = Bytes::from_static(b"abc");
    peer.upload(upload, &mut content, true);
    assert_eq!(peer.sent(DATA)[0].flags, END_STREAM);
    assert_eq!(peer.conn.active_streams(), 0);
    assert_eq!(
        peer.conn.send_data(bodyless, &mut content, true),
        Err(SendError::NoSuchStream)
    );
    assert_eq!(
        peer.conn.send_data(upload, &mut content, true),
        Err(SendError::NoSuchStream)
    );
}

// spec: RFC9113:5.1:46, RFC9113:5.4.2:7, RFC9113:6.4:5, RFC9113:6.4:6, RFC9113:5.4.2:2
// spec: RFC9113:5.4.2:3, RFC9113:5.4.2:1, RFC9113:5.4.2:8, RFC9113:5.4:2, RFC9113:5.4:5
// spec: RFC9113:7:8
// RFC 9113, 5.4.2: a stream error is one RST_STREAM with the stream and a
// code; nothing more is sent on the stream, and the others go on.
#[test]
fn h13_one_reset_per_stream() {
    let mut peer = Peer::new();
    let (bad, good) = (peer.put(), peer.get());
    peer.server(&[ok(1, false), data(1, true, b"a")].concat())
        .unwrap();
    // Two errors on the same stream, one after the other.
    peer.server(&[data(1, false, b"b"), data(1, false, b"c"), ok(1, true)].concat())
        .unwrap();
    assert_eq!(peer.resets(1), [ErrorCode::STREAM_CLOSED.0]);
    // The response was complete: it stands, and only the upload ends.
    assert!(peer.complete(bad));
    let mut content = Bytes::from_static(b"abc");
    assert!(peer.conn.send_data(bad, &mut content, true).is_err());
    peer.conn.cancel(bad);
    peer.flush();
    assert_eq!(peer.resets(1).len(), 1);
    peer.server(&ok(3, true)).unwrap();
    assert!(peer.complete(good));
}

// spec: RFC9113:5.1:30, RFC9113:6.4:1, RFC9113:8.1:21, RFC9113:8.1:19, RFC9113:5:2
// RFC 9113, 8.1: a server may answer before the request ends and say with
// RST_STREAM(NO_ERROR) that it wants no more of it; the response stands.
#[test]
fn h13_a_complete_response_survives_a_reset() {
    let mut peer = Peer::new();
    let id = peer.put();
    peer.server(&[ok(1, false), data(1, true, b"done"), rst(1, 0)].concat())
        .unwrap();
    assert!(peer.complete(id));
    assert!(
        peer.events
            .iter()
            .any(|e| matches!(e, Event::StopSending { .. }))
    );
    let mut content = Bytes::from_static(b"abc");
    assert!(peer.conn.send_data(id, &mut content, true).is_err());
    assert_eq!(peer.conn.active_streams(), 0);
    assert_eq!(
        peer.resets(1),
        Vec::<u32>::new(),
        "no reset answers a reset"
    );
}

fn failure_of(octets: &[u8]) -> Failure {
    let mut peer = Peer::new();
    let id = peer.get();
    peer.server(octets).unwrap();
    peer.failure(id).unwrap()
}

// spec: RFC9113:7:17, RFC9113:7:18, RFC9113:5.1.2:9, RFC9113:7:10, RFC9113:8.7:2
// spec: RFC9113:8.7:3, RFC9113:7:15
// RFC 9113, 8.7: only a refused stream that had no response is certainly
// unprocessed; every other code, and a refusal after a response, is not.
#[test]
fn h13_what_a_reset_says_about_processing() {
    for code in [0, 1, 2, 3, 5, 6, 7, 8, 9, 0xb, 0xc, 0xd, 0xff, u32::MAX] {
        let failure = failure_of(&rst(1, code));
        assert_eq!(failure.kind, FailureKind::Reset(ErrorCode(code)));
        assert_eq!(failure.unprocessed, code == 7, "{code}");
        assert_eq!(failure.may_resend(), code == 7, "{code}");
    }
    for after in [ok(1, false), headers(1, false, &[(":status", "100")])] {
        let failure = failure_of(&[after, rst(1, 7)].concat());
        assert!(!failure.unprocessed && !failure.may_resend());
    }
}

// spec: RFC9113:6.8:3, RFC9113:6.8:4, RFC9113:6.8:5, RFC9113:6.8:12, RFC9113:6.8:16
// spec: RFC9113:6.8:17, RFC9113:6.8:18, RFC9113:6.8:19, RFC9113:6.8:22, RFC9113:8.7:1
// spec: RFC9113:6.8:1, RFC9113:6.8:2, RFC9113:5.4:6
// RFC 9113, 6.8: streams above the last identifier were not processed, those
// up to it go on; a later GOAWAY may lower it; no new stream.
#[test]
fn h14_goaway_names_the_last_stream_the_server_acts_on() {
    let mut peer = Peer::new();
    let ids: Vec<_> = (0..5).map(|_| peer.get()).collect();
    // Stream 7 already has a head: it was processed whatever GOAWAY says.
    peer.server(&ok(7, false)).unwrap();
    peer.server(&goaway(5, 0)).unwrap();
    assert!(peer.failure(ids[0]).is_none());
    assert!(peer.failure(ids[2]).is_none(), "the stream named goes on");
    let seven = peer.failure(ids[3]).unwrap();
    assert!(!seven.unprocessed && !seven.may_resend());
    let nine = peer.failure(ids[4]).unwrap();
    assert_eq!(nine.kind, FailureKind::GoAway(ErrorCode::NO_ERROR));
    assert!(nine.unprocessed && nine.may_resend());
    assert!(!peer.conn.can_open());
    let headers = HeaderMap::new();
    let again = peer.conn.open(&request(&Method::GET, &headers, true));
    assert_eq!(again, Err(SendError::GoingAway));

    // A second GOAWAY lowers the identifier; one that raises it is not
    // believed.
    peer.server(&goaway(1, 0)).unwrap();
    assert!(peer.failure(ids[1]).unwrap().may_resend());
    assert!(peer.failure(ids[2]).unwrap().may_resend());
    peer.server(&goaway(9, 0)).unwrap();
    peer.server(&ok(1, true)).unwrap();
    assert!(peer.complete(ids[0]));
    assert_eq!(peer.conn.error(), None);
}

// spec: RFC9113:6.8:14, RFC9113:6.8:15, RFC9113:5.4.3:1
// RFC 9113, 6.8 and 5.4.3: GOAWAY with an error leaves those above
// unprocessed but not resendable at once, and a lost connection says nothing
// about any stream.
#[test]
fn h14_only_a_certain_answer_is_resendable() {
    let mut peer = Peer::new();
    let (first, second) = (peer.get(), peer.get());
    peer.server(&goaway(1, 2)).unwrap();
    let above = peer.failure(second).unwrap();
    assert!(above.unprocessed && !above.may_resend());
    peer.conn.eof();
    while let Some(event) = peer.conn.poll_event() {
        peer.events.push(event);
    }
    let below = peer.failure(first).unwrap();
    assert_eq!(
        below.kind,
        FailureKind::Connection(ConnectionError::GoAway(ErrorCode::INTERNAL_ERROR))
    );
    assert!(!below.unprocessed && !below.may_resend());

    let mut peer = Peer::new();
    let id = peer.get();
    peer.conn.eof();
    while let Some(event) = peer.conn.poll_event() {
        peer.events.push(event);
    }
    let lost = peer.failure(id).unwrap();
    assert!(!lost.unprocessed && !lost.may_resend());
}

// spec: RFC9113:6.8:6, RFC9113:6.8:20, RFC9113:7:3
// RFC 9113, 6.8: we send GOAWAY before closing, with last stream 0 always, as
// a server opens no stream; open requests go on.
#[test]
fn h14_our_goaway() {
    let mut peer = Peer::new();
    let id = peer.get();
    peer.conn.close();
    peer.conn.close();
    peer.flush();
    assert_eq!(peer.sent(GOAWAY).len(), 1);
    assert_eq!(peer.goaway(), Some((0, 0)));
    let headers = HeaderMap::new();
    let again = peer.conn.open(&request(&Method::GET, &headers, true));
    assert_eq!(again, Err(SendError::Closed));
    peer.server(&ok(1, true)).unwrap();
    assert!(peer.complete(id));
}

// spec: RFC9113:5.1.1:1, RFC9113:5.1.1:2, RFC9113:5.1.1:6, RFC9113:5.1.1:12, RFC9113:5.1.1:5
// spec: RFC9113:5.1.1:8, RFC9113:5.5:2
// RFC 9113, 5.1.1: our streams are odd and increase, and are not used again.
#[test]
fn h7_identifiers_are_odd_and_increase() {
    let mut peer = Peer::new();
    let ids: Vec<_> = (0..4).map(|_| peer.get().get()).collect();
    assert_eq!(ids, [1, 3, 5, 7]);
    peer.server(&ok(7, true)).unwrap();
    assert_eq!(
        peer.get().get(),
        9,
        "a finished stream's number is not reused"
    );
    let wire: Vec<u32> = peer.sent(HEADERS).iter().map(|f| f.stream).collect();
    assert_eq!(wire, [1, 3, 5, 7, 9]);
}

// spec: RFC9113:5.1.1:7, RFC9113:5.1.1:13
// RFC 9113, 5.1.1: a frame on an even stream is a connection error, and near
// the end of the identifiers the connection takes no new stream.
#[test]
fn h7_even_and_last_identifiers() {
    for octets in [ok(2, true), data(4, false, b"a"), rst(2, 0)] {
        let mut peer = Peer::new();
        peer.get();
        assert!(peer.server(&octets).is_err(), "{octets:?}");
    }
    let config = Config {
        first_stream_id: limits::LAST_NEW_STREAM - 1,
        ..Config::default()
    };
    let mut peer = Peer::hello(config, &[]);
    assert_eq!(peer.get().get(), limits::LAST_NEW_STREAM - 1);
    let headers = HeaderMap::new();
    let next = peer.conn.open(&request(&Method::GET, &headers, true));
    assert_eq!(next, Err(SendError::Exhausted));
}

// spec: RFC9113:5.1.2:1, RFC9113:5.1.2:4, RFC9113:5.1.2:5, RFC9113:5.1.2:7, RFC9113:5.1.2:10
// spec: RFC9113:6.5.2:14, RFC9113:6.5.2:15, RFC9113:6.5.2:16, RFC9113:6.5.2:18, RFC9113:6.5.2:19
// spec: RFC9113:10.5:15
// RFC 9113, 5.1.2: we never exceed the limit in force, we assume 100 before
// the server's SETTINGS, and a lowered limit ends no running stream.
#[test]
fn i9_streams_stay_within_the_limit() {
    for limit in [1_u32, 3, 100] {
        let mut peer = Peer::hello(Config::default(), &[(3, limit)]);
        let headers = HeaderMap::new();
        let mut open = Vec::new();
        let mut done = 0;
        let mut most = 0;
        while done < 100 {
            while done + open.len() < 100 {
                match peer.conn.open(&request(&Method::GET, &headers, true)) {
                    Ok(id) => open.push(id),
                    Err(error) => {
                        assert_eq!(error, SendError::TooManyStreams);
                        break;
                    }
                }
            }
            most = most.max(peer.conn.active_streams());
            assert!(peer.conn.active_streams() <= limit);
            let id = open.remove(0);
            peer.server(&ok(id.get(), true)).unwrap();
            done += 1;
        }
        assert_eq!(most, limit);
    }

    let mut peer = Peer::with(Config::default());
    for _ in 0..100 {
        peer.get();
    }
    let headers = HeaderMap::new();
    let more = peer.conn.open(&request(&Method::GET, &headers, true));
    assert_eq!(more, Err(SendError::TooManyStreams));
    peer.server(&hello(&[])).unwrap();
    peer.get();

    // Lowered below what runs, and to 0: the running ones go on.
    let mut peer = Peer::new();
    let (a, b) = (peer.get(), peer.put());
    peer.server(&settings(&[(3, 0)])).unwrap();
    assert!(!peer.conn.can_open());
    assert!(peer.resets(1).is_empty() && peer.failure(a).is_none());
    peer.server(&[ok(1, true), ok(3, true)].concat()).unwrap();
    assert!(peer.complete(a));
    let mut content = Bytes::from_static(b"abc");
    assert_eq!(peer.upload(b, &mut content, true), 3);
    assert!(!peer.conn.can_open(), "a limit of 0 stays");
    peer.server(&settings(&[(3, 1)])).unwrap();
    assert!(peer.conn.can_open());
}

// spec: none
// The counts only: the output buffer holds the request's secrets.
#[test]
fn debug_prints_no_request_fields() {
    let mut peer = Peer::new();
    let mut headers = HeaderMap::new();
    let token = fsfast_http_proto::header::HeaderValue::from_static("secret-token");
    headers.insert("authorization", token);
    peer.conn
        .open(&request(&Method::GET, &headers, true))
        .unwrap();
    let printed = format!("{:?}", peer.conn);
    assert!(printed.contains("active_streams: 1"), "{printed}");
    assert!(
        !printed.contains("secret") && printed.len() < 200,
        "{printed}"
    );
}

// spec: RFC9113:6.4:10
// RFC 9113, 6.4: no RST_STREAM for a stream that was never opened.
#[test]
fn h6_no_reset_for_an_idle_stream() {
    let mut peer = Peer::new();
    let before = peer.written.len();
    peer.conn.cancel(StreamId::new(1).unwrap());
    peer.conn.cancel(StreamId::new(99).unwrap());
    peer.flush();
    assert_eq!(peer.written.len(), before);
}

// spec: RFC9113:5:1, RFC9113:5:3, RFC9113:5:5
// RFC 9113, 5: frames of many streams arrive interleaved; each stream gets
// its own, in the order sent.
#[test]
fn h7_frames_of_many_streams_interleaved() {
    let mut peer = Peer::new();
    let ids: Vec<_> = (0..100).map(|_| peer.get()).collect();
    for id in ids.iter().rev() {
        peer.server(&ok(id.get(), false)).unwrap();
    }
    for part in [b"a", b"b", b"c"] {
        for id in &ids {
            peer.server(&data(id.get(), part == b"c", part)).unwrap();
        }
    }
    for id in ids {
        assert!(peer.complete(id));
        assert_eq!(peer.body(id), b"abc");
    }
}

// spec: RFC9113:6.8:25, RFC9113:6.8:26
// RFC 9113, 6.8: after GOAWAY, blocks of streams it ended still change the
// table and their content still counts against the connection window.
#[test]
fn h14_frames_of_streams_a_goaway_ended() {
    let config = fsfast_http_proto::h2::conn::Config {
        connection_window: 65_535,
        ..Default::default()
    };
    let mut peer = Peer::hello(config, &[]);
    let (kept, dropped) = (peer.get(), peer.get());
    peer.server(&goaway(1, 0)).unwrap();
    assert!(peer.failure(dropped).is_some());
    // `x: y` enters the table from the ended stream's head.
    let insert = [0x88, 0x40, 1, b'x', 1, b'y'];
    peer.server(&frame(HEADERS, END_HEADERS, 3, &insert))
        .unwrap();
    peer.server(&frame(HEADERS, END_HEADERS | END_STREAM, 1, &[0x88, 0xbe]))
        .unwrap();
    assert!(peer.complete(kept));
    assert_eq!(peer.conn.error(), None);

    // Three frames of 16,384 pass half of the 65,535 window.
    let before = peer.credit(0);
    for _ in 0..3 {
        peer.server(&data(3, false, &[0; 16_384])).unwrap();
    }
    assert!(peer.credit(0) >= before + 32_768);
    assert_eq!(peer.conn.error(), None);
}
