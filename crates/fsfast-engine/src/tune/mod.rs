//! Autotuner (PLAN §4.9, ADR-0004). Phase A0b built the plumbing: signals,
//! the injectable endpoint registry, the pin table and the workload trace
//! schema. Phase A1a adds the pure numeric core and the pure controllers
//! below; **nothing is wired to live traffic yet**, so with autotune off
//! (the default) behaviour is unchanged.
//!
//! * [`hints`] — [`TunedHints`](hints::TunedHints) /
//!   [`HintsView`](hints::HintsView): live hints, snapshot once per
//!   operation (ADR-0004 section 2).
//! * [`registry`] — [`EndpointRegistry`](registry::EndpointRegistry): host
//!   limiters and endpoint entries as an injected value, with eviction that
//!   keeps learned state.
//! * [`pins`] — what a user-supplied option means for the tuner (exact pin
//!   or ceiling), the knob names and source labels of `stats()`.
//! * [`signals`] — `stats()` key names, readahead / coalescing / SFTP / SMB
//!   counters, and the speculative-work task-local behind the app-limited
//!   flag.
//! * [`observe`], [`rng`], [`bounds`], [`objective`], [`estimate`],
//!   [`compare`] (phase A1a-1) — the pure numeric foundations of the
//!   controllers: observations, the seeded RNG, knob bounds, the cost
//!   objective and request bound, estimators and paired tests. No I/O, no
//!   clock; nothing is wired to live traffic yet.
//! * [`decision`], [`probe`], [`governor`], [`limit`], [`ra`] (phase A1a-2)
//!   — the pure controllers: the generic probe cycle, the throttle governor
//!   (loop 1), the limit controller (loop 2) and the readahead maximum
//!   (loop 7). `(state, input) -> (state, decision)`, explicit time and RNG;
//!   nothing is wired to live traffic yet.
//! * [`sched`], [`stability`], [`regret`], [`core`] (phase A1a-3) — the
//!   scheduler (time and size epochs, probe tokens, seeded phases), the
//!   oscillation freeze and fallback, the regret guard against the
//!   defaults, and [`core::TunerCore`], the composition of all of it with
//!   the decision log. Still pure and unwired.
//! * [`options`] (phase A1a-4) — the `autotune*` options, the environment
//!   as a value and the kill switch (slow start off).
//! * [`trace`] (feature `trace`) — the workload trace schema and the
//!   recording [`FileSystem`](fsfast_core::FileSystem) decorator.
//!
//! This module is under the DST lint from its first commit (ADR-0004 §15,
//! D10): no ambient clocks, randomness, hash-order iteration or process
//! statics apart from the allow-listed registry default.

// The pure controller lives in `fsfast-tune`; its modules are re-exported
// here so `fsfast_engine::tune::<module>` paths stay what they were.
pub use fsfast_tune::{
    EstimatorSnapshot, bounds, compare, core, decision, limit, objective, observe, pins, ra, sched,
};

pub mod gate;
pub mod hints;
pub mod host;
pub mod options;
pub(crate) mod record;
pub mod registry;
pub mod signals;
#[cfg(feature = "trace")]
pub mod trace;
