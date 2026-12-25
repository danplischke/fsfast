//! `http-timers` (docs/phases/http-client-plan.md, group N, N3): the timers
//! of the client's pool and connector fire in virtual time, at the time they
//! say. The network has a fixed latency and no faults, and polls are not
//! perturbed, so each time is checked to a few milliseconds.
//!
//! The seed picks the protocol and one of: idle expiry, the `PING` probe on a
//! connection that has gone silent, address fallback.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{Error, ErrorKind};
use fsfast_http_transport::{HttpClient, HttpConfig, Request};
use http_body_util::Full;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::http::{SimExec, base_config, reach};
use crate::net::{LinkConfig, SimNet};
use crate::simhttp::{AddressMode, Faults, Hosts, Ledger, SimDial, SimResolve};
use crate::trace::Tag;
use crate::world::{Body, Sim, WorldSpec};

/// The world registration.
pub const WORLD: WorldSpec = WorldSpec {
    name: "http-timers",
    about: "idle expiry, PING timeout and address fallback of the HTTP client in virtual time",
    body,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim))
}

const URL: &str = "http://t.sim/";
/// What a few round trips of the 1 ms link and a scheduler turn may add.
const SLACK: Duration = Duration::from_millis(50);

struct Env {
    sim: Sim,
    client: HttpClient,
    ledger: Arc<Ledger>,
    net: SimNet,
    server: JoinHandle<()>,
}

impl Env {
    /// Close the client and wait for the server to see it.
    async fn finish(self) {
        drop(self.client);
        self.net.unbind("t.sim", 80);
        if let Err(e) = self.server.await {
            self.sim.fail(format!("server task: {e}"));
        }
    }

    async fn get(&self) -> (Duration, Result<(), Error>) {
        let started = Instant::now();
        let result = async {
            let response = self.client.send(Request::get(URL)?).await?;
            response.bytes().await.map(drop)
        }
        .await;
        let took = started.elapsed();
        self.sim.trace().record_fmt(
            Tag::Note,
            format_args!(
                "get took {took:?}: {:?}",
                result.as_ref().map_err(Error::kind)
            ),
        );
        (took, result)
    }

    fn expect(&self, what: &str, holds: bool) {
        if !holds {
            self.sim.fail(what.to_owned());
        }
    }

    /// `took` is `expected`, or a little more.
    fn at(&self, what: &str, took: Duration, expected: Duration) {
        if took < expected || took > expected + SLACK {
            self.sim
                .fail(format!("{what}: after {took:?}, not {expected:?}"));
        }
    }
}

/// A server and a client of it over `addresses`.
fn start(sim: &Sim, h2: bool, config: HttpConfig, addresses: &[AddressMode]) -> Option<Env> {
    let link = LinkConfig {
        latency_min: Duration::from_millis(1),
        latency_max: Duration::from_millis(1),
        buffer: 64 << 10,
    };
    let net = SimNet::new(
        Arc::new(sim.streams().latency.fork()),
        sim.trace().clone(),
        link,
    );
    let mut listener = match net.bind("t.sim", 80) {
        Ok(l) => l,
        Err(e) => {
            sim.fail(format!("bind: {e}"));
            return None;
        }
    };
    let server = fsfast_core::task::spawn(async move {
        let mut connections = JoinSet::new();
        while let Some(stream) = listener.accept().await {
            let service = service_fn(|_| async {
                let body = Full::new(Bytes::from_static(b"here"));
                Ok::<_, Infallible>(hyper::Response::new(body))
            });
            fsfast_core::task::spawn_into(&mut connections, async move {
                if h2 {
                    let _ = http2::Builder::new(SimExec)
                        .auto_date_header(false)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                } else {
                    let _ = http1::Builder::new()
                        .auto_date_header(false)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                }
            });
        }
        while connections.join_next().await.is_some() {}
    });
    let mut hosts = Hosts::default();
    for mode in addresses {
        hosts.add("t.sim", false, *mode);
    }
    let hosts = Arc::new(hosts);
    let faults = Faults {
        no_delays: true,
        ..Faults::default()
    };
    let dial = SimDial::new(sim, net.clone(), hosts.clone(), faults);
    let ledger = dial.ledger();
    let client = HttpClient::builder(config)
        .environment_vars(&[("FSFAST_HTTP_CLIENT", "native")])
        .resolver(Arc::new(SimResolve(hosts)))
        .dialer(Arc::new(dial))
        .build();
    match client {
        Ok(client) => Some(Env {
            sim: sim.clone(),
            client,
            ledger,
            net,
            server,
        }),
        Err(e) => {
            sim.fail(format!("cannot build the client: {e}"));
            None
        }
    }
}

async fn run(sim: Sim) {
    let seed = sim.seed();
    let h2 = seed % 2 == 1;
    let mut config = base_config(h2);
    config.max_retries = 0;
    config.read_timeout = Some(Duration::from_secs(60));
    match seed / 2 % 3 {
        0 => idle_expiry(sim, h2, config).await,
        1 => probe(sim, config).await,
        _ => fallback(sim, h2, config).await,
    }
}

/// A connection is kept for the idle timeout, closed when it ends, and not
/// used after.
async fn idle_expiry(sim: Sim, h2: bool, mut config: HttpConfig) {
    reach(&sim, "idle-expiry");
    let idle = Duration::from_secs(*sim.streams().swarm.pick(&[1, 5, 30]));
    config.pool_idle_timeout = Some(idle);
    let Some(env) = start(&sim, h2, config, &[AddressMode::Up]) else {
        return;
    };
    let margin = Duration::from_millis(200);
    let (_, first) = env.get().await;
    env.expect("the first request", first.is_ok());
    tokio::time::sleep(idle - margin).await;
    let (_, second) = env.get().await;
    env.expect("the second request", second.is_ok());
    env.expect(
        "the connection was not reused within the idle timeout",
        env.ledger.connections() == 1,
    );
    let used = Instant::now();
    tokio::time::sleep(idle + margin).await;
    match env.ledger.closed_at(1) {
        Some(closed) => env.at(
            "the idle connection was closed",
            closed.duration_since(used),
            // The response ended a hair before `used`.
            idle - Duration::from_millis(5),
        ),
        None => env.sim.fail("the idle connection was not closed"),
    }
    let (_, third) = env.get().await;
    env.expect("the third request", third.is_ok());
    env.expect(
        "an expired connection was used",
        env.ledger.connections() == 2,
    );
    env.finish().await;
}

/// With the probe on, a connection that was idle and has gone silent fails
/// its next request after the probe's timeout, not the read timeout. A
/// connection that was busy just now is not probed.
async fn probe(sim: Sim, mut config: HttpConfig) {
    reach(&sim, "ping");
    config.http2 = true;
    config.http2_prior_knowledge = true;
    config.http2_ping = true;
    config.pool_idle_timeout = Some(Duration::from_secs(600));
    let pause = Duration::from_secs(*sim.streams().swarm.pick(&[2, 11, 40]));
    let Some(env) = start(&sim, true, config, &[AddressMode::Up]) else {
        return;
    };
    let (_, first) = env.get().await;
    env.expect("the first request", first.is_ok());
    // A live server answers the probe.
    tokio::time::sleep(Duration::from_secs(20)).await;
    let (_, second) = env.get().await;
    env.expect("the request after the probe", second.is_ok());
    env.expect("one connection", env.ledger.connections() == 1);
    tokio::time::sleep(pause).await;
    env.ledger.silence();
    let (took, third) = env.get().await;
    let kind = third.as_ref().err().map(Error::kind);
    if pause > Duration::from_secs(10) {
        env.at("the probe's timeout", took, Duration::from_secs(10));
        env.expect(
            "the kind after the probe",
            kind == Some(ErrorKind::ConnectionFailed),
        );
    } else {
        env.expect("the read timeout", kind == Some(ErrorKind::Timeout));
        env.expect(
            "no probe on a busy connection",
            took >= Duration::from_secs(60) && took < Duration::from_secs(121),
        );
    }
    env.finish().await;
}

/// The next address is tried 300 ms after the last one, or 10 ms after a
/// refusal, and the connect timeout bounds all of it.
async fn fallback(sim: Sim, h2: bool, mut config: HttpConfig) {
    reach(&sim, "fallback");
    use AddressMode::{Hang, Refuse, Up};
    let ms = Duration::from_millis;
    let (addresses, expected): (&[AddressMode], Option<Duration>) = *sim.streams().swarm.pick(&[
        (&[Up, Hang][..], Some(ms(0))),
        (&[Hang, Up][..], Some(ms(300))),
        (&[Hang, Hang, Up][..], Some(ms(600))),
        (&[Refuse, Up][..], Some(ms(10))),
        (&[Refuse, Hang, Up][..], Some(ms(310))),
        (&[Hang, Hang][..], None),
    ]);
    config.connect_timeout = Some(Duration::from_secs(1));
    let Some(env) = start(&sim, h2, config, addresses) else {
        return;
    };
    let (took, result) = env.get().await;
    match expected {
        Some(delay) => {
            env.expect("a reachable address", result.is_ok());
            env.at("the next address", took, delay);
        }
        None => {
            env.expect(
                "no reachable address",
                result.err().map(|e| e.kind()) == Some(ErrorKind::Timeout),
            );
            env.at("the connect timeout", took, Duration::from_secs(1));
        }
    }
    env.finish().await;
}
