//! The online tuner on live traffic (A1a-5): the three loops attached to
//! the transport, against an in-process axum server.
//!
//! Tests that need the tuner to react to timing (TTFB inflation) run in
//! real time and poll with a deadline; the others are deterministic.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request as AxRequest, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response as AxResponse};
use fsfast_engine::tune::options::{AutotuneOptions, Mode};
use fsfast_engine::tune::pins::Knob;
use fsfast_http_transport::{HttpClient, HttpConfig, Request, Url};

#[derive(Default)]
struct Shared {
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    /// Heads are delayed once more than this many requests are in flight
    /// (`/inflate`).
    knee: AtomicUsize,
}

const BIG: usize = 6 << 20;

async fn handler(State(st): State<Arc<Shared>>, req: AxRequest) -> AxResponse {
    let path = req.uri().path().to_owned();
    let query = req.uri().query().unwrap_or("").to_owned();
    match path.as_str() {
        "/ok" => "ok".repeat(512).into_response(),
        "/big" => vec![7u8; BIG].into_response(),
        "/slow" => {
            let now = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            st.max_in_flight.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(query.parse().unwrap_or(5))).await;
            st.in_flight.fetch_sub(1, Ordering::SeqCst);
            "slow".into_response()
        }
        "/inflate" => {
            let now = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            st.max_in_flight.fetch_max(now, Ordering::SeqCst);
            let knee = st.knee.load(Ordering::SeqCst);
            let ms = if now > knee {
                5 + 3 * (now - knee) as u64
            } else {
                5
            };
            let delay = Duration::from_millis(ms);
            if cfg!(windows) {
                // tokio's timers tick every 15.6 ms there, which hides the
                // steps of 3 ms; a thread's sleep is precise.
                tokio::task::spawn_blocking(move || std::thread::sleep(delay))
                    .await
                    .unwrap();
            } else {
                tokio::time::sleep(delay).await;
            }
            st.in_flight.fetch_sub(1, Ordering::SeqCst);
            "ok".into_response()
        }
        "/s503" => (StatusCode::SERVICE_UNAVAILABLE, "slow down").into_response(),
        "/ra" => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "slow down",
        )
            .into_response(),
        "/hang" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            "late".into_response()
        }
        "/stream" => {
            // 4 MiB announced, sent slowly: a body that is still in flight
            // when the client drops the response.
            let chunks = futures::stream::unfold(0usize, |i| async move {
                if i >= 64 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from(vec![1u8; 64 << 10])),
                    i + 1,
                ))
            });
            AxResponse::builder()
                .header(header::CONTENT_LENGTH, 64 * (64 << 10))
                .body(Body::from_stream(chunks))
                .unwrap()
        }
        _ => (StatusCode::NOT_FOUND, "no such thing").into_response(),
    }
}

async fn serve() -> (SocketAddr, Arc<Shared>) {
    let st = Arc::new(Shared::default());
    let app = Router::new().fallback(handler).with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, st)
}

fn online(seed: u64) -> AutotuneOptions {
    AutotuneOptions {
        mode: Mode::Online,
        seed: Some(seed),
        ..AutotuneOptions::default()
    }
}

fn cfg(a: AutotuneOptions) -> HttpConfig {
    HttpConfig {
        retry_base_delay: Duration::from_millis(1),
        retry_max_delay: Duration::from_millis(5),
        max_retries: 0,
        autotune: a,
        ..HttpConfig::default()
    }
}

fn host_url(addr: SocketAddr) -> Url {
    format!("http://{addr}/").parse().unwrap()
}

fn get(addr: SocketAddr, path: &str) -> Request {
    Request::get(&format!("http://{addr}{path}")).unwrap()
}

async fn fetch(c: &HttpClient, addr: SocketAddr, path: &str) {
    if let Ok(r) = c.send(get(addr, path)).await {
        let _ = r.bytes().await;
    }
}

async fn fetch_all(c: &HttpClient, addr: SocketAddr, path: &str) -> usize {
    c.send(get(addr, path))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .len()
}

/// `waves` rounds of `n` concurrent requests to `path`.
async fn waves(c: &HttpClient, addr: SocketAddr, path: &str, waves: usize, n: usize) {
    for _ in 0..waves {
        let futs = (0..n).map(|_| {
            let c = c.clone();
            let path = path.to_owned();
            async move {
                fetch(&c, addr, &path).await;
            }
        });
        futures::future::join_all(futs).await;
    }
}

fn tuner_of(c: &HttpClient, addr: SocketAddr) -> Arc<fsfast_engine::tune::host::HostTuner> {
    c.host_tuner(&host_url(addr))
        .expect("online client has a tuner")
}

/// Mode off (unset) and the kill switch create no tuner, and the limit
/// follows the trajectory it had before the tuner existed: slow start to
/// the maximum when unset, additive growth under the kill switch.
#[tokio::test]
async fn mode_off_creates_no_tuner_and_same_limit_trajectory() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(AutotuneOptions::default())).unwrap();
    waves(&c, addr, "/slow?5", 4, 64).await;
    assert_eq!(c.host_limit(&host_url(addr)), 64, "slow start as before");
    let snap = c.registry().snapshot();
    assert!(snap.hosts[0].tuner.is_none());
    assert_eq!(snap.hosts[0].slow_start_threshold, 64);
    assert!(c.host_tuner(&host_url(addr)).is_none());
    assert!(
        !c.registry()
            .limiter(&HttpClient::host_key(&host_url(addr)), &Default::default())
            .external_growth()
    );

    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(AutotuneOptions {
        kill_switch: true,
        ..AutotuneOptions::default()
    }))
    .unwrap();
    waves(&c, addr, "/slow?5", 4, 64).await;
    let limit = c.host_limit(&host_url(addr));
    assert!((17..=32).contains(&limit), "additive growth only: {limit}");
    let snap = c.registry().snapshot();
    assert!(snap.hosts[0].tuner.is_none());
    assert_eq!(snap.hosts[0].slow_start_threshold, 0);
}

#[tokio::test]
async fn online_attaches_a_tuner_and_turns_slow_start_off() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(1))).unwrap();
    fetch_all(&c, addr, "/ok").await;
    let snap = c.registry().snapshot();
    let h = &snap.hosts[0];
    assert_eq!(h.slow_start_threshold, 0, "STARTUP owns growth (D-7)");
    let t = h.tuner.as_ref().expect("tuner reported");
    assert_eq!(t.seed, 1);
    assert_eq!(t.counters.requests, 1);
}

#[tokio::test]
async fn burst_of_503s_cuts_the_rate_once() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(2))).unwrap();
    let futs = (0..20).map(|_| {
        let c = c.clone();
        async move { c.send(get(addr, "/s503")).await.map(|_| ()) }
    });
    for r in futures::future::join_all(futs).await {
        assert!(r.is_err());
    }
    let t = tuner_of(&c, addr);
    let cuts: Vec<_> = t
        .decisions()
        .into_iter()
        .filter(|d| d.knob == Knob::RequestRate)
        .collect();
    assert_eq!(cuts.len(), 1, "one cut for one burst: {cuts:?}");
    let snap = t.snapshot();
    assert_eq!(snap.counters.throttles, 20);
    let rate = snap.governor.rate.expect("rate set");
    // Later requests are paced at that rate.
    let n = 4;
    let t0 = Instant::now();
    for _ in 0..n {
        fetch(&c, addr, "/ok").await;
    }
    let min = Duration::from_secs_f64((n - 1) as f64 / t.gate().rate().unwrap_or(rate) * 0.8);
    assert!(
        t0.elapsed() >= min.min(Duration::from_secs(5)),
        "{n} requests took {:?}, expected at least {min:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn a_cluster_of_retry_after_headers_delays_the_next_request() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(3))).unwrap();
    for _ in 0..3 {
        assert!(c.send(get(addr, "/ra")).await.is_err());
    }
    let t0 = Instant::now();
    fetch_all(&c, addr, "/ok").await;
    assert!(
        t0.elapsed() >= Duration::from_millis(900),
        "held for Retry-After: {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn one_retry_after_header_does_not_stop_the_host() {
    // Review: one response used to hold every request to the host for the
    // whole hint (up to 20 s); the retry layer already delays the failed
    // request itself.
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(3))).unwrap();
    assert!(c.send(get(addr, "/ra")).await.is_err());
    let t0 = Instant::now();
    fetch_all(&c, addr, "/ok").await;
    assert!(
        t0.elapsed() < Duration::from_millis(600),
        "not held for a single Retry-After: {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn timeout_counts_as_throttle_for_the_governor() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(HttpConfig {
        read_timeout: Some(Duration::from_millis(150)),
        ..cfg(online(4))
    })
    .unwrap();
    let err = c.send(get(addr, "/hang")).await.unwrap_err();
    assert_eq!(err.kind(), fsfast_core::ErrorKind::Timeout);
    let t = tuner_of(&c, addr);
    // Every timeout is counted, but a lone one is the endpoint's noise (A1a-6
    // review, F-a1a-1): the governor cuts the rate only when timeouts
    // cluster, three within the last fifty requests.
    assert_eq!(t.snapshot().counters.throttles, 1);
    assert!(
        t.gate().rate().is_none(),
        "one timeout must not cut the rate"
    );
    for _ in 0..2 {
        c.send(get(addr, "/hang")).await.unwrap_err();
    }
    assert_eq!(t.snapshot().counters.throttles, 3);
    assert!(
        t.gate().rate().is_some(),
        "three timeouts: the governor cut the rate"
    );
}

#[tokio::test]
async fn not_found_is_not_a_congestion_signal() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(5))).unwrap();
    for _ in 0..30 {
        let e = c.send(get(addr, "/missing")).await.unwrap_err();
        assert_eq!(e.kind(), fsfast_core::ErrorKind::NotFound);
    }
    let t = tuner_of(&c, addr);
    let s = t.snapshot();
    assert_eq!(s.counters.throttles, 0);
    assert_eq!(s.governor.cuts, 0);
    assert!(t.gate().rate().is_none());
}

#[tokio::test]
async fn a_saturated_server_walks_the_limit_below_the_startup_peak() {
    let (addr, st) = serve().await;
    st.knee.store(6, Ordering::SeqCst);
    let c = HttpClient::new(cfg(online(6))).unwrap();
    let url = host_url(addr);
    let t = tuner_of(&c, addr);
    assert_eq!(c.host_limit(&url), 16);
    // STARTUP first raises the limit (the load is backlogged); once the
    // server saturates (heads slow down, throughput stays flat) a downward
    // probe that costs no throughput is kept, so the limit settles lower.
    let gradient_cut = |t: &fsfast_engine::tune::host::HostTuner| {
        t.decisions().iter().any(|d| {
            d.knob == Knob::EndpointConcurrency
                && d.reason == fsfast_engine::tune::decision::Reason::ProbeDown
                && d.to < d.from
        })
    };
    let peak = |t: &fsfast_engine::tune::host::HostTuner| {
        t.decisions()
            .iter()
            .filter(|d| d.knob == Knob::EndpointConcurrency)
            .map(|d| d.to.max(d.from))
            .max()
    };
    // The requests of a wave go on after the cut, and a probe upwards may
    // just be trying the old limit again, so look after every wave.
    let settled = || gradient_cut(&t) && Some(c.host_limit(&url) as u64) < peak(&t);
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline && !settled() {
        waves(&c, addr, "/inflate", 1, 150).await;
    }
    assert!(gradient_cut(&t), "no downward probe: {:?}", t.decisions());
    assert!(
        settled(),
        "limit {} not below its peak {:?}",
        c.host_limit(&url),
        peak(&t)
    );
}

#[tokio::test]
async fn idle_client_limit_does_not_move() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(7))).unwrap();
    let url = host_url(addr);
    let start = c.host_limit(&url);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(2) {
        fetch_all(&c, addr, "/ok").await;
    }
    assert_eq!(
        c.host_limit(&url),
        start,
        "sequential requests are app-limited"
    );
    let t = tuner_of(&c, addr);
    assert!(
        !t.decisions()
            .iter()
            .any(|d| d.knob == Knob::EndpointConcurrency && d.from != d.to),
        "{:?}",
        t.decisions()
    );
}

#[tokio::test]
async fn explicit_limit_per_host_is_a_ceiling() {
    let (addr, st) = serve().await;
    let c = HttpClient::new(HttpConfig {
        max_connections_per_host: 8,
        initial_connections_per_host: 8,
        ..cfg(online(8))
    })
    .unwrap();
    waves(&c, addr, "/slow?5", 30, 64).await;
    assert!(c.host_limit(&host_url(addr)) <= 8);
    assert!(
        st.max_in_flight.load(Ordering::SeqCst) <= 8,
        "{}",
        st.max_in_flight.load(Ordering::SeqCst)
    );
    let k = tuner_of(&c, addr).snapshot().knobs[&Knob::EndpointConcurrency];
    assert_eq!(k.hi, 8, "the ceiling bounds the controller");
}

#[tokio::test]
async fn bounds_pin_the_limit() {
    let (addr, st) = serve().await;
    let mut o = online(9);
    o.bounds.insert(Knob::EndpointConcurrency, (4, 4));
    let c = HttpClient::new(cfg(o)).unwrap();
    waves(&c, addr, "/slow?5", 20, 64).await;
    assert_eq!(c.host_limit(&host_url(addr)), 4);
    assert!(st.max_in_flight.load(Ordering::SeqCst) <= 4);
}

#[tokio::test]
async fn read_body_completion_feeds_r1() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(10))).unwrap();
    for _ in 0..3 {
        assert_eq!(fetch_all(&c, addr, "/big").await, BIG);
    }
    let s = tuner_of(&c, addr).snapshot();
    assert!(
        s.estimators.r1.is_some_and(|r| r > 0.0),
        "{:?}",
        s.estimators
    );
}

#[tokio::test]
async fn dropped_response_still_completes_the_ticket() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(11))).unwrap();
    let mut resp = c.send(get(addr, "/stream")).await.unwrap();
    // Read one chunk, then abandon the body.
    let _ = resp.chunk().await.unwrap();
    drop(resp);
    let snap = c.registry().snapshot();
    assert_eq!(snap.hosts[0].in_flight, 0, "no permit leaked");
    let t = tuner_of(&c, addr);
    let seen = t.observed();
    assert_eq!(seen.completed, 1, "the ticket completed");
    // A client-side abandon is not an endpoint failure.
    assert_eq!(t.snapshot().estimators.error_rate, 0.0);
    assert_eq!(seen.failed, 0);
}

/// An abandoned body reports the bytes actually read, not the announced
/// `Content-Length`.
#[tokio::test]
async fn dropped_response_reports_the_bytes_read() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(12))).unwrap();
    let mut resp = c.send(get(addr, "/stream")).await.unwrap();
    let mut got = 0u64;
    while got == 0 {
        got += resp.chunk().await.unwrap().map_or(0, |b| b.len() as u64);
    }
    drop(resp);
    let seen = tuner_of(&c, addr).observed();
    assert_eq!(seen.bytes_in, got, "partial bytes, not the 4 MiB announced");
    assert!(got < 64 * (64 << 10));
}

/// A streamed body completes at its end with the bytes streamed (it used to
/// complete at the head with none).
#[tokio::test]
async fn streamed_body_reports_its_bytes_at_the_end() {
    use futures::StreamExt;
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(13))).unwrap();
    let mut s = c.send(get(addr, "/big")).await.unwrap().into_stream();
    let t = tuner_of(&c, addr);
    assert_eq!(t.observed().completed, 0, "still streaming");
    let mut n = 0usize;
    while let Some(chunk) = s.next().await {
        n += chunk.unwrap().len();
    }
    assert_eq!(n, BIG);
    let seen = t.observed();
    assert_eq!((seen.completed, seen.bytes_in), (1, BIG as u64));
    // Dropped half-way: partial bytes, once.
    let mut s = c.send(get(addr, "/stream")).await.unwrap().into_stream();
    let first = s.next().await.unwrap().unwrap().len() as u64;
    drop(s);
    let seen2 = t.observed();
    assert_eq!(seen2.completed, 2);
    assert_eq!(seen2.bytes_in, BIG as u64 + first);
    assert_eq!(seen2.failed, 0);
}

/// Expected client errors (404 probes) are the server doing its job: they
/// are neither congestion nor failures for the tuner.
#[tokio::test]
async fn not_found_does_not_count_as_a_failure() {
    let (addr, _) = serve().await;
    let c = HttpClient::new(cfg(online(14))).unwrap();
    for _ in 0..30 {
        let e = c.send(get(addr, "/missing")).await.unwrap_err();
        assert_eq!(e.kind(), fsfast_core::ErrorKind::NotFound);
    }
    let t = tuner_of(&c, addr);
    assert_eq!(t.observed().failed, 0);
    let e = t.snapshot().estimators;
    assert_eq!((e.error_rate, e.other_error_rate), (0.0, 0.0));
    // A real failure still counts.
    let _ = c.send(get(addr, "/s503")).await;
    assert!(t.observed().failed >= 1);
}

/// A pinned limit comes back to the pin after a 503 burst cut it.
#[tokio::test]
async fn pinned_limit_returns_to_the_pin_after_a_503_burst() {
    let (addr, st) = serve().await;
    let mut o = online(15);
    o.bounds.insert(Knob::EndpointConcurrency, (4, 4));
    let c = HttpClient::new(cfg(o)).unwrap();
    waves(&c, addr, "/s503", 1, 8).await;
    assert!(c.host_limit(&host_url(addr)) < 4, "the burst cut the limit");
    // Clean traffic (the governor's rate is low after the cut: keep going
    // until the pin is back, bounded in time).
    let deadline = Instant::now() + Duration::from_secs(60);
    while c.host_limit(&host_url(addr)) < 4 {
        assert!(Instant::now() < deadline, "never back at the pin");
        waves(&c, addr, "/slow?5", 1, 4).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(st.max_in_flight.load(Ordering::SeqCst) <= 4);
}

/// A client with the tuner off, sharing a registry with an online client,
/// never runs the tuner hooks.
#[tokio::test]
async fn off_client_ignores_a_tuner_from_a_shared_registry() {
    use fsfast_engine::tune::registry::{EndpointRegistry, TuneContext};
    let (addr, _) = serve().await;
    let registry = EndpointRegistry::legacy();
    let on = HttpClient::builder(cfg(online(16)))
        .tune(TuneContext::with_registry(registry.clone()))
        .build()
        .unwrap();
    let off = HttpClient::builder(cfg(AutotuneOptions::default()))
        .tune(TuneContext::with_registry(registry))
        .build()
        .unwrap();
    fetch(&on, addr, "/ok").await;
    assert!(on.host_tuner(&host_url(addr)).is_some());
    for _ in 0..5 {
        fetch(&off, addr, "/ok").await;
    }
    assert!(off.host_tuner(&host_url(addr)).is_none());
    assert_eq!(
        on.host_tuner(&host_url(addr)).unwrap().observed().completed,
        1,
        "the off client's requests never reached the tuner"
    );
}

/// An explicit `limit_per_host` (the option, not the field) is reported at
/// the endpoint as a user ceiling; an absent one is not.
#[tokio::test]
async fn explicit_limit_per_host_is_reported_as_a_user_ceiling() {
    use fsfast_engine::tune::pins::KnobSource;
    let (addr, _) = serve().await;
    let mut explicit = cfg(online(17));
    let mut opts = fsfast_core::Options::new();
    opts.insert("limit_per_host".into(), fsfast_core::Value::Int(8));
    let mut r = fsfast_core::OptionReader::new("http", opts);
    explicit.apply_fsfast_options(&mut r).unwrap();
    explicit.autotune = online(17);
    assert!(explicit.limit_per_host_explicit);
    let c = HttpClient::new(explicit).unwrap();
    fetch(&c, addr, "/ok").await;
    let k = tuner_of(&c, addr).snapshot().knobs[&Knob::EndpointConcurrency];
    assert_eq!(k.source, KnobSource::UserCeiling);
    assert_eq!(k.hi, 8);

    let c = HttpClient::new(cfg(online(18))).unwrap();
    fetch(&c, addr, "/ok").await;
    let k = tuner_of(&c, addr).snapshot().knobs[&Knob::EndpointConcurrency];
    assert_ne!(k.source, KnobSource::UserCeiling, "no explicit option");
}
