//! L5: Envoy as an HTTPS proxy: `CONNECT` over HTTP/1.1 for https origins, and
//! forwarding for http origins (over HTTP/2 to the proxy where ALPN selects
//! it). `CONNECT` over HTTP/2 is step 3.6 (J11). The origins are nginx and
//! Caddy by the names only the proxy's network knows.

use fsfast_core::{ByteRange, ErrorKind};
use fsfast_http_transport::{BasicAuth, HttpClient, HttpConfig, ProxyConfig, Request, RequestBody};

use crate::support::*;

fn through(proxy: &str, proto: Proto, auth: Option<BasicAuth>) -> HttpClient {
    HttpClient::new(HttpConfig {
        proxy: ProxyConfig::Url {
            url: proxy.to_owned(),
            auth,
        },
        ..config(proto)
    })
    .unwrap()
}

/// `https://nginx.web.test:18443` without TLS, on the port that takes it.
pub(crate) fn clear_text(https: &str) -> String {
    https
        .replace("https://", "http://")
        .replace(":18443", ":18080")
        .replace(":18444", ":18081")
}

async fn reads(c: &HttpClient, base: &str) {
    let data = served("8mib.bin");
    let url = format!("{base}/8mib.bin");
    for got in futures::future::join_all((0..4).map(|_| get(c, &url))).await {
        same(&got.body, &data, base);
    }
    let reads = (0..32u64).map(|i| {
        let range = ByteRange::Bounded {
            start: i * 1000,
            end: i * 1000 + 500,
        };
        let req = Request::get(&url).unwrap().range(range);
        async move {
            c.send_with(req, |resp| async move { resp.range_bytes(range).await })
                .await
                .map(|r| (i, r.data))
        }
    });
    for r in futures::future::join_all(reads).await {
        let (i, part) = r.unwrap_or_else(|e| panic!("{base}: {e:?}"));
        same(&part, &data[i as usize * 1000..][..500], base);
    }
}

async fn upload(c: &HttpClient, base: &str, name: &str) {
    let data = pattern(8 << 20, 8);
    let url = format!("{base}{}", crate::nginx::upload_path(name));
    let chunks = vec![data.slice(..1 << 20), data.slice(1 << 20..)];
    for body in [
        RequestBody::from(data.clone()),
        RequestBody::stream(futures::stream::iter(chunks.into_iter().map(Ok)), None),
    ] {
        send(c, Request::put(&url).unwrap().body(body))
            .await
            .unwrap_or_else(|e| panic!("PUT {url}: {e:?}"));
        same(&get(c, &url).await.body, &data, &url);
    }
    send(c, Request::delete(&url).unwrap()).await.unwrap();
}

// spec: none
// plan: L5. Ranged reads, downloads and uploads through `CONNECT` tunnels, the
// origin over HTTP/1.1 and over HTTP/2 (E8).
#[tokio::test]
async fn envoy_tunnels_to_https_origins() {
    let Some([proxy, nginx, _]) = gate(
        "L5",
        "Envoy CONNECT",
        [
            "FSFAST_TEST_WEB_ENVOY",
            "FSFAST_TEST_WEB_NGINX_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    ) else {
        return;
    };
    for proto in [H1_TLS, H2_TLS] {
        let c = through(&proxy, proto, None);
        reads(&c, &nginx).await;
        upload(&c, &nginx, &format!("tunnel-{}", proto.name)).await;
        let hello = get(&c, &format!("{nginx}/hello.txt")).await;
        assert_eq!(hello.version, proto.version(), "the origin's own version");
        assert_ne!(hello.header("server"), Some("envoy"), "a tunnel");
    }
}

// spec: none
// plan: L5. The same against Caddy: Go's server inside the tunnel.
#[tokio::test]
async fn envoy_tunnels_to_caddy() {
    let Some([proxy, caddy, _]) = gate(
        "L5",
        "Envoy CONNECT to Caddy",
        [
            "FSFAST_TEST_WEB_ENVOY",
            "FSFAST_TEST_WEB_CADDY_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    ) else {
        return;
    };
    for proto in [H1_TLS, H2_TLS] {
        reads(&through(&proxy, proto, None), &caddy).await;
    }
}

// spec: none
// plan: L5. http origins: the proxy is sent the requests themselves, in
// absolute form over HTTP/1.1, or over HTTP/2 where it selects that.
#[tokio::test]
async fn envoy_forwards_http_origins() {
    let Some([proxy, nginx, _]) = gate(
        "L5",
        "Envoy forwarding",
        [
            "FSFAST_TEST_WEB_ENVOY",
            "FSFAST_TEST_WEB_NGINX_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    ) else {
        return;
    };
    let origin = clear_text(&nginx);
    for http2 in [false, true] {
        let proto = Proto {
            name: if http2 { "fwd-h2" } else { "fwd-h1" },
            tls: true,
            h2: http2,
        };
        let c = through(&proxy, proto, None);
        let hello = get(&c, &format!("{origin}/hello.txt")).await;
        same(&hello.body, b"hello\n", proto.name);
        assert_eq!(hello.header("server"), Some("envoy"), "forwarded");
        assert_eq!(hello.version, proto.version(), "to the proxy");
        reads(&c, &origin).await;
        upload(&c, &origin, proto.name).await;
    }
}

// spec: none
// plan: L5, E9. Credentials for the proxy stay with the proxy: an https
// origin, which gets a tunnel, never sees them.
#[tokio::test]
async fn envoy_proxy_credentials_do_not_reach_a_tunnelled_origin() {
    let Some([proxy, nginx, _]) = gate(
        "L5",
        "Envoy, proxy credentials",
        [
            "FSFAST_TEST_WEB_ENVOY",
            "FSFAST_TEST_WEB_NGINX_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    ) else {
        return;
    };
    for proto in [H1_TLS, H2_TLS] {
        let c = through(&proxy, proto, Some(BasicAuth::new("user", "secret")));
        let echo = get(&c, &format!("{nginx}/echo-proxy-auth")).await;
        same(&echo.body, b"proxy-auth=\n", proto.name);
    }
}

// spec: none
// plan: L5, E8. A `CONNECT` the proxy refuses (503 for a name it cannot
// resolve) is a connection failure that names the status, not a response of
// the origin.
#[tokio::test]
async fn envoy_refuses_a_tunnel() {
    let Some([proxy, _]) = gate(
        "L5",
        "Envoy refusal",
        ["FSFAST_TEST_WEB_ENVOY", "FSFAST_TEST_WEB_CA"],
    ) else {
        return;
    };
    let c = through(&proxy, H1_TLS, None);
    let url = "https://no-such-host.invalid/hello.txt";
    let err = send(&c, Request::get(url).unwrap()).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionFailed, "{err:?}");
    let chain = format!("{err:?}");
    eprintln!("L5 {} refusal: {chain}", client_name());
    // reqwest's tunnel error names no status (plan 3.3f).
    if client_name() == "native" {
        assert!(chain.contains("503"), "{chain}");
    }
}
