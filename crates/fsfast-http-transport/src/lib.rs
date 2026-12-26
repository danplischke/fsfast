//! The HTTP client shared by fsfast's HTTP-based backends (http, s3, gcs,
//! azure, webdav). See docs/adr/0002-http-client.md for why it is built on
//! reqwest.
//!
//! * [`HttpConfig`]: timeouts, pool size, HTTP/2, TLS verification and extra
//!   roots, default headers, Basic auth, cookies, proxy, retries, redirects,
//!   DNS rotation; with option parsers for the aiohttp/fsspec names
//!   ([`HttpConfig::apply_client_kwargs`], [`HttpConfig::apply_request_kwargs`])
//!   and fsfast's own tuning names ([`HttpConfig::apply_fsfast_options`]).
//! * [`HttpClient`]: cheap to clone. [`HttpClient::send`] retries retry-safe
//!   requests (idempotent methods with replayable bodies, or requests marked
//!   safe) through [`fsfast_engine::retry`](mod@fsfast_engine::retry), limits concurrency per host with
//!   an [`fsfast_engine::aimd::AimdLimiter`], and records
//!   [`fsfast_engine::stats::Stats`].
//! * Errors: statuses map onto precise [`fsfast_core::ErrorKind`]s with
//!   [`fsfast_core::Detail::Http`]; an [`ErrorParser`] decodes service error
//!   bodies into [`fsfast_core::Detail::Code`] (see [`error`]).
//! * Bodies: requests from [`bytes::Bytes`] without copying
//!   ([`RequestBody`]); responses collected into one pre-sized buffer
//!   ([`Response::bytes`]) or streamed ([`Response::into_stream`]).
//! * Ranges: [`Response::range_bytes`] returns exactly the requested bytes
//!   whether the server answered 206, 200 or 416 ([`range`]).
//!
//! Proxies: by default `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and
//! `NO_PROXY` are honoured (see [`ProxyConfig`]).
//!
//! ```no_run
//! # async fn demo() -> fsfast_core::Result<()> {
//! use fsfast_core::ByteRange;
//! use fsfast_http_transport::{HttpClient, HttpConfig, Request};
//!
//! let client = HttpClient::new(HttpConfig::default())?;
//! let req = Request::get("https://example.com/data.bin")?
//!     .range(ByteRange::Bounded { start: 0, end: 4096 });
//! // Retries the request *and* the body transfer on transient failures.
//! let head = client
//!     .send_with(req, |resp| async move { resp.range_bytes(ByteRange::Bounded { start: 0, end: 4096 }).await })
//!     .await?;
//! assert!(head.data.len() <= 4096);
//! # Ok(()) }
//! ```

#![warn(missing_docs)]

mod client;
pub mod config;
pub mod error;
mod idle;
pub mod range;
pub mod request;
pub mod resolver;
pub mod response;
mod wire;

pub use client::{HttpClient, HttpClientBuilder};
pub use config::{AuthEncoding, BasicAuth, HttpConfig, ProxyConfig};
pub use error::{
    ErrorParser, ServiceError, log_display, parse_retry_after, status_kind, status_retryable,
};
pub use range::{ContentRange, RangeReply, classify_range_response, parse_content_range};
pub use request::{BodyLengthMismatch, Request, RequestBody, redact_url};
pub use resolver::RotatingResolver;
pub use response::{BodyStream, RangeBody, RangeFill, Response};
pub use wire::native::tls::certificate_verifier;

/// The seams of our own client for a simulated world
/// (`fsfast-sim`), and what a world may look at. Test-only.
#[cfg(feature = "sim")]
pub mod sim {
    pub use crate::wire::native::connect::{Dial, Resolve, Stream};

    /// What the connection pool holds.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PoolState {
        /// Idle HTTP/1.1 connections.
        pub idle_http1: usize,
        /// HTTP/2 connections that take new streams.
        pub http2_connections: usize,
        /// Streams open on those.
        pub http2_streams: usize,
    }
}

/// Re-exported HTTP types.
pub use fsfast_http_proto::{Method, StatusCode, Version, header};
/// Re-exported URL type.
pub use url::Url;

/// For the `no_proxy` fuzz target, not for use: whether the native client's
/// request for `url` would go through a proxy when `ALL_PROXY` is `value`
/// and `NO_PROXY` is `no`.
#[doc(hidden)]
pub fn fuzz_proxy_route(value: &str, no: &str, url: &Url) -> bool {
    wire::fuzz_route(value, no, url)
}
