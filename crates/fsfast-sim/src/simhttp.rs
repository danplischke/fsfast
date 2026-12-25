//! The adapter between fsfast's own HTTP client and [`SimNet`]
//! (docs/phases/http-client-plan.md, 7.13), and what a world sees of each
//! connection.
//!
//! [`SimResolve`] and [`SimDial`] implement the client's `Resolve` and `Dial`
//! seams, so that the shipped resolver hook, address fallback, pool and
//! drivers run in the world. Every dialed stream is wrapped in an observer
//! that follows the octets the client writes and reads, and reports a request
//! that is started on a connection whose state the client cannot know: after a
//! failed read or write, before the previous HTTP/1.1 response was read to
//! its end, inside the content of an earlier request, or (HTTP/2) after our
//! `GOAWAY`, on a stream we reset, or out of order.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use fsfast_http_transport::sim::{Dial, Resolve, Stream};
use futures::FutureExt;
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

use crate::net::{DialedStream, Dialer, FaultPlan, FaultStream, SimDialer, SimNet};
use crate::rng::{FNV_OFFSET, SimRng, fnv1a};
use crate::trace::{Tag, Trace};
use crate::world::Sim;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What an address does when it is dialed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressMode {
    /// Connects to the listener of its host.
    Up,
    /// Never answers.
    Hang,
    /// Refuses at once.
    Refuse,
}

/// The names and addresses of a world.
#[derive(Debug, Default)]
pub struct Hosts {
    names: BTreeMap<String, Vec<IpAddr>>,
    addrs: BTreeMap<IpAddr, (String, AddressMode)>,
    next: u8,
}

impl Hosts {
    /// Give `name` one more address, after those it has: IPv4 from
    /// 10.0.0.0/8, IPv6 from fd00::/8.
    pub fn add(&mut self, name: &str, v6: bool, mode: AddressMode) {
        self.next += 1;
        let ip: IpAddr = if v6 {
            std::net::Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, u16::from(self.next)).into()
        } else {
            std::net::Ipv4Addr::new(10, 0, 0, self.next).into()
        };
        self.names.entry(name.to_owned()).or_default().push(ip);
        self.addrs.insert(ip, (name.to_owned(), mode));
    }
}

/// [`Resolve`] over [`Hosts`].
#[derive(Debug, Clone)]
pub struct SimResolve(pub Arc<Hosts>);

impl Resolve for SimResolve {
    fn resolve(&self, host: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        let found = self.0.names.get(host).map(|ips| {
            ips.iter()
                .map(|ip| SocketAddr::new(*ip, 0))
                .collect::<Vec<_>>()
        });
        let host = host.to_owned();
        futures::future::ready(found.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("{host}: no such host"))
        }))
        .boxed()
    }
}

/// The direction of an HTTP/1.1 message stream being followed.
#[derive(Debug, Default, PartialEq, Eq)]
enum H1State {
    #[default]
    Head,
    Length(u64),
    ChunkSize,
    ChunkData(u64),
    Trailer,
}

/// Follows the framing of one direction of HTTP/1.1.
#[derive(Debug, Default)]
struct H1Framer {
    state: H1State,
    line: Vec<u8>,
    started: u64,
    done: u64,
}

impl H1Framer {
    fn between_messages(&self) -> bool {
        self.state == H1State::Head && self.line.is_empty()
    }

    /// Take `data`. `on_start` is told at the first octet of each message
    /// (with the number of messages before it); `on_bad` of octets that do
    /// not belong where they are.
    fn feed(&mut self, data: &[u8], request: bool, on_start: &mut dyn FnMut(u64), bad: &mut bool) {
        let mut at = 0;
        while at < data.len() {
            match self.state {
                H1State::Head => {
                    if self.line.is_empty() {
                        on_start(self.started);
                        self.started += 1;
                    }
                    self.line.push(data[at]);
                    at += 1;
                    if self.line.ends_with(b"\r\n\r\n") {
                        self.head(request);
                    }
                }
                H1State::Length(n) | H1State::ChunkData(n) => {
                    let take = (data.len() - at).min(usize::try_from(n).unwrap_or(usize::MAX));
                    let piece = &data[at..at + take];
                    at += take;
                    let left = n - take as u64;
                    // Contents are lower-case letters, so a head inside one
                    // is seen at its first octet.
                    let chunk = matches!(self.state, H1State::ChunkData(_));
                    // A chunk's data is followed by CR LF.
                    let content = if chunk {
                        let data_left = usize::try_from(n.saturating_sub(2)).unwrap_or(usize::MAX);
                        &piece[..piece.len().min(data_left)]
                    } else {
                        piece
                    };
                    *bad |= request && !content.iter().all(u8::is_ascii_lowercase);
                    if left > 0 {
                        self.state = if chunk {
                            H1State::ChunkData(left)
                        } else {
                            H1State::Length(left)
                        };
                    } else if chunk {
                        self.state = H1State::ChunkSize;
                    } else {
                        self.end();
                    }
                }
                H1State::ChunkSize | H1State::Trailer => {
                    self.line.push(data[at]);
                    at += 1;
                    if !self.line.ends_with(b"\r\n") {
                        continue;
                    }
                    let line = std::mem::take(&mut self.line);
                    let line = &line[..line.len() - 2];
                    if self.state == H1State::Trailer {
                        if line.is_empty() {
                            self.end();
                        }
                        continue;
                    }
                    let digits = line.split(|b| *b == b';').next().unwrap_or_default();
                    let size = std::str::from_utf8(digits)
                        .ok()
                        .and_then(|s| u64::from_str_radix(s.trim(), 16).ok());
                    match size {
                        Some(0) => self.state = H1State::Trailer,
                        Some(n) => self.state = H1State::ChunkData(n.saturating_add(2)),
                        None => *bad = true,
                    }
                }
            }
        }
    }

    fn end(&mut self) {
        self.state = H1State::Head;
        self.line.clear();
        self.done += 1;
    }

    fn head(&mut self, request: bool) {
        let text = String::from_utf8_lossy(&self.line).to_ascii_lowercase();
        let field = |name: &str| {
            text.split("\r\n")
                .filter_map(|l| l.split_once(':'))
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.trim().to_owned())
        };
        // Interim responses are not the response.
        if !request && text.starts_with("http/1.1 1") {
            self.line.clear();
            self.started -= 1;
            return;
        }
        self.line.clear();
        if field("transfer-encoding").is_some_and(|v| v.ends_with("chunked")) {
            self.state = H1State::ChunkSize;
            return;
        }
        match field("content-length").and_then(|v| v.parse::<u64>().ok()) {
            Some(n) if n > 0 => self.state = H1State::Length(n),
            _ => self.end(),
        }
    }
}

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// Follows the frames the client writes.
#[derive(Debug, Default)]
struct H2Writes {
    buf: Vec<u8>,
    preface: bool,
    skip: usize,
    last_stream: u32,
    reset: BTreeSet<u32>,
    goaway: bool,
}

#[derive(Debug, Default)]
enum Speaks {
    #[default]
    Unknown,
    H1,
    H2,
}

/// What is known of one connection.
#[derive(Debug, Default)]
struct Conn {
    speaks: Speaks,
    first: Vec<u8>,
    requests: H1Framer,
    responses: H1Framer,
    h2: H2Writes,
    /// A read or a write has failed, or the stream has ended.
    broken: Option<&'static str>,
    silent: bool,
    closed_at: Option<Instant>,
}

/// The connections of a world, as the client sees them.
#[derive(Debug, Default)]
pub struct Ledger {
    conns: Mutex<BTreeMap<u64, Conn>>,
    dials: Mutex<u64>,
    lossy: Mutex<bool>,
    slow: Mutex<bool>,
}

impl Ledger {
    /// Connections opened so far.
    pub fn connections(&self) -> u64 {
        *lock(&self.dials)
    }

    /// Whether any connection so far could lose, cut or hang data.
    pub fn lossy(&self) -> bool {
        *lock(&self.lossy)
    }

    /// Whether any connection so far both delays and fragments its reads or
    /// writes: a link that can be too slow for the idle timeout.
    pub fn slow(&self) -> bool {
        *lock(&self.slow)
    }

    /// From now on the connections that are open carry nothing in either
    /// direction: writes are accepted and lost, reads never end.
    pub fn silence(&self) {
        *lock(&self.lossy) = true;
        for conn in lock(&self.conns).values_mut() {
            conn.silent = true;
        }
    }

    /// When the client closed connection number `id` (ids start at 1).
    pub fn closed_at(&self, id: u64) -> Option<Instant> {
        lock(&self.conns).get(&id).and_then(|c| c.closed_at)
    }
}

/// What the client wrote, taken into account.
fn wrote(conn: &mut Conn, id: u64, mut data: &[u8], fail: &mut Vec<String>) {
    if matches!(conn.speaks, Speaks::Unknown) {
        conn.first.extend_from_slice(data);
        let n = conn.first.len().min(PREFACE.len());
        if conn.first[..n] != PREFACE[..n] {
            conn.speaks = Speaks::H1;
        } else if n == PREFACE.len() {
            conn.speaks = Speaks::H2;
        } else {
            return;
        }
        let all = std::mem::take(&mut conn.first);
        return wrote(conn, id, &all, fail);
    }
    match conn.speaks {
        Speaks::Unknown => {}
        Speaks::H1 => {
            let Conn {
                requests,
                responses,
                broken,
                ..
            } = conn;
            let mut bad = false;
            let mut on_start = |before: u64| {
                if let Some(why) = broken {
                    fail.push(format!("conn {id}: a request was written after a {why}"));
                }
                if before > 0 && (responses.done < before || !responses.between_messages()) {
                    fail.push(format!(
                        "conn {id}: request {} was written after {} complete responses",
                        before + 1,
                        responses.done
                    ));
                }
            };
            requests.feed(data, true, &mut on_start, &mut bad);
            if bad {
                fail.push(format!(
                    "conn {id}: octets inside a request content that are not its own"
                ));
                conn.speaks = Speaks::Unknown;
            }
        }
        Speaks::H2 => {
            let h2 = &mut conn.h2;
            if !h2.preface {
                h2.preface = true;
                h2.skip = PREFACE.len();
            }
            let skip = h2.skip.min(data.len());
            h2.skip -= skip;
            data = &data[skip..];
            h2.buf.extend_from_slice(data);
            while h2.buf.len() >= 9 {
                let len = usize::from(h2.buf[0]) << 16
                    | usize::from(h2.buf[1]) << 8
                    | usize::from(h2.buf[2]);
                let kind = h2.buf[3];
                let stream =
                    u32::from_be_bytes([h2.buf[5], h2.buf[6], h2.buf[7], h2.buf[8]]) & 0x7fff_ffff;
                if h2.buf.len() < 9 + len {
                    break;
                }
                h2.buf.drain(..9 + len);
                match kind {
                    // HEADERS
                    1 => {
                        if let Some(why) = conn.broken {
                            fail.push(format!("conn {id}: a stream was opened after a {why}"));
                        }
                        if h2.goaway {
                            fail.push(format!("conn {id}: a stream was opened after our GOAWAY"));
                        }
                        if stream.is_multiple_of(2) || stream <= h2.last_stream {
                            fail.push(format!(
                                "conn {id}: HEADERS on stream {stream} after stream {}",
                                h2.last_stream
                            ));
                        }
                        h2.last_stream = stream;
                    }
                    // DATA
                    0 if h2.reset.contains(&stream) => {
                        fail.push(format!(
                            "conn {id}: DATA on stream {stream} after RST_STREAM"
                        ));
                    }
                    // RST_STREAM
                    3 => {
                        h2.reset.insert(stream);
                    }
                    // GOAWAY
                    7 => h2.goaway = true,
                    _ => {}
                }
            }
        }
    }
}

/// A client's stream, followed.
struct Observed {
    inner: DialedStream,
    id: u64,
    ledger: Arc<Ledger>,
    sim: Sim,
    trace: Trace,
}

impl Observed {
    fn record(&self, dir: u64, data: &[u8]) {
        let (id, n) = (self.id, data.len() as u64);
        let hash = fnv1a(FNV_OFFSET, data);
        self.trace.record(Tag::Net, &[id, dir, n, hash], || {
            format!("conn {id} dir {dir}: {n} octets {hash:x}")
        });
    }
}

impl AsyncRead for Observed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if lock(&self.ledger.conns)
            .get(&self.id)
            .is_some_and(|c| c.silent)
        {
            return Poll::Pending;
        }
        let before = buf.filled().len();
        let asked = buf.remaining();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        match &result {
            Poll::Ready(Ok(())) => {
                let got = &buf.filled()[before..];
                self.record(0, got);
                let mut conns = lock(&self.ledger.conns);
                if let Some(conn) = conns.get_mut(&self.id) {
                    if got.is_empty() && asked > 0 {
                        conn.broken.get_or_insert("end of stream");
                    } else if matches!(conn.speaks, Speaks::H1) {
                        let mut bad = false;
                        conn.responses.feed(got, false, &mut |_| {}, &mut bad);
                    }
                }
            }
            Poll::Ready(Err(_)) => {
                if let Some(conn) = lock(&self.ledger.conns).get_mut(&self.id) {
                    conn.broken.get_or_insert("failed read");
                }
            }
            Poll::Pending => {}
        }
        result
    }
}

impl AsyncWrite for Observed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if lock(&self.ledger.conns)
            .get(&self.id)
            .is_some_and(|c| c.silent)
        {
            return Poll::Ready(Ok(data.len()));
        }
        let result = Pin::new(&mut self.inner).poll_write(cx, data);
        match &result {
            Poll::Ready(Ok(n)) => {
                self.record(1, &data[..*n]);
                let mut fail = Vec::new();
                if let Some(conn) = lock(&self.ledger.conns).get_mut(&self.id) {
                    wrote(conn, self.id, &data[..*n], &mut fail);
                }
                for f in fail {
                    self.sim.fail(f);
                }
            }
            Poll::Ready(Err(_)) => {
                if let Some(conn) = lock(&self.ledger.conns).get_mut(&self.id) {
                    conn.broken.get_or_insert("failed write");
                }
            }
            Poll::Pending => {}
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Drop for Observed {
    fn drop(&mut self) {
        if let Some(conn) = lock(&self.ledger.conns).get_mut(&self.id) {
            conn.closed_at = Some(Instant::now());
        }
    }
}

/// How the connections of a world are faulted.
#[derive(Debug, Clone, Copy, Default)]
pub struct Faults {
    /// Intensity of [`FaultPlan::random`]; 0.0: none.
    pub intensity: f64,
    /// Byte positions of faults fall within `0..=span`.
    pub span: u64,
    /// No delays, so that a world can bound its times tightly.
    pub no_delays: bool,
    /// The plan of dial number `n` (from 1), instead of a drawn one.
    pub scripted: Option<(u64, FaultPlan)>,
}

struct DialInner {
    sim: Sim,
    net: SimNet,
    hosts: Arc<Hosts>,
    rng: Arc<SimRng>,
    faults: Faults,
    ledger: Arc<Ledger>,
}

/// [`Dial`] over [`SimNet`].
#[derive(Clone)]
pub struct SimDial(Arc<DialInner>);

impl SimDial {
    /// Dial the listeners of `net` at the addresses of `hosts`.
    pub fn new(sim: &Sim, net: SimNet, hosts: Arc<Hosts>, faults: Faults) -> Self {
        SimDial(Arc::new(DialInner {
            sim: sim.clone(),
            net,
            hosts,
            rng: Arc::new(sim.streams().faults.fork()),
            faults,
            ledger: Arc::default(),
        }))
    }

    /// What has been seen of the connections.
    pub fn ledger(&self) -> Arc<Ledger> {
        self.0.ledger.clone()
    }
}

impl Dial for SimDial {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let d = self.0.clone();
        async move {
            let Some((host, mode)) = d.hosts.addrs.get(&addr.ip()) else {
                return Err(io::ErrorKind::HostUnreachable.into());
            };
            match mode {
                AddressMode::Up => {}
                AddressMode::Hang => return std::future::pending().await,
                AddressMode::Refuse => return Err(io::ErrorKind::ConnectionRefused.into()),
            }
            let number = {
                let mut dials = lock(&d.ledger.dials);
                *dials += 1;
                *dials
            };
            let trace = d.sim.trace().clone();
            let inner = match d.faults.scripted {
                Some((which, plan)) => {
                    let s = d.net.connect(host, addr.port()).await?;
                    let id = s.id();
                    let plan = if which == number {
                        plan
                    } else {
                        FaultPlan::NONE
                    };
                    FaultStream::new(s, plan, d.rng.clone(), trace.clone(), id)
                }
                None => {
                    let dialer = SimDialer {
                        net: d.net.clone(),
                        faults: d.rng.clone(),
                        intensity: d.faults.intensity,
                        span: d.faults.span,
                    };
                    let mut s = dialer.dial(host, addr.port()).await?;
                    if d.faults.no_delays {
                        let id = s.get_ref().id();
                        let plan = FaultPlan {
                            delay_permille: 0,
                            delay_max: Duration::ZERO,
                            ..*s.plan()
                        };
                        s = s.with_plan(plan, id);
                    }
                    s
                }
            };
            if inner.plan().is_lossy() {
                *lock(&d.ledger.lossy) = true;
            }
            let plan = inner.plan();
            if plan.delay_permille > 0 && (plan.read_chunk.is_some() || plan.write_chunk.is_some())
            {
                *lock(&d.ledger.slow) = true;
            }
            let id = number;
            lock(&d.ledger.conns).insert(id, Conn::default());
            Ok(Box::new(Observed {
                inner,
                id,
                ledger: d.ledger.clone(),
                sim: d.sim.clone(),
                trace,
            }) as Box<dyn Stream>)
        }
        .boxed()
    }
}
