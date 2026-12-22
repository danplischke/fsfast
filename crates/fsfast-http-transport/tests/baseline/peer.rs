//! Scripted peers: raw sockets and rustls servers that send exact octets.
//! Nothing here comes from the client under test, and nothing here knows
//! more HTTP than a test needs to find the end of a message.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fsfast_core::Error;
use fsfast_http_transport::{BasicAuth, HttpClient, HttpConfig, ProxyConfig, Request, Version};
use parking_lot::Mutex;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::server::TlsStream;

use crate::common::{CERT, KEY};

/// A stream a scripted peer can serve on.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}

/// The configuration every test starts from: no proxy from the machine's
/// environment and no retries, so that one request is one exchange.
pub fn config() -> HttpConfig {
    HttpConfig {
        proxy: ProxyConfig::Disabled,
        max_retries: 0,
        ..HttpConfig::default()
    }
}

pub fn client(cfg: HttpConfig) -> HttpClient {
    HttpClient::new(cfg).unwrap()
}

/// [`config`] with the test certificate as an extra trusted root.
pub fn trusting() -> HttpConfig {
    HttpConfig {
        ca_bundle: Some(ca_file()),
        ..config()
    }
}

/// The test certificate as a file.
pub fn ca_file() -> PathBuf {
    scratch_file("ca.pem", CERT)
}

/// A file with `content` in cargo's scratch directory for integration tests.
/// It is written once, so tests may ask for it in parallel.
pub fn scratch_file(name: &str, content: &str) -> PathBuf {
    static WRITING: Mutex<()> = Mutex::new(());
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("baseline-{name}"));
    let _guard = WRITING.lock();
    if std::fs::read(&path).ok().as_deref() != Some(content.as_bytes()) {
        std::fs::write(&path, content).unwrap();
    }
    path
}

pub fn proxied(cfg: HttpConfig, url: String, auth: Option<BasicAuth>) -> HttpConfig {
    HttpConfig {
        proxy: ProxyConfig::Url { url, auth },
        ..cfg
    }
}

/// `GET url`, body included: status, version and body, or the error.
pub async fn get(c: &HttpClient, url: &str) -> Result<(u16, Version, Vec<u8>), Error> {
    exchange(c, Request::get(url).unwrap()).await
}

pub async fn exchange(c: &HttpClient, req: Request) -> Result<(u16, Version, Vec<u8>), Error> {
    let r = c.send(req).await?;
    let (status, version) = (r.status().as_u16(), r.version());
    let body = r.bytes().await?.to_vec();
    // The connection goes back to the pool in a task of its own: let it run,
    // so that the next request finds the connection there.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    Ok((status, version, body))
}

/// The outcome of an exchange as one line: `200 HTTP/1.1 "body"`, or the
/// error's kind, message and whether it would be retried.
pub fn outcome(r: &Result<(u16, Version, Vec<u8>), Error>) -> String {
    match r {
        Ok((status, version, body)) => {
            format!("{status} {version:?} {:?}", String::from_utf8_lossy(body))
        }
        Err(e) => describe(e),
    }
}

pub fn describe(e: &Error) -> String {
    let retry = if e.is_retryable() {
        "retryable"
    } else {
        "final"
    };
    format!("{:?}, {retry}: {}", e.kind(), e.message())
}

/// `e` and everything in its source chain, as text.
pub fn chain(e: &Error) -> String {
    let mut out = e.to_string();
    let mut cur = std::error::Error::source(e);
    while let Some(s) = cur {
        out.push_str(" <- ");
        out.push_str(&s.to_string());
        cur = s.source();
    }
    out
}

/// Wait until `done`. The bound only turns a hang into a failure; no result
/// depends on how long the wait took.
pub async fn eventually(done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), wait)
        .await
        .expect("the awaited state was not reached in 60 s");
}

/// Accept connections for ever and serve each with `f(connection number
/// from 0, stream)`. Returns the address and the accept count.
pub async fn serve<F, Fut>(f: F) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(usize, TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    serve_on(TcpListener::bind("127.0.0.1:0").await.unwrap(), f)
}

pub fn serve_on<F, Fut>(listener: TcpListener, f: F) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(usize, TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let _ = sock.set_nodelay(true);
            let n = count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(f(n, sock));
        }
    });
    (addr, accepted)
}

/// Read one HTTP/1.1 request, framing included, and return its octets as
/// they arrived; `None` when the peer closed first.
pub async fn read_request<S: AsyncRead + Unpin>(s: &mut S) -> Option<Vec<u8>> {
    let mut raw = read_until(s, Vec::new(), b"\r\n\r\n").await?;
    let head = String::from_utf8_lossy(&raw).to_ascii_lowercase();
    if head.contains("\r\ntransfer-encoding: chunked\r\n") {
        // The bodies of these tests never contain the end of the last chunk.
        while !raw.ends_with(b"\r\n0\r\n\r\n") {
            raw.push(read_byte(s).await?);
        }
    } else if let Some(len) = head
        .split("\r\ncontent-length: ")
        .nth(1)
        .and_then(|v| v.split("\r\n").next())
    {
        let mut body = vec![0; len.parse().unwrap()];
        s.read_exact(&mut body).await.ok()?;
        raw.extend_from_slice(&body);
    }
    Some(raw)
}

async fn read_byte<S: AsyncRead + Unpin>(s: &mut S) -> Option<u8> {
    s.read_u8().await.ok()
}

/// Read octet by octet up to and including `end`, and nothing beyond it.
async fn read_until<S: AsyncRead + Unpin>(
    s: &mut S,
    mut raw: Vec<u8>,
    end: &[u8],
) -> Option<Vec<u8>> {
    while !raw.ends_with(end) {
        raw.push(read_byte(s).await?);
    }
    Some(raw)
}

/// Write `octets` and close the sending side, then read until the client
/// closes too: dropping a socket with unread input resets the connection
/// and can take the response with it.
pub async fn reply_and_close<S: Io>(mut s: S, octets: &[u8]) {
    let _ = s.write_all(octets).await;
    let _ = s.shutdown().await;
    drain(s).await;
}

/// Read until the peer closes.
pub async fn drain<S: AsyncRead + Unpin>(mut s: S) {
    let mut sink = [0; 4096];
    while matches!(s.read(&mut sink).await, Ok(n) if n > 0) {}
}

/// Serve every connection's first request with `octets`, then close.
pub async fn answer(octets: impl Into<Vec<u8>>) -> SocketAddr {
    let octets: Arc<Vec<u8>> = Arc::new(octets.into());
    serve(move |_, mut s| {
        let octets = octets.clone();
        async move {
            if read_request(&mut s).await.is_some() {
                reply_and_close(s, &octets).await;
            }
        }
    })
    .await
    .0
}

/// A rustls configuration with the test certificate, offering `alpn`.
pub fn tls_config(alpn: &[&[u8]]) -> Arc<ServerConfig> {
    let cert = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
    let mut config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(config)
}

/// What a ClientHello said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub sni: Option<String>,
    pub alpn: Vec<String>,
}

/// What a TLS server saw in the order it arrived.
pub type Hellos = Arc<Mutex<Vec<Hello>>>;

/// Accept TLS on `s` with `config`, recording the ClientHello. `None` when
/// the client did not complete the handshake.
pub async fn accept_tls<S: Io>(
    s: S,
    config: Arc<ServerConfig>,
    hellos: &Hellos,
) -> Option<TlsStream<S>> {
    let start = tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), s)
        .await
        .ok()?;
    let hello = start.client_hello();
    hellos.lock().push(Hello {
        sni: hello.server_name().map(str::to_owned),
        alpn: hello
            .alpn()
            .into_iter()
            .flatten()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect(),
    });
    start.into_stream(config).await.ok()
}

/// A forward proxy that records what it was sent and splices `CONNECT`
/// tunnels to `upstream`, whatever name the client asked for.
pub struct Proxy {
    pub addr: SocketAddr,
    /// Connections accepted.
    pub accepted: Arc<AtomicUsize>,
    /// The request head of each connection.
    pub heads: Arc<Mutex<Vec<String>>>,
    /// The client's octets after the head, of all connections.
    pub tunnelled: Arc<Mutex<Vec<u8>>>,
}

pub async fn tunnel_proxy(upstream: SocketAddr) -> Proxy {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let tunnelled = Arc::new(Mutex::new(Vec::new()));
    let (h, t) = (heads.clone(), tunnelled.clone());
    let (addr, accepted) = serve(move |_, mut s| {
        let (h, t) = (h.clone(), t.clone());
        async move {
            let Some(head) = read_request(&mut s).await else {
                return;
            };
            h.lock().push(String::from_utf8(head).unwrap());
            let up = TcpStream::connect(upstream).await.unwrap();
            let _ = up.set_nodelay(true);
            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            let (mut from_client, mut to_client) = s.into_split();
            let (mut from_origin, mut to_origin) = up.into_split();
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut from_origin, &mut to_client).await;
                let _ = to_client.shutdown().await;
            });
            let mut buf = vec![0; 16 << 10];
            while let Ok(n @ 1..) = from_client.read(&mut buf).await {
                t.lock().extend_from_slice(&buf[..n]);
                if to_origin.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            let _ = to_origin.shutdown().await;
        }
    })
    .await;
    Proxy {
        addr,
        accepted,
        heads,
        tunnelled,
    }
}
