//! A4: the octets today's client writes, for 42 cases.
//!
//! Each case is a file in `tests/baseline/transcripts/`: every request that
//! reached one of the recording servers, in order, under a line that says
//! which server it was. The octets are written as Rust byte strings, one
//! line per line of the request.
//!
//! The normal run compares. To write the files anew (after a deliberate
//! change, with the diff read line by line):
//!
//! ```sh
//! FSFAST_WRITE_TRANSCRIPTS=1 cargo test -p fsfast-http-transport \
//!     --test baseline transcripts
//! ```
//!
//! What differs between runs and machines is replaced, and nothing else:
//!
//! * the port of each recording server, as `127.0.0.1:<port>`,
//!   `localhost:<port>` or `[::1]:<port>`, by its name (`{origin}`,
//!   `{other}`, `{secure}`, `{proxy}`): `127.0.0.1:{origin}`;
//! * the version in the default user agent: `fsfast/{version}`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use fsfast_core::ByteRange;
use fsfast_http_transport::{BasicAuth, HttpConfig, Method, Request, RequestBody};
use parking_lot::Mutex;
use tokio::net::{TcpListener, TcpStream};

use crate::peer::{
    Hellos, Io, accept_tls, client, config, exchange, outcome, proxied, read_request,
    reply_and_close, scratch_file, serve, serve_on, tls_config, trusting,
};

const WRITE: &str = "FSFAST_WRITE_TRANSCRIPTS";

type Log = Arc<Mutex<Vec<(&'static str, Vec<u8>)>>>;

/// The recording servers of one case.
struct World {
    log: Log,
    origin: SocketAddr,
    other: SocketAddr,
    secure: SocketAddr,
    proxy: SocketAddr,
}

/// Record requests and answer them: `/<status>/<server>` redirects to
/// `/done` on that server, anything else is a 200. One request per
/// connection, so that no transcript depends on connection reuse.
async fn record<S: Io>(name: &'static str, mut s: S, log: Log, targets: Arc<Mutex<Vec<String>>>) {
    let Some(raw) = read_request(&mut s).await else {
        return;
    };
    let line = String::from_utf8_lossy(&raw);
    let mut path = line.split(' ').nth(1).unwrap().split('/').skip(1);
    let (status, to) = (
        path.next().map(str::to_owned),
        path.next().map(str::to_owned),
    );
    log.lock().push((name, raw));
    let location = match (status.as_deref(), to.as_deref()) {
        (Some("301" | "302" | "303" | "307" | "308"), Some("same")) => targets.lock()[0].clone(),
        (Some("301" | "302" | "303" | "307" | "308"), Some("cross")) => targets.lock()[1].clone(),
        _ => {
            let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            return reply_and_close(s, ok).await;
        }
    };
    let reply = format!(
        "HTTP/1.1 {} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        status.unwrap()
    );
    reply_and_close(s, reply.as_bytes()).await;
}

async fn world(origin: TcpListener) -> World {
    let log = Log::default();
    let targets = Arc::new(Mutex::new(Vec::new()));
    let plain = |name: &'static str| {
        let (log, targets) = (log.clone(), targets.clone());
        move |_: usize, s: TcpStream| record(name, s, log.clone(), targets.clone())
    };
    let (origin, _) = serve_on(origin, plain("origin"));
    let (other, _) = serve(plain("other")).await;
    *targets.lock() = vec![
        format!("http://{origin}/done"),
        format!("http://{other}/done"),
    ];
    let (l, t) = (log.clone(), targets.clone());
    let (secure, _) = serve(move |_, s| {
        let (l, t) = (l.clone(), t.clone());
        async move {
            if let Some(tls) = accept_tls(s, tls_config(&[]), &Hellos::default()).await {
                record("secure", tls, l, t).await;
            }
        }
    })
    .await;
    let (l, t) = (log.clone(), targets.clone());
    let (proxy, _) = serve(move |_, mut s| {
        let (l, t) = (l.clone(), t.clone());
        async move {
            let mut first = [0; 8];
            // `CONNECT ` or the start of a request in absolute form.
            while s.peek(&mut first).await.is_ok_and(|n| (1..8).contains(&n)) {
                tokio::task::yield_now().await;
            }
            if &first != b"CONNECT " {
                return record("proxy", s, l, t).await;
            }
            let head = read_request(&mut s).await.unwrap();
            l.lock().push(("proxy", head));
            let mut up = TcpStream::connect(secure).await.unwrap();
            let ok = b"HTTP/1.1 200 Connection established\r\n\r\n";
            tokio::io::AsyncWriteExt::write_all(&mut s, ok)
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
        }
    })
    .await;
    World {
        log,
        origin,
        other,
        secure,
        proxy,
    }
}

impl World {
    /// Everything recorded since the last call, as text.
    fn take(&self) -> String {
        let mut out = String::new();
        for (server, raw) in self.log.lock().drain(..) {
            out.push_str(&format!("to {server}:\n"));
            for line in raw.split_inclusive(|&b| b == b'\n') {
                out.push_str(&format!("  \"{}\"\n", line.escape_ascii()));
            }
        }
        for (name, addr) in [
            ("origin", self.origin),
            ("other", self.other),
            ("secure", self.secure),
            ("proxy", self.proxy),
        ] {
            for host in ["127.0.0.1", "localhost", "[::1]"] {
                out = out.replace(
                    &format!("{host}:{}", addr.port()),
                    &format!("{host}:{{{name}}}"),
                );
            }
        }
        out.replace(
            concat!("fsfast/", env!("CARGO_PKG_VERSION")),
            "fsfast/{version}",
        )
    }
}

/// The bodies of the cases: every way a body can be given.
#[derive(Clone, Copy, Debug)]
enum Body {
    Empty,
    Bytes,
    Chunks,
    File,
    SizedStream,
    Stream,
}

impl Body {
    fn build(self) -> RequestBody {
        let parts = || [Bytes::from_static(b"first "), Bytes::from_static(b"second")];
        match self {
            Body::Empty => RequestBody::Empty,
            Body::Bytes => Bytes::from_static(b"in one piece").into(),
            Body::Chunks => RequestBody::chunks(parts().to_vec()),
            Body::File => RequestBody::File {
                path: scratch_file("transcript-body", "from a file"),
                len: 11,
            },
            Body::SizedStream => {
                RequestBody::stream(futures::stream::iter(parts().map(Ok)), Some(12))
            }
            Body::Stream => RequestBody::stream(futures::stream::iter(parts().map(Ok)), None),
        }
    }
}

fn request(method: &Method, url: &str, body: Body) -> Request {
    Request::new(method.clone(), url)
        .unwrap()
        .body(body.build())
}

/// Compare the transcript of a case with its file, or write it.
struct Cases {
    written: Vec<String>,
    wrong: Vec<String>,
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/baseline/transcripts")
}

impl Cases {
    fn file(&mut self, name: &str, got: &str) {
        let path = dir().join(format!("{name}.txt"));
        self.written.push(format!("{name}.txt"));
        if std::env::var_os(WRITE).is_some() {
            std::fs::create_dir_all(dir()).unwrap();
            std::fs::write(&path, got).unwrap();
            return;
        }
        // A checkout on Windows may have CRLF line ends in the file; the
        // octets of the request are escaped, so they are not affected.
        let mut want = std::fs::read_to_string(&path).unwrap_or_default();
        let native = std::env::var("FSFAST_HTTP_CLIENT").is_ok_and(|v| v == "native");
        if native {
            want = allowed_for_native(name, want);
        }
        let same = if native {
            any_field_order(&want) == any_field_order(got)
        } else {
            want.lines().eq(got.lines())
        };
        if !same {
            self.wrong
                .push(format!("== {name}\n-- recorded\n{want}\n-- now\n{got}"));
        }
    }
}

/// The allow-list of plan K1 and 7.11: where our client is meant to write
/// something else than what was recorded. Besides these only the order of
/// the fields differs: ours writes `host` and the framing first (RFC 9110,
/// 7.2), and reqwest reorders them on a redirect.
fn allowed_for_native(name: &str, recorded: String) -> String {
    if name != "ipv6-proxy-https" {
        return recorded;
    }
    // Today's client opens the tunnel and then fails on the bracketed name;
    // ours goes on and sends the request through it.
    recorded.replace(
        "# GET: ConnectionFailed, retryable: connection failed",
        "# GET: 200 HTTP/1.1 \"\"",
    ) + concat!(
        "to secure:\n",
        "  \"GET /a HTTP/1.1\\r\\n\"\n",
        "  \"accept: */*\\r\\n\"\n",
        "  \"user-agent: fsfast/{version}\\r\\n\"\n",
        "  \"host: [2001:db8::1]\\r\\n\"\n",
        "  \"\\r\\n\"\n",
    )
}

/// The lines, the field lines of each request head sorted: the order of
/// fields with different names means nothing (RFC 9110, 5.3), and every
/// name here has one line.
fn any_field_order(transcript: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    // Where the field lines of the head being read begin.
    let mut fields = None;
    for line in transcript.lines() {
        if line.ends_with(" HTTP/1.1\\r\\n\"") {
            out.push(line);
            fields = Some(out.len());
            continue;
        }
        if line.trim() == "\"\\r\\n\""
            && let Some(at) = fields.take()
            && let Some(head) = out.get_mut(at..)
        {
            head.sort_unstable();
        }
        out.push(line);
    }
    out
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A4.
// plan: A4
#[tokio::test]
async fn requests_are_written_as_recorded() {
    let w = world(TcpListener::bind("127.0.0.1:0").await.unwrap()).await;
    let origin = format!("http://{}", w.origin);
    let mut cases = Cases {
        written: Vec::new(),
        wrong: Vec::new(),
    };
    let ok = |r: Result<_, _>| assert!(outcome(&r).starts_with("200 "), "{}", outcome(&r));

    // Nine methods without a body.
    let c = client(config());
    let propfind = Method::from_bytes(b"PROPFIND").unwrap();
    for method in [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        propfind,
    ] {
        ok(exchange(&c, request(&method, &format!("{origin}/a/b"), Body::Empty)).await);
        let name = format!("method-{}", method.as_str().to_ascii_lowercase());
        cases.file(&name, &w.take());
    }

    // Ten bodies. A client that follows redirects sends `Bytes` in another
    // way than one that does not.
    let no_redirects = client(HttpConfig {
        max_redirects: None,
        ..config()
    });
    for (name, c, method, body) in [
        ("put-bytes", &c, Method::PUT, Body::Bytes),
        (
            "put-bytes-no-redirects",
            &no_redirects,
            Method::PUT,
            Body::Bytes,
        ),
        ("put-chunks", &c, Method::PUT, Body::Chunks),
        ("put-file", &c, Method::PUT, Body::File),
        ("put-sized-stream", &c, Method::PUT, Body::SizedStream),
        ("put-stream", &c, Method::PUT, Body::Stream),
        ("post-bytes", &c, Method::POST, Body::Bytes),
        ("post-stream", &c, Method::POST, Body::Stream),
        ("patch-bytes", &c, Method::PATCH, Body::Bytes),
        ("delete-bytes", &c, Method::DELETE, Body::Bytes),
    ] {
        ok(exchange(c, request(&method, &format!("{origin}/a/b"), body)).await);
        cases.file(&format!("body-{name}"), &w.take());
    }

    // Six ways to add to a request.
    let mut with_headers = config();
    with_headers.set_header("X-Default", "one").unwrap();
    with_headers.set_header("Accept", "text/plain").unwrap();
    let with_auth = HttpConfig {
        auth: Some(BasicAuth::new("user", "pass word")),
        ..config()
    };
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    let with_cookies = HttpConfig {
        cookies: vec![pair("a", "1"), pair("b", "2")],
        ..config()
    };
    let with_params = HttpConfig {
        query: vec![pair("key", "a value"), pair("k&y", "é")],
        ..config()
    };
    let with_agent = HttpConfig {
        user_agent: Some("agent/1".to_owned()),
        ..config()
    };
    let get = |path: &str| Request::get(&format!("{origin}{path}")).unwrap();
    for (name, cfg, req) in [
        (
            "default-headers",
            with_headers,
            get("/a").try_header("X-Request", "two").unwrap(),
        ),
        ("basic-auth", with_auth.clone(), get("/a")),
        ("cookies", with_cookies.clone(), get("/a")),
        ("params", with_params, get("/a%20b/%C3%A9?q=1#fragment")),
        ("user-agent", with_agent, get("/a")),
        (
            "range",
            config(),
            get("/a").range(ByteRange::Bounded { start: 5, end: 10 }),
        ),
    ] {
        ok(exchange(&client(cfg), req).await);
        cases.file(&format!("config-{name}"), &w.take());
    }

    // Ten files of redirects: five statuses, to the same origin and to
    // another, each with every method and kind of body that they treat
    // differently. The client has credentials and a cookie to lose.
    let c = client(HttpConfig {
        cookies: with_cookies.cookies,
        ..with_auth
    });
    for to in ["same", "cross"] {
        for status in [301, 302, 303, 307, 308] {
            let mut all = String::new();
            for (method, body) in [
                (Method::GET, Body::Empty),
                (Method::HEAD, Body::Empty),
                (Method::DELETE, Body::Empty),
                (Method::POST, Body::Empty),
                (Method::POST, Body::Bytes),
                (Method::POST, Body::Chunks),
                (Method::POST, Body::Stream),
                (Method::PUT, Body::Bytes),
                (Method::PUT, Body::File),
                (Method::PUT, Body::Stream),
            ] {
                let mut req = request(&method, &format!("{origin}/{status}/{to}"), body);
                if !matches!(body, Body::Empty) {
                    for (name, value) in [
                        ("Content-Type", "text/plain"),
                        ("Content-Encoding", "identity"),
                        ("Content-Language", "en"),
                    ] {
                        req = req.try_header(name, value).unwrap();
                    }
                }
                let r = exchange(&c, req).await;
                all.push_str(&format!("# {method} {body:?}: {}\n", outcome(&r)));
                all.push_str(&w.take());
            }
            cases.file(&format!("redirect-{status}-{to}-origin"), &all);
        }
    }

    // Four ways through a proxy.
    let proxy = format!("http://{}", w.proxy);
    let secure = format!("https://localhost:{}", w.secure.port());
    let auth = || Some(BasicAuth::new("proxy", "hunter2"));
    for (name, auth, url) in [
        ("http", None, format!("{origin}/a?b")),
        ("http-auth", auth(), format!("{origin}/a?b")),
        ("https", None, format!("{secure}/a?b")),
        ("https-auth", auth(), format!("{secure}/a?b")),
    ] {
        let c = client(proxied(trusting(), proxy.clone(), auth));
        ok(exchange(&c, Request::get(&url).unwrap()).await);
        cases.file(&format!("proxy-{name}"), &w.take());
    }

    // Three with an IPv6 literal.
    let c = client(proxied(config(), proxy.clone(), None));
    ok(exchange(&c, Request::get("http://[2001:db8::1]:8080/a").unwrap()).await);
    cases.file("ipv6-proxy-http", &w.take());
    // Fails today: the tunnel is opened, and then reqwest takes the address
    // with its brackets for the server's name ("Invalid Server Name"), also
    // with certificate checks off.
    let c = client(proxied(
        HttpConfig {
            tls_verify: false,
            ..config()
        },
        proxy,
        None,
    ));
    let r = exchange(&c, Request::get("https://[2001:db8::1]/a").unwrap()).await;
    let name = "ipv6-proxy-https";
    cases.file(name, &format!("# GET: {}\n{}", outcome(&r), w.take()));
    match TcpListener::bind("[::1]:0").await {
        Ok(listener) => {
            let w = world(listener).await;
            let url = format!("http://{}/a", w.origin);
            ok(exchange(&client(config()), Request::get(&url).unwrap()).await);
            cases.file("ipv6-direct", &w.take());
        }
        Err(e) => {
            println!("skipped: the case ipv6-direct, no IPv6 loopback here ({e})");
            cases.written.push("ipv6-direct.txt".to_owned());
        }
    }

    assert!(
        cases.wrong.is_empty(),
        "{} transcripts differ ({WRITE}=1 writes them anew):\n{}",
        cases.wrong.len(),
        cases.wrong.join("\n")
    );
    // No file is left over that no case compares.
    let mut files: Vec<_> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    cases.written.sort();
    assert_eq!(files, cases.written);
    assert_eq!(files.len(), 42);
}
