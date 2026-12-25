//! Deterministic simulation testing for fsfast (docs/DST_PLAN.md; how to
//! run, replay and add a world: docs/dst/simulator.md).
//!
//! A *world* runs one seed on a fresh OS thread with one seeded, paused,
//! `current_thread` tokio runtime ([`world`]). The simulator installs its
//! own implementation of the five fsfast-core seams on that thread (clock,
//! entropy, task spawn with poll perturbation, blocking work, local files),
//! drives a seeded workload ([`worlds`]), checks it against an independent
//! model ([`model`], [`history`]), and folds everything that happened into
//! a trace hash ([`trace`]) whose stability is itself checked ([`check`]).
//!
//! This crate is test-only: it is never a dependency of a wheel or a
//! release binary.

pub mod check;
pub mod cover;
pub mod defaults;
pub mod failpoint;
pub mod handles;
pub mod history;
pub mod hostfs;
pub mod interpose;
pub mod lockcheck;
pub mod model;
pub mod names;
pub mod net;
pub mod perf;
pub mod rng;
pub mod sched;
pub mod simfs;
pub mod simhttp;
pub mod trace;
pub mod versions;
pub mod vobj;
pub mod watchdog;
pub mod world;
pub mod worlds;

pub use world::{RunConfig, RunReport, Sim, WorldSpec, run_world};
