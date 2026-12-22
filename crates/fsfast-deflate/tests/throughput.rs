//! Throughput and ratio against flate2 with its default backend
//! (miniz_oxide, pure Rust). Not a gate (timings are noise on a shared
//! machine): run it by hand and quote the output with machine, profile
//! and number of runs. The harness is `tests/bench/mod.rs`; stronger
//! competitors that are not dependencies of the repository (zlib-rs,
//! libdeflate) are measured with the same harness from a scratch project,
//! see `docs/BENCHMARKS.md`.
//!
//! ```sh
//! cargo test -p fsfast-deflate --release --test throughput -- --ignored --nocapture
//! ```
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod bench;

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn throughput_against_flate2() {
    bench::run(&[&bench::Ours, &bench::Flate2("flate2-miniz_oxide")]);
}
