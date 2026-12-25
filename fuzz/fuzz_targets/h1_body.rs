#![no_main]
//! libFuzzer entry for `h1_body` (see `fsfast_fuzz_targets` for the oracles).

fsfast_fuzz_targets::install_counting_allocator!();

libfuzzer_sys::fuzz_target!(|data: &[u8]| fsfast_fuzz_targets::target("h1_body").unwrap()(data));
