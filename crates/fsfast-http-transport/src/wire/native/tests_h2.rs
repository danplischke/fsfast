//! The HTTP/2 driver and pool (plan step 3.4d), against servers scripted
//! frame by frame over in-memory streams, mostly on the paused clock, and
//! against an axum server for large bodies.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind};
use fsfast_http_proto::hpack::Decoder;
use fsfast_testkit::ledger::gate;
use futures::StreamExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::connect::{Dial, Stream};
use super::h2::Options;
use super::pool::Pool;
use super::tests::{server_config, trusting};
use super::tests_h1::{build, config, ok, request, since};
use super::tests_sim::{Shape, World, dropped_everywhere, over, poll_times, world};
use crate::wire::{Dialer, Environment};
use crate::{HttpClient, HttpConfig, ProxyConfig, Request, RequestBody, Response, Version};

// --- a server, frame by frame ---------------------------------------------

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;

const MAX_CONCURRENT_STREAMS: u16 = 3;
const INITIAL_WINDOW_SIZE: u16 = 4;

const NO_ERROR: u32 = 0;
const PROTOCOL_ERROR: u32 = 1;
const REFUSED_STREAM: u32 = 7;
const CANCEL: u32 = 8;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A response head: `status`, and `fields` as literals without indexing.
fn head(stream: u32, status: u16, fields: &[(&str, &str)], end: bool) -> Vec<u8> {
    let mut block = Vec::new();
    let mut literal = |name: &str, value: &str| {
        block.push(0);
        for s in [name, value] {
            block.push(u8::try_from(s.len()).unwrap());
            block.extend_from_slice(s.as_bytes());
        }
    };
    literal(":status", &status.to_string());
    for (name, value) in fields {
        literal(name, value);
    }
    let flags = END_HEADERS | if end { END_STREAM } else { 0 };
    frame(HEADERS, flags, stream, &block)
}

fn rst(stream: u32, code: u32) -> Vec<u8> {
    frame(RST_STREAM, 0, stream, &code.to_be_bytes())
}

fn goaway(last: u32, code: u32) -> Vec<u8> {
    let mut payload = last.to_be_bytes().to_vec();
    payload.extend_from_slice(&code.to_be_bytes());
    frame(GOAWAY, 0, 0, &payload)
}

#[derive(Debug, Clone)]
struct Frame {
    kind: u8,
    flags: u8,
    stream: u32,
    payload: Vec<u8>,
}

impl Frame {
    /// The error code of RST_STREAM and of GOAWAY.
    fn code(&self) -> u32 {
        let at = if self.kind == GOAWAY { 4 } else { 0 };
        u32::from_be_bytes(self.payload[at..at + 4].try_into().unwrap())
    }

    fn u32(&self) -> u32 {
        u32::from_be_bytes(self.payload[..4].try_into().unwrap())
    }
}

/// The server's end of one connection. Frames are read by a task of their
/// own, so that writing and reading do not wait for each other.
struct Peer {
    frames: mpsc::UnboundedReceiver<Frame>,
    io: Box<dyn AsyncWrite + Send + Unpin>,
    decoder: Decoder,
}

/// A request as a server sees it.
#[derive(Debug, Clone)]
struct Got {
    stream: u32,
    method: String,
    path: String,
    authority: String,
    /// All of them, the pseudo-header fields too, in order.
    fields: Vec<(String, String)>,
    end: bool,
}

impl Peer {
    /// Read the client's preface and send SETTINGS.
    async fn accept<S>(io: S, settings: &[(u16, u32)]) -> Peer
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let mut peer = Peer::accept_silent(io).await;
        let mut payload = Vec::new();
        for (id, value) in settings {
            payload.extend_from_slice(&id.to_be_bytes());
            payload.extend_from_slice(&value.to_be_bytes());
        }
        peer.send(&frame(SETTINGS, 0, 0, &payload)).await;
        peer
    }

    /// Read the client's preface only.
    async fn accept_silent<S>(io: S) -> Peer
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut read, write) = tokio::io::split(io);
        let (tx, frames) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut preface = [0; 24];
            if read.read_exact(&mut preface).await.is_err() {
                return;
            }
            assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            loop {
                let mut h = [0; 9];
                if read.read_exact(&mut h).await.is_err() {
                    return;
                }
                let mut payload = vec![0; u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize];
                if read.read_exact(&mut payload).await.is_err() {
                    return;
                }
                let frame = Frame {
                    kind: h[3],
                    flags: h[4],
                    stream: u32::from_be_bytes([h[5], h[6], h[7], h[8]]),
                    payload,
                };
                if tx.send(frame).is_err() {
                    return;
                }
            }
        });
        Peer {
            frames,
            io: Box::new(write),
            decoder: Decoder::default(),
        }
    }

    async fn send(&mut self, octets: &[u8]) {
        // A client that has gone is noticed where frames are read.
        let _ = self.io.write_all(octets).await;
        let _ = self.io.flush().await;
    }

    /// The next frame, SETTINGS and PING acknowledged on the way.
    async fn any(&mut self) -> Option<Frame> {
        let f = self.frames.recv().await?;
        if f.kind == SETTINGS && f.flags & ACK == 0 {
            self.send(&frame(SETTINGS, ACK, 0, &[])).await;
        }
        if f.kind == PING && f.flags & ACK == 0 {
            self.send(&frame(PING, ACK, 0, &f.payload)).await;
        }
        Some(f)
    }

    /// The next frame that says something about a stream or ends the
    /// connection.
    async fn event(&mut self) -> Option<Frame> {
        loop {
            let f = self.any().await?;
            if !matches!(f.kind, SETTINGS | PING | WINDOW_UPDATE) {
                return Some(f);
            }
        }
    }

    fn decode(&mut self, f: &Frame) -> Got {
        assert_eq!(f.kind, HEADERS);
        assert_ne!(f.flags & END_HEADERS, 0, "a head in one frame");
        let mut got = Got {
            stream: f.stream,
            method: String::new(),
            path: String::new(),
            authority: String::new(),
            fields: Vec::new(),
            end: f.flags & END_STREAM != 0,
        };
        self.decoder
            .decode(&Bytes::from(f.payload.clone()), |field| {
                let value = String::from_utf8_lossy(&field.value).into_owned();
                let name = String::from_utf8_lossy(&field.name).into_owned();
                got.fields.push((name, value.clone()));
                match &field.name[..] {
                    b":method" => got.method = value,
                    b":path" => got.path = value,
                    b":authority" => got.authority = value,
                    _ => {}
                }
            })
            .unwrap();
        got
    }

    /// The next request; other frames are passed over.
    async fn request(&mut self) -> Option<Got> {
        loop {
            let f = self.event().await?;
            if f.kind == HEADERS {
                return Some(self.decode(&f));
            }
        }
    }

    /// Answer `stream` with a 200 and `body`, which the windows must allow.
    async fn ok(&mut self, stream: u32, body: &[u8]) {
        let mut out = head(stream, 200, &[], body.is_empty());
        let chunks = body.chunks(16_384);
        let n = chunks.len();
        for (i, chunk) in chunks.enumerate() {
            let flags = if i + 1 == n { END_STREAM } else { 0 };
            out.extend(frame(DATA, flags, stream, chunk));
        }
        self.send(&out).await;
    }

    /// Send nothing more: the client reads the end of the stream.
    async fn close(&mut self) {
        let _ = self.io.shutdown().await;
    }

    /// Read until the connection ends; the GOAWAY codes on the way.
    async fn drain(&mut self) -> Vec<u32> {
        let mut codes = Vec::new();
        while let Some(f) = self.event().await {
            if f.kind == GOAWAY {
                codes.push(f.code());
            }
        }
        codes
    }
}

/// A server that answers every request with its path.
async fn echoing<S>(io: S, settings: Vec<(u16, u32)>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let mut peer = Peer::accept(io, &settings).await;
    while let Some(r) = peer.request().await {
        peer.ok(r.stream, r.path.as_bytes()).await;
    }
}

// --- the client -------------------------------------------------------------

const URL: &str = "http://127.0.0.1:1/x";

fn h2c() -> HttpConfig {
    HttpConfig {
        http2_prior_knowledge: true,
        initial_connections_per_host: 128,
        max_connections_per_host: 128,
        ..config()
    }
}

/// A client with prior knowledge whose HTTP/2 connections are made as
/// `options` say.
fn with_options(cfg: HttpConfig, world: &Arc<World>, options: Options) -> HttpClient {
    HttpClient::builder(cfg)
        .environment(Environment {
            http_client: Some("native".into()),
            dialer: Some(Dialer(Arc::new(world.clone()))),
            resolver: None,
            h2: Some(options),
            ..Environment::default()
        })
        .build()
        .unwrap()
}

async fn get(c: &HttpClient, url: &str) -> Result<Bytes, Error> {
    let response = c.send(Request::get(url)?).await?;
    assert_eq!(response.version(), Version::HTTP_2);
    response.bytes().await
}

fn spawn_get(c: &HttpClient, url: &str) -> tokio::task::JoinHandle<Result<Bytes, Error>> {
    let (c, url) = (c.clone(), url.to_owned());
    tokio::spawn(async move { get(&c, &url).await })
}

async fn send(c: &HttpClient, url: &str) -> Response {
    c.send(Request::get(url).unwrap()).await.unwrap()
}

/// Wait, on the paused clock, until what is running has run.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(10)).await;
}

async fn read(response: &mut Response, octets: usize) -> Vec<u8> {
    let mut got = Vec::new();
    while got.len() < octets {
        let piece = response.chunk().await.unwrap().expect("more of the body");
        got.extend_from_slice(&piece);
    }
    got
}

// --- J1, J2, J13: how many connections --------------------------------------

/// Serve `requests` requests, at most `limit` of them at a time, refusing
/// those above it as a server does that the client has not heard from yet.
/// Each is answered only when a full load is open or nothing more arrives.
async fn limited<S>(io: S, limit: usize, most: Arc<AtomicUsize>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    holding(io, limit, most, Duration::from_millis(5)).await;
}

/// [`limited`], where nothing more has arrived for `hold`.
async fn holding<S>(io: S, limit: usize, most: Arc<AtomicUsize>, hold: Duration)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let settings = [(MAX_CONCURRENT_STREAMS, u32::try_from(limit).unwrap())];
    let mut peer = Peer::accept(io, &settings).await;
    let mut open: Vec<Got> = Vec::new();
    loop {
        match tokio::time::timeout(hold, peer.request()).await {
            Ok(Some(r)) => {
                if open.len() == limit {
                    peer.send(&rst(r.stream, REFUSED_STREAM)).await;
                } else {
                    open.push(r);
                    most.fetch_max(open.len(), Ordering::SeqCst);
                }
            }
            Ok(None) => return,
            Err(_) => {
                for r in open.drain(..) {
                    peer.ok(r.stream, r.path.as_bytes()).await;
                }
            }
        }
    }
}

async fn hundred(c: &HttpClient, origin: &str) {
    let all: Vec<_> = (0..100)
        .map(|i| spawn_get(c, &format!("{origin}/{i}")))
        .collect();
    for (i, one) in all.into_iter().enumerate() {
        assert_eq!(one.await.unwrap().unwrap(), format!("/{i}"), "{i}");
    }
}

// plan: J1
// plan: J12
// spec: RFC9113:9.1:5
// spec: RFC9113:9.1:2
// RFC 9113, 9.1: one connection to an origin, whose requests share it. Over
// TLS the 99 wait for the one handshake; with prior knowledge there is none.
#[tokio::test(start_paused = true)]
async fn a_hundred_concurrent_requests_on_a_cold_pool_open_one_connection() {
    let most = Arc::new(AtomicUsize::new(0));
    let m = most.clone();
    let w = world(1 << 16, move |_, _, s| limited(s, 100, m.clone()));
    let c = over(h2c(), &w);
    hundred(&c, "http://127.0.0.1:1").await;
    assert_eq!(most.load(Ordering::SeqCst), 100, "all at once");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    gate(
        "http2.concurrent_100.connects",
        w.dialed.load(Ordering::SeqCst) as u64,
    );

    // Over TLS the protocol is not known before the first handshake: the
    // cold burst may connect for each, and all but one are given up or closed
    // before a request goes out on them (decision O3 (b)).
    let serving = Arc::new(Mutex::new(Vec::new()));
    let log = serving.clone();
    let w = world(1 << 16, move |n, _, s| {
        let log = log.clone();
        async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"h2", b"http/1.1"]));
            let Ok(tls) = acceptor.accept(s).await else {
                return;
            };
            let mut peer = Peer::accept(tls, &[]).await;
            while let Some(r) = peer.request().await {
                log.lock().push(n);
                peer.ok(r.stream, r.path.as_bytes()).await;
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let c = over(
        HttpConfig {
            proxy: ProxyConfig::Disabled,
            initial_connections_per_host: 128,
            max_connections_per_host: 128,
            ..trusting(&dir)
        },
        &w,
    );
    hundred(&c, "https://localhost:1").await;
    settle().await;
    let first = serving.lock()[0];
    assert_eq!(
        serving.lock()[..],
        [first; 100],
        "one connection serves all"
    );
    assert_eq!(w.live.load(Ordering::SeqCst), 1, "the others are closed");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 100);
    // Known to be h2 and connected: not one connection more.
    hundred(&c, "https://localhost:1").await;
    assert_eq!(w.dialed.load(Ordering::SeqCst), 100);
}

// plan: J2
// plan: I9
// spec: RFC9113:5.1.2:1
// RFC 9113, 5.1.2 "Stream Concurrency": with a limit of 10, at most 10
// streams at a time on the one connection, and all 100 requests are served:
// those sent before the limit was known are refused and sent again.
#[tokio::test(start_paused = true)]
async fn a_server_that_allows_ten_streams_serves_a_hundred_requests_on_one_connection() {
    let most = Arc::new(AtomicUsize::new(0));
    let m = most.clone();
    let w = world(1 << 16, move |_, _, s| limited(s, 10, m.clone()));
    let c = over(h2c(), &w);
    hundred(&c, "http://127.0.0.1:1").await;
    assert_eq!(most.load(Ordering::SeqCst), 10);
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    gate(
        "http2.concurrent_100.limit_10.connects",
        w.dialed.load(Ordering::SeqCst) as u64,
    );
    assert_eq!(c.stats().snapshot().retries, 0);
}

// plan: A7
// spec: none
// The twin of `tests/baseline/limits.rs`
// `a_hundred_streams_are_opened_before_the_servers_settings`, whose server
// sends PING before its SETTINGS, which we refuse (RFC 9113, 3.4): 100
// streams are opened before the server's SETTINGS, the rest after.
#[tokio::test(start_paused = true)]
async fn a_hundred_streams_are_opened_before_any_settings() {
    let (opened, mut counts) = mpsc::unbounded_channel();
    let w = world(1 << 16, move |_, _, s| {
        let opened = opened.clone();
        async move {
            let mut peer = Peer::accept_silent(s).await;
            let mut streams = 0;
            loop {
                let wait = Duration::from_millis(100);
                match tokio::time::timeout(wait, peer.frames.recv()).await {
                    Ok(Some(f)) => streams += u32::from(f.kind == HEADERS),
                    Ok(None) => return,
                    Err(_) => break,
                }
            }
            opened.send(streams).unwrap();
            peer.send(&frame(SETTINGS, 0, 0, &[])).await;
            while let Some(f) = peer.any().await {
                streams += u32::from(f.kind == HEADERS);
                if streams == 150 {
                    opened.send(streams).unwrap();
                }
            }
        }
    });
    let c = over(
        HttpConfig {
            initial_connections_per_host: 150,
            max_connections_per_host: 150,
            ..h2c()
        },
        &w,
    );
    for _ in 0..150 {
        spawn_get(&c, URL);
    }
    assert_eq!(counts.recv().await, Some(100));
    assert_eq!(counts.recv().await, Some(150));
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

/// What a proxy saw: what each `CONNECT` asked for, and the connection of
/// every request that went through a tunnel.
#[derive(Default)]
struct Tunnels {
    asked: Vec<String>,
    served: Vec<usize>,
}

/// Forward proxy on port 3128 that opens tunnels to TLS origins that speak
/// HTTP/2 and answer with authority and path.
fn tunnelling() -> (Arc<World>, Arc<Mutex<Tunnels>>) {
    let seen = Arc::new(Mutex::new(Tunnels::default()));
    let a = seen.clone();
    let w = world(1 << 16, move |n, addr: SocketAddr, mut s| {
        let seen = a.clone();
        async move {
            assert_eq!(addr.port(), 3128, "everything goes to the proxy");
            let Some(connect) = request(&mut s).await else {
                return;
            };
            let line = connect.lines().next().unwrap().to_owned();
            seen.lock().asked.push(line);
            let established = b"HTTP/1.1 200 Connection established\r\n\r\n";
            s.write_all(established).await.unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"h2"]));
            // A tunnel that is given up ends before or in the handshake.
            let Ok(tls) = acceptor.accept(s).await else {
                return;
            };
            let mut peer = Peer::accept(tls, &[]).await;
            while let Some(r) = peer.request().await {
                seen.lock().served.push(n);
                let body = format!("{}{}", r.authority, r.path);
                peer.ok(r.stream, body.as_bytes()).await;
            }
        }
    });
    (w, seen)
}

// plan: J13
// plan: E9
// spec: RFC9113:9.1:5
// HTTP/2 to the origin inside one CONNECT tunnel: a hundred requests share
// one tunnel and one connection, and another origin gets a tunnel of its own
// (the pool key is the origin with its proxy route). The cold burst may ask
// for a tunnel each, of which one is kept and used (decision O3 (b)).
#[tokio::test(start_paused = true)]
async fn requests_share_one_tunnel_and_another_origin_has_its_own() {
    let (w, seen) = tunnelling();
    let dir = tempfile::tempdir().unwrap();
    let c = over(
        HttpConfig {
            proxy: ProxyConfig::Url {
                url: "http://127.0.0.1:3128".to_owned(),
                auth: None,
            },
            initial_connections_per_host: 128,
            max_connections_per_host: 128,
            ..trusting(&dir)
        },
        &w,
    );
    let all: Vec<_> = (0..100)
        .map(|i| spawn_get(&c, &format!("https://localhost/{i}")))
        .collect();
    for (i, one) in all.into_iter().enumerate() {
        assert_eq!(one.await.unwrap().unwrap(), format!("localhost/{i}"));
    }
    settle().await;
    let tunnels = seen.lock().asked.len();
    assert_eq!(tunnels, 100);
    let first = seen.lock().served[0];
    assert_eq!(
        seen.lock().served[..],
        [first; 100],
        "one tunnel serves all"
    );
    assert_eq!(w.live.load(Ordering::SeqCst), 1, "the others are closed");
    for line in &seen.lock().asked {
        assert_eq!(line, "CONNECT localhost:443 HTTP/1.1");
    }
    // Another port is another origin, with its own tunnel and connection.
    assert_eq!(
        get(&c, "https://localhost:444/y").await.unwrap(),
        "localhost:444/y"
    );
    assert_eq!(get(&c, "https://localhost/z").await.unwrap(), "localhost/z");
    assert_eq!(
        seen.lock().asked[tunnels..],
        ["CONNECT localhost:444 HTTP/1.1"]
    );
}

// plan: A5
// spec: none
// The twin of `tests/baseline/interpretation.rs`
// `an_https_proxy_is_offered_alpn_for_http_origins_only`, which records
// `host` after the other fields: an `https` proxy that selects h2 is spoken
// to in HTTP/2 for an `http` origin, with the origin as `:authority`; one
// that selects nothing gets HTTP/1.1 with `host` first (RFC 9110, 7.2).
#[tokio::test(start_paused = true)]
async fn an_https_proxy_that_selects_h2_is_spoken_to_in_http2() {
    for (alpn, version) in [(&[][..], Version::HTTP_11), (&[b"h2"][..], Version::HTTP_2)] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let w = world(1 << 16, move |_, _, s| {
            let log = log.clone();
            async move {
                let offered: Vec<&[u8]> = alpn.iter().map(|p: &&[u8; 2]| &p[..]).collect();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&offered));
                let mut tls = acceptor.accept(s).await.unwrap();
                if offered.is_empty() {
                    let head = request(&mut tls).await.unwrap();
                    log.lock()
                        .push(head.lines().take(2).collect::<Vec<_>>().join("|"));
                    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                    tls.write_all(reply).await.unwrap();
                    let _ = request(&mut tls).await;
                } else {
                    let mut peer = Peer::accept(tls, &[]).await;
                    while let Some(r) = peer.request().await {
                        log.lock()
                            .push(format!("{} {} {}", r.method, r.authority, r.path));
                        peer.ok(r.stream, b"").await;
                    }
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let c = over(
            HttpConfig {
                proxy: ProxyConfig::Url {
                    url: "https://localhost:3128".to_owned(),
                    auth: None,
                },
                ..trusting(&dir)
            },
            &w,
        );
        let r = send(&c, "http://origin.test/x").await;
        assert_eq!(r.version(), version);
        let want = if alpn.is_empty() {
            "GET http://origin.test/x HTTP/1.1|host: origin.test"
        } else {
            "GET origin.test /x"
        };
        assert_eq!(seen.lock()[..], [want]);
    }
}

// --- J4: resends ------------------------------------------------------------

/// What a server does with a request: its number over all connections.
#[derive(Clone, Copy)]
enum Act {
    Refuse,
    GoAway,
    Cancel,
    ProtocolError,
    Ok,
}

/// The requests a server saw, each with its connection.
type Requests = Arc<Mutex<Vec<(usize, Got)>>>;

/// Do `acts` to the requests in order, then answer. The requests seen, with
/// their connection.
fn scripted(acts: &'static [Act]) -> (Arc<World>, Requests) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let w = world(1 << 16, move |n, _, s| {
        let log = log.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            while let Some(r) = peer.request().await {
                let i = {
                    let mut log = log.lock();
                    log.push((n, r.clone()));
                    log.len() - 1
                };
                match acts.get(i).copied().unwrap_or(Act::Ok) {
                    Act::Refuse => peer.send(&rst(r.stream, REFUSED_STREAM)).await,
                    Act::GoAway => {
                        peer.send(&goaway(r.stream - 1, NO_ERROR)).await;
                        peer.drain().await;
                        return;
                    }
                    Act::Cancel => peer.send(&rst(r.stream, CANCEL)).await,
                    Act::ProtocolError => {
                        peer.send(&goaway(r.stream, PROTOCOL_ERROR)).await;
                        peer.close().await;
                        peer.drain().await;
                        return;
                    }
                    Act::Ok => peer.ok(r.stream, b"ok").await,
                }
            }
        }
    });
    (w, seen)
}

fn assert_connection_error(e: &Error) {
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(e.is_retryable(), "{e}");
    assert_eq!(e.message(), "connection error", "{e}");
}

// plan: J4
// spec: RFC9113:8.7:2
// RFC 9113, 8.7 "Request Reliability": a refused request was not acted on and
// is sent again, whatever its method, at once: at most twice, without a
// retry counted. The third refusal is the request's error.
#[tokio::test(start_paused = true)]
async fn a_refused_request_is_sent_again_at_most_twice() {
    let (w, seen) = scripted(&[Act::Refuse, Act::Refuse]);
    let c = over(h2c(), &w);
    let start = Instant::now();
    let post = Request::post(URL).unwrap().body(Bytes::from_static(b"abc"));
    let r = c.send(post).await.unwrap();
    assert_eq!(r.bytes().await.unwrap(), "ok");
    // The connect of the world takes 2 ms; there is no backoff.
    assert!(
        since(start) < Duration::from_millis(5),
        "{:?}",
        since(start)
    );
    let streams: Vec<_> = seen.lock().iter().map(|(n, r)| (*n, r.stream)).collect();
    assert_eq!(streams, [(0, 1), (0, 3), (0, 5)]);
    assert_eq!(c.stats().snapshot().retries, 0);

    let (w, seen) = scripted(&[Act::Refuse, Act::Refuse, Act::Refuse]);
    let c = over(h2c(), &w);
    assert_connection_error(&get(&c, URL).await.unwrap_err());
    assert_eq!(seen.lock().len(), 3);
}

// plan: J4
// spec: RFC9113:6.8:14
// RFC 9113, 6.8 "GOAWAY": a stream above the last stream identifier was not
// processed and is sent again, on a new connection.
#[tokio::test(start_paused = true)]
async fn a_request_above_a_goaway_is_sent_on_a_new_connection() {
    let (w, seen) = scripted(&[Act::GoAway, Act::GoAway]);
    let c = over(h2c(), &w);
    let post = Request::post(URL).unwrap().body(Bytes::from_static(b"abc"));
    let r = c.send(post).await.unwrap();
    assert_eq!(r.bytes().await.unwrap(), "ok");
    let streams: Vec<_> = seen.lock().iter().map(|(n, r)| (*n, r.stream)).collect();
    assert_eq!(streams, [(0, 1), (1, 1), (2, 1)]);
}

// plan: J4
// spec: RFC9113:8.7:1
// RFC 9113, 8.7: a request the server may have acted on is not sent again by
// the wire: another reset, and a connection error.
#[tokio::test(start_paused = true)]
async fn any_other_reset_is_not_sent_again() {
    for act in [&[Act::Cancel], &[Act::ProtocolError]] {
        let (w, seen) = scripted(act);
        let c = over(h2c(), &w);
        assert_connection_error(&get(&c, URL).await.unwrap_err());
        settle().await;
        assert_eq!(seen.lock().len(), 1);
    }
}

// plan: J4
// spec: none
// A one-shot body of which an octet was taken is never sent again; one the
// client holds is sent again whole.
#[tokio::test(start_paused = true)]
async fn a_taken_one_shot_body_is_not_sent_again() {
    for replayable in [false, true] {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let log = bodies.clone();
        let w = world(1 << 16, move |_, _, s| {
            let log = log.clone();
            async move {
                let mut peer = Peer::accept(s, &[]).await;
                let mut body = Vec::new();
                while let Some(f) = peer.event().await {
                    if f.kind != DATA {
                        continue;
                    }
                    body.extend_from_slice(&f.payload);
                    if f.flags & END_STREAM == 0 {
                        continue;
                    }
                    let n = {
                        let mut log = log.lock();
                        log.push(std::mem::take(&mut body));
                        log.len()
                    };
                    if n == 1 {
                        peer.send(&rst(f.stream, REFUSED_STREAM)).await;
                    } else {
                        peer.ok(f.stream, b"ok").await;
                    }
                }
            }
        });
        let c = over(h2c(), &w);
        let body = if replayable {
            RequestBody::from(Bytes::from_static(b"abc"))
        } else {
            let one = futures::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"abc"))]);
            RequestBody::stream(one, Some(3))
        };
        let out = c.send(Request::put(URL).unwrap().body(body)).await;
        if replayable {
            assert_eq!(out.unwrap().bytes().await.unwrap(), "ok");
            assert_eq!(bodies.lock()[..], [b"abc", b"abc"]);
        } else {
            assert_connection_error(&out.map(drop).unwrap_err());
            assert_eq!(bodies.lock().len(), 1);
        }
    }
}

/// A stream that takes no more writes once `broken` is set, while nothing
/// of it has been read yet: a connection that died while it was idle.
struct Breaking {
    stream: DuplexStream,
    broken: Arc<AtomicBool>,
}

impl AsyncRead for Breaking {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Breaking {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.broken.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Echoing connections, of which the first can be broken.
struct BreakingDial(Arc<AtomicBool>, AtomicUsize);

impl Dial for BreakingDial {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let broken = match self.1.fetch_add(1, Ordering::SeqCst) {
            0 => self.0.clone(),
            _ => Arc::default(),
        };
        Box::pin(async move {
            let (stream, theirs) = tokio::io::duplex(1 << 16);
            tokio::spawn(echoing(theirs, Vec::new()));
            Ok(Box::new(Breaking { stream, broken }) as Box<dyn Stream>)
        })
    }
}

// plan: J4
// spec: none
// Plan 7.4: a kept connection that fails before it took any octet of a
// request has shown the server nothing: the request goes on a new one,
// whatever its method and even with a one-shot body.
#[tokio::test(start_paused = true)]
async fn a_kept_connection_that_was_closed_is_replaced_without_an_error() {
    for one_shot in [false, true] {
        let broken = Arc::new(AtomicBool::new(false));
        let dial = Arc::new(BreakingDial(broken.clone(), AtomicUsize::new(0)));
        let c = build(h2c(), "native", Some(dial));
        assert_eq!(get(&c, URL).await.unwrap(), "/x");
        broken.store(true, Ordering::SeqCst);
        let body = if one_shot {
            let one = futures::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"abc"))]);
            RequestBody::stream(one, Some(3))
        } else {
            RequestBody::from(Bytes::from_static(b"abc"))
        };
        let post = Request::post(URL).unwrap().body(body);
        let r = c.send(post).await.unwrap();
        assert_eq!(r.bytes().await.unwrap(), "/x");
        assert_eq!(c.stats().snapshot().retries, 0);
    }
}

// --- errors: one stream, or all -----------------------------------------------

// plan: H13
// spec: RFC9113:5.4.2:1
// spec: RFC9113:5.4.1:1
// RFC 9113, 5.4: a stream error fails its own request and the connection goes
// on; a connection error fails every request, each with the class of where it
// stood.
#[tokio::test(start_paused = true)]
async fn a_stream_error_fails_one_request_and_a_connection_error_all() {
    let w = world(1 << 16, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(peer.request().await.unwrap());
        }
        let by = |path: &str| got.iter().find(|r| r.path == path).unwrap().stream;
        let mut out = rst(by("/reset"), CANCEL);
        out.extend(head(by("/body"), 200, &[], false));
        peer.send(&out).await;
        let other = peer.request().await.unwrap();
        peer.ok(other.stream, b"ok").await;
        let _ = peer.request().await;
        peer.send(&goaway(0x7fff_ffff, PROTOCOL_ERROR)).await;
        peer.close().await;
        peer.drain().await;
    });
    let c = over(h2c(), &w);
    let url = |p: &str| format!("http://127.0.0.1:1/{p}");
    let reset = spawn_get(&c, &url("reset"));
    let waiting = spawn_get(&c, &url("waiting"));
    let body = send(&c, &url("body")).await;
    assert_connection_error(&reset.await.unwrap().unwrap_err());
    assert_eq!(get(&c, &url("other")).await.unwrap(), "ok");
    assert!(!waiting.is_finished());
    let last = spawn_get(&c, &url("last"));
    assert_connection_error(&waiting.await.unwrap().unwrap_err());
    assert_connection_error(&last.await.unwrap().unwrap_err());
    let e = body.bytes().await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(
        e.message(),
        "connection lost while reading the response body"
    );
}

// plan: E4
// spec: RFC9113:3.3:4
// spec: RFC9113:3.4:13
// Prior knowledge never falls back to HTTP/1.1.
#[tokio::test(start_paused = true)]
async fn prior_knowledge_does_not_fall_back_to_http1() {
    let prefaces = Arc::new(Mutex::new(Vec::new()));
    let log = prefaces.clone();
    let w = world(1 << 16, move |_, _, mut s| {
        let log = log.clone();
        async move {
            let mut first = [0; 3];
            s.read_exact(&mut first).await.unwrap();
            log.lock().push(first);
            let _ = s
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
            let _ = s.read_to_end(&mut Vec::new()).await;
        }
    });
    let c = over(h2c(), &w);
    for _ in 0..2 {
        assert_connection_error(&get(&c, URL).await.unwrap_err());
    }
    assert_eq!(prefaces.lock()[..], [*b"PRI", *b"PRI"]);
}

// --- GOAWAY and the end of the identifiers ------------------------------------

// plan: H14
// spec: RFC9113:6.8:6
// spec: RFC9113:9.1:3
// spec: RFC9113:6.8:8
// RFC 9113, 6.8: after GOAWAY no new stream is opened on the connection; the
// streams at or below the last identifier complete.
#[tokio::test(start_paused = true)]
async fn a_connection_that_got_goaway_finishes_its_streams_and_takes_no_new_one() {
    let w = world(1 << 16, |n, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        if n > 0 {
            while let Some(r) = peer.request().await {
                peer.ok(r.stream, b"new").await;
            }
            return;
        }
        let r = peer.request().await.unwrap();
        let mut out = head(r.stream, 200, &[], false);
        out.extend(goaway(r.stream, NO_ERROR));
        peer.send(&out).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        peer.send(&frame(DATA, END_STREAM, r.stream, b"old")).await;
        assert_eq!(peer.drain().await, [NO_ERROR], "closed after its stream");
    });
    let c = over(h2c(), &w);
    let old = send(&c, URL).await;
    settle().await;
    assert_eq!(get(&c, URL).await.unwrap(), "new");
    assert_eq!(old.bytes().await.unwrap(), "old");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
}

// plan: H7
// spec: RFC9113:5.1.1:8
// RFC 9113, 5.1.1: a connection near the end of its identifiers is replaced.
#[tokio::test(start_paused = true)]
async fn a_connection_out_of_identifiers_is_replaced() {
    let w = world(1 << 16, |_, _, s| echoing(s, Vec::new()));
    let mut options = Options::default();
    // Two streams short of where no new stream is opened.
    options.config.first_stream_id = (1 << 31) - (1 << 20) - 3;
    let c = with_options(h2c(), &w, options);
    for i in 0..5 {
        let url = format!("http://127.0.0.1:1/{i}");
        assert_eq!(get(&c, &url).await.unwrap(), format!("/{i}"));
    }
    assert_eq!(w.dialed.load(Ordering::SeqCst), 3);
}

// --- J7: the idle close ---------------------------------------------------------

// plan: J7
// spec: RFC9113:9.1:6
// spec: RFC9113:6.8:3
// RFC 9113, 9.1: an idle connection is closed with GOAWAY first, after
// `pool_idle_timeout` from its last use; one with a stream is not idle.
#[tokio::test(start_paused = true)]
async fn an_idle_connection_is_closed_with_goaway() {
    let (closed, mut ends) = mpsc::unbounded_channel();
    let w = world(1 << 16, move |_, _, s| {
        let closed = closed.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            let r = peer.request().await.unwrap();
            peer.send(&head(r.stream, 200, &[], false)).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            peer.send(&frame(DATA, END_STREAM, r.stream, b"ok")).await;
            let codes = peer.drain().await;
            closed.send((codes, Instant::now())).unwrap();
        }
    });
    let c = over(
        HttpConfig {
            pool_idle_timeout: Some(Duration::from_secs(1)),
            ..h2c()
        },
        &w,
    );
    let start = Instant::now();
    assert_eq!(get(&c, URL).await.unwrap(), "ok");
    let (codes, at) = ends.recv().await.unwrap();
    assert_eq!(codes, [NO_ERROR]);
    let after = at - start;
    assert!(after >= Duration::from_secs(11), "{after:?}");
    assert!(after < Duration::from_millis(11_100), "{after:?}");
    assert_eq!(w.live.load(Ordering::SeqCst), 0, "the stream is dropped");
}

// plan: J7
// spec: none
// The task of a connection ends when its client is gone and it has no
// stream; a response that is still held keeps it.
#[tokio::test(start_paused = true)]
async fn a_dropped_client_closes_its_connections_once_they_are_idle() {
    let (closed, mut ends) = mpsc::unbounded_channel();
    let w = world(1 << 16, move |_, _, s| {
        let closed = closed.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            let r = peer.request().await.unwrap();
            peer.send(&head(r.stream, 200, &[], false)).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            peer.send(&frame(DATA, END_STREAM, r.stream, b"ok")).await;
            closed.send(peer.drain().await).unwrap();
        }
    });
    let c = over(h2c(), &w);
    let response = send(&c, URL).await;
    drop(c);
    settle().await;
    assert_eq!(w.live.load(Ordering::SeqCst), 1);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(ends.recv().await.unwrap(), [NO_ERROR]);
    assert_eq!(w.live.load(Ordering::SeqCst), 0);
}

// --- J8: flow control, and no deadlock ----------------------------------------

/// What one stream may still be sent and what it was.
#[derive(Default)]
struct Sent {
    window: i64,
    octets: u64,
    left: u64,
}

/// What a flooding server saw.
#[derive(Default)]
struct Seen {
    pongs: AtomicUsize,
    /// `WINDOW_UPDATE` frames after the request.
    updates: AtomicUsize,
    /// Octets of frames from the first request on, both ways.
    octets: AtomicUsize,
    requests: AtomicUsize,
}

/// A server that sends each request a body of the size its path says, as fast
/// as flow control allows, the streams in turn; `sent` says how far it got.
/// It sends a PING whenever it is stuck.
async fn flooding(io: DuplexStream, sent: Arc<Mutex<Vec<u64>>>, seen: Arc<Seen>) {
    let mut peer = Peer::accept(io, &[]).await;
    let mut streams: std::collections::BTreeMap<u32, Sent> = Default::default();
    let mut connection: i64 = 65_535;
    let mut initial: i64 = 65_535;
    let chunk = vec![7; 16_384];
    let mut pinged = false;
    loop {
        // What has arrived, without waiting while something can be sent.
        let can = |s: &Sent| s.window > 0 && s.left > 0;
        let ready = connection > 0 && streams.values().any(can);
        let next = if ready {
            match peer.frames.try_recv() {
                Ok(f) => Some(Some(f)),
                Err(mpsc::error::TryRecvError::Empty) => None,
                Err(mpsc::error::TryRecvError::Disconnected) => Some(None),
            }
        } else {
            if !pinged && !streams.is_empty() {
                pinged = true;
                peer.send(&frame(PING, 0, 0, &[1; 8])).await;
                peer.send(&frame(SETTINGS, 0, 0, &[])).await;
            }
            Some(peer.frames.recv().await)
        };
        match next {
            Some(None) => return,
            Some(Some(f)) => {
                if f.kind == HEADERS {
                    seen.requests.fetch_add(1, Ordering::SeqCst);
                }
                if seen.requests.load(Ordering::SeqCst) == 1 {
                    seen.octets.fetch_add(9 + f.payload.len(), Ordering::SeqCst);
                    seen.updates
                        .fetch_add(usize::from(f.kind == WINDOW_UPDATE), Ordering::SeqCst);
                }
                match f.kind {
                    SETTINGS if f.flags & ACK == 0 => {
                        for p in f.payload.chunks(6) {
                            if u16::from_be_bytes([p[0], p[1]]) == INITIAL_WINDOW_SIZE {
                                initial = i64::from(u32::from_be_bytes(p[2..].try_into().unwrap()));
                            }
                        }
                        peer.send(&frame(SETTINGS, ACK, 0, &[])).await;
                    }
                    PING if f.flags & ACK != 0 => {
                        seen.pongs.fetch_add(1, Ordering::SeqCst);
                    }
                    WINDOW_UPDATE => {
                        pinged = false;
                        if f.stream == 0 {
                            connection += i64::from(f.u32());
                        } else if let Some(s) = streams.get_mut(&f.stream) {
                            s.window += i64::from(f.u32());
                        }
                    }
                    RST_STREAM => {
                        streams.remove(&f.stream);
                    }
                    HEADERS => {
                        let r = peer.decode(&f);
                        let left = r.path[1..].parse().unwrap();
                        let response = head(r.stream, 200, &[], false);
                        if seen.requests.load(Ordering::SeqCst) == 1 {
                            seen.octets.fetch_add(response.len(), Ordering::SeqCst);
                        }
                        peer.send(&response).await;
                        pinged = false;
                        streams.insert(
                            r.stream,
                            Sent {
                                window: initial,
                                octets: 0,
                                left,
                            },
                        );
                    }
                    _ => {}
                }
            }
            None => {}
        }
        let mut out = Vec::new();
        for (id, s) in &mut streams {
            let n = (s.left as i64).min(s.window).min(connection).min(16_384);
            if n <= 0 {
                continue;
            }
            connection -= n;
            s.window -= n;
            s.left -= n as u64;
            s.octets += n as u64;
            let flags = if s.left == 0 { END_STREAM } else { 0 };
            out.extend(frame(DATA, flags, *id, &chunk[..n as usize]));
            let at = (*id as usize - 1) / 2;
            let mut sent = sent.lock();
            if sent.len() <= at {
                sent.resize(at + 1, 0);
            }
            sent[at] = s.octets;
        }
        if !out.is_empty() {
            if seen.requests.load(Ordering::SeqCst) == 1 {
                seen.octets.fetch_add(out.len(), Ordering::SeqCst);
            }
            peer.send(&out).await;
        }
    }
}

const MIB: u64 = 1 << 20;

// plan: J8
// plan: H9
// spec: RFC9113:5.2.1:4
// spec: RFC9113:5.2.2:4
// spec: RFC9113:6.7:2
// spec: RFC9113:6.5.3:2
// RFC 9113, 5.2: a reader that stops makes the server stop after one stream
// window (16 MiB); the others go on until the connection window (64 MiB) is
// used. The connection still answers PING and SETTINGS, and a reader that
// resumes gets every octet.
#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_holds_back_only_its_own_stream() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::new(Seen::default());
    let (s, p) = (sent.clone(), seen.clone());
    let w = world(1 << 18, move |_, _, io| flooding(io, s.clone(), p.clone()));
    let c = over(h2c(), &w);
    let url = |n: u64| format!("http://127.0.0.1:1/{n}");

    let stalled = send(&c, &url(20 * MIB)).await;
    settle().await;
    assert_eq!(sent.lock()[0], 16 * MIB, "one stream window");

    // Another stream carries more than the connection window.
    let mut other = send(&c, &url(100 * MIB)).await;
    let mut got = 0;
    while let Some(piece) = other.chunk().await.unwrap() {
        got += piece.len() as u64;
    }
    assert_eq!(got, 100 * MIB);
    assert_eq!(sent.lock()[0], 16 * MIB);

    // Four more stalled streams of 16 MiB each do not all fit: together with
    // the first they use what is left of the connection window, of which up
    // to half may still be owed for what the other stream read.
    let mut held = vec![stalled];
    for _ in 0..4 {
        held.push(send(&c, &url(20 * MIB)).await);
        settle().await;
    }
    let total: u64 = [0, 2, 3, 4, 5]
        .iter()
        .map(|&i| sent.lock().get(i).copied().unwrap_or(0))
        .sum();
    assert!((32 * MIB..=64 * MIB).contains(&total), "{total}");
    assert!(seen.pongs.load(Ordering::SeqCst) > 0, "PING is answered");

    for mut response in held {
        let mut got = 0;
        while let Some(piece) = response.chunk().await.unwrap() {
            assert!(piece.iter().all(|&b| b == 7));
            got += piece.len() as u64;
        }
        assert_eq!(got, 20 * MIB);
    }
}

// plan: J8
// spec: RFC9113:6.7:2
// spec: RFC9113:6.5.3:2
// Forty PINGs and forty SETTINGS in one read fill the queue of answers: the
// driver writes them before it reads on, and then delivers what follows.
#[tokio::test(start_paused = true)]
async fn a_full_queue_of_answers_is_written_before_more_is_read() {
    let w = world(1 << 16, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        let r = peer.request().await.unwrap();
        let mut out = Vec::new();
        for _ in 0..200 {
            out.extend(frame(PING, 0, 0, &[2; 8]));
            out.extend(frame(SETTINGS, 0, 0, &[]));
        }
        out.extend(head(r.stream, 200, &[], true));
        peer.send(&out).await;
        let (mut pings, mut settings) = (0, 0);
        while pings < 200 || settings < 200 {
            let f = peer.frames.recv().await.unwrap();
            assert_ne!(f.kind, GOAWAY, "{f:?}");
            pings += u32::from(f.kind == PING && f.flags & ACK != 0);
            settings += u32::from(f.kind == SETTINGS && f.flags & ACK != 0);
        }
        peer.drain().await;
    });
    let c = over(h2c(), &w);
    assert_eq!(get(&c, URL).await.unwrap(), "");
}

// plan: I11
// spec: none
// Plan 7.7, rule 2: above the limit of read buffers kept alive by unread
// data, the oldest stream's data is copied out. Nothing is lost by it.
#[tokio::test(start_paused = true)]
async fn data_that_is_copied_out_of_the_read_buffers_arrives_intact() {
    let w = world(1 << 18, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        let mut ids = Vec::new();
        for _ in 0..4 {
            let id = peer.request().await.unwrap().stream;
            peer.send(&head(id, 200, &[], false)).await;
            ids.push(id);
        }
        for round in 0..64u8 {
            for (i, &id) in ids.iter().enumerate() {
                let fill = round.wrapping_mul(4).wrapping_add(i as u8);
                peer.send(&frame(DATA, 0, id, &[fill; 8192])).await;
            }
        }
        for &id in &ids {
            peer.send(&frame(DATA, END_STREAM, id, &[])).await;
        }
        peer.drain().await;
    });
    let options = Options {
        buffers: 2,
        ..Options::default()
    };
    let c = with_options(h2c(), &w, options);
    let mut all = Vec::new();
    for _ in 0..4 {
        all.push(send(&c, URL).await);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    for (i, response) in all.into_iter().enumerate() {
        let body = response.bytes().await.unwrap();
        assert_eq!(body.len(), 64 * 8192, "{i}");
        for (round, piece) in body.chunks(8192).enumerate() {
            let fill = (round as u8).wrapping_mul(4).wrapping_add(i as u8);
            assert!(piece.iter().all(|&b| b == fill), "{i} {round}");
        }
    }
}

// plan: F1
// spec: RFC9113:6.9:7
// The counted costs of a large response read without pause, and of a ranged
// read of 8 MiB: how often the window is given back, and how many octets go
// over the connection for 1,000 that reach the caller (plan section 5).
#[tokio::test(start_paused = true)]
async fn a_large_response_costs_as_recorded() {
    for (octets, updates) in [(64 * MIB, true), (8 * MIB, false)] {
        let seen = Arc::new(Seen::default());
        let s = seen.clone();
        let w = world(1 << 22, move |_, _, io| {
            flooding(io, Arc::default(), s.clone())
        });
        let c = over(h2c(), &w);
        let mut response = send(&c, &format!("http://127.0.0.1:1/{octets}")).await;
        let mut got = 0;
        while let Some(piece) = response.chunk().await.unwrap() {
            got += piece.len() as u64;
        }
        assert_eq!(got, octets);
        settle().await;
        if updates {
            gate(
                "http2.download.64mib.window_updates",
                seen.updates.load(Ordering::SeqCst) as u64,
            );
        } else {
            let wire = seen.octets.load(Ordering::SeqCst) as u64;
            gate(
                "http2.read_range.8mib.wire_bytes_per_1000",
                (wire * 1000).div_ceil(octets),
            );
        }
    }
}

// --- J9 and cancellation ----------------------------------------------------

// plan: J9
// plan: F2
// spec: RFC9113:5.1.2:1
// Dropping a response resets its stream with CANCEL and frees the slot.
#[tokio::test(start_paused = true)]
async fn a_dropped_response_resets_its_stream_and_frees_the_slot() {
    let (reset, mut resets) = mpsc::unbounded_channel();
    let w = world(1 << 16, move |_, _, s| {
        let reset = reset.clone();
        async move {
            let mut peer = Peer::accept(s, &[(MAX_CONCURRENT_STREAMS, 1)]).await;
            while let Some(f) = peer.event().await {
                if f.kind == RST_STREAM {
                    reset.send((f.stream, f.code())).unwrap();
                } else if f.kind == HEADERS {
                    let r = peer.decode(&f);
                    let end = r.path == "/whole";
                    peer.send(&head(r.stream, 200, &[], end)).await;
                }
            }
        }
    });
    let c = over(h2c(), &w);
    let held = send(&c, URL).await;
    settle().await;
    let second = spawn_get(&c, "http://127.0.0.1:1/whole");
    settle().await;
    assert!(!second.is_finished(), "the one slot is taken");
    drop(held);
    assert_eq!(second.await.unwrap().unwrap(), "");
    assert_eq!(resets.recv().await, Some((1, CANCEL)));
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

// plan: J9
// spec: RFC9113:5.2.1:4
// spec: RFC9113:6.9:7
// What a dropped response held of the connection window is given back: more
// is dropped unread, one after another, than the window holds.
#[tokio::test(start_paused = true)]
async fn dropped_responses_give_back_the_connection_window() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let s = sent.clone();
    let w = world(1 << 18, move |_, _, io| {
        flooding(io, s.clone(), Arc::default())
    });
    let c = over(h2c(), &w);
    let url = format!("http://127.0.0.1:1/{}", 20 * MIB);
    for i in 0..10 {
        let mut response = send(&c, &url).await;
        // Some of it read, the rest of a window waiting.
        read(&mut response, MIB as usize).await;
        settle().await;
        assert!(sent.lock()[i] >= 16 * MIB, "{i}: {}", sent.lock()[i]);
        drop(response);
    }
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

/// Answer every request with its own path, as `tests_sim::echo` does, with
/// pauses between the head and each part of the body.
async fn slow_echo(io: DuplexStream) {
    let pause = || tokio::time::sleep(Duration::from_millis(2));
    let mut peer = Peer::accept(io, &[(MAX_CONCURRENT_STREAMS, 1)]).await;
    let mut paths = std::collections::HashMap::new();
    while let Some(f) = peer.event().await {
        let done = match f.kind {
            HEADERS => {
                let r = peer.decode(&f);
                paths.insert(r.stream, r.path);
                r.end.then_some(r.stream)
            }
            DATA => (f.flags & END_STREAM != 0).then_some(f.stream),
            RST_STREAM => {
                paths.remove(&f.stream);
                None
            }
            _ => None,
        };
        let Some(id) = done else { continue };
        let Some(path) = paths.remove(&id) else {
            continue;
        };
        let (a, b) = path.split_at(path.len() / 2);
        pause().await;
        peer.send(&head(id, 200, &[], false)).await;
        pause().await;
        peer.send(&frame(DATA, 0, id, a.as_bytes())).await;
        pause().await;
        peer.send(&frame(DATA, END_STREAM, id, b.as_bytes())).await;
    }
}

// plan: F6
// plan: J9
// spec: none
// A request and its response dropped at every await point: the permit is
// free again, the next request gets the one stream the server allows and its
// own response, and no connection outlives the client.
#[tokio::test(start_paused = true)]
async fn a_request_over_http2_dropped_anywhere_leaves_nothing_behind() {
    for (upload, warm) in [(false, false), (false, true), (true, false), (true, true)] {
        let shape = Shape {
            name: "h2",
            origin: "http://127.0.0.1:1",
            upload,
            chunked_response: false,
            warm,
        };
        let polls = dropped_everywhere(
            shape,
            || HttpConfig {
                http2_prior_knowledge: true,
                ..config()
            },
            || world(1 << 16, |_, _, s| slow_echo(s)),
        )
        .await;
        assert!(polls > 3, "{polls}");
    }
}

// --- J14: waiting ------------------------------------------------------------

// plan: J14
// spec: RFC9113:5.1.2:1
// Waiting for a stream slot that never frees, also with a limit of 0, and for
// a handshake that never ends, fails as a timeout after `read_timeout`.
#[tokio::test(start_paused = true)]
async fn waiting_ends_with_the_read_timeout() {
    const WAIT: Duration = Duration::from_secs(3);
    let cfg = || HttpConfig {
        read_timeout: Some(WAIT),
        ..h2c()
    };
    for limit in [0, 1] {
        let w = world(1 << 16, move |_, _, s| async move {
            let mut peer = Peer::accept(s, &[(MAX_CONCURRENT_STREAMS, limit)]).await;
            peer.drain().await;
        });
        let c = over(cfg(), &w);
        if limit == 0 {
            // The SETTINGS have to be known: a first request may go before.
            let _ = get(&c, URL).await;
        }
        let start = Instant::now();
        let all: Vec<_> = (0..3).map(|_| spawn_get(&c, URL)).collect();
        for one in all {
            let e = one.await.unwrap().unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Timeout, "{limit}: {e}");
        }
        let waited = since(start);
        assert!(
            waited < WAIT + Duration::from_millis(100),
            "{limit}: {waited:?}"
        );
        assert_eq!(w.dialed.load(Ordering::SeqCst), 1, "{limit}");
    }

    // A TLS handshake that no one answers.
    let w = world(1 << 16, |_, _, mut s| async move {
        let _ = s.read_to_end(&mut Vec::new()).await;
    });
    let dir = tempfile::tempdir().unwrap();
    let c = over(
        HttpConfig {
            read_timeout: Some(WAIT),
            connect_timeout: None,
            max_connections_per_host: 8,
            initial_connections_per_host: 8,
            ca_bundle: trusting(&dir).ca_bundle,
            ..config()
        },
        &w,
    );
    let start = Instant::now();
    let all: Vec<_> = (0..3)
        .map(|_| spawn_get(&c, "https://localhost:1/x"))
        .collect();
    for one in all {
        let e = one.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    }
    assert!(since(start) < WAIT + Duration::from_millis(100));
}

// plan: J14
// spec: RFC9113:5.1.2:1
// The twin of `tests/baseline/connections.rs`
// `a_wait_for_a_stream_slot_ends_with_the_read_timeout`, which records that
// today's client opens the waiting request's stream and resets it: ours
// sends nothing for it.
#[tokio::test(start_paused = true)]
async fn a_request_that_waited_for_a_slot_leaves_no_trace_on_the_wire() {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let log = frames.clone();
    let w = world(1 << 16, move |_, _, s| {
        let log = log.clone();
        async move {
            let mut peer = Peer::accept(s, &[(MAX_CONCURRENT_STREAMS, 1)]).await;
            while let Some(f) = peer.event().await {
                log.lock().push((f.kind, f.stream));
                if f.kind == HEADERS {
                    peer.send(&head(f.stream, 200, &[], false)).await;
                }
            }
        }
    });
    let c = over(
        HttpConfig {
            read_timeout: Some(Duration::from_secs(100)),
            ..h2c()
        },
        &w,
    );
    let held = send(&c, URL).await;
    let e = get(&c, URL).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    drop(held);
    settle().await;
    assert_eq!(frames.lock()[..], [(HEADERS, 1), (RST_STREAM, 1)]);
}

// plan: J14
// spec: none
// Plan 7.10: when a stream slot frees, the longest waiter gets it.
#[tokio::test(start_paused = true)]
async fn a_free_slot_goes_to_the_longest_waiter() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let log = order.clone();
    let w = world(1 << 16, move |_, _, s| {
        let log = log.clone();
        async move {
            let mut peer = Peer::accept(s, &[(MAX_CONCURRENT_STREAMS, 1)]).await;
            while let Some(r) = peer.request().await {
                log.lock().push(r.path.clone());
                tokio::time::sleep(Duration::from_secs(1)).await;
                peer.ok(r.stream, b"").await;
            }
        }
    });
    let c = over(h2c(), &w);
    get(&c, "http://127.0.0.1:1/first").await.unwrap();
    let mut all = Vec::new();
    for i in 0..6 {
        all.push(spawn_get(&c, &format!("http://127.0.0.1:1/{i}")));
        settle().await;
    }
    for one in all {
        one.await.unwrap().unwrap();
    }
    assert_eq!(order.lock()[1..], ["/0", "/1", "/2", "/3", "/4", "/5"]);
}

// --- uploads that are not read ------------------------------------------------

/// An upload larger than the window of a server that answers `reply` to its
/// head and reads nothing of it. What the client did to the stream.
async fn answered_early(
    reply: fn(u32) -> Vec<u8>,
) -> (Result<(u16, Bytes), Error>, Vec<(u8, u32)>) {
    let did = Arc::new(Mutex::new(Vec::new()));
    let log = did.clone();
    let w = world(1 << 18, move |_, _, s| {
        let log = log.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            let r = peer.request().await.unwrap();
            settle().await;
            peer.send(&reply(r.stream)).await;
            while let Some(f) = peer.event().await {
                if f.kind == RST_STREAM {
                    log.lock().push((f.kind, f.code()));
                }
            }
        }
    });
    let c = over(h2c(), &w);
    let put = Request::put(URL)
        .unwrap()
        .body(Bytes::from(vec![1; 1 << 20]));
    let out = async {
        let r = c.send(put).await?;
        Ok::<_, Error>((r.status().as_u16(), r.bytes().await?))
    }
    .await;
    settle().await;
    let did = did.lock().clone();
    (out, did)
}

// plan: F8
// plan: H8
// spec: RFC9113:8.1:11
// spec: RFC9113:6.4:5
// RFC 9113, 8.1: a server may answer before it has read the request and ask
// for the upload to stop with RST_STREAM(NO_ERROR); the response stands. A
// status of 300 or above ends the upload as well. A reset with another code
// is an error.
#[tokio::test(start_paused = true)]
async fn an_upload_stops_on_an_early_response() {
    fn stopped(id: u32) -> Vec<u8> {
        let mut out = head(id, 200, &[], true);
        out.extend(rst(id, NO_ERROR));
        out
    }
    let (out, _) = answered_early(stopped).await;
    assert_eq!(out.unwrap(), (200, Bytes::new()));

    let (out, did) = answered_early(|id| head(id, 413, &[], true)).await;
    assert_eq!(out.unwrap_err().http_status(), Some(413));
    assert_eq!(did, [(RST_STREAM, CANCEL)], "the rest is not wanted");

    let (out, _) = answered_early(|id| rst(id, CANCEL)).await;
    assert_connection_error(&out.unwrap_err());
}

// plan: D6
// spec: none
// The content that does not have its declared length fails its own request,
// as over HTTP/1.1.
#[tokio::test(start_paused = true)]
async fn a_body_that_is_shorter_than_declared_fails_its_request_only() {
    let w = world(1 << 16, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        while let Some(f) = peer.event().await {
            if f.kind == HEADERS && f.flags & END_STREAM != 0 {
                peer.ok(f.stream, b"ok").await;
            }
        }
    });
    let c = over(h2c(), &w);
    let short = futures::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"abc"))]);
    let put = Request::put(URL)
        .unwrap()
        .body(RequestBody::stream(short, Some(4)));
    let e = c.send(put).await.map(drop).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io, "{e}");
    assert!(!e.is_retryable(), "{e}");
    assert_eq!(get(&c, URL).await.unwrap(), "ok");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

// plan: D6
// spec: none
// An upload that the server's window stops and a response body that stops
// coming end with the read timeout, and their streams are reset.
#[tokio::test(start_paused = true)]
async fn a_stalled_upload_and_a_stalled_download_end_with_the_read_timeout() {
    let (reset, mut resets) = mpsc::unbounded_channel();
    let w = world(1 << 18, move |_, _, s| {
        let reset = reset.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            while let Some(f) = peer.event().await {
                if f.kind == RST_STREAM {
                    reset.send((f.stream, f.code())).unwrap();
                } else if f.kind == HEADERS && peer.decode(&f).method == "GET" {
                    let mut out = head(f.stream, 200, &[], false);
                    out.extend(frame(DATA, 0, f.stream, b"part"));
                    peer.send(&out).await;
                }
            }
        }
    });
    let c = over(
        HttpConfig {
            read_timeout: Some(Duration::from_secs(5)),
            ..h2c()
        },
        &w,
    );
    let start = Instant::now();
    let put = Request::put(URL)
        .unwrap()
        .body(Bytes::from(vec![1; 1 << 20]));
    let e = c.send(put).await.map(drop).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    assert_eq!(resets.recv().await, Some((1, CANCEL)));
    let mut response = send(&c, URL).await;
    assert_eq!(read(&mut response, 4).await, b"part");
    let e = response.chunk().await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    drop(response);
    assert_eq!(resets.recv().await, Some((3, CANCEL)));
    assert!(since(start) < Duration::from_secs(11));
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

// --- redirects ------------------------------------------------------------------

// plan: E5
// spec: none
// A redirect over HTTP/2 is followed on the same connection.
#[tokio::test(start_paused = true)]
async fn a_redirect_is_followed_over_http2() {
    let w = world(1 << 16, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        while let Some(r) = peer.request().await {
            if r.path == "/x" {
                let to = [("location", "/y")];
                peer.send(&head(r.stream, 307, &to, true)).await;
            } else {
                let body = format!("{} {}", r.method, r.path);
                peer.ok(r.stream, body.as_bytes()).await;
            }
        }
    });
    let c = over(h2c(), &w);
    let response = send(&c, URL).await;
    assert_eq!(response.url().path(), "/y");
    assert_eq!(response.bytes().await.unwrap(), "GET /y");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

// spec: RFC9110:6.2:4 RFC9110:7.6.1:4 RFC9110:2.2:4 RFC9110:5.3:4
// spec: RFC9110:10.1.3:5 RFC9110:10.1.5:1 RFC9110:12.5.4:3 RFC9110:16:1
// spec: RFC9110:4.1:13 RFC9110:15.4:5
// RFC 9110, 6.2: over HTTP/2 the control data goes in pseudo-header fields.
// Every request the client makes of itself, before and after a redirect, has
// these and the fields named here, each once, and none that is about a
// connection (7.6.1); the rest means what it means over HTTP/1.1 (16). The
// path and the `Location` are of 8000 octets (4.1).
#[tokio::test(start_paused = true)]
async fn every_request_over_http2_has_the_fields_it_may_have() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let w = world(1 << 16, move |_, _, s| {
        let log = log.clone();
        async move {
            let mut peer = Peer::accept(s, &[]).await;
            while let Some(r) = peer.request().await {
                let id = r.stream;
                if r.path.starts_with("/a") {
                    // Not indexed, and too long for the length octet of `head`.
                    let to = format!("/{}", "b".repeat(7999));
                    let mut block = vec![0, 7];
                    block.extend_from_slice(b":status\x03307");
                    block.extend_from_slice(b"\x00\x08location\x7f");
                    let mut rest = to.len() - 127;
                    while rest > 127 {
                        block.push(u8::try_from(rest % 128).unwrap() | 128);
                        rest /= 128;
                    }
                    block.push(u8::try_from(rest).unwrap());
                    block.extend_from_slice(to.as_bytes());
                    let out = frame(HEADERS, END_HEADERS | END_STREAM, id, &block);
                    peer.send(&out).await;
                } else if r.method == "HEAD" {
                    peer.send(&head(id, 200, &[], true)).await;
                } else {
                    peer.ok(id, b"ok").await;
                }
                log.lock().push(r);
            }
        }
    });
    let agent = concat!("fsfast/", env!("CARGO_PKG_VERSION"));
    let path = |c: &str| format!("/{}", c.repeat(7999));
    for no_pool in [false, true] {
        let mut cfg = h2c();
        if no_pool {
            cfg.pool_max_idle_per_host = 0;
        }
        let c = over(cfg, &w);
        for method in [
            "GET", "HEAD", "DELETE", "PUT", "POST", "PATCH", "OPTIONS", "TRACE",
        ] {
            for content in [false, true] {
                if content && matches!(method, "OPTIONS" | "TRACE") {
                    continue;
                }
                seen.lock().clear();
                let m = crate::Method::from_bytes(method.as_bytes()).unwrap();
                let mut req =
                    Request::new(m, &format!("http://10.0.0.1:81{}#f", path("a"))).unwrap();
                if content {
                    req = req.body(RequestBody::Bytes(Bytes::from_static(b"abc")));
                }
                let got = c.send(req).await.unwrap();
                assert_eq!(got.url().path(), path("b"));
                let length = match (content, method) {
                    (true, _) => Some("3"),
                    (false, "PUT" | "POST" | "PATCH") => Some("0"),
                    _ => None,
                };
                let seen = seen.lock();
                assert_eq!(seen.len(), 2);
                for (r, path) in seen.iter().zip([path("a"), path("b")]) {
                    let mut want = vec![
                        (":authority", "10.0.0.1:81"),
                        (":method", method),
                        (":path", path.as_str()),
                        (":scheme", "http"),
                        ("accept", "*/*"),
                        ("user-agent", agent),
                    ];
                    want.extend(length.map(|n| ("content-length", n)));
                    want.sort_unstable();
                    let mut have: Vec<_> = (r.fields.iter())
                        .map(|(n, v)| (n.as_str(), v.as_str()))
                        .collect();
                    have.sort_unstable();
                    assert_eq!(have, want, "{method} {content}");
                }
            }
        }
    }
}

// --- J10: nothing copied --------------------------------------------------------

/// The buffers of each write, as addresses and lengths.
type Writes = Arc<Mutex<Vec<Vec<(usize, usize)>>>>;

/// A stream that notes the buffers it is asked to write.
struct Noting {
    stream: DuplexStream,
    writes: Writes,
}

impl AsyncRead for Noting {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Noting {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[io::IoSlice::new(buf)])
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let all: Vec<u8> = bufs.iter().flat_map(|b| b.iter().copied()).collect();
        let n = std::task::ready!(Pin::new(&mut self.stream).poll_write(cx, &all))?;
        let noted = bufs.iter().map(|b| (b.as_ptr() as usize, b.len()));
        self.writes.lock().push(noted.collect());
        Poll::Ready(Ok(n))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

struct NotingDial(Writes);

impl Dial for NotingDial {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let writes = self.0.clone();
        Box::pin(async move {
            let (stream, theirs) = tokio::io::duplex(1 << 20);
            tokio::spawn(async move {
                let mut peer = Peer::accept(theirs, &[]).await;
                while let Some(f) = peer.event().await {
                    if f.kind == DATA && f.flags & END_STREAM != 0 {
                        // Two frames that fit one read.
                        let mut out = head(f.stream, 200, &[], false);
                        out.extend(frame(DATA, 0, f.stream, &[1; 5000]));
                        out.extend(frame(DATA, END_STREAM, f.stream, &[2; 5000]));
                        peer.send(&out).await;
                    }
                }
            });
            Ok(Box::new(Noting { stream, writes }) as Box<dyn Stream>)
        })
    }
}

// plan: J10
// spec: none
// The octets of a request body are written from the caller's buffer, each
// frame's header with them in one write, and DATA payloads reach the caller
// as slices of the read buffer.
#[tokio::test(start_paused = true)]
async fn bodies_are_not_copied() {
    let writes = Writes::default();
    let c = build(h2c(), "native", Some(Arc::new(NotingDial(writes.clone()))));
    let body = Bytes::from(vec![3; 40_000]);
    let start = body.as_ptr() as usize;
    let put = Request::put(URL).unwrap().body(body.clone());
    let mut response = c.send(put).await.unwrap();
    let mut at = start;
    for write in writes.lock().iter() {
        for (i, &(ptr, len)) in write.iter().enumerate() {
            if ptr == at && at < start + body.len() {
                at += len;
                assert_eq!(write[i - 1].1, 9, "the frame header is with it");
            }
        }
    }
    assert_eq!(at, start + body.len(), "{:?}", writes.lock());

    let first = response.chunk().await.unwrap().unwrap();
    let second = response.chunk().await.unwrap().unwrap();
    assert_eq!((first.len(), second.len()), (5000, 5000));
    assert_eq!(second.as_ptr() as usize, first.as_ptr() as usize + 5000 + 9);
}

// --- how HTTP/2 is chosen, and what is sent over it ----------------------------

/// A dialer that records the port and hands every connection to TLS servers
/// that offer `alpn` in turn: the last is offered to all later ones. They
/// record the ALPN list of each ClientHello and the head of each request.
#[derive(Default)]
struct Negotiation {
    ports: Vec<u16>,
    offered: Vec<Vec<Vec<u8>>>,
    heads: Vec<String>,
}

fn negotiating(alpn: &'static [&'static [&'static [u8]]]) -> (Arc<World>, Arc<Mutex<Negotiation>>) {
    let seen = Arc::new(Mutex::new(Negotiation::default()));
    let log = seen.clone();
    let w = world(1 << 16, move |n, addr: SocketAddr, s| {
        let log = log.clone();
        async move {
            log.lock().ports.push(addr.port());
            let choice = alpn[n.min(alpn.len() - 1)];
            let start = tokio_rustls::LazyConfigAcceptor::new(Default::default(), s);
            let Ok(start) = start.await else { return };
            let offered = start.client_hello().alpn().into_iter().flatten();
            log.lock()
                .offered
                .push(offered.map(<[u8]>::to_vec).collect());
            let Ok(mut tls) = start.into_stream(server_config(choice)).await else {
                return;
            };
            if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                let mut peer = Peer::accept(tls, &[]).await;
                while let Some(r) = peer.request().await {
                    log.lock().heads.push("h2".to_owned());
                    peer.ok(r.stream, b"").await;
                    if n == 0 && alpn.len() > 1 {
                        peer.send(&goaway(r.stream, NO_ERROR)).await;
                    }
                }
            } else {
                while let Some(head) = request(&mut tls).await {
                    log.lock().heads.push(head);
                    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                    if tls.write_all(reply).await.is_err() {
                        return;
                    }
                }
            }
        }
    });
    (w, seen)
}

fn trusted(dir: &tempfile::TempDir) -> HttpConfig {
    HttpConfig {
        ca_bundle: trusting(dir).ca_bundle,
        ..config()
    }
}

// plan: E4
// spec: RFC9112:12.4:1 RFC9110:6.2:5 RFC9110:6.2:7
// spec: RFC9113:3:1
// spec: RFC9113:3.1:1 RFC9113:3.1:2 RFC9113:3.2:1 RFC9113:3.2:2
// spec: RFC9113:3.1:3 RFC9113:3.1:4 RFC9113:11:1 RFC9113:12.2:6
// spec: RFC9113:10.2:1
// RFC 9113, 3.2: the ClientHello offers "h2" and "http/1.1", never "h2c", and
// HTTP/2 is spoken exactly when the server selects "h2". No request asks for
// an upgrade. The ports are those of HTTP.
#[tokio::test(start_paused = true)]
async fn alpn_decides_the_protocol_over_tls() {
    let dir = tempfile::tempdir().unwrap();
    const H2: &[&[&[u8]]] = &[&[b"h2"]];
    const HTTP11: &[&[&[u8]]] = &[&[b"http/1.1"]];
    const NONE: &[&[&[u8]]] = &[&[]];
    for (alpn, version) in [
        (H2, Version::HTTP_2),
        (HTTP11, Version::HTTP_11),
        (NONE, Version::HTTP_11),
    ] {
        let (w, seen) = negotiating(alpn);
        let c = over(trusted(&dir), &w);
        let r = send(&c, "https://localhost/x").await;
        assert_eq!(r.version(), version);
        let seen = seen.lock();
        assert_eq!(seen.ports, [443]);
        assert_eq!(seen.offered, [[b"h2".to_vec(), b"http/1.1".to_vec()]]);
        for head in &seen.heads {
            let head = head.to_ascii_lowercase();
            assert!(!head.contains("upgrade") && !head.contains("http2-settings"));
        }
    }
    const BOTH: &[&[&[u8]]] = &[&[b"h2", b"http/1.1"]];
    let (w, seen) = negotiating(BOTH);
    let cfg = HttpConfig {
        http2: false,
        ..trusted(&dir)
    };
    let r = send(&over(cfg, &w), "https://localhost/x").await;
    assert_eq!(r.version(), Version::HTTP_11);
    assert_eq!(seen.lock().offered, [[b"http/1.1".to_vec()]]);
    // Prior knowledge offers "h2" alone and does not speak it unasked.
    let (w, seen) = negotiating(NONE);
    let cfg = HttpConfig {
        http2_prior_knowledge: true,
        ..trusted(&dir)
    };
    let c = over(cfg, &w);
    let out = get(&c, "https://localhost/x").await;
    settle().await;
    assert_eq!(seen.lock().offered[0], [b"h2".to_vec()]);
    // The preface goes out only because the user said the server speaks it,
    // and a server that does not is not spoken HTTP/1.1 to.
    assert!(out.is_err());
    assert!(seen.lock().heads[0].starts_with("PRI "));
}

// spec: RFC9113:3.3:4
// RFC 9113, 3.3: what one connection negotiated says nothing about the next.
#[tokio::test(start_paused = true)]
async fn the_protocol_is_decided_for_each_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (w, _) = negotiating(&[&[b"h2"], &[b"http/1.1"]]);
    let c = over(trusted(&dir), &w);
    let versions = [send(&c, "https://localhost/1").await.version(), {
        settle().await;
        send(&c, "https://localhost/2").await.version()
    }];
    assert_eq!(versions, [Version::HTTP_2, Version::HTTP_11]);
}

// plan: H12
// spec: RFC9113:3:2 RFC9113:3.3:1 RFC9113:10.2:2
// spec: RFC9113:8.3.1:19 RFC9113:12.2:4 RFC9113:12.2:7
// RFC 9113, 3.3: with prior knowledge a clear-text connection begins with the
// preface; without it, with HTTP/1.1. An empty path is "/", no `host` goes
// with `:authority`, and no priority is sent.
// OPTIONS on an empty path is sent with "/" as well: a `Url` does not keep
// it apart from "/", so the "*" of RFC 9113 is not sent (the deviation).
#[tokio::test(start_paused = true)]
async fn cleartext_http2_is_prior_knowledge_only() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let w = world(1 << 16, move |_, addr: SocketAddr, mut s| {
        let log = log.clone();
        async move {
            let mut first = [0; 1];
            s.read_exact(&mut first).await.unwrap();
            if first == *b"G" {
                log.lock().push(format!("HTTP/1.1 {}", addr.port()));
                return;
            }
            let mut preface = [0; 23];
            s.read_exact(&mut preface).await.unwrap();
            assert_eq!(&preface, b"RI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            let mut frame_head = [0; 9];
            s.write_all(&frame(SETTINGS, 0, 0, &[])).await.unwrap();
            loop {
                if s.read_exact(&mut frame_head).await.is_err() {
                    return;
                }
                let length = [0, frame_head[0], frame_head[1], frame_head[2]];
                let mut payload = vec![0; u32::from_be_bytes(length) as usize];
                s.read_exact(&mut payload).await.unwrap();
                assert_ne!(frame_head[3], 2, "a PRIORITY frame");
                if frame_head[3] != HEADERS {
                    continue;
                }
                assert_eq!(frame_head[4] & 0x20, 0, "the PRIORITY flag");
                Decoder::default()
                    .decode(&Bytes::from(payload), |field| {
                        let name = String::from_utf8_lossy(&field.name).into_owned();
                        assert_ne!(name, "host");
                        if name.starts_with(':') {
                            let value = String::from_utf8_lossy(&field.value);
                            log.lock().push(format!("{name} {value}"));
                        }
                    })
                    .unwrap();
                log.lock().push(format!("port {}", addr.port()));
                return;
            }
        }
    });
    let _ = over(config(), &w)
        .send(Request::get("http://127.0.0.1").unwrap())
        .await;
    assert_eq!(seen.lock()[..], ["HTTP/1.1 80"]);
    seen.lock().clear();
    let _ = over(h2c(), &w)
        .send(Request::get("http://127.0.0.1").unwrap())
        .await;
    assert_eq!(
        seen.lock()[..],
        [
            ":method GET",
            ":scheme http",
            ":authority 127.0.0.1",
            ":path /",
            "port 80"
        ]
    );
    seen.lock().clear();
    let options = Request::new(crate::Method::OPTIONS, "http://127.0.0.1").unwrap();
    let _ = over(h2c(), &w).send(options).await;
    assert_eq!(seen.lock()[0], ":method OPTIONS");
    assert_eq!(seen.lock()[3], ":path /");
}

// spec: RFC9110:4.3.3:2
// spec: RFC9113:9.1:1 RFC9113:9.1:4 RFC9113:10.8:2
// spec: RFC9113:9.1.1:1 RFC9113:9.1.1:2 RFC9113:9.1.1:3 RFC9113:9.1.1:4
// spec: RFC9113:10.1:1
// RFC 9113, 9.1: a connection stays across requests and serves one origin:
// another name of the same address has its own, a 421 is the caller's, and a
// certificate that does not name the host is refused.
#[tokio::test(start_paused = true)]
async fn a_connection_persists_and_serves_one_origin() {
    let w = world(1 << 16, |_, _, s| async move {
        let mut peer = Peer::accept(s, &[]).await;
        while let Some(r) = peer.request().await {
            let status = if r.path == "/421" { 421 } else { 200 };
            peer.send(&head(r.stream, status, &[], true)).await;
        }
    });
    let c = over(h2c(), &w);
    get(&c, "http://127.0.0.1:1/a").await.unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
    let e = get(&c, "http://127.0.0.1:1/421").await.unwrap_err();
    assert_eq!(e.http_status(), Some(421), "{e}");
    get(&c, "http://127.0.0.1:1/b").await.unwrap();
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    get(&c, "http://localhost:1/a").await.unwrap();
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);

    let dir = tempfile::tempdir().unwrap();
    let (w, _) = negotiating(&[&[b"h2"]]);
    let c = over(trusted(&dir), &w);
    let e = get(&c, "https://127.0.0.2/x").await.unwrap_err();
    assert_eq!(e.message(), "TLS handshake failed", "{e}");
}

// spec: RFC9113:12.2:2 RFC9113:12.2:3
// RFC 9113, 9.2.2 and Appendix A: every TLS 1.2 suite of the provider the
// client is built with has an ephemeral key exchange and an AEAD cipher, so
// none of them is on the prohibited list.
#[test]
fn no_tls12_cipher_suite_offered_is_prohibited() {
    let suites = rustls::crypto::aws_lc_rs::default_provider().cipher_suites;
    let tls12: Vec<String> = suites
        .iter()
        .filter(|s| s.tls13().is_none())
        .map(|s| format!("{:?}", s.suite()))
        .collect();
    assert!(!tls12.is_empty());
    for suite in tls12 {
        assert!(suite.starts_with("TLS_ECDHE_"), "{suite}");
        assert!(
            suite.contains("_GCM_") || suite.contains("CHACHA20"),
            "{suite}"
        );
    }
}

// spec: RFC9113:9.2.3:4
// RFC 9113, 9.2.3: session tickets and a KeyUpdate in the middle of a
// response do not disturb its stream.
#[tokio::test(start_paused = true)]
async fn session_tickets_and_a_key_update_do_not_disturb_a_stream() {
    let w = world(1 << 16, |_, _, s| async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"h2"]));
        let mut tls = acceptor.accept(s).await.unwrap();
        let mut preface = [0; 24];
        tls.read_exact(&mut preface).await.unwrap();
        tls.write_all(&frame(SETTINGS, 0, 0, &[])).await.unwrap();
        loop {
            let mut h = [0; 9];
            tls.read_exact(&mut h).await.unwrap();
            let mut payload = vec![0; u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize];
            tls.read_exact(&mut payload).await.unwrap();
            if h[3] == HEADERS {
                break;
            }
        }
        let mut out = head(1, 200, &[], false);
        out.extend(frame(DATA, 0, 1, b"one"));
        tls.write_all(&out).await.unwrap();
        tls.get_mut().1.refresh_traffic_keys().unwrap();
        tls.write_all(&frame(DATA, END_STREAM, 1, b"two"))
            .await
            .unwrap();
        tls.flush().await.unwrap();
        let _ = tls.read_to_end(&mut Vec::new()).await;
    });
    let dir = tempfile::tempdir().unwrap();
    let c = over(trusted(&dir), &w);
    assert_eq!(get(&c, "https://localhost/x").await.unwrap(), "onetwo");
}

// --- a foreign server -------------------------------------------------------------

// plan: L4
// spec: none
// Bodies larger than every window, both ways at once, against axum (h2).
#[tokio::test]
async fn large_bodies_go_both_ways_against_axum() {
    let app = axum::Router::new()
        .route(
            "/x",
            axum::routing::put(|body: axum::body::Bytes| async move { body }),
        )
        .layer(axum::extract::DefaultBodyLimit::disable());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let c = build(h2c(), "native", None);
    let body = Bytes::from((0..40 * MIB).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let all = futures::stream::iter(0..4).map(|_| {
        let (c, body) = (c.clone(), body.clone());
        async move {
            let put = Request::put(&format!("http://{addr}/x")).unwrap();
            let r = c.send(put.body(body.clone())).await.unwrap();
            assert_eq!(r.version(), Version::HTTP_2);
            assert!(r.bytes().await.unwrap() == body);
        }
    });
    all.buffer_unordered(4).collect::<()>().await;
}

// --- J2: more than one connection -------------------------------------------

// plan: J2
// spec: RFC9113:5.1.2:1
// RFC 9113, 5.1.2: with `http2_connections=4` and a limit of 10 streams, a
// hundred requests use four connections, none with more than 10 streams. A
// connection opened after the first assumes the limit the others were told,
// so its server refuses nothing and no request runs out of resends.
#[tokio::test(start_paused = true)]
async fn four_connections_serve_a_hundred_requests_within_each_limit() {
    let most = Arc::new(AtomicUsize::new(0));
    let m = most.clone();
    let w = world(1 << 16, move |_, _, s| limited(s, 10, m.clone()));
    let c = over(
        HttpConfig {
            http2_connections: 4,
            ..h2c()
        },
        &w,
    );
    hundred(&c, "http://127.0.0.1:1").await;
    assert_eq!(most.load(Ordering::SeqCst), 10);
    assert_eq!(w.dialed.load(Ordering::SeqCst), 4);
    assert_eq!(c.stats().snapshot().retries, 0);
    // The four are kept, and a burst on them opens no more.
    hundred(&c, "http://127.0.0.1:1").await;
    assert_eq!(w.dialed.load(Ordering::SeqCst), 4);
}

// plan: J2
// spec: none
// Decision O4: the option is a cap. A connection more is opened only when
// every stream of the others is in use.
#[tokio::test(start_paused = true)]
async fn connections_under_the_cap_are_opened_only_when_streams_run_out() {
    for (limit, requests, dialed) in [(100, 100, 1), (30, 45, 2)] {
        let w = world(1 << 16, move |_, _, s| limited(s, limit, Arc::default()));
        let c = over(
            HttpConfig {
                http2_connections: 4,
                ..h2c()
            },
            &w,
        );
        // One request first, so that the server's limit is known.
        get(&c, URL).await.unwrap();
        let all: Vec<_> = (0..requests).map(|_| spawn_get(&c, URL)).collect();
        for one in all {
            one.await.unwrap().unwrap();
        }
        assert_eq!(w.dialed.load(Ordering::SeqCst), dialed, "limit {limit}");
    }
}

// plan: J2
// spec: none
// A cold burst on a server whose SETTINGS are slow: no connection more is
// opened before a connection has said how many streams it takes, and a new
// one is not sent more than the others were told (it would refuse them until
// no resend is left).
#[tokio::test(start_paused = true)]
async fn slow_settings_open_no_connection_without_need() {
    for (limit, requests, dialed) in [(1000, 150, 1), (10, 100, 4)] {
        let w = world(1 << 16, move |_, _, s| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            holding(s, limit, Arc::default(), Duration::from_secs(1)).await;
        });
        let c = over(
            HttpConfig {
                http2_connections: 4,
                initial_connections_per_host: 150,
                max_connections_per_host: 150,
                ..h2c()
            },
            &w,
        );
        let all: Vec<_> = (0..requests).map(|_| spawn_get(&c, URL)).collect();
        for one in all {
            one.await.unwrap().unwrap();
        }
        assert_eq!(w.dialed.load(Ordering::SeqCst), dialed, "limit {limit}");
    }
}

/// The first connection serves three streams at a time; no other is to be
/// had.
struct OneOnly(AtomicUsize);

impl Dial for OneOnly {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            if !first {
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            let (stream, theirs) = tokio::io::duplex(1 << 16);
            tokio::spawn(limited(theirs, 3, Arc::default()));
            Ok(Box::new(stream) as Box<dyn Stream>)
        })
    }
}

// spec: none
// A further connection is an extra: if it cannot be opened, the requests wait
// for streams of the one there is, and none of them fails.
#[tokio::test(start_paused = true)]
async fn a_connection_more_that_cannot_be_opened_fails_no_request() {
    let dial = Arc::new(OneOnly(AtomicUsize::new(0)));
    let c = build(
        HttpConfig {
            http2_connections: 4,
            max_retries: 0,
            ..h2c()
        },
        "native",
        Some(dial.clone()),
    );
    get(&c, URL).await.unwrap();
    let all: Vec<_> = (0..20).map(|_| spawn_get(&c, URL)).collect();
    for one in all {
        one.await.unwrap().unwrap();
    }
    let tried = dial.0.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&tried),
        "not one attempt a request: {tried}"
    );
}

// --- O3 (b): the cold burst over TLS -----------------------------------------

/// How long a distant server takes over a handshake and over an answer.
const RTT: Duration = Duration::from_millis(100);
const BURST: usize = 64;

#[derive(Debug, Default)]
struct Burst {
    /// Connections whose handshake was completed.
    shaken: Vec<usize>,
    /// Every request: its connection and its path.
    got: Vec<(usize, String)>,
    /// The `GOAWAY` codes the client sent, by connection.
    goaways: Vec<(usize, u32)>,
}

#[derive(Debug, Clone, Copy)]
struct Distant {
    alpn: &'static [&'static [u8]],
    /// How long the server takes over a handshake and over an answer.
    rtt: Duration,
    /// The first connection's handshake is never answered.
    stall_first: bool,
    /// Each connection's handshake is this much slower than the one before.
    stagger: Duration,
}

const H2_ONLY: Distant = Distant {
    alpn: &[b"h2"],
    rtt: RTT,
    stall_first: false,
    stagger: Duration::ZERO,
};
const HTTP1_ONLY: Distant = Distant {
    alpn: &[b"http/1.1"],
    ..H2_ONLY
};

/// A TLS server `how.rtt` away.
fn distant(how: Distant) -> (Arc<World>, Arc<Mutex<Burst>>) {
    let seen = Arc::new(Mutex::new(Burst::default()));
    let log = seen.clone();
    let config = server_config(how.alpn);
    let w = world(1 << 16, move |n, _, mut s| {
        let (log, config) = (log.clone(), config.clone());
        async move {
            if how.stall_first && n == 0 {
                let _ = s.read_to_end(&mut Vec::new()).await;
                return;
            }
            tokio::time::sleep(how.rtt + how.stagger * u32::try_from(n).unwrap()).await;
            let acceptor = tokio_rustls::TlsAcceptor::from(config);
            let Ok(mut tls) = acceptor.accept(s).await else {
                return;
            };
            log.lock().shaken.push(n);
            if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
                while let Some(head) = request(&mut tls).await {
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    log.lock().got.push((n, path.clone()));
                    tokio::time::sleep(how.rtt).await;
                    if tls.write_all(ok(&path).as_bytes()).await.is_err() {
                        return;
                    }
                }
                return;
            }
            let mut peer = Peer::accept(tls, &[]).await;
            let mut open: Vec<Got> = Vec::new();
            loop {
                let next = tokio::time::timeout(Duration::from_millis(1), peer.event()).await;
                match next {
                    Ok(Some(f)) if f.kind == HEADERS => {
                        let r = peer.decode(&f);
                        log.lock().got.push((n, r.path.clone()));
                        open.push(r);
                    }
                    Ok(Some(f)) if f.kind == GOAWAY => log.lock().goaways.push((n, f.code())),
                    Ok(Some(_)) => {}
                    Ok(None) => return,
                    Err(_) if open.is_empty() => {}
                    Err(_) => {
                        tokio::time::sleep(how.rtt).await;
                        for r in open.drain(..) {
                            peer.ok(r.stream, r.path.as_bytes()).await;
                        }
                    }
                }
            }
        }
    });
    (w, seen)
}

fn bursting(dir: &tempfile::TempDir, connections: usize) -> HttpConfig {
    HttpConfig {
        initial_connections_per_host: BURST,
        max_connections_per_host: BURST,
        connect_timeout: Some(Duration::from_secs(10)),
        http2_connections: connections,
        ..trusted(dir)
    }
}

/// GET `/i` for `i` below `n` at once. For each: how long it took and whether
/// its own path came back.
async fn burst(c: &HttpClient, n: usize) -> Vec<(Duration, Result<(), Error>)> {
    let start = Instant::now();
    let all: Vec<_> = (0..n)
        .map(|i| {
            let c = c.clone();
            tokio::spawn(async move {
                let url = format!("https://localhost/{i}");
                let out = async {
                    let body = c.send(Request::get(&url)?).await?.bytes().await?;
                    assert_eq!(body, format!("/{i}"));
                    Ok(())
                }
                .await;
                (since(start), out)
            })
        })
        .collect();
    let mut out = Vec::new();
    for one in all {
        out.push(one.await.unwrap());
    }
    out
}

fn slowest(all: Vec<(Duration, Result<(), Error>)>) -> Duration {
    all.into_iter()
        .map(|(took, out)| {
            out.unwrap();
            took
        })
        .max()
        .unwrap()
}

/// How long one request alone takes on a cold pool.
async fn one_alone(how: Distant) -> Duration {
    let dir = tempfile::tempdir().unwrap();
    let (w, _) = distant(how);
    slowest(burst(&over(bursting(&dir, 1), &w), 1).await)
}

/// Every path `/0..n` was asked for exactly once.
fn each_once(got: &[(usize, String)], n: usize) {
    let mut paths: Vec<usize> = got.iter().map(|(_, p)| p[1..].parse().unwrap()).collect();
    paths.sort_unstable();
    assert_eq!(paths, (0..n).collect::<Vec<_>>());
}

// plan: O3
// spec: none
// Decision O3 (b): 64 requests on a cold pool to an HTTPS server that speaks
// HTTP/1.1 alone take as many round trips as one request: none waits for
// another's handshake to learn the protocol.
#[tokio::test(start_paused = true)]
async fn a_cold_burst_over_http1_takes_the_round_trips_of_one_request() {
    let alone = one_alone(HTTP1_ONLY).await;
    let dir = tempfile::tempdir().unwrap();
    let (w, seen) = distant(HTTP1_ONLY);
    let c = over(bursting(&dir, 1), &w);
    assert_eq!(slowest(burst(&c, BURST).await), alone);
    assert_eq!(w.dialed.load(Ordering::SeqCst), BURST);
    each_once(&seen.lock().got, BURST);
    // The next burst finds them kept.
    slowest(burst(&c, BURST).await);
    assert_eq!(w.dialed.load(Ordering::SeqCst), BURST);
}

// plan: O3
// plan: J1
// spec: RFC9113:9.1:5
// Decision O3 (b) on a server that selects h2: the burst ends up on at most
// `http2_connections` connections; a connection more is closed with GOAWAY,
// before a request went out on it; every request is sent exactly once. With
// handshakes that finish together and one after the other.
#[tokio::test(start_paused = true)]
async fn a_cold_burst_over_http2_ends_on_no_more_connections_than_allowed() {
    let alone = one_alone(H2_ONLY).await;
    for cap in [1, 4] {
        for stagger in [Duration::ZERO, Duration::from_millis(1)] {
            let what = format!("cap {cap}, stagger {stagger:?}");
            let dir = tempfile::tempdir().unwrap();
            let (w, seen) = distant(Distant { stagger, ..H2_ONLY });
            let c = over(bursting(&dir, cap), &w);
            assert_eq!(slowest(burst(&c, BURST).await), alone, "{what}");
            settle().await;
            let seen = seen.lock();
            each_once(&seen.got, BURST);
            assert_eq!(c.stats().snapshot().retries, 0, "{what}");
            let used: std::collections::BTreeSet<usize> =
                seen.got.iter().map(|(n, _)| *n).collect();
            assert!(used.len() <= cap, "{what}: {used:?}");
            let kept = w.live.load(Ordering::SeqCst);
            assert!((used.len()..=cap).contains(&kept), "{what}: {kept} kept");
            // Every connection that was shaken and not kept was told.
            assert_eq!(seen.goaways.len(), seen.shaken.len() - kept, "{what}");
            for (n, code) in &seen.goaways {
                assert!(!used.contains(n), "{what}");
                assert_eq!(*code, NO_ERROR, "{what}");
            }
            // Together they all finish, and there is a surplus to close;
            // apart, the slower ones are given up in their handshakes.
            let shaken = if stagger.is_zero() { BURST } else { 1 };
            assert_eq!(seen.shaken.len(), shaken, "{what}");
            assert_eq!(w.dialed.load(Ordering::SeqCst), BURST, "{what}");
            if cap == 1 && stagger.is_zero() {
                gate(
                    "http2.tls.cold_burst_64.connects",
                    w.dialed.load(Ordering::SeqCst) as u64,
                );
            }
        }
    }
}

// plan: O3
// spec: none
// A handshake that stalls holds up its own request only; where another one
// selects h2, not even that.
#[tokio::test(start_paused = true)]
async fn a_stalled_first_handshake_holds_up_no_other_request() {
    for (how, stuck) in [(HTTP1_ONLY, 1), (H2_ONLY, 0)] {
        let alone = one_alone(how).await;
        let dir = tempfile::tempdir().unwrap();
        let (w, _) = distant(Distant {
            stall_first: true,
            ..how
        });
        let c = over(bursting(&dir, 1), &w);
        let out = burst(&c, BURST).await;
        let (done, failed): (Vec<_>, Vec<_>) = out.into_iter().partition(|(_, r)| r.is_ok());
        assert_eq!(failed.len(), stuck, "{:?}", how.alpn);
        for (took, e) in failed {
            let e = e.unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
            assert!(took >= Duration::from_secs(10), "{took:?}");
        }
        assert_eq!(slowest(done), alone, "{:?}", how.alpn);
    }
}

// plan: O3
// plan: F6
// spec: none
// Any one request of a cold burst dropped at any await point: the others are
// answered, the permits come back and no stream is left.
#[tokio::test(start_paused = true)]
async fn a_cold_burst_with_a_request_dropped_anywhere_serves_the_others() {
    const N: usize = 3;
    let dir = tempfile::tempdir().unwrap();
    let get = |c: HttpClient, i: usize| async move {
        let url = format!("https://localhost/{i}");
        let body = c.send(Request::get(&url)?).await?.bytes().await?;
        assert_eq!(body, format!("/{i}"));
        Ok::<_, Error>(())
    };
    for how in [HTTP1_ONLY, H2_ONLY] {
        for stagger in [Duration::ZERO, Duration::from_millis(3)] {
            for victim in 0..N {
                let mut points = 0;
                loop {
                    let what = format!("{:?} {stagger:?} {victim} {points}", how.alpn);
                    let rtt = Duration::from_millis(5);
                    let (w, _) = distant(Distant {
                        rtt,
                        stagger,
                        ..how
                    });
                    let c = over(
                        HttpConfig {
                            initial_connections_per_host: N,
                            max_connections_per_host: N,
                            read_timeout: Some(Duration::from_secs(5)),
                            ..bursting(&dir, 1)
                        },
                        &w,
                    );
                    let mut others = Vec::new();
                    for i in 0..victim {
                        others.push(tokio::spawn(get(c.clone(), i)));
                    }
                    tokio::task::yield_now().await;
                    let dropped = {
                        let c = c.clone();
                        tokio::spawn(async move {
                            poll_times(get(c, victim), points).await.map(Result::unwrap)
                        })
                    };
                    tokio::task::yield_now().await;
                    for i in victim + 1..N {
                        others.push(tokio::spawn(get(c.clone(), i)));
                    }
                    let done = dropped.await.unwrap().is_some();
                    for other in others {
                        other
                            .await
                            .unwrap()
                            .unwrap_or_else(|e| panic!("{what}: {e}"));
                    }
                    // All permits are free again.
                    let next: Vec<_> = (0..N).map(|i| tokio::spawn(get(c.clone(), i))).collect();
                    for one in next {
                        one.await.unwrap().unwrap_or_else(|e| panic!("{what}: {e}"));
                    }
                    drop(c);
                    settle().await;
                    assert_eq!(w.live.load(Ordering::SeqCst), 0, "{what}");
                    if done {
                        break;
                    }
                    points += 1;
                    assert!(points < 1000, "{what}");
                }
                assert!(points > 10, "{points}");
            }
        }
    }
}

// plan: O3
// spec: RFC9113:3.3:4
// The origin is remembered to have spoken h2, as a hint for how many
// connections to open: after the connection was closed, idle or by GOAWAY, a
// burst opens one.
#[tokio::test(start_paused = true)]
async fn a_burst_after_a_known_http2_connection_closed_opens_one() {
    let dir = tempfile::tempdir().unwrap();
    let (w, seen) = distant(H2_ONLY);
    let c = over(
        HttpConfig {
            pool_idle_timeout: Some(Duration::from_secs(20)),
            ..bursting(&dir, 1)
        },
        &w,
    );
    slowest(burst(&c, 1).await);
    for dialed in [2, 3] {
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(w.live.load(Ordering::SeqCst), 0, "closed when idle");
        slowest(burst(&c, BURST).await);
        assert_eq!(w.dialed.load(Ordering::SeqCst), dialed);
    }
    drop(seen);

    // By GOAWAY: the server says it after the first answer.
    let (w, _) = negotiating(&[&[b"h2"], &[b"h2"]]);
    let c = over(bursting(&dir, 1), &w);
    send(&c, "https://localhost/1").await;
    settle().await;
    let all: Vec<_> = (0..BURST)
        .map(|_| spawn_get(&c, "https://localhost/2"))
        .collect();
    for one in all {
        one.await.unwrap().unwrap();
    }
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
}

// --- J5, E13: HTTP_1_1_REQUIRED ----------------------------------------------

const HTTP_1_1_REQUIRED: u32 = 0xd;

/// How the HTTP/2 side of a server asks for HTTP/1.1.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ask {
    /// `RST_STREAM` on the request.
    Reset,
    /// `GOAWAY` naming no stream as processed.
    GoAway,
    /// `GOAWAY` naming the request's stream, then the end.
    GoAwayNaming,
    /// `GOAWAY` naming the request's stream, which is then answered.
    GoAwayAndAnswer,
    /// A response head, then `RST_STREAM`.
    HeadThenReset,
}

/// What a server that wants HTTP/1.1 saw.
#[derive(Default)]
struct Saw {
    /// ALPN offered and kind of handshake, per connection.
    hellos: Vec<(Vec<String>, rustls::HandshakeKind)>,
    h2: usize,
    /// Heads with bodies of the HTTP/1.1 requests.
    h1: Vec<String>,
}

/// A TLS server that selects h2 where it is offered and asks for HTTP/1.1
/// there. Port 3128 is a proxy that opens a tunnel to it. `alpn` is what the
/// server can select from.
fn demanding(ask: Ask, alpn: &'static [&'static [u8]]) -> (Arc<World>, Arc<Mutex<Saw>>) {
    let saw = Arc::new(Mutex::new(Saw::default()));
    let log = saw.clone();
    // One configuration, so that sessions can be resumed.
    let config = server_config(alpn);
    let w = world(1 << 16, move |_, addr: SocketAddr, mut s| {
        let (log, config) = (log.clone(), config.clone());
        async move {
            if addr.port() == 3128 {
                let Some(connect) = request(&mut s).await else {
                    return;
                };
                assert!(connect.starts_with("CONNECT "), "{connect}");
                s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .unwrap();
            }
            let start = tokio_rustls::LazyConfigAcceptor::new(Default::default(), s);
            let Ok(start) = start.await else { return };
            let offered: Vec<String> = start
                .client_hello()
                .alpn()
                .into_iter()
                .flatten()
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect();
            let Ok(mut tls) = start.into_stream(config).await else {
                return;
            };
            let kind = tls.get_ref().1.handshake_kind().unwrap();
            log.lock().hellos.push((offered, kind));
            if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
                while let Some(head) = request(&mut tls).await {
                    log.lock().h1.push(head);
                    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nh1";
                    if tls.write_all(reply).await.is_err() {
                        return;
                    }
                }
                return;
            }
            // A window of 4 octets, so that an upload can be caught midway.
            let mut peer = Peer::accept(tls, &[(INITIAL_WINDOW_SIZE, 4)]).await;
            while let Some(r) = peer.request().await {
                log.lock().h2 += 1;
                match ask {
                    Ask::Reset => peer.send(&rst(r.stream, HTTP_1_1_REQUIRED)).await,
                    Ask::GoAway => {
                        peer.send(&goaway(r.stream - 1, HTTP_1_1_REQUIRED)).await;
                    }
                    Ask::GoAwayNaming => {
                        peer.send(&goaway(r.stream, HTTP_1_1_REQUIRED)).await;
                        peer.close().await;
                        peer.drain().await;
                        return;
                    }
                    Ask::GoAwayAndAnswer => {
                        peer.send(&goaway(r.stream, HTTP_1_1_REQUIRED)).await;
                        peer.ok(r.stream, b"h2").await;
                    }
                    Ask::HeadThenReset => {
                        peer.send(&head(r.stream, 200, &[], false)).await;
                        peer.send(&rst(r.stream, HTTP_1_1_REQUIRED)).await;
                    }
                }
            }
        }
    });
    (w, saw)
}

const BOTH_PROTOCOLS: &[&[u8]] = &[b"h2", b"http/1.1"];

fn to_demanding(dir: &tempfile::TempDir, w: &Arc<World>, tunnel: bool) -> HttpClient {
    let proxy = if tunnel {
        ProxyConfig::Url {
            url: "http://127.0.0.1:3128".to_owned(),
            auth: None,
        }
    } else {
        ProxyConfig::Disabled
    };
    let cfg = HttpConfig {
        proxy,
        ..trusted(dir)
    };
    over(cfg, w)
}

async fn over_http1(c: &HttpClient, request: Request) -> Result<(), Error> {
    let r = c.send(request).await?;
    assert_eq!(r.version(), Version::HTTP_11);
    assert_eq!(r.bytes().await?, "h1");
    Ok(())
}

// plan: J5
// plan: E13
// spec: RFC9113:7:16
// spec: RFC9113:9.2.1:8
// RFC 9113, 7: "The endpoint requires that HTTP/1.1 be used instead of
// HTTP/2". On RST_STREAM and on GOAWAY, directly and through a tunnel: the
// request is sent again, whatever its method, on a connection that offers
// only "http/1.1" and resumes the TLS session; later requests to the origin
// stay there, and another origin is still offered HTTP/2.
#[tokio::test(start_paused = true)]
async fn a_server_that_requires_http1_gets_it_on_a_new_connection() {
    for ask in [Ask::Reset, Ask::GoAway] {
        for tunnel in [false, true] {
            let (w, saw) = demanding(ask, BOTH_PROTOCOLS);
            let dir = tempfile::tempdir().unwrap();
            let c = to_demanding(&dir, &w, tunnel);
            let url = "https://localhost/x";
            let post = Request::post(url).unwrap().body(Bytes::from_static(b"abc"));
            over_http1(&c, post).await.unwrap();
            for _ in 0..3 {
                settle().await;
                over_http1(&c, Request::get(url).unwrap()).await.unwrap();
            }
            assert_eq!(c.stats().snapshot().retries, 0, "{ask:?} {tunnel}");
            {
                let saw = saw.lock();
                assert_eq!(saw.h2, 1, "{ask:?} {tunnel}");
                assert_eq!(saw.h1.len(), 4, "{ask:?} {tunnel}");
                assert!(saw.h1[0].starts_with("POST /x "), "{}", saw.h1[0]);
                assert!(saw.h1[0].ends_with("abc"), "{}", saw.h1[0]);
                let offered: Vec<_> = saw.hellos.iter().map(|(o, _)| o.clone()).collect();
                assert_eq!(offered, [vec!["h2", "http/1.1"], vec!["http/1.1"]]);
                assert_eq!(saw.hellos[1].1, rustls::HandshakeKind::Resumed);
            }
            let other = Request::get("https://localhost:444/y").unwrap();
            over_http1(&c, other).await.unwrap();
            let saw = saw.lock();
            assert_eq!(saw.hellos[2].0, ["h2", "http/1.1"]);
        }
    }
}

// plan: J5
// spec: none
// A GOAWAY that names the stream as one it may act on: the request is not
// sent again by the client, as it may have been processed. One that is safe
// to retry is retried above, over HTTP/1.1; so is every later request. A
// stream the server still answers is answered, and the next one is HTTP/1.1.
#[tokio::test(start_paused = true)]
async fn a_request_the_server_may_have_acted_on_is_not_sent_again() {
    let url = "https://localhost/x";
    for ask in [Ask::GoAwayNaming, Ask::HeadThenReset] {
        let (w, saw) = demanding(ask, BOTH_PROTOCOLS);
        let dir = tempfile::tempdir().unwrap();
        let c = to_demanding(&dir, &w, false);
        let post = Request::post(url)
            .unwrap()
            .body(Bytes::from_static(b"abcdefgh"));
        let e = c.send(post).await.map(drop).unwrap_err();
        assert_connection_error(&e);
        assert!(chain(&e).contains("HTTP_1_1_REQUIRED"), "{}", chain(&e));
        assert_eq!(saw.lock().h1.len(), 0, "{ask:?}");
        over_http1(&c, Request::get(url).unwrap()).await.unwrap();
        let saw = saw.lock();
        assert_eq!((saw.h2, saw.h1.len()), (1, 1), "{ask:?}");
    }
    let (w, saw) = demanding(Ask::GoAwayNaming, BOTH_PROTOCOLS);
    let dir = tempfile::tempdir().unwrap();
    let c = over(
        HttpConfig {
            max_retries: 1,
            ..to_demanding(&dir, &w, false).config().clone()
        },
        &w,
    );
    over_http1(&c, Request::get(url).unwrap()).await.unwrap();
    assert_eq!(c.stats().snapshot().retries, 1);
    assert_eq!(saw.lock().h2, 1);

    let (w, saw) = demanding(Ask::GoAwayAndAnswer, BOTH_PROTOCOLS);
    let c = to_demanding(&dir, &w, false);
    assert_eq!(get(&c, url).await.unwrap(), "h2");
    over_http1(&c, Request::get(url).unwrap()).await.unwrap();
    assert_eq!(saw.lock().h2, 1);
}

// plan: J5
// spec: none
// Plan 7.4: a body that can be taken once is never sent twice or in part.
// Taken for HTTP/2, the request fails; not yet taken, it goes out over
// HTTP/1.1, whole and once.
#[tokio::test(start_paused = true)]
async fn a_one_shot_body_crosses_to_http1_only_if_nothing_was_taken() {
    let url = "https://localhost/x";
    for late in [false, true] {
        for declared in [None, Some(8)] {
            let (w, saw) = demanding(Ask::Reset, BOTH_PROTOCOLS);
            let dir = tempfile::tempdir().unwrap();
            let c = to_demanding(&dir, &w, false);
            let pieces = futures::stream::iter([b"abcd", b"efgh"])
                .map(|p| Ok::<_, io::Error>(Bytes::from_static(p)));
            let body = if late {
                // The first octet comes long after the server's answer.
                RequestBody::stream(
                    futures::stream::once(tokio::time::sleep(Duration::from_secs(1)))
                        .filter_map(|()| async { None })
                        .chain(pieces),
                    declared,
                )
            } else {
                RequestBody::stream(pieces, declared)
            };
            let out = over_http1(&c, Request::put(url).unwrap().body(body)).await;
            settle().await;
            let saw = saw.lock();
            if late {
                out.unwrap();
                assert_eq!(saw.h1.len(), 1);
                let sent = &saw.h1[0];
                match declared {
                    Some(_) => assert!(sent.ends_with("\r\n\r\nabcdefgh"), "{sent}"),
                    None => assert!(
                        sent.ends_with("\r\n\r\n4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n"),
                        "{sent}"
                    ),
                }
            } else {
                assert_connection_error(&out.unwrap_err());
                assert_eq!(saw.h1.len(), 0);
            }
        }
    }
}

// plan: J5
// spec: none
// Requests that wait for a stream when the origin turns HTTP/1.1-only are
// woken and go there.
#[tokio::test(start_paused = true)]
async fn requests_waiting_for_a_stream_move_to_http1() {
    let saw = Arc::new(Mutex::new((0usize, 0usize)));
    let log = saw.clone();
    let w = world(1 << 16, move |_, _, s| {
        let log = log.clone();
        async move {
            let config = server_config(BOTH_PROTOCOLS);
            let mut tls = tokio_rustls::TlsAcceptor::from(config)
                .accept(s)
                .await
                .unwrap();
            if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
                while request(&mut tls).await.is_some() {
                    log.lock().1 += 1;
                    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nh1";
                    tls.write_all(reply).await.unwrap();
                }
                return;
            }
            let mut peer = Peer::accept(tls, &[(MAX_CONCURRENT_STREAMS, 1)]).await;
            let first = peer.request().await.unwrap();
            peer.ok(first.stream, b"h2").await;
            let second = peer.request().await.unwrap();
            log.lock().0 = 2;
            tokio::time::sleep(Duration::from_secs(1)).await;
            peer.send(&rst(second.stream, HTTP_1_1_REQUIRED)).await;
            peer.drain().await;
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let c = over(
        HttpConfig {
            initial_connections_per_host: 64,
            read_timeout: Some(Duration::from_secs(30)),
            max_retries: 0,
            ..to_demanding(&dir, &w, false).config().clone()
        },
        &w,
    );
    let url = "https://localhost/x";
    assert_eq!(get(&c, url).await.unwrap(), "h2");
    let start = Instant::now();
    let all: Vec<_> = (0..20)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { over_http1(&c, Request::get(url).unwrap()).await })
        })
        .collect();
    for one in all {
        one.await.unwrap().unwrap();
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(*saw.lock(), (2, 20));
}

// plan: J5
// spec: none
// A server that asks for HTTP/1.1 and cannot speak it: one attempt, an
// error, no loop.
#[tokio::test(start_paused = true)]
async fn a_server_that_cannot_speak_http1_is_an_error_not_a_loop() {
    let (w, saw) = demanding(Ask::Reset, &[b"h2"]);
    let dir = tempfile::tempdir().unwrap();
    let c = to_demanding(&dir, &w, false);
    let post = Request::post("https://localhost/x")
        .unwrap()
        .body(Bytes::from_static(b"abc"));
    let e = c.send(post).await.map(drop).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
    assert_eq!(saw.lock().h2, 1);
}

// plan: J5
// spec: RFC9113:7:16
// With prior knowledge there is no HTTP/1.1 to go to: the error names the
// code, and the next request is HTTP/2 again.
#[tokio::test(start_paused = true)]
async fn prior_knowledge_reports_http_1_1_required() {
    for away in [false, true] {
        let w = world(1 << 16, move |_, _, s| async move {
            let mut peer = Peer::accept(s, &[]).await;
            while let Some(r) = peer.request().await {
                if away {
                    peer.send(&goaway(r.stream - 1, HTTP_1_1_REQUIRED)).await;
                } else {
                    peer.send(&rst(r.stream, HTTP_1_1_REQUIRED)).await;
                }
            }
        });
        let c = over(h2c(), &w);
        for _ in 0..2 {
            let post = Request::post(URL).unwrap().body(Bytes::from_static(b"abc"));
            let e = c.send(post).await.map(drop).unwrap_err();
            assert_connection_error(&e);
            assert!(chain(&e).contains("HTTP_1_1_REQUIRED"), "{}", chain(&e));
            settle().await;
        }
    }
}

/// The messages of an error and of its sources.
fn chain(e: &Error) -> String {
    let mut out = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

// plan: J5
// spec: none
// The mark outlives what the pool forgets of an origin, and the marks are
// bounded: beyond the bound every origin is HTTP/1.1, none is forgotten.
#[test]
fn the_http1_mark_is_kept_and_bounded() {
    let key = |i: usize| -> Arc<str> { format!("https://h{i}:443").into() };
    let pool = Pool::new(1, None, true);
    pool.origin(&key(0)).require_http1();
    for i in 1..3000 {
        pool.origin(&key(i));
    }
    assert!(pool.http1_required(&key(0)));
    assert!(pool.origin(&key(0)).http1_required());
    assert!(!pool.http1_required(&key(1)));
    for i in 1..4096 {
        pool.origin(&key(i)).require_http1();
    }
    assert!(!pool.http1_required("https://unseen:443"));
    pool.origin(&key(4096)).require_http1();
    assert!(pool.http1_required("https://unseen:443"));
    assert!(pool.http1_required(&key(0)));

    let pool = Pool::new(1, None, false);
    pool.origin(&key(0)).require_http1();
    assert!(!pool.http1_required(&key(0)));
}

// --- J6: the PING probe ------------------------------------------------------

/// What one connection of a probed server does.
#[derive(Clone, Copy, PartialEq)]
enum Probed {
    /// Acknowledge a PING, answer 30 s later.
    Answer,
    /// Swallow it and say nothing more.
    Silent,
    /// Swallow it, send a response head and a first part of the body.
    HeadOnly,
}

/// The first connection answers its first request and then does `then`; the
/// frames it gets afterwards are recorded by kind. Later ones echo.
fn probed(then: Probed) -> (Arc<World>, Arc<Mutex<Vec<u8>>>) {
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let log = kinds.clone();
    let w = world(1 << 16, move |n, _, s| {
        let log = log.clone();
        async move {
            if n > 0 {
                return echoing(s, Vec::new()).await;
            }
            let mut peer = Peer::accept(s, &[]).await;
            let first = peer.request().await.unwrap();
            peer.ok(first.stream, b"ok").await;
            while let Some(f) = peer.frames.recv().await {
                if matches!(f.kind, SETTINGS | WINDOW_UPDATE) {
                    continue;
                }
                log.lock().push(f.kind);
                if f.kind == PING && then == Probed::Answer {
                    peer.send(&frame(PING, ACK, 0, &f.payload)).await;
                }
                if f.kind == HEADERS {
                    let stream = f.stream;
                    peer.decode(&f);
                    match then {
                        Probed::Answer => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            peer.ok(stream, b"ok").await;
                        }
                        Probed::Silent => {}
                        Probed::HeadOnly => {
                            peer.send(&head(stream, 200, &[], false)).await;
                            peer.send(&frame(DATA, 0, stream, b"part")).await;
                        }
                    }
                }
            }
        }
    });
    (w, kinds)
}

fn pinging() -> HttpConfig {
    HttpConfig {
        http2_ping: true,
        ..h2c()
    }
}

// plan: J6
// spec: RFC9113:8.7:7
// RFC 9113, 8.7: PING tests a connection without sending a request. After
// more than 10 s idle the next request brings a PING, ahead of its HEADERS;
// unanswered for 10 s, the connection's streams fail and it is discarded.
#[tokio::test(start_paused = true)]
async fn a_dead_idle_connection_is_found_by_the_ping() {
    let (w, kinds) = probed(Probed::Silent);
    let c = over(pinging(), &w);
    get(&c, URL).await.unwrap();
    tokio::time::sleep(Duration::from_secs(11)).await;
    let start = Instant::now();
    let post = || Request::post(URL).unwrap().body(Bytes::from_static(b"abc"));
    let (a, b) = tokio::join!(c.send(post()), c.send(post()));
    assert_eq!(start.elapsed(), Duration::from_secs(10));
    for out in [a, b] {
        assert_connection_error(&out.map(drop).unwrap_err());
    }
    {
        let kinds = kinds.lock();
        assert_eq!(kinds[..2], [PING, HEADERS], "{kinds:?}");
        assert_eq!(kinds.iter().filter(|k| **k == PING).count(), 1);
    }
    c.send(post()).await.unwrap();
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
}

// plan: J6
// spec: none
// Plan 7.9, row 7: a body cut off by the PING timeout is a lost connection.
#[tokio::test(start_paused = true)]
async fn a_body_cut_off_by_the_ping_timeout_is_a_lost_connection() {
    let (w, _) = probed(Probed::HeadOnly);
    let c = over(pinging(), &w);
    get(&c, URL).await.unwrap();
    tokio::time::sleep(Duration::from_secs(11)).await;
    let start = Instant::now();
    let mut response = send(&c, URL).await;
    assert_eq!(read(&mut response, 4).await, b"part");
    let e = response.chunk().await.unwrap_err();
    assert_eq!(start.elapsed(), Duration::from_secs(10));
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
    assert_eq!(
        e.message(),
        "connection lost while reading the response body"
    );
    assert!(chain(&e).contains("no answer to PING"), "{}", chain(&e));
}

// plan: J6
// spec: none
// An answered PING changes nothing: the response that takes 30 s arrives on
// the same connection.
#[tokio::test(start_paused = true)]
async fn an_answered_ping_changes_nothing() {
    let (w, kinds) = probed(Probed::Answer);
    let c = over(pinging(), &w);
    get(&c, URL).await.unwrap();
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(get(&c, URL).await.unwrap(), "ok");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    assert_eq!(kinds.lock()[..], [PING, HEADERS]);
}

// plan: J6
// spec: none
// Decision O5 and plan 7.12: no PING unless it is switched on, none after
// 10 s or less, none while idle, and none while a stream is open.
#[tokio::test(start_paused = true)]
async fn no_ping_is_sent_without_the_option_or_the_pause() {
    for (cfg, pause) in [(h2c(), 60), (pinging(), 10)] {
        let (w, kinds) = probed(Probed::Answer);
        let c = over(cfg, &w);
        get(&c, URL).await.unwrap();
        tokio::time::sleep(Duration::from_secs(pause)).await;
        assert_eq!(kinds.lock().len(), 0, "nothing while idle");
        get(&c, URL).await.unwrap();
        assert_eq!(kinds.lock()[..], [HEADERS]);
    }
    let (w, kinds) = probed(Probed::Answer);
    let c = over(pinging(), &w);
    get(&c, URL).await.unwrap();
    let slow = spawn_get(&c, URL);
    tokio::time::sleep(Duration::from_secs(20)).await;
    let other = spawn_get(&c, URL);
    settle().await;
    assert!(!kinds.lock().contains(&PING));
    slow.abort();
    other.abort();
}
