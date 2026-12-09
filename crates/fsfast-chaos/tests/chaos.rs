//! The fault-proxy tier against the real emulators (docs/dst/fault-proxy.md).
//!
//! Gated on `FSFAST_TEST_TOXIPROXY` (the control API, set by
//! `eval "$(scripts/test-services.sh env proxy)"` after
//! `scripts/test-services.sh start proxy`) plus each backend's usual
//! service settings (`eval "$(scripts/test-services.sh env)"`); without
//! them every test prints a skip message and passes.
//!
//! Knobs (environment):
//! * `FSFAST_CHAOS_SEED`: first seed (default: derived from the clock,
//!   printed); `FSFAST_CHAOS_SEEDS`: seeds per backend (default 1).
//! * `FSFAST_CHAOS_OPS`: operations per seed (default 40).
//! * `FSFAST_CHAOS_TOXICS`: comma-separated toxic kinds (default: all).
//! * `FSFAST_CHAOS_MINUTES`: keep running new seeds until this many
//!   minutes passed (nightly); overrides `FSFAST_CHAOS_SEEDS`.
//! * `FSFAST_CHAOS_OUT`: directory for case files (default: the test's
//!   target tmpdir).
//!
//! A run fails on any hard violation; known issues (DST_PLAN section 14
//! decision 3) are printed and counted only.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use fsfast_chaos::backends::Kind;
use fsfast_chaos::toxiproxy::Toxiproxy;
use fsfast_chaos::{Config, plan, run};

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn parse_u64(s: &str) -> Option<u64> {
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

async fn chaos(kind: Kind) {
    let Some(api) = var("FSFAST_TEST_TOXIPROXY") else {
        eprintln!("skipping chaos test for {kind}: FSFAST_TEST_TOXIPROXY is not set");
        return;
    };
    let api = Toxiproxy::new(&api);
    if let Err(e) = api.version().await {
        panic!("FSFAST_TEST_TOXIPROXY is set but the proxy does not answer: {e}");
    }
    let first = var("FSFAST_CHAOS_SEED")
        .and_then(|s| parse_u64(&s))
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64)
        });
    let seeds: u64 = var("FSFAST_CHAOS_SEEDS")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let minutes: Option<f64> = var("FSFAST_CHAOS_MINUTES").and_then(|s| s.parse().ok());
    let ops: usize = var("FSFAST_CHAOS_OPS")
        .and_then(|s| s.parse().ok())
        .unwrap_or(40);
    let kinds: Vec<&'static str> = match var("FSFAST_CHAOS_TOXICS") {
        None => plan::ALL_KINDS.to_vec(),
        Some(list) => plan::ALL_KINDS
            .iter()
            .copied()
            .filter(|k| list.split(',').any(|x| x.trim() == *k))
            .collect(),
    };
    let out_dir = var("FSFAST_CHAOS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("chaos"));
    std::fs::create_dir_all(&out_dir).unwrap();
    let started = Instant::now();
    let mut failures = Vec::new();
    let mut known = 0usize;
    let mut n = 0u64;
    loop {
        let more = match minutes {
            Some(m) => started.elapsed() < Duration::from_secs_f64(m * 60.0),
            None => n < seeds,
        };
        if !more {
            break;
        }
        // Seeds of one backend are consecutive.
        let seed = first.wrapping_add(n);
        n += 1;
        let mut cfg = Config::new(seed);
        cfg.ops = ops;
        cfg.kinds = kinds.clone();
        let report = match run(kind, &cfg, &api).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                eprintln!("skipping chaos test for {kind}: its service settings are not set");
                return;
            }
            Err(e) => panic!("{kind} seed {seed:#x}: test infrastructure failed: {e}"),
        };
        let file = out_dir.join(format!("{kind}-{seed:016x}.log"));
        std::fs::write(&file, &report.log).unwrap();
        let hard = report.hard().len();
        known += report.violations.len() - hard;
        eprintln!(
            "chaos {kind} seed {seed:#x}: {} ops ({} failed under faults), {} violation(s), {} known, {:.1} s, log {}",
            cfg.ops,
            report.failed_ops,
            hard,
            report.violations.len() - hard,
            report.elapsed.as_secs_f64(),
            file.display()
        );
        for v in &report.violations {
            eprintln!("  {v}");
        }
        if hard > 0 {
            failures.push(format!(
                "{kind} seed {seed:#x}: {hard} violation(s), case file {}\n{}",
                file.display(),
                report.log
            ));
        }
    }
    eprintln!("chaos {kind}: {n} seed(s), {known} known-issue report(s)");
    assert!(
        failures.is_empty(),
        "{} failing seed(s); reproduce with FSFAST_CHAOS_SEED=<seed> FSFAST_CHAOS_SEEDS=1:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_s3() {
    chaos(Kind::S3).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_gcs() {
    chaos(Kind::Gcs).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_azure() {
    chaos(Kind::Azure).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_http() {
    chaos(Kind::Http).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_smb() {
    chaos(Kind::Smb).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chaos_sftp() {
    chaos(Kind::Sftp).await;
}
