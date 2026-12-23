//! Flow control as a model test: a test-only peer that enforces both
//! windows and both packet sizes strictly, driven by random schedules.
//!
//! The peer keeps its own books, independent of the machine's: how much it
//! may still send us (what we granted at the open, plus our adjusts, minus
//! what it sent) and how much we may still send it. It panics the test if
//! we ever exceed its window or its packet size, and it never sends more
//! than it believes it may. The properties: we never exceed the peer's
//! limits; we stall only when the peer's window is really empty; every
//! byte goes out exactly once and in order; and our receive window never
//! stalls, however much data is outstanding.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;

use auth_common::{cat, string, u32be};
use fsfast_ssh::channel::{Config, Connection, Event};
use proptest::prelude::*;

const REMOTE: u32 = 0x0a0b_0c0d;

/// The server, as strict as RFC 4254, section 5.2 allows it to be.
struct Peer {
    /// What the peer may still send us, by its own count.
    may_send: u64,
    /// The largest packet we said we accept.
    our_max_packet: u32,
    /// What we may still send the peer.
    grants: u64,
    /// The largest packet the peer accepts.
    max_packet: u32,
    /// Everything we sent it, in order.
    received: Vec<u8>,
    /// Adjusts we sent.
    adjusts: usize,
}

impl Peer {
    /// Reads our `SSH_MSG_CHANNEL_OPEN` and confirms it.
    fn accept(conn: &mut Connection, window: u32, max_packet: u32) -> Self {
        let open = conn.open().unwrap();
        // 90, string "session", sender channel, window, packet size.
        assert_eq!(
            open[..12],
            [90, 0, 0, 0, 7, b's', b'e', b's', b's', b'i', b'o', b'n']
        );
        assert_eq!(open[12..16], [0, 0, 0, 0]);
        let our_window = u32::from_be_bytes(open[16..20].try_into().unwrap());
        let our_max_packet = u32::from_be_bytes(open[20..24].try_into().unwrap());
        let confirmation = cat(&[
            &[91],
            &u32be(0),
            &u32be(REMOTE),
            &u32be(window),
            &u32be(max_packet),
        ]);
        conn.receive(&confirmation).unwrap();
        Self {
            may_send: u64::from(our_window),
            our_max_packet,
            grants: u64::from(window),
            max_packet,
            received: Vec::new(),
            adjusts: 0,
        }
    }

    /// Sends up to `want` bytes of data or extended data to us, as much as
    /// the peer's books allow in one packet; returns how many went.
    fn send(&mut self, conn: &mut Connection, want: usize, stderr: bool) -> usize {
        let len = (want as u64)
            .min(self.may_send)
            .min(u64::from(self.our_max_packet)) as usize;
        let bytes = vec![0x42; len];
        let payload = if stderr {
            cat(&[&[95], &u32be(0), &u32be(1), &string(&bytes)])
        } else {
            cat(&[&[94], &u32be(0), &string(&bytes)])
        };
        // Data within the window we granted is never an error.
        let received = conn.receive(&payload).expect("data within our window");
        match received.event {
            Event::Data(data) | Event::ExtendedData { data, .. } => assert_eq!(data, bytes),
            other => panic!("unexpected {other:?}"),
        }
        self.may_send -= len as u64;
        if let Some(reply) = received.reply {
            let reply = reply.as_bytes();
            assert_eq!(reply.len(), 9);
            assert_eq!(reply[0], 93);
            assert_eq!(reply[1..5], REMOTE.to_be_bytes());
            let add = u32::from_be_bytes(reply[5..9].try_into().unwrap());
            assert!(add > 0);
            self.may_send += u64::from(add);
            // RFC 4254, 5.2: "The window MUST NOT be increased above
            // 2^32 - 1 bytes."
            assert!(self.may_send <= u64::from(u32::MAX));
            self.adjusts += 1;
        }
        len
    }

    /// Takes one data packet of ours and checks it against the books.
    fn take(&mut self, header: [u8; 9], data: &[u8]) {
        assert_eq!(header[0], 94);
        assert_eq!(header[1..5], REMOTE.to_be_bytes());
        let len = u32::from_be_bytes(header[5..9].try_into().unwrap());
        assert_eq!(len as usize, data.len());
        assert!(len > 0, "an empty data packet");
        assert!(len <= self.max_packet, "larger than the peer's packet size");
        assert!(u64::from(len) <= self.grants, "beyond the peer's window");
        self.grants -= u64::from(len);
        self.received.extend_from_slice(data);
    }

    /// Grants us `add` more bytes.
    fn adjust(&mut self, conn: &mut Connection, add: u32) {
        let add = u64::from(add).min(u64::from(u32::MAX) - self.grants) as u32;
        let payload = cat(&[&[93], &u32be(0), &u32be(add)]);
        assert_eq!(conn.receive(&payload).unwrap().event, Event::WindowAdjusted);
        self.grants += u64::from(add);
    }
}

/// Sends as much of `queue` as may go now.
fn pump(conn: &mut Connection, peer: &mut Peer, queue: &mut &[u8], config: Config) {
    loop {
        let before = conn.sendable();
        assert!(before as u64 <= peer.grants);
        assert!(before <= peer.max_packet as usize);
        assert!(before <= config.max_send_data as usize);
        let Some((header, now, later)) = conn.next_data(queue) else {
            // We stop only when the queue is empty or the peer's window is.
            assert!(
                queue.is_empty() || peer.grants == 0,
                "stalled with window left"
            );
            return;
        };
        assert!(now.len() <= before);
        // As much as allowed: no needlessly small packets.
        assert_eq!(now.len(), before.min(queue.len()));
        peer.take(header, now);
        *queue = later;
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// The server sends this many bytes (as stderr if the flag is set).
    ServerData(usize, bool),
    /// We queue this many bytes.
    Write(usize),
    /// The server grants this many bytes.
    Grant(u32),
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(
        prop_oneof![
            (0usize..5000, any::<bool>()).prop_map(|(n, e)| Step::ServerData(n, e)),
            (0usize..3000).prop_map(Step::Write),
            (0u32..4000).prop_map(Step::Grant),
        ],
        1..80,
    )
}

fn configs() -> impl Strategy<Value = Config> {
    (1u32..5000, 1u32..600, 1u32..600).prop_map(|(initial_window, max_packet, max_send_data)| {
        Config {
            initial_window,
            max_packet,
            max_send_data,
        }
    })
}

proptest! {
    // spec: RFC4254:5.2:1 RFC4254:5.2:5 RFC4254:5.2:11 RFC4254:5.2:12 RFC4254:5.2:21 RFC4254:5:5
    // RFC 4254, 5.2: "The window size specifies how many bytes the other
    // party can send before it must wait for the window to be adjusted";
    // "The maximum amount of data allowed is determined by the maximum
    // packet size for the channel, and the current window size, whichever
    // is smaller. The window size is decremented by the amount of data
    // sent"; extended data "consumes the same window as ordinary data".
    // 5: "No data may be sent to a channel until a message is received to
    // indicate that window space is available." Under random schedules
    // against a strict peer: we never exceed its window or packet size,
    // stall only on an empty window, deliver every byte once and in order;
    // our books and the peer's agree after every step; and the peer can
    // always send more than half of the window we granted.
    #[test]
    fn windows_are_never_exceeded_and_never_stall(
        config in configs(),
        peer_window in prop_oneof![Just(0u32), 0u32..3000, Just(u32::MAX)],
        peer_max_packet in 1u32..700,
        steps in steps(),
    ) {
        let mut conn = Connection::with(config);
        let config = conn.config();
        let mut peer = Peer::accept(&mut conn, peer_window, peer_max_packet);
        prop_assert_eq!(peer.may_send, u64::from(config.initial_window));
        prop_assert_eq!(peer.our_max_packet, config.max_packet);

        let mut written = Vec::new();
        let mut pending: Vec<u8> = Vec::new();
        let mut next_byte = 0u8;
        let mut server_sent = 0u64;
        for step in steps {
            match step {
                Step::ServerData(want, stderr) => {
                    let mut left = want;
                    while left > 0 {
                        // The peer is never out of window: it can always
                        // send, so a transfer in flight cannot stall.
                        prop_assert!(peer.may_send > u64::from(config.initial_window / 2));
                        let sent = peer.send(&mut conn, left, stderr);
                        prop_assert!(sent > 0);
                        left -= sent;
                        server_sent += sent as u64;
                        prop_assert_eq!(u64::from(conn.recv_window()), peer.may_send);
                    }
                }
                Step::Write(len) => {
                    for _ in 0..len {
                        pending.push(next_byte);
                        written.push(next_byte);
                        next_byte = next_byte.wrapping_mul(31).wrapping_add(7);
                    }
                }
                Step::Grant(add) => peer.adjust(&mut conn, add),
            }
            let mut queue = pending.as_slice();
            pump(&mut conn, &mut peer, &mut queue, config);
            let left = queue.len();
            pending.drain(..pending.len() - left);
            prop_assert_eq!(u64::from(conn.send_window()), peer.grants);
            prop_assert_eq!(u64::from(conn.recv_window()), peer.may_send);
        }
        // With enough window everything queued goes out.
        while !pending.is_empty() {
            prop_assert_eq!(peer.grants, 0);
            peer.adjust(&mut conn, 1000);
            let mut queue = pending.as_slice();
            pump(&mut conn, &mut peer, &mut queue, config);
            let left = queue.len();
            pending.drain(..pending.len() - left);
        }
        prop_assert_eq!(&peer.received, &written);
        // One adjust gives back at least half the window: no more adjusts
        // than that allows.
        let half = u64::from(config.initial_window / 2).max(1);
        prop_assert!(peer.adjusts as u64 <= server_sent / half + 1);
    }
}

// spec: RFC4254:5.1:7
// RFC 4254, 5.1: "The 'initial window size' specifies how many bytes of
// channel data can be sent to the sender of this message without adjusting
// the window." The numbers below are fsfast-sftp's (that crate depends on
// this one, so they are repeated here and not imported;
// `fsfast-sftp/src/options.rs`): `max_inflight` is at most 1024 and 64 by
// default, and a READ asks for 32 KiB unless the server's
// `limits@openssh.com` allows more (OpenSSH: 261,120 bytes) or
// `read_chunk_size` says otherwise (up to 4 MiB).
//
// What holds: the replies to 1024 reads of 32 KiB (33.5 MiB with 13 bytes
// of SFTP header each), and to the default 64 reads of OpenSSH's largest
// size (16 MiB), fit the initial grant of 64 MiB, so a server that sends
// them all before it has seen a single adjust of ours is not throttled;
// and with the adjusts processed it has more than half of the window at
// every moment. What does not hold, and is not claimed: 1024 reads of
// 261,120 bytes are 255 MiB. A pipeline that deep is throttled by the
// window, which is what a window is for; the server continues as our
// adjusts arrive.
#[test]
fn a_full_pipeline_of_replies_fits_the_window() {
    const SFTP_DATA_HEADER: u64 = 13;
    // fsfast-sftp: the upper bound of `max_inflight`, and its default.
    const MAX_INFLIGHT: u64 = 1024;
    const DEFAULT_INFLIGHT: u64 = 64;
    // A READ without `limits@openssh.com`, and OpenSSH's maximum with it.
    const READ: u64 = 32_768;
    const OPENSSH_READ: u64 = 261_120;

    let mut conn = Connection::new();
    let mut peer = Peer::accept(&mut conn, 2 << 20, 32_768);
    let granted = peer.may_send;
    assert_eq!(granted, 64 << 20);
    let reply = READ + SFTP_DATA_HEADER;
    let pipeline = MAX_INFLIGHT * reply;
    assert!(
        pipeline < granted,
        "the pipeline alone would empty the window"
    );
    assert!(DEFAULT_INFLIGHT * (OPENSSH_READ + SFTP_DATA_HEADER) < granted);
    // The deepest pipeline of the largest reads does not fit: see above.
    assert!(MAX_INFLIGHT * (OPENSSH_READ + SFTP_DATA_HEADER) > granted);
    let mut sent = 0u64;
    while sent < 4 * pipeline {
        let len = peer.send(&mut conn, reply as usize, false);
        assert_eq!(len as u64, reply);
        sent += len as u64;
        assert!(peer.may_send > granted / 2);
    }
    // 134 MiB received: four adjusts, one per 32 MiB and a bit.
    assert_eq!(peer.adjusts, 4);
}
