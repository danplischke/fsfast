//! The async client against a scripted server over `tokio::io::duplex`:
//! what no real server does on demand. The peer stops reading, grants a
//! small window and extends it, half-closes in each order, does not
//! answer keepalives, disconnects, vanishes, and asks for a new password.
//! The script is deterministic: every step waits for the bytes it names.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod client_common;
mod transport_common;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use client_common::*;
use fsfast_ssh::client::{
    AuthOutcome, Channel, Client, ClientError, ClientErrorKind, Config, Incoming,
    OUTPUT_HIGH_WATER, OUTPUT_REPLY_BUDGET, RECV_ITEM_OVERHEAD,
};
use fsfast_ssh::transport::{
    DisconnectReason, HELD_PAYLOAD_OVERHEAD, KEX_TIMEOUT, MAX_HELD_PAYLOAD_BYTES, RECV_BUFFER_LEN,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use transport_common::{Server, ServerLists};

const DISCONNECT: u8 = 1;
const SERVICE_REQUEST: u8 = 5;
const SERVICE_ACCEPT: u8 = 6;
const EXT_INFO: u8 = 7;
const KEXINIT: u8 = 20;
const NEWKEYS: u8 = 21;
const KEX_ECDH_INIT: u8 = 30;
const USERAUTH_REQUEST: u8 = 50;
const USERAUTH_FAILURE: u8 = 51;
const USERAUTH_SUCCESS: u8 = 52;
const USERAUTH_PASSWD_CHANGEREQ: u8 = 60;
const GLOBAL_REQUEST: u8 = 80;
const REQUEST_FAILURE: u8 = 82;
const CHANNEL_OPEN: u8 = 90;
const CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const CHANNEL_OPEN_FAILURE: u8 = 92;
const CHANNEL_WINDOW_ADJUST: u8 = 93;
const CHANNEL_DATA: u8 = 94;
const CHANNEL_EXTENDED_DATA: u8 = 95;
const PING: u8 = 192;
const PONG: u8 = 193;
const CHANNEL_EOF: u8 = 96;
const CHANNEL_CLOSE: u8 = 97;
const CHANNEL_REQUEST: u8 = 98;
const CHANNEL_SUCCESS: u8 = 99;

/// The server's number for the channel.
const SERVER_CHANNEL: u32 = 7;
/// How long the script waits to see that nothing happens.
const QUIET: Duration = Duration::from_millis(150);

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_string(out: &mut Vec<u8>, s: &[u8]) {
    put_u32(out, s.len() as u32);
    out.extend_from_slice(s);
}

fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(p[at..at + 4].try_into().unwrap())
}

/// The string at `at` and the offset behind it.
fn string_at(p: &[u8], at: usize) -> (&[u8], usize) {
    let len = u32_at(p, at) as usize;
    (&p[at + 4..at + 4 + len], at + 4 + len)
}

/// The scripted server and its end of the pipe.
struct Peer {
    server: Server,
    io: DuplexStream,
    queue: VecDeque<Vec<u8>>,
    /// The client's number for the channel.
    client_channel: u32,
    /// What the client granted and has not been used.
    window: u64,
    /// Every `SSH_MSG_CHANNEL_WINDOW_ADJUST` of the client.
    adjusts: Vec<u32>,
}

impl Peer {
    /// The next payload of the client; `None` when it closed the pipe.
    async fn recv(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(p) = self.queue.pop_front() {
                return Some(p);
            }
            let mut buf = vec![0; 1 << 16];
            let n = self.io.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                return None;
            }
            self.queue.extend(self.server.read(&buf[..n]));
        }
    }

    /// The next payload, or `None` when nothing comes for [`QUIET`].
    async fn recv_soon(&mut self) -> Option<Vec<u8>> {
        tokio::time::timeout(QUIET, self.recv())
            .await
            .ok()
            .flatten()
    }

    /// The next payload with this message number; others are skipped,
    /// window adjustments are counted.
    async fn expect(&mut self, number: u8) -> Vec<u8> {
        loop {
            let p = self
                .recv()
                .await
                .unwrap_or_else(|| panic!("the client left before message {number}"));
            if p[0] == CHANNEL_WINDOW_ADJUST {
                self.window += u64::from(u32_at(&p, 5));
                self.adjusts.push(u32_at(&p, 5));
            }
            if p[0] == number {
                return p;
            }
        }
    }

    async fn send(&mut self, payload: &[u8]) {
        let packet = self.server.packet(payload);
        self.io.write_all(&packet).await.unwrap();
    }

    /// Identification and the first key exchange.
    async fn handshake(&mut self) {
        let mut hello = self.server.identification.clone();
        hello.extend_from_slice(b"\r\n");
        let server_kexinit = self.server.lists.payload();
        hello.extend_from_slice(&self.server.packet(&server_kexinit));
        self.io.write_all(&hello).await.unwrap();
        let client_kexinit = self.expect(KEXINIT).await;
        let init = self.expect(KEX_ECDH_INIT).await;
        let reply = self
            .server
            .ecdh_reply(&client_kexinit, &server_kexinit, &init);
        self.send(&reply).await;
        let newkeys = self.server.newkeys();
        self.io.write_all(&newkeys).await.unwrap();
    }

    /// `SSH_MSG_EXT_INFO` with one extension, as the first message after
    /// the server's `SSH_MSG_NEWKEYS`.
    async fn ext_info(&mut self, name: &[u8], value: &[u8]) {
        let mut p = vec![EXT_INFO];
        put_u32(&mut p, 1);
        put_string(&mut p, name);
        put_string(&mut p, value);
        self.send(&p).await;
    }

    /// `ssh-userauth` is accepted.
    async fn accept_service(&mut self) {
        let request = self.expect(SERVICE_REQUEST).await;
        assert_eq!(string_at(&request, 1).0, b"ssh-userauth");
        let mut accept = vec![SERVICE_ACCEPT];
        put_string(&mut accept, b"ssh-userauth");
        self.send(&accept).await;
    }

    /// The next authentication request: its method name.
    async fn auth_request(&mut self) -> (String, Vec<u8>) {
        let p = self.expect(USERAUTH_REQUEST).await;
        let (_user, at) = string_at(&p, 1);
        let (service, at) = string_at(&p, at);
        assert_eq!(service, b"ssh-connection");
        let (method, at) = string_at(&p, at);
        (
            String::from_utf8(method.to_vec()).unwrap(),
            p[at..].to_vec(),
        )
    }

    async fn auth_failure(&mut self, methods: &str) {
        let mut p = vec![USERAUTH_FAILURE];
        put_string(&mut p, methods.as_bytes());
        p.push(0);
        self.send(&p).await;
    }

    /// The channel is confirmed with `window` and `max_packet`, and the
    /// subsystem starts.
    async fn open_channel(&mut self, window: u32, max_packet: u32) {
        let open = self.expect(CHANNEL_OPEN).await;
        let (kind, at) = string_at(&open, 1);
        assert_eq!(kind, b"session");
        self.client_channel = u32_at(&open, at);
        self.window = u64::from(u32_at(&open, at + 4));
        let mut p = vec![CHANNEL_OPEN_CONFIRMATION];
        put_u32(&mut p, self.client_channel);
        put_u32(&mut p, SERVER_CHANNEL);
        put_u32(&mut p, window);
        put_u32(&mut p, max_packet);
        self.send(&p).await;
        let request = self.expect(CHANNEL_REQUEST).await;
        assert_eq!(u32_at(&request, 1), SERVER_CHANNEL);
        let (name, at) = string_at(&request, 5);
        assert_eq!(name, b"subsystem");
        assert_eq!(request[at], 1, "a reply is wanted");
        self.channel_message(CHANNEL_SUCCESS, &[]).await;
    }

    /// A channel message: the number, the client's channel, `rest`.
    async fn channel_message(&mut self, number: u8, rest: &[u8]) {
        let mut p = vec![number];
        put_u32(&mut p, self.client_channel);
        p.extend_from_slice(rest);
        self.send(&p).await;
    }

    async fn data(&mut self, data: &[u8]) {
        assert!(
            self.window >= data.len() as u64,
            "the script overran the window"
        );
        self.window -= data.len() as u64;
        let mut rest = Vec::new();
        put_string(&mut rest, data);
        self.channel_message(CHANNEL_DATA, &rest).await;
    }

    async fn adjust(&mut self, by: u32) {
        self.channel_message(CHANNEL_WINDOW_ADJUST, &by.to_be_bytes())
            .await;
    }

    /// The data of the next `SSH_MSG_CHANNEL_DATA` of the client.
    async fn expect_data(&mut self) -> Vec<u8> {
        let p = self.expect(CHANNEL_DATA).await;
        assert_eq!(u32_at(&p, 1), SERVER_CHANNEL);
        string_at(&p, 5).0.to_vec()
    }

    /// Channel data until `len` bytes arrived; each packet is checked
    /// against `max_packet`.
    async fn collect(&mut self, len: usize, max_packet: usize) -> Vec<u8> {
        let mut got = Vec::new();
        while got.len() < len {
            let chunk = self.expect_data().await;
            assert!(chunk.len() <= max_packet, "{} > {max_packet}", chunk.len());
            got.extend_from_slice(&chunk);
        }
        got
    }
}

/// A client and the peer on the two ends of a pipe of `pipe` bytes; the
/// peer has done nothing yet.
fn pair(pipe: usize) -> (DuplexStream, Peer) {
    let (ours, theirs) = tokio::io::duplex(pipe);
    let peer = Peer {
        server: Server::new(ServerLists::default()),
        io: theirs,
        queue: VecDeque::new(),
        client_channel: 0,
        window: 0,
        adjusts: Vec::new(),
    };
    (ours, peer)
}

async fn connect(stream: DuplexStream, config: Config) -> Client<DuplexStream> {
    let mut accept = |_: &[u8], _: &str| Ok(());
    Client::connect(stream, config, &mut accept).await.unwrap()
}

/// A logged-in client with its `sftp` channel open, and the peer; the
/// server grants `window` and `max_packet`.
async fn session(pipe: usize, config: Config, window: u32, max_packet: u32) -> (Channel, Peer) {
    let (stream, mut peer) = pair(pipe);
    let client = tokio::spawn(async move {
        let mut ssh = connect(stream, config).await;
        assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
        ssh.open_subsystem("sftp").await.unwrap()
    });
    peer.handshake().await;
    peer.accept_service().await;
    assert_eq!(peer.auth_request().await.0, "none");
    peer.send(&[USERAUTH_SUCCESS]).await;
    peer.open_channel(window, max_packet).await;
    (client.await.unwrap(), peer)
}

/// Reads until the reader ends; the data, whether EOF was seen, and the
/// end (`Ok`: closed in good order).
async fn drain(channel: &mut Channel) -> (Vec<u8>, bool, Result<(), ClientError>) {
    let mut data = Vec::new();
    let mut eof = false;
    loop {
        match channel.reader.recv().await {
            Ok(Some(Incoming::Data(chunk))) => data.extend_from_slice(&chunk),
            Ok(Some(Incoming::Eof)) => eof = true,
            Ok(Some(_)) => {}
            Ok(None) => return (data, eof, Ok(())),
            Err(e) => return (data, eof, Err(e)),
        }
    }
}

// spec: none
// RFC 4254, 5.2: data is sent only while the server's window allows, in
// packets of at most its maximum. The rows are tested in channel_flow.rs;
// this is the whole stack over a pipe.
#[tokio::test(start_paused = true)]
async fn sending_stops_at_the_servers_window_and_goes_on_when_it_grows() {
    within(async {
        let (channel, mut peer) = session(1 << 16, Config::new("u"), 1000, 400).await;
        let data = pattern(3000, 1);
        let writer = channel.writer.clone();
        let sent = Bytes::from(data.clone());
        let send = tokio::spawn(async move { writer.send(sent).await });

        // Exactly the window arrives, in packets of at most the server's
        // maximum, and then nothing.
        let mut got = peer.collect(1000, 400).await;
        assert_eq!(got.len(), 1000);
        assert_eq!(peer.recv_soon().await, None);
        // 500 more bytes of window: exactly 500 more bytes of data.
        peer.adjust(500).await;
        got.extend(peer.collect(500, 400).await);
        assert_eq!(got.len(), 1500);
        assert_eq!(peer.recv_soon().await, None);
        // Two adjustments add up.
        peer.adjust(700).await;
        peer.adjust(800).await;
        got.extend(peer.collect(1500, 400).await);
        assert_eq!(got, data);
        send.await.unwrap().unwrap();
        assert_eq!(peer.recv_soon().await, None);
    })
    .await;
}

// spec: none
// fsfast-ssh's own design (client module docs, "Back-pressure"): a caller
// is held back by a closed window through a bounded queue.
#[tokio::test(start_paused = true)]
async fn a_closed_window_holds_the_caller_back() {
    within(async {
        let (channel, mut peer) = session(1 << 16, Config::new("u"), 1000, 400).await;
        const CHUNKS: usize = 200;
        let done = Arc::new(AtomicUsize::new(0));
        let counter = done.clone();
        let writer = channel.writer.clone();
        let send = tokio::spawn(async move {
            for i in 0..CHUNKS {
                writer
                    .send(Bytes::from(pattern(1024, i as u64)))
                    .await
                    .unwrap();
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        let mut got = peer.collect(1000, 400).await;
        assert_eq!(peer.recv_soon().await, None);
        // The queue between the caller and the connection is bounded: the
        // caller is held, it is not buffered without end.
        let held = done.load(Ordering::SeqCst);
        assert!(held < CHUNKS, "all {held} sends were taken");
        assert!(
            held <= fsfast_ssh::client::SEND_QUEUE_LEN + 2,
            "{held} sends were taken with a closed window"
        );
        tokio::time::sleep(QUIET).await;
        assert_eq!(done.load(Ordering::SeqCst), held);

        peer.adjust(u32::MAX - 1000).await;
        got.extend(peer.collect(CHUNKS * 1024 - 1000, 400).await);
        send.await.unwrap();
        let want: Vec<u8> = (0..CHUNKS).flat_map(|i| pattern(1024, i as u64)).collect();
        assert_eq!(sha256(&got), sha256(&want));
    })
    .await;
}

// spec: none
// fsfast-ssh's own design (client module docs, "Back-pressure"): what the
// client buffers for a peer that does not read is bounded.
#[tokio::test(start_paused = true)]
async fn a_peer_that_stops_reading_holds_the_caller_back() {
    within(async {
        // A pipe of 4 KiB: the socket is full at once.
        let (channel, mut peer) = session(4096, Config::new("u"), u32::MAX, 32_768).await;
        const CHUNKS: usize = 400;
        const CHUNK: usize = 16 * 1024;
        let done = Arc::new(AtomicUsize::new(0));
        let counter = done.clone();
        let writer = channel.writer.clone();
        let send = tokio::spawn(async move {
            for i in 0..CHUNKS {
                writer
                    .send(Bytes::from(pattern(CHUNK, i as u64)))
                    .await
                    .unwrap();
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        // The peer reads nothing. What the client took is bounded by its
        // output buffer and its queue, whatever the caller offers.
        tokio::time::sleep(QUIET * 2).await;
        let held = done.load(Ordering::SeqCst);
        let bound =
            fsfast_ssh::client::OUTPUT_HIGH_WATER / CHUNK + fsfast_ssh::client::SEND_QUEUE_LEN + 4;
        assert!(
            held <= bound,
            "{held} sends were taken, the bound is {bound}"
        );
        tokio::time::sleep(QUIET).await;
        assert_eq!(done.load(Ordering::SeqCst), held);

        // The peer reads again: everything arrives, in order.
        let got = peer.collect(CHUNKS * CHUNK, 32_768).await;
        send.await.unwrap();
        let want: Vec<u8> = (0..CHUNKS).flat_map(|i| pattern(CHUNK, i as u64)).collect();
        assert_eq!(sha256(&got), sha256(&want));
    })
    .await;
}

// spec: RFC4254:5.2:1
// RFC 4254, 5.2: the other party "must wait for the window to be
// adjusted". fsfast-ssh's own design (client module docs,
// "Back-pressure"): for a reader that does not read, the window is not
// adjusted, and that stops the server: after the queue's limit it can
// send the window it has and no more. (Until the security review's open
// item 3 the socket was not read and TCP stopped the server, at the
// queue's limit; a server that died then was not noticed.)
#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_reading_holds_the_server_back() {
    within(async {
        const QUEUE: usize = 64 * 1024;
        const TOTAL: usize = 4 << 20;
        const PACKET: usize = 16 * 1024;
        let mut config = Config::new("u");
        config.recv_queue_bytes = QUEUE;
        config.channel.initial_window = 1 << 20;
        let (mut channel, mut peer) = session(4096, config, u32::MAX, 32_768).await;
        assert_eq!(peer.window, 1 << 20);

        // The peer sends as fast as the window and the pipe let it, and
        // counts what it could write.
        let written = Arc::new(AtomicUsize::new(0));
        let counter = written.clone();
        let serve = tokio::spawn(async move {
            let mut sent = 0;
            while sent < TOTAL {
                while peer.window < PACKET as u64 {
                    // Only the client's adjustment lets the script go on.
                    peer.expect(CHANNEL_WINDOW_ADJUST).await;
                }
                peer.data(&pattern(PACKET, (sent / PACKET) as u64)).await;
                sent += PACKET;
                counter.store(sent, Ordering::SeqCst);
            }
            peer
        });
        // Nobody reads from the channel: when its queue is over the
        // limit the client stops adjusting the window, and the peer has
        // to stop when it has used up what it had.
        tokio::time::sleep(QUIET * 2).await;
        let held = written.load(Ordering::SeqCst);
        assert!(held < TOTAL);
        // The queue's limit, what one read of the socket adds to it (the
        // adjustment is decided while the read is worked through), and
        // one window.
        const WINDOW: usize = 1 << 20;
        let bound = QUEUE + 64 * 1024 + 2 * PACKET + WINDOW;
        assert!(
            held <= bound,
            "the server wrote {held} bytes, the bound is {bound}"
        );
        // It is the window that stopped it: the client took all of it.
        let peaks = channel.handle.buffer_peaks();
        assert!(peaks.recv_queue_cost >= held, "{peaks:?}, {held} written");
        tokio::time::sleep(QUIET).await;
        assert_eq!(written.load(Ordering::SeqCst), held);

        // The reader reads: everything arrives, in order, and the window
        // was extended as the data was consumed.
        let mut got = Vec::with_capacity(TOTAL);
        while got.len() < TOTAL {
            match channel.reader.recv().await.unwrap() {
                Some(Incoming::Data(chunk)) => got.extend_from_slice(&chunk),
                other => panic!("unexpected {other:?}"),
            }
        }
        let peer = serve.await.unwrap();
        let want: Vec<u8> = (0..TOTAL / PACKET)
            .flat_map(|i| pattern(PACKET, i as u64))
            .collect();
        assert_eq!(sha256(&got), sha256(&want));
        assert!(!peer.adjusts.is_empty());
    })
    .await;
}

// spec: RFC4254:5.3:12
// RFC 4254, 5.3: data sent before SSH_MSG_CHANNEL_CLOSE is delivered; the
// close is answered once and ends both halves.
#[tokio::test(start_paused = true)]
async fn the_server_closing_first_ends_both_halves_in_good_order() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        peer.data(b"last words").await;
        peer.channel_message(CHANNEL_EOF, &[]).await;
        // After EOF the server still takes data: the client may send.
        channel
            .writer
            .send(Bytes::from_static(b"reply"))
            .await
            .unwrap();
        assert_eq!(peer.expect_data().await, b"reply");
        peer.channel_message(CHANNEL_CLOSE, &[]).await;
        // The client answers the close with its own, once.
        let close = peer.expect(CHANNEL_CLOSE).await;
        assert_eq!(u32_at(&close, 1), SERVER_CHANNEL);

        let (data, eof, end) = drain(&mut channel).await;
        assert_eq!(data, b"last words");
        assert!(eof);
        assert_eq!(end, Ok(()));
        // The channel is gone for the writer too.
        channel.handle.closed().await;
        let e = channel
            .writer
            .send(Bytes::from_static(b"too late"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::ChannelClosed);
        // The connection ended with a disconnect of ours, and no second
        // close.
        let mut after = Vec::new();
        while let Some(p) = peer.recv().await {
            after.push(p[0]);
        }
        assert!(!after.contains(&CHANNEL_CLOSE), "{after:?}");
        assert!(!after.contains(&CHANNEL_DATA), "{after:?}");
    })
    .await;
}

// spec: RFC4254:5.3:12
// RFC 4254, 5.3: a close may come without SSH_MSG_CHANNEL_EOF; what came
// before it is still delivered.
#[tokio::test(start_paused = true)]
async fn a_close_without_eof_ends_the_reader_without_an_eof() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        peer.data(b"abrupt").await;
        peer.channel_message(CHANNEL_CLOSE, &[]).await;
        peer.expect(CHANNEL_CLOSE).await;
        let (data, eof, end) = drain(&mut channel).await;
        assert_eq!(data, b"abrupt");
        assert!(!eof);
        assert_eq!(end, Ok(()));
    })
    .await;
}

// spec: none
// RFC 4254, 5.3: after our EOF the other direction stays open (rows tested
// in channel_messages.rs); here through the client's halves.
#[tokio::test(start_paused = true)]
async fn after_our_eof_the_server_can_still_send() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        channel
            .writer
            .send(Bytes::from_static(b"request"))
            .await
            .unwrap();
        channel.writer.eof().await.unwrap();
        // The data comes before the EOF.
        assert_eq!(peer.expect_data().await, b"request");
        let eof = peer.expect(CHANNEL_EOF).await;
        assert_eq!(u32_at(&eof, 1), SERVER_CHANNEL);
        // No data after our EOF.
        let e = channel
            .writer
            .send(Bytes::from_static(b"more"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::Usage);
        assert_eq!(peer.recv_soon().await, None);

        // The other direction is still open.
        peer.data(b"answer").await;
        let mut status = Vec::new();
        put_string(&mut status, b"exit-status");
        status.push(0);
        put_u32(&mut status, 3);
        peer.channel_message(CHANNEL_REQUEST, &status).await;
        peer.channel_message(CHANNEL_EOF, &[]).await;
        peer.channel_message(CHANNEL_CLOSE, &[]).await;
        peer.expect(CHANNEL_CLOSE).await;

        let (data, eof, end) = drain(&mut channel).await;
        assert_eq!(data, b"answer");
        assert!(eof);
        assert_eq!(end, Ok(()));
        assert_eq!(channel.handle.exit_status(), Some(3));
    })
    .await;
}

// spec: none
// RFC 4254, 5.3: one SSH_MSG_CHANNEL_CLOSE per side (rows tested in
// channel_messages.rs); here the order EOF, CLOSE of ChannelWriter::close.
#[tokio::test(start_paused = true)]
async fn our_close_is_sent_once_and_what_comes_after_it_is_dropped() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        channel
            .writer
            .send(Bytes::from_static(b"bye"))
            .await
            .unwrap();
        channel.writer.close().await.unwrap();
        assert_eq!(peer.expect_data().await, b"bye");
        // Data, then EOF, then CLOSE: the order of the calls.
        let mut numbers = Vec::new();
        loop {
            let p = peer.recv().await.unwrap();
            numbers.push(p[0]);
            if p[0] == CHANNEL_CLOSE {
                break;
            }
        }
        assert_eq!(numbers, [CHANNEL_EOF, CHANNEL_CLOSE]);
        // The server may still have data on the way; then it closes.
        peer.data(b"crossed on the wire").await;
        peer.channel_message(CHANNEL_CLOSE, &[]).await;
        let (data, _, end) = drain(&mut channel).await;
        assert_eq!(data, b"");
        assert_eq!(end, Ok(()));
        let mut after = Vec::new();
        while let Some(p) = peer.recv().await {
            after.push(p[0]);
        }
        assert!(!after.contains(&CHANNEL_CLOSE), "{after:?}");
    })
    .await;
}

fn keepalive_config(interval: Duration, max: u32) -> Config {
    let mut config = Config::new("u");
    config.keepalive_interval = Some(interval);
    config.keepalive_max = max;
    config
}

// spec: none
// OpenSSH's ServerAliveInterval and ServerAliveCountMax (ssh_config(5)):
// the behaviour `keepalive_interval` promises.
#[tokio::test(start_paused = true)]
async fn unanswered_keepalives_end_the_connection_as_a_timeout() {
    within(async {
        let config = keepalive_config(Duration::from_millis(40), 2);
        let (mut channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;
        // The requests arrive, with a reply wanted, and stay unanswered.
        let mut requests = 0;
        let mut last = None;
        while let Some(p) = peer.recv().await {
            if p[0] == GLOBAL_REQUEST {
                let (name, at) = string_at(&p, 1);
                assert_eq!(name, b"keepalive@openssh.com");
                assert_eq!(p[at], 1);
                requests += 1;
            }
            last = Some(p);
        }
        assert_eq!(requests, 2);
        // The client says why it leaves.
        let last = last.unwrap();
        assert_eq!(last[0], DISCONNECT);

        let (_, _, end) = drain(&mut channel).await;
        let e = end.unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::KeepaliveTimeout);
        let w = channel
            .writer
            .send(Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert_eq!(w.kind(), ClientErrorKind::KeepaliveTimeout);
        assert_eq!(channel.handle.error(), Some(e));
    })
    .await;
}

// spec: none
// OpenSSH's ServerAliveInterval (ssh_config(5)): any reply, also
// SSH_MSG_REQUEST_FAILURE, and any traffic count as life.
//
// On a paused clock (code review 2026-12-22, items B and C): the script's
// own delays cannot be taken for the server's silence.
#[tokio::test(start_paused = true)]
async fn an_answered_keepalive_keeps_the_connection_and_any_reply_counts() {
    let interval = Duration::from_secs(30);
    let config = keepalive_config(interval, 2);
    let (mut channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;
    // Six intervals, each answered with SSH_MSG_REQUEST_FAILURE: a
    // server that does not know the request is alive all the same (two
    // requests without an answer would have ended the connection).
    let started = tokio::time::Instant::now();
    for _ in 0..6 {
        peer.expect(GLOBAL_REQUEST).await;
        peer.send(&[REQUEST_FAILURE]).await;
    }
    assert_eq!(started.elapsed(), interval * 6);
    assert!(!channel.handle.is_closed());
    // Traffic counts as life too: data every third of an interval, for
    // more than one interval and a half, and no request in that time.
    // Everything the client has sent by then is read from the pipe.
    for _ in 0..5 {
        tokio::time::sleep(interval / 3).await;
        peer.data(b"tick").await;
    }
    let mut seen = Vec::new();
    while let Some(p) = peer.recv_soon().await {
        seen.push(p[0]);
    }
    assert!(
        !seen.contains(&GLOBAL_REQUEST),
        "a keepalive request while data arrives: {seen:?}"
    );
    let mut got = 0;
    while got < 20 {
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => got += chunk.len(),
            other => panic!("unexpected {other:?}"),
        }
    }
    // And when the data stops, the requests start again, one interval
    // after the last byte.
    let quiet = tokio::time::Instant::now();
    peer.expect(GLOBAL_REQUEST).await;
    assert!(quiet.elapsed() <= interval, "{:?}", quiet.elapsed());
    assert!(
        quiet.elapsed() >= interval - QUIET * 2,
        "{:?}",
        quiet.elapsed()
    );
    channel.handle.disconnect().await;
    assert_eq!(channel.handle.error(), None);
}

// spec: none
// RFC 4253, 11.1 (rows tested in transport_messages.rs): here the error
// reaches both halves and the handle, with the server's words escaped.
#[tokio::test(start_paused = true)]
async fn a_disconnect_of_the_server_reaches_both_halves_with_its_reason() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        peer.data(b"before").await;
        let mut p = vec![DISCONNECT];
        put_u32(&mut p, 11);
        put_string(&mut p, b"maintenance window");
        put_string(&mut p, b"en");
        peer.send(&p).await;

        // What arrived before the end is still delivered.
        let (data, _, end) = drain(&mut channel).await;
        assert_eq!(data, b"before");
        let e = end.unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::Disconnected);
        assert_eq!(e.reason(), Some(DisconnectReason::BY_APPLICATION));
        assert!(e.message().contains("maintenance window"), "{e}");
        let w = channel
            .writer
            .send(Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert_eq!(w, e);
        assert_eq!(channel.handle.closed().await, Some(e));
        // Nothing is sent after a disconnect was received.
        assert_eq!(peer.recv().await, None);
    })
    .await;
}

// spec: none
// The client's contract: every death is reported to both halves.
#[tokio::test(start_paused = true)]
async fn a_server_that_vanishes_fails_both_halves() {
    within(async {
        let (mut channel, peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        drop(peer);
        let (_, _, end) = drain(&mut channel).await;
        let e = end.unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::ConnectionClosed);
        let w = channel
            .writer
            .send(Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert_eq!(w.kind(), ClientErrorKind::ConnectionClosed);
        assert!(channel.handle.is_closed());
    })
    .await;
}

// spec: none
// The client's contract: dropping the channel ends the connection with
// SSH_MSG_DISCONNECT.
#[tokio::test(start_paused = true)]
async fn dropping_the_channel_disconnects() {
    within(async {
        let (channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        drop(channel);
        // The server is told, and the pipe closes.
        let mut numbers = Vec::new();
        while let Some(p) = peer.recv().await {
            numbers.push(p[0]);
        }
        assert_eq!(numbers.last(), Some(&DISCONNECT), "{numbers:?}");
    })
    .await;
}

// spec: RFC4250:4.1.2:9 RFC4250:4.1.2:10 RFC4250:4.1.2:11 RFC4250:4.8:1 RFC4252:5:1 RFC4251:9.4.1:2 RFC4251:7:6 RFC4250:4.1.1:6
// RFC 4252, 5 and 8: the request's head, the messages 50, 51, 52 and 60;
// RFC 4251, 9.4.1: a request to change the password is not answered.
#[tokio::test(start_paused = true)]
async fn a_password_change_request_is_reported_and_not_answered() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            let first = ssh.authenticate_password(b"expired").await.unwrap();
            let second = ssh.authenticate_password(b"other").await.unwrap();
            (first, second)
        });
        peer.handshake().await;
        peer.accept_service().await;
        assert_eq!(peer.auth_request().await.0, "none");
        peer.auth_failure("password").await;
        let (method, rest) = peer.auth_request().await;
        assert_eq!(method, "password");
        // FALSE, then the password.
        assert_eq!(rest[0], 0);
        assert_eq!(string_at(&rest, 1).0, b"expired");
        let mut p = vec![USERAUTH_PASSWD_CHANGEREQ];
        put_string(&mut p, b"Your password has expired.");
        put_string(&mut p, b"en");
        peer.send(&p).await;
        // The client sends no new password (it has none): the next thing
        // it sends is the next attempt, with FALSE again.
        let (method, rest) = peer.auth_request().await;
        assert_eq!(method, "password");
        assert_eq!(rest[0], 0);
        assert_eq!(string_at(&rest, 1).0, b"other");
        peer.send(&[USERAUTH_SUCCESS]).await;

        let (first, second) = client.await.unwrap();
        assert_eq!(
            first,
            AuthOutcome::PasswordChangeRequested {
                prompt: b"Your password has expired.".to_vec()
            }
        );
        assert_eq!(second, AuthOutcome::Success);
    })
    .await;
}

// spec: RFC4252:11:1 RFC4251:9.4.1:3 RFC4251:9.4.5:1
// RFC 4252, 11: authentication runs over a transport "which has already
// authenticated the server machine": no service request after a refused
// host key.
#[tokio::test(start_paused = true)]
async fn a_rejected_host_key_stops_before_anything_is_authenticated() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut reject = |_: &[u8], algorithm: &str| {
                assert_eq!(algorithm, "ssh-ed25519");
                Err("unknown host".to_owned())
            };
            Client::connect(stream, Config::new("u"), &mut reject)
                .await
                .map(|_| ())
        });
        peer.handshake().await;
        // The client leaves with a disconnect and never asks for a
        // service.
        let mut numbers = Vec::new();
        let mut reason = None;
        while let Some(p) = peer.recv().await {
            if p[0] == DISCONNECT {
                reason = Some(u32_at(&p, 1));
            }
            numbers.push(p[0]);
        }
        assert!(!numbers.contains(&SERVICE_REQUEST), "{numbers:?}");
        // SSH_DISCONNECT_HOST_KEY_NOT_VERIFIABLE.
        assert_eq!(reason, Some(9));
        let e = client.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::HostKeyRejected);
        assert!(e.message().contains("unknown host"), "{e}");
    })
    .await;
}

// spec: none
// The error kind fsfast-sftp maps to a failure that is not retried. It
// comes from the kind of the transport's error (code review 2026-12-22,
// item J), not from the text of its message.
#[tokio::test(start_paused = true)]
async fn no_common_algorithm_is_an_error_kind_of_its_own() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        peer.server.lists.cipher_s2c = "arcfour".into();
        let client = tokio::spawn(async move {
            let mut accept = |_: &[u8], _: &str| Ok(());
            Client::connect(stream, Config::new("u"), &mut accept)
                .await
                .map(|_| ())
        });
        let mut hello = peer.server.identification.clone();
        hello.extend_from_slice(b"\r\n");
        let kexinit = peer.server.lists.payload();
        hello.extend_from_slice(&peer.server.packet(&kexinit));
        peer.io.write_all(&hello).await.unwrap();
        // The client says so to the server and leaves.
        let mut reason = None;
        while let Some(p) = peer.recv().await {
            if p[0] == DISCONNECT {
                reason = Some(u32_at(&p, 1));
            }
        }
        // SSH_DISCONNECT_KEY_EXCHANGE_FAILED.
        assert_eq!(reason, Some(3));
        let e = client.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::NoCommonAlgorithm);
        // Both lists are in the message: that is what a user needs.
        assert!(e.message().contains("arcfour"), "{e}");
        assert!(e.message().contains("aes128-gcm@openssh.com"), "{e}");
    })
    .await;
}

// spec: RFC4253:10:1 RFC4253:10:2 RFC4253:10:3 RFC4253:10:5 RFC4253:10:6 RFC4253:10:9 RFC4253:10:13 RFC4253:7:11 RFC8308:2.4:4 RFC8308:2.4:5 RFC4252:5.3:3 RFC4252:5:11
// RFC 4253, 10 "Service Request": one SSH_MSG_SERVICE_REQUEST for
// ssh-userauth, whose accept is awaited; RFC 4252, 5: ssh-connection is
// named in the authentication request and starts at success.
#[tokio::test(start_paused = true)]
async fn the_service_is_requested_once_and_its_accept_is_awaited() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("someone")).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            ssh.open_subsystem("sftp").await.unwrap()
        });
        // No SSH_MSG_EXT_INFO from this server: the client goes on
        // without it.
        peer.handshake().await;
        // The first message after the key exchange (extension
        // negotiation aside): byte 5, string "ssh-userauth", nothing else.
        let mut first = peer.recv().await.unwrap();
        while first[0] == NEWKEYS || first[0] == EXT_INFO {
            first = peer.recv().await.unwrap();
        }
        let mut want = vec![SERVICE_REQUEST];
        put_string(&mut want, b"ssh-userauth");
        assert_eq!(first, want);
        // Nothing is pipelined behind it: the authentication request
        // waits for the accept.
        assert_eq!(peer.recv_soon().await, None);
        let mut accept = vec![SERVICE_ACCEPT];
        put_string(&mut accept, b"ssh-userauth");
        peer.send(&accept).await;

        // The request names the service to start after authentication.
        let request = peer.recv().await.unwrap();
        assert_eq!(request[0], USERAUTH_REQUEST);
        let (user, at) = string_at(&request, 1);
        assert_eq!(user, b"someone");
        let (service, at) = string_at(&request, at);
        assert_eq!(service, b"ssh-connection");
        assert_eq!(string_at(&request, at).0, b"none");
        peer.send(&[USERAUTH_SUCCESS]).await;

        // The connection protocol starts at once: no second service
        // request, no accept to wait for.
        let next = peer.recv().await.unwrap();
        assert_eq!(next[0], CHANNEL_OPEN);
        peer.queue.push_front(next);
        peer.open_channel(1 << 20, 32_768).await;
        let channel = client.await.unwrap();
        channel.handle.disconnect().await;
        let mut rest = Vec::new();
        while let Some(p) = peer.recv().await {
            rest.push(p[0]);
        }
        assert!(!rest.contains(&SERVICE_REQUEST), "{rest:?}");
    })
    .await;
}

// spec: RFC4253:10:10
// RFC 4253, 10: SSH_MSG_SERVICE_ACCEPT carries the service name; another
// name than the one asked for is not an accept.
#[tokio::test(start_paused = true)]
async fn an_accept_for_another_service_is_a_protocol_error() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            ssh.authenticate_none().await
        });
        peer.handshake().await;
        peer.expect(SERVICE_REQUEST).await;
        let mut accept = vec![SERVICE_ACCEPT];
        put_string(&mut accept, b"ssh-connection");
        peer.send(&accept).await;
        let mut reason = None;
        let mut numbers = Vec::new();
        while let Some(p) = peer.recv().await {
            if p[0] == DISCONNECT {
                reason = Some(u32_at(&p, 1));
            }
            numbers.push(p[0]);
        }
        // SSH_DISCONNECT_PROTOCOL_ERROR, and no authentication request.
        assert_eq!(reason, Some(2), "{numbers:?}");
        assert!(!numbers.contains(&USERAUTH_REQUEST), "{numbers:?}");
        let e = client.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::Protocol);
    })
    .await;
}

// spec: RFC4250:4.3:2 RFC4254:5.1:20 RFC4254:5.1:21
// RFC 4254, 5.1: the description of SSH_MSG_CHANNEL_OPEN_FAILURE may be
// shown, with the precautions of RFC 4251, 9.2.
#[tokio::test(start_paused = true)]
async fn a_refused_channel_reports_the_reason_and_the_filtered_description() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            ssh.open_subsystem("sftp").await.map(|_| ())
        });
        peer.handshake().await;
        peer.accept_service().await;
        peer.auth_request().await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        let open = peer.expect(CHANNEL_OPEN).await;
        let (_, at) = string_at(&open, 1);
        let mut p = vec![CHANNEL_OPEN_FAILURE];
        put_u32(&mut p, u32_at(&open, at));
        // SSH_OPEN_RESOURCE_SHORTAGE.
        put_u32(&mut p, 4);
        put_string(&mut p, b"too many \x1b[31msessions\x07");
        put_string(&mut p, b"en");
        peer.send(&p).await;

        let e = client.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::ChannelOpenRefused);
        // The reason code, and the server's words with their control
        // characters made harmless.
        assert!(e.message().contains("reason 4"), "{e}");
        assert!(e.message().contains("too many "), "{e}");
        assert!(e.message().contains("sessions"), "{e}");
        assert!(!e.message().contains('\x1b'), "{e:?}");
        assert!(!e.message().contains('\x07'), "{e:?}");
        // The client leaves: a connection without its channel is no use.
        let mut last = None;
        while let Some(p) = peer.recv().await {
            last = Some(p[0]);
        }
        assert_eq!(last, Some(DISCONNECT));
    })
    .await;
}

// spec: RFC4254:5.4:11 RFC4254:6.5:9
// RFC 4254, 5.4 allows sending without waiting for the reply; the client
// does not, so that the subsystem's refusal loses nothing.
#[tokio::test(start_paused = true)]
async fn no_data_is_sent_before_the_subsystem_is_accepted() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            let channel = ssh.open_subsystem("sftp").await.unwrap();
            channel
                .writer
                .send(Bytes::from_static(b"first"))
                .await
                .unwrap();
            channel
        });
        peer.handshake().await;
        peer.accept_service().await;
        peer.auth_request().await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        let open = peer.expect(CHANNEL_OPEN).await;
        let (_, at) = string_at(&open, 1);
        peer.client_channel = u32_at(&open, at);
        let mut p = vec![CHANNEL_OPEN_CONFIRMATION];
        put_u32(&mut p, peer.client_channel);
        put_u32(&mut p, SERVER_CHANNEL);
        put_u32(&mut p, 1 << 20);
        put_u32(&mut p, 32_768);
        peer.send(&p).await;
        // The request, with a reply wanted, and then nothing until the
        // reply: the subsystem's first bytes must not be ours to lose.
        let request = peer.recv().await.unwrap();
        assert_eq!(request[0], CHANNEL_REQUEST);
        let (kind, at) = string_at(&request, 5);
        assert_eq!(kind, b"subsystem");
        assert_eq!(request[at], 1);
        assert_eq!(string_at(&request, at + 1).0, b"sftp");
        assert_eq!(peer.recv_soon().await, None);
        peer.channel_message(CHANNEL_SUCCESS, &[]).await;
        assert_eq!(peer.expect_data().await, b"first");
        drop(client.await.unwrap());
    })
    .await;
}

// spec: RFC8308:3.3:6 RFC8308:3.3.1:1
// RFC 8308, 3.3 "no-flow-control": "This extension MUST be sent by both
// parties" to take effect; we never send it.
#[tokio::test(start_paused = true)]
async fn no_flow_control_from_the_server_alone_leaves_the_window_in_force() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            ssh.open_subsystem("sftp").await.unwrap()
        });
        peer.handshake().await;
        // The server prefers to switch flow control off. We never send
        // the extension, so it is not in effect.
        peer.ext_info(b"no-flow-control", b"p").await;
        peer.accept_service().await;
        peer.auth_request().await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        peer.open_channel(1000, 400).await;
        let channel = client.await.unwrap();
        // The client's own window is a real one, not 2^32 - 1.
        assert!(peer.window < u64::from(u32::MAX));

        let data = pattern(2500, 9);
        let writer = channel.writer.clone();
        let sent = Bytes::from(data.clone());
        let send = tokio::spawn(async move { writer.send(sent).await });
        let mut got = peer.collect(1000, 400).await;
        assert_eq!(peer.recv_soon().await, None);
        peer.adjust(1500).await;
        got.extend(peer.collect(1500, 400).await);
        assert_eq!(got, data);
        send.await.unwrap().unwrap();
    })
    .await;
}

/// One `publickey` request with a signature, taken apart: the algorithm
/// name, and whether the signature verifies over the data RFC 4252,
/// section 7, says is signed (the session identifier is the exchange
/// hash the scripted server computed).
fn signed_request(payload_rest: &[u8], user: &str, session_id: &[u8]) -> (String, bool) {
    assert_eq!(payload_rest[0], 1, "a signature is present");
    let (algorithm, at) = string_at(payload_rest, 1);
    let (blob, at) = string_at(payload_rest, at);
    let (signature, end) = string_at(payload_rest, at);
    assert_eq!(end, payload_rest.len());
    let mut data = Vec::new();
    put_string(&mut data, session_id);
    data.push(USERAUTH_REQUEST);
    put_string(&mut data, user.as_bytes());
    put_string(&mut data, b"ssh-connection");
    put_string(&mut data, b"publickey");
    data.push(1);
    put_string(&mut data, algorithm);
    put_string(&mut data, blob);
    let key = fsfast_ssh::keys::PublicKey::from_blob(blob).unwrap();
    let algorithm = String::from_utf8(algorithm.to_vec()).unwrap();
    let ok = fsfast_ssh::keys::verify::verify(&key, &algorithm, &data, signature).is_ok();
    (algorithm, ok)
}

fn rsa_test_key() -> fsfast_ssh::keys::PrivateKey {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/keys/openssh_rsa_2048");
    fsfast_ssh::keys::PrivateKey::from_bytes(&std::fs::read(path).unwrap(), None).unwrap()
}

// spec: RFC8332:3.3:2 RFC8332:5.2:1
// RFC 8332, 3.3: "If a server does not send [server-sig-algs], and a
// client does not have prior knowledge that the server supports this
// algorithm, clients MAY default to an "ssh-rsa" signature to avoid
// authentication penalties" or "to one of the new algorithms". We default
// to the new one. A server that sends no "server-sig-algs" and rejects
// the RSA key under rsa-sha2-512 (what a server older than the SHA-2
// names does): without `allow_ssh_rsa_sha1` that is the end, one request
// and a failure; with it the key is sent once more, as "ssh-rsa", with a
// signature that verifies, and never before the rsa-sha2 request. Where
// the server listed an rsa-sha2 name, a rejection is final with the
// option too.
#[tokio::test(start_paused = true)]
async fn ssh_rsa_is_sent_only_with_the_option_and_only_after_rsa_sha2_was_rejected() {
    within(async {
        for (allow, sig_algs) in [
            (false, None),
            (true, None),
            (true, Some(&b"rsa-sha2-256,ssh-rsa"[..])),
        ] {
            let (stream, mut peer) = pair(1 << 16);
            let client = tokio::spawn(async move {
                let config = Config {
                    allow_ssh_rsa_sha1: allow,
                    ..Config::new("u")
                };
                let mut ssh = connect(stream, config).await;
                ssh.authenticate_publickey(&rsa_test_key(), &[])
                    .await
                    .unwrap()
            });
            peer.handshake().await;
            if let Some(list) = sig_algs {
                peer.ext_info(b"server-sig-algs", list).await;
            }
            peer.accept_service().await;
            assert_eq!(peer.auth_request().await.0, "none");
            peer.auth_failure("publickey").await;
            let session_id = peer.server.session_id.clone().unwrap();

            let mut algorithms = Vec::new();
            let (method, rest) = peer.auth_request().await;
            assert_eq!(method, "publickey");
            let (algorithm, verifies) = signed_request(&rest, "u", &session_id);
            assert!(verifies, "{algorithm}");
            algorithms.push(algorithm);
            peer.auth_failure("publickey").await;
            // What follows the rejection.
            let outcome = if allow && sig_algs.is_none() {
                let (method, rest) = peer.auth_request().await;
                assert_eq!(method, "publickey");
                let (algorithm, verifies) = signed_request(&rest, "u", &session_id);
                assert!(verifies, "{algorithm}");
                algorithms.push(algorithm);
                peer.send(&[USERAUTH_SUCCESS]).await;
                client.await.unwrap()
            } else {
                let outcome = client.await.unwrap();
                // Nothing more was sent for the key.
                while let Some(p) = peer.recv_soon().await {
                    assert_ne!(p[0], USERAUTH_REQUEST, "{p:?}");
                }
                outcome
            };
            match (allow, sig_algs) {
                (false, _) => {
                    assert_eq!(algorithms, ["rsa-sha2-512"]);
                    assert_eq!(
                        outcome,
                        AuthOutcome::Failure {
                            partial_success: false
                        }
                    );
                }
                (true, None) => {
                    assert_eq!(algorithms, ["rsa-sha2-512", "ssh-rsa"]);
                    assert_eq!(outcome, AuthOutcome::Success);
                }
                (true, Some(_)) => {
                    assert_eq!(algorithms, ["rsa-sha2-256"]);
                    assert_eq!(
                        outcome,
                        AuthOutcome::Failure {
                            partial_success: false
                        }
                    );
                }
            }
        }
    })
    .await;
}

// spec: RFC8332:5.2:1
// The client's one switch reaches the transport: without it our
// SSH_MSG_KEXINIT does not name "ssh-rsa" among the host key algorithms,
// with it the name is the last of the list.
#[tokio::test(start_paused = true)]
async fn the_clients_option_offers_ssh_rsa_host_keys_last() {
    within(async {
        for allow in [false, true] {
            let (stream, mut peer) = pair(1 << 16);
            let client = tokio::spawn(async move {
                let config = Config {
                    allow_ssh_rsa_sha1: allow,
                    ..Config::new("u")
                };
                let mut accept = |_: &[u8], _: &str| Ok(());
                Client::connect(stream, config, &mut accept)
                    .await
                    .map(|_| ())
            });
            let mut hello = peer.server.identification.clone();
            hello.extend_from_slice(b"\r\n");
            peer.io.write_all(&hello).await.unwrap();
            let kexinit = peer.expect(KEXINIT).await;
            // 16 bytes of cookie, then the name-lists; the second is the
            // server host key algorithms.
            let (_, at) = string_at(&kexinit, 17);
            let (host_keys, _) = string_at(&kexinit, at);
            let host_keys: Vec<&str> = std::str::from_utf8(host_keys).unwrap().split(',').collect();
            assert_eq!(host_keys.contains(&"ssh-rsa"), allow, "{host_keys:?}");
            if allow {
                assert_eq!(host_keys.last(), Some(&"ssh-rsa"));
                assert_eq!(host_keys.iter().filter(|n| **n == "ssh-rsa").count(), 1);
            }
            drop(peer);
            assert!(client.await.unwrap().is_err());
        }
    })
    .await;
}

/// Writes `bytes` to the client until it takes no more for [`QUIET`];
/// how many went. A `write` on the pipe takes bytes or waits, so giving
/// up on one loses nothing.
async fn write_until_stuck(io: &mut DuplexStream, bytes: &[u8]) -> usize {
    let mut at = 0;
    while at < bytes.len() {
        match tokio::time::timeout(QUIET, io.write(&bytes[at..])).await {
            Ok(n) => at += n.unwrap(),
            Err(_) => break,
        }
    }
    at
}

/// The largest packet of the client's data in these tests, with room for
/// the packet's own bytes.
const PACKET: usize = 32_768 + 1024;
/// Where the driver stops reading: see `OUTPUT_REPLY_BUDGET`.
const READ_PAUSE: usize = OUTPUT_HIGH_WATER + PACKET + OUTPUT_REPLY_BUDGET;

// spec: none
// Security review 2026-12-22, finding 3: a server that sends messages
// that are answered (here SSH2_MSG_PING, whose answer is as long as the
// message) and does not read the answers made the client's output buffer
// grow without end. The client module's "Back-pressure": the driver
// stops reading while more than OUTPUT_HIGH_WATER, one packet and
// OUTPUT_REPLY_BUDGET wait for the socket, and goes on, with nothing
// lost, when the server reads.
#[tokio::test(start_paused = true)]
async fn answers_that_the_server_does_not_read_stop_the_reading() {
    within(async {
        const PINGS: usize = 400;
        const UPLOAD: usize = 2 << 20;
        let (mut channel, mut peer) = session(4096, Config::new("u"), u32::MAX, 32_768).await;
        // An upload runs at the same time: it has to get through.
        let upload = pattern(UPLOAD, 7);
        let writer = channel.writer.clone();
        let chunks = Bytes::from(upload.clone());
        let send = tokio::spawn(async move {
            for at in (0..UPLOAD).step_by(1 << 16) {
                writer.send(chunks.slice(at..at + (1 << 16))).await?;
            }
            Ok::<_, ClientError>(())
        });

        let mut ping = vec![PING];
        put_string(&mut ping, &pattern(32_000, 3));
        let mut flood = Vec::new();
        for _ in 0..PINGS {
            flood.extend_from_slice(&peer.server.packet(&ping));
        }
        // The server writes and reads nothing.
        let written = write_until_stuck(&mut peer.io, &flood).await;
        assert!(
            written < flood.len(),
            "the client read {written} bytes of messages whose answers nobody reads"
        );
        // The mark, and the answer that crossed it.
        let bound = READ_PAUSE + PACKET;
        let peaks = channel.handle.buffer_peaks();
        assert!(
            peaks.output <= bound,
            "{} bytes wait for the socket; the bound is {bound}",
            peaks.output
        );
        assert!(peaks.output_capacity <= 2 * bound, "{peaks:?}");
        // What was read is what made those answers, one receive buffer and
        // the pipe.
        assert!(written <= bound + 2 * (1 << 16) + 4096, "{written}");
        assert_eq!(channel.handle.error(), None);

        // The server reads: every answer comes, in order, the rest of its
        // messages is taken, and the upload arrives whole.
        let mut at = written;
        let mut pongs = 0;
        let mut data = Vec::with_capacity(UPLOAD);
        let mut buf = vec![0; 1 << 16];
        let short = Duration::from_millis(2);
        while pongs < PINGS || data.len() < UPLOAD {
            if at < flood.len()
                && let Ok(n) = tokio::time::timeout(short, peer.io.write(&flood[at..])).await
            {
                at += n.unwrap();
            }
            let Ok(n) = tokio::time::timeout(short, peer.io.read(&mut buf)).await else {
                continue;
            };
            let n = n.unwrap();
            assert!(n > 0, "the client left: {:?}", channel.handle.error());
            for p in peer.server.read(&buf[..n]) {
                match p[0] {
                    PONG => {
                        assert!(p[1..] == ping[1..], "an answer with other data");
                        pongs += 1;
                    }
                    CHANNEL_DATA => data.extend_from_slice(string_at(&p, 5).0),
                    CHANNEL_WINDOW_ADJUST => {}
                    other => panic!("unexpected message {other}"),
                }
            }
        }
        assert_eq!(at, flood.len());
        assert_eq!(pongs, PINGS);
        assert_eq!(sha256(&data), sha256(&upload));
        send.await.unwrap().unwrap();
        // The connection works as before.
        peer.window = 1 << 20;
        peer.data(b"after").await;
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => assert_eq!(&chunk[..], b"after"),
            other => panic!("unexpected {other:?}"),
        }
        let peaks = channel.handle.buffer_peaks();
        assert!(peaks.output <= bound, "{peaks:?}");
    })
    .await;
}

// spec: none
// Security review 2026-12-22, finding 3, the other side of it: the mark
// that stops the reading must not stop a server that is only slow. Our
// own data fills the output up to OUTPUT_HIGH_WATER and one packet, which
// is below the mark, so an upload to a server that reads and writes a few
// hundred bytes at a time, and asks for answers all along, never stops
// the reading: both directions arrive whole, and the output never came
// near the mark.
#[tokio::test(start_paused = true)]
async fn a_slow_server_that_asks_for_answers_does_not_stop_an_upload() {
    within(async {
        const UPLOAD: usize = 3 << 20;
        const PIECE: usize = 200;
        let (channel, mut peer) = session(1024, Config::new("u"), u32::MAX, 32_768).await;
        let Channel {
            writer,
            mut reader,
            handle,
        } = channel;
        let upload = pattern(UPLOAD, 11);
        let chunks = Bytes::from(upload.clone());
        let send = tokio::spawn(async move {
            for at in (0..UPLOAD).step_by(1 << 16) {
                writer.send(chunks.slice(at..at + (1 << 16))).await?;
            }
            // The writer stays: dropping it would close the channel.
            Ok::<_, ClientError>(writer)
        });
        let (count_tx, mut count_rx) = tokio::sync::watch::channel(0usize);
        let read = tokio::spawn(async move {
            let mut got = Vec::new();
            while let Ok(Some(Incoming::Data(chunk))) = reader.recv().await {
                got.extend_from_slice(&chunk);
                let _ = count_tx.send(got.len());
            }
            got
        });

        let mut ping = vec![PING];
        put_string(&mut ping, &pattern(64, 5));
        let mut data = Vec::with_capacity(UPLOAD);
        let mut small = [0u8; 700];
        let mut reads = 0usize;
        let mut pings = 0usize;
        let mut pongs = 0usize;
        let mut sent = Vec::new();
        peer.window = u64::MAX;
        while data.len() < UPLOAD || pongs < pings {
            let n = peer.io.read(&mut small).await.unwrap();
            assert!(n > 0, "the client left: {:?}", handle.error());
            for p in peer.server.read(&small[..n]) {
                match p[0] {
                    PONG => {
                        assert!(p[1..] == ping[1..]);
                        pongs += 1;
                    }
                    CHANNEL_DATA => data.extend_from_slice(string_at(&p, 5).0),
                    CHANNEL_WINDOW_ADJUST => {}
                    other => panic!("unexpected message {other}"),
                }
            }
            reads += 1;
            if reads.is_multiple_of(16) && data.len() < UPLOAD {
                // Written while the client writes to us: it has to read
                // this although its own bytes do not get out.
                peer.send(&ping).await;
                pings += 1;
                let piece = pattern(PIECE, pings as u64);
                peer.data(&piece).await;
                sent.extend_from_slice(&piece);
            }
            tokio::task::yield_now().await;
        }
        assert!(pings > 100, "{pings}");
        assert_eq!(sha256(&data), sha256(&upload));
        let _writer = send.await.unwrap().unwrap();
        count_rx.wait_for(|n| *n == sent.len()).await.unwrap();
        let peaks = handle.buffer_peaks();
        assert!(
            peaks.output < OUTPUT_HIGH_WATER + 2 * PACKET,
            "the output came to {} bytes, the reading stops at {READ_PAUSE}",
            peaks.output
        );
        assert_eq!(handle.error(), None);
        handle.disconnect().await;
        assert_eq!(sha256(&read.await.unwrap()), sha256(&sent));
    })
    .await;
}

// spec: none
// Security review 2026-12-22, finding 4, in the driver: answers that wait
// for a key exchange which the server does not go on with are limited
// (MAX_HELD_PAYLOAD_BYTES); a server that asks for more of them has
// broken the connection.
#[tokio::test(start_paused = true)]
async fn answers_that_wait_for_a_key_exchange_are_limited() {
    within(async {
        let (channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        channel.handle.rekey();
        peer.expect(KEXINIT).await;
        // No SSH_MSG_KEXINIT of the server: requests that want an answer.
        let mut request = vec![GLOBAL_REQUEST];
        put_string(&mut request, b"no-such-request@example.com");
        request.push(1);
        let mut flood = Vec::new();
        for _ in 0..40_000 {
            flood.extend_from_slice(&peer.server.packet(&request));
        }
        let one = flood.len() / 40_000;
        let mut at = 0;
        while at < flood.len() {
            match peer.io.write(&flood[at..]).await {
                Ok(n) if n > 0 => at += n,
                _ => break,
            }
        }
        let error = channel.handle.closed().await.expect("an error");
        assert_eq!(error.kind(), ClientErrorKind::Protocol, "{error}");
        assert!(error.message().contains("key exchange"), "{error}");
        // The client left at the request whose answer no longer fitted:
        // it took the requests whose answers (a byte each, counted with
        // the packet's overhead) may wait, and no more than its receive
        // buffer and the pipe hold beyond that.
        let answered = MAX_HELD_PAYLOAD_BYTES / (1 + HELD_PAYLOAD_OVERHEAD) + 1;
        let bound = answered * one + RECV_BUFFER_LEN + (1 << 16);
        assert!(
            at <= bound && bound < flood.len(),
            "the client took {at} bytes of requests, the bound is {bound}"
        );
        let peaks = channel.handle.buffer_peaks();
        assert!(peaks.held <= MAX_HELD_PAYLOAD_BYTES, "{peaks:?}");
        assert!(
            peaks.output <= READ_PAUSE + MAX_HELD_PAYLOAD_BYTES,
            "{peaks:?}"
        );
    })
    .await;
}

// spec: none
// Security review 2026-12-22, finding 4: a key exchange has KEX_TIMEOUT
// to complete. The driver's timer wakes it for that. OpenSSH's client has
// no such limit of its own (its ServerAliveInterval ends a silent
// connection, and sshd's LoginGraceTime of 120 s the first key exchange
// of a client that does not log in); the paused clock makes the two
// minutes pass at once.
#[tokio::test(start_paused = true)]
async fn a_key_exchange_the_server_does_not_finish_ends_the_connection() {
    let (channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
    // The server starts a key exchange and says nothing more.
    let kexinit = peer.server.lists.payload();
    peer.send(&kexinit).await;
    peer.expect(KEXINIT).await;
    peer.expect(KEX_ECDH_INIT).await;
    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(KEX_TIMEOUT * 2, channel.handle.closed())
        .await
        .expect("the connection is open after twice the time of a key exchange")
        .expect("an error");
    assert_eq!(error.kind(), ClientErrorKind::KeyExchange, "{error}");
    assert!(error.message().contains("120 s"), "{error}");
    let took = started.elapsed();
    assert!(
        took >= KEX_TIMEOUT - Duration::from_secs(1)
            && took <= KEX_TIMEOUT + Duration::from_secs(1),
        "{took:?}"
    );
    // The server is told why.
    let mut last = None;
    while let Some(p) = peer.recv().await {
        last = Some(p);
    }
    let last = last.unwrap();
    assert_eq!(last[0], DISCONNECT);
    assert_eq!(u32_at(&last, 1), DisconnectReason::KEY_EXCHANGE_FAILED.0);
}

/// `SSH_MSG_CHANNEL_EXTENDED_DATA` (stderr) packets with `data`, `count`
/// times.
fn extended_data(peer: &mut Peer, data: &[u8], count: usize) -> Vec<u8> {
    let mut p = vec![CHANNEL_EXTENDED_DATA];
    put_u32(&mut p, peer.client_channel);
    put_u32(&mut p, 1);
    put_string(&mut p, data);
    let mut out = Vec::new();
    for _ in 0..count {
        out.extend_from_slice(&peer.server.packet(&p));
    }
    out
}

// spec: none
// Security review 2026-12-22, finding 8: the reader's queue counted the
// data bytes of an item only, so extended data without bytes was free
// (neither the queue's limit nor the window saw it) and a byte at a time
// cost a byte for an item of some forty. Now an item without data is not
// queued, and every item costs RECV_ITEM_OVERHEAD on top of its bytes.
//
// Open item 3 of the same review: this cost is what the hard limit of the
// queue counts (`Config::recv_queue_limit`, the queue's own limit and two
// windows). The window alone does not bound the memory of a server that
// sends it a byte at a time, each byte a piece of its own: such a server
// stays within its window (60,000 bytes of 65,535 here) and is stopped
// by the hard limit, where the driver stops reading the socket.
#[tokio::test(start_paused = true)]
async fn small_pieces_of_extended_data_fill_the_readers_queue() {
    within(async {
        const QUEUE: usize = 64 * 1024;
        const WINDOW: usize = 65_535;
        const PIECES: usize = 60_000;
        let mut config = Config::new("u");
        config.recv_queue_bytes = QUEUE;
        config.channel.initial_window = WINDOW as u32;
        let limit = config.recv_queue_limit();
        assert_eq!(limit, QUEUE + 2 * WINDOW);
        let (mut channel, mut peer) = session(4096, config, 1 << 20, 32_768).await;

        // Nothing in them: nothing to queue. The ping tells when the
        // client has seen them all.
        let empty = extended_data(&mut peer, b"", 20_000);
        peer.io.write_all(&empty).await.unwrap();
        let mut ping = vec![PING];
        put_string(&mut ping, b"seen");
        peer.send(&ping).await;
        peer.expect(PONG).await;
        let peaks = channel.handle.buffer_peaks();
        assert_eq!(peaks.recv_queue_items, 0, "empty items were queued");

        // One byte each, and nobody reads them.
        let flood = extended_data(&mut peer, b"e", PIECES);
        let written = write_until_stuck(&mut peer.io, &flood).await;
        assert!(
            written < flood.len(),
            "{PIECES} items wait for the reader of a queue limited to {limit} bytes"
        );
        // The hard limit in items, and what one receive buffer adds
        // (a packet is at least 16 bytes and its tag).
        let items = limit / (RECV_ITEM_OVERHEAD + 1) + 1 + (1 << 16) / 24;
        let peaks = channel.handle.buffer_peaks();
        assert!(
            peaks.recv_queue_items <= items,
            "{peaks:?}; the bound is {items}"
        );
        assert!(
            peaks.recv_queue_cost <= items * (RECV_ITEM_OVERHEAD + 1),
            "{peaks:?}"
        );

        // The reader reads: every piece arrives.
        let rest = flood[written..].to_vec();
        let write = tokio::spawn(async move {
            peer.io.write_all(&rest).await.unwrap();
            peer
        });
        let mut got = 0;
        while got < PIECES {
            match channel.reader.recv().await.unwrap() {
                Some(Incoming::ExtendedData { code: 1, data }) => {
                    assert_eq!(&data[..], b"e");
                    got += 1;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let _peer = write.await.unwrap();
        assert_eq!(channel.handle.error(), None);
    })
    .await;
}

// spec: none
// Security review 2026-12-22, the note on keepalives: while the reader's
// queue was full the driver did not read the socket, so it could not see
// the server's answers to its keepalive requests, and took a server that
// answered every one of them for dead. OpenSSH's ServerAliveInterval
// (ssh_config(5)) counts messages "received from the server". Since open
// item 3 of that review the socket is read while the reader is behind
// (only the window is held back), so the answers are seen and counted.
#[tokio::test(start_paused = true)]
async fn a_reader_that_is_behind_does_not_make_the_server_look_dead() {
    let interval = Duration::from_secs(15);
    let mut config = keepalive_config(interval, 2);
    config.recv_queue_bytes = 1024;
    let (mut channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;
    for i in 0..4 {
        peer.data(&pattern(16_384, i)).await;
    }
    // Twelve intervals with a server that answers whatever is asked.
    let end = tokio::time::Instant::now() + interval * 12;
    let mut asked = 0;
    loop {
        match tokio::time::timeout_at(end, peer.recv()).await {
            Ok(Some(p)) if p[0] == GLOBAL_REQUEST => {
                asked += 1;
                peer.send(&[REQUEST_FAILURE]).await;
            }
            Ok(Some(_)) => {}
            Ok(None) => panic!("the client left: {:?}", channel.handle.error()),
            Err(_) => break,
        }
    }
    // The server was asked all the time, and its answers were seen.
    assert!((11..=12).contains(&asked), "{asked} requests");
    assert_eq!(channel.handle.error(), None);
    assert!(!channel.handle.is_closed());

    // The reader catches up: the data is there.
    let mut got = 0;
    while got < 4 * 16_384 {
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => got += chunk.len(),
            other => panic!("unexpected {other:?}"),
        }
    }
    // And a server that now falls silent is found out as before.
    let mut requests = 0;
    while let Some(p) = peer.recv().await {
        if p[0] == GLOBAL_REQUEST {
            requests += 1;
        }
    }
    assert_eq!(requests, 2);
    let (_, _, end) = drain(&mut channel).await;
    assert_eq!(end.unwrap_err().kind(), ClientErrorKind::KeepaliveTimeout);
}

/// Waits until the client has taken `bytes` of channel data off the
/// socket (they wait for the reader, who is not asked).
async fn taken(channel: &Channel, bytes: usize) {
    // Turns of the scheduler, not time: the clock of these tests stands
    // still while anything can run.
    for _ in 0..100_000 {
        if channel.handle.buffer_peaks().recv_queue_cost >= bytes {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "the client did not take {bytes} bytes off the socket: {:?}",
        channel.handle.buffer_peaks()
    );
}

// spec: none
// Security review 2026-12-22, open item 3. OpenSSH's ServerAliveInterval
// and ServerAliveCountMax (ssh_config(5)) end a connection whose server
// stops answering, whatever the application does with the data: ssh reads
// the socket while a channel's consumer is slow, because the window
// bounds what can arrive. The driver used to stop reading while the
// reader's queue was full, and the keepalive rested with it: a server
// that died then was not noticed until the application read again. Now
// only the window is held back, the socket is read, and the server is
// given up after `keepalive_max` unanswered requests as at any other
// time: `keepalive_interval * (keepalive_max + 1)` after its last byte.
#[tokio::test(start_paused = true)]
async fn a_server_that_dies_while_the_reader_is_behind_is_found_out() {
    let interval = Duration::from_secs(15);
    let mut config = keepalive_config(interval, 3);
    config.recv_queue_bytes = 1024;
    let (channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;
    // More than the reader's queue takes, and nobody reads it.
    for i in 0..4 {
        peer.data(&pattern(16_384, i)).await;
    }
    // The reader's queue is over its limit.
    taken(&channel, 16_384).await;
    // The server says nothing from now on, and reads nothing; its socket
    // stays open.
    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(interval * 20, channel.handle.closed())
        .await
        .expect("a server that answers nothing is still trusted after twenty intervals")
        .expect("an error");
    assert_eq!(error.kind(), ClientErrorKind::KeepaliveTimeout, "{error}");
    let took = started.elapsed();
    assert!(
        took >= interval * 4 - Duration::from_secs(1)
            && took <= interval * 4 + Duration::from_secs(1),
        "{took:?}"
    );
    // Three requests went unanswered; then the client said why it leaves.
    let mut requests = 0;
    let mut last = None;
    while let Some(p) = peer.recv().await {
        if p[0] == GLOBAL_REQUEST {
            requests += 1;
        }
        assert_ne!(p[0], CHANNEL_WINDOW_ADJUST, "the window was held back");
        last = Some(p);
    }
    assert_eq!(requests, 3);
    assert_eq!(last.unwrap()[0], DISCONNECT);
    // The reader gets what had arrived, and then the reason.
    let mut channel = channel;
    let (data, _, end) = drain(&mut channel).await;
    assert_eq!(data.len(), 4 * 16_384);
    assert_eq!(end.unwrap_err().kind(), ClientErrorKind::KeepaliveTimeout);
}

// spec: RFC4254:5.2:1
// RFC 4254, 5.2: "The window size specifies how many bytes the other
// party can send before it must wait for the window to be adjusted."
// Security review 2026-12-22, open item 3: that is what holds a server
// back while the reader is behind. The driver keeps reading the socket
// and withholds the window adjustment; the server uses up what it was
// granted and waits; its answers to the keepalive are seen, for as long
// as the application likes; and when the reader has caught up the window
// is given back and the data goes on.
#[tokio::test(start_paused = true)]
async fn a_live_server_waits_for_the_window_while_the_reader_is_behind() {
    const QUEUE: usize = 64 * 1024;
    const WINDOW: usize = 256 * 1024;
    const PACKET: usize = 16 * 1024;
    let interval = Duration::from_secs(15);
    let mut config = keepalive_config(interval, 3);
    config.recv_queue_bytes = QUEUE;
    config.channel.initial_window = WINDOW as u32;
    let limit = config.recv_queue_limit();
    let (mut channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;
    assert_eq!(peer.window, WINDOW as u64);

    // The server sends all that its window allows: four times the
    // reader's queue. The client takes it off the socket.
    let sending = async {
        for i in 0..WINDOW / PACKET {
            peer.data(&pattern(PACKET, i as u64)).await;
        }
        taken(&channel, WINDOW).await;
    };
    tokio::time::timeout(interval, sending)
        .await
        .expect("the client does not read what the window allows");
    assert_eq!(peer.window, 0);

    // Fifty minutes in which the application does not read (not an hour:
    // that is when the keys are replaced, which this script does not
    // play): the server answers each keepalive request, is not given
    // more window, and stays.
    let end = tokio::time::Instant::now() + Duration::from_secs(3000);
    let mut requests = 0;
    loop {
        match tokio::time::timeout_at(end, peer.recv()).await {
            Ok(Some(p)) if p[0] == GLOBAL_REQUEST => {
                requests += 1;
                peer.send(&[REQUEST_FAILURE]).await;
            }
            Ok(Some(p)) => assert_ne!(p[0], CHANNEL_WINDOW_ADJUST, "the reader is behind"),
            Ok(None) => panic!("the client left: {:?}", channel.handle.error()),
            Err(_) => break,
        }
    }
    assert_eq!(channel.handle.error(), None);
    assert!(!channel.handle.is_closed());
    // One request for each interval of silence: the answers were seen
    // (unanswered, the fourth would have ended the connection).
    assert!((195..=200).contains(&requests), "{requests} requests");
    // What waits for the reader is what the window allowed, well below
    // the limit of the queue.
    let peaks = channel.handle.buffer_peaks();
    assert!(peaks.recv_queue_cost >= WINDOW, "{peaks:?}");
    assert!(
        peaks.recv_queue_cost <= WINDOW + peaks.recv_queue_items * RECV_ITEM_OVERHEAD,
        "{peaks:?}"
    );
    assert!(
        peaks.recv_queue_cost <= limit,
        "{peaks:?}; the limit is {limit}"
    );

    // The reader catches up: the data is there, in order.
    let mut got = Vec::with_capacity(WINDOW);
    while got.len() < WINDOW {
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => got.extend_from_slice(&chunk),
            other => panic!("unexpected {other:?}"),
        }
    }
    let want: Vec<u8> = (0..WINDOW / PACKET)
        .flat_map(|i| pattern(PACKET, i as u64))
        .collect();
    assert_eq!(sha256(&got), sha256(&want));
    // And the window is given back, all of it in one message.
    let adjust = peer.expect(CHANNEL_WINDOW_ADJUST).await;
    assert_eq!(u32_at(&adjust, 5), WINDOW as u32);
    assert_eq!(peer.window, WINDOW as u64);
    // The server goes on.
    for i in 0..4 {
        peer.data(&pattern(PACKET, 100 + i)).await;
    }
    let mut more = 0;
    while more < 4 * PACKET {
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => more += chunk.len(),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(channel.handle.error(), None);
}

// spec: RFC4254:5.2:13
// RFC 4254, 5.2: "Both parties MAY ignore all extra data sent after the
// allowed window is empty." We end the connection instead (dropping bytes
// would corrupt the subsystem's stream). Security review 2026-12-22, open
// item 3: this is what bounds the reader's queue now that the socket is
// read while the reader is behind. A server that sends more than it was
// granted is cut off at the first byte too many, and what the client
// held for the reader never passed `Config::recv_queue_limit`.
#[tokio::test(start_paused = true)]
async fn a_server_that_overruns_its_window_while_the_reader_is_behind_is_cut_off() {
    within(async {
        const QUEUE: usize = 64 * 1024;
        const WINDOW: usize = 256 * 1024;
        const PACKET: usize = 16 * 1024;
        let mut config = Config::new("u");
        config.recv_queue_bytes = QUEUE;
        config.channel.initial_window = WINDOW as u32;
        let limit = config.recv_queue_limit();
        assert_eq!(limit, QUEUE + 2 * WINDOW);
        let (mut channel, mut peer) = session(1 << 16, config, 1 << 20, 32_768).await;

        // All that the window allows, and then as much again, which it
        // does not: nobody reads, and no adjustment was sent.
        let flood = tokio::spawn(async move {
            for i in 0..2 * (WINDOW / PACKET) {
                let mut rest = Vec::new();
                put_string(&mut rest, &pattern(PACKET, i as u64));
                let mut p = vec![CHANNEL_DATA];
                put_u32(&mut p, peer.client_channel);
                p.extend_from_slice(&rest);
                let packet = peer.server.packet(&p);
                if peer.io.write_all(&packet).await.is_err() {
                    break;
                }
            }
            // What the client said before it left.
            let mut last = None;
            let mut adjusts = 0;
            while let Some(p) = peer.recv().await {
                if p[0] == CHANNEL_WINDOW_ADJUST {
                    adjusts += 1;
                }
                last = Some(p);
            }
            (last, adjusts)
        });
        let error = channel.handle.closed().await.expect("an error");
        assert_eq!(error.kind(), ClientErrorKind::Protocol, "{error}");
        assert!(error.message().contains("beyond the window"), "{error}");
        let (last, adjusts) = flood.await.unwrap();
        assert_eq!(adjusts, 0, "the window was held back");
        let last = last.unwrap();
        assert_eq!(last[0], DISCONNECT);
        assert_eq!(u32_at(&last, 1), DisconnectReason::PROTOCOL_ERROR.0);

        // Exactly the window was taken, and the queue stayed in its limit.
        let peaks = channel.handle.buffer_peaks();
        assert!(
            peaks.recv_queue_cost <= limit,
            "{peaks:?}; the limit is {limit}"
        );
        let (data, _, end) = drain(&mut channel).await;
        assert_eq!(data.len(), WINDOW);
        assert_eq!(end.unwrap_err().kind(), ClientErrorKind::Protocol);
    })
    .await;
}

// spec: none
// Security review 2026-12-22, open item 3, what is left of the gap: the
// socket is not read only while the reader's queue is at its hard limit
// (`Config::recv_queue_limit`), which a server that keeps to its window
// reaches only with pieces of less than RECV_ITEM_OVERHEAD bytes on
// average. For that time the driver cannot tell a live server from a
// dead one, so the keepalive rests (no request is sent, none is counted)
// and starts again when the reader has taken the queue down: a server
// that is silent then is found out as at any other time.
#[tokio::test(start_paused = true)]
async fn a_queue_at_its_hard_limit_rests_the_keepalive_until_the_reader_reads() {
    const WINDOW: usize = 65_535;
    const PIECES: usize = 20_000;
    let interval = Duration::from_secs(15);
    let mut config = keepalive_config(interval, 2);
    config.recv_queue_bytes = 1024;
    config.channel.initial_window = WINDOW as u32;
    let limit = config.recv_queue_limit();
    let (mut channel, mut peer) = session(4096, config, 1 << 20, 32_768).await;
    // A third of the window, a byte at a time: 129 bytes of cost
    // each, twenty times the hard limit in all.
    assert!(PIECES < WINDOW / 2 && PIECES * (RECV_ITEM_OVERHEAD + 1) > 2 * limit);
    let flood = extended_data(&mut peer, b"e", PIECES);
    let written = write_until_stuck(&mut peer.io, &flood).await;
    assert!(
        written < flood.len(),
        "the hard limit did not stop the reading"
    );
    let peaks = channel.handle.buffer_peaks();
    assert!(peaks.recv_queue_cost > limit, "{peaks:?}");
    // What one receive buffer can add after the limit is passed.
    let bound = limit + ((1 << 16) / 24) * (RECV_ITEM_OVERHEAD + 1);
    assert!(
        peaks.recv_queue_cost <= bound,
        "{peaks:?}; the bound is {bound}"
    );

    // Twelve intervals: nothing is asked, nobody is given up.
    let end = tokio::time::Instant::now() + interval * 12;
    loop {
        match tokio::time::timeout_at(end, peer.recv()).await {
            Ok(Some(p)) => assert_ne!(p[0], GLOBAL_REQUEST, "a keepalive while not reading"),
            Ok(None) => panic!("the client left: {:?}", channel.handle.error()),
            Err(_) => break,
        }
    }
    assert_eq!(channel.handle.error(), None);

    // The reader reads what is there; the server sends the rest and
    // then nothing more, and answers nothing.
    let rest = flood[written..].to_vec();
    let write = tokio::spawn(async move {
        peer.io.write_all(&rest).await.unwrap();
        peer
    });
    let mut got = 0;
    let end = loop {
        match channel.reader.recv().await {
            Ok(Some(Incoming::ExtendedData { data, .. })) => got += data.len(),
            Ok(other) => panic!("unexpected {other:?}"),
            Err(e) => break e,
        }
    };
    assert_eq!(got, PIECES);
    assert_eq!(end.kind(), ClientErrorKind::KeepaliveTimeout);
    let mut peer = write.await.unwrap();
    let mut requests = 0;
    while let Some(p) = peer.recv().await {
        if p[0] == GLOBAL_REQUEST {
            requests += 1;
        }
    }
    assert_eq!(requests, 2);
}

/// Runs the scheduler until `done` says so; the clock is not needed.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..100_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{what} did not happen");
}

fn disconnect_message(reason: u32, text: &[u8]) -> Vec<u8> {
    let mut p = vec![DISCONNECT];
    put_u32(&mut p, reason);
    put_string(&mut p, text);
    put_string(&mut p, b"");
    p
}

// spec: none
// Code review 2026-12-22, item A. A server that sends SSH_MSG_DISCONNECT
// and closes its socket makes the client's next write fail (EPIPE on a
// real socket, BrokenPipe here) while the message is still unread. The
// driver wrote before it read and reported the write's error; OpenSSH's
// client reports the server's reason ("Received disconnect from ...").
// The script makes the write fail first: an upload fills the output, and
// the peer sends its message and goes in one step.
#[tokio::test(start_paused = true)]
async fn a_disconnect_before_a_failed_write_is_what_an_upload_reports() {
    within(async {
        let (mut channel, mut peer) = session(4096, Config::new("u"), u32::MAX, 32_768).await;
        let writer = channel.writer.clone();
        let upload = tokio::spawn(async move {
            loop {
                if let Err(e) = writer.send(Bytes::from(pattern(1 << 16, 5))).await {
                    return e;
                }
            }
        });
        // The peer does not read: the client has bytes it cannot write.
        until("an output that waits for the socket", || {
            channel.handle.buffer_peaks().output >= OUTPUT_HIGH_WATER
        })
        .await;
        peer.send(&disconnect_message(2, b"disk quota exceeded"))
            .await;
        drop(peer);

        let error = channel.handle.closed().await.expect("an error");
        assert_eq!(error.kind(), ClientErrorKind::Disconnected, "{error}");
        assert_eq!(error.reason(), Some(DisconnectReason::PROTOCOL_ERROR));
        assert!(error.message().contains("disk quota exceeded"), "{error}");
        assert_eq!(upload.await.unwrap(), error);
        let (_, _, end) = drain(&mut channel).await;
        assert_eq!(end, Err(error));
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item A, the write error without a message of
// the server: it is still the error (nothing better arrived), and what
// the server sent before it went is still delivered.
#[tokio::test(start_paused = true)]
async fn a_failed_write_without_a_disconnect_stays_the_sockets_error() {
    within(async {
        let (mut channel, mut peer) = session(4096, Config::new("u"), u32::MAX, 32_768).await;
        let writer = channel.writer.clone();
        let upload = tokio::spawn(async move {
            loop {
                if let Err(e) = writer.send(Bytes::from(pattern(1 << 16, 5))).await {
                    return e;
                }
            }
        });
        until("an output that waits for the socket", || {
            channel.handle.buffer_peaks().output >= OUTPUT_HIGH_WATER
        })
        .await;
        peer.data(b"last status").await;
        drop(peer);

        let error = channel.handle.closed().await.expect("an error");
        assert!(
            matches!(
                error.kind(),
                ClientErrorKind::Io | ClientErrorKind::ConnectionClosed
            ),
            "{error:?}"
        );
        assert_eq!(upload.await.unwrap(), error);
        let (data, _, end) = drain(&mut channel).await;
        assert_eq!(data, b"last status");
        assert_eq!(end, Err(error));
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item A, during authentication. OpenSSH's sshd
// answers the attempt over MaxAuthTries with SSH_MSG_USERAUTH_FAILURE and
// SSH_MSG_DISCONNECT ("Too many authentication failures") and closes. The
// failure is the outcome of that attempt; the next attempt cannot be
// written, and has to say what the server said, not "broken pipe".
#[tokio::test(start_paused = true)]
async fn a_disconnect_behind_an_authentication_failure_is_what_the_next_attempt_reports() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            let first = ssh.authenticate_password(b"one").await;
            let second = ssh.authenticate_password(b"two").await;
            (first, second)
        });
        peer.handshake().await;
        peer.accept_service().await;
        assert_eq!(peer.auth_request().await.0, "none");
        peer.auth_failure("password").await;
        assert_eq!(peer.auth_request().await.0, "password");
        // Both messages in one write, and the socket is closed.
        let mut failure = vec![USERAUTH_FAILURE];
        put_string(&mut failure, b"password");
        failure.push(0);
        let mut bytes = peer.server.packet(&failure);
        let disconnect = disconnect_message(2, b"Too many authentication failures");
        bytes.extend_from_slice(&peer.server.packet(&disconnect));
        peer.io.write_all(&bytes).await.unwrap();
        drop(peer);

        let (first, second) = client.await.unwrap();
        assert_eq!(
            first.unwrap(),
            AuthOutcome::Failure {
                partial_success: false
            }
        );
        let error = second.unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::Disconnected, "{error:?}");
        assert_eq!(error.reason(), Some(DisconnectReason::PROTOCOL_ERROR));
        assert!(
            error.message().contains("Too many authentication failures"),
            "{error}"
        );
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item D. `Config::keepalive_max` above the 64
// requests the channel counts (`channel::MAX_PENDING_KEEPALIVES`) ended
// the connection with the channel's refusal of a 65th request, as a
// usage error. It counts as 64 now (documented on the field): the server
// is given up as a keepalive timeout, after 64 unanswered requests.
#[tokio::test(start_paused = true)]
async fn a_keepalive_count_above_what_the_channel_counts_ends_as_a_timeout() {
    let interval = Duration::from_secs(15);
    let (mut channel, mut peer) =
        session(1 << 16, keepalive_config(interval, 100), 1 << 20, 32_768).await;
    let started = tokio::time::Instant::now();
    let mut requests = 0u32;
    while let Some(p) = peer.recv().await {
        if p[0] == GLOBAL_REQUEST {
            requests += 1;
        }
    }
    assert_eq!(requests, fsfast_ssh::channel::MAX_PENDING_KEEPALIVES);
    let (_, _, end) = drain(&mut channel).await;
    let error = end.unwrap_err();
    assert_eq!(error.kind(), ClientErrorKind::KeepaliveTimeout, "{error}");
    assert!(error.message().contains("64 keepalive requests"), "{error}");
    let took = started.elapsed();
    assert!(
        took >= interval * 65 - Duration::from_secs(1)
            && took <= interval * 65 + Duration::from_secs(1),
        "{took:?}"
    );
}

/// A waker that counts its calls; its reference count tells how many
/// clones of it are kept somewhere.
struct CountedWaker(AtomicUsize);

impl std::task::Wake for CountedWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

// spec: none
// Code review 2026-12-22, item E. `ConnectionHandle::closed` kept a clone
// of the caller's waker for every poll that found the connection alive,
// until the connection ended: a `select!` loop that waits for the end
// next to its work grew that list without bound. A call that is dropped
// leaves nothing behind now.
#[tokio::test(start_paused = true)]
async fn waiting_for_the_end_again_and_again_keeps_no_wakers() {
    within(async {
        let (channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        let counted = Arc::new(CountedWaker(AtomicUsize::new(0)));
        let waker = std::task::Waker::from(counted.clone());
        let mut cx = std::task::Context::from_waker(&waker);
        for _ in 0..1000 {
            // One turn of a `select!` loop: a new future, polled, dropped.
            let closed = std::pin::pin!(channel.handle.closed());
            assert!(closed.poll(&mut cx).is_pending());
        }
        // `counted`, `waker`, and nothing that scales with the polls.
        let kept = Arc::strong_count(&counted);
        assert!(kept <= 3, "{kept} wakers are kept after 1000 polls");
        assert_eq!(counted.0.load(Ordering::SeqCst), 0, "woken without an end");

        // A waiter that stays is still woken at the end.
        let handle = channel.handle;
        let waiting = tokio::spawn(async move { handle.closed().await });
        tokio::task::yield_now().await;
        peer.send(&disconnect_message(11, b"bye")).await;
        let error = waiting.await.unwrap().expect("an error");
        assert_eq!(error.kind(), ClientErrorKind::Disconnected);
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item F. The driver is a spawned task: when its
// runtime is shut down (or it panics) it never reaches the place where it
// says how the connection ended, and the reader and `closed()` waited for
// ever. A guard that is dropped with the task says it now.
#[test]
fn a_driver_that_is_cancelled_ends_the_connection_for_everyone() {
    let first = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (mut channel, _peer) = first.block_on(session(1 << 16, Config::new("u"), 1 << 20, 32_768));
    assert!(!channel.handle.is_closed());
    // The driver's task goes with its runtime.
    drop(first);

    let second = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    second.block_on(async {
        // A hang would be found by the paused clock at once.
        let error = tokio::time::timeout(Duration::from_secs(60), channel.handle.closed())
            .await
            .expect("closed() waits for a driver that is gone")
            .expect("an error");
        assert_eq!(error.kind(), ClientErrorKind::Aborted, "{error}");
        let end = tokio::time::timeout(Duration::from_secs(60), channel.reader.recv())
            .await
            .expect("recv() waits for a driver that is gone");
        assert_eq!(end, Err(error.clone()));
        let sent = channel.writer.send(Bytes::from_static(b"x")).await;
        assert_eq!(sent, Err(error));
    });
}

// spec: none
// Code review 2026-12-22, item G. A server that answers the subsystem
// request with SSH_MSG_CHANNEL_CLOSE (OpenSSH does when the subsystem's
// process cannot be started and exits at once) made `open_subsystem`
// fail with `Closed`, which the documentation reserves for a connection
// that we closed. It is the server's close: `ChannelClosed`.
#[tokio::test(start_paused = true)]
async fn a_close_instead_of_the_subsystem_reply_is_the_servers_close() {
    within(async {
        let (stream, mut peer) = pair(1 << 16);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, Config::new("u")).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            ssh.open_subsystem("sftp").await.map(|_| ())
        });
        peer.handshake().await;
        peer.accept_service().await;
        peer.auth_request().await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        let open = peer.expect(CHANNEL_OPEN).await;
        let (_, at) = string_at(&open, 1);
        peer.client_channel = u32_at(&open, at);
        let mut p = vec![CHANNEL_OPEN_CONFIRMATION];
        put_u32(&mut p, peer.client_channel);
        put_u32(&mut p, SERVER_CHANNEL);
        put_u32(&mut p, 1 << 20);
        put_u32(&mut p, 32_768);
        peer.send(&p).await;
        peer.expect(CHANNEL_REQUEST).await;
        peer.channel_message(CHANNEL_CLOSE, &[]).await;

        let error = client.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::ChannelClosed, "{error}");
        assert!(error.message().contains("sftp"), "{error}");
        // The client closed its side and left in good order.
        let mut numbers = Vec::new();
        while let Some(p) = peer.recv().await {
            numbers.push(p[0]);
        }
        assert_eq!(numbers, [CHANNEL_CLOSE, DISCONNECT]);
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item G. A channel that both sides have closed
// is a good end (RFC 4254, 5.3). A server that sends SSH_MSG_DISCONNECT
// right behind its close, so that both arrive in one read, turned it into
// `Err(Disconnected)`: the driver went on taking events after the close.
#[tokio::test(start_paused = true)]
async fn a_disconnect_behind_the_servers_close_leaves_the_end_a_good_one() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        let mut bytes = Vec::new();
        for (number, rest) in [
            (CHANNEL_DATA, &b"\0\0\0\x04done"[..]),
            (CHANNEL_EOF, &[]),
            (CHANNEL_CLOSE, &[]),
        ] {
            let mut p = vec![number];
            put_u32(&mut p, peer.client_channel);
            p.extend_from_slice(rest);
            bytes.extend_from_slice(&peer.server.packet(&p));
        }
        let disconnect = disconnect_message(11, b"disconnected by user");
        bytes.extend_from_slice(&peer.server.packet(&disconnect));
        peer.io.write_all(&bytes).await.unwrap();

        let (data, eof, end) = drain(&mut channel).await;
        assert_eq!(data, b"done");
        assert!(eof);
        assert_eq!(end, Ok(()));
        assert_eq!(channel.handle.closed().await, None);
        let e = channel
            .writer
            .send(Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::ChannelClosed);
    })
    .await;
}

// spec: none
// Code review 2026-12-22, item I. RFC 4254, 5.1: the "maximum packet
// size" of SSH_MSG_CHANNEL_OPEN is what we take in one data message. The
// channel's default (65,535) was advertised whatever the transport took:
// with `max_packet_length` at its minimum of 35,000 a server that used
// what it was offered was cut off for a packet that is too long. What is
// advertised is now what the transport accepts, and a message that fills
// it arrives.
#[tokio::test(start_paused = true)]
async fn the_advertised_packet_size_is_one_the_transport_accepts() {
    within(async {
        let mut config = Config::new("u");
        config.transport.max_packet_length = 35_000;
        let (stream, mut peer) = pair(1 << 20);
        let client = tokio::spawn(async move {
            let mut ssh = connect(stream, config).await;
            assert_eq!(ssh.authenticate_none().await.unwrap(), AuthOutcome::Success);
            ssh.open_subsystem("sftp").await.unwrap()
        });
        peer.handshake().await;
        peer.accept_service().await;
        peer.auth_request().await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        let open = peer.expect(CHANNEL_OPEN).await;
        let (_, at) = string_at(&open, 1);
        let advertised = u32_at(&open, at + 8) as usize;
        // The payload of a packet of 35,000 bytes: less the padding
        // length and at least four bytes of padding, and the header of
        // the data message.
        assert!(advertised <= 35_000 - 5 - 9, "{advertised} is advertised");
        // And no less than RFC 4254, 5.2, asks of any limit for received
        // packets, "32768 bytes or larger" (the row RFC4254:5.2:14, still
        // `planned`, is about this).
        assert!(advertised >= 32_768, "{advertised} is advertised");
        peer.queue.push_front(open);
        peer.open_channel(1 << 20, 32_768).await;
        let mut channel = client.await.unwrap();

        // The server uses all of it, for both kinds of data.
        let data = pattern(advertised, 9);
        peer.data(&data).await;
        let mut rest = Vec::new();
        put_u32(&mut rest, 1);
        put_string(&mut rest, &data);
        peer.channel_message(CHANNEL_EXTENDED_DATA, &rest).await;
        let mut got = Vec::new();
        let mut stderr = Vec::new();
        while stderr.len() < advertised {
            match channel.reader.recv().await.unwrap() {
                Some(Incoming::Data(chunk)) => got.extend_from_slice(&chunk),
                Some(Incoming::ExtendedData { data, .. }) => stderr.extend_from_slice(&data),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(sha256(&got), sha256(&data));
        assert_eq!(sha256(&stderr), sha256(&data));
        assert_eq!(channel.handle.error(), None);
    })
    .await;
}

// spec: OPENSSH-PROTOCOL:2.1:4 OPENSSH-PROTOCOL:2.1:6
// OpenSSH PROTOCOL, 2.1: "On receiving this message, the peer SHOULD cease
// sending data of the channel", and "the channel does remain open ... and
// more data may still be sent in the other direction". After
// eow@openssh.com the client sends its EOF, refuses further data, puts no
// SSH_MSG_CHANNEL_DATA on the wire and still delivers what the server
// sends.
#[tokio::test]
async fn after_eow_no_more_data_is_sent_and_data_still_arrives() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        channel
            .writer
            .send(Bytes::from_static(b"request"))
            .await
            .unwrap();
        assert_eq!(peer.expect_data().await, b"request");
        let mut eow = Vec::new();
        put_string(&mut eow, b"eow@openssh.com");
        eow.push(0);
        peer.channel_message(CHANNEL_REQUEST, &eow).await;
        let eof = peer.expect(CHANNEL_EOF).await;
        assert_eq!(u32_at(&eof, 1), SERVER_CHANNEL);
        let e = channel
            .writer
            .send(Bytes::from_static(b"more"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::Usage);
        assert_eq!(peer.recv_soon().await, None);

        peer.data(b"reply").await;
        peer.channel_message(CHANNEL_EOF, &[]).await;
        peer.channel_message(CHANNEL_CLOSE, &[]).await;
        peer.expect(CHANNEL_CLOSE).await;
        let (data, eof, end) = drain(&mut channel).await;
        assert_eq!(data, b"reply");
        assert!(eof);
        assert_eq!(end, Ok(()));
    })
    .await;
}

// spec: RFC4250:4.1.1:5 RFC4250:4.1.1:8 RFC4250:4.1.1:9 RFC4250:4.1.1:10 RFC4251:7:5 RFC4251:7:8 RFC4251:7:9 RFC4251:7:10
// RFC 4250, 4.1.1 and RFC 4251, 7: the ranges of message numbers. After
// authentication a late message of the authentication range (50 to 59) is
// ignored; the undefined numbers of the channel range (101 to 127), the
// reserved range (128 to 191) and the local extensions (192 to 255, but
// for the two of OpenSSH) are each answered with SSH_MSG_UNIMPLEMENTED,
// and the channel goes on.
#[tokio::test]
async fn message_numbers_of_every_range_after_authentication() {
    within(async {
        let (mut channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        // A late failure and a late success of the authentication.
        peer.auth_failure("password").await;
        peer.send(&[USERAUTH_SUCCESS]).await;
        assert_eq!(peer.recv_soon().await, None);
        let mut last = None;
        for number in [101u8, 127, 128, 160, 191, 194, 255] {
            peer.send(&[number, 0]).await;
            let answer = peer.expect(3).await;
            let sequence = u32_at(&answer, 1);
            if let Some(last) = last {
                assert_eq!(sequence, last + 1, "message {number}");
            }
            last = Some(sequence);
        }
        peer.data(b"still").await;
        match channel.reader.recv().await {
            Ok(Some(Incoming::Data(data))) => assert_eq!(data, b"still".as_slice()),
            other => panic!("{other:?}"),
        }
    })
    .await;
}

// spec: RFC4254:4:13
// RFC 4254, 4: "For channel requests, replies that relate to the same
// channel MUST also be replied to in the right order." Requests of the
// server with and without "want reply", with a global request between
// them: one reply each, in the order of the requests.
#[tokio::test]
async fn replies_to_requests_come_in_the_order_of_the_requests() {
    within(async {
        let (_channel, mut peer) = session(1 << 16, Config::new("u"), 1 << 20, 32_768).await;
        let request = |name: &[u8], want_reply: u8| {
            let mut p = Vec::new();
            put_string(&mut p, name);
            p.push(want_reply);
            p
        };
        let mut global = vec![GLOBAL_REQUEST];
        global.extend(request(b"one@example.com", 1));
        peer.channel_message(CHANNEL_REQUEST, &request(b"shell", 1))
            .await;
        peer.send(&global).await;
        peer.channel_message(CHANNEL_REQUEST, &request(b"env", 0))
            .await;
        peer.channel_message(CHANNEL_REQUEST, &request(b"signal", 1))
            .await;
        peer.send(&global).await;
        let mut replies = Vec::new();
        while let Some(p) = peer.recv_soon().await {
            replies.push(p[0]);
        }
        // CHANNEL_FAILURE, REQUEST_FAILURE.
        assert_eq!(replies, [100, REQUEST_FAILURE, 100, REQUEST_FAILURE]);
    })
    .await;
}
