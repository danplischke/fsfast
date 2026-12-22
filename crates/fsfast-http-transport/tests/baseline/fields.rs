//! Response fields over HTTP/2 that our types and the stack below them
//! judge differently.

use fsfast_http_transport::{HttpConfig, Request, Version};

use crate::h2::{Conn, END_HEADERS, END_STREAM, HEADERS, STATUS_200, frame, literal};
use crate::peer::{client, config, serve};

// spec: RFC9110:2.5:4
// RFC 9110, 2.5 "Protocol Version": HTTP/2 has no minor versions, so the
// version of a response that came over it is 2.0.
// plan: B7
#[tokio::test]
async fn a_response_over_http2_has_version_2_0() {
    let (addr, _) = serve(|_, s| async move {
        let mut c = Conn::accept(s, &[]).await.unwrap();
        let stream = c.request().await.unwrap();
        c.ok(stream).await;
        while c.event().await.is_some() {}
    })
    .await;
    let c = client(HttpConfig {
        http2_prior_knowledge: true,
        ..config()
    });
    let url = format!("http://{addr}/x");
    let r = c.send(Request::get(&url).unwrap()).await.unwrap();
    assert_eq!(r.version(), Version::HTTP_2);
    assert_eq!(r.version().to_string(), "HTTP/2.0");
    assert_eq!(format!("{:?}", r.version()), "HTTP/2.0");
}

// spec: none
// Line (14) of plan decision O16. The `http` crate takes a double quote in a
// name that came over HTTP/2; it is no token (RFC 9110, 5.1), so our
// `HeaderName` refuses it. The server has applied the write by then: the
// field is left out and the request succeeds.
// plan: B7
#[tokio::test]
async fn a_field_whose_name_is_no_token_is_left_out() {
    let (addr, _) = serve(|_, s| async move {
        let mut c = Conn::accept(s, &[]).await.unwrap();
        // The request's HEADERS, and its body to the end of the stream.
        let stream = loop {
            let f = c.event().await.unwrap();
            if f.flags & END_STREAM != 0 {
                break f.stream;
            }
        };
        let mut block = STATUS_200.to_vec();
        block.extend(literal("x-before", b"1"));
        block.extend(literal("x\"y", b"left-out"));
        block.extend(literal("etag", b"\"abc\""));
        let head = frame(HEADERS, END_HEADERS | END_STREAM, stream, &block);
        c.send(&head).await.unwrap();
        while c.event().await.is_some() {}
    })
    .await;
    let c = client(HttpConfig {
        http2_prior_knowledge: true,
        ..config()
    });
    let req = Request::put(&format!("http://{addr}/x")).unwrap();
    let r = c.send(req.body(&b"data"[..])).await.unwrap();
    assert_eq!(r.status(), 200);
    let got: Vec<_> = r
        .headers()
        .iter()
        .map(|(n, v)| (n.as_str(), v.to_str().unwrap()))
        .collect();
    assert_eq!(got, [("x-before", "1"), ("etag", "\"abc\"")]);
}
