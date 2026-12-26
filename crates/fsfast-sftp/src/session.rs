//! One SFTP session (one SSH channel running the `sftp` subsystem) with
//! fully pipelined requests.
//!
//! * **Request-id completion map.** Every request gets a fresh id and a
//!   oneshot completion slot; any number of requests can be in flight, and
//!   replies may arrive in any order.
//! * **Writer task.** Encoded packets go through an unbounded queue to one
//!   task that owns the channel's write half. It coalesces consecutive small
//!   packets (READ requests, STATs, ...) into one SSH channel message, so a
//!   burst of 64 READ requests costs one SSH packet instead of 64; WRITE
//!   payloads are passed through without copying. Memory stays bounded
//!   because every producer limits its own requests in flight.
//! * **Reader task.** Splits the channel byte stream into packets (DATA
//!   payloads stay zero-copy slices of the received chunks) and completes
//!   the matching slot. It never blocks, so the SSH connection is drained
//!   at full speed.
//! * **Cancellation.** Dropping a pending request removes its slot; a reply
//!   that arrives later is discarded. An abandoned OPEN/OPENDIR is marked so
//!   that, if the server still answers with a handle, the reader closes it
//!   instead of leaking it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

// tokio's clock, not `std::time::Instant`: the same thing in a release
// build, and under a paused test clock the times of first byte that the
// tests assert are exact instead of margins on a busy machine.
use tokio::time::Instant;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use fsfast_core::{Error, ErrorKind, Result};
use fsfast_engine::AbortOnDrop;

use crate::error::status_error;
use crate::proto::{
    self, Encoded, ExtRequest, FileAttributes, Frame, FrameAssembler, Limits, NameEntry, Payload,
    Reply, Request, Statvfs, Version, ext, fxp, status,
};
use crate::text::{MAX_SERVER_TEXT, server_bytes, server_text};

/// Read/write size used when the server does not announce
/// `limits@openssh.com`: the draft guarantees 32 KiB of data per packet.
pub const FALLBACK_IO_SIZE: usize = 32 * 1024;

/// Coalesce small packets up to this many bytes per channel message.
const BATCH_BYTES: usize = 64 * 1024;

/// Payloads up to this size are copied into the batch instead of being sent
/// as a separate channel message.
const INLINE_PAYLOAD: usize = 4 * 1024;

/// Sends raw bytes on the SFTP channel.
#[async_trait]
pub trait PacketTx: Send + 'static {
    /// Send `data` (one or more whole packets, in order).
    async fn send(&mut self, data: Bytes) -> std::io::Result<()>;
    /// Signal EOF and close the channel.
    async fn close(&mut self);
}

/// Receives raw bytes from the SFTP channel.
#[async_trait]
pub trait PacketRx: Send + 'static {
    /// The next chunk of the server's byte stream; `None` when the channel
    /// closed.
    async fn recv(&mut self) -> Option<Bytes>;
}

#[async_trait]
impl PacketTx for fsfast_ssh::client::ChannelWriter {
    async fn send(&mut self, data: Bytes) -> std::io::Result<()> {
        fsfast_ssh::client::ChannelWriter::send(self, data)
            .await
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::BrokenPipe, e.to_string()))
    }

    async fn close(&mut self) {
        // EOF, then CLOSE.
        let _ = fsfast_ssh::client::ChannelWriter::close(self).await;
    }
}

#[async_trait]
impl PacketRx for fsfast_ssh::client::ChannelReader {
    async fn recv(&mut self) -> Option<Bytes> {
        use fsfast_ssh::client::Incoming;
        loop {
            match fsfast_ssh::client::ChannelReader::recv(self).await {
                Ok(Some(Incoming::Data(data))) => return Some(data),
                Ok(Some(Incoming::ExtendedData { data, .. })) => {
                    tracing::debug!("sftp server stderr: {}", stderr_log_text(&data));
                }
                Ok(Some(Incoming::Eof)) | Ok(None) => return None,
                // A kind of message added later: not channel data.
                Ok(Some(_)) => {}
                Err(e) => {
                    // The connection died; the session reports the closed
                    // channel, the log says how it died.
                    tracing::debug!("SSH connection ended: {e}");
                    return None;
                }
            }
        }
    }
}

/// What is logged for a chunk of the sftp subsystem's stderr: the server's
/// bytes with control characters escaped (RFC 4251 section 9.2) and at most
/// [`MAX_SERVER_TEXT`] bytes of them.
fn stderr_log_text(data: &[u8]) -> String {
    server_bytes(data.trim_ascii_end(), MAX_SERVER_TEXT)
}

/// A reply as the reader task delivers it: decoding happens in the task
/// that awaits it, which spreads the work and keeps the reader fast.
#[derive(Debug)]
pub struct RawReply {
    ty: u8,
    body: Bytes,
    data: Option<Payload>,
    /// When the reader task received the reply's first bytes.
    arrived: Instant,
}

impl RawReply {
    /// When the reader task received the reply's first bytes (the end of
    /// the request's time to first byte).
    pub fn arrived(&self) -> Instant {
        self.arrived
    }

    /// Decode into a [`Reply`].
    pub fn decode(self) -> Result<Reply> {
        if let Some(p) = self.data {
            return Ok(Reply::Data(p));
        }
        Ok(Reply::decode(self.ty, self.body)?)
    }
}

enum Waiter {
    Active(oneshot::Sender<Result<RawReply>>),
    /// The requester went away before an OPEN/OPENDIR completed: close any
    /// handle the server returns.
    CloseHandle,
    /// Fire-and-forget request: ignore the reply.
    Ignore,
}

/// Why a session stopped, kept to build errors for later requests.
#[derive(Debug, Clone)]
struct Closed {
    kind: ErrorKind,
    message: String,
}

impl Closed {
    fn error(&self) -> Error {
        Error::new(self.kind, self.message.clone())
    }
}

struct Shared {
    pending: Mutex<HashMap<u32, Waiter>>,
    closed: Mutex<Option<Closed>>,
    is_closed: AtomicBool,
    out: mpsc::UnboundedSender<Encoded>,
    next_id: AtomicU32,
}

impl Shared {
    fn fail(&self, kind: ErrorKind, message: String) {
        {
            let mut c = self.closed.lock();
            if c.is_none() {
                *c = Some(Closed { kind, message });
            }
        }
        self.is_closed.store(true, Ordering::Release);
        let waiters: Vec<Waiter> = self.pending.lock().drain().map(|(_, w)| w).collect();
        let closed = self.closed.lock().clone();
        for w in waiters {
            if let (Waiter::Active(tx), Some(c)) = (w, &closed) {
                let _ = tx.send(Err(c.error()));
            }
        }
    }

    fn closed_error(&self) -> Error {
        match &*self.closed.lock() {
            Some(c) => c.error(),
            None => Error::connection("SFTP session closed"),
        }
    }

    fn alloc_id(&self, pending: &HashMap<u32, Waiter>) -> u32 {
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if !pending.contains_key(&id) {
                return id;
            }
        }
    }

    /// Register `waiter` and queue the request. Registration happens before
    /// the packet is queued, so the reply can never race the slot.
    fn submit(&self, req: &Request, waiter: Waiter) -> Result<u32> {
        if self.is_closed.load(Ordering::Acquire) {
            return Err(self.closed_error());
        }
        let id = {
            let mut p = self.pending.lock();
            // Check again under the lock: `fail` sets `is_closed` before it
            // drains `pending` under this lock, so a waiter inserted after
            // that drain (the reader has exited) would never complete.
            if self.is_closed.load(Ordering::Acquire) {
                drop(p);
                return Err(self.closed_error());
            }
            let id = self.alloc_id(&p);
            p.insert(id, waiter);
            id
        };
        if self.out.send(req.encode(id)).is_err() {
            self.pending.lock().remove(&id);
            return Err(self.closed_error());
        }
        Ok(id)
    }

    /// Close the server handle carried by a reply nobody will consume.
    fn close_orphan(&self, reply: RawReply) {
        if reply.ty == fxp::HANDLE
            && let Ok(Reply::Handle(h)) = Reply::decode(reply.ty, reply.body)
        {
            tracing::debug!("closing a handle whose OPEN was abandoned");
            let _ = self.submit(&Request::Close { handle: h }, Waiter::Ignore);
        }
    }

    fn dispatch(&self, id: u32, reply: RawReply) {
        let w = self.pending.lock().remove(&id);
        match w {
            Some(Waiter::Active(tx)) => {
                // The requester may have gone away between our removing the
                // slot and this send: an orphaned HANDLE must still be closed.
                if let Err(Ok(reply)) = tx.send(Ok(reply)) {
                    self.close_orphan(reply);
                }
            }
            Some(Waiter::CloseHandle) => self.close_orphan(reply),
            Some(Waiter::Ignore) => {}
            None => tracing::trace!("reply for abandoned request {id}"),
        }
    }
}

/// A request in flight. Await it (it is a future) or drop it to abandon
/// the reply.
pub struct PendingCall {
    shared: Arc<Shared>,
    id: u32,
    rx: oneshot::Receiver<Result<RawReply>>,
    done: bool,
    close_on_drop: bool,
    /// When the request was queued to the writer task.
    sent: Instant,
}

impl Future for PendingCall {
    type Output = Result<RawReply>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.rx).poll(cx) {
            Poll::Ready(r) => {
                self.done = true;
                if let Ok(Ok(reply)) = &r {
                    crate::ttfb::note(reply.arrived.saturating_duration_since(self.sent));
                }
                Poll::Ready(match r {
                    Ok(r) => r,
                    Err(_) => Err(self.shared.closed_error()),
                })
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut p = self.shared.pending.lock();
        if !self.close_on_drop {
            p.remove(&self.id);
            return;
        }
        if let Some(w) = p.get_mut(&self.id) {
            *w = Waiter::CloseHandle;
            return;
        }
        drop(p);
        // The reader already took the slot: the reply is either in our
        // receiver (delivered, never polled) or about to be sent, in which
        // case closing the receiver makes the send fail and the reader closes
        // the handle itself (see `Shared::dispatch`).
        self.rx.close();
        if let Ok(Ok(reply)) = self.rx.try_recv() {
            self.shared.close_orphan(reply);
        }
    }
}

/// Owns an open server handle inside an operation: if the operation's
/// future is dropped (cancelled) before it closes the handle, the guard
/// sends `SSH_FXP_CLOSE` (without waiting), so cancellation cannot leak
/// server handles.
pub(crate) struct HandleGuard<'a> {
    session: &'a Session,
    handle: Option<Bytes>,
}

impl<'a> HandleGuard<'a> {
    pub(crate) fn new(session: &'a Session, handle: Bytes) -> Self {
        HandleGuard {
            session,
            handle: Some(handle),
        }
    }

    /// The guarded handle.
    pub(crate) fn handle(&self) -> &Bytes {
        self.handle
            .as_ref()
            .expect("guard holds a handle until disarmed")
    }

    /// Take the handle back; the caller is responsible for closing it.
    pub(crate) fn disarm(mut self) -> Bytes {
        self.handle
            .take()
            .expect("guard holds a handle until disarmed")
    }
}

impl Drop for HandleGuard<'_> {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            self.session.close_nowait(h);
        }
    }
}

/// Server extensions this client uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Extensions {
    /// `posix-rename@openssh.com`.
    pub posix_rename: bool,
    /// `statvfs@openssh.com`.
    pub statvfs: bool,
    /// `fstatvfs@openssh.com`.
    pub fstatvfs: bool,
    /// `hardlink@openssh.com`.
    pub hardlink: bool,
    /// `fsync@openssh.com`.
    pub fsync: bool,
    /// `lsetstat@openssh.com`.
    pub lsetstat: bool,
    /// `limits@openssh.com`.
    pub limits: bool,
    /// `expand-path@openssh.com`.
    pub expand_path: bool,
    /// `copy-data`.
    pub copy_data: bool,
    /// `home-directory`.
    pub home_directory: bool,
}

impl Extensions {
    /// Extensions offered in a VERSION reply at the version this client
    /// implements ([`ext::version`]); one offered only at another version
    /// is left unset, so every use falls back as if it were absent.
    pub fn from_version(v: &Version) -> Self {
        use ext::version as ver;
        Extensions {
            posix_rename: v.has(ext::POSIX_RENAME, ver::POSIX_RENAME),
            statvfs: v.has(ext::STATVFS, ver::STATVFS),
            fstatvfs: v.has(ext::FSTATVFS, ver::FSTATVFS),
            hardlink: v.has(ext::HARDLINK, ver::HARDLINK),
            fsync: v.has(ext::FSYNC, ver::FSYNC),
            lsetstat: v.has(ext::LSETSTAT, ver::LSETSTAT),
            limits: v.has(ext::LIMITS, ver::LIMITS),
            expand_path: v.has(ext::EXPAND_PATH, ver::EXPAND_PATH),
            copy_data: v.has(ext::COPY_DATA, ver::COPY_DATA),
            home_directory: v.has(ext::HOME_DIRECTORY, ver::HOME_DIRECTORY),
        }
    }
}

/// I/O sizing options for a session.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionOptions {
    /// READ size override (clamped to the server's limit).
    pub read_chunk: Option<usize>,
    /// WRITE size override (clamped to the server's limit).
    pub write_chunk: Option<usize>,
    /// Per-request timeout.
    pub request_timeout: Option<Duration>,
    /// Bound on the SFTP handshake (`INIT`/`VERSION` and the
    /// `limits@openssh.com` query), so a server that accepts the subsystem
    /// but never answers cannot hang the connection attempt.
    pub handshake_timeout: Option<Duration>,
}

struct Inner {
    shared: Arc<Shared>,
    version: Version,
    ext: Extensions,
    limits: Option<Limits>,
    read_chunk: usize,
    write_chunk: usize,
    request_timeout: Option<Duration>,
    active: AtomicUsize,
    label: String,
    negotiated: Option<crate::ssh::connect::Negotiated>,
    _reader: AbortOnDrop<()>,
    // Keeps the SSH connection alive as long as the session is used.
    _keepalive: Option<Arc<dyn Send + Sync>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Stop the reader and refuse new requests; the writer task drains
        // what is queued (e.g. CLOSE of dropped handles), then closes the
        // channel once the last sender is gone.
        self.shared.is_closed.store(true, Ordering::Release);
    }
}

/// A shareable handle to one SFTP session.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("label", &self.inner.label)
            .field("version", &self.inner.version.version)
            .field("closed", &self.is_closed())
            .finish()
    }
}

async fn writer_task<T: PacketTx>(
    mut tx: T,
    mut rx: mpsc::UnboundedReceiver<Encoded>,
    shared: std::sync::Weak<Shared>,
) {
    let mut batch = BytesMut::with_capacity(BATCH_BYTES);
    let fail = |msg: String| {
        if let Some(s) = shared.upgrade() {
            s.fail(ErrorKind::ConnectionFailed, msg);
        }
    };
    'outer: while let Some(first) = rx.recv().await {
        let mut next = Some(first);
        while let Some(pkt) = next.take() {
            batch.extend_from_slice(&pkt.head);
            if let Some(p) = pkt.payload {
                if p.len() <= INLINE_PAYLOAD {
                    batch.extend_from_slice(&p);
                } else {
                    // Large WRITE data goes out as is (zero-copy); flush the
                    // batch first to keep the byte stream in order.
                    if let Err(e) = tx.send(batch.split().freeze()).await {
                        fail(format!("SFTP channel write failed: {e}"));
                        break 'outer;
                    }
                    if let Err(e) = tx.send(p).await {
                        fail(format!("SFTP channel write failed: {e}"));
                        break 'outer;
                    }
                }
            }
            if batch.len() >= BATCH_BYTES {
                break;
            }
            // Coalesce whatever else is already queued.
            next = rx.try_recv().ok();
        }
        if !batch.is_empty()
            && let Err(e) = tx.send(batch.split().freeze()).await
        {
            fail(format!("SFTP channel write failed: {e}"));
            break;
        }
    }
    tx.close().await;
}

async fn reader_task<R: PacketRx>(mut rx: R, mut asm: FrameAssembler, shared: Arc<Shared>) {
    // When the first byte of the next (not yet complete) frame arrived: a
    // large DATA reply spans many channel chunks, and its TTFB ends at the
    // first of them, not when the whole packet has been assembled.
    let mut frame_start = Instant::now();
    let (kind, msg) = 'outer: loop {
        let Some(chunk) = rx.recv().await else {
            break (
                ErrorKind::ConnectionFailed,
                "SFTP channel closed by the server".to_owned(),
            );
        };
        let now = Instant::now();
        if asm.buffered() == 0 {
            frame_start = now;
        }
        asm.push(chunk);
        loop {
            match asm.next_frame() {
                Ok(Some(Frame::Reply { ty, id, body, data })) => {
                    let arrived = frame_start;
                    // Any later frame began in this chunk.
                    frame_start = now;
                    shared.dispatch(
                        id,
                        RawReply {
                            ty,
                            body,
                            data,
                            arrived,
                        },
                    );
                }
                Ok(Some(Frame::Version(_))) => {
                    break 'outer (
                        ErrorKind::Protocol,
                        "unexpected SSH_FXP_VERSION from the server".to_owned(),
                    );
                }
                Ok(None) => break,
                Err(e) => break 'outer (ErrorKind::Protocol, e.to_string()),
            }
        }
    };
    if kind == ErrorKind::Protocol {
        tracing::warn!("SFTP session failed: {msg}");
    } else {
        tracing::debug!("SFTP session ended: {msg}");
    }
    shared.fail(kind, msg);
}

/// Decode helpers shared by the typed calls.
fn expect_status(r: RawReply, op: &str, path: Option<&str>) -> Result<()> {
    match r.decode()? {
        Reply::Status(s) if s.is_ok() => Ok(()),
        Reply::Status(s) => Err(status_error(&s, op, path)),
        other => Err(unexpected(op, &other)),
    }
}

fn unexpected(op: &str, r: &Reply) -> Error {
    Error::protocol(format!("{op}: unexpected {} reply", r.type_name()))
}

fn bytes_of(s: &str) -> Bytes {
    Bytes::copy_from_slice(s.as_bytes())
}

impl Session {
    /// Run the SFTP handshake on a fresh channel and start the I/O tasks.
    /// `keepalive` is stored to keep the underlying SSH connection open.
    pub async fn start<T: PacketTx, R: PacketRx>(
        tx: T,
        rx: R,
        opts: SessionOptions,
        label: String,
        keepalive: Option<Arc<dyn Send + Sync>>,
    ) -> Result<Session> {
        let fut = Self::start_inner(tx, rx, opts, label, keepalive);
        match opts.handshake_timeout {
            Some(d) => tokio::time::timeout(d, fut).await.map_err(|_| {
                Error::timeout(format!("the SFTP handshake did not complete within {d:?}"))
            })?,
            None => fut.await,
        }
    }

    async fn start_inner<T: PacketTx, R: PacketRx>(
        mut tx: T,
        mut rx: R,
        opts: SessionOptions,
        label: String,
        keepalive: Option<Arc<dyn Send + Sync>>,
    ) -> Result<Session> {
        tx.send(proto::encode_init(proto::SFTP_VERSION))
            .await
            .map_err(|e| Error::connection(format!("sending SSH_FXP_INIT: {e}")))?;
        let mut asm = FrameAssembler::default();
        let version = loop {
            if let Some(f) = asm.next_frame()? {
                match f {
                    Frame::Version(b) => break Version::decode(b)?,
                    Frame::Reply { ty, .. } => {
                        return Err(Error::protocol(format!(
                            "expected SSH_FXP_VERSION, got packet type {ty}"
                        )));
                    }
                }
            }
            let Some(chunk) = rx.recv().await else {
                return Err(Error::connection(
                    "the server closed the SFTP channel during the handshake",
                ));
            };
            asm.push(chunk);
        };
        if version.version < proto::SFTP_VERSION {
            return Err(Error::unsupported(format!(
                "SFTP protocol version {} (the server must speak version 3)",
                version.version
            )));
        }
        let ext = Extensions::from_version(&version);
        tracing::debug!(
            "SFTP v{} on {label}, extensions: {:?}",
            version.version,
            version
                .extensions
                .iter()
                .map(|(n, v)| format!(
                    "{}={}",
                    server_text(n, MAX_SERVER_TEXT),
                    server_bytes(v, MAX_SERVER_TEXT)
                ))
                .collect::<Vec<_>>()
        );

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            closed: Mutex::new(None),
            is_closed: AtomicBool::new(false),
            out: out_tx,
            next_id: AtomicU32::new(1),
        });
        tokio::spawn(writer_task(tx, out_rx, Arc::downgrade(&shared)));
        let reader = AbortOnDrop::spawn(reader_task(rx, asm, shared.clone()));

        let mut session = Session {
            inner: Arc::new(Inner {
                shared,
                version,
                ext,
                limits: None,
                read_chunk: FALLBACK_IO_SIZE,
                write_chunk: FALLBACK_IO_SIZE,
                request_timeout: opts.request_timeout,
                active: AtomicUsize::new(0),
                label,
                negotiated: None,
                _reader: reader,
                _keepalive: keepalive,
            }),
        };
        let limits = if ext.limits {
            match session
                .call(Request::Extended(ExtRequest::Limits))
                .await?
                .decode()?
            {
                Reply::ExtendedReply(b) => Some(Limits::decode(b)?),
                Reply::Status(s) => {
                    tracing::debug!(
                        "limits@openssh.com failed: {}",
                        server_text(&s.message, MAX_SERVER_TEXT)
                    );
                    None
                }
                other => return Err(unexpected("limits@openssh.com", &other)),
            }
        } else {
            None
        };
        let (read_chunk, write_chunk) = io_sizes(limits.as_ref(), &opts);
        // Nothing else holds the Arc yet, so the sizes can be filled in.
        if let Some(inner) = Arc::get_mut(&mut session.inner) {
            inner.limits = limits;
            inner.read_chunk = read_chunk;
            inner.write_chunk = write_chunk;
        }
        Ok(session)
    }

    /// Record the SSH algorithms (only before the session is shared).
    pub(crate) fn set_negotiated(&mut self, n: crate::ssh::connect::Negotiated) {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.negotiated = Some(n);
        }
    }

    /// The SSH algorithms of the underlying connection, if known.
    pub fn negotiated(&self) -> Option<&crate::ssh::connect::Negotiated> {
        self.inner.negotiated.as_ref()
    }

    /// Whether the session can no longer be used.
    pub fn is_closed(&self) -> bool {
        self.inner.shared.is_closed.load(Ordering::Acquire)
    }

    /// The error describing why the session closed.
    pub fn closed_error(&self) -> Error {
        self.inner.shared.closed_error()
    }

    /// Diagnostic label (`user@host:port#n`).
    pub fn label(&self) -> &str {
        &self.inner.label
    }

    /// Server protocol version and extensions.
    pub fn version(&self) -> &Version {
        &self.inner.version
    }

    /// Extensions this client can use.
    pub fn extensions(&self) -> Extensions {
        self.inner.ext
    }

    /// The server's `limits@openssh.com` reply, if any.
    pub fn limits(&self) -> Option<Limits> {
        self.inner.limits
    }

    /// READ request size.
    pub fn read_chunk(&self) -> usize {
        self.inner.read_chunk
    }

    /// WRITE request size.
    pub fn write_chunk(&self) -> usize {
        self.inner.write_chunk
    }

    /// Operations currently using this session (pool load metric).
    pub fn active(&self) -> usize {
        self.inner.active.load(Ordering::Relaxed)
    }

    pub(crate) fn acquire(&self) {
        self.inner.active.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn release(&self) {
        self.inner.active.fetch_sub(1, Ordering::Relaxed);
    }

    /// The per-request timeout, if any.
    pub fn request_timeout(&self) -> Option<Duration> {
        self.inner.request_timeout
    }

    /// Requests waiting for a reply.
    pub fn in_flight(&self) -> usize {
        self.inner.shared.pending.lock().len()
    }

    /// Queue `req` and return its pending reply.
    pub fn start_call(&self, req: &Request) -> Result<PendingCall> {
        let close_on_drop = matches!(req, Request::Open { .. } | Request::Opendir { .. });
        let (tx, rx) = oneshot::channel();
        // Stamp before `submit` queues the request: the reader task may stamp
        // the reply's arrival as soon as the request is on the writer
        // channel, so a later stamp could exceed it (TTFB 0 or too short).
        let sent = Instant::now();
        let id = self.inner.shared.submit(req, Waiter::Active(tx))?;
        Ok(PendingCall {
            shared: self.inner.shared.clone(),
            id,
            rx,
            done: false,
            close_on_drop,
            sent,
        })
    }

    /// Wait for `call`, honouring the per-request timeout.
    pub async fn finish(&self, call: PendingCall) -> Result<RawReply> {
        match self.inner.request_timeout {
            Some(d) => tokio::time::timeout(d, call)
                .await
                .map_err(|_| Error::timeout(format!("SFTP request timed out after {d:?}")))?,
            None => call.await,
        }
    }

    /// Send `req` and wait for its reply.
    pub async fn call(&self, req: Request) -> Result<RawReply> {
        let c = self.start_call(&req)?;
        self.finish(c).await
    }

    /// Send `req` without waiting for (or caring about) the reply.
    pub fn send_nowait(&self, req: Request) {
        let _ = self.inner.shared.submit(&req, Waiter::Ignore);
    }

    /// `SSH_FXP_STAT`.
    pub async fn stat(&self, path: &str) -> Result<FileAttributes> {
        self.attrs_call(
            Request::Stat {
                path: bytes_of(path),
            },
            "stat",
            path,
        )
        .await
    }

    /// `SSH_FXP_LSTAT`.
    pub async fn lstat(&self, path: &str) -> Result<FileAttributes> {
        self.attrs_call(
            Request::Lstat {
                path: bytes_of(path),
            },
            "lstat",
            path,
        )
        .await
    }

    /// `SSH_FXP_FSTAT`.
    pub async fn fstat(&self, handle: &Bytes, path: &str) -> Result<FileAttributes> {
        self.attrs_call(
            Request::Fstat {
                handle: handle.clone(),
            },
            "fstat",
            path,
        )
        .await
    }

    async fn attrs_call(&self, req: Request, op: &str, path: &str) -> Result<FileAttributes> {
        attrs_reply(self.call(req).await?, op, path)
    }

    /// `SSH_FXP_OPEN`.
    pub async fn open(&self, path: &str, pflags: u32, attrs: FileAttributes) -> Result<Bytes> {
        let c = self.start_call(&Request::Open {
            path: bytes_of(path),
            pflags,
            attrs,
        })?;
        handle_reply(self.finish(c).await?, "open", path)
    }

    /// `SSH_FXP_OPENDIR`.
    pub async fn opendir(&self, path: &str) -> Result<Bytes> {
        let c = self.start_call(&Request::Opendir {
            path: bytes_of(path),
        })?;
        handle_reply(self.finish(c).await?, "opendir", path)
    }

    /// `SSH_FXP_CLOSE`, waiting for the status.
    pub async fn close(&self, handle: Bytes, path: &str) -> Result<()> {
        let r = self.call(Request::Close { handle }).await?;
        expect_status(r, "close", Some(path))
    }

    /// `SSH_FXP_CLOSE` without waiting.
    pub fn close_nowait(&self, handle: Bytes) {
        self.send_nowait(Request::Close { handle });
    }

    /// `SSH_FXP_READDIR` as a pending call (decode with [`readdir_reply`]).
    pub fn start_readdir(&self, handle: &Bytes) -> Result<PendingCall> {
        self.start_call(&Request::Readdir {
            handle: handle.clone(),
        })
    }

    /// `SSH_FXP_REMOVE`.
    pub async fn remove(&self, path: &str) -> Result<()> {
        let r = self
            .call(Request::Remove {
                path: bytes_of(path),
            })
            .await?;
        expect_status(r, "remove", Some(path))
    }

    /// `SSH_FXP_MKDIR`.
    pub async fn mkdir(&self, path: &str) -> Result<()> {
        let r = self
            .call(Request::Mkdir {
                path: bytes_of(path),
                attrs: FileAttributes::default(),
            })
            .await?;
        expect_status(r, "mkdir", Some(path))
    }

    /// `SSH_FXP_RMDIR`.
    pub async fn rmdir(&self, path: &str) -> Result<()> {
        let r = self
            .call(Request::Rmdir {
                path: bytes_of(path),
            })
            .await?;
        expect_status(r, "rmdir", Some(path))
    }

    /// `SSH_FXP_SETSTAT`.
    pub async fn setstat(&self, path: &str, attrs: FileAttributes) -> Result<()> {
        let r = self
            .call(Request::Setstat {
                path: bytes_of(path),
                attrs,
            })
            .await?;
        expect_status(r, "setstat", Some(path))
    }

    /// `SSH_FXP_FSETSTAT`.
    pub async fn fsetstat(&self, handle: &Bytes, attrs: FileAttributes, path: &str) -> Result<()> {
        let r = self
            .call(Request::Fsetstat {
                handle: handle.clone(),
                attrs,
            })
            .await?;
        expect_status(r, "fsetstat", Some(path))
    }

    /// Rename `old` to `new`, replacing `new` (`posix-rename@openssh.com`).
    /// Falls back to a plain `SSH_FXP_RENAME` (which fails if `new`
    /// exists on OpenSSH) when the extension is missing.
    pub async fn rename(&self, old: &str, new: &str) -> Result<()> {
        let req = if self.inner.ext.posix_rename {
            Request::Extended(ExtRequest::PosixRename {
                old: bytes_of(old),
                new: bytes_of(new),
            })
        } else {
            Request::Rename {
                old: bytes_of(old),
                new: bytes_of(new),
            }
        };
        let r = self.call(req).await?;
        expect_status(r, "rename", Some(old))
    }

    /// Plain `SSH_FXP_RENAME`.
    pub async fn rename_plain(&self, old: &str, new: &str) -> Result<()> {
        let r = self
            .call(Request::Rename {
                old: bytes_of(old),
                new: bytes_of(new),
            })
            .await?;
        expect_status(r, "rename", Some(old))
    }

    /// `SSH_FXP_REALPATH`.
    pub async fn realpath(&self, path: &str) -> Result<String> {
        let r = self
            .call(Request::Realpath {
                path: bytes_of(path),
            })
            .await?;
        single_name(r, "realpath", path)
    }

    /// `SSH_FXP_READLINK`.
    pub async fn readlink(&self, path: &str) -> Result<String> {
        let r = self
            .call(Request::Readlink {
                path: bytes_of(path),
            })
            .await?;
        single_name(r, "readlink", path)
    }

    /// `SSH_FXP_SYMLINK`: create `link` pointing to `target`.
    pub async fn symlink(&self, target: &str, link: &str) -> Result<()> {
        let r = self
            .call(Request::Symlink {
                link: bytes_of(link),
                target: bytes_of(target),
            })
            .await?;
        expect_status(r, "symlink", Some(link))
    }

    fn require(&self, have: bool, name: &str) -> Result<()> {
        if have {
            Ok(())
        } else {
            Err(Error::unsupported(format!(
                "the SFTP extension {name} (not offered by the server)"
            )))
        }
    }

    /// `hardlink@openssh.com`.
    pub async fn hardlink(&self, old: &str, new: &str) -> Result<()> {
        self.require(self.inner.ext.hardlink, ext::HARDLINK)?;
        let r = self
            .call(Request::Extended(ExtRequest::Hardlink {
                old: bytes_of(old),
                new: bytes_of(new),
            }))
            .await?;
        expect_status(r, "hardlink", Some(new))
    }

    /// `statvfs@openssh.com`.
    pub async fn statvfs(&self, path: &str) -> Result<Statvfs> {
        self.require(self.inner.ext.statvfs, ext::STATVFS)?;
        let r = self
            .call(Request::Extended(ExtRequest::Statvfs {
                path: bytes_of(path),
            }))
            .await?;
        match r.decode()? {
            Reply::ExtendedReply(b) => Ok(Statvfs::decode(b)?),
            Reply::Status(s) => Err(status_error(&s, "statvfs", Some(path))),
            other => Err(unexpected("statvfs", &other)),
        }
    }

    /// `fsync@openssh.com`.
    pub async fn fsync(&self, handle: &Bytes, path: &str) -> Result<()> {
        self.require(self.inner.ext.fsync, ext::FSYNC)?;
        let r = self
            .call(Request::Extended(ExtRequest::Fsync {
                handle: handle.clone(),
            }))
            .await?;
        expect_status(r, "fsync", Some(path))
    }

    /// `copy-data`: copy `length` bytes (0: to EOF) between open handles on
    /// the server.
    pub async fn copy_data(
        &self,
        read_handle: &Bytes,
        read_offset: u64,
        length: u64,
        write_handle: &Bytes,
        write_offset: u64,
        path: &str,
    ) -> Result<()> {
        self.require(self.inner.ext.copy_data, ext::COPY_DATA)?;
        let r = self
            .call(Request::Extended(ExtRequest::CopyData {
                read_handle: read_handle.clone(),
                read_offset,
                length,
                write_handle: write_handle.clone(),
                write_offset,
            }))
            .await?;
        expect_status(r, "copy-data", Some(path))
    }

    /// `expand-path@openssh.com` (REALPATH with `~` expansion).
    pub async fn expand_path(&self, path: &str) -> Result<String> {
        self.require(self.inner.ext.expand_path, ext::EXPAND_PATH)?;
        let r = self
            .call(Request::Extended(ExtRequest::ExpandPath {
                path: bytes_of(path),
            }))
            .await?;
        single_name(r, "expand-path", path)
    }

    /// `home-directory`: the home directory of `user` (OpenSSH requires a
    /// user name).
    pub async fn home_directory(&self, user: &str) -> Result<String> {
        self.require(self.inner.ext.home_directory, ext::HOME_DIRECTORY)?;
        let r = self
            .call(Request::Extended(ExtRequest::HomeDirectory {
                user: bytes_of(user),
            }))
            .await?;
        single_name(r, "home-directory", user)
    }
}

/// READ/WRITE sizes from the server limits and the options.
fn io_sizes(limits: Option<&Limits>, opts: &SessionOptions) -> (usize, usize) {
    let cap = |v: u64| -> usize {
        if v == 0 {
            FALLBACK_IO_SIZE
        } else {
            // Bound by what a u32 READ length and our 4 MiB option cap allow.
            v.min(4 << 20) as usize
        }
    };
    let (mut r, mut w) = match limits {
        Some(l) => {
            let r = cap(l.max_read_len);
            let mut w = cap(l.max_write_len);
            // A WRITE packet carries ~40 bytes plus the handle besides the
            // data: stay below the server's packet limit.
            if l.max_packet_len > 0 {
                let packet = l.max_packet_len as usize;
                // Half of a packet limit too small for that margin.
                w = w.min(packet.saturating_sub(1024).max(packet / 2));
            }
            (r, w)
        }
        None => (FALLBACK_IO_SIZE, FALLBACK_IO_SIZE),
    };
    // The floor of 1 KiB is for the options only: a limit of the server is
    // never exceeded (OpenSSH's PROTOCOL, section 4.8).
    if let Some(o) = opts.read_chunk {
        r = r.min(o.max(1024));
    }
    if let Some(o) = opts.write_chunk {
        w = w.min(o.max(1024));
    }
    (r.max(1), w.max(1))
}

/// Decode a reply expected to be ATTRS.
pub fn attrs_reply(r: RawReply, op: &str, path: &str) -> Result<FileAttributes> {
    match r.decode()? {
        Reply::Attrs(a) => Ok(a),
        Reply::Status(s) => Err(status_error(&s, op, Some(path))),
        other => Err(unexpected(op, &other)),
    }
}

/// Decode a reply expected to be HANDLE.
pub fn handle_reply(r: RawReply, op: &str, path: &str) -> Result<Bytes> {
    match r.decode()? {
        Reply::Handle(h) => Ok(h),
        Reply::Status(s) => Err(status_error(&s, op, Some(path))),
        other => Err(unexpected(op, &other)),
    }
}

/// Decode a reply expected to be a STATUS (OK or error).
pub fn status_reply(r: RawReply, op: &str, path: &str) -> Result<()> {
    expect_status(r, op, Some(path))
}

/// Decode a READDIR reply: entries, or `None` at the end of the directory.
pub fn readdir_reply(r: RawReply, path: &str) -> Result<Option<Vec<NameEntry>>> {
    match r.decode().map_err(|e| e.with_path(path))? {
        Reply::Name(v) => Ok(Some(v)),
        Reply::Status(s) if s.code == status::EOF => Ok(None),
        Reply::Status(s) => Err(status_error(&s, "readdir", Some(path))),
        other => Err(unexpected("readdir", &other)),
    }
}

fn single_name(r: RawReply, op: &str, path: &str) -> Result<String> {
    match r.decode().map_err(|e| e.with_path(path))? {
        Reply::Name(v) if !v.is_empty() => {
            Ok(v.into_iter().next().map(|e| e.filename).unwrap_or_default())
        }
        Reply::Name(_) => Err(Error::protocol(format!("{op}: empty NAME reply"))),
        Reply::Status(s) => Err(status_error(&s, op, Some(path))),
        other => Err(unexpected(op, &other)),
    }
}

/// A READ reply: data, end of file, or an error.
pub enum ReadReply {
    /// Bytes read (possibly fewer than requested).
    Data(Payload),
    /// `SSH_FX_EOF`: the offset is at or past the end of the file.
    Eof,
}

/// Decode a READ reply.
pub fn read_reply(r: RawReply, path: &str) -> Result<ReadReply> {
    match r.decode()? {
        Reply::Data(p) => Ok(ReadReply::Data(p)),
        Reply::Status(s) if s.code == status::EOF => Ok(ReadReply::Eof),
        Reply::Status(s) => Err(status_error(&s, "read", Some(path))),
        other => Err(unexpected("read", &other)),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! An in-process transport pair for driving a [`Session`] against a
    //! scripted test server.

    use super::*;

    /// Client-side halves backed by channels.
    pub struct MemTx(pub mpsc::UnboundedSender<Bytes>);
    /// Client-side receive half.
    pub struct MemRx(pub mpsc::UnboundedReceiver<Bytes>);

    #[async_trait]
    impl PacketTx for MemTx {
        async fn send(&mut self, data: Bytes) -> std::io::Result<()> {
            self.0
                .send(data)
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
        async fn close(&mut self) {}
    }

    #[async_trait]
    impl PacketRx for MemRx {
        async fn recv(&mut self) -> Option<Bytes> {
            self.0.recv().await
        }
    }

    /// `(client tx, client rx, server rx of client bytes, server tx)`.
    pub fn pair() -> (
        MemTx,
        MemRx,
        mpsc::UnboundedReceiver<Bytes>,
        mpsc::UnboundedSender<Bytes>,
    ) {
        let (c2s_tx, c2s_rx) = mpsc::unbounded_channel();
        let (s2c_tx, s2c_rx) = mpsc::unbounded_channel();
        (MemTx(c2s_tx), MemRx(s2c_rx), c2s_rx, s2c_tx)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::proto::{Status, Version};

    /// A request submitted while the reader shuts the session down (between
    /// submit's first `is_closed` check and its insert into `pending`) must
    /// fail instead of leaving a waiter nobody will ever complete.
    #[test]
    fn submit_racing_fail_does_not_leave_a_waiter() {
        let (out, _out_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            closed: Mutex::new(None),
            is_closed: AtomicBool::new(false),
            out,
            next_id: AtomicU32::new(1),
        });
        // Hold the map lock so the submitter stops right after its first
        // check, then do what `fail` does in that window.
        let guard = shared.pending.lock();
        let s2 = shared.clone();
        let submitter = std::thread::spawn(move || {
            let (tx, _rx) = oneshot::channel();
            s2.submit(
                &Request::Stat {
                    path: Bytes::from_static(b"/"),
                },
                Waiter::Active(tx),
            )
        });
        std::thread::sleep(Duration::from_millis(200));
        *shared.closed.lock() = Some(Closed {
            kind: ErrorKind::ConnectionFailed,
            message: "gone".into(),
        });
        shared.is_closed.store(true, Ordering::Release);
        // (`fail` drains the map here; it is empty.)
        drop(guard);
        let r = submitter.join().unwrap();
        assert!(r.is_err(), "submit after the drain must fail");
        assert!(shared.pending.lock().is_empty(), "a waiter was left behind");
    }

    /// Split the client byte stream into requests.
    struct ReqReader {
        rx: mpsc::UnboundedReceiver<Bytes>,
        buf: BytesMut,
    }

    impl ReqReader {
        async fn next(&mut self) -> Option<Bytes> {
            loop {
                if self.buf.len() >= 4 {
                    let n = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                        as usize;
                    if self.buf.len() >= 4 + n {
                        let mut p = self.buf.split_to(4 + n);
                        let _ = p.split_to(4);
                        return Some(p.freeze());
                    }
                }
                let c = self.rx.recv().await?;
                self.buf.extend_from_slice(&c);
            }
        }
    }

    async fn handshake(
        server_rx: mpsc::UnboundedReceiver<Bytes>,
        server_tx: &mpsc::UnboundedSender<Bytes>,
        exts: &[&str],
    ) -> ReqReader {
        let mut rr = ReqReader {
            rx: server_rx,
            buf: BytesMut::new(),
        };
        let init = rr.next().await.unwrap();
        assert_eq!(&init[..], &[fxp::INIT, 0, 0, 0, 3]);
        let v = Version {
            version: 3,
            extensions: exts
                .iter()
                .map(|e| ((*e).to_owned(), Bytes::from_static(b"1")))
                .collect(),
        };
        server_tx.send(v.encode()).unwrap();
        rr
    }

    // spec: RFC4251:9.2:1
    // RFC 4251, 9.2 "Control Character Filtering": error or debug messages
    // of the server are shown with control characters replaced. The sftp
    // subsystem's stderr (SSH_MSG_CHANNEL_EXTENDED_DATA) is such a message
    // and need not be UTF-8.
    #[test]
    fn server_stderr_is_filtered_before_it_is_logged() {
        let text = stderr_log_text(b"sftp-server: \x1b[31mfatal\x1b[0m \xff\x9b2J\r\n");
        assert_eq!(
            text,
            "sftp-server: \\x1b[31mfatal\\x1b[0m \u{fffd}\u{fffd}2J"
        );
        assert!(!text.chars().any(char::is_control), "{text:?}");
        let text = stderr_log_text(&vec![b'e'; 1 << 20]);
        assert_eq!(
            text,
            format!("{}... [truncated after 1024 bytes]", "e".repeat(1024))
        );
    }

    /// Like [`handshake`], with a version string per extension.
    async fn handshake_versions(
        server_rx: mpsc::UnboundedReceiver<Bytes>,
        server_tx: &mpsc::UnboundedSender<Bytes>,
        exts: &[(&str, &str)],
    ) -> ReqReader {
        let mut rr = ReqReader {
            rx: server_rx,
            buf: BytesMut::new(),
        };
        let init = rr.next().await.unwrap();
        assert_eq!(&init[..], &[fxp::INIT, 0, 0, 0, 3]);
        server_tx.send(version_with(exts).encode()).unwrap();
        rr
    }

    /// One accessor of an [`Extensions`] flag.
    type Flag = fn(&Extensions) -> bool;

    /// Every extension this client knows, with the version the text of
    /// OpenSSH's PROTOCOL names for it, and the flag it sets.
    fn known_extensions() -> [(&'static str, &'static str, Flag); 10] {
        [
            (ext::POSIX_RENAME, "1", |e| e.posix_rename),
            (ext::STATVFS, "2", |e| e.statvfs),
            (ext::FSTATVFS, "2", |e| e.fstatvfs),
            (ext::HARDLINK, "1", |e| e.hardlink),
            (ext::FSYNC, "1", |e| e.fsync),
            (ext::LSETSTAT, "1", |e| e.lsetstat),
            (ext::LIMITS, "1", |e| e.limits),
            (ext::EXPAND_PATH, "1", |e| e.expand_path),
            (ext::COPY_DATA, "1", |e| e.copy_data),
            (ext::HOME_DIRECTORY, "1", |e| e.home_directory),
        ]
    }

    fn version_with(exts: &[(&str, &str)]) -> Version {
        Version {
            version: 3,
            extensions: exts
                .iter()
                .map(|(n, v)| ((*n).to_owned(), Bytes::copy_from_slice(v.as_bytes())))
                .collect(),
        }
    }

    // spec: OPENSSH-PROTOCOL:4.2:4 OPENSSH-PROTOCOL:4.2:6 OPENSSH-PROTOCOL:4.3:3 OPENSSH-PROTOCOL:4.4:18 OPENSSH-PROTOCOL:4.5:3 OPENSSH-PROTOCOL:4.6:3 OPENSSH-PROTOCOL:4.8:20 OPENSSH-PROTOCOL:4.9:4 OPENSSH-PROTOCOL:4.10:10 OPENSSH-PROTOCOL:4.11:3
    // OpenSSH PROTOCOL, 4.2: "Each extension reports its integer version
    // number as an ASCII encoded string, e.g. "1"" and "Clients MUST check
    // the version number before attempting to use the extension"; 4.3 to
    // 4.11: each extension "is advertised in the SSH_FXP_VERSION hello with
    // version "1"" ("2" for statvfs and fstatvfs). OpenSSH's sftp-client.c
    // compares name and version string in the same way.
    #[test]
    fn an_extension_is_enabled_only_at_the_version_of_its_section() {
        for (name, version, flag) in known_extensions() {
            // The version of the text: enabled, and nothing else is.
            let e = Extensions::from_version(&version_with(&[(name, version)]));
            assert!(flag(&e), "{name} version {version} must be usable");
            let only = known_extensions().iter().filter(|(_, _, f)| f(&e)).count();
            assert_eq!(only, 1, "{name} enabled another extension: {e:?}");
            // Any other version string: as if the server had not offered it.
            let other = if version == "1" { "2" } else { "1" };
            for wrong in [
                other, "3", "0", "", "10", "1 ", " 1", "01", "1.0", "1\0", "v1",
            ] {
                let e = Extensions::from_version(&version_with(&[(name, wrong)]));
                assert_eq!(
                    e,
                    Extensions::default(),
                    "{name} version {wrong:?} must not be used"
                );
            }
        }
        // All at once, each with its version.
        let all: Vec<(&str, &str)> = known_extensions()
            .iter()
            .map(|(n, v, _)| (*n, *v))
            .collect();
        let e = Extensions::from_version(&version_with(&all));
        assert!(known_extensions().iter().all(|(_, _, f)| f(&e)), "{e:?}");
    }

    // spec: OPENSSH-PROTOCOL:4.2:5
    // OpenSSH PROTOCOL, 4.2: "The server MAY advertise the same extension
    // with multiple versions (though this is unlikely)." Whatever the
    // order, the pair with the version we implement enables the extension
    // and a pair with another version neither enables nor hides it.
    #[test]
    fn an_extension_advertised_with_several_versions_is_found_at_ours() {
        for (name, version, flag) in known_extensions() {
            for exts in [
                [(name, "7"), (name, version)],
                [(name, version), (name, "7")],
            ] {
                let e = Extensions::from_version(&version_with(&exts));
                assert!(flag(&e), "{exts:?}");
            }
            let e = Extensions::from_version(&version_with(&[(name, "7"), (name, "8")]));
            assert_eq!(e, Extensions::default());
        }
    }

    // spec: OPENSSH-PROTOCOL:4.2:6 OPENSSH-PROTOCOL:4.3:3 OPENSSH-PROTOCOL:4.4:18 OPENSSH-PROTOCOL:4.5:3 OPENSSH-PROTOCOL:4.6:3 OPENSSH-PROTOCOL:4.8:20 OPENSSH-PROTOCOL:4.9:4 OPENSSH-PROTOCOL:4.10:10 OPENSSH-PROTOCOL:4.11:3
    // OpenSSH PROTOCOL, 4.2: "Clients MUST check the version number before
    // attempting to use the extension." A server that advertises every
    // extension at a version this client does not know gets no extended
    // request at all: no limits request after the hello, a rename is the
    // plain SSH_FXP_RENAME, and the other operations report "unsupported"
    // without anything being sent.
    #[tokio::test]
    async fn extensions_at_unknown_versions_are_never_requested() {
        let (tx, rx, srx, stx) = pair();
        let server = tokio::spawn(async move {
            let exts: Vec<(&str, &str)> = known_extensions()
                .iter()
                .map(|(n, v, _)| (*n, if *v == "1" { "2" } else { "3" }))
                .collect();
            let mut rr = handshake_versions(srx, &stx, &exts).await;
            // The only two requests the client sends: RENAME, then STAT.
            let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            assert_eq!(
                r,
                Request::Rename {
                    old: bytes_of("/a"),
                    new: bytes_of("/b"),
                }
            );
            stx.send(Reply::Status(Status::new(status::OK)).encode(id))
                .unwrap();
            let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            assert!(matches!(r, Request::Stat { .. }), "{r:?}");
            stx.send(Reply::Attrs(FileAttributes::with_size(1)).encode(id))
                .unwrap();
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        assert_eq!(s.extensions(), Extensions::default());
        // No limits known: the sizes every version 3 server accepts.
        assert_eq!(s.read_chunk(), FALLBACK_IO_SIZE);
        s.rename("/a", "/b").await.unwrap();
        let h = Bytes::from_static(b"h");
        let unsupported = [
            s.statvfs("/").await.err(),
            s.hardlink("/a", "/b").await.err(),
            s.fsync(&h, "/a").await.err(),
            s.expand_path("~").await.err(),
            s.home_directory("u").await.err(),
            s.copy_data(&h, 0, 1, &h, 0, "/a").await.err(),
        ];
        for (i, e) in unsupported.into_iter().enumerate() {
            let e = e.unwrap_or_else(|| panic!("operation {i} was sent"));
            assert_eq!(e.kind(), ErrorKind::Unsupported, "operation {i}: {e}");
        }
        s.stat("/x").await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn out_of_order_replies_and_limits() {
        let (tx, rx, srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[ext::LIMITS, ext::POSIX_RENAME]).await;
            // limits@openssh.com
            let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            assert_eq!(r, Request::Extended(ExtRequest::Limits));
            let l = Limits {
                max_packet_len: 256 * 1024,
                max_read_len: 261_120,
                max_write_len: 261_120,
                max_open_handles: 64,
            };
            stx.send(Reply::ExtendedReply(l.encode()).encode(id))
                .unwrap();
            // Three STATs answered in reverse order, in one chunk.
            let mut ids = Vec::new();
            for _ in 0..3 {
                let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
                assert!(matches!(r, Request::Stat { .. }));
                ids.push(id);
            }
            let mut wire = BytesMut::new();
            for (n, id) in ids.iter().enumerate().rev() {
                wire.extend_from_slice(
                    &Reply::Attrs(FileAttributes::with_size(n as u64)).encode(*id),
                );
            }
            stx.send(wire.freeze()).unwrap();
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        assert!(s.extensions().posix_rename && s.extensions().limits);
        assert!(!s.extensions().copy_data);
        assert_eq!(s.read_chunk(), 261_120);
        assert_eq!(s.write_chunk(), 256 * 1024 - 1024);
        let (a, b, c) = tokio::join!(s.stat("a"), s.stat("b"), s.stat("c"));
        assert_eq!(a.unwrap().size, Some(0));
        assert_eq!(b.unwrap().size, Some(1));
        assert_eq!(c.unwrap().size, Some(2));
        assert_eq!(s.in_flight(), 0);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn small_requests_are_coalesced_and_errors_mapped() {
        let (tx, rx, srx, stx) = pair();
        let (chunks_tx, mut chunks_rx) = mpsc::unbounded_channel::<usize>();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[]).await;
            // Count raw chunks: the 50 STATs queued at once should arrive in
            // far fewer channel messages.
            let mut n = 0;
            let mut ids = Vec::new();
            while ids.len() < 50 {
                if rr.buf.len() < 4 || {
                    let l = u32::from_be_bytes([rr.buf[0], rr.buf[1], rr.buf[2], rr.buf[3]]);
                    rr.buf.len() < 4 + l as usize
                } {
                    let c = rr.rx.recv().await.unwrap();
                    n += 1;
                    rr.buf.extend_from_slice(&c);
                    continue;
                }
                let (id, _) = Request::decode(rr.next().await.unwrap()).unwrap();
                ids.push(id);
            }
            chunks_tx.send(n).unwrap();
            for id in ids {
                stx.send(Reply::Status(Status::new(status::NO_SUCH_FILE)).encode(id))
                    .unwrap();
            }
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        assert_eq!(s.read_chunk(), FALLBACK_IO_SIZE);
        let calls: Vec<_> = (0..50)
            .map(|i| {
                s.start_call(&Request::Stat {
                    path: bytes_of(&format!("/p{i}")),
                })
                .unwrap()
            })
            .collect();
        for c in calls {
            let e = attrs_reply(c.await.unwrap(), "stat", "/p").unwrap_err();
            assert_eq!(e.kind(), ErrorKind::NotFound);
        }
        let chunks = chunks_rx.recv().await.unwrap();
        assert!(
            chunks < 50,
            "50 small requests took {chunks} channel messages"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn closed_channel_fails_pending_and_later_requests() {
        let (tx, rx, srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[]).await;
            let _ = rr.next().await.unwrap();
            drop(stx); // channel closes with the request outstanding
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let e = s.stat("/x").await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
        assert!(s.is_closed());
        let e = s.stat("/y").await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn abandoned_open_closes_the_late_handle() {
        let (tx, rx, srx, stx) = pair();
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<Request>();
        let (go_tx, go_rx) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[]).await;
            let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            assert!(matches!(r, Request::Open { .. }));
            go_rx.await.unwrap(); // wait until the client gave up
            stx.send(Reply::Handle(Bytes::from_static(b"H1")).encode(id))
                .unwrap();
            let (_, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            seen_tx.send(r).unwrap();
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let open = s.open("/f", proto::open_flags::READ, FileAttributes::default());
        let r = tokio::time::timeout(Duration::from_millis(50), open).await;
        assert!(r.is_err(), "open should still be pending");
        go_tx.send(()).unwrap();
        let close = seen_rx.recv().await.unwrap();
        assert_eq!(
            close,
            Request::Close {
                handle: Bytes::from_static(b"H1")
            }
        );
        server.await.unwrap();
    }

    /// An OPEN whose HANDLE reply was already delivered to the pending call,
    /// but which is dropped before anyone polled it (a cancelled future),
    /// must still close the server handle.
    #[tokio::test]
    async fn dropped_unpolled_open_with_delivered_handle_is_closed() {
        let (tx, rx, srx, stx) = pair();
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<Request>();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[]).await;
            let (id, r) = Request::decode(rr.next().await.unwrap()).unwrap();
            assert!(matches!(r, Request::Open { .. }));
            stx.send(Reply::Handle(Bytes::from_static(b"H2")).encode(id))
                .unwrap();
            if let Some(p) = rr.next().await {
                let (_, r) = Request::decode(p).unwrap();
                seen_tx.send(r).unwrap();
            }
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let call = s
            .start_call(&Request::Open {
                path: bytes_of("/f"),
                pflags: proto::open_flags::READ,
                attrs: FileAttributes::default(),
            })
            .unwrap();
        // Wait until the reader delivered the reply into the call's slot.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while s.in_flight() > 0 {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(call);
        let close = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv())
            .await
            .expect("the handle of the dropped OPEN was never closed")
            .unwrap();
        assert_eq!(
            close,
            Request::Close {
                handle: Bytes::from_static(b"H2")
            }
        );
        drop(s);
        server.abort();
    }

    #[tokio::test]
    async fn request_timeout_and_old_version() {
        let (tx, rx, srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx, &stx, &[]).await;
            let _ = rr.next().await; // never answered
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let opts = SessionOptions {
            request_timeout: Some(Duration::from_millis(30)),
            ..Default::default()
        };
        let s = Session::start(tx, rx, opts, "t".into(), None)
            .await
            .unwrap();
        let e = s.stat("/slow").await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout);
        assert_eq!(
            s.in_flight(),
            0,
            "a timed-out request must not leak its slot"
        );
        server.abort();

        let (tx, rx, mut srx, stx) = pair();
        tokio::spawn(async move {
            let _ = srx.recv().await;
            let v = Version {
                version: 2,
                extensions: vec![],
            };
            stx.send(v.encode()).unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        let e = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }

    #[tokio::test]
    async fn silent_server_handshake_times_out() {
        // VERSION never comes.
        let (tx, rx, srx, stx) = pair();
        let opts = SessionOptions {
            handshake_timeout: Some(Duration::from_millis(50)),
            ..Default::default()
        };
        let e = Session::start(tx, rx, opts, "t".into(), None)
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        // VERSION offers limits@, but the LIMITS query is never answered.
        let (tx, rx, srx2, stx2) = pair();
        let server = tokio::spawn(async move {
            let mut rr = handshake(srx2, &stx2, &[ext::LIMITS]).await;
            let _ = rr.next().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let e = Session::start(tx, rx, opts, "t".into(), None)
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        server.abort();
        drop((srx, stx));
    }

    fn str_field(out: &mut Vec<u8>, value: &[u8]) {
        out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(value);
    }

    /// `length, type, id, body` as the server sends it.
    fn reply_packet(ty: u8, id: &[u8], body: &[u8]) -> Bytes {
        let mut out = ((body.len() + 5) as u32).to_be_bytes().to_vec();
        out.push(ty);
        out.extend_from_slice(id);
        out.extend_from_slice(body);
        out.into()
    }

    fn u64s(values: &[u64]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    // spec: OPENSSH-PROTOCOL:4.2:1 OPENSSH-PROTOCOL:4.2:2 OPENSSH-PROTOCOL:4.2:3 OPENSSH-PROTOCOL:4.3:1 OPENSSH-PROTOCOL:4.3:2 OPENSSH-PROTOCOL:4.4:1 OPENSSH-PROTOCOL:4.4:4 OPENSSH-PROTOCOL:4.4:5 OPENSSH-PROTOCOL:4.4:6 OPENSSH-PROTOCOL:4.4:7 OPENSSH-PROTOCOL:4.4:8 OPENSSH-PROTOCOL:4.4:9 OPENSSH-PROTOCOL:4.4:10 OPENSSH-PROTOCOL:4.4:11 OPENSSH-PROTOCOL:4.4:12 OPENSSH-PROTOCOL:4.4:13 OPENSSH-PROTOCOL:4.4:14 OPENSSH-PROTOCOL:4.4:15 OPENSSH-PROTOCOL:4.4:16 OPENSSH-PROTOCOL:4.4:17 OPENSSH-PROTOCOL:4.5:1 OPENSSH-PROTOCOL:4.5:2 OPENSSH-PROTOCOL:4.6:1 OPENSSH-PROTOCOL:4.6:2 OPENSSH-PROTOCOL:4.8:2 OPENSSH-PROTOCOL:4.8:3 OPENSSH-PROTOCOL:4.8:4 OPENSSH-PROTOCOL:4.8:5 OPENSSH-PROTOCOL:4.8:6 OPENSSH-PROTOCOL:4.8:7 OPENSSH-PROTOCOL:4.9:1 OPENSSH-PROTOCOL:4.9:2 OPENSSH-PROTOCOL:4.9:3 OPENSSH-PROTOCOL:4.10:1 OPENSSH-PROTOCOL:4.10:2 OPENSSH-PROTOCOL:4.10:3 OPENSSH-PROTOCOL:4.10:4 OPENSSH-PROTOCOL:4.10:5 OPENSSH-PROTOCOL:4.10:6 OPENSSH-PROTOCOL:4.10:7 OPENSSH-PROTOCOL:4.11:2 OPENSSH-PROTOCOL:4.8:15
    // OpenSSH PROTOCOL, 4.2 to 4.11: every extended request we send and
    // every reply we read, byte by byte as the text lists them. The server
    // here builds and checks the bytes itself, so that a field in the wrong
    // place cannot pass by being wrong the same way on both sides.
    #[tokio::test]
    async fn extension_messages_are_the_bytes_of_the_text() {
        const EXTENDED: u8 = 200;
        const STATUS: u8 = 101;
        const NAME: u8 = 104;
        const EXTENDED_REPLY: u8 = 201;
        let (tx, rx, srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut rr = ReqReader {
                rx: srx,
                buf: BytesMut::new(),
            };
            // SSH_FXP_INIT, uint32 3.
            assert_eq!(&rr.next().await.unwrap()[..], &[1, 0, 0, 0, 3]);
            // SSH_FXP_VERSION, uint32 3, then name and version pairs.
            let mut body = vec![2, 0, 0, 0, 3];
            for (name, version) in [
                ("posix-rename@openssh.com", "1"),
                ("statvfs@openssh.com", "2"),
                ("hardlink@openssh.com", "1"),
                ("fsync@openssh.com", "1"),
                ("limits@openssh.com", "1"),
                ("expand-path@openssh.com", "1"),
                ("copy-data", "1"),
                ("home-directory", "1"),
            ] {
                str_field(&mut body, name.as_bytes());
                str_field(&mut body, version.as_bytes());
            }
            let mut hello = (body.len() as u32).to_be_bytes().to_vec();
            hello.extend_from_slice(&body);
            stx.send(hello.into()).unwrap();

            // One request: the fields after the id must be `expected`.
            let mut expect = async |name: &str, fields: Vec<u8>| -> [u8; 4] {
                let got = rr.next().await.unwrap();
                assert_eq!(got[0], EXTENDED, "{name}");
                let mut expected = Vec::new();
                str_field(&mut expected, name.as_bytes());
                expected.extend(fields);
                assert_eq!(&got[5..], expected, "{name}");
                got[1..5].try_into().unwrap()
            };
            let strings = |values: &[&str]| {
                let mut out = Vec::new();
                for v in values {
                    str_field(&mut out, v.as_bytes());
                }
                out
            };
            // STATUS: code, message, language.
            let ok = [0u8; 12];

            let id = expect("limits@openssh.com", Vec::new()).await;
            let body = u64s(&[200_000, 150_000, 100_000, 7]);
            stx.send(reply_packet(EXTENDED_REPLY, &id, &body)).unwrap();

            let id = expect("posix-rename@openssh.com", strings(&["/old", "/new"])).await;
            stx.send(reply_packet(STATUS, &id, &ok)).unwrap();

            let id = expect("statvfs@openssh.com", strings(&["/vol"])).await;
            let body = u64s(&[11, 12, 13, 14, 15, 16, 17, 18, 19, 0x1 | 0x2, 20]);
            stx.send(reply_packet(EXTENDED_REPLY, &id, &body)).unwrap();

            let id = expect("hardlink@openssh.com", strings(&["/a", "/b"])).await;
            stx.send(reply_packet(STATUS, &id, &ok)).unwrap();

            let id = expect("fsync@openssh.com", strings(&["H1"])).await;
            stx.send(reply_packet(STATUS, &id, &ok)).unwrap();

            let mut fields = strings(&["R"]);
            fields.extend(u64s(&[21, 22]));
            str_field(&mut fields, b"W");
            fields.extend(u64s(&[23]));
            let id = expect("copy-data", fields).await;
            stx.send(reply_packet(STATUS, &id, &ok)).unwrap();

            // SSH_FXP_NAME with one entry: filename, longname, no attributes.
            let mut name = 1u32.to_be_bytes().to_vec();
            str_field(&mut name, b"/home/x");
            str_field(&mut name, b"/home/x");
            name.extend_from_slice(&[0; 4]);
            for path in ["~", "~/d", "~user/d"] {
                let id = expect("expand-path@openssh.com", strings(&[path])).await;
                stx.send(reply_packet(NAME, &id, &name)).unwrap();
            }
            let id = expect("home-directory", strings(&["user"])).await;
            stx.send(reply_packet(NAME, &id, &name)).unwrap();
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        assert_eq!(s.version().version, 3);
        assert_eq!(
            s.limits(),
            Some(Limits {
                max_packet_len: 200_000,
                max_read_len: 150_000,
                max_write_len: 100_000,
                max_open_handles: 7,
            })
        );
        s.rename("/old", "/new").await.unwrap();
        let v = s.statvfs("/vol").await.unwrap();
        assert_eq!(
            [
                v.bsize, v.frsize, v.blocks, v.bfree, v.bavail, v.files, v.ffree, v.favail, v.fsid,
                v.flag, v.namemax
            ],
            [11, 12, 13, 14, 15, 16, 17, 18, 19, 3, 20]
        );
        s.hardlink("/a", "/b").await.unwrap();
        let (h, r, w) = (
            Bytes::from_static(b"H1"),
            Bytes::from_static(b"R"),
            Bytes::from_static(b"W"),
        );
        s.fsync(&h, "/a").await.unwrap();
        s.copy_data(&r, 21, 22, &w, 23, "/a").await.unwrap();
        for path in ["~", "~/d", "~user/d"] {
            assert_eq!(s.expand_path(path).await.unwrap(), "/home/x");
        }
        assert_eq!(s.home_directory("user").await.unwrap(), "/home/x");
        server.await.unwrap();
    }

    // spec: OPENSSH-PROTOCOL:4.3:2 OPENSSH-PROTOCOL:4.4:3 OPENSSH-PROTOCOL:4.5:2 OPENSSH-PROTOCOL:4.6:2 OPENSSH-PROTOCOL:4.10:7
    // OpenSSH PROTOCOL, 4.3 to 4.10: these requests are answered with
    // SSH_FXP_STATUS (statvfs: on failure). A status that is not OK is the
    // operation's error, for each of them.
    #[tokio::test]
    async fn a_failure_status_is_the_error_of_each_extended_request() {
        const PERMISSION_DENIED: u32 = 3;
        let (tx, rx, srx, stx) = pair();
        tokio::spawn(async move {
            let mut rr = ReqReader {
                rx: srx,
                buf: BytesMut::new(),
            };
            rr.next().await.unwrap();
            let mut body = vec![2, 0, 0, 0, 3];
            for (name, version) in [
                ("posix-rename@openssh.com", "1"),
                ("statvfs@openssh.com", "2"),
                ("hardlink@openssh.com", "1"),
                ("fsync@openssh.com", "1"),
                ("copy-data", "1"),
            ] {
                str_field(&mut body, name.as_bytes());
                str_field(&mut body, version.as_bytes());
            }
            let mut hello = (body.len() as u32).to_be_bytes().to_vec();
            hello.extend_from_slice(&body);
            stx.send(hello.into()).unwrap();
            while let Some(got) = rr.next().await {
                let mut status = PERMISSION_DENIED.to_be_bytes().to_vec();
                str_field(&mut status, b"no");
                str_field(&mut status, b"");
                stx.send(reply_packet(101, &got[1..5], &status)).unwrap();
            }
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let h = Bytes::from_static(b"H");
        let errors = [
            s.rename("/a", "/b").await.unwrap_err(),
            s.statvfs("/a").await.map(|_| ()).unwrap_err(),
            s.hardlink("/a", "/b").await.unwrap_err(),
            s.fsync(&h, "/a").await.unwrap_err(),
            s.copy_data(&h, 0, 1, &h, 0, "/a").await.unwrap_err(),
        ];
        for e in errors {
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        }
    }

    // spec: OPENSSH-PROTOCOL:4.8:1 OPENSSH-PROTOCOL:4.8:8 OPENSSH-PROTOCOL:4.8:10 OPENSSH-PROTOCOL:4.8:13
    // OpenSSH PROTOCOL, 4.8: "Clients should not attempt to exceed these
    // limits as the server might sever the connection immediately." Also a
    // limit smaller than any size we would choose ourselves.
    #[test]
    fn small_server_limits_are_not_exceeded() {
        let none = SessionOptions::default();
        for (read, write) in [(1u64, 1u64), (100, 200), (1000, 1023)] {
            let l = Limits {
                max_packet_len: 0,
                max_read_len: read,
                max_write_len: write,
                max_open_handles: 0,
            };
            let (r, w) = io_sizes(Some(&l), &none);
            assert_eq!((r as u64, w as u64), (read, write));
        }
        // A WRITE packet of the chosen size, with room for its header and a
        // handle, stays within max-packet-length.
        for packet in [600u64, 1024, 1500, 2048, 4096, 34_000] {
            let l = Limits {
                max_packet_len: packet,
                max_read_len: 0,
                max_write_len: 0,
                max_open_handles: 0,
            };
            let (_, w) = io_sizes(Some(&l), &none);
            assert!(w as u64 + 25 + 256 <= packet, "{w} in {packet}");
        }
    }

    // spec: OPENSSH-PROTOCOL:4.8:18 OPENSSH-PROTOCOL:4.8:19
    // OpenSSH PROTOCOL, 4.8: a limit of 0 is "no specific limit"; we then take
    // 32 KiB, not more.
    #[test]
    fn io_size_rules() {
        let o = SessionOptions::default();
        assert_eq!(io_sizes(None, &o), (FALLBACK_IO_SIZE, FALLBACK_IO_SIZE));
        let l = Limits {
            max_packet_len: 0,
            max_read_len: 0,
            max_write_len: 100_000,
            max_open_handles: 0,
        };
        assert_eq!(io_sizes(Some(&l), &o), (FALLBACK_IO_SIZE, 100_000));
        let o = SessionOptions {
            read_chunk: Some(8192),
            write_chunk: Some(1 << 30),
            ..Default::default()
        };
        assert_eq!(io_sizes(Some(&l), &o), (8192, 100_000));
    }
}
