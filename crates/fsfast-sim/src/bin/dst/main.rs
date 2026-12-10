//! `dst`: the deterministic simulation runner (docs/dst/simulator.md).
//!
//! ```text
//! dst list
//! dst run      --world <name|all> (--seeds N | --time-budget 60s) [--seed-base S] [--jobs J]
//!              [--check-determinism] [limits...]
//! dst replay   --world <name> --seed S [--trace] [--hash-only] [limits...]
//! dst selfcheck [--world <name|all>] [--seeds N]
//! dst canaries
//! dst shrink   --world <name> --seed S
//! ```
//!
//! Limits: `--max-ops N`, `--clients N`, `--no-faults`, `--no-perturb`,
//! `--no-cancel`, `--no-interpose-clock`, `--no-interpose-random`.

// The process-wide entry point owns its threads and the real clock (for
// the time budget); the worlds never see either.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

#[cfg(target_os = "linux")]
mod interpose;

use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fsfast_sim::check::{self, Divergence};
use fsfast_sim::world::{RunConfig, RunReport, WorldSpec};
use fsfast_sim::{rng, run_world, worlds};

const USAGE: &str = "usage:
  dst list
  dst run --world <name|all> (--seeds N | --time-budget 60s) [--seed-base S] [--jobs J] [--check-determinism] [--coverage] [limits]
  dst replay --world <name> --seed S [--trace] [--hash-only] [limits]
  dst selfcheck [--world <name|all>] [--seeds N]
  dst canaries
  dst shrink --world <name> --seed S [limits]
limits: --max-ops N --clients N --no-faults --no-perturb --no-cancel --no-interpose-clock --no-interpose-random --wall-timeout 120s";

/// Parsed command line.
#[derive(Default)]
struct Args {
    world: Option<String>,
    seed: Option<u64>,
    seeds: Option<u64>,
    seed_base: Option<u64>,
    budget: Option<Duration>,
    jobs: usize,
    trace: bool,
    hash_only: bool,
    check_det: bool,
    max_ops: Option<usize>,
    clients: Option<usize>,
    no_faults: bool,
    no_perturb: bool,
    no_cancel: bool,
    no_clock: bool,
    no_random: bool,
    wall_timeout: Option<Duration>,
    coverage: bool,
}

/// A seed: decimal, `0x` hex, or any other string (hashed).
fn parse_seed(s: &str) -> u64 {
    if let Some(h) = s.strip_prefix("0x") {
        if let Ok(v) = u64::from_str_radix(h, 16) {
            return v;
        }
    } else if let Ok(v) = s.parse() {
        return v;
    }
    rng::fnv1a(rng::FNV_OFFSET, s.as_bytes())
}

/// `90`, `90s`, `5m`, `1h`.
fn parse_duration(s: &str) -> Result<Duration, String> {
    let (n, mult) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    n.parse::<u64>()
        .map(|v| Duration::from_secs(v * mult))
        .map_err(|_| format!("bad duration {s:?}"))
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args {
        jobs: 1,
        ..Args::default()
    };
    let mut it = argv.iter();
    while let Some(flag) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--world" => a.world = Some(val()?),
            "--seed" => a.seed = Some(parse_seed(&val()?)),
            "--seeds" => a.seeds = Some(val()?.parse().map_err(|e| format!("--seeds: {e}"))?),
            "--seed-base" => a.seed_base = Some(parse_seed(&val()?)),
            "--time-budget" => a.budget = Some(parse_duration(&val()?)?),
            "--jobs" => a.jobs = val()?.parse().map_err(|e| format!("--jobs: {e}"))?,
            "--max-ops" => a.max_ops = Some(val()?.parse().map_err(|e| format!("--max-ops: {e}"))?),
            "--clients" => a.clients = Some(val()?.parse().map_err(|e| format!("--clients: {e}"))?),
            "--wall-timeout" => a.wall_timeout = Some(parse_duration(&val()?)?),
            "--trace" => a.trace = true,
            "--hash-only" => a.hash_only = true,
            "--check-determinism" => a.check_det = true,
            "--coverage" => a.coverage = true,
            "--no-faults" => a.no_faults = true,
            "--no-perturb" => a.no_perturb = true,
            "--no-cancel" => a.no_cancel = true,
            "--no-interpose-clock" => a.no_clock = true,
            "--no-interpose-random" => a.no_random = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    a.jobs = a.jobs.max(1);
    Ok(a)
}

impl Args {
    fn config(&self, seed: u64) -> RunConfig {
        let mut c = RunConfig::new(seed);
        c.max_ops = self.max_ops;
        c.max_clients = self.clients;
        c.no_faults = self.no_faults;
        c.no_perturb = self.no_perturb;
        c.no_cancel = self.no_cancel;
        c.interpose_clock = !self.no_clock;
        c.interpose_random = !self.no_random;
        if let Some(t) = self.wall_timeout {
            c.wall_timeout = t;
        }
        c
    }

    fn worlds(&self, default_all: bool) -> Result<Vec<WorldSpec>, String> {
        match self.world.as_deref() {
            None if default_all => Ok(worlds::ALL.to_vec()),
            None => Err("--world is required".into()),
            Some("all") => Ok(worlds::ALL.to_vec()),
            Some(n) => worlds::find(n)
                .map(|w| vec![w])
                .ok_or_else(|| format!("no world {n:?} (try `dst list`)")),
        }
    }
}

fn commit() -> String {
    if let Ok(s) = std::env::var("GITHUB_SHA") {
        return s;
    }
    std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

/// Write a case file for a failing run under `target/dst/cases`.
fn write_case(r: &RunReport, extra: &str) {
    let dir = std::path::Path::new("target/dst/cases");
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join(format!("{}-{:#x}.txt", r.world, r.seed));
    let body = format!(
        "world {}\nseed {:#x}\ncommit {}\nhash {:#018x}\nreplay: {}\n\n{}\n{}",
        r.world,
        r.seed,
        commit(),
        r.hash,
        r.replay_line(),
        r.failures.join("\n\n"),
        extra
    );
    if std::fs::write(&path, body).is_ok() {
        eprintln!("  case file: {}", path.display());
    }
}

fn print_failure(r: &RunReport) {
    eprintln!(
        "FAIL world {} seed {:#x} (commit {})",
        r.world,
        r.seed,
        commit()
    );
    for f in &r.failures {
        for l in f.lines().take(60) {
            eprintln!("  {l}");
        }
    }
    eprintln!("  replay: {}", r.replay_line());
}

fn cmd_list() -> ExitCode {
    for w in worlds::all() {
        println!("{:<16} {}", w.name, w.about);
    }
    ExitCode::SUCCESS
}

fn cmd_run(a: &Args) -> Result<ExitCode, String> {
    let ws = a.worlds(false)?;
    if a.seeds.is_none() && a.budget.is_none() {
        return Err("run needs --seeds N or --time-budget D".into());
    }
    let base = a.seed_base.unwrap_or(0);
    let start = Instant::now();
    let next = AtomicU64::new(0);
    let failed = AtomicBool::new(false);
    let done = AtomicU64::new(0);
    let failures: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
    let agg: Mutex<Coverage> = Mutex::new(Coverage::default());
    let more = |i: u64| match (a.seeds, a.budget) {
        (Some(n), _) if i >= n => false,
        (_, Some(b)) => start.elapsed() < b,
        _ => true,
    };
    std::thread::scope(|s| {
        for _ in 0..a.jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if !more(i) {
                        break;
                    }
                    for w in &ws {
                        let seed = base.wrapping_add(i);
                        let cfg = a.config(seed);
                        let r = if a.check_det {
                            match check::double_run(w, &cfg) {
                                Ok(r) => r,
                                Err(Divergence { check, report }) => {
                                    eprintln!("NONDETERMINISM ({check}) world {} seed {seed:#x}\n{report}", w.name);
                                    failed.store(true, Ordering::Relaxed);
                                    failures.lock().unwrap().push((w.name.to_string(), seed));
                                    continue;
                                }
                            }
                        } else {
                            run_world(w, cfg)
                        };
                        done.fetch_add(1, Ordering::Relaxed);
                        agg.lock().unwrap().add(&r);
                        if !r.passed() {
                            print_failure(&r);
                            write_case(&r, "");
                            failed.store(true, Ordering::Relaxed);
                            failures.lock().unwrap().push((w.name.to_string(), seed));
                        }
                    }
                }
            });
        }
    });
    let n = done.load(Ordering::Relaxed);
    let secs = start.elapsed().as_secs_f64();
    println!(
        "ran {n} world-seeds in {secs:.1}s ({:.1}/s), seed base {base:#x}, {} failing",
        n as f64 / secs.max(1e-9),
        failures.lock().unwrap().len()
    );
    agg.lock().unwrap().print(a.coverage);
    Ok(if failed.load(Ordering::Relaxed) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn cmd_replay(a: &Args) -> Result<ExitCode, String> {
    let ws = a.worlds(false)?;
    let w = ws.first().ok_or("no world")?;
    let seed = a.seed.ok_or("replay needs --seed")?;
    let mut cfg = a.config(seed);
    cfg.keep_text = !a.hash_only;
    cfg.echo = a.trace && !a.hash_only;
    let r = run_world(w, cfg);
    if a.hash_only {
        println!("hash {:#018x}", r.hash);
        return Ok(ExitCode::SUCCESS);
    }
    if !a.trace {
        for l in &r.text {
            println!("{l}");
        }
    }
    println!(
        "world {} seed {:#x}: {} events, hash {:#018x}, virtual {:?}, ops {}, cancelled {}, faults {}, interposed {}",
        r.world,
        r.seed,
        r.events,
        r.hash,
        r.virtual_elapsed,
        r.stats.ops,
        r.stats.cancelled,
        r.stats.faults,
        r.stats.interposed
    );
    if r.passed() {
        println!("PASS");
        Ok(ExitCode::SUCCESS)
    } else {
        print_failure(&r);
        Ok(ExitCode::FAILURE)
    }
}

fn cmd_selfcheck(a: &Args) -> Result<ExitCode, String> {
    let ws = a.worlds(true)?;
    let n = a.seeds.unwrap_or(3);
    let base = a.seed_base.unwrap_or(0x5e1f);
    let exe = std::env::current_exe().ok();
    let mut bad = 0;
    for w in &ws {
        for i in 0..n {
            let seed = base.wrapping_add(i);
            let cfg = a.config(seed);
            let mut checks: Vec<Result<(), Divergence>> = vec![
                check::double_run(w, &cfg).map(|_| ()),
                check::position_independence(w, &cfg, seed ^ 0x9e37),
            ];
            if let Some(e) = &exe {
                checks.push(check::cross_process(e, w, &cfg));
            }
            if fsfast_sim::interpose::available() {
                checks.push(check::random_override(w, &cfg));
                // fsfast-memory reads SystemTime::now directly
                // (store.rs, a known Phase 1 violation; its mtimes are
                // not in the trace), so the clock comparison is exempt
                // for it.
                if w.name != "memory" {
                    checks.push(check::clock_override(w, &cfg));
                }
            }
            for c in checks {
                match c {
                    Ok(()) => {}
                    Err(d) => {
                        bad += 1;
                        eprintln!(
                            "FAIL {} world {} seed {seed:#x}\n{}",
                            d.check, w.name, d.report
                        );
                    }
                }
            }
        }
        println!("selfcheck {}: {n} seeds checked", w.name);
    }
    println!(
        "selfcheck: {bad} divergences (interposer {})",
        fsfast_sim::interpose::available()
    );
    Ok(if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn cmd_canaries() -> ExitCode {
    let exe = std::env::current_exe().ok();
    let results = check::run_canaries(exe.as_deref());
    let mut bad = 0;
    for r in &results {
        let status = match r.flagged {
            None => "skipped",
            Some(_) if r.ok() => "ok",
            Some(_) => {
                bad += 1;
                "WRONG"
            }
        };
        println!(
            "{:<16} {:<15} expect {:<9} flagged {:<6} {status}",
            r.world,
            format!("{:?}", r.detector),
            format!("{:?}", r.expect),
            r.flagged.map_or("-".to_string(), |f| f.to_string()),
        );
    }
    println!(
        "canaries: {} expectations, {bad} wrong (interposer {})",
        results.len(),
        fsfast_sim::interpose::available()
    );
    if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Reduce a failing configuration: drop faults, cancellation and
/// perturbation, then clients, then binary-search the op count.
fn cmd_shrink(a: &Args) -> Result<ExitCode, String> {
    let ws = a.worlds(false)?;
    let w = ws.first().ok_or("no world")?;
    let seed = a.seed.ok_or("shrink needs --seed")?;
    let fails = |c: &RunConfig| !run_world(w, c.clone()).passed();
    let mut cfg = a.config(seed);
    if !fails(&cfg) {
        println!("seed {seed:#x} passes; nothing to shrink");
        return Ok(ExitCode::SUCCESS);
    }
    for step in 0..3 {
        let mut c = cfg.clone();
        match step {
            0 => c.no_faults = true,
            1 => c.no_cancel = true,
            _ => c.no_perturb = true,
        }
        if fails(&c) {
            cfg = c;
        }
    }
    for clients in 1..=4 {
        if cfg.max_clients.is_some_and(|m| m <= clients) {
            break;
        }
        let mut c = cfg.clone();
        c.max_clients = Some(clients);
        if fails(&c) {
            cfg = c;
            break;
        }
    }
    let (mut lo, mut hi) = (1usize, cfg.max_ops.unwrap_or(64));
    while lo < hi {
        let mid = (lo + hi) / 2;
        let mut c = cfg.clone();
        c.max_ops = Some(mid);
        if fails(&c) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let mut c = cfg.clone();
    c.max_ops = Some(hi);
    if fails(&c) {
        cfg = c;
    }
    let r = run_world(w, cfg);
    print_failure(&r);
    write_case(&r, "(shrunk)");
    Ok(ExitCode::FAILURE)
}

fn main() -> ExitCode {
    // The overrides are linked into this executable: worlds get the
    // interposed clock and randomness.
    #[cfg(target_os = "linux")]
    fsfast_sim::interpose::set_available();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = argv.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let args = match parse(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let res = match cmd.as_str() {
        "list" => Ok(cmd_list()),
        "run" => cmd_run(&args),
        "replay" => cmd_replay(&args),
        "selfcheck" => cmd_selfcheck(&args),
        "canaries" => Ok(cmd_canaries()),
        "shrink" => cmd_shrink(&args),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other:?}")),
    };
    match res {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `sometimes!` counters and cancellation points summed over a run's seeds
/// (docs/DST_PLAN.md section 4.8; docs/dst/simulator.md "Coverage").
#[derive(Default)]
struct Coverage {
    /// Counter name -> (total count, seeds that reached it).
    counters: std::collections::BTreeMap<String, (u64, u64)>,
    /// Operation kind -> the await points cancellation hit.
    points: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
}

impl Coverage {
    fn add(&mut self, r: &RunReport) {
        for (k, v) in &r.stats.sometimes {
            let e = self.counters.entry(k.clone()).or_default();
            e.0 += v;
            e.1 += u64::from(*v > 0);
        }
        for (k, v) in &r.stats.cancel_points {
            self.points
                .entry(k.clone())
                .or_default()
                .extend(v.iter().cloned());
        }
    }

    /// Print the counters (zeros flagged) and, with `--coverage`, the
    /// cancellation-point coverage of core's default methods.
    fn print(&self, full: bool) {
        if self.counters.is_empty() {
            return;
        }
        println!("sometimes counters (total, seeds):");
        for (k, (n, seeds)) in &self.counters {
            let flag = if *n == 0 { "   <-- never reached" } else { "" };
            println!("  {k:<44} {n:>9} {seeds:>7}{flag}");
        }
        if !full || self.points.is_empty() {
            return;
        }
        println!("cancellation points of core default methods (hit / expected):");
        let mut missed_total = 0;
        for (kind, hit, missed) in fsfast_sim::cover::default_coverage(&self.points) {
            missed_total += missed.len();
            println!(
                "  {kind:<12} {}/{}  hit {:?}{}",
                hit.len(),
                hit.len() + missed.len(),
                hit,
                if missed.is_empty() {
                    String::new()
                } else {
                    format!("  MISSED {missed:?}")
                }
            );
        }
        println!("  {missed_total} expected await points never cancelled");
        println!("cancellation points by operation kind (all labels seen):");
        for (k, v) in &self.points {
            println!("  {k:<24} {v:?}");
        }
    }
}
