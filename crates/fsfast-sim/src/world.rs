//! A world: one seed, one fresh OS thread, one seeded paused
//! `current_thread` tokio runtime holding everything (docs/DST_PLAN.md
//! section 4.1).
//!
//! [`run_world`] spawns the thread, installs the interposer context and the
//! five fsfast-core seam hooks on it before anything else runs, builds the
//! runtime (`start_paused`, and under `--cfg tokio_unstable` a fixed
//! `rng_seed` and task hooks), runs the world body with a virtual-time
//! liveness bound, waits for quiescence (every spawned task finished),
//! shuts the runtime down and folds the end-of-run counters into the trace
//! hash. A wall-clock watchdog catches what virtual time cannot see (a
//! livelock, or a thread blocked on a real lock).

use std::collections::BTreeMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fsfast_core::clock::VirtualWallClock;
use fsfast_core::entropy::SeededEntropy;
use fsfast_core::localio::{LocalOp, MemLocalIo};
use fsfast_core::sim::Hooks;
use futures::FutureExt;

use crate::interpose;
use crate::rng::{Streams, derive};
use crate::sched::{OpContext, OpFuture, PerturbConfig, SimBlocking, SimSpawnHook};
use crate::trace::{Tag, Trace};

/// A boxed world body.
///
/// Not `Send`: the body runs on the world's own thread (`block_on`), and
/// some futures under test (the testkit suite) are not provably `Send`.
pub type Body = Pin<Box<dyn Future<Output = ()> + 'static>>;

/// A named world.
#[derive(Clone, Copy)]
pub struct WorldSpec {
    /// Name used by `dst run --world`.
    pub name: &'static str,
    /// One line for `dst list`.
    pub about: &'static str,
    /// The world body; runs inside the world's runtime.
    pub body: fn(Sim) -> Body,
}

impl std::fmt::Debug for WorldSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorldSpec")
            .field("name", &self.name)
            .finish()
    }
}

/// Knobs of one run. Everything that changes behaviour is derived from the
/// seed; these only restrict or observe (and are printed in replay lines).
#[derive(Debug, Clone)]
pub struct RunConfig {
    /// The world seed.
    pub seed: u64,
    /// Keep a text line per trace event.
    pub keep_text: bool,
    /// Print trace events to stderr as they happen.
    pub echo: bool,
    /// Serve `clock_gettime` from the world clocks (interposer only).
    pub interpose_clock: bool,
    /// Serve `getrandom`/`getentropy` from the world stream (interposer
    /// only).
    pub interpose_random: bool,
    /// Virtual-time bound for the world body (liveness).
    pub virtual_limit: Duration,
    /// Virtual-time bound for quiescence after the body.
    pub quiesce_limit: Duration,
    /// Real-time bound for the whole run (watchdog).
    pub wall_timeout: Duration,
    /// Shrinking: cap on operations per client.
    pub max_ops: Option<usize>,
    /// Shrinking: cap on the number of clients.
    pub max_clients: Option<usize>,
    /// Shrinking / swarm override: no injected faults.
    pub no_faults: bool,
    /// Shrinking / swarm override: no poll perturbation.
    pub no_perturb: bool,
    /// Shrinking / swarm override: no cancellation.
    pub no_cancel: bool,
}

impl RunConfig {
    /// Defaults for `seed`.
    pub fn new(seed: u64) -> Self {
        RunConfig {
            seed,
            keep_text: false,
            echo: false,
            interpose_clock: true,
            interpose_random: true,
            virtual_limit: Duration::from_secs(24 * 3600),
            quiesce_limit: Duration::from_secs(600),
            wall_timeout: Duration::from_secs(120),
            max_ops: None,
            max_clients: None,
            no_faults: false,
            no_perturb: false,
            no_cancel: false,
        }
    }

    /// The flags that reproduce this configuration on a `dst` command line.
    pub fn replay_flags(&self) -> String {
        let mut s = String::new();
        if let Some(n) = self.max_ops {
            s.push_str(&format!(" --max-ops {n}"));
        }
        if let Some(n) = self.max_clients {
            s.push_str(&format!(" --clients {n}"));
        }
        if self.no_faults {
            s.push_str(" --no-faults");
        }
        if self.no_perturb {
            s.push_str(" --no-perturb");
        }
        if self.no_cancel {
            s.push_str(" --no-cancel");
        }
        if !self.interpose_clock {
            s.push_str(" --no-interpose-clock");
        }
        if !self.interpose_random {
            s.push_str(" --no-interpose-random");
        }
        s
    }
}

/// Counters reported per run (not part of the hash unless a world records
/// them).
#[derive(Debug, Default, Clone)]
pub struct Stats {
    /// Tasks spawned through the spawn seam.
    pub tasks_spawned: u64,
    /// Blocking jobs run by the simulator.
    pub blocking_jobs: u64,
    /// Client operations started.
    pub ops: u64,
    /// Client operations cancelled.
    pub cancelled: u64,
    /// Faults injected.
    pub faults: u64,
    /// Per operation kind: (maximum polls that reached the operation,
    /// poll indices at which it was cancelled). The cancellation-point
    /// report of docs/DST_PLAN.md section 4.1.
    pub per_kind: BTreeMap<String, (u64, Vec<u64>)>,
    /// `true` when the interposer served this world's clock reads.
    pub interposed: bool,
    /// `sometimes!` counters: how often each named state or fault class
    /// was reached in this run (docs/DST_PLAN.md section 4.8, coverage
    /// feedback; [`crate::cover`]).
    pub sometimes: BTreeMap<String, u64>,
    /// Per operation kind: the await points (probe labels) at which an
    /// operation of that kind was cancelled ([`crate::cover`]).
    pub cancel_points: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Virtual time of the stalls (fault class `hang`) injected so far,
    /// summed whether or not they overlapped ([`Sim::grant_stall`]).
    pub stall_injected: Duration,
}

/// State shared by a world's hooks and its body.
#[derive(Debug)]
pub struct Shared {
    /// The seed.
    pub seed: u64,
    /// The run configuration.
    pub cfg: RunConfig,
    /// The named random streams.
    pub streams: Streams,
    /// The trace recorder.
    pub trace: Trace,
    /// The world's in-memory local disk (the `localio` hook).
    pub localio: MemLocalIo,
    perturb: Mutex<PerturbConfig>,
    stats: Mutex<Stats>,
    failures: Mutex<Vec<String>>,
    start: OnceLock<tokio::time::Instant>,
    next_id: Mutex<u64>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// The current perturbation settings.
    pub fn perturb(&self) -> PerturbConfig {
        *lock(&self.perturb)
    }

    pub(crate) fn stats_mut(&self) -> MutexGuard<'_, Stats> {
        lock(&self.stats)
    }

    /// Virtual time since the world started.
    pub fn elapsed(&self) -> Duration {
        self.start.get().map(|s| s.elapsed()).unwrap_or_default()
    }

    /// Publish the virtual time to the interposer (monotonic and wall
    /// clocks of code that bypasses tokio's clock).
    pub(crate) fn tick(&self) {
        interpose::set_virtual_nanos(self.elapsed().as_nanos() as u64);
    }
}

/// A world's handle on the simulation, given to the world body.
#[derive(Debug, Clone)]
pub struct Sim {
    shared: Arc<Shared>,
}

impl Sim {
    /// The seed.
    pub fn seed(&self) -> u64 {
        self.shared.seed
    }

    /// The run configuration.
    pub fn cfg(&self) -> &RunConfig {
        &self.shared.cfg
    }

    /// The random streams.
    pub fn streams(&self) -> &Streams {
        &self.shared.streams
    }

    /// The trace recorder.
    pub fn trace(&self) -> &Trace {
        &self.shared.trace
    }

    /// The world's local disk.
    pub fn localio(&self) -> &MemLocalIo {
        &self.shared.localio
    }

    /// Ask to inject a stall of `d` (fault class `hang`: a primitive that
    /// does not answer for `d`). Granted while the stall time injected so
    /// far, plus `d`, stays within the run's stall budget, which equals
    /// [`RunConfig::virtual_limit`].
    ///
    /// The liveness bound of the world body is `virtual_limit` plus the
    /// stall time granted (G-5): injected stalls are time the world spends
    /// waiting by design, so a world that keeps making progress through
    /// many of them is not a hang. The sum over-approximates the delay
    /// (overlapping stalls are counted in full) and the budget bounds it,
    /// so the bound never exceeds twice `virtual_limit`: a real hang (a
    /// wait nothing will ever wake, or a loop that only makes progress
    /// through stalls) still fails liveness.
    pub fn grant_stall(&self, d: Duration) -> bool {
        let mut st = self.stats_mut();
        if st.stall_injected + d > self.shared.cfg.virtual_limit {
            return false;
        }
        st.stall_injected += d;
        true
    }

    /// Replace the perturbation settings.
    pub fn set_perturb(&self, p: PerturbConfig) {
        let p = if self.shared.cfg.no_perturb {
            PerturbConfig {
                delay_prob: 0.0,
                ..p
            }
        } else {
            p
        };
        *lock(&self.shared.perturb) = p;
    }

    /// Report an oracle failure (the run continues; all failures are
    /// reported together).
    pub fn fail(&self, msg: impl Into<String>) {
        let msg = msg.into();
        self.shared
            .trace
            .record_str(Tag::Note, &format!("FAIL {msg}"));
        lock(&self.shared.failures).push(msg);
    }

    /// Failures reported so far.
    pub fn failures(&self) -> Vec<String> {
        lock(&self.shared.failures).clone()
    }

    /// A world-unique id (handles, operations), deterministic per seed.
    pub fn next_id(&self) -> u64 {
        let mut g = lock(&self.shared.next_id);
        *g += 1;
        *g
    }

    /// Virtual time since the world started.
    pub fn elapsed(&self) -> Duration {
        self.shared.elapsed()
    }

    /// Publish the current virtual time to the interposer now (it is
    /// otherwise published before every gated poll).
    pub fn tick(&self) {
        self.shared.tick();
    }

    /// Update the run statistics.
    pub fn stats_mut(&self) -> MutexGuard<'_, Stats> {
        self.shared.stats_mut()
    }

    /// Wrap a client operation: perturbed polls, optional cancellation
    /// at poll `cancel_at + 1` (0: before the first poll), and an [`OpContext`] for fault
    /// attribution while it is polled.
    pub fn op<'a, T>(
        &self,
        ctx: OpContext,
        cancel_at: Option<u64>,
        fut: impl Future<Output = T> + Send + 'a,
    ) -> OpFuture<'a, T> {
        let cancel_at = if self.shared.cfg.no_cancel {
            None
        } else {
            cancel_at
        };
        OpFuture::new(self.shared.clone(), ctx, cancel_at, fut)
    }

    /// Whether wall-clock readings that bypass the clock seam (for example
    /// memory's `modified`) are deterministic in this run: only when the
    /// interposer is linked and serves the clock.
    pub fn raw_clock_deterministic(&self) -> bool {
        interpose::available() && self.shared.cfg.interpose_clock
    }

    /// Whether `getrandom` reads that bypass the entropy seam (std's
    /// `RandomState`, dependencies) are deterministic in this run.
    pub fn raw_random_deterministic(&self) -> bool {
        interpose::available() && self.shared.cfg.interpose_random
    }
}

/// The result of one run.
#[derive(Debug, Clone)]
pub struct RunReport {
    /// World name.
    pub world: &'static str,
    /// Seed.
    pub seed: u64,
    /// The trace hash.
    pub hash: u64,
    /// Number of trace events.
    pub events: usize,
    /// Running hash after each event.
    pub digests: Vec<u64>,
    /// Text per event (when kept).
    pub text: Vec<String>,
    /// Oracle failures, liveness failures, panics, watchdog.
    pub failures: Vec<String>,
    /// Virtual time the run took.
    pub virtual_elapsed: Duration,
    /// Counters.
    pub stats: Stats,
    /// The configuration it ran with.
    pub cfg: RunConfig,
}

impl RunReport {
    /// Whether every check passed.
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }

    /// The command line that replays this run with full logs.
    pub fn replay_line(&self) -> String {
        format!(
            "cargo run -p fsfast-sim --bin dst -- replay --world {} --seed {:#x}{} --trace",
            self.world,
            self.seed,
            self.cfg.replay_flags()
        )
    }
}

/// Run `spec` with `cfg` on a fresh OS thread and wait for it (at most
/// `cfg.wall_timeout` of real time).
pub fn run_world(spec: &WorldSpec, cfg: RunConfig) -> RunReport {
    let spec = *spec;
    let (tx, rx) = std::sync::mpsc::channel();
    let thread_cfg = cfg.clone();
    // Fresh thread per world: dependencies' per-thread state (std's
    // RandomState keys, fastrand, tokio's context) starts from nothing.
    // dst-allow(thread-spawn): the simulator owns its threads.
    #[allow(clippy::disallowed_methods)]
    let spawned = std::thread::Builder::new()
        .name(format!("dst-{}-{:x}", spec.name, cfg.seed))
        .stack_size(16 << 20)
        .spawn(move || {
            let report = run_on_this_thread(&spec, thread_cfg);
            let _ = tx.send(report);
        });
    let failure = |msg: String| RunReport {
        world: spec.name,
        seed: cfg.seed,
        hash: 0,
        events: 0,
        digests: Vec::new(),
        text: Vec::new(),
        failures: vec![msg],
        virtual_elapsed: Duration::ZERO,
        stats: Stats::default(),
        cfg: cfg.clone(),
    };
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => return failure(format!("could not spawn the world thread: {e}")),
    };
    match rx.recv_timeout(cfg.wall_timeout) {
        Ok(r) => {
            let _ = handle.join();
            r
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => failure(format!(
            "watchdog: the world did not finish within {:?} of real time \
             (livelock, or a thread blocked outside virtual time); thread left running",
            cfg.wall_timeout
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let msg = match handle.join() {
                Err(p) => panic_message(&*p),
                Ok(()) => "no report".to_owned(),
            };
            failure(format!("the world thread died: {msg}"))
        }
    }
}

/// Text of a panic payload.
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn build_runtime(seed: u64, trace: &Trace) -> std::io::Result<tokio::runtime::Runtime> {
    let mut b = tokio::runtime::Builder::new_current_thread();
    b.enable_time().start_paused(true);
    #[cfg(tokio_unstable)]
    {
        // Seeds the branch choice of unbiased `select!` (tokio's default seed
        // generator uses a process-global counter).
        b.rng_seed(tokio::runtime::RngSeed::from_bytes(
            &derive(seed, "tokio").to_le_bytes(),
        ));
        // Every task, including those spawned inside dependencies with a
        // bare `tokio::spawn`, numbered by a per-world ordinal (tokio's task
        // ids come from a process-global counter).
        let ordinals = Arc::new(Mutex::new((
            1u64,
            std::collections::HashMap::<tokio::task::Id, u64>::new(),
        )));
        let (t1, o1) = (trace.clone(), ordinals.clone());
        b.on_task_spawn(move |meta| {
            let mut g = lock(&o1);
            let n = g.0;
            g.0 += 1;
            g.1.insert(meta.id(), n);
            let loc = meta.spawned_at();
            t1.record(Tag::RtTask, &[0, n, u64::from(loc.line())], || {
                format!("rt task {n} spawned at {}:{}", loc.file(), loc.line())
            });
        });
        let t2 = trace.clone();
        b.on_before_task_poll(move |meta| {
            let n = lock(&ordinals).1.get(&meta.id()).copied().unwrap_or(0);
            t2.record(Tag::RtTask, &[1, n], || format!("rt task {n} polled"));
        });
    }
    #[cfg(not(tokio_unstable))]
    let _ = (seed, trace);
    b.build()
}

fn run_on_this_thread(spec: &WorldSpec, cfg: RunConfig) -> RunReport {
    let seed = cfg.seed;
    // The interposer context first, before any other code on this thread
    // reads a clock or random bytes.
    interpose::enter(
        derive(seed, "dep-entropy"),
        cfg.interpose_clock,
        cfg.interpose_random,
    );
    let trace = Trace::new(cfg.keep_text, cfg.echo);
    let rt = match build_runtime(seed, &trace) {
        Ok(rt) => rt,
        Err(e) => {
            interpose::leave();
            return RunReport {
                world: spec.name,
                seed,
                hash: 0,
                events: 0,
                digests: Vec::new(),
                text: Vec::new(),
                failures: vec![format!("could not build the runtime: {e}")],
                virtual_elapsed: Duration::ZERO,
                stats: Stats::default(),
                cfg,
            };
        }
    };
    let enter = rt.enter();
    let entropy = Arc::new(SeededEntropy::new(derive(seed, "entropy")));
    let localio = MemLocalIo::new();
    let shared = Arc::new(Shared {
        seed,
        cfg: cfg.clone(),
        streams: Streams::new(seed),
        trace: trace.clone(),
        localio: localio.clone(),
        perturb: Mutex::new(PerturbConfig::default()),
        stats: Mutex::new(Stats::default()),
        failures: Mutex::new(Vec::new()),
        start: OnceLock::new(),
        next_id: Mutex::new(0),
    });
    let _ = shared.start.set(tokio::time::Instant::now());
    // Every local-disk operation goes into the trace.
    let disk_trace = trace.clone();
    localio.set_fault(Some(move |op: &LocalOp<'_>| {
        let s = format!(
            "{:?} {}{}",
            op.kind,
            op.path.display(),
            op.to
                .map(|t| format!(" -> {}", t.display()))
                .unwrap_or_default()
        );
        disk_trace.record_str(Tag::Disk, &s);
        None
    }));
    let wall = Arc::new(VirtualWallClock::new(
        UNIX_EPOCH + Duration::from_secs(interpose::WALL_EPOCH_SECS),
    ));
    let hooks = Hooks {
        wall_clock: Some(wall),
        entropy: Some(entropy.clone()),
        spawn: Some(Arc::new(SimSpawnHook::new(shared.clone()))),
        blocking: Some(Arc::new(SimBlocking {
            shared: shared.clone(),
        })),
        localio: Some(Arc::new(localio.clone())),
    };
    let guard = hooks.install();
    trace.record(Tag::Start, &[seed], || {
        format!("world {} seed {seed:#x}", spec.name)
    });
    let sim = Sim {
        shared: shared.clone(),
    };

    // Is the interposer serving this thread? (Checked, not assumed.) The
    // probe runs whether clock interposition is on or off, so the counted
    // clock reads (hashed at the end) do not differ between the two modes
    // of the clock-override comparison.
    let probe = interpose::available() && {
        #[allow(clippy::disallowed_methods)] // checking the interposer itself
        let now = SystemTime::now();
        now.duration_since(UNIX_EPOCH)
            .is_ok_and(|d| d.as_secs() == interpose::WALL_EPOCH_SECS)
    };
    let interposed = cfg.interpose_clock && probe;
    if interpose::available() && cfg.interpose_clock && !interposed {
        sim.fail("the libc interposer is linked but did not serve SystemTime::now()");
    }
    shared.stats_mut().interposed = interposed;

    let body = (spec.body)(sim.clone());
    let run = async {
        // Liveness: `virtual_limit` plus the injected stall time (see
        // `Sim::grant_stall`). The deadline moves only while stalls are
        // still being granted, and the stall budget bounds it.
        let mut body = std::pin::pin!(AssertUnwindSafe(body).catch_unwind());
        let began = tokio::time::Instant::now();
        let outcome = loop {
            let stalled = shared.stats_mut().stall_injected;
            let deadline = began + cfg.virtual_limit + stalled;
            match tokio::time::timeout_at(deadline, &mut body).await {
                Ok(r) => break Ok(r),
                Err(_) if shared.stats_mut().stall_injected > stalled => {}
                Err(_) => break Err(stalled),
            }
        };
        match outcome {
            Err(stalled) => sim.fail(format!(
                "liveness: the world body did not finish within {:?} of virtual time \
                 ({:?} plus {stalled:?} of injected stalls; deadlock or unbounded wait)",
                cfg.virtual_limit + stalled,
                cfg.virtual_limit
            )),
            Ok(Err(p)) => sim.fail(format!("panic in the world body: {}", panic_message(&*p))),
            Ok(Ok(())) => {}
        }
        // Quiescence: every spawned task has finished (detached cleanup
        // included), within a bounded virtual time.
        let handle = tokio::runtime::Handle::current();
        let deadline = tokio::time::Instant::now() + cfg.quiesce_limit;
        loop {
            let alive = handle.metrics().num_alive_tasks();
            if alive == 0 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                sim.fail(format!(
                    "quiescence: {alive} task(s) still alive {:?} of virtual time after the \
                     world body finished",
                    cfg.quiesce_limit
                ));
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let q = shared.elapsed();
        trace.record(Tag::Quiesce, &[q.as_nanos() as u64], || {
            format!("quiescent at {q:?}")
        });
    };
    rt.block_on(run);
    let virtual_elapsed = shared.elapsed();
    drop(enter);
    // Shut the runtime down with the hooks still installed, so destructors
    // of remaining tasks still see the simulated seams.
    drop(rt);
    drop(guard);

    // End-of-run counters (section 4.7): draws per stream, the seam's
    // entropy draws, the interposer's random draws and clock reads.
    for (name, n) in shared.streams.draw_counts() {
        trace.record(
            Tag::End,
            &[crate::rng::fnv1a(0, name.as_bytes()), n],
            || format!("draws {name} {n}"),
        );
    }
    let e = entropy.draws();
    trace.record(Tag::End, &[1, e], || format!("entropy seam draws {e}"));
    let (r, c) = interpose::counters();
    trace.record(Tag::End, &[2, r, c], || {
        format!("interposer random draws {r}, clock reads {c}")
    });
    interpose::leave();

    let failures = sim.failures();
    let stats = shared.stats_mut().clone();
    RunReport {
        world: spec.name,
        seed,
        hash: trace.hash(),
        events: trace.len(),
        digests: trace.digests(),
        text: trace.text(),
        failures,
        virtual_elapsed,
        stats,
        cfg,
    }
}
