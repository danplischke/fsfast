#![no_main]
//! libFuzzer entry for `hpack_decode` (see `fsfast_fuzz_targets` for the oracles).

fsfast_fuzz_targets::install_counting_allocator!();

libfuzzer_sys::fuzz_target!(|data: &[u8]| fsfast_fuzz_targets::target("hpack_decode").unwrap()(data));
