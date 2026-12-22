//! The async SSH client on tokio: drives [`crate::transport`],
//! [`crate::auth`] and [`crate::channel`] over any byte stream.
//!
//! A connection has two phases.
//!
//! 1. **Handshake and authentication** run in the caller's task:
//!    [`Client::connect`] exchanges identification strings and keys and
//!    asks a [`HostKeyVerifier`] about the server's host key; the
//!    `authenticate_*` methods each make one attempt and report what the
//!    server said. Nothing is spawned, so a timeout around a call simply
//!    drops the connection.
//! 2. **The channel.** [`Client::open_subsystem`] hands the stream to one
//!    spawned task (the *driver*), which opens the session channel,
//!    requests the subsystem and, once the server has accepted it, serves
//!    a [`ChannelWriter`] and a [`ChannelReader`] until the connection
//!    ends. A [`ConnectionHandle`] reports the state and disconnects.
//!
//! ```no_run
//! use fsfast_ssh::client::{AuthOutcome, Client, Config, Incoming};
//! use fsfast_ssh::keys::PrivateKey;
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let tcp = tokio::net::TcpStream::connect("127.0.0.1:22").await?;
//! let mut accept_any = |_key: &[u8], _algorithm: &str| -> Result<(), String> { Ok(()) };
//! let mut ssh = Client::connect(tcp, Config::new("user"), &mut accept_any).await?;
//! let key = PrivateKey::from_bytes(&std::fs::read("id_ed25519")?, None)?;
//! if ssh.authenticate_publickey(&key, &[]).await? != AuthOutcome::Success {
//!     return Err("the key was refused".into());
//! }
//! let mut channel = ssh.open_subsystem("sftp").await?;
//! channel.writer.send(bytes::Bytes::from_static(b"\0\0\0\x05\x01\0\0\0\x03")).await?;
//! while let Some(Incoming::Data(chunk)) = channel.reader.recv().await? {
//!     println!("{} bytes", chunk.len());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Cost per packet
//!
//! * **One task owns the socket.** It writes, reads, answers the server
//!   and rekeys; the halves talk to it through one bounded queue each way.
//! * **Sending.** The channel data header and the caller's bytes are
//!   written straight into the transport's output buffer and encrypted
//!   there (one copy, no allocation). Everything queued when the driver
//!   wakes goes into that buffer before the socket is written, so a burst
//!   of small messages (dozens of pipelined SFTP reads) is one `write`;
//!   the buffer is written as soon as the queue is empty, so nothing waits
//!   for more.
//! * **Receiving.** The socket is read into the transport's buffer and
//!   decrypted in place. All channel data found in one read is copied once
//!   into one [`bytes::Bytes`] chunk for the reader: one queue operation
//!   and one wake-up per read, not per packet. The copy is there because
//!   the transport's receive buffer is a `Vec<u8>` that it compacts and
//!   reuses; handing out slices of it would need the transport to keep its
//!   input in a `BytesMut` and split delivered payloads off, which also
//!   ends the reuse of that buffer (an allocation per read instead of a
//!   copy of the data at memory speed).
//!
//! # Back-pressure
//!
//! * A sender waits when the command queue is full. The driver stops
//!   taking commands while the server's window is empty, while a key
//!   exchange holds payloads back, and while more than
//!   [`OUTPUT_HIGH_WATER`] bytes wait for the socket, so nothing is
//!   buffered without bound.
//! * A reader that is behind is the **window's** business, not the
//!   socket's. While more than [`Config::recv_queue_bytes`] wait for the
//!   reader (the data bytes, and [`RECV_ITEM_OVERHEAD`] for each piece,
//!   so that pieces of one byte are not cheap; a piece without bytes is
//!   not queued), the driver sends no `SSH_MSG_CHANNEL_WINDOW_ADJUST`
//!   ([`crate::channel::Connection::hold_window`]) and goes on reading.
//!   The server uses up the window it has, at most
//!   [`channel::Config::initial_window`] more bytes, and waits, as RFC
//!   4254, section 5.2, tells it to; one that sends more has broken the
//!   protocol and is disconnected. When the reader has taken the queue
//!   down to half of `recv_queue_bytes` the window is given back. This
//!   is what OpenSSH does (it buffers a channel's data up to the window
//!   and adjusts as the data is consumed), and it is why a slow reader
//!   costs nothing else: the server's other messages are still read, so
//!   its answers to the keepalive are seen, a server that died is found
//!   out on time ([`Config::keepalive_interval`]), and a key exchange
//!   goes through.
//! * The window counts bytes and the queue costs memory per piece, so
//!   the queue has a hard limit as well, [`Config::recv_queue_limit`]:
//!   `recv_queue_bytes` and [`RECV_QUEUE_WINDOWS`] (two) windows. A
//!   server that keeps to its window reaches it only by sending that
//!   window in pieces of less than [`RECV_ITEM_OVERHEAD`] bytes on
//!   average while nobody reads. Then, and only then, the driver stops
//!   reading the socket until the reader has taken the queue down to
//!   half of that limit; TCP slows the server down, and while the
//!   socket is not read the driver cannot know whether the server is
//!   alive: the keepalive and the time of a key exchange rest and start
//!   again when the reading does.
//! * The driver stops reading the socket, too, while the server does
//!   not take our **answers**: see below.
//!
//! # What a server can make the client hold
//!
//! Every buffer of a connection has a limit that does not depend on
//! what the server sends:
//!
//! | buffer | limit |
//! |---|---|
//! | input | one receive buffer ([`transport::RECV_BUFFER_LEN`]) or one packet ([`transport::Config::max_packet_length`]) |
//! | data for the reader | from a server that keeps to its window: [`Config::recv_queue_bytes`], one window ([`channel::Config::initial_window`]) and what one read of the socket delivers, in bytes of data. From any server: [`Config::recv_queue_limit`] in cost (data bytes and [`RECV_ITEM_OVERHEAD`] per piece), plus what one read delivers |
//! | payloads held back by a key exchange | [`transport::MAX_HELD_PAYLOAD_BYTES`], for at most [`transport::KEX_TIMEOUT`] |
//! | output | [`OUTPUT_HIGH_WATER`], one packet, [`OUTPUT_REPLY_BUDGET`], one more answer and, when a key exchange completes, the held payloads |
//!
//! The output is the one that needs an argument. Some of the server's
//! messages are answered (an `SSH2_MSG_PING` with as many bytes as it
//! has, a request that wants a reply, an unknown message, a window that
//! has to be re-opened), and nothing makes the server read the answers.
//! So the driver stops reading, and the transport stops processing what
//! was read, while more than `OUTPUT_HIGH_WATER + one packet +
//! OUTPUT_REPLY_BUDGET` bytes wait for the socket
//! ([`transport::Transport::set_unsent_output_limit`]); it keeps
//! writing, and goes on when enough was written.
//!
//! Stopping to read can deadlock two peers that both do it: each waits
//! for the other to take its bytes. It cannot happen here with a server
//! that follows the protocol, because of what is counted:
//!
//! * **Our own data never stops the reading.** The driver takes data
//!   from the senders only while less than [`OUTPUT_HIGH_WATER`] waits,
//!   so data fills the output to that mark and one packet, which is below
//!   the limit by the whole [`OUTPUT_REPLY_BUDGET`]. An upload to a
//!   server that reads slowly, or not at all for a while, is read from
//!   as before, so the server is never stuck writing to us.
//! * **Only unread answers do**, 768 KiB of them. An answer is about as
//!   long as the message it answers, except a window adjustment (some 40
//!   bytes for half a window of data, 32 MiB by default). A server that
//!   is stopped here has sent that many messages that want an answer,
//!   or hundreds of gigabytes of data, without reading a byte from us: no server
//!   that works through its input does that, and for one that does there
//!   is no other way to keep the memory bounded. As soon as it reads,
//!   both directions go on (tests
//!   `answers_that_the_server_does_not_read_stop_the_reading` and
//!   `a_slow_server_that_asks_for_answers_does_not_stop_an_upload`).
//!
//! While the reading is stopped for this, a write that the server
//! accepts counts as its sign of life for the keepalive; a server that
//! takes nothing is ended by the keepalive, if one is set, and otherwise
//! stays, as any server that stops reading does, with its memory
//! bounded.
//!
//! A key exchange (after the first, which the caller of
//! [`Client::connect`] limits with a timeout of its own) has
//! [`transport::KEX_TIMEOUT`] to complete; the time does not run while
//! the driver does not read. Between its `SSH_MSG_KEXINIT` and its
//! `SSH_MSG_NEWKEYS` a server may send nothing but key exchange
//! messages (RFC 4253, section 7.1): anything else ends the connection.
//!
//! # Key exchange on the runtime
//!
//! The CPU work of a key exchange runs inside the driver's poll, on the
//! runtime thread: `tokio::task::block_in_place` does not exist on a
//! current-thread runtime, and moving the transport to the blocking pool
//! for the length of a key exchange would stop the connection's I/O for
//! as long. What that costs: a key exchange is two exponentiations for
//! the Diffie-Hellman groups, measured with `tests/dh_timing.rs` on the
//! development machine (Apple silicon, release build, median of 21 runs)
//! at 0.55 ms each for group 14, 1.9 ms for group 16 and 6.7 ms for
//! group 18, so about 1, 4 and 13 ms per key exchange. Those groups are
//! used only when the server offers nothing better: the default methods
//! (ML-KEM-768 with X25519, curve25519) are well below a millisecond (an
//! estimate from aws-lc's figures, not measured here). Loading a private
//! key that is encrypted with bcrypt takes a tenth of a second and more
//! and is not done here: the caller loads keys, and should do it on the
//! blocking pool.
//!
//! # Size of the futures
//!
//! [`Client`] holds the whole transport, and the futures of
//! [`Client::connect`], the `authenticate_*` methods and
//! [`Client::open_subsystem`] hold it too: about 100 KiB. A caller whose
//! own future is created often (one per request) boxes these
//! (`Box::pin`), or the handshake's state is allocated and moved with
//! every such future. `fsfast-sftp` does so.
//!
//! # `ssh-rsa` (SHA-1)
//!
//! RSA signatures with SHA-1 are neither made (user keys) nor accepted
//! (host keys) unless [`Config::allow_ssh_rsa_sha1`] is set; see there for
//! why the option exists and why it is off.
//!
//! # Differences from OpenSSH's client
//!
//! * One channel per connection.
//! * A later key exchange that presents another host key than the one
//!   accepted at connect ends the connection
//!   ([`ClientErrorKind::HostKeyRejected`]); the verifier is asked once.

mod agent;
mod driver;
mod error;
mod handshake;
mod shared;

pub use agent::{AgentClient, AgentError, AgentIdentity};
pub use driver::{Channel, ChannelReader, ChannelWriter, ConnectionHandle, Incoming};
pub use error::{ClientError, ClientErrorKind, ClientResult};
pub use handshake::{AuthOutcome, Client, HostKeyVerifier, KeyboardInteractive};
#[doc(hidden)]
pub use shared::BufferPeaks;

use std::time::Duration;

use crate::channel;
use crate::transport;

/// The driver stops taking data from the senders while this many bytes
/// of packets wait for the socket: about eight SFTP writes of 32 KiB, so
/// that one `write` call carries a whole burst, and little enough that a
/// stalled server shows up as back-pressure at once.
pub const OUTPUT_HIGH_WATER: usize = 256 * 1024;

/// How many bytes of **answers** to the server's messages may wait for
/// the socket, on top of [`OUTPUT_HIGH_WATER`] and one packet of our own
/// data, before the driver stops reading from the server: 768 KiB. See
/// "What a server can make the client hold" in the module documentation
/// for why this does not stop a server that is merely slow.
pub const OUTPUT_REPLY_BUDGET: usize = 768 * 1024;

/// What an item that waits for the [`ChannelReader`] counts against
/// [`Config::recv_queue_bytes`] on top of its data bytes: more than the
/// memory the item itself takes (its place in the queue and the header
/// of its buffer), so that a flood of tiny pieces of extended data fills
/// the queue's limit, not the machine.
pub const RECV_ITEM_OVERHEAD: usize = 128;

/// How many windows ([`channel::Config::initial_window`]) the cost of the
/// reader's queue may exceed [`Config::recv_queue_bytes`] by before the
/// driver stops reading the socket: see [`Config::recv_queue_limit`].
///
/// One window is what a server may send after the adjustments stop. The
/// second pays for the pieces: each costs [`RECV_ITEM_OVERHEAD`] on top
/// of its bytes, so a server whose pieces are at least that long on
/// average (128 bytes) never reaches the limit.
pub const RECV_QUEUE_WINDOWS: usize = 2;

/// Commands (data chunks, EOF, close) that may wait for the driver.
pub const SEND_QUEUE_LEN: usize = 32;

/// The default of [`Config::recv_queue_bytes`]: 8 MiB.
pub const DEFAULT_RECV_QUEUE_BYTES: usize = 8 * 1024 * 1024;

/// The default of [`Config::keepalive_max`]: as OpenSSH's
/// `ServerAliveCountMax`.
pub const DEFAULT_KEEPALIVE_MAX: u32 = 3;

/// How long the driver tries to deliver its last bytes (the
/// `SSH_MSG_DISCONNECT`) to a socket that does not take them.
pub const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// What a connection is made with.
#[derive(Debug, Clone)]
pub struct Config {
    /// The user to log in as.
    pub user: String,
    /// Algorithms and limits of the transport layer.
    pub transport: transport::Config,
    /// The window and packet size of the session channel.
    /// `max_send_data` is lowered to what one packet of the transport
    /// holds, and `max_packet` (what we tell the server it may send in
    /// one message) to what the transport accepts
    /// ([`transport::Config::max_packet_length`] and
    /// [`transport::Config::max_inflated_payload`]); with the defaults
    /// neither changes.
    pub channel: channel::Config,
    /// After this long without a byte from the server the driver sends a
    /// `keepalive@openssh.com` request, and again after each further
    /// interval. `None`: never.
    ///
    /// A server that stops answering is given up
    /// `keepalive_interval * (keepalive_max + 1)` after its last byte,
    /// whether the [`ChannelReader`] is read or not.
    pub keepalive_interval: Option<Duration>,
    /// The connection ends with [`ClientErrorKind::KeepaliveTimeout`] when
    /// this many keepalive requests in a row went unanswered. A value
    /// above [`channel::MAX_PENDING_KEEPALIVES`] (64) counts as that: the
    /// channel does not count more requests, and a server that has left
    /// 64 of them unanswered is not coming back.
    pub keepalive_max: u32,
    /// While more than this many bytes of channel data wait for the
    /// [`ChannelReader`] (each piece counts with [`RECV_ITEM_OVERHEAD`]
    /// on top of its bytes) the server gets no more window: it can send
    /// what it was granted, at most one
    /// [`initial_window`](channel::Config::initial_window) more, and
    /// then has to wait until the reader has taken the queue down to
    /// half of this. So the data that waits for a reader that does not
    /// read is at most this, one window and one read of the socket; a
    /// caller that wants less memory held for it lowers the window. See
    /// "Back-pressure" in the [module documentation](self) and
    /// [`Self::recv_queue_limit`].
    pub recv_queue_bytes: usize,
    /// Allows `ssh-rsa`, the RSA signature algorithm with **SHA-1** (RFC
    /// 4253, section 6.6), in both directions. Off by default.
    ///
    /// SHA-1 is weak: chosen-prefix collisions have been computed, RFC
    /// 8332 replaced the algorithm with `rsa-sha2-256` and `rsa-sha2-512`,
    /// and OpenSSH has refused it by default since 8.8. The option is for
    /// servers that have nothing else for RSA keys (OpenSSH before 7.2,
    /// some appliances). With it
    ///
    /// * an RSA **user key** (in memory or in an agent) may sign as
    ///   `ssh-rsa`, but only where the server's `server-sig-algs` lists
    ///   neither `rsa-sha2` name, or, when the server sent no such list,
    ///   after it rejected the key under `rsa-sha2`
    ///   ([`auth::signature_algorithm_candidates`](crate::auth::signature_algorithm_candidates));
    /// * the server's **host key** may be proven with an `ssh-rsa`
    ///   signature: the name is offered last
    ///   ([`transport::Config::enable_ssh_rsa_sha1`]). A caller that has
    ///   set [`transport::Config::allow_ssh_rsa_sha1`] itself keeps its
    ///   own `host_key` list, with or without the name.
    ///
    /// Without it a server that needs `ssh-rsa` fails with an error that
    /// names `allow_ssh_rsa_sha1`.
    pub allow_ssh_rsa_sha1: bool,
}

impl Config {
    /// The defaults for `user`: [`transport::Config::default`],
    /// [`channel::Config::default`], no keepalive.
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            transport: transport::Config::default(),
            channel: channel::Config::default(),
            keepalive_interval: None,
            keepalive_max: DEFAULT_KEEPALIVE_MAX,
            recv_queue_bytes: DEFAULT_RECV_QUEUE_BYTES,
            allow_ssh_rsa_sha1: false,
        }
    }
}

impl Config {
    /// The most the reader's queue may cost (data bytes, and
    /// [`RECV_ITEM_OVERHEAD`] for each piece) before the driver stops
    /// reading the socket: [`recv_queue_bytes`](Self::recv_queue_bytes)
    /// and [`RECV_QUEUE_WINDOWS`] times the channel's window (the window
    /// as the channel uses it: at least one packet). With the defaults,
    /// 8 MiB + 2 * 64 MiB = 136 MiB.
    ///
    /// This is the bound on what any server, also one that sends its
    /// window a byte at a time, can make a connection hold for a reader
    /// that does not read; one read of the socket (a receive buffer, or
    /// one packet) can be added to the queue after the limit is passed.
    /// A server that sends data beyond its window never gets this far:
    /// that is a protocol error at the first byte.
    pub fn recv_queue_limit(&self) -> usize {
        let window = self
            .channel
            .initial_window
            .max(self.channel.max_packet.max(1));
        let window = usize::try_from(window).unwrap_or(usize::MAX);
        self.recv_queue_bytes
            .saturating_add(window.saturating_mul(RECV_QUEUE_WINDOWS))
    }
}

/// The current time for the transport: tokio's clock, so that a paused
/// test clock and a simulator move the rekey and keepalive timers.
pub(crate) fn now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}
