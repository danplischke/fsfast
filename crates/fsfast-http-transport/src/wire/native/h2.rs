//! The HTTP/2 driver (plan 7.6): one task per connection owns the socket and
//! the state machine of [`fsfast_http_proto::h2::conn`].
//!
//! Requests do not talk to the task through a channel. Each holds its
//! connection and locks the state for the few calls it makes (open a stream,
//! hand over a piece of content, take a chunk, drop the stream), then wakes
//! the task. So a dropped request frees its stream at once, and there is no
//! command queue that could be full. The lock is never held across a read or
//! a write of the socket.
//!
//! **Nothing here waits for a reader.** What arrives for a stream is queued
//! with the stream (bounded by its flow-control window, since credit is given
//! back only for what the reader took), so a stalled response stops neither
//! the other streams nor the answers to `PING` and `SETTINGS`.

use std::collections::{HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::io::{self, IoSlice};
use std::pin::{Pin, pin};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use futures::stream::StreamExt;
use futures::task::AtomicWaker;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWrite};
use tokio::time::{Instant, Sleep};

use fsfast_http_proto::StatusCode;
use fsfast_http_proto::h2::conn::{Config, Connection, Event, Failure, Request, SendError, limits};
use fsfast_http_proto::h2::frame::StreamId;
use fsfast_http_proto::header::HeaderMap;

use super::OrderedByHistory;
use super::connect::Stream;
use super::h1::Source;
use super::pool::Origin;
use crate::idle::Activity;

/// The most that is read from the socket at once; a connection starts with
/// [`FIRST_READ`] and doubles while reads fill what it offers.
const MAX_READ: usize = 256 << 10;
const FIRST_READ: usize = 16 << 10;

/// The content that is framed for one write, over all streams: one frame per
/// stream in turn until this much is queued or no window is left.
const WRITE_BATCH: usize = 256 << 10;

/// The pieces of one vectored write.
const SLICES: usize = 64;

/// Turns of the driver's loop before it lets other tasks run.
const TURNS: usize = 32;

/// A connection without a stream for longer than this gets a `PING` with its
/// next request, where the probe is on (plan 7.12).
const PING_AFTER_IDLE: Duration = Duration::from_secs(10);

/// How the HTTP/2 connections of one client are made.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    /// Windows and timeouts (plan 7.7).
    pub(crate) config: Config,
    /// Connections per pool key (`HttpConfig::http2_connections`): one more
    /// is opened only when every one of them has all its streams in use.
    pub(crate) connections: usize,
    /// Probe a connection that was idle (`HttpConfig::http2_ping`); the
    /// answer is due within `config.ping_timeout`.
    pub(crate) ping: bool,
    /// Read buffers that queued slices may keep alive (plan 7.7, rule 2).
    pub(crate) buffers: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            config: Config::default(),
            connections: 1,
            ping: false,
            buffers: 512,
        }
    }
}

/// One connection, shared by its task and the requests on it.
pub(crate) struct H2Conn {
    state: Mutex<State>,
    driver: AtomicWaker,
    origin: Weak<Origin>,
    ping: bool,
}

struct State {
    h2: Connection,
    slots: OrderedByHistory<u32, Slot>,
    /// Streams with content to frame, in turn.
    sending: VecDeque<u32>,
    /// Streams whose `HEADERS` no write has been offered yet.
    opened: Vec<u32>,
    /// When a stream was last opened or ended.
    used: Instant,
    /// The server has sent something.
    heard: bool,
    /// No new stream; close when the last one ends.
    retired: bool,
    /// The task has ended.
    ended: bool,
    /// Why the socket failed, for the errors of the requests.
    io_error: Option<Arc<io::Error>>,
    /// The number of the read buffer in use, and how many queued slices keep
    /// each earlier or present one alive.
    buffer: u64,
    pinned: HashMap<u64, u32>,
}

/// What one stream has for its request.
#[derive(Default)]
struct Slot {
    head: Option<(StatusCode, HeaderMap)>,
    chunks: VecDeque<Chunk>,
    end: bool,
    failed: Option<Failure>,
    /// The server takes no more content.
    stop: bool,
    /// We stopped sending content, for a response that came first.
    abandoned: bool,
    /// The piece of content that is being framed, and whether it is the last.
    content: Option<(Bytes, bool)>,
    /// `END_STREAM` has been framed.
    sent_end: bool,
    /// The socket has taken octets of the write that holds the `HEADERS`.
    started: bool,
    activity: Option<Activity>,
    waker: Option<Waker>,
}

struct Chunk {
    data: Bytes,
    /// The read buffer it is a slice of, if it is one.
    buffer: Option<u64>,
}

impl Slot {
    fn wake(&self) {
        if let Some(w) = &self.waker {
            w.wake_by_ref();
        }
    }

    fn register(&mut self, cx: &Context<'_>) {
        match &mut self.waker {
            Some(w) if w.will_wake(cx.waker()) => {}
            other => *other = Some(cx.waker().clone()),
        }
    }
}

fn unpin(pinned: &mut HashMap<u64, u32>, chunk: &Chunk) {
    if let Some(buffer) = chunk.buffer
        && let Some(n) = pinned.get_mut(&buffer)
    {
        *n -= 1;
        if *n == 0 {
            pinned.remove(&buffer);
        }
    }
}

/// Why a stream could not be opened.
pub(super) enum Unopened {
    /// As many streams are open as the server allows.
    Full,
    /// The connection takes no new stream.
    Gone,
    /// The request cannot be put on the wire.
    Invalid(SendError),
}

/// Why a request on a stream failed.
#[derive(Debug)]
pub(super) struct StreamFailed {
    pub(super) failure: Failure,
    /// What the socket said, for a connection that failed.
    pub(super) io: Option<Arc<io::Error>>,
}

impl std::fmt::Display for StreamFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.failure.fmt(f)
    }
}

impl std::error::Error for StreamFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.io
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

/// Why an exchange ended without a response.
pub(super) enum Ended {
    /// The stream or its connection failed.
    Stream {
        failed: StreamFailed,
        /// The socket took nothing of the request.
        unstarted: bool,
        /// The head of a final response had arrived.
        answered: bool,
    },
    /// The caller's content failed.
    Content(io::Error),
}

/// The content of a request on its way, kept by the request so that it can go
/// out again.
pub(super) struct Content {
    source: Source,
    /// The length it must have.
    declared: Option<u64>,
    /// Octets and pieces taken out of the source.
    pulled: u64,
    pieces: u64,
    /// The first of the pieces.
    first: Option<(Bytes, bool)>,
    /// A piece taken out of the source and not yet framed.
    held: Option<(Bytes, bool)>,
}

impl Content {
    pub(super) fn new(source: Source, declared: Option<u64>) -> Self {
        Content {
            source,
            declared,
            pulled: 0,
            pieces: 0,
            first: None,
            held: None,
        }
    }

    /// The source itself, for a request that goes out over HTTP/1.1
    /// instead: `None` once an octet has been taken out of it.
    pub(super) fn into_source(self) -> Option<Source> {
        (self.pulled == 0).then_some(self.source)
    }

    /// Whether an octet has been taken out of the source.
    pub(super) fn taken(&self) -> bool {
        self.pulled > 0
    }

    /// Go back to the beginning, for a request of which the server has seen
    /// nothing. `false`: more has been taken than is kept.
    pub(super) fn rewind(&mut self) -> bool {
        match self.pieces {
            0 => true,
            1 => {
                self.held.clone_from(&self.first);
                self.held.is_some()
            }
            _ => false,
        }
    }

    /// The next piece to frame, and whether it is the last.
    fn poll_piece(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<(Bytes, bool)>> {
        if let Some(piece) = self.held.take() {
            return Poll::Ready(Ok(piece));
        }
        loop {
            match &mut self.source {
                Source::Later(_) => {
                    let Source::Later(build) = std::mem::replace(&mut self.source, Source::Done)
                    else {
                        continue;
                    };
                    self.source = Source::Stream(build()?);
                }
                Source::Stream(stream) => match std::task::ready!(stream.poll_next_unpin(cx)) {
                    Some(Err(e)) => return Poll::Ready(Err(e)),
                    Some(Ok(piece)) if piece.is_empty() => {}
                    Some(Ok(piece)) => {
                        self.pulled = self.pulled.saturating_add(piece.len() as u64);
                        // The last one says so itself, which saves a frame.
                        // A stream that goes on beyond its length has failed
                        // before this (`length_checked`).
                        let last = self.declared.is_some_and(|n| self.pulled >= n);
                        if last {
                            self.source = Source::Done;
                        }
                        self.pieces += 1;
                        if self.pieces == 1 {
                            self.first = Some((piece.clone(), last));
                        }
                        return Poll::Ready(Ok((piece, last)));
                    }
                    None => {
                        self.source = Source::Done;
                        return Poll::Ready(Ok((Bytes::new(), true)));
                    }
                },
                Source::Done => return Poll::Ready(Ok((Bytes::new(), true))),
            }
        }
    }
}

/// A stream of a connection. Dropping it resets the stream if it is not over,
/// and frees its slot at once.
pub(crate) struct StreamHandle {
    conn: Arc<H2Conn>,
    id: StreamId,
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        let id = self.id.get();
        {
            let mut state = self.conn.state.lock();
            let state = &mut *state;
            state.h2.cancel(self.id);
            if let Some(slot) = state.slots.remove(&id) {
                for chunk in &slot.chunks {
                    unpin(&mut state.pinned, chunk);
                }
                // A server that has not said a word may not be one.
                if !state.heard && !slot.end {
                    state.retired = true;
                }
            }
            state.used = Instant::now();
        }
        self.conn.changed();
        self.conn.driver.wake();
    }
}

impl H2Conn {
    /// Start a connection on `stream`, with a task of its own. It is closed
    /// after `idle` without a stream.
    pub(super) fn start(
        stream: Box<dyn Stream>,
        options: &Options,
        idle: Option<Duration>,
        origin: Weak<Origin>,
        assumed_streams: Option<u32>,
    ) -> (Arc<H2Conn>, impl Future<Output = ()> + Send + use<>) {
        let now = Instant::now();
        let mut h2 = Connection::new(options.config.clone(), now.into_std());
        if let Some(most) = assumed_streams {
            h2.assume_max_streams(most);
        }
        let conn = Arc::new(H2Conn {
            state: Mutex::new(State {
                h2,
                slots: OrderedByHistory::default(),
                sending: VecDeque::new(),
                opened: Vec::new(),
                used: now,
                heard: false,
                retired: false,
                ended: false,
                io_error: None,
                buffer: 0,
                pinned: HashMap::new(),
            }),
            driver: AtomicWaker::new(),
            origin,
            ping: options.ping,
        });
        let driver = Driver {
            guard: Guard(conn.clone()),
            io: stream,
            rbuf: BytesMut::new(),
            read_size: FIRST_READ,
            full: false,
            frames: BytesMut::new(),
            queue: VecDeque::new(),
            framed: Vec::new(),
            starting: Vec::new(),
            flush: false,
            write_error: None,
            idle,
            buffers: options.buffers,
            told_http1: false,
        };
        (conn, driver.run())
    }

    /// Something that a waiter for a slot looks at has changed.
    fn changed(&self) {
        if let Some(origin) = self.origin.upgrade() {
            origin.changed.notify_waiters();
        }
    }

    pub(super) fn active_streams(&self) -> u32 {
        self.state.lock().h2.active_streams()
    }

    /// The streams the server allows, once it has said.
    pub(super) fn stream_limit(&self) -> Option<u32> {
        let state = self.state.lock();
        state.h2.settled().then(|| state.h2.max_streams())
    }

    /// Take no new stream and close once the open ones have ended.
    pub(super) fn retire(&self) {
        self.state.lock().retired = true;
        self.changed();
        self.driver.wake();
    }

    /// Open a stream for `request`.
    pub(super) fn open(
        self: &Arc<Self>,
        request: &Request<'_>,
        activity: &Activity,
    ) -> Result<StreamHandle, Unopened> {
        let id = {
            let mut state = self.state.lock();
            if state.ended || state.retired {
                return Err(Unopened::Gone);
            }
            let now = Instant::now();
            // Only the first request after a pause asks: it finds no stream
            // open, and its own restarts the clock.
            if self.ping
                && state.h2.active_streams() == 0
                && state.h2.can_open()
                && now.saturating_duration_since(state.used) > PING_AFTER_IDLE
            {
                state.h2.ping(now.into_std());
            }
            let id = match state.h2.open(request) {
                Ok(id) => id,
                Err(SendError::TooManyStreams) => return Err(Unopened::Full),
                Err(e @ (SendError::Invalid(_) | SendError::BodyLength)) => {
                    return Err(Unopened::Invalid(e));
                }
                Err(_) => return Err(Unopened::Gone),
            };
            state.slots.insert(
                id.get(),
                Slot {
                    activity: Some(activity.clone()),
                    sent_end: request.end_stream,
                    ..Slot::default()
                },
            );
            state.opened.push(id.get());
            state.used = now;
            id
        };
        self.driver.wake();
        Ok(StreamHandle {
            conn: self.clone(),
            id,
        })
    }
}

impl StreamHandle {
    /// Send the content and wait for the head of the response. A response of
    /// 300 or above stops the content; a 2xx is handed out only when the
    /// content is out, or when the server says it wants no more, so that no
    /// upload is reported done that was not.
    pub(super) async fn exchange(
        &self,
        content: &mut Content,
    ) -> Result<(StatusCode, HeaderMap), Ended> {
        let id = self.id.get();
        poll_fn(|cx| {
            loop {
                {
                    let mut guard = self.conn.state.lock();
                    let state = &mut *guard;
                    let Some(slot) = state.slots.get_mut(&id) else {
                        return Poll::Pending;
                    };
                    slot.register(cx);
                    if let Some(failure) = slot.failed {
                        let unstarted = !slot.started;
                        let answered = slot.head.is_some();
                        return Poll::Ready(Err(Ended::Stream {
                            failed: StreamFailed {
                                failure,
                                io: state.io_error.clone(),
                            },
                            unstarted,
                            answered,
                        }));
                    }
                    let uploading = !slot.sent_end && !slot.stop && !slot.abandoned;
                    if let Some((status, _)) = &slot.head
                        && (!uploading || status.as_u16() >= 300)
                    {
                        if !slot.sent_end {
                            slot.abandoned = true;
                            slot.content = None;
                        }
                        // What is left of a stream whose response is complete
                        // is reset now, not when the body has been read.
                        let over = slot.abandoned && slot.end;
                        if let Some(head) = slot.head.take() {
                            if over {
                                state.h2.cancel(self.id);
                                self.conn.driver.wake();
                            }
                            return Poll::Ready(Ok(head));
                        }
                    }
                    if !uploading || slot.content.is_some() {
                        return Poll::Pending;
                    }
                }
                // Outside the lock: the content is the caller's code.
                let piece = match content.poll_piece(cx) {
                    Poll::Ready(Ok(piece)) => piece,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(Ended::Content(e))),
                    Poll::Pending => return Poll::Pending,
                };
                {
                    let mut guard = self.conn.state.lock();
                    let state = &mut *guard;
                    let Some(slot) = state.slots.get_mut(&id) else {
                        return Poll::Pending;
                    };
                    if slot.failed.is_some() || slot.stop {
                        content.held = Some(piece);
                        continue;
                    }
                    slot.content = Some(piece);
                    state.sending.push_back(id);
                }
                self.conn.driver.wake();
                // Whatever the driver makes of it wakes this task.
                return Poll::Pending;
            }
        })
        .await
    }

    /// The next chunk of the response, `None` at its end.
    pub(super) fn poll_chunk(
        &self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<(Bytes, bool)>, StreamFailed>> {
        let mut guard = self.conn.state.lock();
        let state = &mut *guard;
        let Some(slot) = state.slots.get_mut(&self.id.get()) else {
            return Poll::Ready(Ok(None));
        };
        if let Some(chunk) = slot.chunks.pop_front() {
            unpin(&mut state.pinned, &chunk);
            state.h2.consume(self.id, chunk.data.len());
            if state.h2.has_output() {
                self.conn.driver.wake();
            }
            let last = slot.end && slot.chunks.is_empty();
            return Poll::Ready(Ok(Some((chunk.data, last))));
        }
        if slot.end {
            return Poll::Ready(Ok(None));
        }
        if let Some(failure) = slot.failed {
            return Poll::Ready(Err(StreamFailed {
                failure,
                io: state.io_error.clone(),
            }));
        }
        slot.register(cx);
        Poll::Pending
    }
}

/// Fails every request of a connection whose task is gone, however it went:
/// its end, or the runtime dropping it.
struct Guard(Arc<H2Conn>);

impl Guard {
    fn end(&self, error: Option<io::Error>) {
        let conn = &self.0;
        {
            let mut state = conn.state.lock();
            if state.ended {
                return;
            }
            state.io_error = error.map(Arc::new);
            state.h2.eof();
            state.dispatch();
            state.ended = true;
            for slot in state.slots.values() {
                slot.wake();
            }
        }
        if let Some(origin) = conn.origin.upgrade() {
            origin.remove(conn);
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.end(None);
    }
}

impl State {
    /// Give what the state machine has to tell to the streams it is for.
    fn dispatch(&mut self) {
        while let Some(event) = self.h2.poll_event() {
            match event {
                Event::Response {
                    stream,
                    status,
                    headers,
                } => {
                    if let Some(slot) = self.slots.get_mut(&stream.get()) {
                        slot.head = Some((status, headers));
                        slot.wake();
                    }
                }
                Event::Data { stream, data } => {
                    if let Some(slot) = self.slots.get_mut(&stream.get()) {
                        // Smaller payloads are copies already (7.6).
                        let buffer = (data.len() >= limits::COPY_BELOW).then_some(self.buffer);
                        if let Some(b) = buffer {
                            *self.pinned.entry(b).or_default() += 1;
                        }
                        slot.chunks.push_back(Chunk { data, buffer });
                        slot.wake();
                    }
                }
                Event::End { stream } => {
                    self.used = Instant::now();
                    if let Some(slot) = self.slots.get_mut(&stream.get()) {
                        slot.end = true;
                        slot.wake();
                        if slot.abandoned {
                            self.h2.cancel(stream);
                        }
                    }
                }
                Event::Failed { stream, failure } => {
                    self.used = Instant::now();
                    if let Some(slot) = self.slots.get_mut(&stream.get()) {
                        slot.failed = Some(failure);
                        slot.wake();
                    }
                }
                Event::StopSending { stream } => {
                    if let Some(slot) = self.slots.get_mut(&stream.get()) {
                        slot.stop = true;
                        slot.content = None;
                        slot.wake();
                    }
                }
            }
        }
    }

    /// Plan 7.7, rule 2: while queued slices keep more read buffers alive
    /// than `most`, those of the stream with the oldest unread octets are
    /// copied into buffers of their own size.
    fn unpin_beyond(&mut self, most: usize) {
        while self.pinned.len() > most {
            let oldest = self
                .slots
                .iter()
                .filter_map(|(id, s)| {
                    let first = s.chunks.iter().find_map(|c| c.buffer)?;
                    Some((first, *id))
                })
                .min();
            let Some(slot) = oldest.and_then(|(_, id)| self.slots.get_mut(&id)) else {
                return;
            };
            for chunk in &mut slot.chunks {
                if chunk.buffer.is_some() {
                    unpin(&mut self.pinned, chunk);
                    chunk.data = Bytes::copy_from_slice(&chunk.data);
                    chunk.buffer = None;
                }
            }
        }
    }

    /// Whether a response can still come for a stream: one whose `HEADERS`
    /// the socket has taken and whose response is not complete.
    fn awaits_server(&self) -> bool {
        self.slots
            .values()
            .any(|s| s.started && !s.end && s.failed.is_none())
    }

    /// Whether the connection is to be closed although nothing failed.
    fn finished(&self) -> bool {
        self.h2.active_streams() == 0
            && (self.retired
                // `GOAWAY`, or no identifier left: not a limit of no streams.
                || (self.h2.max_streams() > 0 && !self.h2.can_open()))
    }
}

/// What the task owns: the socket and its buffers.
struct Driver {
    guard: Guard,
    io: Box<dyn Stream>,
    rbuf: BytesMut,
    read_size: usize,
    /// The state machine holds more answers than it will take: nothing is
    /// read until some are written.
    full: bool,
    /// Where control frames and frame headers are gathered.
    frames: BytesMut,
    /// What is being written, in order.
    queue: VecDeque<Bytes>,
    /// The activity of the streams whose content is in `queue`.
    framed: Vec<Activity>,
    /// Streams whose `HEADERS` are in `queue`.
    starting: Vec<u32>,
    flush: bool,
    write_error: Option<io::Error>,
    idle: Option<Duration>,
    buffers: usize,
    /// The origin has been told that the server requires HTTP/1.1.
    told_http1: bool,
}

/// Why the task ends.
enum Stop {
    /// The socket ended or failed.
    Transport(Option<io::Error>),
    /// We close: `GOAWAY` is written as far as the socket takes it at once.
    Close,
}

impl Driver {
    async fn run(mut self) {
        let mut sleep: Pin<Box<Sleep>> = Box::pin(tokio::time::sleep(Duration::from_secs(0)));
        let stop = poll_fn(|cx| {
            self.guard.0.driver.register(cx.waker());
            if let Poll::Ready(stop) = self.turn(cx) {
                return Poll::Ready(stop);
            }
            // The next thing that time brings.
            let (idle, core) = {
                let state = self.guard.0.state.lock();
                let idle = self
                    .idle
                    .filter(|_| state.h2.active_streams() == 0)
                    .and_then(|t| state.used.checked_add(t));
                (idle, state.h2.poll_timeout().map(Instant::from_std))
            };
            let Some(at) = idle.into_iter().chain(core).min() else {
                return Poll::Pending;
            };
            if sleep.deadline() != at {
                sleep.as_mut().reset(at);
            }
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            if idle.is_some_and(|i| i <= Instant::now()) {
                let mut state = self.guard.0.state.lock();
                // Unless a stream was opened just now.
                if state.h2.active_streams() == 0
                    && self
                        .idle
                        .and_then(|t| state.used.checked_add(t))
                        .is_some_and(|at| at <= Instant::now())
                {
                    state.retired = true;
                    return Poll::Ready(Stop::Close);
                }
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            self.guard
                .0
                .state
                .lock()
                .h2
                .handle_timeout(Instant::now().into_std());
            cx.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
        match stop {
            Stop::Transport(e) => {
                let e = e.or(self.write_error.take());
                self.guard.end(e);
            }
            Stop::Close => {
                self.guard.0.state.lock().h2.close();
                // Without waiting (RFC 9113, 9.1: a client should send
                // `GOAWAY` when it closes).
                let _ = tokio::task::unconstrained(poll_fn(|cx| {
                    loop {
                        if self.queue.is_empty() {
                            self.fill();
                        }
                        if self.queue.is_empty() {
                            break;
                        }
                        if !matches!(self.write(cx), Poll::Ready(true)) {
                            break;
                        }
                    }
                    let io = Pin::new(&mut self.io);
                    let _ = io.poll_shutdown(cx);
                    Poll::Ready(())
                }))
                .await;
                self.guard.end(None);
            }
        }
    }

    /// Read and write until neither moves.
    fn turn(&mut self, cx: &mut Context<'_>) -> Poll<Stop> {
        for _ in 0..TURNS {
            let mut moved = false;
            // Reading first, so that the end of a connection is seen before
            // a request is written into it.
            match self.read(cx) {
                Poll::Ready(Ok(true)) => moved = true,
                Poll::Ready(Ok(false)) => return Poll::Ready(Stop::Transport(None)),
                Poll::Ready(Err(e)) => return Poll::Ready(Stop::Transport(Some(e))),
                Poll::Pending => {}
            }
            {
                let mut state = self.guard.0.state.lock();
                if state.h2.error().is_some() || state.finished() {
                    // Under the lock that found no stream: none is opened now.
                    state.retired = true;
                    return Poll::Ready(Stop::Close);
                }
            }
            if self.write_error.is_none() {
                if self.queue.is_empty() {
                    self.fill();
                }
                while !self.queue.is_empty() {
                    match self.write(cx) {
                        Poll::Ready(true) => moved = true,
                        Poll::Ready(false) | Poll::Pending => break,
                    }
                }
                if self.queue.is_empty() && self.flush {
                    match Pin::new(&mut self.io).poll_flush(cx) {
                        Poll::Ready(Ok(())) => self.flush = false,
                        Poll::Ready(Err(e)) => self.write_failed(e),
                        Poll::Pending => {}
                    }
                }
            } else {
                // Nothing more goes out; what the server said is still read.
                let mut state = self.guard.0.state.lock();
                state.h2.take_output(&mut self.frames);
                self.frames.clear();
            }
            // After a failed write, only what a server may still answer is
            // waited for.
            if self.write_error.is_some() && !self.guard.0.state.lock().awaits_server() {
                return Poll::Ready(Stop::Transport(None));
            }
            if !moved {
                return Poll::Pending;
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// Read once and give it to the state machine. `Ok(false)`: the end of
    /// the stream.
    fn read(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<bool>> {
        // Answers are owed: they are written first (the state machine says
        // whether it takes more).
        if self.full {
            self.receive();
            return if self.full {
                Poll::Pending
            } else {
                Poll::Ready(Ok(true))
            };
        }
        if self.rbuf.capacity() - self.rbuf.len() < self.read_size / 2 {
            if !self.rbuf.try_reclaim(self.read_size) {
                let mut fresh = BytesMut::with_capacity(self.rbuf.len() + self.read_size);
                fresh.extend_from_slice(&self.rbuf);
                self.rbuf = fresh;
            }
            self.guard.0.state.lock().buffer += 1;
        }
        let n = std::task::ready!(pin!(self.io.read_buf(&mut self.rbuf)).poll(cx))?;
        if n == 0 {
            return Poll::Ready(Ok(false));
        }
        if n >= self.read_size / 2 {
            self.read_size = (self.read_size * 2).min(MAX_READ);
        }
        self.receive();
        Poll::Ready(Ok(true))
    }

    fn receive(&mut self) {
        let http1;
        {
            let mut state = self.guard.0.state.lock();
            state.heard = true;
            // An error is kept by the state machine and seen by the caller.
            self.full = matches!(state.h2.receive(&mut self.rbuf), Ok(true));
            http1 = state.h2.http1_required();
            state.dispatch();
            state.unpin_beyond(self.buffers);
        }
        // Also when no request is there to see it (a `GOAWAY` on a connection
        // whose streams all go on). Outside the lock: it retires every
        // connection of the origin, this one among them.
        if http1 && !self.told_http1 {
            self.told_http1 = true;
            if let Some(origin) = self.guard.0.origin.upgrade() {
                origin.require_http1();
            }
        }
        self.guard.0.changed();
    }

    /// Queue the next write: what the state machine has, then content of the
    /// streams, one frame each in turn.
    fn fill(&mut self) {
        let mut guard = self.guard.0.state.lock();
        let state = &mut *guard;
        state.h2.take_output(&mut self.frames);
        if !self.frames.is_empty() {
            self.queue.push_back(self.frames.split().freeze());
        }
        self.starting.append(&mut state.opened);
        let mut framed = 0;
        let mut stalled = 0;
        while framed < WRITE_BATCH && stalled < state.sending.len() {
            let Some(id) = state.sending.pop_front() else {
                break;
            };
            let (Some(slot), Some(stream)) = (state.slots.get_mut(&id), StreamId::new(id)) else {
                continue;
            };
            let Some((data, end)) = &mut slot.content else {
                continue;
            };
            let end = *end;
            match state.h2.send_data(stream, data, end) {
                Ok(Some((header, payload))) => {
                    self.frames.extend_from_slice(&header);
                    self.queue.push_back(self.frames.split().freeze());
                    framed += header.len() + payload.len();
                    if !payload.is_empty() {
                        self.queue.push_back(payload);
                    }
                    if let Some(activity) = &slot.activity {
                        self.framed.push(activity.clone());
                    }
                    stalled = 0;
                    if data.is_empty() {
                        slot.content = None;
                        slot.sent_end |= end;
                        slot.wake();
                    } else {
                        state.sending.push_back(id);
                    }
                }
                // A window is used up.
                Ok(None) => {
                    state.sending.push_back(id);
                    stalled += 1;
                }
                // The stream is over.
                Err(_) => slot.content = None,
            }
        }
    }

    /// One vectored write of the queue. `Ready(true)`: octets were taken.
    fn write(&mut self, cx: &mut Context<'_>) -> Poll<bool> {
        let mut slices = [IoSlice::new(&[]); SLICES];
        let mut n = 0;
        for (slot, piece) in slices.iter_mut().zip(&self.queue) {
            *slot = IoSlice::new(piece);
            n += 1;
        }
        let slices = slices.get(..n).unwrap_or_default();
        let written =
            match std::task::ready!(Pin::new(&mut self.io).poll_write_vectored(cx, slices)) {
                Ok(0) => Err(io::ErrorKind::WriteZero.into()),
                other => other,
            };
        let mut written = match written {
            Ok(n) => n,
            Err(e) => {
                self.write_failed(e);
                return Poll::Ready(false);
            }
        };
        self.flush = true;
        for activity in &self.framed {
            activity.touch();
        }
        if !self.starting.is_empty() {
            let mut state = self.guard.0.state.lock();
            for id in self.starting.drain(..) {
                if let Some(slot) = state.slots.get_mut(&id) {
                    slot.started = true;
                }
            }
        }
        while let Some(front) = self.queue.front_mut() {
            if written < front.len() {
                front.advance(written);
                break;
            }
            written -= front.len();
            self.queue.pop_front();
        }
        if self.queue.is_empty() {
            self.framed.clear();
        }
        Poll::Ready(true)
    }

    fn write_failed(&mut self, e: io::Error) {
        self.queue.clear();
        self.framed.clear();
        self.starting.clear();
        self.flush = false;
        self.write_error = Some(e);
        self.guard.0.state.lock().retired = true;
    }
}
