//! L2: Caddy, that is Go's HTTP/1.1 and HTTP/2. Its idle timeout is 2 s
//! (`scripts/test-services.sh`), after which Go sends GOAWAY or closes.

use std::time::Duration;

use fsfast_http_transport::{Request, RequestBody};

use crate::support::*;

/// Caddy speaks no HTTP/2 in clear text.
const PROTOS: [Proto; 3] = [H1, H1_TLS, H2_TLS];

fn server(what: &str) -> Option<Server> {
    let [http, https, _] = gate(
        "L2",
        what,
        [
            "FSFAST_TEST_WEB_CADDY_HTTP",
            "FSFAST_TEST_WEB_CADDY_HTTPS",
            "FSFAST_TEST_WEB_CA",
        ],
    )?;
    Some(Server { http, https })
}

// spec: none
// plan: L2. HEAD, 304, 404 and redirects against Caddy.
#[tokio::test]
async fn caddy_basics() {
    let Some(s) = server("basics") else { return };
    for proto in PROTOS {
        basics(&s, proto).await;
    }
}

// spec: none
// plan: L2. Ranged reads against Caddy.
#[tokio::test]
async fn caddy_ranges() {
    let Some(s) = server("ranges") else { return };
    for proto in PROTOS {
        ranges(&s, proto).await;
    }
}

// spec: none
// plan: L2. Large downloads and chunked responses.
#[tokio::test]
async fn caddy_downloads_and_chunked_responses() {
    let Some(s) = server("downloads and chunked") else {
        return;
    };
    for proto in PROTOS {
        downloads(&s, proto).await;
        unsized_responses(&s, proto).await;
    }
}

// spec: none
// plan: L2. Uploads under Go's flow control: Caddy answers with the body it
// read.
#[tokio::test]
async fn caddy_large_uploads() {
    let Some(s) = server("large uploads") else {
        return;
    };
    let data = pattern(8 << 20, 5);
    for proto in PROTOS {
        let c = client(proto);
        let url = format!("{}/echo-body", s.base(proto));
        let chunks = (0..8)
            .map(|i| data.slice(i << 20..(i + 1) << 20))
            .collect::<Vec<_>>();
        let bodies = [
            RequestBody::from(data.clone()),
            RequestBody::stream(futures::stream::iter(chunks.into_iter().map(Ok)), None),
        ];
        for body in bodies {
            let got = send(&c, Request::post(&url).unwrap().body(body))
                .await
                .unwrap_or_else(|e| panic!("{}: {e:?}", proto.name));
            same(&got.body, &data, proto.name);
        }
        let four = futures::future::join_all(
            (0..4).map(|_| send(&c, Request::put(&url).unwrap().body(data.clone()))),
        )
        .await;
        for got in four {
            same(&got.unwrap().body, &data, proto.name);
        }
    }
}

// spec: none
// plan: L2. More requests than Go's 250 streams, on one client.
#[tokio::test]
async fn caddy_many_concurrent_reads() {
    let Some(s) = server("concurrent reads") else {
        return;
    };
    for proto in PROTOS {
        let c = client(proto);
        let served_by = all_reads(&c, s.base(proto), 1000, 64).await;
        eprintln!(
            "L2 {} {}: 1000 reads on {} connections",
            client_name(),
            proto.name,
            served_by.len()
        );
        assert_eq!(c.stats().snapshot().retries, 0);
    }
}

// spec: none
// plan: L2. The server gives the idle connection up (GOAWAY on HTTP/2, a close
// on HTTP/1.1); the next request, also one that is not retry-safe, goes to a
// new one.
#[tokio::test]
async fn caddy_idle_connections_it_closed_are_not_an_error() {
    let Some(s) = server("idle timeout") else {
        return;
    };
    for proto in PROTOS {
        let c = client(proto);
        let url = format!("{}/echo-body", s.base(proto));
        let post = || Request::post(&url).unwrap().body(pattern(1000, 6));
        let first = send(&c, post()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        let second = send(&c, post())
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", proto.name));
        assert_ne!(second.connection(), first.connection(), "{}", proto.name);
        assert_eq!(c.stats().snapshot().retries, 0);
    }
}
