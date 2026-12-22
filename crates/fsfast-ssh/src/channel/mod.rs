//! The connection protocol (RFC 4254) for what this client does with it:
//! one `session` channel that runs one subsystem. A state machine without
//! I/O.
//!
//! [`Connection`] takes the payloads the transport received after
//! `SSH_MSG_USERAUTH_SUCCESS` (numbers 80 to 127; each starts with its
//! message number) and says what they mean ([`Event`]) and what must be
//! sent in answer ([`Reply`]: at most one message per received message,
//! held inline, so receiving allocates nothing). What the client sends on
//! its own comes from the methods: [`open`](Connection::open),
//! [`request_subsystem`](Connection::request_subsystem), data,
//! [`eof`](Connection::eof), [`close`](Connection::close),
//! [`keepalive`](Connection::keepalive).
//!
//! # Flow control and the numbers
//!
//! * We grant [`INITIAL_WINDOW`], 64 MiB, and accept data packets of up
//!   to [`MAX_PACKET`], 65,535 bytes (what `fsfast-sftp` configures in
//!   russh today; OpenSSH's own client grants 2 MiB and 32 KiB).
//! * Received data and extended data are counted against the window when
//!   they **arrive**, not when the SFTP layer has consumed them, and as
//!   soon as half of the window is used one `SSH_MSG_CHANNEL_WINDOW_ADJUST`
//!   gives it all back: one adjust per 32 MiB received, 32 per GiB, each a
//!   9-byte payload. The server therefore always sees at least 32 MiB of
//!   window minus what is in flight on the wire, whatever the depth of the
//!   SFTP pipeline (`max_inflight` 32 KiB reads): our window never
//!   throttles it.
//! * Backpressure towards a slow consumer is the window too. The driver
//!   calls [`Connection::hold_window`] when too much waits for its
//!   reader: from then on no adjustment is sent, the server uses up what
//!   it was granted (at most the whole window) and has to wait (RFC 4254,
//!   section 5.2), and data beyond that is the protocol error it always
//!   was. [`Connection::release_window`] gives the window back when the
//!   reader has caught up. The socket is read all the while, so the
//!   server's other messages (the answers to a keepalive, a key exchange)
//!   are seen.
//! * What we send is limited by the server: [`Connection::sendable`] is
//!   the number of data bytes that may go into the next packet now, the
//!   smallest of the server's window, the server's maximum packet size and
//!   our own limit. OpenSSH grants 2 MiB and 32 KiB packets and adjusts by
//!   itself; [`Event::WindowAdjusted`] tells the driver to continue.
//!
//! # No copies
//!
//! [`Event::Data`] borrows the data from the received payload. To send,
//! [`Connection::data_header`] returns the 9 bytes that precede the data
//! in an `SSH_MSG_CHANNEL_DATA` payload; the transport writes them and
//! then the caller's bytes straight into its packet buffer.
//!
//! # Errors
//!
//! An `Err` from [`Connection::receive`] is a protocol error of the
//! server (`Malformed`: bytes that do not parse; `InvalidPeerValue`: a
//! message the state does not allow, a wrong channel number, data beyond
//! the window). The driver sends `SSH_MSG_DISCONNECT` with
//! `SSH_DISCONNECT_PROTOCOL_ERROR` and drops the connection. An `Err`
//! from a sending method is `InvalidInput`: the caller asked for something
//! the state does not allow, and nothing changed.
//!
//! The protocol error is final: after it every method that receives or
//! sends returns that same error again, [`Connection::sendable`] is 0 and
//! [`Connection::next_data`] gives nothing.

use crate::wire::{self, Reader};
use crate::{Error, ErrorKind, Result};

/// Message numbers (RFC 4254, section 9).
pub mod msg {
    /// `SSH_MSG_GLOBAL_REQUEST`.
    pub const GLOBAL_REQUEST: u8 = 80;
    /// `SSH_MSG_REQUEST_SUCCESS`.
    pub const REQUEST_SUCCESS: u8 = 81;
    /// `SSH_MSG_REQUEST_FAILURE`.
    pub const REQUEST_FAILURE: u8 = 82;
    /// `SSH_MSG_CHANNEL_OPEN`.
    pub const CHANNEL_OPEN: u8 = 90;
    /// `SSH_MSG_CHANNEL_OPEN_CONFIRMATION`.
    pub const CHANNEL_OPEN_CONFIRMATION: u8 = 91;
    /// `SSH_MSG_CHANNEL_OPEN_FAILURE`.
    pub const CHANNEL_OPEN_FAILURE: u8 = 92;
    /// `SSH_MSG_CHANNEL_WINDOW_ADJUST`.
    pub const CHANNEL_WINDOW_ADJUST: u8 = 93;
    /// `SSH_MSG_CHANNEL_DATA`.
    pub const CHANNEL_DATA: u8 = 94;
    /// `SSH_MSG_CHANNEL_EXTENDED_DATA`.
    pub const CHANNEL_EXTENDED_DATA: u8 = 95;
    /// `SSH_MSG_CHANNEL_EOF`.
    pub const CHANNEL_EOF: u8 = 96;
    /// `SSH_MSG_CHANNEL_CLOSE`.
    pub const CHANNEL_CLOSE: u8 = 97;
    /// `SSH_MSG_CHANNEL_REQUEST`.
    pub const CHANNEL_REQUEST: u8 = 98;
    /// `SSH_MSG_CHANNEL_SUCCESS`.
    pub const CHANNEL_SUCCESS: u8 = 99;
    /// `SSH_MSG_CHANNEL_FAILURE`.
    pub const CHANNEL_FAILURE: u8 = 100;
}

/// The window we grant at the open and restore with every adjust.
pub const INITIAL_WINDOW: u32 = 64 << 20;
/// The largest data string of one packet that we accept.
pub const MAX_PACKET: u32 = 65_535;
/// The bytes of an `SSH_MSG_CHANNEL_DATA` payload in front of the data:
/// message number, recipient channel, length of the data.
pub const DATA_HEADER_LEN: usize = 9;
/// The longest payload a data message of ours or of the server can have
/// under [`MAX_PACKET`]: the transport's limits for a packet must leave
/// room for it (RFC 4254, section 5.2).
pub const MAX_DATA_PAYLOAD_LEN: usize = DATA_HEADER_LEN + MAX_PACKET as usize;
/// Our number for the connection's only channel.
pub const LOCAL_CHANNEL: u32 = 0;
/// How many keepalive requests may await their reply. The driver gives a
/// connection up long before.
pub const MAX_PENDING_KEEPALIVES: u32 = 64;
/// Longest subsystem name we send (RFC 4251, section 6: names are at most
/// 64 characters).
pub const MAX_SUBSYSTEM_NAME_LEN: usize = 64;
/// `SSH_EXTENDED_DATA_STDERR`.
pub const EXTENDED_DATA_STDERR: u32 = 1;
/// The global request we send as a keepalive.
pub const KEEPALIVE_REQUEST: &str = "keepalive@openssh.com";

const DESCRIPTION: &[u8] = b"channels opened by the server are not accepted";

/// The longest reply: an open failure with [`DESCRIPTION`].
const REPLY_CAPACITY: usize = 1 + 4 + 4 + 4 + DESCRIPTION.len() + 4;

/// A message that answers a received one: send it before any other
/// payload, so that replies keep the order of the requests (RFC 4254,
/// section 4).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    len: usize,
    bytes: [u8; REPLY_CAPACITY],
}

impl Reply {
    fn new(parts: &[&[u8]]) -> Self {
        let mut bytes = [0u8; REPLY_CAPACITY];
        let mut len = 0;
        // Every reply we build fits: the capacity is the longest of them.
        for (dst, src) in bytes.iter_mut().zip(parts.iter().flat_map(|p| p.iter())) {
            *dst = *src;
            len += 1;
        }
        Self { len, bytes }
    }

    /// The payload: it starts with the message number.
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or_default()
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Reply").field(&self.as_bytes()).finish()
    }
}

/// The reason code of `SSH_MSG_CHANNEL_OPEN_FAILURE` (RFC 4254, section
/// 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenFailureReason {
    /// `SSH_OPEN_ADMINISTRATIVELY_PROHIBITED`, 1.
    AdministrativelyProhibited,
    /// `SSH_OPEN_CONNECT_FAILED`, 2.
    ConnectFailed,
    /// `SSH_OPEN_UNKNOWN_CHANNEL_TYPE`, 3.
    UnknownChannelType,
    /// `SSH_OPEN_RESOURCE_SHORTAGE`, 4.
    ResourceShortage,
    /// A code without a name here (unassigned or private use).
    Other(u32),
}

impl OpenFailureReason {
    /// The reason of a code.
    pub fn from_code(code: u32) -> Self {
        match code {
            1 => Self::AdministrativelyProhibited,
            2 => Self::ConnectFailed,
            3 => Self::UnknownChannelType,
            4 => Self::ResourceShortage,
            other => Self::Other(other),
        }
    }

    /// The code on the wire.
    pub fn code(self) -> u32 {
        match self {
            Self::AdministrativelyProhibited => 1,
            Self::ConnectFailed => 2,
            Self::UnknownChannelType => 3,
            Self::ResourceShortage => 4,
            Self::Other(code) => code,
        }
    }
}

/// What a received message means. Byte fields are the server's bytes:
/// decode leniently and filter control characters before showing them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<'a> {
    /// Our channel is open; data may be sent within these limits. The
    /// subsystem request comes next.
    OpenConfirmed {
        /// The server's initial window; may be 0.
        send_window: u32,
        /// The server's maximum packet size.
        max_packet: u32,
    },
    /// The server refused our channel. The connection is still up; the
    /// driver disconnects.
    OpenFailed {
        /// Why.
        reason: OpenFailureReason,
        /// The server's description.
        description: &'a [u8],
        /// The language tag.
        language: &'a [u8],
    },
    /// `SSH_MSG_CHANNEL_SUCCESS` for our subsystem request: the channel's
    /// data is the subsystem's byte stream from now on.
    SubsystemAccepted,
    /// `SSH_MSG_CHANNEL_FAILURE` for our subsystem request.
    SubsystemRefused,
    /// Channel data: a slice of the received payload.
    Data(&'a [u8]),
    /// Extended data (stderr of the subsystem when `code` is
    /// [`EXTENDED_DATA_STDERR`]): never part of the subsystem's stream.
    ExtendedData {
        /// `data_type_code`.
        code: u32,
        /// The data: a slice of the received payload.
        data: &'a [u8],
    },
    /// The server allows more data: [`Connection::sendable`] has grown.
    WindowAdjusted,
    /// The server will send no more data. The channel is still open.
    Eof,
    /// The server closed the channel. If we had not sent our
    /// `SSH_MSG_CHANNEL_CLOSE`, it is the reply; either way the channel is
    /// closed on both sides now and nothing more may be sent on it.
    Closed,
    /// `exit-status` of the subsystem's process.
    ExitStatus(u32),
    /// `exit-signal`: the subsystem's process was killed.
    ExitSignal {
        /// The signal name without `SIG`.
        signal: &'a [u8],
        /// Whether a core was dumped.
        core_dumped: bool,
        /// The error message; may have several lines.
        message: &'a [u8],
    },
    /// `eow@openssh.com`: the server's process will read no more of what
    /// we send. Replies to requests already sent still arrive.
    Eow,
    /// Any other channel request (`pty-req`, `shell`, `exec`, `signal`,
    /// `xon-xoff`, `keepalive@openssh.com`, an unknown name). Nothing is
    /// done for it; if it wanted a reply, the reply is
    /// `SSH_MSG_CHANNEL_FAILURE`.
    ChannelRequest {
        /// The request type.
        request_type: &'a [u8],
        /// Whether a reply was asked for (and is being sent).
        want_reply: bool,
    },
    /// A global request of the server (`hostkeys-00@openssh.com`,
    /// `keepalive@openssh.com`, `tcpip-forward`, ...). We support none;
    /// if it wanted a reply, the reply is `SSH_MSG_REQUEST_FAILURE`.
    GlobalRequest {
        /// The request name.
        name: &'a [u8],
        /// Whether a reply was asked for (and is being sent).
        want_reply: bool,
    },
    /// `SSH_MSG_REQUEST_SUCCESS` or `SSH_MSG_REQUEST_FAILURE` for the
    /// oldest [`Connection::keepalive`] without a reply: the server is
    /// alive, whichever of the two it sent.
    KeepaliveReply,
    /// The server tried to open a channel; the reply refuses it.
    OpenRefused {
        /// The channel type it asked for.
        channel_type: &'a [u8],
        /// The reason code we answer with.
        reason: OpenFailureReason,
    },
    /// A message for our channel that arrived after our
    /// `SSH_MSG_CHANNEL_CLOSE` and before the server's: dropped.
    Ignored,
    /// A message number the connection protocol does not define (83 to
    /// 89, 101 to 127): the transport answers `SSH_MSG_UNIMPLEMENTED`.
    Unimplemented(u8),
}

/// The result of [`Connection::receive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received<'a> {
    /// What the message means.
    pub event: Event<'a>,
    /// What to send in answer, if anything.
    pub reply: Option<Reply>,
}

impl<'a> Received<'a> {
    fn event(event: Event<'a>) -> Self {
        Self { event, reply: None }
    }
}

/// The sizes of a [`Connection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The window we grant: [`INITIAL_WINDOW`].
    pub initial_window: u32,
    /// The largest data string per packet we accept: [`MAX_PACKET`].
    pub max_packet: u32,
    /// The largest data string per packet we send, whatever the server
    /// would accept: what our transport is willing to put in one packet
    /// (RFC 4254, section 5.2). [`MAX_PACKET`] unless the transport says
    /// otherwise.
    pub max_send_data: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            initial_window: INITIAL_WINDOW,
            max_packet: MAX_PACKET,
            max_send_data: MAX_PACKET,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// `open` was not called.
    Unopened,
    /// `SSH_MSG_CHANNEL_OPEN` sent.
    Opening,
    /// Confirmed. Stays so until both sides sent `SSH_MSG_CHANNEL_CLOSE`.
    Open,
    /// Closed on both sides, or the open was refused.
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subsystem {
    NotRequested,
    Pending,
    Answered,
}

/// The connection protocol of one connection: its one channel and the
/// global requests.
#[derive(Debug)]
pub struct Connection {
    config: Config,
    state: State,
    /// The server's number for our channel.
    remote_channel: u32,
    /// How much the server may still send us.
    recv_window: u32,
    /// How much we may still send.
    send_window: u32,
    /// The server's maximum packet size.
    remote_max_packet: u32,
    subsystem: Subsystem,
    eof_sent: bool,
    eof_received: bool,
    close_sent: bool,
    pending_keepalives: u32,
    /// No window adjustment is sent: see [`Connection::hold_window`].
    window_held: bool,
    /// The protocol error that ended the connection. It is final: every
    /// later call returns it.
    failed: Option<Error>,
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

fn malformed(message: &str) -> Error {
    Error::new(ErrorKind::Malformed, message)
}

fn unexpected(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidPeerValue, message)
}

fn finish(r: &Reader<'_>, message: &str) -> Result<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(malformed(&format!("{message}: bytes after the last field")))
    }
}

impl Connection {
    /// A connection with [`Config::default`].
    pub fn new() -> Self {
        Self::with(Config::default())
    }

    /// A connection with other sizes (tests, and a transport with a
    /// smaller packet limit).
    ///
    /// Zero sizes are raised to 1 and a window smaller than a packet to
    /// the packet size, so that every configuration can transfer data.
    pub fn with(config: Config) -> Self {
        let max_packet = config.max_packet.max(1);
        let config = Config {
            initial_window: config.initial_window.max(max_packet),
            max_packet,
            max_send_data: config.max_send_data.max(1),
        };
        Self {
            config,
            state: State::Unopened,
            remote_channel: 0,
            recv_window: config.initial_window,
            send_window: 0,
            remote_max_packet: 0,
            subsystem: Subsystem::NotRequested,
            eof_sent: false,
            eof_received: false,
            close_sent: false,
            pending_keepalives: 0,
            window_held: false,
            failed: None,
        }
    }

    /// The sizes in use.
    pub fn config(&self) -> Config {
        self.config
    }

    /// Whether the channel is confirmed and we have not closed it.
    pub fn is_open(&self) -> bool {
        self.state == State::Open && !self.close_sent && self.failed.is_none()
    }

    /// The protocol error that ended the connection, if one did.
    fn check_usable(&self) -> Result<()> {
        match &self.failed {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Whether the channel is closed on both sides (or was refused).
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    /// How many bytes the server may still send before our next adjust.
    pub fn recv_window(&self) -> u32 {
        self.recv_window
    }

    /// How many bytes the server's window still allows us to send.
    pub fn send_window(&self) -> u32 {
        self.send_window
    }

    /// Stops the window adjustments: received data still counts against
    /// the window, but the window is not given back, so a server that
    /// goes on sending runs out of it after at most
    /// [`Config::initial_window`] more bytes and waits (RFC 4254, section
    /// 5.2). For a consumer that is behind. Data beyond the window stays
    /// the protocol error it is.
    pub fn hold_window(&mut self) {
        self.window_held = true;
    }

    /// Whether [`Self::hold_window`] is in force.
    pub fn is_window_held(&self) -> bool {
        self.window_held
    }

    /// Ends [`Self::hold_window`]. Returns the
    /// `SSH_MSG_CHANNEL_WINDOW_ADJUST` that became due in the meantime
    /// (half of the window or more is used): send it. `None` when none
    /// is due, and when the server can send no more data anyway (it sent
    /// EOF, the channel is closed or closing, the connection failed).
    pub fn release_window(&mut self) -> Option<Reply> {
        self.window_held = false;
        if !self.is_open() || self.eof_received {
            return None;
        }
        self.adjust_if_due()
    }

    /// The server's maximum packet size (0 before the confirmation).
    pub fn remote_max_packet(&self) -> u32 {
        self.remote_max_packet
    }

    /// The server's number for our channel (valid once open).
    pub fn remote_channel(&self) -> u32 {
        self.remote_channel
    }

    /// How many keepalives await their reply.
    pub fn pending_keepalives(&self) -> u32 {
        self.pending_keepalives
    }

    /// `SSH_MSG_CHANNEL_OPEN` for a `session` channel (RFC 4254, section
    /// 6.1). Once per connection.
    pub fn open(&mut self) -> Result<Vec<u8>> {
        self.check_usable()?;
        if self.state != State::Unopened {
            return Err(invalid("the session channel was already opened"));
        }
        let mut out = Vec::with_capacity(1 + 4 + 7 + 12);
        out.push(msg::CHANNEL_OPEN);
        wire::put_string(&mut out, b"session")?;
        wire::put_u32(&mut out, LOCAL_CHANNEL);
        wire::put_u32(&mut out, self.config.initial_window);
        wire::put_u32(&mut out, self.config.max_packet);
        self.state = State::Opening;
        Ok(out)
    }

    fn check_open(&self) -> Result<()> {
        self.check_usable()?;
        if self.state != State::Open {
            return Err(invalid("the channel is not open"));
        }
        if self.close_sent {
            return Err(invalid("the channel was closed by us"));
        }
        Ok(())
    }

    /// `SSH_MSG_CHANNEL_REQUEST` `subsystem` with want reply TRUE (RFC
    /// 4254, section 6.5). Once per channel; it needs no window.
    pub fn request_subsystem(&mut self, name: &str) -> Result<Vec<u8>> {
        self.check_open()?;
        if self.subsystem != Subsystem::NotRequested {
            return Err(invalid("a subsystem was already requested on this channel"));
        }
        if name.is_empty() || name.len() > MAX_SUBSYSTEM_NAME_LEN {
            return Err(invalid("the subsystem name has an impossible length"));
        }
        let mut out = Vec::with_capacity(1 + 4 + 4 + 9 + 1 + 4 + name.len());
        out.push(msg::CHANNEL_REQUEST);
        wire::put_u32(&mut out, self.remote_channel);
        wire::put_string(&mut out, b"subsystem")?;
        out.push(1);
        wire::put_string(&mut out, name.as_bytes())?;
        self.subsystem = Subsystem::Pending;
        Ok(out)
    }

    /// `SSH_MSG_GLOBAL_REQUEST` `keepalive@openssh.com` with want reply
    /// TRUE. The server answers every global request in order, so
    /// [`Event::KeepaliveReply`] belongs to the oldest one outstanding.
    pub fn keepalive(&mut self) -> Result<Vec<u8>> {
        self.check_usable()?;
        if self.pending_keepalives >= MAX_PENDING_KEEPALIVES {
            return Err(invalid("too many keepalives without a reply"));
        }
        let mut out = Vec::with_capacity(1 + 4 + KEEPALIVE_REQUEST.len() + 1);
        out.push(msg::GLOBAL_REQUEST);
        wire::put_string(&mut out, KEEPALIVE_REQUEST.as_bytes())?;
        out.push(1);
        self.pending_keepalives += 1;
        Ok(out)
    }

    /// How many bytes of data may go into the next
    /// `SSH_MSG_CHANNEL_DATA` now: the smallest of the server's window,
    /// the server's maximum packet size and our own limit; 0 when the
    /// channel is not open, after our EOF, and while the window is empty
    /// (wait for [`Event::WindowAdjusted`]).
    pub fn sendable(&self) -> usize {
        if self.state != State::Open || self.close_sent || self.eof_sent || self.failed.is_some() {
            return 0;
        }
        let limit = self
            .send_window
            .min(self.remote_max_packet)
            .min(self.config.max_send_data);
        usize::try_from(limit).unwrap_or(usize::MAX)
    }

    /// The 9 bytes in front of `len` bytes of data in one
    /// `SSH_MSG_CHANNEL_DATA` payload, and the accounting for them: the
    /// window shrinks by `len`. The transport writes the header and then
    /// exactly `len` bytes of the caller's data into its packet buffer.
    /// `len` must be between 1 and [`sendable`](Self::sendable).
    pub fn data_header(&mut self, len: usize) -> Result<[u8; DATA_HEADER_LEN]> {
        self.check_usable()?;
        if len == 0 || len > self.sendable() {
            return Err(invalid(
                "channel data: more than the window and packet size allow now",
            ));
        }
        let len = u32::try_from(len).map_err(|_| invalid("channel data: too long"))?;
        self.send_window -= len;
        let mut header = [0u8; DATA_HEADER_LEN];
        let parts = [
            &[msg::CHANNEL_DATA][..],
            &self.remote_channel.to_be_bytes(),
            &len.to_be_bytes(),
        ];
        for (dst, src) in header.iter_mut().zip(parts.iter().flat_map(|p| p.iter())) {
            *dst = *src;
        }
        Ok(header)
    }

    /// Splits off what may be sent now: the header, the part of `data`
    /// that goes with it, and what is left for later. `None` when nothing
    /// may be sent now or `data` is empty.
    pub fn next_data<'d>(
        &mut self,
        data: &'d [u8],
    ) -> Option<([u8; DATA_HEADER_LEN], &'d [u8], &'d [u8])> {
        let len = data.len().min(self.sendable());
        let (now, later) = data.split_at_checked(len)?;
        let header = self.data_header(len).ok()?;
        Some((header, now, later))
    }

    fn channel_message(&self, number: u8) -> [u8; 5] {
        let id = self.remote_channel.to_be_bytes();
        let mut out = [number, 0, 0, 0, 0];
        for (dst, src) in out.iter_mut().skip(1).zip(id) {
            *dst = src;
        }
        out
    }

    /// `SSH_MSG_CHANNEL_EOF`: we send no more data (RFC 4254, section
    /// 5.3). It needs no window.
    pub fn eof(&mut self) -> Result<[u8; 5]> {
        self.check_open()?;
        if self.eof_sent {
            return Err(invalid("EOF was already sent"));
        }
        self.eof_sent = true;
        Ok(self.channel_message(msg::CHANNEL_EOF))
    }

    /// `SSH_MSG_CHANNEL_CLOSE`, once per channel; it needs no window and
    /// no EOF before it. Afterwards nothing is sent on the channel, and
    /// what the server still sends for it is dropped until its own close
    /// arrives ([`Event::Closed`]).
    pub fn close(&mut self) -> Result<[u8; 5]> {
        self.check_open()?;
        self.close_sent = true;
        Ok(self.channel_message(msg::CHANNEL_CLOSE))
    }

    /// Consumes one received payload (it starts with the message number)
    /// of the connection protocol: numbers 80 to 127.
    pub fn receive<'a>(&mut self, payload: &'a [u8]) -> Result<Received<'a>> {
        self.check_usable()?;
        let result = self.dispatch(payload);
        if let Err(error) = &result {
            self.failed = Some(error.clone());
        }
        result
    }

    fn dispatch<'a>(&mut self, payload: &'a [u8]) -> Result<Received<'a>> {
        let mut r = Reader::new(payload);
        let number = r.u8().map_err(|_| malformed("empty message"))?;
        match number {
            msg::GLOBAL_REQUEST => Self::on_global_request(&mut r),
            msg::REQUEST_SUCCESS | msg::REQUEST_FAILURE => self.on_global_reply(number, &r),
            msg::CHANNEL_OPEN => Self::on_open(&mut r),
            msg::CHANNEL_OPEN_CONFIRMATION => self.on_open_confirmation(&mut r),
            msg::CHANNEL_OPEN_FAILURE => self.on_open_failure(&mut r),
            msg::CHANNEL_WINDOW_ADJUST..=msg::CHANNEL_FAILURE => {
                self.on_channel_message(number, &mut r)
            }
            83..=89 | 101..=127 => Ok(Received::event(Event::Unimplemented(number))),
            other => Err(unexpected(format!(
                "message {other} does not belong to the connection protocol"
            ))),
        }
    }

    fn on_global_request<'a>(r: &mut Reader<'a>) -> Result<Received<'a>> {
        let name = r.string()?;
        let want_reply = r.u8()? != 0;
        // The request-specific data is not parsed: we support no request.
        Ok(Received {
            event: Event::GlobalRequest { name, want_reply },
            reply: want_reply.then(|| Reply::new(&[&[msg::REQUEST_FAILURE]])),
        })
    }

    fn on_global_reply<'a>(&mut self, number: u8, r: &Reader<'a>) -> Result<Received<'a>> {
        if self.pending_keepalives == 0 {
            return Err(unexpected(
                "a reply to a global request although none is outstanding",
            ));
        }
        if number == msg::REQUEST_FAILURE {
            finish(r, "SSH_MSG_REQUEST_FAILURE")?;
        }
        // Response data of SSH_MSG_REQUEST_SUCCESS is accepted and ignored.
        self.pending_keepalives -= 1;
        Ok(Received::event(Event::KeepaliveReply))
    }

    /// A channel the server wants to open: always refused.
    fn on_open<'a>(r: &mut Reader<'a>) -> Result<Received<'a>> {
        let channel_type = r.string()?;
        let sender = r.u32()?;
        r.u32()?;
        r.u32()?;
        // Type-specific data (addresses, ports) is not parsed: the open is
        // refused on its type alone.
        let reason = match channel_type {
            // The registered types, and the ones a client only gets after
            // asking for a forwarding, which we never do: prohibited.
            b"session"
            | b"x11"
            | b"forwarded-tcpip"
            | b"direct-tcpip"
            | b"auth-agent@openssh.com"
            | b"agent-connect"
            | b"forwarded-streamlocal@openssh.com"
            | b"direct-streamlocal@openssh.com" => OpenFailureReason::AdministrativelyProhibited,
            _ => OpenFailureReason::UnknownChannelType,
        };
        let description_len = u32::try_from(DESCRIPTION.len()).unwrap_or(0);
        let reply = Reply::new(&[
            &[msg::CHANNEL_OPEN_FAILURE],
            &sender.to_be_bytes(),
            &reason.code().to_be_bytes(),
            &description_len.to_be_bytes(),
            DESCRIPTION,
            &0u32.to_be_bytes(),
        ]);
        Ok(Received {
            event: Event::OpenRefused {
                channel_type,
                reason,
            },
            reply: Some(reply),
        })
    }

    fn on_open_confirmation<'a>(&mut self, r: &mut Reader<'a>) -> Result<Received<'a>> {
        if self.state != State::Opening {
            return Err(unexpected(
                "SSH_MSG_CHANNEL_OPEN_CONFIRMATION although no open is pending",
            ));
        }
        let recipient = r.u32()?;
        let sender = r.u32()?;
        let window = r.u32()?;
        let max_packet = r.u32()?;
        // Type-specific data may follow; a session has none.
        if recipient != LOCAL_CHANNEL {
            return Err(unexpected(
                "SSH_MSG_CHANNEL_OPEN_CONFIRMATION for a channel we did not open",
            ));
        }
        if max_packet == 0 {
            return Err(unexpected(
                "SSH_MSG_CHANNEL_OPEN_CONFIRMATION with a maximum packet size of 0",
            ));
        }
        self.remote_channel = sender;
        self.send_window = window;
        self.remote_max_packet = max_packet;
        self.state = State::Open;
        Ok(Received::event(Event::OpenConfirmed {
            send_window: window,
            max_packet,
        }))
    }

    fn on_open_failure<'a>(&mut self, r: &mut Reader<'a>) -> Result<Received<'a>> {
        if self.state != State::Opening {
            return Err(unexpected(
                "SSH_MSG_CHANNEL_OPEN_FAILURE although no open is pending",
            ));
        }
        let recipient = r.u32()?;
        let reason = OpenFailureReason::from_code(r.u32()?);
        let description = r.string()?;
        let language = r.string()?;
        finish(r, "SSH_MSG_CHANNEL_OPEN_FAILURE")?;
        if recipient != LOCAL_CHANNEL {
            return Err(unexpected(
                "SSH_MSG_CHANNEL_OPEN_FAILURE for a channel we did not open",
            ));
        }
        self.state = State::Closed;
        Ok(Received::event(Event::OpenFailed {
            reason,
            description,
            language,
        }))
    }

    /// Messages 93 to 100: they start with the recipient channel.
    fn on_channel_message<'a>(&mut self, number: u8, r: &mut Reader<'a>) -> Result<Received<'a>> {
        let recipient = r.u32()?;
        if self.state != State::Open || recipient != LOCAL_CHANNEL {
            return Err(unexpected(format!(
                "message {number} for channel {recipient}, which is not open"
            )));
        }
        if self.close_sent && number != msg::CHANNEL_CLOSE {
            // Sent before the server saw our close.
            return Ok(Received::event(Event::Ignored));
        }
        match number {
            msg::CHANNEL_WINDOW_ADJUST => {
                let add = r.u32()?;
                finish(r, "SSH_MSG_CHANNEL_WINDOW_ADJUST")?;
                // RFC 4254, section 5.2: "The window MUST NOT be increased
                // above 2^32 - 1 bytes."
                self.send_window = self.send_window.checked_add(add).ok_or_else(|| {
                    unexpected("SSH_MSG_CHANNEL_WINDOW_ADJUST raises the window above 2^32 - 1")
                })?;
                Ok(Received::event(Event::WindowAdjusted))
            }
            msg::CHANNEL_DATA => {
                let data = r.string()?;
                finish(r, "SSH_MSG_CHANNEL_DATA")?;
                let reply = self.account(data.len())?;
                Ok(Received {
                    event: Event::Data(data),
                    reply,
                })
            }
            msg::CHANNEL_EXTENDED_DATA => {
                let code = r.u32()?;
                let data = r.string()?;
                finish(r, "SSH_MSG_CHANNEL_EXTENDED_DATA")?;
                let reply = self.account(data.len())?;
                Ok(Received {
                    event: Event::ExtendedData { code, data },
                    reply,
                })
            }
            msg::CHANNEL_EOF => {
                finish(r, "SSH_MSG_CHANNEL_EOF")?;
                if self.eof_received {
                    return Err(unexpected("a second SSH_MSG_CHANNEL_EOF"));
                }
                self.eof_received = true;
                Ok(Received::event(Event::Eof))
            }
            msg::CHANNEL_CLOSE => {
                finish(r, "SSH_MSG_CHANNEL_CLOSE")?;
                // RFC 4254, section 5.3: "a party MUST send back an
                // SSH_MSG_CHANNEL_CLOSE unless it has already sent this
                // message for the channel".
                let reply = (!self.close_sent)
                    .then(|| Reply::new(&[&self.channel_message(msg::CHANNEL_CLOSE)]));
                self.close_sent = true;
                self.state = State::Closed;
                Ok(Received {
                    event: Event::Closed,
                    reply,
                })
            }
            msg::CHANNEL_REQUEST => self.on_request(r),
            _ => {
                // SSH_MSG_CHANNEL_SUCCESS and SSH_MSG_CHANNEL_FAILURE.
                finish(r, "reply to a channel request")?;
                if self.subsystem != Subsystem::Pending {
                    return Err(unexpected(
                        "a reply to a channel request although none is outstanding",
                    ));
                }
                self.subsystem = Subsystem::Answered;
                Ok(Received::event(if number == msg::CHANNEL_SUCCESS {
                    Event::SubsystemAccepted
                } else {
                    Event::SubsystemRefused
                }))
            }
        }
    }

    /// Counts received data against the window we granted and decides
    /// whether to give the window back.
    fn account(&mut self, len: usize) -> Result<Option<Reply>> {
        if self.eof_received {
            return Err(unexpected("channel data after SSH_MSG_CHANNEL_EOF"));
        }
        let len = u32::try_from(len).map_err(|_| unexpected("channel data too long"))?;
        if len > self.config.max_packet {
            return Err(unexpected(
                "channel data longer than the maximum packet size we advertised",
            ));
        }
        // RFC 4254, section 5.2 lets us ignore data beyond the window.
        // Dropping bytes would corrupt the subsystem's stream, so it is an
        // error instead.
        self.recv_window = self
            .recv_window
            .checked_sub(len)
            .ok_or_else(|| unexpected("channel data beyond the window we granted"))?;
        if self.window_held {
            // The consumer is behind: the server has to wait.
            return Ok(None);
        }
        Ok(self.adjust_if_due())
    }

    /// Half of the window is used: gives all of it back in one message.
    fn adjust_if_due(&mut self) -> Option<Reply> {
        if self.recv_window > self.config.initial_window / 2 {
            return None;
        }
        let add = self.config.initial_window - self.recv_window;
        self.recv_window = self.config.initial_window;
        Some(Reply::new(&[
            &[msg::CHANNEL_WINDOW_ADJUST],
            &self.remote_channel.to_be_bytes(),
            &add.to_be_bytes(),
        ]))
    }

    fn on_request<'a>(&mut self, r: &mut Reader<'a>) -> Result<Received<'a>> {
        let request_type = r.string()?;
        let want_reply = r.u8()? != 0;
        let event = match request_type {
            b"exit-status" => {
                let status = r.u32()?;
                finish(r, "exit-status")?;
                Event::ExitStatus(status)
            }
            b"exit-signal" => {
                let signal = r.string()?;
                let core_dumped = r.u8()? != 0;
                let message = r.string()?;
                r.string()?;
                finish(r, "exit-signal")?;
                Event::ExitSignal {
                    signal,
                    core_dumped,
                    message,
                }
            }
            b"eow@openssh.com" => Event::Eow,
            // Type-specific data of anything else is not parsed.
            _ => Event::ChannelRequest {
                request_type,
                want_reply,
            },
        };
        // We fulfil no request of the server (RFC 4254, section 5.4).
        let reply = want_reply.then(|| Reply::new(&[&self.channel_message(msg::CHANNEL_FAILURE)]));
        Ok(Received { event, reply })
    }
}

impl Default for Connection {
    fn default() -> Self {
        Self::new()
    }
}
