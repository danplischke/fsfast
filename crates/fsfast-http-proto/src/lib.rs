//! HTTP value types and protocol cores for fsfast's own HTTP client, without
//! I/O: no socket, no clock, no runtime and no async function.
//!
//! * [`Method`], [`StatusCode`] and [`Version`];
//! * [`header`]: [`header::HeaderName`], [`header::HeaderValue`],
//!   [`header::HeaderMap`] and the names in use;
//! * [`h1`]: the HTTP/1.1 codec of RFC 9112;
//! * [`h2::frame`]: the frames of RFC 9113;
//! * [`hpack`]: the field compression of HTTP/2 (RFC 7541);
//! * [`validate`]: the checks of RFC 9110's grammar behind them.
//!
//! Every constructor checks its input, so a value that exists can be written
//! to the wire: no name, value or method holds a CR, an LF or a NUL.
//!
//! The types stand in for those of the `http` crate and accept, order and
//! print the same (the tests compare the two); `docs/phases/http-client-plan.md`,
//! 3.1 and 7.1, says why they exist. Only what fsfast uses is here.

pub mod h1;
pub mod h2;
pub mod header;
pub mod hpack;
pub mod types;
pub mod validate;

pub use types::{Method, StatusCode, Version};
