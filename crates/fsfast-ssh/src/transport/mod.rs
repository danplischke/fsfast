//! The SSH transport layer (RFC 4253 and its extensions) for a client, as
//! a state machine without I/O.
//!
//! [`Transport`] never touches a socket or a clock. The caller moves
//! bytes: what arrived goes in through [`Transport::recv_buf`] and
//! [`Transport::received`] (or [`Transport::feed`]), what must be sent
//! comes out of [`Transport::output`], and [`Transport::poll_event`] says
//! what happened. Time is passed in where it matters (rekeying after an
//! hour); randomness comes from an injectable [`Random`].
//!
//! What the transport does by itself: the identification strings,
//! `SSH_MSG_KEXINIT` and the negotiation, every key exchange method of
//! [`crate::kex::Method`], the check of the server's signature, the keys
//! and the switch at `SSH_MSG_NEWKEYS`, strict key exchange,
//! `SSH_MSG_EXT_INFO`, rekeying (ours and the server's), compression, and
//! the messages `IGNORE`, `DEBUG`, `UNIMPLEMENTED`, `DISCONNECT` and
//! OpenSSH's `PING`. What it leaves to the caller: whether the server's
//! host key is the right one ([`Event::HostKey`]), and every message from
//! `SSH_MSG_SERVICE_REQUEST` (5, 6) and 50 upward, which pass through as
//! payloads.
//!
//! ```no_run
//! use std::io::{Read, Write};
//! use std::time::Instant;
//! use fsfast_ssh::transport::{Config, Event, Transport};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut socket = std::net::TcpStream::connect("127.0.0.1:22")?;
//! let mut ssh = Transport::new(Config::default(), Instant::now())?;
//! // Queued until the first key exchange is done, then sent.
//! ssh.send_payload(b"\x05\x00\x00\x00\x0cssh-userauth")?;
//! loop {
//!     // 1. Send what the transport wants sent.
//!     while !ssh.output().is_empty() {
//!         let n = socket.write(ssh.output())?;
//!         ssh.consume_output(n);
//!     }
//!     // 2. Take every event that the bytes already received give.
//!     let mut progressed = false;
//!     while let Some(event) = ssh.poll_event(Instant::now())? {
//!         progressed = true;
//!         match event {
//!             Event::HostKey { key, .. } => {
//!                 let trusted = !key.is_empty(); // look the key up in known_hosts
//!                 if trusted {
//!                     ssh.accept_host_key()?;
//!                 } else {
//!                     return Err(ssh.reject_host_key("unknown host key").into());
//!                 }
//!             }
//!             Event::Payload { payload, .. } if payload.first() == Some(&6) => {
//!                 return Ok(()); // SSH_MSG_SERVICE_ACCEPT: go on to authentication
//!             }
//!             _ => {}
//!         }
//!     }
//!     if progressed || ssh.is_input_paused() {
//!         // An event may have produced output; and while too much of it
//!         // is unsent, the input waits for step 1.
//!         continue;
//!     }
//!     // 3. Read more, straight into the transport's buffer.
//!     let n = socket.read(ssh.recv_buf())?;
//!     if n == 0 {
//!         return Err("connection closed".into());
//!     }
//!     ssh.received(n);
//! }
//! # }
//! ```
//!
//! # Cost per packet
//!
//! Sending copies the payload once into the output buffer (not at all
//! with [`Transport::send_payload_with`]) and encrypts it there; receiving
//! decrypts in the receive buffer and hands the payload out as a slice of
//! it. Neither allocates once the buffers have grown to the packet size.
//! With compression the payload passes through the deflater or inflater
//! into a second buffer that is reused.
//!
//! # Secrets
//!
//! The shared secret K is dropped (and wiped) as soon as the keys are
//! derived; the exchange hash of the first key exchange is kept as the
//! session identifier, in a buffer that is wiped on drop; the keys live
//! inside aws-lc. None of them is ever part of an error or of `Debug`
//! output.
//!
//! A payload is plaintext and may be a secret (a password request). Where
//! the transport keeps one as it is (held back by a key exchange, or on
//! its way through the deflater) the buffer is wiped when the payload has
//! left it, when it grows, and on drop. The output buffer holds
//! ciphertext only, except for the one payload that is being written:
//! that is encrypted where it lies before the call returns, the buffer
//! has its room before the payload goes in, or makes it by a path that
//! wipes the plaintext in the block it leaves ([`PayloadBuf`]), and a
//! packet that cannot be finished is wiped, not left in the output.
//! (Not covered: the deflater's own window, which holds the last 32 KiB
//! of plaintext while compression is on and belongs to `fsfast-deflate`.)
//!
//! # What a server can make the transport hold
//!
//! * **Input**: one receive buffer, [`RECV_BUFFER_LEN`] or one packet of
//!   at most [`Config::max_packet_length`].
//! * **Held payloads**: at most [`MAX_HELD_PAYLOAD_BYTES`], for at most
//!   [`KEX_TIMEOUT`]. Between its `SSH_MSG_KEXINIT` and its
//!   `SSH_MSG_NEWKEYS` the server may send nothing that is answered or
//!   delivered (RFC 4253, section 7.1); anything else ends the connection.
//! * **Output**: the transport writes a reply for some messages
//!   (`SSH2_MSG_PONG`, `SSH_MSG_UNIMPLEMENTED`, key exchange messages),
//!   each at most a little longer than the message it answers. It cannot
//!   make the server read them, so it stops processing input while more
//!   than a limit is unsent ([`Transport::set_unsent_output_limit`],
//!   [`Transport::is_input_paused`]): the output is at most that limit,
//!   one reply and, when a key exchange completes, the held payloads.
//!   The caller writes the output and polls again. The buffer itself
//!   does not outgrow what is unsent: see [`Transport::consume_output`].

pub mod codec;
mod error;
mod ident;
mod negotiate;

use std::ops::Range;
use std::time::{Duration, Instant};

use fsfast_deflate::Level;
use fsfast_deflate::ssh::{SshCompressor, SshDecompressor};
use zeroize::{Zeroize, Zeroizing};

use crate::kex::dh::{self, DhClient, GexRequest};
use crate::kex::ecdh::{self, EcdhClient};
use crate::kex::hybrid_mlkem::{self, MlKem768X25519Client};
use crate::kex::{
    KeyDeriver, KeyUse, Method, Reply, Secret, SharedSecret, Transcript, encode_init,
};
use crate::keys::PublicKey;
use crate::keys::verify;
use crate::wire::Reader;

pub use codec::{Cipher, Mac};
pub use error::{DisconnectReason, TransportError, TransportErrorKind, TransportResult};
pub use ident::{
    MAX_IDENTIFICATION_LEN, MAX_PRE_IDENTIFICATION_BYTES, MAX_PRE_IDENTIFICATION_LINE_LEN,
    identification,
};
pub use negotiate::{
    Compression, DEFAULT_HOST_KEY_ALGORITHMS, EXT_INFO_C, EXT_INFO_S, KEX_STRICT_C, KEX_STRICT_S,
    MAX_ALGORITHM_NAME_LEN, SSH_RSA_SHA1,
};

use codec::{HEADER_LEN, MAX_TRAILER_LEN, Opened, Opener, Sealer};
use error::{crypto, kex_failed, printable, protocol, usage};
use negotiate::{Chosen, Preferences, ServerKexInit};

/// The message numbers of the transport layer (RFC 4253, section 12; RFC
/// 8308; OpenSSH's `PROTOCOL`, section 1.9).
pub mod msg {
    /// `SSH_MSG_DISCONNECT`.
    pub const DISCONNECT: u8 = 1;
    /// `SSH_MSG_IGNORE`.
    pub const IGNORE: u8 = 2;
    /// `SSH_MSG_UNIMPLEMENTED`.
    pub const UNIMPLEMENTED: u8 = 3;
    /// `SSH_MSG_DEBUG`.
    pub const DEBUG: u8 = 4;
    /// `SSH_MSG_SERVICE_REQUEST`.
    pub const SERVICE_REQUEST: u8 = 5;
    /// `SSH_MSG_SERVICE_ACCEPT`.
    pub const SERVICE_ACCEPT: u8 = 6;
    /// `SSH_MSG_EXT_INFO` (RFC 8308).
    pub const EXT_INFO: u8 = 7;
    /// `SSH_MSG_NEWCOMPRESS` (RFC 8308); never sent, not implemented.
    pub const NEWCOMPRESS: u8 = 8;
    /// `SSH_MSG_KEXINIT`.
    pub const KEXINIT: u8 = 20;
    /// `SSH_MSG_NEWKEYS`.
    pub const NEWKEYS: u8 = 21;
    /// The first number of the key exchange methods' own messages.
    pub const KEX_FIRST: u8 = 30;
    /// The last number of the key exchange methods' own messages.
    pub const KEX_LAST: u8 = 49;
    /// `SSH_MSG_USERAUTH_SUCCESS` (RFC 4252): the transport watches for
    /// it because `zlib@openssh.com` starts there.
    pub const USERAUTH_SUCCESS: u8 = 52;
    /// `SSH2_MSG_PING` (OpenSSH).
    pub const PING: u8 = 192;
    /// `SSH2_MSG_PONG` (OpenSSH).
    pub const PONG: u8 = 193;
}

/// The largest `packet_length` accepted by default: OpenSSH's
/// `PACKET_MAX_SIZE` (256 KiB). RFC 4253, section 6.1, requires 35000
/// bytes in all and suggests more where needed.
pub const DEFAULT_MAX_PACKET_LENGTH: u32 = 256 * 1024;

/// The smallest value [`Config::max_packet_length`] may have: every
/// implementation must take a packet of 35000 bytes in all (RFC 4253,
/// section 6.1).
pub const MIN_MAX_PACKET_LENGTH: u32 = 35_000;

/// The largest value [`Config::max_packet_length`] may have (16 MiB).
pub const MAX_MAX_PACKET_LENGTH: u32 = 16 * 1024 * 1024;

/// The largest payload sent by default: what fits a packet of 35000
/// bytes in all, which every implementation must accept (RFC 4253,
/// section 6.1), with the longest padding and MAC: 35000 - 5 - 19 - 64.
/// A channel data message with 32768 bytes of data fits.
pub const DEFAULT_MAX_SEND_PAYLOAD: usize = 35_000 - HEADER_LEN - MAX_TRAILER_LEN;

/// Bytes after which the keys of a direction are replaced, by default:
/// 1 GiB (RFC 4253, section 9; RFC 4344, section 3.2).
pub const DEFAULT_REKEY_BYTES: u64 = 1 << 30;

/// Packets after which the keys of a direction are replaced, by default:
/// 2^31 (RFC 4344, section 3.1: rekey "after receiving more than 2**31
/// packets").
pub const DEFAULT_REKEY_PACKETS: u64 = 1 << 31;

/// Time after which the keys are replaced, by default: one hour (RFC
/// 4253, section 9).
pub const DEFAULT_REKEY_AFTER: Duration = Duration::from_secs(3600);

/// The number of packets one set of keys may protect in a direction
/// before the transport gives up with
/// [`TransportErrorKind::RekeyOverdue`]: the sequence number, which is
/// the nonce of chacha20-poly1305 and an input of every MAC, must not
/// come round again under one key (RFC 4344, section 3.1; RFC 4251,
/// section 9.3.2).
pub const HARD_PACKET_LIMIT: u64 = (1 << 32) - 1;

/// The bytes kept of the description of a received `SSH_MSG_DISCONNECT`.
pub const MAX_DISCONNECT_DESCRIPTION: usize = 1024;

/// The size the receive buffer starts with. It grows to the size of a
/// packet that is longer, up to [`Config::max_packet_length`] plus the
/// length field and the MAC, never further.
pub const RECV_BUFFER_LEN: usize = 64 * 1024;

/// The most the transport holds back while a key exchange is in flight
/// on the sending side ([`Transport::held_payload_bytes`] never exceeds
/// it): 1 MiB, each payload counted with [`HELD_PAYLOAD_OVERHEAD`]. A
/// payload that does not fit is refused: one of the caller's with
/// [`TransportErrorKind::Usage`], the reply to a server's
/// `SSH2_MSG_PING` with [`TransportErrorKind::Protocol`], which ends the
/// connection. What can be held does not depend on what the server
/// sends: OpenSSH's unbounded queue of such replies was CVE-2025-26466.
pub const MAX_HELD_PAYLOAD_BYTES: usize = 1024 * 1024;

/// What a payload that is held back counts on top of its bytes: the most
/// its packet adds to it (without compression). So
/// [`MAX_HELD_PAYLOAD_BYTES`] is also the most the output buffer grows by
/// when the key exchange completes and the held payloads go out at once,
/// however small they are.
pub const HELD_PAYLOAD_OVERHEAD: usize = HEADER_LEN + MAX_TRAILER_LEN;

/// The default of [`Transport::set_unsent_output_limit`]: 1 MiB.
pub const DEFAULT_UNSENT_OUTPUT_LIMIT: usize = 1024 * 1024;

/// How long a key exchange may take, from the first `SSH_MSG_KEXINIT` of
/// either side to the server's `SSH_MSG_NEWKEYS`: two minutes. After that
/// [`Transport::poll_event`] fails with
/// [`TransportErrorKind::KeyExchange`]. While a key exchange runs the
/// caller's payloads are held back, so one that never ends must not be
/// allowed to hold a connection for ever.
///
/// The number is that of OpenSSH's `LoginGraceTime`, the server's limit
/// for the whole phase before authentication. OpenSSH itself has no
/// limit for a later key exchange (its client's only timeouts there are
/// those of `ServerAliveInterval`).
pub const KEX_TIMEOUT: Duration = Duration::from_secs(120);

/// [`Transport::consume_output`] moves the unsent bytes to the front of
/// the output buffer once the sent bytes in front of them are at least
/// this many **and** at least as many as the unsent ones. The second
/// condition makes the move cheap (each byte is moved at most once for
/// each byte that was sent), the first keeps it from happening on every
/// small write.
pub const OUTPUT_COMPACT_MIN: usize = 64 * 1024;

/// An output buffer that has grown beyond this is given back when it
/// becomes empty (kept: 1 MiB, or four packets of
/// [`Config::max_send_payload`] if that is more), so that one burst does
/// not hold its memory for the life of the connection.
pub const OUTPUT_KEEP_CAPACITY: usize = 1024 * 1024;

/// What a compressed payload may be longer than the payload and an
/// eighth of it without the output buffer having to grow while it holds
/// the deflater's output: see `Transport::write_packet`.
const DEFLATE_SLACK: usize = 256;

/// A source of random bytes: the cookie of `SSH_MSG_KEXINIT` and the
/// packet padding come from it. The ephemeral keys of the key exchange
/// methods do not: [`crate::kex`] draws them from aws-lc's generator.
pub trait Random: Send {
    /// Fills `dest` with random bytes.
    fn fill(&mut self, dest: &mut [u8]) -> TransportResult<()>;
}

/// The system's random number generator, through aws-lc.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRandom;

impl Random for SystemRandom {
    fn fill(&mut self, dest: &mut [u8]) -> TransportResult<()> {
        aws_lc_rs::rand::fill(dest).map_err(|_| crypto("the random number generator failed"))
    }
}

/// What a [`Transport`] offers and where its limits are.
///
/// The algorithm lists hold names as they appear in `SSH_MSG_KEXINIT`,
/// most preferred first. A name that is not implemented, a name listed
/// twice and an empty list are [`TransportErrorKind::InvalidConfig`].
#[derive(Debug, Clone)]
pub struct Config {
    /// The `softwareversion` of our identification string, for example
    /// `fsfast_0.1.0`. Characters RFC 4253, section 4.2, does not allow
    /// are replaced (see [`identification`]).
    pub software_version: String,
    /// Key exchange methods ([`Method::name`]). The markers `ext-info-c`
    /// and `kex-strict-c-v00@openssh.com` are added by the transport and
    /// must not be listed.
    pub kex: Vec<String>,
    /// Host key algorithms: the signature algorithms accepted on the
    /// exchange hash ([`verify::SIGNATURE_ALGORITHMS`]). A caller that
    /// knows the host's key from `known_hosts` puts its algorithms first.
    /// `ssh-rsa` may be listed only with
    /// [`allow_ssh_rsa_sha1`](Self::allow_ssh_rsa_sha1).
    pub host_key: Vec<String>,
    /// Whether `host_key` may name `ssh-rsa` ([`SSH_RSA_SHA1`]): host key
    /// signatures made with **SHA-1**, which is weak (chosen-prefix
    /// collisions have been computed; OpenSSH refuses the algorithm by
    /// default since 8.8). Off by default, and then a list that names it
    /// is [`TransportErrorKind::InvalidConfig`], and a server that has
    /// nothing else fails the key exchange with an error that names this
    /// option. Setting it does not add the name:
    /// [`Config::enable_ssh_rsa_sha1`] does both.
    pub allow_ssh_rsa_sha1: bool,
    /// Ciphers ([`Cipher::name`]), for both directions.
    pub ciphers: Vec<String>,
    /// MACs ([`Mac::name`]), for both directions. Not used with an AEAD
    /// cipher, but the list must not be empty.
    pub macs: Vec<String>,
    /// Compression ([`Compression::name`]), for both directions.
    pub compression: Vec<String>,
    /// How hard the deflater works when compression is on.
    pub compression_level: Level,
    /// A key exchange is started when this many bytes of packets were
    /// sent, or received, under the current keys.
    pub rekey_bytes: u64,
    /// A key exchange is started when this many packets were sent, or
    /// received, under the current keys. At most [`HARD_PACKET_LIMIT`].
    pub rekey_packets: u64,
    /// A key exchange is started this long after the last one, once
    /// authentication has succeeded. `None`: never by time.
    pub rekey_after: Option<Duration>,
    /// The largest `packet_length` accepted from the server,
    /// [`MIN_MAX_PACKET_LENGTH`] to [`MAX_MAX_PACKET_LENGTH`]. A larger
    /// one ends the connection before anything is buffered for it.
    pub max_packet_length: u32,
    /// The largest payload accepted after decompression. Without
    /// compression the packet length bounds the payload.
    pub max_inflated_payload: usize,
    /// The largest payload [`Transport::send_payload`] takes.
    pub max_send_payload: usize,
}

impl Default for Config {
    /// What `fsfast-sftp` offered on russh, and the `ecdh-sha2-nistp*`
    /// methods behind it: [`Method::DEFAULT_ORDER`],
    /// [`DEFAULT_HOST_KEY_ALGORITHMS`], [`Cipher::ALL`], [`Mac::ALL`], no
    /// compression; a key exchange after 1 GiB or one hour.
    fn default() -> Self {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
        Self {
            software_version: concat!("fsfast_", env!("CARGO_PKG_VERSION")).to_owned(),
            kex: Method::DEFAULT_ORDER
                .iter()
                .map(|m| m.name().to_owned())
                .collect(),
            host_key: names(&DEFAULT_HOST_KEY_ALGORITHMS),
            allow_ssh_rsa_sha1: false,
            ciphers: Cipher::ALL.iter().map(|c| c.name().to_owned()).collect(),
            macs: Mac::ALL.iter().map(|m| m.name().to_owned()).collect(),
            compression: names(&["none"]),
            compression_level: Level::DEFAULT,
            rekey_bytes: DEFAULT_REKEY_BYTES,
            rekey_packets: DEFAULT_REKEY_PACKETS,
            rekey_after: Some(DEFAULT_REKEY_AFTER),
            max_packet_length: DEFAULT_MAX_PACKET_LENGTH,
            max_inflated_payload: DEFAULT_MAX_PACKET_LENGTH as usize,
            max_send_payload: DEFAULT_MAX_SEND_PAYLOAD,
        }
    }
}

impl Config {
    /// Allows `ssh-rsa` host key signatures (RSA with SHA-1; see
    /// [`allow_ssh_rsa_sha1`](Self::allow_ssh_rsa_sha1) for why not to)
    /// and puts the name last in [`host_key`](Self::host_key) if it is
    /// not there.
    pub fn enable_ssh_rsa_sha1(&mut self) {
        self.allow_ssh_rsa_sha1 = true;
        if !self.host_key.iter().any(|name| name == SSH_RSA_SHA1) {
            self.host_key.push(SSH_RSA_SHA1.to_owned());
        }
    }

    /// The compression list of a caller that asked for compression, in
    /// today's order: `zlib@openssh.com`, `zlib`, `none`.
    pub fn compressed() -> Vec<String> {
        Compression::ALL
            .iter()
            .map(|c| c.name().to_owned())
            .collect()
    }
}

/// The algorithms in use after a key exchange, by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedAlgorithms {
    /// The key exchange method.
    pub kex: &'static str,
    /// The host key algorithm: the signature algorithm the server used
    /// on the exchange hash.
    pub host_key: &'static str,
    /// The cipher, client to server.
    pub cipher_client_to_server: &'static str,
    /// The cipher, server to client.
    pub cipher_server_to_client: &'static str,
    /// The MAC, client to server; `None` when the cipher is an AEAD and
    /// the MAC is implicit (OpenSSH prints `<implicit>`).
    pub mac_client_to_server: Option<&'static str>,
    /// The MAC, server to client; `None` with an AEAD cipher.
    pub mac_server_to_client: Option<&'static str>,
    /// The compression, client to server.
    pub compression_client_to_server: &'static str,
    /// The compression, server to client.
    pub compression_server_to_client: &'static str,
    /// Whether strict key exchange is on for the connection (OpenSSH's
    /// `PROTOCOL`, section 1.10).
    pub strict_kex: bool,
}

impl NegotiatedAlgorithms {
    /// Says whether the connection can be attacked by prefix truncation
    /// ("Terrapin", CVE-2023-48795), and if so, names the mode in use
    /// that allows it.
    ///
    /// The attack drops messages from the start of the encrypted stream.
    /// Strict key exchange prevents it. Without it (the server does not
    /// offer it) the modes that do not notice are ChaCha20-Poly1305 and
    /// a CBC or CTR cipher with an encrypt-then-MAC code (for CTR the
    /// authors found no practical attack, but the mode is affected);
    /// AES-GCM and a MAC over the plaintext are not. These modes stay
    /// negotiable, as in OpenSSH, because servers without strict key
    /// exchange often offer nothing else that is fast: a caller that
    /// wants to refuse them takes them out of [`Config::ciphers`] and
    /// [`Config::macs`], and one that does not should warn.
    pub fn prefix_truncation_exposure(&self) -> Option<&'static str> {
        if self.strict_kex {
            return None;
        }
        [
            (self.cipher_client_to_server, self.mac_client_to_server),
            (self.cipher_server_to_client, self.mac_server_to_client),
        ]
        .into_iter()
        .find_map(|(cipher, mac)| {
            if cipher == "chacha20-poly1305@openssh.com" {
                return Some(cipher);
            }
            let block_or_counter = cipher.ends_with("-cbc") || cipher.ends_with("-ctr");
            mac.filter(|mac| block_or_counter && mac.ends_with("-etm@openssh.com"))
        })
    }
}

/// What [`Transport::poll_event`] reports. Slices borrow the transport's
/// buffers and are valid until the transport is used again.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// A line the server sent before its identification string (RFC 4253,
    /// section 4.2), without CR LF: **unfiltered bytes**, to be escaped
    /// before they are logged. It has no effect on the connection.
    PreIdentificationLine(&'a [u8]),
    /// The server proved, with a signature on the exchange hash that
    /// verified, that it holds this host key. The caller decides whether
    /// it is the right key for the host and answers with
    /// [`Transport::accept_host_key`] or [`Transport::reject_host_key`].
    /// Until then no input is processed and `SSH_MSG_NEWKEYS` is not
    /// sent. Not reported for a key exchange that presents, byte for
    /// byte, the key accepted earlier on this connection.
    HostKey {
        /// K_S: the public key blob as the server sent it.
        key: &'a [u8],
        /// The negotiated host key algorithm.
        algorithm: &'static str,
    },
    /// A key exchange is complete in both directions:
    /// [`Transport::negotiated`] names the algorithms now in use.
    KexDone,
    /// The server sent `SSH_MSG_EXT_INFO` (RFC 8308);
    /// [`Transport::server_sig_algs`] has changed.
    ExtInfo,
    /// A message the transport does not own, decrypted and decompressed:
    /// `SSH_MSG_SERVICE_REQUEST`, `SSH_MSG_SERVICE_ACCEPT` and everything
    /// from 50 upward. The first byte is the message number.
    Payload {
        /// The sequence number of the packet, for
        /// [`Transport::send_unimplemented`].
        sequence: u32,
        /// The payload.
        payload: &'a [u8],
    },
    /// `SSH_MSG_DEBUG` (RFC 4253, section 11.3). The message is
    /// **unfiltered bytes**.
    Debug {
        /// Whether the server asks for the message to be shown.
        always_display: bool,
        /// The message.
        message: &'a [u8],
    },
    /// `SSH_MSG_UNIMPLEMENTED`: the server did not recognise the packet
    /// we sent with this sequence number.
    Unimplemented {
        /// The sequence number of the rejected packet.
        sequence: u32,
    },
}

/// Where a payload lies: in the receive buffer, or in the buffer of
/// inflated data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Received,
    Inflated,
}

/// An event before it borrows a buffer.
#[derive(Debug)]
enum Raw {
    PreIdentificationLine(Range<usize>),
    HostKey,
    KexDone,
    ExtInfo,
    Payload {
        sequence: u32,
        range: Range<usize>,
        source: Source,
    },
    Debug {
        always_display: bool,
        range: Range<usize>,
        source: Source,
    },
    Unimplemented(u32),
}

/// What handling one message led to.
enum Outcome {
    /// Nothing for the caller.
    Continue,
    /// The message is the caller's.
    Deliver,
    /// An event without a payload.
    Event(Raw),
    /// `SSH_MSG_DEBUG` with its message at this range of the payload.
    Debug(bool, Range<usize>),
}

/// The method-specific part of a running key exchange.
enum Step {
    Ecdh(EcdhClient),
    MlKem(MlKem768X25519Client),
    Dh(DhClient),
    /// Group exchange: the request is out, the group has not come.
    GexGroup(GexRequest),
    /// Group exchange: our `e` is out.
    GexReply(GexRequest, DhClient),
}

/// A key exchange between the two `SSH_MSG_KEXINIT`s and the reply.
struct Exchange {
    chosen: Chosen,
    /// I_C and I_S: public.
    client_kexinit: Vec<u8>,
    server_kexinit: Vec<u8>,
    step: Step,
}

/// A key exchange whose signature verified: the keys of both directions,
/// ready to be installed.
struct Finished {
    chosen: Chosen,
    sealer: Sealer,
    opener: Opener,
    /// K_S, public.
    host_key: Vec<u8>,
    /// H, kept only if it becomes the session identifier. Secret.
    exchange_hash: Secret,
}

/// The receiving half of a finished key exchange, waiting for the
/// server's `SSH_MSG_NEWKEYS`.
struct Incoming {
    chosen: Chosen,
    opener: Opener,
}

enum Kex {
    /// No key exchange is running.
    Idle,
    /// Our `SSH_MSG_KEXINIT` is out; the server's has not come.
    Sent { client_kexinit: Vec<u8> },
    /// Both are exchanged; the method runs.
    Running(Box<Exchange>),
    /// The caller has to decide about the host key.
    AwaitDecision(Box<Finished>),
    /// Our `SSH_MSG_NEWKEYS` is out; the server's has not come.
    AwaitNewKeys(Box<Incoming>),
}

/// Random padding, drawn 256 bytes at a time so that the generator is
/// called once in a dozen packets and not once per packet. Every byte is
/// used once.
struct Padding {
    pool: [u8; 256],
    used: usize,
}

const ZERO_PADDING: [u8; 32] = [0; 32];

impl Padding {
    fn take(&mut self, len: usize, random: &mut dyn Random) -> TransportResult<&[u8]> {
        if self.used + len > self.pool.len() {
            random.fill(&mut self.pool)?;
            self.used = 0;
        }
        let start = self.used;
        self.used += len;
        self.pool
            .get(start..start + len)
            .ok_or_else(|| crypto("padding longer than the pool"))
    }
}

/// Makes room for `additional` more bytes in a buffer whose bytes from
/// `plain_from` on are plaintext that may hold a secret, without leaving
/// a copy of it behind: a `Vec` grows by moving to a new allocation and
/// frees the old one as it is. Here the plaintext in the old one is
/// wiped first. Doubling keeps the copying amortised, as `Vec`'s own
/// growth does; when there is room, this is one comparison.
///
/// What lies behind the length of `buf` is not looked at: it was never
/// written, or was wiped or encrypted before the length was taken back.
fn grow_wiping(buf: &mut Vec<u8>, plain_from: usize, additional: usize) {
    if buf.capacity() - buf.len() >= additional {
        return;
    }
    let wanted = buf
        .len()
        .saturating_add(additional)
        .max(buf.capacity().saturating_mul(2));
    let mut bigger = Vec::with_capacity(wanted);
    bigger.extend_from_slice(buf);
    std::mem::swap(buf, &mut bigger);
    // `bigger` is now the old allocation.
    if plain_from == 0 {
        // All of it, the part that is not in use too: these buffers are
        // small and seldom grow, and it costs nothing to be sure.
        bigger.zeroize();
    } else if let Some(plain) = bigger.get_mut(plain_from..) {
        plain.zeroize();
    }
}

/// Wipes the bytes in use and empties the buffer; the allocation stays.
/// What lies beyond the length was never written or was wiped before.
fn wipe(buf: &mut Vec<u8>) {
    buf.as_mut_slice().zeroize();
    buf.clear();
}

/// Wipes `buf[from..]` and cuts the buffer there: for plaintext at the
/// end of the output buffer that will not be sent after all.
fn wipe_tail(buf: &mut Vec<u8>, from: usize) {
    if let Some(tail) = buf.get_mut(from..) {
        tail.zeroize();
    }
    buf.truncate(from);
}

/// The payload of a message being built in place: see
/// [`Transport::send_payload_with`].
///
/// The payload is plaintext in one of the transport's buffers until it
/// is encrypted, and may be a secret. There is no way to the `Vec`
/// behind this type: every byte goes in through a method here, and each
/// of them makes its room through a path that wipes the plaintext in
/// the block the buffer leaves when it has to move. So no builder, with
/// or without [`reserve`](Self::reserve), can leave a part of its
/// payload in freed memory.
pub struct PayloadBuf<'a> {
    buf: &'a mut Vec<u8>,
    /// Where the payload starts; everything from here on is plaintext.
    start: usize,
    /// Room kept free behind the payload for what the transport appends
    /// to it (padding and MAC, when the buffer is the output buffer), so
    /// that finishing the packet does not move the buffer either.
    tail: usize,
}

impl std::fmt::Debug for PayloadBuf<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The payload may be a secret: its length only.
        f.debug_struct("PayloadBuf")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl PayloadBuf<'_> {
    /// Room for `additional` more bytes of payload and for the tail. One
    /// comparison when the room is there (the hot path: the buffer has
    /// grown to the packet size long ago).
    fn room(&mut self, additional: usize) {
        grow_wiping(self.buf, self.start, additional.saturating_add(self.tail));
    }

    /// Appends bytes to the payload.
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.room(bytes.len());
        self.buf.extend_from_slice(bytes);
    }

    /// Appends one byte.
    pub fn push(&mut self, byte: u8) {
        self.room(1);
        self.buf.push(byte);
    }

    /// Appends a `uint32`.
    pub fn put_u32(&mut self, value: u32) {
        self.room(4);
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Makes room for `additional` more bytes at once, so that a payload
    /// that is appended in pieces moves the buffer at most once. It is
    /// never needed for the payload not to be left behind.
    pub fn reserve(&mut self, additional: usize) {
        self.room(additional);
    }

    /// The number of payload bytes written so far.
    pub fn len(&self) -> usize {
        self.buf.len() - self.start
    }

    /// Whether nothing was written yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The payload written so far, to patch a length field.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.buf.get_mut(self.start..).unwrap_or_default()
    }
}

/// The client side of one SSH connection's transport layer. See the
/// [module documentation](self).
pub struct Transport {
    preferences: Preferences,
    compression_level: Level,
    rekey_bytes: u64,
    rekey_packets: u64,
    rekey_after: Option<Duration>,
    max_packet_length: u32,
    max_inflated_payload: usize,
    max_send_payload: usize,
    random: Box<dyn Random>,

    /// V_C and V_S, without CR LF. Public.
    client_id: Vec<u8>,
    server_id: Option<Vec<u8>>,
    pre_identification_bytes: usize,

    // Receiving.
    inbuf: Vec<u8>,
    in_start: usize,
    in_end: usize,
    /// Bytes the packet at the front needs in all, when known.
    in_need: usize,
    opener: Opener,
    recv_sequence: u32,
    recv_packets: u64,
    recv_bytes: u64,
    compression_in: Compression,
    decompressor: Option<SshDecompressor>,
    inflated: Vec<u8>,
    drop_next_packet: bool,

    // Sending.
    /// Ciphertext on its way to the socket; `out_start..` is unsent.
    out: Vec<u8>,
    out_start: usize,
    /// The capacity `out` may keep when it is empty.
    out_keep: usize,
    sealer: Sealer,
    send_sequence: u32,
    sent_packets: u64,
    sent_bytes: u64,
    compression_out: Compression,
    compressor: Option<SshCompressor>,
    /// A payload built by the caller that cannot be built in `out`.
    /// Plaintext: wiped after each use and on drop.
    scratch: Zeroizing<Vec<u8>>,
    padding: Padding,
    /// Payloads held back during a key exchange: `uint32` length and
    /// bytes, one after the other, at most [`MAX_HELD_PAYLOAD_BYTES`].
    /// Plaintext (a password request can wait here): wiped when it has
    /// gone out, when it is dropped unsent, when the buffer grows.
    queued: Zeroizing<Vec<u8>>,
    /// What `queued` counts against [`MAX_HELD_PAYLOAD_BYTES`].
    held_cost: usize,
    /// No input is processed while this many bytes are unsent.
    unsent_limit: usize,

    kex: Kex,
    /// The exchange hash of the first key exchange. Secret.
    session_id: Option<Secret>,
    negotiated: Option<NegotiatedAlgorithms>,
    /// Whether the server's first `SSH_MSG_NEWKEYS` is still to come.
    initial_kex: bool,
    /// Whether our first `SSH_MSG_NEWKEYS` went out.
    newkeys_sent: bool,
    strict: bool,
    authenticated: bool,
    last_kex: Instant,
    /// When the key exchange in flight started, for [`KEX_TIMEOUT`].
    /// `None` while none runs, and while one runs whose time has not
    /// started or was stopped (it was started without a clock, or the
    /// caller was deciding about the host key): then the next
    /// [`Self::poll_event`] starts it.
    kex_started: Option<Instant>,
    /// The latest time the caller gave.
    last_now: Instant,
    accepted_host_key: Option<Vec<u8>>,
    server_sig_algs: Option<Vec<String>>,
    failed: Option<TransportError>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No keys, no session identifier.
        f.debug_struct("Transport")
            .field("negotiated", &self.negotiated)
            .field("strict", &self.strict)
            .field("authenticated", &self.authenticated)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// A transport that has already queued its identification string and
    /// its `SSH_MSG_KEXINIT` in [`Self::output`] (RFC 4253, section 5.2:
    /// the client may send them without waiting for the server's). `now`
    /// is the start of the rekey timer. Randomness comes from
    /// [`SystemRandom`].
    pub fn new(config: Config, now: Instant) -> TransportResult<Self> {
        Self::with_random(config, now, Box::new(SystemRandom))
    }

    /// [`Self::new`] with another source of randomness, for a simulator
    /// that must be deterministic.
    pub fn with_random(
        config: Config,
        now: Instant,
        random: Box<dyn Random>,
    ) -> TransportResult<Self> {
        let invalid =
            |message: &str| TransportError::new(TransportErrorKind::InvalidConfig, message);
        let preferences = Preferences::new(
            &config.kex,
            &config.host_key,
            config.allow_ssh_rsa_sha1,
            &config.ciphers,
            &config.macs,
            &config.compression,
        )?;
        if !(MIN_MAX_PACKET_LENGTH..=MAX_MAX_PACKET_LENGTH).contains(&config.max_packet_length) {
            return Err(invalid("max_packet_length must be 35000 to 16 MiB"));
        }
        if config.rekey_packets == 0
            || config.rekey_packets > HARD_PACKET_LIMIT
            || config.rekey_bytes == 0
        {
            return Err(invalid(
                "rekey_bytes must be positive and rekey_packets 1 to 2^32 - 1",
            ));
        }
        if config.max_send_payload == 0
            || config.max_send_payload > MAX_MAX_PACKET_LENGTH as usize
            || config.max_inflated_payload == 0
        {
            return Err(invalid("a payload limit is zero or above 16 MiB"));
        }
        let client_id = identification(&config.software_version).into_bytes();
        let mut transport = Self {
            preferences,
            compression_level: config.compression_level,
            rekey_bytes: config.rekey_bytes,
            rekey_packets: config.rekey_packets,
            rekey_after: config.rekey_after,
            max_packet_length: config.max_packet_length,
            max_inflated_payload: config.max_inflated_payload,
            max_send_payload: config.max_send_payload,
            random,
            client_id,
            server_id: None,
            pre_identification_bytes: 0,
            inbuf: vec![0; RECV_BUFFER_LEN],
            in_start: 0,
            in_end: 0,
            in_need: 0,
            opener: Opener::clear(),
            recv_sequence: 0,
            recv_packets: 0,
            recv_bytes: 0,
            compression_in: Compression::None,
            decompressor: None,
            inflated: Vec::new(),
            drop_next_packet: false,
            out: Vec::with_capacity(4096),
            out_start: 0,
            out_keep: OUTPUT_KEEP_CAPACITY.max(config.max_send_payload.saturating_mul(4)),
            sealer: Sealer::clear(),
            send_sequence: 0,
            sent_packets: 0,
            sent_bytes: 0,
            compression_out: Compression::None,
            compressor: None,
            scratch: Zeroizing::new(Vec::new()),
            padding: Padding {
                pool: [0; 256],
                used: 256,
            },
            queued: Zeroizing::new(Vec::new()),
            held_cost: 0,
            unsent_limit: DEFAULT_UNSENT_OUTPUT_LIMIT,
            kex: Kex::Idle,
            session_id: None,
            negotiated: None,
            initial_kex: true,
            newkeys_sent: false,
            strict: false,
            authenticated: false,
            last_kex: now,
            // The first key exchange starts here.
            kex_started: Some(now),
            last_now: now,
            accepted_host_key: None,
            server_sig_algs: None,
            failed: None,
        };
        transport.out.extend_from_slice(&transport.client_id);
        transport.out.extend_from_slice(b"\r\n");
        let client_kexinit = transport.send_kexinit(true)?;
        transport.kex = Kex::Sent { client_kexinit };
        Ok(transport)
    }

    // ----- bytes in ------------------------------------------------------

    /// Room for bytes from the server: read into the front of the slice
    /// and report the count with [`Self::received`]. Reading straight
    /// into it saves a copy.
    ///
    /// The slice is empty only when the buffer is full of packets that
    /// [`Self::poll_event`] has not been asked for yet; drain the events
    /// before reading again.
    pub fn recv_buf(&mut self) -> &mut [u8] {
        let have = self.in_end - self.in_start;
        let need = self.in_need.max(have + 1);
        let capacity = self.inbuf.len();
        // Move what is left to the front when the packet at the front
        // does not fit behind it, or little room is left. What is moved
        // is less than one packet per filled buffer.
        if self.in_start > 0
            && (self.in_start + need > capacity || capacity - self.in_end < capacity / 4)
        {
            self.inbuf.copy_within(self.in_start..self.in_end, 0);
            self.in_start = 0;
            self.in_end = have;
        }
        // `in_need` is bounded by max_packet_length (checked before it
        // was set), so a hostile length cannot make this grow further.
        if self.in_start == 0 && self.in_need > capacity {
            self.inbuf.resize(self.in_need, 0);
        }
        self.inbuf.get_mut(self.in_end..).unwrap_or_default()
    }

    /// Says that `count` bytes were written to the front of
    /// [`Self::recv_buf`]. A count beyond the slice is cut to it.
    pub fn received(&mut self, count: usize) {
        self.in_end = self.in_end.saturating_add(count).min(self.inbuf.len());
    }

    /// Copies bytes from the server into the receive buffer and returns
    /// how many were taken: fewer than given when the buffer is full, in
    /// which case [`Self::poll_event`] must be drained before the rest is
    /// fed. A caller that owns the socket reads into [`Self::recv_buf`]
    /// instead and saves this copy.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        let room = self.recv_buf();
        let count = room.len().min(bytes.len());
        if let (Some(to), Some(from)) = (room.get_mut(..count), bytes.get(..count)) {
            to.copy_from_slice(from);
        }
        self.received(count);
        count
    }

    // ----- bytes out -----------------------------------------------------

    /// The bytes to send to the server, in order. Empty when there is
    /// nothing to send. After an error it may still hold the
    /// `SSH_MSG_DISCONNECT` that tells the server why.
    pub fn output(&self) -> &[u8] {
        self.out.get(self.out_start..).unwrap_or_default()
    }

    /// Says that the first `count` bytes of [`Self::output`] were written
    /// to the socket.
    ///
    /// The buffer does not keep what was written. When everything is
    /// written it is empty again (and given back if a burst made it
    /// larger than [`OUTPUT_KEEP_CAPACITY`]). When the socket takes the
    /// output in pieces while more is added, so that it is never empty,
    /// the unsent bytes are moved to the front as soon as the written
    /// ones in front of them are as many as they are (and at least
    /// [`OUTPUT_COMPACT_MIN`]). So the buffer's length is at most twice
    /// the unsent bytes (or [`OUTPUT_COMPACT_MIN`] more than them), and a
    /// byte is moved at most once for every byte written: a write of the
    /// whole output, the usual case, moves nothing.
    pub fn consume_output(&mut self, count: usize) {
        self.out_start = self.out_start.saturating_add(count).min(self.out.len());
        let unsent = self.out.len() - self.out_start;
        if unsent == 0 {
            self.out.clear();
            self.out_start = 0;
            if self.out.capacity() > self.out_keep {
                self.out.shrink_to(self.out_keep);
            }
        } else if self.out_start >= OUTPUT_COMPACT_MIN && self.out_start >= unsent {
            self.out.copy_within(self.out_start.., 0);
            self.out.truncate(unsent);
            self.out_start = 0;
        }
    }

    // ----- state ---------------------------------------------------------

    /// Our identification string, without CR LF (V_C).
    pub fn client_identification(&self) -> &[u8] {
        &self.client_id
    }

    /// The server's identification string, without CR LF (V_S), once it
    /// has arrived: **unfiltered bytes** (no NUL, at most 253 of them).
    pub fn server_identification(&self) -> Option<&[u8]> {
        self.server_id.as_deref()
    }

    /// The session identifier: the exchange hash of the first key
    /// exchange (RFC 4253, section 7.2), available from the moment the
    /// first host key was accepted. It is signed in public key
    /// authentication. RFC 4253, section 8, wants it kept secret: do not
    /// log it.
    pub fn session_id(&self) -> Option<&[u8]> {
        self.session_id.as_ref().map(Secret::as_bytes)
    }

    /// The algorithms in use, after the first [`Event::KexDone`].
    pub fn negotiated(&self) -> Option<&NegotiatedAlgorithms> {
        self.negotiated.as_ref()
    }

    /// The `server-sig-algs` of the last `SSH_MSG_EXT_INFO` (RFC 8308,
    /// section 3.1): the public key algorithms the server accepts for
    /// user authentication. `None` when the server sent no such
    /// extension, which says nothing about what it accepts.
    pub fn server_sig_algs(&self) -> Option<&[String]> {
        self.server_sig_algs.as_deref()
    }

    /// Whether a key exchange is in flight on the sending side, so that
    /// payloads given to [`Self::send_payload`] are held back.
    pub fn is_holding_payloads(&self) -> bool {
        !self.newkeys_sent
            || matches!(
                self.kex,
                Kex::Sent { .. } | Kex::Running(_) | Kex::AwaitDecision(_)
            )
    }

    /// The bytes of payloads held back by a key exchange in flight, each
    /// counted with [`HELD_PAYLOAD_OVERHEAD`]: at most
    /// [`MAX_HELD_PAYLOAD_BYTES`]. A caller that produces data should
    /// stop while [`Self::is_holding_payloads`]: a payload that does not
    /// fit is refused.
    pub fn held_payload_bytes(&self) -> usize {
        self.held_cost
    }

    /// Sets how many bytes may wait in [`Self::output`] before the
    /// transport stops processing input
    /// ([`DEFAULT_UNSENT_OUTPUT_LIMIT`] if never called).
    ///
    /// The transport answers some of the server's messages itself (an
    /// `SSH2_MSG_PING` with a reply of the same length, an unknown
    /// message, key exchange messages), and with compression a few
    /// received bytes can be a long message. A server that sends such
    /// messages faster than it reads the answers must not make the
    /// output grow, so above the limit [`Self::poll_event`] returns
    /// `None` and leaves its input where it is, until the caller has
    /// written output ([`Self::is_input_paused`]). The output is then at
    /// most the limit and one answer.
    ///
    /// The limit has to be above what the caller itself lets wait there,
    /// or its own data stops the input and, with a peer that does the
    /// same, the connection.
    pub fn set_unsent_output_limit(&mut self, limit: usize) {
        self.unsent_limit = limit;
    }

    /// Whether so much output is unsent that [`Self::poll_event`] does
    /// not process input ([`Self::set_unsent_output_limit`]). The caller
    /// writes output, does not read more from the server meanwhile, and
    /// polls again when some was written: `None` from `poll_event` does
    /// not mean that more input is needed while this is true.
    pub fn is_input_paused(&self) -> bool {
        self.out.len() - self.out_start >= self.unsent_limit
    }

    /// The bytes the output buffer has room for, sent or not: what the
    /// buffer costs in memory. For tests of the bounds.
    #[doc(hidden)]
    pub fn output_buffer_capacity(&self) -> usize {
        self.out.capacity()
    }

    /// When a key exchange in flight is given up
    /// ([`KEX_TIMEOUT`] after it started): the moment to call
    /// [`Self::poll_event`] again if nothing else happens. `None` while
    /// no key exchange runs.
    pub fn kex_deadline(&self) -> Option<Instant> {
        if !self.kex_clock_runs() {
            return None;
        }
        // A key exchange whose time has not started yet starts it at the
        // next `poll_event`: by then at the latest.
        self.kex_started
            .unwrap_or(self.last_now)
            .checked_add(KEX_TIMEOUT)
    }

    /// Starts the time of a key exchange in flight again at `now`
    /// ([`KEX_TIMEOUT`]). For a caller that did not read from the server
    /// for a while for reasons of its own (its consumer was slow): the
    /// server cannot have completed a key exchange whose messages were
    /// not read. Does nothing while no key exchange runs.
    pub fn restart_kex_deadline(&mut self, now: Instant) {
        self.last_now = now;
        if self.kex_clock_runs() {
            self.kex_started = Some(now);
        }
    }

    /// Whether a key exchange is in flight and it is the server's turn:
    /// not while the caller decides about the host key.
    fn kex_clock_runs(&self) -> bool {
        self.failed.is_none() && !matches!(self.kex, Kex::Idle | Kex::AwaitDecision(_))
    }

    /// Fails when the key exchange in flight has run out of time. Called
    /// when no input is left to process, so that what the server sent in
    /// time counts even if it is looked at late.
    fn check_kex_deadline(&self, now: Instant) -> TransportResult<()> {
        match self.kex_started {
            Some(started)
                if self.kex_clock_runs()
                    && now.saturating_duration_since(started) >= KEX_TIMEOUT =>
            {
                Err(kex_failed(format!(
                    "the key exchange did not complete within {} s",
                    KEX_TIMEOUT.as_secs()
                )))
            }
            _ => Ok(()),
        }
    }

    /// Whether the server is between its `SSH_MSG_KEXINIT` and its
    /// `SSH_MSG_NEWKEYS` of a key exchange after the first.
    fn server_in_rekey(&self) -> bool {
        !self.initial_kex
            && matches!(
                self.kex,
                Kex::Running(_) | Kex::AwaitDecision(_) | Kex::AwaitNewKeys(_)
            )
    }

    /// Whether the caller owes a decision about the host key.
    pub fn is_awaiting_host_key_decision(&self) -> bool {
        matches!(self.kex, Kex::AwaitDecision(_))
    }

    /// Whether the keys are due for replacement: a byte or packet limit
    /// of [`Config`] is reached in either direction, or (once
    /// authenticated) the time since the last key exchange. False while
    /// a key exchange is running and before the first one is done.
    /// [`Self::poll_event`] and [`Self::send_payload`] start the key
    /// exchange themselves; this is for a caller that wants to know.
    pub fn needs_rekey(&self, now: Instant) -> bool {
        if !self.rekey_possible() {
            return false;
        }
        self.counters_due()
            || self
                .rekey_deadline()
                .is_some_and(|deadline| now >= deadline)
    }

    /// When the time limit will ask for a key exchange: the moment to
    /// call [`Self::poll_event`] again if nothing else happens. `None`
    /// before authentication, without a time limit, and while a key
    /// exchange runs.
    pub fn rekey_deadline(&self) -> Option<Instant> {
        if !self.rekey_possible() || !self.authenticated {
            return None;
        }
        self.rekey_after
            .and_then(|after| self.last_kex.checked_add(after))
    }

    fn rekey_possible(&self) -> bool {
        matches!(self.kex, Kex::Idle) && !self.initial_kex && self.failed.is_none()
    }

    fn counters_due(&self) -> bool {
        self.sent_bytes >= self.rekey_bytes
            || self.recv_bytes >= self.rekey_bytes
            || self.sent_packets >= self.rekey_packets
            || self.recv_packets >= self.rekey_packets
    }

    /// Starts a key exchange now (RFC 4253, section 9), unless one is
    /// running or the first one is not done, in which case nothing
    /// happens.
    pub fn rekey(&mut self) -> TransportResult<()> {
        self.check_usable()?;
        if self.rekey_possible() {
            let result = self.start_rekey();
            return result.map_err(|e| self.fail(e));
        }
        Ok(())
    }

    fn start_rekey(&mut self) -> TransportResult<()> {
        let client_kexinit = self.send_kexinit(false)?;
        self.kex = Kex::Sent { client_kexinit };
        // Not every way here has a clock: the next `poll_event` starts
        // the time of this key exchange.
        self.kex_started = None;
        Ok(())
    }

    /// Says that user authentication succeeded. From here on
    /// `zlib@openssh.com`, if negotiated, compresses (OpenSSH's
    /// `PROTOCOL`, section 1.2), and the time limit of [`Config`] counts.
    ///
    /// The transport calls this itself when it hands out
    /// `SSH_MSG_USERAUTH_SUCCESS`, so that the very next packet from the
    /// server is inflated whatever the caller does; calling it again is
    /// harmless. Do not send anything between the last authentication
    /// request and its answer: the server inflates what follows its
    /// `SSH_MSG_USERAUTH_SUCCESS`.
    pub fn set_authenticated(&mut self) {
        if self.authenticated {
            return;
        }
        self.authenticated = true;
        if self.compression_out == Compression::ZlibOpenssh && self.compressor.is_none() {
            self.compressor = Some(SshCompressor::new(self.compression_level));
        }
        if self.compression_in == Compression::ZlibOpenssh && self.decompressor.is_none() {
            self.decompressor = Some(SshDecompressor::new());
        }
    }

    /// Whether [`Self::set_authenticated`] has happened.
    pub fn is_authenticated(&self) -> bool {
        self.authenticated
    }

    // ----- failing -------------------------------------------------------

    fn check_usable(&self) -> TransportResult<()> {
        match &self.failed {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    /// Makes `error` final. If it carries a reason code, the server is
    /// told with `SSH_MSG_DISCONNECT` (RFC 4253, section 11.1); after
    /// that nothing more is sent or accepted.
    fn fail(&mut self, error: TransportError) -> TransportError {
        if self.failed.is_some() {
            return error;
        }
        if error.kind() != TransportErrorKind::Disconnected
            && let Some(reason) = error.reason()
        {
            let payload = negotiate::build_disconnect(reason.0, error.message());
            // Best effort: the connection is going down anyway.
            let _ = self.write_packet(&payload);
        }
        wipe(&mut self.queued);
        self.held_cost = 0;
        self.failed = Some(error.clone());
        error
    }

    /// Sends `SSH_MSG_DISCONNECT` with `reason` and `description` (plain
    /// text of ours; the language tag is empty) and closes the transport:
    /// [`Self::output`] holds the message, every later call fails with
    /// [`TransportErrorKind::Closed`], and input is no longer looked at
    /// (RFC 4253, section 11.1: "The sender MUST NOT send or receive any
    /// data after this message"). Payloads still held back by a key
    /// exchange are dropped.
    pub fn disconnect(
        &mut self,
        reason: DisconnectReason,
        description: &str,
    ) -> TransportResult<()> {
        self.check_usable()?;
        let payload = negotiate::build_disconnect(reason.0, description);
        let written = self.write_packet(&payload);
        wipe(&mut self.queued);
        self.held_cost = 0;
        self.failed = Some(
            TransportError::new(TransportErrorKind::Closed, "the transport was closed")
                .with_reason(reason),
        );
        written
    }

    // ----- sending -------------------------------------------------------

    /// The payload of our `SSH_MSG_KEXINIT`, written to the output with
    /// the keys in force.
    fn send_kexinit(&mut self, first: bool) -> TransportResult<Vec<u8>> {
        // RFC 4253, 7.1: a fresh random cookie in every KEXINIT.
        let mut cookie = [0u8; 16];
        self.random.fill(&mut cookie)?;
        let payload = negotiate::build_kexinit(&self.preferences, cookie, first);
        self.write_packet(&payload)?;
        Ok(payload)
    }

    /// Compresses, pads, authenticates and encrypts one payload into the
    /// output buffer with the keys in force.
    fn write_packet(&mut self, payload: &[u8]) -> TransportResult<()> {
        let start = self.out.len();
        // Room for the whole packet before any of the payload is in the
        // buffer, so that the buffer does not move (and free a block as
        // it is) while it holds plaintext. The deflater's output is at
        // most the payload in stored blocks (a stored block is always
        // one of its candidates): five bytes for each block, the zlib
        // header and the empty block of the flush. An eighth and 256
        // bytes is far more than that.
        let body = match self.compressor {
            Some(_) => payload
                .len()
                .saturating_add(payload.len() / 8)
                .saturating_add(DEFLATE_SLACK),
            None => payload.len(),
        };
        self.out.reserve(
            HEADER_LEN
                .saturating_add(body)
                .saturating_add(MAX_TRAILER_LEN),
        );
        self.out.extend_from_slice(&[0; HEADER_LEN]);
        match &mut self.compressor {
            Some(compressor) => {
                if compressor.compress(payload, &mut self.out).is_err() {
                    wipe_tail(&mut self.out, start);
                    return Err(crypto("compressing a payload failed"));
                }
            }
            None => self.out.extend_from_slice(payload),
        }
        // There already, unless the deflater wrote more than expected.
        grow_wiping(&mut self.out, start + HEADER_LEN, MAX_TRAILER_LEN);
        self.seal_packet(start)
    }

    /// Finishes the packet whose header space and payload are at
    /// `out[start..]`. If that fails, nothing of the packet stays in the
    /// output buffer: what is there is still plaintext, and the output
    /// is written to the socket as far as it goes when a connection
    /// ends.
    fn seal_packet(&mut self, start: usize) -> TransportResult<()> {
        let sealed = self.seal_in_place(start);
        if sealed.is_err() {
            wipe_tail(&mut self.out, start);
        }
        sealed
    }

    fn seal_in_place(&mut self, start: usize) -> TransportResult<()> {
        if self.sent_packets >= HARD_PACKET_LIMIT {
            return Err(TransportError::new(
                TransportErrorKind::RekeyOverdue,
                "the keys have protected 2^32 - 1 packets and no key exchange completed",
            ));
        }
        let payload_len = self.out.len().saturating_sub(start + HEADER_LEN);
        let padding_len = self.sealer.padding_len(payload_len);
        // RFC 4253, 6: "The padding SHOULD consist of random bytes".
        // Before the first NEWKEYS nothing is secret and it is zero, as
        // OpenSSH's is.
        let padding = if self.sealer.is_encrypted() {
            self.padding.take(padding_len, self.random.as_mut())?
        } else {
            ZERO_PADDING
                .get(..padding_len)
                .ok_or_else(|| crypto("padding longer than a block"))?
        };
        self.sealer
            .seal(&mut self.out, start, self.send_sequence, padding)?;
        self.send_sequence = self.send_sequence.wrapping_add(1);
        self.sent_packets += 1;
        self.sent_bytes += (self.out.len() - start) as u64;
        Ok(())
    }

    fn check_payload(&self, payload: &[u8]) -> TransportResult<()> {
        let number = *payload
            .first()
            .ok_or_else(|| usage("a payload has at least the message number"))?;
        // Messages the transport owns are not the caller's to send.
        let owned = !matches!(number, msg::SERVICE_REQUEST | msg::SERVICE_ACCEPT)
            && (number < 50 || matches!(number, msg::PING | msg::PONG));
        if owned {
            return Err(usage(format!(
                "message {number} belongs to the transport layer"
            )));
        }
        if payload.len() > self.max_send_payload {
            return Err(usage(format!(
                "a payload of {} bytes; the limit is {}",
                payload.len(),
                self.max_send_payload
            )));
        }
        Ok(())
    }

    /// Holds a payload back until our `SSH_MSG_NEWKEYS` is out. Returns
    /// whether it fits under [`MAX_HELD_PAYLOAD_BYTES`]; if not, nothing
    /// was taken.
    #[must_use]
    fn queue(&mut self, payload: &[u8]) -> bool {
        let Ok(len) = u32::try_from(payload.len()) else {
            return false;
        };
        let cost = payload.len().saturating_add(HELD_PAYLOAD_OVERHEAD);
        if cost > MAX_HELD_PAYLOAD_BYTES.saturating_sub(self.held_cost) {
            return false;
        }
        self.held_cost += cost;
        // Not `Vec`'s own growth: that would free the old buffer unwiped.
        grow_wiping(&mut self.queued, 0, payload.len().saturating_add(4));
        self.queued.extend_from_slice(&len.to_be_bytes());
        self.queued.extend_from_slice(payload);
        true
    }

    /// Sends one message of the caller's: `SSH_MSG_SERVICE_REQUEST` (5),
    /// `SSH_MSG_SERVICE_ACCEPT` (6) or a message from 50 upward. The
    /// first byte of `payload` is the message number.
    ///
    /// The packet is in [`Self::output`] when this returns, unless a key
    /// exchange is in flight on the sending side (or the first one is
    /// not done): then the payload is held back, in order, and goes out
    /// right after our `SSH_MSG_NEWKEYS` (RFC 4253, section 7.1: only
    /// key exchange messages may be sent in between). When a byte or
    /// packet limit is reached the transport starts a key exchange here.
    ///
    /// A payload the transport owns, an empty one, one longer than
    /// [`Config::max_send_payload`] and one that would have to be held
    /// back beyond [`MAX_HELD_PAYLOAD_BYTES`] are
    /// [`TransportErrorKind::Usage`]; that error is not final and
    /// nothing was sent or kept.
    pub fn send_payload(&mut self, payload: &[u8]) -> TransportResult<()> {
        self.check_usable()?;
        self.check_payload(payload)?;
        if self.is_holding_payloads() {
            if !self.queue(payload) {
                return Err(usage(format!(
                    "a key exchange is in flight and already holds back {} bytes of payloads; \
                     the limit is {MAX_HELD_PAYLOAD_BYTES}",
                    self.held_cost
                )));
            }
            return Ok(());
        }
        let result = self.write_packet(payload).and_then(|()| self.after_send());
        result.map_err(|e| self.fail(e))
    }

    /// [`Self::send_payload`] for a payload that is built on the spot:
    /// `build` appends it to the buffer it is given. Without compression
    /// and outside a key exchange that buffer is the output buffer
    /// itself, so the payload is written once and encrypted where it
    /// lies.
    ///
    /// `build` need not reserve anything, and cannot leave plaintext in
    /// freed memory whatever it appends: see [`PayloadBuf`]. A payload
    /// that is refused (too long, empty, a message of the transport's)
    /// is wiped where it was written.
    pub fn send_payload_with(
        &mut self,
        build: impl FnOnce(&mut PayloadBuf<'_>),
    ) -> TransportResult<()> {
        self.check_usable()?;
        if self.is_holding_payloads() || self.compressor.is_some() {
            let mut scratch = std::mem::take(&mut self.scratch);
            build(&mut PayloadBuf {
                buf: &mut scratch,
                start: 0,
                tail: 0,
            });
            let result = self.send_payload(&scratch);
            // The payload has been copied to where it waits, or went
            // through the deflater: this copy is not needed any more.
            wipe(&mut scratch);
            self.scratch = scratch;
            return result;
        }
        let start = self.out.len();
        // Nothing in the output is plaintext yet: it may grow as it likes.
        self.out.extend_from_slice(&[0; HEADER_LEN]);
        let payload_start = start + HEADER_LEN;
        build(&mut PayloadBuf {
            buf: &mut self.out,
            start: payload_start,
            tail: MAX_TRAILER_LEN,
        });
        let checked = match self.out.get(payload_start..) {
            Some(payload) => self.check_payload(payload),
            None => Err(usage("the payload was not appended")),
        };
        if let Err(e) = checked {
            wipe_tail(&mut self.out, start);
            return Err(e);
        }
        // The room for padding and MAC is there after every append of
        // the builder; this is for a transport that is changed one day
        // and must not move the plaintext then either.
        grow_wiping(&mut self.out, payload_start, MAX_TRAILER_LEN);
        let result = self.seal_packet(start).and_then(|()| self.after_send());
        result.map_err(|e| self.fail(e))
    }

    /// Starts a key exchange when a counter asks for one.
    fn after_send(&mut self) -> TransportResult<()> {
        if self.rekey_possible() && self.counters_due() {
            self.start_rekey()?;
        }
        Ok(())
    }

    /// A message of the transport layer itself (1 to 4): allowed during
    /// a key exchange too (RFC 4253, section 7.1).
    fn send_transport_message(&mut self, payload: &[u8]) -> TransportResult<()> {
        self.check_usable()?;
        let result = self.write_packet(payload);
        result.map_err(|e| self.fail(e))
    }

    /// Sends `SSH_MSG_IGNORE` with `data` (RFC 4253, section 11.2). Not
    /// before the first key exchange is done: under strict key exchange
    /// the server would end the connection.
    pub fn send_ignore(&mut self, data: &[u8]) -> TransportResult<()> {
        // A final error comes before any complaint about this call.
        self.check_usable()?;
        if !self.newkeys_sent {
            return Err(usage(
                "SSH_MSG_IGNORE before the first key exchange is done",
            ));
        }
        if data.len() + 5 > self.max_send_payload {
            return Err(usage("the data of SSH_MSG_IGNORE is too long"));
        }
        let mut payload = Vec::with_capacity(5 + data.len());
        payload.push(msg::IGNORE);
        payload.extend_from_slice(&(data.len() as u32).to_be_bytes());
        payload.extend_from_slice(data);
        self.send_transport_message(&payload)
    }

    /// Sends `SSH_MSG_UNIMPLEMENTED` for the packet with this sequence
    /// number (RFC 4253, section 11.4): the answer to a message from 50
    /// upward that the caller does not recognise. The transport answers
    /// the unrecognised messages below 50 itself.
    pub fn send_unimplemented(&mut self, sequence: u32) -> TransportResult<()> {
        let mut payload = [msg::UNIMPLEMENTED, 0, 0, 0, 0];
        if let Some(number) = payload.get_mut(1..) {
            number.copy_from_slice(&sequence.to_be_bytes());
        }
        self.send_transport_message(&payload)
    }

    // ----- the host key decision ----------------------------------------

    /// Accepts the host key of [`Event::HostKey`]: `SSH_MSG_NEWKEYS` goes
    /// out, the new keys take over the sending direction, and payloads
    /// held back are sent. [`TransportErrorKind::Usage`] when no decision
    /// is pending.
    pub fn accept_host_key(&mut self) -> TransportResult<()> {
        self.check_usable()?;
        match std::mem::replace(&mut self.kex, Kex::Idle) {
            Kex::AwaitDecision(finished) => {
                let result = self.install_outgoing(*finished);
                result.map_err(|e| self.fail(e))
            }
            other => {
                self.kex = other;
                Err(usage("no host key decision is pending"))
            }
        }
    }

    /// Rejects the host key of [`Event::HostKey`]: the server is told
    /// with `SSH_MSG_DISCONNECT` and reason
    /// `HOST_KEY_NOT_VERIFIABLE`, the keys of this exchange are dropped
    /// unused, and the connection is dead. Returns the error that every
    /// later call returns too. `description` is ours, for the server's
    /// log and the error message.
    pub fn reject_host_key(&mut self, description: &str) -> TransportError {
        if let Some(e) = &self.failed {
            return e.clone();
        }
        self.kex = Kex::Idle;
        self.fail(
            TransportError::new(
                TransportErrorKind::HostKeyRejected,
                format!("the server's host key was rejected: {description}"),
            )
            .with_reason(DisconnectReason::HOST_KEY_NOT_VERIFIABLE),
        )
    }

    /// Sends `SSH_MSG_NEWKEYS` with the old keys and switches the sending
    /// direction to the new ones (RFC 4253, section 7.3).
    fn install_outgoing(&mut self, finished: Finished) -> TransportResult<()> {
        let Finished {
            chosen,
            sealer,
            opener,
            host_key,
            exchange_hash,
        } = finished;
        if self.session_id.is_none() {
            self.session_id = Some(exchange_hash);
        }
        self.accepted_host_key = Some(host_key);
        self.write_packet(&[msg::NEWKEYS])?;
        self.sealer = sealer;
        self.sent_packets = 0;
        self.sent_bytes = 0;
        if self.strict {
            // OpenSSH PROTOCOL 1.10: "After sending or receiving a
            // SSH2_MSG_NEWKEYS message, reset the packet sequence number
            // to zero."
            self.send_sequence = 0;
        }
        // RFC 4253, 6.2: a new compression context after each key
        // exchange.
        self.compression_out = chosen.compression_c2s;
        self.compressor = match chosen.compression_c2s {
            Compression::Zlib => Some(SshCompressor::new(self.compression_level)),
            Compression::ZlibOpenssh if self.authenticated => {
                Some(SshCompressor::new(self.compression_level))
            }
            _ => None,
        };
        self.newkeys_sent = true;
        self.kex = Kex::AwaitNewKeys(Box::new(Incoming { chosen, opener }));
        // RFC 4253, 9: what was held back goes out under the new keys.
        let mut queued = std::mem::take(&mut self.queued);
        self.held_cost = 0;
        let mut reader = Reader::new(&queued);
        let mut result = Ok(());
        while !reader.is_empty() && result.is_ok() {
            result = match reader.string() {
                Ok(payload) => self.write_packet(payload),
                Err(_) => Err(crypto("the queue of held payloads is damaged")),
            };
        }
        // The payloads are in the output now, encrypted: this copy of
        // their plaintext is wiped. A small allocation is kept for the
        // next key exchange; a large one is dropped (and wiped by that).
        if queued.capacity() <= RECV_BUFFER_LEN {
            wipe(&mut queued);
            self.queued = queued;
        }
        result
    }

    // ----- events --------------------------------------------------------

    /// The next event that the bytes received so far give, or `None`
    /// when more bytes are needed (or a host key decision is pending, or
    /// output has to be written first: [`Self::is_input_paused`]).
    /// Call it until it returns `None` after every read, and after
    /// [`Self::rekey_deadline`] or [`Self::kex_deadline`] has passed.
    ///
    /// Handling input can produce output (key exchange messages, a reply
    /// to an unrecognised message), so look at [`Self::output`] after a
    /// round of events.
    ///
    /// An error is final and is returned again by every later call. If
    /// it was the server that erred, [`Self::output`] holds the
    /// `SSH_MSG_DISCONNECT` that says so; send it, then close the socket.
    pub fn poll_event(&mut self, now: Instant) -> TransportResult<Option<Event<'_>>> {
        self.check_usable()?;
        let raw = match self.step(now) {
            Ok(raw) => raw,
            Err(e) => return Err(self.fail(e)),
        };
        let event = match raw {
            None => return Ok(None),
            Some(Raw::PreIdentificationLine(range)) => {
                Event::PreIdentificationLine(self.inbuf.get(range).unwrap_or_default())
            }
            Some(Raw::HostKey) => match &self.kex {
                Kex::AwaitDecision(finished) => Event::HostKey {
                    key: &finished.host_key,
                    algorithm: finished.chosen.host_key,
                },
                _ => return Ok(None),
            },
            Some(Raw::KexDone) => Event::KexDone,
            Some(Raw::ExtInfo) => Event::ExtInfo,
            Some(Raw::Unimplemented(sequence)) => Event::Unimplemented { sequence },
            Some(Raw::Payload {
                sequence,
                range,
                source,
            }) => Event::Payload {
                sequence,
                payload: self.buffer_of(source).get(range).unwrap_or_default(),
            },
            Some(Raw::Debug {
                always_display,
                range,
                source,
            }) => Event::Debug {
                always_display,
                message: self.buffer_of(source).get(range).unwrap_or_default(),
            },
        };
        Ok(Some(event))
    }

    fn buffer_of(&self, source: Source) -> &[u8] {
        match source {
            Source::Received => &self.inbuf,
            Source::Inflated => &self.inflated,
        }
    }

    fn step(&mut self, now: Instant) -> TransportResult<Option<Raw>> {
        self.last_now = now;
        loop {
            if matches!(self.kex, Kex::AwaitDecision(_)) || self.is_input_paused() {
                return Ok(None);
            }
            if self.server_id.is_none() {
                match self.read_identification()? {
                    Some(Some(line)) => return Ok(Some(Raw::PreIdentificationLine(line))),
                    Some(None) => continue,
                    None => {
                        self.check_kex_deadline(now)?;
                        return Ok(None);
                    }
                }
            }
            if self.needs_rekey(now) {
                self.start_rekey()?;
            }
            if self.kex_started.is_none() && self.kex_clock_runs() {
                // A key exchange that was started without a clock, or
                // whose host key the caller has just accepted.
                self.kex_started = Some(now);
            }
            let available = self
                .inbuf
                .get_mut(self.in_start..self.in_end)
                .ok_or_else(|| crypto("receive buffer cursors are out of order"))?;
            let (wire_len, payload) =
                match self
                    .opener
                    .open(available, self.recv_sequence, self.max_packet_length)?
                {
                    Opened::NeedMore(need) => {
                        self.in_need = need;
                        // Everything the server sent in time has been
                        // looked at: now the deadline counts.
                        self.check_kex_deadline(now)?;
                        return Ok(None);
                    }
                    Opened::Packet { wire_len, payload } => (wire_len, payload),
                };
            self.in_need = 0;
            let sequence = self.recv_sequence;
            if self.strict && self.initial_kex && sequence == u32::MAX {
                return Err(kex_failed(
                    "the sequence number wrapped during the first key exchange",
                ));
            }
            self.recv_sequence = sequence.wrapping_add(1);
            if self.recv_packets >= HARD_PACKET_LIMIT {
                return Err(TransportError::new(
                    TransportErrorKind::RekeyOverdue,
                    "the server's keys have protected 2^32 - 1 packets and no key exchange completed",
                ));
            }
            self.recv_packets += 1;
            self.recv_bytes += wire_len as u64;
            let mut range = self.in_start + payload.start..self.in_start + payload.end;
            self.in_start += wire_len;
            if self.in_start == self.in_end {
                // The bytes stay where they are until the next read.
                self.in_start = 0;
                self.in_end = 0;
            }
            let dropped = std::mem::take(&mut self.drop_next_packet);
            if dropped && self.decompressor.is_none() {
                // RFC 4253, 7: the packet of a wrong guess is ignored.
                continue;
            }
            let mut source = Source::Received;
            if let Some(decompressor) = &mut self.decompressor {
                self.inflated.clear();
                let packed = self
                    .inbuf
                    .get(range.clone())
                    .ok_or_else(|| crypto("payload outside the receive buffer"))?;
                decompressor
                    .decompress(packed, &mut self.inflated, self.max_inflated_payload)
                    .map_err(|e| {
                        TransportError::new(
                            TransportErrorKind::Compression,
                            format!("a payload does not decompress: {e}"),
                        )
                        .with_reason(DisconnectReason::COMPRESSION_ERROR)
                    })?;
                if dropped {
                    // Ignored, but not skipped: the packet is part of the
                    // deflate stream, and what follows refers back to it.
                    continue;
                }
                if self.inflated.is_empty() {
                    return Err(protocol("a packet with an empty payload"));
                }
                range = 0..self.inflated.len();
                source = Source::Inflated;
            }
            // The handlers need the payload and the rest of `self` at
            // once: lend the buffer out for the call (a pointer swap).
            let buffer = match source {
                Source::Received => std::mem::take(&mut self.inbuf),
                Source::Inflated => std::mem::take(&mut self.inflated),
            };
            let outcome = match buffer.get(range.clone()) {
                Some(payload) => self.handle(sequence, payload, now),
                None => Err(crypto("payload outside its buffer")),
            };
            match source {
                Source::Received => self.inbuf = buffer,
                Source::Inflated => self.inflated = buffer,
            }
            match outcome? {
                Outcome::Continue => {}
                Outcome::Deliver => {
                    return Ok(Some(Raw::Payload {
                        sequence,
                        range,
                        source,
                    }));
                }
                Outcome::Event(raw) => return Ok(Some(raw)),
                Outcome::Debug(always_display, message) => {
                    return Ok(Some(Raw::Debug {
                        always_display,
                        range: range.start + message.start..range.start + message.end,
                        source,
                    }));
                }
            }
        }
    }

    /// Reads one line of the identification exchange. `Some(Some(range))`
    /// is a line before the identification string, `Some(None)` the
    /// identification string itself, `None` an incomplete line.
    #[allow(clippy::option_option)]
    fn read_identification(&mut self) -> TransportResult<Option<Option<Range<usize>>>> {
        let available = self
            .inbuf
            .get(self.in_start..self.in_end)
            .unwrap_or_default();
        let (text, consumed, is_identification) =
            match ident::next_line(available, self.pre_identification_bytes)? {
                ident::Line::Incomplete => return Ok(None),
                ident::Line::Other { text, consumed } => (text, consumed, false),
                ident::Line::Identification { text, consumed } => (text, consumed, true),
            };
        let range = self.in_start + text.start..self.in_start + text.end;
        self.in_start += consumed;
        if self.in_start == self.in_end {
            self.in_start = 0;
            self.in_end = 0;
        }
        if is_identification {
            self.server_id = Some(self.inbuf.get(range).unwrap_or_default().to_vec());
            Ok(Some(None))
        } else {
            self.pre_identification_bytes += consumed;
            Ok(Some(Some(range)))
        }
    }

    /// An error for a message that may not come now. During the first
    /// key exchange under strict key exchange that is a failed key
    /// exchange (OpenSSH's `PROTOCOL`, section 1.10), otherwise a
    /// protocol error.
    fn unexpected(&self, what: &str) -> TransportError {
        if self.strict && self.initial_kex {
            kex_failed(format!(
                "{what} during the first key exchange (strict key exchange)"
            ))
        } else {
            protocol(what.to_owned())
        }
    }

    fn handle(&mut self, sequence: u32, payload: &[u8], now: Instant) -> TransportResult<Outcome> {
        let number = *payload
            .first()
            .ok_or_else(|| protocol("a packet with an empty payload"))?;
        // Strict key exchange: between the identification strings and the
        // server's first NEWKEYS nothing but the key exchange itself may
        // arrive. Whether the server is strict is known from its KEXINIT
        // on; a packet in front of that KEXINIT is caught by its
        // sequence number.
        let strict_initial = self.strict && self.initial_kex;
        match number {
            msg::DISCONNECT => {
                let mut r = Reader::new(payload.get(1..).unwrap_or_default());
                // Some servers leave out the language tag or more; what
                // is there is used.
                let reason = r.u32().unwrap_or(0);
                let description = r.string().unwrap_or_default();
                let kept = description
                    .get(..MAX_DISCONNECT_DESCRIPTION)
                    .unwrap_or(description);
                Err(TransportError::disconnected(DisconnectReason(reason), kept))
            }
            msg::IGNORE | msg::DEBUG | msg::UNIMPLEMENTED if strict_initial => {
                Err(self.unexpected("a message that is not part of the key exchange"))
            }
            msg::IGNORE => Ok(Outcome::Continue),
            msg::DEBUG => {
                let mut r = Reader::new(payload.get(1..).unwrap_or_default());
                // A malformed SSH_MSG_DEBUG is dropped: it must never
                // end a connection.
                let (Ok(always_display), Ok(message)) = (r.u8(), r.string()) else {
                    return Ok(Outcome::Continue);
                };
                // 1 for the number, 1 for the boolean, 4 for the length.
                Ok(Outcome::Debug(always_display != 0, 6..6 + message.len()))
            }
            msg::UNIMPLEMENTED => {
                let mut r = Reader::new(payload.get(1..).unwrap_or_default());
                match r.u32() {
                    Ok(rejected) if r.is_empty() => {
                        Ok(Outcome::Event(Raw::Unimplemented(rejected)))
                    }
                    _ => Err(protocol("malformed SSH_MSG_UNIMPLEMENTED")),
                }
            }
            msg::KEXINIT => self.on_kexinit(sequence, payload, now),
            msg::NEWKEYS => self.on_newkeys(payload, now),
            msg::KEX_FIRST..=msg::KEX_LAST => {
                match std::mem::replace(&mut self.kex, Kex::Idle) {
                    Kex::Running(exchange) => self.on_kex_message(number, payload, *exchange),
                    other => {
                        self.kex = other;
                        if self.initial_kex {
                            return Err(self.unexpected("a key exchange message out of order"));
                        }
                        // RFC 4253, 12: without a running method the
                        // numbers 30 to 49 mean nothing.
                        self.send_unimplemented(sequence)?;
                        Ok(Outcome::Continue)
                    }
                }
            }
            msg::EXT_INFO => {
                if self.initial_kex || !matches!(self.kex, Kex::Idle) {
                    return Err(self.unexpected("SSH_MSG_EXT_INFO during a key exchange"));
                }
                let sig_algs = negotiate::parse_ext_info(payload)?;
                if self.authenticated {
                    // RFC 8308, 2.4: the server's opportunities are over.
                    return Ok(Outcome::Continue);
                }
                // RFC 8308, 2.4: a later one replaces the earlier one as
                // a whole.
                self.server_sig_algs = sig_algs;
                Ok(Outcome::Event(Raw::ExtInfo))
            }
            msg::PING => {
                if self.initial_kex {
                    return Err(
                        self.unexpected("SSH2_MSG_PING before the first key exchange is done")
                    );
                }
                let mut r = Reader::new(payload.get(1..).unwrap_or_default());
                if self.server_in_rekey() {
                    return Err(forbidden_in_rekey(number));
                }
                let data = match r.string() {
                    Ok(data) if r.is_empty() => data,
                    _ => return Err(protocol("malformed SSH2_MSG_PING")),
                };
                // OpenSSH PROTOCOL 1.9: the reply copies the data;
                // replies are sent in order, after NEWKEYS when a key
                // exchange is running. That is the time between our
                // KEXINIT and the server's, when its messages are still
                // in flight; what can wait is limited (OpenSSH, since
                // CVE-2025-26466, does not answer a ping then at all).
                let mut pong = Vec::with_capacity(5 + data.len());
                pong.push(msg::PONG);
                pong.extend_from_slice(&(data.len() as u32).to_be_bytes());
                pong.extend_from_slice(data);
                if self.is_holding_payloads() {
                    if !self.queue(&pong) {
                        return Err(protocol(format!(
                            "the replies to SSH2_MSG_PING that wait for the key exchange to \
                             complete exceed {MAX_HELD_PAYLOAD_BYTES} bytes"
                        )));
                    }
                } else {
                    self.write_packet(&pong)?;
                }
                Ok(Outcome::Continue)
            }
            msg::PONG => {
                if self.initial_kex {
                    return Err(
                        self.unexpected("SSH2_MSG_PONG before the first key exchange is done")
                    );
                }
                if self.server_in_rekey() {
                    return Err(forbidden_in_rekey(number));
                }
                Ok(Outcome::Continue)
            }
            msg::SERVICE_REQUEST | msg::SERVICE_ACCEPT | 50..=255 => {
                if self.initial_kex {
                    return Err(self.unexpected(
                        "a message of a higher layer before the first key exchange is done",
                    ));
                }
                if self.server_in_rekey() {
                    return Err(forbidden_in_rekey(number));
                }
                if number == msg::USERAUTH_SUCCESS {
                    // The next packet from the server is compressed if
                    // zlib@openssh.com was negotiated.
                    self.set_authenticated();
                }
                Ok(Outcome::Deliver)
            }
            _ => {
                // RFC 4253, 11.4: an unrecognised message is answered
                // with SSH_MSG_UNIMPLEMENTED and otherwise ignored.
                if strict_initial {
                    return Err(self.unexpected("an unrecognised message"));
                }
                self.send_unimplemented(sequence)?;
                Ok(Outcome::Continue)
            }
        }
    }

    fn on_kexinit(
        &mut self,
        sequence: u32,
        payload: &[u8],
        now: Instant,
    ) -> TransportResult<Outcome> {
        let client_kexinit = match std::mem::replace(&mut self.kex, Kex::Idle) {
            // RFC 4253, 9: the server starts a key exchange; we answer
            // with our KEXINIT before anything else.
            Kex::Idle if !self.initial_kex => {
                self.kex_started = Some(now);
                self.send_kexinit(false)?
            }
            Kex::Sent { client_kexinit } => client_kexinit,
            other => {
                self.kex = other;
                return Err(self.unexpected("SSH_MSG_KEXINIT during a key exchange"));
            }
        };
        let server = ServerKexInit::parse(payload)?;
        if self.initial_kex {
            // OpenSSH PROTOCOL 1.10: the markers count in the first
            // KEXINIT only.
            self.strict = server.kex.contains(KEX_STRICT_S);
            if self.strict && sequence != 0 {
                return Err(kex_failed(
                    "strict key exchange: SSH_MSG_KEXINIT was not the server's first packet",
                ));
            }
        }
        let chosen = negotiate::negotiate(&self.preferences, &server)?;
        self.drop_next_packet = chosen.drop_guessed_packet;
        let failed = |e: crate::Error| kex_failed(format!("{}: {}", chosen.kex, e.message()));
        let key_bits = chosen.key_material_len() * 8;
        let (init, step) = match chosen.kex {
            Method::MlKem768X25519Sha256 => {
                let client = MlKem768X25519Client::new().map_err(failed)?;
                (
                    encode_init(client.c_init()).map_err(failed)?,
                    Step::MlKem(client),
                )
            }
            Method::Curve25519Sha256
            | Method::Curve25519Sha256Libssh
            | Method::EcdhSha2Nistp256
            | Method::EcdhSha2Nistp384
            | Method::EcdhSha2Nistp521 => {
                let client = EcdhClient::new(chosen.kex).map_err(failed)?;
                (
                    encode_init(client.public_key()).map_err(failed)?,
                    Step::Ecdh(client),
                )
            }
            Method::DhGroupExchangeSha256 => {
                // What OpenSSH's client asks for: a group sized for the
                // key material the ciphers take.
                let request = GexRequest::for_security_bits(key_bits as u32);
                (dh::gex_request(request), Step::GexGroup(request))
            }
            method => {
                let group = dh::fixed_group(method)
                    .ok_or_else(|| kex_failed(format!("{method} has no group")))?;
                let client = DhClient::generate(group, key_bits).map_err(failed)?;
                (
                    dh::kexdh_init(client.e()).map_err(failed)?,
                    Step::Dh(client),
                )
            }
        };
        self.write_packet(&init)?;
        self.kex = Kex::Running(Box::new(Exchange {
            chosen,
            client_kexinit,
            server_kexinit: payload.to_vec(),
            step,
        }));
        Ok(Outcome::Continue)
    }

    fn on_kex_message(
        &mut self,
        number: u8,
        payload: &[u8],
        exchange: Exchange,
    ) -> TransportResult<Outcome> {
        let Exchange {
            chosen,
            client_kexinit,
            server_kexinit,
            step,
        } = exchange;
        let method = chosen.kex;
        let failed = |e: crate::Error| kex_failed(format!("{method}: {}", e.message()));
        let server_id = self.server_id.clone().unwrap_or_default();
        let transcript = |host_key| Transcript {
            client_id: &self.client_id,
            server_id: &server_id,
            client_kexinit: &client_kexinit,
            server_kexinit: &server_kexinit,
            host_key,
        };
        // (K_S, signature, K, H)
        let (host_key, signature, k, h): (&[u8], &[u8], SharedSecret, Secret) = match (step, number)
        {
            (Step::Ecdh(client), crate::kex::SSH_MSG_KEX_REPLY_STRING) => {
                let reply = Reply::parse(payload).map_err(failed)?;
                let public = client.public_key().to_vec();
                let k = client.finish(reply.server_value).map_err(failed)?;
                let h = ecdh::exchange_hash(
                    method,
                    &transcript(reply.host_key),
                    &public,
                    reply.server_value,
                    &k,
                )
                .map_err(failed)?;
                (reply.host_key, reply.signature, k, h)
            }
            (Step::MlKem(client), crate::kex::SSH_MSG_KEX_REPLY_STRING) => {
                let reply = Reply::parse(payload).map_err(failed)?;
                let c_init = client.c_init().to_vec();
                let k = client.finish(reply.server_value).map_err(failed)?;
                let h = hybrid_mlkem::exchange_hash(
                    &transcript(reply.host_key),
                    &c_init,
                    reply.server_value,
                    &k,
                )
                .map_err(failed)?;
                (reply.host_key, reply.signature, k, h)
            }
            (Step::Dh(client), dh::SSH_MSG_KEXDH_REPLY) => {
                let reply = dh::parse_kexdh_reply(payload).map_err(failed)?;
                let k = client.finish(reply.f).map_err(failed)?;
                let h = dh::exchange_hash(
                    method.hash(),
                    &transcript(reply.host_key),
                    client.e(),
                    reply.f,
                    &k,
                )
                .map_err(failed)?;
                (reply.host_key, reply.signature, k, h)
            }
            (Step::GexGroup(request), dh::SSH_MSG_KEX_DH_GEX_GROUP) => {
                let group = dh::parse_gex_group(payload, request).map_err(failed)?;
                let client =
                    DhClient::generate(&group, chosen.key_material_len() * 8).map_err(failed)?;
                let init = dh::gex_init(client.e()).map_err(failed)?;
                self.write_packet(&init)?;
                self.kex = Kex::Running(Box::new(Exchange {
                    chosen,
                    client_kexinit,
                    server_kexinit,
                    step: Step::GexReply(request, client),
                }));
                return Ok(Outcome::Continue);
            }
            (Step::GexReply(request, client), dh::SSH_MSG_KEX_DH_GEX_REPLY) => {
                let reply = dh::parse_gex_reply(payload).map_err(failed)?;
                let k = client.finish(reply.f).map_err(failed)?;
                let h = dh::gex_exchange_hash(
                    method.hash(),
                    &transcript(reply.host_key),
                    request,
                    client.group(),
                    client.e(),
                    reply.f,
                    &k,
                )
                .map_err(failed)?;
                (reply.host_key, reply.signature, k, h)
            }
            _ => {
                return Err(self.unexpected(&format!(
                    "message {number} is not the next message of {method}"
                )));
            }
        };

        // RFC 4253, 8: the server proves that it holds the host key by
        // signing H. The key type must be the one the negotiated
        // algorithm needs, and the signature must name that algorithm.
        let key = PublicKey::from_blob(host_key)
            .map_err(|e| kex_failed(format!("the server's host key: {}", e.message())))?;
        if verify::key_algorithm_of(chosen.host_key) != Some(key.algorithm()) {
            return Err(kex_failed(format!(
                "the server's host key is {}, but {} was negotiated",
                key.algorithm().name(),
                chosen.host_key
            )));
        }
        verify::verify(&key, chosen.host_key, h.as_bytes(), signature).map_err(|e| {
            kex_failed(format!(
                "the server's signature on the exchange hash: {}",
                e.message()
            ))
        })?;

        // RFC 4253, 7.2: six values from K and H, with the session
        // identifier of the first exchange. K is dropped at the end of
        // this function.
        let deriver = KeyDeriver::new(method.hash(), k.encoded(), h.as_bytes());
        let session_id = self.session_id.as_ref().unwrap_or(&h).as_bytes();
        let derive = |key_use: KeyUse, len: usize| -> TransportResult<Option<Secret>> {
            if len == 0 {
                return Ok(None);
            }
            deriver
                .derive(key_use, session_id, len)
                .map(Some)
                .map_err(|e| crypto(format!("key derivation: {}", e.message())))
        };
        let bytes = |secret: &Option<Secret>| -> Vec<u8> {
            // An empty key is public; a real one is copied into aws-lc
            // by the constructors below and this copy is wiped.
            secret
                .as_ref()
                .map_or_else(Vec::new, |s| s.as_bytes().to_vec())
        };
        let keys = |cipher: Cipher,
                    mac: Option<Mac>,
                    iv: KeyUse,
                    key: KeyUse,
                    integrity: KeyUse|
         -> TransportResult<[Secret; 3]> {
            Ok([
                Secret::new(bytes(&derive(iv, cipher.iv_len())?)),
                Secret::new(bytes(&derive(key, cipher.key_len())?)),
                Secret::new(bytes(&derive(integrity, mac.map_or(0, Mac::key_len))?)),
            ])
        };
        let [iv, key_c2s, integrity] = keys(
            chosen.cipher_c2s,
            chosen.mac_c2s,
            KeyUse::IvClientToServer,
            KeyUse::EncryptionClientToServer,
            KeyUse::IntegrityClientToServer,
        )?;
        let sealer = Sealer::new(
            chosen.cipher_c2s,
            chosen.mac_c2s,
            key_c2s.as_bytes(),
            iv.as_bytes(),
            integrity.as_bytes(),
        )?;
        let [iv, key_s2c, integrity] = keys(
            chosen.cipher_s2c,
            chosen.mac_s2c,
            KeyUse::IvServerToClient,
            KeyUse::EncryptionServerToClient,
            KeyUse::IntegrityServerToClient,
        )?;
        let opener = Opener::new(
            chosen.cipher_s2c,
            chosen.mac_s2c,
            key_s2c.as_bytes(),
            iv.as_bytes(),
            integrity.as_bytes(),
        )?;
        let same_key = self.accepted_host_key.as_deref() == Some(host_key);
        let finished = Finished {
            chosen,
            sealer,
            opener,
            host_key: host_key.to_vec(),
            exchange_hash: h,
        };
        if same_key {
            // The caller accepted these very bytes on this connection.
            self.install_outgoing(finished)?;
            return Ok(Outcome::Continue);
        }
        self.kex = Kex::AwaitDecision(Box::new(finished));
        // The caller's time to decide is not the server's: the time of
        // the key exchange starts again when input is processed again.
        self.kex_started = None;
        Ok(Outcome::Event(Raw::HostKey))
    }

    fn on_newkeys(&mut self, payload: &[u8], now: Instant) -> TransportResult<Outcome> {
        if payload.len() != 1 {
            return Err(protocol("bytes after SSH_MSG_NEWKEYS"));
        }
        let incoming = match std::mem::replace(&mut self.kex, Kex::Idle) {
            Kex::AwaitNewKeys(incoming) => *incoming,
            other => {
                self.kex = other;
                return Err(self.unexpected("SSH_MSG_NEWKEYS before the key exchange completed"));
            }
        };
        let Incoming { chosen, opener } = incoming;
        // RFC 4253, 7.3: everything after this message is under the new
        // keys and algorithms.
        self.opener = opener;
        self.recv_packets = 0;
        self.recv_bytes = 0;
        if self.strict {
            self.recv_sequence = 0;
        }
        self.compression_in = chosen.compression_s2c;
        self.decompressor = match chosen.compression_s2c {
            Compression::Zlib => Some(SshDecompressor::new()),
            Compression::ZlibOpenssh if self.authenticated => Some(SshDecompressor::new()),
            _ => None,
        };
        self.negotiated = Some(NegotiatedAlgorithms {
            kex: chosen.kex.name(),
            host_key: chosen.host_key,
            cipher_client_to_server: chosen.cipher_c2s.name(),
            cipher_server_to_client: chosen.cipher_s2c.name(),
            mac_client_to_server: chosen.mac_c2s.map(Mac::name),
            mac_server_to_client: chosen.mac_s2c.map(Mac::name),
            compression_client_to_server: chosen.compression_c2s.name(),
            compression_server_to_client: chosen.compression_s2c.name(),
            strict_kex: self.strict,
        });
        self.initial_kex = false;
        self.last_kex = now;
        self.kex_started = None;
        Ok(Outcome::Event(Raw::KexDone))
    }
}

/// The error for a message that RFC 4253, section 7.1, forbids the server
/// to send between its `SSH_MSG_KEXINIT` and its `SSH_MSG_NEWKEYS`: all
/// but the generic messages (1 to 19, without the service messages), 20
/// to 29 and the key exchange method's 30 to 49. Processing it would let
/// a server that never completes the key exchange be answered and
/// delivered to without end while our own payloads are held back.
fn forbidden_in_rekey(number: u8) -> TransportError {
    protocol(format!(
        "message {number} between the server's SSH_MSG_KEXINIT and its SSH_MSG_NEWKEYS \
         (RFC 4253, section 7.1)"
    ))
}

/// Shows an algorithm name or other short text from the peer in a
/// message of ours: printable ASCII as it is, everything else as
/// `\xNN`, cut after 64 bytes.
pub fn escape_for_message(bytes: &[u8]) -> String {
    printable(bytes)
}
