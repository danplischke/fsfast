//! What today's client (reqwest 0.13.5) does on the wire, recorded before
//! any code of our own client exists: tests A1 to A12 of
//! `docs/phases/http-client-plan.md`, section 4.A.
//!
//! These are observations, not requirements. Where a test states a value
//! that no specification asks for, it was read off a run on 2026-12-22, and
//! the new client is compared with it (section 4.K of the plan). A test that
//! fails after a dependency update has found a change of behaviour: look at
//! it before writing the new value down.
//!
//! The peers are scripted (`peer`, `h2`): raw sockets and rustls servers
//! that send exact octets. No test depends on how fast the machine is.

#[path = "../common/mod.rs"]
mod common;

mod children;
mod connections;
mod fields;
mod h2;
mod interpretation;
mod limits;
mod peer;
mod transcripts;
mod tunnel;
