//! Our own HTTP stack (docs/phases/http-client-plan.md, 7.1): the connector
//! ([`connect`], [`tls`]), the pool ([`pool`]) and the HTTP/1.1 driver
//! ([`h1`]), put together into one client.
//!
//! It serves direct HTTP/1.1 requests. What is not built yet is refused with
//! `Unsupported`, never done another way: following a redirect (step 3.3e),
//! a proxy (3.3f), HTTP/2 by prior knowledge (3.4d). Until 3.4d a TLS
//! connection offers `http/1.1` alone.

pub(crate) mod connect;
mod h1;
mod pool;
pub(crate) mod proxy;
pub(crate) mod tls;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_h1;

use std::future::{Future, poll_fn};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_http_proto::h1::{
    BodyDecoder, DecodeError, Decoded, RequestBody as Framing, RequestHead, Target,
    encode_request_head, has_option,
};
use fsfast_http_proto::header::{
    AUTHORIZATION, CONNECTION, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue, LOCATION,
};
use fsfast_http_proto::{Method, StatusCode};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use url::Url;

use self::connect::Connector;
use self::h1::{Conn, Failure, Source, Upload, exchange};
use self::pool::Pool;
use self::proxy::{ProxyRules, ProxyVariables};
use super::{Head, WireRequest, WireResponse};
use crate::config::{HttpConfig, ProxyConfig};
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
    key: Arc<str>,
    head: Vec<u8>,
    framing: Framing,
    body: RequestBody,
    stats: Arc<Stats>,
    activity: Activity,
    timeout: Option<Duration>,
    /// The request says `Connection: close`.
    close: bool,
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
        if let ProxyConfig::Url { url, .. } = &cfg.proxy {
            let parsed = Url::parse(url)
                .ok()
                .filter(Url::has_host)
                .map_or_else(|| Url::parse(&format!("http://{url}")), Ok);
            parsed.map_err(|e| Error::invalid_input(format!("invalid proxy URL: {e}")))?;
        }
        Ok(Client {
            shared: Arc::new(Shared {
                connector: Connector::new(cfg)?,
                pool: Pool::new(cfg.pool_max_idle_per_host, cfg.pool_idle_timeout),
                defaults: defaults(cfg)?,
                proxy: ProxyRules::new(&cfg.proxy, env),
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
        if shared.proxy.applies(&req.url) {
            return Err(unsupported(
                "proxies are not built yet, and this request would go through one",
            ));
        }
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
        let host = url.host_str().ok_or_else(|| invalid(&"no host"))?;
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let port = url.port_or_known_default().unwrap_or(0);
        let key: Arc<str> = format!("{}://{host}:{port}", url.scheme()).into();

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
        let target = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let mut head = Vec::new();
        encode_request_head(
            &RequestHead {
                method: req.method,
                target: Target::Origin(&target),
                host: &authority,
                headers: &headers,
                body: framing,
            },
            &mut head,
        )
        .map_err(|e| invalid(&e))?;
        Ok(Pending {
            close: has_option(&headers, "close"),
            shared: shared.clone(),
            method: req.method.clone(),
            url,
            key,
            head,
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

/// Whether today's client would follow this response with another request
/// (tower-http's rules, plan 2.3 and 7.11), and if so where to.
fn redirect_target(
    method: &Method,
    url: &Url,
    body: &RequestBody,
    status: StatusCode,
    headers: &HeaderMap,
) -> Option<Url> {
    // A body is sent again only if the client holds it as one buffer.
    let resendable = match body {
        RequestBody::Empty => true,
        RequestBody::Bytes(b) => b.len() <= REUSABLE_BYTES_MAX,
        _ => false,
    };
    let follows = match status.as_u16() {
        301 | 302 => *method == Method::POST || resendable,
        303 => true,
        307 | 308 => resendable,
        _ => false,
    };
    if !follows {
        return None;
    }
    let location = headers.get(LOCATION)?.to_str().ok()?;
    url.join(location).ok()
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
        let shared = &self.shared;
        let chunked = self.framing == Framing::Chunked;
        let mut upload = Upload::new(
            self.head,
            source(&self.body, self.framing, &self.stats, &self.activity),
            chunked,
        );
        let (answer, conn) = loop {
            let (mut conn, reused) = match shared.pool.checkout(&self.key).await {
                Some(conn) => (conn, true),
                None => {
                    let connected = shared.connector.connect(&self.url, true, path).await?;
                    (Conn::new(connected.stream), false)
                }
            };
            // HTTP/1.0 has no chunked coding (RFC 9112, 6.1).
            if chunked && conn.http10 {
                shared.pool.put(&self.key, conn);
                return Err(crate::client::body_would_be_lost("nothing was sent").with_path(path));
            }
            match exchange(&mut conn, &mut upload, &self.method, &self.activity).await {
                Ok(answer) => break (answer, conn),
                // A kept connection that was closed before it took an octet:
                // the server has seen nothing of this request (plan 7.4).
                Err(f) if reused && upload.accepted == 0 && f.is_closed() => {
                    tracing::debug!("kept connection was closed; sending on another");
                }
                Err(f) => return Err(f.into_error(path)),
            }
        };
        let head = answer.head;
        if let Some(limit) = shared.max_redirects
            && let Some(to) = redirect_target(
                &self.method,
                &self.url,
                &self.body,
                head.status,
                &head.headers,
            )
        {
            let err = if !matches!(to.scheme(), "http" | "https") {
                Error::new(ErrorKind::InvalidInput, "invalid request")
            } else if limit == 0 {
                Error::new(ErrorKind::Protocol, "redirect error").with_retryable(false)
            } else {
                unsupported("following redirects is not built yet")
            };
            return Err(err.with_path(path));
        }
        let mut conn = conn;
        conn.http10 = head.version == fsfast_http_proto::Version::HTTP_10;
        let mut body = Body {
            shared: self.shared.clone(),
            url: self.url,
            key: self.key,
            reusable: head.persistent && answer.sent && !self.close && !conn.read_failed,
            conn: Some(conn),
            decoder: BodyDecoder::new(head.body),
            complete: false,
            deadline,
        };
        if body.decoder.is_end() {
            body.finish();
        }
        Ok(WireResponse {
            head: Head {
                status: head.status,
                version: head.version,
                headers: head.headers,
            },
            body: super::Body::Native(body),
        })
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
