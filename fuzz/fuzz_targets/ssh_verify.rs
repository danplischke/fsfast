#![no_main]
//! libFuzzer entry for `ssh_verify` (see `fsfast_fuzz_targets` for the oracles).

fsfast_fuzz_targets::install_counting_allocator!();

libfuzzer_sys::fuzz_target!(|data: &[u8]| fsfast_fuzz_targets::target("ssh_verify").unwrap()(data));
