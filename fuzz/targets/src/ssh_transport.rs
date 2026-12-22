//! Targets for the transport layer of `fsfast-ssh`: the state machine
//! [`Transport`] with the fuzzer as the server, and the binary packet
//! protocol (`transport::codec`) with fixed keys.
//!
//! `ssh_transport` has two modes, because the key exchange draws its
//! ephemeral key from aws-lc and so no recorded server stream can get past
//! the signature check:
//!
//! * a **raw stream**: the input is what the server sends, byte for byte.
//!   It reaches the identification exchange, `SSH_MSG_KEXINIT`, the
//!   negotiation and the parsers of every method's reply;
//! * a **scripted server**: the target holds a real server side (ECDH and
//!   a host key from `crates/fsfast-ssh/tests/data/keys`, the crate's own
//!   `Sealer`/`Opener` with the server's keys) and the input says what it
//!   does: packets with fuzzer-chosen payloads under the session keys,
//!   garbage, flipped bits, key exchanges in and out of order, and what
//!   the caller of the transport does in between. This reaches everything
//!   after `SSH_MSG_NEWKEYS`.

use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use fsfast_deflate::Level;
use fsfast_deflate::ssh::{SshCompressor, SshDecompressor};
use fsfast_ssh::kex::ecdh::{self, EcdhClient};
use fsfast_ssh::kex::{KeyDeriver, KeyUse, Method, Transcript};
use fsfast_ssh::keys::PrivateKey;
use fsfast_ssh::transport::codec::{
    AEAD_TAG_LEN, HEADER_LEN, MAX_TRAILER_LEN, Opened, Opener, Sealer,
};
use fsfast_ssh::transport::{
    Cipher, Compression, Config, DisconnectReason, Event, MIN_MAX_PACKET_LENGTH, Mac,
    RECV_BUFFER_LEN, Random, Transport, TransportError, TransportErrorKind, TransportResult, msg,
};
use fsfast_ssh::wire::{Reader, put_mpint, put_string};

use crate::alloc::{Budget, check};

// ---------------------------------------------------------------------
// Input helpers
// ---------------------------------------------------------------------

/// Reads the fuzzer's input front to back; a read beyond the end gives
/// what is left.
pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn u8(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }

    /// `uint16` length (big endian) and that many bytes, cut to what is
    /// there.
    pub(crate) fn block(&mut self) -> &'a [u8] {
        let Some((len, rest)) = self.0.split_first_chunk::<2>() else {
            self.0 = &[];
            return &[];
        };
        let len = usize::from(u16::from_be_bytes(*len)).min(rest.len());
        let (block, rest) = rest.split_at(len);
        self.0 = rest;
        block
    }
}

/// `uint16` length and the bytes: the inverse of [`Cursor::block`].
pub(crate) fn put_block(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The sizes of the pieces in which bytes reach the transport.
#[derive(Clone)]
struct Chunker {
    state: u32,
    /// 0: everything at once.
    max: usize,
}

impl Chunker {
    fn new(seed: u16) -> Self {
        let max = match seed & 7 {
            0 => 0,
            1 => 1,
            2 => 3,
            3 => 16,
            4 => 300,
            5 => 1500,
            6 => 9000,
            _ => 70_000,
        };
        Self {
            state: u32::from(seed) | 0x1_0000,
            max,
        }
    }

    /// Another chunking than `seed`'s, for the comparison run.
    fn other(seed: u16) -> Self {
        if seed & 7 == 0 {
            Self::new(seed | 2)
        } else {
            Self::new(seed & !7)
        }
    }

    fn next(&mut self, left: usize) -> usize {
        if self.max == 0 {
            return left;
        }
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        (1 + self.state as usize % self.max).min(left)
    }
}

/// Cookie and padding from a counter: two runs of one input send packets
/// of the same sizes.
struct CountingRandom(u8);

impl Random for CountingRandom {
    fn fill(&mut self, dest: &mut [u8]) -> TransportResult<()> {
        for b in dest {
            self.0 = self.0.wrapping_mul(5).wrapping_add(1);
            *b = self.0;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// The client under test and its invariants
// ---------------------------------------------------------------------

/// An event with its bytes copied.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    PreIdent(Vec<u8>),
    HostKey(Vec<u8>, &'static str),
    KexDone,
    ExtInfo,
    Payload(u32, Vec<u8>),
    Debug(bool, Vec<u8>),
    Unimplemented(u32),
}

fn own(event: Event<'_>) -> Ev {
    match event {
        Event::PreIdentificationLine(line) => Ev::PreIdent(line.to_vec()),
        Event::HostKey { key, algorithm } => Ev::HostKey(key.to_vec(), algorithm),
        Event::KexDone => Ev::KexDone,
        Event::ExtInfo => Ev::ExtInfo,
        Event::Payload { sequence, payload } => Ev::Payload(sequence, payload.to_vec()),
        Event::Debug {
            always_display,
            message,
        } => Ev::Debug(always_display, message.to_vec()),
        Event::Unimplemented { sequence } => Ev::Unimplemented(sequence),
    }
}

/// The smallest packet limit the transport takes: a hostile length is
/// refused soonest, and the fuzzer's inputs (at most 16 KiB by default)
/// stay near it.
const MAX_PACKET_LENGTH: u32 = MIN_MAX_PACKET_LENGTH;
const MAX_INFLATED_PAYLOAD: usize = 64 * 1024;

/// What `Transport::recv_buf` may offer at most: the receive buffer, or
/// the one packet the limit allows with its length field and MAC.
const MAX_RECV_ROOM: usize = {
    let packet = MAX_PACKET_LENGTH as usize + 4 + MAX_TRAILER_LEN;
    if packet > RECV_BUFFER_LEN {
        packet
    } else {
        RECV_BUFFER_LEN
    }
};

fn config(kex: Vec<String>, rekey_packets: Option<u64>) -> Config {
    let mut config = Config {
        software_version: "fuzz_1".to_owned(),
        kex,
        compression: Config::compressed(),
        compression_level: Level::FAST,
        max_packet_length: MAX_PACKET_LENGTH,
        max_inflated_payload: MAX_INFLATED_PAYLOAD,
        ..Config::default()
    };
    if let Some(packets) = rekey_packets {
        config.rekey_packets = packets;
    }
    config
}

struct Client {
    t: Transport,
    now: Instant,
    events: Vec<Ev>,
    /// The final error, once there is one.
    error: Option<TransportError>,
    reject_host_key: bool,
    fed: usize,
    /// Bytes of payloads the caller sent (they may legitimately come out).
    sent_payload_bytes: usize,
    output_bytes: usize,
}

enum Polled {
    Event,
    Idle,
    Dead,
}

impl Client {
    fn new(config: Config, now: Instant, reject_host_key: bool) -> Self {
        let t = Transport::with_random(config, now, Box::new(CountingRandom(7)))
            .expect("the target's configuration is valid");
        let identification = t.client_identification().to_vec();
        assert!(
            t.output().starts_with(&identification)
                && t.output()
                    .get(identification.len()..identification.len() + 2)
                    == Some(b"\r\n"),
            "the output does not start with the identification line"
        );
        Self {
            t,
            now,
            events: Vec::new(),
            error: None,
            reject_host_key,
            fed: 0,
            sent_payload_bytes: 0,
            output_bytes: 0,
        }
    }

    /// Takes what the transport wants sent. Invariant: the transport does
    /// not amplify: what it writes is bounded by what it was fed and what
    /// its caller sent.
    fn take_output(&mut self) -> Vec<u8> {
        let out = self.t.output().to_vec();
        self.t.consume_output(out.len());
        assert!(self.t.output().is_empty());
        self.output_bytes += out.len();
        let bound = 64 * 1024 + 16 * self.fed + 4 * self.sent_payload_bytes;
        assert!(
            self.output_bytes <= bound,
            "the transport wrote {} bytes after {} bytes of input and {} bytes of payloads",
            self.output_bytes,
            self.fed,
            self.sent_payload_bytes
        );
        out
    }

    /// Invariant: buffered input stays bounded by the packet limit.
    fn feed(&mut self, bytes: &[u8]) -> usize {
        let taken = self.t.feed(bytes);
        assert!(taken <= bytes.len());
        self.fed += taken;
        let room = self.t.recv_buf().len();
        assert!(
            room <= MAX_RECV_ROOM,
            "the receive buffer offers {room} bytes; the packet limit is {MAX_PACKET_LENGTH}"
        );
        taken
    }

    fn poll(&mut self) -> Polled {
        if self.error.is_some() {
            return Polled::Dead;
        }
        let event = match self.t.poll_event(self.now) {
            Ok(None) => return Polled::Idle,
            Ok(Some(event)) => own(event),
            Err(e) => {
                assert_ne!(
                    e.kind(),
                    TransportErrorKind::Usage,
                    "poll_event: a usage error is not the server's doing: {e}"
                );
                self.error = Some(e);
                return Polled::Dead;
            }
        };
        if matches!(event, Ev::HostKey(..)) {
            assert!(self.t.is_awaiting_host_key_decision());
            if self.reject_host_key {
                let e = self.t.reject_host_key("the fuzzer does not know this key");
                assert_eq!(e.kind(), TransportErrorKind::HostKeyRejected);
                self.error = Some(e);
            } else if let Err(e) = self.t.accept_host_key() {
                self.error = Some(e);
            }
        }
        if event == Ev::KexDone {
            assert!(self.t.negotiated().is_some() && self.t.session_id().is_some());
        }
        self.events.push(event);
        Polled::Event
    }

    /// A call of the transport's caller: a usage error changes nothing,
    /// every other error is final.
    fn act(&mut self, result: TransportResult<()>) -> bool {
        match result {
            Ok(()) => true,
            Err(e) if e.kind() == TransportErrorKind::Usage && self.error.is_none() => false,
            Err(e) => {
                match &self.error {
                    Some(first) => assert_eq!(&e, first, "a dead transport changed its error"),
                    None => self.error = Some(e),
                }
                false
            }
        }
    }

    /// Invariant: after an error the transport stays dead. Every call
    /// returns the same error and nothing more is written.
    fn check_dead(&mut self) {
        let Some(error) = self.error.clone() else {
            return;
        };
        let pending = self.t.output().len();
        for _ in 0..2 {
            match self.t.poll_event(self.now) {
                Err(e) => assert_eq!(e, error, "a dead transport changed its error"),
                Ok(event) => panic!("a dead transport gave {event:?} after {error}"),
            }
            self.t.feed(&[0x5a; 64]);
        }
        assert_eq!(self.t.send_payload(&[94, 0, 0, 0, 0]), Err(error.clone()));
        assert_eq!(self.t.rekey(), Err(error.clone()));
        assert_eq!(self.t.accept_host_key(), Err(error.clone()));
        assert_eq!(self.t.send_unimplemented(1), Err(error.clone()));
        assert_eq!(
            self.t.disconnect(DisconnectReason::BY_APPLICATION, "again"),
            Err(error.clone())
        );
        assert_eq!(self.t.reject_host_key("again"), error);
        assert!(!self.t.needs_rekey(self.now + Duration::from_secs(1 << 20)));
        assert_eq!(
            self.t.output().len(),
            pending,
            "a dead transport wrote more output"
        );
    }

    /// The accessors hold whatever happened.
    fn check_accessors(&mut self) {
        let _ = self.t.server_identification();
        let _ = self.t.server_sig_algs();
        let _ = self.t.rekey_deadline();
        let _ = self.t.is_holding_payloads();
        let _ = self.t.held_payload_bytes();
        let _ = self.t.is_authenticated();
        let _ = format!("{:?}", self.t);
        let done = self.events.contains(&Ev::KexDone);
        assert_eq!(self.t.negotiated().is_some(), done);
        if done {
            assert!(self.t.session_id().is_some());
        }
    }
}

/// Feeds `bytes` in the chunker's pieces and takes every event; `after`
/// runs after each call of `poll_event` (with whether it gave an event).
/// Invariant: the transport takes bytes or makes progress, never neither.
fn deliver(
    client: &mut Client,
    mut bytes: &[u8],
    chunker: &mut Chunker,
    after: &mut dyn FnMut(&mut Client, bool),
) {
    loop {
        let n = chunker.next(bytes.len());
        let (mut chunk, rest) = bytes.split_at(n);
        bytes = rest;
        loop {
            let taken = client.feed(chunk);
            chunk = &chunk[taken..];
            let mut progressed = false;
            loop {
                match client.poll() {
                    Polled::Event => {
                        progressed = true;
                        after(client, true);
                    }
                    Polled::Idle => {
                        after(client, false);
                        break;
                    }
                    Polled::Dead => {
                        after(client, false);
                        return;
                    }
                }
            }
            if chunk.is_empty() {
                break;
            }
            assert!(
                taken > 0 || progressed,
                "the transport takes no bytes and gives no event"
            );
        }
        if bytes.is_empty() {
            return;
        }
    }
}

// ---------------------------------------------------------------------
// Raw stream
// ---------------------------------------------------------------------

fn all_kex() -> Vec<String> {
    Method::ALL.iter().map(|m| m.name().to_owned()).collect()
}

fn raw_run(
    reject: bool,
    stream: &[u8],
    mut chunker: Chunker,
    now: Instant,
) -> (Vec<Ev>, Option<TransportError>) {
    let mut client = Client::new(config(all_kex(), None), now, reject);
    client.take_output();
    deliver(&mut client, stream, &mut chunker, &mut |client, _| {
        client.take_output();
    });
    client.check_dead();
    client.check_accessors();
    (client.events, client.error)
}

fn raw_stream(mode: u8, seed: u16, stream: &[u8], now: Instant) {
    let reject = mode & 1 != 0;
    let first = raw_run(reject, stream, Chunker::new(seed), now);
    let second = raw_run(reject, stream, Chunker::other(seed), now);
    // Invariant: the result does not depend on how the input is chunked.
    assert_eq!(
        first, second,
        "the chunking of the input changed the result"
    );
}

// ---------------------------------------------------------------------
// Scripted server
// ---------------------------------------------------------------------

macro_rules! test_key {
    ($name:literal) => {
        LazyLock::new(|| {
            PrivateKey::from_bytes(
                include_bytes!(concat!(
                    "../../../crates/fsfast-ssh/tests/data/keys/",
                    $name
                )),
                None,
            )
            .expect("a committed test key")
        })
    };
}

/// Host keys: the one the server has, and another of the same type.
static ED25519: LazyLock<PrivateKey> = test_key!("openssh_ed25519");
static ED25519_OTHER: LazyLock<PrivateKey> = test_key!("openssl_pkcs8_ed25519");
static ECDSA: LazyLock<PrivateKey> = test_key!("openssh_ecdsa_p256");
static ECDSA_OTHER: LazyLock<PrivateKey> = test_key!("pem_ecdsa_p256");
static RSA: LazyLock<PrivateKey> = test_key!("openssh_rsa_2048");
static RSA_OTHER: LazyLock<PrivateKey> = test_key!("pem_rsa_2048");

const SERVER_IDENTIFICATION: &[u8] = b"SSH-2.0-fuzz_server";

/// What the scripted server's reply does wrong.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tamper {
    Honest,
    /// A bit of the signature is flipped.
    Signature,
    /// The signature is another key's.
    OtherSigner,
    /// The server's ephemeral value is all zero.
    ZeroValue,
    /// Honest, with another host key than before.
    OtherHostKey,
}

struct Server {
    // What its KEXINIT says.
    method: Method,
    host_key_algorithm: &'static str,
    host_key: &'static PrivateKey,
    other_host_key: &'static PrivateKey,
    cipher: Cipher,
    mac: Mac,
    compression: Compression,
    strict: bool,
    ext_info: bool,
    /// Answers the client's key exchange messages by itself.
    auto: bool,

    sealer: Sealer,
    opener: Opener,
    send_sequence: u32,
    recv_sequence: u32,
    pending_sealer: Option<Sealer>,
    pending_opener: Option<Opener>,
    compressor: Option<SshCompressor>,
    decompressor: Option<SshDecompressor>,
    /// Compression of the keys in use, per direction.
    compression_out: Compression,
    compression_in: Compression,
    /// A `SSH_MSG_USERAUTH_SUCCESS` went out (or the client was told).
    authenticated_out: bool,
    /// The client took `SSH_MSG_USERAUTH_SUCCESS` (or was told).
    authenticated_in: bool,

    session_id: Option<Vec<u8>>,
    client_identification: Option<Vec<u8>>,
    client_kexinit: Option<Vec<u8>>,
    server_kexinit: Option<Vec<u8>>,
    init: Option<Vec<u8>>,
    inbuf: Vec<u8>,
    /// Bytes for the client.
    out: Vec<u8>,

    /// Payloads sent that the client must hand to its caller, in order.
    expect_events: VecDeque<(u32, Vec<u8>)>,
    /// Payloads the client's caller sent, in order.
    expect_payloads: VecDeque<Vec<u8>>,
    /// The data of the pings sent.
    expect_pongs: VecDeque<Vec<u8>>,
    /// From here on the stream to the client is not what a server with
    /// the session keys sends: what the client makes of it depends on the
    /// keys, which differ from run to run.
    garbage_at: Option<usize>,
    /// A reply went out that must not be believed.
    tampered: bool,
    /// The host key of the last reply that may be believed: the key of
    /// the exchange that the next `KexDone` completes.
    reply_key: Option<Vec<u8>>,
    /// The key the client's caller accepted last (`Event::HostKey`
    /// followed by `accept_host_key`).
    accepted_key: Option<Vec<u8>>,
    /// Bytes went out that are not the server's own packets, or its
    /// identification line did not come first and once: the client may
    /// frame the stream differently than the server meant it.
    raw: bool,
    identified: bool,
    saw_disconnect: bool,
}

impl Server {
    fn new(mode: u8, options: u8) -> Self {
        let (host_key_algorithm, host_key, other_host_key): (_, &LazyLock<PrivateKey>, _) =
            match (options >> 4) & 3 {
                0 => ("ssh-ed25519", &ED25519, &ED25519_OTHER),
                1 => ("ecdsa-sha2-nistp256", &ECDSA, &ECDSA_OTHER),
                2 => ("rsa-sha2-512", &RSA, &RSA_OTHER),
                _ => ("rsa-sha2-256", &RSA, &RSA_OTHER),
            };
        Self {
            method: [
                Method::Curve25519Sha256,
                Method::EcdhSha2Nistp256,
                Method::EcdhSha2Nistp384,
                Method::EcdhSha2Nistp521,
            ][usize::from((options >> 2) & 3)],
            host_key_algorithm,
            host_key,
            other_host_key,
            cipher: Cipher::ALL[usize::from(mode & 7) % Cipher::ALL.len()],
            mac: Mac::ALL[usize::from((mode >> 3) & 3)],
            compression: [
                Compression::None,
                Compression::Zlib,
                Compression::ZlibOpenssh,
                Compression::None,
            ][usize::from(options & 3)],
            strict: mode & 0x20 != 0,
            ext_info: options & 0x40 != 0,
            auto: mode & 0x40 == 0,
            sealer: Sealer::clear(),
            opener: Opener::clear(),
            send_sequence: 0,
            recv_sequence: 0,
            pending_sealer: None,
            pending_opener: None,
            compressor: None,
            decompressor: None,
            compression_out: Compression::None,
            compression_in: Compression::None,
            authenticated_out: false,
            authenticated_in: false,
            session_id: None,
            client_identification: None,
            client_kexinit: None,
            server_kexinit: None,
            init: None,
            inbuf: Vec::new(),
            out: Vec::new(),
            expect_events: VecDeque::new(),
            expect_payloads: VecDeque::new(),
            expect_pongs: VecDeque::new(),
            garbage_at: None,
            tampered: false,
            reply_key: None,
            accepted_key: None,
            raw: false,
            identified: false,
            saw_disconnect: false,
        }
    }

    fn kexinit_payload(&self) -> Vec<u8> {
        let mut kex = self.method.name().to_owned();
        if self.strict {
            kex.push_str(",kex-strict-s-v00@openssh.com");
        }
        if self.ext_info {
            kex.push_str(",ext-info-s");
        }
        let mut out = vec![msg::KEXINIT];
        out.extend_from_slice(&[0x5a; 16]);
        for list in [
            kex.as_str(),
            self.host_key_algorithm,
            self.cipher.name(),
            self.cipher.name(),
            self.mac.name(),
            self.mac.name(),
            self.compression.name(),
            self.compression.name(),
            "",
            "",
        ] {
            put_string(&mut out, list.as_bytes()).expect("a name-list");
        }
        out.extend_from_slice(&[0; 5]);
        out
    }

    /// One packet for `payload` with the keys in force, appended to the
    /// bytes for the client. Returns where it starts.
    fn packet(&mut self, payload: &[u8]) -> Option<usize> {
        if payload.is_empty() {
            return None;
        }
        self.raw |= !self.identified;
        let start = self.out.len();
        self.out.extend_from_slice(&[0; HEADER_LEN]);
        match &mut self.compressor {
            Some(c) => c.compress(payload, &mut self.out).expect("deflate"),
            None => self.out.extend_from_slice(payload),
        }
        let padding = [0x77; 32];
        let padding_len = self.sealer.padding_len(self.out.len() - start - HEADER_LEN);
        self.sealer
            .seal(
                &mut self.out,
                start,
                self.send_sequence,
                &padding[..padding_len],
            )
            .expect("the server's packet seals");
        let sequence = self.send_sequence;
        self.send_sequence = self.send_sequence.wrapping_add(1);
        let number = payload[0];
        if matches!(number, 5 | 6 | 50..=191 | 194..=255) {
            self.expect_events.push_back((sequence, payload.to_vec()));
        }
        if number == msg::PING {
            let mut r = Reader::new(&payload[1..]);
            if let (Ok(data), true) = (r.string(), r.is_empty()) {
                self.expect_pongs.push_back(data.to_vec());
            }
        }
        if number == msg::USERAUTH_SUCCESS {
            // What follows is deflated, if zlib@openssh.com is in use.
            self.authenticate_out();
        }
        Some(start)
    }

    fn authenticate_out(&mut self) {
        self.authenticated_out = true;
        if self.compression_out == Compression::ZlibOpenssh && self.compressor.is_none() {
            self.compressor = Some(SshCompressor::new(Level::FAST));
        }
    }

    fn authenticate_in(&mut self) {
        self.authenticated_in = true;
        if self.compression_in == Compression::ZlibOpenssh && self.decompressor.is_none() {
            self.decompressor = Some(SshDecompressor::new());
        }
    }

    fn send_identification(&mut self) {
        self.raw |= self.identified;
        self.identified = true;
        self.out.extend_from_slice(SERVER_IDENTIFICATION);
        self.out.extend_from_slice(b"\r\n");
    }

    fn send_kexinit(&mut self) {
        let payload = self.kexinit_payload();
        self.packet(&payload);
        self.server_kexinit = Some(payload);
    }

    /// The reply to the client's `SSH_MSG_KEX_ECDH_INIT`, if the exchange
    /// has come that far: K, H, the signature on H, and the keys.
    fn send_reply(&mut self, tamper: Tamper) {
        let (Some(client_id), Some(client_kexinit), Some(server_kexinit)) = (
            &self.client_identification,
            &self.client_kexinit,
            &self.server_kexinit,
        ) else {
            return;
        };
        let Some(init) = self.init.take() else {
            return;
        };
        // The init answers the server's KEXINIT only if the client saw
        // it first; after bytes of another origin (`op::RAW` before the
        // keys) it may belong to another method.
        let mut r = Reader::new(&init[1..]);
        let Ok(q_c) = r.string() else {
            return;
        };
        // ECDH is the same computation on both sides.
        let ours = EcdhClient::new(self.method).expect("an ECDH method");
        let q_s = ours.public_key().to_vec();
        let Ok(k) = ours.finish(q_c) else {
            return;
        };
        let host_key = if tamper == Tamper::OtherHostKey {
            self.other_host_key
        } else {
            self.host_key
        };
        let blob = host_key.public_key().blob().to_vec();
        let transcript = Transcript {
            client_id,
            server_id: SERVER_IDENTIFICATION,
            client_kexinit,
            server_kexinit,
            host_key: &blob,
        };
        let h = ecdh::exchange_hash(self.method, &transcript, q_c, &q_s, &k).expect("H");
        let signer = if tamper == Tamper::OtherSigner {
            self.other_host_key
        } else {
            host_key
        };
        let mut signature = signer
            .sign(self.host_key_algorithm, h.as_bytes())
            .expect("the host key signs");
        if tamper == Tamper::Signature {
            *signature.last_mut().expect("a signature") ^= 1;
        }
        let honest = matches!(tamper, Tamper::Honest | Tamper::OtherHostKey);
        if honest {
            self.reply_key = Some(blob.clone());
            let session_id = self
                .session_id
                .get_or_insert_with(|| h.as_bytes().to_vec())
                .clone();
            let hash = self.method.hash();
            let deriver = KeyDeriver::new(hash, k.encoded(), h.as_bytes());
            let derive = |key_use, len: usize| {
                if len == 0 {
                    Vec::new()
                } else {
                    deriver
                        .derive(key_use, &session_id, len)
                        .expect("a key")
                        .as_bytes()
                        .to_vec()
                }
            };
            let mac = (!self.cipher.is_aead()).then_some(self.mac);
            let mac_key_len = mac.map_or(0, Mac::key_len);
            self.pending_opener = Some(
                Opener::new(
                    self.cipher,
                    mac,
                    &derive(KeyUse::EncryptionClientToServer, self.cipher.key_len()),
                    &derive(KeyUse::IvClientToServer, self.cipher.iv_len()),
                    &derive(KeyUse::IntegrityClientToServer, mac_key_len),
                )
                .expect("the opener"),
            );
            self.pending_sealer = Some(
                Sealer::new(
                    self.cipher,
                    mac,
                    &derive(KeyUse::EncryptionServerToClient, self.cipher.key_len()),
                    &derive(KeyUse::IvServerToClient, self.cipher.iv_len()),
                    &derive(KeyUse::IntegrityServerToClient, mac_key_len),
                )
                .expect("the sealer"),
            );
        } else {
            self.tampered = true;
        }
        let mut reply = vec![31];
        put_string(&mut reply, &blob).expect("K_S");
        if tamper == Tamper::ZeroValue {
            put_string(&mut reply, &vec![0; q_s.len()]).expect("Q_S");
        } else {
            put_string(&mut reply, &q_s).expect("Q_S");
        }
        put_string(&mut reply, &signature).expect("signature");
        self.packet(&reply);
        self.client_kexinit = None;
        self.server_kexinit = None;
    }

    /// `SSH_MSG_NEWKEYS`, after which the keys of a finished exchange (if
    /// there is one) protect what the server sends.
    fn send_newkeys(&mut self) {
        self.packet(&[msg::NEWKEYS]);
        let Some(sealer) = self.pending_sealer.take() else {
            return;
        };
        self.sealer = sealer;
        if self.strict {
            self.send_sequence = 0;
        }
        self.compression_out = self.compression;
        self.compressor = match self.compression {
            Compression::Zlib => Some(SshCompressor::new(Level::FAST)),
            Compression::ZlibOpenssh if self.authenticated_out => {
                Some(SshCompressor::new(Level::FAST))
            }
            _ => None,
        };
    }

    /// The client's `SSH_MSG_NEWKEYS` was read.
    fn switch_in(&mut self) {
        // Invariant: the client sends NEWKEYS only for an exchange whose
        // reply was honest.
        self.opener = self
            .pending_opener
            .take()
            .expect("the client sent SSH_MSG_NEWKEYS without a valid reply to its key exchange");
        if self.strict {
            self.recv_sequence = 0;
        }
        self.compression_in = self.compression;
        self.decompressor = match self.compression {
            Compression::Zlib => Some(SshDecompressor::new()),
            Compression::ZlibOpenssh if self.authenticated_in => Some(SshDecompressor::new()),
            _ => None,
        };
    }

    /// Takes what the client wrote. Invariant: it is the identification
    /// line and then packets that open under the session keys, in the
    /// order and with the content the protocol and the caller ask for.
    fn read(&mut self, bytes: &[u8]) {
        self.inbuf.extend_from_slice(bytes);
        if self.client_identification.is_none() {
            let Some(end) = self.inbuf.iter().position(|b| *b == b'\n') else {
                return;
            };
            assert!(end > 0 && self.inbuf[end - 1] == b'\r');
            self.client_identification = Some(self.inbuf[..end - 1].to_vec());
            self.inbuf.drain(..=end);
        }
        loop {
            let opened = self
                .opener
                .open(&mut self.inbuf, self.recv_sequence, 1 << 20)
                .unwrap_or_else(|e| panic!("the client's packet does not open: {e}"));
            let Opened::Packet { wire_len, payload } = opened else {
                return;
            };
            self.recv_sequence = self.recv_sequence.wrapping_add(1);
            let mut payload = self.inbuf[payload].to_vec();
            self.inbuf.drain(..wire_len);
            if let Some(d) = &mut self.decompressor {
                let mut inflated = Vec::new();
                d.decompress(&payload, &mut inflated, 1 << 20)
                    .unwrap_or_else(|e| panic!("the client's payload does not inflate: {e}"));
                payload = inflated;
            }
            self.on_payload(payload);
        }
    }

    fn on_payload(&mut self, payload: Vec<u8>) {
        assert!(!self.saw_disconnect, "a packet after SSH_MSG_DISCONNECT");
        match payload[0] {
            msg::DISCONNECT => self.saw_disconnect = true,
            msg::IGNORE | msg::UNIMPLEMENTED => {}
            msg::KEXINIT => {
                self.client_kexinit = Some(payload);
                if self.auto && self.server_kexinit.is_none() {
                    self.send_kexinit();
                }
            }
            msg::NEWKEYS => self.switch_in(),
            30 => {
                self.init = Some(payload);
                if self.auto {
                    self.send_reply(Tamper::Honest);
                    self.send_newkeys();
                }
            }
            // Messages of a method the server did not choose (see
            // `send_reply`).
            31..=49 => {}
            msg::PONG => {
                let expected = self.expect_pongs.pop_front();
                let mut r = Reader::new(&payload[1..]);
                assert_eq!(
                    r.string().ok().map(<[u8]>::to_vec),
                    expected,
                    "SSH2_MSG_PONG does not answer the oldest ping"
                );
            }
            5 | 6 | 50..=191 | 194..=255 => {
                assert_eq!(
                    Some(payload),
                    self.expect_payloads.pop_front(),
                    "the client sent a payload its caller did not send next"
                );
            }
            other => panic!("the client sent message {other}"),
        }
    }
}

/// Operations of a script: the low four bits of the first byte.
mod op {
    pub const PAYLOAD: u8 = 0;
    pub const RAW: u8 = 1;
    pub const FLIPPED: u8 = 2;
    pub const CLIENT_PAYLOAD: u8 = 3;
    pub const CLIENT_REKEY: u8 = 4;
    pub const KEXINIT: u8 = 5;
    pub const REPLY: u8 = 6;
    pub const NEWKEYS: u8 = 7;
    pub const CLOCK: u8 = 8;
    pub const CLIENT_IGNORE: u8 = 9;
    pub const CLIENT_AUTHENTICATED: u8 = 10;
    pub const CLIENT_DISCONNECT: u8 = 11;
    pub const CLIENT_UNIMPLEMENTED: u8 = 12;
    pub const IDENTIFICATION: u8 = 13;
    pub const PING: u8 = 14;
}

const MAX_OPS: usize = 256;

struct ScriptResult {
    events: Vec<Ev>,
    error: Option<TransportError>,
    garbage_at: Option<usize>,
}

fn scripted_run(
    mode: u8,
    options: u8,
    limits: u8,
    script: &[u8],
    mut chunker: Chunker,
    start: Instant,
) -> ScriptResult {
    let mut server = Server::new(mode, options);
    let rekey_packets = match limits & 3 {
        1 => Some(8),
        2 => Some(40),
        _ => None,
    };
    let mut client = Client::new(config(all_kex(), rekey_packets), start, options & 0x80 != 0);
    if server.auto {
        // Its KEXINIT follows when it reads the client's.
        server.send_identification();
    }

    // Moves bytes both ways until neither side has more to say.
    fn pump(client: &mut Client, server: &mut Server, chunker: &mut Chunker) {
        loop {
            let out = client.take_output();
            server.read(&out);
            if server.out.is_empty() {
                return;
            }
            let bytes = std::mem::take(&mut server.out);
            deliver(client, &bytes, chunker, &mut |client, event| {
                if event {
                    on_event(client, server);
                }
                let out = client.take_output();
                server.read(&out);
            });
            if client.error.is_some() {
                let out = client.take_output();
                server.read(&out);
                return;
            }
        }
    }

    fn on_event(client: &mut Client, server: &mut Server) {
        let Some(event) = client.events.last() else {
            return;
        };
        if matches!(event, Ev::Payload(_, payload) if payload[0] == msg::USERAUTH_SUCCESS) {
            // What the client wrote so far is not deflated; what it writes
            // from here on is, if zlib@openssh.com is in use.
            let out = client.take_output();
            server.read(&out);
            server.authenticate_in();
        }
        let Some(event) = client.events.last() else {
            return;
        };
        if server.garbage_at.is_some() {
            return;
        }
        match event {
            Ev::Payload(sequence, payload) => {
                // Invariant: a payload is handed out as it was sent, in
                // order, with its sequence number.
                let expected = server.expect_events.pop_front();
                assert_eq!(
                    Some((*sequence, payload)),
                    expected.as_ref().map(|(s, p)| (*s, p)),
                    "the transport delivered a payload the server did not send next"
                );
            }
            Ev::HostKey(key, algorithm) => {
                assert!(
                    !server.tampered,
                    "a host key was presented after a reply that must not be believed"
                );
                assert_eq!(*algorithm, server.host_key_algorithm);
                // Invariant: the key presented is the key of this
                // exchange's reply, and the caller is asked about a key
                // it has not accepted on this connection (`Event::HostKey`:
                // a later exchange with the same key does not ask again).
                assert_eq!(
                    Some(key),
                    server.reply_key.as_ref(),
                    "the host key presented is not the one the server sent in this exchange"
                );
                assert_ne!(
                    Some(key),
                    server.accepted_key.as_ref(),
                    "the caller was asked again about the key it accepted"
                );
                // `Client::poll` has answered: accepted unless it is dead.
                if client.error.is_none() {
                    server.accepted_key = Some(key.clone());
                }
            }
            Ev::KexDone => {
                assert!(
                    !server.tampered,
                    "a key exchange completed after a reply that must not be believed"
                );
                // Invariant: no exchange completes with a host key the
                // caller did not accept: when the server's key changes in
                // a later exchange, `Event::HostKey` comes first.
                assert!(server.reply_key.is_some());
                assert_eq!(
                    server.accepted_key, server.reply_key,
                    "a key exchange completed with a host key the caller was not asked about"
                );
                // Invariant: both sides agree on the session and on what
                // was negotiated.
                assert_eq!(client.t.session_id(), server.session_id.as_deref());
                let negotiated = client.t.negotiated().expect("after KexDone");
                let mac = (!server.cipher.is_aead()).then(|| server.mac.name());
                assert_eq!(negotiated.kex, server.method.name());
                assert_eq!(negotiated.host_key, server.host_key_algorithm);
                assert_eq!(negotiated.cipher_client_to_server, server.cipher.name());
                assert_eq!(negotiated.cipher_server_to_client, server.cipher.name());
                assert_eq!(negotiated.mac_client_to_server, mac);
                assert_eq!(negotiated.mac_server_to_client, mac);
                assert_eq!(
                    negotiated.compression_client_to_server,
                    server.compression.name()
                );
                assert_eq!(
                    negotiated.compression_server_to_client,
                    server.compression.name()
                );
                assert_eq!(negotiated.strict_kex, server.strict);
            }
            _ => {}
        }
    }

    pump(&mut client, &mut server, &mut chunker);
    let mut script = Cursor(script);
    let mut ops = 0;
    while client.error.is_none() && ops < MAX_OPS {
        let Some(byte) = script.u8() else {
            break;
        };
        ops += 1;
        let argument = byte >> 4;
        match byte & 15 {
            op::PAYLOAD => {
                server.packet(script.block());
            }
            op::RAW => {
                let bytes = script.block();
                server.raw = true;
                if server.sealer.is_encrypted() && !bytes.is_empty() {
                    server.garbage_at.get_or_insert(client.events.len());
                }
                server.out.extend_from_slice(bytes);
            }
            op::FLIPPED => {
                let payload = script.block();
                // Without keys a flipped bit is another valid packet.
                if server.sealer.is_encrypted()
                    && let Some(start) = server.packet(payload)
                {
                    // The packet is not what the client must hand out.
                    if matches!(payload[0], 5 | 6 | 50..=191 | 194..=255) {
                        server.expect_events.pop_back();
                    }
                    let bits = (server.out.len() - start) * 8;
                    let bit = if argument < 8 {
                        usize::from(argument) * 9
                    } else {
                        bits - 1 - usize::from(argument - 8) * 9
                    } % bits;
                    server.out[start + bit / 8] ^= 1 << (bit % 8);
                    server.garbage_at.get_or_insert(client.events.len());
                }
            }
            op::CLIENT_PAYLOAD => {
                let payload = script.block();
                let result = client.t.send_payload(payload);
                if client.act(result) {
                    client.sent_payload_bytes += payload.len();
                    server.expect_payloads.push_back(payload.to_vec());
                }
            }
            op::CLIENT_REKEY => {
                let result = client.t.rekey();
                client.act(result);
            }
            op::KEXINIT => {
                if server.server_kexinit.is_none() {
                    server.send_kexinit();
                }
            }
            op::REPLY => server.send_reply(match argument % 5 {
                0 => Tamper::Honest,
                1 => Tamper::Signature,
                2 => Tamper::OtherSigner,
                3 => Tamper::ZeroValue,
                _ => Tamper::OtherHostKey,
            }),
            op::NEWKEYS => server.send_newkeys(),
            op::CLOCK => client.now += Duration::from_secs(2 * 3600),
            op::CLIENT_IGNORE => {
                let data = script.block();
                let result = client.t.send_ignore(data);
                if client.act(result) {
                    client.sent_payload_bytes += data.len() + 5;
                }
            }
            op::CLIENT_AUTHENTICATED => {
                // Both directions follow: what the client wrote so far is
                // not deflated, what the server sends next is.
                let out = client.take_output();
                server.read(&out);
                client.t.set_authenticated();
                server.authenticate_in();
                server.authenticate_out();
            }
            op::CLIENT_DISCONNECT => {
                let result = client
                    .t
                    .disconnect(DisconnectReason::BY_APPLICATION, "the fuzzer leaves");
                if client.act(result) {
                    match client.t.poll_event(client.now) {
                        Err(e) => {
                            assert_eq!(e.kind(), TransportErrorKind::Closed);
                            client.error = Some(e);
                        }
                        Ok(event) => panic!("a closed transport gave {event:?}"),
                    }
                }
            }
            op::CLIENT_UNIMPLEMENTED => {
                let result = client.t.send_unimplemented(u32::from(argument));
                client.act(result);
            }
            op::IDENTIFICATION => server.send_identification(),
            op::PING => {
                let mut payload = vec![msg::PING];
                put_string(&mut payload, script.block()).expect("ping data");
                server.packet(&payload);
            }
            _ => {}
        }
        pump(&mut client, &mut server, &mut chunker);
    }
    let out = client.take_output();
    server.read(&out);
    client.check_dead();
    client.check_accessors();
    if client.error.is_none() && server.garbage_at.is_none() && !server.raw && server.identified {
        // Invariant: every payload the server sent for the caller has
        // arrived once its bytes were taken.
        assert!(
            server.expect_events.is_empty(),
            "payloads from the server were not delivered"
        );
        // Invariant: every well-formed ping was answered and what the
        // caller sent has reached the server, unless a key exchange in
        // flight holds the pongs and payloads back
        // (`Transport::held_payload_bytes` counts both). Without this a
        // transport that never answers, or that drops what it held,
        // passes: `on_payload` only compares what does arrive.
        if client.t.held_payload_bytes() == 0 {
            assert!(
                server.expect_pongs.is_empty(),
                "{} pings of the server were not answered",
                server.expect_pongs.len()
            );
            assert!(
                server.expect_payloads.is_empty(),
                "{} payloads of the caller were neither sent nor are they held",
                server.expect_payloads.len()
            );
        }
    }
    ScriptResult {
        events: client.events,
        error: client.error,
        garbage_at: server.garbage_at,
    }
}

fn scripted(mode: u8, seed: u16, rest: &[u8], start: Instant) {
    let Some((&[options, limits], script)) = rest.split_first_chunk::<2>() else {
        return;
    };
    let first = scripted_run(mode, options, limits, script, Chunker::new(seed), start);
    let second = scripted_run(mode, options, limits, script, Chunker::other(seed), start);
    // Invariant: the result does not depend on how the input is chunked.
    // After garbage under the session keys (which differ between the two
    // runs) only what came before it is comparable.
    assert_eq!(first.garbage_at, second.garbage_at);
    match first.garbage_at {
        Some(at) => assert_eq!(
            first.events.get(..at),
            second.events.get(..at),
            "the chunking of the input changed the events"
        ),
        None => {
            assert_eq!(
                first.events, second.events,
                "the chunking of the input changed the events"
            );
            assert_eq!(
                first.error.as_ref().map(|e| (e.kind(), e.reason())),
                second.error.as_ref().map(|e| (e.kind(), e.reason())),
                "the chunking of the input changed the error"
            );
        }
    }
}

/// The allowance of `ssh_transport`: two transports with their 64 KiB
/// receive buffers, the deflate states of both sides and the copies of
/// the events; far below what one hostile packet length could ask for
/// (16 MiB at the largest limit a configuration may have).
const TRANSPORT_BUDGET: Budget = Budget {
    base: 3 << 20,
    per_byte: 256,
};

/// `ssh_transport`: byte 0 bit 7 selects the mode (clear: raw stream,
/// bit 0 rejects the host key; set: scripted server, bits 0-2 cipher, 3-4
/// MAC, 5 strict key exchange, 6 no automatic answers), bytes 1-2 seed the
/// chunking. A raw stream follows as it is. A script starts with a byte
/// of options (bits 0-1 compression, 2-3 method, 4-5 host key, 6
/// `ext-info-s`, 7 reject the host key) and a byte of limits (bits 0-1:
/// rekey after 8 or 40 packets), then operations (`op`): a byte whose low
/// four bits name the operation, and for those with data a 16-bit length
/// and the bytes.
pub fn ssh_transport(data: &[u8]) {
    check("ssh_transport", data.len(), TRANSPORT_BUDGET, || {
        let Some((&[mode, s0, s1], rest)) = data.split_first_chunk::<3>() else {
            return 0;
        };
        let seed = u16::from_le_bytes([s0, s1]);
        let start = Instant::now();
        if mode & 0x80 == 0 {
            raw_stream(mode, seed, rest, start);
        } else {
            scripted(mode, seed, rest, start);
        }
        0
    });
}

// ---------------------------------------------------------------------
// The packet codec with fixed keys
// ---------------------------------------------------------------------

/// The forms of a packet: no cipher, the three AEAD ciphers, and the
/// three AES-CTR ciphers with each MAC.
fn form(selector: u8) -> Option<(Cipher, Option<Mac>)> {
    let cipher = match selector & 7 {
        7 => return None,
        index => *Cipher::ALL.get(usize::from(index))?,
    };
    let mac = (!cipher.is_aead()).then(|| Mac::ALL[usize::from((selector >> 3) & 3)]);
    Some((cipher, mac))
}

fn fixed_keys(form: Option<(Cipher, Option<Mac>)>) -> (Sealer, Opener) {
    let Some((cipher, mac)) = form else {
        return (Sealer::clear(), Opener::clear());
    };
    let pattern = |seed: u8, len: usize| -> Vec<u8> {
        (0..len as u8)
            .map(|i| i.wrapping_mul(31).wrapping_add(seed))
            .collect()
    };
    let key = pattern(0x11, cipher.key_len());
    let iv = pattern(0x67, cipher.iv_len());
    let mac_key = pattern(0xc3, mac.map_or(0, Mac::key_len));
    (
        Sealer::new(cipher, mac, &key, &iv, &mac_key).expect("fixed keys"),
        Opener::new(cipher, mac, &key, &iv, &mac_key).expect("fixed keys"),
    )
}

/// What `Opener::open` made of a buffer, comparable between two ways of
/// feeding it.
#[derive(Debug, PartialEq, Eq)]
enum OpenResult {
    NeedMore(usize),
    Packet { wire_len: usize, payload: Vec<u8> },
    Error(TransportErrorKind, String),
}

fn open_at_once(opener: &mut Opener, buf: &mut [u8], sequence: u32, limit: u32) -> OpenResult {
    let len = buf.len();
    match opener.open(buf, sequence, limit) {
        Ok(Opened::NeedMore(need)) => {
            assert!(
                need > len,
                "NeedMore({need}) with {len} bytes in the buffer"
            );
            // Invariant: never asks for more than the limit allows.
            assert!(need <= limit as usize + 4 + MAX_TRAILER_LEN);
            OpenResult::NeedMore(need)
        }
        Ok(Opened::Packet { wire_len, payload }) => {
            assert!(wire_len <= len && payload.start == HEADER_LEN);
            assert!(payload.start < payload.end && payload.end <= wire_len);
            assert!(wire_len <= limit as usize + 4 + MAX_TRAILER_LEN);
            OpenResult::Packet {
                wire_len,
                payload: buf[payload].to_vec(),
            }
        }
        Err(e) => {
            assert!(
                matches!(
                    e.kind(),
                    TransportErrorKind::Protocol | TransportErrorKind::Integrity
                ),
                "unexpected error {e}"
            );
            OpenResult::Error(e.kind(), e.message().to_owned())
        }
    }
}

/// The same buffer given to `open` as it grows.
fn open_in_pieces(
    opener: &mut Opener,
    buf: &mut [u8],
    sequence: u32,
    limit: u32,
    chunker: &mut Chunker,
) -> OpenResult {
    let mut have = 0;
    loop {
        have += chunker.next(buf.len() - have);
        let result = open_at_once(opener, &mut buf[..have], sequence, limit);
        match result {
            OpenResult::NeedMore(_) if have < buf.len() => {}
            other => return other,
        }
    }
}

const CODEC_PACKET_LIMIT: u32 = MIN_MAX_PACKET_LENGTH;

fn codec_open(selector: u8, sequence: u32, seed: u16, wire: &[u8]) {
    let form = form(selector);
    let (_, mut opener) = fixed_keys(form);
    let mut whole = wire.to_vec();
    let at_once = open_at_once(&mut opener, &mut whole, sequence, CODEC_PACKET_LIMIT);
    let (_, mut opener) = fixed_keys(form);
    let mut pieces = wire.to_vec();
    let mut chunker = Chunker::new(seed | 1);
    let in_pieces = open_in_pieces(
        &mut opener,
        &mut pieces,
        sequence,
        CODEC_PACKET_LIMIT,
        &mut chunker,
    );
    // Invariant: how the bytes arrive does not change the packet.
    assert_eq!(at_once, in_pieces, "the result depends on the chunking");
    let OpenResult::Packet { wire_len, payload } = at_once else {
        return;
    };
    // Invariant: what opens is exactly what the sealer writes for this
    // payload and padding: no second encoding of a packet is accepted.
    let padding_len = usize::from(whole[4]);
    let padding = whole[HEADER_LEN + payload.len()..][..padding_len].to_vec();
    let (mut sealer, _) = fixed_keys(form);
    if padding.len() != sealer.padding_len(payload.len()) {
        // More padding than the fewest bytes that fill the block: RFC
        // 4253, section 6, allows up to 255, and the sealer never makes
        // it.
        assert!(padding.len() >= 4);
        return;
    }
    let mut again = vec![0; HEADER_LEN];
    again.extend_from_slice(&payload);
    sealer
        .seal(&mut again, 0, sequence, &padding)
        .expect("sealing what was opened");
    assert_eq!(
        again,
        wire[..wire_len],
        "a packet opened that is not the sealer's"
    );
}

fn codec_round_trip(selector: u8, sequence: u32, seed: u16, payload: &[u8]) {
    let form = form(selector);
    let (mut sealer, mut opener) = fixed_keys(form);
    let encrypted = sealer.is_encrypted();
    assert_eq!(encrypted, opener.is_encrypted());
    // Both halves fit the packet limit.
    let payload = &payload[..payload.len().min(32 * 1024)];
    let (first, second) = payload.split_at(payload.len().div_ceil(2));
    let mut wires = Vec::new();
    for (i, payload) in [first, second].into_iter().enumerate() {
        if payload.is_empty() {
            continue;
        }
        let sequence = sequence.wrapping_add(i as u32);
        let mut wire = vec![0; HEADER_LEN];
        wire.extend_from_slice(payload);
        let padding = [0xa5; 32];
        let padding_len = sealer.padding_len(payload.len());
        assert!((4..=19).contains(&padding_len));
        sealer
            .seal(&mut wire, 0, sequence, &padding[..padding_len])
            .expect("seal");
        let tag = match form {
            None => 0,
            Some((_, Some(mac))) => mac.tag_len(),
            Some((_, None)) => AEAD_TAG_LEN,
        };
        assert_eq!(wire.len(), HEADER_LEN + payload.len() + padding_len + tag);
        let mut buf = wire.clone();
        let opened = open_at_once(&mut opener, &mut buf, sequence, CODEC_PACKET_LIMIT);
        assert_eq!(
            opened,
            OpenResult::Packet {
                wire_len: wire.len(),
                payload: payload.to_vec()
            },
            "a sealed packet does not open to its payload"
        );
        wires.push((sequence, wire));
    }
    if !encrypted {
        return;
    }
    // Invariant: a packet with one bit flipped never opens. (A flipped
    // length may ask for more bytes.) Openers are per position in the
    // stream, so the first packet is the one to damage.
    let Some((sequence, wire)) = wires.first() else {
        return;
    };
    let bits = wire.len() * 8;
    for bit in [
        usize::from(seed) % bits,
        bits - 1 - usize::from(seed >> 8) % bits.min(160),
    ] {
        let mut damaged = wire.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        let (_, mut opener) = fixed_keys(form);
        let result = open_at_once(&mut opener, &mut damaged, *sequence, CODEC_PACKET_LIMIT);
        assert!(
            !matches!(result, OpenResult::Packet { .. }),
            "a packet with bit {bit} flipped opened"
        );
    }
}

/// `ssh_transport_packets`: byte 0 selects the form (bits 0-2: the six
/// ciphers, 7 none; bits 3-4: the MAC of an AES-CTR cipher) and with bit 7
/// the direction: clear, the rest after the header is what arrives on the
/// wire; set, it is a payload to seal and open. Bytes 1-4 are the sequence
/// number, bytes 5-6 seed the chunking and the damage.
pub fn ssh_transport_packets(data: &[u8]) {
    check("ssh_transport_packets", data.len(), Budget::DEFAULT, || {
        let Some((&[selector, q0, q1, q2, q3, s0, s1], rest)) = data.split_first_chunk::<7>()
        else {
            return 0;
        };
        let sequence = u32::from_be_bytes([q0, q1, q2, q3]);
        let seed = u16::from_le_bytes([s0, s1]);
        if selector & 0x80 == 0 {
            codec_open(selector, sequence, seed, rest);
        } else {
            codec_round_trip(selector, sequence, seed, rest);
        }
        0
    });
}

// ---------------------------------------------------------------------
// Seeds
// ---------------------------------------------------------------------

/// A packet without a cipher, as a server sends it before NEWKEYS.
fn clear_packet(payload: &[u8]) -> Vec<u8> {
    let mut sealer = Sealer::clear();
    let mut out = vec![0; HEADER_LEN];
    out.extend_from_slice(payload);
    let padding = [0; 32];
    let padding_len = sealer.padding_len(payload.len());
    sealer
        .seal(&mut out, 0, 0, &padding[..padding_len])
        .expect("a clear packet");
    out
}

fn kexinit(kex: &str, host_key: &str, cipher: &str, compression: &str, guess: bool) -> Vec<u8> {
    let mut out = vec![msg::KEXINIT];
    out.extend_from_slice(&[0x5a; 16]);
    for list in [
        kex,
        host_key,
        cipher,
        cipher,
        "hmac-sha2-256",
        "hmac-sha2-256",
        compression,
        compression,
        "",
        "",
    ] {
        put_string(&mut out, list.as_bytes()).expect("a name-list");
    }
    out.push(u8::from(guess));
    out.extend_from_slice(&[0; 4]);
    out
}

fn script_op(out: &mut Vec<u8>, op: u8, argument: u8, block: Option<&[u8]>) {
    out.push(op | argument << 4);
    if let Some(block) = block {
        put_block(out, block);
    }
}

/// Seeds of the two transport targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();

    // Raw streams: [mode, seed, seed], then the server's bytes. The host
    // key is the Ed25519 test key; the values and the signature are well
    // formed and wrong (a recorded exchange would be too: the client's
    // ephemeral key is new in every run).
    let host_key = ED25519.public_key().blob().to_vec();
    let signature = ED25519
        .sign("ssh-ed25519", b"not the exchange hash")
        .expect("sign");
    let reply = |number: u8, value: &[u8], mpint: bool| {
        let mut m = vec![number];
        put_string(&mut m, &host_key).expect("K_S");
        if mpint {
            put_mpint(&mut m, value).expect("f");
        } else {
            put_string(&mut m, value).expect("Q_S");
        }
        put_string(&mut m, &signature).expect("signature");
        clear_packet(&m)
    };
    let raw = |seed: u8, parts: &[&[u8]]| {
        let mut v = vec![0, seed, 0];
        for part in parts {
            v.extend_from_slice(part);
        }
        v
    };
    let ident = b"SSH-2.0-OpenSSH_10.0\r\n";
    let strict = ",kex-strict-s-v00@openssh.com,ext-info-s";
    let init = |kex: &str| {
        clear_packet(&kexinit(
            &format!("{kex}{strict}"),
            "ssh-ed25519",
            "aes128-gcm@openssh.com",
            "none",
            false,
        ))
    };
    let mut x25519 = [0u8; 32];
    x25519[0] = 9;
    out.push((
        "ssh_transport",
        raw(
            0,
            &[
                ident,
                &init("curve25519-sha256"),
                &reply(31, &x25519, false),
            ],
        ),
    ));
    out.push((
        "ssh_transport",
        raw(
            1,
            &[
                b"a banner line\r\nand another\n",
                b"SSH-1.99-old and new\n",
                &init("ecdh-sha2-nistp256"),
                &reply(31, &[4; 65], false),
            ],
        ),
    ));
    out.push((
        "ssh_transport",
        raw(
            3,
            &[
                ident,
                &init("mlkem768x25519-sha256"),
                &reply(31, &[0x5a; 1088 + 32], false),
                &clear_packet(&[msg::NEWKEYS]),
            ],
        ),
    ));
    out.push((
        "ssh_transport",
        raw(
            4,
            &[
                ident,
                &init("diffie-hellman-group14-sha256"),
                &reply(31, &[0x3c; 256], true),
            ],
        ),
    ));
    // Group exchange: a group that is no safe prime is refused before any
    // arithmetic.
    let mut gex_group = vec![31];
    put_mpint(&mut gex_group, &[0xfb; 256]).expect("p");
    put_mpint(&mut gex_group, &[2]).expect("g");
    out.push((
        "ssh_transport",
        raw(
            5,
            &[
                ident,
                &init("diffie-hellman-group-exchange-sha256"),
                &clear_packet(&gex_group),
                &reply(33, &[0x3c; 256], true),
            ],
        ),
    ));
    // A wrong guess, messages that are not part of a key exchange, and a
    // disconnect.
    out.push((
        "ssh_transport",
        raw(
            2,
            &[
                ident,
                &clear_packet(&kexinit(
                    "diffie-hellman-group14-sha1,curve25519-sha256",
                    "rsa-sha2-512,ssh-ed25519",
                    "aes256-ctr,chacha20-poly1305@openssh.com",
                    "zlib@openssh.com,none",
                    true,
                )),
                &clear_packet(&[30, 0, 0, 0, 1, 2]),
                &clear_packet(&[msg::IGNORE, 0, 0, 0, 0]),
                &clear_packet(&[msg::DEBUG, 1, 0, 0, 0, 2, b'h', b'i', 0, 0, 0, 0]),
                &clear_packet(&[msg::UNIMPLEMENTED, 0, 0, 0, 0]),
                &clear_packet(&[99]),
                &clear_packet(&[
                    msg::DISCONNECT,
                    0,
                    0,
                    0,
                    2,
                    0,
                    0,
                    0,
                    3,
                    b'b',
                    b'y',
                    b'e',
                    0,
                    0,
                    0,
                    0,
                ]),
            ],
        ),
    ));
    out.push(("ssh_transport", raw(1, &[b"SSH-1.5-too old\r\n"])));
    out.push((
        "ssh_transport",
        raw(0, &[ident, &[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]]),
    ));

    // Scripts: [mode | 0x80, seed, seed, options, limits], operations.
    let script = |mode: u8, seed: u8, options: u8, limits: u8, ops: &[u8]| {
        let mut v = vec![0x80 | mode, seed, 0, options, limits];
        v.extend_from_slice(ops);
        v
    };
    let mut service_accept = vec![6];
    put_string(&mut service_accept, b"ssh-userauth").expect("name");
    let mut service_request = vec![5];
    put_string(&mut service_request, b"ssh-userauth").expect("name");
    // SSH_MSG_EXT_INFO with server-sig-algs.
    let mut ext_info = vec![msg::EXT_INFO, 0, 0, 0, 1];
    put_string(&mut ext_info, b"server-sig-algs").expect("name");
    put_string(&mut ext_info, b"ssh-ed25519,rsa-sha2-512").expect("value");
    let channel_data = [&[94u8, 0, 0, 0, 0, 0, 0, 0, 40][..], &[0x61; 40]].concat();

    // A session: service request, authentication, data both ways, a ping,
    // a key exchange started by each side. Once per cipher and MAC, with
    // each compression, method and host key.
    for (mode, options) in [
        (0x20, 0x40),        // aes128-gcm, strict, ext-info-s, curve25519, Ed25519
        (0x21, 0x15),        // aes256-gcm, zlib, nistp256, ECDSA
        (0x22, 0x2a),        // chacha20-poly1305, zlib@openssh.com, nistp384, RSA SHA-512
        (0x23 | 0x08, 0x3c), // aes128-ctr, hmac-sha2-256-etm, nistp521, RSA SHA-256
        (0x04 | 0x10, 0x00), // aes192-ctr, hmac-sha2-512, not strict
        (0x25 | 0x18, 0x02), // aes256-ctr, hmac-sha2-256, zlib@openssh.com
    ] {
        let mut ops = Vec::new();
        script_op(&mut ops, op::CLIENT_PAYLOAD, 0, Some(&service_request));
        script_op(&mut ops, op::PAYLOAD, 0, Some(&ext_info));
        script_op(&mut ops, op::PAYLOAD, 0, Some(&service_accept));
        script_op(&mut ops, op::PAYLOAD, 0, Some(&[52]));
        script_op(&mut ops, op::CLIENT_PAYLOAD, 0, Some(&channel_data));
        script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
        script_op(&mut ops, op::PING, 0, Some(b"ping"));
        script_op(&mut ops, op::CLIENT_REKEY, 0, None);
        script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
        script_op(&mut ops, op::KEXINIT, 0, None);
        script_op(&mut ops, op::CLIENT_IGNORE, 0, Some(b"x"));
        script_op(
            &mut ops,
            op::PAYLOAD,
            0,
            Some(&[msg::DEBUG, 0, 0, 0, 0, 1, b'd', 0, 0, 0, 0]),
        );
        script_op(&mut ops, op::CLOCK, 0, None);
        script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
        script_op(&mut ops, op::CLIENT_DISCONNECT, 0, None);
        out.push(("ssh_transport", script(mode, 3, options, 0, &ops)));
    }
    // Rekeying by the packet limit while payloads flow.
    let mut ops = Vec::new();
    for _ in 0..12 {
        script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
        script_op(&mut ops, op::CLIENT_PAYLOAD, 0, Some(&channel_data));
    }
    out.push(("ssh_transport", script(0x22, 2, 0x00, 1, &ops)));
    // Step by step (no automatic answers), then each thing a server must
    // not do: a wrong signature, another signer, a zero value, a changed
    // host key in a later exchange, NEWKEYS too early, a message inside
    // the first exchange, a second KEXINIT.
    let manual = 0x40 | 0x20;
    let handshake = |reply: u8| {
        let mut ops = Vec::new();
        script_op(&mut ops, op::IDENTIFICATION, 0, None);
        script_op(&mut ops, op::KEXINIT, 0, None);
        script_op(&mut ops, op::REPLY, reply, None);
        script_op(&mut ops, op::NEWKEYS, 0, None);
        ops
    };
    for reply in 0..4 {
        let mut ops = handshake(reply);
        script_op(&mut ops, op::PAYLOAD, 0, Some(&service_accept));
        out.push(("ssh_transport", script(manual, 5, 0x00, 0, &ops)));
    }
    let mut ops = handshake(0);
    script_op(&mut ops, op::KEXINIT, 0, None);
    script_op(&mut ops, op::REPLY, 4, None);
    script_op(&mut ops, op::NEWKEYS, 0, None);
    script_op(&mut ops, op::PAYLOAD, 0, Some(&service_accept));
    out.push(("ssh_transport", script(manual, 1, 0x10, 0, &ops)));
    out.push(("ssh_transport", script(manual, 1, 0x90, 0, &handshake(0))));
    let mut ops = Vec::new();
    script_op(&mut ops, op::IDENTIFICATION, 0, None);
    script_op(&mut ops, op::KEXINIT, 0, None);
    script_op(&mut ops, op::NEWKEYS, 0, None);
    out.push(("ssh_transport", script(manual, 0, 0x00, 0, &ops)));
    let mut ops = Vec::new();
    script_op(&mut ops, op::IDENTIFICATION, 0, None);
    script_op(&mut ops, op::KEXINIT, 0, None);
    script_op(&mut ops, op::PAYLOAD, 0, Some(&[msg::IGNORE, 0, 0, 0, 0]));
    script_op(&mut ops, op::REPLY, 0, None);
    out.push(("ssh_transport", script(manual, 0, 0x00, 0, &ops)));
    // A second KEXINIT inside the exchange, without strict key exchange
    // (so that the refusal is about the KEXINIT and not about the rule
    // that refuses everything).
    let mut ops = Vec::new();
    script_op(&mut ops, op::IDENTIFICATION, 0, None);
    script_op(&mut ops, op::KEXINIT, 0, None);
    script_op(
        &mut ops,
        op::PAYLOAD,
        0,
        Some(&kexinit(
            "curve25519-sha256",
            "ssh-ed25519",
            "aes128-gcm@openssh.com",
            "none",
            false,
        )),
    );
    out.push(("ssh_transport", script(0x40, 0, 0x00, 0, &ops)));
    // Sessions that end alive, for what the end of a run checks. A ping
    // is answered. A payload the caller sends while the server's key
    // exchange is in flight is held back and goes out after NEWKEYS.
    let mut ops = Vec::new();
    script_op(&mut ops, op::PAYLOAD, 0, Some(&service_accept));
    script_op(&mut ops, op::PING, 0, Some(b"are you there"));
    out.push(("ssh_transport", script(0x20, 7, 0x00, 0, &ops)));
    let mut ops = handshake(0);
    script_op(&mut ops, op::KEXINIT, 0, None);
    script_op(&mut ops, op::CLIENT_PAYLOAD, 0, Some(&channel_data));
    script_op(&mut ops, op::REPLY, 0, None);
    script_op(&mut ops, op::NEWKEYS, 0, None);
    out.push(("ssh_transport", script(manual, 2, 0x00, 0, &ops)));
    // Under the session keys: garbage, a flipped bit at the front and at
    // the back, a packet beyond the limit, a payload that is no deflate
    // stream's continuation.
    for (mode, options, argument) in [(0x20, 0x00, 0), (0x22, 0x00, 15), (0x23, 0x01, 4)] {
        let mut ops = Vec::new();
        script_op(&mut ops, op::PAYLOAD, 0, Some(&service_accept));
        script_op(&mut ops, op::FLIPPED, argument, Some(&channel_data));
        script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
        out.push(("ssh_transport", script(mode, 4, options, 0, &ops)));
    }
    let mut ops = Vec::new();
    script_op(
        &mut ops,
        op::RAW,
        0,
        Some(&[
            0, 0, 0, 12, 4, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ]),
    );
    script_op(&mut ops, op::PAYLOAD, 0, Some(&channel_data));
    out.push(("ssh_transport", script(0x24, 1, 0x00, 0, &ops)));
    let mut ops = Vec::new();
    script_op(&mut ops, op::PAYLOAD, 0, Some(&vec![94; 9000]));
    script_op(&mut ops, op::PAYLOAD, 0, Some(&vec![94; 40_000]));
    out.push(("ssh_transport", script(0x21, 6, 0x00, 0, &ops)));

    // The codec: [form, sequence (4), seed (2)], then a payload to seal
    // (bit 7) or the packet as the sealer with the fixed keys writes it.
    let payload: Vec<u8> = (0..70u8).collect();
    for selector in [0u8, 1, 2, 3, 3 | 0x08, 4 | 0x10, 5 | 0x18, 7] {
        let mut v = vec![0x80 | selector, 0, 0, 0, 3, 9, 1];
        v.extend_from_slice(&payload);
        out.push(("ssh_transport_packets", v));

        let (mut sealer, _) = fixed_keys(form(selector));
        let mut wire = vec![0; HEADER_LEN];
        wire.extend_from_slice(&payload[..33]);
        let padding = [0xa5; 32];
        let padding_len = sealer.padding_len(33);
        sealer
            .seal(&mut wire, 0, 3, &padding[..padding_len])
            .expect("seal");
        let mut v = vec![selector, 0, 0, 0, 3, 5, 0];
        v.extend_from_slice(&wire);
        out.push(("ssh_transport_packets", v));
    }
    // A length beyond the limit, and one that is no multiple of the block.
    out.push((
        "ssh_transport_packets",
        vec![7, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 4, 0, 0],
    ));
    out.push((
        "ssh_transport_packets",
        vec![
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 17, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ],
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(events: &[Ev]) -> String {
        events
            .iter()
            .map(|e| match e {
                Ev::PreIdent(_) => "pre".to_owned(),
                Ev::HostKey(..) => "hostkey".to_owned(),
                Ev::KexDone => "kex".to_owned(),
                Ev::ExtInfo => "ext".to_owned(),
                Ev::Payload(seq, p) => format!("p{}#{seq}", p[0]),
                Ev::Debug(..) => "debug".to_owned(),
                Ev::Unimplemented(_) => "unimpl".to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    // The scripted server and the transport stay in step, seed by seed:
    // each ends with the events and the error its comment in `seeds`
    // means, and for that reason (a fragment of the error's text). The
    // table is in the order of `seeds`.
    #[test]
    fn seeds_reach_what_they_are_for() {
        use TransportErrorKind::{Closed, HostKeyRejected, Integrity, KeyExchange, Protocol};
        // The first exchange, the client's, the server's and the one the
        // clock asks for; strict key exchange resets the sequence numbers.
        const SESSION: &str = "hostkey kex ext p6#1 p52#2 p94#3 kex p94#0 kex debug p94#1 kex";
        const NOT_STRICT: &str = "hostkey kex ext p6#4 p52#5 p94#6 kex p94#11 kex debug p94#16 kex";
        const BAD_SIGNATURE: &str = "the signature does not verify";
        const STRICT: &str = "during the first key exchange (strict key exchange)";
        // Events, the final error (kind, a fragment of its text), whether
        // the stream turned to garbage under the session keys.
        type Expected = (
            &'static str,
            Option<(TransportErrorKind, &'static str)>,
            bool,
        );
        let closed = Some((Closed, "the transport was closed"));
        let expected: &[Expected] = &[
            // Six sessions that the caller ends.
            (SESSION, closed, false),
            (SESSION, closed, false),
            (SESSION, closed, false),
            (SESSION, closed, false),
            (NOT_STRICT, closed, false),
            (SESSION, closed, false),
            // Rekeying by the packet limit while payloads flow.
            (
                "hostkey kex p94#0 p94#1 p94#2 p94#3 p94#4 p94#5 p94#6 p94#7 kex \
                 p94#0 p94#1 p94#2 p94#3",
                None,
                false,
            ),
            // Step by step: honest, a wrong signature, another signer, a
            // zero value.
            ("hostkey kex p6#0", None, false),
            ("", Some((KeyExchange, BAD_SIGNATURE)), false),
            ("", Some((KeyExchange, BAD_SIGNATURE)), false),
            ("", Some((KeyExchange, "shared secret is all zero")), false),
            // Another host key in the second exchange: asked again.
            ("hostkey kex hostkey kex p6#0", None, false),
            // The caller rejects the host key.
            (
                "hostkey",
                Some((HostKeyRejected, "host key was rejected")),
                false,
            ),
            // NEWKEYS too early; SSH_MSG_IGNORE in a strict first exchange.
            (
                "",
                Some((
                    KeyExchange,
                    "SSH_MSG_NEWKEYS before the key exchange completed",
                )),
                false,
            ),
            ("", Some((KeyExchange, STRICT)), false),
            // A second KEXINIT.
            (
                "",
                Some((Protocol, "SSH_MSG_KEXINIT during a key exchange")),
                false,
            ),
            // A ping answered; a payload held back by a key exchange.
            ("hostkey kex p6#0", None, false),
            ("hostkey kex kex", None, false),
            // A flipped bit at the front (the length), at the back (the
            // tag), in the middle with zlib.
            ("hostkey kex p6#0", Some((Protocol, "packet length")), true),
            (
                "hostkey kex p6#0",
                Some((Integrity, "integrity check")),
                true,
            ),
            (
                "hostkey kex p6#0",
                Some((Integrity, "integrity check")),
                true,
            ),
            // Bytes that are no packet of the cipher's.
            (
                "hostkey kex",
                Some((Protocol, "multiple of the block size")),
                true,
            ),
            // A packet beyond the limit.
            (
                "hostkey kex p94#0",
                Some((Protocol, "is outside 6 to 35000")),
                false,
            ),
        ];
        let now = Instant::now();
        let mut scripts = 0;
        for (name, seed) in seeds() {
            if name != "ssh_transport" || seed[0] & 0x80 == 0 {
                continue;
            }
            let r = scripted_run(seed[0], seed[3], seed[4], &seed[5..], Chunker::new(3), now);
            let (events, error, garbage) = expected
                .get(scripts)
                .unwrap_or_else(|| panic!("script {scripts} has no expected outcome"));
            let what = format!("script {scripts} ({:02x?})", &seed[..5]);
            assert_eq!(summary(&r.events), *events, "{what}");
            match (&r.error, error) {
                (None, None) => {}
                (Some(e), Some((kind, text))) => {
                    assert_eq!(e.kind(), *kind, "{what}: {e}");
                    assert!(e.message().contains(text), "{what}: {e}");
                }
                (got, _) => panic!("{what}: ended with {got:?}, expected {error:?}"),
            }
            assert_eq!(r.garbage_at.is_some(), *garbage, "{what}");
            scripts += 1;
        }
        assert_eq!(scripts, expected.len());
    }

    // The raw streams get as far as the signature check of each method
    // family (so the replies were parsed), and the two runs agree.
    #[test]
    fn raw_seeds_reach_the_signature_check() {
        let now = Instant::now();
        let mut at_signature = 0;
        for (name, seed) in seeds() {
            if name != "ssh_transport" || seed[0] & 0x80 != 0 {
                continue;
            }
            let (_, error) = raw_run(false, &seed[3..], Chunker::new(1), now);
            let error = error.expect("every raw seed ends in an error");
            at_signature += usize::from(error.message().contains("signature"));
        }
        assert!(at_signature >= 3, "{at_signature}");
    }
}
