//! The autotuner's pure controller (PLAN §4.9, ADR-0004): everything that
//! decides, nothing that does I/O. Input is a stream of [`observe::Observation`]s
//! with explicit times; output is [`core::Actions`] for the engine's shell
//! (`fsfast_engine::tune::host`) to apply. No clock, no runtime, no ambient
//! randomness: the same inputs give the same decisions, which is what the
//! deterministic simulation and the replay of recorded traces rely on.
//!
//! * [`observe`], [`kinds`] — observations and the request kinds they carry.
//! * [`bounds`], [`objective`], [`compare`] — knob bounds, the cost
//!   objective and request bound, paired comparisons.
//! * [`limit`] — loop 2, the per-endpoint limit controller (STARTUP and a
//!   throughput hill climb).
//! * [`ra`] — loop 7, the readahead maximum.
//! * [`sched`] — time and size epochs.
//! * [`decision`] — the reason every decision carries and the decision log.
//! * [`pins`] — what a user-supplied option means for the tuner.
//! * [`core`] — [`core::TunerCore`], the composition of all of it: the
//!   throttle governor (loop 1), the controllers, the oscillation freeze and
//!   fallback, and the regret guard against the defaults.
//!
//! Under the DST lint (ADR-0004 §15, D10): no ambient clocks, randomness,
//! hash-order iteration or process statics.

pub mod bounds;
pub mod compare;
pub mod core;
pub mod decision;
pub(crate) mod estimate;
pub(crate) mod governor;
pub mod kinds;
pub mod limit;
pub mod objective;
pub mod observe;
pub mod pins;
pub(crate) mod probe;
pub mod ra;
pub(crate) mod regret;
pub(crate) mod rng;
pub mod sched;
pub(crate) mod stability;
#[cfg(test)]
mod synth;

pub use estimate::EstimatorSnapshot;

/// Proptest case count: `PROPTEST_CASES` when set, else `default`.
#[cfg(test)]
pub(crate) fn proptest_cases(default: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
