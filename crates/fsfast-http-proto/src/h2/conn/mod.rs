//! The client's side of one HTTP/2 connection (RFC 9113), without I/O: no
//! socket, no clock and no task.
//!
//! The caller owns the transport and calls:
//!
//! * [`Connection::receive`] with what arrived, then
//!   [`Connection::poll_event`] until it returns `None`;
//! * [`Connection::open`] for a request, [`Connection::send_data`] for its
//!   content, [`Connection::consume`] when the reader took response octets and
//!   [`Connection::cancel`] when it drops a request or a response;
//! * [`Connection::take_output`] for the octets to write, when the transport
//!   can take them. A frame of [`Connection::send_data`] is written after
//!   them;
//! * [`Connection::poll_timeout`] and [`Connection::handle_timeout`] with the
//!   time, which only comes in as an argument.
//!
//! Everything the server controls has a limit ([`limits`]). After a
//! connection error every request has failed, `GOAWAY` is the last thing
//! written and the transport is to be closed.

mod message;
mod receive;
mod stream;
mod types;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Instant;

use bytes::{Bytes, BytesMut};

use self::stream::{Resets, Stream};
pub use self::types::{
    Config, ConnectionError, Event, Failure, FailureKind, Request, SendError, Violation, limits,
};
use super::frame::{
    ErrorCode, FrameDecoder, HEADER_LEN, MAX_WINDOW, MaxFrameSize, Settings, StreamId, data_header,
    write_field_block, write_goaway, write_ping, write_rst_stream, write_settings,
    write_window_update,
};
use crate::Method;
use crate::hpack;

/// The 24 octets a client's connection begins with (RFC 9113, 3.4).
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The window of a new stream or connection before any setting.
const DEFAULT_WINDOW: u32 = 65_535;

/// One field block that is not complete.
#[derive(Debug)]
struct Block {
    stream: StreamId,
    end_stream: bool,
    octets: BytesMut,
    continuations: u32,
}

/// The state of one connection.
pub struct Connection {
    config: Config,
    decoder: FrameDecoder,
    hpack_in: hpack::Decoder,
    hpack_out: hpack::Encoder,
    /// Frames to write, whole, in order.
    out: BytesMut,
    scratch: BytesMut,
    events: VecDeque<Event>,
    /// Sorted by identifier when the connection ends.
    streams: HashMap<u32, Stream>,
    /// Streams that are open or half-closed.
    active: u32,
    next_id: u32,
    resets: Resets,
    block: Option<Block>,
    send_window: i64,
    recv_window: i64,
    consumed: u64,
    update_due: Vec<StreamId>,
    peer_window: u32,
    peer_frame: MaxFrameSize,
    peer_streams: Option<u32>,
    got_settings: bool,
    awaiting_ack: bool,
    settings_deadline: Option<Instant>,
    ping: Option<([u8; 8], Instant)>,
    pings_sent: u64,
    /// Acknowledgements and resets in `out`.
    control: u32,
    ping_acks: u32,
    settings_acks: u32,
    error_resets: u32,
    allowance: u32,
    data_octets: u64,
    small_cost: u64,
    /// The last stream the server's `GOAWAY` names, and its code.
    goaway: Option<(u32, ErrorCode)>,
    /// We sent `GOAWAY` without an error.
    closing: bool,
    /// The server sent `HTTP_1_1_REQUIRED`.
    http1_required: bool,
    /// Streams assumed to be allowed before the server's `SETTINGS`.
    assumed_streams: u32,
    failed: Option<ConnectionError>,
}

/// The counts only: the buffers hold request fields, secrets among them.
impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("active_streams", &self.active)
            .field("next_stream_id", &self.next_id)
            .field("goaway", &self.goaway)
            .field("error", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// A new connection. Its preface, `SETTINGS` and connection window are
    /// the first output. `now` starts the settings timeout.
    #[must_use]
    pub fn new(mut config: Config, now: Instant) -> Self {
        config.stream_window = config.stream_window.clamp(DEFAULT_WINDOW, MAX_WINDOW);
        config.connection_window = config.connection_window.clamp(DEFAULT_WINDOW, MAX_WINDOW);
        config.header_table_size = config
            .header_table_size
            .max(hpack::limits::DEFAULT_TABLE_SIZE);
        let mut out = BytesMut::new();
        out.extend_from_slice(PREFACE);
        let settings = Settings {
            header_table_size: (config.header_table_size != hpack::limits::DEFAULT_TABLE_SIZE)
                .then_some(config.header_table_size),
            push_disabled: true,
            initial_window_size: Some(config.stream_window),
            max_header_list_size: u32::try_from(hpack::limits::MAX_HEADER_LIST_SIZE).ok(),
            ..Settings::default()
        };
        // The window was clamped, so neither write can fail.
        let _ = write_settings(&settings, &mut out);
        let _ = write_window_update(None, config.connection_window - DEFAULT_WINDOW, &mut out);
        Connection {
            decoder: FrameDecoder::new(),
            hpack_in: hpack::Decoder::new(),
            hpack_out: hpack::Encoder::new(),
            out,
            scratch: BytesMut::new(),
            events: VecDeque::new(),
            streams: HashMap::new(),
            active: 0,
            next_id: config.first_stream_id | 1,
            resets: Resets::default(),
            block: None,
            send_window: i64::from(DEFAULT_WINDOW),
            recv_window: i64::from(config.connection_window),
            consumed: 0,
            update_due: Vec::new(),
            peer_window: DEFAULT_WINDOW,
            peer_frame: MaxFrameSize::MIN,
            peer_streams: None,
            got_settings: false,
            awaiting_ack: true,
            settings_deadline: config
                .settings_timeout
                .and_then(|after| now.checked_add(after)),
            ping: None,
            pings_sent: 0,
            control: 0,
            ping_acks: 0,
            settings_acks: 0,
            error_resets: 0,
            allowance: limits::ALLOWANCE,
            data_octets: 0,
            small_cost: 0,
            goaway: None,
            closing: false,
            http1_required: false,
            assumed_streams: limits::INITIAL_MAX_STREAMS,
            failed: None,
            config,
        }
    }

    /// Why the connection ended, if it did.
    #[must_use]
    pub fn error(&self) -> Option<ConnectionError> {
        self.failed
    }

    /// The next thing that happened.
    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Streams that are open or half-closed.
    #[must_use]
    pub fn active_streams(&self) -> u32 {
        self.active
    }

    /// Streams the connection keeps anything for: the active ones, those with
    /// unread content and the remembered resets.
    #[must_use]
    pub fn tracked_streams(&self) -> usize {
        self.streams.len() + self.resets.len()
    }

    /// Whether the server has said, with `RST_STREAM` on any stream or with
    /// `GOAWAY`, that it requires HTTP/1.1 (`HTTP_1_1_REQUIRED`).
    #[must_use]
    pub fn http1_required(&self) -> bool {
        self.http1_required
    }

    /// Whether the server's `SETTINGS` have arrived, so that
    /// [`Connection::max_streams`] is what it said.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.got_settings
    }

    /// Assume `most` streams instead of 100 until the server's `SETTINGS`:
    /// what another connection to the same server was told.
    pub fn assume_max_streams(&mut self, most: u32) {
        self.assumed_streams = most.min(limits::INITIAL_MAX_STREAMS);
    }

    /// How many streams may be open at a time: 100 (or what
    /// [`Connection::assume_max_streams`] said) until the server's
    /// `SETTINGS`, then what they say.
    #[must_use]
    pub fn max_streams(&self) -> u32 {
        if self.got_settings {
            self.peer_streams.unwrap_or(u32::MAX)
        } else {
            self.assumed_streams
        }
    }

    /// Whether [`Connection::open`] would take a stream now.
    #[must_use]
    pub fn can_open(&self) -> bool {
        self.refusal().is_none()
    }

    fn refusal(&self) -> Option<SendError> {
        if self.failed.is_some() || self.closing {
            Some(SendError::Closed)
        } else if self.goaway.is_some() {
            Some(SendError::GoingAway)
        } else if self.next_id > limits::LAST_NEW_STREAM {
            Some(SendError::Exhausted)
        } else if self.active >= self.max_streams() {
            Some(SendError::TooManyStreams)
        } else {
            None
        }
    }

    /// Open a stream and put its `HEADERS` into the output.
    pub fn open(&mut self, request: &Request<'_>) -> Result<StreamId, SendError> {
        if let Some(error) = self.refusal() {
            return Err(error);
        }
        let length = message::check_request(request)?;
        let id = StreamId::new(self.next_id).ok_or(SendError::Exhausted)?;
        self.scratch.clear();
        message::encode_request(&mut self.hpack_out, request, &mut self.scratch);
        write_field_block(
            id,
            &self.scratch,
            request.end_stream,
            self.peer_frame,
            &mut self.out,
        );
        self.next_id = self.next_id.saturating_add(2);
        self.active += 1;
        self.streams.insert(
            id.get(),
            Stream {
                head_request: *request.method == Method::HEAD,
                local_closed: request.end_stream,
                send_window: i64::from(self.peer_window),
                recv_window: i64::from(self.config.stream_window),
                send_left: length,
                ..Stream::default()
            },
        );
        Ok(id)
    }

    /// Take the next `DATA` frame of a request's content off `data`: its
    /// header and its payload, to be written in that order. `end` says that
    /// `data` is the last of the content.
    ///
    /// `Ok(None)` means nothing can be sent now: a window is used up, or
    /// [`Connection::take_output`] has not taken what goes first.
    pub fn send_data(
        &mut self,
        id: StreamId,
        data: &mut Bytes,
        end: bool,
    ) -> Result<Option<([u8; HEADER_LEN], Bytes)>, SendError> {
        if self.failed.is_some() {
            return Err(SendError::Closed);
        }
        let stream = self
            .streams
            .get_mut(&id.get())
            .filter(|s| !s.local_closed)
            .ok_or(SendError::NoSuchStream)?;
        let len = data.len() as u64;
        if stream
            .send_left
            .is_some_and(|left| len > left || (end && len < left))
        {
            return Err(SendError::BodyLength);
        }
        if !self.out.is_empty() || (data.is_empty() && !end) {
            return Ok(None);
        }
        let window = self.send_window.min(stream.send_window).max(0);
        let n = data
            .len()
            .min(self.peer_frame.get() as usize)
            .min(usize::try_from(window).unwrap_or(usize::MAX));
        if n == 0 && !data.is_empty() {
            return Ok(None);
        }
        let end = end && n == data.len();
        let header =
            data_header(id, n, end, self.peer_frame).map_err(|_| SendError::Invalid("frame"))?;
        // `n` is at most a window.
        let sent = n as i64;
        stream.send_window -= sent;
        self.send_window -= sent;
        if let Some(left) = &mut stream.send_left {
            *left = left.saturating_sub(n as u64);
        }
        let payload = data.split_to(n);
        if end {
            stream.local_closed = true;
            if stream.remote_closed {
                self.active -= 1;
                if stream.unconsumed == 0 {
                    self.streams.remove(&id.get());
                }
            }
        }
        Ok(Some((header, payload)))
    }

    /// The reader took `n` octets of the stream's content.
    pub fn consume(&mut self, id: StreamId, n: usize) {
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return;
        };
        let (n, freed) = stream.take(n as u64);
        self.small_cost = self.small_cost.saturating_sub(freed);
        self.consumed += n;
        if !stream.remote_closed {
            stream.consumed += n;
            self.stream_credit(id);
        } else if stream.closed() && stream.unconsumed == 0 {
            self.streams.remove(&id.get());
        }
    }

    /// Note that the stream's `WINDOW_UPDATE` is due: half a window is back.
    fn stream_credit(&mut self, id: StreamId) {
        let half = u64::from(self.config.stream_window / 2);
        if let Some(stream) = self.streams.get_mut(&id.get())
            && !stream.update_due
            && stream.consumed >= half
        {
            stream.update_due = true;
            self.update_due.push(id);
        }
    }

    /// The caller drops the request or the response of a stream: reset it if
    /// it is not over, and give back what was not read.
    pub fn cancel(&mut self, id: StreamId) {
        if self.failed.is_some() {
            return;
        }
        if let Some(stream) = self.streams.get(&id.get())
            && !stream.closed()
        {
            write_rst_stream(id, ErrorCode::CANCEL, &mut self.out);
            self.control += 1;
            self.resets.insert(id.get(), stream.recv_window);
        }
        self.forget(id);
    }

    /// Drop a stream: what it had unread counts as read for the connection.
    fn forget(&mut self, id: StreamId) {
        if let Some(stream) = self.streams.remove(&id.get()) {
            self.consumed += stream.unconsumed;
            self.small_cost = self.small_cost.saturating_sub(stream.small_cost);
            if !stream.closed() {
                self.active -= 1;
            }
        }
    }

    /// Whether [`Connection::take_output`] has anything.
    #[must_use]
    pub fn has_output(&self) -> bool {
        !self.out.is_empty()
            || (self.failed.is_none()
                && (!self.update_due.is_empty()
                    || self.consumed >= u64::from(self.config.connection_window / 2)))
    }

    /// Append the frames that are due to `out`.
    pub fn take_output(&mut self, out: &mut BytesMut) {
        if self.failed.is_none() {
            self.window_updates();
        }
        out.extend_from_slice(&self.out);
        self.out.clear();
        self.control = 0;
        self.ping_acks = 0;
        self.settings_acks = 0;
    }

    /// One `WINDOW_UPDATE` for the connection and one per stream, however
    /// often the reader took something.
    fn window_updates(&mut self) {
        // Both sums stay within their window, so they fit 31 bits.
        for id in std::mem::take(&mut self.update_due) {
            if let Some(stream) = self.streams.get_mut(&id.get()) {
                stream.update_due = false;
                let n = stream.consumed.min(u64::from(MAX_WINDOW)) as u32;
                if !stream.remote_closed && write_window_update(Some(id), n, &mut self.out).is_ok()
                {
                    stream.recv_window += i64::from(n);
                    stream.consumed = 0;
                }
            }
        }
        if self.consumed >= u64::from(self.config.connection_window / 2) {
            let n = self.consumed.min(u64::from(MAX_WINDOW)) as u32;
            if write_window_update(None, n, &mut self.out).is_ok() {
                self.recv_window += i64::from(n);
                self.consumed -= u64::from(n);
            }
        }
    }

    /// Send a `PING`, unless one is waiting for its answer.
    pub fn ping(&mut self, now: Instant) -> bool {
        if self.failed.is_some() || self.ping.is_some() {
            return false;
        }
        let Some(deadline) = now.checked_add(self.config.ping_timeout) else {
            return false;
        };
        self.pings_sent += 1;
        let payload = self.pings_sent.to_be_bytes();
        write_ping(false, payload, &mut self.out);
        self.ping = Some((payload, deadline));
        true
    }

    /// When [`Connection::handle_timeout`] is wanted.
    #[must_use]
    pub fn poll_timeout(&self) -> Option<Instant> {
        if self.failed.is_some() {
            return None;
        }
        let ping = self.ping.map(|(_, at)| at);
        ping.into_iter().chain(self.settings_deadline).min()
    }

    /// Act on the deadlines that `now` has reached.
    pub fn handle_timeout(&mut self, now: Instant) {
        if self.failed.is_some() {
            return;
        }
        if self.ping.is_some_and(|(_, at)| at <= now) {
            write_goaway(None, ErrorCode::NO_ERROR, &mut self.out);
            self.end(ConnectionError::PingTimeout);
        } else if self.settings_deadline.is_some_and(|at| at <= now) {
            self.fail(ErrorCode::SETTINGS_TIMEOUT, Violation::SettingsTimeout);
        }
    }

    /// Shut down in order: `GOAWAY(NO_ERROR)`, no new stream; those that are
    /// open go on.
    pub fn close(&mut self) {
        if self.failed.is_none() && !self.closing {
            self.closing = true;
            write_goaway(None, ErrorCode::NO_ERROR, &mut self.out);
        }
    }

    /// The transport ended: every request that is not answered failed.
    pub fn eof(&mut self) {
        if self.failed.is_none() {
            let error = match self.goaway {
                Some((_, code)) if code != ErrorCode::NO_ERROR => ConnectionError::GoAway(code),
                _ => ConnectionError::Closed,
            };
            self.end(error);
        }
    }

    /// A connection error: `GOAWAY` with `code`, and the end.
    fn fail(&mut self, code: ErrorCode, violation: Violation) {
        write_goaway(None, code, &mut self.out);
        self.end(ConnectionError::Local { code, violation });
    }

    fn end(&mut self, error: ConnectionError) {
        self.failed = Some(error);
        self.block = None;
        self.ping = None;
        let mut ids: Vec<u32> = self.streams.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let (Some(stream), Some(id)) = (self.streams.remove(&id), StreamId::new(id)) else {
                continue;
            };
            if stream.closed() {
                continue;
            }
            self.events.push_back(if stream.remote_closed {
                Event::StopSending { stream: id }
            } else {
                Event::Failed {
                    stream: id,
                    failure: Failure {
                        kind: FailureKind::Connection(error),
                        unprocessed: false,
                    },
                }
            });
        }
        self.active = 0;
        self.update_due.clear();
    }
}
