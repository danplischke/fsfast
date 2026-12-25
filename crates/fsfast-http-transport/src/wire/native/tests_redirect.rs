//! Redirects (plan 7.11, E5, E6, D4) against scripted servers in memory.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind};
use fsfast_http_proto::header::{HeaderName, HeaderValue};
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use super::redirect::MAX_LOCATION;
use super::tests::{server_config, trusting};
use super::tests_h1::{config, request};
use super::tests_sim::{World, over, world};
use crate::{BasicAuth, HttpConfig, Method, Request, RequestBody};

/// The requests the servers got: the port dialled and the octets.
pub(super) type Seen = Arc<Mutex<Vec<(u16, String)>>>;

/// Answer each request with `reply(port, head)`.
pub(super) async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    port: u16,
    seen: Seen,
    reply: fn(u16, &str) -> String,
) {
    while let Some(r) = request(&mut s).await {
        seen.lock().push((port, r.clone()));
        let reply = reply(port, &r);
        if s.write_all(reply.as_bytes()).await.is_err() || s.flush().await.is_err() {
            return;
        }
    }
}

/// Servers on every address, with TLS on port 443.
pub(super) fn servers(reply: fn(u16, &str) -> String) -> (Arc<World>, Seen) {
    let seen = Seen::default();
    let s = seen.clone();
    let w = world(1 << 17, move |_, addr: SocketAddr, stream| {
        let seen = s.clone();
        async move {
            let port = addr.port();
            if port == 443 {
                let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
                if let Ok(tls) = acceptor.accept(stream).await {
                    answer(tls, port, seen, reply).await;
                }
            } else {
                answer(stream, port, seen, reply).await;
            }
        }
    });
    (w, seen)
}

pub(super) fn found(status: u16, location: &str) -> String {
    format!("HTTP/1.1 {status} R\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n")
}

pub(super) const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

/// The request target of a recorded request.
pub(super) fn path_of(head: &str) -> &str {
    head.split(' ').nth(1).unwrap_or_default()
}

/// Every field that is not to leave its origin.
const SECRETS: [&str; 6] = [
    "authorization: Basic dXNlcjpwdw==",
    "cookie: c=caller",
    "cookie2: c2",
    "proxy-authorization: Basic c2VjcmV0",
    "www-authenticate: w",
    "host: caller.test",
];

pub(super) fn header(req: Request, name: &str, value: &str) -> Request {
    req.header(
        HeaderName::from_bytes(name.as_bytes()).unwrap(),
        HeaderValue::try_from(value).unwrap(),
    )
}

fn with_secrets(url: &str) -> Request {
    SECRETS
        .iter()
        .fold(Request::get(url).unwrap(), |req, field| {
            let (name, value) = field.split_once(": ").unwrap();
            header(req, name, value)
        })
}

// plan: E5
// spec: RFC9110:15.4:9
// spec: RFC9110:15.4:12
// spec: RFC9110:11.5:4
// RFC 9110, 15.4 "Redirection 3xx": fields about the origin's credentials and
// connection are removed from a redirected request; here when the scheme, the
// host or the port changes. They stay removed for the rest of the chain.
#[tokio::test(start_paused = true)]
async fn credentials_never_follow_to_another_origin() {
    let dir = tempfile::tempdir().unwrap();
    // Another port, another host, another scheme, from 10.0.0.1:80.
    for target in [
        "http://10.0.0.1:81/a",
        "http://10.0.0.2/a",
        "https://127.0.0.1/a",
    ] {
        let (w, seen) = servers(|_, r| match path_of(r) {
            "/port" => found(307, "http://10.0.0.1:81/a"),
            "/host" => found(307, "http://10.0.0.2/a"),
            "/scheme" => found(307, "https://127.0.0.1/a"),
            // At the other origin, a redirect that stays there.
            "/a" => found(302, "/b"),
            _ => DONE.to_owned(),
        });
        let from = match target {
            "http://10.0.0.1:81/a" => "port",
            "http://10.0.0.2/a" => "host",
            _ => "scheme",
        };
        let cfg = HttpConfig {
            auth: Some(BasicAuth::new("client", "default")),
            cookies: [("d".to_owned(), "default".to_owned())].into(),
            ..trusting(&dir)
        };
        let c = over(cfg, &w);
        let url = format!("http://10.0.0.1/{from}");
        let got = c.send(with_secrets(&url)).await.unwrap();
        assert_eq!(got.url().path(), "/b", "{target}");
        let seen = seen.lock();
        assert_eq!(seen.len(), 3, "{seen:?}");
        // The premise: the first request carries the caller's fields, but the
        // `Proxy-Authorization`, which no origin ever gets.
        for field in SECRETS {
            assert_eq!(
                seen[0].1.contains(field),
                !field.starts_with("proxy-"),
                "{field}: {}",
                seen[0].1
            );
        }
        for (_, head) in &seen[1..] {
            let head = head.to_ascii_lowercase();
            for name in ["authorization", "cookie", "www-authenticate", "caller"] {
                assert!(!head.contains(name), "{target}: {name} in {head}");
            }
        }
    }
}

// plan: E5
// spec: RFC7617:2.2:3
// spec: RFC7617:2.2:5
// spec: RFC7617:2:17
// spec: RFC9110:11.3:4
// spec: RFC9110:11.5:2
// spec: RFC9110:11.5:3
// On its own origin a redirect keeps them: the credentials' scope is the
// origin, whatever the path. They are on the first request unasked.
#[tokio::test(start_paused = true)]
async fn credentials_stay_on_their_origin() {
    let (w, seen) = servers(|_, r| match path_of(r) {
        "/docs/index.html" => found(302, "/other/x"),
        "/other/x" => found(307, "http://10.0.0.1:80/docs/y"),
        _ => DONE.to_owned(),
    });
    let cfg = HttpConfig {
        auth: Some(BasicAuth::new("Aladdin", "open sesame")),
        ..config()
    };
    let c = over(cfg, &w);
    c.send(Request::get("http://10.0.0.1/docs/index.html").unwrap())
        .await
        .unwrap();
    let seen = seen.lock();
    assert_eq!(seen.len(), 3);
    for (_, head) in seen.iter() {
        let want = "\r\nauthorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==\r\n";
        assert!(head.contains(want), "{head}");
    }
}

// plan: E5
// spec: RFC7617:2.2:6
// An https origin that redirects to http is followed, as today (decision O7),
// without the credentials: another scheme is another origin. The other way
// round they are dropped too.
#[tokio::test(start_paused = true)]
async fn a_change_of_scheme_is_another_origin() {
    let dir = tempfile::tempdir().unwrap();
    let (w, seen) = servers(|port, _| match port {
        443 => found(302, "http://127.0.0.1/docs/"),
        _ => DONE.to_owned(),
    });
    let cfg = HttpConfig {
        auth: Some(BasicAuth::new("client", "pw")),
        ..trusting(&dir)
    };
    let c = over(cfg, &w);
    let got = c
        .send(Request::get("https://127.0.0.1/docs/").unwrap())
        .await
        .unwrap();
    assert_eq!(got.url().scheme(), "http");
    let seen = seen.lock();
    assert!(seen[0].1.contains("authorization: "), "{seen:?}");
    assert_eq!(seen[1].0, 80);
    assert!(!seen[1].1.contains("authorization: "), "{seen:?}");
}

/// The status the caller gets for `url`: a 3xx that is not followed is a
/// response.
async fn status_of(w: &Arc<World>, cfg: HttpConfig, url: &str) -> u16 {
    let response = over(cfg, w).send(Request::get(url).unwrap()).await;
    response.unwrap().status().as_u16()
}

async fn error_of(w: &Arc<World>, cfg: HttpConfig, url: &str) -> Error {
    over(cfg, w)
        .send(Request::get(url).unwrap())
        .await
        .unwrap_err()
}

// plan: E5
// spec: none
// As today: a target that is neither http nor https is refused without a
// connection; one without an authority leaves the 3xx to the caller.
#[tokio::test(start_paused = true)]
async fn only_http_and_https_targets_are_followed() {
    let (w, seen) = servers(|_, r| match path_of(r) {
        "/ftp" => found(302, "ftp://10.0.0.2/x"),
        "/file" => found(307, "file://host/etc/passwd"),
        "/ws" => found(303, "ws://10.0.0.2/x"),
        "/mailto" => found(302, "mailto:a@b.test"),
        "/data" => found(302, "data:,x"),
        _ => found(302, "unix:/run/x"),
    });
    for path in ["ftp", "file", "ws"] {
        let e = error_of(&w, config(), &format!("http://10.0.0.1/{path}")).await;
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{path}: {e}");
    }
    for path in ["mailto", "data", "unix"] {
        let got = status_of(&w, config(), &format!("http://10.0.0.1/{path}")).await;
        assert_eq!(got, 302, "{path}");
    }
    assert_eq!(seen.lock().len(), 6, "nothing was followed");
    assert_eq!(w.dialed.load(Ordering::SeqCst), 6);
}

/// `/n` redirects to `/n-1`, down to `/0`.
fn chain(_: u16, head: &str) -> String {
    match path_of(head)[1..].parse::<u32>() {
        Ok(0) | Err(_) => DONE.to_owned(),
        Ok(n) => found(302, &format!("/{}", n - 1)),
    }
}

// plan: E6
// spec: RFC9110:15.4:15
// RFC 9110, 15.4: a client detects a loop. Exactly `max_redirects` hops are
// followed, the next is an error that is not retried, and without redirects
// the 3xx is the caller's.
#[tokio::test(start_paused = true)]
async fn the_redirect_limit_is_exact() {
    for limit in [0usize, 1, 3, 10] {
        let (w, seen) = servers(chain);
        let cfg = || HttpConfig {
            max_redirects: Some(limit),
            max_retries: 3,
            ..config()
        };
        over(cfg(), &w)
            .send(Request::get(&format!("http://10.0.0.1/{limit}")).unwrap())
            .await
            .unwrap();
        assert_eq!(seen.lock().len(), limit + 1);
        seen.lock().clear();
        let url = format!("http://10.0.0.1/{}", limit + 1);
        let e = error_of(&w, cfg(), &url).await;
        assert_eq!(e.kind(), ErrorKind::Protocol, "{e}");
        assert_eq!(e.message(), "redirect error");
        assert!(!e.is_retryable());
        assert_eq!(seen.lock().len(), limit + 1, "no retry");
    }
    let (w, seen) = servers(chain);
    let cfg = HttpConfig {
        max_redirects: None,
        ..config()
    };
    assert_eq!(status_of(&w, cfg, "http://10.0.0.1/1").await, 302);
    assert_eq!(seen.lock().len(), 1);
}

// plan: E5
// spec: RFC9110:9.3.4:11
// spec: RFC9110:15.4:1
// spec: RFC9110:15.4:3
// spec: RFC9110:15.4:4
// spec: RFC9110:15.4:6
// spec: RFC9110:15.4:13
// spec: RFC9110:15.4.2:1
// spec: RFC9110:15.4.2:3
// spec: RFC9110:15.4.2:4
// spec: RFC9110:15.4.3:1
// spec: RFC9110:15.4.3:2
// spec: RFC9110:15.4.3:4
// spec: RFC9110:15.4.3:5
// spec: RFC9110:15.4.4:1
// spec: RFC9110:15.4.4:2
// spec: RFC9110:15.4.8:1
// spec: RFC9110:15.4.8:2
// spec: RFC9110:15.4.8:4
// spec: RFC9110:15.4.9:1
// spec: RFC9110:15.4.9:3
// Plan 7.11: 301 and 302 turn POST into GET; 303 everything but HEAD; 307 and
// 308 keep method and content. Content that is dropped takes its fields with
// it; content that cannot be sent again leaves the 3xx to the caller.
#[tokio::test(start_paused = true)]
async fn method_and_content_of_the_request_that_follows() {
    let reply: fn(u16, &str) -> String = |_, r| match path_of(r) {
        "/done" => DONE.to_owned(),
        path => found(path[1..].parse().unwrap(), "/done"),
    };
    let cases = [
        (301, "POST", "GET", false),
        (301, "PUT", "PUT", true),
        (302, "POST", "GET", false),
        (302, "DELETE", "DELETE", true),
        (303, "PUT", "GET", false),
        (303, "HEAD", "HEAD", false),
        (307, "POST", "POST", true),
        (308, "PUT", "PUT", true),
    ];
    for (status, method, then, content) in cases {
        let (w, seen) = servers(reply);
        let c = over(config(), &w);
        let req = Request::new(
            Method::from_bytes(method.as_bytes()).unwrap(),
            &format!("http://10.0.0.1/{status}"),
        )
        .unwrap();
        let req = header(req, "content-type", "text/x");
        let req = header(req, "content-language", "en").body(Bytes::from_static(b"content"));
        c.send(req).await.unwrap();
        let second = seen.lock()[1].1.clone();
        assert!(
            second.starts_with(&format!("{then} /done HTTP/1.1\r\n")),
            "{status} {method}: {second}"
        );
        assert_eq!(second.ends_with("\r\n\r\ncontent"), content, "{second}");
        for field in ["content-type: text/x", "content-length: 7"] {
            assert_eq!(second.contains(field), content, "{status}: {second}");
        }
        // Decision O7: the four fields above go, no others.
        assert!(second.contains("content-language: en"), "{second}");
        // Nothing is remembered: the same request goes where it did before.
        c.send(Request::get(&format!("http://10.0.0.1/{status}")).unwrap())
            .await
            .unwrap();
        assert_eq!(path_of(&seen.lock()[2].1), format!("/{status}"));
    }
    // A stream is not sent again: the 307 comes back, a 303 is followed
    // without it.
    for (status, hops) in [(307, 1), (303, 2)] {
        let (w, seen) = servers(reply);
        let c = over(config(), &w);
        let once = futures::stream::iter([Ok(Bytes::from_static(b"once"))]);
        let req = Request::put(&format!("http://10.0.0.1/{status}"))
            .unwrap()
            .body(RequestBody::stream(once, Some(4)));
        let got = c.send(req).await.unwrap().status().as_u16();
        assert_eq!(got, if status == 303 { 200 } else { 307 });
        assert_eq!(seen.lock().len(), hops);
    }
}

// plan: D4
// spec: RFC9110:10.2.2:1
// spec: RFC9110:10.2.2:2
// spec: RFC9110:10.2.2:4
// spec: RFC9110:10.2.2:5
// spec: RFC9110:10.2.2:8
// spec: RFC9110:10.2.2:9
// RFC 9110, 10.2.2 "Location": a relative reference is resolved against the
// target, and the fragment is inherited. What a URL may not hold goes out
// encoded; nothing of the value becomes a field or a second request.
#[tokio::test(start_paused = true)]
async fn the_location_is_resolved_and_encoded() {
    let cases = [
        ("../up?q=1", "/up?q=1", Some("frag")),
        ("x#own", "/a/x", Some("own")),
        ("//10.0.0.1/a%0D%0AX: y", "/a%0D%0AX:%20y", Some("frag")),
        ("/sp ace/\u{e9}", "/sp%20ace/%C3%A9", Some("frag")),
        ("/t\tab", "/tab", Some("frag")),
        ("http://user:pw@10.0.0.1/u", "/u", Some("frag")),
        ("/a,b", "/a,b", Some("frag")),
    ];
    for (location, path, fragment) in cases {
        let location: &'static str = location;
        let seen = Seen::default();
        let s = seen.clone();
        let w = world(1 << 16, move |_, _, mut stream| {
            let seen = s.clone();
            async move {
                while let Some(r) = request(&mut stream).await {
                    seen.lock().push((80, r.clone()));
                    let reply = match path_of(&r) {
                        "/a/b" => found(302, location),
                        _ => DONE.to_owned(),
                    };
                    let _ = stream.write_all(reply.as_bytes()).await;
                }
            }
        });
        let c = over(config(), &w);
        let got = c
            .send(Request::get("http://10.0.0.1/a/b#frag").unwrap())
            .await
            .unwrap();
        assert_eq!(got.url().fragment(), fragment, "{location}");
        assert_eq!(got.url().username(), "", "{location}");
        let seen = seen.lock();
        assert_eq!(seen.len(), 2);
        let second = &seen[1].1;
        assert_eq!(path_of(second), path, "{location}");
        assert!(!second.contains("\r\nX: y"), "{second}");
        assert!(!second.contains("authorization"), "{second}");
    }
}

// plan: E5
// spec: RFC9110:15.4:2
// spec: RFC9110:15.4.1:1
// spec: RFC9110:15.4.1:3
// spec: RFC9110:15.4.5:1
// spec: RFC9110:15.4.6:1
// spec: RFC9110:15.4.7:1
// spec: RFC9110:10.2.2:3
// spec: RFC9110:10.2.2:10
// RFC 9110, 15.4: without a `Location` there is nothing to follow; one that
// is no URL or is too long for one leaves the response to the caller too. Of
// two lines the first counts.
#[tokio::test(start_paused = true)]
async fn a_location_that_cannot_be_used_leaves_the_response() {
    let (w, seen) = servers(|_, r| match path_of(r) {
        "/none" => "HTTP/1.1 302 R\r\nContent-Length: 0\r\n\r\n".to_owned(),
        "/bad" => found(302, "http://[::"),
        "/long" => found(302, &format!("/{}", "a".repeat(MAX_LOCATION))),
        "/fits" => found(
            302,
            &format!("/{}", "a".repeat(MAX_LOCATION - "http://10.0.0.1/".len())),
        ),
        "/two" => "HTTP/1.1 302 R\r\nLocation: /first\r\nLocation: /second\r\n\
                   Content-Length: 0\r\n\r\n"
            .to_owned(),
        "/300" => found(300, "/first"),
        "/304" => "HTTP/1.1 304 R\r\nLocation: /first\r\n\r\n".to_owned(),
        "/201" => found(201, "/first"),
        "/305" => found(305, "http://10.0.0.2/"),
        "/306" => found(306, "/first"),
        _ => DONE.to_owned(),
    });
    for (path, status) in [
        ("none", 302),
        ("bad", 302),
        ("long", 302),
        ("300", 300),
        ("304", 304),
        ("201", 201),
        ("305", 305),
        ("306", 306),
    ] {
        seen.lock().clear();
        let got = status_of(&w, config(), &format!("http://10.0.0.1/{path}")).await;
        assert_eq!(got, status, "{path}");
        assert_eq!(seen.lock().len(), 1, "{path}");
    }
    for (path, then) in [("fits", MAX_LOCATION - 15), ("two", "/first".len())] {
        seen.lock().clear();
        over(config(), &w)
            .send(Request::get(&format!("http://10.0.0.1/{path}")).unwrap())
            .await
            .unwrap();
        assert_eq!(path_of(&seen.lock()[1].1).len(), then, "{path}");
    }
}

// plan: F9
// spec: none
// The total timeout covers the whole chain, not each request of it.
#[tokio::test(start_paused = true)]
async fn the_total_timeout_covers_every_hop() {
    let w = world(4096, |_, _, mut s| async move {
        while request(&mut s).await.is_some() {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = s.write_all(found(302, "/again").as_bytes()).await;
        }
    });
    let cfg = HttpConfig {
        total_timeout: Some(Duration::from_secs(1)),
        ..config()
    };
    let start = tokio::time::Instant::now();
    let e = error_of(&w, cfg, "http://10.0.0.1/x").await;
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    assert!(start.elapsed() < Duration::from_millis(1010));
}

// plan: C12
// spec: none
// O16 line 8, after a redirect: an origin that answered HTTP/1.0 and kept the
// connection gets none of a chunked upload, whether the caller saw that
// answer or the client followed it.
#[tokio::test(start_paused = true)]
async fn no_chunked_upload_to_a_kept_http_1_0_connection_after_a_redirect() {
    for status in [302, 303] {
        let seen = Seen::default();
        let s = seen.clone();
        let w = world(4096, move |_, addr: SocketAddr, mut stream| {
            let seen = s.clone();
            async move {
                while let Some(r) = request(&mut stream).await {
                    seen.lock().push((addr.port(), r));
                    let reply = if addr.port() == 80 {
                        format!(
                            "HTTP/1.0 {status} R\r\nConnection: keep-alive\r\n\
                             Location: http://10.0.0.1:81/\r\nContent-Length: 0\r\n\r\n"
                        )
                    } else {
                        DONE.to_owned()
                    };
                    let _ = stream.write_all(reply.as_bytes()).await;
                }
            }
        });
        let c = over(config(), &w);
        c.send(Request::get("http://10.0.0.1/x").unwrap())
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let before = seen.lock().len();
        let once = futures::stream::iter([Ok(Bytes::from_static(b"abc"))]);
        let req = Request::put("http://10.0.0.1/x")
            .unwrap()
            .body(RequestBody::stream(once, None));
        let e = c.send(req).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(seen.lock().len(), before, "nothing was sent: {seen:?}");
    }
}
