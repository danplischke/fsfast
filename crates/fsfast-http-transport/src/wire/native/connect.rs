//! A connection to an origin: resolve the name, race the addresses (RFC 8305
//! as far as `getaddrinfo` allows), set the socket up, do the TLS handshake.
//!
//! The resolver and the dialer are values held by the [`Connector`], so that
//! a test or a simulated world runs this code and not a stand-in (7.13).
//! One boxed call per connection, none per request.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use fsfast_core::{Error, ErrorKind, Result};
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::Instant;
use url::{Host, Url};

use super::proxy::{self, Proxy, refused};
use super::tls::Tls;
use crate::config::HttpConfig;
use crate::error::{find_in_chain, is_tls_error};
use crate::resolver::{RotatingResolver, dedup, rotate};
use fsfast_http_proto::header::HeaderValue;

/// The time after which the next address is attempted while the earlier
/// attempts go on: hyper-util's value, which the client used before
/// (plan 1.1; RFC 8305 suggests 250 ms).
pub(crate) const ATTEMPT_DELAY: Duration = Duration::from_millis(300);

/// The least time between the starts of two attempts, also when the earlier
/// one failed at once (RFC 8305, 5).
pub(crate) const ATTEMPT_FLOOR: Duration = Duration::from_millis(10);

// TCP keepalive and user timeout: what the client used before (plan 2.3).
pub(crate) const KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
pub(crate) const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const KEEPALIVE_PROBES: u32 = 3;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) const USER_TIMEOUT: Duration = Duration::from_secs(30);

/// A connected byte stream: a TCP socket, a TLS session over one, or a
/// simulated stream.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + ?Sized> Stream for T {}

/// Name resolution. Never asked about an IP literal.
pub trait Resolve: fmt::Debug + Send + Sync {
    /// The addresses of `host`, in order of preference. The port of each is
    /// ignored; an IPv6 scope is kept.
    fn resolve(&self, host: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>>;
}

/// Opening a byte stream to one address. Dropping the future gives the
/// attempt up and closes its socket.
pub trait Dial: Send + Sync {
    /// Connect to `addr`.
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>>;
}

/// `getaddrinfo`, on tokio's blocking pool.
#[derive(Debug, Default)]
pub(crate) struct SystemResolver;

async fn system_lookup(host: String) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, 0)).await?.collect())
}

impl Resolve for SystemResolver {
    fn resolve(&self, host: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        Box::pin(system_lookup(host.to_owned()))
    }
}

impl RotatingResolver {
    /// `lookup`'s answer, one position further round in each family than the
    /// answer of the call before.
    pub(crate) fn rotated(
        &self,
        lookup: impl Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'static,
    ) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        // The turn is taken when asked, not when answered.
        let turn = self.lookups.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move { Ok(rotate(dedup(lookup.await?), turn)) })
    }
}

impl Resolve for RotatingResolver {
    fn resolve(&self, host: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        self.rotated(system_lookup(host.to_owned()))
    }
}

/// TCP with the socket options of plan 7.3.
#[derive(Debug, Default)]
pub(crate) struct TcpDialer;

/// Set the options on a socket that is not yet connected, so that the user
/// timeout also bounds the connect. A system that refuses one gets a warning
/// and a connection without it, as before.
fn set_options(socket: &TcpSocket) {
    let socket = SockRef::from(socket);
    let warn = |option: &str, r: io::Result<()>| {
        if let Err(e) = r {
            tracing::warn!("cannot set {option}: {e}");
        }
    };
    warn("TCP_NODELAY", socket.set_tcp_nodelay(true));
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_PROBES);
    warn("TCP keepalive", socket.set_tcp_keepalive(&keepalive));
    // Only Linux and Android: macOS and Windows have no option of this
    // meaning, and there a dead peer is noticed by keepalive (idle) or by
    // the system's retransmission limit (unacknowledged data).
    #[cfg(any(target_os = "linux", target_os = "android"))]
    warn(
        "TCP_USER_TIMEOUT",
        socket.set_tcp_user_timeout(Some(USER_TIMEOUT)),
    );
}

/// Connect a TCP socket with the client's options to `addr`.
pub(crate) async fn dial_tcp(addr: SocketAddr) -> io::Result<TcpStream> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    set_options(&socket);
    socket.connect(addr).await
}

impl Dial for TcpDialer {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        Box::pin(async move { Ok(Box::new(dial_tcp(addr).await?) as Box<dyn Stream>) })
    }
}

/// Alternate the families, the family of the first address first, keeping
/// the order within each (RFC 8305, 4, with a First Address Family Count
/// of 1).
pub(crate) fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first_is_v6) = addrs.first().map(SocketAddr::is_ipv6) else {
        return addrs;
    };
    let mut out = Vec::with_capacity(addrs.len());
    let (lead, other): (Vec<_>, Vec<_>) =
        addrs.into_iter().partition(|a| a.is_ipv6() == first_is_v6);
    let (mut lead, mut other) = (lead.into_iter(), other.into_iter());
    loop {
        let (a, b) = (lead.next(), other.next());
        if a.is_none() && b.is_none() {
            return out;
        }
        out.extend(a);
        out.extend(b);
    }
}

/// Attempt the addresses in order, one more each [`ATTEMPT_DELAY`] or when
/// the latest one has failed; the first connection wins and the other
/// attempts are dropped. The error is that of the attempt that failed last.
async fn race(dialer: &dyn Dial, addrs: Vec<SocketAddr>) -> io::Result<Box<dyn Stream>> {
    let mut waiting: VecDeque<SocketAddr> = addrs.into();
    let mut running = FuturesUnordered::new();
    let mut started = 0usize;
    let mut last_start = Instant::now();
    let mut next_start = last_start;
    let mut failure = None;
    loop {
        if Instant::now() >= next_start
            && let Some(addr) = waiting.pop_front()
        {
            started = started.saturating_add(1);
            let number = started;
            last_start = Instant::now();
            next_start = last_start + ATTEMPT_DELAY;
            let attempt = dialer.dial(addr);
            running.push(async move { (number, attempt.await) });
        }
        if running.is_empty() && waiting.is_empty() {
            return Err(failure.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no addresses for the host")
            }));
        }
        tokio::select! {
            // A connection that is ready wins over starting another attempt.
            biased;
            Some((number, result)) = running.next(), if !running.is_empty() => match result {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    failure = Some(e);
                    if number == started {
                        next_start = next_start.min(last_start + ATTEMPT_FLOOR);
                    }
                }
            },
            () = tokio::time::sleep_until(next_start), if !waiting.is_empty() => {}
        }
    }
}

/// What a connection speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    /// HTTP/1.1.
    Http1,
    /// HTTP/2, selected by ALPN or by prior knowledge.
    Http2,
}

/// A connection ready for its first octet of HTTP.
pub(crate) struct Connected {
    /// TCP, or TLS for an `https` URL.
    pub(crate) stream: Box<dyn Stream>,
    /// What to speak on it.
    pub(crate) protocol: Protocol,
}

impl fmt::Debug for Connected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connected")
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

/// How the connections of one client are made.
pub(crate) struct Connector {
    resolver: Arc<dyn Resolve>,
    dialer: Arc<dyn Dial>,
    timeout: Option<Duration>,
    prior_knowledge: bool,
    tls: Tls,
}

impl fmt::Debug for Connector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connector")
            .field("resolver", &self.resolver)
            .field("timeout", &self.timeout)
            .field("prior_knowledge", &self.prior_knowledge)
            .finish_non_exhaustive()
    }
}

fn connection_failed(path: &str, source: io::Error) -> Error {
    Error::new(ErrorKind::ConnectionFailed, "connection failed")
        .with_path(path)
        .with_source(source)
}

impl Connector {
    /// The connector `cfg` asks for. Reads the `ca_bundle` file, if
    /// configured.
    pub(crate) fn new(cfg: &HttpConfig) -> Result<Self> {
        let resolver: Arc<dyn Resolve> = if cfg.rotate_dns {
            Arc::new(RotatingResolver::new())
        } else {
            Arc::new(SystemResolver)
        };
        Ok(Connector {
            resolver,
            dialer: Arc::new(TcpDialer),
            timeout: cfg.connect_timeout,
            prior_knowledge: cfg.http2 && cfg.http2_prior_knowledge,
            tls: Tls::new(cfg)?,
        })
    }

    /// Resolve with `resolver` instead.
    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn with_resolver(mut self, resolver: Arc<dyn Resolve>) -> Self {
        self.resolver = resolver;
        self
    }

    /// Open streams with `dialer` instead.
    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn with_dialer(mut self, dialer: Arc<dyn Dial>) -> Self {
        self.dialer = dialer;
        self
    }

    /// Open a connection to the origin of `url`, within the connect timeout
    /// (lookup, attempts and TLS handshake together). `http1_only` offers
    /// HTTP/1.1 alone, for an origin that asked for it. `path` is what a
    /// failure reports.
    pub(crate) async fn connect(
        &self,
        url: &Url,
        http1_only: bool,
        path: &str,
    ) -> Result<Connected> {
        self.bounded(self.establish(url, http1_only, path), path)
            .await
    }

    /// Open a connection that requests for `url` go out on through `proxy`:
    /// for an `https` URL a tunnel with TLS to the origin inside, else a
    /// connection to the proxy itself. The protocol is that of the origin in
    /// the tunnel, or of the proxy; a tunnel is asked for over HTTP/1.1. The
    /// connect timeout bounds all of it. `http1_only` as for
    /// [`Connector::connect`].
    pub(crate) async fn connect_via(
        &self,
        url: &Url,
        proxy: &Proxy,
        user_agent: Option<&HeaderValue>,
        http1_only: bool,
        path: &str,
    ) -> Result<Connected> {
        let attempt = self.establish_via(url, proxy, user_agent, http1_only, path);
        self.bounded(attempt, path).await
    }

    async fn bounded(
        &self,
        attempt: impl Future<Output = Result<Connected>>,
        path: &str,
    ) -> Result<Connected> {
        match self.timeout {
            None => attempt.await,
            Some(limit) => tokio::time::timeout(limit, attempt)
                .await
                .unwrap_or_else(|_| {
                    Err(Error::new(ErrorKind::Timeout, "request timed out")
                        .with_path(path)
                        .with_source(io::Error::new(io::ErrorKind::TimedOut, "connect timed out")))
                }),
        }
    }

    /// TCP to the host and port of `url`.
    async fn open(&self, url: &Url, path: &str) -> Result<Box<dyn Stream>> {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| invalid_request(path))?;
        let host = url.host().ok_or_else(|| invalid_request(path))?;
        let addrs = match &host {
            Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(*ip), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(*ip), port)],
            Host::Domain(name) => {
                let mut addrs = self
                    .resolver
                    .resolve(name)
                    .await
                    .map_err(|e| connection_failed(path, e))?;
                for a in &mut addrs {
                    a.set_port(port);
                }
                interleave(dedup(addrs))
            }
        };
        race(self.dialer.as_ref(), addrs)
            .await
            .map_err(|e| connection_failed(path, e))
    }

    async fn establish(&self, url: &Url, http1_only: bool, path: &str) -> Result<Connected> {
        let https = is_https(url).ok_or_else(|| invalid_request(path))?;
        let tcp = self.open(url, path).await?;
        let (stream, selected_h2) = if https {
            let host = url.host().ok_or_else(|| invalid_request(path))?;
            self.tls
                .handshake(&host, tcp, http1_only)
                .await
                .inspect_err(|e| log_refused_certificate(url, e))
                .map_err(|e| handshake_failed(path, e))?
        } else {
            (tcp, false)
        };
        // With prior knowledge HTTP/2 is spoken also to a TLS server that
        // selected nothing, as before (plan A5).
        let protocol = self.protocol(http1_only, selected_h2);
        Ok(Connected { stream, protocol })
    }

    fn protocol(&self, http1_only: bool, selected_h2: bool) -> Protocol {
        if !http1_only && (self.prior_knowledge || selected_h2) {
            Protocol::Http2
        } else {
            Protocol::Http1
        }
    }

    async fn establish_via(
        &self,
        url: &Url,
        proxy: &Proxy,
        user_agent: Option<&HeaderValue>,
        http1_only: bool,
        path: &str,
    ) -> Result<Connected> {
        let https = is_https(url).ok_or_else(|| invalid_request(path))?;
        let address = proxy
            .address
            .as_ref()
            .map_err(|why| connection_failed(path, refused(why.clone())))?;
        let mut stream = self.open(address, path).await?;
        let mut selected_h2 = false;
        if address.scheme() == "https" {
            let host = address.host().ok_or_else(|| invalid_request(path))?;
            (stream, selected_h2) = self
                .tls
                .handshake_proxy(&host, stream, https, http1_only)
                .await
                .inspect_err(|e| log_refused_certificate(address, e))
                .map_err(|e| handshake_failed(path, e))?;
        }
        if https {
            let host = url.host().ok_or_else(|| invalid_request(path))?;
            let port = url
                .port_or_known_default()
                .ok_or_else(|| invalid_request(path))?;
            // An IPv6 literal keeps its brackets here.
            let authority = format!("{}:{port}", url.host_str().unwrap_or_default());
            let tunnel = proxy::tunnel(stream, &authority, user_agent, proxy.auth.as_ref())
                .await
                .map_err(|e| handshake_failed(path, e))?;
            (stream, selected_h2) = self
                .tls
                .handshake(&host, tunnel, http1_only)
                .await
                .inspect_err(|e| log_refused_certificate(url, e))
                .map_err(|e| handshake_failed(path, e))?;
        }
        let protocol = self.protocol(http1_only, selected_h2);
        Ok(Connected { stream, protocol })
    }
}

fn invalid_request(path: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, "invalid request").with_path(path)
}

fn is_https(url: &Url) -> Option<bool> {
    match url.scheme() {
        "http" => Some(false),
        "https" => Some(true),
        _ => None,
    }
}

/// Log that the certificate of the server at `url` was not accepted: RFC 9110,
/// 4.3.4 asks automated clients for more than the returned error. Host and
/// port only, for the rest of a URL may hold a secret.
fn log_refused_certificate(url: &Url, e: &io::Error) {
    if let Some(rustls::Error::InvalidCertificate(reason)) = find_in_chain(e) {
        tracing::error!(
            host = url.host_str().unwrap_or_default(),
            port = url.port_or_known_default(),
            ?reason,
            "TLS certificate verification failed"
        );
    }
}

/// A TLS failure is final; anything else while connecting is not.
fn handshake_failed(path: &str, e: io::Error) -> Error {
    if is_tls_error(&e) {
        Error::new(ErrorKind::ConnectionFailed, "TLS handshake failed")
            .with_path(path)
            .with_retryable(false)
            .with_source(e)
    } else {
        connection_failed(path, e)
    }
}
