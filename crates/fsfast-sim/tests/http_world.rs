//! Group N of docs/phases/http-client-plan.md: fsfast's own HTTP client, the
//! shipped code, over the simulated network (`src/worlds/http.rs`,
//! `src/worlds/http_timers.rs`). The seed counts here keep a debug
//! `cargo test` short; the swarm budget is `dst run --world http` (and
//! `http-octets`, `http-timers`), as for every world.

use std::collections::BTreeMap;

use fsfast_sim::check;
use fsfast_sim::run_world;
use fsfast_sim::world::{RunConfig, RunReport, WorldSpec};
use fsfast_sim::worlds::http::{self, OCTET_FAULTS, octet_seed};
use fsfast_sim::worlds::http_timers;

/// Run `cfg` and fail with the replay line; add the states reached to `seen`.
fn pass(spec: &WorldSpec, cfg: RunConfig, seen: &mut BTreeMap<String, u64>) -> RunReport {
    let report = run_world(spec, cfg);
    assert!(
        report.passed(),
        "seed {:#x}: {}\n{}",
        report.seed,
        report.replay_line(),
        report.failures.join("\n")
    );
    for (name, n) in &report.stats.sometimes {
        *seen.entry(name.clone()).or_default() += n;
    }
    report
}

fn reached(seen: &BTreeMap<String, u64>, names: &[&str]) {
    for name in names {
        assert!(
            seen.contains_key(&format!("http:{name}")),
            "no seed reached {name}: {seen:?}"
        );
    }
}

/// Without faults and cancellation: every call of HTTP/1.1 and HTTP/2, with
/// redirects and through the proxy.
fn clean(seed: u64) -> RunConfig {
    let mut cfg = RunConfig::new(seed);
    cfg.no_faults = true;
    cfg.no_cancel = true;
    cfg
}

// plan: N1
// spec: none
// docs/phases/http-client-plan.md, group N: a seed gives the same trace hash
// twice, and wherever it runs (docs/DST_PLAN.md, 4.7). The hash covers every
// octet the client reads and writes.
#[test]
fn n1_the_client_is_deterministic() {
    let mut seen = BTreeMap::new();
    for seed in 0..24u64 {
        for cfg in [clean(seed), RunConfig::new(seed)] {
            pass(&http::WORLD, cfg.clone(), &mut seen);
            check::double_run(&http::WORLD, &cfg)
                .unwrap_or_else(|d| panic!("{} seed {seed}: {}", d.check, d.report));
            check::position_independence(&http::WORLD, &cfg, seed ^ 0x55)
                .unwrap_or_else(|d| panic!("{} seed {seed}: {}", d.check, d.report));
        }
    }
    reached(&seen, &["h1", "h2", "proxy", "redirect", "ok"]);
}

// plan: N2
// spec: none
// Group N: under `FaultStream` plans every request ends in its own octets or
// in an error of a documented kind, within its timeouts, on no connection in
// an unknown state, and every permit, stream and ticket returns.
#[test]
fn n2_the_swarm_holds_under_faults() {
    let mut seen = BTreeMap::new();
    for seed in 1000..1600u64 {
        pass(&http::WORLD, RunConfig::new(seed), &mut seen);
    }
    reached(
        &seen,
        &["h1", "h2", "proxy", "redirect", "ok", "error", "cancelled"],
    );
}

// plan: N2
// spec: none
// Group N: one fault at every octet of a pooled connection. The stride leaves
// octets out to keep this short; `dst run --world http-octets` takes all.
#[test]
fn n2_a_fault_at_any_octet_leaves_no_bad_connection() {
    let mut seen = BTreeMap::new();
    for h2 in [false, true] {
        for fault in 0..OCTET_FAULTS.len() {
            // Past the end of what either side sends in this world.
            for at in (0..700).step_by(if h2 { 7 } else { 3 }) {
                pass(
                    &http::WORLD_OCTETS,
                    RunConfig::new(octet_seed(h2, fault, at)),
                    &mut seen,
                );
            }
        }
    }
    reached(&seen, &["h1", "h2", "ok", "error"]);
}

// plan: N3
// spec: none
// Group N: idle expiry, the PING timeout and address fallback fire in virtual
// time, at their times. An idle timer on the std clock would not fire while
// virtual time passes: this is the canary of docs/DST_PLAN.md, section 5.
#[test]
fn n3_the_timers_fire_in_virtual_time() {
    let mut seen = BTreeMap::new();
    for seed in 0..96u64 {
        let mut cfg = RunConfig::new(seed);
        // The std clock stays real here, so that a timer read from it does
        // not follow the virtual time and the world fails: the dst binary,
        // which moves that clock too, would not show it.
        cfg.interpose_clock = false;
        pass(&http_timers::WORLD, cfg, &mut seen);
    }
    reached(&seen, &["idle-expiry", "ping", "fallback"]);
    check::double_run(&http_timers::WORLD, &RunConfig::new(3))
        .unwrap_or_else(|d| panic!("{}: {}", d.check, d.report));
}

// plan: N4
// spec: none
// Group N: polls reordered by the spawn hook, calls cancelled at any poll, no
// faults: every call that was not cancelled has its own answer.
#[test]
fn n4_reordered_polls_and_cancellation_lose_nothing() {
    let mut seen = BTreeMap::new();
    for seed in 5000..5300u64 {
        let mut cfg = RunConfig::new(seed);
        cfg.no_faults = true;
        pass(&http::WORLD, cfg, &mut seen);
    }
    reached(&seen, &["h1", "h2", "ok", "cancelled"]);
}
