//! Scripted peers over in-memory streams on the paused clock: cancellation at
//! every await point (plan F6), the twins of `tests/faults.rs` (F7) and C13.
//! Times are virtual, so they are exact.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{ByteRange, ErrorKind, Result};
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::time::Instant;

use super::connect::{Dial, Stream};
use super::tests::{server_config, trusting};
use super::tests_h1::{IDLE, URL, build, config, idle_config, ok, request, since};
use crate::{HttpClient, HttpConfig, ProxyConfig, Request, RequestBody};

/// What one connection's server does: its number, the address dialled and
/// its end of the stream.
pub(super) type Handler =
    Arc<dyn Fn(usize, SocketAddr, DuplexStream) -> BoxFuture<'static, ()> + Send + Sync>;

/// Servers in memory: every dial makes a stream and runs the handler on the
/// other end of it.
pub(super) struct World {
    handler: Handler,
    capacity: usize,
    pub(super) dialed: AtomicUsize,
    /// Streams the client holds.
    pub(super) live: Arc<AtomicUsize>,
}

/// The client's end of a stream, counted while it is held.
struct Counted {
    stream: DuplexStream,
    live: Arc<AtomicUsize>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Dial for Arc<World> {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let world = self.clone();
        Box::pin(async move {
            // The connect is an await point of its own.
            tokio::time::sleep(Duration::from_millis(2)).await;
            let (stream, theirs) = tokio::io::duplex(world.capacity);
            let number = world.dialed.fetch_add(1, Ordering::SeqCst);
            world.live.fetch_add(1, Ordering::SeqCst);
            tokio::spawn((world.handler)(number, addr, theirs));
            let live = world.live.clone();
            Ok(Box::new(Counted { stream, live }) as Box<dyn Stream>)
        })
    }
}

pub(super) fn world<F, Fut>(capacity: usize, handler: F) -> Arc<World>
where
    F: Fn(usize, SocketAddr, DuplexStream) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(World {
        handler: Arc::new(move |n, a, s| Box::pin(handler(n, a, s))),
        capacity,
        dialed: AtomicUsize::new(0),
        live: Arc::default(),
    })
}

/// A client of `stack` native whose connections are made by `world`.
pub(super) fn over(cfg: HttpConfig, world: &Arc<World>) -> HttpClient {
    build(cfg, "native", Some(Arc::new(world.clone())))
}

// --- F6: cancellation at every await point ------------------------------

/// Poll `future` at most `polls` times, a millisecond apart, then drop it.
/// Whether it finished.
pub(super) async fn poll_times<F: Future>(future: F, polls: usize) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    for _ in 0..polls {
        if let Poll::Ready(out) = futures::poll!(future.as_mut()) {
            return Some(out);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    None
}

/// Answer every request with its own path, in two chunks or with a length,
/// the head and each part of the body apart, and a little slowly, so that
/// there is a point to drop at between any two of them.
async fn echo<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, chunked: bool) {
    let pause = || tokio::time::sleep(Duration::from_millis(2));
    while let Some(r) = request(&mut s).await {
        let path = r.split(' ').nth(1).unwrap_or_default().to_owned();
        let (a, b) = path.split_at(path.len() / 2);
        let parts = if chunked {
            [
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_owned(),
                format!("{:x}\r\n{a}\r\n", a.len()),
                format!("{:x}\r\n{b}\r\n0\r\n\r\n", b.len()),
            ]
        } else {
            [
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", path.len()),
                a.to_owned(),
                b.to_owned(),
            ]
        };
        for part in parts {
            pause().await;
            if s.write_all(part.as_bytes()).await.is_err() || s.flush().await.is_err() {
                return;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Shape {
    pub(super) name: &'static str,
    /// The URL's scheme and authority.
    pub(super) origin: &'static str,
    pub(super) upload: bool,
    pub(super) chunked_response: bool,
    /// The request goes out on a connection kept from an earlier one.
    pub(super) warm: bool,
}

/// Run `exchange` of `shape` against fresh clients, dropping it after 0, 1,
/// 2, ... polls until it finishes within them: each await point is one. After
/// each drop the only permit is free again, the next request gets its own
/// response, and no stream outlives the client. `cfg` and `world` make one
/// case.
pub(super) async fn dropped_everywhere(
    shape: Shape,
    cfg: impl Fn() -> HttpConfig,
    world: impl Fn() -> Arc<World>,
) -> usize {
    for polls in 0..1000 {
        let world = world();
        let c = over(
            HttpConfig {
                initial_connections_per_host: 1,
                max_connections_per_host: 1,
                ..cfg()
            },
            &world,
        );
        let origin = shape.origin;
        if shape.warm {
            fetch(&c, format!("{origin}/warm"), false).await.unwrap();
        }
        let url = format!("{origin}/cancelled-{polls}");
        let out = poll_times(fetch(&c, url.clone(), shape.upload), polls).await;
        let done = match out {
            Some(out) => {
                let got = out.unwrap_or_else(|e| panic!("{}: {e}", shape.name));
                assert!(got.ends_with(format!("/cancelled-{polls}").as_bytes()));
                true
            }
            None => false,
        };
        let next = format!("/next-{polls}");
        let got = tokio::time::timeout(
            Duration::from_secs(5),
            fetch(&c, format!("{origin}{next}"), false),
        )
        .await
        .expect("the permit was released")
        .unwrap_or_else(|e| panic!("{}: after {polls} polls: {e}", shape.name));
        assert!(
            got.ends_with(next.as_bytes()),
            "{}: after {polls} polls: {got:?}",
            shape.name
        );
        // A forward proxy's echo is the whole URL: nothing of another one.
        assert!(!got.windows(9).any(|w| w == b"cancelled"), "{}", shape.name);
        drop(c);
        // An HTTP/2 connection is closed by its task, which has to run.
        if shape.name == "h2" {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            world.live.load(Ordering::SeqCst),
            0,
            "{}: after {polls} polls a stream is left",
            shape.name
        );
        if done {
            return polls;
        }
    }
    panic!("{} never finished", shape.name);
}

/// A request and its whole body, the body read piece by piece.
async fn fetch(c: &HttpClient, url: String, upload: bool) -> Result<Vec<u8>> {
    let request = if upload {
        let pieces = futures::stream::unfold(0, |i| async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            (i < 3).then(|| (Ok(Bytes::from_static(b"piece")), i + 1))
        });
        Request::put(&url)?.body(RequestBody::stream(pieces, None))
    } else {
        Request::get(&url)?
    };
    let mut response = c.send(request).await?;
    let mut got = Vec::new();
    while let Some(piece) = response.chunk().await? {
        got.extend_from_slice(&piece);
    }
    Ok(got)
}

/// A forward proxy or an origin: with `redirect`, a path that is not yet
/// under `/to` is first redirected there.
async fn echo_redirecting<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, chunked: bool) {
    while let Some(r) = request(&mut s).await {
        let path = r.split(' ').nth(1).unwrap_or_default();
        if path.starts_with("/to") {
            let reply = ok(path);
            tokio::time::sleep(Duration::from_millis(2)).await;
            if s.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
            echo(s, chunked).await;
            return;
        }
        let reply = super::tests_redirect::found(302, &format!("/to{path}"));
        for part in [reply.get(..20), reply.get(20..)] {
            tokio::time::sleep(Duration::from_millis(2)).await;
            let part = part.unwrap_or_default().as_bytes();
            if s.write_all(part).await.is_err() {
                return;
            }
        }
    }
}

// plan: F6
// spec: none
// Plan 7.5 with a redirect to follow and with a proxy: a drop between the
// hops, or anywhere in the `CONNECT`, leaves as little behind.
#[tokio::test(start_paused = true)]
async fn a_redirected_or_proxied_request_dropped_anywhere_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let get = Shape {
        name: "redirected",
        origin: "http://127.0.0.1:1",
        upload: false,
        chunked_response: false,
        warm: false,
    };
    dropped_everywhere(get, config, || {
        world(16, |_, _, s| echo_redirecting(s, false))
    })
    .await;

    let proxied = |cfg: HttpConfig| HttpConfig {
        proxy: ProxyConfig::Url {
            url: "http://10.0.0.9:3128".into(),
            auth: None,
        },
        ..cfg
    };
    let forwarded = Shape {
        name: "forwarded",
        upload: true,
        ..get
    };
    dropped_everywhere(
        forwarded,
        || proxied(config()),
        || world(16, |_, _, s| echo(s, false)),
    )
    .await;

    let tunnel = Shape {
        name: "tunnel",
        origin: "https://localhost:1",
        ..get
    };
    let points = dropped_everywhere(
        tunnel,
        || proxied(trusting(&dir)),
        || {
            world(16, |_, _, mut s| async move {
                if request(&mut s).await.is_none() {
                    return;
                }
                for part in ["HTTP/1.1 200 Connection ", "established\r\n\r\n"] {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    if s.write_all(part.as_bytes()).await.is_err() {
                        return;
                    }
                }
                let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
                if let Ok(s) = acceptor.accept(s).await {
                    echo(s, false).await;
                }
            })
        },
    )
    .await;
    assert!(points > 10, "{points}");
}

// plan: F6
// spec: RFC9112:9.3:11
// Plan 7.5: a request or a response body dropped at any await point (the
// connect, the TLS handshake, the head on its way out, the content, the wait
// for the head, each part of the body) releases the permit and leaves no
// connection in an unknown state.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_at_every_await_point_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let get = Shape {
        name: "get",
        origin: "http://127.0.0.1:1",
        upload: false,
        chunked_response: false,
        warm: false,
    };
    let shapes = [
        get,
        Shape {
            name: "chunked both ways",
            upload: true,
            chunked_response: true,
            ..get
        },
        Shape {
            name: "upload on a kept connection",
            upload: true,
            warm: true,
            ..get
        },
        Shape {
            name: "tls",
            origin: "https://localhost:1",
            chunked_response: true,
            ..get
        },
    ];
    for shape in shapes {
        let chunked = shape.chunked_response;
        let tls = shape.origin.starts_with("https");
        let points = dropped_everywhere(
            shape,
            || if tls { trusting(&dir) } else { config() },
            || {
                world(16, move |_, _, s| async move {
                    if tls {
                        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
                        if let Ok(s) = acceptor.accept(s).await {
                            echo(s, chunked).await;
                        }
                    } else {
                        echo(s, chunked).await;
                    }
                })
            },
        )
        .await;
        // A stream of 16 octets: many points in every shape.
        assert!(points > 10, "{}: {points}", shape.name);
    }
}

// plan: F6
// spec: none
// Plan 7.5: the wait for a permit is a point to drop at too: nothing is
// taken from the request's body, and the permit is not lost.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_while_it_waits_for_a_permit_takes_nothing() {
    let w = world(4096, |_, _, s| echo(s, false));
    let c = over(
        HttpConfig {
            initial_connections_per_host: 1,
            max_connections_per_host: 1,
            ..config()
        },
        &w,
    );
    let holder = c.send(Request::get(URL).unwrap()).await.unwrap();
    let pieces = futures::stream::iter([Ok(Bytes::from_static(b"once"))]);
    let body = RequestBody::stream(pieces, None);
    let waiting = c.send(Request::put(URL).unwrap().body(body.clone()));
    assert!(poll_times(waiting, 20).await.is_none());
    assert_eq!(w.dialed.load(Ordering::SeqCst), 1);
    drop(holder);
    c.send(Request::put(URL).unwrap().body(body))
        .await
        .expect("the stream was not taken")
        .bytes()
        .await
        .unwrap();
}

// --- C13 ------------------------------------------------------------------

// plan: C13
// spec: none
// Plan C13 (RFC 9110, 15.5.22 and 7.8): 426 and an `Upgrade` field are a
// status and a field like any other: nothing is upgraded, the caller sees
// the 426, and the connection serves the next request.
#[tokio::test(start_paused = true)]
async fn a_426_with_an_upgrade_field_is_an_ordinary_response() {
    let world = world(4096, |_, _, mut s| async move {
        while request(&mut s).await.is_some() {
            let reply = "HTTP/1.1 426 Upgrade Required\r\nUpgrade: h2c, TLS/1.3\r\n\
                         Connection: Upgrade\r\nContent-Length: 2\r\n\r\nno";
            if s.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    });
    let c = over(config(), &world);
    for _ in 0..2 {
        let e = c.send(Request::get(URL).unwrap()).await.unwrap_err();
        assert_eq!(e.http_status(), Some(426), "{e}");
        assert!(!e.is_retryable(), "{e}");
    }
    assert_eq!(world.dialed.load(Ordering::SeqCst), 1, "reused");
}

// --- F7: the twins of tests/faults.rs -----------------------------------
//
// The silent server, the head and the body that stall, the slow uploads and
// producers and the server that stops reading are in `tests_h1`.

const LEN: usize = 64 << 10;

/// A server whose first `truncate` connections announce [`LEN`] octets (206
/// for a range) and close after half of them.
fn truncating(truncate: usize) -> Arc<World> {
    world(LEN * 2, move |n, _, mut s| async move {
        while let Some(r) = request(&mut s).await {
            let status = if r.contains("range: bytes=0-") {
                format!(
                    "206 Partial Content\r\nContent-Range: bytes 0-{}/{LEN}",
                    LEN - 1
                )
            } else {
                "200 OK".to_owned()
            };
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {LEN}\r\n\r\n");
            let body = vec![5u8; if n < truncate { LEN / 2 } else { LEN }];
            if s.write_all(head.as_bytes()).await.is_err() || s.write_all(&body).await.is_err() {
                return;
            }
            if n < truncate {
                return;
            }
        }
    })
}

// plan: F7
// spec: none
// Twin of `truncated_bodies_are_transient_and_retried`: whole and ranged.
#[tokio::test(start_paused = true)]
async fn twin_truncated_bodies_are_retried() {
    let w = truncating(2);
    let c = over(
        HttpConfig {
            max_retries: 4,
            ..idle_config()
        },
        &w,
    );
    let start = Instant::now();
    let got = c
        .send_with(
            Request::get(URL).unwrap(),
            |r| async move { r.bytes().await },
        )
        .await
        .unwrap();
    assert_eq!(got.len(), LEN);
    assert_eq!(w.dialed.load(Ordering::SeqCst), 3);
    assert_eq!(c.stats().snapshot().retries, 2);

    let w = truncating(1);
    let c = over(
        HttpConfig {
            max_retries: 4,
            ..idle_config()
        },
        &w,
    );
    let range = ByteRange::From(0);
    let got = c
        .send_with(Request::get(URL).unwrap().range(range), |r| async move {
            r.range_bytes(range).await
        })
        .await
        .unwrap();
    assert_eq!(got.data.len(), LEN);
    assert_eq!(w.dialed.load(Ordering::SeqCst), 2);
    // Only the back-off: no timeout was involved.
    assert!(since(start) < IDLE, "{:?}", since(start));
}

// plan: F7
// spec: none
// Twin of `truncated_body_error_is_a_connection_failure`.
#[tokio::test(start_paused = true)]
async fn twin_a_truncated_body_is_a_connection_failure() {
    let c = over(idle_config(), &truncating(usize::MAX));
    let start = Instant::now();
    let e = c
        .send(Request::get(URL).unwrap())
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(e.is_retryable(), "{e}");
    assert_eq!(e.path(), Some(URL));
    let c = over(
        HttpConfig {
            max_retries: 4,
            ..idle_config()
        },
        &truncating(usize::MAX),
    );
    let e = c
        .send_with(
            Request::post(URL).unwrap(),
            |r| async move { r.bytes().await },
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(c.stats().snapshot().retries, 0);
    assert!(since(start) < IDLE, "no waiting");
}

/// The head of a request, leaving its content unread.
async fn head_of(s: &mut DuplexStream) -> Option<String> {
    let mut head = Vec::new();
    let mut octet = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut octet).await.ok()?;
        head.push(octet[0]);
    }
    String::from_utf8(head).ok()
}

// plan: F7
// spec: none
// Twins of the large and of the 16 MiB uploads to slow readers: in memory,
// with and without redirects, the upload takes many read timeouts, is not
// cut off, and ends when the reader has taken it.
#[tokio::test(start_paused = true)]
async fn twin_large_uploads_to_slow_readers_are_not_cut_off() {
    const PIECE: usize = 64 << 10;
    for (len, max_redirects) in [(16 << 20, None), (16 << 20, Some(10)), (40 << 20, Some(10))] {
        let w = world(PIECE, move |_, _, mut s| async move {
            head_of(&mut s).await;
            super::tests_h1::drain(&mut s, len, PIECE, IDLE / 100).await;
            let _ = s.write_all(ok("ok").as_bytes()).await;
            std::future::pending::<()>().await;
        });
        let c = over(
            HttpConfig {
                max_redirects,
                ..idle_config()
            },
            &w,
        );
        let start = Instant::now();
        let req = Request::put(URL).unwrap().body(Bytes::from(vec![3u8; len]));
        c.send(req).await.unwrap().bytes().await.unwrap();
        let reads = u32::try_from(len / PIECE).unwrap();
        let took = since(start);
        assert!(took >= IDLE / 100 * reads, "{took:?}");
        assert!(took < IDLE / 100 * (reads + 3), "{took:?}");
        let s = c.stats().snapshot();
        assert_eq!((s.errors, s.retries, s.bytes_written), (0, 0, len as u64));
    }
}

// plan: F7
// spec: none
// Twins of the server that stops reading (two attempts, each cut off one
// read timeout after the last octet it took) and of the body without
// redirects that gets no allowance for its size.
#[tokio::test(start_paused = true)]
async fn twin_a_server_that_stops_reading_is_tried_and_counted() {
    for (len, without_redirects, max_redirects) in
        [(16 << 20, false, None), (8 << 20, true, Some(10))]
    {
        // `without_redirects`: the server reads all and never answers.
        let w = world(64 << 10, move |_, _, mut s| async move {
            head_of(&mut s).await;
            let mut buf = vec![0; 64 << 10];
            while without_redirects && s.read(&mut buf).await.unwrap_or(0) > 0 {}
            std::future::pending::<()>().await;
        });
        let c = over(
            HttpConfig {
                max_retries: 1,
                max_redirects,
                ..idle_config()
            },
            &w,
        );
        let mut body = RequestBody::from(vec![1u8; len]);
        if without_redirects {
            body = body.without_redirects();
        }
        let start = Instant::now();
        let e = c
            .send(Request::put(URL).unwrap().body(body))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
        let took = since(start);
        assert!(
            took >= IDLE * 2 && took < IDLE * 2 + Duration::from_millis(10),
            "{took:?}"
        );
        let s = c.stats().snapshot();
        assert_eq!((s.errors, s.retries), (2, 1), "{s:?}");
    }
}

// plan: F7
// spec: none
// Twin of "no answer after a completely sent upload body".
#[tokio::test(start_paused = true)]
async fn twin_no_answer_after_a_sent_upload_is_a_timeout() {
    let w = world(1 << 20, |_, _, mut s| async move {
        request(&mut s).await;
        std::future::pending::<()>().await;
    });
    let c = over(idle_config(), &w);
    let start = Instant::now();
    let req = Request::put(URL)
        .unwrap()
        .body(Bytes::from(vec![1u8; 100_000]));
    let e = c.send(req).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    let took = since(start);
    assert!(
        took >= IDLE && took < IDLE + Duration::from_millis(3),
        "{took:?}"
    );
}

// plan: F7
// spec: none
// Twin of `requests_on_a_connection_the_server_closed_are_retried`: the
// server reads the second request of each connection and closes.
#[tokio::test(start_paused = true)]
async fn twin_requests_on_a_closed_connection_are_retried() {
    let w = world(4096, |_, _, mut s| async move {
        if request(&mut s).await.is_some() {
            let _ = s.write_all(ok("ok").as_bytes()).await;
            request(&mut s).await;
        }
    });
    let c = over(
        HttpConfig {
            max_retries: 4,
            ..idle_config()
        },
        &w,
    );
    let start = Instant::now();
    for _ in 0..4 {
        let got = c
            .send_with(
                Request::get(URL).unwrap(),
                |r| async move { r.bytes().await },
            )
            .await
            .unwrap();
        assert_eq!(got, "ok");
    }
    assert_eq!(w.dialed.load(Ordering::SeqCst), 4);
    assert_eq!(c.stats().snapshot().retries, 3);
    let e = c
        .send_with(
            Request::post(URL).unwrap(),
            |r| async move { r.bytes().await },
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(c.stats().snapshot().retries, 3);
    assert!(since(start) < IDLE, "{:?}", since(start));
}

// plan: F7
// spec: none
// Twin of the producer a little faster than the link: what is still buffered
// when the last piece is handed over takes longer than the read timeout to
// drain, and the upload is not cut off.
#[tokio::test(start_paused = true)]
async fn twin_a_producer_slightly_faster_than_the_link_is_not_cut_off() {
    const PIECE: usize = 64 << 10;
    const TOTAL: usize = 6 << 20;
    let w = world(TOTAL, |_, _, mut s| async move {
        head_of(&mut s).await;
        super::tests_h1::drain(&mut s, TOTAL, PIECE, Duration::from_millis(30)).await;
        let _ = s.write_all(ok("ok").as_bytes()).await;
        std::future::pending::<()>().await;
    });
    let c = over(
        HttpConfig {
            read_timeout: Some(Duration::from_secs(1)),
            ..config()
        },
        &w,
    );
    let pieces = futures::stream::unfold(0, |i| async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        (i < 6).then(|| (Ok(Bytes::from(vec![3u8; 1 << 20])), i + 1))
    });
    let body = RequestBody::stream(pieces, Some(TOTAL as u64));
    let start = Instant::now();
    let req = Request::put(URL).unwrap().body(body);
    c.send(req).await.unwrap().bytes().await.unwrap();
    // 96 reads of 30 ms; the last piece was handed over after 1.2 s.
    let took = since(start);
    assert!(
        took > Duration::from_millis(2800) && took < Duration::from_millis(3300),
        "{took:?}"
    );
}
