//! The fault-proxy tier of fsfast's simulation testing (DST_PLAN section 9;
//! `docs/dst/fault-proxy.md`).
//!
//! A seeded driver runs a randomized workload through the real, unmodified
//! fsfast backends against the real emulators that `scripts/test-services.sh`
//! starts (RustFS, fake-gcs-server, Azurite, Samba, OpenSSH, plus an
//! in-process HTTP origin), with a toxiproxy proxy in between whose toxics
//! (latency, bandwidth, slow close, stalls, resets, truncation, slicing)
//! change every few operations. Results are checked by the ambiguity-aware
//! [`oracle`]; every operation must complete or fail within a time bound;
//! after the faults stop, everything must work again and no server-side
//! resource (multipart upload, open file handle) may be left behind.
//!
//! The fault plan and the workload are reproducible from the seed; the
//! timing of faults against requests is not, so a failure is a statistical
//! reproducer ("fails about one run in N with seed S").
//!
//! Test-only: the integration test `tests/chaos.rs` is gated on
//! `FSFAST_TEST_TOXIPROXY` (`scripts/test-services.sh env proxy`).

pub mod backends;
pub mod oracle;
pub mod origin;
pub mod plan;
pub mod rng;
pub mod toxiproxy;
pub mod workload;

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use backends::{Kind, Target};
use oracle::{Model, Severity, Violation};
use plan::FaultPlan;
use rng::Rng;
use toxiproxy::Toxiproxy;

/// Settings of one run.
#[derive(Debug, Clone)]
pub struct Config {
    /// The seed: names the fault plan and the workload.
    pub seed: u64,
    /// Operations in the workload.
    pub ops: usize,
    /// Operations per fault phase.
    pub phase_len: usize,
    /// Toxic kinds that may be drawn.
    pub kinds: Vec<&'static str>,
    /// Base time bound of an operation; data-heavy operations under a
    /// bandwidth toxic get more.
    pub op_bound: Duration,
}

impl Config {
    /// Defaults for `seed`.
    pub fn new(seed: u64) -> Self {
        Config {
            seed,
            ops: 40,
            phase_len: 4,
            kinds: plan::ALL_KINDS.to_vec(),
            op_bound: Duration::from_secs(150),
        }
    }

    /// The time bound of `op` while `plan` is active at `index`.
    fn bound(&self, plan: &FaultPlan, index: usize, op: &workload::Op) -> Duration {
        let bytes = op.bytes();
        let extra = match plan.bandwidth_during(index) {
            // Every byte may be sent several times (retries).
            Some(kbps) => Duration::from_secs_f64(3.0 * bytes as f64 / (kbps as f64 * 1024.0)),
            None => Duration::ZERO,
        };
        self.op_bound + extra
    }
}

/// The result of one run.
#[derive(Debug)]
pub struct Report {
    /// Backend.
    pub kind: Kind,
    /// Seed.
    pub seed: u64,
    /// Everything that happened, for the case file.
    pub log: String,
    /// What the oracle and the final checks found.
    pub violations: Vec<Violation>,
    /// Operations that returned an error (expected under faults).
    pub failed_ops: usize,
    /// Wall time of the run.
    pub elapsed: Duration,
}

impl Report {
    /// Violations that fail the run.
    pub fn hard(&self) -> Vec<&Violation> {
        self.violations
            .iter()
            .filter(|v| v.severity == Severity::Hard)
            .collect()
    }
}

/// Run one seed against `kind`. `Ok(None)`: the backend's service settings
/// are not in the environment (skipped). `Err`: the test infrastructure
/// (proxy, setup) failed, not fsfast.
pub async fn run(kind: Kind, cfg: &Config, api: &Toxiproxy) -> Result<Option<Report>, String> {
    let Some(up) = backends::upstream(kind).await else {
        return Ok(None);
    };
    let started = Instant::now();
    let id = backends::run_id(cfg.seed);
    let proxy = api
        .create_proxy(&format!("chaos-{kind}-{id}"), &up.addr)
        .await
        .map_err(|e| e.to_string())?;
    let res = run_through(kind, cfg, api, &proxy.name, &proxy.listen, &id).await;
    let _ = api.delete_proxy(&proxy.name).await;
    drop(up);
    let mut report = res?;
    report.elapsed = started.elapsed();
    Ok(Some(report))
}

async fn run_through(
    kind: Kind,
    cfg: &Config,
    api: &Toxiproxy,
    proxy: &str,
    listen: &str,
    id: &str,
) -> Result<Report, String> {
    let target = Target::new(kind, listen, id).map_err(|e| format!("building {kind}: {e}"))?;
    let mut log = String::new();
    let mut rng = Rng::new(cfg.seed);
    let plan = FaultPlan::generate(&mut rng.fork(), cfg.ops, cfg.phase_len, &cfg.kinds);
    let ops = workload::generate(&mut rng.fork(), cfg.ops, &target.profile, cfg.seed);
    let _ = writeln!(
        log,
        "backend {kind}, seed {:#x}, {} ops, dir {}, proxy {proxy} on {listen}\nfault plan:\n{plan}",
        cfg.seed,
        cfg.ops,
        target.dir
    );
    let mut setup_err = None;
    for _ in 0..3 {
        match target.setup().await {
            Ok(()) => {
                setup_err = None;
                break;
            }
            Err(e) => setup_err = Some(e),
        }
    }
    if let Some(e) = setup_err {
        return Err(format!("setup of {kind} failed without faults: {e}"));
    }
    let mut model = Model::new(target.profile.in_place_writes);
    let mut failed_ops = 0;
    let mut active: Vec<String> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if i % plan.phase_len == 0 {
            for name in active.drain(..) {
                api.remove_toxic(proxy, &name)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            for t in plan.at(i) {
                api.add_toxic(proxy, t).await.map_err(|e| e.to_string())?;
                active.push(t.name.clone());
            }
        }
        model.op = i;
        let bound = cfg.bound(&plan, i, op);
        let (out, took, fatal) = workload::run_op(&target, op, bound).await;
        if out.is_err() {
            failed_ops += 1;
        }
        let _ = writeln!(
            log,
            "op {i:3} {:>7.0}ms  {op}  -> {}",
            took.as_secs_f64() * 1000.0,
            out.summary()
        );
        if let Some(msg) = fatal {
            model.violations.push(Violation {
                op: i,
                severity: Severity::Hard,
                message: format!("{op}: {msg}"),
            });
        }
        let before = model.violations.len();
        workload::check(&mut model, &target, op, &out);
        for v in &model.violations[before..] {
            let _ = writeln!(log, "        {v}");
        }
    }
    // Faults stop: everything must work again, and the state must be one
    // the oracle admits.
    api.clear_toxics(proxy).await.map_err(|e| e.to_string())?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = writeln!(log, "faults removed; final checks");
    final_checks(&mut model, &target, cfg, &mut log).await;
    match target.leaks().await {
        Ok(leaks) => {
            for l in leaks {
                let severity = if l.starts_with("unfinished multipart upload") {
                    // A retried CreateMultipartUpload orphans the first
                    // upload (F-mock-002); other causes look the same.
                    Severity::Known("orphaned-multipart-upload")
                } else {
                    Severity::Hard
                };
                model.violations.push(Violation {
                    op: usize::MAX,
                    severity,
                    message: format!("leak at quiescence: {l}"),
                });
            }
        }
        Err(why) => {
            let _ = writeln!(log, "leak check skipped: {why}");
        }
    }
    let t = Instant::now();
    let closed = tokio::time::timeout(cfg.op_bound, target.fs.close()).await;
    if closed.is_err() {
        model.violations.push(Violation {
            op: usize::MAX,
            severity: Severity::Hard,
            message: format!(
                "liveness: close() did not finish within {:.0} s",
                t.elapsed().as_secs_f64()
            ),
        });
    }
    target.cleanup().await;
    let _ = writeln!(log, "violations:");
    for v in &model.violations {
        let _ = writeln!(log, "  {v}");
    }
    Ok(Report {
        kind,
        seed: cfg.seed,
        log,
        violations: model.violations,
        failed_ops,
        elapsed: Duration::ZERO,
    })
}

/// With the faults gone: read every tracked file (each read must succeed
/// on the first attempt and match an admissible state), then compare the
/// listing.
async fn final_checks(model: &mut Model, target: &Target, cfg: &Config, log: &mut String) {
    model.op = usize::MAX;
    for path in model.paths() {
        let name = path.rsplit('/').next().unwrap_or(&path);
        let op = workload::Op::Read {
            name: static_name(name),
        };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (out, took, fatal) = workload::run_op(target, &op, cfg.op_bound).await;
            let _ = writeln!(
                log,
                "final {:>7.0}ms  {op}  -> {}",
                took.as_secs_f64() * 1000.0,
                out.summary()
            );
            let transient = match &out {
                workload::Outcome::Data(Err((k, _))) => *k != fsfast_core::ErrorKind::NotFound,
                _ => false,
            };
            if transient || fatal.is_some() {
                model.violations.push(Violation {
                    op: usize::MAX,
                    severity: Severity::Hard,
                    message: format!(
                        "{op} failed after the faults stopped (attempt {attempt}): {}",
                        out.summary()
                    ),
                });
                if attempt < 2 {
                    continue;
                }
            }
            let before = model.violations.len();
            workload::check(model, target, &op, &out);
            for v in &model.violations[before..] {
                let _ = writeln!(log, "        {v}");
            }
            break;
        }
    }
    if target.profile.ls {
        let (out, _, _) = workload::run_op(target, &workload::Op::Ls, cfg.op_bound).await;
        let _ = writeln!(log, "final ls -> {}", out.summary());
        if out.is_err() {
            model.violations.push(Violation {
                op: usize::MAX,
                severity: Severity::Hard,
                message: format!("ls failed after the faults stopped: {}", out.summary()),
            });
        }
        workload::check(model, target, &workload::Op::Ls, &out);
    }
}

/// The `&'static str` file name matching `name` (names are from a fixed
/// table).
fn static_name(name: &str) -> &'static str {
    workload::NAMES
        .iter()
        .find(|n| **n == name)
        .copied()
        .unwrap_or("a.bin")
}
