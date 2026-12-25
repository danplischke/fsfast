//! L1: nginx, its own HTTP/1.1 and HTTP/2. Its limits are set low on purpose
//! (`scripts/test-services.sh`): 8 streams and 100 requests per connection.

use std::collections::BTreeMap;

use bytes::Bytes;
use fsfast_core::Detail;
use fsfast_http_transport::{HttpClient, Request, RequestBody};
use futures::StreamExt;

use crate::support::*;

const PROTOS: [Proto; 4] = [H1, H1_TLS, H2_TLS, H2C];

fn server(what: &str) -> Option<Server> {
    let [http, https, _] = gate(
        "L1",
        what,
        [
            "FSFAST_TEST_WEB_NGINX_HTTP",
            "FSFAST_TEST_WEB_NGINX_HTTPS",
            "FSFAST_TEST_WEB_CA",
        ],
    )?;
    Some(Server { http, https })
}

/// A path under /dav/ that no other test or run writes.
pub(crate) fn upload_path(name: &str) -> String {
    format!("/dav/{}-{}/{name}", client_name(), std::process::id())
}

// spec: none
// plan: L1. HEAD, 304, 404 and redirects against nginx.
#[tokio::test]
async fn nginx_basics() {
    let Some(s) = server("basics") else { return };
    for proto in PROTOS {
        basics(&s, proto).await;
    }
}

// spec: none
// plan: L1. Ranged reads against nginx.
#[tokio::test]
async fn nginx_ranges() {
    let Some(s) = server("ranges") else { return };
    for proto in PROTOS {
        ranges(&s, proto).await;
    }
}

// spec: none
// plan: L1. Large downloads and chunked responses (`sub_filter` removes the
// length).
#[tokio::test]
async fn nginx_downloads_and_chunked_responses() {
    let Some(s) = server("downloads and chunked") else {
        return;
    };
    for proto in PROTOS {
        downloads(&s, proto).await;
        unsized_responses(&s, proto).await;
    }
}

/// PUT `body`, read it back, delete it.
async fn put_and_read_back(c: &HttpClient, url: &str, body: RequestBody, want: &Bytes) {
    let put = send(c, Request::put(url).unwrap().body(body))
        .await
        .unwrap_or_else(|e| panic!("PUT {url}: {e:?}"));
    assert!(
        matches!(put.status.as_u16(), 201 | 204),
        "PUT {url}: {}",
        put.status
    );
    same(&get(c, url).await.body, want, url);
    let gone = send(c, Request::delete(url).unwrap()).await.unwrap();
    assert_eq!(gone.status, 204);
}

// spec: none
// plan: L1. WebDAV PUT of every kind of body the client has, 32 MiB each,
// so that nginx's windows are used up many times.
#[tokio::test]
async fn nginx_large_uploads() {
    let Some(s) = server("large uploads") else {
        return;
    };
    let data = pattern(32 << 20, 1);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("upload");
    std::fs::write(&file, &data).unwrap();
    let chunks: Vec<Bytes> = (0..32)
        .map(|i| data.slice(i << 20..(i + 1) << 20))
        .collect();
    for proto in PROTOS {
        let c = client(proto);
        let url = |name: &str| {
            let name = format!("{}-{name}", proto.name);
            format!("{}{}", s.base(proto), upload_path(&name))
        };
        let stream = |len| {
            RequestBody::stream(
                futures::stream::iter(chunks.clone().into_iter().map(Ok)),
                len,
            )
        };
        let len = data.len() as u64;
        for (kind, body) in [
            ("bytes", RequestBody::from(data.clone())),
            ("chunks", RequestBody::chunks(chunks.clone())),
            (
                "file",
                RequestBody::File {
                    path: file.clone(),
                    len,
                },
            ),
            ("stream", stream(Some(len))),
            // Chunked over HTTP/1.1.
            ("unsized", stream(None)),
        ] {
            put_and_read_back(&c, &url(kind), body, &data).await;
        }
    }
}

// spec: none
// plan: L1. A refusal before the body is read (405 for PUT on a static file)
// reaches the caller as that status, not as a broken connection.
#[tokio::test]
async fn nginx_answers_an_upload_before_reading_it() {
    let Some(s) = server("early response") else {
        return;
    };
    let body = pattern(32 << 20, 2);
    for proto in PROTOS {
        let c = client(proto);
        for _ in 0..4 {
            let url = format!("{}/hello.txt", s.base(proto));
            let err = send(&c, Request::put(&url).unwrap().body(body.clone()))
                .await
                .unwrap_err();
            assert!(
                err.details().contains(&Detail::Http(405)),
                "{}: {err:?}",
                proto.name
            );
        }
        let next = get(&c, &format!("{}/hello.txt", s.base(proto))).await;
        assert_eq!(next.status, 200);
    }
}

/// No connection served more responses than nginx's limit of 100, and every
/// request was counted once.
fn within_the_limit(served_by: &BTreeMap<String, u64>, proto: Proto, total: u64) {
    assert!(
        served_by.values().all(|n| *n <= 100),
        "{}: {served_by:?}",
        proto.name
    );
    assert_eq!(served_by.values().sum::<u64>(), total);
}

// spec: none
// plan: L1. `keepalive_requests 100`: `Connection: close` on HTTP/1.1 and
// GOAWAY on HTTP/2 in the middle of a run, one request after another. No
// request fails, and none is retried by the policy above the wire.
#[tokio::test]
async fn nginx_connection_limit_in_a_sequential_run() {
    let Some(s) = server("keepalive_requests, sequential") else {
        return;
    };
    for proto in PROTOS {
        let c = client(proto);
        let served_by = all_reads(&c, s.base(proto), 250, 1).await;
        within_the_limit(&served_by, proto, 250);
        assert_eq!(served_by.len(), 3, "{}: {served_by:?}", proto.name);
        assert_eq!(c.stats().snapshot().retries, 0);
    }
}

// spec: none
// plan: L1. The same limit while 32 requests are under way: what nginx did not
// process is sent again inside the wire (J4). See
// `only_todays_goaway_failures` for what reqwest does.
#[tokio::test]
async fn nginx_connection_limit_in_a_concurrent_run() {
    let Some(s) = server("keepalive_requests, concurrent") else {
        return;
    };
    for proto in PROTOS {
        let c = client(proto);
        let (served_by, failures) = many_reads(&c, s.base(proto), 2000, 32).await;
        only_todays_goaway_failures(&failures, proto, 2000, "L1 reads");
        within_the_limit(&served_by, proto, 2000 - failures.len() as u64);
        assert_eq!(c.stats().snapshot().retries, 0, "{}", proto.name);
        eprintln!(
            "L1 {} {}: 2000 reads on {} connections",
            client_name(),
            proto.name,
            served_by.len()
        );
    }
}

// spec: none
// plan: L1. Uploads across the same limit: each is stored once it is reported
// stored.
#[tokio::test]
async fn nginx_connection_limit_during_uploads() {
    let Some(s) = server("keepalive_requests, uploads") else {
        return;
    };
    let data = pattern(64 << 10, 3);
    for proto in PROTOS {
        let c = client(proto);
        let url = |i: u32| {
            let name = format!("{}-limit-{i}", proto.name);
            format!("{}{}", s.base(proto), upload_path(&name))
        };
        let results = futures::stream::iter(0..350)
            .map(|i| {
                let req = Request::put(&url(i)).unwrap().body(data.clone());
                let c = &c;
                async move { (i, send(c, req).await) }
            })
            .buffer_unordered(16)
            .collect::<Vec<_>>()
            .await;
        let mut failed = Vec::new();
        let mut stored = Vec::new();
        for (i, r) in results {
            match r {
                Ok(_) => stored.push(i),
                Err(e) => failed.push(e),
            }
        }
        only_todays_goaway_failures(&failed, proto, 350, "L1 uploads");
        for i in stored {
            same(&get(&c, &url(i)).await.body, &data, &url(i));
            send(&c, Request::delete(&url(i)).unwrap()).await.unwrap();
        }
    }
}

// spec: none
// plan: L1. `http2_max_concurrent_streams 8` met by a cold burst of 64, which
// goes out before the server's SETTINGS can have arrived.
#[tokio::test]
async fn nginx_stream_limit_of_eight() {
    let Some(s) = server("http2_max_concurrent_streams") else {
        return;
    };
    for proto in [H2_TLS, H2C] {
        // Several clients, so that the burst is cold several times.
        for round in 0..5 {
            let c = client(proto);
            let served_by = all_reads(&c, s.base(proto), 64, 64).await;
            eprintln!(
                "L1 {} {} round {round}: 64 cold reads on {} connections",
                client_name(),
                proto.name,
                served_by.len()
            );
            // Plan J1: ours opens one. What reqwest does with a cold burst
            // depends on timing, so it is only printed.
            if client_name() == "native" {
                assert_eq!(served_by.len(), 1, "{served_by:?}");
            }
        }
    }
}

// spec: none
// plan: L1. A cold burst of uploads: nginx refuses a request with a body on a
// connection whose SETTINGS the client has not yet acknowledged.
#[tokio::test]
async fn nginx_cold_burst_of_uploads() {
    let Some(s) = server("cold burst of uploads") else {
        return;
    };
    let data = pattern(256 << 10, 4);
    for proto in [H2_TLS, H2C] {
        for round in 0..5 {
            let c = client(proto);
            let url = |i: u32| {
                let name = format!("{}-burst-{round}-{i}", proto.name);
                format!("{}{}", s.base(proto), upload_path(&name))
            };
            let results = futures::future::join_all(
                (0..32).map(|i| send(&c, Request::put(&url(i)).unwrap().body(data.clone()))),
            )
            .await;
            for (i, r) in (0..).zip(results) {
                r.unwrap_or_else(|e| panic!("{} round {round} PUT {i}: {e:?}", proto.name));
                send(&c, Request::delete(&url(i)).unwrap()).await.unwrap();
            }
        }
    }
}
