//! Tests of the connector (plan 4, group E): a scripted resolver and dialer
//! on tokio's paused clock for the timing, rustls servers and the raw
//! ClientHello for TLS.

#[path = "../../../tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use fsfast_core::{Error, ErrorKind};
use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{CipherSuite, HandshakeKind, ServerConfig};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::TcpListener;
use tokio::time::Instant;
use url::Url;

use super::connect::*;
use crate::config::HttpConfig;
use crate::resolver::RotatingResolver;

const MS: Duration = Duration::from_millis(1);

fn v4(last: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, last], 0))
}

fn v6(last: u16) -> SocketAddr {
    SocketAddr::from(([0xfd00, 0, 0, 0, 0, 0, 0, last], 0))
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn connector(cfg: &HttpConfig) -> Connector {
    Connector::new(cfg).unwrap()
}

/// A resolver with one answer.
#[derive(Debug, Default)]
struct Names {
    answer: Vec<SocketAddr>,
    delay: Duration,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Resolve for Names {
    fn resolve(&self, host: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        self.asked.lock().push(host.to_owned());
        let (answer, delay) = (self.answer.clone(), self.delay);
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(answer)
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Act {
    Accept(Duration),
    Refuse(Duration),
    Hang,
}

/// What the dialer was asked: when (from its creation) and for which address,
/// and which attempts were given up.
#[derive(Default)]
struct Log {
    dialed: Mutex<Vec<(Duration, SocketAddr)>>,
    dropped: Mutex<Vec<SocketAddr>>,
    peers: Mutex<Vec<DuplexStream>>,
}

impl Log {
    fn times(&self) -> Vec<u128> {
        self.dialed
            .lock()
            .iter()
            .map(|(t, _)| t.as_millis())
            .collect()
    }

    fn addrs(&self) -> Vec<SocketAddr> {
        self.dialed.lock().iter().map(|(_, a)| *a).collect()
    }
}

struct Script {
    acts: HashMap<IpAddr, Act>,
    start: Instant,
    log: Arc<Log>,
}

/// Records an attempt that was dropped before it finished.
struct Pending(Option<(Arc<Log>, SocketAddr)>);

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some((log, addr)) = self.0.take() {
            log.dropped.lock().push(addr);
        }
    }
}

impl Dial for Script {
    fn dial(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        self.log.dialed.lock().push((self.start.elapsed(), addr));
        // An address the script does not name accepts at once.
        let act = self.acts.get(&addr.ip()).copied();
        let act = act.unwrap_or(Act::Accept(Duration::ZERO));
        let log = self.log.clone();
        let pending = Pending(Some((log.clone(), addr)));
        Box::pin(async move {
            // The whole guard moves in: it is dropped with this future.
            let mut pending = pending;
            let done = match act {
                Act::Accept(after) => {
                    tokio::time::sleep(after).await;
                    let (ours, theirs) = tokio::io::duplex(1 << 16);
                    log.peers.lock().push(theirs);
                    Ok(Box::new(ours) as Box<dyn Stream>)
                }
                Act::Refuse(after) => {
                    tokio::time::sleep(after).await;
                    Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        format!("refused by {}", addr.ip()),
                    ))
                }
                Act::Hang => std::future::pending().await,
            };
            pending.0 = None;
            done
        })
    }
}

/// A connector whose names resolve to `answer` and whose dialer follows
/// `acts`.
fn scripted(
    cfg: &HttpConfig,
    answer: &[SocketAddr],
    acts: &[(SocketAddr, Act)],
) -> (Connector, Arc<Log>) {
    let log = Arc::new(Log::default());
    let dialer = Script {
        acts: acts.iter().map(|(a, act)| (a.ip(), *act)).collect(),
        start: Instant::now(),
        log: log.clone(),
    };
    let names = Names {
        answer: answer.to_vec(),
        ..Names::default()
    };
    let c = connector(cfg)
        .with_resolver(Arc::new(names))
        .with_dialer(Arc::new(dialer));
    (c, log)
}

async fn connect(c: &Connector, to: &str) -> Result<Connected, Error> {
    c.connect(&url(to), false, "p").await
}

fn source_text(e: &Error) -> String {
    std::error::Error::source(e)
        .map(ToString::to_string)
        .unwrap_or_default()
}

// ---- E1: address fallback ----

// plan: E1
// spec: RFC8305:5:1 RFC8305:5:2 RFC8305:5:8 RFC8305:5:4 RFC8305:2:1 RFC8305:4:1
// RFC 8305, 5: one attempt at a time, the next after the Connection Attempt
// Delay; the first success cancels the rest.
#[tokio::test(start_paused = true)]
async fn e1_the_next_attempt_starts_after_300_ms_and_the_winner_cancels_the_rest() {
    let addrs = [v4(1), v4(2), v4(3), v4(4)];
    let (c, log) = scripted(
        &HttpConfig::default(),
        &addrs,
        &[(v4(1), Act::Hang), (v4(2), Act::Hang)],
    );
    let t = Instant::now();
    connect(&c, "http://name/").await.unwrap();
    assert_eq!(t.elapsed(), 600 * MS);
    assert_eq!(log.times(), [0, 300, 600]);
    let mut dropped = log.dropped.lock().clone();
    dropped.sort();
    assert_eq!(dropped.len(), 2, "{dropped:?}");
}

// plan: E1
// spec: RFC8305:5:5
// RFC 8305, 5: after a success no further address is attempted, also when
// the winner then fails in TLS.
#[tokio::test(start_paused = true)]
async fn e1_no_attempt_follows_a_success() {
    let (c, log) = scripted(&HttpConfig::default(), &[v4(1), v4(2)], &[]);
    let e = connect(&c, "https://localhost/");
    // The peer closes: the handshake fails.
    let close = async {
        tokio::time::sleep(MS).await;
        log.peers.lock().clear();
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let (r, ()) = tokio::join!(e, close);
    assert_eq!(r.unwrap_err().kind(), ErrorKind::ConnectionFailed);
    assert_eq!(log.times(), [0]);
}

// plan: E1
// spec: RFC8305:5:13 RFC8305:8:5
// RFC 8305, 5: a failed attempt brings the next one forward, but not to
// less than 10 ms after the previous start.
#[tokio::test(start_paused = true)]
async fn e1_a_failure_starts_the_next_attempt_at_once_but_not_before_10_ms() {
    for (refusal, second) in [(Duration::ZERO, 10), (100 * MS, 100)] {
        let (c, log) = scripted(
            &HttpConfig::default(),
            &[v4(1), v4(2)],
            &[(v4(1), Act::Refuse(refusal))],
        );
        connect(&c, "http://name/").await.unwrap();
        assert_eq!(log.times(), [0, second]);
    }
}

// plan: E1
// spec: RFC8305:5:3
// RFC 8305, 5: a later attempt does not disturb an earlier one, which can
// still win.
#[tokio::test(start_paused = true)]
async fn e1_an_earlier_attempt_goes_on_and_can_win() {
    let (c, log) = scripted(
        &HttpConfig::default(),
        &[v4(1), v4(2), v4(3)],
        &[(v4(1), Act::Accept(400 * MS)), (v4(2), Act::Hang)],
    );
    let t = Instant::now();
    connect(&c, "http://name/").await.unwrap();
    assert_eq!(t.elapsed(), 400 * MS);
    assert_eq!(log.times(), [0, 300]);
    assert_eq!(log.dropped.lock().len(), 1);
}

// plan: E1
// spec: none
// Plan E1: the next attempt follows the failure of the previous one; the
// failure of an older one changes nothing.
#[tokio::test(start_paused = true)]
async fn e1_an_older_failure_does_not_bring_the_next_attempt_forward() {
    let (c, log) = scripted(
        &HttpConfig::default(),
        &[v4(1), v4(2), v4(3)],
        &[(v4(1), Act::Refuse(350 * MS)), (v4(2), Act::Hang)],
    );
    connect(&c, "http://name/").await.unwrap();
    assert_eq!(log.times(), [0, 300, 600]);
}

// plan: E1
// spec: none
// Plan 7.3 and 7.9 row 2: `connect_timeout` bounds the lookup, the attempts
// and the handshake together, and is reported as a timeout.
#[tokio::test(start_paused = true)]
async fn e1_the_connect_timeout_bounds_all_of_it() {
    let cfg = HttpConfig {
        connect_timeout: Some(1000 * MS),
        ..HttpConfig::default()
    };
    // Attempts that hang.
    let (c, log) = scripted(
        &cfg,
        &[v4(1), v4(2)],
        &[(v4(1), Act::Hang), (v4(2), Act::Hang)],
    );
    // A lookup that is too slow.
    let (slow, slow_log) = scripted(&cfg, &[v4(1)], &[]);
    let slow = slow.with_resolver(Arc::new(Names {
        answer: vec![v4(1)],
        delay: 2000 * MS,
        ..Names::default()
    }));
    // A server that accepts and never answers the handshake.
    let (mute, _peers) = scripted(&cfg, &[v4(1)], &[]);
    for (c, to) in [
        (&c, "http://name/"),
        (&slow, "http://name/"),
        (&mute, "https://name/"),
    ] {
        let t = Instant::now();
        let e = connect(c, to).await.unwrap_err();
        assert_eq!(t.elapsed(), 1000 * MS, "{e}");
        assert_eq!(e.kind(), ErrorKind::Timeout);
        assert_eq!(e.message(), "request timed out");
        assert!(e.is_retryable());
    }
    assert_eq!(log.dropped.lock().len(), 2);
    assert!(slow_log.times().is_empty());
}

// plan: E1
// spec: RFC8305:4:1
// RFC 8305, 4: every address is a candidate; when all fail the error is the
// last one's.
#[tokio::test(start_paused = true)]
async fn e1_all_addresses_failing_reports_the_last_failure() {
    let addrs = [v6(1), v6(2), v4(1), v4(2)];
    let acts: Vec<_> = addrs
        .iter()
        .map(|&a| (a, Act::Refuse(Duration::ZERO)))
        .collect();
    let (c, log) = scripted(&HttpConfig::default(), &addrs, &acts);
    let e = connect(&c, "http://name/").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
    assert_eq!(e.message(), "connection failed");
    assert!(e.is_retryable());
    assert_eq!(log.times().len(), 4);
    assert!(source_text(&e).contains("10.0.0.2"), "{}", source_text(&e));

    let (c, _) = scripted(&HttpConfig::default(), &[], &[]);
    let e = connect(&c, "http://name/").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
    assert!(source_text(&e).contains("no addresses"));
}

// plan: E1
// spec: RFC8305:4:7 RFC8305:4:8 RFC8305:4:9 RFC8305:4:10 RFC8305:8:2
// RFC 8305, 4: families alternate, the first address's family first, in the
// resolver's order within each. Duplicates are attempted once.
#[tokio::test(start_paused = true)]
async fn e1_families_are_interleaved_in_the_resolvers_order() {
    for (answer, expected) in [
        (
            vec![v6(1), v6(2), v6(3), v4(1), v4(2)],
            vec![v6(1), v4(1), v6(2), v4(2), v6(3)],
        ),
        (vec![v4(1), v4(2), v6(1)], vec![v4(1), v6(1), v4(2)]),
        (vec![v4(1), v4(2), v4(1)], vec![v4(1), v4(2)]),
    ] {
        let acts: Vec<_> = answer
            .iter()
            .map(|&a| (a, Act::Refuse(Duration::ZERO)))
            .collect();
        let (c, log) = scripted(&HttpConfig::default(), &answer, &acts);
        connect(&c, "http://name:81/").await.unwrap_err();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|a| SocketAddr::new(a.ip(), 81))
            .collect();
        assert_eq!(log.addrs(), expected);
    }
}

// plan: E1
// spec: RFC8305:5:12 RFC8305:5:14 RFC8305:5:15 RFC8305:5:16 RFC8305:8:4 RFC8305:8:6
// RFC 8305, 5 and 8: the delay has a lower bound of at least 10 ms
// (recommended 100 ms) and an upper bound of 2 s.
#[test]
fn e1_the_delay_is_within_its_bounds() {
    assert!(ATTEMPT_DELAY >= Duration::from_millis(100));
    assert!(ATTEMPT_DELAY <= Duration::from_secs(2));
    assert_eq!(ATTEMPT_FLOOR, Duration::from_millis(10));
}

// plan: E1
// spec: none
// Deviation from RFC 8305, 5 and 8: 300 ms, the value of the client before (plan 1.1), not the
// recommended 250 ms.
#[test]
fn e1_the_delay_is_300_ms() {
    assert_eq!(ATTEMPT_DELAY, Duration::from_millis(300));
}

// plan: E1
// spec: none
// Deviation from RFC 8305, 3: one lookup (getaddrinfo, through tokio) answers for both
// families at once. There is no per-family query, no Resolution Delay, and
// nothing changes in a race that has started.
#[tokio::test(start_paused = true)]
async fn e1_attempts_start_when_the_one_lookup_has_answered() {
    let (c, log) = scripted(&HttpConfig::default(), &[], &[]);
    let names = Names {
        answer: vec![v4(1), v6(1)],
        delay: 70 * MS,
        ..Names::default()
    };
    let asked = names.asked.clone();
    connect(&c.with_resolver(Arc::new(names)), "http://name/")
        .await
        .unwrap();
    assert_eq!(asked.lock().len(), 1);
    assert_eq!(log.times(), [70]);
}

// plan: E1
// spec: none
// Deviation from RFC 8305, 7: no NAT64 prefix discovery and no synthesis; an IPv4 literal is
// dialed as it is, and a name's IPv4 addresses as answered.
#[tokio::test(start_paused = true)]
async fn e1_no_ipv6_address_is_synthesised() {
    let (c, log) = scripted(&HttpConfig::default(), &[v4(7)], &[]);
    connect(&c, "http://192.0.2.1/").await.unwrap();
    connect(&c, "http://name/").await.unwrap();
    assert_eq!(
        log.addrs(),
        [
            SocketAddr::from(([192, 0, 2, 1], 80)),
            SocketAddr::from(([10, 0, 0, 7], 80))
        ]
    );
}

// ---- E2: the resolver hook ----

// plan: E2
// spec: RFC9110:4.3.2:1 RFC9110:4.3.2:2 RFC9110:4.3.2:3
// Plan E2: one lookup per connection, none for a literal; the URL's port is
// dialed, and an IPv6 zone from the resolver is kept.
#[tokio::test(start_paused = true)]
async fn e2_the_resolver_is_asked_once_per_connection_and_never_for_a_literal() {
    let zoned = SocketAddr::V6(std::net::SocketAddrV6::new(
        "fe80::1".parse().unwrap(),
        0,
        0,
        3,
    ));
    let (c, log) = scripted(&HttpConfig::default(), &[], &[]);
    let names = Names {
        answer: vec![zoned],
        ..Names::default()
    };
    let asked = names.asked.clone();
    let c = c.with_resolver(Arc::new(names));
    connect(&c, "http://one:8080/a").await.unwrap();
    // No server answers this handshake: the lookup and the dial are enough.
    let _ = tokio::time::timeout(MS, connect(&c, "https://two/")).await;
    assert_eq!(*asked.lock(), ["one", "two"]);
    connect(&c, "http://127.0.0.1/").await.unwrap();
    connect(&c, "http://[::1]:8080/").await.unwrap();
    assert_eq!(asked.lock().len(), 2);
    let dialed = log.addrs();
    let SocketAddr::V6(first) = dialed[0] else {
        panic!("{dialed:?}");
    };
    assert_eq!((first.port(), first.scope_id()), (8080, 3));
    assert_eq!(dialed[1].port(), 443);
    assert_eq!(dialed[3], "[::1]:8080".parse().unwrap());
}

/// A rotating resolver over a fixed answer.
#[derive(Debug)]
struct Rotated(RotatingResolver, Vec<SocketAddr>);

impl Resolve for Rotated {
    fn resolve(&self, _: &str) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        self.0.rotated(std::future::ready(Ok(self.1.clone())))
    }
}

// plan: E2
// spec: none
// Deviation from RFC 8305, 4, with `rotate_dns`: the system's order within a family is given up
// so that connections spread; families stay where they were.
#[tokio::test(start_paused = true)]
async fn e2_rotate_dns_rotates_within_each_family() {
    let answer = vec![v6(1), v6(2), v4(1), v4(2), v4(3)];
    let acts: Vec<_> = answer
        .iter()
        .map(|&a| (a, Act::Refuse(Duration::ZERO)))
        .collect();
    let (c, log) = scripted(&HttpConfig::default(), &[], &acts);
    let c = c.with_resolver(Arc::new(Rotated(RotatingResolver::new(), answer)));
    for _ in 0..2 {
        connect(&c, "http://name/").await.unwrap_err();
    }
    let dialed: Vec<IpAddr> = log.addrs().iter().map(SocketAddr::ip).collect();
    let ips = |a: &[SocketAddr]| a.iter().map(SocketAddr::ip).collect::<Vec<_>>();
    assert_eq!(dialed[..5], ips(&[v6(1), v4(1), v6(2), v4(2), v4(3)]));
    assert_eq!(dialed[5..], ips(&[v6(2), v4(2), v6(1), v4(3), v4(1)]));
}

// plan: E2
// spec: none
// The option picks the resolver; the system one answers for localhost.
#[tokio::test]
async fn e2_rotate_dns_selects_the_rotating_resolver() {
    for (rotate_dns, name) in [(false, "SystemResolver"), (true, "RotatingResolver")] {
        let cfg = HttpConfig {
            rotate_dns,
            ..HttpConfig::default()
        };
        let c = connector(&cfg);
        assert!(format!("{c:?}").contains(name), "{c:?}");
    }
    for r in [&SystemResolver as &dyn Resolve, &RotatingResolver::new()] {
        let addrs = r.resolve("localhost").await.unwrap();
        assert!(!addrs.is_empty() && addrs.iter().all(|a| a.ip().is_loopback()));
    }
}

// ---- TLS helpers ----

pub(super) fn server_config(alpn: &[&[u8]]) -> Arc<ServerConfig> {
    server_config_with(common::CERT, alpn)
}

/// As [`server_config`], with another certificate for the same key.
fn server_config_with(pem: &str, alpn: &[&[u8]]) -> Arc<ServerConfig> {
    server_config_from(rustls::crypto::aws_lc_rs::default_provider(), pem, alpn)
}

fn server_config_from(
    provider: rustls::crypto::CryptoProvider,
    pem: &str,
    alpn: &[&[u8]],
) -> Arc<ServerConfig> {
    let cert = CertificateDer::from_pem_slice(pem.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(common::KEY.as_bytes()).unwrap();
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(config)
}

fn ca_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("ca.pem");
    std::fs::write(&path, common::CERT).unwrap();
    path
}

pub(super) fn trusting(dir: &tempfile::TempDir) -> HttpConfig {
    HttpConfig {
        ca_bundle: Some(ca_file(dir)),
        ..HttpConfig::default()
    }
}

/// Dials `0` whatever address is asked for.
struct Redirect(SocketAddr);

impl Dial for Redirect {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let to = self.0;
        Box::pin(async move { Ok(Box::new(dial_tcp(to).await?) as Box<dyn Stream>) })
    }
}

/// A TLS server that writes `x` on each connection, records how it was
/// agreed and reads to the end.
async fn tls_server(alpn: &[&[u8]]) -> (SocketAddr, Arc<Mutex<Vec<(HandshakeKind, Vec<u8>)>>>) {
    serve_tls(server_config(alpn)).await
}

async fn serve_tls(
    config: Arc<ServerConfig>,
) -> (SocketAddr, Arc<Mutex<Vec<(HandshakeKind, Vec<u8>)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, log) = (acceptor.clone(), log.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let session = tls.get_ref().1;
                log.lock().push((
                    session.handshake_kind().unwrap(),
                    session.alpn_protocol().unwrap_or_default().to_vec(),
                ));
                let _ = tls.write_all(b"x").await;
                let mut rest = Vec::new();
                let _ = tls.read_to_end(&mut rest).await;
            });
        }
    });
    (addr, seen)
}

/// Connect and read the server's octet, which also takes in the session
/// tickets sent before it.
async fn read_x(c: &Connector, to: &str, http1_only: bool) -> Result<Protocol, Error> {
    let mut conn = c.connect(&url(to), http1_only, "p").await?;
    assert_eq!(conn.stream.read_u8().await.unwrap(), b'x');
    Ok(conn.protocol)
}

fn assert_tls_failure(r: Result<Protocol, Error>, what: &str) {
    let e = r.expect_err(what);
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{what}: {e}");
    assert_eq!(e.message(), "TLS handshake failed", "{what}");
    assert!(!e.is_retryable(), "{what}");
}

// ---- E3, E12: certificates and names ----

// plan: E3, E12
// spec: RFC9110:4.3.4:2 RFC9110:4.3.4:7 RFC9110:4.3.4:11 RFC9110:4.3.4:12 RFC9110:17.1:1 RFC9110:4.3.3:3
// spec: RFC8305:10:1
// The three cases of tests/tls.rs, and the name check: a certificate for
// another name or address is refused whichever address answered, unless
// verification is off.
#[tokio::test]
async fn e3_certificates_and_names_are_verified() {
    let (server, _) = tls_server(&[]).await;
    let port = server.port();
    let dir = tempfile::tempdir().unwrap();
    let names = || {
        Arc::new(Names {
            answer: vec!["127.0.0.1:0".parse().unwrap()],
            ..Names::default()
        })
    };
    let to = |host: &str| format!("https://{host}:{port}/");

    // Unknown issuer.
    let c = connector(&HttpConfig::default()).with_resolver(names());
    assert_tls_failure(read_x(&c, &to("localhost"), false).await, "unknown issuer");

    // The certificate as an extra root: its names, and only those.
    let c = connector(&trusting(&dir))
        .with_resolver(names())
        .with_dialer(Arc::new(Redirect(server)));
    for host in ["localhost", "127.0.0.1"] {
        read_x(&c, &to(host), false).await.expect(host);
    }
    for host in ["other.test", "10.1.2.3", "[::1]"] {
        assert_tls_failure(read_x(&c, &to(host), false).await, host);
    }

    // `ssl=False`.
    let cfg = HttpConfig {
        tls_verify: false,
        ..HttpConfig::default()
    };
    let c = connector(&cfg)
        .with_resolver(names())
        .with_dialer(Arc::new(Redirect(server)));
    for host in ["localhost", "other.test", "10.1.2.3", "[::1]"] {
        read_x(&c, &to(host), false).await.expect(host);
    }
}

// Certificates for the key of `common::KEY`, self-signed and valid from 2000
// to 2100 like `common::CERT`: CN=cn.test and no subjectAltName; `*.wild.test`
// and ::1; and the text "127.0.0.1" as a dNSName, with `named.test`.
const ONLY_CN: &str = "-----BEGIN CERTIFICATE-----
MIIBSTCB8KADAgECAgECMAoGCCqGSM49BAMCMBIxEDAOBgNVBAMMB2NuLnRlc3Qw
IBcNMDAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMBIxEDAOBgNVBAMMB2Nu
LnRlc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQgc3M1epmt2pu1glIZLdiI
o3P7fX4xNwngTraAk6jZXhFysSBagFjtkXt3hrn7R9ONGhiOSClyn2+JvjIGO64O
ozUwMzAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIHgDATBgNVHSUEDDAKBggr
BgEFBQcDATAKBggqhkjOPQQDAgNIADBFAiAN8SQPC8UB/EqihCVzmDYKwu2d93CD
ckI/YlM41JsKYwIhAKmyTjK0pUK1I/Mlf3/k9D9so05KmzXN10/ryVO124bI
-----END CERTIFICATE-----
";
const WILDCARD: &str = "-----BEGIN CERTIFICATE-----
MIIBijCCATCgAwIBAgIBAzAKBggqhkjOPQQDAjAdMRswGQYDVQQDDBJmc2Zhc3Qg
dGVzdCBzZXJ2ZXIwIBcNMDAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMB0x
GzAZBgNVBAMMEmZzZmFzdCB0ZXN0IHNlcnZlcjBZMBMGByqGSM49AgEGCCqGSM49
AwEHA0IABCBzczV6ma3am7WCUhkt2Iijc/t9fjE3CeBOtoCTqNleEXKxIFqAWO2R
e3eGuftH040aGI5IKXKfb4m+MgY7rg6jXzBdMCgGA1UdEQQhMB+CCyoud2lsZC50
ZXN0hxAAAAAAAAAAAAAAAAAAAAABMAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQD
AgeAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMAoGCCqGSM49BAMCA0gAMEUCIQDia85P
4/DsQFJa4EUGgK434bkE59qLla4G0rpCpkM2hAIgITV5MK7syxc9qrBEvaCfJlej
Zk2UB4GGTGvNQoswa88=
-----END CERTIFICATE-----
";
const ADDRESS_AS_NAME: &str = "-----BEGIN CERTIFICATE-----
MIIBgzCCASigAwIBAgIBBDAKBggqhkjOPQQDAjAdMRswGQYDVQQDDBJmc2Zhc3Qg
dGVzdCBzZXJ2ZXIwIBcNMDAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMB0x
GzAZBgNVBAMMEmZzZmFzdCB0ZXN0IHNlcnZlcjBZMBMGByqGSM49AgEGCCqGSM49
AwEHA0IABCBzczV6ma3am7WCUhkt2Iijc/t9fjE3CeBOtoCTqNleEXKxIFqAWO2R
e3eGuftH040aGI5IKXKfb4m+MgY7rg6jVzBVMCAGA1UdEQQZMBeCCTEyNy4wLjAu
MYIKbmFtZWQudGVzdDAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIHgDATBgNV
HSUEDDAKBggrBgEFBQcDATAKBggqhkjOPQQDAgNJADBGAiEA6O65vHeHmdDkgWrE
E8oYXrj3BGokix41Gg2MEP4Ylf8CIQCTRqzxTznl00t4Jt/3/7v32OTPU8Rue+b0
iXTvdLgXAA==
-----END CERTIFICATE-----
";

// spec: RFC9110:4.3.4:3 RFC9110:4.3.4:4 RFC9110:4.3.4:5 RFC9110:4.3.5:1
// spec: RFC9110:4.3.5:3 RFC9110:4.3.5:4 RFC9110:4.3.5:6
// RFC 9110, 4.3.4 and 4.3.5: the reference identity is made from the host: an
// IP-ID for an address, by its octets, which matches an iPAddress entry
// alone; a DNS-ID for a name, which matches a dNSName entry, a wildcard
// standing for one label; never a CN-ID. The connection is the same for all.
#[tokio::test]
async fn e3_the_reference_identity_is_made_from_the_host() {
    for (cert, accepted, refused) in [
        (
            common::CERT,
            &["localhost", "LOCALHOST", "127.0.0.1"][..],
            &["localhost.test", "[::ffff:127.0.0.1]", "[::1]"][..],
        ),
        (ONLY_CN, &[], &["cn.test"]),
        (
            WILDCARD,
            &["a.wild.test", "[::1]", "[0:0:0:0:0:0:0:1]"],
            &["wild.test", "a.b.wild.test", "0.0.0.1", "[::2]"],
        ),
        (ADDRESS_AS_NAME, &["named.test"], &["127.0.0.1"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, cert).unwrap();
        let cfg = HttpConfig {
            ca_bundle: Some(ca),
            ..HttpConfig::default()
        };
        let (server, _) = serve_tls(server_config_with(cert, &[])).await;
        let c = connector(&cfg)
            .with_resolver(Arc::new(Names {
                answer: vec!["127.0.0.1:0".parse().unwrap()],
                ..Names::default()
            }))
            .with_dialer(Arc::new(Redirect(server)));
        for host in accepted {
            let got = read_x(&c, &format!("https://{host}/"), false).await;
            got.unwrap_or_else(|e| panic!("{host}: {}", source_text(&e)));
        }
        for host in refused {
            let got = read_x(&c, &format!("https://{host}/"), false).await;
            assert_tls_failure(got, host);
        }
    }
}

// spec: RFC9110:4.3.4:5
// RFC 9110, 4.3.4: a CN-ID is never used, also where the system's verifier
// would take one (Windows does): the check that is put over it there, over a
// verifier that accepts everything.
#[test]
fn e3_a_common_name_is_no_identity_whatever_the_system_accepts() {
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    let verifier = super::tls::BySubjectAltName(super::tls::AcceptAny);
    for (cert, host, accepted) in [
        (ONLY_CN, "cn.test", false),
        (WILDCARD, "a.wild.test", true),
        (WILDCARD, "wild.test", false),
        (WILDCARD, "::1", true),
        (WILDCARD, "::2", false),
        (ADDRESS_AS_NAME, "named.test", true),
        (ADDRESS_AS_NAME, "127.0.0.1", false),
    ] {
        let cert = CertificateDer::from_pem_slice(cert.as_bytes()).unwrap();
        let name = ServerName::try_from(host).unwrap();
        let got = verifier.verify_server_cert(&cert, &[], &name, &[], UnixTime::now());
        assert_eq!(got.is_ok(), accepted, "{host}");
    }
}

// spec: RFC9110:4.3.4:8 RFC9110:4.3.4:9 RFC9110:4.3.4:10 RFC9110:3.5:1
// spec: RFC9110:4.3.4:1
// RFC 9110, 4.3.4: an automated client MUST log a certificate that is not
// that of the origin server, and ends the connection with a bad certificate
// error, which the caller gets too. The event names the host, the port and
// the reason, once, and nothing of the path or the query.
#[tokio::test]
async fn e3_a_refused_certificate_is_logged_and_ends_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    let ended = tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = match acceptor.accept(tcp).await {
            // TLS 1.3: the server is done before the client has looked.
            Ok(tls) => tls,
            Err(e) => return e.to_string(),
        };
        let mut got = Vec::new();
        let e = tls.read_to_end(&mut got).await.unwrap_err();
        assert!(got.is_empty(), "{got:?}");
        e.to_string()
    });
    let dir = tempfile::tempdir().unwrap();
    let c = connector(&trusting(&dir))
        .with_resolver(Arc::new(Names {
            answer: vec!["127.0.0.1:0".parse().unwrap()],
            ..Names::default()
        }))
        .with_dialer(Arc::new(Redirect(server)));
    let (log, capturing) = super::tests_semantics::capture();
    let e = {
        let _capturing = capturing;
        let to = url("https://other.test:8443/path?sig=s3cret");
        c.connect(&to, false, "p").await.unwrap_err()
    };
    assert_eq!(e.message(), "TLS handshake failed");
    assert!(!e.is_retryable());
    assert!(
        source_text(&e).contains("certificate"),
        "{}",
        source_text(&e)
    );
    let alert = ended.await.unwrap().to_ascii_lowercase();
    assert!(
        alert.contains("alert") && alert.contains("certificate"),
        "{alert}"
    );
    let log = log.lock();
    let events: Vec<&str> = log.lines().filter(|l| l.starts_with("ERROR")).collect();
    let [event] = events[..] else {
        panic!("{log}");
    };
    assert!(event.contains("certificate verification failed"), "{event}");
    for part in ["host=\"other.test\"", "port=8443", "reason="] {
        assert!(event.contains(part), "{part}: {event}");
    }
    assert!(!log.contains("s3cret") && !log.contains("/path"), "{log}");
}

// plan: E3
// spec: none
// The messages for an unusable `ca_bundle` are those of the client before,
// also with verification off.
#[test]
fn e3_an_unusable_ca_bundle_is_refused_when_the_connector_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, content: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    };
    for (path, what) in [
        (dir.path().join("missing"), "cannot read ca_bundle"),
        (file("empty", ""), "contains no certificates"),
        (file("key", common::KEY), "contains no certificates"),
        (
            file("cut", "-----BEGIN CERTIFICATE-----\nAAAA\n"),
            "invalid ca_bundle",
        ),
        (
            file(
                "der",
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            ),
            "cannot build HTTP client",
        ),
    ] {
        let cfg = HttpConfig {
            ca_bundle: Some(path),
            ..HttpConfig::default()
        };
        let e = Connector::new(&cfg).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{what}: {e}");
        assert!(e.message().contains(what), "{what}: {e}");
    }
}

/// What a ClientHello offers, read from its octets (RFC 8446, 4.1.2).
#[derive(Debug, Default)]
struct Hello {
    sni: Option<String>,
    alpn: Vec<String>,
    suites: Vec<u16>,
    compression: Vec<u8>,
    groups: Vec<u16>,
    versions: Vec<u16>,
    extensions: Vec<u16>,
}

fn u16s(b: &[u8]) -> Vec<u16> {
    b.chunks(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect()
}

/// Take a vector with a length of `n` octets off the front of `b`.
fn vector<'a>(b: &mut &'a [u8], n: usize) -> &'a [u8] {
    let len = b[..n].iter().fold(0, |a, &x| a << 8 | usize::from(x));
    let (v, rest) = b[n..].split_at(len);
    *b = rest;
    v
}

fn parse_hello(record: &[u8]) -> Hello {
    let mut b = record;
    assert_eq!(b[0], 1, "a ClientHello");
    b = &b[1..];
    let mut b = vector(&mut b, 3);
    b = &b[2 + 32..];
    let mut hello = Hello::default();
    vector(&mut b, 1); // session id
    hello.suites = u16s(vector(&mut b, 2));
    hello.compression = vector(&mut b, 1).to_vec();
    let mut ext = vector(&mut b, 2);
    while !ext.is_empty() {
        let kind = u16::from_be_bytes([ext[0], ext[1]]);
        ext = &ext[2..];
        let mut data = vector(&mut ext, 2);
        hello.extensions.push(kind);
        match kind {
            0 => {
                let mut list = vector(&mut data, 2);
                list = &list[1..];
                hello.sni = Some(String::from_utf8(vector(&mut list, 2).to_vec()).unwrap());
            }
            10 => hello.groups = u16s(vector(&mut data, 2)),
            16 => {
                let mut list = vector(&mut data, 2);
                while !list.is_empty() {
                    hello
                        .alpn
                        .push(String::from_utf8(vector(&mut list, 1).to_vec()).unwrap());
                }
            }
            43 => hello.versions = u16s(vector(&mut data, 1)),
            _ => {}
        }
    }
    hello
}

/// The ClientHello that `cfg` sends for `to`.
async fn hello(cfg: &HttpConfig, to: &str, http1_only: bool) -> Hello {
    let (c, log) = scripted(cfg, &[v4(1)], &[]);
    let target = url(to);
    let attempt = c.connect(&target, http1_only, "p");
    let read = async {
        while log.peers.lock().is_empty() {
            tokio::task::yield_now().await;
        }
        let mut peer = log.peers.lock().pop().unwrap();
        let mut head = [0; 5];
        peer.read_exact(&mut head).await.unwrap();
        assert_eq!(head[0], 22, "a handshake record");
        let mut record = vec![0; usize::from(u16::from_be_bytes([head[3], head[4]]))];
        peer.read_exact(&mut record).await.unwrap();
        parse_hello(&record)
    };
    let (r, hello) = tokio::join!(attempt, read);
    r.unwrap_err();
    hello
}

fn configs() -> [(HttpConfig, bool, &'static [&'static str]); 4] {
    let with = |http2, http2_prior_knowledge| HttpConfig {
        http2,
        http2_prior_knowledge,
        ..HttpConfig::default()
    };
    [
        (with(true, false), false, &["h2", "http/1.1"]),
        (with(true, true), false, &["h2"]),
        (with(false, true), false, &["http/1.1"]),
        (with(true, false), true, &["http/1.1"]),
    ]
}

// plan: E3, E4, E12
// spec: RFC9112:9.7:1 RFC9113:9.2:3 RFC9113:9.2:4
// The URL's host name is sent as SNI, not the address it resolved to; an IP
// literal sends none. ALPN follows the options.
#[tokio::test]
async fn e3_sni_names_the_host_and_alpn_follows_the_options() {
    for (cfg, http1_only, alpn) in configs() {
        let h = hello(&cfg, "https://Example.COM:8443/", http1_only).await;
        assert_eq!(h.sni.as_deref(), Some("example.com"));
        assert_eq!(h.alpn, alpn);
        for literal in ["https://192.0.2.7/", "https://[2001:db8::1]:8443/"] {
            let h = hello(&cfg, literal, http1_only).await;
            assert_eq!(h.sni, None, "{literal}");
            assert!(!h.extensions.contains(&0));
        }
    }
}

/// The names of the cipher suites of RFC 9113, Appendix A, from its text.
fn prohibited() -> Vec<String> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../specs/text/RFC9113.txt"
    ))
    .unwrap();
    let from = text.find("\nAppendix A.  Prohibited").unwrap();
    let to = text.find("\nAppendix B.  Changes").unwrap();
    let names: Vec<String> = text[from..to]
        .lines()
        .filter_map(|l| l.trim().strip_prefix("*  "))
        .map(str::to_owned)
        .collect();
    assert!(names.len() > 250, "{}", names.len());
    assert!(
        names
            .iter()
            .all(|n| n.starts_with("TLS_") && !n.contains(' '))
    );
    assert!(names.iter().any(|n| n == "TLS_RSA_WITH_AES_128_GCM_SHA256"));
    names
}

// plan: E3
// spec: RFC9113:9.2.2:1
// RFC 9113, Appendix A: no prohibited suite is offered, so none can be
// negotiated.
#[tokio::test]
async fn tls_offers_no_suite_of_rfc_9113_appendix_a() {
    let prohibited = prohibited();
    for (cfg, http1_only, _) in configs() {
        for suite in hello(&cfg, "https://example.com/", http1_only).await.suites {
            let name = format!("{:?}", CipherSuite::from(suite));
            assert!(name.starts_with("TLS"), "an unknown suite {name}");
            // The list names the signalling value of RFC 5746 too. It is no
            // suite and cannot be negotiated; rustls offers it for TLS 1.2.
            assert!(suite == 0x00ff || !prohibited.contains(&name), "{name}");
        }
    }
}

// plan: E3
// spec: RFC9113:9.2:1 RFC9113:9.2.1:2 RFC9113:9.2.1:10 RFC9113:9.2.2:5
// TLS 1.2 and 1.3 only, no compression, forward secrecy and AEAD for every
// TLS 1.2 suite, groups of at least 224 bits, and the suite and curve that
// HTTP/2 over TLS 1.2 requires. No early data and no post-handshake
// authentication are offered.
#[tokio::test]
async fn tls_offers_what_http2_requires() {
    for (cfg, http1_only, _) in configs() {
        let h = hello(&cfg, "https://example.com/", http1_only).await;
        let mut versions = h.versions.clone();
        versions.sort_unstable();
        assert_eq!(versions, [0x0303, 0x0304]);
        assert_eq!(h.compression, [0]);
        assert!(!h.extensions.contains(&42), "early_data");
        assert!(!h.extensions.contains(&49), "post_handshake_auth");
        for &suite in &h.suites {
            let name = format!("{:?}", CipherSuite::from(suite));
            let tls13 = name.starts_with("TLS13_");
            let scsv = name == "TLS_EMPTY_RENEGOTIATION_INFO_SCSV";
            let ecdhe_aead = name.starts_with("TLS_ECDHE_")
                && (name.contains("_GCM_") || name.contains("CHACHA20_POLY1305"));
            assert!(tls13 || scsv || ecdhe_aead, "{name}");
        }
        assert!(
            h.suites.contains(&0xc02f),
            "ECDHE_RSA_WITH_AES_128_GCM_SHA256"
        );
        // x25519, secp256r1, secp384r1 and X25519MLKEM768.
        assert!(h.groups.contains(&0x0017), "secp256r1");
        for g in &h.groups {
            assert!(
                [0x001d, 0x0017, 0x0018, 0x11ec].contains(g),
                "group {g:#06x}"
            );
        }
    }
}

// spec: none
// The first ClientHello carries a key share for X25519MLKEM768, which servers
// on OpenSSL 3.5 and later prefer, and one for X25519, which all others take:
// a server that finds none it wants asks again, at the cost of a round trip
// on every new connection.
#[tokio::test]
async fn e3_no_common_server_asks_for_another_key_share() {
    use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
    let dir = tempfile::tempdir().unwrap();
    for (name, groups) in [
        ("hybrid", vec![kx_group::X25519MLKEM768]),
        ("x25519", vec![kx_group::X25519]),
    ] {
        let mut provider = default_provider();
        provider.kx_groups = groups;
        let config = server_config_from(provider, common::CERT, &[]);
        let (server, seen) = serve_tls(config).await;
        let c = connector(&trusting(&dir));
        let to = format!("https://127.0.0.1:{}/", server.port());
        read_x(&c, &to, false).await.expect(name);
        let kinds: Vec<_> = seen.lock().iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [HandshakeKind::Full], "{name}");
    }
}

// ---- E4: ALPN and prior knowledge ----

// plan: E4
// spec: none
// Plan A3 and A5 for the connector: the server's choice is spoken; prior
// knowledge offers `h2` alone, fails against a server that selects only
// `http/1.1`, and speaks HTTP/2 to one that selects nothing.
#[tokio::test]
async fn e4_the_servers_choice_is_spoken() {
    use Protocol::{Http1, Http2};
    const H2: &[u8] = b"h2";
    const H1: &[u8] = b"http/1.1";
    let dir = tempfile::tempdir().unwrap();
    let cfg = |http2, http2_prior_knowledge| HttpConfig {
        http2,
        http2_prior_knowledge,
        ..trusting(&dir)
    };
    for (server, options, expected) in [
        (&[H2, H1][..], cfg(true, false), Some(Http2)),
        (&[H1], cfg(true, false), Some(Http1)),
        (&[], cfg(true, false), Some(Http1)),
        (&[H2, H1], cfg(false, false), Some(Http1)),
        (&[H2], cfg(true, true), Some(Http2)),
        (&[], cfg(true, true), Some(Http2)),
        (&[H1], cfg(true, true), None),
    ] {
        let (addr, _) = tls_server(server).await;
        let c = connector(&options);
        let r = read_x(&c, &format!("https://localhost:{}/", addr.port()), false).await;
        match expected {
            Some(p) => assert_eq!(r.unwrap(), p, "{server:?} {options:?}"),
            None => assert_tls_failure(r, "prior knowledge against http/1.1"),
        }
    }
}

// plan: E4
// spec: none
// A clear-text URL: HTTP/2 with prior knowledge only, and the connector
// itself writes nothing (the preface is the driver's).
#[tokio::test(start_paused = true)]
async fn e4_clear_text_is_http2_only_with_prior_knowledge() {
    for (http2, prior, expected) in [
        (true, false, Protocol::Http1),
        (true, true, Protocol::Http2),
        (false, true, Protocol::Http1),
    ] {
        let cfg = HttpConfig {
            http2,
            http2_prior_knowledge: prior,
            ..HttpConfig::default()
        };
        let (c, log) = scripted(&cfg, &[v4(1)], &[]);
        let conn = connect(&c, "http://name/").await.unwrap();
        assert_eq!(conn.protocol, expected);
        let mut peer = log.peers.lock().pop().unwrap();
        assert!(peer.read_u8().now_or_never().is_none());
    }
}

// spec: none
// Only http and https can be connected to (plan 7.9 row 5).
#[tokio::test]
async fn another_scheme_is_an_invalid_request() {
    let c = connector(&HttpConfig::default());
    let e = connect(&c, "ftp://localhost/").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
}

// ---- RFC 9112: what the TLS stream carries ----

/// Records what is written to the socket.
struct Tee {
    inner: Box<dyn Stream>,
    wire: Arc<Mutex<Vec<u8>>>,
}

impl AsyncRead for Tee {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Tee {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = std::task::ready!(Pin::new(&mut self.inner).poll_write(cx, buf))?;
        self.wire.lock().extend_from_slice(&buf[..n]);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct Teed(SocketAddr, Arc<Mutex<Vec<u8>>>);

impl Dial for Teed {
    fn dial(&self, _: SocketAddr) -> BoxFuture<'static, io::Result<Box<dyn Stream>>> {
        let (to, wire) = (self.0, self.1.clone());
        Box::pin(async move {
            let inner = Box::new(dial_tcp(to).await?);
            Ok(Box::new(Tee { inner, wire }) as Box<dyn Stream>)
        })
    }
}

// spec: RFC9110:4.2.2:5
// spec: RFC9112:9.7:2
// RFC 9112, 9.7: all HTTP data goes as TLS application data. What is written
// to the returned stream arrives, and is nowhere in the socket's octets.
#[tokio::test]
async fn data_crosses_the_socket_only_inside_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        let mut got = [0; 24];
        tls.read_exact(&mut got).await.unwrap();
        got
    });
    let dir = tempfile::tempdir().unwrap();
    let wire = Arc::new(Mutex::new(Vec::new()));
    let c = connector(&trusting(&dir)).with_dialer(Arc::new(Teed(addr, wire.clone())));
    let mut conn = connect(&c, "https://localhost/").await.unwrap();
    let request = b"GET /secret-marker HTTP/";
    conn.stream.write_all(request).await.unwrap();
    conn.stream.flush().await.unwrap();
    assert_eq!(&server.await.unwrap(), request);
    let wire = wire.lock();
    assert!(!wire.is_empty());
    assert!(!wire.windows(13).any(|w| w == b"secret-marker"));
}

// spec: none
// What the driver of step 3.3d builds on (RFC 9112, 9.8): the stream ends
// cleanly after a closure alert and with an error without one.
#[tokio::test]
async fn a_close_without_close_notify_is_an_error_on_the_stream() {
    for clean in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(&[]));
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            tls.write_all(b"data").await.unwrap();
            tls.flush().await.unwrap();
            if clean {
                tls.shutdown().await.unwrap();
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let c = connector(&trusting(&dir));
        let to = format!("https://localhost:{}/", addr.port());
        let mut conn = connect(&c, &to).await.unwrap();
        let mut got = Vec::new();
        let end = conn.stream.read_to_end(&mut got).await;
        assert_eq!(got, b"data");
        match end {
            Ok(_) => assert!(clean),
            Err(e) => assert!(!clean && e.kind() == io::ErrorKind::UnexpectedEof, "{e}"),
        }
    }
}

// ---- E10: socket options ----

// plan: E10
// spec: none
// The values of plan 2.3, read back from the socket.
#[tokio::test]
async fn e10_a_dialed_socket_has_the_clients_options() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp = dial_tcp(listener.local_addr().unwrap()).await.unwrap();
    let socket = socket2::SockRef::from(&tcp);
    assert!(socket.tcp_nodelay().unwrap());
    assert!(socket.keepalive().unwrap());
    // Windows cannot report the timings.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    {
        assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
    }
    // The option exists on Linux and Android only.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert_eq!(socket.tcp_user_timeout().unwrap(), Some(USER_TIMEOUT));
}

// ---- E11: SSL_CERT_FILE ----

const CHILD: &str = "FSFAST_CONNECT_CHILD_URL";

/// The child of the test below; does nothing on its own.
#[tokio::test]
async fn e11_child() {
    let Ok(to) = std::env::var(CHILD) else {
        return;
    };
    let c = connector(&HttpConfig::default());
    let r = read_x(&c, &to, false).await;
    println!(
        "RESULT {}",
        r.map_or_else(|e| e.message().to_owned(), |_| "ok".into())
    );
}

// plan: E11
// spec: none
// Plan A9: on Unix systems other than Apple's the system verifier's roots
// follow `SSL_CERT_FILE`. In a child, because the variable is the process's.
#[cfg(all(unix, not(target_vendor = "apple")))]
#[tokio::test]
async fn e11_ssl_cert_file_names_trusted_roots() {
    let (server, _) = tls_server(&[]).await;
    let to = format!("https://localhost:{}/", server.port());
    let dir = tempfile::tempdir().unwrap();
    let file = ca_file(&dir);
    for (vars, expected) in [
        (vec![("SSL_CERT_FILE", file)], "RESULT ok"),
        (vec![], "RESULT TLS handshake failed"),
    ] {
        let to = to.clone();
        let text = tokio::task::spawn_blocking(move || {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["wire::native::tests::e11_child", "--exact", "--nocapture"])
                .env_remove("SSL_CERT_FILE")
                .env_remove("SSL_CERT_DIR")
                .env(CHILD, to)
                .envs(vars)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        })
        .await
        .unwrap();
        assert!(text.contains(expected), "{text}");
    }
}

// ---- E13: session resumption ----

// plan: E13
// spec: none
// Plan A12 and 7.3: one session store per connector, shared by the
// HTTP/1.1-only variant.
#[tokio::test]
async fn e13_connections_of_one_client_resume_the_session_in_both_variants() {
    let (server, seen) = tls_server(&[b"h2", b"http/1.1"]).await;
    let to = format!("https://localhost:{}/", server.port());
    let dir = tempfile::tempdir().unwrap();
    let c = connector(&trusting(&dir));
    for http1_only in [false, true, false] {
        read_x(&c, &to, http1_only).await.unwrap();
    }
    read_x(&connector(&trusting(&dir)), &to, false)
        .await
        .unwrap();
    let seen: Vec<_> = seen
        .lock()
        .iter()
        .map(|(kind, alpn)| (*kind == HandshakeKind::Resumed, alpn.clone()))
        .collect();
    let (h2, h1) = (b"h2".to_vec(), b"http/1.1".to_vec());
    assert_eq!(
        seen,
        [
            (false, h2.clone()),
            (true, h1),
            (true, h2.clone()),
            (false, h2)
        ]
    );
}
