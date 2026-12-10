//! Pinned seeds of the `testkit-strict` world for fixed testkit gaps: each
//! seed injects one semantic fault that the conformance suite used to let
//! through (docs/dst/findings.md).

use fsfast_sim::world::RunConfig;
use fsfast_sim::{run_world, worlds};

/// F-p1-012: seed 0x19 injects `MkdirAlwaysParents`
/// (`mkdir(create_parents=false)` creates missing parents); `mkdir_rmdir`
/// must catch it.
#[test]
fn f_p1_012_mkdir_always_parents_is_caught() {
    let r = run_world(&worlds::testkit::WORLD_STRICT, RunConfig::new(0x19));
    assert!(r.passed(), "seed 0x19: {:?}", r.failures);
}
