//! Speed against the replaced crates, and for base64 also against the SIMD
//! engine of the `base64` crate, the strongest competitor (its `STANDARD`
//! engine is scalar). Not a gate (timings are noise on a
//! shared machine): run it by hand and quote the output with machine, load
//! and number of runs.
//!
//! ```sh
//! cargo test -p fsfast-text --release --test throughput -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::hint::black_box;
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as OLD64;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use fsfast_text::{base64 as text64, crc32c, date, hex as text_hex, json, percent};

mod common;

const RUNS: usize = 15;

/// The `base64` crate's engine that picks AVX2 or NEON at run time.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
))]
fn against_simd(name: &str, iters: u32, data: &[u8], text: &str) {
    let simd = base64::engine::Simd::standard(base64::engine::general_purpose::PAD);
    compare(
        &format!("base64 encode {name} vs SIMD"),
        iters,
        || drop(black_box(text64::STANDARD.encode(black_box(data)))),
        || drop(black_box(simd.encode(black_box(data)))),
    );
    compare(
        &format!("base64 decode {name} vs SIMD"),
        iters,
        || drop(black_box(text64::STANDARD.decode(black_box(text)))),
        || drop(black_box(simd.decode(black_box(text)))),
    );
}

/// The crate has no SIMD engine for this target.
#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
)))]
fn against_simd(_: &str, _: u32, _: &[u8], _: &str) {}

/// Alternating runs of the two closures, `iters` calls each; prints the
/// medians per call.
fn compare(name: &str, iters: u32, mut ours: impl FnMut(), mut old: impl FnMut()) {
    let time = |f: &mut dyn FnMut()| {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        t.elapsed().as_secs_f64() * 1e9 / f64::from(iters)
    };
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..RUNS {
        a.push(time(&mut ours));
        b.push(time(&mut old));
    }
    a.sort_by(f64::total_cmp);
    b.sort_by(f64::total_cmp);
    let (a, b) = (a[RUNS / 2], b[RUNS / 2]);
    println!(
        "{name:<34} ours {a:>11.1} ns  old {b:>11.1} ns  old/ours {:.2}",
        b / a
    );
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn against_the_replaced_crates() {
    const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    const PATH: &AsciiSet = &QUOTE.remove(b'/');
    let big: Vec<u8> = (0..1u32 << 20)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    for (name, n, iters) in [
        ("16 B (MD5)", 16, 200_000),
        ("32 B (HMAC)", 32, 200_000),
        ("1 MiB", 1 << 20, 40),
    ] {
        let data = &big[..n];
        let text = OLD64.encode(data);
        compare(
            &format!("base64 encode {name}"),
            iters,
            || drop(black_box(text64::STANDARD.encode(black_box(data)))),
            || drop(black_box(OLD64.encode(black_box(data)))),
        );
        compare(
            &format!("base64 decode {name}"),
            iters,
            || drop(black_box(text64::STANDARD.decode(black_box(&text)))),
            || drop(black_box(OLD64.decode(black_box(&text)))),
        );
        against_simd(name, iters, data, &text);
    }
    let digest = &big[..32];
    let digits = hex::encode(digest);
    compare(
        "hex encode 32 B",
        200_000,
        || drop(black_box(text_hex::encode(black_box(digest)))),
        || drop(black_box(hex::encode(black_box(digest)))),
    );
    compare(
        "hex decode 32 B",
        200_000,
        || drop(black_box(text_hex::decode(black_box(&digits)))),
        || drop(black_box(hex::decode(black_box(&digits)))),
    );
    for (name, key) in [
        (
            "plain key",
            "warehouse/events/year=2026/month=12/part-00042.snappy.parquet".replace('=', "-"),
        ),
        (
            "hive key",
            "warehouse/events/year=2026/month=12/part-00042.snappy.parquet".to_owned(),
        ),
        (
            "UTF-8 key",
            "Berichte/\u{dc}bersicht M\u{e4}rz 2026 (final)/Stra\u{df}e & Hof.csv".to_owned(),
        ),
    ] {
        let key = key.as_str();
        compare(
            &format!("percent encode, {name}"),
            100_000,
            || drop(black_box(percent::encode_path(black_box(key)).into_owned())),
            || {
                drop(black_box(
                    utf8_percent_encode(black_box(key), PATH).to_string(),
                ))
            },
        );
        let escaped = percent::encode(key).into_owned();
        compare(
            &format!("percent decode, {name}"),
            100_000,
            || {
                drop(black_box(
                    percent::decode_form_lossy(black_box(&escaped)).into_owned(),
                ))
            },
            || {
                let plus = black_box(&escaped).replace('+', " ");
                drop(black_box(
                    percent_decode_str(&plus).decode_utf8_lossy().into_owned(),
                ));
            },
        );
    }
    let t = UNIX_EPOCH + Duration::from_secs(1_780_272_123);
    let text = httpdate::fmt_http_date(t);
    compare(
        "date format",
        200_000,
        || drop(black_box(date::format_http_date(black_box(t)))),
        || drop(black_box(httpdate::fmt_http_date(black_box(t)))),
    );
    compare(
        "date parse (IMF-fixdate)",
        200_000,
        || {
            let _ = black_box(date::parse_http_date(black_box(&text), || unreachable!()));
        },
        || {
            let _ = black_box(httpdate::parse_http_date(black_box(&text)));
        },
    );
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn crc32c_against_the_replaced_crate() {
    let data: Vec<u8> = (0..(16u32 << 20) + 1)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    // An odd address too: the bytes of an HTTP body start anywhere.
    for offset in [0, 1] {
        for (name, len, iters) in [
            ("64 B", 64, 500_000),
            ("1 KiB", 1 << 10, 100_000),
            ("64 KiB", 64 << 10, 4_000),
            ("1 MiB", 1 << 20, 250),
            ("16 MiB", 16 << 20, 16),
        ] {
            let data = &data[offset..offset + len];
            compare(
                &format!("crc32c {name}, offset {offset}"),
                iters,
                || {
                    black_box(crc32c::checksum(black_box(data)));
                },
                || {
                    black_box(::crc32c::crc32c(black_box(data)));
                },
            );
        }
    }
    compare(
        "crc32c combine, 8 MiB",
        2_000,
        || {
            black_box(crc32c::combine(black_box(1), black_box(2), 8 << 20));
        },
        || {
            black_box(::crc32c::crc32c_combine(
                black_box(1),
                black_box(2),
                8 << 20,
            ));
        },
    );
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn json_against_the_replaced_crate() {
    let page = common::gcs_page(1_000);
    let small = r#"{"access_token":"ya29.a0AfH6SMBx","expires_in":3599,"token_type":"Bearer"}"#;
    let list = |f: &dyn Fn(u64) -> String| {
        let items: Vec<String> = (1..=400).map(f).collect();
        format!("[{}]", items.join(","))
    };
    let integers = list(&|i| (i * i * 104_729).to_string());
    let floats = list(&|i| format!("{:?}", (i as f64).sqrt() * 1e3));
    let compact = json::to_string(&json::from_str(&page).unwrap());
    println!(
        "page: {} bytes, {} without whitespace",
        page.len(),
        compact.len()
    );
    for (name, text, iters) in [
        ("page of 1,000 objects", page.as_str(), 10),
        ("the same, compact", compact.as_str(), 10),
        ("token response", small, 100_000),
        ("400 integers", integers.as_str(), 1_000),
        ("400 floats", floats.as_str(), 1_000),
    ] {
        let ours = json::from_str(text).unwrap();
        let old: serde_json::Value = serde_json::from_str(text).unwrap();
        compare(
            &format!("json parse, {name}"),
            iters,
            || drop(black_box(json::from_slice(black_box(text.as_bytes())))),
            || {
                drop(black_box(serde_json::from_slice::<serde_json::Value>(
                    black_box(text.as_bytes()),
                )))
            },
        );
        compare(
            &format!("json write, {name}"),
            iters,
            || drop(black_box(json::to_vec(black_box(&ours)))),
            || drop(black_box(serde_json::to_vec(black_box(&old)))),
        );
    }
}
