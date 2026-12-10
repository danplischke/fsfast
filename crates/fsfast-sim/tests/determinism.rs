//! Determinism self-check and canaries in the test harness (no libc
//! interposer here: `interpose::available()` is false, so the
//! without-interposer expectations apply). The `dst` executable runs the
//! full table, including the cross-process replay, in `dst_binary`.

use fsfast_sim::check;
use fsfast_sim::world::RunConfig;
use fsfast_sim::{run_world, worlds};

#[test]
fn worlds_pass_and_are_deterministic() {
    for w in worlds::ALL {
        for seed in [1u64, 2, 0xdead_beef] {
            let cfg = RunConfig::new(seed);
            let r =
                check::double_run(&w, &cfg).unwrap_or_else(|d| panic!("{}: {}", d.check, d.report));
            assert!(r.passed(), "{} seed {seed:#x}: {:?}", w.name, r.failures);
            check::position_independence(&w, &cfg, seed ^ 0x55)
                .unwrap_or_else(|d| panic!("{}: {}", d.check, d.report));
        }
    }
}

#[test]
fn different_seeds_differ() {
    let a = run_world(&worlds::memory::WORLD, RunConfig::new(10));
    let b = run_world(&worlds::memory::WORLD, RunConfig::new(11));
    assert_ne!(a.hash, b.hash);
}

#[test]
fn memory_world_many_seeds() {
    for seed in 0..64u64 {
        let r = run_world(&worlds::memory::WORLD, RunConfig::new(seed));
        assert!(
            r.passed(),
            "seed {seed:#x}: {}\n{}",
            r.replay_line(),
            r.failures.join("\n")
        );
    }
}

#[test]
fn canaries_detected_without_interposer() {
    let results = check::run_canaries(None);
    assert!(!results.is_empty());
    let wrong: Vec<_> = results.iter().filter(|r| !r.ok()).collect();
    assert!(wrong.is_empty(), "canary expectations not met: {wrong:#?}");
}
