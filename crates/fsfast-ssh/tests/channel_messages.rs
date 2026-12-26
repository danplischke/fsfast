//! The connection protocol machine against hand-built server payloads:
//! every message of RFC 4254 that a server may send to a client with one
//! `session` channel, and every refusal. Expected bytes are assembled here
//! field by field.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;

use auth_common::{cat, string, u32be};
use fsfast_ssh::ErrorKind;
use fsfast_ssh::channel::{
    Config, Connection, DATA_HEADER_LEN, Event, INITIAL_WINDOW, MAX_DATA_PAYLOAD_LEN, MAX_PACKET,
    MAX_PENDING_KEEPALIVES, MAX_SUBSYSTEM_NAME_LEN, OpenFailureReason, Received, msg,
};
use proptest::prelude::*;

/// The server's number for our channel in these tests.
const REMOTE: u32 = 7;

fn confirmation(recipient: u32, sender: u32, window: u32, max_packet: u32) -> Vec<u8> {
    cat(&[
        &[91],
        &u32be(recipient),
        &u32be(sender),
        &u32be(window),
        &u32be(max_packet),
    ])
}

fn data(recipient: u32, bytes: &[u8]) -> Vec<u8> {
    cat(&[&[94], &u32be(recipient), &string(bytes)])
}

fn extended(recipient: u32, code: u32, bytes: &[u8]) -> Vec<u8> {
    cat(&[&[95], &u32be(recipient), &u32be(code), &string(bytes)])
}

fn adjust(recipient: u32, add: u32) -> Vec<u8> {
    cat(&[&[93], &u32be(recipient), &u32be(add)])
}

fn channel_request(name: &[u8], want_reply: bool, rest: &[u8]) -> Vec<u8> {
    cat(&[
        &[98],
        &u32be(0),
        &string(name),
        &[u8::from(want_reply)],
        rest,
    ])
}

fn global_request(name: &[u8], want_reply: bool, rest: &[u8]) -> Vec<u8> {
    cat(&[&[80], &string(name), &[u8::from(want_reply)], rest])
}

const EOF: &[u8] = &[96, 0, 0, 0, 0];
const CLOSE: &[u8] = &[97, 0, 0, 0, 0];

/// A connection whose channel the server confirmed with these limits.
fn open_with(config: Config, window: u32, max_packet: u32) -> Connection {
    let mut conn = Connection::with(config);
    conn.open().unwrap();
    conn.receive(&confirmation(0, REMOTE, window, max_packet))
        .unwrap();
    conn
}

/// OpenSSH's numbers: 2 MiB window, 32 KiB packets.
fn open() -> Connection {
    open_with(Config::default(), 2 << 20, 32_768)
}

/// A channel with the subsystem running.
fn running() -> Connection {
    let mut conn = open();
    conn.request_subsystem("sftp").unwrap();
    conn.receive(&[99, 0, 0, 0, 0]).unwrap();
    conn
}

fn kind(result: fsfast_ssh::Result<Received<'_>>) -> ErrorKind {
    result.unwrap_err().kind()
}

fn reply_bytes(received: &Received<'_>) -> Option<Vec<u8>> {
    received.reply.as_ref().map(|r| r.as_bytes().to_vec())
}

// spec: RFC4254:9:1 RFC4254:9:2 RFC4254:9:3 RFC4254:9:4 RFC4254:9:5 RFC4254:9:6 RFC4254:9:7 RFC4254:9:8 RFC4254:9:9 RFC4254:9:10 RFC4254:9:11 RFC4254:9:12 RFC4254:9:13 RFC4254:9:14 RFC4250:4.1.2:13 RFC4250:4.1.2:14 RFC4250:4.1.2:15 RFC4250:4.1.2:16 RFC4250:4.1.2:17 RFC4250:4.1.2:18 RFC4250:4.1.2:19 RFC4250:4.1.2:20 RFC4250:4.1.2:21 RFC4250:4.1.2:22 RFC4250:4.1.2:23 RFC4250:4.1.2:24 RFC4250:4.1.2:25 RFC4250:4.1.2:26
// RFC 4254, 9 "Summary of Message Numbers": the fourteen numbers of the
// connection protocol, 80 to 82 and 90 to 100.
#[test]
fn the_message_numbers() {
    assert_eq!(
        [
            msg::GLOBAL_REQUEST,
            msg::REQUEST_SUCCESS,
            msg::REQUEST_FAILURE,
            msg::CHANNEL_OPEN,
            msg::CHANNEL_OPEN_CONFIRMATION,
            msg::CHANNEL_OPEN_FAILURE,
            msg::CHANNEL_WINDOW_ADJUST,
            msg::CHANNEL_DATA,
            msg::CHANNEL_EXTENDED_DATA,
            msg::CHANNEL_EOF,
            msg::CHANNEL_CLOSE,
            msg::CHANNEL_REQUEST,
            msg::CHANNEL_SUCCESS,
            msg::CHANNEL_FAILURE,
        ],
        [80, 81, 82, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100]
    );
}

// spec: RFC4250:4.1.1:7 RFC4251:7:7
// RFC 4250, 4.1.1 gives the connection protocol the ranges 80 to 89 and 90
// to 127 (the rows of that table belong to the transport's dispatch). The
// numbers in them that RFC 4254 does not define (83 to 89, 101 to 127) are
// reported as unimplemented, in every state and without an effect, so that
// the transport can answer SSH_MSG_UNIMPLEMENTED; numbers outside the
// ranges are not the connection protocol's.
#[test]
fn undefined_numbers_of_the_connection_ranges_are_unimplemented() {
    for number in (83..=89).chain(101..=127) {
        for mut conn in [Connection::new(), running()] {
            let payload = [number, 1, 2, 3];
            let received = conn.receive(&payload).unwrap();
            assert_eq!(received.event, Event::Unimplemented(number));
            assert!(received.reply.is_none());
        }
    }
    for number in [0u8, 1, 7, 20, 50, 52, 79, 128, 192, 255] {
        let mut conn = running();
        assert_eq!(kind(conn.receive(&[number])), ErrorKind::InvalidPeerValue);
    }
    assert_eq!(kind(running().receive(&[])), ErrorKind::Malformed);
}

// spec: RFC4254:5:1 RFC4254:5.1:1 RFC4254:5.1:2 RFC4254:5.1:3 RFC4254:5.1:4 RFC4254:5.1:6 RFC4254:5.1:7 RFC4254:5.1:8 RFC4254:6.1:1 RFC4254:6.1:2 RFC4254:6.1:3 RFC4254:6.1:4 RFC4254:6.1:5 RFC4250:4.9.1:1
// RFC 4254, 6.1: "A session is started by sending the following message.
// byte SSH_MSG_CHANNEL_OPEN, string "session", uint32 sender channel,
// uint32 initial window size, uint32 maximum packet size". Our channel is
// number 0, the window 64 MiB, the packet size 65,535; nothing follows.
#[test]
fn the_session_open() {
    assert_eq!(INITIAL_WINDOW, 67_108_864);
    assert_eq!(MAX_PACKET, 65_535);
    let mut conn = Connection::new();
    assert_eq!(
        conn.open().unwrap(),
        [
            90, 0, 0, 0, 7, b's', b'e', b's', b's', b'i', b'o', b'n', 0, 0, 0, 0, 0x04, 0, 0, 0, 0,
            0, 0xff, 0xff
        ]
    );
    assert!(!conn.is_open());
    // One channel per connection.
    assert_eq!(conn.open().unwrap_err().kind(), ErrorKind::InvalidInput);
    // Nothing is sent on a channel that is not confirmed.
    assert_eq!(conn.sendable(), 0);
    assert!(conn.request_subsystem("sftp").is_err());
    assert!(conn.eof().is_err());
    assert!(conn.close().is_err());
    assert!(conn.data_header(1).is_err());
}

// spec: RFC4254:5:3 RFC4254:5.1:9 RFC4254:5.1:10 RFC4254:5.1:11 RFC4254:5.1:12 RFC4254:5.1:13 RFC4254:5.1:14 RFC4254:5:5
// RFC 4254, 5.1: "byte SSH_MSG_CHANNEL_OPEN_CONFIRMATION, uint32 recipient
// channel, uint32 sender channel, uint32 initial window size, uint32
// maximum packet size"; "The 'recipient channel' is the channel number
// given in the original open request, and 'sender channel' is the channel
// number allocated by the other side." 5: "The number referring to a
// channel may be different on each side." Everything we send afterwards
// carries the server's number, whatever it is.
#[test]
fn the_open_confirmation() {
    for remote in [0u32, 7, 0x0102_0304, u32::MAX] {
        let mut conn = Connection::new();
        conn.open().unwrap();
        let payload = confirmation(0, remote, 1000, 100);
        let received = conn.receive(&payload).unwrap();
        assert_eq!(
            received.event,
            Event::OpenConfirmed {
                send_window: 1000,
                max_packet: 100
            }
        );
        assert!(received.reply.is_none());
        assert!(conn.is_open());
        assert_eq!(conn.remote_channel(), remote);
        assert_eq!(conn.send_window(), 1000);
        assert_eq!(conn.remote_max_packet(), 100);
        let id = remote.to_be_bytes();
        assert_eq!(conn.request_subsystem("sftp").unwrap()[1..5], id);
        assert_eq!(conn.data_header(1).unwrap()[1..5], id);
        assert_eq!(conn.eof().unwrap()[1..], id);
        assert_eq!(conn.close().unwrap()[1..], id);
    }

    // Channel-type specific data after the four fields is accepted.
    let mut conn = Connection::new();
    conn.open().unwrap();
    let with_more = cat(&[&confirmation(0, REMOTE, 1, 1), b"type-specific"]);
    conn.receive(&with_more).unwrap();

    // Refused: no open pending, another recipient, a packet size of 0.
    assert_eq!(
        kind(Connection::new().receive(&confirmation(0, REMOTE, 1, 1))),
        ErrorKind::InvalidPeerValue
    );
    assert_eq!(
        kind(open().receive(&confirmation(0, REMOTE, 1, 1))),
        ErrorKind::InvalidPeerValue
    );
    for bad in [confirmation(1, REMOTE, 1, 1), confirmation(0, REMOTE, 1, 0)] {
        let mut conn = Connection::new();
        conn.open().unwrap();
        assert_eq!(kind(conn.receive(&bad)), ErrorKind::InvalidPeerValue);
        assert!(!conn.is_open());
    }
}

// spec: RFC4254:5.1:15 RFC4254:5.1:16 RFC4254:5.1:17 RFC4254:5.1:18 RFC4254:5.1:22 RFC4254:5.1:23 RFC4254:5.1:24 RFC4254:5.1:25 RFC4254:5.1:26 RFC4250:4.3:1 RFC4250:4.3.2:1 RFC4250:4.3.2:2 RFC4250:4.3.2:3 RFC4250:4.3.2:4 RFC4250:4.3.3:3
// RFC 4254, 5.1: "byte SSH_MSG_CHANNEL_OPEN_FAILURE, uint32 recipient
// channel, uint32 reason code, string description, string language tag";
// the reason codes 1 to 4. A code without a name (unassigned, or of the
// private range 0xFE000000 and above) is kept as a number and does not
// fail the decoding; the description is handed out as the server's bytes.
#[test]
fn the_open_failure() {
    let failure = |recipient: u32, reason: u32, description: &[u8]| {
        cat(&[
            &[92],
            &u32be(recipient),
            &u32be(reason),
            &string(description),
            &string(b"en"),
        ])
    };
    let reasons = [
        (1, OpenFailureReason::AdministrativelyProhibited),
        (2, OpenFailureReason::ConnectFailed),
        (3, OpenFailureReason::UnknownChannelType),
        (4, OpenFailureReason::ResourceShortage),
        (0, OpenFailureReason::Other(0)),
        (5, OpenFailureReason::Other(5)),
        (0xfe00_0000, OpenFailureReason::Other(0xfe00_0000)),
        (u32::MAX, OpenFailureReason::Other(u32::MAX)),
    ];
    for (code, reason) in reasons {
        assert_eq!(reason.code(), code);
        assert_eq!(OpenFailureReason::from_code(code), reason);
        let mut conn = Connection::new();
        conn.open().unwrap();
        let payload = failure(0, code, b"no more sessions\x1b[2J");
        let received = conn.receive(&payload).unwrap();
        assert_eq!(
            received.event,
            Event::OpenFailed {
                reason,
                description: b"no more sessions\x1b[2J",
                language: b"en"
            }
        );
        assert!(received.reply.is_none());
        assert!(conn.is_closed() && !conn.is_open());
        assert_eq!(conn.sendable(), 0);
        // The channel never existed: nothing more for it.
        assert_eq!(
            kind(conn.receive(&data(0, b"x"))),
            ErrorKind::InvalidPeerValue
        );
    }
    // Refused: no open pending, another recipient, bytes after the tag.
    assert_eq!(
        kind(open().receive(&failure(0, 1, b""))),
        ErrorKind::InvalidPeerValue
    );
    let mut conn = Connection::new();
    conn.open().unwrap();
    assert_eq!(
        kind(conn.receive(&failure(3, 1, b""))),
        ErrorKind::InvalidPeerValue
    );
    let mut conn = Connection::new();
    conn.open().unwrap();
    assert_eq!(
        kind(conn.receive(&cat(&[&failure(0, 1, b""), &[0]]))),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:5.4:1 RFC4254:5.4:2 RFC4254:5.4:3 RFC4254:5.4:4 RFC4254:5.4:9 RFC4254:5.4:13 RFC4254:5.4:14 RFC4254:6.5:1 RFC4254:6.5:5 RFC4254:6.5:6 RFC4254:6.5:7 RFC4254:6.5:8 RFC4254:6.5:13 RFC4250:4.9.3:1
// RFC 4254, 6.5: "byte SSH_MSG_CHANNEL_REQUEST, uint32 recipient channel,
// string "subsystem", boolean want reply, string subsystem name"; "It is
// RECOMMENDED that the reply to these messages be requested and checked";
// "Only one of these requests can succeed per channel". 5.4: the request
// "does not consume window space and can be sent even if no window space
// is available"; the replies are "byte SSH_MSG_CHANNEL_SUCCESS, uint32
// recipient channel" and "byte SSH_MSG_CHANNEL_FAILURE, uint32 recipient
// channel".
#[test]
fn the_subsystem_request_and_its_reply() {
    // A window of 0: the request goes out all the same.
    let mut conn = open_with(Config::default(), 0, 32_768);
    let sent = conn.request_subsystem("sftp").unwrap();
    let expected = cat(&[
        &[98],
        &[0, 0, 0, 7],
        &[0, 0, 0, 9],
        b"subsystem",
        &[1],
        &[0, 0, 0, 4],
        b"sftp",
    ]);
    assert_eq!(sent, expected);
    assert_eq!(conn.send_window(), 0);
    // Once per channel.
    assert!(conn.request_subsystem("sftp").is_err());
    let received = conn.receive(&[99, 0, 0, 0, 0]).unwrap();
    assert_eq!(received.event, Event::SubsystemAccepted);
    assert!(received.reply.is_none());
    assert_eq!(conn.send_window(), 0);
    assert_eq!(conn.recv_window(), INITIAL_WINDOW);
    // Not a second one after the answer either.
    assert!(conn.request_subsystem("sftp").is_err());

    let mut conn = open();
    conn.request_subsystem("sftp").unwrap();
    assert_eq!(
        conn.receive(&[100, 0, 0, 0, 0]).unwrap().event,
        Event::SubsystemRefused
    );
    assert!(conn.request_subsystem("sftp").is_err());

    // A reply that answers nothing, for another channel, or with a body.
    for reply in [99u8, 100] {
        assert_eq!(
            kind(open().receive(&[reply, 0, 0, 0, 0])),
            ErrorKind::InvalidPeerValue
        );
        assert_eq!(
            kind(running().receive(&[reply, 0, 0, 0, 0])),
            ErrorKind::InvalidPeerValue
        );
        let mut conn = open();
        conn.request_subsystem("sftp").unwrap();
        assert_eq!(
            kind(conn.receive(&[reply, 0, 0, 0, 1])),
            ErrorKind::InvalidPeerValue
        );
        let mut conn = open();
        conn.request_subsystem("sftp").unwrap();
        assert_eq!(
            kind(conn.receive(&[reply, 0, 0, 0, 0, 0])),
            ErrorKind::Malformed
        );
    }

    // The name: 1 to 64 bytes.
    let mut conn = open();
    assert!(conn.request_subsystem("").is_err());
    assert!(
        conn.request_subsystem(&"s".repeat(MAX_SUBSYSTEM_NAME_LEN + 1))
            .is_err()
    );
    conn.request_subsystem(&"s".repeat(MAX_SUBSYSTEM_NAME_LEN))
        .unwrap();
}

// spec: RFC4254:5.2:8 RFC4254:5.2:9 RFC4254:5.2:10 RFC4254:5.2:12 RFC4254:5.2:13 RFC4254:5:4
// RFC 4254, 5.2: "byte SSH_MSG_CHANNEL_DATA, uint32 recipient channel,
// string data"; "The window size is decremented by the amount of data
// sent." The data comes out as a slice of the payload (no copy); an empty
// string is accepted and costs nothing; data for another channel, longer
// than the packet size we advertised or beyond the window we granted is a
// protocol error ("Both parties MAY ignore all extra data sent after the
// allowed window is empty": not taken, dropping bytes would corrupt the
// stream).
#[test]
fn received_data_is_a_slice_of_the_payload_and_counts_against_our_window() {
    let config = Config {
        initial_window: 1000,
        max_packet: 100,
        max_send_data: 100,
    };
    let mut conn = open_with(config, 1000, 100);
    let payload = data(0, b"sftp bytes");
    let received = conn.receive(&payload).unwrap();
    let Event::Data(bytes) = received.event else {
        panic!("not data");
    };
    assert_eq!(bytes, b"sftp bytes");
    // The very bytes of the payload, 9 bytes in.
    assert_eq!(bytes.as_ptr(), payload[DATA_HEADER_LEN..].as_ptr());
    assert!(received.reply.is_none());
    assert_eq!(conn.recv_window(), 990);

    let payload = data(0, b"");
    let received = conn.receive(&payload).unwrap();
    assert_eq!(received.event, Event::Data(b""));
    assert_eq!(conn.recv_window(), 990);

    // A packet of exactly the advertised size is taken; one byte more is not.
    conn.receive(&data(0, &[1; 100])).unwrap();
    assert_eq!(conn.recv_window(), 890);
    assert_eq!(
        kind(conn.receive(&data(0, &[1; 101]))),
        ErrorKind::InvalidPeerValue
    );

    // Another channel number.
    assert_eq!(
        kind(open_with(config, 0, 1).receive(&data(1, b"x"))),
        ErrorKind::InvalidPeerValue
    );
    assert_eq!(
        kind(open_with(config, 0, 1).receive(&data(REMOTE, b"x"))),
        ErrorKind::InvalidPeerValue
    );
    // Bytes after the string; a string longer than the message.
    assert_eq!(
        kind(open_with(config, 0, 1).receive(&cat(&[&data(0, b"x"), &[0]]))),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(open_with(config, 0, 1).receive(&[94, 0, 0, 0, 0, 0, 0, 0, 9, 1])),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:5.2:13
// RFC 4254, 5.2: data "sent after the allowed window is empty". With a
// policy that never refills (a window as large as u32 allows cannot be
// halved in a test), the window is what was granted: data up to exactly
// the window is accepted, one byte beyond it is a protocol error.
#[test]
fn data_beyond_the_granted_window_is_a_protocol_error() {
    // Window 300, packets of 200: the refill comes at 150 or less left.
    let config = Config {
        initial_window: 300,
        max_packet: 200,
        max_send_data: 1,
    };
    let mut conn = open_with(config, 0, 1);
    conn.receive(&data(0, &[0; 149])).unwrap();
    assert_eq!(conn.recv_window(), 151);
    // 151 left, a packet of 152 does not fit.
    assert_eq!(
        kind(conn.receive(&data(0, &[0; 152]))),
        ErrorKind::InvalidPeerValue
    );
    let mut conn = open_with(config, 0, 1);
    conn.receive(&data(0, &[0; 149])).unwrap();
    // Exactly the window: accepted, and all of it is given back.
    let payload = data(0, &[0; 151]);
    let received = conn.receive(&payload).unwrap();
    assert_eq!(
        reply_bytes(&received).unwrap(),
        cat(&[&[93], &u32be(REMOTE), &u32be(300)])
    );
    assert_eq!(conn.recv_window(), 300);
}

// spec: RFC4254:5.2:1 RFC4254:5.2:13
// RFC 4254, 5.2: the window "specifies how many bytes the other party can
// send before it must wait for the window to be adjusted". Security
// review 2026-12-22, open item 3: for a consumer that is behind the
// adjustment is held back. The data is counted as before; no adjustment
// is sent, however much of the window is used; data up to exactly the
// window is accepted and one byte more is the protocol error it always
// is; the release gives back all that was used, once, and only if the
// server can still send.
#[test]
fn a_held_window_is_not_adjusted_until_it_is_released() {
    let config = Config {
        initial_window: 300,
        max_packet: 200,
        max_send_data: 1,
    };
    let mut conn = open_with(config, 0, 1);
    assert!(!conn.is_window_held());
    // Released without having been held, with nothing used: nothing due.
    assert_eq!(conn.release_window(), None);
    conn.hold_window();
    assert!(conn.is_window_held());
    // Beyond half (the adjust would come at 150 or less left), down to
    // nothing: no adjust, also not for extended data.
    for (payload, left) in [
        (data(0, &[0; 149]), 151),
        (data(0, &[0; 100]), 51),
        (extended(0, 1, &[0; 51]), 0),
        (data(0, &[]), 0),
    ] {
        let received = conn.receive(&payload).unwrap();
        assert_eq!(reply_bytes(&received), None);
        assert_eq!(conn.recv_window(), left);
    }
    // The window is empty and stays so: one byte is too many.
    let mut overrun = conn;
    assert_eq!(
        kind(overrun.receive(&data(0, &[0]))),
        ErrorKind::InvalidPeerValue
    );
    // After a protocol error nothing is sent, so nothing is given back.
    assert_eq!(overrun.release_window(), None);

    // Released: all of it comes back in one message, and the policy is
    // the usual one again.
    let mut conn = open_with(config, 0, 1);
    conn.hold_window();
    conn.receive(&data(0, &[0; 200])).unwrap();
    conn.receive(&data(0, &[0; 100])).unwrap();
    assert_eq!(conn.recv_window(), 0);
    let reply = conn.release_window().unwrap();
    let expected = cat(&[&[93], &u32be(REMOTE), &u32be(300)]);
    assert_eq!(reply.as_bytes(), expected);
    assert!(!conn.is_window_held());
    assert_eq!(conn.recv_window(), 300);
    assert_eq!(conn.release_window(), None);
    let half = data(0, &[0; 150]);
    let received = conn.receive(&half).unwrap();
    assert_eq!(
        reply_bytes(&received).unwrap(),
        cat(&[&[93], &u32be(REMOTE), &u32be(150)])
    );

    // Held while less than half was used: the release has nothing to
    // give back, and the next data that crosses the half does.
    let mut conn = open_with(config, 0, 1);
    conn.hold_window();
    conn.receive(&data(0, &[0; 100])).unwrap();
    assert_eq!(conn.release_window(), None);
    assert_eq!(conn.recv_window(), 200);
    assert!(conn.receive(&data(0, &[0; 50])).unwrap().reply.is_some());

    // A server that has sent EOF sends no more data, and after our close
    // nothing is sent on the channel: no adjust then.
    let mut conn = open_with(config, 0, 1);
    conn.hold_window();
    conn.receive(&data(0, &[0; 200])).unwrap();
    conn.receive(EOF).unwrap();
    assert_eq!(conn.release_window(), None);
    let mut conn = open_with(config, 0, 1);
    conn.hold_window();
    conn.receive(&data(0, &[0; 200])).unwrap();
    conn.close().unwrap();
    assert_eq!(conn.release_window(), None);
}

// spec: RFC4254:5.2:17 RFC4254:5.2:18 RFC4254:5.2:19 RFC4254:5.2:20 RFC4254:5.2:21 RFC4254:5.2:22 RFC4254:6.6:2 RFC4250:4.4:1 RFC4250:4.4.2:1 RFC4250:4.4.3:3
// RFC 4254, 5.2: "byte SSH_MSG_CHANNEL_EXTENDED_DATA, uint32 recipient
// channel, uint32 data_type_code, string data"; "Data sent with these
// messages consumes the same window as ordinary data";
// SSH_EXTENDED_DATA_STDERR is 1. Extended data is its own event (never
// part of the data stream), any code is taken, and a server that sends
// only stderr still gets its window back.
#[test]
fn extended_data_is_kept_apart_and_consumes_the_window() {
    assert_eq!(fsfast_ssh::channel::EXTENDED_DATA_STDERR, 1);
    let config = Config {
        initial_window: 1000,
        max_packet: 100,
        max_send_data: 100,
    };
    let mut conn = open_with(config, 0, 1);
    for code in [1u32, 0, 2, 0xfe00_0000, u32::MAX] {
        let payload = extended(0, code, b"warning\n");
        let received = conn.receive(&payload).unwrap();
        assert_eq!(
            received.event,
            Event::ExtendedData {
                code,
                data: b"warning\n"
            }
        );
    }
    assert_eq!(conn.recv_window(), 1000 - 5 * 8);

    let mut adjusts = 0;
    let mut received_bytes = 0u32;
    while received_bytes < 10_000 {
        let payload = extended(0, 1, &[b'e'; 100]);
        let received = conn.receive(&payload).unwrap();
        received_bytes += 100;
        if let Some(reply) = reply_bytes(&received) {
            assert_eq!(reply[0], 93);
            adjusts += 1;
        }
        assert!(conn.recv_window() > 500);
    }
    assert!(adjusts >= 19, "{adjusts}");

    // Too long, wrong channel, cut off.
    assert_eq!(
        kind(conn.receive(&extended(0, 1, &[0; 101]))),
        ErrorKind::InvalidPeerValue
    );
    assert_eq!(
        kind(open().receive(&extended(4, 1, b"x"))),
        ErrorKind::InvalidPeerValue
    );
    assert_eq!(
        kind(open().receive(&[95, 0, 0, 0, 0, 0, 0, 0, 1])),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:5.2:1 RFC4254:5.2:2 RFC4254:5.2:3 RFC4254:5.2:4 RFC4250:4.1.2:19
// RFC 4254, 5.2: "byte SSH_MSG_CHANNEL_WINDOW_ADJUST, uint32 recipient
// channel, uint32 bytes to add". Our policy with the default sizes: when
// half of the 64 MiB is used, one adjust restores all of it. Over 1 GiB
// received in packets of the maximum size that is at most 32 adjusts, each for a
// little over 32 MiB, each naming the server's channel; the window the
// server sees never falls below 32 MiB minus one packet. "32 per GiB" is
// the upper bound: with packets that do not divide 32 MiB it is 31.
#[test]
fn one_window_adjust_per_32_mib_received() {
    let mut conn = running();
    let payload = data(0, &vec![0x5a; MAX_PACKET as usize]);
    assert_eq!(payload.len(), MAX_DATA_PAYLOAD_LEN);
    let mut received_bytes = 0u64;
    let mut adjusts = Vec::new();
    // What the server believes it may still send.
    let mut server_view = u64::from(INITIAL_WINDOW);
    while received_bytes < 1 << 30 {
        let received = conn.receive(&payload).unwrap();
        received_bytes += u64::from(MAX_PACKET);
        server_view -= u64::from(MAX_PACKET);
        if let Some(reply) = reply_bytes(&received) {
            assert_eq!(reply.len(), 9);
            assert_eq!(reply[..5], [93, 0, 0, 0, 7]);
            let add = u32::from_be_bytes(reply[5..9].try_into().unwrap());
            server_view += u64::from(add);
            assert_eq!(server_view, u64::from(INITIAL_WINDOW));
            adjusts.push(add);
        }
        assert_eq!(u64::from(conn.recv_window()), server_view);
        assert!(server_view > u64::from(INITIAL_WINDOW / 2));
    }
    // 513 packets use just over 32 MiB, so 1 GiB sees 31 adjusts: never
    // more than 32.
    assert_eq!(adjusts.len(), 31);
    for add in adjusts {
        assert!((INITIAL_WINDOW / 2..INITIAL_WINDOW / 2 + MAX_PACKET).contains(&add));
    }
}

// spec: RFC4254:5.2:5 RFC4254:5.2:6 RFC4254:5.2:7 RFC4254:5.2:11 RFC4254:5.2:16 RFC4254:6.6:1
// RFC 4254, 5.2: "The maximum amount of data allowed is determined by the
// maximum packet size for the channel, and the current window size,
// whichever is smaller"; after an adjust "the recipient MAY send the given
// number of bytes more"; "Implementations MUST correctly handle window
// sizes of up to 2^32 - 1 bytes. The window MUST NOT be increased above
// 2^32 - 1 bytes"; an implementation "MUST NOT generate data packets
// larger than its transport layer is willing to send, even if the remote
// end would be willing to accept very large packets".
#[test]
fn what_we_send_stays_within_the_servers_window_and_packet_size() {
    // A window of 10, then 100 more: a 60-byte write goes out as 10 + 50.
    let mut conn = open_with(Config::default(), 10, 32_768);
    let write = [0x77u8; 60];
    assert_eq!(conn.sendable(), 10);
    let (header, now, later) = conn.next_data(&write).unwrap();
    assert_eq!(header, [94, 0, 0, 0, 7, 0, 0, 0, 10]);
    assert_eq!((now.len(), later.len()), (10, 50));
    // The same memory: nothing was copied.
    assert_eq!(now.as_ptr(), write.as_ptr());
    assert_eq!(conn.sendable(), 0);
    assert!(conn.next_data(later).is_none());
    assert!(conn.data_header(1).is_err());
    let payload = adjust(0, 100);
    let received = conn.receive(&payload).unwrap();
    assert_eq!(received.event, Event::WindowAdjusted);
    assert!(received.reply.is_none());
    assert_eq!(conn.sendable(), 100);
    let (header, now, later) = conn.next_data(later).unwrap();
    assert_eq!(header, [94, 0, 0, 0, 7, 0, 0, 0, 50]);
    assert_eq!((now.len(), later.len()), (50, 0));
    assert_eq!(conn.send_window(), 50);
    assert!(conn.next_data(later).is_none());
    // An adjust by 0 changes nothing.
    conn.receive(&adjust(0, 0)).unwrap();
    assert_eq!(conn.send_window(), 50);

    // The server's packet size of 100 splits a write of 250 in three.
    let mut conn = open_with(Config::default(), 1 << 20, 100);
    let mut rest: &[u8] = &[1; 250];
    let mut sizes = Vec::new();
    while let Some((header, now, later)) = conn.next_data(rest) {
        assert_eq!(header[5..], (now.len() as u32).to_be_bytes());
        sizes.push(now.len());
        rest = later;
    }
    assert_eq!(sizes, [100, 100, 50]);
    assert_eq!(conn.send_window(), (1 << 20) - 250);
    // More than what may go now is refused and changes nothing.
    assert!(conn.data_header(101).is_err());
    assert!(conn.data_header(0).is_err());
    assert_eq!(conn.send_window(), (1 << 20) - 250);

    // A server that would take 2 GiB packets still gets ours at most.
    let mut conn = open_with(Config::default(), u32::MAX, 1 << 31);
    assert_eq!(conn.send_window(), u32::MAX);
    assert_eq!(conn.sendable(), MAX_PACKET as usize);
    let small = Config {
        max_send_data: 1000,
        ..Config::default()
    };
    assert_eq!(open_with(small, u32::MAX, 1 << 31).sendable(), 1000);

    // 2^32 - 1 is a window; anything above is a protocol error.
    conn.data_header(10).unwrap();
    conn.receive(&adjust(0, 10)).unwrap();
    assert_eq!(conn.send_window(), u32::MAX);
    assert_eq!(
        kind(conn.receive(&adjust(0, 1))),
        ErrorKind::InvalidPeerValue
    );
    let mut conn = open_with(Config::default(), 1, 1);
    assert_eq!(
        kind(conn.receive(&adjust(0, u32::MAX))),
        ErrorKind::InvalidPeerValue
    );
    // An adjust for another channel, or with a body that is not one uint32.
    assert_eq!(
        kind(open().receive(&adjust(9, 1))),
        ErrorKind::InvalidPeerValue
    );
    assert_eq!(
        kind(open().receive(&cat(&[&adjust(0, 1), &[0]]))),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:5.3:2 RFC4254:5.3:3 RFC4254:5.3:4 RFC4254:5.3:5 RFC4254:5.3:6 RFC4254:5.3:7 RFC4254:5.3:8 RFC4254:5.3:9 RFC4254:5.3:10 RFC4254:5.3:11 RFC4250:4.1.2:22 RFC4250:4.1.2:23
// RFC 4254, 5.3: "byte SSH_MSG_CHANNEL_EOF, uint32 recipient channel": "No
// explicit response is sent to this message"; "the channel remains open
// after this message, and more data may still be sent in the other
// direction". "byte SSH_MSG_CHANNEL_CLOSE, uint32 recipient channel":
// "Upon receiving this message, a party MUST send back an
// SSH_MSG_CHANNEL_CLOSE unless it has already sent this message for the
// channel. The channel is considered closed for a party when it has both
// sent and received SSH_MSG_CHANNEL_CLOSE". Neither message needs window.
// Here the server ends the channel.
#[test]
fn the_server_closes_first() {
    let mut conn = open_with(Config::default(), 0, 32_768);
    conn.request_subsystem("sftp").unwrap();
    conn.receive(&[99, 0, 0, 0, 0]).unwrap();

    let received = conn.receive(EOF).unwrap();
    assert_eq!(received.event, Event::Eof);
    assert!(received.reply.is_none());
    assert!(conn.is_open());
    assert_eq!(conn.recv_window(), INITIAL_WINDOW);
    // We may still send: a window adjust arrives and data goes out.
    conn.receive(&adjust(0, 5)).unwrap();
    assert_eq!(conn.sendable(), 5);
    conn.data_header(5).unwrap();
    // The server said it sends no more.
    let mut after_eof = open();
    after_eof.receive(EOF).unwrap();
    assert_eq!(
        kind(after_eof.receive(&data(0, b"x"))),
        ErrorKind::InvalidPeerValue
    );
    let mut twice = open();
    twice.receive(EOF).unwrap();
    assert_eq!(kind(twice.receive(EOF)), ErrorKind::InvalidPeerValue);

    let received = conn.receive(CLOSE).unwrap();
    assert_eq!(received.event, Event::Closed);
    // Exactly one close back, with the server's number, at a window of 0.
    assert_eq!(reply_bytes(&received).unwrap(), [97, 0, 0, 0, 7]);
    assert!(conn.is_closed() && !conn.is_open());
    assert_eq!(conn.sendable(), 0);
    // We do not send a second one, nor anything else.
    assert!(conn.close().is_err());
    assert!(conn.eof().is_err());
    assert!(conn.data_header(1).is_err());
    // The channel is gone: a message for it is a protocol error.
    assert_eq!(kind(conn.receive(CLOSE)), ErrorKind::InvalidPeerValue);

    // A close without an EOF before it is the same.
    let mut conn = running();
    let received = conn.receive(CLOSE).unwrap();
    assert_eq!(received.event, Event::Closed);
    assert_eq!(reply_bytes(&received).unwrap(), [97, 0, 0, 0, 7]);

    // Malformed.
    assert_eq!(
        kind(running().receive(&[96, 0, 0, 0, 0, 0])),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(running().receive(&[97, 0, 0, 0])),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(running().receive(&[97, 0, 0, 0, 2])),
        ErrorKind::InvalidPeerValue
    );
}

// spec: RFC4254:5.3:1 RFC4254:5.3:6 RFC4254:5.3:7 RFC4254:5.3:8 RFC4254:5.3:9
// RFC 4254, 5.3: "When a party will no longer send more data to a channel,
// it SHOULD send SSH_MSG_CHANNEL_EOF"; "When either party wishes to
// terminate the channel, it sends SSH_MSG_CHANNEL_CLOSE"; "A party MAY
// send SSH_MSG_CHANNEL_CLOSE without having sent or received
// SSH_MSG_CHANNEL_EOF." Here we end the channel: EOF, then CLOSE, each
// once and at a window of 0; what the server sent before it saw our close
// is dropped; its close gets no second close from us.
#[test]
fn we_close_first() {
    let mut conn = open_with(Config::default(), 0, 32_768);
    assert_eq!(conn.eof().unwrap(), [96, 0, 0, 0, 7]);
    assert!(conn.eof().is_err());
    // After our EOF no data goes out, whatever the window.
    conn.receive(&adjust(0, 1000)).unwrap();
    assert_eq!(conn.sendable(), 0);
    assert!(conn.data_header(1).is_err());
    assert!(conn.is_open());
    // The server may still send.
    assert_eq!(
        conn.receive(&data(0, b"reply")).unwrap().event,
        Event::Data(b"reply")
    );

    assert_eq!(conn.close().unwrap(), [97, 0, 0, 0, 7]);
    assert!(conn.close().is_err());
    assert!(!conn.is_open() && !conn.is_closed());
    assert!(conn.eof().is_err());
    assert!(conn.request_subsystem("sftp").is_err());

    // In flight when we closed: dropped without an answer, without a
    // window adjust, and without being parsed.
    for late in [
        data(0, &[0; 1000]),
        extended(0, 1, b"stderr"),
        adjust(0, u32::MAX),
        EOF.to_vec(),
        channel_request(b"exit-status", true, &u32be(0)),
        vec![99, 0, 0, 0, 0],
        vec![94, 0, 0, 0, 0, 0xff],
    ] {
        let received = conn.receive(&late).unwrap();
        assert_eq!(received.event, Event::Ignored);
        assert!(received.reply.is_none());
    }
    // Global requests are still answered.
    let payload = global_request(b"keepalive@openssh.com", true, b"");
    let received = conn.receive(&payload).unwrap();
    assert_eq!(reply_bytes(&received).unwrap(), [82]);

    let received = conn.receive(CLOSE).unwrap();
    assert_eq!(received.event, Event::Closed);
    assert!(received.reply.is_none());
    assert!(conn.is_closed());
    assert_eq!(
        kind(conn.receive(&data(0, b"x"))),
        ErrorKind::InvalidPeerValue
    );

    // Close without EOF (the error path).
    let mut conn = running();
    assert_eq!(conn.close().unwrap(), [97, 0, 0, 0, 7]);
    assert_eq!(conn.receive(CLOSE).unwrap().reply, None);
}

// spec: RFC4254:5.4:5 RFC4254:5.4:6 RFC4254:5.4:7 RFC4254:5.4:8 RFC4254:5.4:12 RFC4254:5.4:15 RFC4254:6.2:3 RFC4254:6.5:14 RFC4254:6.7:2 RFC4254:6.8:1 RFC4254:6.8:2 RFC4254:6.9:2 OPENSSH-PROTOCOL:2.1:3 OPENSSH-PROTOCOL:2.1:7
// RFC 4254, 5.4: "If 'want reply' is FALSE, no response will be sent to
// the request"; "If the request is not recognized or is not supported for
// the channel, SSH_MSG_CHANNEL_FAILURE is returned"; "These messages do
// not consume window space". 6.2: "The client SHOULD ignore pty requests";
// 6.5: "The client SHOULD ignore these messages" (shell, exec, subsystem);
// 6.8 (xon-xoff): "The client MAY ignore this message"; 6.9: signals. We
// fulfil no request of the server: with want reply the answer is
// "byte SSH_MSG_CHANNEL_FAILURE, uint32 recipient channel", without it
// nothing; the type-specific data is not parsed.
#[test]
fn channel_requests_of_the_server_are_refused_or_ignored() {
    let exec = string(b"rm -rf /");
    let requests: [(&[u8], &[u8]); 12] = [
        (b"pty-req", b"\0\0\0\x05xterm"),
        (b"shell", b""),
        (b"exec", &exec),
        (b"subsystem", b"\0\0\0\x04sftp"),
        (b"env", b"garbage that is not two strings"),
        (b"signal", b"\0\0\0\x04KILL"),
        (b"xon-xoff", b"\x01"),
        (b"window-change", &[0; 16]),
        (b"keepalive@openssh.com", b""),
        (b"x11-req", b""),
        (b"", b""),
        (
            b"\xff\x00unknown, with a comma and more than sixty-four bytes of name ......",
            b"x",
        ),
    ];
    for (name, rest) in requests {
        let mut conn = running();
        let windows = (conn.recv_window(), conn.send_window());
        let payload = channel_request(name, true, rest);
        let received = conn.receive(&payload).unwrap();
        assert_eq!(
            received.event,
            Event::ChannelRequest {
                request_type: name,
                want_reply: true
            }
        );
        assert_eq!(reply_bytes(&received).unwrap(), [100, 0, 0, 0, 7]);
        // Any non-zero byte is TRUE.
        let mut payload = channel_request(name, true, rest);
        payload[9 + name.len()] = 0x80;
        assert!(conn.receive(&payload).unwrap().reply.is_some());

        let payload = channel_request(name, false, rest);
        let received = conn.receive(&payload).unwrap();
        assert!(received.reply.is_none());
        assert_eq!((conn.recv_window(), conn.send_window()), windows);
        assert!(conn.is_open());
    }

    // eow@openssh.com: an event of its own, no reply (want reply FALSE).
    let mut conn = running();
    let payload = channel_request(b"eow@openssh.com", false, b"");
    let received = conn.receive(&payload).unwrap();
    assert_eq!(received.event, Event::Eow);
    assert!(received.reply.is_none());
    assert!(conn.is_open());
    // Replies still arrive after it.
    assert_eq!(
        conn.receive(&data(0, b"late")).unwrap().event,
        Event::Data(b"late")
    );

    // Wrong channel, no want-reply byte.
    let mut wrong = channel_request(b"shell", true, b"");
    wrong[4] = 1;
    assert_eq!(kind(running().receive(&wrong)), ErrorKind::InvalidPeerValue);
    assert_eq!(
        kind(running().receive(&cat(&[&[98], &u32be(0), &string(b"shell")]))),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:6.10:2 RFC4254:6.10:3 RFC4254:6.10:4 RFC4254:6.10:5 RFC4254:6.10:6 RFC4254:6.10:7 RFC4254:6.10:8 RFC4254:6.10:9 RFC4254:6.10:10 RFC4254:6.10:11 RFC4254:6.10:12 RFC4254:6.10:13 RFC4254:6.10:14 RFC4254:6.10:15 RFC4250:4.9.4:1
// RFC 4254, 6.10: "string "exit-status", boolean FALSE, uint32
// exit_status" and "string "exit-signal", boolean FALSE, string signal
// name (without the "SIG" prefix), boolean core dumped, string error
// message, string language tag"; "No acknowledgement is sent for this
// message"; the thirteen signal names, and "Additional 'signal name'
// values MAY be sent in the format "sig-name@xyz"". Both are reported and
// change nothing: the channel stays open until the server closes it.
#[test]
fn exit_status_and_exit_signal_are_reported() {
    for status in [0u32, 1, 127, 255, u32::MAX] {
        let mut conn = running();
        let payload = channel_request(b"exit-status", false, &u32be(status));
        let received = conn.receive(&payload).unwrap();
        assert_eq!(received.event, Event::ExitStatus(status));
        assert!(received.reply.is_none());
        assert!(conn.is_open());
        assert_eq!(conn.receive(CLOSE).unwrap().event, Event::Closed);
    }
    let names = [
        "ABRT",
        "ALRM",
        "FPE",
        "HUP",
        "ILL",
        "INT",
        "KILL",
        "PIPE",
        "QUIT",
        "SEGV",
        "TERM",
        "USR1",
        "USR2",
        "XCPU@openssh.com",
    ];
    for (index, name) in names.iter().enumerate() {
        let core = index % 2 == 1;
        let message = b"line one\r\nline two \x1b[0m";
        let rest = cat(&[
            &string(name.as_bytes()),
            &[if core { 3 } else { 0 }],
            &string(message),
            &string(b"en"),
        ]);
        let mut conn = running();
        let payload = channel_request(b"exit-signal", false, &rest);
        let received = conn.receive(&payload).unwrap();
        assert_eq!(
            received.event,
            Event::ExitSignal {
                signal: name.as_bytes(),
                core_dumped: core,
                message
            }
        );
        assert!(received.reply.is_none());
        assert!(conn.is_open());
    }
    // Too short to hold their fields, or with bytes after them.
    let signal = cat(&[&string(b"KILL"), &[0], &string(b""), &string(b"")]);
    for bad in [
        channel_request(b"exit-status", false, &[0, 0, 0]),
        channel_request(b"exit-status", false, &[0, 0, 0, 0, 0]),
        channel_request(b"exit-signal", false, &signal[..signal.len() - 1]),
        channel_request(b"exit-signal", false, &cat(&[&signal, &[0]])),
    ] {
        assert_eq!(kind(running().receive(&bad)), ErrorKind::Malformed);
    }
}

// spec: RFC4254:4:1 RFC4254:4:2 RFC4254:4:3 RFC4254:4:4 RFC4254:4:5 RFC4254:4:6 RFC4254:4:7 RFC4254:4:8 RFC4254:4:10 RFC4254:4:11 RFC4254:7.1:2 RFC4254:7.1:5 OPENSSH-PROTOCOL:2.5:1 OPENSSH-PROTOCOL:2.5:2 OPENSSH-PROTOCOL:2.5:4 OPENSSH-PROTOCOL:2.5:5 RFC4250:4.9.2:1
// RFC 4254, 4: "byte SSH_MSG_GLOBAL_REQUEST, string request name, boolean
// want reply, .... request-specific data"; "If the recipient does not
// recognize or support the request, it simply responds with
// SSH_MSG_REQUEST_FAILURE" ("byte SSH_MSG_REQUEST_FAILURE"), and only "if
// 'want reply' is TRUE". 7.1: "Client implementations SHOULD reject these
// messages" (tcpip-forward, cancel-tcpip-forward). OpenSSH sends
// "hostkeys-00@openssh.com" (want reply 0) after authentication on every
// connection: its keys, of whatever types, are not parsed. Requests are
// answered in every state of the channel.
#[test]
fn global_requests_of_the_server_get_request_failure_when_they_want_a_reply() {
    let host_keys = cat(&[
        &string(b"ssh-ed25519 key blob"),
        &string(b"unknown-type blob"),
        b"junk",
    ]);
    let requests: [(&[u8], &[u8]); 6] = [
        (b"hostkeys-00@openssh.com", &host_keys),
        (b"keepalive@openssh.com", b""),
        (b"tcpip-forward", b"\0\0\0\x070.0.0.0\0\0\0\x16"),
        (b"cancel-tcpip-forward", b"not parsed"),
        (b"no-more-sessions@openssh.com", b""),
        (b"", b""),
    ];
    let states: [fn() -> Connection; 4] = [Connection::new, open, running, || {
        let mut conn = running();
        conn.receive(CLOSE).unwrap();
        conn
    }];
    for state in states {
        for (name, rest) in requests {
            let mut conn = state();
            let payload = global_request(name, false, rest);
            let received = conn.receive(&payload).unwrap();
            assert_eq!(
                received.event,
                Event::GlobalRequest {
                    name,
                    want_reply: false
                }
            );
            assert!(received.reply.is_none());

            let payload = global_request(name, true, rest);
            let received = conn.receive(&payload).unwrap();
            assert_eq!(
                received.event,
                Event::GlobalRequest {
                    name,
                    want_reply: true
                }
            );
            assert_eq!(reply_bytes(&received).unwrap(), [82]);
        }
    }
    // Cut off before the want-reply byte.
    assert_eq!(
        kind(running().receive(&cat(&[&[80], &string(b"keepalive@openssh.com")]))),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:4:9 RFC4254:4:12 RFC4250:4.1.2:13 RFC4250:4.1.2:14 RFC4250:4.1.2:15
// RFC 4254, 4: "byte SSH_MSG_REQUEST_SUCCESS, .... response specific data";
// "replies to SSH_MSG_GLOBAL_REQUESTS MUST be sent in the same order as
// the corresponding request messages". Our keepalive is the global request
// "keepalive@openssh.com" with want reply TRUE and no data; either reply
// answers the oldest one outstanding; a reply that answers nothing is a
// protocol error.
#[test]
fn our_keepalive_and_its_replies() {
    let mut conn = running();
    let sent = conn.keepalive().unwrap();
    assert_eq!(
        sent,
        cat(&[&[80], &[0, 0, 0, 21], b"keepalive@openssh.com", &[1]])
    );
    conn.keepalive().unwrap();
    conn.keepalive().unwrap();
    assert_eq!(conn.pending_keepalives(), 3);
    // OpenSSH answers failure (it knows no such request); success, with or
    // without response data, counts the same.
    let replies: [(&[u8], u32); 3] = [(&[82], 2), (&[81], 1), (&[81, 1, 2, 3], 0)];
    for (reply, left) in replies {
        let received = conn.receive(reply).unwrap();
        assert_eq!(received.event, Event::KeepaliveReply);
        assert!(received.reply.is_none());
        assert_eq!(conn.pending_keepalives(), left);
    }
    for unasked in [&[81u8][..], &[82]] {
        assert_eq!(
            kind(running().receive(unasked)),
            ErrorKind::InvalidPeerValue
        );
    }
    // A failure has no body.
    let mut conn = running();
    conn.keepalive().unwrap();
    assert_eq!(kind(conn.receive(&[82, 0])), ErrorKind::Malformed);

    // Our bound on keepalives without a reply.
    let mut conn = Connection::new();
    for _ in 0..MAX_PENDING_KEEPALIVES {
        conn.keepalive().unwrap();
    }
    assert_eq!(
        conn.keepalive().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(conn.pending_keepalives(), MAX_PENDING_KEEPALIVES);
}

// spec: RFC4254:5.1:5 RFC4254:5.1:19 RFC4254:6.1:6 RFC4254:6.3.2:1 RFC4254:6.3.2:2 RFC4254:7.2:1 RFC4254:7.2:2 RFC4254:7.2:5 RFC4250:4.3.1:1 RFC4250:4.1.2:18 SSH-AGENT:5.3:3 SSH-AGENT:5.3:4 SSH-AGENT:5.3:5 OPENSSH-PROTOCOL:2.4:2 RFC4251:4.3:8 SSH-AGENT:8:3 RFC4254:11:2
// RFC 4254, 6.1: "Client implementations SHOULD reject any session channel
// open requests"; 6.3.2: "Implementations MUST reject any X11 channel open
// requests if they have not requested X11 forwarding"; 7.2:
// "Implementations MUST reject these messages unless they have previously
// requested a remote TCP/IP port forwarding", "Client implementations
// SHOULD reject direct TCP/IP open requests"; the agent draft, 5.3: "A
// client MUST refuse unauthorised agent connection requests". We request
// nothing of the kind, so every open of the server is answered with "byte
// SSH_MSG_CHANNEL_OPEN_FAILURE, uint32 recipient channel, uint32 reason
// code, string description, string language tag": reason 1 for the types
// we know and never asked for, 3 for every other; the type-specific data
// is not parsed; our own channel is not touched.
#[test]
fn channels_opened_by_the_server_are_refused() {
    let prohibited: [&[u8]; 8] = [
        b"session",
        b"x11",
        b"forwarded-tcpip",
        b"direct-tcpip",
        b"auth-agent@openssh.com",
        b"agent-connect",
        b"forwarded-streamlocal@openssh.com",
        b"direct-streamlocal@openssh.com",
    ];
    let unknown: [&[u8]; 4] = [b"tun@openssh.com", b"Session", b"", b"\xffbin\x00"];
    let cases = prohibited
        .iter()
        .map(|t| (*t, 1u32))
        .chain(unknown.iter().map(|t| (*t, 3u32)));
    for (channel_type, code) in cases {
        for specific in [
            &b""[..],
            b"\0\0\0\x09127.0.0.1\0\0\x1f\x90",
            b"\xff\xff\xff\xff",
        ] {
            let mut conn = running();
            let sender = 0xdead_beef_u32;
            let payload = cat(&[
                &[90],
                &string(channel_type),
                &u32be(sender),
                &u32be(2 << 20),
                &u32be(32_768),
                specific,
            ]);
            let received = conn.receive(&payload).unwrap();
            assert_eq!(
                received.event,
                Event::OpenRefused {
                    channel_type,
                    reason: OpenFailureReason::from_code(code)
                }
            );
            let description = b"channels opened by the server are not accepted";
            let expected = cat(&[
                &[92],
                &u32be(sender),
                &u32be(code),
                &string(description),
                &string(b""),
            ]);
            assert_eq!(reply_bytes(&received).unwrap(), expected);
            // Our channel goes on.
            assert!(conn.is_open());
            assert_eq!(
                conn.receive(&data(0, b"ok")).unwrap().event,
                Event::Data(b"ok")
            );
        }
    }
    // Also before our own open, and an open cut off in its fixed fields.
    let open_session = cat(&[&[90], &string(b"session"), &u32be(1), &u32be(1), &u32be(1)]);
    assert!(
        Connection::new()
            .receive(&open_session)
            .unwrap()
            .reply
            .is_some()
    );
    assert_eq!(
        kind(running().receive(&open_session[..open_session.len() - 1])),
        ErrorKind::Malformed
    );
}

// spec: RFC4254:5:2 RFC4254:5:4
// RFC 4254, 5: "Multiple channels are multiplexed into a single
// connection"; "Any other channel-related messages contain the recipient's
// channel number for the channel." We have one channel, number 0: a
// channel message that names another number, or that arrives before the
// channel is open or after it is closed on both sides, is a protocol error
// (messages between our close and the server's are dropped: see
// `we_close_first`).
#[test]
fn messages_for_a_channel_that_is_not_open_are_protocol_errors() {
    let messages = |channel: u32| {
        let id = u32be(channel);
        vec![
            cat(&[&[93], &id, &u32be(1)]),
            cat(&[&[94], &id, &string(b"x")]),
            cat(&[&[95], &id, &u32be(1), &string(b"x")]),
            cat(&[&[96], &id]),
            cat(&[&[97], &id]),
            cat(&[&[98], &id, &string(b"exit-status"), &[0], &u32be(0)]),
            cat(&[&[99], &id]),
            cat(&[&[100], &id]),
        ]
    };
    for channel in [1u32, REMOTE, u32::MAX] {
        for message in messages(channel) {
            let mut conn = open();
            conn.request_subsystem("sftp").unwrap();
            assert_eq!(kind(conn.receive(&message)), ErrorKind::InvalidPeerValue);
            // Nothing is accepted after a protocol error.
            assert!(conn.receive(&data(0, b"x")).is_err());
        }
    }
    for message in messages(0) {
        // Not opened; open sent but not confirmed; closed on both sides.
        assert_eq!(
            kind(Connection::new().receive(&message)),
            ErrorKind::InvalidPeerValue
        );
        let mut opening = Connection::new();
        opening.open().unwrap();
        assert_eq!(kind(opening.receive(&message)), ErrorKind::InvalidPeerValue);
        let mut closed = running();
        closed.receive(CLOSE).unwrap();
        assert_eq!(kind(closed.receive(&message)), ErrorKind::InvalidPeerValue);
    }
}

// spec: none
// Our own contract (the module documentation, "Errors"): a protocol error
// of the server is final. Found by fuzzing: the sending methods went on
// answering after a receive error. Each of them now returns the error that
// `receive` returned, and changes nothing.
#[test]
fn nothing_is_sent_after_a_protocol_error() {
    let mut conn = running();
    // Data for a channel that is not ours.
    let error = conn.receive(&data(REMOTE, b"x")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidPeerValue);
    let window = conn.send_window();

    assert_eq!(conn.keepalive().unwrap_err(), error);
    assert_eq!(conn.pending_keepalives(), 0);
    assert_eq!(conn.sendable(), 0);
    assert_eq!(conn.data_header(1).unwrap_err(), error);
    assert!(conn.next_data(b"abc").is_none());
    assert_eq!(conn.send_window(), window);
    assert_eq!(conn.eof().unwrap_err(), error);
    assert_eq!(conn.close().unwrap_err(), error);
    assert!(!conn.is_open());
    // Receiving reports the same error again.
    assert_eq!(conn.receive(&data(0, b"x")).unwrap_err(), error);

    // Before the channel exists: `open` and `request_subsystem`.
    let mut unopened = Connection::new();
    let error = unopened.receive(&[]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Malformed);
    assert_eq!(unopened.open().unwrap_err(), error);
    assert_eq!(unopened.keepalive().unwrap_err(), error);
    let mut opened = open();
    let error = opened.receive(&[94]).unwrap_err();
    assert_eq!(opened.request_subsystem("sftp").unwrap_err(), error);
    assert_eq!(opened.open().unwrap_err(), error);
}

// spec: RFC4254:5.2:15 RFC4254:5.2:14
// RFC 4254, 5.2: an implementation "MUST NOT advertise a maximum packet
// size that would result in transport packets larger than its transport
// layer is willing to receive". The largest data message under the size we
// advertise has a payload of MAX_DATA_PAYLOAD_LEN bytes (the constant the
// transport sizes its packet limit with); it is received whole.
#[test]
fn a_data_message_of_the_full_advertised_size_is_received() {
    assert_eq!(MAX_DATA_PAYLOAD_LEN, 9 + 65_535);
    let payload = data(0, &vec![0xc3; MAX_PACKET as usize]);
    assert_eq!(payload.len(), MAX_DATA_PAYLOAD_LEN);
    let mut conn = running();
    let Event::Data(bytes) = conn.receive(&payload).unwrap().event else {
        panic!("not data");
    };
    assert_eq!(bytes.len(), 65_535);
    let longer = data(0, &vec![0xc3; MAX_PACKET as usize + 1]);
    assert_eq!(
        kind(running().receive(&longer)),
        ErrorKind::InvalidPeerValue
    );
}

// spec: none
// Our own normalisation of sizes: a configuration with zeros or with a
// window smaller than one packet is raised to something that can transfer
// data, instead of a channel that stalls at once.
#[test]
fn degenerate_sizes_are_raised() {
    let conn = Connection::with(Config {
        initial_window: 0,
        max_packet: 0,
        max_send_data: 0,
    });
    assert_eq!(
        conn.config(),
        Config {
            initial_window: 1,
            max_packet: 1,
            max_send_data: 1
        }
    );
    let conn = Connection::with(Config {
        initial_window: 10,
        max_packet: 100,
        max_send_data: 5,
    });
    assert_eq!(conn.config().initial_window, 100);
    assert_eq!(Connection::default().config(), Config::default());
}

/// Every message a server may send to an open channel with a pending
/// subsystem request and a pending keepalive.
fn valid_messages() -> Vec<Vec<u8>> {
    let signal = cat(&[&string(b"KILL"), &[1], &string(b"killed"), &string(b"en")]);
    vec![
        global_request(b"hostkeys-00@openssh.com", true, b"keys"),
        vec![82],
        cat(&[&[90], &string(b"x11"), &u32be(3), &u32be(4), &u32be(5)]),
        adjust(0, 77),
        data(0, b"some data"),
        extended(0, 1, b"some stderr"),
        EOF.to_vec(),
        CLOSE.to_vec(),
        channel_request(b"exit-status", false, &u32be(3)),
        channel_request(b"exit-signal", false, &signal),
        channel_request(b"shell", true, b""),
        vec![99, 0, 0, 0, 0],
        vec![100, 0, 0, 0, 0],
    ]
}

fn pending() -> Connection {
    let mut conn = open();
    conn.request_subsystem("sftp").unwrap();
    conn.keepalive().unwrap();
    conn
}

// spec: none
// Our own robustness requirement: a message cut off inside its fixed
// fields is a protocol error (Malformed), never a panic and never an
// event. (Global requests, channel requests of unknown type and channel
// opens end with unparsed data, so only cuts inside their parsed part
// count.)
#[test]
fn messages_truncated_at_every_offset_are_refused() {
    let parsed_len = |message: &[u8]| match message[0] {
        80 => 1 + 4 + 23 + 1,
        90 => message.len(),
        98 if message[9..].starts_with(b"shell") => 1 + 4 + 4 + 5 + 1,
        _ => message.len(),
    };
    for message in valid_messages() {
        pending().receive(&message).unwrap();
        for cut in 0..parsed_len(&message) {
            let result = pending().receive(&message[..cut]);
            assert_eq!(
                kind(result),
                ErrorKind::Malformed,
                "{message:?} cut at {cut}"
            );
        }
    }
    // The confirmation and the failure of our own open.
    for message in [
        confirmation(0, REMOTE, 1, 1),
        cat(&[&[92], &u32be(0), &u32be(1), &string(b"no"), &string(b"")]),
    ] {
        for cut in 0..message.len() {
            let mut conn = Connection::new();
            conn.open().unwrap();
            assert_eq!(kind(conn.receive(&message[..cut])), ErrorKind::Malformed);
        }
    }
}

proptest! {
    // spec: none
    // Our own robustness requirement: no sequence of payloads makes the
    // machine panic in any state; an error is final; a reply is never
    // longer than the longest message we answer with; the window we
    // granted never exceeds its initial size.
    #[test]
    fn arbitrary_payloads_never_panic(
        state in 0usize..5,
        payloads in proptest::collection::vec(
            (prop_oneof![80u8..101, any::<u8>()],
             prop_oneof![Just(0u32), any::<u32>()],
             proptest::collection::vec(any::<u8>(), 0..60),
             any::<bool>()),
            1..12),
    ) {
        let mut conn = match state {
            0 => Connection::new(),
            1 => { let mut c = Connection::new(); c.open().unwrap(); c }
            2 => pending(),
            3 => running(),
            _ => { let mut c = running(); c.close().unwrap(); c }
        };
        let mut failed = false;
        for (number, channel, body, with_channel) in payloads {
            let mut payload = vec![number];
            if with_channel {
                payload.extend_from_slice(&channel.to_be_bytes());
            }
            payload.extend_from_slice(&body);
            match conn.receive(&payload) {
                Ok(received) => {
                    prop_assert!(!failed);
                    if let Some(reply) = received.reply {
                        prop_assert!(!reply.as_bytes().is_empty());
                        prop_assert!(reply.as_bytes().len() <= 63);
                        prop_assert!(matches!(reply.as_bytes()[0], 82 | 92 | 93 | 97 | 100));
                    }
                }
                Err(_) => failed = true,
            }
            prop_assert!(conn.recv_window() <= INITIAL_WINDOW);
            let _ = conn.sendable();
        }
    }
}

// spec: RFC4251:5:3 RFC4251:5:4 RFC4251:5:5 RFC4251:5:6
// RFC 4251, 5: a boolean is one byte, 0 is FALSE and 1 is TRUE; "All
// non-zero values MUST be interpreted as TRUE; however, applications MUST
// NOT store values other than 0 and 1." Read: every value of "want reply"
// of a request of the server. Written: the "want reply" of our two
// requests.
#[test]
fn every_non_zero_byte_is_true_and_we_write_one() {
    for value in 0..=255u8 {
        let mut payload = global_request(b"x@example.com", false, b"");
        *payload.last_mut().unwrap() = value;
        let reply = running().receive(&payload).unwrap().reply.is_some();
        assert_eq!(reply, value != 0, "global request, {value}");
        let mut payload = channel_request(b"shell", false, b"");
        *payload.last_mut().unwrap() = value;
        let reply = running().receive(&payload).unwrap().reply.is_some();
        assert_eq!(reply, value != 0, "channel request, {value}");
    }
    let mut conn = open();
    let subsystem = conn.request_subsystem("sftp").unwrap();
    // 98, uint32, string "subsystem", boolean, string "sftp".
    assert_eq!(subsystem[1 + 4 + 4 + 9], 1);
    let keepalive = conn.keepalive().unwrap();
    assert_eq!(*keepalive.last().unwrap(), 1);
}

// spec: RFC8308:3.4:6
// RFC 8308, 3.4: the "elevation" global request, with "want reply = false"
// and one more boolean. We never send the extension that asks for it; a
// server that sends it all the same is not answered and nothing changes.
#[test]
fn an_elevation_notice_is_ignored() {
    for performed in [0u8, 1] {
        let mut conn = running();
        let payload = global_request(b"elevation", false, &[performed]);
        let received = conn.receive(&payload).unwrap();
        assert!(received.reply.is_none());
        assert!(conn.is_open());
    }
}
