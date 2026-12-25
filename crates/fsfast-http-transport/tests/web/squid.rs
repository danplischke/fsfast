//! L5: squid as an http proxy with Basic authentication. It has no pinned
//! image until the owner names one (decision O17), so these tests skip.

use fsfast_core::{Detail, ErrorKind};
use fsfast_http_transport::{BasicAuth, HttpClient, HttpConfig, ProxyConfig, Request};

use crate::support::*;

struct Squid {
    url: String,
    auth: BasicAuth,
    origin: String,
}

fn squid(what: &str) -> Option<Squid> {
    let [url, user, password, origin, _] = gate(
        "L5",
        what,
        [
            "FSFAST_TEST_WEB_SQUID",
            "FSFAST_TEST_WEB_SQUID_USER",
            "FSFAST_TEST_WEB_SQUID_PASSWORD",
            "FSFAST_TEST_WEB_NGINX_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    )?;
    Some(Squid {
        url,
        auth: BasicAuth::new(user, password),
        origin,
    })
}

fn through(url: &str, auth: Option<BasicAuth>) -> HttpClient {
    HttpClient::new(HttpConfig {
        proxy: ProxyConfig::Url {
            url: url.to_owned(),
            auth,
        },
        ..config(H2_TLS)
    })
    .unwrap()
}

// spec: none
// plan: L5, E8, E9. A tunnel and a forwarded request with credentials, which
// no origin sees.
#[tokio::test]
async fn squid_tunnels_and_forwards_with_basic_authentication() {
    let Some(s) = squid("squid") else { return };
    let c = through(&s.url, Some(s.auth.clone()));
    for origin in [s.origin.clone(), crate::envoy::clear_text(&s.origin)] {
        let echo = get(&c, &format!("{origin}/echo-proxy-auth")).await;
        same(&echo.body, b"proxy-auth=\n", &origin);
        let big = get(&c, &format!("{origin}/8mib.bin")).await;
        same(&big.body, &served("8mib.bin"), &origin);
    }
}

// spec: none
// plan: L5, E8. Without credentials squid answers 407: for a tunnel a failed
// connection, for a forwarded request the response itself.
#[tokio::test]
async fn squid_without_credentials() {
    let Some(s) = squid("squid, no credentials") else {
        return;
    };
    let c = through(&s.url, None);
    let tunnel = Request::get(&format!("{}/hello.txt", s.origin)).unwrap();
    let err = send(&c, tunnel).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionFailed, "{err:?}");
    let url = format!("{}/hello.txt", crate::envoy::clear_text(&s.origin));
    let err = send(&c, Request::get(&url).unwrap()).await.unwrap_err();
    assert!(err.details().contains(&Detail::Http(407)), "{err:?}");
}
