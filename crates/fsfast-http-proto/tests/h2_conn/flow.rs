//! H8, H9, I6: flow control in both directions.

use bytes::Bytes;
use fsfast_http_proto::h2::conn::{Config, ConnectionError, Violation};
use fsfast_http_proto::h2::frame::{ErrorCode, StreamId};

use crate::support::Peer;
use crate::wire::{self, *};

const SMALL: u32 = 65_535;

/// Windows of 65,535 for a stream and twice that for the connection.
fn small() -> Config {
    Config {
        stream_window: SMALL,
        connection_window: 2 * SMALL,
        ..Config::default()
    }
}

fn zeros(n: usize) -> Bytes {
    Bytes::from(vec![0; n])
}

/// The content octets we wrote on `stream`.
fn sent_on(peer: &Peer, stream: u32) -> usize {
    peer.sent(DATA)
        .iter()
        .filter(|f| f.stream == stream)
        .map(|f| f.payload.len())
        .sum()
}

// spec: RFC9113:5.2.1:3, RFC9113:5.2.1:4, RFC9113:5.2.1:7, RFC9113:6.9.1:1, RFC9113:6.9.1:4
// spec: RFC9113:6.9.1:8, RFC9113:6.9.2:1, RFC9113:6.9.2:2, RFC9113:6.9.2:5, RFC9113:5.2.2:3
// spec: RFC9113:5.1:27, RFC9113:4.2:1, RFC9113:6.5.2:22
// RFC 9113, 6.9: nothing beyond the stream window or the connection window,
// which begin at 65,535; credit resumes.
#[test]
fn h8_content_stays_within_both_windows() {
    let mut peer = Peer::new();
    let (a, b) = (peer.put(), peer.put());
    let mut first = zeros(100_000);
    assert_eq!(peer.upload(a, &mut first, true), 65_535);
    let mut second = zeros(10);
    assert_eq!(
        peer.upload(b, &mut second, true),
        0,
        "the connection is full"
    );
    peer.server(&window_update(0, 30_000)).unwrap();
    assert_eq!(peer.upload(a, &mut first, true), 0, "the stream is full");
    assert_eq!(peer.upload(b, &mut second, true), 10);
    peer.server(&window_update(1, 7)).unwrap();
    assert_eq!(peer.upload(a, &mut first, true), 7);
    assert_eq!(sent_on(&peer, 1), 65_542);
    assert_eq!(first.len(), 100_000 - 65_542);
    assert!(peer.sent(DATA).iter().all(|f| f.payload.len() <= 16_384));
}

// spec: RFC9113:6.9.1:2, RFC9113:6.9.1:3, RFC9113:6.1:11
// RFC 9113, 6.9.1: an empty DATA with END_STREAM needs no window, and frame
// headers are not counted.
#[test]
fn h8_an_empty_data_frame_ends_a_stream_without_window() {
    let mut peer = Peer::new();
    let id = peer.put();
    let mut all = zeros(65_535);
    assert_eq!(peer.upload(id, &mut all, false), 65_535);
    let mut none = Bytes::new();
    assert_eq!(peer.upload(id, &mut none, true), 0);
    let last = peer.sent(DATA).pop().unwrap();
    assert_eq!((last.payload.len(), last.flags), (0, END_STREAM));
}

// spec: RFC9113:6.9.2:6, RFC9113:6.9.2:7, RFC9113:6.9.2:8, RFC9113:6.9.2:9, RFC9113:6.9.2:10
// spec: RFC9113:6.9.2:3, RFC9113:6.5.2:21, RFC9113:6.5.2:23
// RFC 9113, 6.9.2: after 60 KB were sent the initial window is set to 16 KB:
// the window is -44 KB, 44 KB of credit leave it at 0 and one more octet
// opens it.
#[test]
fn h8_a_window_that_went_negative() {
    let mut peer = Peer::new();
    let id = peer.put();
    let mut content = zeros(100_000);
    let mut first = content.split_to(60 * 1024);
    assert_eq!(peer.upload(id, &mut first, false), 60 * 1024);
    peer.server(&settings(&[(4, 16 * 1024)])).unwrap();
    // The connection window is no obstacle from here on.
    peer.server(&window_update(0, 1 << 20)).unwrap();
    assert_eq!(peer.upload(id, &mut content, true), 0);
    peer.server(&window_update(1, 44 * 1024)).unwrap();
    assert_eq!(peer.upload(id, &mut content, true), 0, "0 is not open");
    peer.server(&window_update(1, 1)).unwrap();
    assert_eq!(peer.upload(id, &mut content, true), 1);
    // A new stream begins with the new initial window.
    let next = peer.put();
    let mut more = zeros(100_000);
    assert_eq!(peer.upload(next, &mut more, true), 16 * 1024);
    // Raised again: the streams that run get the difference.
    peer.server(&settings(&[(4, 16 * 1024 + 5)])).unwrap();
    assert_eq!(peer.upload(next, &mut more, true), 5);
}

// spec: RFC9113:6.9.1:9, RFC9113:6.9.1:10, RFC9113:6.9.1:11, RFC9113:6.9.1:12, RFC9113:6.9.2:11
// spec: RFC9113:6.5.2:21
// RFC 9113, 6.9.1 and 6.9.2: a window above 2^31-1 ends the stream or the
// connection with FLOW_CONTROL_ERROR.
#[test]
fn h8_a_window_above_the_maximum() {
    let max = 0x7fff_ffff;
    let flow = ErrorCode::FLOW_CONTROL_ERROR;
    let mut peer = Peer::new();
    let (a, b) = (peer.put(), peer.put());
    peer.server(&window_update(1, max - 65_535)).unwrap();
    assert!(peer.failure(a).is_none(), "exactly the maximum");
    peer.server(&window_update(1, 1)).unwrap();
    assert_eq!(peer.resets(1), [flow.0]);
    assert!(peer.failure(b).is_none());

    for octets in [
        window_update(0, max - 65_535 + 1),
        [window_update(1, 100), settings(&[(4, max)])].concat(),
        settings(&[(4, max + 1)]),
    ] {
        let mut peer = Peer::new();
        peer.put();
        let error = peer.server(&octets).unwrap_err();
        assert!(matches!(error, ConnectionError::Local { code, .. } if code == flow));
    }
}

fn data_of(peer: &mut Peer, stream: u32, n: usize) {
    let chunk = vec![0; 16_384];
    let mut left = n;
    while left > 0 {
        let take = left.min(chunk.len());
        peer.server(&data(stream, false, &chunk[..take])).unwrap();
        left -= take;
    }
}

fn started(config: Config) -> (Peer, StreamId) {
    let mut peer = Peer::hello(config, &[]);
    let id = peer.get();
    peer.server(&ok(1, false)).unwrap();
    (peer, id)
}

// spec: RFC9113:5.2.1:1, RFC9113:5.2.1:2, RFC9113:6.9.1:5, RFC9113:6.9.1:6, RFC9113:6.9.1:7
// spec: RFC9113:5.1:34, RFC9113:5.2:1, RFC9113:5.2:2, RFC9113:6.9:1, RFC9113:6.9:2
// spec: RFC9113:5.2.3:2
// RFC 9113, 6.9: credit goes back when the reader has taken half a window,
// not when content arrives, one update per stream and one for the connection.
#[test]
fn h9_credit_is_given_when_the_reader_takes() {
    let (mut peer, id) = started(small());
    data_of(&mut peer, 1, 65_535);
    let preface = u64::from(SMALL);
    assert_eq!(peer.credit(0), preface, "only the preface's");
    assert_eq!(peer.credit(1), 0, "a reader that has stopped gets nothing");
    peer.conn.consume(id, 32_766);
    peer.flush();
    assert_eq!(peer.credit(1), 0, "below half");
    peer.conn.consume(id, 1);
    peer.flush();
    assert_eq!(peer.credit(1), 32_767);
    assert_eq!(
        peer.credit(0),
        preface,
        "half the connection window is not back"
    );
    // Everything taken in small pieces: one update each.
    let updates = peer.sent(WINDOW_UPDATE).len();
    for _ in 0..1000 {
        peer.conn.consume(id, 33);
    }
    peer.flush();
    assert_eq!(peer.sent(WINDOW_UPDATE).len(), updates + 2);
    assert_eq!(peer.credit(1), 65_535);
    assert_eq!(peer.credit(0), preface + 65_535);
}

// spec: RFC9113:6.9.3:3, RFC9113:5.2.1:6, RFC9113:7:6, RFC9113:6.9:6
// RFC 9113, 6.9: more than a window allows is a FLOW_CONTROL_ERROR, of the
// stream or of the connection.
#[test]
fn h9_a_server_that_exceeds_a_window() {
    let (mut peer, id) = started(small());
    data_of(&mut peer, 1, 65_535);
    peer.server(&data(1, false, b"x")).unwrap();
    assert_eq!(peer.resets(1), [ErrorCode::FLOW_CONTROL_ERROR.0]);
    assert!(peer.failure(id).is_some());
    assert_eq!(peer.conn.error(), None);

    // Frames that are not DATA cost nothing.
    let (mut peer, _) = started(small());
    data_of(&mut peer, 1, 65_535);
    for _ in 0..100 {
        peer.server(&[ping(true, [0; 8]), window_update(0, 1)].concat())
            .unwrap();
    }
    assert!(peer.failure(StreamId::new(1).unwrap()).is_none());

    // The connection window is 131,070.
    let mut peer = Peer::hello(small(), &[]);
    for stream in [1, 3, 5] {
        peer.get();
        peer.server(&ok(stream, false)).unwrap();
    }
    data_of(&mut peer, 1, 65_535);
    data_of(&mut peer, 3, 65_535);
    let error = peer.server(&data(5, false, b"x")).unwrap_err();
    assert_eq!(
        error,
        ConnectionError::Local {
            code: ErrorCode::FLOW_CONTROL_ERROR,
            violation: Violation::FlowControl
        }
    );
}

// spec: RFC9113:6.1:16, RFC9113:5.1:53, RFC9113:5.1:54, RFC9113:6.9:16, RFC9113:6.9:17
// spec: RFC9113:5.1:49, RFC9113:7:11
// RFC 9113, 6.9: padding is charged, and content that nobody gets, because the
// stream was reset, or errs, is charged to the connection and given back.
#[test]
fn h9_padding_and_content_of_dead_streams_are_given_back() {
    // Padding: 1 octet of content, 255 of padding and the length octet.
    let (mut peer, id) = started(small());
    for _ in 0..200 {
        peer.server(&padded(1, false, b"x", 255)).unwrap();
    }
    assert_eq!(peer.body(id).len(), 200);
    assert_eq!(
        peer.credit(1),
        32_768,
        "256 a frame, half a window after 128"
    );
    assert_eq!(peer.conn.error(), None);

    // Reset by us: what was in flight counts, and goes back.
    let mut peer = Peer::hello(small(), &[]);
    let id = peer.get();
    peer.server(&ok(1, false)).unwrap();
    data_of(&mut peer, 1, 40_000);
    peer.conn.cancel(id);
    peer.flush();
    assert_eq!(peer.resets(1), [ErrorCode::CANCEL.0]);
    // 40,000 unread are taken back; 25,535 more fit the stream's window.
    data_of(&mut peer, 1, 25_535);
    assert_eq!(peer.credit(0), u64::from(SMALL) + 65_535);
    assert_eq!(peer.conn.error(), None);
}

// spec: RFC9113:6.9:4, RFC9113:5.2.1:5
// RFC 9113, 6.9: only DATA is charged; a large field block takes no window.
#[test]
fn h9_only_data_is_charged() {
    let mut peer = Peer::hello(small(), &[]);
    let id = peer.get();
    let big = "v".repeat(10_000);
    peer.server(&headers(1, false, &[(":status", "200"), ("x", &big)]))
        .unwrap();
    data_of(&mut peer, 1, 65_535);
    assert!(peer.failure(id).is_none());
}

/// The server's view of the windows it was granted.
struct Model {
    connection: i64,
    streams: std::collections::HashMap<u32, i64>,
    seen: usize,
}

impl Model {
    fn read(&mut self, peer: &Peer) {
        let frames = peer.frames();
        for f in &frames[self.seen..] {
            if f.kind == WINDOW_UPDATE {
                let n = i64::from(f.word(0));
                if f.stream == 0 {
                    self.connection += n;
                } else {
                    *self.streams.get_mut(&f.stream).unwrap() += n;
                }
            }
        }
        self.seen = frames.len();
    }

    fn send(&mut self, peer: &mut Peer, stream: u32, n: usize, end: bool) {
        self.connection -= n as i64;
        *self.streams.get_mut(&stream).unwrap() -= n as i64;
        peer.server(&data(stream, end, &vec![0; n])).unwrap();
    }
}

// spec: none
// Plan 7.7: whatever the reader does, finished, cancelled or not read, no
// credit is lost: after 2,000 requests the server still has at least half of
// the connection window.
#[test]
fn h9_no_window_leaks_over_many_requests() {
    let config = small();
    let mut peer = Peer::hello(config.clone(), &[]);
    let mut model = Model {
        connection: i64::from(config.connection_window),
        streams: Default::default(),
        seen: peer.frames().len(),
    };
    // The preface's update is counted in the window already.
    for i in 0..2000_u32 {
        let id = peer.get();
        let stream = id.get();
        model.streams.insert(stream, i64::from(SMALL));
        peer.server(&ok(stream, false)).unwrap();
        model.read(&peer);
        let n = 1 + (i as usize * 997) % 16_000;
        match i % 4 {
            // Read to the end.
            0 => {
                model.send(&mut peer, stream, n, true);
                peer.conn.consume(id, n);
            }
            // Cancelled with content unread, and more in flight.
            1 => {
                model.send(&mut peer, stream, n, false);
                peer.conn.cancel(id);
                model.send(&mut peer, stream, n, false);
            }
            // Finished and dropped unread.
            2 => {
                model.send(&mut peer, stream, n, true);
                peer.conn.cancel(id);
            }
            // Reset by the server with content unread.
            _ => {
                model.send(&mut peer, stream, n, false);
                peer.server(&rst(stream, 2)).unwrap();
            }
        }
        peer.flush();
        model.read(&peer);
        assert!(
            model.connection >= i64::from(config.connection_window / 2),
            "request {i}: {} left",
            model.connection
        );
        while peer.conn.poll_event().is_some() {}
        peer.events.clear();
    }
    assert_eq!(peer.conn.active_streams(), 0);
    assert!(peer.conn.tracked_streams() <= 1024, "resets are bounded");
}

// spec: RFC9113:10.5:5
// RFC 9113, 10.5: tiny increments cost no memory: the upload completes with
// one frame per increment at most and nothing queued.
#[test]
fn i6_window_updates_of_one_octet() {
    let mut peer = Peer::new();
    let id = peer.put();
    let mut first = zeros(65_535);
    peer.upload(id, &mut first, false);
    let mut content = zeros(5_000);
    let mut frames = 0;
    while !content.is_empty() {
        peer.server(&[window_update(1, 1), window_update(0, 1)].concat())
            .unwrap();
        assert!(!peer.conn.has_output());
        assert_eq!(peer.upload(id, &mut content, true), 1);
        frames += 1;
    }
    assert_eq!(frames, 5_000);
    assert_eq!(peer.conn.error(), None);
}

// spec: none
// Plan 7.6: control frames go first: no DATA while the output holds anything.
#[test]
fn h8_output_goes_before_content() {
    let mut peer = Peer::new();
    let id = peer.put();
    let mut buf = bytes::BytesMut::from(&wire::ping(false, [1; 8])[..]);
    peer.conn.receive(&mut buf).unwrap();
    let mut content = zeros(3);
    assert_eq!(peer.conn.send_data(id, &mut content, true), Ok(None));
    peer.flush();
    assert!(
        peer.conn
            .send_data(id, &mut content, true)
            .unwrap()
            .is_some()
    );
}

// spec: RFC9113:5.1:41
// RFC 9113, 5.1: in "half-closed (remote)" the window still bounds content.
#[test]
fn h8_the_window_holds_after_the_response_ended() {
    let mut peer = Peer::new();
    let id = peer.put();
    peer.server(&ok(1, true)).unwrap();
    let mut content = Bytes::from(vec![0; 100_000]);
    assert_eq!(peer.upload(id, &mut content, true), 65_535);
}

// spec: RFC9113:6.9:5, RFC9113:6.9.1:13
// RFC 9113, 6.9: with every window used up, control frames are still read and
// answered; WINDOW_UPDATE is taken before our first DATA and after our last.
#[test]
fn h9_control_frames_need_no_window() {
    let (mut peer, _) = started(small());
    data_of(&mut peer, 1, 65_535);
    peer.server(&ping(false, [7; 8])).unwrap();
    let acked = peer.sent(wire::PING).iter().any(|f| f.flags == ACK);
    assert!(acked);

    let mut peer = Peer::new();
    let id = peer.put();
    peer.server(&[window_update(0, 10), window_update(1, 10)].concat())
        .unwrap();
    let mut content = Bytes::from_static(b"abc");
    peer.upload(id, &mut content, true);
    peer.server(&window_update(1, 10)).unwrap();
    assert_eq!(peer.conn.error(), None);
}
