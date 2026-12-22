#![no_main]
//! libFuzzer entry for `text_codecs` (see `fsfast_fuzz_targets` for the oracles).

fsfast_fuzz_targets::install_counting_allocator!();

libfuzzer_sys::fuzz_target!(
    |data: &[u8]| fsfast_fuzz_targets::target("text_codecs").unwrap()(data)
);
