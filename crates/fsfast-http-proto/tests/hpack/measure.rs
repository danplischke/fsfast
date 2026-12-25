//! Timings of a typical response header block. Not a gate; run with
//! `cargo test --release -p fsfast-http-proto --test hpack -- --ignored
//! --nocapture`.

use std::hint::black_box;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::hpack::{Decoder, Encoder, FieldRef};

/// An S3 `GetObject` range response, as a server might send it.
const RESPONSE: [(&str, &str); 12] = [
    (":status", "206"),
    (
        "x-amz-id-2",
        "Gv6FZ0Lr0mYQqk1m1b1x8m0JcXn8vQd5QyqkB8tq0Zk3Nq5w1bQn3r7o0c0ZpV8m5eY2l9Jf4sA=",
    ),
    ("x-amz-request-id", "7Q3K1M9D2V8XH4TZ"),
    ("date", "Fri, 25 Dec 2026 12:34:56 GMT"),
    ("last-modified", "Mon, 21 Dec 2026 08:15:30 GMT"),
    ("etag", "\"9b2cf535f27731c974343645a3985328-12\""),
    ("x-amz-server-side-encryption", "AES256"),
    ("accept-ranges", "bytes"),
    ("content-range", "bytes 0-8388607/104857600"),
    ("content-type", "binary/octet-stream"),
    ("content-length", "8388608"),
    ("server", "AmazonS3"),
];

fn best(mut run: impl FnMut()) -> f64 {
    const TIMES: u32 = 200_000;
    (0..7)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..TIMES {
                run();
            }
            start.elapsed().as_nanos() as f64 / f64::from(TIMES)
        })
        .fold(f64::MAX, f64::min)
}

// spec: none
// A measurement, not a check.
#[test]
#[ignore = "a measurement"]
fn timings() {
    let fields: Vec<_> = RESPONSE
        .iter()
        .map(|(n, v)| FieldRef::new(n.as_bytes(), v.as_bytes()))
        .collect();
    let block_of = |encoder: &mut Encoder| {
        let mut out = BytesMut::new();
        encoder.encode(fields.iter().copied(), &mut out);
        out.freeze()
    };
    let mut encoder = Encoder::new();
    let first = block_of(&mut encoder);
    let later = block_of(&mut encoder);
    let decode = |decoder: &mut Decoder, block: &Bytes| {
        let mut n = 0;
        decoder
            .decode(block, |f| {
                n += f.name.len() + f.value.len();
                black_box(&f);
            })
            .unwrap();
        black_box(n);
    };
    let octets: usize = RESPONSE.iter().map(|(n, v)| n.len() + v.len()).sum();
    println!(
        "{} fields, {octets} octets; first block {}, later {}",
        RESPONSE.len(),
        first.len(),
        later.len()
    );
    let ns = best(|| decode(&mut Decoder::new(), black_box(&first)));
    println!("decode first block, new decoder: {ns:.0} ns");
    let mut decoder = Decoder::new();
    decode(&mut decoder, &first);
    let ns = best(|| decode(&mut decoder, black_box(&later)));
    println!("decode later block: {ns:.0} ns");
    let mut out = BytesMut::with_capacity(4096);
    let ns = best(|| {
        out.clear();
        Encoder::new().encode(black_box(&fields).iter().copied(), &mut out);
        black_box(&out);
    });
    println!("encode first block, new encoder: {ns:.0} ns");
    let ns = best(|| {
        out.clear();
        encoder.encode(black_box(&fields).iter().copied(), &mut out);
        black_box(&out);
    });
    println!("encode later block: {ns:.0} ns");
    // For the comparison with another decoder outside this crate.
    for (name, block) in [("first", &first), ("later", &later)] {
        let hex: String = block.iter().map(|b| format!("{b:02x}")).collect();
        println!("{name} block: {hex}");
    }
}
