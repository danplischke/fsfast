//! The driver and the pool (plan step 3.3d), through `HttpClient` with the
//! stack selected here, so that these run whatever `FSFAST_HTTP_CLIENT` says.
//! The peers are raw sockets and octets written out in the test.

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind, Result};
use fsfast_testkit::ledger::gate;
use futures::StreamExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use super::connect::{Dial, Stream, dial_tcp};
use super::tests::{server_config, trusting};
use crate::wire::{Dialer, Environment};
use crate::{HttpClient, HttpConfig, ProxyConfig, Request, RequestBody, Response};

fn config() -> HttpConfig {
    HttpConfig {
        proxy: ProxyConfig::Disabled,
        max_retries: 0,
        retry_base_delay: Duration::from_millis(1),
        retry_max_delay: Duration::from_millis(1),
        ..HttpConfig::default()
    }
}

fn build(cfg: HttpConfig, stack: &str, dialer: Option<Arc<dyn Dial>>) -> HttpClient {
    HttpClient::builder(cfg)
        .environment(Environment {
            http_client: Some(stack.into()),
            dialer: dialer.map(Dialer),
            ..Environment::default()
        })
        .build()
        .unwrap()
}

fn client(cfg: HttpConfig) -> HttpClient {
    build(cfg, "native", None)
}

/// A server running `handle(connection number, socket)` for each
/// connection; the count of connections accepted.
async fn serve<F, Fut>(handle: F) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(usize, TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(handle(c.fetch_add(1, Ordering::SeqCst), socket));
        }
    });
    (addr, count)
}

/// One request head, and its body if it states a length or is chunked.
async fn request<S: AsyncRead + Unpin>(s: &mut S) -> Option<String> {
    let mut got = Vec::new();
    let mut octet = [0u8; 1];
    while !got.ends_with(b"\r\n\r\n") {
        if s.read(&mut octet).await.unwrap_or(0) == 0 {
            return None;
        }
        got.push(octet[0]);
    }
    let head = String::from_utf8(got).unwrap();
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |v| v.parse().unwrap());
    let mut body = vec![0; length];
    s.read_exact(&mut body).await.ok()?;
    let mut body = String::from_utf8_lossy(&body).into_owned();
    if head.contains("transfer-encoding: chunked") {
        while !body.ends_with("0\r\n\r\n") {
            if s.read(&mut octet).await.unwrap_or(0) == 0 {
                break;
            }
            body.push(char::from(octet[0]));
        }
    }
    Some(head + &body)
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// What each connection got, in order of arrival.
type Log = Arc<Mutex<Vec<(usize, String)>>>;

/// A server that answers every request of every connection with `reply`.
async fn answering(reply: String) -> (SocketAddr, Arc<AtomicUsize>, Log) {
    let log = Log::default();
    let l = log.clone();
    let (addr, count) = serve(move |n, mut s| {
        let (l, reply) = (l.clone(), reply.clone());
        async move {
            while let Some(r) = request(&mut s).await {
                l.lock().push((n, r));
                if s.write_all(reply.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    })
    .await;
    (addr, count, log)
}

async fn get(c: &HttpClient, url: &str) -> Result<Bytes> {
    c.send(Request::get(url)?).await?.bytes().await
}

fn connections_of(log: &Log) -> Vec<usize> {
    log.lock().iter().map(|(n, _)| *n).collect()
}

// --- F1: reuse ---------------------------------------------------------

// spec: RFC9112:9:1
// spec: RFC9112:9.1:1
// spec: RFC9112:9.3:8
// spec: RFC9110:7.3.3:1
// plan: F1
// spec: RFC9112:9.3:1
// spec: RFC9112:9.3:3
// spec: RFC9112:9.3:11
// RFC 9112, 9.3 "Persistence": HTTP/1.1 connections persist, and a
// connection is used again once the response was read to its end.
#[tokio::test]
async fn sequential_requests_use_one_connection() {
    let (addr, accepted, log) = answering(ok("ok")).await;
    let c = client(config());
    for _ in 0..100 {
        assert_eq!(get(&c, &format!("http://{addr}/x")).await.unwrap(), "ok");
    }
    assert_eq!(log.lock().len(), 100);
    gate(
        "http.connections.sequential_100.connects",
        accepted.load(Ordering::SeqCst) as u64,
    );
}

/// A server that holds every response until `n` connections were accepted.
async fn holding(n: usize) -> (SocketAddr, Arc<AtomicUsize>, Log) {
    let log = Log::default();
    let (all, _) = tokio::sync::watch::channel(0usize);
    let l = log.clone();
    let (addr, count) = serve(move |number, mut s| {
        let (l, all) = (l.clone(), all.clone());
        all.send_modify(|c| *c += 1);
        async move {
            let mut seen = all.subscribe();
            while let Some(r) = request(&mut s).await {
                l.lock().push((number, r));
                seen.wait_for(|c| *c >= n).await.unwrap();
                s.write_all(ok("ok").as_bytes()).await.unwrap();
            }
        }
    })
    .await;
    (addr, count, log)
}

async fn concurrently(c: &HttpClient, url: &str, n: usize) {
    let all = (0..n).map(|_| get(c, url));
    for r in futures::future::join_all(all).await {
        assert_eq!(r.unwrap(), "ok");
    }
}

// plan: F1
// spec: RFC9112:9.4:1
// RFC 9112, 9.4 "Concurrency": the connections to a server are limited, here
// by the per-host limit; a request with a permit opens one and never waits.
#[tokio::test]
async fn a_cold_burst_opens_as_many_connections_as_the_limit_allows() {
    let (addr, accepted, _) = holding(64).await;
    let c = client(HttpConfig {
        initial_connections_per_host: 64,
        max_connections_per_host: 64,
        ..config()
    });
    concurrently(&c, &format!("http://{addr}/x"), 100).await;
    gate(
        "http1.concurrent_100.connects",
        accepted.load(Ordering::SeqCst) as u64,
    );
}

// plan: F1
// spec: none
// Plan 7.4: the most recently used idle connection is taken first.
#[tokio::test]
async fn the_most_recently_used_idle_connection_is_taken_first() {
    let (addr, _, log) = holding(2).await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    let hold = |path: &str| c.send(Request::get(&format!("http://{addr}/{path}")).unwrap());
    let (a, b) = tokio::join!(hold("a"), hold("b"));
    let (a, b) = (a.unwrap(), b.unwrap());
    let number_of = |path: &str| {
        let log = log.lock();
        log.iter()
            .find(|(_, r)| r.starts_with(&format!("GET /{path} ")))
            .unwrap()
            .0
    };
    a.bytes().await.unwrap();
    b.bytes().await.unwrap();
    get(&c, &url).await.unwrap();
    assert_eq!(connections_of(&log)[2], number_of("b"));
}

// plan: F1
// spec: RFC9112:9.5:2
// RFC 9112, 9.5 "Failures and Timeouts": an idle connection is closed in
// order once it has been idle too long, and no more are kept than allowed.
#[tokio::test(start_paused = true)]
async fn idle_connections_are_bounded_and_expire() {
    let closed = Arc::new(AtomicUsize::new(0));
    let c2 = closed.clone();
    let (addr, accepted) = serve(move |_, mut s| {
        let closed = c2.clone();
        async move {
            while request(&mut s).await.is_some() {
                // All three requests are in flight together.
                tokio::time::sleep(Duration::from_millis(10)).await;
                s.write_all(ok("ok").as_bytes()).await.unwrap();
            }
            closed.fetch_add(1, Ordering::SeqCst);
        }
    })
    .await;
    let c = client(HttpConfig {
        pool_max_idle_per_host: 2,
        pool_idle_timeout: Some(Duration::from_secs(90)),
        ..config()
    });
    let url = format!("http://{addr}/x");
    concurrently(&c, &url, 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 3);
    assert_eq!(closed.load(Ordering::SeqCst), 1, "one above the maximum");
    tokio::time::sleep(Duration::from_secs(88)).await;
    assert_eq!(closed.load(Ordering::SeqCst), 1, "not yet expired");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(closed.load(Ordering::SeqCst), 3, "expired");
    get(&c, &url).await.unwrap();
    assert_eq!(accepted.load(Ordering::SeqCst), 4);
}

// --- F2, F3, F10, D2, D3: what is not reused ---------------------------

// plan: F2
// spec: RFC9112:9.3:11
// RFC 9112, 9.3: a response dropped with content unread closes its
// connection, unless all of it has arrived already.
#[tokio::test]
async fn a_half_read_response_closes_its_connection() {
    // The second half of the first response never comes.
    let (addr, accepted) = serve(|n, mut s| async move {
        while request(&mut s).await.is_some() {
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n";
            let body = if n == 0 { "half" } else { "complete" };
            s.write_all(format!("{head}{body}").as_bytes())
                .await
                .unwrap();
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    let mut resp = c.send(Request::get(&url).unwrap()).await.unwrap();
    assert_eq!(resp.chunk().await.unwrap().unwrap(), "half");
    drop(resp);
    assert_eq!(get(&c, &url).await.unwrap(), "complete");
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    // Dropped unread, but the rest was received with the head.
    drop(c.send(Request::get(&url).unwrap()).await.unwrap());
    assert_eq!(get(&c, &url).await.unwrap(), "complete");
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
}

/// Three requests to a server that answers each with `reply`: the connection
/// each went on.
async fn reuse_of(reply: &str, cfg: HttpConfig, field: Option<(&str, &str)>) -> Vec<usize> {
    let (addr, _, log) = answering(reply.to_owned()).await;
    let c = client(cfg);
    for _ in 0..3 {
        let mut req = Request::get(&format!("http://{addr}/x")).unwrap();
        if let Some((n, v)) = field {
            req.headers_mut().insert(
                crate::header::HeaderName::from_bytes(n.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        c.send(req).await.unwrap().bytes().await.unwrap();
    }
    connections_of(&log)
}

// plan: F3
// spec: RFC9112:9.3:2
// spec: RFC9112:9.3:4
// spec: RFC9112:9.3:5
// spec: RFC9112:9.6:5
// spec: RFC9112:9.6:10
// spec: RFC9112:9.6:4
// RFC 9112, 9.3 and 9.6: "close" from either side ends reuse, and an
// HTTP/1.0 response persists only with "keep-alive".
#[tokio::test]
async fn close_and_http_1_0_end_reuse() {
    let http = |line: &str, field: &str| format!("{line}\r\n{field}Content-Length: 0\r\n\r\n");
    let fresh = [0, 1, 2];
    let kept = [0, 0, 0];
    let close = http("HTTP/1.1 200 OK", "Connection: keep-alive, CLOSE\r\n");
    assert_eq!(reuse_of(&close, config(), None).await, fresh);
    let old = http("HTTP/1.0 200 OK", "");
    assert_eq!(reuse_of(&old, config(), None).await, fresh);
    let old_kept = http("HTTP/1.0 200 OK", "Connection: keep-alive\r\n");
    assert_eq!(reuse_of(&old_kept, config(), None).await, kept);
    let plain = http("HTTP/1.1 200 OK", "");
    assert_eq!(reuse_of(&plain, config(), None).await, kept);
    let ask = Some(("connection", "close"));
    assert_eq!(reuse_of(&plain, config(), ask).await, fresh);
}

// spec: RFC9112:9.6:2
// plan: F3
// spec: RFC9112:9.3:6
// RFC 9112, 9.3: a client that keeps no connection says so in every request.
#[tokio::test]
async fn a_client_without_a_pool_says_close() {
    let (addr, accepted, log) = answering(ok("ok")).await;
    let c = client(HttpConfig {
        pool_max_idle_per_host: 0,
        ..config()
    });
    for _ in 0..2 {
        get(&c, &format!("http://{addr}/x")).await.unwrap();
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    for (_, r) in log.lock().iter() {
        assert!(r.contains("connection: close\r\n"), "{r}");
    }
}

// spec: RFC9112:9.3.2:1
// spec: RFC9112:9.3.2:5
// spec: RFC9112:9.3.2:6
// plan: F10
// spec: RFC9112:9.2:1
// spec: RFC9112:9.2:3
// spec: RFC9112:9.2:4
// spec: RFC9112:9.6:11
// RFC 9112, 9.2 "Associating a Response to a Request": one request at a time
// on a connection (no pipelining), so a response can only be its own.
#[tokio::test]
async fn a_request_is_never_written_before_the_previous_response() {
    let (addr, _) = serve(|_, mut s| async move {
        while let Some(r) = request(&mut s).await {
            let mut octet = [0u8; 1];
            let more = tokio::time::timeout(Duration::from_millis(30), s.read(&mut octet)).await;
            assert!(more.is_err(), "a second request before the response");
            let path = r.split(' ').nth(1).unwrap().to_owned();
            s.write_all(ok(&path).as_bytes()).await.unwrap();
        }
    })
    .await;
    let c = client(HttpConfig {
        initial_connections_per_host: 2,
        max_connections_per_host: 2,
        ..config()
    });
    let all = (0..8).map(|i| {
        let (c, url) = (c.clone(), format!("http://{addr}/{i}"));
        async move { (i, get(&c, &url).await.unwrap()) }
    });
    for (i, body) in futures::future::join_all(all).await {
        assert_eq!(body, format!("/{i}"));
    }
}

// plan: D2
// spec: RFC9112:9.2:5
// spec: RFC9112:9.2:6
// spec: RFC9112:11.1:1
// RFC 9112, 9.2: data that arrives on a connection without an outstanding
// request is not a response, and the connection is closed.
#[tokio::test]
async fn octets_after_a_response_are_never_the_next_response() {
    // Right behind the response, and later on the idle connection.
    for late in [false, true] {
        let (addr, accepted) = serve(move |_, mut s| async move {
            while request(&mut s).await.is_some() {
                let poison = ok("evil");
                if late {
                    s.write_all(ok("good").as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let _ = s.write_all(poison.as_bytes()).await;
                } else {
                    let both = ok("good") + &poison;
                    s.write_all(both.as_bytes()).await.unwrap();
                }
            }
        })
        .await;
        let c = client(config());
        let url = format!("http://{addr}/x");
        for _ in 0..3 {
            assert_eq!(get(&c, &url).await.unwrap(), "good", "late: {late}");
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 3, "late: {late}");
    }
}

// plan: D3
// spec: none
// RFC 9112, 6.3: a response with both Transfer-Encoding and Content-Length
// is delivered once, by its chunks, and its connection is not used again.
#[tokio::test]
async fn a_response_with_conflicting_framing_retires_its_connection() {
    let reply = "HTTP/1.1 200 OK\r\nContent-Length: 40\r\nTransfer-Encoding: chunked\r\n\r\n\
                 2\r\nok\r\n0\r\n\r\n";
    assert_eq!(reuse_of(reply, config(), None).await, [0, 1, 2]);
}

// plan: D4
// spec: none
// Plan D4: nothing with a CR or LF gets into a request.
#[tokio::test]
async fn no_value_ends_a_request_line_early() {
    let (addr, _, log) = answering(ok("ok")).await;
    assert!(crate::header::HeaderValue::from_str("a\r\nx: y").is_err());
    let e = HttpClient::new(HttpConfig {
        cookies: vec![("a".into(), "1\r\nx-injected: 1".into())],
        ..config()
    });
    assert_eq!(e.unwrap_err().kind(), ErrorKind::InvalidInput);
    let c = client(config());
    get(&c, &format!("http://{addr}/a\r\nb c?q=\r\n1"))
        .await
        .unwrap();
    let head = log.lock()[0].1.clone();
    assert!(head.starts_with("GET /ab%20c?q=1 HTTP/1.1\r\n"), "{head:?}");
}

// --- F5, F12, the resends ----------------------------------------------

// plan: F5
// spec: RFC9112:9.2:6
// spec: RFC9112:9.5:4
// RFC 9112, 9.5: a server may close at any time; an idle connection found
// closed is dropped, and no request fails for it.
#[tokio::test]
async fn a_closed_idle_connection_is_noticed_at_checkout() {
    let requests = Arc::new(AtomicUsize::new(0));
    let r = requests.clone();
    let (addr, accepted) = serve(move |_, mut s| {
        let requests = r.clone();
        async move {
            if request(&mut s).await.is_some() {
                requests.fetch_add(1, Ordering::SeqCst);
                s.write_all(ok("ok").as_bytes()).await.unwrap();
            }
            // Closed by dropping the socket.
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let before = requests.load(Ordering::SeqCst);
    get(&c, &url).await.unwrap();
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    assert_eq!(c.stats().snapshot().retries, 0);
    gate(
        "http.retry.stale_connection.requests",
        (requests.load(Ordering::SeqCst) - before) as u64,
    );
}

/// A TCP connection that takes nothing more once it is told to break, the
/// way a connection does that the peer reset between the checkout probe and
/// the first write.
struct Breaks {
    inner: TcpStream,
    broken: Arc<AtomicBool>,
}

impl AsyncRead for Breaks {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Breaks {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.broken.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Dials connections that can be broken, the newest last.
#[derive(Default)]
struct Breaking {
    switches: Mutex<Vec<Arc<AtomicBool>>>,
    /// Every new connection is broken from the start.
    all: AtomicBool,
}

impl Dial for Arc<Breaking> {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let broken = Arc::new(AtomicBool::new(self.all.load(Ordering::SeqCst)));
        self.switches.lock().push(broken.clone());
        Box::pin(async move {
            let inner = dial_tcp(addr).await?;
            Ok(Box::new(Breaks { inner, broken }) as Box<dyn Stream>)
        })
    }
}

// spec: RFC9112:9.3.1:1
// plan: F12
// spec: RFC9110:9.2.2:7
// Plan 7.4: a request that a kept connection took no octet of goes out on
// another one, whatever its method, without counting as a retry; its
// one-shot content is still whole.
#[tokio::test]
async fn a_request_no_octet_of_which_was_taken_is_sent_on_another_connection() {
    let (addr, accepted, log) = answering(ok("ok")).await;
    let dialer = Arc::new(Breaking::default());
    let c = build(config(), "native", Some(Arc::new(dialer.clone())));
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    dialer.switches.lock()[0].store(true, Ordering::SeqCst);
    let once = futures::stream::iter([Ok(Bytes::from_static(b"only once"))]);
    let req = Request::post(&url)
        .unwrap()
        .body(RequestBody::stream(once, None));
    c.send(req).await.unwrap().bytes().await.unwrap();
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    assert_eq!(c.stats().snapshot().retries, 0);
    let posts: Vec<String> = log
        .lock()
        .iter()
        .filter(|(_, r)| r.starts_with("POST"))
        .map(|(_, r)| r.clone())
        .collect();
    assert!(posts[0].ends_with("\r\n\r\n9\r\nonly once\r\n0\r\n\r\n"));
    gate("http.resend.unstarted.requests", posts.len() as u64);

    // A new connection that takes nothing is not tried again.
    let dialer = Arc::new(Breaking::default());
    dialer.all.store(true, Ordering::SeqCst);
    let c = build(config(), "native", Some(Arc::new(dialer.clone())));
    let e = get(&c, &url).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(dialer.switches.lock().len(), 1);
}

// spec: RFC9112:9.3.1:2
// plan: F12
// spec: RFC9110:9.2.2:5
// A request the server may have read is not sent again by the wire.
#[tokio::test]
async fn a_request_the_server_may_have_read_is_not_resent() {
    let seen = Log::default();
    let s2 = seen.clone();
    let (addr, _) = serve(move |n, mut s| {
        let seen = s2.clone();
        async move {
            if request(&mut s).await.is_some() {
                s.write_all(ok("ok").as_bytes()).await.unwrap();
            }
            if let Some(r) = request(&mut s).await {
                seen.lock().push((n, r));
            }
        }
    })
    .await;
    let url = format!("http://{addr}/x");
    for (method, max_retries) in [(crate::Method::POST, 3), (crate::Method::GET, 0)] {
        let c = client(HttpConfig {
            max_retries,
            ..config()
        });
        get(&c, &url).await.unwrap();
        let before = seen.lock().len();
        let e = c
            .send(Request::new(method, &url).unwrap())
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
        assert_eq!(seen.lock().len(), before + 1);
    }
}

// --- F6: cancellation ----------------------------------------------------

/// Poll `future` at most `polls` times, then drop it. Whether it finished.
async fn poll_times<F: Future>(future: F, polls: usize) -> Option<F::Output> {
    let mut future = Box::pin(future);
    for _ in 0..polls {
        let ready = futures::poll!(future.as_mut());
        if let Poll::Ready(out) = ready {
            return Some(out);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    None
}

// plan: F6
// spec: RFC9112:9.3:11
// Plan 7.5: a request dropped at any await point leaves no connection in an
// unknown state: each next request gets its own response.
#[tokio::test]
async fn a_request_dropped_at_any_point_leaves_no_dirty_connection() {
    let (addr, _) = serve(|_, mut s| async move {
        while let Some(r) = request(&mut s).await {
            let path = r.split(' ').nth(1).unwrap().to_owned();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", path.len());
            // Head and body apart, so that there are points between.
            let _ = s.write_all(head.as_bytes()).await;
            tokio::time::sleep(Duration::from_millis(3)).await;
            let _ = s.write_all(path.as_bytes()).await;
        }
    })
    .await;
    let c = client(HttpConfig {
        initial_connections_per_host: 1,
        max_connections_per_host: 1,
        ..config()
    });
    let mut finished = 0;
    for polls in 0..60 {
        let url = format!("http://{addr}/cancelled-{polls}");
        let body = RequestBody::stream(
            futures::stream::unfold(0, |i| async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                (i < 3).then(|| (Ok(Bytes::from_static(b"piece")), i + 1))
            }),
            None,
        );
        let cancelled = async {
            let req = Request::put(&url)?.body(body);
            c.send(req).await?.bytes().await
        };
        finished += usize::from(poll_times(cancelled, polls).await.is_some());
        let next = format!("/next-{polls}");
        let got = tokio::time::timeout(
            Duration::from_secs(5),
            get(&c, &format!("http://{addr}{next}")),
        )
        .await
        .expect("the permit was released")
        .unwrap();
        assert_eq!(got, next, "after {polls} polls");
    }
    assert!(
        finished > 0 && finished < 40,
        "the points were covered: {finished}"
    );
}

// --- F8, C12: early responses and uploads that would be lost -----------

/// A server that answers `reply` after the request head alone, then counts
/// the octets of content that still come.
async fn early(reply: &'static str) -> (SocketAddr, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let got = Arc::new(AtomicUsize::new(0));
    let g = got.clone();
    let (addr, accepted) = serve(move |_, mut s| {
        let got = g.clone();
        async move {
            let mut head = Vec::new();
            let mut octet = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if s.read(&mut octet).await.unwrap_or(0) == 0 {
                    return;
                }
                head.push(octet[0]);
            }
            let _ = s.write_all(reply.as_bytes()).await;
            let mut buf = vec![0; 64 << 10];
            while let Ok(n) = s.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                got.fetch_add(n, Ordering::SeqCst);
            }
        }
    })
    .await;
    (addr, accepted, got)
}

/// `n` pieces of 64 KiB, one a millisecond.
fn slow_pieces(n: u32) -> impl futures::Stream<Item = io::Result<Bytes>> + Send {
    futures::stream::unfold(0, move |i| async move {
        tokio::time::sleep(Duration::from_millis(1)).await;
        (i < n).then(|| (Ok(Bytes::from(vec![1u8; 64 << 10])), i + 1))
    })
}

fn put(addr: SocketAddr, pieces: u32, len: Option<u64>) -> Request {
    Request::put(&format!("http://{addr}/x"))
        .unwrap()
        .body(RequestBody::stream(slow_pieces(pieces), len))
}

// spec: RFC9110:7.5:2
// spec: RFC9110:7.5:3
// plan: F8
// spec: RFC9112:9.5:6
// spec: RFC9112:9.5:7
// RFC 9112, 9.5: an error response that comes while content is being sent
// stops the sending, and the connection is closed.
#[tokio::test]
async fn an_early_refusal_stops_the_upload() {
    let reply = "HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno";
    let (addr, accepted, got) = early(reply).await;
    let c = client(config());
    for _ in 0..2 {
        let e = c.send(put(addr, 400, Some(400 << 16))).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(got.load(Ordering::SeqCst) < 200 << 16, "{got:?}");
    assert_eq!(accepted.load(Ordering::SeqCst), 2, "not reused");
}

// spec: RFC9110:7.5:5
// plan: F8
// spec: none
// A success that comes early is handed out only when the content is out:
// no upload is reported done that was cut short.
#[tokio::test]
async fn an_early_success_waits_for_the_whole_upload() {
    let reply = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    let (addr, _, got) = early(reply).await;
    let c = client(config());
    c.send(put(addr, 20, Some(20 << 16))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(got.load(Ordering::SeqCst), 20 << 16);

    // And content that fails after such a success is an error.
    let e = c.send(put(addr, 2, Some(3 << 16))).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io, "{e}");
}

// plan: C12
// spec: none
// Plan O16 line 8: an HTTP/1.0 server that answers a chunked request before
// reading it cannot have taken the content: not a success.
#[tokio::test]
async fn an_http_1_0_answer_to_an_unsent_upload_is_not_success() {
    let reply = "HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n";
    let (addr, _, _) = early(reply).await;
    let e = client(config())
        .send(put(addr, 40, None))
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(!e.is_retryable() && e.message().contains("HTTP/1.0"), "{e}");
}

// plan: C12
// spec: none
// RFC 9112, 6.1, as O16 line 8 decided it: no chunked request to a server
// whose HTTP/1.0 response kept the connection; after one that closed it, a
// new connection is spoken HTTP/1.1.
#[tokio::test]
async fn chunked_requests_and_http_1_0_origins() {
    for (field, refused) in [("Connection: keep-alive\r\n", true), ("", false)] {
        let reply = format!("HTTP/1.0 200 OK\r\n{field}Content-Length: 0\r\n\r\n");
        let (addr, _, log) = answering(reply).await;
        let c = client(config());
        get(&c, &format!("http://{addr}/x")).await.unwrap();
        let once = futures::stream::iter([Ok(Bytes::from_static(b"abc"))]);
        let req = Request::post(&format!("http://{addr}/x"))
            .unwrap()
            .body(RequestBody::stream(once, None));
        let sent = c.send(req).await;
        let log = log.lock();
        if refused {
            assert_eq!(sent.unwrap_err().kind(), ErrorKind::Unsupported);
            assert_eq!(log.len(), 1, "nothing was sent");
        } else {
            sent.unwrap();
            assert_eq!(log[1].0, 1, "another connection");
            assert!(log[1].1.contains("transfer-encoding: chunked"));
        }
    }
}

// --- F7(b), F9, D5, D6: time, on the paused clock ------------------------

/// Hands out in-memory streams and keeps the peer of each.
struct Memory {
    peers: Mutex<VecDeque<DuplexStream>>,
}

impl Dial for Arc<Memory> {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let stream = self.peers.lock().pop_front();
        Box::pin(async move {
            stream
                .map(|s| Box::new(s) as Box<dyn Stream>)
                .ok_or_else(|| io::ErrorKind::ConnectionRefused.into())
        })
    }
}

/// A client whose only connection is an in-memory stream of `capacity`
/// octets, and the server's end of it.
fn over_memory(cfg: HttpConfig, capacity: usize) -> (HttpClient, DuplexStream) {
    let (ours, theirs) = tokio::io::duplex(capacity);
    let memory = Arc::new(Memory {
        peers: Mutex::new([ours].into()),
    });
    (build(cfg, "native", Some(Arc::new(memory))), theirs)
}

const URL: &str = "http://127.0.0.1:1/x";
const IDLE: Duration = Duration::from_millis(500);

fn idle_config() -> HttpConfig {
    HttpConfig {
        read_timeout: Some(IDLE),
        ..config()
    }
}

/// Read and discard, `piece` octets every `every`, until `total` are in.
async fn drain(s: &mut DuplexStream, total: usize, piece: usize, every: Duration) {
    let mut buf = vec![0; piece];
    let mut got = 0;
    while got < total {
        tokio::time::sleep(every).await;
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0, "closed after {got} of {total}");
        got += n;
    }
}

fn since(start: Instant) -> Duration {
    Instant::now() - start
}

// plan: F7
// spec: RFC9110:7.5:4
// plan: D5
// spec: none
// Plan 7.10, the twin of the silent server and of the head that drips: the
// head must arrive within `read_timeout` of the request, whatever arrives.
#[tokio::test(start_paused = true)]
async fn a_head_that_is_late_ends_the_request_at_the_read_timeout() {
    for drip in [false, true] {
        let (c, mut server) = over_memory(idle_config(), 4096);
        let peer = tokio::spawn(async move {
            request(&mut server).await.unwrap();
            for octet in "HTTP/1.1 200 OK\r\n".bytes() {
                if drip {
                    tokio::time::sleep(IDLE / 2).await;
                    let _ = server.write_all(&[octet]).await;
                }
            }
            std::future::pending::<()>().await;
        });
        let start = Instant::now();
        let e = c.send(Request::get(URL).unwrap()).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        assert!(since(start) >= IDLE && since(start) < IDLE + Duration::from_millis(2));
        peer.abort();
    }
}

// plan: F7
// spec: none
// Twin of the stalled body: `read_timeout` after the last octet, collected
// and streamed.
#[tokio::test(start_paused = true)]
async fn a_stalled_body_ends_at_the_read_timeout() {
    for streamed in [false, true] {
        let (c, mut server) = over_memory(idle_config(), 4096);
        let peer = tokio::spawn(async move {
            request(&mut server).await.unwrap();
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n";
            server.write_all(head.as_bytes()).await.unwrap();
            for _ in 0..3 {
                tokio::time::sleep(IDLE / 2).await;
                server.write_all(b"part").await.unwrap();
            }
            std::future::pending::<()>().await;
        });
        let start = Instant::now();
        let resp = c.send(Request::get(URL).unwrap()).await.unwrap();
        let e = if streamed {
            let mut s = resp.into_stream();
            loop {
                match s.next().await.unwrap() {
                    Ok(_) => {}
                    Err(e) => break e,
                }
            }
        } else {
            resp.bytes().await.unwrap_err()
        };
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        let expected = IDLE / 2 * 3 + IDLE;
        assert!(since(start) >= expected, "{:?}", since(start));
        assert!(since(start) < expected + Duration::from_millis(3));
        peer.abort();
    }
}

// plan: F7
// spec: none
// Twin of the slow uploads and the slow reader: content that moves, however
// slowly, is not cut off, and neither is a slow producer.
#[tokio::test(start_paused = true)]
async fn an_upload_that_moves_is_not_cut_off() {
    const LEN: usize = 4 << 20;
    for slow_producer in [false, true] {
        let (c, mut server) = over_memory(idle_config(), 64 << 10);
        let peer = tokio::spawn(async move {
            let mut head = Vec::new();
            let mut octet = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                server.read_exact(&mut octet).await.unwrap();
                head.push(octet[0]);
            }
            drain(&mut server, LEN, 64 << 10, IDLE / 10).await;
            server.write_all(ok("ok").as_bytes()).await.unwrap();
        });
        let pause = if slow_producer {
            IDLE * 3
        } else {
            Duration::ZERO
        };
        let pieces = futures::stream::unfold(0, move |i| async move {
            tokio::time::sleep(pause).await;
            (i < 4).then(|| (Ok(Bytes::from(vec![0u8; 1 << 20])), i + 1))
        });
        let body = RequestBody::stream(pieces, Some(LEN as u64));
        let start = Instant::now();
        let req = Request::put(URL).unwrap().body(body);
        c.send(req).await.unwrap().bytes().await.unwrap();
        assert!(since(start) > IDLE * 5, "{:?}", since(start));
        peer.await.unwrap();
    }
}

// plan: F7
// plan: D6
// spec: none
// Twin of the server that stops reading: the upload ends at the read
// timeout, holding at most one piece of content beyond what was taken.
#[tokio::test(start_paused = true)]
async fn a_server_that_stops_reading_ends_the_upload_and_little_is_buffered() {
    let (c, _server) = over_memory(idle_config(), 64 << 10);
    let pulled = Arc::new(AtomicUsize::new(0));
    let p = pulled.clone();
    let pieces = futures::stream::unfold(0, move |i| {
        let pulled = p.clone();
        async move {
            (i < 64).then(|| {
                pulled.fetch_add(1, Ordering::SeqCst);
                (Ok(Bytes::from(vec![0u8; 1 << 16])), i + 1)
            })
        }
    });
    let req = Request::put(URL)
        .unwrap()
        .body(RequestBody::stream(pieces, Some(64 << 16)));
    let start = Instant::now();
    let e = c.send(req).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    assert!(since(start) >= IDLE && since(start) < IDLE + Duration::from_millis(3));
    // One piece in the stream's buffer, one in the driver.
    assert!(pulled.load(Ordering::SeqCst) <= 2, "{pulled:?}");
}

// plan: F7
// spec: none
// Twin of the slow producer before a server that never answers: the pauses
// count towards the allowance for buffered content only up to two read
// timeouts (7.10), so the request ends within three after the last octet.
#[tokio::test(start_paused = true)]
async fn a_slow_producer_does_not_delay_the_timeout() {
    for len in [Some(4 << 20), None] {
        let (c, mut server) = over_memory(idle_config(), 8 << 20);
        let peer = tokio::spawn(async move {
            let mut buf = vec![0; 64 << 10];
            while server.read(&mut buf).await.unwrap_or(0) > 0 {}
        });
        let last = Arc::new(Mutex::new(Instant::now()));
        let l = last.clone();
        let pieces = futures::stream::unfold(0, move |i| {
            let last = l.clone();
            async move {
                if i == 4 {
                    return None;
                }
                tokio::time::sleep(IDLE * 2).await;
                *last.lock() = Instant::now();
                Some((Ok(Bytes::from(vec![0u8; 1 << 20])), i + 1))
            }
        });
        let req = Request::put(URL)
            .unwrap()
            .body(RequestBody::stream(pieces, len));
        let e = c.send(req).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        let after = since(*last.lock());
        assert!(
            after >= IDLE && after < IDLE * 3 + Duration::from_millis(50),
            "{after:?}"
        );
        peer.abort();
    }
}

// plan: F9
// spec: none
// Plan F9: the total timeout covers the body, data or not, and the request's
// own overrides it.
#[tokio::test(start_paused = true)]
async fn the_total_timeout_covers_the_response_body() {
    for (client_total, own) in [(Some(2), None), (Some(100), Some(2)), (None, Some(2))] {
        let cfg = HttpConfig {
            total_timeout: client_total.map(Duration::from_secs),
            ..idle_config()
        };
        let (c, mut server) = over_memory(cfg, 4096);
        let peer = tokio::spawn(async move {
            request(&mut server).await.unwrap();
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n";
            server.write_all(head.as_bytes()).await.unwrap();
            loop {
                tokio::time::sleep(IDLE / 2).await;
                if server.write_all(b"x").await.is_err() {
                    break;
                }
            }
        });
        let mut req = Request::get(URL).unwrap();
        if let Some(t) = own {
            req = req.timeout(Duration::from_secs(t));
        }
        let start = Instant::now();
        let e = c.send(req).await.unwrap().bytes().await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        assert_eq!(e.message(), "request timed out");
        assert!(since(start) >= Duration::from_secs(2));
        assert!(
            since(start) < Duration::from_millis(2002),
            "{:?}",
            since(start)
        );
        peer.abort();
    }
}

// plan: D1
// spec: none
// Plan 7.7: a reader that does not read holds the server back; the client
// takes no more from the connection than one read buffer.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_does_not_make_the_client_buffer() {
    let (c, mut server) = over_memory(config(), 64 << 10);
    let written = Arc::new(AtomicUsize::new(0));
    let w = written.clone();
    let peer = tokio::spawn(async move {
        request(&mut server).await.unwrap();
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 67108864\r\n\r\n";
        server.write_all(head.as_bytes()).await.unwrap();
        let block = vec![0u8; 16 << 10];
        for _ in 0..4096 {
            server.write_all(&block).await.unwrap();
            w.fetch_add(block.len(), Ordering::SeqCst);
        }
    });
    let mut resp = c.send(Request::get(URL).unwrap()).await.unwrap();
    let first = resp.chunk().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
    let ahead = written.load(Ordering::SeqCst);
    assert!(
        ahead <= (64 << 10) + (256 << 10) + first.len(),
        "{ahead} octets ahead"
    );
    peer.abort();
}

// --- F11: the table of error classes (plan 7.9) -------------------------

/// What a caller sees of a failure.
fn class(e: &Error) -> (ErrorKind, bool, String) {
    let words = e.message().split([':', ',']).next().unwrap_or_default();
    (e.kind(), e.is_retryable(), words.to_owned())
}

/// The class of `GET`, body included, against a server that reads one request,
/// writes `reply` and closes, for one of the two clients.
async fn failure(stack: &str, cfg: HttpConfig, reply: Option<&'static str>) -> Error {
    let (addr, _) = serve(move |_, mut s| async move {
        let _ = request(&mut s).await;
        match reply {
            Some(reply) => {
                let _ = s.write_all(reply.as_bytes()).await;
            }
            None => std::future::pending().await,
        }
    })
    .await;
    get(&build(cfg, stack, None), &format!("http://{addr}/x"))
        .await
        .unwrap_err()
}

// plan: F11
// spec: none
// Plan 7.9: kind, retry flag and leading words of each row are today's.
#[tokio::test]
async fn failures_have_the_classes_of_todays_client() {
    use ErrorKind::{ConnectionFailed, Timeout};
    let lost = "connection lost while reading the response body";
    let error = "connection error";
    let cases: &[(&str, Option<&'static str>, ErrorKind, &str)] = &[
        // Row 8: before a head.
        ("end of file", Some(""), ConnectionFailed, error),
        ("half a head", Some("HTTP/1.1 200"), ConnectionFailed, error),
        (
            "not HTTP",
            Some("ICY 200 OK\r\n\r\n"),
            ConnectionFailed,
            error,
        ),
        (
            "a bad field",
            Some("HTTP/1.1 200 OK\r\na b: c\r\n\r\n"),
            ConnectionFailed,
            error,
        ),
        // Row 7: in the body.
        (
            "a short body",
            Some("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort"),
            ConnectionFailed,
            lost,
        ),
        (
            "a bad chunk",
            Some("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"),
            ConnectionFailed,
            lost,
        ),
        // Row 2: the idle and the total timeout.
        ("silence", None, Timeout, "waiting for the response"),
    ];
    for (what, reply, kind, words) in cases {
        let cfg = HttpConfig {
            read_timeout: Some(Duration::from_millis(200)),
            ..config()
        };
        let ours = failure("native", cfg.clone(), *reply).await;
        let theirs = failure("reqwest", cfg, *reply).await;
        assert_eq!(class(&ours), class(&theirs), "{what}: {ours} / {theirs}");
        assert_eq!(ours.kind(), *kind, "{what}: {ours}");
        assert!(ours.message().starts_with(words), "{what}: {ours}");
        assert!(ours.is_retryable() && ours.path().is_some(), "{what}");
    }
    let total = HttpConfig {
        total_timeout: Some(Duration::from_millis(100)),
        ..config()
    };
    let ours = failure("native", total.clone(), None).await;
    let theirs = failure("reqwest", total, None).await;
    assert_eq!(class(&ours), class(&theirs));
    assert_eq!(ours.message(), "request timed out");
}

// plan: F11
// spec: none
// Plan 7.9, rows 1, 4, 5 and 6, against today's client.
#[tokio::test]
async fn failures_before_an_exchange_have_the_classes_of_todays_client() {
    let free = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let (addr, _, _) = answering(ok("ok")).await;
    let redirect = "HTTP/1.1 302 Found\r\nLocation: ftp://h/\r\nContent-Length: 0\r\n\r\n";
    let (to_ftp, _, _) = answering(redirect.to_owned()).await;
    let short = |_: ()| {
        let once = futures::stream::iter([Ok(Bytes::from_static(b"abc"))]);
        Request::put(&format!("http://{addr}/x"))
            .unwrap()
            .body(RequestBody::stream(once, Some(9)))
    };
    let mut seen = Vec::new();
    for stack in ["native", "reqwest"] {
        let c = build(config(), stack, None);
        let mut classes = Vec::new();
        // Refused; the name does not resolve; a redirect to another scheme.
        for url in [
            format!("http://{free}/x"),
            "http://fsfast.invalid/x".to_owned(),
            format!("http://{to_ftp}/x"),
        ] {
            classes.push(class(&get(&c, &url).await.unwrap_err()));
        }
        let e = c.send(short(())).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Io, "{e}");
        assert!(e.message().contains("declared") && !e.is_retryable(), "{e}");
        seen.push(classes);
    }
    assert_eq!(seen[0], seen[1]);
}

// plan: F11
// spec: none
// Plan 7.9, row 3: a TLS failure is not retried, at the handshake and in the
// middle of a body.
#[tokio::test]
async fn a_tls_failure_is_final() {
    let (addr, _) = serve(|_, mut s| async move {
        let mut buf = [0; 64];
        let _ = s.read(&mut buf).await;
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
        let _ = s.read(&mut buf).await;
    })
    .await;
    for stack in ["native", "reqwest"] {
        let e = get(&build(config(), stack, None), &format!("https://{addr}/x"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{stack}: {e}");
        assert!(!e.is_retryable(), "{stack}: {e}");
        assert!(e.message().starts_with("TLS handshake failed"), "{e}");
    }
}

// --- what is not built yet ----------------------------------------------

// spec: RFC9110:7.3.2:1
// plan: K3
// spec: none
// Section 8: what is not built yet is refused, not done another way; a
// configured proxy is never bypassed.
#[tokio::test]
async fn what_is_not_built_is_refused() {
    let (addr, accepted, _) = answering(ok("ok")).await;
    let (proxy, at_proxy, _) = answering(ok("ok")).await;
    let url = format!("http://{addr}/x");
    for cfg in [
        HttpConfig {
            proxy: ProxyConfig::Url {
                url: format!("http://{proxy}"),
                auth: None,
            },
            ..config()
        },
        HttpConfig {
            http2_prior_knowledge: true,
            ..config()
        },
    ] {
        let e = get(&client(cfg), &url).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(!e.is_retryable(), "{e}");
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
    assert_eq!(at_proxy.load(Ordering::SeqCst), 0);

    // An environment proxy, and a host that is excluded from it.
    let c = HttpClient::builder(HttpConfig {
        proxy: ProxyConfig::Environment,
        ..config()
    })
    .environment(Environment {
        http_client: Some("native".into()),
        proxy: crate::wire::ProxyVariables {
            http: format!("http://{proxy}"),
            no: "localhost".into(),
            ..crate::wire::ProxyVariables::default()
        },
        dialer: None,
    })
    .build()
    .unwrap();
    let e = get(&c, &url).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let port = addr.port();
    get(&c, &format!("http://localhost:{port}/x"))
        .await
        .unwrap();
    assert_eq!(at_proxy.load(Ordering::SeqCst), 0);

    // A redirect that today's client would follow; without following, the
    // 3xx itself.
    let (moved, _, _) =
        answering("HTTP/1.1 307 Moved\r\nLocation: /y\r\nContent-Length: 0\r\n\r\n".into()).await;
    let url = format!("http://{moved}/x");
    let e = get(&client(config()), &url).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let manual = client(HttpConfig {
        max_redirects: None,
        ..config()
    });
    let r = manual.send(Request::get(&url).unwrap()).await.unwrap();
    assert_eq!(r.status().as_u16(), 307);
}

// --- what goes on the wire -----------------------------------------------

// spec: RFC9110:7.1:3
// spec: RFC9110:7.2:1
// spec: RFC9110:7.2:2
// spec: RFC9110:10.1.1:1
// plan: E12
// spec: RFC9110:7.2:3
// spec: RFC9110:7.2:4
// spec: RFC9110:7.1:2
// spec: RFC9110:10.1.1:6
// RFC 9110, 7.2 "Host": one Host line, directly after the request line; the
// fragment is not sent; user information becomes Basic credentials.
#[tokio::test]
async fn the_request_head_is_made_from_the_url() {
    let (addr, _, log) = answering(ok("ok")).await;
    let c = client(config());
    let port = addr.port();
    let resp = c
        .send(Request::get(&format!("http://a%40b:p%20w@localhost:{port}/p?q#f")).unwrap())
        .await
        .unwrap();
    assert_eq!(
        resp.url().as_str(),
        format!("http://localhost:{port}/p?q#f")
    );
    let head = log.lock()[0].1.clone();
    let expected = format!("GET /p?q HTTP/1.1\r\nhost: localhost:{port}\r\n");
    assert!(head.starts_with(&expected), "{head}");
    assert_eq!(head.matches("\r\nhost:").count(), 1, "{head}");
    // "a@b:p w".
    assert!(
        head.contains("authorization: Basic YUBiOnAgdw==\r\n"),
        "{head}"
    );
    assert!(head.contains("accept: */*\r\n"), "{head}");
    assert!(head.contains("user-agent: fsfast/"), "{head}");
    assert!(!head.contains("expect"), "{head}");

    // An IPv6 literal keeps its brackets.
    let (c, mut server) = over_memory(config(), 4096);
    let peer = tokio::spawn(async move {
        let head = request(&mut server).await.unwrap();
        server.write_all(ok("ok").as_bytes()).await.unwrap();
        head
    });
    get(&c, "http://[::1]:8080/").await.unwrap();
    assert!(peer.await.unwrap().contains("\r\nhost: [::1]:8080\r\n"));
}

/// The octets a client read from its socket, and where the octets it wrote
/// came from.
#[derive(Default)]
struct Wire {
    read: AtomicUsize,
    /// Start and length of each slice written.
    written: Mutex<Vec<(usize, usize)>>,
}

struct Watched {
    inner: TcpStream,
    wire: Arc<Wire>,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.inner).poll_read(cx, buf);
        self.wire
            .read
            .fetch_add(buf.filled().len() - before, Ordering::SeqCst);
        read
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = written {
            self.wire.written.lock().push((data.as_ptr() as usize, n));
        }
        written
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Dial for Arc<Wire> {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let wire = self.clone();
        Box::pin(async move {
            let inner = dial_tcp(addr).await?;
            Ok(Box::new(Watched { inner, wire }) as Box<dyn Stream>)
        })
    }
}

// plan: F1
// spec: none
// The ledger's copy and wire counters (plan section 5): content is written
// from the caller's buffer, and reading costs the head alone.
#[tokio::test]
async fn content_is_not_copied_and_the_wire_carries_little_besides_it() {
    const LEN: usize = 8 << 20;
    let body = Bytes::from(vec![5u8; LEN]);
    let (addr, _) = serve(|_, mut s| async move {
        while request(&mut s).await.is_some() {
            let head =
                format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{LEN}\r\nContent-Length: {LEN}\r\n\r\n", LEN - 1);
            s.write_all(head.as_bytes()).await.unwrap();
            s.write_all(&vec![7u8; LEN]).await.unwrap();
        }
    })
    .await;
    let wire = Arc::new(Wire::default());
    let c = build(config(), "native", Some(Arc::new(wire.clone())));
    let req = Request::put(&format!("http://{addr}/x"))
        .unwrap()
        .body(body.clone());
    let got: Response = c.send(req).await.unwrap();
    let delivered = got.bytes().await.unwrap().len();
    assert_eq!(delivered, LEN);

    let source = body.as_ptr() as usize..body.as_ptr() as usize + LEN;
    let from_source: usize = wire
        .written
        .lock()
        .iter()
        .filter(|(at, _)| source.contains(at))
        .map(|(_, n)| n)
        .sum();
    gate(
        "http1.upload.8mib.body_copies",
        (LEN.saturating_sub(from_source) / LEN) as u64 + u64::from(from_source != LEN),
    );
    gate(
        "http1.read_range.8mib.wire_bytes_per_1000",
        (wire.read.load(Ordering::SeqCst) * 1000 / delivered) as u64,
    );
}

// --- C10, C9, 100 Continue: how a body and a connection end -------------

// plan: C10
// spec: RFC9112:9.8:1
// spec: RFC9112:9.8:2
// spec: RFC9112:9.8:3
// spec: RFC9112:9.8:4
// spec: RFC9112:9.8:5
// spec: RFC9112:9.8:6
// spec: RFC9112:11.3:1
// spec: RFC9112:11.3:2
// spec: RFC9110:7.3.3:2
// RFC 9112, 9.8 "TLS Connection Closure": a length or the last chunk ends a
// response with or without close_notify; a close-delimited one needs it, and
// a cut-off one is an error, never a short body.
#[tokio::test]
async fn a_tls_body_ends_by_its_framing_or_by_close_notify() {
    let length = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";
    let close = "HTTP/1.1 200 OK\r\n\r\nok";
    let short = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok";
    let cut = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n";
    let dir = tempfile::tempdir().unwrap();
    for (reply, alert, complete) in [
        (length, false, true),
        (chunked, false, true),
        (close, false, false),
        (close, true, true),
        (short, true, false),
        (cut, true, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"http/1.1"]));
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            request(&mut tls).await.unwrap();
            tls.write_all(reply.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
            if alert {
                tls.shutdown().await.unwrap();
            }
        });
        let c = client(trusting(&dir));
        let got = get(&c, &format!("https://localhost:{}/x", addr.port())).await;
        match got {
            Ok(body) => assert!(complete && body == "ok", "{reply:?} {alert}"),
            Err(e) => {
                assert!(!complete, "{reply:?} {alert}: {e}");
                assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
                assert!(e.is_retryable(), "{e}");
            }
        }
    }
}

// plan: E13
// spec: RFC9112:9.8:7
// spec: RFC9112:9.8:8
// RFC 9112, 9.8: a client sends a closure alert before it closes, and need
// not wait for the server's.
#[tokio::test]
async fn a_closed_connection_was_sent_a_close_notify() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[b"http/1.1"]));
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        request(&mut tls).await.unwrap();
        let reply = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        tls.write_all(reply.as_bytes()).await.unwrap();
        tls.flush().await.unwrap();
        // Without the alert this is an UnexpectedEof error.
        tls.read_to_end(&mut Vec::new()).await.map(|_| ())
    });
    let c = client(trusting(&dir));
    get(&c, &format!("https://localhost:{}/x", addr.port()))
        .await
        .unwrap();
    server.await.unwrap().unwrap();
}

// plan: C11
// spec: RFC9110:15.2.1:1
// RFC 9110, 15.2.1: a 100 we did not ask for is discarded, and the content
// goes on.
#[tokio::test]
async fn a_100_continue_is_discarded_and_the_upload_goes_on() {
    let (addr, _) = serve(|_, mut s| async move {
        let mut head = Vec::new();
        let mut octet = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut octet).await.unwrap();
            head.push(octet[0]);
        }
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
        s.read_exact(&mut vec![0; 8 << 16]).await.unwrap();
        s.write_all(ok("ok").as_bytes()).await.unwrap();
    })
    .await;
    let c = client(config());
    let got = c.send(put(addr, 8, Some(8 << 16))).await.unwrap();
    assert_eq!(got.bytes().await.unwrap(), "ok");
}

// plan: C9
// spec: none
// A streamed body of unknown length, decoded by hyper's server (through
// axum): the same octets, and the connection is still good afterwards.
#[tokio::test]
async fn a_chunked_request_is_read_by_hyper() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/x",
        axum::routing::post(|body: axum::body::Bytes| async move { body }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let c = client(config());
    let pieces = [3usize, 0, 1 << 19, (1 << 19) + 7, 1];
    let sent: Vec<u8> = pieces.iter().flat_map(|&n| vec![b'a'; n]).collect();
    for _ in 0..2 {
        let stream = futures::stream::iter(pieces.map(|n| Ok(Bytes::from(vec![b'a'; n]))));
        let req = Request::post(&format!("http://{addr}/x"))
            .unwrap()
            .body(RequestBody::stream(stream, None));
        assert_eq!(c.send(req).await.unwrap().bytes().await.unwrap(), sent);
    }
}
