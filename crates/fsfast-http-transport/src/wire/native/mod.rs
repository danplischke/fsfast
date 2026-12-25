//! Our own HTTP stack (docs/phases/http-client-plan.md, 7.1).
//!
//! So far it holds the connector ([`connect`]): name resolution, address
//! fallback, socket options, TLS and ALPN (step 3.3c). The HTTP/1.1 driver
//! and the pool (step 3.3d) call it; until then a client that asks for this
//! stack is refused (see [`super::Stack::new`]). Proxies are step 3.3f.

pub(crate) mod connect;
pub(crate) mod tls;

#[cfg(test)]
mod tests;
