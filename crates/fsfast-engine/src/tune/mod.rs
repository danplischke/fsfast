//! Autotuner plumbing (PLAN §4.9, ADR-0004). Phase A0b: signals, the
//! injectable endpoint registry, the pin table and the workload trace
//! schema; **no behaviour change** (no controller writes any value yet).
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
//! * [`trace`] (feature `trace`) — the workload trace schema and the
//!   recording [`FileSystem`](fsfast_core::FileSystem) decorator.
//!
//! This module is under the DST lint from its first commit (ADR-0004 §15,
//! D10): no ambient clocks, randomness, hash-order iteration or process
//! statics apart from the allow-listed registry default.

pub mod hints;
pub mod pins;
pub mod registry;
pub mod signals;
#[cfg(feature = "trace")]
pub mod trace;
