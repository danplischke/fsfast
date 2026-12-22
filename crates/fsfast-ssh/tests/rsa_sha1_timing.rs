//! The cost of one `ssh-rsa` (SHA-1) signature, made by our own RSA code,
//! next to an `rsa-sha2-256` signature of aws-lc-rs with the same key.
//! Not a gate (timings are noise on shared machines; CLAUDE.md, "Resource
//! accounting"): run by hand with
//!
//! ```text
//! cargo test --release -p fsfast-ssh --test rsa_sha1_timing -- --ignored --nocapture
//! ```

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod keys_common;

use std::time::{Duration, Instant};

fn median(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[0])
}

// spec: none
// A measurement, not an expectation: prints the median and the minimum
// time of one signature over 600 bytes (the size of the data of a
// publickey request) per key size and algorithm.
#[test]
#[ignore = "a measurement; run by hand in a release build"]
fn time_one_signature_per_key_size() {
    const RUNS: usize = 51;
    let data = [0x5a_u8; 600];
    for name in ["openssh_rsa_2048", "openssh_rsa_3072", "openssh_rsa_4096"] {
        let key = keys_common::load(name);
        // Once before the clock starts: caches and lazy tables.
        key.sign_ssh_rsa_sha1(&data).unwrap();
        key.sign("rsa-sha2-256", &data).unwrap();
        let mut ours = Vec::new();
        let mut theirs = Vec::new();
        for _ in 0..RUNS {
            let start = Instant::now();
            let signature = key.sign_ssh_rsa_sha1(&data).unwrap();
            ours.push(start.elapsed());
            assert!(signature.len() > 256);
            let start = Instant::now();
            let signature = key.sign("rsa-sha2-256", &data).unwrap();
            theirs.push(start.elapsed());
            assert!(signature.len() > 256);
        }
        let (ours, ours_min) = median(ours);
        let (theirs, theirs_min) = median(theirs);
        println!(
            "{name}: ssh-rsa (own code) median {ours:?} min {ours_min:?}; \
             rsa-sha2-256 (aws-lc-rs) median {theirs:?} min {theirs_min:?}; \
             ratio {:.1}; {RUNS} runs each",
            ours.as_secs_f64() / theirs.as_secs_f64()
        );
    }
}
