//! A minimal client for toxiproxy's control API
//! (<https://github.com/Shopify/toxiproxy#http-api>).
//!
//! The API is plain HTTP/1.1 with JSON bodies on the loopback interface, so
//! one request per connection over a raw `TcpStream` is enough: no HTTP
//! client, no proxy settings to honour (`NO_PROXY` is irrelevant), and
//! nothing shared with the fsfast clients under test.

use std::fmt;
use std::time::Duration;

use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Errors of the control API (the proxy is test infrastructure: a failure
/// here aborts the run instead of becoming a finding).
#[derive(Debug)]
pub struct ApiError(pub String);

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApiError {}

type Result<T> = std::result::Result<T, ApiError>;

/// One toxic: a fault toxiproxy applies to the bytes of a proxy's links.
#[derive(Debug, Clone, PartialEq)]
pub struct Toxic {
    /// Unique within its proxy.
    pub name: String,
    /// The kind and its attributes.
    pub kind: ToxicKind,
    /// `true`: client to server ("upstream"); `false`: server to client.
    pub upstream: bool,
    /// Probability that a given connection is affected, `0.0..=1.0`.
    pub toxicity: f64,
}

/// Toxiproxy's toxic types and their attributes.
#[derive(Debug, Clone, PartialEq)]
pub enum ToxicKind {
    /// Delay every chunk by `latency_ms` ± `jitter_ms`.
    Latency { latency_ms: u64, jitter_ms: u64 },
    /// Limit throughput to `rate_kbps` KB/s.
    Bandwidth { rate_kbps: u64 },
    /// Delay the close of a connection by `delay_ms`.
    SlowClose { delay_ms: u64 },
    /// Stop forwarding data, close after `timeout_ms` (0: never close, a
    /// black hole until the toxic is removed).
    Timeout { timeout_ms: u64 },
    /// Reset the connection (TCP RST) after `timeout_ms`.
    ResetPeer { timeout_ms: u64 },
    /// Close the connection after `bytes` bytes went through.
    LimitData { bytes: u64 },
    /// Cut the stream into pieces of `average_size` ± `size_variation`
    /// bytes, `delay_us` apart.
    Slicer {
        average_size: u64,
        size_variation: u64,
        delay_us: u64,
    },
}

impl ToxicKind {
    /// Toxiproxy's type name.
    pub fn type_name(&self) -> &'static str {
        match self {
            ToxicKind::Latency { .. } => "latency",
            ToxicKind::Bandwidth { .. } => "bandwidth",
            ToxicKind::SlowClose { .. } => "slow_close",
            ToxicKind::Timeout { .. } => "timeout",
            ToxicKind::ResetPeer { .. } => "reset_peer",
            ToxicKind::LimitData { .. } => "limit_data",
            ToxicKind::Slicer { .. } => "slicer",
        }
    }

    fn attributes(&self) -> Json {
        match *self {
            ToxicKind::Latency {
                latency_ms,
                jitter_ms,
            } => json!({"latency": latency_ms, "jitter": jitter_ms}),
            ToxicKind::Bandwidth { rate_kbps } => json!({"rate": rate_kbps}),
            ToxicKind::SlowClose { delay_ms } => json!({"delay": delay_ms}),
            ToxicKind::Timeout { timeout_ms } => json!({"timeout": timeout_ms}),
            ToxicKind::ResetPeer { timeout_ms } => json!({"timeout": timeout_ms}),
            ToxicKind::LimitData { bytes } => json!({"bytes": bytes}),
            ToxicKind::Slicer {
                average_size,
                size_variation,
                delay_us,
            } => json!({
                "average_size": average_size,
                "size_variation": size_variation,
                "delay": delay_us
            }),
        }
    }
}

impl fmt::Display for Toxic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} toxicity={:.2}",
            self.kind.type_name(),
            if self.upstream { "up" } else { "down" },
            self.kind.attributes(),
            self.toxicity
        )
    }
}

/// A connection to a toxiproxy server's control API.
#[derive(Debug, Clone)]
pub struct Toxiproxy {
    /// `host:port` of the API.
    addr: String,
}

/// A proxy created by [`Toxiproxy::create_proxy`].
#[derive(Debug, Clone)]
pub struct Proxy {
    /// The proxy's name.
    pub name: String,
    /// `host:port` the proxy listens on (the port toxiproxy picked).
    pub listen: String,
}

impl Toxiproxy {
    /// A client for the API at `url` (`http://host:port` or `host:port`).
    pub fn new(url: &str) -> Self {
        let addr = url
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_owned();
        Toxiproxy { addr }
    }

    async fn call(&self, method: &str, path: &str, body: Option<&Json>) -> Result<(u16, String)> {
        let fut = async {
            let mut s = TcpStream::connect(&self.addr)
                .await
                .map_err(|e| ApiError(format!("toxiproxy at {}: {e}", self.addr)))?;
            let body = body.map(Json::to_string).unwrap_or_default();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                self.addr,
                body.len()
            );
            s.write_all(req.as_bytes())
                .await
                .map_err(|e| ApiError(e.to_string()))?;
            let mut buf = Vec::new();
            s.read_to_end(&mut buf)
                .await
                .map_err(|e| ApiError(e.to_string()))?;
            let text = String::from_utf8_lossy(&buf).into_owned();
            let (head, rest) = text
                .split_once("\r\n\r\n")
                .ok_or_else(|| ApiError(format!("bad API response: {text:?}")))?;
            let status: u16 = head
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| ApiError(format!("bad API status line: {head:?}")))?;
            let chunked = head
                .to_ascii_lowercase()
                .contains("transfer-encoding: chunked");
            let body = if chunked {
                dechunk(rest)
            } else {
                rest.to_owned()
            };
            Ok((status, body))
        };
        tokio::time::timeout(Duration::from_secs(30), fut)
            .await
            .map_err(|_| ApiError(format!("toxiproxy API {method} {path} timed out")))?
    }

    async fn expect(&self, method: &str, path: &str, body: Option<&Json>) -> Result<String> {
        let (status, text) = self.call(method, path, body).await?;
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            Err(ApiError(format!(
                "toxiproxy API {method} {path}: HTTP {status}: {text}"
            )))
        }
    }

    /// The server's version string.
    pub async fn version(&self) -> Result<String> {
        self.expect("GET", "/version", None).await
    }

    /// Create a proxy listening on an ephemeral loopback port in front of
    /// `upstream` (`host:port`); an old proxy of the same name is replaced.
    pub async fn create_proxy(&self, name: &str, upstream: &str) -> Result<Proxy> {
        let _ = self.delete_proxy(name).await;
        let body = json!({
            "name": name,
            "listen": "127.0.0.1:0",
            "upstream": upstream,
            "enabled": true,
        });
        let text = self.expect("POST", "/proxies", Some(&body)).await?;
        let v: Json = serde_json::from_str(&text).map_err(|e| ApiError(e.to_string()))?;
        let listen = v["listen"]
            .as_str()
            .ok_or_else(|| ApiError(format!("proxy without listen address: {text}")))?
            .to_owned();
        Ok(Proxy {
            name: name.to_owned(),
            listen,
        })
    }

    /// Delete a proxy (closes its connections).
    pub async fn delete_proxy(&self, name: &str) -> Result<()> {
        self.expect("DELETE", &format!("/proxies/{name}"), None)
            .await
            .map(|_| ())
    }

    /// Add `toxic` to the proxy (it applies to existing connections too).
    pub async fn add_toxic(&self, proxy: &str, toxic: &Toxic) -> Result<()> {
        let body = json!({
            "name": toxic.name,
            "type": toxic.kind.type_name(),
            "stream": if toxic.upstream { "upstream" } else { "downstream" },
            "toxicity": toxic.toxicity,
            "attributes": toxic.kind.attributes(),
        });
        self.expect("POST", &format!("/proxies/{proxy}/toxics"), Some(&body))
            .await
            .map(|_| ())
    }

    /// Remove a toxic by name.
    pub async fn remove_toxic(&self, proxy: &str, name: &str) -> Result<()> {
        self.expect("DELETE", &format!("/proxies/{proxy}/toxics/{name}"), None)
            .await
            .map(|_| ())
    }

    /// Remove every toxic of the proxy.
    pub async fn clear_toxics(&self, proxy: &str) -> Result<()> {
        let text = self
            .expect("GET", &format!("/proxies/{proxy}/toxics"), None)
            .await?;
        let v: Json = serde_json::from_str(&text).map_err(|e| ApiError(e.to_string()))?;
        for t in v.as_array().into_iter().flatten() {
            if let Some(name) = t["name"].as_str() {
                self.remove_toxic(proxy, name).await?;
            }
        }
        Ok(())
    }
}

/// Decode a chunked transfer-encoded body.
fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toxic_json_and_chunked_bodies() {
        let t = Toxic {
            name: "t".into(),
            kind: ToxicKind::Slicer {
                average_size: 10,
                size_variation: 2,
                delay_us: 5,
            },
            upstream: false,
            toxicity: 0.5,
        };
        assert_eq!(
            t.kind.attributes(),
            json!({"average_size": 10, "size_variation": 2, "delay": 5})
        );
        assert!(t.to_string().starts_with("slicer down"));
        assert_eq!(dechunk("3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), "abcde");
    }
}
