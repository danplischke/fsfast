//! The worlds `dst` can run. Adding one: write a module with a
//! `WorldSpec` and list it in [`ALL`] (docs/dst/simulator.md).

pub mod canary;
pub mod memory;
pub mod net;

use crate::world::WorldSpec;

/// Every world, canaries last.
pub fn all() -> Vec<WorldSpec> {
    let mut v = vec![memory::WORLD, net::WORLD];
    v.extend(canary::ALL);
    v
}

/// The worlds that test fsfast (not the canaries).
pub const ALL: [WorldSpec; 2] = [memory::WORLD, net::WORLD];

/// Look a world up by name.
pub fn find(name: &str) -> Option<WorldSpec> {
    all().into_iter().find(|w| w.name == name)
}
