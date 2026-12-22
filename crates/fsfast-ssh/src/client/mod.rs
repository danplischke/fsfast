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
//! * The driver stops reading the socket while more than
//!   [`Config::recv_queue_bytes`] of data wait for the reader; TCP then
//!   slows the server down. The window itself is re-opened by the policy
//!   of [`crate::channel`] (one `SSH_MSG_CHANNEL_WINDOW_ADJUST` per half
//!   window).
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

use std::time::Duration;

use crate::channel;
use crate::transport;

/// The driver stops taking data from the senders while this many bytes
/// of packets wait for the socket: about eight SFTP writes of 32 KiB, so
/// that one `write` call carries a whole burst, and little enough that a
/// stalled server shows up as back-pressure at once.
pub const OUTPUT_HIGH_WATER: usize = 256 * 1024;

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
    /// holds.
    pub channel: channel::Config,
    /// After this long without a byte from the server the driver sends a
    /// `keepalive@openssh.com` request, and again after each further
    /// interval. `None`: never.
    pub keepalive_interval: Option<Duration>,
    /// The connection ends with [`ClientErrorKind::KeepaliveTimeout`] when
    /// this many keepalive requests in a row went unanswered.
    pub keepalive_max: u32,
    /// The driver stops reading the socket while more than this many
    /// bytes of channel data wait for the [`ChannelReader`].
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

/// The current time for the transport: tokio's clock, so that a paused
/// test clock and a simulator move the rekey and keepalive timers.
pub(crate) fn now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}
