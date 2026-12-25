//! `SimNet`: an in-memory network on the world's runtime (docs/DST_PLAN.md
//! section 4.1, "Network").
//!
//! Named hosts listen on ports; `connect` returns a TCP-like stream made of
//! two in-memory byte pipes with bounded buffers (flow control), per-write
//! latency drawn from the world's latency stream (delivered in order, after
//! `tokio::time::sleep` on the paused clock), and half-close. Every stream
//! can be wrapped in a [`FaultStream`]: short reads and writes, delays,
//! stalls, a reset at byte N, a truncation (EOF) at byte N, and bytes
//! accepted but never delivered (black hole), all drawn from the fault
//! stream.
//!
//! [`Dialer`] is the connect seam hook-up: the shape of the connector a
//! backend's connector seam will call (`dial(host, port)`), implemented by
//! [`SimNet`] for simulation.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;
use tokio::time::{Instant, Sleep};

use crate::rng::SimRng;
use crate::trace::{Tag, Trace};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Link parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkConfig {
    /// Minimum one-way latency per write.
    pub latency_min: Duration,
    /// Maximum one-way latency per write.
    pub latency_max: Duration,
    /// Bytes a pipe buffers before writers wait (flow control).
    pub buffer: usize,
}

impl Default for LinkConfig {
    fn default() -> Self {
        LinkConfig {
            latency_min: Duration::from_micros(50),
            latency_max: Duration::from_millis(2),
            buffer: 64 << 10,
        }
    }
}

#[derive(Debug, Default)]
struct PipeState {
    segs: VecDeque<(Instant, Bytes)>,
    buffered: usize,
    write_closed: bool,
    reset: bool,
    last_deliver: Option<Instant>,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

/// One direction of a stream.
#[derive(Debug, Default)]
struct Pipe {
    state: Mutex<PipeState>,
}

impl Pipe {
    fn reset(&self) {
        let mut s = lock(&self.state);
        s.reset = true;
        if let Some(w) = s.reader.take() {
            w.wake();
        }
        if let Some(w) = s.writer.take() {
            w.wake();
        }
    }
}

struct NetInner {
    listeners: BTreeMap<(String, u16), mpsc::UnboundedSender<SimStream>>,
    next_conn: u64,
}

/// The simulated network of one world.
#[derive(Clone)]
pub struct SimNet {
    inner: Arc<Mutex<NetInner>>,
    latency: Arc<SimRng>,
    trace: Trace,
    link: LinkConfig,
}

impl std::fmt::Debug for SimNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimNet").field("link", &self.link).finish()
    }
}

impl SimNet {
    /// A network whose latencies come from `latency`.
    pub fn new(latency: Arc<SimRng>, trace: Trace, link: LinkConfig) -> Self {
        SimNet {
            inner: Arc::new(Mutex::new(NetInner {
                listeners: BTreeMap::new(),
                next_conn: 1,
            })),
            latency,
            trace,
            link,
        }
    }

    /// Listen on `host:port`.
    pub fn bind(&self, host: &str, port: u16) -> io::Result<SimListener> {
        let mut g = lock(&self.inner);
        let key = (host.to_owned(), port);
        if g.listeners.contains_key(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{host}:{port} already bound"),
            ));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        g.listeners.insert(key, tx);
        self.trace
            .record_fmt(Tag::Net, format_args!("listen {host}:{port}"));
        Ok(SimListener { rx })
    }

    /// Stop listening on `host:port` (pending connections are refused).
    pub fn unbind(&self, host: &str, port: u16) {
        lock(&self.inner).listeners.remove(&(host.to_owned(), port));
    }

    fn latency(&self) -> Duration {
        let lo = self.link.latency_min.as_nanos() as u64;
        let hi = self.link.latency_max.as_nanos() as u64;
        Duration::from_nanos(self.latency.range(lo, hi.max(lo)))
    }

    /// Connect to `host:port`: `ConnectionRefused` when nothing listens.
    /// Takes one round trip of virtual time.
    pub async fn connect(&self, host: &str, port: u16) -> io::Result<SimStream> {
        let rtt = self.latency() + self.latency();
        tokio::time::sleep(rtt).await;
        let (tx, id) = {
            let mut g = lock(&self.inner);
            let id = g.next_conn;
            g.next_conn += 1;
            (g.listeners.get(&(host.to_owned(), port)).cloned(), id)
        };
        let Some(tx) = tx else {
            self.trace
                .record_fmt(Tag::Net, format_args!("connect {host}:{port} refused"));
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("{host}:{port}: connection refused"),
            ));
        };
        let a = Arc::new(Pipe::default());
        let b = Arc::new(Pipe::default());
        let client = SimStream::new(id, b.clone(), a.clone(), self.clone());
        let server = SimStream::new(id, a, b, self.clone());
        if tx.send(server).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("{host}:{port}: listener gone"),
            ));
        }
        self.trace
            .record_fmt(Tag::Net, format_args!("connect {host}:{port} conn {id}"));
        Ok(client)
    }
}

/// A listening socket.
#[derive(Debug)]
pub struct SimListener {
    rx: mpsc::UnboundedReceiver<SimStream>,
}

impl SimListener {
    /// The next connection (`None` once unbound and drained).
    pub async fn accept(&mut self) -> Option<SimStream> {
        self.rx.recv().await
    }
}

/// One end of a simulated connection.
pub struct SimStream {
    id: u64,
    rx: Arc<Pipe>,
    tx: Arc<Pipe>,
    net: SimNet,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl std::fmt::Debug for SimStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimStream").field("id", &self.id).finish()
    }
}

impl SimStream {
    fn new(id: u64, rx: Arc<Pipe>, tx: Arc<Pipe>, net: SimNet) -> Self {
        SimStream {
            id,
            rx,
            tx,
            net,
            sleep: None,
        }
    }

    /// The connection id (per world).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Abort the connection in both directions (the peer sees a reset).
    pub fn reset(&self) {
        self.rx.reset();
        self.tx.reset();
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        // Closing a socket: the peer reads EOF after what was sent; writes
        // to us fail.
        let mut s = lock(&self.tx.state);
        s.write_closed = true;
        if let Some(w) = s.reader.take() {
            w.wake();
        }
        drop(s);
        self.rx.reset();
    }
}

fn reset_err() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionReset, "connection reset")
}

impl AsyncRead for SimStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            let mut s = lock(&this.rx.state);
            if s.reset {
                return Poll::Ready(Err(reset_err()));
            }
            let now = Instant::now();
            match s.segs.front().map(|(t, _)| *t) {
                Some(at) if at <= now => {
                    this.sleep = None;
                    let (_, seg) = s.segs.front_mut().expect("checked");
                    let n = seg.len().min(buf.remaining());
                    buf.put_slice(&seg[..n]);
                    if n == seg.len() {
                        s.segs.pop_front();
                    } else {
                        *seg = seg.slice(n..);
                    }
                    s.buffered -= n;
                    if let Some(w) = s.writer.take() {
                        w.wake();
                    }
                    return Poll::Ready(Ok(()));
                }
                Some(at) => {
                    drop(s);
                    let sleep = this
                        .sleep
                        .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(at)));
                    if sleep.deadline() != at {
                        sleep.as_mut().reset(at);
                    }
                    match sleep.as_mut().poll(cx) {
                        Poll::Ready(()) => continue,
                        Poll::Pending => return Poll::Pending,
                    }
                }
                None if s.write_closed => return Poll::Ready(Ok(())),
                None => {
                    s.reader = Some(cx.waker().clone());
                    return Poll::Pending;
                }
            }
        }
    }
}

impl AsyncWrite for SimStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let latency = self.net.latency();
        let mut s = lock(&self.tx.state);
        if s.reset || s.write_closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write on a closed or reset connection",
            )));
        }
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let room = self.net.link.buffer.saturating_sub(s.buffered);
        if room == 0 {
            s.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let n = room.min(data.len());
        // In-order delivery: never before the previous segment.
        let mut at = Instant::now() + latency;
        if let Some(last) = s.last_deliver {
            at = at.max(last);
        }
        s.last_deliver = Some(at);
        s.segs.push_back((at, Bytes::copy_from_slice(&data[..n])));
        s.buffered += n;
        if let Some(w) = s.reader.take() {
            w.wake();
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut s = lock(&self.tx.state);
        s.write_closed = true;
        if let Some(w) = s.reader.take() {
            w.wake();
        }
        Poll::Ready(Ok(()))
    }
}

/// Byte-level faults of one stream, drawn per connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaultPlan {
    /// Maximum bytes per read call (short reads); `None`: unlimited.
    pub read_chunk: Option<usize>,
    /// Maximum bytes per write call (short writes); `None`: unlimited.
    pub write_chunk: Option<usize>,
    /// Probability (per mille) that an I/O call is delayed first.
    pub delay_permille: u32,
    /// Maximum delay.
    pub delay_max: Duration,
    /// Reset the connection once this many bytes were read.
    pub reset_read_at: Option<u64>,
    /// Reset the connection once this many bytes were written.
    pub reset_write_at: Option<u64>,
    /// Report EOF once this many bytes were read (truncation).
    pub eof_read_at: Option<u64>,
    /// Never complete a read once this many bytes were read (stall).
    pub stall_read_at: Option<u64>,
    /// Accept but discard everything written after this many bytes.
    pub blackhole_write_at: Option<u64>,
}

impl FaultPlan {
    /// No faults.
    pub const NONE: FaultPlan = FaultPlan {
        read_chunk: None,
        write_chunk: None,
        delay_permille: 0,
        delay_max: Duration::ZERO,
        reset_read_at: None,
        reset_write_at: None,
        eof_read_at: None,
        stall_read_at: None,
        blackhole_write_at: None,
    };

    /// Draw a plan; `intensity` 0.0 gives [`FaultPlan::NONE`], 1.0 makes
    /// every fault likely. Byte positions fall within `0..=span`.
    pub fn random(r: &SimRng, intensity: f64, span: u64) -> FaultPlan {
        if intensity <= 0.0 {
            return FaultPlan::NONE;
        }
        let at = |p: f64| r.chance(p * intensity).then(|| r.range(0, span));
        FaultPlan {
            read_chunk: r.chance(0.5 * intensity).then(|| r.range(1, 16) as usize),
            write_chunk: r.chance(0.5 * intensity).then(|| r.range(1, 16) as usize),
            delay_permille: if r.chance(0.5 * intensity) {
                r.range(1, 500) as u32
            } else {
                0
            },
            delay_max: Duration::from_millis(r.range(1, 50)),
            reset_read_at: at(0.15),
            reset_write_at: at(0.15),
            eof_read_at: at(0.15),
            stall_read_at: at(0.1),
            blackhole_write_at: at(0.1),
        }
    }

    /// Whether the plan can lose, cut or hang data (else it only splits
    /// and delays).
    pub fn is_lossy(&self) -> bool {
        self.reset_read_at.is_some()
            || self.reset_write_at.is_some()
            || self.eof_read_at.is_some()
            || self.stall_read_at.is_some()
            || self.blackhole_write_at.is_some()
    }
}

/// A stream adapter injecting the faults of a [`FaultPlan`].
pub struct FaultStream<S> {
    inner: S,
    plan: FaultPlan,
    rng: Arc<SimRng>,
    trace: Trace,
    id: u64,
    read: u64,
    written: u64,
    // One pending delay per direction: the two halves of a split stream
    // are polled by different tasks, and a shared timer would keep only
    // the last task's waker (a lost wake-up).
    delay: [Option<Pin<Box<Sleep>>>; 2],
}

impl<S> std::fmt::Debug for FaultStream<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaultStream")
            .field("id", &self.id)
            .field("plan", &self.plan)
            .finish()
    }
}

impl<S> FaultStream<S> {
    /// Wrap `inner` (`id` names the stream in the trace).
    pub fn new(inner: S, plan: FaultPlan, rng: Arc<SimRng>, trace: Trace, id: u64) -> Self {
        if plan != FaultPlan::NONE {
            trace.record_fmt(Tag::Fault, format_args!("stream {id} plan {plan:?}"));
        }
        FaultStream {
            inner,
            plan,
            rng,
            trace,
            id,
            read: 0,
            written: 0,
            delay: [None, None],
        }
    }

    /// The same stream under `plan` instead; for a plan changed before the
    /// first octet.
    pub fn with_plan(mut self, plan: FaultPlan, id: u64) -> Self {
        if plan != self.plan {
            self.trace
                .record_fmt(Tag::Fault, format_args!("stream {id} plan now {plan:?}"));
        }
        self.plan = plan;
        self
    }

    /// Bytes delivered to the reader so far.
    pub fn bytes_read(&self) -> u64 {
        self.read
    }

    /// Bytes accepted from the writer so far.
    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// The fault plan.
    pub fn plan(&self) -> &FaultPlan {
        &self.plan
    }

    /// The wrapped stream.
    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    /// Poll a pending injected delay; `Ready` once none is pending.
    fn poll_delay(&mut self, dir: usize, cx: &mut Context<'_>) -> Poll<()> {
        if self.delay[dir].is_none()
            && self.plan.delay_permille > 0
            && self.rng.below(1000) < u64::from(self.plan.delay_permille)
        {
            let max = self.plan.delay_max.as_nanos().max(1) as u64;
            let d = Duration::from_nanos(self.rng.range(1, max));
            self.trace
                .record(Tag::Fault, &[self.id, d.as_nanos() as u64], || {
                    format!("stream {} delay {d:?}", self.id)
                });
            self.delay[dir] = Some(Box::pin(tokio::time::sleep(d)));
        }
        if let Some(s) = self.delay[dir].as_mut() {
            if s.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.delay[dir] = None;
        }
        Poll::Ready(())
    }

    fn note(&self, what: &str, at: u64) {
        self.trace.record_fmt(
            Tag::Fault,
            format_args!("stream {} {what} at {at}", self.id),
        );
    }
}

const READ: usize = 0;
const WRITE: usize = 1;

fn limit(at: Option<u64>, done: u64) -> Option<u64> {
    at.map(|a| a.saturating_sub(done))
}

impl<S: AsyncRead + Unpin> AsyncRead for FaultStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if limit(this.plan.reset_read_at, this.read) == Some(0) {
            this.note("reset (read)", this.read);
            return Poll::Ready(Err(reset_err()));
        }
        if limit(this.plan.eof_read_at, this.read) == Some(0) {
            return Poll::Ready(Ok(()));
        }
        if limit(this.plan.stall_read_at, this.read) == Some(0) {
            // A peer that stops sending without closing: no wake-up ever.
            return Poll::Pending;
        }
        if this.poll_delay(READ, cx).is_pending() {
            return Poll::Pending;
        }
        let mut cap = buf.remaining();
        if let Some(c) = this.plan.read_chunk {
            cap = cap.min(c);
        }
        for l in [
            limit(this.plan.reset_read_at, this.read),
            limit(this.plan.eof_read_at, this.read),
            limit(this.plan.stall_read_at, this.read),
        ]
        .into_iter()
        .flatten()
        {
            cap = cap.min(l as usize);
        }
        let mut tmp = vec![0u8; cap];
        let mut rb = ReadBuf::new(&mut tmp);
        match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
            Poll::Ready(Ok(())) => {
                let n = rb.filled().len();
                buf.put_slice(rb.filled());
                this.read += n as u64;
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FaultStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if limit(this.plan.reset_write_at, this.written) == Some(0) {
            this.note("reset (write)", this.written);
            return Poll::Ready(Err(reset_err()));
        }
        if this.poll_delay(WRITE, cx).is_pending() {
            return Poll::Pending;
        }
        let mut cap = data.len();
        if let Some(c) = this.plan.write_chunk {
            cap = cap.min(c);
        }
        if let Some(l) = limit(this.plan.reset_write_at, this.written) {
            cap = cap.min(l as usize);
        }
        if limit(this.plan.blackhole_write_at, this.written) == Some(0) {
            // Accepted, never delivered.
            this.written += cap as u64;
            return Poll::Ready(Ok(cap));
        }
        if let Some(l) = limit(this.plan.blackhole_write_at, this.written) {
            cap = cap.min(l as usize);
        }
        match Pin::new(&mut this.inner).poll_write(cx, &data[..cap]) {
            Poll::Ready(Ok(n)) => {
                this.written += n as u64;
                Poll::Ready(Ok(n))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A connected, faultable byte stream.
pub type DialedStream = FaultStream<SimStream>;

/// The connect seam hook-up: what a backend's connector seam calls to open
/// a connection. Production connectors dial TCP; [`SimNet`] dials its
/// in-memory hosts and wraps the stream in a [`FaultStream`] with a plan
/// drawn from the world's fault stream.
pub trait Dialer: Send + Sync {
    /// The stream type.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    /// Connect to `host:port`.
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<Self::Stream>>;
}

/// A [`SimNet`] dialer with a per-connection fault plan.
#[derive(Debug, Clone)]
pub struct SimDialer {
    /// The network.
    pub net: SimNet,
    /// Where fault plans are drawn from.
    pub faults: Arc<SimRng>,
    /// Fault intensity (0.0: none).
    pub intensity: f64,
    /// Byte positions of faults fall within `0..=span`.
    pub span: u64,
}

impl Dialer for SimDialer {
    type Stream = DialedStream;

    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<DialedStream>> {
        Box::pin(async move {
            let s = self.net.connect(host, port).await?;
            let plan = FaultPlan::random(&self.faults, self.intensity, self.span);
            let id = s.id();
            Ok(FaultStream::new(
                s,
                plan,
                self.faults.clone(),
                self.net.trace.clone(),
                id,
            ))
        })
    }
}
