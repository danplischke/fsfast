//! L3: nghttpd (nghttp2), with small windows and few streams. It serves HTTP/2
//! over TLS only and ignores `Range`. It has no pinned image until the owner
//! names one (decision O17), so these tests skip.

use fsfast_http_transport::{Request, RequestBody};

use crate::support::*;

fn server(what: &str) -> Option<String> {
    let [https, _] = gate(
        "L3",
        what,
        ["FSFAST_TEST_WEB_NGHTTPD_HTTPS", "FSFAST_TEST_WEB_CA"],
    )?;
    Some(https)
}

// spec: none
// plan: L3. GET, HEAD, and ranges cut out of a 200.
#[tokio::test]
async fn nghttpd_reads() {
    let Some(base) = server("reads") else { return };
    let c = client(H2_TLS);
    let hello = get(&c, &format!("{base}/hello.txt")).await;
    assert_eq!(hello.version, H2_TLS.version());
    same(&hello.body, b"hello\n", "hello");
    let head = send(&c, Request::head(&format!("{base}/hello.txt")).unwrap())
        .await
        .unwrap();
    assert_eq!(head.header("content-length"), Some("6"));
    let url = format!("{base}/8mib.bin");
    let data = served("8mib.bin");
    let range = fsfast_core::ByteRange::Bounded {
        start: 100,
        end: 1100,
    };
    let part = c
        .send_with(
            Request::get(&url).unwrap().range(range),
            |resp| async move { resp.range_bytes(range).await },
        )
        .await
        .unwrap();
    same(&part.data, &data[100..1100], "range");
    let all = futures::future::join_all((0..32).map(|_| get(&c, &url))).await;
    for got in all {
        same(&got.body, &data, "8mib");
    }
}

// spec: none
// plan: L3. Uploads through windows of 16 KiB (H8), echoed back (H9).
#[tokio::test]
async fn nghttpd_uploads_through_small_windows() {
    let Some(base) = server("uploads") else {
        return;
    };
    let c = client(H2_TLS);
    let data = pattern(4 << 20, 7);
    let url = format!("{base}/echo");
    let uploads = (0..16).map(|_| {
        let body = RequestBody::from(data.clone());
        send(&c, Request::post(&url).unwrap().body(body))
    });
    for got in futures::future::join_all(uploads).await {
        same(&got.unwrap().body, &data, "echo");
    }
}
