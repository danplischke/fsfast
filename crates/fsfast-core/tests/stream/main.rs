//! `fsfast_core::stream` against its two authorities:
//!
//! * the documented contracts of `Future::poll`, `Waker` and `Wake` in std
//!   (`library/core/src/future/future.rs`, `core/src/task/{poll,wake}.rs` and
//!   `alloc/src/task.rs` of rust-lang/rust, tag 1.100.0) and of
//!   `Stream::poll_next` in futures-core 0.3.34 (`src/stream.rs`),
//! * the `futures` crate 0.3.34 as a second witness: the same scripts run on
//!   both, and the traces (which future is polled when, what comes out, when
//!   it is dropped) must be equal.

mod buffered;
mod contract;
mod differential;
mod harness;
mod sets;
mod shared;
mod small;
