//! Contract tests for the AIMD limiter, the memory budget and small helpers.
//!
//! Written to kill the mutants cargo-mutants found surviving in the
//! formal + quality wave baseline (docs/verification/mutants.md): the
//! latency-inflation rule, the utilization rule for additive increase,
//! config normalization at its boundaries, multi-chunk budget acquisition and
//! size parsing edge cases.

use std::time::Duration;

use fsfast_engine::budget::{DEFAULT_GLOBAL_MAX, default_global_size, parse_size};
use fsfast_engine::retry::RetryAfter;
use fsfast_engine::{AbortOnDrop, AimdConfig, AimdLimiter, MemoryBudget};

const MS: Duration = Duration::from_millis(1);

// --- AimdConfig normalization ---------------------------------------------------

#[test]
fn aimd_backoff_ratio_must_be_strictly_between_0_and_1() {
    for bad in [0.0, 1.0, -0.5, f64::NAN] {
        let l = AimdLimiter::new(AimdConfig {
            backoff_ratio: bad,
            ..AimdConfig::default()
        });
        assert_eq!(l.config().backoff_ratio, 0.7, "ratio {bad} is replaced");
    }
    let l = AimdLimiter::new(AimdConfig {
        backoff_ratio: 0.25,
        ..AimdConfig::default()
    });
    assert_eq!(l.config().backoff_ratio, 0.25);
}

#[test]
fn aimd_latency_tolerance_must_exceed_1() {
    for bad in [1.0, 0.9, f64::INFINITY, f64::NAN] {
        let l = AimdLimiter::new(AimdConfig {
            latency_tolerance: Some(bad),
            ..AimdConfig::default()
        });
        assert_eq!(l.config().latency_tolerance, None, "tolerance {bad}");
    }
    let l = AimdLimiter::new(AimdConfig {
        latency_tolerance: Some(1.5),
        ..AimdConfig::default()
    });
    assert_eq!(l.config().latency_tolerance, Some(1.5));
}

// --- AIMD additive increase: utilization -------------------------------------

/// A permit counts toward additive increase when, including itself, at least
/// half the limit is in flight (`in_flight * 2 >= limit`).
#[test]
fn aimd_utilization_threshold_is_half_the_limit() {
    let cfg = AimdConfig {
        min_limit: 1,
        initial_limit: 8,
        max_limit: 64,
        backoff_ratio: 0.5,
        latency_tolerance: None,
        ..AimdConfig::default()
    };
    // Holding 4 of 8: only the 4th permit (4 * 2 >= 8) counts, so each round
    // adds one success and the limit grows after 8 rounds.
    let l = AimdLimiter::new(cfg.clone());
    for round in 0..8 {
        assert_eq!(l.limit(), 8, "round {round}");
        let held: Vec<_> = (0..4).map(|_| l.try_acquire().unwrap()).collect();
        held.into_iter().for_each(|p| p.success_with_latency(MS));
    }
    assert_eq!(l.limit(), 9);

    // Holding 3 of 8 never reaches half: no growth.
    let l = AimdLimiter::new(cfg);
    for _ in 0..40 {
        let held: Vec<_> = (0..3).map(|_| l.try_acquire().unwrap()).collect();
        held.into_iter().for_each(|p| p.success_with_latency(MS));
    }
    assert_eq!(l.limit(), 8);
}

// --- AIMD latency inflation ------------------------------------------------------

fn latency_cfg(floor: Duration, warmup: u32) -> AimdConfig {
    AimdConfig {
        min_limit: 1,
        initial_limit: 10,
        max_limit: 10,
        backoff_ratio: 0.5,
        latency_tolerance: Some(2.0),
        latency_floor: floor,
        latency_warmup: warmup,
        slow_start_threshold: 0,
    }
}

fn sample(l: &AimdLimiter, latency: Duration) {
    l.try_acquire().unwrap().success_with_latency(latency);
}

/// The warm-up counts the current sample: with `latency_warmup = 2` the
/// second sample can already trigger a decrease.
#[test]
fn aimd_latency_warmup_includes_current_sample() {
    let l = AimdLimiter::new(latency_cfg(MS, 2));
    sample(&l, 10 * MS);
    assert_eq!(l.limit(), 10);
    // short = 10 + 0.2 * 990 = 208 ms, long = 10 + 0.02 * 990 = 29.8 ms.
    sample(&l, 1000 * MS);
    assert_eq!(l.limit(), 5);
}

/// Inflation above the tolerance but not above the absolute floor is not a
/// congestion signal.
#[test]
fn aimd_latency_floor_is_absolute_and_in_the_same_unit() {
    let l = AimdLimiter::new(latency_cfg(20 * MS, 2));
    sample(&l, 10 * MS);
    // short = 28 ms > 2 x long = 23.6 ms, but short - long = 16.2 ms < 20 ms.
    sample(&l, 100 * MS);
    assert_eq!(l.limit(), 10);
    // A bigger jump clears the floor too.
    let l = AimdLimiter::new(latency_cfg(20 * MS, 2));
    sample(&l, 10 * MS);
    sample(&l, 1000 * MS);
    assert_eq!(l.limit(), 5);
}

/// A moderate, sustained latency increase that stays within the tolerance
/// (short-term average below 2x the long-term one) never shrinks the limit,
/// even though it exceeds the absolute floor.
#[test]
fn aimd_latency_within_tolerance_is_not_inflation() {
    let l = AimdLimiter::new(latency_cfg(MS, 10));
    for _ in 0..50 {
        sample(&l, 10 * MS);
    }
    for _ in 0..50 {
        sample(&l, 15 * MS);
    }
    assert_eq!(l.limit(), 10);
}

// --- MemoryBudget ----------------------------------------------------------------

#[test]
fn budget_same_budget() {
    let a = MemoryBudget::new(100);
    let b = a.clone();
    let c = MemoryBudget::new(100);
    assert!(a.same_budget(&b));
    assert!(!a.same_budget(&c));
}

/// Requests above `u32::MAX` bytes are taken in several chunks by
/// `try_acquire`; the accounting must still be exact.
#[test]
fn budget_try_acquire_above_u32_max() {
    let big = u32::MAX as usize + 1000;
    let b = MemoryBudget::new(big + 10);
    let g = b.try_acquire(big).expect("enough bytes");
    assert_eq!(g.bytes(), big);
    assert_eq!(b.available(), 10);
    assert_eq!(b.in_use(), big);
    drop(g);
    assert_eq!(b.available(), big + 10);

    // Not enough: nothing is taken (partial chunks are returned).
    let hold = b.try_acquire(20).unwrap();
    assert!(b.try_acquire(big).is_none());
    assert_eq!(b.available(), big + 10 - 20);
    assert_eq!(b.in_use(), 20);
    drop(hold);
    assert_eq!(b.available(), big + 10);
}

#[test]
fn budget_default_global_size_bounds() {
    assert_eq!(DEFAULT_GLOBAL_MAX, 2 * 1024 * 1024 * 1024);
    let size = default_global_size();
    assert!((64 << 20..=DEFAULT_GLOBAL_MAX).contains(&size), "{size}");
}

/// On Linux the default is `clamp(MemTotal / 4, 64 MiB, 2 GiB)` (the cgroup
/// limit wins when it is lower). Checked against an independent read of the
/// same files.
#[cfg(target_os = "linux")]
#[test]
fn budget_default_global_size_follows_meminfo() {
    let mem = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines()
            .find(|l| l.starts_with("MemTotal:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    });
    let cgroup = [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(p).ok()?.trim().parse::<u64>().ok())
    .filter(|&v| v > 0 && v < 1 << 60);
    let ram = match (mem, cgroup) {
        (Some(m), Some(c)) => Some(m.min(c)),
        (m, c) => m.or(c),
    };
    let Some(ram) = ram else {
        eprintln!("skipping: no /proc/meminfo or cgroup limit");
        return;
    };
    let expect = usize::try_from(ram / 4)
        .unwrap_or(usize::MAX)
        .clamp(64 << 20, DEFAULT_GLOBAL_MAX);
    assert_eq!(default_global_size(), expect);
}

#[test]
fn parse_size_fraction_edges() {
    assert_eq!(parse_size("0.0").unwrap(), 0);
    assert_eq!(parse_size("0.5k").unwrap(), 512);
    // Larger than u64::MAX bytes: an error, not a saturated value.
    assert!(parse_size("20000000000000000000.0").is_err());
    assert!(parse_size("20000000000000000000").is_err());
}

// --- Small helpers ---------------------------------------------------------------

#[tokio::test]
async fn abort_on_drop_reports_finished() {
    let t = AbortOnDrop::spawn(async { 7 });
    // Bounded, so a broken `is_finished` fails fast instead of hanging.
    for _ in 0..10_000 {
        if t.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(t.is_finished());
    assert_eq!(t.await.unwrap(), 7);
}

#[test]
fn retry_after_display() {
    assert_eq!(
        RetryAfter(Duration::from_secs(2)).to_string(),
        "retry after 2s"
    );
}

// --- AIMD exact boundaries (added by the ci-quality review) ------------------
//
// The two comparisons in the latency-inflation rule are strict. The inputs
// below make each side exactly equal in IEEE-754 arithmetic (the same
// `Duration::as_secs_f64() * 1e6` conversion and EWMA steps as aimd.rs), so a
// `>` -> `>=` mutation of either comparison flips the outcome.

/// `short == long * tolerance` exactly is not inflation: samples 1 us then
/// 7.25 us give long = 1.125 us and short = 2.25 us = 2.0 x long.
#[test]
fn aimd_latency_exactly_at_tolerance_is_not_inflation() {
    let l = AimdLimiter::new(latency_cfg(Duration::ZERO, 2));
    sample(&l, Duration::from_nanos(1_000));
    sample(&l, Duration::from_nanos(7_250));
    assert_eq!(l.limit(), 10);
    // Just above the tolerance it is.
    let l = AimdLimiter::new(latency_cfg(Duration::ZERO, 2));
    sample(&l, Duration::from_nanos(1_000));
    sample(&l, Duration::from_nanos(7_300));
    assert_eq!(l.limit(), 5);
}

/// `short - long == floor` exactly is not inflation: samples 1 us then 10 us
/// give short - long = 1.62 us (the same f64 as a 1620 ns floor), with short
/// well above 2 x long.
#[test]
fn aimd_latency_exactly_at_floor_is_not_inflation() {
    let l = AimdLimiter::new(latency_cfg(Duration::from_nanos(1_620), 2));
    sample(&l, Duration::from_nanos(1_000));
    sample(&l, Duration::from_nanos(10_000));
    assert_eq!(l.limit(), 10);
    let l = AimdLimiter::new(latency_cfg(Duration::from_nanos(1_619), 2));
    sample(&l, Duration::from_nanos(1_000));
    sample(&l, Duration::from_nanos(10_000));
    assert_eq!(l.limit(), 5);
}
