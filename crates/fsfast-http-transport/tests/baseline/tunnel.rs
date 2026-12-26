//! A1, A2, A3 and A10: `CONNECT` tunnels, proxy credentials and ALPN.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use fsfast_http_transport::{BasicAuth, HttpConfig, Version};
use parking_lot::Mutex;

use crate::h2;
use crate::peer::{
    Hello, Hellos, accept_tls, answer, chain, client, config, describe, eventually, get, proxied,
    read_request, reply_and_close, serve, tls_config, trusting, tunnel_proxy,
};

/// The `user-agent` of a default client; it goes on the `CONNECT` too.
const UA: &str = concat!("fsfast/", env!("CARGO_PKG_VERSION"));

/// An HTTPS origin speaking HTTP/1.1, one request per connection.
struct Origin {
    addr: SocketAddr,
    hellos: Hellos,
    requests: Arc<Mutex<Vec<String>>>,
}

async fn origin() -> Origin {
    let hellos = Hellos::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (h, r) = (hellos.clone(), requests.clone());
    let (addr, _) = serve(move |_, sock| {
        let (h, r) = (h.clone(), r.clone());
        async move {
            let Some(mut tls) = accept_tls(sock, tls_config(&[]), &h).await else {
                return;
            };
            if let Some(req) = read_request(&mut tls).await {
                r.lock().push(String::from_utf8(req).unwrap());
                reply_and_close(
                    tls,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\norigin",
                )
                .await;
            }
        }
    })
    .await;
    Origin {
        addr,
        hellos,
        requests,
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A1.
// plan: A1
#[tokio::test]
async fn an_https_origin_is_reached_through_a_connect_tunnel() {
    let origin = origin().await;
    let port = origin.addr.port();
    let proxy = tunnel_proxy(origin.addr).await;
    let c = client(proxied(trusting(), format!("http://{}", proxy.addr), None));

    let (status, version, body) = get(
        &c,
        &format!("https://localhost:{port}/secret-path?q=secret"),
    )
    .await
    .unwrap();
    assert_eq!(
        (status, version, &body[..]),
        (200, Version::HTTP_11, &b"origin"[..])
    );

    // The origin got the request, under its own name.
    let seen = origin.requests.lock().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].starts_with("GET /secret-path?q=secret HTTP/1.1\r\n"),
        "{}",
        seen[0]
    );
    assert!(
        seen[0].contains(&format!("host: localhost:{port}\r\n")),
        "{}",
        seen[0]
    );
    assert_eq!(origin.hellos.lock()[0].sni.as_deref(), Some("localhost"));

    // The proxy got the CONNECT and TLS records, nothing of the request.
    let heads = proxy.heads.lock().clone();
    assert_eq!(heads.len(), 1);
    assert_eq!(
        heads[0],
        format!(
            "CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\
             user-agent: {UA}\r\n\r\n"
        )
    );
    let tunnelled = proxy.tunnelled.lock().clone();
    assert_eq!(tunnelled[0], 0x16, "a TLS handshake record comes first");
    for part in ["secret", "GET ", "HTTP/1.1"] {
        assert!(
            !tunnelled.windows(part.len()).any(|w| w == part.as_bytes()),
            "{part:?} went through the proxy in clear text"
        );
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A1. The test
// certificate is valid for the proxy's name (127.0.0.1) and not for the
// origin's (origin.test), so a client that verifies against the proxy's name
// succeeds here.
// plan: A1
#[tokio::test]
async fn the_certificate_in_a_tunnel_is_verified_against_the_origins_name() {
    let origin = origin().await;
    let proxy = tunnel_proxy(origin.addr).await;
    let c = client(proxied(trusting(), format!("http://{}", proxy.addr), None));

    let e = get(&c, "https://origin.test/x").await.unwrap_err();
    assert_eq!(
        describe(&e),
        "ConnectionFailed, final: TLS handshake failed"
    );
    assert_eq!(
        proxy.heads.lock()[..],
        [format!(
            "CONNECT origin.test:443 HTTP/1.1\r\nHost: origin.test:443\r\nuser-agent: {UA}\r\n\r\n"
        )],
        "the proxy resolves the name"
    );
    assert_eq!(origin.hellos.lock()[0].sni.as_deref(), Some("origin.test"));
    assert!(origin.requests.lock().is_empty());
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A2.
// plan: A2
#[tokio::test]
async fn proxy_and_origin_credentials_stay_apart() {
    // `printf user:pw | base64`, both written out.
    const FOR_PROXY: &str = "Basic cHJveHk6aHVudGVyMg=="; // proxy:hunter2
    const FOR_ORIGIN: &str = "Basic b3JpZ2luOnMzY3JldA=="; // origin:s3cret

    let origin = origin().await;
    let port = origin.addr.port();
    let proxy = tunnel_proxy(origin.addr).await;
    let cfg = HttpConfig {
        auth: Some(BasicAuth::new("origin", "s3cret")),
        ..trusting()
    };
    let auth = Some(BasicAuth::new("proxy", "hunter2"));
    let c = client(proxied(cfg, format!("http://{}", proxy.addr), auth));
    get(&c, &format!("https://localhost:{port}/x"))
        .await
        .unwrap();

    assert_eq!(
        proxy.heads.lock()[..],
        [format!(
            "CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\
             user-agent: {UA}\r\nproxy-authorization: {FOR_PROXY}\r\n\r\n"
        )]
    );
    let seen = origin.requests.lock().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].contains(&format!("\r\nauthorization: {FOR_ORIGIN}\r\n")),
        "{}",
        seen[0]
    );
    assert!(
        !seen[0].to_ascii_lowercase().contains("proxy-authorization"),
        "{}",
        seen[0]
    );
    assert!(!seen[0].contains(FOR_PROXY), "{}", seen[0]);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A2.
// plan: A2
#[tokio::test]
async fn a_407_to_the_connect_is_an_error_that_names_the_proxy() {
    let connects = Arc::new(Mutex::new(Vec::new()));
    let seen = connects.clone();
    let (addr, _) = serve(move |_, mut s| {
        let seen = seen.clone();
        async move {
            if let Some(head) = read_request(&mut s).await {
                seen.lock().push(String::from_utf8(head).unwrap());
                reply_and_close(
                    s,
                    b"HTTP/1.1 407 Proxy Authentication Required\r\n\
                      Proxy-Authenticate: Basic realm=\"p\"\r\nContent-Length: 0\r\n\r\n",
                )
                .await;
            }
        }
    })
    .await;
    let cfg = HttpConfig {
        max_retries: 2,
        retry_base_delay: std::time::Duration::from_millis(1),
        ..trusting()
    };
    let c = client(proxied(cfg, format!("http://{addr}"), None));
    let e = get(&c, "https://localhost:1/x").await.unwrap_err();
    assert_eq!(
        describe(&e),
        "ConnectionFailed, retryable: connection failed"
    );
    // Only the source chain names the proxy, the message does not; and a
    // refusal that no retry can change is retried.
    assert!(
        chain(&e).ends_with("client error (Connect) <- tunnel error: proxy authorization required"),
        "{}",
        chain(&e)
    );
    assert_eq!(connects.lock().len(), 3);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A2: to an http
// origin there is no tunnel, and the 407 is an ordinary status.
// plan: A2
#[tokio::test]
async fn a_407_to_a_plain_request_is_an_error_with_that_status() {
    let proxy = answer(
        "HTTP/1.1 407 Proxy Authentication Required\r\n\
         Proxy-Authenticate: Basic realm=\"p\"\r\nContent-Length: 0\r\n\r\n",
    )
    .await;
    let c = client(proxied(config(), format!("http://{proxy}"), None));
    let e = get(&c, "http://origin.test/x").await.unwrap_err();
    assert_eq!(e.http_status(), Some(407));
    assert_eq!(
        describe(&e),
        "Io, final: HTTP 407 Proxy Authentication Required"
    );
}

/// What an HTTPS server that selects from `alpn` saw and was answered.
async fn negotiate(cfg: HttpConfig, alpn: &'static [&'static [u8]]) -> (Vec<String>, String) {
    let hellos = Hellos::default();
    let h = hellos.clone();
    let (addr, _) = serve(move |_, sock| {
        let h = h.clone();
        async move {
            let Some(mut tls) = accept_tls(sock, tls_config(alpn), &h).await else {
                return;
            };
            if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                let mut c = h2::Conn::accept(tls, &[]).await.unwrap();
                while let Some(stream) = c.request().await {
                    c.ok(stream).await;
                }
            } else if let Some(req) = read_request(&mut tls).await {
                // An HTTP/2 preface would end up here as a "request".
                assert!(req.starts_with(b"GET /x HTTP/1.1\r\n"), "{req:?}");
                reply_and_close(tls, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }
        }
    })
    .await;
    let c = client(cfg);
    let r = get(&c, &format!("https://localhost:{}/x", addr.port())).await;
    let hellos = hellos.lock().clone();
    let [Hello { alpn, .. }] = &hellos[..] else {
        panic!("one connection expected: {hellos:?}");
    };
    (alpn.clone(), crate::peer::outcome(&r))
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A3.
// plan: A3
#[tokio::test]
async fn alpn_offers_h2_first_and_the_servers_choice_is_spoken() {
    let both = ["h2", "http/1.1"].map(str::to_owned).to_vec();
    let h1 = vec!["http/1.1".to_owned()];
    let http1 = || HttpConfig {
        http2: false,
        ..trusting()
    };
    const H1: &[&[u8]] = &[b"http/1.1"];
    const BOTH: &[&[u8]] = &[b"h2", b"http/1.1"];
    let ok1 = r#"200 HTTP/1.1 """#.to_owned();
    let ok2 = r#"200 HTTP/2.0 """#.to_owned();

    assert_eq!(negotiate(trusting(), BOTH).await, (both.clone(), ok2));
    assert_eq!(negotiate(trusting(), H1).await, (both.clone(), ok1.clone()));
    assert_eq!(negotiate(trusting(), &[]).await, (both, ok1.clone()));
    // `http2=false`: a server that prefers h2 is not offered it.
    assert_eq!(negotiate(http1(), BOTH).await, (h1.clone(), ok1.clone()));
    assert_eq!(negotiate(http1(), &[]).await, (h1, ok1));
}

/// An HTTPS origin that selects h2 (see [`h2::serve_batches`]). It answers no
/// handshake before `burst` connections have arrived.
async fn h2_origin(
    burst: usize,
    batch: usize,
) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    let hellos = Hellos::default();
    let burst = Arc::new(tokio::sync::Barrier::new(burst));
    serve(move |_, sock| {
        let (hellos, burst) = (hellos.clone(), burst.clone());
        async move {
            burst.wait().await;
            if let Some(tls) = accept_tls(sock, tls_config(&[b"h2"]), &hellos).await
                && let Some(c) = h2::Conn::accept(tls, &[]).await
            {
                h2::serve_batches(c, batch).await;
            }
        }
    })
    .await
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A10: once an
// HTTP/2 connection exists inside a tunnel, 100 requests that are open at the
// same time (the origin answers none before it has all) use that tunnel.
// plan: A10
#[tokio::test]
async fn concurrent_requests_share_one_http2_connection_in_one_tunnel() {
    let (origin, accepted) = h2_origin(1, 100).await;
    let proxy = tunnel_proxy(origin).await;
    let c = client(HttpConfig {
        initial_connections_per_host: 100,
        max_connections_per_host: 100,
        ..proxied(trusting(), format!("http://{}", proxy.addr), None)
    });
    let url = format!("https://localhost:{}/x", origin.port());
    get(&c, &url).await.unwrap();
    for r in futures::future::join_all((0..100).map(|_| get(&c, &url))).await {
        let (status, version, _) = r.unwrap();
        assert_eq!((status, version), (200, Version::HTTP_2));
    }
    assert_eq!(proxy.heads.lock().len(), 1, "CONNECT requests");
    assert_eq!(proxy.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A10. The plan
// expected one tunnel here as well. Before the first handshake the client
// does not know that the origin speaks HTTP/2, so every request of the first
// burst opens a tunnel of its own: 16, the default start of the limiter.
// Which of them is used is a race; that all are opened is not, since none is
// answered before all have arrived (our own client gives up attempts that are
// still connecting once there is a connection to share).
// plan: A10
#[tokio::test]
async fn a_cold_burst_opens_one_tunnel_per_request_of_the_first_window() {
    let (origin, accepted) = h2_origin(16, 1).await;
    let proxy = tunnel_proxy(origin).await;
    let c = client(proxied(trusting(), format!("http://{}", proxy.addr), None));
    let url = format!("https://localhost:{}/x", origin.port());
    for r in futures::future::join_all((0..100).map(|_| get(&c, &url))).await {
        assert_eq!(r.unwrap().1, Version::HTTP_2);
    }
    // The connections nobody waits for are finished in the background.
    eventually(|| accepted.load(Ordering::SeqCst) >= 16).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 16);
    assert_eq!(proxy.heads.lock().len(), 16, "CONNECT requests");
}
