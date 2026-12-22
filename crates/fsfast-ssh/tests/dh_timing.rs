//! The cost of one exponentiation per group. Not a gate (timings are noise
//! on shared machines; CLAUDE.md, "Resource accounting"): run by hand with
//!
//! ```text
//! cargo test --release -p fsfast-ssh --test dh_timing -- --ignored --nocapture
//! ```

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::time::Instant;

use fsfast_ssh::bignum::mod_exp;
use fsfast_ssh::kex::dh::{GROUP14, GROUP16, GROUP18, exponent_bits};

// spec: none
// A measurement, not an expectation: prints the median time of g^x mod p
// with the exponent length a client uses (512 bits for 256 bits of key
// material) and with a full-length exponent.
#[test]
#[ignore = "a measurement; run by hand in a release build"]
fn time_one_exponentiation_per_group() {
    for (name, group) in [
        ("group14", &GROUP14),
        ("group16", &GROUP16),
        ("group18", &GROUP18),
    ] {
        let short = exponent_bits(group.bits(), 256).unwrap() / 8;
        for (label, len) in [
            ("512-bit exponent", short),
            ("full exponent", group.p().len()),
        ] {
            let exponent: Vec<u8> = (0..len).map(|i| (i * 131 + 89) as u8 | 1).collect();
            let runs = if len > 512 { 5 } else { 21 };
            let mut times = Vec::new();
            for _ in 0..runs {
                let start = Instant::now();
                let out = mod_exp(group.g(), &exponent, group.p()).unwrap();
                times.push(start.elapsed());
                assert_eq!(out.len(), group.p().len());
            }
            times.sort();
            println!(
                "{name} {label}: median {:?} min {:?} of {runs} runs",
                times[runs / 2],
                times[0]
            );
        }
    }
}
