//! Our own HTTP stack (docs/phases/http-client-plan.md, 7.1): the connector
//! ([`connect`], [`tls`]), the pool ([`pool`]) and the drivers of HTTP/1.1
//! ([`h1`]) and HTTP/2 ([`h2`]), put together into one client.
//!
//! It serves requests directly or through a proxy ([`proxy`]) and follows
//! redirects ([`redirect`]), deciding the route anew for each. HTTP/2 is
//! spoken where ALPN selects it, and by prior knowledge, which never falls
//! back to HTTP/1.1. A server that asks for HTTP/1.1 (`HTTP_1_1_REQUIRED`)
//! otherwise gets it: the pool key is HTTP/1.1 from then on.

pub(crate) mod connect;
mod h1;
pub(crate) mod h2;
mod pool;
pub(crate) mod proxy;
pub(super) mod redirect;
pub(crate) mod tls;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_h1;
#[cfg(test)]
mod tests_h2;
#[cfg(test)]
mod tests_proxy;
#[cfg(test)]
mod tests_redirect;
#[cfg(test)]
mod tests_semantics;
#[cfg(test)]
mod tests_sim;

use std::future::{Future, poll_fn};
use std::io;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_http_proto::h1::{
    BodyDecoder, DecodeError, Decoded, RequestBody as Framing, RequestHead, Target,
    encode_request_head, has_option,
};
use fsfast_http_proto::h2::conn::{ConnectionError, FailureKind, Request as H2Request, SendError};
use fsfast_http_proto::h2::frame::ErrorCode;
use fsfast_http_proto::header::{
    AUTHORIZATION, CONNECTION, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue,
};
use fsfast_http_proto::{Method, Version};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use url::Url;

use self::connect::{Connected, Connector, Protocol};
use self::h1::{Conn, Failure, Source, Upload, exchange};
use self::h2::{Content, Ended, H2Conn, StreamFailed, StreamHandle, Unopened};
use self::pool::{Origin, Pool};
use self::proxy::{Proxy, ProxyRules, ProxyVariables};
use self::redirect::PROXY_AUTHORIZATION;
use super::{Head, WireRequest, WireResponse};
use crate::config::HttpConfig;
use crate::error::{find_in_chain, is_tls_error};
use crate::idle::{self, Activity, Tracked};
use crate::request::{
    BodyLengthMismatch, FILE_CHUNK, REUSABLE_BYTES_MAX, RequestBody, length_checked,
};

const ACCEPT: HeaderName = HeaderName::from_static("accept");
const USER_AGENT: HeaderName = HeaderName::from_static("user-agent");

/// A map whose order of iteration depends on what was put into it and not on
/// a random key: what is woken or closed while walking it happens in the same
/// order in a simulated world's replay. No peer chooses the keys (stream
/// identifiers are ours; pool keys are bounded in number).
type OrderedByHistory<K, V> =
    std::collections::HashMap<K, V, std::hash::BuildHasherDefault<std::hash::DefaultHasher>>;

/// How often a request the server refused is sent again (plan 7.9, J4).
const MAX_REFUSALS: u32 = 2;

/// After a connection beyond the first could not be opened, how long requests
/// wait for a stream on the others before one more is tried.
const GROWTH_PAUSE: Duration = Duration::from_secs(1);

/// The stack of one client.
pub(crate) struct Client {
    shared: Arc<Shared>,
}

struct Shared {
    connector: Connector,
    pool: Pool,
    /// Sent with every request that has no field of the same name.
    defaults: HeaderMap,
    proxy: ProxyRules,
    max_redirects: Option<usize>,
    total_timeout: Option<Duration>,
    /// HTTP/2 may be offered, and is spoken without being offered.
    http2: bool,
    prior_knowledge: bool,
    h2: h2::Options,
    idle_timeout: Option<Duration>,
    /// No connection is kept: every request says so (RFC 9112, 9.3).
    no_pool: bool,
}

/// A request that is built and not yet sent.
pub(crate) struct Pending {
    shared: Arc<Shared>,
    method: Method,
    /// Without user information.
    url: Url,
    /// The fields of the request, the defaults among them.
    headers: HeaderMap,
    /// The first hop's.
    prepared: Prepared,
    framing: Framing,
    body: RequestBody,
    stats: Arc<Stats>,
    activity: Activity,
    timeout: Option<Duration>,
    /// The request says `Connection: close`.
    close: bool,
}

/// What one request of a redirect chain goes out as, and over what.
struct Prepared {
    /// The pool's: the origin and the route to it.
    key: Arc<str>,
    proxy: Option<Arc<Proxy>>,
    /// The head as HTTP/1.1 writes it.
    head: Vec<u8>,
    /// What HTTP/2 needs, where it may be spoken.
    h2: Option<H2Head>,
}

/// The parts of a request head that HTTP/2 writes itself.
struct H2Head {
    authority: String,
    /// As HTTP/1.1 writes it; the path and query begin at `path`.
    target: String,
    path: usize,
    /// The fields, where they differ from the request's.
    headers: Option<HeaderMap>,
}

impl Shared {
    /// The route and the head of a request. The proxy is chosen here, for
    /// every request of a chain anew.
    fn prepare(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        framing: Framing,
    ) -> std::result::Result<Prepared, String> {
        let host = url.host_str().ok_or("no host")?;
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let port = url.port_or_known_default().unwrap_or(0);
        let proxy = self.proxy.route(url).cloned();
        let key: Arc<str> = match &proxy {
            None => format!("{}://{host}:{port}", url.scheme()),
            Some(p) => format!("{}://{host}:{port} via {}", url.scheme(), p.id),
        }
        .into();
        // To a proxy that forwards, the request names the whole URL and
        // carries the proxy's credentials; no other request carries any.
        let forwarded = proxy.as_ref().filter(|_| url.scheme() == "http");
        let mut adjusted = None;
        match forwarded {
            Some(p) => {
                if let Some(auth) = &p.auth
                    && !headers.contains_key(PROXY_AUTHORIZATION)
                {
                    let mut with = headers.clone();
                    with.insert(PROXY_AUTHORIZATION, auth.clone());
                    adjusted = Some(with);
                }
            }
            None if headers.contains_key(PROXY_AUTHORIZATION) => {
                let mut without = headers.clone();
                without.remove(PROXY_AUTHORIZATION);
                adjusted = Some(without);
            }
            None => {}
        }
        let mut target = String::new();
        if forwarded.is_some() {
            target = format!("http://{authority}");
        }
        let path = target.len();
        target.push_str(url.path());
        if let Some(q) = url.query() {
            target.push('?');
            target.push_str(q);
        }
        let mut head = Vec::new();
        encode_request_head(
            &RequestHead {
                method,
                target: match forwarded {
                    Some(_) => Target::Absolute(&target),
                    None => Target::Origin(&target),
                },
                host: &authority,
                headers: adjusted.as_ref().unwrap_or(headers),
                body: framing,
            },
            &mut head,
        )
        .map_err(|e| e.to_string())?;
        // Where HTTP/2 may come out of the handshake, or is spoken without
        // one.
        let may_h2 = self.prior_knowledge
            || (self.http2
                && (url.scheme() == "https"
                    || forwarded
                        .is_some_and(|p| p.address.as_ref().is_ok_and(|a| a.scheme() == "https"))));
        let h2 = may_h2.then(|| {
            // HTTP/2 has no framing field to say the length: the field does,
            // as for HTTP/1.1.
            let length = match framing {
                Framing::Length(n) => Some(n),
                Framing::Empty if matches!(*method, Method::PUT | Method::POST | Method::PATCH) => {
                    Some(0)
                }
                Framing::Empty | Framing::Chunked => None,
            };
            if let Some(n) = length
                && !headers.contains_key(CONTENT_LENGTH)
            {
                let with = adjusted.get_or_insert_with(|| headers.clone());
                with.insert(CONTENT_LENGTH, HeaderValue::from(n));
            }
            H2Head {
                authority,
                target,
                path,
                headers: adjusted,
            }
        });
        Ok(Prepared {
            key,
            proxy,
            head,
            h2,
        })
    }

    /// A connection for the request, as HTTP/1.1 or with a stream on it.
    async fn acquire(
        &self,
        url: &Url,
        prepared: &Prepared,
        request: Option<&H2Request<'_>>,
        activity: &Activity,
        path: &str,
    ) -> Result<Lease> {
        let key = &prepared.key;
        if let Some(conn) = self.pool.checkout(key).await {
            return Ok(Lease::H1 { conn, reused: true });
        }
        let http1_only = self.pool.http1_required(key);
        let Some(request) = request.filter(|_| !http1_only) else {
            return self.connect_http1(url, prepared, http1_only, path).await;
        };
        let origin = self.pool.origin(key);
        let failures = origin.failures.load(Ordering::SeqCst);
        // With no one ahead, a free stream is taken at once.
        if origin.unqueued()
            && let Ok(stream) = self.open_on(&origin, request, activity, path)?
        {
            return Ok(Lease::H2 {
                stream,
                reused: true,
            });
        }
        // One at a time, in the order of arrival, while streams are short and
        // to connect where one HTTP/2 connection is expected.
        let _queued = origin.queue();
        let mut turn = None;
        loop {
            if turn.is_none() {
                turn = Some(origin.turn.lock().await);
            }
            let mut changed = pin!(origin.changed.notified());
            changed.as_mut().enable();
            // Looked at after `enable`: a mark set from now on wakes us.
            if origin.http1_required() {
                drop(turn.take());
                if let Some(conn) = self.pool.checkout(key).await {
                    return Ok(Lease::H1 { conn, reused: true });
                }
                return self.connect_http1(url, prepared, true, path).await;
            }
            let (connections, last) = match self.open_on(&origin, request, activity, path)? {
                Ok(stream) => {
                    return Ok(Lease::H2 {
                        stream,
                        reused: true,
                    });
                }
                Err(state) => state,
            };
            // One connection more only when the others have said how many
            // streams they take, and all of them are in use.
            let assumed = match connections {
                0 => None,
                n if n >= self.h2.connections => {
                    changed.await;
                    continue;
                }
                _ => match self.room_to_grow(&origin) {
                    Some(limit) => Some(limit),
                    None => {
                        changed.await;
                        continue;
                    }
                },
            };
            // Nothing to wait for on a connection: connect. Not in the turn,
            // so that no request waits for another's handshake, unless the
            // origin is expected to speak HTTP/2: it did last time, or the
            // client has prior knowledge. After an attempt they waited for
            // failed, the others do not wait for one another either.
            let alone = connections == 0
                && (!(self.prior_knowledge || last == Some(Protocol::Http2))
                    || origin.failures.load(Ordering::SeqCst) != failures);
            if alone {
                drop(turn.take());
                if let Some(conn) = self.pool.checkout(key).await {
                    return Ok(Lease::H1 { conn, reused: true });
                }
            }
            let connect = self.connect(url, prepared.proxy.as_deref(), false, path);
            let connected = if alone {
                unless_shared(&origin, connect).await
            } else {
                Some(connect.await)
            };
            // Another request's connection speaks HTTP/2: a stream on it.
            let Some(connected) = connected else {
                continue;
            };
            let connected = match connected {
                Ok(connected) => connected,
                // The connections there are still serve the request.
                Err(e) if connections > 0 => {
                    tracing::debug!(%e, "cannot open one connection more");
                    origin.known.lock().no_growth_until = Instant::now().checked_add(GROWTH_PAUSE);
                    continue;
                }
                Err(e) if alone && origin.has_h2() => {
                    tracing::debug!(%e, "cannot connect; there is a connection to share");
                    continue;
                }
                Err(e) => {
                    origin.failures.fetch_add(1, Ordering::SeqCst);
                    return Err(e);
                }
            };
            // Asked for HTTP/1.1 during the handshake.
            if connected.protocol == Protocol::Http2 && origin.http1_required() {
                continue;
            }
            origin.known.lock().last = Some(connected.protocol);
            match connected.protocol {
                Protocol::Http1 => {
                    return Ok(Lease::H1 {
                        conn: Conn::new(connected.stream),
                        reused: false,
                    });
                }
                Protocol::Http2 => {
                    if let Some(lease) =
                        self.start_h2(connected, &origin, assumed, request, activity, path)?
                    {
                        return Ok(lease);
                    }
                }
            }
        }
    }

    /// A new connection to be spoken HTTP/1.1 on. `http1_only` offers nothing
    /// else.
    async fn connect_http1(
        &self,
        url: &Url,
        prepared: &Prepared,
        http1_only: bool,
        path: &str,
    ) -> Result<Lease> {
        let connected = self
            .connect(url, prepared.proxy.as_deref(), http1_only, path)
            .await?;
        Ok(Lease::H1 {
            conn: Conn::new(connected.stream),
            reused: false,
        })
    }

    /// Whether one connection more may be opened now: the number of streams
    /// it is to assume until its server's `SETTINGS`.
    fn room_to_grow(&self, origin: &Origin) -> Option<u32> {
        let known = origin.known.lock();
        if known.no_growth_until.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        let mut least = u32::MAX;
        for conn in &known.h2 {
            least = least.min(conn.stream_limit()?);
        }
        Some(least.max(1))
    }

    /// A stream on one of the origin's connections, the least busy first; else
    /// how many connections there are and what the last handshake chose.
    fn open_on(
        &self,
        origin: &Origin,
        request: &H2Request<'_>,
        activity: &Activity,
        path: &str,
    ) -> Result<std::result::Result<StreamHandle, (usize, Option<Protocol>)>> {
        let mut known = origin.known.lock();
        if known.h2.len() > 1 {
            known.h2.sort_by_cached_key(|c| c.active_streams());
        }
        let mut i = 0;
        while let Some(conn) = known.h2.get(i) {
            match conn.open(request, activity) {
                Ok(stream) => return Ok(Ok(stream)),
                Err(Unopened::Full) => i += 1,
                // Its task closes it when its streams have ended.
                Err(Unopened::Gone) => {
                    known.h2.remove(i);
                }
                Err(Unopened::Invalid(e)) => return Err(invalid_h2(e, path)),
            }
        }
        Ok(Err((known.h2.len(), known.last)))
    }

    /// Start the driver of a new HTTP/2 connection and open the first stream.
    /// `None` if the origin has all the connections it may keep: this one is
    /// closed, and the request is to use one of those.
    fn start_h2(
        &self,
        connected: Connected,
        origin: &Arc<Origin>,
        assumed_streams: Option<u32>,
        request: &H2Request<'_>,
        activity: &Activity,
        path: &str,
    ) -> Result<Option<Lease>> {
        let (conn, task) = H2Conn::start(
            connected.stream,
            &self.h2,
            self.idle_timeout,
            Arc::downgrade(origin),
            assumed_streams,
        );
        let keeps = !self.no_pool && self.idle_timeout != Some(Duration::ZERO);
        let (stream, kept) = {
            // Held from the count to the push: of handshakes that finish
            // together, no more than may be are kept.
            let mut known = origin.known.lock();
            if keeps && known.h2.len() >= self.h2.connections {
                drop(known);
                // With no stream, its task says `GOAWAY` and closes.
                conn.retire();
                drop(fsfast_core::task::spawn(task));
                return Ok(None);
            }
            let stream = match conn.open(request, activity) {
                Ok(stream) => stream,
                Err(Unopened::Invalid(e)) => return Err(invalid_h2(e, path)),
                // A new connection takes a stream.
                Err(Unopened::Full | Unopened::Gone) => {
                    return Err(connection_error(
                        io::Error::other("the new connection takes no stream"),
                        path,
                    ));
                }
            };
            let kept = keeps && !origin.http1_required();
            if kept {
                known.h2.push(conn.clone());
            }
            (stream, kept)
        };
        if kept {
            // Those still connecting give up and share it.
            origin.changed.notify_waiters();
        } else {
            conn.retire();
        }
        drop(fsfast_core::task::spawn(task));
        Ok(Some(Lease::H2 {
            stream,
            reused: false,
        }))
    }

    /// A new connection for `url`, by `proxy` if one applies.
    async fn connect(
        &self,
        url: &Url,
        proxy: Option<&Proxy>,
        http1_only: bool,
        path: &str,
    ) -> Result<Connected> {
        match proxy {
            None => self.connector.connect(url, http1_only, path).await,
            Some(proxy) => {
                let agent = self.defaults.get(USER_AGENT);
                self.connector
                    .connect_via(url, proxy, agent, http1_only, path)
                    .await
            }
        }
    }
}

/// The outcome of `connect`, or `None` once another request has brought
/// `origin` an HTTP/2 connection: the attempt is then dropped, which closes
/// it.
async fn unless_shared<F: Future>(origin: &Origin, connect: F) -> Option<F::Output> {
    let mut connect = pin!(connect);
    loop {
        let mut changed = pin!(origin.changed.notified());
        changed.as_mut().enable();
        // Looked at after `enable`: a connection added from now on wakes us.
        if origin.has_h2() {
            return None;
        }
        tokio::select! {
            // A handshake that is done is not thrown away: its connection is
            // kept, used or closed cleanly.
            biased;
            connected = &mut connect => return Some(connected),
            () = changed => {}
        }
    }
}

/// What a request goes out on. `reused`: the connection was there already.
enum Lease {
    H1 { conn: Conn, reused: bool },
    H2 { stream: StreamHandle, reused: bool },
}

/// A response body.
pub(crate) struct Body {
    /// The URL that answered.
    url: Url,
    source: BodySource,
}

/// Where the content of a response comes from.
enum BodySource {
    H1(H1Body),
    H2(H2Body),
}

/// The body of an HTTP/2 response. Dropping it resets what is left.
struct H2Body {
    stream: Option<StreamHandle>,
    complete: bool,
    /// The end of the total timeout.
    deadline: Option<Instant>,
}

/// The body of an HTTP/1.1 response.
struct H1Body {
    shared: Arc<Shared>,
    key: Arc<str>,
    /// Gone once the body is complete or has failed.
    conn: Option<Conn>,
    decoder: BodyDecoder,
    /// The connection may serve another request once the body was read.
    reusable: bool,
    complete: bool,
    /// The end of the total timeout.
    deadline: Option<Instant>,
}

fn connection_error(source: impl std::error::Error + Send + Sync + 'static, path: &str) -> Error {
    classify(source, path, "connection error")
}

fn body_lost(source: impl std::error::Error + Send + Sync + 'static, path: &str) -> Error {
    classify(
        source,
        path,
        "connection lost while reading the response body",
    )
}

/// The classes of plan 7.9 for a failed connection: TLS before everything.
fn classify(
    source: impl std::error::Error + Send + Sync + 'static,
    path: &str,
    what: &str,
) -> Error {
    let (what, retryable) = if is_tls_error(&source) {
        ("TLS handshake failed", false)
    } else {
        (what, true)
    };
    Error::new(ErrorKind::ConnectionFailed, what)
        .with_path(path)
        .with_retryable(retryable)
        .with_source(source)
}

fn invalid_h2(e: SendError, path: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, "invalid request")
        .with_path(path)
        .with_source(e)
}

/// Whether a stream failed because its connection was closed or reset, and
/// not for anything the server said or did wrong.
fn closed_under(failed: &StreamFailed) -> bool {
    matches!(
        failed.failure.kind,
        FailureKind::Connection(ConnectionError::Closed | ConnectionError::GoAway(_))
    ) && failed.io.as_ref().is_none_or(|e| {
        use io::ErrorKind as K;
        matches!(
            e.kind(),
            K::BrokenPipe
                | K::ConnectionReset
                | K::ConnectionAborted
                | K::NotConnected
                | K::UnexpectedEof
                | K::WriteZero
        )
    })
}

/// Whether the server said it requires HTTP/1.1.
fn asks_http1(failed: &StreamFailed) -> bool {
    matches!(
        failed.failure.kind,
        FailureKind::GoAway(ErrorCode::HTTP_1_1_REQUIRED)
            | FailureKind::Connection(ConnectionError::GoAway(ErrorCode::HTTP_1_1_REQUIRED))
    ) || reset_for_http1(failed)
}

/// Whether the server reset this very stream to ask for HTTP/1.1.
fn reset_for_http1(failed: &StreamFailed) -> bool {
    failed.failure.kind == FailureKind::Reset(ErrorCode::HTTP_1_1_REQUIRED)
}

fn timed_out(path: &str) -> Error {
    Error::new(ErrorKind::Timeout, "request timed out").with_path(path)
}

impl Failure {
    fn into_error(self, path: &str) -> Error {
        match self {
            Failure::Connection(e) => connection_error(e, path),
            Failure::Response(e) => connection_error(e, path),
            Failure::Content(e) => match find_in_chain::<BodyLengthMismatch>(&e) {
                Some(m) => Error::new(ErrorKind::Io, m.to_string())
                    .with_path(path)
                    .with_retryable(false)
                    .with_source(e),
                None => connection_error(e, path),
            },
            Failure::Http10Answer => crate::client::body_would_be_lost(
                "the request was sent without its content, and the server may have stored an \
                 empty file",
            )
            .with_path(path),
        }
    }
}

/// The fields every request of a client carries, as today's client sets them.
fn defaults(cfg: &HttpConfig) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    map.insert(ACCEPT, HeaderValue::from_static("*/*"));
    for (name, value) in &cfg.effective_headers()? {
        map.insert(name.clone(), value.clone());
    }
    let agent = cfg
        .user_agent
        .clone()
        .unwrap_or_else(|| format!("fsfast/{}", env!("CARGO_PKG_VERSION")));
    let agent = HeaderValue::try_from(agent)
        .map_err(|e| Error::invalid_input(format!("cannot build HTTP client: {e}")))?;
    map.insert(USER_AGENT, agent);
    Ok(map)
}

/// Take the user information out of `url` and return it as `Basic`
/// credentials, as today's client does.
fn take_credentials(url: &mut Url) -> Option<HeaderValue> {
    let decode = |s: &str| String::from_utf8(fsfast_text::percent::decode(s).into_owned()).ok();
    let user = decode(url.username())?;
    let password = url.password().and_then(decode);
    if user.is_empty() && password.is_none() {
        return None;
    }
    // Both calls succeed for a URL that has user information.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let pair = format!("{user}:{}", password.unwrap_or_default());
    let mut value = HeaderValue::try_from(format!(
        "Basic {}",
        crate::config::base64_encode(pair.as_bytes())
    ))
    .ok()?;
    value.set_sensitive(true);
    Some(value)
}

impl Client {
    /// Set up for `cfg`. Reads the `ca_bundle` file, if configured.
    pub(crate) fn new(cfg: &HttpConfig, env: &ProxyVariables) -> Result<Self> {
        Ok(Client {
            shared: Arc::new(Shared {
                connector: Connector::new(cfg)?,
                pool: Pool::new(
                    cfg.pool_max_idle_per_host,
                    cfg.pool_idle_timeout,
                    !(cfg.http2 && cfg.http2_prior_knowledge),
                ),
                defaults: defaults(cfg)?,
                proxy: ProxyRules::new(&cfg.proxy, env)?,
                max_redirects: cfg.max_redirects,
                total_timeout: cfg.total_timeout,
                http2: cfg.http2,
                prior_knowledge: cfg.http2 && cfg.http2_prior_knowledge,
                h2: h2::Options {
                    connections: cfg.http2_connections,
                    ping: cfg.http2_ping,
                    ..h2::Options::default()
                },
                idle_timeout: cfg.pool_idle_timeout,
                no_pool: cfg.pool_max_idle_per_host == 0,
            }),
        })
    }

    /// Open connections with `dialer` instead of TCP.
    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn with_connector(
        mut self,
        change: impl FnOnce(Connector) -> Connector,
    ) -> Result<Self> {
        let cfg = HttpConfig {
            // Stands in while the connector is changed; never connects.
            tls_verify: false,
            ..HttpConfig::default()
        };
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            let spare = Connector::new(&cfg)?;
            let connector = std::mem::replace(&mut shared.connector, spare);
            shared.connector = change(connector);
        }
        Ok(self)
    }

    /// What the pool holds: idle HTTP/1.1 connections, HTTP/2 connections
    /// and their open streams.
    #[cfg(feature = "sim")]
    pub(crate) fn pool_state(&self) -> (usize, usize, usize) {
        self.shared.pool.state()
    }

    /// Make HTTP/2 connections as `options` say.
    #[cfg(test)]
    pub(crate) fn with_h2(mut self, options: h2::Options) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.h2 = options;
        }
        self
    }

    /// Build `req`. Nothing is sent and no one-shot body is taken.
    pub(crate) fn request(&self, req: WireRequest<'_>) -> Result<Pending> {
        let shared = &self.shared;
        if let RequestBody::Stream(slot, _) = req.body
            && slot.lock().is_none()
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a streaming request body can only be sent once",
            )
            .with_retryable(false));
        }
        let invalid = |e: &dyn std::fmt::Display| {
            Error::new(ErrorKind::InvalidInput, "invalid request")
                .with_path(crate::request::redact_url(&req.url))
                .with_source(io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))
        };
        let mut url = req.url.clone();
        let credentials = take_credentials(&mut url);
        let mut headers = req.headers.clone();
        if let Some(credentials) = credentials
            && !headers.contains_key(AUTHORIZATION)
        {
            headers.insert(AUTHORIZATION, credentials);
        }
        for name in shared.defaults.keys() {
            if !headers.contains_key(name) {
                for value in shared.defaults.get_all(name) {
                    headers.append(name.clone(), value.clone());
                }
            }
        }
        if shared.no_pool && !has_option(&headers, "close") {
            headers.append(CONNECTION, HeaderValue::from_static("close"));
        }
        // The body's own length, else the one the caller states.
        let declared = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let length = req.body.len().or(declared);
        if let Some(n) = length
            && declared != Some(n)
        {
            headers.remove(CONTENT_LENGTH);
        }
        let framing = match length {
            Some(0) => Framing::Empty,
            Some(n) => Framing::Length(n),
            None => Framing::Chunked,
        };
        let prepared = shared
            .prepare(req.method, &url, &headers, framing)
            .map_err(|e| invalid(&e))?;
        Ok(Pending {
            close: has_option(&headers, "close"),
            shared: shared.clone(),
            method: req.method.clone(),
            url,
            headers,
            prepared,
            framing,
            body: req.body.clone(),
            stats: req.stats.clone(),
            activity: req.activity.clone(),
            timeout: req.timeout.or(shared.total_timeout),
        })
    }
}

/// The content of `body` as the pieces the driver writes: counted into
/// `stats`, at most [`idle::SLICE`] octets each, without copies, their
/// progress noted in `activity`.
fn source(body: &RequestBody, framing: Framing, stats: &Arc<Stats>, activity: &Activity) -> Source {
    let declared = match framing {
        Framing::Length(n) => Some(n),
        Framing::Empty => Some(0),
        Framing::Chunked => None,
    };
    let (body, stats, activity) = (body.clone(), stats.clone(), activity.clone());
    if let RequestBody::Empty = body {
        return Source::Done;
    }
    Source::Later(Box::new(move || {
        let exact = body.len().or(declared);
        let pieces: BoxStream<'static, io::Result<Bytes>> = match body {
            RequestBody::Empty => futures::stream::empty().boxed(),
            RequestBody::Bytes(b) => futures::stream::iter([Ok(b)]).boxed(),
            RequestBody::Chunks(c) => {
                futures::stream::iter((0..c.len()).filter_map(move |i| c.get(i).cloned().map(Ok)))
                    .boxed()
            }
            RequestBody::File { path, len } => length_checked(file(path), len).boxed(),
            RequestBody::Stream(slot, _) => {
                let stream = slot.lock().take().ok_or_else(|| {
                    io::Error::other("a streaming request body can only be sent once")
                })?;
                match declared {
                    Some(n) => length_checked(stream, n).boxed(),
                    None => stream,
                }
            }
        };
        let sliced = pieces
            .map_ok(|b| futures::stream::iter(idle::slices(b).map(Ok::<_, io::Error>)))
            .try_flatten()
            .inspect_ok(move |b| stats.add_bytes_written(b.len() as u64))
            .boxed();
        Ok(Tracked::new(sliced, activity, exact).boxed())
    }))
}

/// The octets of the file at `path`, in pieces of [`FILE_CHUNK`].
fn file(path: PathBuf) -> impl futures::Stream<Item = io::Result<Bytes>> + Send {
    futures::stream::once(tokio::fs::File::open(path))
        .map_ok(|file| {
            futures::stream::try_unfold(file, |mut file| async move {
                let mut piece = bytes::BytesMut::with_capacity(FILE_CHUNK);
                while piece.len() < FILE_CHUNK && file.read_buf(&mut piece).await? > 0 {}
                Ok::<_, io::Error>((!piece.is_empty()).then(|| (piece.freeze(), file)))
            })
        })
        .try_flatten()
}

impl Pending {
    /// Send the request and wait for the response head. `path` is what a
    /// failure reports.
    pub(crate) fn response(self, path: &str) -> impl Future<Output = Result<WireResponse>> {
        let path = path.to_owned();
        async move {
            let deadline = self.timeout.and_then(|t| Instant::now().checked_add(t));
            let attempt = self.run(deadline, &path);
            match deadline {
                Some(at) => tokio::time::timeout_at(at, attempt)
                    .await
                    .unwrap_or_else(|_| Err(timed_out(&path))),
                None => attempt.await,
            }
        }
    }

    async fn run(self, deadline: Option<Instant>, path: &str) -> Result<WireResponse> {
        let Pending {
            shared,
            mut method,
            mut url,
            mut headers,
            mut prepared,
            mut framing,
            mut body,
            stats,
            activity,
            close,
            ..
        } = self;
        let mut hops = 0;
        // Refusals the request has been sent again for (at most two, J4).
        let mut refused = 0;
        loop {
            let chunked = framing == Framing::Chunked;
            let declared = match framing {
                Framing::Length(n) => Some(n),
                Framing::Empty => Some(0),
                Framing::Chunked => None,
            };
            let request = prepared.h2.as_ref().map(|h| H2Request {
                method: &method,
                scheme: url.scheme(),
                authority: &h.authority,
                path: h.target.get(h.path..).unwrap_or("/"),
                headers: h.headers.as_ref().unwrap_or(&headers),
                end_stream: framing == Framing::Empty,
            });
            // The content as each protocol sends it, made when it is wanted.
            let mut upload: Option<Upload> = None;
            let mut content: Option<Content> = None;
            let new_content = || source(&body, framing, &stats, &activity);
            // A response head, its body, and whether the request was sent
            // whole and its connection may serve another.
            let (head, response) = loop {
                match shared
                    .acquire(&url, &prepared, request.as_ref(), &activity, path)
                    .await?
                {
                    Lease::H1 { mut conn, reused } => {
                        let upload = match &mut upload {
                            Some(upload) => upload,
                            none => {
                                // A one-shot body that was made ready for
                                // HTTP/2 goes on from there if no octet of it
                                // was taken, and is not to be had again if
                                // one was.
                                let source = match content.take() {
                                    Some(c) if matches!(body, RequestBody::Stream(..)) => {
                                        c.into_source().ok_or_else(|| {
                                            connection_error(
                                                io::Error::other(
                                                    "the request body was already taken",
                                                ),
                                                path,
                                            )
                                        })?
                                    }
                                    _ => new_content(),
                                };
                                none.insert(Upload::new(
                                    std::mem::take(&mut prepared.head),
                                    source,
                                    chunked,
                                ))
                            }
                        };
                        // HTTP/1.0 has no chunked coding (RFC 9112, 6.1).
                        if chunked && conn.http10 {
                            shared.pool.put(&prepared.key, conn);
                            return Err(crate::client::body_would_be_lost("nothing was sent")
                                .with_path(path));
                        }
                        match exchange(&mut conn, upload, &method, &activity).await {
                            Ok(answer) => {
                                let head = answer.head;
                                conn.http10 = head.version == Version::HTTP_10;
                                let reusable =
                                    head.persistent && answer.sent && !close && !conn.read_failed;
                                let mut response = H1Body {
                                    shared: shared.clone(),
                                    key: prepared.key.clone(),
                                    reusable,
                                    conn: Some(conn),
                                    decoder: BodyDecoder::new(head.body),
                                    complete: false,
                                    deadline,
                                };
                                if response.decoder.is_end() {
                                    response.finish();
                                }
                                break (
                                    Head {
                                        status: head.status,
                                        version: head.version,
                                        headers: head.headers,
                                    },
                                    BodySource::H1(response),
                                );
                            }
                            // A kept connection that was closed before it
                            // took an octet: the server has seen nothing of
                            // this request (plan 7.4).
                            Err(f) if reused && upload.accepted == 0 && f.is_closed() => {
                                tracing::debug!("kept connection was closed; sending on another");
                            }
                            Err(f) => return Err(f.into_error(path)),
                        }
                    }
                    Lease::H2 { stream, reused } => {
                        let content =
                            content.get_or_insert_with(|| Content::new(new_content(), declared));
                        let (failed, unstarted, answered) = match stream.exchange(content).await {
                            Ok((status, headers)) => {
                                break (
                                    Head {
                                        status,
                                        version: Version::HTTP_2,
                                        headers,
                                    },
                                    BodySource::H2(H2Body {
                                        stream: Some(stream),
                                        complete: false,
                                        deadline,
                                    }),
                                );
                            }
                            Err(Ended::Content(e)) => {
                                return Err(Failure::Content(e).into_error(path));
                            }
                            Err(Ended::Stream {
                                failed,
                                unstarted,
                                answered,
                            }) => (failed, unstarted, answered),
                        };
                        let replayable = !matches!(body, RequestBody::Stream(..));
                        // The server has seen nothing of it (7.4), or says it
                        // has not acted on it (7.9, J4).
                        if asks_http1(&failed) && !shared.prior_knowledge {
                            shared.pool.origin(&prepared.key).require_http1();
                            // Again over HTTP/1.1 if the server cannot have
                            // acted on it, and if all of its content can
                            // still be had.
                            let unseen = unstarted
                                || failed.failure.unprocessed
                                || (!answered && reset_for_http1(&failed));
                            if !unseen || !(replayable || !content.taken()) {
                                return Err(connection_error(failed, path));
                            }
                        } else if unstarted && reused && closed_under(&failed) {
                            if !replayable && !content.rewind() {
                                return Err(connection_error(failed, path));
                            }
                        } else if failed.failure.may_resend()
                            && refused < MAX_REFUSALS
                            && (replayable || !content.taken())
                        {
                            refused += 1;
                        } else {
                            return Err(connection_error(failed, path));
                        }
                        tracing::debug!(%failed, "sending the request again");
                        if replayable {
                            *content = Content::new(new_content(), declared);
                        }
                    }
                }
            };
            // A body is sent again only if the client holds it as one buffer.
            let resendable = match &body {
                RequestBody::Empty => true,
                RequestBody::Bytes(b) => b.len() <= REUSABLE_BYTES_MAX,
                _ => false,
            };
            let next = match shared.max_redirects {
                None => None,
                Some(limit) => redirect::follow(
                    &method,
                    &url,
                    resendable,
                    head.status,
                    &head.headers,
                    hops,
                    limit,
                )
                .map_err(|refused| refused.into_error(path))?,
            };
            let Some(hop) = next else {
                return Ok(WireResponse {
                    head,
                    body: super::Body::Native(Body {
                        url,
                        source: response,
                    }),
                });
            };
            // The content of the redirect is not read; what has arrived of it
            // is taken, so that its connection may be kept.
            drop(response);
            for name in redirect::left_behind(&url, &hop) {
                headers.remove(name);
            }
            if hop.drop_content {
                body = RequestBody::Empty;
                framing = Framing::Empty;
            }
            method = hop.method;
            url = hop.url;
            hops += 1;
            prepared = shared
                .prepare(&method, &url, &headers, framing)
                .map_err(|e| {
                    Error::new(ErrorKind::InvalidInput, "invalid request")
                        .with_path(path)
                        .with_source(io::Error::new(io::ErrorKind::InvalidInput, e))
                })?;
        }
    }
}

impl Body {
    pub(crate) fn url(&self) -> &Url {
        &self.url
    }

    pub(crate) async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
        match &mut self.source {
            BodySource::H1(b) => b.chunk(path).await,
            BodySource::H2(b) => b.chunk(path).await,
        }
    }

    pub(crate) fn into_stream(self, path: Arc<str>) -> BoxStream<'static, Result<Bytes>> {
        futures::stream::try_unfold((self, path), |(mut body, path)| async move {
            Ok(body.chunk(&path).await?.map(|piece| (piece, (body, path))))
        })
        .boxed()
    }
}

impl H2Body {
    async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
        if self.complete {
            return Ok(None);
        }
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            self.stream = None;
            return Err(timed_out(path));
        }
        let Some(stream) = &self.stream else {
            return Err(body_lost(DecodeError::Incomplete, path));
        };
        let next = poll_fn(|cx| stream.poll_chunk(cx));
        let next = match self.deadline {
            Some(at) => match tokio::time::timeout_at(at, next).await {
                Ok(next) => next,
                Err(_) => {
                    self.stream = None;
                    return Err(timed_out(path));
                }
            },
            None => next.await,
        };
        match next {
            Ok(Some((piece, last))) => {
                if last {
                    self.complete = true;
                    self.stream = None;
                }
                Ok(Some(piece))
            }
            Ok(None) => {
                self.complete = true;
                self.stream = None;
                Ok(None)
            }
            Err(failed) => {
                self.stream = None;
                Err(body_lost(failed, path))
            }
        }
    }
}

impl H1Body {
    /// The body is complete: the connection goes back if it may, and if the
    /// server sent nothing beyond the response (RFC 9112, 9.2).
    fn finish(&mut self) {
        self.complete = true;
        if let Some(conn) = self.conn.take()
            && self.reusable
            && conn.rbuf.is_empty()
        {
            self.shared.pool.put(&self.key, conn);
        }
    }

    async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
        if self.complete {
            return Ok(None);
        }
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            self.conn = None;
            return Err(timed_out(path));
        }
        let mut cause: Option<io::Error> = None;
        loop {
            // A connection dropped after a failure: the body is not complete.
            let Some(conn) = self.conn.as_mut() else {
                return Err(body_lost(DecodeError::Incomplete, path));
            };
            match self.decoder.decode(&mut conn.rbuf) {
                Ok(Decoded::Data(piece)) => {
                    if self.decoder.is_end() {
                        self.finish();
                    }
                    return Ok(Some(piece));
                }
                Ok(Decoded::End) => {
                    self.finish();
                    return Ok(None);
                }
                Ok(Decoded::More) => {}
                Err(e) => {
                    self.conn = None;
                    return Err(match cause {
                        Some(cause) => body_lost(cause, path),
                        None => body_lost(e, path),
                    });
                }
            }
            let fill = poll_fn(|cx| conn.poll_fill(cx));
            let read = match self.deadline {
                Some(at) => match tokio::time::timeout_at(at, fill).await {
                    Ok(read) => read,
                    Err(_) => {
                        self.conn = None;
                        return Err(timed_out(path));
                    }
                },
                None => fill.await,
            };
            match read {
                Ok(0) => self.decoder.eof(!conn.read_failed),
                Ok(_) => {}
                Err(e) => {
                    cause = Some(e);
                    self.decoder.eof(false);
                }
            }
        }
    }
}

impl Drop for H1Body {
    fn drop(&mut self) {
        // A body dropped half-read closes its connection, unless all that was
        // left of it has arrived already (plan 7.5).
        while !self.complete && self.reusable {
            let Some(conn) = self.conn.as_mut() else {
                return;
            };
            match self.decoder.decode(&mut conn.rbuf) {
                Ok(Decoded::Data(_)) if !self.decoder.is_end() => {}
                Ok(Decoded::Data(_) | Decoded::End) => self.finish(),
                Ok(Decoded::More) | Err(_) => return,
            }
        }
    }
}
