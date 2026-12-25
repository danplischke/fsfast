//! Our own HTTP stack (docs/phases/http-client-plan.md, 7.1): the connector
//! ([`connect`], [`tls`]), the pool ([`pool`]) and the HTTP/1.1 driver
//! ([`h1`]), put together into one client.
//!
//! It serves HTTP/1.1, directly or through a proxy ([`proxy`]), and follows
//! redirects ([`redirect`]), deciding the route anew for each. HTTP/2 by
//! prior knowledge is not built yet (3.4d) and is refused with
//! `Unsupported`, never done another way. Until 3.4d a TLS connection offers
//! `http/1.1` alone to an origin and to a proxy.

pub(crate) mod connect;
mod h1;
mod pool;
pub(crate) mod proxy;
mod redirect;
pub(crate) mod tls;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_h1;
#[cfg(test)]
mod tests_proxy;
#[cfg(test)]
mod tests_redirect;
#[cfg(test)]
mod tests_sim;

use std::future::{Future, poll_fn};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{
    BodyDecoder, DecodeError, Decoded, RequestBody as Framing, RequestHead, Target,
    encode_request_head, has_option,
};
use fsfast_http_proto::header::{
    AUTHORIZATION, CONNECTION, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue,
};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use url::Url;

use self::connect::Connector;
use self::h1::{Conn, Failure, Source, Upload, exchange};
use self::pool::Pool;
use self::proxy::{Proxy, ProxyRules, ProxyVariables};
use self::redirect::{PROXY_AUTHORIZATION, Refused};
use super::{Head, WireRequest, WireResponse};
use crate::config::HttpConfig;
use crate::error::{find_in_chain, is_tls_error};
use crate::idle::{self, Activity, Tracked};
use crate::request::{
    BodyLengthMismatch, FILE_CHUNK, REUSABLE_BYTES_MAX, RequestBody, length_checked,
};

const ACCEPT: HeaderName = HeaderName::from_static("accept");
const USER_AGENT: HeaderName = HeaderName::from_static("user-agent");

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
    prior_knowledge: bool,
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
    head: Vec<u8>,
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
        Ok(Prepared { key, proxy, head })
    }
}

/// A response body.
pub(crate) struct Body {
    shared: Arc<Shared>,
    url: Url,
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

fn unsupported(what: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("FSFAST_HTTP_CLIENT=native: {what}"),
    )
    .with_retryable(false)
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
                pool: Pool::new(cfg.pool_max_idle_per_host, cfg.pool_idle_timeout),
                defaults: defaults(cfg)?,
                proxy: ProxyRules::new(&cfg.proxy, env)?,
                max_redirects: cfg.max_redirects,
                total_timeout: cfg.total_timeout,
                prior_knowledge: cfg.http2 && cfg.http2_prior_knowledge,
                no_pool: cfg.pool_max_idle_per_host == 0,
            }),
        })
    }

    /// Open connections with `dialer` instead of TCP.
    #[cfg(test)]
    pub(crate) fn with_dialer(mut self, dialer: Arc<dyn connect::Dial>) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            let connector = std::mem::replace(
                &mut shared.connector,
                Connector::new(&HttpConfig::default()).expect("the default configuration"),
            );
            shared.connector = connector.with_dialer(dialer);
        }
        self
    }

    /// Build `req`. Nothing is sent and no one-shot body is taken.
    pub(crate) fn request(&self, req: WireRequest<'_>) -> Result<Pending> {
        let shared = &self.shared;
        if shared.prior_knowledge {
            return Err(unsupported("HTTP/2 (prior knowledge) is not built yet"));
        }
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
        loop {
            let chunked = framing == Framing::Chunked;
            let mut upload = Upload::new(
                std::mem::take(&mut prepared.head),
                source(&body, framing, &stats, &activity),
                chunked,
            );
            let key = &prepared.key;
            let (answer, mut conn) = loop {
                let (mut conn, reused) = match shared.pool.checkout(key).await {
                    Some(conn) => (conn, true),
                    None => {
                        let connected = match &prepared.proxy {
                            None => shared.connector.connect(&url, true, path).await?,
                            Some(proxy) => {
                                let agent = shared.defaults.get(USER_AGENT);
                                shared
                                    .connector
                                    .connect_via(&url, proxy, agent, path)
                                    .await?
                            }
                        };
                        (Conn::new(connected.stream), false)
                    }
                };
                // HTTP/1.0 has no chunked coding (RFC 9112, 6.1).
                if chunked && conn.http10 {
                    shared.pool.put(key, conn);
                    return Err(
                        crate::client::body_would_be_lost("nothing was sent").with_path(path)
                    );
                }
                match exchange(&mut conn, &mut upload, &method, &activity).await {
                    Ok(answer) => break (answer, conn),
                    // A kept connection that was closed before it took an
                    // octet: the server has seen nothing of this request
                    // (plan 7.4).
                    Err(f) if reused && upload.accepted == 0 && f.is_closed() => {
                        tracing::debug!("kept connection was closed; sending on another");
                    }
                    Err(f) => return Err(f.into_error(path)),
                }
            };
            let head = answer.head;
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
                .map_err(|refused| {
                    match refused {
                        Refused::Limit => {
                            Error::new(ErrorKind::Protocol, "redirect error").with_retryable(false)
                        }
                        Refused::Scheme => Error::new(ErrorKind::InvalidInput, "invalid request"),
                    }
                    .with_path(path)
                })?,
            };
            conn.http10 = head.version == fsfast_http_proto::Version::HTTP_10;
            let mut response = Body {
                shared: shared.clone(),
                url,
                key: prepared.key,
                reusable: head.persistent && answer.sent && !close && !conn.read_failed,
                conn: Some(conn),
                decoder: BodyDecoder::new(head.body),
                complete: false,
                deadline,
            };
            if response.decoder.is_end() {
                response.finish();
            }
            let Some(hop) = next else {
                return Ok(WireResponse {
                    head: Head {
                        status: head.status,
                        version: head.version,
                        headers: head.headers,
                    },
                    body: super::Body::Native(response),
                });
            };
            url = response.url.clone();
            // The content of the redirect is not read; what has arrived of it
            // is taken, so that its connection may be kept.
            drop(response);
            redirect::strip(&mut headers, &url, &hop);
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

    pub(crate) async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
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

    pub(crate) fn into_stream(self, path: Arc<str>) -> BoxStream<'static, Result<Bytes>> {
        futures::stream::try_unfold((self, path), |(mut body, path)| async move {
            Ok(body.chunk(&path).await?.map(|piece| (piece, (body, path))))
        })
        .boxed()
    }
}

impl Drop for Body {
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
