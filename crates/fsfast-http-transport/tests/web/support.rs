//! What the tests of group L share: the gate, the client, and the cases every
//! server with static files has to pass.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{ByteRange, Detail, ErrorKind, Result};
use fsfast_http_transport::header::HeaderMap;
use fsfast_http_transport::{
    HttpClient, HttpConfig, ProxyConfig, Request, StatusCode, Url, Version,
};
use futures::StreamExt;

/// nginx and Caddy say which connection served a request.
pub const CONNECTION_ID: &str = "x-fsfast-connection";

/// The client under test, as `FSFAST_HTTP_CLIENT` names it.
pub fn client_name() -> String {
    std::env::var("FSFAST_HTTP_CLIENT")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "reqwest".to_owned())
}

/// The values of `names`, and the line X14 asks for: ran, or skipped and why.
pub fn gate<const N: usize>(id: &str, what: &str, names: [&str; N]) -> Option<[String; N]> {
    let client = client_name();
    let mut values = Vec::with_capacity(N);
    for name in names {
        match std::env::var(name) {
            Ok(v) if !v.is_empty() => values.push(v),
            _ => {
                eprintln!("{id} skipped [{client}] {what}: {name} is not set");
                return None;
            }
        }
    }
    eprintln!("{id} ran [{client}] {what}");
    values.try_into().ok()
}

/// The test CA of `scripts/test-services.sh`.
pub fn ca() -> PathBuf {
    PathBuf::from(std::env::var_os("FSFAST_TEST_WEB_CA").expect("FSFAST_TEST_WEB_CA"))
}

/// A file the servers serve, as it is on disk (`$STATE/web/www`).
pub fn served(name: &str) -> Bytes {
    let www = ca().parent().unwrap().parent().unwrap().join("www");
    Bytes::from(std::fs::read(www.join(name)).unwrap())
}

/// `len` octets that do not repeat, the same for the same seed.
pub fn pattern(len: usize, seed: u64) -> Bytes {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    Bytes::from(out)
}

/// How a server is spoken to.
#[derive(Debug, Clone, Copy)]
pub struct Proto {
    pub name: &'static str,
    pub tls: bool,
    pub h2: bool,
}

/// HTTP/1.1 in clear text.
pub const H1: Proto = Proto {
    name: "h1",
    tls: false,
    h2: false,
};
/// HTTP/1.1 over TLS.
pub const H1_TLS: Proto = Proto {
    name: "h1-tls",
    tls: true,
    h2: false,
};
/// HTTP/2 chosen by ALPN.
pub const H2_TLS: Proto = Proto {
    name: "h2",
    tls: true,
    h2: true,
};
/// HTTP/2 by prior knowledge, in clear text.
pub const H2C: Proto = Proto {
    name: "h2c",
    tls: false,
    h2: true,
};

impl Proto {
    pub fn version(self) -> Version {
        if self.h2 {
            Version::HTTP_2
        } else {
            Version::HTTP_11
        }
    }
}

/// A direct client that trusts the test CA and retries nothing.
pub fn config(proto: Proto) -> HttpConfig {
    HttpConfig {
        ca_bundle: Some(ca()),
        proxy: ProxyConfig::Disabled,
        max_retries: 0,
        read_timeout: Some(Duration::from_secs(60)),
        http2: proto.h2,
        http2_prior_knowledge: proto.h2 && !proto.tls,
        // A burst of requests is a burst on the wire.
        initial_connections_per_host: 64,
        ..HttpConfig::default()
    }
}

pub fn client(proto: Proto) -> HttpClient {
    HttpClient::new(config(proto)).unwrap()
}

/// A server with static files: where it listens.
#[derive(Debug, Clone)]
pub struct Server {
    pub http: String,
    pub https: String,
}

impl Server {
    pub fn base(&self, proto: Proto) -> &str {
        if proto.tls { &self.https } else { &self.http }
    }
}

/// A response with its body.
#[derive(Debug, Clone)]
pub struct Got {
    pub status: StatusCode,
    pub version: Version,
    pub headers: HeaderMap,
    pub url: Url,
    pub body: Bytes,
}

impl Got {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn connection(&self) -> String {
        self.header(CONNECTION_ID)
            .unwrap_or_else(|| panic!("no {CONNECTION_ID} in {:?}", self.headers))
            .to_owned()
    }
}

pub async fn send(client: &HttpClient, req: Request) -> Result<Got> {
    client
        .send_with(req, |resp| async move {
            let (status, version) = (resp.status(), resp.version());
            let (headers, url) = (resp.headers().clone(), resp.url().clone());
            let body = resp.bytes().await?;
            Ok(Got {
                status,
                version,
                headers,
                url,
                body,
            })
        })
        .await
}

pub async fn get(client: &HttpClient, url: &str) -> Got {
    send(client, Request::get(url).unwrap())
        .await
        .unwrap_or_else(|e| panic!("GET {url}: {e:?}"))
}

/// Bodies are compared by where they first differ, not printed.
#[track_caller]
pub fn same(got: &[u8], want: &[u8], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let first = got.iter().zip(want).position(|(a, b)| a != b);
    assert_eq!(first, None, "{what}: differs at this offset");
}

/// GET, HEAD, 304, 404, redirects, each on a connection that stays usable.
pub async fn basics(server: &Server, proto: Proto) {
    let c = client(proto);
    let base = server.base(proto);
    let hello = format!("{base}/hello.txt");
    let first = get(&c, &hello).await;
    assert_eq!(first.status, 200, "{}", proto.name);
    assert_eq!(first.version, proto.version(), "{}", proto.name);
    same(&first.body, b"hello\n", proto.name);
    let conn = first.connection();

    let head = send(&c, Request::head(&hello).unwrap()).await.unwrap();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), Some("6"));
    assert!(head.body.is_empty());
    assert_eq!(head.connection(), conn, "{}: after GET", proto.name);

    let etag = first.header("etag").expect("an ETag").to_owned();
    let unchanged = send(
        &c,
        Request::get(&hello)
            .unwrap()
            .try_header("if-none-match", &etag)
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(unchanged.status, 304, "{}", proto.name);
    assert!(unchanged.body.is_empty());
    assert_eq!(unchanged.connection(), conn, "{}: after HEAD", proto.name);

    let missing = send(&c, Request::get(&format!("{base}/nothing")).unwrap())
        .await
        .unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound, "{missing:?}");
    assert!(missing.details().contains(&Detail::Http(404)));

    let followed = get(&c, &format!("{base}/redirect")).await;
    assert_eq!(followed.url.path(), "/hello.txt", "{}", proto.name);
    same(&followed.body, b"hello\n", "redirect");
    assert_eq!(
        followed.connection(),
        conn,
        "{}: after 304, 404",
        proto.name
    );

    let unfollowed = HttpClient::new(HttpConfig {
        max_redirects: None,
        ..config(proto)
    })
    .unwrap();
    let r = get(&unfollowed, &format!("{base}/redirect")).await;
    assert_eq!(r.status, 302);
    assert!(r.header("location").unwrap().ends_with("/hello.txt"));
}

/// The ranges of `ByteRange` against the 8 MiB file, read, filled into the
/// caller's memory and read 16 at a time.
pub async fn ranges(server: &Server, proto: Proto) {
    let c = client(proto);
    let url = format!("{}/8mib.bin", server.base(proto));
    let data = served("8mib.bin");
    let len = data.len() as u64;
    let cases = [
        (ByteRange::Bounded { start: 0, end: 512 }, 0..512),
        (
            ByteRange::Bounded {
                start: 1_000_000,
                end: 3_000_000,
            },
            1_000_000..3_000_000,
        ),
        (ByteRange::From(len - 100), len - 100..len),
        (ByteRange::Suffix(100), len - 100..len),
        (ByteRange::Suffix(len + 100), 0..len),
        (
            ByteRange::Bounded {
                start: len - 10,
                end: len + 100,
            },
            len - 10..len,
        ),
        (
            ByteRange::Bounded {
                start: len + 5,
                end: len + 10,
            },
            0..0,
        ),
    ];
    for (range, want) in cases {
        let want = &data[want.start as usize..want.end as usize];
        let what = format!("{} {range:?}", proto.name);
        let got = c
            .send_with(
                Request::get(&url).unwrap().range(range),
                |resp| async move { resp.range_bytes(range).await },
            )
            .await
            .unwrap_or_else(|e| panic!("{what}: {e:?}"));
        same(&got.data, want, &what);

        let resp = c
            .send(Request::get(&url).unwrap().range(range))
            .await
            .unwrap();
        let mut into = vec![0; data.len()];
        let filled = resp.range_into(range, &mut into).await.unwrap();
        same(&into[..filled.len], want, &what);
    }

    let part = len / 16;
    let reads = (0..16).map(|i| {
        let range = ByteRange::Bounded {
            start: i * part,
            end: (i + 1) * part,
        };
        let req = Request::get(&url).unwrap().range(range);
        let c = c.clone();
        async move {
            c.send_with(req, |resp| async move { resp.range_bytes(range).await })
                .await
        }
    });
    let parts = futures::future::try_join_all(reads).await.unwrap();
    let joined: Vec<u8> = parts.iter().flat_map(|p| p.data.iter().copied()).collect();
    same(&joined, &data, "16 parallel ranges");
}

/// The whole file, eight at a time, and once as a stream.
pub async fn downloads(server: &Server, proto: Proto) {
    let c = client(proto);
    let url = format!("{}/8mib.bin", server.base(proto));
    let data = served("8mib.bin");
    let all = futures::future::join_all((0..8).map(|_| get(&c, &url))).await;
    for got in all {
        assert_eq!(got.version, proto.version());
        same(&got.body, &data, proto.name);
    }
    let resp = c.send(Request::get(&url).unwrap()).await.unwrap();
    let mut stream = resp.into_stream();
    let mut read = Vec::new();
    while let Some(chunk) = stream.next().await {
        read.extend_from_slice(&chunk.unwrap());
    }
    same(&read, &data, "stream");
}

/// A response of unknown length: chunked over HTTP/1.1.
pub async fn unsized_responses(server: &Server, proto: Proto) {
    let c = client(proto);
    let url = format!("{}/chunked/8mib.bin", server.base(proto));
    let got = get(&c, &url).await;
    assert_eq!(got.header("content-length"), None, "{}", proto.name);
    if !proto.h2 {
        assert_eq!(got.header("transfer-encoding"), Some("chunked"));
    }
    same(&got.body, &served("8mib.bin"), proto.name);
    // The connection survives the end of the chunks.
    let next = get(&c, &format!("{}/hello.txt", server.base(proto))).await;
    assert_eq!(next.connection(), got.connection(), "{}", proto.name);
}

/// A difference from the client that is being replaced, seen against nginx
/// 1.30.9: when a server ends an HTTP/2 connection with GOAWAY while requests
/// are under way, reqwest fails a few of them as "connection closed" instead of
/// sending them again (ours does, J4). With the default `max_retries` the retry
/// policy hides it for idempotent requests. Such failures are counted, printed
/// and, for reqwest over HTTP/2 only, accepted: every other failure, and any
/// failure of our client, fails the test.
pub fn only_todays_goaway_failures(
    failures: &[fsfast_core::Error],
    proto: Proto,
    total: u64,
    what: &str,
) {
    if failures.is_empty() {
        return;
    }
    let known = client_name() == "reqwest"
        && proto.h2
        && failures.iter().all(|e| {
            e.kind() == ErrorKind::ConnectionFailed
                && e.is_retryable()
                && format!("{e:?}").contains("\"connection closed\"")
        });
    let line = format!(
        "{what} [{}] {}: {} of {total} failed, the first: {:?}",
        client_name(),
        proto.name,
        failures.len(),
        failures[0]
    );
    assert!(known, "{line}");
    eprintln!("finding: {line}");
}

/// `total` requests, `concurrency` at a time, each a range of the 8 MiB file.
/// Returns how many requests each connection served, and the failures.
pub async fn many_reads(
    c: &HttpClient,
    base: &str,
    total: u64,
    concurrency: usize,
) -> (BTreeMap<String, u64>, Vec<fsfast_core::Error>) {
    let url = format!("{base}/8mib.bin");
    let data = Arc::new(served("8mib.bin"));
    let results = futures::stream::iter(0..total)
        .map(|i| {
            let start = (i * 7919) % (data.len() as u64 - 4096);
            let range = ByteRange::Bounded {
                start,
                end: start + 4096,
            };
            let req = Request::get(&url).unwrap().range(range);
            let data = data.clone();
            async move {
                let got = send(c, req).await?;
                same(&got.body, &data[start as usize..][..4096], "range");
                Ok::<_, fsfast_core::Error>(got.connection())
            }
        })
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
    let mut served_by = BTreeMap::new();
    let mut failures = Vec::new();
    for r in results {
        match r {
            Ok(conn) => *served_by.entry(conn).or_insert(0) += 1,
            Err(e) => failures.push(e),
        }
    }
    (served_by, failures)
}

/// [`many_reads`] where no request may fail.
pub async fn all_reads(
    c: &HttpClient,
    base: &str,
    total: u64,
    concurrency: usize,
) -> BTreeMap<String, u64> {
    let (served_by, failures) = many_reads(c, base, total, concurrency).await;
    assert!(
        failures.is_empty(),
        "{} of {total} requests failed, the first: {:?}",
        failures.len(),
        failures[0]
    );
    served_by
}
