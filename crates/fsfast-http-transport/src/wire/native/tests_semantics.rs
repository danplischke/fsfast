//! What RFC 9110 and RFC 9112 ask of whole exchanges and of no single part of
//! the client: the grammar of every request it makes, what a status means,
//! what is repeated, and what in a response has no effect. In memory, on the
//! paused clock; the requests are read by a parser written here from the
//! grammar, not by the code under test.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::ErrorKind;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

use super::tests::trusting;
use super::tests_h1::{URL, config, ok, request};
use super::tests_proxy::{ADDRESS, PROXY, network, through};
use super::tests_redirect::{Seen, found, header, path_of};
use super::tests_sim::{World, over, world};
use crate::{BasicAuth, HttpConfig, Method, ProxyConfig, Request, RequestBody};

// --- the grammar of a request -----------------------------------------------

/// `tchar` of RFC 9110, 5.6.2.
fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A request, read strictly by the grammar of RFC 9112.
#[derive(Debug)]
struct Parsed {
    method: String,
    target: String,
    fields: Vec<(String, String)>,
    /// The content, with the chunked coding removed.
    content: String,
}

impl Parsed {
    fn field(&self, name: &str) -> Option<&str> {
        let mut all = self.fields.iter().filter(|(n, _)| n == name);
        let first = all.next().map(|(_, v)| v.as_str());
        assert!(all.next().is_none(), "{name} twice: {self:?}");
        first
    }

    fn names(&self) -> BTreeSet<&str> {
        self.fields.iter().map(|(n, _)| n.as_str()).collect()
    }
}

/// Panics on anything that RFC 9112 does not let a client generate.
fn parse(raw: &str) -> Parsed {
    let (head, mut rest) = raw.split_once("\r\n\r\n").expect("an empty line");
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap();
    let parts: Vec<&str> = line.split(' ').collect();
    let [method, target, version] = parts[..] else {
        panic!("three parts, one SP between them: {line:?}");
    };
    assert!(is_token(method), "{line:?}");
    assert_eq!(version, "HTTP/1.1");
    assert!(target.bytes().all(|b| b.is_ascii_graphic()), "{line:?}");
    assert!(!target.contains(['#', '\\', '"', '<', '>', '^', '`', '{', '}']));
    let mut fields = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').unwrap_or_else(|| panic!("{line:?}"));
        // No white space before the colon, no folding, no control character.
        assert!(is_token(name), "{line:?}");
        let value = value.strip_prefix(' ').unwrap_or(value);
        assert!(value.bytes().all(|b| b == b'\t' || !b.is_ascii_control()));
        fields.push((name.to_ascii_lowercase(), value.to_owned()));
    }
    assert_eq!(fields[0].0, "host", "{raw:?}");
    let mut parsed = Parsed {
        method: method.to_owned(),
        target: target.to_owned(),
        fields,
        content: String::new(),
    };
    assert_eq!(parsed.names().len(), parsed.fields.len(), "repeated: {raw}");
    // Exactly one of the two says how long the content is, or there is none.
    match (
        parsed.field("content-length"),
        parsed.field("transfer-encoding"),
    ) {
        (None, None) => assert_eq!(rest, "", "content without a length: {raw}"),
        (Some(n), None) => {
            assert!(n.bytes().all(|b| b.is_ascii_digit()), "{raw}");
            assert_eq!(rest.len(), n.parse::<usize>().unwrap(), "{raw}");
            parsed.content = rest.to_owned();
        }
        (None, Some(coding)) => {
            assert_eq!(coding, "chunked");
            loop {
                let (size, more) = rest.split_once("\r\n").unwrap();
                assert!(size.bytes().all(|b| b.is_ascii_hexdigit()), "{raw}");
                let size = usize::from_str_radix(size, 16).unwrap();
                let (data, end) = more.split_at(size);
                parsed.content += data;
                rest = end.strip_prefix("\r\n").unwrap();
                if size == 0 {
                    assert_eq!(rest, "", "trailers: {raw}");
                    break;
                }
            }
        }
        (Some(_), Some(_)) => panic!("both: {raw}"),
    }
    parsed
}

/// The outcome of 200 for everything but `/away`, which leads to the other
/// origin.
fn away(_: u16, head: &str) -> String {
    let path = path_of(head);
    if let Some(from) = path.strip_suffix("/away") {
        // Origin-form inside a tunnel and to a direct server, where the port
        // is not to be seen: `Host` says where this is.
        let http = from.contains("10.0.0.1") || head.contains("\r\nhost: 10.0.0.1\r\n");
        let to = if http {
            "https://127.0.0.1"
        } else {
            "http://10.0.0.1"
        };
        return found(307, &format!("{to}/landed"));
    }
    match head.starts_with("HEAD ") {
        true => "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n".to_owned(),
        false => ok("ok"),
    }
}

const METHODS: [&str; 9] = [
    "GET", "HEAD", "DELETE", "PUT", "POST", "PATCH", "OPTIONS", "TRACE", "PROPFIND",
];

/// Every shape of content: none, of a known length, a stream that states its
/// length and one that does not. The content ends in CRLF, which counts.
fn bodies() -> [(&'static str, RequestBody); 4] {
    let stream = |len| {
        let pieces = ["a=", "b\r\n"].map(|p| Ok(Bytes::from_static(p.as_bytes())));
        RequestBody::stream(futures::stream::iter(pieces), len)
    };
    [
        ("", RequestBody::Empty),
        (
            "a=b\r\n",
            RequestBody::Bytes(Bytes::from_static(b"a=b\r\n")),
        ),
        ("a=b\r\n", stream(Some(5))),
        ("a=b\r\n", stream(None)),
    ]
}

// spec: RFC9110:5.6.1.1:2 RFC9110:5.6.1.1:3 RFC9110:15.4:7 RFC9110:17.1:4
// spec: RFC9110:2.2:4 RFC9110:5.3:4 RFC9110:5.6.1.1:1
// spec: RFC9110:6.6.1:9 RFC9110:6.6.2:2 RFC9110:7:1 RFC9110:7.1:4 RFC9110:7.1:6
// spec: RFC9110:7.6.1:3 RFC9110:7.6.1:7 RFC9110:7.8:1
// spec: RFC9110:8.4:2 RFC9110:8.7:3 RFC9110:9.3.1:3 RFC9110:9.3.2:4
// spec: RFC9110:9.3.5:3 RFC9110:9.3.7:4 RFC9110:10.1.2:2 RFC9110:10.1.3:1
// spec: RFC9110:10.1.3:3 RFC9110:10.1.3:5 RFC9110:10.1.4:6 RFC9110:10.1.5:1
// spec: RFC9110:10.1.5:2 RFC9110:10.1.5:3 RFC9110:10.1.5:4 RFC9110:10.1.5:5
// spec: RFC9110:10.1.5:6 RFC9110:10.1.5:7 RFC9110:10.1.5:8 RFC9110:10.1.5:9
// spec: RFC9110:10.1.5:10 RFC9110:12.4.1:1 RFC9110:12.4.2:6 RFC9110:12.5.1:2
// spec: RFC9110:12.5.1:3 RFC9110:12.5.1:4 RFC9110:12.5.2:4 RFC9110:12.5.4:3
// spec: RFC9110:13.1.5:3 RFC9110:13.1.5:6 RFC9110:13.1.5:7 RFC9110:12.1:1
// spec: RFC9110:17.9:2 RFC9110:17.12:1 RFC9110:17.13:1 RFC9110:15.4:11
// spec: RFC9112:2.2:7 RFC9112:6.3:22 RFC9112:6.3:24 RFC9112:9.3:9
// spec: RFC9112:11.2:1 RFC9112:C.2.2:1 RFC9112:C.2.2:2 RFC9112:C.2.2:3
// spec: RFC9112:C.3:2 RFC9112:7.4:2 RFC9112:7.4:5
// RFC 9110, 2.2: a sender MUST NOT generate what does not match the grammar,
// or what only another role may generate. Every request the client makes of
// itself, for each method, kind of content and route, on its own and after a
// redirect to another origin (from http to https and back), is read by the
// strict parser above, and has exactly the fields named here: so none of
// the fields that the cited sections say when not to send, `Referer`, `TE`,
// `If-Range`, `Via` and the others, is ever among them.
#[tokio::test(start_paused = true)]
async fn every_request_has_the_form_and_the_fields_it_may_have() {
    let dir = tempfile::tempdir().unwrap();
    let agent = format!("fsfast/{}", env!("CARGO_PKG_VERSION"));
    let plain = || HttpConfig {
        ca_bundle: trusting(&dir).ca_bundle,
        ..config()
    };
    let secrets = || HttpConfig {
        auth: Some(BasicAuth::new("origin", "s3cret")),
        cookies: vec![("a".into(), "1".into()), ("b".into(), "2".into())],
        ..plain()
    };
    let unpooled = || HttpConfig {
        pool_max_idle_per_host: 0,
        ..plain()
    };
    let proxied = || {
        let auth = Some(BasicAuth::new("user", "pw"));
        through(ADDRESS, auth, secrets())
    };
    let mut requests = 0;
    for (cfg, secret, by_proxy, close) in [
        (plain(), false, false, false),
        (secrets(), true, false, false),
        (unpooled(), false, false, true),
        (proxied(), true, true, false),
    ] {
        let (w, seen) = network(away);
        let c = over(cfg, &w);
        let mut tunnels = 0;
        for url in [
            "http://10.0.0.1/p%20q/r;s?q=1&z=%2F",
            "https://127.0.0.1/p%20q/r;s?q=1&z=%2F",
            "http://10.0.0.1/away",
            "https://127.0.0.1/away",
            // User information and fragment stay here.
            "http://u:p@10.0.0.1/p%20q/r;s?q=1&z=%2F#frag",
        ] {
            for method in METHODS {
                for (kind, (content, body)) in bodies().into_iter().enumerate() {
                    if kind > 0 && matches!(method, "TRACE" | "OPTIONS") {
                        continue;
                    }
                    // With credentials a TRACE is refused (9.3.8).
                    if method == "TRACE" && (secret || url.contains('@')) {
                        continue;
                    }
                    let what = format!("{method} {url} {kind} {by_proxy} {close}");
                    seen.lock().clear();
                    let m = Method::from_bytes(method.as_bytes()).unwrap();
                    let ranged = kind == 0 && method == "GET";
                    let mut req = Request::new(m, url).unwrap().body(body);
                    if ranged {
                        req = req.range(fsfast_core::ByteRange::Suffix(5));
                    }
                    let got = c.send(req).await.unwrap_or_else(|e| panic!("{what}: {e}"));
                    // The one-shot stream is not sent twice.
                    let hops = 1 + usize::from(url.ends_with("/away") && kind < 2);
                    assert_eq!(
                        got.status().is_success(),
                        hops == 2 || !url.ends_with("/away")
                    );
                    let seen = seen.lock();
                    let (connects, own): (Vec<_>, Vec<_>) =
                        seen.iter().partition(|(_, r)| r.starts_with("CONNECT "));
                    assert_eq!(own.len(), hops, "{what}: {seen:?}");
                    tunnels += connects.len();
                    for (_, raw) in &connects {
                        assert!(by_proxy, "{what}");
                        let r = parse(raw);
                        assert_eq!(r.target, "127.0.0.1:443");
                        assert_eq!(r.field("host"), Some("127.0.0.1:443"));
                        assert_eq!(r.field("user-agent"), Some(agent.as_str()));
                        let all = ["host", "proxy-authorization", "user-agent"];
                        assert_eq!(r.names(), BTreeSet::from(all), "{what}");
                    }
                    for (hop, (port, raw)) in own.iter().enumerate() {
                        requests += 1;
                        let r = parse(raw);
                        assert_eq!(r.method, method);
                        assert_eq!(r.content, content, "{what}");
                        // Where it went, and the form that goes with it.
                        let https = url.starts_with("https") != (hop == 1);
                        let host = if https { "127.0.0.1" } else { "10.0.0.1" };
                        assert_eq!(r.field("host"), Some(host), "{what}");
                        let absolute = by_proxy && !https;
                        assert_eq!(
                            *port,
                            match (by_proxy, https) {
                                (true, true) => 0,
                                (true, false) => PROXY,
                                (false, true) => 443,
                                (false, false) => 80,
                            }
                        );
                        let path = match hop {
                            0 if url.ends_with("/away") => "/away",
                            0 => "/p%20q/r;s?q=1&z=%2F",
                            _ => "/landed",
                        };
                        let form = if absolute { "http://10.0.0.1" } else { "" };
                        assert_eq!(r.target, format!("{form}{path}"), "{what}");
                        // The fields, by name and by value.
                        let mut expected = BTreeSet::from(["host", "accept", "user-agent"]);
                        assert_eq!(r.field("accept"), Some("*/*"));
                        assert_eq!(r.field("user-agent"), Some(agent.as_str()));
                        let (product, version) = agent.split_once('/').unwrap();
                        assert!(product == "fsfast" && is_token(version), "{agent}");
                        let length = match kind {
                            0 if matches!(method, "PUT" | "POST" | "PATCH") => Some("0"),
                            1 | 2 => Some("5"),
                            _ => None,
                        };
                        if length.is_some() {
                            expected.insert("content-length");
                        }
                        assert_eq!(r.field("content-length"), length, "{what}");
                        if kind == 3 {
                            expected.insert("transfer-encoding");
                        }
                        if ranged {
                            expected.insert("range");
                            assert_eq!(r.field("range"), Some("bytes=-5"));
                        }
                        if close {
                            expected.insert("connection");
                            assert_eq!(r.field("connection"), Some("close"));
                        }
                        if absolute {
                            expected.insert("proxy-authorization");
                        }
                        // The origin's credentials do not follow to another.
                        if hop == 0 && (secret || url.contains('@')) {
                            expected.insert("authorization");
                            assert!(r.field("authorization").unwrap().starts_with("Basic "));
                        }
                        if hop == 0 && secret {
                            expected.insert("cookie");
                            assert_eq!(r.field("cookie"), Some("a=1; b=2"));
                        }
                        assert_eq!(r.names(), expected, "{what}: {raw}");
                    }
                }
            }
        }
        assert_eq!(tunnels > 0, by_proxy);
    }
    assert!(requests > 500, "{requests}");
}

// spec: RFC9110:5.6.5:2 RFC9110:8.5:1 RFC9110:9.3.4:12 RFC9110:12.5.3:11
// spec: RFC9110:14.5:1 RFC9110:18.4:2
// RFC 9110: what the caller states about its own request is its own to state.
// A value replaces the client's, once, and goes out octet for octet, a
// comment, a weight, a list, an empty value and a `Content-Range` included.
#[tokio::test(start_paused = true)]
async fn the_fields_of_a_caller_are_sent_as_given() {
    let fields = [
        ("accept", "text/html;level=1;q=0.4, */*;q=0.1"),
        ("accept-encoding", ""),
        ("content-encoding", "gzip, aws-chunked"),
        ("content-language", "mi, en"),
        ("content-range", "bytes 0-4/*"),
        ("content-type", "text/plain; charset=\"utf-8\""),
        ("user-agent", "tool/1.0 (a (nested \\) comment)) lib/2"),
        ("*", "reserved, and a token"),
    ];
    let (w, seen) = network(away);
    let req = fields
        .iter()
        .fold(Request::put(URL).unwrap(), |r, (n, v)| header(r, n, v));
    let body = RequestBody::Bytes(Bytes::from_static(b"octet"));
    over(config(), &w).send(req.body(body)).await.unwrap();
    let r = parse(&seen.lock()[0].1);
    for (name, value) in fields {
        assert_eq!(r.field(name), Some(value), "{name}");
    }
    assert_eq!(
        r.fields.len(),
        fields.len() + 2,
        "host, content-length: {r:?}"
    );
}

// spec: RFC9110:9.3.7:6 RFC9110:9.3.8:2 RFC9110:9.3.8:4
// RFC 9110, 9.3.7 and 9.3.8, on the driver: the default credentials of the
// client count, and so do those of a proxy. Nothing is dialled.
#[tokio::test(start_paused = true)]
async fn a_trace_or_options_request_that_may_not_be_sent_is_refused() {
    let content = || RequestBody::Bytes(Bytes::from_static(b"x"));
    let trace = || Request::new(Method::TRACE, URL).unwrap();
    let options = || Request::new(Method::OPTIONS, URL).unwrap();
    let auth = Some(BasicAuth::new("u", "p"));
    let cookies = vec![("a".to_owned(), "1".to_owned())];
    let with_auth = HttpConfig {
        auth: auth.clone(),
        ..config()
    };
    let with_cookies = HttpConfig {
        cookies,
        ..config()
    };
    let userinfo = Request::new(Method::TRACE, "http://u:p@127.0.0.1:1/x").unwrap();
    let h2 = HttpConfig {
        http2_prior_knowledge: true,
        ..config()
    };
    for (cfg, req) in [
        (config(), trace().body(content())),
        (config(), header(trace(), "authorization", "Basic x")),
        (config(), userinfo),
        (with_auth, trace()),
        (with_cookies, trace()),
        (through(ADDRESS, auth, config()), trace()),
        (h2, trace().body(content())),
        (config(), options().body(content())),
        (
            config(),
            header(options().body(content()), "content-type", "text"),
        ),
    ] {
        let (w, _) = network(away);
        let what = format!("{req:?}");
        let e = over(cfg, &w).send(req).await.expect_err(&what);
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{what}: {e}");
        assert!(!e.is_retryable(), "{e}");
        assert_eq!(w.dialed.load(Ordering::SeqCst), 0, "{what}");
    }
    let (w, _) = network(away);
    let typed = header(options().body(content()), "content-type", "text/plain");
    over(config(), &w).send(typed).await.unwrap();
    over(config(), &w).send(trace()).await.unwrap();
}

// --- URLs and origins -----------------------------------------------------------

// spec: RFC9110:4.1:6 RFC9110:4.1:10 RFC9110:4.2.1:2 RFC9110:4.2.2:2
// spec: RFC9110:4.2.3:1 RFC9110:4.2.3:2 RFC9110:4.2.3:3 RFC9110:4.2.3:4
// spec: RFC9110:4.2.3:5 RFC9110:4.2.3:6 RFC9110:4.2.4:2 RFC9110:4.2.5:1
// spec: RFC9110:4.2.5:2 RFC9110:4.1:2 RFC9112:1.2:4
// spec: RFC9110:4.2.3:7 RFC9110:4.1:4 RFC9110:4.1:7 RFC9110:4.3.5:5
// RFC 9110, 4.2.3: scheme and host in lower case, no default port, "/" for an
// empty path, and all else as it was; no user information (4.2.4) and no
// fragment (4.2.5). To a proxy the whole URL is to be seen.
#[tokio::test(start_paused = true)]
async fn a_target_is_normalised_as_the_schemes_say() {
    for (url, target, host) in [
        // The three equivalent URIs of 4.2.3, their paths as given.
        (
            "http://example.com:80/~smith/home.html",
            "http://example.com/~smith/home.html",
            "",
        ),
        (
            "http://EXAMPLE.com/%7Esmith/home.html",
            "http://example.com/%7Esmith/home.html",
            "",
        ),
        (
            "http://EXAMPLE.com:/%7esmith/home.html",
            "http://example.com/%7esmith/home.html",
            "",
        ),
        ("HTTP://Example.COM:0080", "http://example.com/", ""),
        (
            "http://example.com?Q=A%2fb",
            "http://example.com/?Q=A%2fb",
            "",
        ),
        ("http://example.com?", "http://example.com/?", ""),
        (
            "http://example.com:443/A",
            "http://example.com:443/A",
            "example.com:443",
        ),
        (
            "http://example.com:08080/",
            "http://example.com:8080/",
            "example.com:8080",
        ),
        (
            "http://us%3Aer:p%40w@example.com/x?u@v#f@g",
            "http://example.com/x?u@v",
            "",
        ),
    ] {
        let (w, seen) = network(away);
        let c = over(through(ADDRESS, None, config()), &w);
        c.send(Request::get(url).unwrap()).await.unwrap();
        let r = parse(&seen.lock()[0].1);
        assert_eq!(r.target, target, "{url}");
        let host = if host.is_empty() { "example.com" } else { host };
        assert_eq!(r.field("host"), Some(host), "{url}");
    }
    for bad in [
        "http://h:65536/",
        "http://h:1x/",
        "http://h:-1/",
        "http://[v1.x]/",
        "http://[::1/",
    ] {
        assert!(Request::get(bad).is_err(), "{bad}");
    }
}

// spec: RFC9110:4.2:1 RFC9110:4.2:2
// spec: RFC9110:4.3.1:1 RFC9110:4.3.1:2 RFC9110:4.3.1:3 RFC9110:4.3.1:4
// spec: RFC9110:4.2.2:6 RFC9110:4.3.3:1
// RFC 9110, 4.3.1: an origin is scheme, host and port, a missing port being
// the default. Requests to one origin share a connection, whatever the
// spelling of the URL; a difference in any of the three opens another.
#[tokio::test(start_paused = true)]
async fn a_connection_belongs_to_one_origin() {
    let dir = tempfile::tempdir().unwrap();
    let dialed = Arc::new(Mutex::new(Vec::new()));
    let log = dialed.clone();
    let w = world(1 << 16, move |_, addr: SocketAddr, s| {
        log.lock().push(addr.to_string());
        async move {
            // TLS on the odd connections to 443, as the client asks for it.
            let mut s = s;
            if addr.port() == 443 {
                let tls = tokio_rustls::TlsAcceptor::from(super::tests::server_config(&[]));
                let Ok(mut tls) = tls.accept(s).await else {
                    return;
                };
                while request(&mut tls).await.is_some() {
                    tls.write_all(ok("ok").as_bytes()).await.unwrap();
                    tls.flush().await.unwrap();
                }
                return;
            }
            while request(&mut s).await.is_some() {
                s.write_all(ok("ok").as_bytes()).await.unwrap();
            }
        }
    });
    let cfg = HttpConfig {
        proxy: ProxyConfig::Disabled,
        max_retries: 0,
        ..trusting(&dir)
    };
    let c = over(cfg, &w);
    let get = async |url: &str| c.send(Request::get(url)?).await?.bytes().await;
    for url in [
        "http://127.0.0.1/",
        "http://127.0.0.1:80/a",
        "HTTP://127.0.0.1:/b?c",
        "hTTp://127.0.0.1:0080/d",
    ] {
        get(url).await.expect(url);
        assert_eq!(*dialed.lock(), ["127.0.0.1:80"], "{url}");
    }
    dialed.lock().clear();
    for url in ["https://127.0.0.1/", "HTTPS://127.0.0.1:443/happy.js"] {
        get(url).await.expect(url);
        assert_eq!(*dialed.lock(), ["127.0.0.1:443"], "another scheme: {url}");
    }
    dialed.lock().clear();
    get("http://10.0.0.1/").await.unwrap();
    get("http://127.0.0.1:8080/").await.unwrap();
    assert_eq!(*dialed.lock(), ["10.0.0.1:80", "127.0.0.1:8080"]);
    // Clear text to the port of the https origin: not on its connection,
    // which is idle and would have answered.
    dialed.lock().clear();
    get("http://127.0.0.1:443/").await.unwrap_err();
    assert_eq!(*dialed.lock(), ["127.0.0.1:443"]);
}

// --- what a response means ---------------------------------------------------

/// The statuses for which RFC 9110 or an extension says what a client can do,
/// and what we make of them; any other has the kind `Io`.
fn kind_of(status: u16) -> ErrorKind {
    match status {
        400 | 411 | 413 | 414 | 416 | 431 => ErrorKind::InvalidInput,
        401 | 403 => ErrorKind::PermissionDenied,
        404 | 410 => ErrorKind::NotFound,
        405 | 501 => ErrorKind::Unsupported,
        408 | 504 => ErrorKind::Timeout,
        409 => ErrorKind::AlreadyExists,
        412 => ErrorKind::PreconditionFailed,
        429 | 503 => ErrorKind::Throttled,
        _ => ErrorKind::Io,
    }
}

// spec: RFC9110:15.3:1 RFC9110:15.3.1:1 RFC9110:15.3.2:1 RFC9110:15.3.3:1
// spec: RFC9110:15.3.4:1 RFC9110:15.3.5:1 RFC9110:15.3.6:1 RFC9110:15.4.1:5
// spec: RFC9110:15.5:1 RFC9110:15.5:3 RFC9110:15.5.1:1 RFC9110:15.5.2:1
// spec: RFC9110:15.5.2:4 RFC9110:15.5.3:1 RFC9110:15.5.4:1 RFC9110:15.5.4:2
// spec: RFC9110:15.5.5:1 RFC9110:15.5.6:1 RFC9110:15.5.7:1 RFC9110:15.5.9:1
// spec: RFC9110:15.5.10:1 RFC9110:15.5.11:1 RFC9110:15.5.12:1 RFC9110:15.5.13:1
// spec: RFC9110:15.5.14:1 RFC9110:15.5.15:1 RFC9110:15.5.16:1 RFC9110:15.5.17:1
// spec: RFC9110:15.5.18:1 RFC9110:15.5.19:1 RFC9110:15.5.20:1 RFC9110:15.5.21:1
// spec: RFC9110:15.5.22:1 RFC9110:15.6:1 RFC9110:15.6:3 RFC9110:15.6.1:1
// spec: RFC9110:15.6.2:1 RFC9110:15.6.3:1 RFC9110:15.6.4:1 RFC9110:15.6.5:1
// spec: RFC9110:15.6.6:1 RFC9110:7.4:3 RFC9110:15.1:3 RFC9110:10.2.1:1
// spec: RFC9110:10.2.1:4 RFC9110:15.5.2:3 RFC9110:15.5.4:3 RFC9110:15.5.7:3
// spec: RFC9110:15.5.12:2 RFC9110:15.5.20:2
// RFC 9110, 15: every code from 200 to 599, known or not, does what its class
// says. 2xx and 3xx without a `Location` are the caller's, with their
// content; 4xx is an error that is not repeated, but for 408 and 429; 5xx is
// repeated, but for those that say the request will never do. An error
// carries the number and the explanation in the content.
//
// This also pins three deviations: of 15:3 and 15:4 (the kind of a 4xx that we
// do not know is `Io`, that of a 400 is `InvalidInput`), and of 9.2.2:9 (a
// repeated request that fails is repeated again, here twice).
#[tokio::test(start_paused = true)]
async fn every_status_does_what_its_class_says() {
    let (w, seen) = network(|_, head| {
        let code = &path_of(head)[1..];
        // An `Allow` that is empty or no list of methods is not looked at.
        let body = if code == "204" || code == "304" {
            ""
        } else {
            "because of that"
        };
        format!(
            "HTTP/1.1 {code} \r\nAllow:\r\nAllow: ;;\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    });
    let c = over(
        HttpConfig {
            max_retries: 2,
            ..config()
        },
        &w,
    );
    for code in 200..=599_u16 {
        seen.lock().clear();
        let url = format!("http://10.0.0.1/{code}");
        let got = c.send(Request::get(&url).unwrap()).await;
        let sent = seen.lock().len();
        if code < 400 {
            let got = got.unwrap_or_else(|e| panic!("{code}: {e}"));
            assert_eq!(got.status().as_u16(), code);
            assert_eq!(got.url().as_str(), url);
            let body = got.bytes().await.unwrap();
            assert_eq!(body.is_empty(), code == 204 || code == 304, "{code}");
            assert_eq!(sent, 1, "{code}");
            continue;
        }
        let e = got.map(drop).expect_err(&url);
        let again = match code {
            408 | 429 => true,
            501 | 505..=508 | 510 | 511 => false,
            _ => code >= 500,
        };
        assert_eq!(e.kind(), kind_of(code), "{code}: {e}");
        assert_eq!(e.http_status(), Some(code));
        assert_eq!(sent, if again { 3 } else { 1 }, "{code}");
        assert!(e.message().contains("because of that"), "{code}: {e}");
        assert_eq!(e.path(), Some(url.as_str()));
    }
    // None of them made the connection unusable.
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
}

/// `count` replies of `first`, then 200, with the times the requests came at.
async fn pauses(first: String, location: bool) -> Vec<Duration> {
    let times = Arc::new(Mutex::new(Vec::new()));
    let t = times.clone();
    let w = world(4096, move |_, _, mut s| {
        let (t, first) = (t.clone(), first.clone());
        async move {
            while request(&mut s).await.is_some() {
                let n = {
                    let mut t = t.lock();
                    t.push(Instant::now());
                    t.len()
                };
                let reply = if n == 1 { first.clone() } else { ok("ok") };
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        }
    });
    let cfg = HttpConfig {
        max_retries: 1,
        retry_max_delay: Duration::from_secs(60),
        ..config()
    };
    let got = over(cfg, &w).send(Request::get(URL).unwrap()).await;
    assert!(got.is_ok() || !location);
    let times = times.lock();
    times.windows(2).map(|w| w[1] - w[0]).collect()
}

// spec: RFC9110:10.2.3:1 RFC9110:10.2.3:5 RFC9110:15.5.14:5
// RFC 9110, 10.2.3 "Retry-After": with a 503, as with a 429, the client waits
// that long, and no less, before it asks again.
#[tokio::test(start_paused = true)]
async fn a_repeated_request_waits_as_long_as_the_server_asks() {
    let reply = |status: u16, after: &str| {
        format!("HTTP/1.1 {status} x\r\nRetry-After: {after}\r\nContent-Length: 0\r\n\r\n")
    };
    for status in [503, 429] {
        for seconds in [0, 3, 40] {
            let got = pauses(reply(status, &seconds.to_string()), true).await;
            assert_eq!(got.len(), 1, "{status}");
            assert_eq!(got[0].as_secs(), seconds, "{status}: {got:?}");
        }
        // No delay-seconds, no HTTP-date: only the back-off is left.
        for value in ["-3", "3.5", "+3", "0x3", "soon"] {
            let got = pauses(reply(status, value), true).await;
            assert!(got[0] < Duration::from_secs(1), "{value}: {got:?}");
        }
    }
    // A refusal is not repeated, whatever it says about later (15.5.14).
    for status in [413, 404] {
        assert!(
            pauses(reply(status, "1"), false).await.is_empty(),
            "{status}"
        );
    }
}

// spec: none
// The deviation of RFC9110:10.2.3:2: with a 3xx the time asked for in a
// `Retry-After` is not waited, as with today's client (reqwest) and with
// aiohttp, which fsspec uses.
#[tokio::test(start_paused = true)]
async fn a_redirect_is_followed_at_once_whatever_retry_after_says() {
    let to = "HTTP/1.1 302 x\r\nLocation: /y\r\nRetry-After: 5\r\nContent-Length: 0\r\n\r\n";
    let got = pauses(to.to_owned(), true).await;
    assert_eq!(got.len(), 1);
    assert!(got[0] < Duration::from_millis(100), "{got:?}");
}

/// What the client makes of `reply`: status, URL, content, and the number of
/// connections after a second request.
async fn outcome(reply: &str) -> (u16, String, Bytes, crate::header::HeaderMap, usize) {
    let reply = Arc::new(reply.to_owned());
    let hosts = Arc::new(Mutex::new(BTreeSet::new()));
    let h = hosts.clone();
    let w: Arc<World> = world(1 << 16, move |_, addr, mut s| {
        h.lock().insert(addr);
        let reply = reply.clone();
        async move {
            while request(&mut s).await.is_some() {
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        }
    });
    let c = over(config(), &w);
    let first = c.send(Request::get(URL).unwrap()).await.unwrap();
    let (status, url) = (first.status().as_u16(), first.url().to_string());
    let headers = first.headers().clone();
    let body = first.bytes().await.unwrap();
    let second = c.send(Request::get(URL).unwrap()).await.unwrap();
    assert_eq!(second.bytes().await.unwrap(), body);
    assert_eq!(hosts.lock().len(), 1, "another server was asked");
    let dialed = w.dialed.load(Ordering::SeqCst);
    (status, url, body, headers, dialed)
}

// spec: RFC9110:5.1:5 RFC9110:16.3:1 RFC9110:16.3.2.1:1 RFC9110:16.3.2.1:4
// spec: RFC9110:16.3.2.2:1 RFC9110:4.3.2:4 RFC9110:17.1:2 RFC9110:6.6.1:8
// spec: RFC9110:7.6.3:8 RFC9110:7.8:11 RFC9110:8.1:1 RFC9110:8.7:2
// spec: RFC9110:10.1.4:1 RFC9110:10.2.4:2 RFC9110:12.1:2 RFC9110:12.5.1:1
// spec: RFC9110:12.5.3:2 RFC9110:12.5.5:1 RFC9110:14.4:16 RFC9110:8.8.3:10
// spec: RFC9110:3.3:1
// RFC 9110, 5.1: a recipient ignores fields it does not recognise, in the
// header section and in trailers. A response is the same with and without
// them: status, URL, content (as received, whatever coding it is in), the
// connection and the server the next request goes to; the caller sees each
// line of the header section as it came, and nothing of the trailers.
#[tokio::test(start_paused = true)]
async fn fields_the_client_does_not_act_on_change_nothing() {
    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n";
    let coded = "3\r\n\x1f\x08x\r\n0\r\n";
    let plain = outcome(&format!("{head}\r\n{coded}\r\n")).await;
    assert_eq!((plain.0, plain.4), (200, 1));
    assert_eq!(plain.1, URL);
    assert_eq!(plain.2, &b"\x1f\x08x"[..]);
    let odd = [
        ("x-unknown", "\"unbalanced, ("),
        ("x_goog.meta!", "a, b"),
        ("x_goog.meta!", "c"),
        ("content-x", "1"),
        ("accept", "text/html"),
        ("accept-encoding", "br"),
        ("alt-svc", "h2=\"other.test:443\"; ma=60"),
        ("content-encoding", "gzip"),
        ("content-language", "mi, en"),
        ("content-location", "http://10.9.9.9/other"),
        ("content-range", "bytes 5-6/7"),
        ("date", "yesterday"),
        ("location", "http://10.9.9.9/other"),
        ("server", "(((/"),
        ("upgrade", "h2c, TLS/1.3"),
        ("vary", "*"),
        ("via", "1.0 proxy:9999"),
    ];
    let mut fields = String::new();
    for (name, value) in odd {
        let _ = write!(fields, "{name}: {value}\r\n");
    }
    let trailers = "ETag: \"late\"\r\nX-Unknown: 2\r\nConnection: close\r\nContent-Length: 1\r\n";
    let got = outcome(&format!("{head}{fields}\r\n{coded}{trailers}\r\n")).await;
    assert_eq!(
        (got.0, &got.1, &got.2, got.4),
        (plain.0, &plain.1, &plain.2, 1)
    );
    let seen: Vec<(String, String)> = (got.3.iter())
        .filter(|(n, _)| *n != "transfer-encoding")
        .map(|(n, v)| (n.to_string(), v.to_str().unwrap().to_owned()))
        .collect();
    let mut want: Vec<_> = odd.map(|(n, v)| (n.to_owned(), v.to_owned())).to_vec();
    let mut have = seen.clone();
    want.sort();
    have.sort();
    assert_eq!(have, want);
    // The lines of one name are kept apart and in order.
    let lines: Vec<_> = got.3.get_all("x_goog.meta!").iter().collect();
    assert_eq!(lines, ["a, b", "c"]);
}

// spec: RFC9110:6.2:9
// spec: RFC9110:5.1:3
// RFC 9110, 5.1: `Connection` is recognised in every version of HTTP/1.x, a
// response that calls itself HTTP/1.0 included.
#[tokio::test(start_paused = true)]
async fn connection_is_read_in_an_http_1_0_response() {
    for (field, connections) in [
        ("", 2),
        ("Connection: keep-alive\r\n", 1),
        ("Connection: close\r\n", 2),
    ] {
        let reply = format!("HTTP/1.0 200 OK\r\n{field}Content-Length: 2\r\n\r\nok");
        let w = world(4096, move |_, _, mut s| {
            let reply = reply.clone();
            async move {
                while let Some(r) = request(&mut s).await {
                    // Also to a server that said HTTP/1.0 (6.2).
                    parse(&r);
                    s.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });
        let c = over(config(), &w);
        for _ in 0..2 {
            let got = c.send(Request::get(URL).unwrap()).await.unwrap();
            assert_eq!(got.bytes().await.unwrap(), "ok");
        }
        assert_eq!(w.dialed.load(Ordering::SeqCst), connections, "{field}");
    }
}

// spec: RFC9110:8.2:1 RFC9110:9.3.2:3
// RFC 9110, 9.3.2: the fields of a response to HEAD are those of the GET, and
// one that the server would only know from the content may be missing: the
// length is then unknown, which is neither an error nor 0.
#[tokio::test(start_paused = true)]
async fn a_head_response_describes_what_a_get_would_bring() {
    let fields = "ETag: \"x\"\r\nContent-Type: text/plain\r\nContent-Encoding: gzip\r\n";
    for (length, want) in [("Content-Length: 12345\r\n", Some(12345)), ("", None)] {
        let w = world(4096, move |_, _, mut s| async move {
            while request(&mut s).await.is_some() {
                let reply = format!("HTTP/1.1 200 OK\r\n{fields}{length}\r\n");
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let c = over(config(), &w);
        for _ in 0..2 {
            let got = c.send(Request::head(URL).unwrap()).await.unwrap();
            assert_eq!(got.content_length(), want);
            assert_eq!(got.etag(), Some("\"x\""));
            assert_eq!(got.headers().get("content-encoding").unwrap(), "gzip");
            assert_eq!(got.headers().get("content-type").unwrap(), "text/plain");
            assert!(got.bytes().await.unwrap().is_empty());
        }
        assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    }
}

// spec: RFC9110:15.3.1:2
// spec: RFC9110:8.3:3 RFC9110:8.3:4 RFC9110:16.3.2.2:3
// RFC 9110, 8.3: a missing `Content-Type` stays missing and is not guessed,
// and of two lines the first counts and keeps its commas.
#[tokio::test(start_paused = true)]
async fn a_content_type_is_neither_guessed_nor_joined() {
    let body = "<html></html>";
    let got = outcome(&ok(body)).await;
    assert!(got.3.get("content-type").is_none());
    let two = "HTTP/1.1 200 OK\r\nContent-Type: a/b;c=\"d,e\"\r\nContent-Type: f/g\r\n\
               Content-Length: 0\r\n\r\n";
    let got = outcome(two).await;
    assert_eq!(got.3.get("content-type").unwrap(), "a/b;c=\"d,e\"");
    assert!(got.2.is_empty());
}

// spec: RFC9110:8.3.3:3
// RFC 9110, 8.3.3: the boundary of a multipart type is no framing: what stands
// behind the closing one is content, up to the length that was announced, and
// a missing one does not make the client wait.
#[tokio::test(start_paused = true)]
async fn a_multipart_boundary_does_not_end_the_content() {
    for body in ["--b\r\n\r\nx\r\n--b--\r\nepilogue", "--b\r\n\r\nx"] {
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: multipart/mixed; boundary=b\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let got = outcome(&reply).await;
        assert_eq!((&got.2[..], got.4), (body.as_bytes(), 1));
    }
}

// spec: RFC9110:3.8:1
// RFC 9110, 3.8: a client may have a cache. This one has none: a response that
// is fresh for a year is asked for again.
#[tokio::test(start_paused = true)]
async fn a_fresh_response_is_asked_for_again() {
    let (w, seen) = network(|_, _| {
        "HTTP/1.1 200 OK\r\nCache-Control: max-age=31536000, immutable\r\n\
         ETag: \"x\"\r\nContent-Length: 2\r\n\r\nok"
            .to_owned()
    });
    let c = over(config(), &w);
    for n in 1..4 {
        let got = c.send(Request::get(URL).unwrap()).await.unwrap();
        assert_eq!(got.bytes().await.unwrap(), "ok");
        assert_eq!(seen.lock().len(), n);
    }
}

// spec: none
// The deviations of RFC7617:2:14 and RFC7617:2.1:3: a control character in a
// user-id or a password is sent, and a decomposed letter is not composed, as
// with today's client (decision D6: behaviour is not narrowed).
#[tokio::test(start_paused = true)]
async fn a_user_id_and_a_password_are_encoded_as_given() {
    let (w, seen) = network(away);
    let cfg = HttpConfig {
        auth: Some(BasicAuth {
            encoding: crate::AuthEncoding::Utf8,
            ..BasicAuth::new("a\u{1}", "e\u{301}\n")
        }),
        ..config()
    };
    over(cfg, &w)
        .send(Request::get(URL).unwrap())
        .await
        .unwrap();
    // 61 01 3a 65 cc 81 0a.
    let r = parse(&seen.lock()[0].1);
    assert_eq!(r.field("authorization"), Some("Basic YQE6ZcyBCg=="));
}

// --- what is repeated, and where -----------------------------------------------

// spec: RFC9110:9.2.2:1 RFC9110:9.2.2:2 RFC9110:9.2.2:3 RFC9110:9.2.2:4
// spec: RFC9110:9.2.2:6 RFC9110:18.2:1 RFC9110:9.3.1:1 RFC9110:9.3.3:1
// spec: RFC9110:9.3.4:1 RFC9110:9.3.5:1
// RFC 9110, 9.2.2: a request with an idempotent method whose connection fails
// before a response is repeated, on a new connection; any other only if the
// caller says it is safe. The methods are those of the table of 18.2 that is
// marked idempotent there.
#[tokio::test(start_paused = true)]
async fn idempotent_requests_are_repeated_on_a_new_connection() {
    let text = include_str!("../../../../../specs/text/RFC9110.txt");
    let table = text.rsplit("\n18.2.  Method Registration").next().unwrap();
    let mut rows = Vec::new();
    for line in table.lines().take_while(|l| !l.starts_with("18.3.")) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if let [_, method, safe @ ("yes" | "no"), idempotent, _, _] = cells[..] {
            assert!(safe == "no" || idempotent == "yes", "{line}");
            rows.push((method.to_owned(), idempotent == "yes"));
        }
    }
    // The eight methods, and "*", which is reserved.
    assert_eq!(rows.len(), 9, "{rows:?}");
    rows.retain(|(m, _)| m != "CONNECT" && m != "*");
    rows.push(("PATCH".to_owned(), false));
    rows.push(("M-SEARCH".to_owned(), false));
    for (method, idempotent) in rows {
        for marked in [false, true] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let l = log.clone();
            // The first connection takes the request and closes.
            let w = world(4096, move |n, _, mut s| {
                let l = l.clone();
                async move {
                    while let Some(r) = request(&mut s).await {
                        l.lock().push((n, r));
                        if n == 0 {
                            return;
                        }
                        let _ = s.write_all(b"HTTP/1.1 204 x\r\n\r\n").await;
                    }
                }
            });
            let c = over(
                HttpConfig {
                    max_retries: 1,
                    ..config()
                },
                &w,
            );
            let m = Method::from_bytes(method.as_bytes()).unwrap();
            let mut req = Request::new(m, URL).unwrap();
            if marked {
                req = req.retry_safe(true);
            }
            let got = c.send(req).await;
            let repeated = idempotent || marked;
            assert_eq!(got.is_ok(), repeated, "{method} {marked}");
            let log = log.lock();
            let on: Vec<usize> = log.iter().map(|(n, _)| *n).collect();
            assert_eq!(on, if repeated { vec![0, 1] } else { vec![0] }, "{method}");
            assert!(log.iter().all(|(_, r)| *r == log[0].1), "the same request");
        }
    }
}

// spec: RFC9110:15.5.9:2 RFC9110:15.5.9:3 RFC9110:7.6:4
// RFC 9110, 15.5.9 "408 Request Timeout": the client repeats the request, and
// where the first one was still being sent, so that the connection is of no
// more use, on a new one.
#[tokio::test(start_paused = true)]
async fn a_request_that_timed_out_is_repeated_on_a_new_connection() {
    let whole = Arc::new(Mutex::new(0));
    let len = whole.clone();
    let w = world(1024, move |n, _, mut s| {
        let len = len.clone();
        async move {
            if n == 0 {
                let mut some = [0; 512];
                s.read_exact(&mut some).await.unwrap();
                let reply = b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n\r\n";
                s.write_all(reply).await.unwrap();
                // Whatever else comes here is not a new request.
                let mut rest = Vec::new();
                let _ = s.read_to_end(&mut rest).await;
                assert!(!String::from_utf8_lossy(&rest).contains("HTTP/1.1"));
                return;
            }
            // Nothing is said before all of it has arrived (7.6).
            let r = request(&mut s).await.unwrap();
            *len.lock() = parse(&r).content.len();
            s.write_all(ok("ok").as_bytes()).await.unwrap();
        }
    });
    let c = over(
        HttpConfig {
            max_retries: 1,
            ..config()
        },
        &w,
    );
    let body = RequestBody::Bytes(vec![b'x'; 100_000].into());
    c.send(Request::put(URL).unwrap().body(body)).await.unwrap();
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
    assert_eq!(*whole.lock(), 100_000);
}

// spec: RFC9112:9.2:7 RFC9112:6.3:27 RFC9112:6.3:28
// RFC 9112, 9.2: data on an idle connection is not a response. That it may
// only be a CRLF, which a client may discard, makes no difference to us: the
// connection is given up and the next request gets its own answer.
#[tokio::test(start_paused = true)]
async fn a_lone_crlf_between_responses_is_no_response() {
    for extra in [
        "\r\n",
        "\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nevil",
    ] {
        let w = world(4096, move |n, _, mut s| async move {
            while request(&mut s).await.is_some() {
                let reply = ok(&format!("n{n}")) + extra;
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let c = over(config(), &w);
        for n in 0..3 {
            let got = c.send(Request::get(URL).unwrap()).await.unwrap();
            assert_eq!(got.bytes().await.unwrap(), format!("n{n}"), "{extra:?}");
        }
    }
}

// spec: RFC9112:6.3:16
// RFC 9112, 6.3, case 5: with an invalid Content-Length the framing cannot be
// known: the client closes the connection and discards the response.
#[tokio::test(start_paused = true)]
async fn a_response_with_an_invalid_length_is_discarded_and_its_connection_closed() {
    for length in ["5x", "-5", "+5", "", "5, 6", "99999999999999999999999"] {
        let closed = Arc::new(Mutex::new(false));
        let done = closed.clone();
        let w = world(4096, move |_, _, mut s| {
            let done = done.clone();
            async move {
                request(&mut s).await.unwrap();
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\nhello");
                s.write_all(reply.as_bytes()).await.unwrap();
                let end = s.read(&mut [0; 1]).await;
                *done.lock() = matches!(end, Ok(0) | Err(_));
            }
        });
        let c = over(config(), &w);
        let e = c.send(Request::get(URL).unwrap()).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{length:?}: {e}");
        assert_eq!(e.http_status(), None);
        assert!(!format!("{e} {e:?}").contains("hello"), "{e:?}");
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(
            *closed.lock(),
            "{length:?}: the client holds the connection"
        );
    }
}

// spec: RFC9110:17.5:1
// spec: RFC9112:6.3:18
// RFC 9112, 6.3, case 6: a message whose sender closes, or goes silent,
// before the announced octets have arrived is incomplete. That is an error,
// not a short response, and the connection is closed.
#[tokio::test(start_paused = true)]
async fn an_incomplete_message_is_an_error_and_its_connection_closed() {
    for silent in [false, true] {
        let w = world(4096, move |_, _, mut s| async move {
            request(&mut s).await.unwrap();
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort";
            s.write_all(reply.as_bytes()).await.unwrap();
            if silent {
                let _ = s.read(&mut [0; 1]).await;
            }
        });
        let cfg = HttpConfig {
            read_timeout: Some(Duration::from_secs(1)),
            ..config()
        };
        let c = over(cfg, &w);
        let got = c.send(Request::get(URL).unwrap()).await.unwrap();
        let e = got.bytes().await.unwrap_err();
        let kind = if silent {
            ErrorKind::Timeout
        } else {
            ErrorKind::ConnectionFailed
        };
        assert_eq!(e.kind(), kind, "{e}");
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(w.live.load(Ordering::SeqCst), 0, "silent: {silent}");
    }
}

// spec: RFC9110:15.6.4:3
// RFC 9110, 15.6.4: a server that is overloaded may refuse the connection. It
// is asked again, as after a 503.
#[tokio::test]
async fn a_refused_connection_is_tried_again() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let c = super::tests_h1::client(HttpConfig {
        max_retries: 2,
        ..config()
    });
    let e = c
        .send(Request::get(&format!("http://{addr}/x")).unwrap())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(e.is_retryable(), "{e}");
    assert_eq!(c.stats().snapshot().retries, 2);
}

// spec: RFC9110:14.1.2:12 RFC9110:14.1.2:5 RFC9110:14.1.1:12
// RFC 9110, 14.1.2: of an empty representation only a suffix can be
// satisfied, so a range of one is answered with a 416, or with a 200 without
// content, and is empty either way. Offsets count the octets as they are
// coded: those of a part with a content coding are the ones on the wire.
#[tokio::test(start_paused = true)]
async fn a_range_of_nothing_is_empty_and_a_coded_part_is_not_decoded() {
    use fsfast_core::ByteRange;
    let ranged = async |reply: &str, range| {
        let reply = Arc::new(reply.to_owned());
        let w = world(4096, move |_, _, mut s| {
            let reply = reply.clone();
            async move {
                request(&mut s).await.unwrap();
                s.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let req = Request::get(URL).unwrap().range(range);
        let got = over(config(), &w).send(req).await.unwrap();
        let got = got.range_bytes(range).await.unwrap();
        (got.offset, got.data, got.total)
    };
    for reply in [
        "HTTP/1.1 416 x\r\nContent-Range: bytes */0\r\nContent-Length: 2\r\n\r\nno",
        "HTTP/1.1 200 x\r\nContent-Length: 0\r\n\r\n",
    ] {
        for range in [
            ByteRange::Bounded { start: 0, end: 9 },
            ByteRange::From(0),
            ByteRange::Suffix(9),
        ] {
            let (_, data, total) = ranged(reply, range).await;
            assert!(data.is_empty(), "{range:?}: {data:?}");
            assert_eq!(total, Some(0));
        }
    }
    let part = "HTTP/1.1 206 x\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\
                Content-Range: bytes 4-6/20\r\n\r\n\x1f\x08x";
    let got = ranged(part, ByteRange::Bounded { start: 4, end: 7 }).await;
    assert_eq!(got, (4, Bytes::from_static(b"\x1f\x08x"), Some(20)));
}

// --- redirects ------------------------------------------------------------------

// spec: RFC9110:4.2.1:4 RFC9110:4.2.2:4
// RFC 9110, 4.2.1: a URI reference with an empty host is rejected. The `url`
// crate would go on to a host called `elsewhere.test`.
#[tokio::test(start_paused = true)]
async fn a_location_without_a_host_is_not_followed() {
    for location in [
        "http:///elsewhere.test/x",
        "https:///elsewhere.test/x",
        "HTTP:////elsewhere.test/x",
        "///elsewhere.test/x",
        "/\\/elsewhere.test/x",
        "http://:80/",
        "http://",
    ] {
        let to = location.to_owned();
        let w = world(4096, move |_, _, mut s| {
            let to = to.clone();
            async move {
                while request(&mut s).await.is_some() {
                    s.write_all(found(302, &to).as_bytes()).await.unwrap();
                }
            }
        });
        let got = over(config(), &w).send(Request::get(URL).unwrap()).await;
        assert_eq!(got.unwrap().status().as_u16(), 302, "{location}");
        assert_eq!(w.dialed.load(Ordering::SeqCst), 1, "{location}");
    }
}

// spec: RFC9110:15.4:5 RFC9110:4.1:1 RFC9110:4.1:3 RFC9110:4.1:12 RFC9110:7.1:1
// spec: RFC9110:16.3.2.2:2
// RFC 9110, 15.4: at every hop the reference is resolved against the URI of
// the request that was redirected, not against the first one.
#[tokio::test(start_paused = true)]
async fn a_relative_location_is_relative_to_its_own_request() {
    let (w, seen) = network(|_, head| match path_of(head) {
        "/a/b/c" => found(302, "/d/e/f?x"),
        "/d/e/f?x" => found(302, "g,h"),
        "/d/e/g,h" => found(302, "?y"),
        "/d/e/g,h?y" => found(302, "//10.0.0.2/i/j"),
        "/i/j" => found(302, "../k"),
        "/k" => found(302, "http://10.0.0.3/l/"),
        "/l/" => found(302, "./m/../n"),
        _ => ok("ok"),
    });
    let c = over(config(), &w);
    let got = c
        .send(Request::get("http://10.0.0.1/a/b/c").unwrap())
        .await
        .unwrap();
    assert_eq!(got.url().as_str(), "http://10.0.0.3/l/n");
    let seen: Seen = seen;
    let hosts: Vec<String> = (seen.lock().iter())
        .map(|(_, r)| parse(r))
        .map(|r| format!("{}{}", r.field("host").unwrap(), r.target))
        .collect();
    assert_eq!(
        hosts,
        [
            "10.0.0.1/a/b/c",
            "10.0.0.1/d/e/f?x",
            "10.0.0.1/d/e/g,h",
            "10.0.0.1/d/e/g,h?y",
            "10.0.0.2/i/j",
            "10.0.0.2/k",
            "10.0.0.3/l/",
            "10.0.0.3/l/n",
        ]
    );
}

// spec: RFC9110:4.1:13
// RFC 9110, 4.1: URIs of 8000 octets are supported in protocol elements: in
// the request line and in a `Location`.
#[tokio::test(start_paused = true)]
async fn a_uri_of_8000_octets_is_sent_and_followed() {
    let base = "http://10.0.0.1/";
    let long = |c: &str| format!("{base}{}", c.repeat(8000 - base.len()));
    let (w, seen) = network(|_, head| match path_of(head).as_bytes()[1] {
        b'a' => found(302, &format!("http://10.0.0.1/{}", "b".repeat(8000 - 16))),
        _ => ok("ok"),
    });
    let got = over(config(), &w)
        .send(Request::get(&long("a")).unwrap())
        .await;
    assert_eq!(got.unwrap().url().as_str(), long("b"));
    let targets: Vec<usize> = (seen.lock().iter())
        .map(|(_, r)| path_of(r).len())
        .collect();
    assert_eq!(targets, [7985, 7985]);
}

// spec: none
// The deviations of RFC9110:2.2:3, RFC9110:4.1:8 and RFC9110:4.1:9: the
// octets of a URL that RFC 3986 allows in no path or query, but which the
// `url` crate (WHATWG) leaves alone, are sent as the caller wrote them, as
// today's client does; whatever would end the request line is encoded.
#[tokio::test(start_paused = true)]
async fn octets_that_no_uri_may_hold_are_sent_as_whatwg_leaves_them() {
    let (w, seen) = network(away);
    let url = "http://10.0.0.1/a|b[c]%zz \"<>{}`\u{e9}?q=[{}]|\\^` \"<>";
    over(config(), &w)
        .send(Request::get(url).unwrap())
        .await
        .unwrap();
    assert_eq!(
        path_of(&seen.lock()[0].1),
        "/a|b[c]%zz%20%22%3C%3E%7B%7D%60%C3%A9?q=[{}]|\\^`%20%22%3C%3E"
    );
}

// spec: none
// The deviations of RFC9110:4.2.1:1 and RFC9110:4.3.5:2: URLs are read by the
// `url` crate, that is by the WHATWG rules, as today's client reads them. It
// takes a single slash after the scheme, and an IPv4 address in fewer than
// four parts or in hexadecimal, neither of which is in the grammar of RFC
// 9110 and RFC 3986.
#[test]
fn urls_are_read_as_whatwg_says() {
    for (url, read) in [
        ("http:/h/p", "http://h/p"),
        ("http:h/p", "http://h/p"),
        ("https://127.1/", "https://127.0.0.1/"),
        ("https://0x7f.0.0.1/", "https://127.0.0.1/"),
    ] {
        assert_eq!(Request::get(url).unwrap().url().as_str(), read, "{url}");
    }
}

// spec: none
// The deviation of RFC9110:10.1.3:6: a `Referer` or `Origin` that the caller
// set goes with the request to wherever a redirect leads, from https to http
// too, as with today's client (decision O7: the fields left behind are those
// reqwest leaves behind). The client makes neither of its own accord.
#[tokio::test(start_paused = true)]
async fn a_referer_of_the_caller_follows_a_redirect() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = HttpConfig {
        ca_bundle: trusting(&dir).ca_bundle,
        ..config()
    };
    let (w, seen) = network(away);
    let req = Request::get("https://127.0.0.1/away").unwrap();
    let req = header(req, "referer", "https://127.0.0.1/index");
    over(cfg, &w)
        .send(header(req, "origin", "https://127.0.0.1"))
        .await
        .unwrap();
    let seen = seen.lock();
    assert_eq!((seen[0].0, seen[1].0), (443, 80));
    for (_, r) in seen.iter() {
        assert_eq!(parse(r).field("referer"), Some("https://127.0.0.1/index"));
        assert_eq!(parse(r).field("origin"), Some("https://127.0.0.1"));
    }
}

// --- what is logged ---------------------------------------------------------------

/// Records every event and span as text.
struct Capture(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl Subscriber for Capture {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.target().starts_with("fsfast")
    }
    fn new_span(&self, span: &Attributes<'_>) -> Id {
        span.record(&mut Fields(&mut self.0.lock()));
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, values: &Record<'_>) {
        values.record(&mut Fields(&mut self.0.lock()));
    }
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut log = self.0.lock();
        let _ = write!(log, "{}", event.metadata().level());
        event.record(&mut Fields(&mut log));
        log.push('\n');
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// The events of this thread from here until the second value is dropped.
pub(super) fn capture() -> (Arc<Mutex<String>>, impl Sized) {
    let log = Arc::new(Mutex::new(String::new()));
    // While there is only one subscriber, `tracing` asks the thread that comes
    // to an event first whether anyone wants it, and keeps the answer: that of
    // another test, which has none. With two it asks all there are.
    let second = tracing::Dispatch::new(Capture(Arc::default()));
    let guard = tracing::subscriber::set_default(Capture(log.clone()));
    (log, (guard, second))
}

// spec: RFC9110:17.9:1 RFC9110:17.7:1
// RFC 9110, 17.9: a target URI is logged and shown in places where others see
// it. Neither the events of the client nor its errors and their causes have
// anything of the query, the user information or the credentials, for a
// status, a lost connection, a refused one, and a redirect that is an error.
#[tokio::test(start_paused = true)]
async fn no_event_and_no_error_shows_a_secret() {
    let (log, _capturing) = capture();
    let w = world(4096, |_, _, mut s| async move {
        while let Some(r) = request(&mut s).await {
            let reply = match path_of(&r).split('?').next().unwrap() {
                "/status" => "HTTP/1.1 503 x\r\nContent-Length: 0\r\n\r\n".to_owned(),
                "/scheme" => found(302, "ftp://10.0.0.1/?sig=s3cret"),
                "/loop" => found(302, "/loop?sig=s3cret"),
                _ => return,
            };
            s.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    for by_proxy in [false, true] {
        let cfg = HttpConfig {
            auth: Some(BasicAuth::new("me", "s3cret")),
            cookies: vec![("c".into(), "s3cret".into())],
            max_retries: 1,
            ..config()
        };
        let cfg = match by_proxy {
            true => through("http://me:s3cret@10.0.0.9:3128", None, cfg),
            false => cfg,
        };
        let c = over(cfg, &w);
        for path in ["status", "scheme", "loop", "lost"] {
            let url = format!("http://me:s3cret@10.0.0.1/{path}?sig=s3cret#s3cret");
            let e = c.send(Request::get(&url).unwrap()).await.unwrap_err();
            let mut shown = format!("{e} {e:?}");
            let mut cause = std::error::Error::source(&e);
            while let Some(c) = cause {
                let _ = write!(shown, " {c} {c:?}");
                cause = c.source();
            }
            for secret in ["s3cret", "czNjcmV0"] {
                assert!(!shown.contains(secret), "{path}: {shown}");
            }
        }
    }
    let log = log.lock();
    assert!(log.contains("10.0.0.1/status"), "nothing was logged: {log}");
    // "me:s3cret" in Base64 is "bWU6czNjcmV0".
    for secret in ["s3cret", "czNjcmV0", "sig="] {
        assert!(!log.contains(secret), "{log}");
    }
}
