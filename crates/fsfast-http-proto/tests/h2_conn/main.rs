//! H4 to H17 and I1 to I13 of docs/phases/http-client-plan.md against the
//! connection state machine, without I/O.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod support;
mod wire;

mod connection;
mod differential;
mod flow;
mod interop;
mod limits;
mod messages;
mod streams;
