//! The boundary between the client's policy and the HTTP stack below it.
//! Above it are only the types of `fsfast-http-proto` (and `url::Url`); the
//! stack's own types are named below it.
//!
//! [`Stack::send`] takes a [`WireRequest`] and returns, in two stages, a
//! [`WireResponse`]: status, version, headers and a source of `Bytes` chunks.
//! The stages are apart because the caller treats their failures
//! differently: a request that cannot be built is returned at once, while a
//! failed exchange is counted, reported to the tuner and the limiter.
//!
//! Which stack a client uses is decided once, when it is built. Both are
//! named by enums, not trait objects, so the seam costs a request no
//! allocation and no indirect call.

pub(crate) mod legacy;
pub(crate) mod native;

use std::ffi::OsString;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, Result};
use fsfast_engine::stats::Stats;
use fsfast_http_proto::header::HeaderMap;
use fsfast_http_proto::{Method, StatusCode, Version};
use futures::future::Either;
use futures::stream::BoxStream;
use url::Url;

pub(crate) use self::native::proxy::{ProxyVariables, fuzz_route};

use crate::config::HttpConfig;
use crate::idle::Activity;
use crate::request::RequestBody;

/// The variable that selects the stack while there are two
/// (docs/phases/http-client-plan.md, section 8).
pub(crate) const ENV_HTTP_CLIENT: &str = "FSFAST_HTTP_CLIENT";

/// What the choice of stack reads from the process environment, as a value,
/// so that a test passes its own instead of changing the process.
#[derive(Debug, Clone, Default)]
pub(crate) struct Environment {
    /// `FSFAST_HTTP_CLIENT`.
    pub(crate) http_client: Option<OsString>,
    /// The proxy variables, for the native stack (reqwest reads its own).
    pub(crate) proxy: ProxyVariables,
    /// What the native stack opens connections with, instead of TCP.
    #[cfg(any(test, feature = "sim"))]
    pub(crate) dialer: Option<Dialer>,
    /// What the native stack looks names up with, instead of `getaddrinfo`.
    #[cfg(any(test, feature = "sim"))]
    pub(crate) resolver: Option<Arc<dyn native::connect::Resolve>>,
    /// How the native stack makes its HTTP/2 connections.
    #[cfg(test)]
    pub(crate) h2: Option<native::h2::Options>,
}

impl Environment {
    /// The process environment: the only place [`ENV_HTTP_CLIENT`] is read.
    pub(crate) fn from_process() -> Self {
        Environment {
            // dst-allow(environment): read once per client; tests pass an Environment instead
            http_client: std::env::var_os(ENV_HTTP_CLIENT),
            proxy: ProxyVariables::from_process(),
            #[cfg(any(test, feature = "sim"))]
            dialer: None,
            #[cfg(any(test, feature = "sim"))]
            resolver: None,
            #[cfg(test)]
            h2: None,
        }
    }
}

/// A dialer a test or a simulated world hands to the native stack.
#[cfg(any(test, feature = "sim"))]
#[derive(Clone)]
pub(crate) struct Dialer(pub(crate) Arc<dyn native::connect::Dial>);

#[cfg(any(test, feature = "sim"))]
impl std::fmt::Debug for Dialer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dialer")
    }
}

/// The HTTP stack of one client, with its connection pool.
pub(crate) enum Stack {
    /// reqwest.
    Legacy(legacy::Client),
    /// Our own.
    Native(native::Client),
}

/// One attempt of a request, as the policy above hands it down.
pub(crate) struct WireRequest<'a> {
    pub(crate) method: &'a Method,
    /// With the client's query parameters.
    pub(crate) url: Url,
    pub(crate) headers: &'a HeaderMap,
    /// A one-shot stream is taken out of it when the request is built.
    pub(crate) body: &'a RequestBody,
    /// The request's own total timeout.
    pub(crate) timeout: Option<Duration>,
    /// Counts the body bytes sent.
    pub(crate) stats: &'a Arc<Stats>,
    /// Marked by the body as the stack takes it (see [`crate::idle`]). A
    /// stack that never marks it makes the caller report a streamed upload as
    /// lost when HTTP/1.0 or a redirect answers.
    pub(crate) activity: &'a Activity,
}

/// A request that is built and not yet sent.
pub(crate) enum Pending {
    Legacy(legacy::Pending),
    Native(native::Pending),
}

/// A response: what stands before the body, and the body to be read.
pub(crate) struct WireResponse {
    pub(crate) head: Head,
    pub(crate) body: Body,
}

/// What stands before the body of a response.
#[derive(Debug)]
pub(crate) struct Head {
    pub(crate) status: StatusCode,
    pub(crate) version: Version,
    pub(crate) headers: HeaderMap,
}

/// The body of a response, read chunk by chunk.
pub(crate) enum Body {
    Legacy(legacy::Body),
    Native(native::Body),
}

impl Stack {
    /// The stack `env` asks for, set up for `cfg`.
    pub(crate) fn new(cfg: &HttpConfig, env: &Environment) -> Result<Self> {
        match env.http_client.as_ref().map(|v| v.to_string_lossy()) {
            None => {}
            Some(v) if v.is_empty() || v == "reqwest" => {}
            Some(v) if v == "native" => {
                let client = native::Client::new(cfg, &env.proxy)?;
                #[cfg(any(test, feature = "sim"))]
                let client = match &env.dialer {
                    Some(dialer) => {
                        let dialer = dialer.0.clone();
                        client.with_connector(|c| c.with_dialer(dialer))?
                    }
                    None => client,
                };
                #[cfg(any(test, feature = "sim"))]
                let client = match &env.resolver {
                    Some(resolver) => {
                        let resolver = resolver.clone();
                        client.with_connector(|c| c.with_resolver(resolver))?
                    }
                    None => client,
                };
                #[cfg(test)]
                let client = match &env.h2 {
                    Some(options) => client.with_h2(options.clone()),
                    None => client,
                };
                return Ok(Stack::Native(client));
            }
            Some(v) => {
                return Err(Error::invalid_input(format!(
                    "{ENV_HTTP_CLIENT} must be `reqwest` or `native`, not {v:?}"
                )));
            }
        }
        // A world that replaces the network must not reach the real one.
        #[cfg(any(test, feature = "sim"))]
        if env.dialer.is_some() || env.resolver.is_some() {
            return Err(Error::invalid_input(format!(
                "a dialer or resolver needs {ENV_HTTP_CLIENT}=native"
            )));
        }
        // Options only our own client can act on: reqwest has no such
        // thing, and a `storage_options` dict that names one stays usable.
        if cfg.http2_connections > 1 || cfg.http2_ping {
            tracing::warn!(
                "http2_connections and http2_ping have no effect without {ENV_HTTP_CLIENT}=native"
            );
        }
        legacy::Client::new(cfg).map(Stack::Legacy)
    }

    /// The value of [`ENV_HTTP_CLIENT`] that names this stack.
    #[cfg(test)]
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Stack::Legacy(_) => "reqwest",
            Stack::Native(_) => "native",
        }
    }

    /// What the pool of our own client holds.
    #[cfg(feature = "sim")]
    pub(crate) fn pool_state(&self) -> Option<crate::sim::PoolState> {
        match self {
            Stack::Legacy(_) => None,
            Stack::Native(c) => {
                let (idle_http1, http2_connections, http2_streams) = c.pool_state();
                Some(crate::sim::PoolState {
                    idle_http1,
                    http2_connections,
                    http2_streams,
                })
            }
        }
    }

    /// Build `req`. Nothing is sent yet.
    pub(crate) fn send(&self, req: WireRequest<'_>) -> Result<Pending> {
        match self {
            Stack::Legacy(c) => c.request(req).map(Pending::Legacy),
            Stack::Native(c) => c.request(req).map(Pending::Native),
        }
    }
}

impl Pending {
    /// Send the request and wait for the response head. `path` is what a
    /// failure reports.
    pub(crate) fn response(self, path: &str) -> impl Future<Output = Result<WireResponse>> {
        match self {
            Pending::Legacy(p) => Either::Left(p.response(path)),
            // On the heap: it is several KiB, which every future that waits for
            // a request would otherwise hold inline, with either client. In
            // the S3 backend that overflowed the 2 MiB stack of a thread.
            Pending::Native(p) => Either::Right(Box::pin(p.response(path))),
        }
    }
}

impl Body {
    /// The URL that answered, after redirects.
    pub(crate) fn url(&self) -> &Url {
        match self {
            Body::Legacy(b) => b.url(),
            Body::Native(b) => b.url(),
        }
    }

    /// The next chunk, `None` at the end. No timeout: the caller sets one.
    pub(crate) async fn chunk(&mut self, path: &str) -> Result<Option<Bytes>> {
        match self {
            Body::Legacy(b) => b.chunk(path).await,
            Body::Native(b) => b.chunk(path).await,
        }
    }

    /// The rest of the body as a stream.
    pub(crate) fn into_stream(self, path: Arc<str>) -> BoxStream<'static, Result<Bytes>> {
        match self {
            Body::Legacy(b) => b.into_stream(path),
            Body::Native(b) => b.into_stream(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use fsfast_core::ErrorKind;

    use super::*;
    use crate::{HttpClient, HttpConfig};

    fn build(value: Option<&str>) -> fsfast_core::Result<HttpClient> {
        HttpClient::builder(HttpConfig::default())
            .environment(Environment {
                http_client: value.map(OsString::from),
                ..Environment::default()
            })
            .build()
    }

    // spec: none
    // Every future that waits for a request holds this one inline, and the S3
    // backend nests many: at 4 KiB it overflowed a thread's 2 MiB stack.
    #[tokio::test]
    async fn the_future_of_a_request_is_small() {
        for name in ["reqwest", "native"] {
            let env = Environment {
                http_client: Some(name.into()),
                ..Environment::default()
            };
            let stack = Stack::new(&HttpConfig::default(), &env).unwrap();
            let pending = stack
                .send(WireRequest {
                    method: &Method::GET,
                    url: Url::parse("http://127.0.0.1:1/x").unwrap(),
                    headers: &HeaderMap::new(),
                    body: &RequestBody::Empty,
                    timeout: None,
                    stats: &Arc::new(Stats::new()),
                    activity: &Activity::new(),
                })
                .unwrap();
            let size = std::mem::size_of_val(&pending.response("x"));
            assert!(size <= 1024, "{name}: {size} octets");
        }
    }

    // plan: K3
    // spec: none
    // docs/phases/http-client-plan.md, section 8, "How the client is chosen":
    // unset and `reqwest` are today's client. An empty value counts as unset,
    // as for the autotune variables.
    #[test]
    fn k3_unset_and_reqwest_select_todays_client() {
        for value in [None, Some(""), Some("reqwest")] {
            assert_eq!(build(value).unwrap().wire_name(), "reqwest", "{value:?}");
        }
    }

    // plan: K3
    // spec: none
    // Section 8, step 3.3d: `native` selects our own stack.
    #[test]
    fn k3_native_selects_our_own_client() {
        assert_eq!(build(Some("native")).unwrap().wire_name(), "native");
    }

    // plan: K3
    // spec: none
    // Section 8: "another value is an error when a client is built".
    #[test]
    fn k3_another_value_is_an_error() {
        for value in ["hyper", "Native", "reqwest ", "1"] {
            let e = build(Some(value)).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{value:?}");
            assert!(e.message().contains("FSFAST_HTTP_CLIENT"), "{e}");
            assert!(e.message().contains(value), "{e}");
        }
    }

    // plan: K3
    // spec: none
    // The process's own variable is what a client built without a snapshot
    // follows: a run "under native" cannot silently use reqwest. This holds
    // whatever the variable is set to, and changes nothing in the process.
    #[test]
    fn k3_a_client_follows_the_process_variable() {
        let set = std::env::var_os("FSFAST_HTTP_CLIENT");
        let built = HttpClient::new(HttpConfig::default());
        match set.as_deref().map(|v| v.to_str()) {
            None | Some(Some("" | "reqwest")) => {
                assert_eq!(built.unwrap().wire_name(), "reqwest");
            }
            Some(Some("native")) => assert_eq!(built.unwrap().wire_name(), "native"),
            _ => assert_eq!(built.unwrap_err().kind(), ErrorKind::InvalidInput),
        }
    }
}
