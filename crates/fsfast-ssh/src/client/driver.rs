//! The second phase of a connection: one task that owns the socket and
//! serves the session channel.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Sleep;

use super::error::{ClientError, ClientErrorKind, ClientResult};
use super::handshake::flush_last;
use super::shared::{BufferPeaks, Fill, Shared};
use super::{
    CLOSE_FLUSH_TIMEOUT, Config, OUTPUT_HIGH_WATER, OUTPUT_REPLY_BUDGET, RECV_ITEM_OVERHEAD,
    SEND_QUEUE_LEN, now,
};
use crate::channel::{self, Connection, DATA_HEADER_LEN};
use crate::transport::codec::{HEADER_LEN, MAX_TRAILER_LEN};
use crate::transport::{
    DisconnectReason, Event, MAX_HELD_PAYLOAD_BYTES, NegotiatedAlgorithms, Transport,
    TransportErrorKind, escape_for_message,
};

/// Channel data of one socket read is collected in blocks of this size:
/// one allocation per 128 KiB received, and a reader that keeps a slice
/// keeps at most this much alive with it.
const RECEIVE_BLOCK: usize = 128 * 1024;

/// What the server sent on the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Incoming {
    /// `SSH_MSG_CHANNEL_DATA`: the next bytes of the subsystem's output.
    /// A chunk is whatever one read of the socket held, not one message.
    Data(Bytes),
    /// `SSH_MSG_CHANNEL_EXTENDED_DATA`: bytes of another stream (`code`
    /// 1 is stderr), kept apart from the data. **Raw bytes of the
    /// server.**
    ExtendedData {
        /// The `data_type_code`.
        code: u32,
        /// The bytes.
        data: Bytes,
    },
    /// `SSH_MSG_CHANNEL_EOF`: the server sends no more data.
    Eof,
}

impl Incoming {
    /// What the item counts against [`Config::recv_queue_bytes`] while it
    /// waits for the reader.
    pub(super) fn cost(&self) -> usize {
        // The item itself is charged too: a server may send its data a
        // byte at a time.
        RECV_ITEM_OVERHEAD
            + match self {
                Self::Data(data) | Self::ExtendedData { data, .. } => data.len(),
                Self::Eof => 0,
            }
    }

    /// Whether the item is data without a byte: nothing a reader could
    /// use, and nothing the window pays for, so it is not queued.
    pub(super) fn is_empty_data(&self) -> bool {
        match self {
            Self::Data(data) | Self::ExtendedData { data, .. } => data.is_empty(),
            Self::Eof => false,
        }
    }
}

/// What a [`ChannelWriter`] asks the driver for, in order.
enum Command {
    Data(Bytes),
    Eof,
    Close,
}

/// An open channel with its subsystem running, and the connection that
/// carries it.
#[derive(Debug)]
pub struct Channel {
    /// Sends to the subsystem.
    pub writer: ChannelWriter,
    /// Receives from the subsystem.
    pub reader: ChannelReader,
    /// The connection: its state, and the way to end it.
    pub handle: ConnectionHandle,
}

/// The sending half of the channel. Clones send into the same stream of
/// bytes, each [`send`](Self::send) as one piece.
#[derive(Clone)]
pub struct ChannelWriter {
    commands: mpsc::Sender<Command>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ChannelWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelWriter").finish_non_exhaustive()
    }
}

impl ChannelWriter {
    async fn command(&self, command: Command) -> ClientResult<()> {
        self.commands
            .send(command)
            .await
            .map_err(|_| self.shared.send_error())
    }

    /// Queues `data` for the subsystem and returns once the driver has
    /// room for it: it waits while the queue is full, which it is while
    /// the server's window is closed or the socket does not take our
    /// bytes. The data is on its way, not yet delivered, when this
    /// returns.
    ///
    /// Fails with the error that ended the connection, or with
    /// [`ClientErrorKind::ChannelClosed`] / [`ClientErrorKind::Closed`]
    /// after an orderly end.
    ///
    /// After [`eof`](Self::eof) or [`close`](Self::close) of any clone it
    /// fails with [`ClientErrorKind::Usage`]: the data would have nowhere
    /// to go (RFC 4254, section 5.3).
    pub async fn send(&self, data: Bytes) -> ClientResult<()> {
        if self.shared.write_ended.load(Ordering::Acquire) {
            // The end of the connection explains more than the misuse.
            let state = self.shared.lock();
            if state.finished {
                drop(state);
                return Err(self.shared.send_error());
            }
            return Err(ClientError::usage(
                "data after the end of the channel's sending side",
            ));
        }
        self.command(Command::Data(data)).await
    }

    /// Sends `SSH_MSG_CHANNEL_EOF` after everything queued so far: no
    /// more data will follow.
    pub async fn eof(&self) -> ClientResult<()> {
        self.shared.write_ended.store(true, Ordering::Release);
        self.command(Command::Eof).await
    }

    /// Closes the channel after everything queued so far (EOF, then
    /// `SSH_MSG_CHANNEL_CLOSE`). When the server has closed it too, the
    /// connection is ended in good order. Dropping every writer does the
    /// same.
    ///
    /// **Data the server still sends is discarded from then on**: after
    /// our close (this call, or the last writer dropped) the
    /// [`ChannelReader`] gets what it was given before and then
    /// `Ok(None)`, also when the server had more on the way (RFC 4254,
    /// section 5.3: a closed channel takes no data). A caller that wants
    /// the server's last bytes sends [`eof`](Self::eof), reads until the
    /// reader ends, and closes then.
    pub async fn close(&self) -> ClientResult<()> {
        self.shared.write_ended.store(true, Ordering::Release);
        self.command(Command::Close).await
    }
}

/// The receiving half of the channel.
pub struct ChannelReader {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ChannelReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelReader").finish_non_exhaustive()
    }
}

impl ChannelReader {
    /// The next piece the server sent. `Ok(None)`: the channel was
    /// closed in good order (by the server, or by us). `Err`: the
    /// connection died; the error says how, and is the one the writer
    /// and the handle report. Everything received before the end is
    /// delivered first.
    ///
    /// After our own close ([`ChannelWriter::close`], or every writer
    /// dropped) what the server sends is discarded, not delivered: the
    /// reader ends with `Ok(None)` without it.
    pub async fn recv(&mut self) -> ClientResult<Option<Incoming>> {
        poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// [`Self::recv`] as a poll function.
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<ClientResult<Option<Incoming>>> {
        let mut wake_driver = None;
        let result = {
            let mut state = self.shared.lock();
            if let Some(item) = state.queue.pop_front() {
                state.queued_bytes = state.queued_bytes.saturating_sub(item.cost());
                // The driver gives the window back, and reads again if
                // it had stopped, at half of the mark that stopped it,
                // so that it is not woken for every chunk taken.
                let mut wake = false;
                if state.window_held && state.queued_bytes <= self.shared.recv_queue_bytes / 2 {
                    state.window_held = false;
                    wake = true;
                }
                if state.driver_stalled && state.queued_bytes <= self.shared.recv_queue_limit / 2 {
                    state.driver_stalled = false;
                    wake = true;
                }
                if wake {
                    wake_driver = state.driver_waker.take();
                }
                Poll::Ready(Ok(Some(item)))
            } else if state.finished {
                Poll::Ready(match &state.error {
                    Some(e) => Err(e.clone()),
                    None => Ok(None),
                })
            } else {
                if !state
                    .reader_waker
                    .as_ref()
                    .is_some_and(|w| w.will_wake(cx.waker()))
                {
                    state.reader_waker = Some(cx.waker().clone());
                }
                Poll::Pending
            }
        };
        if let Some(waker) = wake_driver {
            waker.wake();
        }
        result
    }
}

impl Drop for ChannelReader {
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock();
            state.reader_gone = true;
            state.queue.clear();
            state.queued_bytes = 0;
            state.window_held = false;
            state.driver_stalled = false;
        }
        self.shared.wake_driver();
    }
}

/// The connection behind a [`Channel`]. Dropping it ends the connection
/// (with `SSH_MSG_DISCONNECT`), as [`Self::disconnect`] does.
pub struct ConnectionHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ConnectionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHandle")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl ConnectionHandle {
    /// Whether the connection has ended.
    pub fn is_closed(&self) -> bool {
        self.shared.lock().finished
    }

    /// The error that ended the connection; `None` while it lives and
    /// after an orderly end.
    pub fn error(&self) -> Option<ClientError> {
        self.shared.lock().error.clone()
    }

    /// The algorithms of the latest key exchange.
    pub fn negotiated(&self) -> Option<NegotiatedAlgorithms> {
        self.shared.lock().negotiated
    }

    /// How many key exchanges the connection has completed (the first
    /// one included).
    pub fn key_exchanges(&self) -> u64 {
        self.shared.lock().kex_count
    }

    /// The exit status of the subsystem, if the server reported one.
    pub fn exit_status(&self) -> Option<u32> {
        self.shared.lock().exit_status
    }

    /// The most the connection's buffers have held so far.
    #[doc(hidden)]
    pub fn buffer_peaks(&self) -> BufferPeaks {
        self.shared.buffer_peaks()
    }

    /// Asks for a key exchange now. The limits of the transport's
    /// configuration start one by themselves; this is for a caller with
    /// a policy of its own.
    pub fn rekey(&self) {
        self.shared.lock().rekey = true;
        self.shared.wake_driver();
    }

    /// Waits until the connection has ended and returns the error that
    /// ended it (`None`: in good order).
    ///
    /// Cheap to call again and again (in a `select!` loop): a call that
    /// is dropped before the end leaves nothing behind.
    pub async fn closed(&self) -> Option<ClientError> {
        loop {
            // Registered before the state is looked at, so that an end
            // between the look and the wait is not missed; a dropped
            // `Notified` takes itself off the list.
            let ended = self.shared.done.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            {
                let state = self.shared.lock();
                if state.finished {
                    return state.error.clone();
                }
            }
            ended.await;
        }
    }

    /// Ends the connection: `SSH_MSG_DISCONNECT` (reason "by
    /// application") is sent as far as the socket takes it, and both
    /// halves of the channel see the end. Returns when the driver has
    /// stopped.
    pub async fn disconnect(&self) {
        self.shared.lock().disconnect = true;
        self.shared.wake_driver();
        self.closed().await;
    }
}

impl Drop for ConnectionHandle {
    fn drop(&mut self) {
        self.shared.lock().disconnect = true;
        self.shared.wake_driver();
    }
}

/// Spawns the driver and waits until the subsystem runs.
pub(super) async fn start<S>(
    stream: S,
    transport: Transport,
    config: Config,
    subsystem: &str,
) -> ClientResult<Channel>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // One channel data message must fit one packet of the transport.
    let room = config
        .transport
        .max_send_payload
        .saturating_sub(DATA_HEADER_LEN);
    let mut channel_config = config.channel;
    // What we advertise as our maximum packet size is what the transport
    // accepts: a server that fills it must not be cut off for a packet
    // that is too long.
    channel_config.max_packet = channel_config
        .max_packet
        .min(max_receivable_data(&config.transport));
    channel_config.max_send_data = channel_config
        .max_send_data
        .min(u32::try_from(room).unwrap_or(u32::MAX));
    if channel_config.max_send_data == 0 {
        return Err(ClientError::new(
            ClientErrorKind::InvalidConfig,
            "max_send_payload leaves no room for channel data",
        ));
    }
    let conn = Connection::with(channel_config);
    // The limit of the reader's queue, for the window the channel really
    // grants.
    let mut effective = config.clone();
    effective.channel = conn.config();
    let shared = Arc::new(Shared::new(
        config.recv_queue_bytes,
        effective.recv_queue_limit(),
        transport.negotiated().copied(),
        1,
    ));
    let (commands_tx, commands_rx) = mpsc::channel(SEND_QUEUE_LEN);
    let (opened_tx, opened_rx) = oneshot::channel();
    // Made before the first await: if this future is dropped (a timeout),
    // the handle's drop tells the driver to end the connection.
    let channel = Channel {
        writer: ChannelWriter {
            commands: commands_tx,
            shared: shared.clone(),
        },
        reader: ChannelReader {
            shared: shared.clone(),
        },
        handle: ConnectionHandle {
            shared: shared.clone(),
        },
    };
    let start = now();
    // See "Back-pressure" in the module documentation: our own data takes
    // the output up to the high-water mark and one packet; what is above
    // that are answers.
    let mut transport = transport;
    transport.set_unsent_output_limit(
        OUTPUT_HIGH_WATER
            .saturating_add(config.transport.max_send_payload)
            .saturating_add(HEADER_LEN + MAX_TRAILER_LEN)
            .saturating_add(OUTPUT_REPLY_BUDGET),
    );
    let driver = Driver {
        _guard: FinishGuard(shared.clone()),
        stream,
        transport,
        conn,
        commands: commands_rx,
        commands_open: true,
        shared,
        opened: Some(opened_tx),
        subsystem: subsystem.to_owned(),
        sending: None,
        eof_sent: false,
        received: BytesMut::new(),
        window_held: false,
        stalled: false,
        need_flush: false,
        got_bytes: false,
        last_rx: start,
        keepalive: config.keepalive_interval.filter(|d| !d.is_zero()),
        // The channel counts at most this many (see `Config::keepalive_max`).
        keepalive_max: config.keepalive_max.min(channel::MAX_PENDING_KEEPALIVES),
        keepalive_due: config
            .keepalive_interval
            .filter(|d| !d.is_zero())
            .and_then(|d| start.checked_add(d)),
        timer: Box::pin(tokio::time::sleep(Duration::ZERO)),
        timer_deadline: None,
    };
    tokio::spawn(driver.run());
    match opened_rx.await {
        Ok(Ok(())) => Ok(channel),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(channel.handle.error().unwrap_or_else(ClientError::closed)),
    }
}

/// The longest data string of a channel data message that the transport
/// takes from the server under `config`: the payload of the longest
/// packet with the longest padding a sender may need (`packet_length`
/// counts the padding length byte and at least four bytes of padding, up
/// to a cipher block more: RFC 4253, section 6), and no more than a
/// payload may be after decompression, less the header of
/// `SSH_MSG_CHANNEL_EXTENDED_DATA`, the longer of the two data messages.
fn max_receivable_data(config: &crate::transport::Config) -> u32 {
    /// The padding length byte and the most padding that the smallest
    /// padded length of a payload has: 4 + (block size 16 - 1).
    const PACKET_OVERHEAD: u32 = 1 + 19;
    /// Message number, recipient channel, data type code, string length.
    const EXTENDED_DATA_HEADER_LEN: u32 = 13;
    let by_packet = config.max_packet_length.saturating_sub(PACKET_OVERHEAD);
    let by_payload = u32::try_from(config.max_inflated_payload).unwrap_or(u32::MAX);
    by_packet
        .min(by_payload)
        .saturating_sub(EXTENDED_DATA_HEADER_LEN)
}

/// Marks the connection as ended when the driver goes without having
/// said how: its task was cancelled (the runtime was shut down) or it
/// panicked. Without it the reader and [`ConnectionHandle::closed`]
/// would wait for ever.
struct FinishGuard(Arc<Shared>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.finish_if_unfinished(ClientError::new(
            ClientErrorKind::Aborted,
            "the task that runs the connection stopped before the connection ended \
             (its runtime was shut down, or it panicked)",
        ));
    }
}

/// What to do about a message once its borrow of the transport's buffer
/// has ended.
enum After {
    Nothing,
    RequestSubsystem,
    Opened,
    Item(Incoming),
    ExitStatus(u32),
    Unimplemented(u32),
    KexDone,
    HostKeyChanged,
    PeerStoppedReading,
    /// The server refused the channel or the subsystem: we leave.
    Refused(ClientError),
    /// The server broke the connection protocol.
    Protocol(String),
}

struct Driver<S> {
    /// The first field: dropped first, so that whoever waits for
    /// [`start`] finds the error when `opened` goes.
    _guard: FinishGuard,
    stream: S,
    transport: Transport,
    conn: Connection,
    commands: mpsc::Receiver<Command>,
    /// Whether a writer still exists.
    commands_open: bool,
    shared: Arc<Shared>,
    /// Tells [`start`] how opening the subsystem went.
    opened: Option<oneshot::Sender<ClientResult<()>>>,
    subsystem: String,
    /// The data command being sent; what is left of it waits for the
    /// server's window.
    sending: Option<Bytes>,
    eof_sent: bool,
    /// Channel data of the current read, on its way to the reader.
    received: BytesMut,
    /// The reader's queue is above [`Config::recv_queue_bytes`]: the
    /// socket is read, but the server gets no more window.
    window_held: bool,
    /// The reader's queue is above [`Config::recv_queue_limit`] (a
    /// server that sends its window in tiny pieces): the socket is not
    /// read.
    stalled: bool,
    need_flush: bool,
    /// Bytes arrived since `last_rx` was set.
    got_bytes: bool,
    last_rx: Instant,
    keepalive: Option<Duration>,
    keepalive_max: u32,
    /// When to look at the keepalive again.
    keepalive_due: Option<Instant>,
    timer: Pin<Box<Sleep>>,
    timer_deadline: Option<Instant>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Driver<S> {
    async fn run(mut self) {
        let result = self.run_inner().await;
        // Our reason (or the plain goodbye) goes out as far as the
        // socket takes it.
        flush_last(&mut self.stream, &mut self.transport).await;
        self.deliver_received();
        let error = result.err();
        if let Some(opened) = self.opened.take() {
            let _ = opened.send(Err(match &error {
                Some(error) => error.clone(),
                // The server closed the channel instead of answering the
                // open or the subsystem request: it is its doing, not
                // ours.
                None if self.conn.is_closed() => ClientError::new(
                    ClientErrorKind::ChannelClosed,
                    format!(
                        "the server closed the channel before the {} subsystem started",
                        self.subsystem
                    ),
                ),
                // `start` was dropped (a timeout) and its handle with it.
                None => ClientError::closed(),
            }));
        }
        self.shared.finish(error);
    }

    /// After the socket failed with `error`: looks at what the server
    /// sent before that. A server that sends `SSH_MSG_DISCONNECT` and
    /// closes makes our next write fail (EPIPE, ECONNRESET) while its
    /// reason is still unread; the reason is what the caller needs.
    /// Nothing is written any more. Returns how the connection ended:
    /// `Ok` when the channel turns out to have been closed in good order,
    /// the server's disconnect when it sent one, `error` otherwise.
    async fn last_words(&mut self, error: ClientError) -> ClientResult<()> {
        // The server has gone, so what it sent is there or arrives at
        // once; the time is for a socket that says nothing at all.
        let deadline = tokio::time::Instant::now() + CLOSE_FLUSH_TIMEOUT;
        loop {
            match self.process_events(now()) {
                Ok(()) => {}
                Err(e) if e.kind() == ClientErrorKind::Disconnected => return Err(e),
                Err(_) => return Err(error),
            }
            if self.conn.is_closed() {
                return Ok(());
            }
            if self.stalled || self.transport.is_input_paused() {
                return Err(error);
            }
            let read = poll_fn(|cx| {
                let room = self.transport.recv_buf();
                if room.is_empty() {
                    return Poll::Ready(0);
                }
                let mut buf = ReadBuf::new(room);
                match Pin::new(&mut self.stream).poll_read(cx, &mut buf) {
                    Poll::Ready(Ok(())) => Poll::Ready(buf.filled().len()),
                    Poll::Ready(Err(_)) => Poll::Ready(0),
                    Poll::Pending => Poll::Pending,
                }
            });
            match tokio::time::timeout_at(deadline, read).await {
                Ok(n) if n > 0 => self.transport.received(n),
                _ => return Err(error),
            }
        }
    }

    async fn run_inner(&mut self) -> ClientResult<()> {
        let open = self.conn.open()?;
        self.transport.send_payload(&open)?;
        loop {
            let now = now();
            if std::mem::take(&mut self.got_bytes) {
                self.last_rx = now;
            }
            self.process_events(now)?;
            if self.control(now)? || self.conn.is_closed() {
                // Asked to leave, or the channel is closed both ways:
                // nothing else can happen on this connection.
                let _ = self
                    .transport
                    .disconnect(DisconnectReason::BY_APPLICATION, "");
                return Ok(());
            }
            self.keepalive_check(now)?;
            self.fill_output()?;
            // The buffers are at their fullest now: nothing leaves them
            // before the socket is written.
            self.shared.note_transport(
                self.transport.output().len(),
                self.transport.output_buffer_capacity(),
                self.transport.held_payload_bytes(),
            );
            if let Err(error) = self.wait().await {
                return match error.kind() {
                    ClientErrorKind::Io | ClientErrorKind::ConnectionClosed => {
                        self.last_words(error).await
                    }
                    _ => Err(error),
                };
            }
        }
    }

    /// Ends the connection because the server broke the protocol.
    fn protocol_failure(&mut self, message: String) -> ClientError {
        let _ = self
            .transport
            .disconnect(DisconnectReason::PROTOCOL_ERROR, &message);
        ClientError::protocol(message)
    }

    /// Sends what a message of the server made necessary. While a key
    /// exchange is in flight it waits in the transport, which holds a
    /// limited amount ([`MAX_HELD_PAYLOAD_BYTES`]): a server that leaves
    /// the key exchange open and asks for more answers than that has
    /// broken the connection.
    fn answer(&mut self, payload: &[u8]) -> ClientResult<()> {
        match self.transport.send_payload(payload) {
            Err(e)
                if e.kind() == TransportErrorKind::Usage
                    && self.transport.is_holding_payloads() =>
            {
                Err(self.protocol_failure(format!(
                    "the server asks for more answers than can wait for the key exchange \
                     ({MAX_HELD_PAYLOAD_BYTES} bytes) and does not go on with it"
                )))
            }
            other => Ok(other?),
        }
    }

    /// Hands the channel data collected from the last read to the reader
    /// as one chunk.
    fn deliver_received(&mut self) {
        if self.received.is_empty() {
            return;
        }
        let chunk = self.received.split().freeze();
        let fill = self.shared.push(Incoming::Data(chunk));
        self.note(fill);
    }

    fn deliver(&mut self, item: Incoming) {
        self.deliver_received();
        let fill = self.shared.push(item);
        self.note(fill);
    }

    /// Does what the reader's queue asks for after a push.
    fn note(&mut self, fill: Fill) {
        if fill.window_held && !self.window_held {
            // The reader is behind: the server may use up the window it
            // has, and no more (RFC 4254, section 5.2). We go on reading.
            self.window_held = true;
            self.conn.hold_window();
        }
        if fill.stalled {
            self.stalled = true;
        }
    }

    /// Takes every event the bytes received so far give. What is
    /// buffered is at most one receive buffer, so this is bounded even
    /// when the reader's queue passes its hard limit in the middle of
    /// it; the next read then waits for the reader.
    fn process_events(&mut self, now: Instant) -> ClientResult<()> {
        if self.stalled {
            return Ok(());
        }
        // Once the channel is closed both ways the connection has served
        // its purpose: what the server sends after its close (OpenSSH
        // may follow it with SSH_MSG_DISCONNECT) does not turn a good
        // end into an error.
        while !self.conn.is_closed()
            && let Some(event) = self.transport.poll_event(now)?
        {
            let mut reply = None;
            let after = match event {
                Event::Payload { sequence, payload } => match payload.first() {
                    Some(80..=127) => match self.conn.receive(payload) {
                        Ok(received) => {
                            reply = received.reply;
                            match received.event {
                                channel::Event::Data(data) => {
                                    // One copy, into a block that many
                                    // chunks share.
                                    if self.received.capacity() - self.received.len() < data.len() {
                                        self.received.reserve(data.len().max(RECEIVE_BLOCK));
                                    }
                                    self.received.extend_from_slice(data);
                                    After::Nothing
                                }
                                channel::Event::ExtendedData { code, data } => {
                                    After::Item(Incoming::ExtendedData {
                                        code,
                                        data: Bytes::copy_from_slice(data),
                                    })
                                }
                                channel::Event::Eof => After::Item(Incoming::Eof),
                                channel::Event::OpenConfirmed { .. } => After::RequestSubsystem,
                                channel::Event::OpenFailed {
                                    reason,
                                    description,
                                    ..
                                } => After::Refused(ClientError::new(
                                    ClientErrorKind::ChannelOpenRefused,
                                    format!(
                                        "the server refused the session channel (reason {}): {}",
                                        reason.code(),
                                        escape_for_message(description)
                                    ),
                                )),
                                channel::Event::SubsystemAccepted => After::Opened,
                                channel::Event::SubsystemRefused => {
                                    After::Refused(ClientError::new(
                                        ClientErrorKind::SubsystemRefused,
                                        format!(
                                            "the server refused the {} subsystem",
                                            self.subsystem
                                        ),
                                    ))
                                }
                                channel::Event::ExitStatus(status) => After::ExitStatus(status),
                                channel::Event::Unimplemented(_) => After::Unimplemented(sequence),
                                channel::Event::Eow => After::PeerStoppedReading,
                                // Window adjustments, the close (its
                                // reply is ours to send), requests the
                                // state machine has answered, keepalive
                                // replies.
                                _ => After::Nothing,
                            }
                        }
                        Err(e) => After::Protocol(e.message().to_owned()),
                    },
                    // A late message of the authentication protocol (a
                    // banner after success): RFC 4252, 5.3, ignore.
                    Some(6 | 50..=79) => After::Nothing,
                    _ => After::Unimplemented(sequence),
                },
                Event::KexDone => After::KexDone,
                Event::HostKey { .. } => After::HostKeyChanged,
                _ => After::Nothing,
            };
            if let Some(reply) = reply {
                self.answer(reply.as_bytes())?;
            }
            match after {
                After::Nothing => {}
                After::RequestSubsystem => {
                    let request = self.conn.request_subsystem(&self.subsystem)?;
                    self.answer(&request)?;
                }
                After::Opened => {
                    if let Some(opened) = self.opened.take() {
                        let _ = opened.send(Ok(()));
                    }
                }
                After::Item(item) => self.deliver(item),
                After::ExitStatus(status) => self.shared.lock().exit_status = Some(status),
                After::Unimplemented(sequence) => self.transport.send_unimplemented(sequence)?,
                After::KexDone => {
                    let negotiated = self.transport.negotiated().copied();
                    let mut state = self.shared.lock();
                    state.negotiated = negotiated;
                    state.kex_count += 1;
                }
                // OpenSSH's PROTOCOL, section 2.1: stop sending data;
                // the other direction goes on.
                After::PeerStoppedReading => {
                    self.shared.write_ended.store(true, Ordering::Release);
                    self.sending = None;
                    if self.conn.is_open() && !self.eof_sent {
                        let eof = self.conn.eof()?;
                        self.answer(&eof)?;
                        self.eof_sent = true;
                    }
                }
                After::HostKeyChanged => {
                    return Err(self
                        .transport
                        .reject_host_key("the host key changed in a later key exchange")
                        .into());
                }
                After::Refused(error) => {
                    let _ = self
                        .transport
                        .disconnect(DisconnectReason::BY_APPLICATION, "");
                    return Err(error);
                }
                After::Protocol(message) => return Err(self.protocol_failure(message)),
            }
        }
        self.deliver_received();
        Ok(())
    }

    /// Looks at what the halves and the handle asked for. Returns
    /// whether the connection is to be ended.
    fn control(&mut self, now: Instant) -> ClientResult<bool> {
        let (disconnect, rekey, release) = {
            let mut state = self.shared.lock();
            let was_stalled = std::mem::replace(&mut self.stalled, state.driver_stalled);
            if was_stalled && !self.stalled {
                // We did not read while the reader's queue was at its
                // hard limit, so nothing is known about the server for
                // that time: its silence and the time of a key exchange
                // count from now.
                self.last_rx = now;
                self.keepalive_due = self.keepalive.and_then(|d| now.checked_add(d));
                self.transport.restart_kex_deadline(now);
            }
            let was_held = std::mem::replace(&mut self.window_held, state.window_held);
            (
                state.disconnect,
                std::mem::take(&mut state.rekey),
                was_held && !self.window_held,
            )
        };
        if self.window_held {
            self.conn.hold_window();
        }
        if release && !disconnect {
            // The reader has caught up: the server gets its window back,
            // if it has used half of it or more.
            if let Some(adjust) = self.conn.release_window() {
                self.answer(adjust.as_bytes())?;
            }
        }
        if rekey && !disconnect {
            self.transport.rekey()?;
        }
        Ok(disconnect)
    }

    /// Sends a keepalive request when the server has been silent for the
    /// interval; gives up when too many are unanswered.
    fn keepalive_check(&mut self, now: Instant) -> ClientResult<()> {
        let (Some(interval), Some(due)) = (self.keepalive, self.keepalive_due) else {
            return Ok(());
        };
        if self.stalled {
            // The socket is not read while the reader's queue is at its
            // hard limit (not while the reader is merely behind: then
            // only the window is held back): the server's answers, and
            // anything else it sends, cannot be seen, and a request
            // would only count against a server that may well be
            // answering. `control` starts the interval again when the
            // reading does.
            return Ok(());
        }
        if now < due {
            return Ok(());
        }
        if now.saturating_duration_since(self.last_rx) < interval {
            // Something arrived since the timer was set.
            self.keepalive_due = self.last_rx.checked_add(interval);
            return Ok(());
        }
        if self.conn.pending_keepalives() >= self.keepalive_max {
            let message = format!(
                "the server did not answer {} keepalive requests",
                self.keepalive_max
            );
            let _ = self
                .transport
                .disconnect(DisconnectReason::CONNECTION_LOST, &message);
            return Err(ClientError::new(ClientErrorKind::KeepaliveTimeout, message));
        }
        let request = self.conn.keepalive()?;
        self.transport.send_payload(&request)?;
        self.keepalive_due = now.checked_add(interval);
        Ok(())
    }

    /// Whether the next command may be taken from the writers.
    fn can_pull(&self) -> bool {
        self.sending.is_none()
            && self.commands_open
            && !self.transport.is_holding_payloads()
            && self.transport.output().len() < OUTPUT_HIGH_WATER
    }

    fn accept(&mut self, command: Command) -> ClientResult<()> {
        match command {
            Command::Data(data) => {
                if !data.is_empty() && self.conn.is_open() && !self.eof_sent {
                    self.sending = Some(data);
                }
            }
            Command::Eof => {
                if self.conn.is_open() && !self.eof_sent {
                    let eof = self.conn.eof()?;
                    self.transport.send_payload(&eof)?;
                    self.eof_sent = true;
                }
            }
            Command::Close => {
                if self.conn.is_open() {
                    if !self.eof_sent {
                        let eof = self.conn.eof()?;
                        self.transport.send_payload(&eof)?;
                        self.eof_sent = true;
                    }
                    let close = self.conn.close()?;
                    self.transport.send_payload(&close)?;
                }
            }
        }
        Ok(())
    }

    /// Turns queued commands into packets in the transport's output
    /// buffer, as many as the window, a running key exchange and the
    /// high-water mark allow. Everything that is queued now leaves in
    /// the next `write`.
    fn fill_output(&mut self) -> ClientResult<()> {
        loop {
            if let Some(data) = &mut self.sending {
                if !self.conn.is_open() {
                    // Closed under us: the data has nowhere to go.
                    self.sending = None;
                    continue;
                }
                if self.transport.is_holding_payloads()
                    || self.transport.output().len() >= OUTPUT_HIGH_WATER
                {
                    break;
                }
                // `None`: the server's window is empty.
                let Some((header, piece, _)) = self.conn.next_data(data) else {
                    break;
                };
                let len = piece.len();
                // Header and data are written once, into the output
                // buffer, and encrypted there.
                self.transport.send_payload_with(|payload| {
                    payload.reserve(DATA_HEADER_LEN + piece.len());
                    payload.extend_from_slice(&header);
                    payload.extend_from_slice(piece);
                })?;
                data.advance(len);
                if data.is_empty() {
                    self.sending = None;
                }
                continue;
            }
            if !self.can_pull() {
                break;
            }
            match self.commands.try_recv() {
                Ok(command) => self.accept(command)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Every writer is gone: that is a close.
                    self.commands_open = false;
                    self.accept(Command::Close)?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Sets the timer to the earliest of the rekey deadline, the end of
    /// a key exchange's time and the keepalive. Returns whether there is
    /// one.
    fn arm_timer(&mut self) -> bool {
        // While the reader's queue is at its hard limit, or the server
        // does not take our answers, no event is taken: the transport can neither start
        // the key exchange its deadline asks for nor find that one has
        // run out of time, and the keepalive rests. Do not wake up for
        // them.
        let reading = !self.stalled && !self.transport.is_input_paused();
        let rekey = self.transport.rekey_deadline().filter(|_| reading);
        let kex = self.transport.kex_deadline().filter(|_| reading);
        let keepalive = self.keepalive_due.filter(|_| !self.stalled);
        let deadline = [rekey, kex, keepalive].into_iter().flatten().min();
        if deadline != self.timer_deadline {
            if let Some(deadline) = deadline {
                self.timer
                    .as_mut()
                    .reset(tokio::time::Instant::from_std(deadline));
            }
            self.timer_deadline = deadline;
        }
        deadline.is_some()
    }

    /// Waits until something can be done, and does the I/O part of it:
    /// writes what is to be sent, reads what has come.
    async fn wait(&mut self) -> ClientResult<()> {
        let has_timer = self.arm_timer();
        poll_fn(|cx| self.poll_io(cx, has_timer)).await
    }

    fn poll_io(&mut self, cx: &mut Context<'_>, has_timer: bool) -> Poll<ClientResult<()>> {
        let mut progressed = false;
        // Write: one call takes everything queued.
        if !self.transport.output().is_empty() {
            match Pin::new(&mut self.stream).poll_write(cx, self.transport.output()) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Err(ClientError::connection_closed())),
                Poll::Ready(Ok(n)) => {
                    if self.transport.is_input_paused() {
                        // We do not read now, so this is the only sign of
                        // life there can be: the server takes our bytes.
                        self.got_bytes = true;
                    }
                    self.transport.consume_output(n);
                    self.need_flush = true;
                    progressed = true;
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                Poll::Pending => {}
            }
        }
        if self.need_flush && self.transport.output().is_empty() {
            match Pin::new(&mut self.stream).poll_flush(cx) {
                Poll::Ready(Ok(())) => self.need_flush = false,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                Poll::Pending => {}
            }
        }
        // Read, unless the reader's queue is at its hard limit, or the
        // server has to take our answers first (the transport would not process
        // what is read: see `Transport::is_input_paused`).
        if !self.stalled && !self.transport.is_input_paused() {
            let room = self.transport.recv_buf();
            if !room.is_empty() {
                let mut buf = ReadBuf::new(room);
                match Pin::new(&mut self.stream).poll_read(cx, &mut buf) {
                    Poll::Ready(Ok(())) => {
                        let n = buf.filled().len();
                        if n == 0 {
                            return Poll::Ready(Err(ClientError::connection_closed()));
                        }
                        self.transport.received(n);
                        self.got_bytes = true;
                        progressed = true;
                    }
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                    Poll::Pending => {}
                }
            }
        }
        if progressed {
            return Poll::Ready(Ok(()));
        }
        // A command, when one may be taken.
        if self.can_pull() {
            match self.commands.poll_recv(cx) {
                Poll::Ready(Some(command)) => return Poll::Ready(self.accept(command)),
                Poll::Ready(None) => {
                    self.commands_open = false;
                    return Poll::Ready(self.accept(Command::Close));
                }
                Poll::Pending => {}
            }
        }
        // The handle and the reader.
        {
            let mut state = self.shared.lock();
            if state.disconnect
                || state.rekey
                || (self.stalled && !state.driver_stalled)
                || (self.window_held && !state.window_held)
            {
                return Poll::Ready(Ok(()));
            }
            if !state
                .driver_waker
                .as_ref()
                .is_some_and(|w| w.will_wake(cx.waker()))
            {
                state.driver_waker = Some(cx.waker().clone());
            }
        }
        if has_timer && self.timer.as_mut().poll(cx).is_ready() {
            // The loop looks at the keepalive, and the transport at its
            // rekey limit, with the new time.
            self.timer_deadline = None;
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    }
}
