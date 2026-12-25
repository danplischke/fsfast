//! The HTTP worlds (docs/phases/http-client-plan.md, group N): fsfast's own
//! `HttpClient`, the shipped code, over [`SimNet`] against hyper servers for
//! two origins and a forwarding proxy, over HTTP/1.1 or HTTP/2 by prior
//! knowledge, without TLS.
//!
//! - `http`: a swarm. Concurrent clients, redirects, retries, pool limits,
//!   [`FaultStream`](crate::net::FaultStream) plans (N2), poll perturbation
//!   and cancellation by poll count (N4).
//! - `http-octets`: three requests in a row on one connection, with one fault
//!   at one octet. The seed names the protocol, the fault and the octet
//!   ([`octet_seed`]), so consecutive seeds sweep every octet (N2).
//!
//! The model: a server records each request whose content it received whole,
//! and every response is a function of its request. Checked: a success has
//! the octets of its own request and no upload is reported done that the
//! server does not have whole; a failure is a `ConnectionFailed` or a
//! `Timeout`, and only where something could have caused one; a request that
//! is not retry-safe is taken at most once; no request outlives its timeouts;
//! no connection in an unknown state is written to again
//! ([`crate::simhttp`]); and at the end no permit, stream or tuner ticket is
//! still out.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::ErrorKind;
use fsfast_engine::tune::options::{AutotuneOptions, Mode};
use fsfast_http_transport::{
    HttpClient, HttpConfig, Method, ProxyConfig, Request, RequestBody, Response, Url,
};
use http_body_util::{BodyExt, Either, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::time::Instant;

use crate::net::{FaultPlan, LinkConfig, SimListener, SimNet};
use crate::rng::{FNV_OFFSET, SimRng, fnv1a};
use crate::sched::{OpContext, PerturbConfig};
use crate::simhttp::{AddressMode, Faults, Hosts, SimDial, SimResolve};
use crate::trace::Tag;
use crate::world::{Body, Sim, WorldSpec};

/// The swarm world.
pub const WORLD: WorldSpec = WorldSpec {
    name: "http",
    about: "fsfast's HTTP client over SimNet: h1/h2, redirects, proxy, faults, cancellation",
    body: swarm_body,
};

/// The sweep of one fault over every octet of a connection.
pub const WORLD_OCTETS: WorldSpec = WorldSpec {
    name: "http-octets",
    about: "one fault at one octet of a pooled connection; consecutive seeds sweep them",
    body: octets_body,
};

fn swarm_body(sim: Sim) -> Body {
    Box::pin(async move {
        let scenario = Scenario::draw(&sim);
        run(sim, scenario).await;
    })
}

fn octets_body(sim: Sim) -> Body {
    Box::pin(async move {
        let scenario = Scenario::octet(&sim);
        run(sim, scenario).await;
    })
}

/// The faults of `http-octets`.
pub const OCTET_FAULTS: [&str; 5] = [
    "reset-read",
    "eof-read",
    "reset-write",
    "stall-read",
    "blackhole-write",
];

/// The seed of `http-octets` for fault `fault` (an index into
/// [`OCTET_FAULTS`]) at octet `at`.
pub fn octet_seed(h2: bool, fault: usize, at: u64) -> u64 {
    at * 10 + fault as u64 * 2 + u64::from(h2)
}

/// `(host, port, authority)` of the two origins.
const ORIGINS: [(&str, u16, &str); 2] = [("a.sim", 80, "a.sim"), ("b.sim", 8080, "b.sim:8080")];
const PROXY: (&str, u16) = ("p.sim", 3128);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_MAX_DELAY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upload {
    None,
    /// A replayable body.
    Bytes,
    /// A one-shot stream of a stated length.
    Sized,
    /// A one-shot stream of unknown length: chunked over HTTP/1.1.
    Unsized,
}

/// How the caller treats the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consume {
    /// `send_with` and `bytes`: a lost body is retried.
    Collect,
    /// `send` and chunk by chunk.
    Chunks,
    /// `send`, and the response is dropped after this many chunks.
    Drop(u32),
}

#[derive(Debug, Clone)]
struct Call {
    id: u64,
    method: Method,
    upload: Upload,
    upload_len: usize,
    response_len: usize,
    response_chunked: bool,
    /// The origin of each request of the redirect chain.
    hops: Vec<usize>,
    consume: Consume,
    cancel_at: Option<u64>,
    /// Virtual time to let pass before it.
    pause: Duration,
}

fn upload_content(id: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| b'a' + ((i as u64 * 7 + id) % 26) as u8)
        .collect()
}

fn response_content(id: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u64 * 31 + id * 7) % 251) as u8)
        .collect()
}

#[derive(Debug, Clone)]
struct Scenario {
    h2: bool,
    proxy: bool,
    faults: Faults,
    link: LinkConfig,
    config: HttpConfig,
    server_streams: u32,
    server_window: u32,
    /// The calls of each client, one after another.
    clients: Vec<Vec<Call>>,
}

pub(super) fn base_config(h2: bool) -> HttpConfig {
    HttpConfig {
        connect_timeout: Some(CONNECT_TIMEOUT),
        read_timeout: Some(READ_TIMEOUT),
        http2: h2,
        http2_prior_knowledge: h2,
        // The platform verifier reads the environment and the system's
        // certificates; no world speaks TLS.
        tls_verify: false,
        retry_base_delay: Duration::from_millis(10),
        retry_max_delay: RETRY_MAX_DELAY,
        ..HttpConfig::default()
    }
}

fn draw_call(r: &SimRng, id: u64, max_len: u64) -> Call {
    // Some bodies exceed the windows of a server that keeps the default.
    let len = |r: &SimRng| {
        let cap = *r.pick(&[1u64, 17, 1000, 9000, 9000, 40_000, 40_000, 100_000]);
        r.range(0, cap.min(max_len)) as usize
    };
    let (method, upload) = match r.below(8) {
        0..=3 => (Method::GET, Upload::None),
        4 => (Method::PUT, Upload::Bytes),
        5 => (Method::PUT, *r.pick(&[Upload::Sized, Upload::Unsized])),
        6 => (Method::POST, Upload::Bytes),
        _ => (Method::POST, *r.pick(&[Upload::Sized, Upload::Unsized])),
    };
    let upload_len = if upload == Upload::None { 0 } else { len(r) };
    let mut hops = vec![r.below(2) as usize];
    // A redirect the client follows: the content, if any, can be sent again.
    let follows = method == Method::GET || (method == Method::PUT && upload == Upload::Bytes);
    while follows && hops.len() < 3 && r.chance(0.25) {
        hops.push(r.below(2) as usize);
    }
    Call {
        id,
        method,
        upload,
        upload_len,
        response_len: len(r),
        response_chunked: r.chance(0.5),
        hops,
        consume: match r.below(8) {
            0..=3 => Consume::Collect,
            4..=5 => Consume::Chunks,
            _ => Consume::Drop(r.below(3) as u32),
        },
        cancel_at: r.chance(0.15).then(|| r.below(40)),
        pause: if r.chance(0.3) {
            Duration::from_millis(r.range(1, 800))
        } else {
            Duration::ZERO
        },
    }
}

impl Scenario {
    fn draw(sim: &Sim) -> Scenario {
        let r = &sim.streams().swarm;
        let cfg = sim.cfg();
        let h2 = r.chance(0.5);
        let proxy = r.chance(0.3);
        let clients = (r.range(1, 3) as usize).min(cfg.max_clients.unwrap_or(usize::MAX));
        let intensity = *r.pick(&[0.0, 0.3, 0.6, 1.0]);
        let faults = Faults {
            intensity: if cfg.no_faults { 0.0 } else { intensity },
            span: *r.pick(&[64, 512, 4096, 40_000]),
            no_delays: r.chance(0.5),
            scripted: None,
        };
        let link = LinkConfig {
            latency_min: Duration::from_micros(r.range(1, 500)),
            latency_max: Duration::from_millis(r.range(1, 20)),
            buffer: *r.pick(&[256, 4096, 64 << 10]),
        };
        sim.set_perturb(PerturbConfig {
            delay_prob: *r.pick(&[0.0, 0.2, 0.5, 0.8]),
            max_delays: r.range(1, 4) as u32,
            panic_at: None,
            max_blocking_yields: 0,
        });
        let mut config = base_config(h2);
        config.total_timeout = r.chance(0.2).then(|| Duration::from_secs(30));
        config.pool_idle_timeout = Some(*r.pick(&[
            Duration::ZERO,
            Duration::from_millis(20),
            Duration::from_millis(400),
            Duration::from_secs(90),
        ]));
        config.pool_max_idle_per_host = *r.pick(&[0, 1, 8, 8]);
        config.http2_connections = r.range(1, 3) as usize;
        config.http2_ping = r.chance(0.3);
        config.max_retries = r.range(0, 3) as u32;
        if r.chance(0.2) {
            config.autotune = AutotuneOptions {
                mode: Mode::Online,
                on_all_levels: true,
                ..AutotuneOptions::default()
            };
        }
        let server_streams = *r.pick(&[1, 2, 100]);
        // Not below the initial 65,535: h2 0.4.20 (the server) sends no
        // WINDOW_UPDATE when shrinking its window frees capacity, and an
        // upload begun before its SETTINGS would stall (fixed in h2 0.4.21).
        let server_window = *r.pick(&[65_535, 65_535, 1 << 20]);
        let w = &sim.streams().workload;
        let max_ops = cfg.max_ops.unwrap_or(usize::MAX);
        let mut id = 0;
        let clients = (0..clients)
            .map(|_| {
                (0..(w.range(1, 5) as usize).min(max_ops))
                    .map(|_| {
                        id += 1;
                        draw_call(w, id, 100_000)
                    })
                    .collect()
            })
            .collect();
        Scenario {
            h2,
            proxy,
            faults,
            link,
            config,
            server_streams,
            server_window,
            clients,
        }
    }

    /// Three calls in a row on one connection and one fault at one octet.
    fn octet(sim: &Sim) -> Scenario {
        let seed = sim.seed();
        let h2 = seed % 2 == 1;
        let (fault, at) = ((seed / 2 % 5) as usize, seed / 10);
        let mut plan = FaultPlan::NONE;
        match OCTET_FAULTS[fault] {
            "reset-read" => plan.reset_read_at = Some(at),
            "eof-read" => plan.eof_read_at = Some(at),
            "reset-write" => plan.reset_write_at = Some(at),
            "stall-read" => plan.stall_read_at = Some(at),
            _ => plan.blackhole_write_at = Some(at),
        }
        if sim.cfg().no_faults {
            plan = FaultPlan::NONE;
        }
        let call = |id, method, upload, upload_len, response_chunked| Call {
            id,
            method,
            upload,
            upload_len,
            response_len: 40,
            response_chunked,
            hops: vec![0],
            consume: Consume::Collect,
            cancel_at: None,
            pause: Duration::ZERO,
        };
        let mut config = base_config(h2);
        config.max_retries = 1;
        Scenario {
            h2,
            proxy: false,
            faults: Faults {
                intensity: 0.0,
                span: 0,
                no_delays: true,
                scripted: Some((1, plan)),
            },
            link: LinkConfig::default(),
            config,
            server_streams: 100,
            server_window: 65_535,
            clients: vec![vec![
                call(1, Method::GET, Upload::None, 0, true),
                call(2, Method::POST, Upload::Unsized, 30, false),
                call(3, Method::GET, Upload::None, 0, false),
            ]],
        }
    }
}

/// What the servers know.
#[derive(Debug, Default)]
struct Model {
    calls: BTreeMap<u64, Call>,
    /// `(call, hop)` of every request received whole.
    taken: BTreeMap<(u64, usize), u32>,
    failures: Vec<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type ResponseBody = Either<
    Full<Bytes>,
    StreamBody<futures::stream::Iter<std::vec::IntoIter<Result<Frame<Bytes>, Infallible>>>>,
>;

/// Who listens: an origin, or the proxy in front of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listener {
    Origin(usize),
    Proxy,
}

async fn serve_request(
    model: Arc<Mutex<Model>>,
    listener: Listener,
    proxy_on: bool,
    req: hyper::Request<Incoming>,
) -> Result<hyper::Response<ResponseBody>, hyper::Error> {
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .or_else(|| {
            let host = req.headers().get(hyper::header::HOST)?;
            host.to_str().ok().map(str::to_owned)
        })
        .unwrap_or_default();
    let path = req.uri().path().to_owned();
    let mut parts = path.split('/').skip(2);
    let id: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let hop: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let method = req.method().as_str().to_owned();
    // A request cut off ends here: nothing was taken.
    let content = req.into_body().collect().await?.to_bytes();
    let call = lock(&model).calls.get(&id).cloned();
    let empty = |status: u16| {
        let mut response = hyper::Response::new(Either::Left(Full::new(Bytes::new())));
        *response.status_mut() =
            hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::BAD_REQUEST);
        response
    };
    let Some((call, origin)) = call.and_then(|c| c.hops.get(hop).map(|o| (c.clone(), *o))) else {
        lock(&model)
            .failures
            .push(format!("a request nobody made: {method} {authority}{path}"));
        return Ok(empty(400));
    };
    {
        let mut m = lock(&model);
        let routed = if proxy_on && origin == 0 {
            Listener::Proxy
        } else {
            Listener::Origin(origin)
        };
        if listener != routed || authority != ORIGINS[origin].2 {
            m.failures.push(format!(
                "call {id} hop {hop} for {} arrived at {listener:?} as {authority:?}",
                ORIGINS[origin].2
            ));
        }
        if method != call.method.as_str() {
            m.failures
                .push(format!("call {id}: {method} for {}", call.method));
        }
        if content[..] != upload_content(id, call.upload_len)[..] {
            m.failures.push(format!(
                "call {id}: the server took {} octets as the whole of {}",
                content.len(),
                call.upload_len
            ));
        }
        *m.taken.entry((id, hop)).or_default() += 1;
    }
    if let Some(next) = call.hops.get(hop + 1) {
        let mut response = empty(if method == "GET" { 302 } else { 307 });
        let location = format!("http://{}/r/{id}/{}", ORIGINS[*next].2, hop + 1);
        if let Ok(value) = location.parse() {
            response
                .headers_mut()
                .insert(hyper::header::LOCATION, value);
        }
        return Ok(response);
    }
    let content = Bytes::from(response_content(id, call.response_len));
    let body = if call.response_chunked {
        let frames: Vec<_> = content
            .chunks(content.len().div_ceil(3).max(1))
            .map(|c| Ok(Frame::data(Bytes::copy_from_slice(c))))
            .collect();
        Either::Right(StreamBody::new(futures::stream::iter(frames)))
    } else {
        Either::Left(Full::new(content))
    };
    Ok(hyper::Response::new(body))
}

/// hyper's executor, over the spawn seam.
#[derive(Debug, Clone, Copy)]
pub(super) struct SimExec;

impl<F> hyper::rt::Executor<F> for SimExec
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        drop(fsfast_core::task::spawn(fut));
    }
}

/// Accept until unbound, then wait for the connections to end.
async fn listen(
    mut accept: SimListener,
    model: Arc<Mutex<Model>>,
    listener: Listener,
    scenario: (bool, bool, u32, u32),
) {
    let (h2, proxy_on, streams, window) = scenario;
    let mut connections = Vec::new();
    while let Some(stream) = accept.accept().await {
        let model = model.clone();
        let service = service_fn(move |req| serve_request(model.clone(), listener, proxy_on, req));
        connections.push(fsfast_core::task::spawn(async move {
            // How a connection ends is the client's business.
            if h2 {
                let _ = http2::Builder::new(SimExec)
                    .auto_date_header(false)
                    .max_concurrent_streams(streams)
                    .initial_stream_window_size(window)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            } else {
                let _ = http1::Builder::new()
                    .auto_date_header(false)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            }
        }));
    }
    for c in connections {
        let _ = c.await;
    }
}

/// The status, the content and whether all of it was read; or the error.
type Answered = Result<(u16, Bytes, bool), (ErrorKind, String)>;

/// How one call ended.
#[derive(Debug)]
struct Outcome {
    call: Call,
    /// `None`: cancelled. `Ok`: the status, and the content as far as the
    /// caller read it.
    result: Option<Answered>,
    took: Duration,
}

fn url_of(origin: usize, id: u64) -> String {
    format!("http://{}/r/{id}/0", ORIGINS[origin].2)
}

fn request_of(call: &Call) -> fsfast_core::Result<Request> {
    let url = url_of(call.hops[0], call.id);
    let request = Request::new(call.method.clone(), &url)?;
    let content = Bytes::from(upload_content(call.id, call.upload_len));
    let pieces: Vec<std::io::Result<Bytes>> = content
        .chunks(content.len().div_ceil(3).max(1))
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Ok(match call.upload {
        Upload::None => request,
        Upload::Bytes => request.body(RequestBody::Bytes(content)),
        Upload::Sized => request.body(RequestBody::stream(
            futures::stream::iter(pieces),
            Some(call.upload_len as u64),
        )),
        Upload::Unsized => request.body(RequestBody::stream(futures::stream::iter(pieces), None)),
    })
}

/// The content of `response`, and whether it was read to its end.
async fn read(
    mut response: Response,
    most: Option<u32>,
) -> fsfast_core::Result<(u16, Bytes, bool)> {
    let status = response.status().as_u16();
    let mut content = Vec::new();
    let mut chunks = 0;
    loop {
        if most.is_some_and(|n| chunks >= n) {
            return Ok((status, content.into(), false));
        }
        match response.chunk().await? {
            Some(chunk) => content.extend_from_slice(&chunk),
            None => return Ok((status, content.into(), true)),
        }
        chunks += 1;
    }
}

async fn perform(client: &HttpClient, call: &Call) -> fsfast_core::Result<(u16, Bytes, bool)> {
    let request = request_of(call)?;
    match call.consume {
        Consume::Collect => {
            client
                .send_with(request, |response| async move {
                    let status = response.status().as_u16();
                    Ok((status, response.bytes().await?, true))
                })
                .await
        }
        Consume::Chunks => read(client.send(request).await?, None).await,
        Consume::Drop(n) => read(client.send(request).await?, Some(n)).await,
    }
}

async fn run_client(sim: Sim, client: HttpClient, calls: Vec<Call>) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for call in calls {
        tokio::time::sleep(call.pause).await;
        let started = Instant::now();
        let ctx = OpContext {
            id: call.id,
            after_effect_ok: false,
            faults_ok: false,
        };
        let op = sim.op(ctx, call.cancel_at, perform(&client, &call));
        // Far beyond what the timeouts allow: a request that is still not
        // over then never will be.
        let result = match tokio::time::timeout(Duration::from_secs(12 * 3600), op).await {
            Ok(done) => done.value.map(|r| {
                r.map_err(|e| {
                    let mut text = e.to_string();
                    let mut source = std::error::Error::source(&e);
                    while let Some(e) = source {
                        text.push_str(&format!(": {e}"));
                        source = e.source();
                    }
                    (e.kind(), text)
                })
            }),
            Err(_) => {
                sim.fail(format!("call {}: hung", call.id));
                None
            }
        };
        let took = started.elapsed();
        let note = match &result {
            None => "cancelled".to_owned(),
            Some(Ok((status, content, whole))) => format!(
                "{status}, {} octets {:x}, whole {whole}",
                content.len(),
                fnv1a(FNV_OFFSET, content)
            ),
            Some(Err((kind, text))) => format!("{kind:?}: {text}"),
        };
        sim.trace().record_fmt(
            Tag::Note,
            format_args!("call {} after {took:?}: {note}", call.id),
        );
        outcomes.push(Outcome { call, result, took });
    }
    outcomes
}

pub(super) fn reach(sim: &Sim, name: &str) {
    *sim.stats_mut()
        .sometimes
        .entry(format!("http:{name}"))
        .or_default() += 1;
}

async fn run(sim: Sim, scenario: Scenario) {
    let s = scenario;
    sim.trace()
        .record_fmt(Tag::Note, format_args!("http scenario {s:?}"));
    reach(&sim, if s.h2 { "h2" } else { "h1" });
    if s.proxy {
        reach(&sim, "proxy");
    }
    let net = SimNet::new(
        Arc::new(sim.streams().latency.fork()),
        sim.trace().clone(),
        s.link,
    );
    let mut hosts = Hosts::default();
    hosts.add("a.sim", true, AddressMode::Up);
    hosts.add("a.sim", false, AddressMode::Up);
    hosts.add("b.sim", false, AddressMode::Up);
    hosts.add(PROXY.0, false, AddressMode::Up);
    let hosts = Arc::new(hosts);

    let model = Arc::new(Mutex::new(Model {
        calls: s
            .clients
            .iter()
            .flatten()
            .map(|c| (c.id, c.clone()))
            .collect(),
        ..Model::default()
    }));
    let listeners = [
        (ORIGINS[0].0, ORIGINS[0].1, Listener::Origin(0)),
        (ORIGINS[1].0, ORIGINS[1].1, Listener::Origin(1)),
        (PROXY.0, PROXY.1, Listener::Proxy),
    ];
    let mut servers = Vec::new();
    for (host, port, listener) in listeners {
        let accept = match net.bind(host, port) {
            Ok(accept) => accept,
            Err(e) => return sim.fail(format!("bind: {e}")),
        };
        servers.push(fsfast_core::task::spawn(listen(
            accept,
            model.clone(),
            listener,
            (s.h2, s.proxy, s.server_streams, s.server_window),
        )));
    }

    let dial = SimDial::new(&sim, net.clone(), hosts.clone(), s.faults);
    let ledger = dial.ledger();
    let mut vars = vec![("FSFAST_HTTP_CLIENT", "native")];
    if s.proxy {
        vars.push(("HTTP_PROXY", "http://p.sim:3128"));
        vars.push(("NO_PROXY", "b.sim"));
    }
    let mut config = s.config.clone();
    config.proxy = ProxyConfig::Environment;
    let client = HttpClient::builder(config)
        .environment_vars(&vars)
        .resolver(Arc::new(SimResolve(hosts)))
        .dialer(Arc::new(dial))
        .build();
    let client = match client {
        Ok(client) => client,
        Err(e) => return sim.fail(format!("cannot build the client: {e}")),
    };

    let tasks: Vec<_> = s
        .clients
        .iter()
        .map(|calls| {
            fsfast_core::task::spawn(run_client(sim.clone(), client.clone(), calls.clone()))
        })
        .collect();
    let mut outcomes = Vec::new();
    for task in tasks {
        match task.await {
            Ok(o) => outcomes.extend(o),
            Err(e) => sim.fail(format!("client task: {e}")),
        }
    }

    // What is out now stays out.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut completed = 0;
    for (origin, _) in ORIGINS.iter().enumerate() {
        let Ok(url) = Url::parse(&url_of(origin, 0)) else {
            continue;
        };
        let out = client.in_flight(&url);
        if out != 0 {
            sim.fail(format!("{out} permits of origin {origin} did not return"));
        }
        if s.config.autotune.mode == Mode::Online
            && let Some(tuner) = client.host_tuner(&url)
        {
            completed += tuner.observed().completed;
        }
    }
    if completed != client.tickets_issued() {
        sim.fail(format!(
            "{} tuner tickets issued, {completed} came back",
            client.tickets_issued()
        ));
    }
    match client.pool_state() {
        Some(state) if state.http2_streams == 0 => {}
        state => sim.fail(format!("streams left open: {state:?}")),
    }
    drop(client);
    for (host, port, _) in listeners {
        net.unbind(host, port);
    }
    for server in servers {
        if let Err(e) = server.await {
            sim.fail(format!("server task: {e}"));
        }
    }

    let model = lock(&model);
    for failure in &model.failures {
        sim.fail(failure.clone());
    }
    let causes = Causes {
        lossy: ledger.lossy(),
        slow: ledger.slow(),
    };
    for o in &outcomes {
        judge(&sim, &s, causes, &model, o);
    }
    sim.trace().record_fmt(
        Tag::Note,
        format_args!("connections {}", ledger.connections()),
    );
}

/// The longest a call may take where nothing delays single reads and writes:
/// per hop and attempt a connect and, the idle timeout allowing two periods
/// (plan 7.10), a few waits; and as long again for each call that may be
/// ahead of it in the queue for a stream.
fn bound(s: &Scenario, call: &Call) -> Duration {
    if !s.faults.no_delays && s.faults.intensity > 0.0 {
        return Duration::from_secs(3600);
    }
    let attempts = s.config.max_retries + 1;
    let one = CONNECT_TIMEOUT + 4 * READ_TIMEOUT + RETRY_MAX_DELAY;
    one * attempts * call.hops.len() as u32 * s.clients.len() as u32
}

/// What the network did that a failure may come from.
#[derive(Debug, Clone, Copy)]
struct Causes {
    /// Data could be lost, cut or held for ever.
    lossy: bool,
    /// Reads and writes are delayed and a few octets long, so that a request
    /// may see no progress for the idle timeout behind the others of its
    /// connection.
    slow: bool,
}

fn judge(sim: &Sim, s: &Scenario, causes: Causes, model: &Model, o: &Outcome) {
    let call = &o.call;
    let id = call.id;
    let taken = |hop| model.taken.get(&(id, hop)).copied().unwrap_or(0);
    let once_only =
        call.method == Method::POST || matches!(call.upload, Upload::Sized | Upload::Unsized);
    if once_only && taken(0) > 1 {
        sim.fail(format!(
            "call {id} ({}, {:?}) is not retry-safe and was taken {} times",
            call.method,
            call.upload,
            taken(0)
        ));
    }
    if o.took > bound(s, call) {
        sim.fail(format!(
            "call {id} took {:?}, more than {:?}",
            o.took,
            bound(s, call)
        ));
    }
    match &o.result {
        None => reach(sim, "cancelled"),
        Some(Ok((status, content, whole))) => {
            reach(sim, "ok");
            if call.hops.len() > 1 {
                reach(sim, "redirect");
            }
            let expected = response_content(id, call.response_len);
            let right = if *whole {
                content[..] == expected[..]
            } else {
                expected.starts_with(content)
            };
            if *status != 200 || !right {
                sim.fail(format!(
                    "call {id}: {status} with {} octets that are not its answer",
                    content.len()
                ));
            }
            for hop in 0..call.hops.len() {
                if taken(hop) == 0 {
                    sim.fail(format!(
                        "call {id}: answered, but hop {hop} never reached the server whole"
                    ));
                }
            }
        }
        Some(Err((kind, text))) => {
            reach(sim, "error");
            if !matches!(kind, ErrorKind::ConnectionFailed | ErrorKind::Timeout) {
                sim.fail(format!(
                    "call {id}: not a documented kind: {kind:?}: {text}"
                ));
            }
            // Until its SETTINGS arrive a server's limit is not known, and a
            // one-shot body of a stream it refuses is not to be had again
            // (RFC 9113, 5.1.2; plan 7.9).
            let refused = s.h2
                && s.server_streams < s.clients.len() as u32
                && matches!(call.upload, Upload::Sized | Upload::Unsized)
                && text.contains("REFUSED_STREAM");
            let timed_out = causes.slow && *kind == ErrorKind::Timeout;
            if refused {
                reach(sim, "refused");
            }
            if !(causes.lossy || timed_out || refused) {
                sim.fail(format!("call {id}: failed without a cause: {text}"));
            }
        }
    }
}
