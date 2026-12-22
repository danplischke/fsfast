//! A5: what today's client does in the cases nobody pinned, and the lines of
//! the plan's decision O16 that a scripted response can show.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use bytes::Bytes;
use fsfast_core::ErrorKind;
use fsfast_http_transport::{HttpClient, HttpConfig, Request, RequestBody};
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

use crate::h2;
use crate::peer::{
    Hello, Hellos, Io, accept_tls, answer, chain, client, config, describe, drain, exchange, get,
    outcome, proxied, read_request, reply_and_close, serve, tls_config, trusting,
};

/// Whether the connection of a response carried the next request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The next request used the same connection.
    Reuses,
    /// The next request opened another one.
    Opens,
    /// The server closed after the response, so there is nothing to see.
    Closed,
}
use Next::{Closed, Opens, Reuses};

/// GET a scripted response, then GET again.
async fn interpret(response: &str, close: bool) -> (String, Next) {
    let response = Arc::new(response.as_bytes().to_vec());
    let (addr, accepted) = serve(move |n, mut s| {
        let response = response.clone();
        async move {
            if read_request(&mut s).await.is_none() {
                return;
            }
            if n == 0 && close {
                return reply_and_close(s, &response).await;
            }
            let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
            let _ = s.write_all(if n == 0 { &response } else { plain }).await;
            while read_request(&mut s).await.is_some() {
                let _ = s.write_all(plain).await;
            }
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    let first = outcome(&get(&c, &url).await);
    let second = outcome(&get(&c, &url).await);
    assert_eq!(second, r#"200 HTTP/1.1 """#, "after {first}");
    let next = match accepted.load(Ordering::SeqCst) {
        _ if close => Closed,
        1 => Reuses,
        _ => Opens,
    };
    (first, next)
}

/// Every row that does not give what it says, together.
async fn check(rows: &[(&str, &str, &str, Next)]) {
    let mut wrong = Vec::new();
    for (name, response, want, next) in rows {
        let got = interpret(response, *next == Closed).await;
        if (got.0.as_str(), got.1) != (*want, *next) {
            wrong.push(format!("{name}: {got:?}, recorded {:?}", (want, next)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const OK: &str = r#"200 HTTP/1.1 "ok""#;
const REFUSED: &str = "ConnectionFailed, retryable: connection error";

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5. Read to the
// close (6), and de-chunked without decoding (7): the caller gets the coded
// octets in both cases. The numbers are the lines of decision O16.
// plan: A5
#[tokio::test]
async fn transfer_codings_other_than_chunked_are_passed_through() {
    check(&[
        (
            "(6) gzip",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\noctets",
            r#"200 HTTP/1.1 "octets""#,
            Closed,
        ),
        (
            "(6) gzip, with a Content-Length that is ignored",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nContent-Length: 2\r\n\r\noctets",
            r#"200 HTTP/1.1 "octets""#,
            Closed,
        ),
        (
            "(6) chunked, gzip",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, gzip\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            r#"200 HTTP/1.1 "2\r\nok\r\n0\r\n\r\n""#,
            Closed,
        ),
        (
            "(7) gzip, chunked",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            OK,
            Reuses,
        ),
    ])
    .await;
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5.
// plan: A5
#[tokio::test]
async fn head_lines_may_end_in_a_bare_lf() {
    check(&[
        (
            "all",
            "HTTP/1.1 200 OK\nContent-Length: 2\n\nok",
            OK,
            Reuses,
        ),
        (
            "one",
            "HTTP/1.1 200 OK\r\nX: y\nContent-Length: 2\r\n\r\nok",
            OK,
            Reuses,
        ),
    ])
    .await;
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: the lines
// of decision O16 that the owner decided to refuse are refused today, except
// that (3) a list of equal lengths is taken as one, and that (4) octets
// after a response do not spoil it: they are dropped with the connection.
// plan: A5
#[tokio::test]
async fn the_shapes_of_response_smuggling() {
    let r = |head: &str, body: &str| format!("HTTP/1.1 200 OK\r\n{head}\r\n\r\n{body}");
    check(&[
        ("(1) space", &r("Content-Length : 2", "ok"), REFUSED, Opens),
        (
            "(1) tab",
            &r("X\t: y\r\nContent-Length: 2", "ok"),
            REFUSED,
            Opens,
        ),
        (
            "(2) CR",
            &r("X: a\rb\r\nContent-Length: 2", "ok"),
            REFUSED,
            Opens,
        ),
        ("(3) +2", &r("Content-Length: +2", "ok"), REFUSED, Opens),
        ("(3) 2x", &r("Content-Length: 2x", "ok"), REFUSED, Opens),
        ("(3) empty", &r("Content-Length: ", "ok"), REFUSED, Opens),
        ("(3) 2, 3", &r("Content-Length: 2, 3", "ok"), REFUSED, Opens),
        (
            "(3) 2 and 3",
            &r("Content-Length: 2\r\nContent-Length: 3", "ok"),
            REFUSED,
            Opens,
        ),
        ("(3) 2, 2", &r("Content-Length: 2, 2", "ok"), OK, Reuses),
        (
            "(3) 2 and 2",
            &r("Content-Length: 2\r\nContent-Length: 2", "ok"),
            OK,
            Reuses,
        ),
        (
            "Transfer-Encoding wins over Content-Length",
            &r(
                "Transfer-Encoding: chunked\r\nContent-Length: 3",
                "2\r\nok\r\n0\r\n\r\n",
            ),
            OK,
            Reuses,
        ),
        (
            "(4) octets",
            &r("Content-Length: 2", "ok, and more"),
            OK,
            Opens,
        ),
        (
            "(4) a second response",
            &r(
                "Content-Length: 2",
                "okHTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nevil",
            ),
            OK,
            Opens,
        ),
    ])
    .await;
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5, line (5) of
// decision O16. A status above 599 is an ordinary error status.
// plan: A5
#[tokio::test]
async fn status_lines_that_are_not_http_1x_with_three_digits_are_refused() {
    let r = |line: &str| format!("{line} OK\r\nContent-Length: 2\r\n\r\nok");
    check(&[
        ("HTTP/1.2", &r("HTTP/1.2 200"), REFUSED, Opens),
        ("HTTP/2.0", &r("HTTP/2.0 200"), REFUSED, Opens),
        ("http/1.1", &r("http/1.1 200"), REFUSED, Opens),
        ("ICY", &r("ICY 200"), REFUSED, Opens),
        ("20", &r("HTTP/1.1 20"), REFUSED, Opens),
        ("2000", &r("HTTP/1.1 2000"), REFUSED, Opens),
        ("099", &r("HTTP/1.1 099"), REFUSED, Opens),
        ("600", &r("HTTP/1.1 600"), "Io, final: HTTP 600: ok", Reuses),
        ("999", &r("HTTP/1.1 999"), "Io, final: HTTP 999: ok", Reuses),
        (
            "HTTP/1.0",
            &r("HTTP/1.0 200"),
            r#"200 HTTP/1.0 "ok""#,
            Opens,
        ),
    ])
    .await;
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5, lines (10)
// and (11) of decision O16.
// plan: A5
#[tokio::test]
async fn a_101_is_returned_and_other_1xx_are_skipped_without_a_limit() {
    let final_response = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    let interim = |n| "HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\n".repeat(n) + final_response;
    check(&[
        (
            "(10) 101",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: x\r\n\r\nmore",
            r#"101 HTTP/1.1 """#,
            Opens,
        ),
        ("(11) 17", &interim(17), OK, Reuses),
        ("(11) 1000", &interim(1000), OK, Reuses),
    ])
    .await;
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5, line (9) of
// decision O16: already an error today.
// plan: A5
#[tokio::test]
async fn a_close_delimited_body_over_tls_needs_a_close_notify() {
    /// The outcome of `response` followed by the end of the connection.
    async fn ending(response: &'static str, close_notify: bool) -> String {
        let (addr, _) = serve(move |_, sock| async move {
            let mut tls = accept_tls(sock, tls_config(&[]), &Hellos::default())
                .await
                .unwrap();
            read_request(&mut tls).await.unwrap();
            if close_notify {
                return reply_and_close(tls, response.as_bytes()).await;
            }
            tls.write_all(response.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
            let (mut tcp, _) = tls.into_inner();
            tcp.shutdown().await.unwrap();
            drain(tcp).await;
        })
        .await;
        let url = format!("https://localhost:{}/x", addr.port());
        outcome(&get(&client(trusting()), &url).await)
    }
    let to_the_close = "HTTP/1.1 200 OK\r\n\r\nok";
    assert_eq!(ending(to_the_close, true).await, OK);
    assert_eq!(
        ending(to_the_close, false).await,
        "ConnectionFailed, retryable: connection lost while reading the response body"
    );
    let with_length = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    assert_eq!(ending(with_length, false).await, OK);
}

fn one_shot(body: &'static [u8]) -> RequestBody {
    RequestBody::stream(futures::stream::iter([Ok(Bytes::from_static(body))]), None)
}

/// A server that answers `HTTP/1.0 200` with `head`, and its requests, each
/// with the number of its connection.
async fn http10(head: &'static str) -> (String, Arc<Mutex<Vec<(usize, String)>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let (addr, _) = serve(move |n, mut s| {
        let l = l.clone();
        async move {
            while let Some(r) = read_request(&mut s).await {
                l.lock().push((n, String::from_utf8(r).unwrap()));
                let reply = format!("HTTP/1.0 200 OK\r\n{head}Content-Length: 2\r\n\r\nok");
                let _ = s.write_all(reply.as_bytes()).await;
            }
        }
    })
    .await;
    (format!("http://{addr}/x"), log)
}

// spec: none
// Owner's decision of 2026-12-22 (docs/phases/http-client-plan.md, O16 line
// (8)): an upload that would lose its body is refused. After a persistent
// HTTP/1.0 response hyper writes the next request on that connection as
// HTTP/1.0, which has no chunked coding, and drops a body of unknown length
// without an error. Nothing of the upload may reach the server: an empty
// PUT would replace an object.
// plan: A5
#[tokio::test]
async fn an_upload_of_unknown_length_after_a_kept_alive_http_1_0_response_is_refused() {
    let (url, log) = http10("Connection: keep-alive\r\n").await;
    let c = client(config());
    get(&c, &url).await.unwrap();
    let r = exchange(&c, Request::post(&url).unwrap().body(one_shot(b"abc"))).await;
    let e = r.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(!e.is_retryable(), "{e}");
    assert!(e.to_string().contains("HTTP/1.0"), "{e}");
    // The length known, the same upload is sent, on the same connection.
    let body = RequestBody::from(b"abc".to_vec());
    let r = exchange(&c, Request::post(&url).unwrap().body(body)).await;
    assert_eq!(outcome(&r), r#"200 HTTP/1.0 "ok""#);

    let log = log.lock();
    let seen: Vec<_> = log
        .iter()
        .map(|(n, r)| (*n, r.split(' ').next().unwrap_or_default()))
        .collect();
    assert_eq!(seen, [(0, "GET"), (0, "POST")], "{log:?}");
    assert!(log[1].1.ends_with("\r\n\r\nabc"), "{}", log[1].1);
}

// spec: none
// The same decision where the client cannot know beforehand: the HTTP/1.0
// response was a redirect that reqwest followed, so no caller saw it. The
// upload is sent without its body, and must not be reported as done.
// plan: A5
#[tokio::test]
async fn an_upload_whose_body_was_never_read_is_not_reported_as_done() {
    // The target is another server, which speaks HTTP/1.1: nothing the
    // caller sees tells about the first one.
    let (target, _) = serve(move |_, mut s| async move {
        while read_request(&mut s).await.is_some() {
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            let _ = s.write_all(reply.as_bytes()).await;
        }
    })
    .await;
    let redirect: &'static str =
        format!("Connection: keep-alive\r\nLocation: http://{target}/\r\n").leak();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let (addr, _) = serve(move |n, mut s| {
        let l = l.clone();
        async move {
            while let Some(r) = read_request(&mut s).await {
                let status = if r.starts_with(b"GET") {
                    "302 Found"
                } else {
                    "200 OK"
                };
                l.lock().push((n, String::from_utf8(r).unwrap()));
                let reply = format!("HTTP/1.0 {status}\r\n{redirect}Content-Length: 0\r\n\r\n");
                let _ = s.write_all(reply.as_bytes()).await;
            }
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    let r = get(&c, &url).await;
    assert_eq!(outcome(&r), r#"200 HTTP/1.1 "ok""#);
    let r = exchange(&c, Request::put(&url).unwrap().body(one_shot(b"abc"))).await;
    {
        // The premise: the same connection, and no octet of the body.
        let log = log.lock();
        assert_eq!((log.len(), log[1].0), (2, 0), "{log:?}");
        assert!(log[1].1.starts_with("PUT /x HTTP/1.0\r\n"), "{log:?}");
        assert!(log[1].1.ends_with("\r\n\r\n"), "{log:?}");
    }
    let e = r.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(!e.is_retryable(), "{e}");
    assert!(e.to_string().contains("without its content"), "{e}");
}

// spec: none
// The same decision, the upload itself redirected: reqwest follows the 303
// with a GET, and the last answer (HTTP/1.1, 200) says nothing about the
// body that was lost before it.
// plan: A5
#[tokio::test]
async fn a_redirected_upload_whose_body_was_never_read_is_not_reported_as_done() {
    let (target, _) = serve(move |_, mut s| async move {
        while read_request(&mut s).await.is_some() {
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            let _ = s.write_all(reply.as_bytes()).await;
        }
    })
    .await;
    let head: &'static str =
        format!("Connection: keep-alive\r\nLocation: http://{target}/\r\n").leak();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let (addr, _) = serve(move |n, mut s| {
        let l = l.clone();
        async move {
            while let Some(r) = read_request(&mut s).await {
                l.lock().push((n, String::from_utf8(r).unwrap()));
                let reply = format!("HTTP/1.0 303 See Other\r\n{head}Content-Length: 0\r\n\r\n");
                let _ = s.write_all(reply.as_bytes()).await;
            }
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    let r = exchange(&c, Request::put(&url).unwrap().body(one_shot(b"abc"))).await;
    {
        let log = log.lock();
        assert_eq!((log.len(), log[1].0), (2, 0), "{log:?}");
        assert!(log[1].1.ends_with("\r\n\r\n"), "{log:?}");
    }
    let e = r.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("without its content"), "{e}");
}

// spec: none
// The same decision while the upload waits for its turn: the HTTP/1.0
// answer to the request before it comes when the upload is already queued,
// and nothing of it may be sent.
// plan: A5
#[tokio::test]
async fn an_upload_that_waited_behind_the_http_1_0_response_is_refused() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (seen, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (l, s1, r1) = (log.clone(), seen.clone(), release.clone());
    let (addr, _) = serve(move |_, mut s| {
        let (l, seen, release) = (l.clone(), s1.clone(), r1.clone());
        async move {
            while let Some(r) = read_request(&mut s).await {
                let get = r.starts_with(b"GET");
                l.lock().push(String::from_utf8(r).unwrap());
                if get {
                    seen.notify_one();
                    release.notified().await;
                }
                let reply =
                    "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nok";
                let _ = s.write_all(reply.as_bytes()).await;
            }
        }
    })
    .await;
    let c = client(HttpConfig {
        max_connections_per_host: 1,
        ..config()
    });
    let url = format!("http://{addr}/x");
    let first = async { get(&c, &url).await };
    let upload = async {
        seen.notified().await;
        let req = Request::put(&url).unwrap().body(one_shot(b"abc"));
        let release = async {
            // The upload is polled first, so it is in the queue by now.
            tokio::task::yield_now().await;
            release.notify_one();
        };
        tokio::join!(biased; exchange(&c, req), release).0
    };
    let (first, upload) = tokio::join!(first, upload);
    assert_eq!(outcome(&first), r#"200 HTTP/1.0 "ok""#);
    let e = upload.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("nothing was sent"), "{e}");
    assert_eq!(log.lock().len(), 1, "{:?}", log.lock());
}

// spec: none
// An HTTP/1.0 response without a length ends with its connection, whatever
// its `Connection` field says: the next upload goes to a new connection and
// is sent whole, so it is not refused.
// plan: A5
#[tokio::test]
async fn an_http_1_0_response_that_ends_with_its_connection_blocks_no_upload() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let (addr, _) = serve(move |_, mut s| {
        let l = l.clone();
        async move {
            if let Some(r) = read_request(&mut s).await {
                l.lock().push(String::from_utf8(r).unwrap());
                let reply = "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\n\r\nok";
                let _ = s.write_all(reply.as_bytes()).await;
                let _ = s.shutdown().await;
            }
        }
    })
    .await;
    let c = client(config());
    let url = format!("http://{addr}/x");
    get(&c, &url).await.unwrap();
    let r = exchange(&c, Request::put(&url).unwrap().body(one_shot(b"abc"))).await;
    assert_eq!(outcome(&r), r#"200 HTTP/1.0 "ok""#);
    assert!(log.lock()[1].ends_with("\r\n3\r\nabc\r\n0\r\n\r\n"));
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: without
// keep-alive the next request goes to a new connection, as HTTP/1.1.
// plan: A5
#[tokio::test]
async fn a_chunked_request_after_a_closing_http_1_0_response_is_sent_as_http_1_1() {
    let (url, log) = http10("").await;
    let c = client(config());
    get(&c, &url).await.unwrap();
    let r = exchange(&c, Request::post(&url).unwrap().body(one_shot(b"abc"))).await;
    assert_eq!(outcome(&r), r#"200 HTTP/1.0 "ok""#);
    let log = log.lock();
    assert_eq!(log[1].0, 1, "another connection");
    let post = &log[1].1;
    assert!(post.starts_with("POST /x HTTP/1.1\r\n"), "{post}");
    assert!(post.ends_with("\r\n\r\n3\r\nabc\r\n0\r\n\r\n"), "{post}");
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5.
// plan: A5
#[tokio::test]
async fn redirects_that_cannot_be_followed() {
    // Without a usable Location: returned as they are.
    for status in [301, 302, 303, 307, 308] {
        for location in ["", "Location: http://[\r\n"] {
            let r = format!("HTTP/1.1 {status} X\r\n{location}Content-Length: 2\r\n\r\nhi");
            let addr = answer(r).await;
            let r = get(&client(config()), &format!("http://{addr}/x")).await;
            assert_eq!(
                outcome(&r),
                format!(r#"{status} HTTP/1.1 "hi""#),
                "{location}"
            );
        }
    }
    // 307 and 308 with a body that cannot be sent again: as they are.
    for status in [307, 308] {
        let r = format!("HTTP/1.1 {status} X\r\nLocation: /y\r\nContent-Length: 2\r\n\r\nhi");
        let addr = answer(r).await;
        let req = Request::post(&format!("http://{addr}/x")).unwrap();
        let r = exchange(&client(config()), req.body(one_shot(b"abc"))).await;
        assert_eq!(outcome(&r), format!(r#"{status} HTTP/1.1 "hi""#));
    }
    // To another scheme: an error.
    let addr = answer("HTTP/1.1 302 X\r\nLocation: ftp://h/y\r\nContent-Length: 0\r\n\r\n").await;
    let r = get(&client(config()), &format!("http://{addr}/x")).await;
    assert_eq!(outcome(&r), "InvalidInput, final: invalid request");
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: the request
// and ten redirects, then an error.
// plan: A5
#[tokio::test]
async fn a_redirect_loop_ends_after_the_limit() {
    let requests = Arc::new(Mutex::new(0));
    let n = requests.clone();
    let (addr, _) = serve(move |_, mut s| {
        let n = n.clone();
        async move {
            while read_request(&mut s).await.is_some() {
                *n.lock() += 1;
                let r = b"HTTP/1.1 302 X\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n";
                let _ = s.write_all(r).await;
            }
        }
    })
    .await;
    let r = get(&client(config()), &format!("http://{addr}/x")).await;
    assert_eq!(outcome(&r), "Protocol, final: redirect error");
    assert_eq!(*requests.lock(), 11);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5. The plan
// expected the client not to build; it does, and every request fails, as
// something worth retrying, without a connection to the proxy.
// plan: A5
#[tokio::test]
async fn an_explicit_socks_proxy_fails_with_the_first_request() {
    let (proxy, accepted) = serve(|_, s| async move { drain(s).await }).await;
    let c = HttpClient::new(proxied(config(), format!("socks5://{proxy}"), None)).unwrap();
    for url in ["http://origin.test/x", "https://origin.test/x"] {
        let e = get(&c, url).await.unwrap_err();
        assert_eq!(
            describe(&e),
            "ConnectionFailed, retryable: connection failed"
        );
        assert!(
            chain(&e).ends_with("unsupported scheme socks5"),
            "{}",
            chain(&e)
        );
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}

/// A TLS server that selects from `alpn`: HTTP/2 requests get a 200, and on
/// anything else the first request head is recorded and gets a 403.
async fn tls_peer(alpn: &'static [&'static [u8]]) -> (String, Hellos, Arc<Mutex<Vec<String>>>) {
    async fn head<S: Io>(s: &mut S) -> String {
        // Ends at the empty line of an HTTP/1.1 head or an HTTP/2 preface.
        String::from_utf8_lossy(&read_request(s).await.unwrap_or_default()).into_owned()
    }
    let (hellos, heads) = (Hellos::default(), Arc::new(Mutex::new(Vec::new())));
    let (h, l) = (hellos.clone(), heads.clone());
    let (addr, _) = serve(move |_, sock| {
        let (h, l) = (h.clone(), l.clone());
        async move {
            let Some(mut tls) = accept_tls(sock, tls_config(alpn), &h).await else {
                return;
            };
            if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                l.lock().push("HTTP/2".to_owned());
                let mut c = h2::Conn::accept(tls, &[]).await.unwrap();
                while let Some(stream) = c.request().await {
                    let _ = c.ok(stream).await;
                }
                return;
            }
            let head = head(&mut tls).await;
            l.lock().push(head);
            reply_and_close(tls, b"HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n").await;
        }
    })
    .await;
    (format!("https://localhost:{}", addr.port()), hellos, heads)
}

fn hello(alpn: &[&str]) -> Hello {
    Hello {
        sni: Some("localhost".to_owned()),
        alpn: alpn.iter().map(|&p| p.to_owned()).collect(),
    }
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: TLS to the
// proxy works, with the certificate checked against the proxy's name. For an
// http origin ALPN is offered, and a proxy that selects h2 is spoken to in
// HTTP/2 (the plan says reqwest cannot do that; it cannot do CONNECT over
// it). For an https origin no ALPN is offered and the CONNECT is HTTP/1.1.
// plan: A5
#[tokio::test]
async fn an_https_proxy_is_offered_alpn_for_http_origins_only() {
    const BOTH: &[&[u8]] = &[b"h2", b"http/1.1"];
    let ua = concat!("user-agent: fsfast/", env!("CARGO_PKG_VERSION"));

    let (proxy, hellos, heads) = tls_peer(&[]).await;
    let c = client(proxied(trusting(), proxy, None));
    let e = get(&c, "http://origin.test/x").await.unwrap_err();
    assert_eq!(e.http_status(), Some(403), "the proxy's answer: {e}");
    assert_eq!(hellos.lock()[..], [hello(&["h2", "http/1.1"])]);
    assert_eq!(
        heads.lock()[..],
        [format!(
            "GET http://origin.test/x HTTP/1.1\r\naccept: */*\r\n{ua}\r\nhost: origin.test\r\n\r\n"
        )]
    );

    let (proxy, hellos, heads) = tls_peer(BOTH).await;
    let c = client(proxied(trusting(), proxy, None));
    let r = get(&c, "http://origin.test/x").await;
    assert_eq!(outcome(&r), r#"200 HTTP/2.0 """#);
    assert_eq!(hellos.lock()[..], [hello(&["h2", "http/1.1"])]);
    assert_eq!(heads.lock()[..], ["HTTP/2"]);

    let (proxy, hellos, heads) = tls_peer(BOTH).await;
    let c = client(proxied(trusting(), proxy, None));
    let e = get(&c, "https://origin.test/x").await.unwrap_err();
    assert_eq!(
        describe(&e),
        "ConnectionFailed, retryable: connection failed"
    );
    assert_eq!(hellos.lock()[..], [hello(&[])]);
    assert_eq!(
        heads.lock()[..],
        [format!(
            "CONNECT origin.test:443 HTTP/1.1\r\nHost: origin.test:443\r\n{ua}\r\n\r\n"
        )]
    );
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: with prior
// knowledge an https origin is offered h2 alone. One that knows only
// http/1.1 ends the handshake; to one without ALPN HTTP/2 is spoken all the
// same.
// plan: A5
#[tokio::test]
async fn prior_knowledge_over_tls_never_falls_back_to_http1() {
    let c = client(HttpConfig {
        http2_prior_knowledge: true,
        ..trusting()
    });
    let (server, hellos, heads) = tls_peer(&[b"http/1.1"]).await;
    let e = get(&c, &server).await.unwrap_err();
    assert_eq!(
        describe(&e),
        "ConnectionFailed, final: TLS handshake failed"
    );
    assert!(
        chain(&e).ends_with("NoApplicationProtocol"),
        "{}",
        chain(&e)
    );
    assert_eq!(hellos.lock()[..], [hello(&["h2"])]);
    assert!(heads.lock().is_empty());

    let (server, hellos, heads) = tls_peer(&[]).await;
    let e = get(&c, &server).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(hellos.lock()[..], [hello(&["h2"])]);
    assert_eq!(heads.lock()[..], ["PRI * HTTP/2.0\r\n\r\n"]);

    let (server, hellos, _) = tls_peer(&[b"h2"]).await;
    assert_eq!(outcome(&get(&c, &server).await), r#"200 HTTP/2.0 """#);
    assert_eq!(hellos.lock()[..], [hello(&["h2"])]);
}
