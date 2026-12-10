//! Phase 0 spike 1 (docs/DST_PLAN.md section 12; results in
//! docs/dst/spikes.md): the production wire stacks run over `SimNet`
//! streams inside a world, and a seed gives the same trace hash under the
//! double run and the position-independence check.
//!
//! Stacks: the hyper-util legacy client (HTTP/1.1 and HTTP/2, with its
//! executor and timer seams pointed at the world) against a hyper server;
//! tokio-rustls (TLS 1.2 and 1.3, aws-lc-rs provider) client and server;
//! russh `client::connect_stream` against `server::run_stream`. Every byte
//! a stack writes or reads on a `SimStream` is recorded in the trace
//! ([`Wire`]): direction, length and, except where noted, a hash of the
//! bytes, so the trace hash covers the wire, not only the results.
//!
//! This test binary links the dst libc interposer (the same source file as
//! the `dst` binary; build.rs exports its symbols for integration tests),
//! because the claim under test for russh is "seedable through the
//! interposer": russh draws all its randomness from `rand::rng()`.

#[cfg(target_os = "linux")]
#[path = "../src/bin/dst/interpose.rs"]
#[allow(dead_code)]
mod interpose_overrides;

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use fsfast_sim::check;
use fsfast_sim::net::{FaultPlan, FaultStream, LinkConfig, SimNet, SimStream};
use fsfast_sim::rng::{FNV_OFFSET, SimRng, fnv1a};
use fsfast_sim::sched::PerturbConfig;
use fsfast_sim::trace::{Tag, Trace};
use fsfast_sim::world::{Body, RunConfig, Sim, WorldSpec};
use fsfast_sim::{interpose, run_world};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

// ---------------------------------------------------------------------------
// Shared pieces: the recording stream, benign fault plans, the executor.
// ---------------------------------------------------------------------------

/// A stream that records every read and write in the trace: connection id,
/// side (0 client, 1 server), direction (0 read, 1 write), byte count and,
/// when `content` is set, an FNV hash of the bytes.
struct Wire<S> {
    inner: S,
    trace: Trace,
    conn: u64,
    side: u64,
    content: bool,
}

impl<S> Wire<S> {
    fn new(inner: S, trace: &Trace, conn: u64, side: u64, content: bool) -> Self {
        Wire {
            inner,
            trace: trace.clone(),
            conn,
            side,
            content,
        }
    }

    fn record(&self, dir: u64, bytes: &[u8]) {
        let h = if self.content {
            fnv1a(FNV_OFFSET, bytes)
        } else {
            0
        };
        let (conn, side, n) = (self.conn, self.side, bytes.len() as u64);
        self.trace.record(Tag::Net, &[conn, side, dir, n, h], || {
            format!(
                "wire conn {conn} {} {} {n} bytes h={h:x}",
                ["client", "server"][side as usize],
                ["read", "write"][dir as usize]
            )
        });
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Wire<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = r {
            let got = &buf.filled()[before..];
            self.record(0, got);
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Wire<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = r {
            self.record(1, &data[..n]);
        }
        r
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<S> hyper_util::client::legacy::connect::Connection for Wire<S> {
    fn connected(&self) -> hyper_util::client::legacy::connect::Connected {
        hyper_util::client::legacy::connect::Connected::new()
    }
}

/// A fault plan with only the faults that cannot lose data: short reads
/// and writes, delays. The spike is about determinism, so every exchange
/// must complete; lossy faults belong to the backend worlds.
fn benign_plan(r: &SimRng, intensity: f64) -> FaultPlan {
    FaultPlan {
        reset_read_at: None,
        reset_write_at: None,
        eof_read_at: None,
        stall_read_at: None,
        blackhole_write_at: None,
        ..FaultPlan::random(r, intensity, 4096)
    }
}

/// Dial `host:port` on `net` and wrap the client end in a benign
/// [`FaultStream`] and a [`Wire`] recorder.
async fn dial(
    net: &SimNet,
    host: &str,
    port: u16,
    faults: &SimRng,
    intensity: f64,
    trace: &Trace,
    content: bool,
) -> io::Result<Wire<FaultStream<SimStream>>> {
    let s = net.connect(host, port).await?;
    let id = s.id();
    let plan = benign_plan(faults, intensity);
    let fs = FaultStream::new(s, plan, Arc::new(faults.fork()), trace.clone(), id);
    Ok(Wire::new(fs, trace, id, 0, content))
}

/// Swarm settings shared by the spike worlds: perturbation, link, faults.
fn swarm(sim: &Sim) -> (SimNet, f64) {
    let r = &sim.streams().swarm;
    sim.set_perturb(PerturbConfig {
        delay_prob: *r.pick(&[0.0, 0.2, 0.5]),
        max_delays: r.range(1, 3) as u32,
        panic_at: None,
        max_blocking_yields: 0,
    });
    let link = LinkConfig {
        latency_min: Duration::from_micros(r.range(1, 500)),
        latency_max: Duration::from_millis(r.range(1, 20)),
        buffer: *r.pick(&[4096, 16 << 10, 64 << 10]),
    };
    let intensity = *r.pick(&[0.0, 0.3, 1.0]);
    sim.trace().record_fmt(
        Tag::Note,
        format_args!("spike swarm link={link:?} intensity={intensity}"),
    );
    let net = SimNet::new(
        Arc::new(sim.streams().latency.fork()),
        sim.trace().clone(),
        link,
    );
    (net, intensity)
}

/// hyper's executor seam: connection tasks go through the fsfast spawn
/// seam, so they are numbered and poll-perturbed like fsfast's own tasks.
#[derive(Clone, Copy, Debug)]
struct SimExec;

impl<F> hyper::rt::Executor<F> for SimExec
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        drop(fsfast_core::task::spawn(fut));
    }
}

// ---------------------------------------------------------------------------
// hyper-util client against a hyper server.
// ---------------------------------------------------------------------------

/// The connector seam of the hyper-util legacy client, dialing `SimNet`.
#[derive(Clone)]
struct SimConnector {
    net: SimNet,
    faults: Arc<SimRng>,
    intensity: f64,
    trace: Trace,
}

impl tower_service::Service<hyper::Uri> for SimConnector {
    type Response = hyper_util::rt::TokioIo<Wire<FaultStream<SimStream>>>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: hyper::Uri) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let host = uri.host().unwrap_or("origin").to_owned();
            let port = uri.port_u16().unwrap_or(80);
            let w = dial(
                &this.net,
                &host,
                port,
                &this.faults,
                this.intensity,
                &this.trace,
                true,
            )
            .await?;
            Ok(hyper_util::rt::TokioIo::new(w))
        })
    }
}

async fn hyper_world<const H2: bool>(sim: Sim) {
    use http_body_util::{BodyExt, Full};
    use hyper_util::rt::{TokioIo, TokioTimer};

    let (net, intensity) = swarm(&sim);
    let mut listener = net.bind("origin", 80).expect("bind");
    let trace = sim.trace().clone();
    let server = fsfast_core::task::spawn(async move {
        let mut conns = Vec::new();
        while let Some(s) = listener.accept().await {
            let io = TokioIo::new(Wire::new(s, &trace, 0, 1, true));
            conns.push(fsfast_core::task::spawn(async move {
                let svc = hyper::service::service_fn(
                    |req: hyper::Request<hyper::body::Incoming>| async move {
                        let path = req.uri().path().to_owned();
                        let body = req.into_body().collect().await?.to_bytes();
                        let sum = fnv1a(FNV_OFFSET, &body);
                        Ok::<_, hyper::Error>(hyper::Response::new(Full::new(Bytes::from(
                            format!("{path} {} {sum:x}", body.len()),
                        ))))
                    },
                );
                if H2 {
                    // No `Date` header: hyper formats it from
                    // `SystemTime::now()`, which would make the peer, not
                    // the client under test, depend on the real clock.
                    hyper::server::conn::http2::Builder::new(SimExec)
                        .timer(TokioTimer::new())
                        .auto_date_header(false)
                        .serve_connection(io, svc)
                        .await
                } else {
                    hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .auto_date_header(false)
                        .serve_connection(io, svc)
                        .await
                }
            }));
        }
        let mut ok = 0u64;
        for c in conns {
            if matches!(c.await, Ok(Ok(()))) {
                ok += 1;
            }
        }
        ok
    });

    let connector = SimConnector {
        net: net.clone(),
        faults: Arc::new(sim.streams().faults.fork()),
        intensity,
        trace: sim.trace().clone(),
    };
    let client = hyper_util::client::legacy::Client::builder(SimExec)
        .timer(TokioTimer::new())
        .pool_timer(TokioTimer::new())
        .http2_only(H2)
        .build::<_, Full<Bytes>>(connector);

    let n = sim.streams().workload.range(1, 8);
    let mut reqs = Vec::new();
    for i in 0..n {
        let len = sim.streams().workload.range(0, 20_000) as usize;
        let body = Bytes::from(sim.streams().data.bytes(len));
        let client = client.clone();
        let sim2 = sim.clone();
        reqs.push(fsfast_core::task::spawn(async move {
            let want = format!("/r/{i} {} {:x}", body.len(), fnv1a(FNV_OFFSET, &body));
            let req = hyper::Request::post(format!("http://origin/r/{i}"))
                .body(Full::new(body))
                .expect("request");
            let fut = async {
                let resp = client.request(req).await.map_err(|e| e.to_string())?;
                let status = resp.status().as_u16();
                let b = resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| e.to_string())?
                    .to_bytes();
                Ok::<_, String>((status, b))
            };
            match tokio::time::timeout(Duration::from_secs(600), fut).await {
                Ok(Ok((status, b))) => {
                    sim2.trace()
                        .record(Tag::OpEnd, &[i, u64::from(status)], || {
                            format!("request {i} -> {status} {}", String::from_utf8_lossy(&b))
                        });
                    if status != 200 || b != want.as_bytes() {
                        sim2.fail(format!("request {i}: {status} {b:?}, want {want}"));
                    }
                }
                Ok(Err(e)) => sim2.fail(format!("request {i} failed: {e}")),
                Err(_) => sim2.fail(format!("request {i} timed out")),
            }
        }));
    }
    for r in reqs {
        if let Err(e) = r.await {
            sim.fail(format!("request task: {e}"));
        }
    }
    // Dropping the client drops the pool: idle connections close, and the
    // server sees EOF on each.
    drop(client);
    net.unbind("origin", 80);
    match server.await {
        Ok(ok) => sim
            .trace()
            .record(Tag::Note, &[ok], || format!("server: {ok} connections ok")),
        Err(e) => sim.fail(format!("server task: {e}")),
    }
}

fn hyper_h1(sim: Sim) -> Body {
    Box::pin(hyper_world::<false>(sim))
}

fn hyper_h2(sim: Sim) -> Body {
    Box::pin(hyper_world::<true>(sim))
}

// ---------------------------------------------------------------------------
// tokio-rustls client and server.
// ---------------------------------------------------------------------------

const CA_DER: &[u8] = include_bytes!("spike_data/ca.der");
const EE_DER: &[u8] = include_bytes!("spike_data/ee.der");
const EE_KEY_DER: &[u8] = include_bytes!("spike_data/ee.key.der");

fn tls_configs(tls13: bool) -> (Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let versions: &[&rustls::SupportedProtocolVersion] = if tls13 {
        &[&rustls::version::TLS13]
    } else {
        &[&rustls::version::TLS12]
    };
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .expect("server versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(EE_DER.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(EE_KEY_DER.to_vec())),
        )
        .expect("server cert");
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(CA_DER.to_vec()))
        .expect("root");
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .expect("client versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), Arc::new(client))
}

/// `CONTENT`: whether the wire recorder hashes the bytes (TLS ciphertext)
/// or only their lengths.
async fn tls_world<const CONTENT: bool>(sim: Sim) {
    let (net, intensity) = swarm(&sim);
    let tls13 = sim.streams().swarm.chance(0.5);
    sim.trace()
        .record(Tag::Note, &[u64::from(tls13)], || format!("tls13={tls13}"));
    let (server_cfg, client_cfg) = tls_configs(tls13);
    let mut listener = net.bind("tls", 443).expect("bind");
    let trace = sim.trace().clone();
    let server = fsfast_core::task::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
        let mut conns = Vec::new();
        while let Some(s) = listener.accept().await {
            let id = s.id();
            let w = Wire::new(s, &trace, id, 1, CONTENT);
            let acceptor = acceptor.clone();
            conns.push(fsfast_core::task::spawn(async move {
                let mut tls = acceptor.accept(w).await?;
                let mut buf = vec![0u8; 1500];
                let mut total = 0u64;
                loop {
                    let n = tls.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    total += n as u64;
                    tls.write_all(&buf[..n]).await?;
                    // `write_all` on a TLS stream may leave records in
                    // rustls's buffer; without a flush the echo stalls.
                    tls.flush().await?;
                }
                tls.shutdown().await?;
                Ok::<_, io::Error>(total)
            }));
        }
        let mut total = 0;
        for c in conns {
            total += c.await.ok().and_then(Result::ok).unwrap_or(0);
        }
        total
    });

    let clients = sim.streams().workload.range(1, 3);
    let mut tasks = Vec::new();
    for c in 0..clients {
        let sim2 = sim.clone();
        let net = net.clone();
        let client_cfg = client_cfg.clone();
        let msgs: Vec<Vec<u8>> = (0..sim.streams().workload.range(1, 6))
            .map(|_| {
                let len = sim.streams().workload.range(1, 9000) as usize;
                sim.streams().data.bytes(len)
            })
            .collect();
        let faults = sim.streams().faults.fork();
        tasks.push(fsfast_core::task::spawn(async move {
            let trace = sim2.trace().clone();
            let r = async {
                let w = dial(&net, "tls", 443, &faults, intensity, &trace, CONTENT).await?;
                let name = rustls::pki_types::ServerName::try_from("spike.sim").expect("name");
                let tls = tokio_rustls::TlsConnector::from(client_cfg)
                    .connect(name, w)
                    .await?;
                // Write and read concurrently: a sequential echo deadlocks
                // once a message exceeds what the pipes buffer.
                let want: Vec<u8> = msgs.concat();
                let (mut rd, mut wr) = tokio::io::split(tls);
                let mut back = vec![0u8; want.len()];
                let (w, r) = futures::join!(
                    async {
                        for m in &msgs {
                            wr.write_all(m).await?;
                        }
                        wr.flush().await
                    },
                    rd.read_exact(&mut back)
                );
                w?;
                r?;
                if back != want {
                    return Err(io::Error::other("echo mismatch"));
                }
                let echoed = want.len() as u64;
                let mut tls = rd.unsplit(wr);
                tls.shutdown().await?;
                let mut rest = Vec::new();
                tls.read_to_end(&mut rest).await?;
                Ok::<_, io::Error>((echoed, rest.len()))
            };
            match tokio::time::timeout(Duration::from_secs(600), r).await {
                Ok(Ok((echoed, rest))) => {
                    trace.record(Tag::OpEnd, &[c, echoed, rest as u64], || {
                        format!("tls client {c} echoed {echoed} bytes, {rest} after close")
                    });
                    if rest != 0 {
                        sim2.fail(format!("tls client {c}: {rest} bytes after close_notify"));
                    }
                }
                Ok(Err(e)) => sim2.fail(format!("tls client {c}: {e}")),
                Err(_) => sim2.fail(format!("tls client {c}: timed out")),
            }
        }));
    }
    for t in tasks {
        if let Err(e) = t.await {
            sim.fail(format!("tls client task: {e}"));
        }
    }
    net.unbind("tls", 443);
    match server.await {
        Ok(total) => sim.trace().record(Tag::Note, &[total], || {
            format!("tls server echoed {total} bytes")
        }),
        Err(e) => sim.fail(format!("tls server task: {e}")),
    }
}

fn tls_lengths(sim: Sim) -> Body {
    Box::pin(tls_world::<false>(sim))
}

fn tls_content(sim: Sim) -> Body {
    Box::pin(tls_world::<true>(sim))
}

// ---------------------------------------------------------------------------
// russh client::connect_stream against server::run_stream.
// ---------------------------------------------------------------------------

const HOST_KEY: &str = include_str!("spike_data/ssh_host_ed25519");

/// The SSH peer: accepts one password, counts and hashes what a session
/// channel receives and answers the digest at EOF. Not an echo: russh
/// writes its whole output buffer before it reads again (the
/// `flush_or_timeout` after the `select!` in its session loop), so two
/// russh peers both pushing bulk data deadlock once both pipes are full.
/// OpenSSH, the real peer, keeps reading while it writes.
struct SshServer {
    trace: Trace,
    count: u64,
    sum: u64,
}

impl russh::server::Handler for SshServer {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(if user == "fsfast" && password == "fsfastpw" {
            russh::server::Auth::Accept
        } else {
            russh::server::Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: russh::ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let _ = (channel, session);
        let n = data.len() as u64;
        self.trace
            .record(Tag::Note, &[n], || format!("ssh server got {n} bytes"));
        self.count += n;
        self.sum = fnv1a(self.sum, data);
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let reply = format!("{} {:x}", self.count, self.sum);
        session.data(channel, Bytes::from(reply))?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

struct SshClient {
    expect: russh::keys::PublicKey,
}

impl russh::client::Handler for SshClient {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(
            matches!(key, russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } if key.key_data() == self.expect.key_data()),
        )
    }
}

async fn russh_world(sim: Sim) {
    let (net, intensity) = swarm(&sim);
    let host_key = russh::keys::decode_secret_key(HOST_KEY, None).expect("host key");
    let public = host_key.public_key().clone();
    let server_cfg = Arc::new(russh::server::Config {
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(100),
        auth_rejection_time_initial: Some(Duration::ZERO),
        inactivity_timeout: Some(Duration::from_secs(3600)),
        ..Default::default()
    });
    let mut listener = net.bind("ssh", 22).expect("bind");
    let trace = sim.trace().clone();
    let server = fsfast_core::task::spawn(async move {
        let mut conns = Vec::new();
        while let Some(s) = listener.accept().await {
            let id = s.id();
            let w = Wire::new(s, &trace, id, 1, true);
            let cfg = server_cfg.clone();
            let h = SshServer {
                trace: trace.clone(),
                count: 0,
                sum: FNV_OFFSET,
            };
            conns.push(fsfast_core::task::spawn(async move {
                match russh::server::run_stream(cfg, w, h).await {
                    Ok(running) => running.await,
                    Err(e) => Err(e),
                }
            }));
        }
        let mut ok = 0u64;
        for c in conns {
            if matches!(c.await, Ok(Ok(()))) {
                ok += 1;
            }
        }
        ok
    });

    let clients = sim.streams().workload.range(1, 2);
    let mut tasks = Vec::new();
    for c in 0..clients {
        let sim2 = sim.clone();
        let net = net.clone();
        let public = public.clone();
        let msgs: Vec<Vec<u8>> = (0..sim.streams().workload.range(1, 5))
            .map(|_| {
                let len = sim.streams().workload.range(1, 40_000) as usize;
                sim.streams().data.bytes(len)
            })
            .collect();
        let faults = sim.streams().faults.fork();
        tasks.push(fsfast_core::task::spawn(async move {
            let trace = sim2.trace().clone();
            let r = async {
                let w = dial(&net, "ssh", 22, &faults, intensity, &trace, true)
                    .await
                    .map_err(|e| e.to_string())?;
                let cfg = Arc::new(russh::client::Config::default());
                let mut handle =
                    russh::client::connect_stream(cfg, w, SshClient { expect: public })
                        .await
                        .map_err(|e| format!("connect: {e}"))?;
                let auth = handle
                    .authenticate_password("fsfast", "fsfastpw")
                    .await
                    .map_err(|e| format!("auth: {e}"))?;
                if !auth.success() {
                    return Err("auth rejected".to_owned());
                }
                let mut ch = handle
                    .channel_open_session()
                    .await
                    .map_err(|e| format!("channel: {e}"))?;
                let mut want = Vec::new();
                for m in &msgs {
                    ch.data_bytes(Bytes::copy_from_slice(m))
                        .await
                        .map_err(|e| format!("data: {e}"))?;
                    want.extend_from_slice(m);
                }
                ch.eof().await.map_err(|e| format!("eof: {e}"))?;
                let mut got = Vec::new();
                while let Some(msg) = ch.wait().await {
                    match msg {
                        russh::ChannelMsg::Data { data } => got.extend_from_slice(&data),
                        russh::ChannelMsg::Eof | russh::ChannelMsg::Close => {}
                        _ => {}
                    }
                }
                handle
                    .disconnect(russh::Disconnect::ByApplication, "", "en")
                    .await
                    .map_err(|e| format!("disconnect: {e}"))?;
                let expect = format!("{} {:x}", want.len(), fnv1a(FNV_OFFSET, &want));
                if got != expect.as_bytes() {
                    return Err(format!(
                        "digest: got {:?}, want {expect}",
                        String::from_utf8_lossy(&got)
                    ));
                }
                Ok(want.len())
            };
            match tokio::time::timeout(Duration::from_secs(600), r).await {
                Ok(Ok(n)) => trace.record(Tag::OpEnd, &[c, n as u64], || {
                    format!("ssh client {c} sent {n} bytes, digest ok")
                }),
                Ok(Err(e)) => sim2.fail(format!("ssh client {c}: {e}")),
                Err(_) => sim2.fail(format!("ssh client {c}: timed out")),
            }
        }));
    }
    for t in tasks {
        if let Err(e) = t.await {
            sim.fail(format!("ssh client task: {e}"));
        }
    }
    net.unbind("ssh", 22);
    match server.await {
        Ok(ok) => sim
            .trace()
            .record(Tag::Note, &[ok], || format!("ssh server: {ok} sessions ok")),
        Err(e) => sim.fail(format!("ssh server task: {e}")),
    }
}

fn russh_body(sim: Sim) -> Body {
    Box::pin(russh_world(sim))
}

// ---------------------------------------------------------------------------
// The checks.
// ---------------------------------------------------------------------------

const HYPER_H1: WorldSpec = WorldSpec {
    name: "spike-hyper-h1",
    about: "hyper-util client / hyper server, HTTP/1.1, over SimNet",
    body: hyper_h1,
};
const HYPER_H2: WorldSpec = WorldSpec {
    name: "spike-hyper-h2",
    about: "hyper-util client / hyper server, HTTP/2 prior knowledge, over SimNet",
    body: hyper_h2,
};
const TLS_LENGTHS: WorldSpec = WorldSpec {
    name: "spike-tls",
    about: "tokio-rustls echo; wire recorded as lengths only",
    body: tls_lengths,
};
const TLS_CONTENT: WorldSpec = WorldSpec {
    name: "spike-tls-content",
    about: "tokio-rustls echo; wire recorded with ciphertext hashes",
    body: tls_content,
};
const RUSSH: WorldSpec = WorldSpec {
    name: "spike-russh",
    about: "russh connect_stream / run_stream echo over SimNet",
    body: russh_body,
};

const SEEDS: [u64; 4] = [1, 2, 3, 0x5eed_1234];

/// Mark the interposer as linked (as the `dst` binary does at start-up).
///
/// Then run one throwaway russh world. getrandom 0.4's Linux backend probes
/// `getrandom(NULL, 0, 0)` once per *process* (a lazily cached function
/// pointer, `linux_android_with_fallback.rs:35`); the interposer counts
/// that call, and its count is hashed, so the first world in a process that
/// uses the getrandom crate hashes differently from every later one
/// (docs/dst/findings.md F-spike-001). The warm-up takes that first place.
fn setup() {
    static WARM: std::sync::Once = std::sync::Once::new();
    if cfg!(target_os = "linux") {
        interpose::set_available();
    }
    WARM.call_once(|| {
        let _ = run_world(&RUSSH, RunConfig::new(0));
    });
}

/// Every seed passes its oracle, the double run and position independence
/// (alone, after another seed, beside another world on a second thread).
fn deterministic(w: &WorldSpec) {
    setup();
    for seed in SEEDS {
        let cfg = RunConfig::new(seed);
        let r = check::double_run(w, &cfg).unwrap_or_else(|d| panic!("{d}"));
        assert!(
            r.passed(),
            "{} seed {seed:#x}: {:?}",
            w.name,
            r.failures.join("\n")
        );
        assert!(r.stats.interposed || !cfg!(target_os = "linux"));
        check::position_independence(w, &cfg, seed ^ 0xabcd).unwrap_or_else(|d| panic!("{d}"));
        eprintln!(
            "{} seed {seed:#x}: hash {:#018x}, {} events, {:?} virtual",
            w.name, r.hash, r.events, r.virtual_elapsed
        );
    }
}

#[test]
fn hyper_http1_is_deterministic() {
    deterministic(&HYPER_H1);
}

#[test]
fn hyper_http2_is_deterministic() {
    deterministic(&HYPER_H2);
}

#[test]
fn tls_lengths_are_deterministic() {
    deterministic(&TLS_LENGTHS);
}

/// The documented TLS exception: aws-lc draws its key material with the raw
/// `getrandom` system call (and `rdrand`), which no interposer sees, so the
/// ciphertext differs from run to run even with everything else seeded.
#[test]
fn tls_ciphertext_varies_by_design() {
    setup();
    let cfg = RunConfig::new(1);
    let a = run_world(&TLS_CONTENT, cfg.clone());
    let b = run_world(&TLS_CONTENT, cfg);
    assert!(
        a.passed() && b.passed(),
        "{:?} {:?}",
        a.failures,
        b.failures
    );
    assert_eq!(a.events, b.events, "same control flow (event count)");
    assert_ne!(a.hash, b.hash, "ciphertext is expected to differ");
}

/// Needs `--cfg tokio_unstable`: russh's session loops use unbiased
/// `tokio::select!`, whose branch order comes from the runtime's RNG, and
/// only the unstable builder lets the world seed it (`rng_seed`). Without
/// it, 67 of 300 seeds diverged under the double run (docs/dst/spikes.md).
#[test]
#[cfg_attr(
    not(tokio_unstable),
    ignore = "needs RUSTFLAGS=\"--cfg tokio_unstable\" (seeded select!)"
)]
fn russh_is_deterministic() {
    deterministic(&RUSSH);
}

/// russh is deterministic *because of* the interposer: with random
/// interposition off, its `rand::rng()` is seeded from the OS.
#[cfg(target_os = "linux")]
#[test]
fn russh_needs_the_interposer() {
    setup();
    let mut cfg = RunConfig::new(1);
    cfg.interpose_random = false;
    let a = run_world(&RUSSH, cfg.clone());
    let b = run_world(&RUSSH, cfg);
    assert!(
        a.passed() && b.passed(),
        "{:?} {:?}",
        a.failures,
        b.failures
    );
    assert_ne!(a.hash, b.hash, "russh without seeded getrandom");
}

/// The clock-override comparison (docs/DST_PLAN.md section 4.2): the same
/// seed with clock interposition on and off. Printed, not asserted, per
/// stack: the result is recorded in docs/dst/spikes.md.
#[cfg(target_os = "linux")]
#[test]
fn clock_override_report() {
    setup();
    for w in [&HYPER_H1, &HYPER_H2, &TLS_LENGTHS, &RUSSH] {
        for seed in SEEDS {
            let cfg = RunConfig::new(seed);
            let res = check::clock_override(w, &cfg);
            eprintln!(
                "clock-override {} seed {seed:#x}: {}",
                w.name,
                match &res {
                    Ok(()) => "same hash".to_owned(),
                    Err(d) => format!("DIFFERS\n{}", d.report),
                }
            );
        }
    }
}

/// Debugging aid: `SPIKE_WORLD=spike-tls SPIKE_SEED=2 cargo test -p
/// fsfast-sim --test spike_wire dump -- --ignored --nocapture` prints the
/// last `SPIKE_TAIL` (default 60) trace events of one run.
#[test]
#[ignore]
fn dump() {
    setup();
    let name = std::env::var("SPIKE_WORLD").unwrap_or_else(|_| "spike-tls".into());
    let seed: u64 = std::env::var("SPIKE_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let tail: usize = std::env::var("SPIKE_TAIL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let w = [HYPER_H1, HYPER_H2, TLS_LENGTHS, TLS_CONTENT, RUSSH]
        .into_iter()
        .find(|w| w.name == name)
        .expect("world");
    let mut cfg = RunConfig::new(seed);
    cfg.keep_text = true;
    let r = run_world(&w, cfg);
    for line in r.text.iter().skip(r.text.len().saturating_sub(tail)) {
        eprintln!("{line}");
    }
    eprintln!("failures: {:?}", r.failures);
}

/// Longer sweep for docs/dst/spikes.md: `SPIKE_SEEDS=300 cargo test -p
/// fsfast-sim --test spike_wire sweep -- --ignored --nocapture` runs the
/// double run on seeds `0..SPIKE_SEEDS` for every stack and reports
/// failures, divergences and the time per seed.
#[test]
#[ignore]
fn sweep() {
    setup();
    let n: u64 = std::env::var("SPIKE_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);
    for w in [HYPER_H1, HYPER_H2, TLS_LENGTHS, RUSSH] {
        let t0 = std::time::Instant::now();
        let (mut failed, mut diverged) = (Vec::new(), Vec::new());
        for seed in 0..n {
            match check::double_run(&w, &RunConfig::new(seed)) {
                Ok(r) if r.passed() => {}
                Ok(r) => failed.push((seed, r.failures)),
                Err(d) => diverged.push((seed, d.report)),
            }
        }
        let per = t0.elapsed() / (2 * n as u32);
        eprintln!(
            "SWEEP {}: {n} seeds x2, {} failing, {} diverging, {per:?} per run",
            w.name,
            failed.len(),
            diverged.len()
        );
        for (s, f) in failed.iter().take(3) {
            eprintln!("  fail seed {s}: {f:?}");
        }
        for (s, d) in diverged.iter().take(3) {
            eprintln!("  diverge seed {s}: {d}");
        }
    }
}

/// The first world run in a process against the second (same seed), with
/// the first divergent event (the reproducer of findings.md F-spike-001): `SPIKE_WORLD=spike-russh SPIKE_SEED=0 cargo
/// test -p fsfast-sim --test spike_wire first_run -- --ignored --nocapture`.
#[test]
#[ignore]
fn first_run() {
    // No warm-up here: this is the reproducer of F-spike-001.
    interpose::set_available();
    let name = std::env::var("SPIKE_WORLD").unwrap_or_else(|_| "spike-russh".into());
    let seed: u64 = std::env::var("SPIKE_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let w = [HYPER_H1, HYPER_H2, TLS_LENGTHS, TLS_CONTENT, RUSSH]
        .into_iter()
        .find(|w| w.name == name)
        .expect("world");
    let mut cfg = RunConfig::new(seed);
    cfg.keep_text = true;
    let a = run_world(&w, cfg.clone());
    let b = run_world(&w, cfg);
    match fsfast_sim::trace::first_divergence(&a.digests, &b.digests) {
        None => eprintln!("FIRST-RUN same hash {:#x}", a.hash),
        Some(i) => {
            eprintln!("FIRST-RUN diverges at event {i}");
            for k in i.saturating_sub(4)..(i + 2).min(a.text.len()).min(b.text.len()) {
                eprintln!("  A {}\n  B {}", a.text[k], b.text[k]);
            }
        }
    }
}
