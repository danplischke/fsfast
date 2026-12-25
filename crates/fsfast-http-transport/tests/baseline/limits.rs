//! A7: what today's client accepts from a server at most.
//!
//! Each limit from both sides, the largest accepted input and the smallest
//! refused one, found by a run on 2026-12-22.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use fsfast_core::ErrorKind;
use fsfast_http_transport::{HttpClient, HttpConfig};
use parking_lot::Mutex;

use crate::h2;
use crate::peer::{answer, client, config, get, outcome, serve};

const OK: &str = r#"200 HTTP/1.1 "ok""#;
const EMPTY_H2: &str = r#"200 HTTP/2.0 """#;
/// The response head was not acceptable.
const HEAD_REFUSED: &str = "ConnectionFailed, retryable: connection error";
/// The head was, something in the body was not.
const BODY_REFUSED: &str =
    "ConnectionFailed, retryable: connection lost while reading the response body";

/// The outcome of one GET answered with `octets`.
async fn http1(octets: Vec<u8>) -> String {
    let addr = answer(octets).await;
    outcome(&get(&client(config()), &format!("http://{addr}/x")).await)
}

/// A response with body `ok` whose last chunk is followed by `trailers`.
fn chunked(trailers: &[u8]) -> Vec<u8> {
    let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n";
    [head, trailers, b"\r\n"].concat()
}

/// `n` lines `X-1: v`, `X-2: v` and so on.
fn fields(n: usize) -> String {
    (1..=n).map(|i| format!("X-{i}: v\r\n")).collect()
}

/// One field line of `n` octets, its CRLF included.
fn long_field(n: usize) -> Vec<u8> {
    let mut line = b"X: ".to_vec();
    line.resize(n - 2, b'v');
    line.extend_from_slice(b"\r\n");
    line
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7.
// plan: A7
#[tokio::test]
async fn an_http1_head_has_at_most_100_fields() {
    let head = |n: usize| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n{}\r\nok",
            fields(n - 1)
        )
        .into_bytes()
    };
    assert_eq!(http1(head(100)).await, OK);
    assert_eq!(http1(head(101)).await, HEAD_REFUSED);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7. hyper looks
// at its limit of 417,792 octets (408 KiB) only between two reads, and a read
// fills whatever room the buffer has. So a head within the limit is always
// taken, one of several times the limit never, and what lies between depends
// on how the octets arrive: the 420 KiB that the plan expected to be refused
// were accepted on the recording host, and so were 440 KiB; 800 KiB were not.
// plan: A7
#[tokio::test]
async fn an_http1_head_of_408_kib_is_accepted_and_one_far_beyond_is_not() {
    const LIMIT: usize = 417_792;
    let head = |n: usize| {
        let start = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n";
        let line = long_field(n - start.len() - 2);
        [&start[..], &line, b"\r\n", b"ok"].concat()
    };
    assert_eq!(http1(head(400 << 10)).await, OK);
    assert_eq!(http1(head(LIMIT)).await, OK);
    assert_eq!(http1(head(4 * LIMIT)).await, HEAD_REFUSED);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7: chunk
// extensions up to 16 KiB, counted from the ";" on; trailers up to 16 KiB
// less one octet, the empty line at the end included, and at most 100.
// plan: A7
#[tokio::test]
async fn chunk_extensions_and_trailers_are_limited() {
    let extension = |n: usize| {
        let mut r = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;".to_vec();
        r.resize(r.len() + n - 1, b'e');
        r.extend_from_slice(b"\r\nok\r\n0\r\n\r\n");
        r
    };
    assert_eq!(http1(extension(16_384)).await, OK);
    assert_eq!(http1(extension(16_385)).await, BODY_REFUSED);

    assert_eq!(http1(chunked(&long_field(16_381))).await, OK);
    assert_eq!(http1(chunked(&long_field(16_382))).await, BODY_REFUSED);

    assert_eq!(http1(chunked(fields(100).as_bytes())).await, OK);
    assert_eq!(http1(chunked(fields(101).as_bytes())).await, BODY_REFUSED);
}

fn h2c() -> HttpClient {
    client(HttpConfig {
        http2_prior_knowledge: true,
        ..config()
    })
}

/// What became of two GETs in a row, the first answered with a script.
#[derive(Debug, PartialEq, Eq)]
struct Scripted {
    first: String,
    /// Answered with a plain 200, if it came on the same connection.
    second: String,
    connections: usize,
    /// The connection's GOAWAY, if the client sent one.
    goaway: Option<u32>,
}

impl Scripted {
    /// The script was accepted.
    fn accepted(first: &str) -> Self {
        Scripted {
            first: first.to_owned(),
            second: EMPTY_H2.to_owned(),
            connections: 1,
            goaway: None,
        }
    }

    /// The script failed its request and the connection went on.
    fn request_refused(first: &str) -> Self {
        Self::accepted(first)
    }

    /// The script ended the connection with ENHANCE_YOUR_CALM.
    fn connection_refused(first: &str) -> Self {
        Scripted {
            first: first.to_owned(),
            second: EMPTY_H2.to_owned(),
            connections: 2,
            goaway: Some(0xb),
        }
    }
}

/// Answer the first request of all with `script`, as frames of stream 1.
async fn http2(script: Vec<u8>) -> Scripted {
    let goaway = Arc::new(Mutex::new(None));
    let (g, script) = (goaway.clone(), Arc::new(script));
    let (addr, accepted) = serve(move |n, sock| {
        let (g, script) = (g.clone(), script.clone());
        async move {
            let mut c = h2::Conn::accept(sock, &[]).await.unwrap();
            while let Some(f) = c.event().await {
                match f.kind {
                    h2::HEADERS if n == 0 && f.stream == 1 => {
                        let _ = c.send(&script).await;
                    }
                    h2::HEADERS => {
                        let _ = c.ok(f.stream).await;
                    }
                    h2::GOAWAY if n == 0 => *g.lock() = Some(f.error_code()),
                    _ => {}
                }
            }
        }
    })
    .await;
    let c = h2c();
    let url = format!("http://{addr}/x");
    let first = outcome(&get(&c, &url).await);
    let second = outcome(&get(&c, &url).await);
    let connections = accepted.load(Ordering::SeqCst);
    if connections > 1 {
        crate::peer::eventually(|| goaway.lock().is_some()).await;
    }
    let goaway = *goaway.lock();
    Scripted {
        first,
        second,
        connections,
        goaway,
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7. Sizes as in
// RFC 9113, 6.5.2 (name, value and 32 for each field): h2 refuses a list that
// reaches its limit of 16,384, so 16,383 is the largest. Only the request
// fails.
// plan: A7
#[tokio::test]
async fn an_http2_header_list_is_limited_to_less_than_16_kib() {
    let response = |size: usize| {
        // `:status: 200` counts 42, `x` 33 and its value.
        let mut block = h2::STATUS_200.to_vec();
        block.extend_from_slice(&h2::literal("x", &vec![b'v'; size - 42 - 33]));
        // As many frames as a frame size of 16,384 asks for.
        let (first, rest) = block.split_at(block.len().min(16_384));
        if rest.is_empty() {
            h2::frame(h2::HEADERS, h2::END_STREAM | h2::END_HEADERS, 1, first)
        } else {
            let mut out = h2::frame(h2::HEADERS, h2::END_STREAM, 1, first);
            out.extend(h2::frame(h2::CONTINUATION, h2::END_HEADERS, 1, rest));
            out
        }
    };
    assert_eq!(http2(response(16_383)).await, Scripted::accepted(EMPTY_H2));
    for size in [16_384, 17 << 10] {
        assert_eq!(
            http2(response(size)).await,
            Scripted::request_refused(HEAD_REFUSED),
            "{size}"
        );
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7 (line 13 of
// decision O16): a field block may take six CONTINUATION frames, the last
// one included; the seventh ends the connection.
// plan: A7
#[tokio::test]
async fn a_field_block_has_at_most_six_continuation_frames() {
    let response = |continuations: usize| {
        let mut out = h2::frame(h2::HEADERS, h2::END_STREAM, 1, h2::STATUS_200);
        for i in 1..=continuations {
            let last = if i == continuations {
                h2::END_HEADERS
            } else {
                0
            };
            out.extend(h2::frame(h2::CONTINUATION, last, 1, &[]));
        }
        out
    };
    assert_eq!(http2(response(6)).await, Scripted::accepted(EMPTY_H2));
    assert_eq!(
        http2(response(7)).await,
        Scripted::connection_refused(HEAD_REFUSED)
    );
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7.
// plan: A7
#[tokio::test]
async fn a_connection_takes_100_empty_data_frames() {
    let response = |empty: usize| {
        let mut out = h2::frame(h2::HEADERS, h2::END_HEADERS, 1, h2::STATUS_200);
        for _ in 0..empty {
            out.extend(h2::frame(h2::DATA, 0, 1, &[]));
        }
        out.extend(h2::frame(h2::DATA, h2::END_STREAM, 1, b"ok"));
        out
    };
    assert_eq!(
        http2(response(100)).await,
        Scripted::accepted(r#"200 HTTP/2.0 "ok""#)
    );
    assert_eq!(
        http2(response(101)).await,
        Scripted::connection_refused(BODY_REFUSED)
    );
}

/// A server that answers every request on its first connection with a
/// response without `:status`, and the frames it got back.
async fn malformed(
    flags: u8,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::sync::mpsc::UnboundedReceiver<h2::Frame>,
) {
    let (seen, frames) = tokio::sync::mpsc::unbounded_channel();
    let (addr, accepted) = serve(move |n, sock| {
        let seen = seen.clone();
        async move {
            let mut c = h2::Conn::accept(sock, &[]).await.unwrap();
            while let Some(f) = c.event().await {
                if f.kind != h2::HEADERS {
                    let _ = seen.send(f);
                } else if n == 0 {
                    let block = h2::literal("x", b"v");
                    let flags = h2::END_HEADERS | flags;
                    let _ = c
                        .send(&h2::frame(h2::HEADERS, flags, f.stream, &block))
                        .await;
                } else {
                    let _ = c.ok(f.stream).await;
                }
            }
        }
    })
    .await;
    (format!("http://{addr}/x"), accepted, frames)
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7.
// plan: A7
#[tokio::test]
async fn a_connection_ends_with_the_1025th_stream_the_client_has_to_reset() {
    let (url, accepted, mut frames) = malformed(0).await;
    let c = h2c();
    for i in 1..=1024 {
        assert_eq!(outcome(&get(&c, &url).await), HEAD_REFUSED, "{i}");
        let f = frames.recv().await.unwrap();
        // PROTOCOL_ERROR
        assert_eq!((f.kind, f.error_code()), (h2::RST_STREAM, 1), "{i}");
    }
    assert_eq!(outcome(&get(&c, &url).await), HEAD_REFUSED);
    let f = frames.recv().await.unwrap();
    // ENHANCE_YOUR_CALM
    assert_eq!((f.kind, f.error_code()), (h2::GOAWAY, 0xb));
    assert_eq!(accepted.load(Ordering::SeqCst), 1);

    assert_eq!(outcome(&get(&c, &url).await), EMPTY_H2);
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7. The same
// with responses that end their stream: nothing is left to reset, they count
// all the same, and the 1,025th request does not learn that its connection
// is gone. It waits for the read timeout.
// plan: A7
#[tokio::test]
async fn the_1025th_malformed_response_that_ends_its_stream_leaves_its_request_waiting() {
    let (url, accepted, mut frames) = malformed(h2::END_STREAM).await;
    let c = h2c();
    for i in 1..=1024 {
        assert_eq!(outcome(&get(&c, &url).await), HEAD_REFUSED, "{i}");
    }
    let (last, u) = (c.clone(), url.clone());
    let last = tokio::spawn(async move { get(&last, &u).await });
    let f = frames.recv().await.unwrap();
    assert_eq!((f.kind, f.error_code()), (h2::GOAWAY, 0xb));
    // The client has dealt with the response; only timers are left.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let e = last.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout, "{e}");
    assert!(started.elapsed() > Duration::from_secs(100), "{e}");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7: late
// WINDOW_UPDATE frames are legitimate (RFC 9113, 5.1) and have no limit.
// plan: A7
#[tokio::test]
async fn ten_thousand_window_updates_on_a_closed_stream_are_ignored() {
    let mut script = h2::frame(
        h2::HEADERS,
        h2::END_STREAM | h2::END_HEADERS,
        1,
        h2::STATUS_200,
    );
    for _ in 0..10_000 {
        script.extend(h2::frame(h2::WINDOW_UPDATE, 0, 1, &1u32.to_be_bytes()));
    }
    // The second request is answered after them, on the same connection.
    assert_eq!(http2(script).await, Scripted::accepted(EMPTY_H2));
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A7: how many
// streams are opened before the server's SETTINGS say how many may be.
// plan: A7
#[tokio::test]
async fn a_hundred_streams_are_opened_before_the_servers_settings() {
    let (opened, mut counts) = tokio::sync::mpsc::unbounded_channel();
    let (addr, _) = serve(move |_, mut sock| {
        let opened = opened.clone();
        async move {
            tokio::io::AsyncReadExt::read_exact(&mut sock, &mut [0; 24])
                .await
                .unwrap();
            let mut c = h2::Conn { io: sock };
            let mut streams = 0;
            while let Some(f) = c.frame().await {
                match f.kind {
                    h2::HEADERS => {
                        streams += 1;
                        if streams == 100 {
                            // Its answer comes after everything the client
                            // sent before it.
                            c.send(&h2::frame(h2::PING, 0, 0, &[7; 8])).await.unwrap();
                        }
                        if streams == 150 {
                            opened.send(streams).unwrap();
                        }
                    }
                    h2::PING if f.flags & h2::ACK != 0 => {
                        opened.send(streams).unwrap();
                        c.send(&h2::frame(h2::SETTINGS, 0, 0, &[])).await.unwrap();
                    }
                    _ => {}
                }
            }
        }
    })
    .await;
    let c = client(HttpConfig {
        http2_prior_knowledge: true,
        initial_connections_per_host: 150,
        max_connections_per_host: 150,
        ..config()
    });
    for _ in 0..150 {
        let (c, url) = (c.clone(), format!("http://{addr}/x"));
        tokio::spawn(async move { get(&c, &url).await });
    }
    // Bounded, so that a client which opens none fails rather than hangs.
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(60), counts.recv())
            .await
            .expect("no streams")
    };
    assert_eq!(next().await, Some(100), "before the SETTINGS");
    assert_eq!(next().await, Some(150), "after them");
}
