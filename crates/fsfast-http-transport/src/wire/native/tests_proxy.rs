//! Proxies (plan 7.3, 7.4, E7 to E9, E12, A2): scripted proxies in memory,
//! and the matcher of today's client as the oracle for the selection.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::http::Uri;
use bytes::Bytes;
use fsfast_core::{Error, ErrorKind};
use hyper_util::client::proxy::matcher::Matcher;
use proptest::prelude::*;
use proptest::sample::select;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;

use super::proxy::{ProxyRules, ProxyVariables, tunnel};
use super::tests::{server_config, trusting};
use super::tests_h1::{config, request};
use super::tests_redirect::{DONE, Seen, answer, found, header, path_of};
use super::tests_sim::{World, over, world};
use crate::wire::Environment;
use crate::{AuthEncoding, BasicAuth, HttpClient, HttpConfig, Method, ProxyConfig, Request};

/// The port of a plain proxy and of a TLS one.
pub(super) const PROXY: u16 = 3128;
const TLS_PROXY: u16 = 3129;
pub(super) const ADDRESS: &str = "http://10.0.0.9:3128";

/// What a proxy and the origins behind it got: `seen` under the port dialled,
/// 0 for what came through a tunnel.
async fn proxy_or_origin<S: AsyncRead + AsyncWrite + Unpin + Send>(
    mut s: S,
    port: u16,
    seen: Seen,
    reply: fn(u16, &str) -> String,
) {
    let Some(first) = request(&mut s).await else {
        return;
    };
    seen.lock().push((port, first.clone()));
    if !first.starts_with("CONNECT ") {
        let out = reply(port, &first);
        if s.write_all(out.as_bytes()).await.is_ok() {
            answer(s, port, seen, reply).await;
        }
        return;
    }
    let established = b"HTTP/1.1 200 Connection established\r\n\r\n";
    if s.write_all(established).await.is_err() {
        return;
    }
    let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
    if let Ok(tls) = acceptor.accept(s).await {
        answer(tls, 0, seen, reply).await;
    }
}

/// Proxies on [`PROXY`] and [`TLS_PROXY`], origins on every other port.
pub(super) fn network(reply: fn(u16, &str) -> String) -> (Arc<World>, Seen) {
    let seen = Seen::default();
    let s = seen.clone();
    let w = world(1 << 17, move |_, addr: SocketAddr, stream| {
        let seen = s.clone();
        async move {
            let port = addr.port();
            if port == TLS_PROXY {
                let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"http/1.1"]));
                if let Ok(tls) = acceptor.accept(stream).await {
                    proxy_or_origin(tls, port, seen, reply).await;
                }
            } else if port == 443 {
                let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
                if let Ok(tls) = acceptor.accept(stream).await {
                    answer(tls, port, seen, reply).await;
                }
            } else {
                proxy_or_origin(stream, port, seen, reply).await;
            }
        }
    });
    (w, seen)
}

fn done(_: u16, _: &str) -> String {
    DONE.to_owned()
}

pub(super) fn through(url: &str, auth: Option<BasicAuth>, cfg: HttpConfig) -> HttpConfig {
    HttpConfig {
        proxy: ProxyConfig::Url {
            url: url.to_owned(),
            auth,
        },
        ..cfg
    }
}

/// A client that takes its proxies from `variables`.
fn from_environment(cfg: HttpConfig, variables: ProxyVariables, w: &Arc<World>) -> HttpClient {
    HttpClient::builder(HttpConfig {
        proxy: ProxyConfig::Environment,
        ..cfg
    })
    .environment(Environment {
        http_client: Some("native".into()),
        proxy: variables,
        dialer: Some(crate::wire::Dialer(Arc::new(w.clone()))),
        resolver: None,
        ..Environment::default()
    })
    .build()
    .unwrap()
}

async fn get(c: &HttpClient, url: &str) -> Result<Bytes, Error> {
    c.send(Request::get(url)?).await?.bytes().await
}

/// `user:pw` for the proxy, `origin:s3cret` for the origin, written out.
const FOR_PROXY: &str = "Basic dXNlcjpwdw==";
const FOR_ORIGIN: &str = "Basic b3JpZ2luOnMzY3JldA==";

fn with_origin_credentials(dir: &tempfile::TempDir) -> HttpConfig {
    HttpConfig {
        auth: Some(BasicAuth::new("origin", "s3cret")),
        ..trusting(dir)
    }
}

// --- E9, E12: forwarding ----------------------------------------------------

// plan: E9
// plan: E12
// spec: RFC9112:3.2.2:1
// spec: RFC9112:3.2:6
// spec: RFC7617:2.2:4
// spec: RFC9110:7.3.2:1
// spec: RFC9110:7.3.2:3
// spec: RFC9110:11.3:5
// spec: RFC9110:11.7.2:1
// RFC 9112, 3.2.2 "absolute-form": to a proxy the target is the whole URL,
// without user information and fragment; `Host` is its authority; an IPv6
// literal keeps its brackets.
#[tokio::test(start_paused = true)]
async fn an_http_request_to_a_proxy_is_in_absolute_form() {
    for (url, target, host) in [
        (
            "http://origin.test:8080/a?b#c",
            "http://origin.test:8080/a?b",
            "origin.test:8080",
        ),
        ("http://origin.test", "http://origin.test/", "origin.test"),
        (
            "http://u:p@[::1]:8080/a",
            "http://[::1]:8080/a",
            "[::1]:8080",
        ),
        (
            "http://[2001:db8::1]:80/",
            "http://[2001:db8::1]/",
            "[2001:db8::1]",
        ),
    ] {
        let (w, seen) = network(done);
        let auth = Some(BasicAuth::new("user", "pw"));
        let c = over(through(ADDRESS, auth, config()), &w);
        for _ in 0..2 {
            get(&c, url).await.unwrap();
        }
        let seen = seen.lock();
        assert_eq!(seen.len(), 2);
        assert_eq!(w.dialed.load(Ordering::SeqCst), 1, "kept");
        for (port, head) in seen.iter() {
            assert_eq!(*port, PROXY);
            let start = format!("GET {target} HTTP/1.1\r\nhost: {host}\r\n");
            assert!(head.starts_with(&start), "{head}");
            let auth = format!("\r\nproxy-authorization: {FOR_PROXY}\r\n");
            assert!(head.contains(&auth), "{head}");
        }
    }
}

// spec: RFC9112:3.2.1:3
// RFC 9112, 3.2.1 "origin-form": without a proxy an empty path is sent as
// `/`.
#[tokio::test(start_paused = true)]
async fn an_empty_path_is_sent_as_a_slash() {
    for (url, target) in [("http://10.0.0.1", "/"), ("http://10.0.0.1?q=1", "/?q=1")] {
        let (w, seen) = network(done);
        get(&over(config(), &w), url).await.unwrap();
        assert_eq!(path_of(&seen.lock()[0].1), target);
    }
}

// --- E8: the tunnel -----------------------------------------------------------

// plan: E8
// plan: A2
// plan: E12
// spec: RFC9110:9.3.6:7
// spec: RFC9112:3.2.3:3
// spec: RFC9112:3.2.1:2
// spec: RFC9110:9.3.6:1
// spec: RFC9110:9.3.6:3
// spec: RFC9110:9.3.6:4
// spec: RFC9110:9.3.6:14
// spec: RFC9110:11.7.2:1
// spec: RFC9110:11.7.2:2
// RFC 9110, 9.3.6 "CONNECT" and RFC 9112, 3.2.3: the target is host and
// port, the default one included. The proxy's credentials go on the CONNECT
// and nowhere inside; the origin's go inside and never to the proxy; a
// caller's `Proxy-Authorization` does not enter the tunnel.
#[tokio::test(start_paused = true)]
async fn the_credentials_of_proxy_and_origin_stay_apart_in_a_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    for (url, authority) in [
        ("https://127.0.0.1/x", "127.0.0.1:443"),
        ("https://localhost:8443/x", "localhost:8443"),
    ] {
        let (w, seen) = network(done);
        let auth = Some(BasicAuth::new("user", "pw"));
        let c = over(through(ADDRESS, auth, with_origin_credentials(&dir)), &w);
        let req = header(
            Request::get(url).unwrap(),
            "proxy-authorization",
            "Basic mine",
        );
        c.send(req).await.unwrap().bytes().await.unwrap();
        let seen = seen.lock();
        let ua = concat!("fsfast/", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            seen[0],
            (
                PROXY,
                format!(
                    "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\
                     user-agent: {ua}\r\nproxy-authorization: {FOR_PROXY}\r\n\r\n"
                )
            )
        );
        let (port, inside) = &seen[1];
        assert_eq!(*port, 0);
        assert!(inside.starts_with("GET /x HTTP/1.1\r\n"), "{inside}");
        assert!(inside.contains(FOR_ORIGIN), "{inside}");
        assert!(!inside.to_ascii_lowercase().contains("proxy-"), "{inside}");
    }
}

/// A proxy that answers every CONNECT with `reply`; what came after the head
/// of the CONNECT is collected.
fn refusing(reply: &'static str) -> (Arc<World>, Seen) {
    let seen = Seen::default();
    let s = seen.clone();
    let w = world(1 << 20, move |_, _, mut stream| {
        let seen = s.clone();
        async move {
            let Some(head) = request(&mut stream).await else {
                return;
            };
            seen.lock().push((PROXY, head));
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
            let mut after = Vec::new();
            let _ = stream.read_to_end(&mut after).await;
            if !after.is_empty() {
                let after = String::from_utf8_lossy(&after).into_owned();
                seen.lock().push((0, after));
            }
        }
    });
    (w, seen)
}

fn chain(e: &Error) -> String {
    let mut out = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        out.push_str(&format!(" <- {s}"));
        source = s.source();
    }
    out
}

// plan: E8
// spec: RFC9110:9.3.6:12
// spec: RFC9110:9.3.6:20
// spec: RFC9110:11.7.1:3
// spec: RFC9110:15.5.8:1
// A CONNECT that is not answered with a 2xx head is a connection error. The
// content of the refusal is not handed out as anything of the origin's,
// nothing is sent after the CONNECT, and no status of the proxy's becomes
// the status of the error (a 404 would read as "no such file").
#[tokio::test(start_paused = true)]
async fn a_refused_tunnel_is_an_error_and_nothing_more_is_sent() {
    let big: &'static str = format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "a".repeat(420_000)).leak();
    for (reply, cause) in [
        (
            "HTTP/1.1 301 R\r\nLocation: http://10.0.0.1/\r\nContent-Length: 0\r\n\r\n",
            "status 301",
        ),
        (
            "HTTP/1.1 403 No\r\nContent-Length: 11\r\n\r\nSECRET-BODY",
            "status 403",
        ),
        ("HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n", "status 404"),
        ("HTTP/1.1 500 No\r\n\r\nSECRET-BODY", "status 500"),
        (
            "HTTP/1.1 407 A\r\nProxy-Authenticate: Basic realm=\"p\", foo=1\r\n\r\n",
            "proxy authorization required",
        ),
        ("HTTP/1.1 101 S\r\n\r\n", "status 101"),
        ("HTTP/1.1 100 Continue\r\n\r\n", "unexpected end of file"),
        ("HTTP/1.1 200", "unexpected end of file"),
        ("", "unexpected end of file"),
        ("SOCKS nonsense\r\n\r\n", "tunnel error"),
        (big, "tunnel error"),
    ] {
        let (w, seen) = refusing(reply);
        let c = over(through(ADDRESS, None, config()), &w);
        let e = get(&c, "https://127.0.0.1/x").await.unwrap_err();
        let what = reply.get(..20).unwrap_or(reply);
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{what}: {e}");
        assert!(e.is_retryable(), "{what}: {e}");
        assert_eq!(e.message(), "connection failed");
        assert_eq!(e.http_status(), None, "{what}");
        assert!(chain(&e).contains(cause), "{what}: {}", chain(&e));
        assert!(!chain(&e).contains("SECRET"), "{}", chain(&e));
        assert!(!format!("{e:?}").contains("SECRET"), "{e:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(seen.lock().len(), 1, "{what}: {seen:?}");
        assert_eq!(w.live.load(Ordering::SeqCst), 0, "{what}: kept");
    }
}

// plan: E8
// spec: RFC9110:3.7:1 RFC9110:15.3.1:3
// spec: RFC9110:11.7.3:2
// RFC 9110, 9.3.6: any 2xx opens the tunnel, a `Content-Length` or
// `Transfer-Encoding` on it is ignored, and what follows the head is the
// tunnel's, the first octets too. Interim responses come first.
#[tokio::test]
async fn any_2xx_opens_the_tunnel_and_what_follows_is_its_own() {
    for head in [
        "HTTP/1.1 200 OK\r\n\r\n",
        "HTTP/1.0 200 OK\r\n\r\n",
        "HTTP/1.1 204 N\r\n\r\n",
        "HTTP/1.1 299 T\r\nContent-Length: 1000\r\nTransfer-Encoding: chunked\r\n\r\n",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n",
        "HTTP/1.1 200 OK\r\nProxy-Authentication-Info: nextnonce=\"n\"\r\n\r\n",
    ] {
        let (ours, mut theirs) = tokio::io::duplex(4096);
        let peer = tokio::spawn(async move {
            request(&mut theirs).await.unwrap();
            let reply = format!("{head}\x16first octets");
            theirs.write_all(reply.as_bytes()).await.unwrap();
            theirs.write_all(b" and later ones").await.unwrap();
            let mut back = [0; 4];
            theirs.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"sent");
        });
        let mut stream = tunnel(Box::new(ours), "h.test:443", None, None)
            .await
            .unwrap_or_else(|e| panic!("{head}: {e}"));
        let mut got = [0; 28];
        stream.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"\x16first octets and later ones", "{head}");
        stream.write_all(b"sent").await.unwrap();
        peer.await.unwrap();
    }
}

// plan: E8
// spec: none
// The connect timeout covers a proxy that never answers the CONNECT.
#[tokio::test(start_paused = true)]
async fn a_silent_proxy_ends_at_the_connect_timeout() {
    let w = world(4096, |_, _, mut s| async move {
        request(&mut s).await;
        std::future::pending::<()>().await;
    });
    let cfg = HttpConfig {
        connect_timeout: Some(Duration::from_secs(1)),
        ..config()
    };
    let c = over(through(ADDRESS, None, cfg), &w);
    let start = tokio::time::Instant::now();
    let e = get(&c, "https://127.0.0.1/x").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    assert!(start.elapsed() < Duration::from_millis(1010));
}

// --- TLS to the proxy and inside the tunnel -----------------------------------

// plan: E8
// spec: RFC9110:9.3.6:2
// spec: RFC9110:7.3.2:2
// Plan 7.3, A5: TLS to an https proxy is verified against the proxy's name,
// TLS inside the tunnel against the origin's. A certificate for another name
// fails at either place, and nothing of the request is sent there.
#[tokio::test(start_paused = true)]
async fn each_tls_session_is_verified_against_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    // The certificate names `localhost` and 127.0.0.1.
    let good = "https://127.0.0.1:3129";
    let (w, seen) = network(done);
    let c = over(through(good, None, trusting(&dir)), &w);
    get(&c, "http://origin.test/x").await.unwrap();
    get(&c, "https://localhost/y").await.unwrap();
    let got: Vec<(u16, String)> = seen
        .lock()
        .iter()
        .map(|(port, head)| (*port, path_of(head).to_owned()))
        .collect();
    assert_eq!(
        got,
        [
            (TLS_PROXY, "http://origin.test/x".to_owned()),
            (TLS_PROXY, "localhost:443".to_owned()),
            (0, "/y".to_owned()),
        ]
    );

    for (proxy, url, reached) in [
        ("https://10.0.0.9:3129", "http://localhost/x", 0),
        ("https://10.0.0.9:3129", "https://localhost/x", 0),
        (good, "https://origin.test/x", 1),
        ("http://10.0.0.9:3128", "https://10.0.0.1/x", 1),
    ] {
        let (w, seen) = network(done);
        let c = over(through(proxy, None, trusting(&dir)), &w);
        let e = get(&c, url).await.unwrap_err();
        assert_eq!(e.message(), "TLS handshake failed", "{proxy} {url}: {e}");
        assert!(!e.is_retryable(), "{e}");
        assert_eq!(seen.lock().len(), reached, "{proxy} {url}: {seen:?}");
    }
}

// --- the route: per hop, and per connection --------------------------------

// plan: E7
// spec: RFC9110:15.4:8
// The proxy is chosen for every request of a redirect chain: a host that is
// excluded is reached directly and without the proxy's credentials, and a
// redirect to one that is not goes through the proxy, never around it.
#[tokio::test(start_paused = true)]
async fn the_route_is_decided_anew_after_a_redirect() {
    let dir = tempfile::tempdir().unwrap();
    let reply: fn(u16, &str) -> String = |_, r| match path_of(r) {
        "http://10.0.0.1/out" => found(302, "http://10.0.0.2/direct"),
        "/in" => found(307, "http://10.0.0.1/proxied"),
        "/up" => found(302, "https://localhost/secure"),
        _ => DONE.to_owned(),
    };
    let variables = ProxyVariables {
        http: "http://user:pw@10.0.0.9:3128".into(),
        https: "http://user:pw@10.0.0.9:3128".into(),
        no: "10.0.0.2".into(),
        ..ProxyVariables::default()
    };
    for (url, hops) in [
        (
            "http://10.0.0.1/out",
            vec![(PROXY, "http://10.0.0.1/out"), (80, "/direct")],
        ),
        (
            "http://10.0.0.2/in",
            vec![(80, "/in"), (PROXY, "http://10.0.0.1/proxied")],
        ),
        (
            "http://10.0.0.2/up",
            vec![(80, "/up"), (PROXY, "localhost:443"), (0, "/secure")],
        ),
    ] {
        let (w, seen) = network(reply);
        let c = from_environment(trusting(&dir), variables.clone(), &w);
        get(&c, url).await.unwrap();
        let seen = seen.lock();
        let got: Vec<(u16, &str)> = seen.iter().map(|(p, h)| (*p, path_of(h))).collect();
        assert_eq!(got, hops, "{url}");
        for (port, head) in seen.iter() {
            assert_eq!(
                head.contains("proxy-authorization"),
                *port == PROXY,
                "{head}"
            );
        }
    }
}

// plan: E9
// spec: none
// Plan 7.4: the route is part of the pool's key. A connection to the proxy
// for one origin, a tunnel above all, serves no other.
#[tokio::test(start_paused = true)]
async fn a_connection_of_one_route_serves_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let (w, seen) = network(done);
    let variables = ProxyVariables {
        all: ADDRESS.into(),
        no: "10.0.0.2".into(),
        ..ProxyVariables::default()
    };
    let c = from_environment(trusting(&dir), variables, &w);
    let urls = [
        "http://10.0.0.1/a",
        "http://10.0.0.2/b",
        "https://localhost/c",
        "https://127.0.0.1/d",
    ];
    for url in urls.iter().chain(&urls) {
        get(&c, url).await.unwrap();
    }
    // One per origin, each used twice.
    assert_eq!(w.dialed.load(Ordering::SeqCst), 4);
    let seen = seen.lock();
    let connects = seen
        .iter()
        .filter(|(_, h)| h.starts_with("CONNECT"))
        .count();
    assert_eq!((connects, seen.len()), (2, 10), "{seen:?}");
}

// plan: E7
// spec: none
// Today's client: a SOCKS proxy fails every request it applies to; so does a
// configured proxy that today's client would silently go around. Nothing is
// dialled. A variable today's client cannot read is not used.
#[tokio::test(start_paused = true)]
async fn a_proxy_that_applies_and_cannot_be_used_fails_the_request() {
    let (w, seen) = network(done);
    for url in [
        "socks5://user:hunter2@10.0.0.9:1080",
        "socks4a://10.0.0.9",
        "ftp://user:hunter2@10.0.0.9",
    ] {
        let c = over(through(url, None, config()), &w);
        for target in ["http://10.0.0.1/x", "https://10.0.0.1/x"] {
            let e = get(&c, target).await.unwrap_err();
            assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{url}: {e}");
            assert!(chain(&e).contains("unsupported scheme"), "{}", chain(&e));
            assert!(!format!("{} {e:?}", chain(&e)).contains("hunter2"), "{e:?}");
        }
    }
    let socks = ProxyVariables {
        all: "socks5h://10.0.0.9".into(),
        ..ProxyVariables::default()
    };
    let c = from_environment(config(), socks, &w);
    get(&c, "http://10.0.0.1/x").await.unwrap_err();
    assert_eq!(w.dialed.load(Ordering::SeqCst), 0);

    let unreadable = ProxyVariables {
        http: "10.0.0.9:3128/path".into(),
        ..ProxyVariables::default()
    };
    let c = from_environment(config(), unreadable, &w);
    get(&c, "http://10.0.0.1/x").await.unwrap();
    assert_eq!(seen.lock()[0].0, 80);
}

// plan: A2
// Proxy credentials are sent over plain http too, and appear in no `Debug`
// output and no error.
#[test]
fn proxy_credentials_are_not_shown() {
    let secret = "hunter2";
    let url = "http://proxy:hunter2@10.0.0.9:3128";
    let cfg = through(url, Some(BasicAuth::new("proxy", secret)), config());
    let variables = ProxyVariables {
        all: url.into(),
        http: url.into(),
        https: url.into(),
        ..ProxyVariables::default()
    };
    let encoded = "cHJveHk6aHVudGVyMg";
    for shown in [
        format!("{cfg:?}"),
        format!("{variables:?}"),
        format!("{:?}", ProxyRules::new(&cfg.proxy, &variables).unwrap()),
        format!(
            "{:?}",
            ProxyRules::new(&ProxyConfig::Environment, &variables).unwrap()
        ),
        format!("{:?}", through("proxy:hu@nter2@h", None, config()).proxy),
    ] {
        for part in [secret, "nter2", encoded] {
            assert!(!shown.contains(part), "{shown}");
        }
    }
    assert!(format!("{cfg:?}").contains("http://<redacted>@10.0.0.9:3128"));
    let bad = through("http://proxy:hunter2@[", None, config());
    let e = HttpClient::builder(bad)
        .environment(Environment {
            http_client: Some("native".into()),
            ..Environment::default()
        })
        .build()
        .map(drop)
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(!format!("{e} {e:?}").contains(secret), "{e:?}");
}

// --- RFC 7617 vectors ---------------------------------------------------------

/// The `proxy-authorization` of a forwarded request and of a CONNECT through
/// the proxy `url` with `auth`.
async fn sent_to_proxy(url: &str, auth: Option<BasicAuth>) -> [String; 2] {
    let dir = tempfile::tempdir().unwrap();
    let (w, seen) = network(done);
    let c = over(through(url, auth, trusting(&dir)), &w);
    get(&c, "http://origin.test/").await.unwrap();
    get(&c, "https://localhost/").await.unwrap();
    let seen = seen.lock();
    let field = |head: &str| {
        head.lines()
            .find_map(|l| l.strip_prefix("proxy-authorization: "))
            .unwrap_or_default()
            .to_owned()
    };
    [field(&seen[0].1), field(&seen[1].1)]
}

// spec: RFC7617:2:1
// spec: RFC7617:2:6
// spec: RFC7617:2:9
// spec: RFC7617:2:10
// spec: RFC7617:2:11
// spec: RFC7617:2:12
// spec: RFC7617:2:13
// spec: RFC7617:2:16
// spec: RFC7617:2.1:7
// spec: RFC7617:2.1:8
// spec: RFC7617:2.1:10
// spec: RFC9110:5.6.3:3
// spec: RFC9110:11.1:2
// spec: RFC9110:11.2:1
// spec: RFC9110:11.4:2
// RFC 7617, 2 and 2.1: `Basic`, one space, and the base64 of user-id, colon
// and password in the chosen encoding; from the option or from the proxy
// URL, split at the first colon before percent-decoding.
#[tokio::test(start_paused = true)]
async fn proxy_credentials_follow_rfc_7617() {
    let utf8 = BasicAuth {
        encoding: AuthEncoding::Utf8,
        ..BasicAuth::new("test", "123\u{a3}")
    };
    let both = |v: &str| [v.to_owned(), v.to_owned()];
    assert_eq!(
        sent_to_proxy(ADDRESS, Some(utf8)).await,
        both("Basic dGVzdDoxMjPCow==")
    );
    // latin1, the default: the single octet A3.
    assert_eq!(
        sent_to_proxy(ADDRESS, Some(BasicAuth::new("test", "123\u{a3}"))).await,
        both("Basic dGVzdDoxMjOj")
    );
    // From the URL: the octets as decoded; no password is an empty one.
    assert_eq!(
        sent_to_proxy("http://test:123%C2%A3@10.0.0.9:3128", None).await,
        both("Basic dGVzdDoxMjPCow==")
    );
    assert_eq!(
        sent_to_proxy("http://a:b:c@10.0.0.9:3128", None).await,
        both("Basic YTpiOmM=")
    );
    // As today, a colon in the user-id of a URL (%3A) is sent.
    assert_eq!(
        sent_to_proxy("http://a%3Ab:c@10.0.0.9:3128", None).await,
        both("Basic YTpiOmM=")
    );
    assert_eq!(
        sent_to_proxy("http://user@10.0.0.9:3128", None).await,
        both("Basic dXNlcjo=")
    );
    // The option overrides the URL.
    let option = BasicAuth::new("user", "pw");
    assert_eq!(
        sent_to_proxy("http://a:b@10.0.0.9:3128", Some(option)).await,
        both(FOR_PROXY)
    );
}

// spec: none
// RFC 7617, 2 (row RFC7617:2:15, a deviation): from the option a colon is
// refused when the client is built.
#[test]
fn a_colon_in_the_proxy_user_id_is_refused() {
    let cfg = through(ADDRESS, Some(BasicAuth::new("a:b", "pw")), config());
    let e = HttpClient::builder(cfg)
        .environment(Environment {
            http_client: Some("native".into()),
            ..Environment::default()
        })
        .build()
        .map(drop)
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
}

// spec: RFC9110:9.3.6:15
// The example of RFC 9110, 9.3.6, from the proxy URL's credentials.
#[tokio::test(start_paused = true)]
async fn the_connect_of_the_example_in_rfc_9110() {
    let (w, seen) = refusing("HTTP/1.1 403 No\r\n\r\n");
    let c = over(
        through("http://hello:world@10.0.0.9:3128", None, config()),
        &w,
    );
    // The name resolves nowhere: only the proxy is dialled.
    get(&c, "https://server.example.com/").await.unwrap_err();
    let head = seen.lock()[0].1.clone();
    assert!(
        head.starts_with(
            "CONNECT server.example.com:443 HTTP/1.1\r\nHost: server.example.com:443\r\n"
        ),
        "{head}"
    );
    let auth = "\r\nproxy-authorization: Basic aGVsbG86d29ybGQ=\r\n";
    assert!(head.contains(auth), "{head}");
}

// spec: RFC9110:9.3.6:8
// Only the client makes a CONNECT, to a proxy: a request with that method
// is refused, and nothing is sent.
#[tokio::test(start_paused = true)]
async fn a_connect_request_of_a_caller_is_refused() {
    for cfg in [config(), through(ADDRESS, None, config())] {
        let (w, _) = network(done);
        let req = Request::new(Method::CONNECT, "http://10.0.0.1:1/").unwrap();
        let e = over(cfg, &w).send(req).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
        assert_eq!(w.dialed.load(Ordering::SeqCst), 0);
    }
}

/// Challenges in odd spellings, with parameters nobody knows.
const CHALLENGES: &str = "WWW-Authenticate: BASIC REALM=x, foo=\"a,b\"\r\n\
    WWW-Authenticate: Basic\t realm=\"x\", charset=\"UTF-8\"\r\n\
    Proxy-Authenticate: bAsIc realm=x, charset=\"UTF-8\"\r\n\
    Authentication-Info: nextnonce=\"n\"\r\n";

// spec: RFC7617:2:4
// spec: RFC7617:2:5
// spec: RFC7617:2:8
// spec: RFC7617:2.1:1
// spec: RFC7617:2.1:9
// spec: RFC7617:B.1:1
// spec: RFC9110:11.3:1
// spec: RFC9110:11.3:2
// spec: RFC9110:11.6.3:2
// spec: RFC9110:15.5.8:1
// spec: RFC9110:15.5.8:3
// A 401 or a 407 is a status. No challenge is read: nothing is answered or
// repeated, and the next request carries what the options say, in their
// encoding, whatever `charset` was asked for.
#[tokio::test(start_paused = true)]
async fn a_challenge_is_a_status_and_nothing_is_read_from_it() {
    let reply: fn(u16, &str) -> String = |_, r| {
        let status = match path_of(r).rsplit('/').next() {
            Some("401") => "401 Unauthorized",
            Some("407") => "407 Proxy Authentication Required",
            _ => "200 OK",
        };
        format!("HTTP/1.1 {status}\r\n{CHALLENGES}Content-Length: 0\r\n\r\n")
    };
    for (encoding, sent) in [
        (AuthEncoding::Utf8, "Basic dGVzdDoxMjPCow=="),
        (AuthEncoding::Latin1, "Basic dGVzdDoxMjOj"),
    ] {
        let auth = BasicAuth {
            encoding,
            ..BasicAuth::new("test", "123\u{a3}")
        };
        let cfg = HttpConfig {
            auth: Some(auth),
            max_retries: 3,
            ..config()
        };
        for (cfg, status) in [(cfg.clone(), 401), (through(ADDRESS, None, cfg), 407)] {
            let (w, seen) = network(reply);
            let c = over(cfg, &w);
            let url = format!("http://10.0.0.1/{status}");
            let e = get(&c, &url).await.unwrap_err();
            assert_eq!(e.http_status(), Some(status), "{e}");
            assert!(!e.is_retryable(), "{e}");
            get(&c, "http://10.0.0.1/ok").await.unwrap();
            let seen = seen.lock();
            assert_eq!(seen.len(), 2);
            for (_, head) in seen.iter() {
                let want = format!("\r\nauthorization: {sent}\r\n");
                assert!(head.contains(&want), "{head}");
            }
        }
    }
}

// --- E7: against the matcher of today's client -----------------------------

/// A proxy variable, from pieces that are and are not usable.
fn proxy_value() -> impl Strategy<Value = String> {
    (
        select(vec![
            "",
            "http://",
            "HTTP://",
            "https://",
            "socks5://",
            "socks4://",
            "SOCKS5://",
            "ftp://",
            "://",
        ]),
        select(vec!["", "u@", "u:p@", "u:p%40:q@", "@", ":@"]),
        select(vec!["", "p.test", "P.Test", "10.1.2.3", "[::1]"]),
        select(vec!["", ":3128", ":80", ":443"]),
        select(vec!["", "/", "/path", "?q", " "]),
    )
        .prop_map(|(a, b, c, d, e)| format!("{a}{b}{c}{d}{e}"))
}

fn no_proxy() -> impl Strategy<Value = String> {
    let entry = select(vec![
        "",
        "*",
        "example.com",
        ".example.com",
        "EXAMPLE.com",
        "a.example.com",
        "ample.com",
        "10.0.0.0/8",
        "10.0.0.0/33",
        "10.0.0.0/008",
        "10.0.0.0/+8",
        "0.0.0.0/0",
        "192.168.1.1",
        "192.168.001.1",
        "::1",
        "[::1]",
        "fd00::/8",
        "fd00::/0128",
        "example.com:80",
        " .corp.test ",
        ".",
        "test",
    ]);
    proptest::collection::vec(entry, 0..4).prop_map(|v| v.join(","))
}

const TARGETS: &[&str] = &[
    "http://example.com/",
    "https://a.example.com/",
    "http://notexample.com/",
    "https://example.com./",
    "http://x.corp.test/",
    "http://10.0.0.1/",
    "https://192.168.1.1:9/",
    "http://[::1]/",
    "https://[fd00::2]/",
    "http://other.test/",
];

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4096,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // plan: E7
    // spec: none
    // Plan E7: the proxy chosen, its address and its credentials are those
    // of hyper-util's matcher, which today's client uses. The one
    // difference: `*` covers IP literals too.
    #[test]
    fn the_selection_is_that_of_todays_matcher(
        all in proxy_value(),
        http in proxy_value(),
        https in proxy_value(),
        no in no_proxy(),
        target in select(TARGETS),
    ) {
        let theirs = Matcher::builder()
            .all(all.clone())
            .http(http.clone())
            .https(https.clone())
            .no(no.clone())
            .build()
            .intercept(&target.parse::<Uri>().unwrap());
        let variables = ProxyVariables { cgi: false, all, http, https, no: no.clone() };
        let rules = ProxyRules::new(&ProxyConfig::Environment, &variables).unwrap();
        let url = Url::parse(target).unwrap();
        let ours = rules.route(&url);
        let host = url.host_str().unwrap().trim_matches(['[', ']']);
        let star_over_address = host.parse::<std::net::IpAddr>().is_ok()
            && no.split(',').any(|e| e.trim() == "*");
        match (theirs, ours) {
            (None, None) => {}
            (Some(_), None) => prop_assert!(star_over_address, "we go direct"),
            (None, Some(p)) => prop_assert!(false, "they go direct, ours: {p:?}"),
            (Some(theirs), Some(ours)) => {
                let scheme = theirs.uri().scheme_str().unwrap();
                match &ours.address {
                    Ok(address) => {
                        prop_assert_eq!(address.scheme(), scheme);
                        let their_host = theirs.uri().host().unwrap().to_ascii_lowercase();
                        prop_assert_eq!(address.host_str().unwrap(), their_host);
                        let default = if scheme == "https" { 443 } else { 80 };
                        prop_assert_eq!(
                            address.port_or_known_default().unwrap(),
                            theirs.uri().port_u16().unwrap_or(default)
                        );
                        prop_assert_eq!(
                            ours.auth.as_ref().map(|v| v.as_bytes().to_vec()),
                            theirs.basic_auth().map(|v| v.as_bytes().to_vec())
                        );
                    }
                    // A proxy to them that we cannot use: the request fails.
                    Err(why) => prop_assert!(
                        scheme.starts_with("socks") || theirs.uri().host() == Some(""),
                        "{why}: {}",
                        theirs.uri()
                    ),
                }
            }
        }
    }
}
