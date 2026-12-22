//! Speed against the replaced crates. Not a gate (timings are noise on a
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

use fsfast_text::{base64 as text64, date, hex as text_hex, percent};

const RUNS: usize = 15;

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
