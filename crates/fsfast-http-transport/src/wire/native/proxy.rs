//! Proxies (plan 7.3, E7 to E9): which one a request goes through, and the
//! `CONNECT` tunnel to an `https` origin.
//!
//! The rules for the environment are those of today's client (hyper-util's
//! matcher, plan 2.3), with our own correction that `*` in `NO_PROXY` covers
//! IP literals too. A value today's client ignores as unusable is ignored; a
//! value it takes as a proxy and we cannot use fails the request, so that no
//! proxy that applies is ever bypassed. Credentials are kept as a sensitive
//! header value, apart from the address, and appear in no error or `Debug`
//! output.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::{Buf, Bytes, BytesMut};
use fsfast_core::{Error, Result};
use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{
    RequestBody, RequestHead, ResponseParser, Target, encode_request_head,
};
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use url::Url;

use super::connect::Stream;
use super::redirect::PROXY_AUTHORIZATION;
use crate::config::{BasicAuth, ProxyConfig};

/// The proxy variables, as read when a client is built.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ProxyVariables {
    /// `REQUEST_METHOD` is set (CGI): no proxy variable is used at all.
    pub(crate) cgi: bool,
    /// `ALL_PROXY`, else `all_proxy`.
    pub(crate) all: String,
    /// `HTTP_PROXY`, else `http_proxy`.
    pub(crate) http: String,
    /// `HTTPS_PROXY`, else `https_proxy`.
    pub(crate) https: String,
    /// `NO_PROXY`, else `no_proxy`.
    pub(crate) no: String,
}

impl ProxyVariables {
    /// The process's: the first variable of each pair that is set, also when
    /// it is empty.
    pub(crate) fn from_process() -> Self {
        // dst-allow(environment): read once per client; tests pass their own values
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// The variables as `lookup` has them. A value that is not UTF-8 counts
    /// as unset.
    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let first = |names: [&str; 2]| {
            names
                .iter()
                .find_map(|n| lookup(n)?.into_string().ok())
                .unwrap_or_default()
        };
        ProxyVariables {
            cgi: lookup("REQUEST_METHOD").is_some(),
            all: first(["ALL_PROXY", "all_proxy"]),
            http: first(["HTTP_PROXY", "http_proxy"]),
            https: first(["HTTPS_PROXY", "https_proxy"]),
            no: first(["NO_PROXY", "no_proxy"]),
        }
    }
}

/// The variables' values may hold credentials: only which are set is shown.
impl fmt::Debug for ProxyVariables {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyVariables")
            .field("cgi", &self.cgi)
            .field("all", &!self.all.is_empty())
            .field("http", &!self.http.is_empty())
            .field("https", &!self.https.is_empty())
            .field("no", &self.no)
            .finish()
    }
}

/// One proxy of a client.
#[derive(Debug)]
pub(crate) struct Proxy {
    /// Tells the routes of one client apart in the pool.
    pub(crate) id: u8,
    /// `http://host:port/` or `https://host:port/`, without user
    /// information; else why no request can go through it.
    pub(crate) address: std::result::Result<Url, String>,
    /// For `Proxy-Authorization`; sensitive.
    pub(crate) auth: Option<HeaderValue>,
}

/// The `Basic` credentials of `userinfo`, split at its first `:` before it is
/// percent-decoded.
fn userinfo_auth(userinfo: &str) -> Option<HeaderValue> {
    let decode = |s: &str| String::from_utf8_lossy(&fsfast_text::percent::decode(s)).into_owned();
    let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let pair = format!("{}:{}", decode(user), decode(password));
    let mut value = HeaderValue::try_from(format!(
        "Basic {}",
        crate::config::base64_encode(pair.as_bytes())
    ))
    .ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// A proxy variable's value as today's client reads it; `None`: it is not
/// used.
fn parse_value(value: &str, id: u8) -> Option<Proxy> {
    let forbidden = |b: u8| !b.is_ascii_graphic() || br#""<>\^`{|}"#.contains(&b);
    if value.is_empty() || value.bytes().any(forbidden) {
        return None;
    }
    let (scheme, rest) = match value.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        // Without a scheme the value is an authority and nothing else.
        None if value.contains(['/', '?', '#']) => return None,
        None => ("http", value),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return None;
    }
    let (userinfo, host) = match authority.split_once('@') {
        Some((userinfo, host)) => (Some(userinfo), host),
        None => (None, authority),
    };
    if host.is_empty() {
        return None;
    }
    let scheme = if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else if matches!(scheme, "socks4" | "socks4a" | "socks5" | "socks5h") {
        return Some(Proxy {
            id,
            address: Err(format!("unsupported scheme {scheme}")),
            auth: None,
        });
    } else {
        return None;
    };
    let address = Url::parse(&format!("{scheme}://{host}/"))
        .ok()
        .filter(|u| u.has_host() && !host.contains('@'))
        .ok_or_else(|| "invalid proxy address".to_owned());
    Some(Proxy {
        id,
        address,
        auth: userinfo.and_then(userinfo_auth),
    })
}

/// The proxy of the `proxy` option: a URL, `http` when it has no scheme.
fn explicit(url: &str, auth: Option<&BasicAuth>) -> Result<Proxy> {
    // As today's client: `http://` is put in front only of a value that has
    // no scheme of its own (`host:port` looks like one without a host).
    let parsed = match Url::parse(url) {
        Ok(u) if u.has_host() => Ok(u),
        Ok(_) | Err(url::ParseError::RelativeUrlWithoutBase) => {
            Url::parse(&format!("http://{url}"))
        }
        Err(e) => Err(e),
    }
    .map_err(|e| Error::invalid_input(format!("invalid proxy URL: {e}")))?;
    let mut proxy = parse_value(parsed.as_str(), 0).unwrap_or_else(|| Proxy {
        id: 0,
        // Today's client would connect directly; a configured proxy is
        // never bypassed here.
        address: Err(format!("unsupported scheme {}", parsed.scheme())),
        auth: None,
    });
    if let Some(auth) = auth {
        proxy.auth = Some(auth.header_value()?);
    }
    Ok(proxy)
}

/// What a client's configuration says about proxies.
#[derive(Debug)]
pub(crate) enum ProxyRules {
    /// Never.
    Direct,
    /// Every request.
    Always(Arc<Proxy>),
    /// As the variables say.
    Environment {
        http: Option<Arc<Proxy>>,
        https: Option<Arc<Proxy>>,
        no: String,
    },
}

impl ProxyRules {
    pub(crate) fn new(config: &ProxyConfig, env: &ProxyVariables) -> Result<Self> {
        Ok(match config {
            ProxyConfig::Disabled => ProxyRules::Direct,
            ProxyConfig::Url { url, auth } => {
                ProxyRules::Always(Arc::new(explicit(url, auth.as_ref())?))
            }
            ProxyConfig::Environment if env.cgi => ProxyRules::Direct,
            ProxyConfig::Environment => {
                let read = |own: &str, id| {
                    parse_value(own, id)
                        .or_else(|| parse_value(&env.all, id))
                        .map(Arc::new)
                };
                ProxyRules::Environment {
                    http: read(&env.http, 1),
                    https: read(&env.https, 2),
                    no: env.no.clone(),
                }
            }
        })
    }

    /// The proxy the request for `url` goes through. Asked for every request,
    /// a redirected one included.
    pub(crate) fn route(&self, url: &Url) -> Option<&Arc<Proxy>> {
        match self {
            ProxyRules::Direct => None,
            ProxyRules::Always(proxy) => Some(proxy),
            ProxyRules::Environment { http, https, no } => {
                let proxy = match url.scheme() {
                    "https" => https,
                    _ => http,
                };
                proxy
                    .as_ref()
                    .filter(|_| !excluded(no, url.host_str().unwrap_or("")))
            }
        }
    }
}

/// Whether the `NO_PROXY` list `no` covers `host` (an IPv6 literal with or
/// without its brackets).
fn excluded(no: &str, host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let address = host.parse::<IpAddr>().ok();
    no.split(',').map(str::trim).any(|entry| {
        if entry == "*" {
            return true;
        }
        if let Some((net, bits)) = network(entry) {
            return address.is_some_and(|a| within(a, net, bits));
        }
        if let Ok(one) = entry.parse::<IpAddr>() {
            return address == Some(one);
        }
        address.is_none() && !entry.is_empty() && domain_covers(entry, host)
    })
}

/// `address/bits`, if `entry` is one.
fn network(entry: &str) -> Option<(IpAddr, u32)> {
    let (address, bits) = entry.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    // As `ipnet` reads it: digits alone, two for IPv4 and three for IPv6.
    let digits = if address.is_ipv4() { 2 } else { 3 };
    if bits.len() > digits || !bits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let bits: u32 = bits.parse().ok()?;
    (bits <= if address.is_ipv4() { 32 } else { 128 }).then_some((address, bits))
}

fn within(address: IpAddr, net: IpAddr, bits: u32) -> bool {
    let same = |a: u128, b: u128, width: u32| {
        // The host part is shifted out; a shift by the whole width is none.
        a.checked_shr(width - bits).unwrap_or(0) == b.checked_shr(width - bits).unwrap_or(0)
    };
    match (address, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => same(u32::from(a).into(), u32::from(n).into(), 32),
        (IpAddr::V6(a), IpAddr::V6(n)) => same(u128::from(a), u128::from(n), 128),
        _ => false,
    }
}

/// The name itself, or a subdomain of it; a leading dot in the entry changes
/// nothing.
fn domain_covers(entry: &str, host: &str) -> bool {
    let name = entry.strip_prefix('.').unwrap_or(entry);
    if host.eq_ignore_ascii_case(name) {
        return true;
    }
    let Some(at) = host.len().checked_sub(name.len()) else {
        return false;
    };
    let (Some(before), Some(tail)) = (host.as_bytes().get(..at), host.as_bytes().get(at..)) else {
        return false;
    };
    tail.eq_ignore_ascii_case(name.as_bytes()) && before.ends_with(b".")
}

/// For the `no_proxy` fuzz target: whether a request for `url` would go
/// through a proxy when `ALL_PROXY` is `value` and `NO_PROXY` is `no`.
pub(crate) fn fuzz_route(value: &str, no: &str, url: &Url) -> bool {
    let env = ProxyVariables {
        all: value.to_owned(),
        no: no.to_owned(),
        ..ProxyVariables::default()
    };
    ProxyRules::new(&ProxyConfig::Environment, &env).is_ok_and(|rules| rules.route(url).is_some())
}

/// Why the proxy did not open a tunnel, worded as today's client words it.
#[derive(Debug)]
struct Refused(io::Error);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("client error (Connect)")
    }
}

impl std::error::Error for Refused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// `error`, as the cause of a failed connect.
pub(super) fn refused(error: impl Into<String>) -> io::Error {
    io::Error::other(Refused(io::Error::other(error.into())))
}

/// Ask the proxy behind `stream` for a tunnel to `authority` (`host:port`)
/// and return the stream through it. The request carries the client's user
/// agent and the proxy's credentials and nothing else. The response head has
/// the limits of any response head; the content of a refusal is not read.
pub(super) async fn tunnel(
    mut stream: Box<dyn Stream>,
    authority: &str,
    user_agent: Option<&HeaderValue>,
    auth: Option<&HeaderValue>,
) -> io::Result<Box<dyn Stream>> {
    let mut headers = HeaderMap::new();
    if let Some(agent) = user_agent {
        headers.insert(HeaderName::from_static("user-agent"), agent.clone());
    }
    if let Some(auth) = auth {
        headers.insert(PROXY_AUTHORIZATION, auth.clone());
    }
    let mut head = Vec::new();
    encode_request_head(
        &RequestHead {
            method: &Method::CONNECT,
            target: Target::Authority(authority),
            host: authority,
            headers: &headers,
            body: RequestBody::Empty,
        },
        &mut head,
    )
    .map_err(|e| refused(format!("tunnel error: {e}")))?;
    // `Host`, as today's client writes it on a CONNECT.
    let name = b"\r\nhost: ";
    if let Some(at) = head.windows(name.len()).position(|w| w == name)
        && let Some(h) = head.get_mut(at + 2)
    {
        *h = b'H';
    }
    stream.write_all(&head).await?;
    stream.flush().await?;

    let mut parser = ResponseParser::new(&Method::CONNECT);
    let mut read = BytesMut::new();
    let response = loop {
        if let Some(response) = parser
            .parse(&mut read)
            .map_err(|e| refused(format!("tunnel error: {e}")))?
        {
            break response;
        }
        read.reserve(1024);
        if stream.read_buf(&mut read).await? == 0 {
            return Err(refused("tunnel error: unexpected end of file"));
        }
    };
    match response.status.as_u16() {
        200..=299 if read.is_empty() => Ok(stream),
        // What came with the head is the tunnel's.
        200..=299 => Ok(Box::new(Prefixed {
            read: read.freeze(),
            stream,
        })),
        407 => Err(refused("tunnel error: proxy authorization required")),
        status => Err(refused(format!(
            "tunnel error: unsuccessful: status {status}"
        ))),
    }
}

/// A stream with octets in front that were read already.
struct Prefixed {
    read: Bytes,
    stream: Box<dyn Stream>,
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read.is_empty() {
            return Pin::new(&mut self.stream).poll_read(cx, buf);
        }
        let n = self.read.len().min(buf.remaining());
        if let Some(piece) = self.read.get(..n) {
            buf.put_slice(piece);
            self.read.advance(n);
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applies(vars: &ProxyVariables, url: &str) -> bool {
        ProxyRules::new(&ProxyConfig::Environment, vars)
            .unwrap()
            .route(&Url::parse(url).unwrap())
            .is_some()
    }

    // plan: E7
    // spec: none
    // The rules of today's client (plan 2.3; hyper-util 0.1.21,
    // client/proxy/matcher.rs, read on 2026-12-25).
    #[test]
    fn a_host_is_bypassed_only_where_todays_client_connects_directly() {
        let vars = ProxyVariables {
            http: "http://proxy:1".into(),
            https: "http://proxy:2".into(),
            no: " example.com, .corp.test,10.0.0.0/8, 192.168.1.1,::1,fd00::/8".into(),
            ..ProxyVariables::default()
        };
        for direct in [
            "http://example.com/",
            "https://a.example.com/",
            "http://EXAMPLE.com:8080/",
            "http://corp.test/",
            "http://x.corp.test/",
            "http://10.255.0.1/",
            "http://192.168.1.1/",
            "http://[::1]:9/",
            "http://[fd12::5]/",
        ] {
            assert!(!applies(&vars, direct), "{direct}");
        }
        for proxied in [
            "http://notexample.com/",
            "http://example.com.evil.test/",
            "http://11.0.0.1/",
            "http://192.168.1.2/",
            "http://[::2]/",
            "http://[fe80::1]/",
            "https://other.test/",
        ] {
            assert!(applies(&vars, proxied), "{proxied}");
        }
        // Which variable counts for which scheme.
        let http_only = ProxyVariables {
            http: "proxy:1".into(),
            ..ProxyVariables::default()
        };
        assert!(applies(&http_only, "http://a.test/"));
        assert!(!applies(&http_only, "https://a.test/"));
        let all = ProxyVariables {
            all: "socks5://proxy:1".into(),
            ..ProxyVariables::default()
        };
        assert!(applies(&all, "http://a.test/") && applies(&all, "https://a.test/"));
        // `*` covers names and addresses; CGI uses no variable.
        let star = ProxyVariables {
            no: "a.test, *".into(),
            ..all.clone()
        };
        assert!(!applies(&star, "http://127.0.0.1/") && !applies(&star, "https://b.test/"));
        let cgi = ProxyVariables { cgi: true, ..all };
        assert!(!applies(&cgi, "http://a.test/"));
    }
}
