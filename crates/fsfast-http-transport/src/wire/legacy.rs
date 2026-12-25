//! The stack made of reqwest (removed with it,
//! docs/phases/http-client-plan.md step 3.5b): the client set up from an
//! [`HttpConfig`], one request, its response body, and the conversions
//! between our HTTP types and those of the `http` crate, which reqwest
//! speaks.
//!
//! What our types hold, the `http` crate's hold too, except
//! that its map has a limit on the number of names: more are an error.
//!
//! The other way there is one difference: the `http` crate takes a `"` in a
//! name that came over HTTP/2, where HTTP/2 itself asks only for the minimal
//! check of RFC 9113, 8.2.1. It is no token (RFC 9110, 5.1) and our types
//! refuse it. The server has acted on the request by then, so such a field
//! is left out of the response and the request does not fail.
//!
//! The conversions run once or twice per request, so they are built not to allocate per
//! field: values cross to reqwest without a copy, and the header fields of a
//! response are copied into one buffer.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use fsfast_http_proto::{Method, StatusCode, Version};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use reqwest::Proxy;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header as theirs;
use tokio::time::Instant;
use url::Url;

use super::native::redirect;
use super::{Head, WireRequest, WireResponse};
use crate::client::no_proxy_is_wildcard;
use crate::config::{HttpConfig, ProxyConfig};
use crate::error::{find_in_chain, is_tls_error};
use crate::idle::{self, Activity, Tracked};
use crate::request::{
    FILE_CHUNK, REUSABLE_BYTES_MAX, RequestBody, UNTRACKED_MIN_RATE, length_checked,
};
use crate::resolver::{RotatingResolver, dedup, rotate};

/// A reqwest client and what of the configuration a request needs.
pub(crate) struct Client {
    client: reqwest::Client,
    /// Sent with every request that has no field of the same name. reqwest is
    /// given only the user agent of them: it would add them to every request
    /// of a redirect chain, and which fields those carry is decided here.
    defaults: theirs::HeaderMap,
    max_redirects: Option<usize>,
    total_timeout: Option<Duration>,
}

/// A built request.
pub(crate) struct Pending {
    client: reqwest::Client,
    request: reqwest::Request,
    /// What the requests after a redirect are made of; `None`: redirects are
    /// the caller's.
    chain: Option<Box<Chain>>,
}

/// The state of a redirect chain. reqwest follows none: the rules are those
/// of our own client ([`redirect`]).
struct Chain {
    limit: usize,
    method: Method,
    url: Url,
    headers: theirs::HeaderMap,
    /// The content is empty or in `body`, so it can be sent again.
    resendable: bool,
    body: Option<Bytes>,
    /// Bounds the whole chain.
    timeout: Option<Duration>,
}

/// A response body.
pub(crate) struct Body(reqwest::Response);

impl Client {
    /// Set up for `cfg`. Reads the `ca_bundle` file, if configured.
    pub(crate) fn new(cfg: &HttpConfig) -> Result<Self> {
        let mut defaults = theirs::HeaderMap::new();
        defaults.insert(theirs::ACCEPT, theirs::HeaderValue::from_static("*/*"));
        for (name, value) in &headers(&cfg.effective_headers()?)? {
            defaults.insert(name.clone(), value.clone());
        }
        let agent = cfg
            .user_agent
            .clone()
            .unwrap_or_else(|| format!("fsfast/{}", env!("CARGO_PKG_VERSION")));
        let agent = theirs::HeaderValue::try_from(agent)
            .map_err(|e| Error::invalid_input(format!("cannot build HTTP client: {e}")))?;
        defaults.insert(theirs::USER_AGENT, agent.clone());
        let mut b = reqwest::Client::builder()
            // For the `CONNECT` to a proxy, which reqwest writes.
            .user_agent(agent)
            .pool_max_idle_per_host(cfg.pool_max_idle_per_host)
            .pool_idle_timeout(cfg.pool_idle_timeout)
            .tcp_nodelay(true)
            // Followed in `Pending::response`.
            .redirect(reqwest::redirect::Policy::none())
            .tls_danger_accept_invalid_certs(!cfg.tls_verify);
        if let Some(t) = cfg.connect_timeout {
            b = b.connect_timeout(t);
        }
        // `read_timeout` is enforced by fsfast (see `crate::idle`), not by
        // reqwest: reqwest's is a fixed deadline from sending the request
        // to the response head, which cuts off any upload that takes longer
        // to transmit, however steadily it progresses.
        if let Some(t) = cfg.total_timeout {
            b = b.timeout(t);
        }
        if !cfg.http2 {
            b = b.http1_only();
        } else {
            if cfg.http2_prior_knowledge {
                b = b.http2_prior_knowledge();
            }
            // Large parallel downloads multiplexed on one HTTP/2 connection
            // are otherwise capped by the default 64 KiB flow-control windows.
            b = b.http2_adaptive_window(true);
        }
        if !cfg.tls_verify {
            tracing::warn!("TLS certificate verification is disabled");
        }
        if let Some(path) = &cfg.ca_bundle {
            // Construction-time only and small: read synchronously.
            let pem = std::fs::read(path).map_err(|e| {
                Error::invalid_input(format!("cannot read ca_bundle {path:?}: {e}"))
            })?;
            let certs = reqwest::Certificate::from_pem_bundle(&pem)
                .map_err(|e| Error::invalid_input(format!("invalid ca_bundle {path:?}: {e}")))?;
            if certs.is_empty() {
                return Err(Error::invalid_input(format!(
                    "ca_bundle {path:?} contains no certificates"
                )));
            }
            b = b.tls_certs_merge(certs);
        }
        match &cfg.proxy {
            // reqwest (hyper-util) reads the variables when the client is
            // built. Its NO_PROXY matcher applies `*` to host names only,
            // so IP-literal URLs would still be proxied; curl and Python's
            // `proxy_bypass_environment` bypass every host.
            ProxyConfig::Environment if no_proxy_is_wildcard() => b = b.no_proxy(),
            ProxyConfig::Environment => {}
            ProxyConfig::Disabled => b = b.no_proxy(),
            ProxyConfig::Url { url, auth } => {
                let mut p = Proxy::all(url.as_str())
                    .map_err(|e| Error::invalid_input(format!("invalid proxy URL: {e}")))?;
                if let Some(a) = auth {
                    p = p.basic_auth(&a.login, &a.password);
                }
                b = b.no_proxy().proxy(p);
            }
        }
        if cfg.rotate_dns {
            b = b.dns_resolver(Arc::new(RotatingResolver::new()));
        }
        let client = b
            .build()
            .map_err(|e| Error::invalid_input(format!("cannot build HTTP client: {e}")))?;
        Ok(Client {
            client,
            defaults,
            max_redirects: cfg.max_redirects,
            total_timeout: cfg.total_timeout,
        })
    }

    /// Build `req`.
    pub(crate) fn request(&self, req: WireRequest<'_>) -> Result<Pending> {
        let resends = self.max_redirects.is_some_and(|n| n > 0);
        let (body, explicit_len) = req.body.to_reqwest(req.stats, req.activity, resends)?;
        // hyper sends no Content-Length for an empty body, but RFC 9110 §8.6
        // wants one when the method gives the content a meaning (aiohttp
        // and curl send `Content-Length: 0`; S3-style servers reject an
        // empty PUT without it with 411).
        let explicit_len = explicit_len.or_else(|| {
            (req.body.is_empty()
                && matches!(*req.method, Method::PUT | Method::POST | Method::PATCH))
            .then_some(0)
        });
        let mut headers = headers(req.headers)?;
        if let Some(len) = explicit_len {
            headers.insert(reqwest::header::CONTENT_LENGTH, len.into());
        }
        let mut rb = self
            .client
            .request(method(req.method)?, req.url)
            .headers(headers);
        if let Some(b) = body {
            rb = rb.body(b);
        }
        if let Some(t) = req.timeout {
            rb = rb.timeout(t);
        }
        let mut request = rb.build().map_err(|e| {
            let path = e.url().map(crate::request::redact_url);
            from_reqwest(e, path.as_deref().unwrap_or_default())
        })?;
        for (name, value) in &self.defaults {
            if let theirs::Entry::Vacant(entry) = request.headers_mut().entry(name) {
                entry.insert(value.clone());
            }
        }
        let chain = self.max_redirects.map(|limit| {
            let body = match req.body {
                RequestBody::Bytes(b) if resends && b.len() <= REUSABLE_BYTES_MAX => {
                    Some(b.clone())
                }
                _ => None,
            };
            Box::new(Chain {
                limit,
                method: req.method.clone(),
                url: without_fragment(request.url().clone()),
                headers: request.headers().clone(),
                resendable: body.is_some() || matches!(req.body, RequestBody::Empty),
                body,
                timeout: req.timeout.or(self.total_timeout),
            })
        });
        Ok(Pending {
            client: self.client.clone(),
            request,
            chain,
        })
    }
}

impl Pending {
    pub(crate) fn response(self, path: &str) -> impl Future<Output = Result<WireResponse>> {
        let Pending {
            client,
            request,
            mut chain,
        } = self;
        let sending = client.execute(request);
        async move {
            let deadline = chain
                .as_ref()
                .and_then(|c| Instant::now().checked_add(c.timeout?));
            let mut r = sending.await.map_err(|e| from_reqwest(e, path))?;
            let mut head = head(&r)?;
            let mut hops = 0;
            while let Some(chain) = &mut chain
                && let Some(mut request) = chain.next(&head, hops, path)?
            {
                // Before the next request, which may then use the connection.
                drop(r);
                hops += 1;
                *request.timeout_mut() =
                    deadline.map(|at| at.saturating_duration_since(Instant::now()));
                r = client
                    .execute(request)
                    .await
                    .map_err(|e| from_reqwest(e, path))?;
                head = self::head(&r)?;
            }
            Ok(WireResponse {
                head,
                body: super::Body::Legacy(Body(r)),
            })
        }
    }
}

/// The URL reported after a redirect has none, as reqwest had it.
fn without_fragment(mut url: Url) -> Url {
    url.set_fragment(None);
    url
}

impl Chain {
    /// The request that follows the response with this `head`, after `hops`
    /// redirects.
    fn next(&mut self, head: &Head, hops: usize, path: &str) -> Result<Option<reqwest::Request>> {
        let next = redirect::follow(
            &self.method,
            &self.url,
            self.resendable,
            head.status,
            &head.headers,
            hops,
            self.limit,
        )
        .map_err(|refused| refused.into_error(path))?;
        let Some(hop) = next else {
            return Ok(None);
        };
        // For good: what is left behind here is on no later request either.
        for name in redirect::left_behind(&self.url, &hop) {
            self.headers.remove(name);
        }
        if hop.drop_content {
            self.resendable = true;
            self.body = None;
        }
        self.method = hop.method;
        self.url = without_fragment(hop.url);
        let mut request = reqwest::Request::new(method(&self.method)?, self.url.clone());
        *request.headers_mut() = self.headers.clone();
        *request.body_mut() = self.body.clone().map(reqwest::Body::from);
        Ok(Some(request))
    }
}

impl Body {
    pub(crate) fn url(&self) -> &Url {
        self.0.url()
    }

    pub(crate) async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
        self.0.chunk().await.map_err(|e| from_reqwest(e, path))
    }

    pub(crate) fn into_stream(self, path: Arc<str>) -> BoxStream<'static, Result<Bytes>> {
        self.0
            .bytes_stream()
            .map_err(move |e| from_reqwest(e, &path))
            .boxed()
    }
}

impl RequestBody {
    /// The reqwest body for one attempt, plus a `Content-Length` to set
    /// explicitly (for stream-backed bodies hyper cannot size on its own; it
    /// honours an explicit header instead of using chunked encoding).
    ///
    /// Sent bytes are counted into `stats`. Every chunk hyper takes from a
    /// stream body marks `activity` (the read timeout measures idleness, see
    /// [`crate::idle`]); chunks above [`idle::SLICE`] are handed over in
    /// zero-copy slices so progress stays visible.
    ///
    /// `follows_redirects` says whether the client may resend the body on a
    /// 307/308; only then is a small in-memory body sent as one reusable
    /// buffer (see [`REUSABLE_BYTES_MAX`]).
    pub(crate) fn to_reqwest(
        &self,
        stats: &Arc<Stats>,
        activity: &Activity,
        follows_redirects: bool,
    ) -> Result<(Option<reqwest::Body>, Option<u64>)> {
        fn tracked<S>(
            s: S,
            stats: &Arc<Stats>,
            activity: &Activity,
            len: Option<u64>,
        ) -> reqwest::Body
        where
            S: futures::Stream<Item = io::Result<Bytes>> + Send + 'static,
        {
            let stats = stats.clone();
            let sliced = s
                .map_ok(|b| futures::stream::iter(idle::slices(b).map(Ok::<_, io::Error>)))
                .try_flatten()
                .inspect_ok(move |b| stats.add_bytes_written(b.len() as u64))
                .boxed();
            reqwest::Body::wrap_stream(Tracked::new(sliced, activity.clone(), len))
        }
        Ok(match self {
            RequestBody::Empty => (None, None),
            RequestBody::Bytes(b) if follows_redirects && b.len() <= REUSABLE_BYTES_MAX => {
                // One reusable buffer: the redirect logic can resend it. Its
                // progress is invisible, so the idle clock starts late.
                stats.add_bytes_written(b.len() as u64);
                activity.defer(Duration::from_secs_f64(
                    b.len() as f64 / UNTRACKED_MIN_RATE as f64,
                ));
                (Some(reqwest::Body::from(b.clone())), None)
            }
            RequestBody::Bytes(b) => {
                let s = futures::stream::iter(std::iter::once(Ok::<_, io::Error>(b.clone())));
                let len = Some(b.len() as u64);
                (Some(tracked(s, stats, activity, len)), len)
            }
            RequestBody::Chunks(c) => {
                let len = self.len();
                let chunks = c.clone();
                let s = futures::stream::iter(
                    (0..chunks.len()).map(move |i| Ok::<_, io::Error>(chunks[i].clone())),
                );
                (Some(tracked(s, stats, activity, len)), len)
            }
            RequestBody::File { path, len } => {
                let path = path.clone();
                let s = futures::stream::once(async move { tokio::fs::File::open(path).await })
                    .map_ok(|f| tokio_util::io::ReaderStream::with_capacity(f, FILE_CHUNK))
                    .try_flatten();
                (
                    Some(tracked(
                        length_checked(s, *len),
                        stats,
                        activity,
                        Some(*len),
                    )),
                    Some(*len),
                )
            }
            RequestBody::Stream(slot, len) => {
                let s = slot.lock().take().ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidInput,
                        "a streaming request body can only be sent once",
                    )
                    .with_retryable(false)
                })?;
                match *len {
                    Some(n) => (
                        Some(tracked(length_checked(s, n), stats, activity, Some(n))),
                        Some(n),
                    ),
                    None => (Some(tracked(s, stats, activity, None)), None),
                }
            }
        })
    }
}

impl Resolve for RotatingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let turn = self.lookups.fetch_add(1, Ordering::Relaxed);
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // `lookup_host` runs getaddrinfo via spawn_blocking: the runtime
            // is never blocked. Port 0: the connector sets the real port.
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let addrs = rotate(dedup(addrs), turn);
            tracing::trace!(%host, ?addrs, "resolved");
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Map a transport failure.
pub(crate) fn from_reqwest(e: reqwest::Error, path: &str) -> Error {
    let e = e.without_url();
    if let Some(m) = find_in_chain::<crate::request::BodyLengthMismatch>(&e) {
        return Error::new(ErrorKind::Io, m.to_string())
            .with_path(path)
            .with_retryable(false)
            .with_source(e);
    }
    let (kind, retryable, what) = if e.is_timeout() {
        (ErrorKind::Timeout, None, "request timed out")
    } else if is_tls_error(&e) {
        (
            ErrorKind::ConnectionFailed,
            Some(false),
            "TLS handshake failed",
        )
    } else if e.is_connect() {
        (ErrorKind::ConnectionFailed, None, "connection failed")
    } else if e.is_builder() {
        (ErrorKind::InvalidInput, None, "invalid request")
    } else if e.is_redirect() {
        (ErrorKind::Protocol, Some(false), "redirect error")
    } else if e.is_decode() {
        // reqwest reports every failure while reading a response body as
        // "decode" (fsfast enables no decoders): a connection reset or a
        // server dying mid-transfer (hyper's IncompleteBody), an HTTP/2
        // stream reset, a broken chunked encoding. These are transport
        // failures, worth retrying like a failure before the response head.
        (
            ErrorKind::ConnectionFailed,
            None,
            "connection lost while reading the response body",
        )
    } else if e.is_body() || e.is_request() {
        (ErrorKind::ConnectionFailed, None, "connection error")
    } else {
        (ErrorKind::Io, None, "HTTP error")
    };
    let mut err = Error::new(kind, what).with_path(path).with_source(e);
    if let Some(r) = retryable {
        err = err.with_retryable(r);
    }
    err
}

/// The method as reqwest takes it.
pub(crate) fn method(m: &Method) -> Result<reqwest::Method> {
    Ok(match *m {
        Method::GET => reqwest::Method::GET,
        Method::HEAD => reqwest::Method::HEAD,
        Method::POST => reqwest::Method::POST,
        Method::PUT => reqwest::Method::PUT,
        Method::DELETE => reqwest::Method::DELETE,
        _ => reqwest::Method::from_bytes(m.as_str().as_bytes())
            .map_err(|e| Error::invalid_input(e.to_string()))?,
    })
}

/// An empty map with room for `names` names and a Content-Length, which the
/// caller may add.
fn room(names: usize) -> Result<theirs::HeaderMap> {
    theirs::HeaderMap::try_with_capacity(names.saturating_add(1)).map_err(too_many)
}

fn too_many(_: theirs::MaxSizeReached) -> Error {
    Error::invalid_input("too many header fields")
}

/// The header fields as reqwest takes them, in the same order and with
/// secrets marked as such.
pub(crate) fn headers(map: &HeaderMap) -> Result<theirs::HeaderMap> {
    let mut out = room(map.keys_len())?;
    for (name, value) in map {
        // Of a constant (almost every name) nothing is copied. It cannot
        // panic: our constants were held to the same rule or a stricter one.
        let name = match name.as_static() {
            Some(text) => theirs::HeaderName::from_static(text),
            None => theirs::HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| Error::invalid_input(e.to_string()))?,
        };
        let mut v = theirs::HeaderValue::from_maybe_shared(value.to_shared())
            .map_err(|e| Error::invalid_input(e.to_string()))?;
        v.set_sensitive(value.is_sensitive());
        out.try_append(name, v).map_err(too_many)?;
    }
    Ok(out)
}

/// The head of a response in our types.
pub(crate) fn head(resp: &reqwest::Response) -> Result<Head> {
    Ok(Head {
        status: StatusCode::from_u16(resp.status().as_u16())
            .map_err(|e| Error::protocol(e.to_string()))?,
        version: version(resp.version())?,
        headers: received(resp.headers()),
    })
}

fn version(v: reqwest::Version) -> Result<Version> {
    Ok(match v {
        reqwest::Version::HTTP_09 => Version::HTTP_09,
        reqwest::Version::HTTP_10 => Version::HTTP_10,
        reqwest::Version::HTTP_11 => Version::HTTP_11,
        reqwest::Version::HTTP_2 => Version::HTTP_2,
        reqwest::Version::HTTP_3 => Version::HTTP_3,
        other => return Err(Error::protocol(format!("unknown version {other:?}"))),
    })
}

/// The fields of a response, without those our types refuse.
fn received(map: &theirs::HeaderMap) -> HeaderMap {
    let len = |(n, v): (&theirs::HeaderName, &theirs::HeaderValue)| n.as_str().len() + v.len();
    let mut buf = Vec::with_capacity(map.iter().map(len).sum());
    for (n, v) in map {
        buf.extend_from_slice(n.as_str().as_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
    let mut buf = Bytes::from(buf);
    let mut out = HeaderMap::with_capacity(map.keys_len());
    for (n, v) in map {
        // Both are taken out of the buffer before either is judged: the next
        // field starts after them.
        let (name, value) = (buf.split_to(n.as_str().len()), buf.split_to(v.len()));
        let (Ok(name), Ok(mut value)) = (
            HeaderName::from_shared(name),
            HeaderValue::from_shared(value),
        ) else {
            tracing::debug!(name = n.as_str(), "invalid response header field left out");
            continue;
        };
        value.set_sensitive(v.is_sensitive());
        out.append(name, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use fsfast_core::ErrorKind;

    use super::*;

    fn fields() -> HeaderMap {
        let mut m = HeaderMap::new();
        m.append("Range", HeaderValue::from_static("bytes=0-9"));
        m.append("x-many", HeaderValue::from_static("1"));
        m.append("x-empty", HeaderValue::from_static(""));
        m.append("x-many", HeaderValue::from_bytes(b"\xff\t").unwrap());
        let mut secret = HeaderValue::from_static("hunter2");
        secret.set_sensitive(true);
        m.append("authorization", secret);
        m
    }

    // plan: B7
    // spec: none
    // Nothing is lost on the way to reqwest or back: the order of the
    // fields, repeated and empty ones, octets above 0x7F, and the mark of a
    // secret (which HTTP/2 needs to keep it out of its tables).
    #[test]
    fn b7_fields_cross_the_boundary_unchanged() {
        let ours = fields();
        let theirs = headers(&ours).unwrap();
        let list = |m: &HeaderMap| -> Vec<(String, Vec<u8>, bool)> {
            m.iter()
                .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec(), v.is_sensitive()))
                .collect()
        };
        let crossed: Vec<_> = theirs
            .iter()
            .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec(), v.is_sensitive()))
            .collect();
        assert_eq!(crossed, list(&ours));
        assert_eq!(crossed[1].0, "x-many");
        assert_eq!(crossed[2].0, "x-many", "values of a name stay together");
        assert_eq!(list(&received(&theirs)), crossed);
        for text in [format!("{theirs:?}"), format!("{:?}", received(&theirs))] {
            assert!(!text.contains("hunter2"), "{text}");
        }
    }

    // plan: B7
    // spec: none
    // Too many fields are an error of the request, not a panic: the `http`
    // crate's map holds 24,576 names at most (`HeaderMap::with_capacity`
    // panics beyond).
    #[test]
    fn b7_more_fields_than_the_stack_holds_are_an_error() {
        assert!(room(24_575).is_ok());
        for names in [24_576, 1 << 20, usize::MAX] {
            let e = room(names).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{names}");
        }
    }

    // plan: B7
    // spec: none
    // The `http` crate takes a double quote in a name that came over
    // HTTP/2. That field is left out; those around it keep their values.
    #[test]
    fn b7_a_name_that_is_no_token_costs_only_its_field() {
        let mut map = theirs::HeaderMap::new();
        for (n, v) in [("a", "1"), ("x\"y", "2"), ("b", "3")] {
            let n = theirs::HeaderName::from_lowercase(n.as_bytes()).unwrap();
            map.append(n, theirs::HeaderValue::from_static(v));
        }
        let got = received(&map);
        assert_eq!(format!("{got:?}"), r#"{"a": "1", "b": "3"}"#);
    }

    // plan: B7
    // spec: none
    #[test]
    fn b7_methods_and_versions_cross_the_boundary() {
        for m in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::CONNECT,
            Method::OPTIONS,
            Method::TRACE,
            Method::PATCH,
            Method::from_bytes(b"PROPFIND").unwrap(),
            Method::from_bytes(b"get").unwrap(),
        ] {
            assert_eq!(method(&m).unwrap().as_str(), m.as_str());
        }
        for (theirs, ours) in [
            (reqwest::Version::HTTP_09, Version::HTTP_09),
            (reqwest::Version::HTTP_10, Version::HTTP_10),
            (reqwest::Version::HTTP_11, Version::HTTP_11),
            (reqwest::Version::HTTP_2, Version::HTTP_2),
            (reqwest::Version::HTTP_3, Version::HTTP_3),
        ] {
            assert_eq!(version(theirs).unwrap(), ours);
        }
    }
}
