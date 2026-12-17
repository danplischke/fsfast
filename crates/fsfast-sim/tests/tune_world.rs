//! The tune world (A1a-6) under the test harness: fixed seeds per
//! scenario, determinism, position independence, the kill switch and the
//! coverage counters. The full swarm runs through `dst run --world tune`
//! (docs/autotune/a1a-status.md); these runs are capped to a few virtual
//! seconds so that an unoptimised `cargo test` stays affordable.

use fsfast_sim::check;
use fsfast_sim::world::RunConfig;
use fsfast_sim::worlds::tune::{COUNTERS, Scenario, bounds_of, describe, scenario_of};
use fsfast_sim::{run_world, worlds};

/// A run capped to `secs` virtual seconds of load.
fn capped(seed: u64, secs: usize) -> RunConfig {
    let mut cfg = RunConfig::new(seed);
    cfg.max_ops = Some(secs);
    cfg
}

/// The first `n` seeds from `base` that draw `scenario`.
fn seeds_of(scenario: Scenario, base: u64, n: usize) -> Vec<u64> {
    (base..)
        .filter(|s| scenario_of(*s) == scenario)
        .take(n)
        .collect()
}

#[test]
fn each_scenario_passes_on_fixed_seeds() {
    for sc in Scenario::ALL {
        for seed in seeds_of(sc, 0x7a_0000, 4) {
            let r = run_world(&worlds::tune::WORLD, capped(seed, 12));
            assert!(
                r.passed(),
                "{} seed {seed:#x}: {}\n{}",
                sc.name(),
                r.replay_line(),
                r.failures.join("\n")
            );
        }
    }
}

#[test]
fn double_run_same_hash() {
    for seed in 0..16u64 {
        let cfg = capped(0x7b_0000 + seed, 6);
        check::double_run(&worlds::tune::WORLD, &cfg)
            .unwrap_or_else(|d| panic!("{}: {}", d.check, d.report));
    }
}

#[test]
fn position_independent() {
    let spec = worlds::tune::WORLD;
    for seed in [0x7c_0001u64, 0x7c_0002, 0x7c_0003] {
        let cfg = capped(seed, 6);
        let alone = run_world(&spec, cfg.clone());
        // The engine world before and after: it shares nothing with the
        // tune world's registry, tuner or clock state.
        let _ = run_world(&worlds::engine::WORLD, RunConfig::new(seed ^ 0x55));
        let after = run_world(&spec, cfg.clone());
        let _ = run_world(&worlds::engine::WORLD, RunConfig::new(seed ^ 0xaa));
        let again = run_world(&spec, cfg.clone());
        assert_eq!(
            alone.hash, after.hash,
            "seed {seed:#x} after the engine world"
        );
        assert_eq!(
            alone.hash, again.hash,
            "seed {seed:#x} after two engine worlds"
        );
    }
}

#[test]
fn kill_switch_world_has_no_tuner() {
    let seeds = seeds_of(Scenario::KillSwitch, 0x7d_0000, 8);
    let mut explicit = 0;
    let mut unset = 0;
    for seed in seeds {
        // The world fails a run that has a tuner under the kill switch or
        // an unset option, or whose limit trajectory differs from a plain
        // limiter's, or that is in slow start under `autotune=False`.
        let r = run_world(&worlds::tune::WORLD, capped(seed, 12));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
        assert!(
            r.stats.sometimes.get("tune:off-run").copied().unwrap_or(0) > 0,
            "seed {seed:#x} did not count an off run"
        );
        if r.stats
            .sometimes
            .get("tune:kill-explicit")
            .copied()
            .unwrap_or(0)
            > 0
        {
            explicit += 1;
        } else {
            unset += 1;
        }
    }
    assert!(
        explicit > 0 && unset > 0,
        "explicit {explicit}, unset {unset}"
    );
}

/// Seeds found by sweeping `0x7e0000 + i` (release `dst run --coverage`):
/// one for each counter, so that a default `cargo test` shows the oracle
/// behind every counter is not vacuous without the 200-seed sweep. Uncapped:
/// the long counters (control rounds, the regret revert) need minutes of
/// virtual time.
const COVERAGE_SEEDS: &[(&str, u64)] = &[
    ("tune:throttle-cut", 0x7e_0001),
    ("tune:probe-up", 0x7e_0035),
    // The hill climb (2026-12-16) probes down only when a third of the
    // limit is free and rejects losing probes early, so downward probes are
    // rarer; 0x7e_0035 no longer draws one.
    ("tune:probe-down", 0x7e_0007),
    ("tune:probe-revert", 0x7e_0007),
    ("tune:control-round", 0x7e_0035),
    ("tune:regret-revert", 0x7e_0012),
    ("tune:app-limited-epoch", 0x7e_0035),
    ("tune:readahead-set", 0x7e_0028),
    ("tune:startup-exit", 0x7e_0035),
    ("tune:convergence-checked", 0x7e_0006),
    ("tune:off-run", 0x7e_0010),
    ("tune:kill-explicit", 0x7e_0010),
    ("tune:kill-env", 0x7e_0057),
];

#[test]
fn coverage_counters_reached_on_preselected_seeds() {
    // Every counter is covered, and by a seed that passes.
    for name in COUNTERS {
        assert!(
            COVERAGE_SEEDS.iter().any(|(n, _)| n == name),
            "no preselected seed for {name}"
        );
    }
    let mut seeds: Vec<u64> = COVERAGE_SEEDS.iter().map(|(_, s)| *s).collect();
    seeds.sort_unstable();
    seeds.dedup();
    let mut seen = std::collections::BTreeMap::<&str, u64>::new();
    for seed in seeds {
        let r = run_world(&worlds::tune::WORLD, RunConfig::new(seed));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
        for name in COUNTERS {
            *seen.entry(name).or_default() += r.stats.sometimes.get(*name).copied().unwrap_or(0);
        }
    }
    let never: Vec<_> = COUNTERS.iter().filter(|n| seen[**n] == 0).collect();
    assert!(
        never.is_empty(),
        "counters not reached on their preselected seeds: {never:?}"
    );
}

/// Every counter over 200 seeds of the uncapped world, none exempt. Slow
/// without optimisation, so it runs on request:
/// `cargo test -p fsfast-sim --release --test tune_world -- --ignored`.
#[test]
#[ignore = "release only: cargo test -p fsfast-sim --release --test tune_world -- --ignored"]
fn coverage_counters_nonzero_over_200_seeds() {
    let mut seen = std::collections::BTreeMap::<&str, u64>::new();
    for seed in 0..200u64 {
        let r = run_world(&worlds::tune::WORLD, RunConfig::new(0x7e_0035 + seed));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
        for name in COUNTERS {
            *seen.entry(name).or_default() += r.stats.sometimes.get(*name).copied().unwrap_or(0);
        }
    }
    let never: Vec<_> = COUNTERS.iter().filter(|n| seen[**n] == 0).collect();
    assert!(
        never.is_empty(),
        "counters never reached in 200 seeds: {never:?}"
    );
}

/// Seeds whose swarm pins the limit (`autotune_bounds` with lo equal to hi):
/// the controllers still compute moves (the floor re-measurement halves the
/// limit every 10 s) and the bounds oracle must see every decision stay on
/// the pin.
#[test]
fn pinned_limit_stays_on_the_pin() {
    let seeds: Vec<u64> = (0x7f_0000u64..)
        .filter(|s| {
            let (sc, _, pin) = describe(*s);
            pin.is_some() && matches!(sc, Scenario::Stationary | Scenario::BwStepDown)
        })
        .take(6)
        .collect();
    for seed in seeds {
        let r = run_world(&worlds::tune::WORLD, capped(seed, 25));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
    }
}

/// Seeds whose swarm gives the limit an `autotune_bounds` range below the
/// limiter's own maximum: the controller wants to leave it (clients are
/// backlogged) and only the bound holds it.
#[test]
fn ranged_limit_stays_in_the_range() {
    let seeds: Vec<u64> = (0x80_0000u64..)
        .filter(|s| {
            bounds_of(*s).is_some()
                && matches!(
                    scenario_of(*s),
                    Scenario::Stationary | Scenario::BwStepDown | Scenario::RttStep
                )
        })
        .take(6)
        .collect();
    for seed in seeds {
        let r = run_world(&worlds::tune::WORLD, capped(seed, 25));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
    }
}
