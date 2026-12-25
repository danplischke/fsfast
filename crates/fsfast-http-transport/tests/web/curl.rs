//! L6: curl as a second client against the same servers. Where our response
//! and curl's differ, the difference is ours; where an expectation of the
//! other tests fails and curl agrees with us, it is the server's.

use std::process::Command;

use fsfast_http_transport::{HttpClient, HttpConfig, Method, ProxyConfig, Request};

use crate::support::*;

/// The fields that describe what is read, which no hop may change.
const FIELDS: [&str; 6] = [
    "content-length",
    "content-range",
    "content-type",
    "content-encoding",
    "etag",
    "location",
];

struct FromCurl {
    status: u16,
    version: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FromCurl {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Whether curl is there, with HTTP/2 and, for `proxy`, https proxies.
fn have_curl(proxy: bool) -> bool {
    let Ok(out) = Command::new("curl").arg("--version").output() else {
        eprintln!("L6 skipped: curl is not there");
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let has = |f: &str| text.split_whitespace().any(|w| w == f);
    let ok = has("HTTP2") && (!proxy || has("HTTPS-proxy"));
    if !ok {
        eprintln!("L6 skipped: curl lacks HTTP2 or HTTPS-proxy");
    }
    ok
}

fn curl(url: &str, proto: Proto, proxy: Option<&str>, extra: &[&str]) -> FromCurl {
    let dir = tempfile::tempdir().unwrap();
    let (head, body) = (dir.path().join("head"), dir.path().join("body"));
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "60", "--cacert"]).arg(ca());
    cmd.arg(match (proto.h2, proto.tls) {
        (false, _) => "--http1.1",
        (true, true) => "--http2",
        (true, false) => "--http2-prior-knowledge",
    });
    match proxy {
        // An empty list: the environment's NO_PROXY does not count.
        Some(p) => cmd
            .args(["--noproxy", "", "-x", p, "--proxy-cacert"])
            .arg(ca()),
        None => cmd.args(["--noproxy", "*"]),
    };
    cmd.args(extra).arg("-D").arg(&head);
    cmd.arg("-o").arg(&body).arg(url);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "curl {url}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let head = std::fs::read_to_string(&head).unwrap();
    // The last block: a CONNECT's answer comes first.
    let last = head
        .split("\r\n\r\n")
        .filter(|b| !b.is_empty())
        .last()
        .unwrap();
    let mut lines = last.lines();
    let mut status = lines.next().unwrap().split_whitespace();
    let version = status.next().unwrap().to_owned();
    FromCurl {
        version,
        status: status.next().unwrap().parse().unwrap(),
        headers: lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_owned()))
            .collect(),
        // curl makes no file for an empty body.
        body: std::fs::read(&body).unwrap_or_default(),
    }
}

/// A server both clients are sent to, if it and curl are there.
fn server_for_curl(what: &str, http: &str, https: &str) -> Option<Server> {
    let [http, https, _] = gate("L6", what, [http, https, "FSFAST_TEST_WEB_CA"])?;
    have_curl(false).then_some(Server { http, https })
}

/// One request by both clients.
struct Case {
    method: Method,
    path: &'static str,
    headers: &'static [(&'static str, &'static str)],
}

const fn case(
    method: Method,
    path: &'static str,
    headers: &'static [(&'static str, &'static str)],
) -> Case {
    Case {
        method,
        path,
        headers,
    }
}

const CASES: [Case; 9] = [
    case(Method::GET, "/hello.txt", &[]),
    case(Method::HEAD, "/8mib.bin", &[]),
    case(Method::GET, "/8mib.bin", &[("range", "bytes=1000-99999")]),
    case(Method::GET, "/8mib.bin", &[("range", "bytes=-100")]),
    case(Method::GET, "/8mib.bin", &[("range", "bytes=9000000-")]),
    case(Method::GET, "/redirect", &[]),
    case(Method::GET, "/nothing", &[]),
    case(Method::GET, "/chunked/8mib.bin", &[]),
    case(
        Method::GET,
        "/hello.txt",
        &[("if-modified-since", "Fri, 01 Jan 2100 00:00:00 GMT")],
    ),
];

async fn compare(base: &str, proto: Proto, proxy: Option<&str>) {
    let ours = HttpClient::new(HttpConfig {
        max_redirects: None,
        proxy: match proxy {
            Some(p) => ProxyConfig::Url {
                url: p.to_owned(),
                auth: None,
            },
            None => ProxyConfig::Disabled,
        },
        ..config(proto)
    })
    .unwrap();
    for case in CASES {
        let url = format!("{base}{}", case.path);
        let what = format!("{} {} {url} {:?}", proto.name, case.method, case.headers);
        let mut req = Request::new(case.method.clone(), &url).unwrap();
        let mut args: Vec<String> = Vec::new();
        if case.method == Method::HEAD {
            args.push("-I".into());
        }
        for (n, v) in case.headers {
            req = req.try_header(n, v).unwrap();
            args.push("-H".into());
            args.push(format!("{n}: {v}"));
        }
        for status in [404, 416] {
            req = req.allow_status(status);
        }
        let got = send(&ours, req)
            .await
            .unwrap_or_else(|e| panic!("{what}: {e:?}"));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let theirs = curl(&url, proto, proxy, &args);
        assert_eq!(got.status.as_u16(), theirs.status, "{what}: status");
        let version = if got.version == H2C.version() {
            "HTTP/2"
        } else {
            "HTTP/1.1"
        };
        assert_eq!(version, theirs.version, "{what}: version");
        for field in FIELDS {
            assert_eq!(got.header(field), theirs.header(field), "{what}: {field}");
        }
        // `-I` puts the head in the body file too.
        if case.method != Method::HEAD {
            same(&got.body, &theirs.body, &what);
        }
    }
}

// spec: none
// plan: L6. nginx: our responses and curl's, for every protocol.
#[tokio::test]
async fn curl_agrees_about_nginx() {
    let Some(s) = server_for_curl(
        "curl against nginx",
        "FSFAST_TEST_WEB_NGINX_HTTP",
        "FSFAST_TEST_WEB_NGINX_HTTPS",
    ) else {
        return;
    };
    for proto in [H1, H1_TLS, H2_TLS, H2C] {
        compare(s.base(proto), proto, None).await;
    }
}

// spec: none
// plan: L6. Caddy: our responses and curl's.
#[tokio::test]
async fn curl_agrees_about_caddy() {
    let Some(s) = server_for_curl(
        "curl against Caddy",
        "FSFAST_TEST_WEB_CADDY_HTTP",
        "FSFAST_TEST_WEB_CADDY_HTTPS",
    ) else {
        return;
    };
    for proto in [H1, H1_TLS, H2_TLS] {
        compare(s.base(proto), proto, None).await;
    }
}

// spec: none
// plan: L6. Through Envoy: tunnels, and forwarding over HTTP/1.1 (curl forwards
// over HTTP/1.1 only, so ours does here).
#[tokio::test]
async fn curl_agrees_through_envoy() {
    let Some([proxy, nginx, _]) = gate(
        "L6",
        "curl through Envoy",
        [
            "FSFAST_TEST_WEB_ENVOY",
            "FSFAST_TEST_WEB_NGINX_PROXIED",
            "FSFAST_TEST_WEB_CA",
        ],
    ) else {
        return;
    };
    if !have_curl(true) {
        return;
    }
    for proto in [H1_TLS, H2_TLS] {
        compare(&nginx, proto, Some(&proxy)).await;
    }
    compare(&crate::envoy::clear_text(&nginx), H1, Some(&proxy)).await;
}

// spec: none
// plan: L6. What one client uploads the other reads.
#[tokio::test]
async fn curl_and_we_read_each_others_uploads() {
    let Some(s) = server_for_curl(
        "curl uploads",
        "FSFAST_TEST_WEB_NGINX_HTTP",
        "FSFAST_TEST_WEB_NGINX_HTTPS",
    ) else {
        return;
    };
    let data = pattern(2 << 20, 9);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("upload");
    std::fs::write(&file, &data).unwrap();
    let file = file.to_str().unwrap();
    for proto in [H1_TLS, H2_TLS] {
        let c = client(proto);
        let url = |who: &str| {
            let name = format!("curl-{}-{who}", proto.name);
            format!("{}{}", s.base(proto), crate::nginx::upload_path(&name))
        };
        let theirs = curl(&url("theirs"), proto, None, &["-T", file]);
        send(&c, Request::put(&url("ours")).unwrap().body(data.clone()))
            .await
            .unwrap();
        same(&get(&c, &url("theirs")).await.body, &data, "curl's upload");
        same(&curl(&url("ours"), proto, None, &[]).body, &data, "ours");
        assert_eq!(theirs.status, 201, "{}", proto.name);
        for who in ["ours", "theirs"] {
            send(&c, Request::delete(&url(who)).unwrap()).await.unwrap();
        }
    }
}
