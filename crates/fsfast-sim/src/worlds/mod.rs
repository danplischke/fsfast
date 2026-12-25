//! The worlds `dst` can run. Adding one: write a module with a
//! `WorldSpec` and list it in [`ALL`] (docs/dst/simulator.md).

pub mod canary;
pub mod core;
pub mod engine;
pub mod http;
pub mod http_timers;
pub mod memory;
pub mod net;
pub mod testkit;
pub mod tune;

use crate::world::WorldSpec;

/// Every world, canaries last.
pub fn all() -> Vec<WorldSpec> {
    let mut v = vec![
        memory::WORLD,
        net::WORLD,
        core::WORLD,
        core::WORLD_STRICT,
        engine::WORLD,
        engine::WORLD_STRICT,
        testkit::WORLD,
        testkit::WORLD_STRICT,
        tune::WORLD,
        tune::WORLD_STRICT,
        http::WORLD,
        http::WORLD_OCTETS,
        http_timers::WORLD,
    ];
    v.extend(canary::ALL);
    v
}

/// The worlds that test fsfast (not the canaries).
/// The `-strict` variants are left out: they run the same seeds and fail
/// on known findings (docs/dst/phase1-candidates.md).
pub const ALL: [WorldSpec; 8] = [
    memory::WORLD,
    net::WORLD,
    core::WORLD,
    engine::WORLD,
    testkit::WORLD,
    tune::WORLD,
    http::WORLD,
    http_timers::WORLD,
];

/// Look a world up by name.
pub fn find(name: &str) -> Option<WorldSpec> {
    all().into_iter().find(|w| w.name == name)
}
