//! The tune world (docs/autotune/a1a-status.md, A1a-6): the real
//! [`HostTuner`], [`AimdLimiter`], rate gate, [`LiveKnobs`] and
//! [`FileReader`] driven over [`SimFs`] on a request-level performance
//! model ([`crate::perf`]) under virtual time.
//!
//! One seed draws a [`Swarm`]: a scenario (stationary, an RTT step, a
//! bandwidth step down, throttle bursts, slow consumers, 1% timeouts, a bad
//! start, the kill switch), endpoint parameters, 1 to 32 closed-loop
//! clients, object sizes, whether a sequential reader runs, and whether the
//! limit is a ceiling or a pin. [`sim_request`] stands in for the HTTP
//! transport and mirrors `HttpClient::attempt`: `admit`, `acquire`,
//! `issue`, serve on the model, the SimFs primitive with a data check,
//! `complete` with a [`RequestRecord`].
//!
//! Oracles (each failure is `sim.fail` with a tag):
//!
//! * `[tune-bounds]` every decision and sampled value is inside its knob's
//!   bounds; a pinned knob has no decision that moves it.
//! * `[tune-throttle-epoch]` rate cuts are one per time epoch, and every
//!   throttle the model issued reached the tuner.
//! * `[tune-convergence]` the tuned steady window costs at most 1/0.9 of the
//!   best static limit (the world computes cost itself).
//! * `[tune-stability]` a stationary steady window has no move above 5%, no
//!   freeze and no fallback.
//! * `[tune-slow-consumer]` app-limited traffic lowers no knob without a
//!   throttle, and BtlBw does not fall.
//! * `[tune-rmax]` requests within R_max, probes within 2%.
//! * `[tune-regret]` a bad start ends reverted or close to the defaults.
//! * `[tune-off]` autotune off: no tuner, the limit follows a plain
//!   limiter's trajectory, no slow start under the kill switch.
//! * `[tune-leak]` nothing in flight, no budget in use, no open handle.
//!
//! Known findings are counted as `finding:<tag>` in `tune` and fail in
//! `tune-strict` (docs/autotune/findings.md), as in the engine world.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::clock::monotonic_now;
use fsfast_core::{
    ByteRange, FileInfo, FileSystem, IoHints, OptionReader, Options, ReadHandle, ReadOptions,
    Result, Value, WriteOptions,
};
use fsfast_engine::aimd::{AimdConfig, AimdLimiter};
use fsfast_engine::stats::{OpKind, RequestRecord};
use fsfast_engine::tune::bounds::KnobBounds;
use fsfast_engine::tune::decision::{Decision, Reason};
use fsfast_engine::tune::hints::{LiveKnobs, READAHEAD_HARD_MAX};
use fsfast_engine::tune::host::{HostTuner, Ticket, TunerInit};
use fsfast_engine::tune::limit::{LimitCfg, LimitCtl};
use fsfast_engine::tune::observe::{Micros, Signal, WORK_FLOOR};
use fsfast_engine::tune::options::{AutotuneEnv, AutotuneOptions, Mode};
use fsfast_engine::tune::pins::{Knob, KnobSource};
use fsfast_engine::tune::registry::{EndpointRegistry, HostKey, RegistryConfig, TuneContext};
use fsfast_engine::tune::sched::time_epoch_len;
use fsfast_engine::tune::signals::is_speculative;
use fsfast_engine::{CacheMode, FileReader, MemoryBudget, ReaderConfig};
use fsfast_memory::MemoryFileSystem;
use tokio::time::Instant;

use crate::cover::{self, Cover, sometimes};
use crate::handles::{SimConfig, SimCtx};
use crate::perf::{Outcome, PerfModel, PerfParams};
use crate::rng::{SimRng, derive};
use crate::simfs::SimFs;
use crate::trace::Tag;
use crate::vobj::VObj;
use crate::world::{Body, Sim, WorldSpec};

/// The world registration (known findings counted, not failed).
pub const WORLD: WorldSpec = WorldSpec {
    name: "tune",
    about: "autotuner loops 1, 2 and 7 on the real limiter, gate and reader over a request-level performance model",
    body,
};

/// The same world, failing on known findings.
pub const WORLD_STRICT: WorldSpec = WorldSpec {
    name: "tune-strict",
    about: "the tune world, failing on known findings too",
    body: body_strict,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim, false))
}

fn body_strict(sim: Sim) -> Body {
    Box::pin(run(sim, true))
}

/// The narrow tag of the open finding that `tag` is when it fails on `sw`,
/// if any (docs/autotune/findings.md). An oracle is demoted only for the
/// swarm shape its finding is filed under; everywhere else it stays fatal.
fn known_tag(sw: &Swarm, tag: &str) -> Option<&'static str> {
    match (tag, sw.scenario) {
        // F-a1a-2: after an RTT step the limit controller's reference is
        // the old, lower TTFB until the floor re-measurement, which a limit
        // of one or two cannot feed, so the limit shrinks to 1 to 3.
        ("tune-convergence", Scenario::RttStep) => Some("tune-convergence-f-a1a-2"),
        ("tune-regret", Scenario::RttStep) => Some("tune-regret-f-a1a-2"),
        // F-a1a-1: after the limiter's loss cuts (a burst of refusals, a
        // timeout) the tuner, which owns growth, regrows one step per
        // epoch where the limiter's own slow start doubles, and the
        // governor's rate limit lingers: the run ends slower than a plain
        // limiter on the same workload (a refusal costs the model one
        // round trip only).
        ("tune-regret", Scenario::ThrottleBursts | Scenario::Timeouts1Pct) => {
            Some("tune-regret-f-a1a-1")
        }
        // The same runs also issue more requests per useful unit than the
        // defaults' (the collapsed limit retries refused and stalled
        // requests at the same price while moving fewer bytes).
        ("tune-rmax", Scenario::RttStep) => Some("tune-rmax-f-a1a-2"),
        ("tune-rmax", Scenario::ThrottleBursts) => Some("tune-rmax-f-a1a-1"),
        // F-a1a-4: when completions are sparse (requests that run for
        // seconds) an epoch rarely holds the samples the limit controller
        // needs, so STARTUP's doubling is late or never comes while a plain
        // limiter has slow-started at once. Filed by the state the run is
        // in, whatever the scenario.
        ("tune-regret-startup" | "tune-stability-startup", _) => Some("tune-regret-f-a1a-4"),
        _ => None,
    }
}

/// Counters that must be non-zero over a swarm (they prove the oracles are
/// not vacuous).
pub const COUNTERS: &[&str] = &[
    "tune:throttle-cut",
    "tune:probe-up",
    "tune:probe-down",
    "tune:probe-revert",
    "tune:control-round",
    "tune:regret-revert",
    "tune:app-limited-epoch",
    "tune:readahead-set",
    "tune:startup-exit",
    "tune:convergence-checked",
    "tune:off-run",
    "tune:kill-explicit",
    "tune:kill-env",
];

const MIB: u64 = 1 << 20;
/// Shortest run whose steady window is compared with the defaults'.
const MIN_JUDGED: Duration = Duration::from_secs(30);
/// Most requests per second a drawn workload may ask of the model (keeps a
/// run, and the static reruns of the convergence oracle, affordable).
const MAX_RATE: f64 = 250.0;
/// Most payload bytes per second a drawn workload may move (every byte is
/// generated and checked).
const MAX_DATA_RATE: f64 = 4e6;
/// The limiter ceiling of a client without `limit_per_host`.
const DEFAULT_MAX: usize = 64;
/// The starting limit of a client without an option.
const DEFAULT_INITIAL: usize = 16;
/// The slow start threshold of a client without the tuner.
const NATIVE_SLOW_START: usize = 64;

/// What one seed exercises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Constant endpoint.
    Stationary,
    /// RTT goes from 1 ms to 50 ms.
    RttStep,
    /// Link and connection rates drop to a tenth.
    BwStepDown,
    /// Periodic bursts of 503s.
    ThrottleBursts,
    /// Few clients that think between requests.
    SlowConsumer,
    /// 1% of requests time out.
    Timeouts1Pct,
    /// The limit starts at 1.
    BadStart,
    /// `autotune=False` (or unset): no tuner.
    KillSwitch,
}

impl Scenario {
    /// Every scenario.
    pub const ALL: [Scenario; 8] = [
        Scenario::Stationary,
        Scenario::RttStep,
        Scenario::BwStepDown,
        Scenario::ThrottleBursts,
        Scenario::SlowConsumer,
        Scenario::Timeouts1Pct,
        Scenario::BadStart,
        Scenario::KillSwitch,
    ];

    /// The name used in traces and tests.
    pub fn name(self) -> &'static str {
        match self {
            Scenario::Stationary => "stationary",
            Scenario::RttStep => "rtt-step",
            Scenario::BwStepDown => "bw-step-down",
            Scenario::ThrottleBursts => "throttle-bursts",
            Scenario::SlowConsumer => "slow-consumer",
            Scenario::Timeouts1Pct => "timeouts-1pct",
            Scenario::BadStart => "bad-start",
            Scenario::KillSwitch => "kill-switch",
        }
    }
}

/// The scenario `seed` draws (its first swarm draw), without running it.
pub fn scenario_of(seed: u64) -> Scenario {
    let streams = crate::rng::Streams::new(seed);
    *streams.swarm.pick(&Scenario::ALL)
}

/// What a seed's swarm contains, for tests that need a particular shape:
/// `(scenario, limit_per_host ceiling, pinned limit)`.
pub fn describe(seed: u64) -> (Scenario, Option<usize>, Option<usize>) {
    let streams = crate::rng::Streams::new(seed);
    let sw = Swarm::draw(&streams.swarm, seed, None, None);
    (sw.scenario, sw.ceiling, sw.pin)
}

/// The `autotune_bounds` range (`lo < hi`) for the limit that `seed` draws.
pub fn bounds_of(seed: u64) -> Option<(usize, usize)> {
    let streams = crate::rng::Streams::new(seed);
    Swarm::draw(&streams.swarm, seed, None, None).bounds
}

/// A sequential reader beside the clients.
#[derive(Debug, Clone, Copy)]
struct ReaderSpec {
    size: u64,
    request_size: u64,
    chunk: usize,
    think: Duration,
}

/// Periodic throttle bursts.
#[derive(Debug, Clone, Copy)]
struct Bursts {
    period: Duration,
    length: Duration,
    rate: f64,
}

/// How the kill-switch scenario turns the tuner off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kill {
    /// `autotune=False`.
    Option,
    /// `FSFAST_AUTOTUNE=0` over `autotune=True`.
    Env,
    /// No `autotune` option at all.
    Unset,
}

#[derive(Debug, Clone)]
struct Swarm {
    scenario: Scenario,
    /// Kill switch scenario: how the tuner is switched off.
    kill: Kill,
    params: PerfParams,
    step: Option<PerfParams>,
    bursts: Option<Bursts>,
    clients: usize,
    think: Duration,
    small_frac: f64,
    small_sizes: Vec<u64>,
    range_bytes: u64,
    dur: Duration,
    reader: Option<ReaderSpec>,
    ceiling: Option<usize>,
    pin: Option<usize>,
    /// An `autotune_bounds` range for the limit with `lo < hi`.
    bounds: Option<(usize, usize)>,
    start_limit: Option<usize>,
    /// Bad start: the limit controller is replaced by one stuck at 2.
    planted: bool,
    seed: u64,
    /// Pass `autotune_seed` (else the tuner draws its seed from the
    /// entropy seam at creation).
    seeded: bool,
    check_convergence: bool,
}

impl Swarm {
    fn draw(r: &SimRng, seed: u64, max_clients: Option<usize>, max_ops: Option<usize>) -> Swarm {
        let scenario = *r.pick(&Scenario::ALL);
        let mut params = PerfParams {
            rtt: Duration::from_millis(*r.pick(&[1u64, 5, 20, 50, 100])),
            server_time: Duration::from_millis(*r.pick(&[1u64, 5, 20])),
            link_rate: *r.pick(&[1.25e6, 6.25e6, 31e6, 125e6]),
            conn_rate_cap: *r.pick(&[125e3, 625e3, 3e6, 50e6]),
            knee: *r.pick(&[8usize, 32, 128]),
            noise_sigma: *r.pick(&[0.02, 0.05, 0.1]),
            ..PerfParams::default()
        };
        let mut range_bytes = *r.pick(&[4u64 << 10, 16 << 10, 64 << 10, 256 << 10]);
        let mut small_frac = *r.pick(&[0.0, 0.3, 1.0]);
        let mut small_sizes: Vec<u64> = (0..6)
            .map(|_| *r.pick(&[2048u64, 4096, 16 << 10, 64 << 10]))
            .collect();
        let mut clients = r.range(1, 32) as usize;
        let mut think = Duration::from_millis(*r.pick(&[0u64, 0, 0, 5, 20]));
        let mut dur = Duration::from_secs(r.range(30, 120));
        let mut ceiling = r.chance(0.25).then(|| *r.pick(&[4usize, 8, 32]));
        let mut pin = (ceiling.is_none() && r.chance(0.1)).then(|| *r.pick(&[2usize, 8, 24]));
        // A range for the limit well below the limiter's own maximum, so
        // a controller that wants more is held by the bound and nothing else.
        let mut bounds = (pin.is_none() && ceiling.is_none() && r.chance(0.15))
            .then(|| *r.pick(&[(2usize, 6usize), (4, 12), (1, 4)]));
        let mut reader = r.chance(0.4).then(|| ReaderSpec {
            size: 256 * MIB,
            request_size: *r.pick(&[16u64 << 10, 64 << 10, 256 << 10]),
            chunk: *r.pick(&[4usize << 10, 16 << 10, 64 << 10]),
            think: Duration::from_millis(*r.pick(&[0u64, 5, 50])),
        });
        let fat_reader = r.chance(0.4);
        let seeded = r.chance(0.5);
        let long_haul_draw = r.chance(0.3);
        let check_convergence = r.chance(0.5);
        let mut step = None;
        let mut bursts = None;
        let mut start_limit = None;
        let mut kill = Kill::Unset;
        let mut planted = false;
        match scenario {
            Scenario::Stationary => {}
            Scenario::RttStep => {
                params.rtt = Duration::from_millis(1);
                params.server_time = params.server_time.min(Duration::from_millis(5));
                step = Some(PerfParams {
                    rtt: Duration::from_millis(50),
                    ..params
                });
            }
            Scenario::BwStepDown => {
                step = Some(PerfParams {
                    link_rate: params.link_rate / 10.0,
                    conn_rate_cap: params.conn_rate_cap / 10.0,
                    ..params
                });
            }
            Scenario::ThrottleBursts => {
                bursts = Some(Bursts {
                    period: Duration::from_secs(12),
                    length: Duration::from_secs(3),
                    rate: *r.pick(&[20.0, 50.0, 100.0]),
                });
                params.retry_after = r.chance(0.5).then(|| Duration::from_millis(200));
            }
            Scenario::SlowConsumer => {
                clients = r.range(1, 4) as usize;
                think = Duration::from_millis(*r.pick(&[100u64, 300, 1000]));
            }
            Scenario::Timeouts1Pct => params.timeout_prob = 0.01,
            Scenario::BadStart => {
                // A limit of 2 on a long, wide path where 16 clients want
                // more: the tuned run is far below the defaults unless the
                // tuner grows it or the guard reverts.
                start_limit = Some(2);
                params.rtt = Duration::from_millis(100);
                params.server_time = Duration::from_millis(20);
                params.timeout_prob = 0.0;
                params.link_rate = 125e6;
                params.conn_rate_cap = 50e6;
                params.knee = 128;
                // Half of the bad starts plant a controller that has gone
                // wrong (it never moves the limit above 2): the real one
                // corrects every start the world draws, so only a planted
                // one lets the regret guard's rounds fail three times and
                // revert (`tune:regret-revert`).
                planted = r.chance(0.5);
                if planted {
                    // The defaults' limit must be below the 16 clients'
                    // demand: a control sub-epoch at a limit above it has
                    // no backlogged request, so its cost is unusable and
                    // the round inconclusive.
                    ceiling = Some(8);
                    pin = None;
                    bounds = None;
                }
                range_bytes = 4 << 10;
                small_frac = 0.0;
                clients = 16;
                think = Duration::ZERO;
            }
            Scenario::KillSwitch => kill = *r.pick(&[Kill::Option, Kill::Env, Kill::Unset]),
        }
        if scenario == Scenario::KillSwitch {
            // No tuner, so nothing to pin.
            pin = None;
            bounds = None;
        }
        if scenario == Scenario::BadStart {
            // Three failed control rounds in a row revert, and rounds are
            // at least 50 round lengths apart (about 5 minutes).
            dur = Duration::from_secs(1100);
            reader = None;
        }
        if let Some(rs) = reader.as_mut()
            && fat_reader
            && !matches!(
                scenario,
                Scenario::RttStep | Scenario::BwStepDown | Scenario::SlowConsumer
            )
        {
            // A long fat link read in 1 MiB requests: the one place where
            // 2 x r1 x TTFB can exceed the readahead default (r1 needs
            // bodies of 1 MiB or more).
            rs.request_size = MIB;
            rs.chunk = 64 << 10;
            rs.think = Duration::from_millis(50);
            params.rtt = Duration::from_millis(100);
            params.link_rate = 125e6;
            params.conn_rate_cap = 50e6;
            // Readahead fetches are speculative (app-limited), so the size
            // epoch that raises the window needs backlogged traffic from
            // elsewhere: many clients with tiny requests keep the limit
            // full.
            clients = 32;
            small_frac = 0.0;
            range_bytes = 4 << 10;
            // With at most two requests in flight the limit is always full
            // (backlogged), and the reader's 1 MiB bodies give r1 samples
            // (they need at most two in flight).
            ceiling = Some(2);
            pin = None;
            bounds = None;
            if let Some(st) = step.as_mut() {
                st.link_rate = params.link_rate.min(st.link_rate);
            }
        }
        // Long-haul: enough time for three failed control rounds (about 5
        // minutes apart) to revert; tiny payloads and a low request rate
        // keep the run cheap.
        let long_haul = long_haul_draw
            && !check_convergence
            && matches!(
                scenario,
                Scenario::Stationary | Scenario::RttStep | Scenario::BwStepDown
            );
        if long_haul {
            dur = Duration::from_secs(1500);
            reader = None;
            range_bytes = range_bytes.min(16 << 10);
            for sz in &mut small_sizes {
                *sz = (*sz).min(16 << 10);
            }
        }
        if let Some(n) = max_clients {
            clients = clients.min(n).max(1);
        }
        if let Some(n) = max_ops {
            dur = dur.min(Duration::from_secs(n.max(1) as u64));
        }
        // Keep the request rate affordable: add think time to fast cycles.
        let avg = small_frac * (small_sizes.iter().sum::<u64>() as f64 / small_sizes.len() as f64)
            + (1.0 - small_frac) * range_bytes as f64;
        let cycle = (params.rtt + params.server_time).as_secs_f64() + think.as_secs_f64();
        let max_rate = if scenario == Scenario::BadStart || long_haul {
            60.0
        } else {
            MAX_RATE.min(MAX_DATA_RATE / avg.max(1.0))
        };
        let want = clients as f64 / max_rate - cycle;
        if want > 0.0 {
            think += Duration::from_secs_f64(want);
        }
        Swarm {
            scenario,
            kill,
            params,
            step,
            bursts,
            clients,
            think,
            small_frac,
            small_sizes,
            range_bytes,
            dur,
            reader,
            ceiling,
            pin,
            bounds,
            start_limit,
            planted,
            seed,
            seeded,
            check_convergence: check_convergence
                && matches!(
                    scenario,
                    Scenario::Stationary | Scenario::RttStep | Scenario::BwStepDown
                )
                && pin.is_none()
                && bounds.is_none(),
        }
    }

    /// The largest value the limiter may ever have.
    fn limit_hi(&self) -> usize {
        self.pin
            .or(self.bounds.map(|b| b.1))
            .or(self.ceiling)
            .unwrap_or(DEFAULT_MAX)
    }

    /// The limiter configuration the transport builds for `slow_start`.
    fn aimd(&self, slow_start: usize) -> AimdConfig {
        let max = self.ceiling.unwrap_or(DEFAULT_MAX);
        AimdConfig {
            min_limit: 1,
            initial_limit: DEFAULT_INITIAL.min(max),
            max_limit: max,
            latency_tolerance: None,
            slow_start_threshold: slow_start,
            ..AimdConfig::default()
        }
    }
}

/// How a run is built.
#[derive(Debug, Clone)]
enum Setup {
    /// As the transport does: options, registry, tuner when online.
    Options(AutotuneOptions, AutotuneEnv),
    /// A plain limiter built by the world (static and reference runs).
    Direct(AimdConfig),
}

/// One request.
#[derive(Debug, Clone, Copy)]
enum Fetch {
    /// A whole small object.
    Small(usize),
    /// A range of virtual object `obj` (0: clients' object, 1: reader's).
    Range { obj: usize, off: u64, len: usize },
}

/// What one attempt came to.
enum Attempt {
    Ok(Bytes),
    Throttled(Option<Duration>),
    Timeout,
}

#[derive(Default)]
struct Meters {
    attempts: u64,
    ok: u64,
    failed_ops: u64,
    /// `(time since run start in microseconds, useful units)`.
    completions: Vec<(u64, u64)>,
    model_throttles: u64,
    model_timeouts: u64,
    first_throttle: Option<u64>,
    /// The limiter's limit at each issue.
    limits: Vec<u32>,
    slow_start_seen: bool,
    app_limited: u64,
    ra_gen: u64,
    violations: Vec<String>,
}

/// Everything one run has: model, SimFs, limiter, tuner, meters.
struct Env {
    sim: Sim,
    sw: Arc<Swarm>,
    perf: Arc<PerfModel>,
    fs: SimFs<MemoryFileSystem>,
    ctx: Arc<SimCtx>,
    handles: Vec<(VObj, Arc<dyn ReadHandle>)>,
    small: Vec<(String, VObj)>,
    limiter: AimdLimiter,
    tuner: Option<Arc<HostTuner>>,
    live: Arc<LiveKnobs>,
    registry: Option<Arc<EndpointRegistry>>,
    budget: MemoryBudget,
    t0: Instant,
    m: Mutex<Meters>,
}

/// Keep the first few violations of a tag: one defect repeats on every
/// request.
fn push_violation(m: &mut Meters, tag: &str, msg: String) {
    let head = format!("[{tag}]");
    if m.violations.iter().filter(|v| v.starts_with(&head)).count() < 3 {
        m.violations.push(format!("{head} {msg}"));
    }
}

fn parse_options(pairs: &[(&str, Value)], env: &AutotuneEnv) -> AutotuneOptions {
    let opts: Options = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let mut r = OptionReader::new("sim", opts);
    let o = AutotuneOptions::take(&mut r, env).unwrap_or_else(|e| panic!("autotune options: {e}"));
    r.finish()
        .unwrap_or_else(|e| panic!("autotune options: {e}"));
    o
}

/// The ticket of one request: completed explicitly, or as a cancellation
/// when the request is dropped (the transport's `TuneGuard`: an aborted
/// readahead fetch must still complete its ticket).
struct TicketGuard {
    tuner: Arc<HostTuner>,
    ticket: Option<Ticket>,
    record: RequestRecord,
}

impl TicketGuard {
    fn finish(mut self, rec: &RequestRecord, signal: Signal, retry_after: Option<Duration>) {
        if let Some(tk) = self.ticket.take() {
            self.tuner.complete(tk, rec, signal, retry_after);
        }
    }
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        if let Some(tk) = self.ticket.take() {
            let mut r = self.record.clone();
            r.ok = false;
            r.bytes_in = 0;
            self.tuner.complete(tk, &r, Signal::None, None);
        }
    }
}

impl Env {
    async fn new(sim: &Sim, sw: &Arc<Swarm>, setup: &Setup, label: &str) -> Arc<Env> {
        let cover = Cover::new(sim.clone());
        let ctx = SimCtx::new(sim.clone(), SimConfig::QUIET, cover, None, None);
        let mem = MemoryFileSystem::new_isolated();
        let mut small = Vec::new();
        for (i, size) in sw.small_sizes.iter().enumerate() {
            let o = VObj {
                seed: derive(sw.seed, &format!("small{i}")),
                size: *size,
            };
            let path = format!("/sim/s{i}");
            mem.pipe_file(&path, o.read(0, *size as usize), &WriteOptions::default())
                .await
                .unwrap_or_else(|e| panic!("seeding the memory filesystem: {e}"));
            small.push((path, o));
        }
        let big = VObj {
            seed: derive(sw.seed, "big"),
            size: 64 * MIB,
        };
        let rd = VObj {
            seed: derive(sw.seed, "reader"),
            size: sw.reader.map_or(MIB, |r| r.size),
        };
        let fs = SimFs::phase1(mem, ctx.clone())
            .with_vobj("/sim/big", big)
            .with_vobj("/sim/reader", rd);
        let mut handles = Vec::new();
        for (p, o) in [("/sim/big", big), ("/sim/reader", rd)] {
            let h = fs
                .open_read(p, &ReadOptions::default())
                .await
                .unwrap_or_else(|e| panic!("opening {p}: {e}"));
            handles.push((o, h));
        }
        // The transport's tuning context: an own registry, never the
        // ambient one, and the autotune environment carried by value.
        let tctx = match setup {
            Setup::Options(_, env) => {
                let mut c =
                    TuneContext::with_registry(EndpointRegistry::new(RegistryConfig::default()));
                c.autotune_env = Some(env.clone());
                Some(c)
            }
            Setup::Direct(_) => None,
        };
        let live = tctx
            .as_ref()
            .map_or_else(LiveKnobs::new, |c| c.live.clone());
        if let Some(r) = sw.reader {
            live.set_request_size(r.request_size);
        }
        let perf = PerfModel::new(sw.params, SimRng::new(derive(sw.seed, "perf")));
        let t0 = monotonic_now();
        let (limiter, tuner, registry) = match setup {
            Setup::Direct(cfg) => (AimdLimiter::new(cfg.clone()), None, None),
            Setup::Options(o, _) => {
                let tctx = tctx.as_ref().expect("an options run has a context");
                let mut o = o.clone();
                if let Some(env) = &tctx.autotune_env {
                    o.apply_env(env)
                        .unwrap_or_else(|e| panic!("autotune environment: {e}"));
                }
                let online = o.mode == Mode::Online;
                let slow = if online {
                    0
                } else {
                    o.slow_start_threshold(NATIVE_SLOW_START)
                };
                let cfg = sw.aimd(slow);
                let registry = tctx.registry.clone();
                let key = HostKey::new("https", "sim.test", 443);
                let limit_source = if sw.ceiling.is_some() {
                    KnobSource::UserCeiling
                } else {
                    KnobSource::Default
                };
                let start = sw.start_limit;
                let init = |limiter: AimdLimiter| {
                    if let Some(s) = start {
                        limiter.set_limit(s);
                    }
                    HostTuner::new(
                        &TunerInit {
                            options: o.clone(),
                            live: live.clone(),
                            limiter,
                            limit_source,
                            request_size: sw.reader.map_or(256 << 10, |r| r.request_size),
                            native_slow_start: NATIVE_SLOW_START.min(cfg.max_limit),
                            host: key.to_string(),
                        },
                        monotonic_now(),
                    )
                };
                let host = registry.host_with(
                    &key,
                    &cfg,
                    online.then_some(&init as &dyn Fn(AimdLimiter) -> Arc<HostTuner>),
                );
                let tuner = if online { host.tuner.clone() } else { None };
                if sw.planted
                    && let Some(t) = &tuner
                {
                    t.plant_limit_ctl(LimitCtl::new(
                        2,
                        KnobBounds { lo: 1, hi: 2 },
                        LimitCfg::default(),
                    ));
                }
                (host.limiter.clone(), tuner, Some(registry))
            }
        };
        sim.trace().record_fmt(
            Tag::Note,
            format_args!(
                "run {label}: limit {} tuner {}",
                limiter.limit(),
                tuner.is_some()
            ),
        );
        Arc::new(Env {
            sim: sim.clone(),
            sw: sw.clone(),
            perf,
            fs,
            ctx,
            handles,
            small,
            limiter,
            tuner,
            live,
            registry,
            budget: MemoryBudget::new(256 << 20),
            t0,
            m: Mutex::new(Meters::default()),
        })
    }

    fn m(&self) -> MutexGuard<'_, Meters> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now_us(&self) -> u64 {
        u64::try_from(
            monotonic_now()
                .saturating_duration_since(self.t0)
                .as_micros(),
        )
        .unwrap_or(u64::MAX)
    }

    fn violation(&self, tag: &str, msg: String) {
        push_violation(&mut self.m(), tag, msg);
    }

    fn bytes_of(&self, f: Fetch) -> u64 {
        match f {
            Fetch::Small(i) => self.small[i].1.size,
            Fetch::Range { len, .. } => len as u64,
        }
    }

    /// The SimFs primitive of `f`, with a data check.
    async fn primitive(&self, f: Fetch) -> Result<Bytes> {
        match f {
            Fetch::Small(i) => {
                let (path, o) = &self.small[i];
                let d = self.fs.cat_file(path, ByteRange::Full).await?;
                if let Some(bad) = o.check(0, &d) {
                    self.violation("tune-data", format!("{path}: wrong byte at {bad}"));
                }
                Ok(d)
            }
            Fetch::Range { obj, off, len } => {
                let (o, h) = &self.handles[obj];
                let d = h.read_at(off, len).await?;
                if let Some(bad) = o.check(off, &d) {
                    self.violation(
                        "tune-data",
                        format!("object {obj} at {off}+{len}: wrong byte at {bad}"),
                    );
                }
                Ok(d)
            }
        }
    }

    /// One request as `HttpClient::attempt` issues it.
    async fn attempt(&self, f: Fetch) -> Attempt {
        if let Some(t) = &self.tuner {
            t.admit().await;
        }
        let permit = self.limiter.acquire().await;
        let ticket = self.tuner.as_ref().map(|t| t.issue());
        let bytes = self.bytes_of(f);
        {
            let mut m = self.m();
            m.attempts += 1;
            m.limits
                .push(u32::try_from(permit.limit_at_issue()).unwrap_or(u32::MAX));
            m.slow_start_seen |= self.limiter.in_slow_start();
            if permit.limit_at_issue() > self.sw.limit_hi() || permit.limit_at_issue() == 0 {
                let msg = format!(
                    "limit {} outside [1, {}]",
                    permit.limit_at_issue(),
                    self.sw.limit_hi()
                );
                push_violation(&mut m, "tune-bounds", msg);
            }
            drop(m);
        }
        let mut rec = RequestRecord::new(OpKind::Read, Duration::ZERO, false);
        rec.in_flight_at_issue = u32::try_from(permit.in_flight_at_issue()).unwrap_or(u32::MAX);
        rec.limit_at_issue = u32::try_from(permit.limit_at_issue()).unwrap_or(u32::MAX);
        rec.waiter = !is_speculative();
        if rec.app_limited() {
            self.m().app_limited += 1;
        }
        let guard = self.tuner.clone().zip(ticket).map(|(t, tk)| TicketGuard {
            tuner: t,
            ticket: Some(tk),
            record: rec.clone(),
        });
        let served = self.perf.serve(0, bytes).await;
        match served.result {
            Outcome::Ok => match self.primitive(f).await {
                Ok(d) => {
                    rec.ok = true;
                    rec.latency = served.ttfb;
                    rec.ttfb = Some(served.ttfb);
                    rec.bytes_in = bytes;
                    permit.success_with_latency(served.ttfb);
                    if let Some(g) = guard {
                        g.finish(&rec, Signal::None, None);
                    }
                    Attempt::Ok(d)
                }
                Err(e) => {
                    self.sim.fail(format!("[tune-data] primitive failed: {e}"));
                    permit.dropped();
                    if let Some(g) = guard {
                        g.finish(&rec, Signal::Error, None);
                    }
                    Attempt::Timeout
                }
            },
            Outcome::Throttled { retry_after } => {
                rec.latency = served.ttfb;
                rec.ttfb = Some(served.ttfb);
                let at = self.now_us();
                {
                    let mut m = self.m();
                    m.model_throttles += 1;
                    m.first_throttle.get_or_insert(at);
                }
                permit.throttled();
                if let Some(g) = guard {
                    g.finish(&rec, Signal::Throttle, retry_after);
                }
                Attempt::Throttled(retry_after)
            }
            Outcome::Timeout => {
                rec.latency = served.ttfb;
                let at = self.now_us();
                {
                    let mut m = self.m();
                    m.model_timeouts += 1;
                    m.first_throttle.get_or_insert(at);
                }
                permit.throttled();
                if let Some(g) = guard {
                    g.finish(&rec, Signal::Timeout, None);
                }
                Attempt::Timeout
            }
        }
    }

    /// One fetch with the retries of the client above the transport.
    async fn fetch(&self, f: Fetch) -> std::result::Result<Bytes, ()> {
        for n in 0..8u32 {
            match self.attempt(f).await {
                Attempt::Ok(d) => {
                    let units = self.bytes_of(f).max(WORK_FLOOR);
                    let at = self.now_us();
                    let mut m = self.m();
                    m.ok += 1;
                    m.completions.push((at, units));
                    return Ok(d);
                }
                Attempt::Throttled(ra) => {
                    let wait = ra.unwrap_or(Duration::from_millis(25 << n.min(6)));
                    tokio::time::sleep(wait).await;
                }
                Attempt::Timeout => {}
            }
        }
        self.m().failed_ops += 1;
        Err(())
    }

    fn pick(&self, rng: &SimRng) -> Fetch {
        if rng.chance(self.sw.small_frac) {
            Fetch::Small(rng.below(self.small.len() as u64) as usize)
        } else {
            let len = self.sw.range_bytes as usize;
            let size = self.handles[0].0.size;
            let slots = (size - len as u64) / 4096;
            Fetch::Range {
                obj: 0,
                off: rng.below(slots.max(1)) * 4096,
                len,
            }
        }
    }
}

/// The read handle the sequential reader opens: every `read_at` is a
/// simulated request.
#[derive(Debug)]
struct PerfReadHandle {
    env: Arc<Env>,
    info: FileInfo,
    hints: IoHints,
}

#[fsfast_core::async_trait]
impl ReadHandle for PerfReadHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        self.hints
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let size = self.info.size;
        let len = len.min(size.saturating_sub(offset) as usize);
        if len == 0 {
            return Ok(Bytes::new());
        }
        self.env
            .fetch(Fetch::Range {
                obj: 1,
                off: offset,
                len,
            })
            .await
            .map_err(|()| {
                fsfast_core::Error::new(
                    fsfast_core::ErrorKind::Throttled,
                    "simulated request gave up",
                )
            })
    }
}

async fn client_main(env: Arc<Env>, i: usize, deadline: Instant) {
    let rng = SimRng::new(derive(env.sw.seed, &format!("client{i}")));
    while Instant::now() < deadline {
        let f = env.pick(&rng);
        let _ = env.fetch(f).await;
        if !env.sw.think.is_zero() {
            let j = 0.5 + (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
            tokio::time::sleep(env.sw.think.mul_f64(j)).await;
        }
    }
}

async fn reader_main(env: Arc<Env>, spec: ReaderSpec, deadline: Instant) {
    let (obj, _) = env.handles[1];
    let handle = Arc::new(PerfReadHandle {
        env: env.clone(),
        info: FileInfo::file("/sim/reader", spec.size),
        hints: IoHints {
            request_size: spec.request_size as usize,
            max_concurrency: 8,
            coalesce_gap: 0,
            max_coalesced: 1 << 20,
        },
    });
    let mut rd = FileReader::new(
        handle,
        ReaderConfig {
            cache: CacheMode::Readahead,
            request_size: None,
            concurrency: Some(4),
            min_readahead: 256 << 10,
            max_readahead: None,
            live: Some(env.live.clone()),
            budget: Some(env.budget.clone()),
        },
    );
    let mut pos = 0u64;
    while Instant::now() < deadline {
        match rd.read(Some(spec.chunk)).await {
            Ok(d) => {
                if let Some(bad) = obj.check(pos, &d) {
                    env.violation("tune-data", format!("reader at {pos}: wrong byte at {bad}"));
                }
                pos += d.len() as u64;
                if d.len() < spec.chunk {
                    pos = 0;
                    let _ = rd.seek(std::io::SeekFrom::Start(0));
                }
            }
            Err(_) => {
                pos = rd.tell();
            }
        }
        let g = env.live.generation();
        {
            let mut m = env.m();
            if g != m.ra_gen {
                m.ra_gen = g;
                drop(m);
                sometimes(&env.sim, "tune:readahead-set");
            }
        }
        if let Some(v) = env.live.readahead_max() {
            if v > READAHEAD_HARD_MAX {
                env.violation(
                    "tune-bounds",
                    format!("readahead max {v} above the hard cap"),
                );
            }
            if let Some(t) = &env.tuner
                && let Some(k) = t.snapshot().knobs.get(&Knob::ReadaheadMax)
                && (v < k.lo || v > k.hi)
            {
                env.violation(
                    "tune-bounds",
                    format!("readahead max {v} outside [{}, {}]", k.lo, k.hi),
                );
            }
        }
        if !spec.think.is_zero() {
            tokio::time::sleep(spec.think).await;
        }
    }
    let _ = rd.close().await;
}

/// What a finished run leaves for the oracles.
struct Out {
    env: Arc<Env>,
    dur_us: u64,
}

impl Out {
    /// Units completed in the last `1 - from_frac` of the run, and the
    /// largest single completion in it (the granularity of that count).
    fn window_units(&self, from_frac: f64) -> (u64, u64) {
        let from = (self.dur_us as f64 * from_frac) as u64;
        let m = self.env.m();
        let mut sum = 0u64;
        let mut q = 0u64;
        for (_, u) in m.completions.iter().filter(|(t, _)| *t >= from) {
            sum += *u;
            q = q.max(*u);
        }
        (sum, q)
    }

    /// Whether this run's cost over the window is worse than `reference`'s
    /// by more than `ratio` AND by more than the window's granularity: a
    /// window that holds a few large completions (a reader's 256 KiB
    /// requests) moves by a whole request with the timing of one
    /// completion, which is not a difference of the controllers (a
    /// 55 against 63 requests at an identical limit failed `tune-regret`
    /// at 1.19x).
    fn worse_than(&self, reference: &Out, from_frac: f64, ratio: f64) -> Option<(f64, f64)> {
        let (t, d) = (self.cost(from_frac)?, reference.cost(from_frac)?);
        let (tu, tq) = self.window_units(from_frac);
        let (du, dq) = reference.window_units(from_frac);
        let slack = 2 * tq.max(dq);
        let beyond_granularity = (tu as f64) < du as f64 / ratio - slack as f64;
        (t > d * ratio && beyond_granularity).then_some((t, d))
    }

    /// Seconds per useful unit over `[from, to)` of the run; `None` without
    /// completions.
    fn cost(&self, from_frac: f64) -> Option<f64> {
        let from = (self.dur_us as f64 * from_frac) as u64;
        let m = self.env.m();
        let units: u64 = m
            .completions
            .iter()
            .filter(|(t, _)| *t >= from)
            .map(|(_, u)| *u)
            .sum();
        if units == 0 {
            return None;
        }
        Some((self.dur_us - from) as f64 / 1e6 / units as f64)
    }
}

async fn run_once(sim: &Sim, sw: &Arc<Swarm>, setup: &Setup, label: &str) -> Out {
    let env = Env::new(sim, sw, setup, label).await;
    let deadline = Instant::now() + sw.dur;
    let mut tasks = Vec::new();
    for i in 0..sw.clients {
        let e = env.clone();
        tasks.push(fsfast_core::task::spawn(client_main(e, i, deadline)));
    }
    if let Some(spec) = sw.reader {
        let e = env.clone();
        tasks.push(fsfast_core::task::spawn(reader_main(e, spec, deadline)));
    }
    let mut side = Vec::new();
    if let Some(step) = sw.step {
        let e = env.clone();
        let at = sw.dur.mul_f64(0.35);
        side.push(fsfast_core::task::spawn(async move {
            tokio::time::sleep(at).await;
            e.perf.set_params(step);
        }));
    }
    if let Some(b) = sw.bursts {
        let e = env.clone();
        side.push(fsfast_core::task::spawn(async move {
            let base = e.sw.params;
            while Instant::now() < deadline {
                tokio::time::sleep(b.period - b.length).await;
                e.perf.set_params(PerfParams {
                    throttle_rate: b.rate,
                    ..base
                });
                tokio::time::sleep(b.length).await;
                e.perf.set_params(base);
            }
        }));
    }
    for t in tasks {
        if let Err(e) = t.await {
            sim.fail(format!("[tune-task] {label}: task failed: {e}"));
        }
    }
    for t in side {
        t.abort();
    }
    // Let background readahead fetches finish.
    tokio::time::sleep(Duration::from_secs(30)).await;
    // Leak checks (quiescence).
    if env.limiter.in_flight() != 0 {
        sim.fail(format!(
            "[tune-leak] {label}: {} requests in flight at quiescence",
            env.limiter.in_flight()
        ));
    }
    if env.budget.in_use() != 0 {
        sim.fail(format!(
            "[tune-leak] {label}: {} budget bytes in use at quiescence",
            env.budget.in_use()
        ));
    }
    for (_, h) in &env.handles {
        let _ = h.close().await;
    }
    for (id, rec) in env.ctx.registry.live() {
        if rec.kind == crate::handles::HandleKind::Read {
            sim.fail(format!(
                "[tune-leak] {label}: read handle {id} ({:?}) left open",
                rec.path
            ));
        }
    }
    let dur_us = u64::try_from(sw.dur.as_micros()).unwrap_or(u64::MAX);
    Out { env, dur_us }
}

struct World {
    sim: Sim,
    sw: Arc<Swarm>,
    strict: bool,
    findings: Mutex<BTreeMap<String, u64>>,
}

impl World {
    fn violation(&self, tag: &str, msg: String) {
        let known = known_tag(&self.sw, tag);
        self.sim
            .trace()
            .record_str(Tag::Note, &format!("violation [{tag}] {msg}"));
        if let Some(k) = known {
            sometimes(&self.sim, &format!("finding:{k}"));
            *self
                .findings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(k.to_owned())
                .or_default() += 1;
            if self.strict {
                self.sim.fail(format!("[{tag}] {msg}"));
            }
        } else {
            self.sim.fail(format!("[{tag}] {msg}"));
        }
    }
}

async fn run(sim: Sim, strict: bool) {
    cover::declare(&sim, COUNTERS);
    let rc = sim.cfg();
    let sw = Arc::new(Swarm::draw(
        &sim.streams().swarm,
        sim.seed(),
        rc.max_clients,
        rc.max_ops,
    ));
    sim.trace()
        .record_fmt(Tag::Note, format_args!("swarm {sw:?}"));
    let w = World {
        sim: sim.clone(),
        sw: sw.clone(),
        strict,
        findings: Mutex::new(BTreeMap::new()),
    };
    match sw.scenario {
        Scenario::KillSwitch => kill_switch(&w, &sw).await,
        _ => tuned(&w, &sw).await,
    }
}

fn online_options(sw: &Swarm) -> AutotuneOptions {
    let mut pairs = vec![("autotune", Value::Bool(true))];
    if sw.seeded {
        pairs.push(("autotune_seed", Value::Int(sw.seed as i64 & i64::MAX)));
    }
    // A pin or a range goes through the real option parser.
    let range = sw.pin.map(|p| (p, p)).or(sw.bounds);
    if let Some((lo, hi)) = range {
        let mut m = BTreeMap::new();
        m.insert(
            Knob::EndpointConcurrency.name().to_owned(),
            Value::List(vec![Value::Int(lo as i64), Value::Int(hi as i64)]),
        );
        pairs.push(("autotune_bounds", Value::Map(m)));
    }
    parse_options(&pairs, &AutotuneEnv::default())
}

async fn tuned(w: &World, sw: &Arc<Swarm>) {
    let sim = &w.sim;
    let out = run_once(
        sim,
        sw,
        &Setup::Options(online_options(sw), AutotuneEnv::default()),
        "tuned",
    )
    .await;
    for v in out.env.m().violations.clone() {
        sim.fail(v);
    }
    let Some(tuner) = out.env.tuner.clone() else {
        sim.fail("[tune-off] an online run has no tuner");
        return;
    };
    let decisions = tuner.decisions();
    let snap = tuner.snapshot();
    // The decision log is a ring (LOG_CAPACITY): the oracles below read it once at
    // the end, so an evicted decision would silently go unchecked.
    if snap.counters.decisions > decisions.len() as u64 {
        sim.fail(format!(
            "[tune-log] {} decisions made, {} retained: the oracles did not see the first {}",
            snap.counters.decisions,
            decisions.len(),
            snap.counters.decisions - decisions.len() as u64
        ));
    }
    count_coverage(sim, &out, &decisions, &snap);
    check_bounds(w, sw, &decisions, &snap);
    check_throttle(w, &out, &decisions, &snap);
    check_slow_consumer(w, sw, &out, &decisions);
    check_rmax(w, &out, &snap);
    if sw.scenario == Scenario::Stationary {
        check_stability(w, &out, &decisions);
    }
    // The regret guard's promise (PLAN 4.9): never ruinously worse than the
    // defaults. The defaults run is the same seed's workload on a plain
    // limiter with the transport's configuration; no bounds or pin applies
    // to it, so a seed with an `autotune_bounds` range is not compared.
    // A run capped below the shortest drawn duration (a test's `max_ops`)
    // is mostly start-up: the steady window cannot be judged.
    if sw.bounds.is_none() && sw.pin.is_none() && sw.dur >= MIN_JUDGED {
        let defaults = run_once(
            sim,
            sw,
            &Setup::Direct(sw.aimd(NATIVE_SLOW_START)),
            "defaults",
        )
        .await;
        check_regret(w, &out, &defaults, &snap);
        // Random timeouts stall a client for ten seconds each, so the
        // units and requests of two runs differ by more than the 5% slack
        // on a short run: that scenario is compared by the counters only.
        if sw.scenario != Scenario::Timeouts1Pct {
            check_request_bound(w, &out, &defaults);
        }
    }
    if sw.check_convergence {
        check_convergence(w, sw, &out).await;
    }
    fold(sim, &out, &tuner, &decisions);
}

fn count_coverage(
    sim: &Sim,
    out: &Out,
    decisions: &[Decision],
    snap: &fsfast_engine::tune::core::TunerSnapshot,
) {
    for d in decisions {
        match d.reason {
            Reason::Throttle if d.knob == Knob::RequestRate && d.from != d.to => {
                sometimes(sim, "tune:throttle-cut");
            }
            Reason::ProbeUp if d.knob == Knob::EndpointConcurrency => {
                sometimes(sim, "tune:probe-up");
            }
            Reason::ProbeDown if d.knob == Knob::EndpointConcurrency => {
                sometimes(sim, "tune:probe-down");
            }
            Reason::ProbeRevert if d.knob == Knob::EndpointConcurrency => {
                sometimes(sim, "tune:probe-revert");
            }
            Reason::RegretRevert => sometimes(sim, "tune:regret-revert"),
            Reason::AppLimited => sometimes(sim, "tune:app-limited-epoch"),
            _ => {}
        }
    }
    if snap.counters.control_rounds > 0 {
        sometimes(sim, "tune:control-round");
    }
    // STARTUP ran (its doubling is in the log) and has ended.
    if snap.state != "startup" && decisions.iter().any(|d| d.reason == Reason::Startup) {
        sometimes(sim, "tune:startup-exit");
    }
    {
        let m = out.env.m();
        if m.attempts > 0 && m.app_limited * 2 >= m.attempts {
            sometimes(sim, "tune:app-limited-epoch");
        }
    }
}

/// `[tune-bounds]`.
fn check_bounds(
    w: &World,
    sw: &Swarm,
    decisions: &[Decision],
    snap: &fsfast_engine::tune::core::TunerSnapshot,
) {
    for d in decisions {
        let Some(k) = snap.knobs.get(&d.knob) else {
            continue;
        };
        if d.knob != Knob::RequestRate && (d.to < k.lo || d.to > k.hi) {
            w.violation(
                "tune-bounds",
                format!(
                    "decision {} {:?}: {} -> {} outside [{}, {}] ({:?})",
                    d.seq, d.knob, d.from, d.to, k.lo, k.hi, d.reason
                ),
            );
        }
    }
    if let Some(k) = snap.knobs.get(&Knob::EndpointConcurrency)
        && k.hi as usize > sw.limit_hi()
    {
        w.violation(
            "tune-bounds",
            format!(
                "limit bounds hi {} above the user's {}",
                k.hi,
                sw.limit_hi()
            ),
        );
    }
    if let Some((lo, hi)) = sw.bounds
        && let Some(k) = snap.knobs.get(&Knob::EndpointConcurrency)
        && (k.lo as usize != lo || k.hi as usize != hi)
    {
        w.violation(
            "tune-bounds",
            format!(
                "limit bounds [{}, {}] are not the option's [{lo}, {hi}]",
                k.lo, k.hi
            ),
        );
    }
    if let Some(p) = sw.pin
        && let Some(d) = decisions
            .iter()
            .find(|d| d.knob == Knob::EndpointConcurrency && d.from != d.to)
    {
        w.violation(
            "tune-bounds",
            format!(
                "limit pinned at {p} but decision {} moved {} -> {}",
                d.seq, d.from, d.to
            ),
        );
    }
}

/// `[tune-throttle-epoch]`.
fn check_throttle(
    w: &World,
    out: &Out,
    decisions: &[Decision],
    snap: &fsfast_engine::tune::core::TunerSnapshot,
) {
    let (th, to) = {
        let m = out.env.m();
        (m.model_throttles, m.model_timeouts)
    };
    if snap.counters.throttles != th + to {
        w.violation(
            "tune-throttle-epoch",
            format!(
                "the model issued {th} throttles and {to} timeouts, the tuner counted {}",
                snap.counters.throttles
            ),
        );
    }
    // A lone timeout is not a throttle (the governor needs two within fifty
    // requests), so only explicit refusals must have cut.
    if th > 0 && snap.governor.cuts == 0 {
        w.violation(
            "tune-throttle-epoch",
            format!("{th} refusals reached the tuner but the governor never cut"),
        );
    }
    let cuts: Vec<&Decision> = decisions
        .iter()
        .filter(|d| d.knob == Knob::RequestRate && d.reason == Reason::Throttle && d.from != d.to)
        .collect();
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        // The governor's epoch is `max(2 x min RTT, 100 ms)` with the
        // lifetime minimum TTFB, which is at least the model's RTT.
        let epoch = time_epoch_len(Some(Micros(
            u64::try_from(out.env.sw.params.rtt.as_micros()).unwrap_or(0),
        )));
        if b.at.saturating_sub(a.at) < epoch {
            w.violation(
                "tune-throttle-epoch",
                format!(
                    "rate cuts {} and {} are {} us apart, inside one time epoch of {} us",
                    a.seq,
                    b.seq,
                    b.at.saturating_sub(a.at).0,
                    epoch.0
                ),
            );
            break;
        }
    }
}

/// `[tune-slow-consumer]`.
fn check_slow_consumer(w: &World, sw: &Swarm, out: &Out, decisions: &[Decision]) {
    if sw.scenario != Scenario::SlowConsumer {
        return;
    }
    let first = out.env.m().first_throttle;
    let lowers = |d: &&Decision| {
        matches!(
            d.knob,
            Knob::EndpointConcurrency | Knob::ReadaheadMax | Knob::RequestRate
        ) && d.to < d.from
            // A control round swaps the limit by design, and a reverted
            // probe restores the limit it had.
            && !matches!(
                d.reason,
                Reason::ProbeRtt | Reason::Control | Reason::ProbeRevert
            )
    };
    for d in decisions.iter().filter(lowers) {
        if first.is_none_or(|t| t > d.at.0) {
            w.violation(
                "tune-slow-consumer",
                format!(
                    "decision {} lowered {:?} {} -> {} ({:?}) without a throttle from the model",
                    d.seq, d.knob, d.from, d.to, d.reason
                ),
            );
            break;
        }
    }
    let mut last: Option<f64> = None;
    // BtlBw is a windowed maximum over backlogged epochs; it falls only
    // when the window moves on, which says nothing about app-limited ones.
    // Check it where (nearly) all traffic is app-limited.
    let (att, al) = {
        let m = out.env.m();
        (m.attempts, m.app_limited)
    };
    let mostly_app_limited = al * 100 >= att * 99;
    for d in decisions.iter().filter(|_| mostly_app_limited) {
        if let Some(b) = d.est.btlbw {
            if let Some(l) = last
                && b < l * (1.0 - 1e-9)
                && first.is_none()
            {
                w.violation(
                    "tune-slow-consumer",
                    format!(
                        "BtlBw fell from {l:.0} to {b:.0} at decision {} with app-limited traffic",
                        d.seq
                    ),
                );
                break;
            }
            last = Some(b);
        }
    }
}

/// `[tune-rmax]`.
fn check_rmax(w: &World, out: &Out, snap: &fsfast_engine::tune::core::TunerSnapshot) {
    let c = &snap.counters;
    let attempts = out.env.m().attempts;
    if c.requests != attempts {
        w.violation(
            "tune-rmax",
            format!(
                "the tuner counted {} requests, the world issued {attempts}",
                c.requests
            ),
        );
    }
    let bound = fsfast_engine::tune::objective::Objective::default().request_bound();
    if c.requests > bound.r_max(c.default_plan_requests) {
        w.violation(
            "tune-rmax",
            format!(
                "{} requests exceed R_max {} of a default plan of {}",
                c.requests,
                bound.r_max(c.default_plan_requests),
                c.default_plan_requests
            ),
        );
    }
    if c.probe_requests * 50 > c.requests {
        w.violation(
            "tune-rmax",
            format!(
                "{} probe requests of {} are above 2%",
                c.probe_requests, c.requests
            ),
        );
    }
}

/// `[tune-regret]`: the steady cost is within 10% of the defaults', or the
/// guard has given the defaults back.
fn check_regret(
    w: &World,
    tuned: &Out,
    defaults: &Out,
    snap: &fsfast_engine::tune::core::TunerSnapshot,
) {
    if matches!(snap.state, "reverted" | "fallback") {
        return;
    }
    if let Some((t, d)) = tuned.worse_than(defaults, 0.6, 1.1) {
        w.violation(
            if snap.state == "startup" {
                "tune-regret-startup"
            } else {
                "tune-regret"
            },
            format!(
                "ended {:?}, not reverted: steady cost {t:.3e} s/unit vs the defaults' {d:.3e} ({:.2}x)",
                snap.state,
                t / d
            ),
        );
    }
}

/// `[tune-rmax]`, independent of the tuner's own counters: requests per
/// useful unit of the whole run are at most `R_max` (the defaults' plus the
/// slack) of the defaults run on the same workload.
fn check_request_bound(w: &World, tuned: &Out, defaults: &Out) {
    let rate = |o: &Out| {
        let m = o.env.m();
        let units: u64 = m.completions.iter().map(|(_, u)| *u).sum();
        // The endpoint's random timeouts are its own (and each is retried
        // whatever the tuner does): only the requests the knobs cause count.
        (units > 0).then(|| m.attempts.saturating_sub(m.model_timeouts) as f64 / units as f64)
    };
    let (Some(t), Some(d)) = (rate(tuned), rate(defaults)) else {
        return;
    };
    let bound = fsfast_engine::tune::objective::Objective::default().request_bound();
    // `r_max` is integral; scale the per-unit rates to counts per 1e12 units.
    let scale = 1e12;
    if t * scale > bound.r_max((d * scale) as u64) as f64 {
        w.violation(
            "tune-rmax",
            format!("{t:.3e} requests per useful unit against the defaults' {d:.3e} exceed R_max"),
        );
    }
}

/// Probe moves (starts, reverts) the steady window of a stationary endpoint
/// may hold: the waits double up to 600 epochs, accepted probes reset them.
const MAX_STEADY_PROBE_MOVES: u32 = 24;

/// `[tune-stability]`.
fn check_stability(w: &World, out: &Out, decisions: &[Decision]) {
    let from = (out.dur_us as f64 * 0.6) as u64;
    let limit = 1.05f64.ln();
    let mut probe_moves = 0u32;
    for d in decisions.iter().filter(|d| d.at.0 >= from) {
        // The floor re-measurement halves and restores the limit by design,
        // and a regret control round switches to the defaults and back.
        if matches!(
            d.reason,
            Reason::ProbeRtt | Reason::ProbeRttEnd | Reason::Control | Reason::ControlFail
        ) {
            continue;
        }
        // The hill climb's probes move the limit by design; what must hold
        // is that they back off on a stationary endpoint (checked below).
        if matches!(
            d.reason,
            Reason::ProbeUp | Reason::ProbeDown | Reason::ProbeRevert
        ) && d.knob == Knob::EndpointConcurrency
        {
            probe_moves += 1;
            continue;
        }
        if matches!(d.reason, Reason::Freeze | Reason::Fallback) {
            w.violation(
                "tune-stability",
                format!(
                    "{:?} in the steady window of a stationary endpoint (decision {})",
                    d.reason, d.seq
                ),
            );
            break;
        }
        if d.from > 0 && d.to > 0 && ((d.to as f64) / (d.from as f64)).ln().abs() > limit {
            w.violation(
                if d.reason == Reason::Startup {
                    "tune-stability-startup"
                } else {
                    "tune-stability"
                },
                format!(
                    "decision {} moved {:?} {} -> {} ({:?}) in the steady window of a stationary endpoint",
                    d.seq, d.knob, d.from, d.to, d.reason
                ),
            );
            break;
        }
    }
    // On a stationary endpoint the waits between probes double after each
    // rejected one: a long steady window holds only a few probe moves.
    if probe_moves > MAX_STEADY_PROBE_MOVES {
        w.violation(
            "tune-stability",
            format!(
                "{probe_moves} limit probe moves in the steady window of a stationary endpoint"
            ),
        );
    }
}

/// `[tune-convergence]`.
async fn check_convergence(w: &World, sw: &Arc<Swarm>, tuned: &Out) {
    sometimes(&w.sim, "tune:convergence-checked");
    let max = sw.ceiling.unwrap_or(DEFAULT_MAX);
    let mut limits: Vec<usize> = [4usize, 8, 16, 32, 64, max]
        .into_iter()
        .filter(|l| *l <= max)
        .collect();
    limits.sort_unstable();
    limits.dedup();
    let mut best: Option<(usize, f64, Out)> = None;
    for l in limits {
        let cfg = AimdConfig {
            min_limit: l,
            initial_limit: l,
            max_limit: l,
            ..sw.aimd(0)
        };
        let o = run_once(&w.sim, sw, &Setup::Direct(cfg), &format!("static-{l}")).await;
        if let Some(c) = o.cost(0.6)
            && best.as_ref().is_none_or(|(_, b, _)| c < *b)
        {
            best = Some((l, c, o));
        }
    }
    let Some((l, b, best_out)) = best else {
        return;
    };
    if let Some((t, _)) = tuned.worse_than(&best_out, 0.6, 1.0 / 0.9) {
        w.violation(
            "tune-convergence",
            format!(
                "steady cost {t:.3e} s/unit is {:.1}% above the best static limit {l} ({b:.3e})",
                (t / b - 1.0) * 100.0
            ),
        );
    }
}

/// The kill-switch and unset variants: no tuner; the limit trajectory is a
/// plain limiter's.
async fn kill_switch(w: &World, sw: &Arc<Swarm>) {
    let sim = &w.sim;
    sometimes(sim, "tune:off-run");
    match sw.kill {
        Kill::Option => sometimes(sim, "tune:kill-explicit"),
        Kill::Env => sometimes(sim, "tune:kill-env"),
        Kill::Unset => {}
    }
    // Three ways to switch it off: the option, the environment variable
    // (carried by the tuning context, never the process environment) over
    // an `autotune=True` option, and not asking at all.
    let (opts, env) = match sw.kill {
        Kill::Option => (
            parse_options(&[("autotune", Value::Bool(false))], &AutotuneEnv::default()),
            AutotuneEnv::default(),
        ),
        Kill::Env => (
            parse_options(&[("autotune", Value::Bool(true))], &AutotuneEnv::default()),
            AutotuneEnv {
                autotune: Some("0".to_owned()),
                objective: None,
            },
        ),
        Kill::Unset => (
            parse_options(&[], &AutotuneEnv::default()),
            AutotuneEnv::default(),
        ),
    };
    let mut resolved = opts.clone();
    resolved
        .apply_env(&env)
        .unwrap_or_else(|e| panic!("autotune environment: {e}"));
    let slow = resolved.slow_start_threshold(NATIVE_SLOW_START);
    let expect_slow = if sw.kill != Kill::Unset {
        0
    } else {
        NATIVE_SLOW_START
    };
    if slow != expect_slow {
        w.violation(
            "tune-off",
            format!("slow start threshold {slow}, expected {expect_slow}"),
        );
    }
    let out = run_once(sim, sw, &Setup::Options(opts, env), "off").await;
    for v in out.env.m().violations.clone() {
        sim.fail(v);
    }
    if out.env.tuner.is_some() {
        w.violation("tune-off", "a tuner exists with autotune off".into());
    }
    if let Some(reg) = &out.env.registry {
        let s = reg.snapshot();
        if s.hosts
            .iter()
            .any(|h| h.tuner.is_some() || !h.decisions.is_empty())
        {
            w.violation(
                "tune-off",
                "the registry shows a tuner with autotune off".into(),
            );
        }
    }
    if out.env.limiter.config().slow_start_threshold != expect_slow {
        w.violation(
            "tune-off",
            "the limiter's slow start threshold is not the expected one".into(),
        );
    }
    if sw.kill != Kill::Unset && out.env.m().slow_start_seen {
        w.violation(
            "tune-off",
            "the limiter was in slow start under the kill switch".into(),
        );
    }
    let reference = run_once(sim, sw, &Setup::Direct(sw.aimd(expect_slow)), "reference").await;
    let a = out.env.m().limits.clone();
    let b = reference.env.m().limits.clone();
    if a != b {
        let at = a
            .iter()
            .zip(&b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        w.violation(
            "tune-off",
            format!(
                "the limit trajectory differs from a plain limiter's at request {at} ({} vs {} requests)",
                a.len(),
                b.len()
            ),
        );
    }
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "off: requests {} limits hash {:#x}",
            a.len(),
            a.iter()
                .fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ u64::from(*v))
                    .wrapping_mul(0x100_0000_01b3))
        ),
    );
}

/// Fold the tuner's decisions, state and the registry into the trace hash
/// (ADR-0004 D13).
fn fold(sim: &Sim, out: &Out, tuner: &HostTuner, decisions: &[Decision]) {
    let (att, ok, units) = {
        let m = out.env.m();
        (
            m.attempts,
            m.ok,
            m.completions.iter().map(|c| c.1).sum::<u64>(),
        )
    };
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "tuned: attempts {att} ok {ok} units {units} tuner hash {:#x} decisions {}",
            tuner.trace_hash(),
            decisions.len()
        ),
    );
    let snap = tuner.snapshot();
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "final state {} counters {:?} governor {:?} knobs {:?}",
            snap.state, snap.counters, snap.governor, snap.knobs
        ),
    );
    for d in decisions {
        sim.trace()
            .record_fmt(Tag::Note, format_args!("decision {d:?}"));
    }
    if let Some(reg) = &out.env.registry {
        sim.trace()
            .record_fmt(Tag::Note, format_args!("registry {:?}", reg.snapshot()));
    }
}

impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Env")
            .field("seed", &self.sw.seed)
            .finish_non_exhaustive()
    }
}
