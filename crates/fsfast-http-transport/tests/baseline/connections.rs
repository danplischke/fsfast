//! A6, A8, A11 and A12: how many connections, which are reused, and what a
//! request waits for.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::ErrorKind;
use fsfast_http_transport::{HttpClient, HttpConfig, Request, RequestBody, Version};
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;

use crate::h2;
use crate::peer::{
    Hellos, accept_tls, client, config, drain, eventually, exchange, get, read_request, serve,
    tls_config, trusting,
};

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

/// 100 requests at once; every one must succeed.
async fn hundred(c: &HttpClient, url: &str) {
    for r in futures::future::join_all((0..100).map(|_| get(c, url))).await {
        assert_eq!(r.unwrap().0, 200);
    }
}

/// `cfg` with the per-host limiter pinned, so that `n` requests are on their
/// way at once from the first moment.
fn pinned(n: usize, cfg: HttpConfig) -> HttpConfig {
    HttpConfig {
        initial_connections_per_host: n,
        max_connections_per_host: n,
        pool_max_idle_per_host: n,
        ..cfg
    }
}

/// An h2c server (prior knowledge) allowing `streams` concurrent streams,
/// which answers in batches of `batch` (see [`h2::serve_batches`]).
async fn h2c(streams: u32, batch: usize) -> (SocketAddr, Arc<AtomicUsize>) {
    serve(move |_, sock| async move {
        let settings = [(h2::MAX_CONCURRENT_STREAMS, streams)];
        if let Some(c) = h2::Conn::accept(sock, &settings).await {
            h2::serve_batches(c, batch).await;
        }
    })
    .await
}

fn prior_knowledge() -> HttpConfig {
    HttpConfig {
        http2_prior_knowledge: true,
        ..config()
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A6.
// plan: A6
#[tokio::test]
async fn sequential_requests_use_one_connection() {
    let (addr, accepted) = serve(|_, mut s| async move {
        while read_request(&mut s).await.is_some() {
            s.write_all(OK).await.unwrap();
        }
    })
    .await;
    let c = client(config());
    for _ in 0..100 {
        get(&c, &format!("http://{addr}/x")).await.unwrap();
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A6: with the
// limiter pinned to 64 and a server that answers nothing before it has 64
// connections, 100 requests open 64, and the other 36 reuse them.
// plan: A6
#[tokio::test]
async fn concurrent_http1_requests_open_as_many_connections_as_the_limit_allows() {
    let full = Arc::new(tokio::sync::Semaphore::new(0));
    let (addr, accepted) = serve(move |n, mut s| {
        let full = full.clone();
        async move {
            if n == 63 {
                full.close();
            }
            while read_request(&mut s).await.is_some() {
                // Pending until the 64th connection closes the semaphore.
                let _ = full.acquire().await;
                s.write_all(OK).await.unwrap();
            }
        }
    })
    .await;
    let c = client(pinned(64, config()));
    hundred(&c, &format!("http://{addr}/x")).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 64);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A6.
// plan: A6
#[tokio::test]
async fn concurrent_http2_requests_use_one_connection_whatever_the_stream_limit() {
    // 100 streams allowed: after a first request, all 100 are open at once.
    let (addr, accepted) = h2c(100, 100).await;
    let c = client(pinned(100, prior_knowledge()));
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    hundred(&c, &url).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "100 streams, warm");

    // 10 allowed: the others wait for a stream, not for a connection.
    let (addr, accepted) = h2c(10, 10).await;
    let c = client(pinned(100, prior_knowledge()));
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    hundred(&c, &url).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "10 streams, warm");

    // With prior knowledge even a cold burst waits for the one connection.
    for streams in [100, 10] {
        let (addr, accepted) = h2c(streams, 1).await;
        let c = client(pinned(100, prior_knowledge()));
        hundred(&c, &format!("http://{addr}/x")).await;
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "{streams} streams, cold"
        );
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A6: when ALPN
// decides, a cold burst opens a connection for every request of the first
// window (16, the default start of the limiter), whatever the server allows.
// No handshake is answered before all 16 have arrived: our own client gives up
// attempts that are still connecting once there is a connection to share.
// plan: A6
#[tokio::test]
async fn a_cold_burst_over_tls_opens_a_connection_per_request_of_the_first_window() {
    for streams in [100, 10] {
        let hellos = Hellos::default();
        let burst = Arc::new(tokio::sync::Barrier::new(16));
        let (addr, accepted) = serve(move |_, sock| {
            let (hellos, burst) = (hellos.clone(), burst.clone());
            async move {
                burst.wait().await;
                let settings = [(h2::MAX_CONCURRENT_STREAMS, streams)];
                if let Some(tls) = accept_tls(sock, tls_config(&[b"h2"]), &hellos).await
                    && let Some(c) = h2::Conn::accept(tls, &settings).await
                {
                    h2::serve_batches(c, 1).await;
                }
            }
        })
        .await;
        let c = client(trusting());
        hundred(&c, &format!("https://localhost:{}/x", addr.port())).await;
        eventually(|| accepted.load(Ordering::SeqCst) >= 16).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 16, "{streams} streams");
    }
}

/// A8's server, on its own thread with blocking sockets, so that the
/// client's runtime is stopped while the connection is being closed.
mod closing {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::thread::JoinHandle;

    pub struct Server {
        pub addr: SocketAddr,
        /// Blocks until the first connection has been closed.
        pub close: Box<dyn FnOnce() + Send>,
        /// Ends after the second connection's request, or the third
        /// connection: the requests seen, by connection.
        pub seen: JoinHandle<Vec<String>>,
    }

    fn request(s: &mut TcpStream) -> String {
        let mut raw = Vec::new();
        let mut byte = [0];
        let mut end: &[u8] = b"\r\n\r\n";
        while !raw.ends_with(end) {
            if s.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            raw.push(byte[0]);
            if raw.ends_with(b"\r\n\r\n")
                && String::from_utf8_lossy(&raw).contains("transfer-encoding: chunked")
            {
                end = b"\r\n0\r\n\r\n";
            }
        }
        String::from_utf8(raw).unwrap()
    }

    pub fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut asks = TcpStream::connect(control.local_addr().unwrap()).unwrap();
        let (mut asked, _) = control.accept().unwrap();
        let seen = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut seen = vec![request(&mut first)];
            first.write_all(super::OK).unwrap();
            let mut byte = [0];
            asked.read_exact(&mut byte).unwrap();
            drop(first);
            // The answer follows the FIN, but on another connection, and
            // macOS may deliver the two in the other order under load. The
            // server cannot see that the FIN has arrived, so it waits.
            std::thread::sleep(std::time::Duration::from_millis(100));
            asked.write_all(&byte).unwrap();
            let (mut second, _) = listener.accept().unwrap();
            seen.push(request(&mut second));
            second.write_all(super::OK).unwrap();
            seen
        });
        let close = Box::new(move || {
            asks.write_all(b"c").unwrap();
            asks.read_exact(&mut [0]).unwrap();
        });
        Server { addr, close, seen }
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A8. The
// connection is closed while the runtime is stopped, so the pool still
// hands it out; the I/O driver runs after every task (`event_interval`), so
// the connection learns of the close before it takes the request. hyper-util
// then sends the unstarted request on another connection.
// plan: A8
#[test]
fn a_request_not_started_on_a_closed_connection_is_sent_again() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .event_interval(1)
        .build()
        .unwrap();
    let server = closing::start();
    let url = format!("http://{}/x", server.addr);
    let c = client(config());
    runtime.block_on(async {
        // A task of its own, so that the interval applies to it as well.
        let c = c.clone();
        let done = tokio::spawn(async move {
            get(&c, &url).await.unwrap();
            let body = RequestBody::stream(
                futures::stream::iter([Ok(Bytes::from_static(b"only once"))]),
                None,
            );
            let req = Request::post(&url).unwrap().body(body);
            (server.close)();
            exchange(&c, req).await
        });
        assert_eq!(done.await.unwrap().unwrap().0, 200);
    });
    let seen = server.seen.join().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].starts_with("GET /x "), "{}", seen[0]);
    assert!(seen[1].starts_with("POST /x "), "{}", seen[1]);
    assert!(
        seen[1].ends_with("\r\n\r\n9\r\nonly once\r\n0\r\n\r\n"),
        "{}",
        seen[1]
    );
    assert_eq!(c.stats().snapshot().retries, 0);
}

/// The clock stands still from here and jumps to the next timer whenever
/// nothing else can run.
fn stop_the_clock() {
    tokio::time::pause();
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A11: the first
// stream stays open because the test holds its response, so the second
// request can only wait for the one slot, and `read_timeout` ends that wait.
// h2 does not forget the request, though: once the slot is free it opens the
// stream and resets it at once.
// plan: A11
#[tokio::test]
async fn a_wait_for_a_stream_slot_ends_with_the_read_timeout() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(tokio::sync::Notify::new());
    let (l, end) = (log.clone(), closed.clone());
    let (addr, accepted) = serve(move |_, sock| {
        let (l, end) = (l.clone(), end.clone());
        async move {
            let settings = [(h2::MAX_CONCURRENT_STREAMS, 1)];
            let mut c = h2::Conn::accept(sock, &settings).await.unwrap();
            while let Some(f) = c.event().await {
                l.lock().push((f.kind, f.stream));
                if (f.kind, f.stream) == (h2::HEADERS, 1) {
                    // The head only: the stream stays open.
                    let head = h2::frame(h2::HEADERS, h2::END_HEADERS, 1, h2::STATUS_200);
                    c.send(&head).await.unwrap();
                }
            }
            end.notify_one();
        }
    })
    .await;
    let c = client(HttpConfig {
        read_timeout: Some(Duration::from_secs(100)),
        ..prior_knowledge()
    });
    let url = format!("http://{addr}/x");
    let held = c.send(Request::get(&url).unwrap()).await.unwrap();
    stop_the_clock();
    let e = c.send(Request::get(&url).unwrap()).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    tokio::time::resume();

    drop(held);
    drop(c);
    // Everything the client sent has been read.
    closed.notified().await;
    let mut log = log.lock().clone();
    log.retain(|(kind, _)| *kind != h2::GOAWAY);
    assert_eq!(
        log,
        [
            (h2::HEADERS, 1),
            (h2::RST_STREAM, 1),
            (h2::HEADERS, 3),
            (h2::RST_STREAM, 3)
        ],
        "stream 3 was not opened while stream 1 was"
    );
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A11: the
// requests wait for a handshake the server never answers. There is no
// connect timeout here, so only `read_timeout` can end the wait.
// plan: A11
#[tokio::test]
async fn a_wait_for_a_handshake_ends_with_the_read_timeout() {
    let (hello, mut hellos) = tokio::sync::mpsc::unbounded_channel();
    let (addr, _) = serve(move |_, mut s| {
        let hello = hello.clone();
        async move {
            // The start of a TLS handshake record, and no answer to it.
            let first = tokio::io::AsyncReadExt::read_u8(&mut s).await.unwrap();
            hello.send(first).unwrap();
            drain(s).await;
        }
    })
    .await;
    let c = client(HttpConfig {
        connect_timeout: None,
        read_timeout: Some(Duration::from_secs(100)),
        ..trusting()
    });
    let url = format!("https://localhost:{}/x", addr.port());
    let requests: Vec<_> = (0..2)
        .map(|_| {
            let (c, url) = (c.clone(), url.clone());
            tokio::spawn(async move { get(&c, &url).await })
        })
        .collect();
    assert_eq!(hellos.recv().await, Some(0x16));
    stop_the_clock();
    for r in requests {
        let e = r.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    }
}

/// An HTTPS server that records each connection's kind of handshake and, if
/// told to, closes after each response.
async fn tls_server(close: bool) -> (SocketAddr, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let (k, hellos) = (kinds.clone(), Hellos::default());
    // One configuration for all connections: it holds the ticket keys.
    let config = tls_config(&[]);
    let (addr, accepted) = serve(move |_, sock| {
        let (k, hellos, config) = (k.clone(), hellos.clone(), config.clone());
        async move {
            let mut tls = accept_tls(sock, config, &hellos).await.unwrap();
            while read_request(&mut tls).await.is_some() {
                let conn = tls.get_ref().1;
                k.lock().push(format!(
                    "{:?} {:?}",
                    conn.protocol_version().unwrap(),
                    conn.handshake_kind().unwrap()
                ));
                let head: &[u8] = if close { b"Connection: close\r\n" } else { b"" };
                let reply = [b"HTTP/1.1 200 OK\r\n", head, b"Content-Length: 2\r\n\r\nok"].concat();
                tls.write_all(&reply).await.unwrap();
                tls.flush().await.unwrap();
                if close {
                    let _ = tls.shutdown().await;
                    break;
                }
                // A record without application data on the idle connection.
                tls.get_mut().1.refresh_traffic_keys().unwrap();
                tls.flush().await.unwrap();
            }
        }
    })
    .await;
    (addr, accepted, kinds)
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A12.
// plan: A12
#[tokio::test]
async fn the_second_connection_of_a_client_resumes_the_tls_session() {
    let (addr, accepted, kinds) = tls_server(true).await;
    let c = client(trusting());
    let url = format!("https://localhost:{}/x", addr.port());
    for _ in 0..3 {
        get(&c, &url).await.unwrap();
    }
    // Another client has no tickets.
    get(&client(trusting()), &url).await.unwrap();
    assert_eq!(accepted.load(Ordering::SeqCst), 4);
    assert_eq!(
        kinds.lock()[..],
        [
            "TLSv1_3 Full",
            "TLSv1_3 Resumed",
            "TLSv1_3 Resumed",
            "TLSv1_3 Full"
        ]
    );
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A12: the server
// has sent session tickets (after the handshake) and a KeyUpdate (after each
// response); neither makes the idle connection unusable.
// plan: A12
#[tokio::test]
async fn an_idle_connection_that_received_tickets_and_a_key_update_is_reused() {
    let (addr, accepted, kinds) = tls_server(false).await;
    let c = client(trusting());
    let url = format!("https://localhost:{}/x", addr.port());
    for _ in 0..3 {
        let (_, version, body) = get(&c, &url).await.unwrap();
        assert_eq!((version, &body[..]), (Version::HTTP_11, &b"ok"[..]));
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        kinds.lock()[..],
        ["TLSv1_3 Full", "TLSv1_3 Full", "TLSv1_3 Full"]
    );
}
