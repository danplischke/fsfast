//! A network world: an echo server and concurrent clients over [`SimNet`]
//! with [`FaultStream`] plans (short reads and writes, delays, resets,
//! truncation, stalls, black holes). It exercises the network substrate,
//! the paused clock (latency, timeouts), the spawn seam and the blocking
//! hook, and checks stream integrity: a client never receives a byte it did
//! not send, and without lossy faults it receives everything back.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::net::{Dialer, FaultPlan, LinkConfig, SimDialer, SimNet};
use crate::rng::{FNV_OFFSET, fnv1a};
use crate::sched::PerturbConfig;
use crate::trace::Tag;
use crate::world::{Body, Sim, WorldSpec};

/// The world registration.
pub const WORLD: WorldSpec = WorldSpec {
    name: "net",
    about: "echo server over SimNet with FaultStream faults; stream integrity and liveness",
    body,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim))
}

const PORT: u16 = 7;

async fn run(sim: Sim) {
    let r = &sim.streams().swarm;
    let clients = (r.range(1, 5) as usize).min(sim.cfg().max_clients.unwrap_or(usize::MAX));
    let intensity = if sim.cfg().no_faults {
        0.0
    } else {
        *r.pick(&[0.0, 0.0, 0.3, 1.0])
    };
    let link = LinkConfig {
        latency_min: Duration::from_micros(r.range(1, 500)),
        latency_max: Duration::from_millis(r.range(1, 20)),
        buffer: *r.pick(&[16, 256, 64 << 10]),
    };
    let max_len = r.range(0, 3000);
    sim.set_perturb(PerturbConfig {
        delay_prob: *r.pick(&[0.0, 0.2, 0.5]),
        max_delays: r.range(1, 3) as u32,
        panic_at: None,
        max_blocking_yields: r.range(0, 4) as u32,
    });
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "net swarm clients={clients} intensity={intensity} link={link:?} max_len={max_len}"
        ),
    );
    let net = SimNet::new(
        Arc::new(sim.streams().latency.fork()),
        sim.trace().clone(),
        link,
    );
    let mut listener = match net.bind("echo", PORT) {
        Ok(l) => l,
        Err(e) => return sim.fail(format!("bind: {e}")),
    };
    let server_sim = sim.clone();
    let server = fsfast_core::task::spawn(async move {
        let mut conns = Vec::new();
        while let Some(mut s) = listener.accept().await {
            let sim = server_sim.clone();
            conns.push(fsfast_core::task::spawn(async move {
                let mut buf = vec![0u8; 512];
                let mut total = 0u64;
                loop {
                    let n = match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    total += n as u64;
                    // A checksum on the blocking hook, as backends hash or
                    // copy data on the blocking pool.
                    let chunk = buf[..n].to_vec();
                    let sum = fsfast_core::blocking::spawn_blocking(move || {
                        Ok(fnv1a(FNV_OFFSET, &chunk))
                    })
                    .await;
                    if let Ok(sum) = sum {
                        sim.trace().record(Tag::Note, &[s.id(), sum], || {
                            format!("server conn {} chunk sum {sum:x}", s.id())
                        });
                    }
                    if s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                let _ = s.shutdown().await;
                total
            }));
        }
        let mut total = 0;
        for c in conns {
            total += c.await.unwrap_or(0);
        }
        total
    });

    // Nothing listens here.
    match net.connect("nowhere", 1).await {
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
        other => sim.fail(format!("connect to a closed port: {other:?}")),
    }

    let dialer = Arc::new(SimDialer {
        net: net.clone(),
        faults: Arc::new(sim.streams().faults.fork()),
        intensity,
        span: max_len.max(1),
    });
    let mut tasks = Vec::new();
    for c in 0..clients {
        let sim = sim.clone();
        let dialer = dialer.clone();
        let len = sim.streams().workload.range(0, max_len) as usize;
        let payload = sim.streams().data.bytes(len);
        tasks.push(fsfast_core::task::spawn(async move {
            client(&sim, &dialer, c, payload).await;
        }));
    }
    for t in tasks {
        if let Err(e) = t.await {
            sim.fail(format!("client task failed: {e}"));
        }
    }
    net.unbind("echo", PORT);
    match server.await {
        Ok(total) => sim.trace().record(Tag::Note, &[total], || {
            format!("server echoed {total} bytes")
        }),
        Err(e) => sim.fail(format!("server task failed: {e}")),
    }
}

async fn client(sim: &Sim, dialer: &SimDialer, c: usize, payload: Vec<u8>) {
    let stream = match dialer.dial("echo", PORT).await {
        Ok(s) => s,
        Err(e) => return sim.fail(format!("client {c}: dial failed: {e}")),
    };
    let plan = *stream_plan(&stream);
    let (mut rd, mut wr) = tokio::io::split(stream);
    let to_send = payload.clone();
    let mut writer = fsfast_core::task::spawn(async move {
        let r = wr.write_all(&to_send).await;
        if r.is_ok() {
            let _ = wr.shutdown().await;
        }
        (r, wr)
    });
    let mut got = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(3600), rd.read_to_end(&mut got)).await;
    // The writer can only be stuck when the reader gave up (the peer
    // stopped reading our echo): bound it too, so a liveness failure is
    // reported instead of a hang.
    let (wrote, wr) = match tokio::time::timeout(Duration::from_secs(3600), &mut writer).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return sim.fail(format!("client {c}: writer task failed: {e}")),
        Err(_) => {
            writer.abort();
            if plan.is_lossy() {
                // Expected: our reads stopped (stall, reset, truncation),
                // so the echo backs up into our writes.
                sim.trace()
                    .record(Tag::Note, &[c as u64, got.len() as u64], || {
                        format!("client {c} gave up writing after a lossy read fault")
                    });
                if !payload.starts_with(&got) {
                    sim.fail(format!("client {c}: received bytes that are not a prefix"));
                }
                return;
            }
            return sim.fail(format!(
                "client {c}: writer stuck for an hour after the read ended with {:?} \
                 (got {} of {} bytes, plan {plan:?})",
                read.map(|r| r.map_err(|e| e.kind())),
                got.len(),
                payload.len()
            ));
        }
    };
    drop(rd.unsplit(wr));
    sim.trace().record(
        Tag::Note,
        &[
            c as u64,
            got.len() as u64,
            u64::from(read.is_ok()),
            u64::from(wrote.is_ok()),
        ],
        || {
            format!(
                "client {c} sent {} got {} read={:?} write={:?}",
                payload.len(),
                got.len(),
                read.as_ref().map(|r| r.as_ref().map_err(|e| e.kind())),
                wrote.as_ref().map_err(|e| e.kind())
            )
        },
    );
    if !payload.starts_with(&got) {
        sim.fail(format!(
            "client {c}: received {} bytes that are not a prefix of the {} sent (plan {plan:?})",
            got.len(),
            payload.len()
        ));
    }
    if !plan.is_lossy() {
        let complete = matches!(read, Ok(Ok(_))) && wrote.is_ok() && got == payload;
        if !complete {
            sim.fail(format!(
                "client {c}: no lossy fault, but the echo was incomplete: sent {} got {} \
                 read={read:?} write={wrote:?} (plan {plan:?})",
                payload.len(),
                got.len()
            ));
        }
    }
}

fn stream_plan<S>(s: &crate::net::FaultStream<S>) -> &FaultPlan {
    s.plan()
}
