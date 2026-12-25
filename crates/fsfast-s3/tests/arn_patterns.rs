//! `split_path` against s3fs's own ARN patterns.
//!
//! The expected values of the fixed cases were printed by Python 3.13 with
//! the patterns of `s3fs/core.py`, `_find_bucket_key`; the property tests
//! compare with the `regex` crate, which the matchers in `src/arn.rs`
//! replaced.

use std::cell::Cell;
use std::hint::black_box;
use std::time::Instant;

use fsfast_s3::path::{S3Path, split_path, strip_protocol};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use regex::Regex;

/// `split_path` as it was, on `regex`.
struct Oracle([Regex; 4]);

impl Oracle {
    fn new() -> Self {
        Self([
            r"^(?P<bucket>arn:(aws).*:s3:[a-z\-0-9]*:[0-9]{12}:accesspoint[:/][^/]+)/?(?P<key>.*)$",
            r"^(?P<bucket>arn:(aws).*:s3-outposts:[a-z\-0-9]+:[0-9]{12}:outpost[/:][a-zA-Z0-9\-]{1,63}[/:](bucket|accesspoint)[/:][a-zA-Z0-9\-]{1,63})[/:]?(?P<key>.*)$",
            r"^(?P<bucket>arn:(aws).*:s3-outposts:[a-z\-0-9]+:[0-9]{12}:outpost[/:][a-zA-Z0-9\-]{1,63}[/:]bucket[/:][a-zA-Z0-9\-]{1,63})[/:]?(?P<key>.*)$",
            r"^(?P<bucket>arn:(aws).*:s3-object-lambda:[a-z\-0-9]+:[0-9]{12}:accesspoint[/:][a-zA-Z0-9\-]{1,63})[/:]?(?P<key>.*)$",
        ]
        .map(|r| Regex::new(r).unwrap()))
    }

    /// The number of the pattern that matches, bucket and key.
    fn arn(&self, path: &str) -> Option<(usize, String, String)> {
        if !path.starts_with("arn:") {
            return None;
        }
        self.0.iter().enumerate().find_map(|(i, re)| {
            let c = re.captures(path)?;
            Some((i + 1, c["bucket"].to_owned(), c["key"].to_owned()))
        })
    }

    fn split_path(&self, path: &str, version_aware: bool) -> S3Path {
        let trail = &path[path.trim_end_matches('/').len()..];
        let stripped = strip_protocol(path);
        let p = stripped.trim_start_matches('/');
        let Some((bucket, rest)) = p.split_once('/') else {
            return S3Path {
                bucket: p.to_owned(),
                key: String::new(),
                version_id: None,
            };
        };
        let (bucket, rest) = match self.arn(p) {
            Some((_, bucket, key)) => (bucket, key),
            None => (bucket.to_owned(), rest.to_owned()),
        };
        let (key, version) = rest.split_once("?versionId=").unwrap_or((&rest, ""));
        S3Path {
            bucket,
            key: key.to_owned() + trail,
            version_id: (version_aware && !version.is_empty()).then(|| version.to_owned()),
        }
    }
}

/// A path, and the bucket and key `_find_bucket_key(path)` gives.
#[rustfmt::skip]
const PATHS: &[(&str, &str, &str)] = &[
    ("arn:aws:s3:us-west-2:123456789012:accesspoint/my-ap/some/key.txt", "arn:aws:s3:us-west-2:123456789012:accesspoint/my-ap", "some/key.txt"),
    ("arn:aws:s3:us-west-2:123456789012:accesspoint:my-ap/key", "arn:aws:s3:us-west-2:123456789012:accesspoint:my-ap", "key"),
    ("arn:aws:s3:r:123456789012:accesspoint:my-ap:x/key", "arn:aws:s3:r:123456789012:accesspoint:my-ap:x", "key"),
    ("arn:aws-us-gov:s3:r:123456789012:accesspoint/ap/k", "arn:aws-us-gov:s3:r:123456789012:accesspoint/ap", "k"),
    ("arn:aws/x:s3:r:123456789012:accesspoint/ap/k", "arn:aws/x:s3:r:123456789012:accesspoint/ap", "k"),
    ("arn:aws:s3::123456789012:accesspoint/mrap.x/k", "arn:aws:s3::123456789012:accesspoint/mrap.x", "k"),
    ("arn:aws:s3:R:123456789012:accesspoint/ap/k", "arn:aws:s3:R:123456789012:accesspoint", "ap/k"),
    ("arn:aws:s3:r:23456789012:accesspoint/ap/k", "arn:aws:s3:r:23456789012:accesspoint", "ap/k"),
    ("arn:aws:s3:r:1234567890120:accesspoint/ap/k", "arn:aws:s3:r:1234567890120:accesspoint", "ap/k"),
    ("arn:aws:s3:r:23456789012x:accesspoint/ap/k", "arn:aws:s3:r:23456789012x:accesspoint", "ap/k"),
    ("arn:aws:s3:r:123456789012:accesspoint//k", "arn:aws:s3:r:123456789012:accesspoint", "/k"),
    ("arn:aws:s3:r:123456789012:accesspoint/ap//k", "arn:aws:s3:r:123456789012:accesspoint/ap", "/k"),
    ("arn:aws:s3:r:123456789012:accesspointx/ap/k", "arn:aws:s3:r:123456789012:accesspointx", "ap/k"),
    ("arn:aws:s3:r:123456789012:accesspoint/a\u{e9} b/k\u{e9}", "arn:aws:s3:r:123456789012:accesspoint/a\u{e9} b", "k\u{e9}"),
    ("arn:aws:s3:r:123456789012:accesspoint/ap", "arn:aws:s3:r:123456789012:accesspoint/ap", ""),
    ("arn:aws:s3:::b/k", "arn:aws:s3:::b", "k"),
    ("arn:gcp:s3:r:123456789012:accesspoint/ap/k", "arn:gcp:s3:r:123456789012:accesspoint", "ap/k"),
    ("ARN:aws:s3:r:123456789012:accesspoint/ap/k", "ARN:aws:s3:r:123456789012:accesspoint", "ap/k"),
    ("xarn:aws:s3:r:123456789012:accesspoint/ap/k", "xarn:aws:s3:r:123456789012:accesspoint", "ap/k"),
    ("arn:awsx/k", "arn:awsx", "k"),
    ("arn:/k", "arn:", "k"),
    ("arn:aws:s3:r:123456789012:accesspoint/a/k:s3:q:123456789012:accesspoint/b/l", "arn:aws:s3:r:123456789012:accesspoint/a/k:s3:q:123456789012:accesspoint/b", "l"),
    ("arn:aws:s3:r:123456789012:accesspoint/a/k:s3:q:123456789012:accesspoint//l", "arn:aws:s3:r:123456789012:accesspoint/a", "k:s3:q:123456789012:accesspoint//l"),
    ("arn:aws:s3:s3:r:123456789012:accesspoint/ap/k", "arn:aws:s3:s3:r:123456789012:accesspoint/ap", "k"),
    ("arn:aws:s3:s3:123456789012:accesspoint/ap/k", "arn:aws:s3:s3:123456789012:accesspoint/ap", "k"),
    ("arn:aws:s3:r:123456789012:accesspoint/ap/a\nb", "arn:aws:s3:r:123456789012:accesspoint", "ap/a\nb"),
    ("arn:aws:s3:r:123456789012:accesspoint/a\np/k", "arn:aws:s3:r:123456789012:accesspoint/a\np", "k"),
    ("arn:aws:s3:r:123456789012:accesspoint/\n/k", "arn:aws:s3:r:123456789012:accesspoint/\n", "k"),
    ("arn:aws\n:s3:r:123456789012:accesspoint/ap/k", "arn:aws\n:s3:r:123456789012:accesspoint", "ap/k"),
    ("arn:aws:s3:r:123456789012:accesspoint/ap/k\u{2028}\u{d}\u{85}", "arn:aws:s3:r:123456789012:accesspoint/ap", "k\u{2028}\u{d}\u{85}"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op-1/accesspoint/ap/k/l", "arn:aws:s3-outposts:r:123456789012:outpost/op-1/accesspoint/ap", "k/l"),
    ("arn:aws:s3-outposts:r:123456789012:outpost:op-1:bucket:b1:k/l", "arn:aws:s3-outposts:r:123456789012:outpost:op-1:bucket:b1", "k/l"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/b//k", "arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/b", "/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/b.c/k", "arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/b", ".c/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/other/b/k", "arn:aws:s3-outposts:r:123456789012:outpost", "op/other/b/k"),
    ("arn:aws:s3-outposts::123456789012:outpost/op/bucket/b/k", "arn:aws:s3-outposts::123456789012:outpost", "op/bucket/b/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/bucket//k", "arn:aws:s3-outposts:r:123456789012:outpost", "op/bucket//k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost//bucket/b/k", "arn:aws:s3-outposts:r:123456789012:outpost", "/bucket/b/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bucket/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/k", "arn:aws:s3-outposts:r:123456789012:outpost/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bucket/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bucket/b/k", "arn:aws:s3-outposts:r:123456789012:outpost", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bucket/b/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/k", "arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "aa/k"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/op/bucket/b/k\nl", "arn:aws:s3-outposts:r:123456789012:outpost", "op/bucket/b/k\nl"),
    ("arn:aws:s3-outposts:r:123456789012:outpost/a/bucket/b:s3-outposts:q:123456789012:outpost/c/bucket/d/k", "arn:aws:s3-outposts:r:123456789012:outpost/a/bucket/b:s3-outposts:q:123456789012:outpost/c/bucket/d", "k"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint/ol/k/l", "arn:aws:s3-object-lambda:r:123456789012:accesspoint/ol", "k/l"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint:ol:k/l", "arn:aws:s3-object-lambda:r:123456789012:accesspoint:ol", "k/l"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint/o_l/k", "arn:aws:s3-object-lambda:r:123456789012:accesspoint/o", "_l/k"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint/my.ol/k", "arn:aws:s3-object-lambda:r:123456789012:accesspoint/my", ".ol/k"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabc/k", "arn:aws:s3-object-lambda:r:123456789012:accesspoint/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "bc/k"),
    ("arn:aws:s3-object-lambda::123456789012:accesspoint/ol/k", "arn:aws:s3-object-lambda::123456789012:accesspoint", "ol/k"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint//k", "arn:aws:s3-object-lambda:r:123456789012:accesspoint", "/k"),
    ("arn:aws:s3-object-lambda:r:123456789012:accesspoint/ol/k\nl", "arn:aws:s3-object-lambda:r:123456789012:accesspoint", "ol/k\nl"),
    ("arn:aws:s3:r:123456789012:accesspoint/ap/x:s3-object-lambda:r:123456789012:accesspoint/ol/k", "arn:aws:s3:r:123456789012:accesspoint/ap", "x:s3-object-lambda:r:123456789012:accesspoint/ol/k"),
];

// spec: none
// Source: s3fs 2026.9.0, core.py:509-547 (`_find_bucket_key`), run by Python.
#[test]
fn buckets_and_keys_are_pythons() {
    let oracle = Oracle::new();
    for &(path, bucket, key) in PATHS {
        let got = split_path(path, false);
        assert_eq!((&*got.bucket, &*got.key), (bucket, key), "{path:?}");
        assert_eq!(got, oracle.split_path(path, false), "oracle: {path:?}");
    }
}

// spec: none
// Source: s3fs 2026.9.0, core.py:516-534, and what fsfast did before.
// Python's `$` also matches before a line feed that ends the text, so s3fs
// finds the access point here and drops the line feed from the key. fsfast
// has always split such a path at its first `/`; pinned so that a change is
// a decision.
#[test]
fn a_final_line_feed_hides_the_arn() {
    let path = "arn:aws:s3:r:123456789012:accesspoint/ap/k\n";
    let got = split_path(path, false);
    assert_eq!(got.bucket, "arn:aws:s3:r:123456789012:accesspoint");
    assert_eq!(got.key, "ap/k\n");
    assert_eq!(got, Oracle::new().split_path(path, false));
}

/// ARNs of every kind, right or nearly so, and ordinary paths.
fn path() -> impl Strategy<Value = String> {
    let sep = || prop_oneof![12 => Just("/"), 12 => Just(":"), 1 => Just("")];
    let name = || {
        prop_oneof![
            16 => "[a-zA-Z0-9-]{1,5}",
            2 => "[a-z]{62,65}",
            1 => "a[._é\n]b",
            1 => "",
        ]
    };
    let service = prop::sample::select(vec![
        ":s3:",
        ":s3-outposts:",
        ":s3-outposts:",
        ":s3-object-lambda:",
    ]);
    let region = prop_oneof![19 => "(us-east-1|eu-west-1|r)", 1 => "(|R|s3|a:b)"];
    let account = prop_oneof![19 => Just("123456789012".to_owned()), 1 => "[0-9x]{11,13}"];
    let access_point = (sep(), name())
        .prop_map(|(s, n)| format!("accesspoint{s}{n}"))
        .boxed();
    let outpost = (
        sep(),
        name(),
        sep(),
        prop::sample::select(vec![
            "bucket",
            "bucket",
            "bucket",
            "accesspoint",
            "accesspoint",
            "accesspoint",
            "other",
        ]),
        sep(),
        name(),
    )
        .prop_map(|(a, op, b, kind, c, n)| format!("outpost{a}{op}{b}{kind}{c}{n}"))
        .boxed();
    let one = (service, region, account).prop_flat_map(move |(service, region, account)| {
        // Now and then the resource of another service.
        let resource = if service == ":s3-outposts:" {
            prop_oneof![12 => outpost.clone(), 1 => access_point.clone()]
        } else {
            prop_oneof![12 => access_point.clone(), 1 => outpost.clone()]
        };
        resource.prop_map(move |r| format!("{service}{region}:{account}:{r}"))
    });
    let key = "(|[/:]|[/:][a-z/:]{0,6}|/[a-z]{1,3}|/k\n|/dir/é \\?versionId=v1|/)";
    let arn = (
        prop::sample::select(vec![
            "arn:aws",
            "arn:aws",
            "arn:aws",
            "arn:aws",
            "arn:aws",
            "arn:aws",
            "arn:aws-cn",
            "arn:aws-cn",
            "arn:aw",
            "arn:aws\n",
        ]),
        prop::collection::vec((one, key), 1..3),
    )
        .prop_map(|(head, parts)| {
            let parts: String = parts.iter().map(|(a, k)| format!("{a}{k}")).collect();
            format!("{head}{parts}")
        });
    let paths = prop_oneof![
        9 => arn,
        1 => "(s3://|s3a://|/|)[a-z.-]{0,5}(/[a-z:]{0,4}){0,3}(\\?versionId=[a-z]{0,2})?/{0,2}",
    ];
    let c = prop::sample::select("a:/-0s3\né.".chars().collect::<Vec<_>>());
    let edits = prop::collection::vec((any::<prop::sample::Index>(), 0u8..3, c), 0..2);
    (paths, edits).prop_map(|(path, edits)| {
        let mut chars: Vec<char> = path.chars().collect();
        for (index, kind, c) in edits {
            let at = index.index(chars.len() + 1);
            match kind {
                0 => chars.insert(at, c),
                1 if at < chars.len() => chars[at] = c,
                _ if at < chars.len() => drop(chars.remove(at)),
                _ => {}
            }
        }
        chars.into_iter().collect()
    })
}

// spec: none
// Source: s3fs 2026.9.0, core.py:516-534, through the `regex` crate (plan
// decision D4).
#[test]
fn paths_split_as_the_patterns_split_them() {
    const CASES: u32 = 10_000;
    let oracle = Oracle::new();
    let matched = [const { Cell::new(0u32) }; 5];
    let config = Config {
        cases: CASES,
        failure_persistence: None,
        ..Config::default()
    };
    TestRunner::new(config)
        .run(&path(), |path| {
            for version_aware in [false, true] {
                prop_assert_eq!(
                    split_path(&path, version_aware),
                    oracle.split_path(&path, version_aware),
                    "{:?}",
                    path
                );
            }
            let stripped = strip_protocol(&path);
            let pattern = oracle
                .arn(stripped.trim_start_matches('/'))
                .map_or(0, |(pattern, ..)| pattern);
            matched[pattern].set(matched[pattern].get() + 1);
            Ok(())
        })
        .unwrap();
    let counts = matched.map(Cell::into_inner);
    println!("no pattern, 1, 2, 3, 4: {counts:?} of {CASES}");
    // Comparing paths no pattern matches would prove little.
    for pattern in [1, 2, 4] {
        assert!(counts[pattern] > CASES / 20, "{counts:?}");
    }
    assert!(counts[0] < CASES * 3 / 4, "{counts:?}");
    // Why `src/arn.rs` leaves out the third pattern.
    assert_eq!(counts[3], 0);
}

#[test]
#[ignore = "a measurement; run in release with --nocapture"]
fn throughput() {
    const CALLS: u32 = 20_000;
    let oracle = Oracle::new();
    let long = format!(
        "arn:aws:s3:us-west-2:123456789012:accesspoint/my-ap/{}",
        "year=2026/".repeat(90)
    );
    for (name, path) in [
        ("bucket/key", "my-bucket/warehouse/table/part-00042.parquet"),
        (
            "s3://bucket/key",
            "s3://my-bucket/warehouse/table/part-00042.parquet",
        ),
        (
            "access point",
            "arn:aws:s3:us-west-2:123456789012:accesspoint/my-ap/some/key.txt",
        ),
        ("access point, 0.9 KB key", &long),
        (
            "outposts",
            "arn:aws:s3-outposts:us-west-2:123456789012:outpost/op-1/accesspoint/ap/some/key.txt",
        ),
        (
            "object lambda",
            "arn:aws:s3-object-lambda:us-west-2:123456789012:accesspoint/ol/some/key.txt",
        ),
        ("other ARN", "arn:aws:s3:::my-bucket/some/key.txt"),
    ] {
        let time = |f: &dyn Fn(&str) -> S3Path| {
            let start = Instant::now();
            for _ in 0..CALLS {
                black_box(f(black_box(path)));
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(CALLS)
        };
        let mut times = [Vec::new(), Vec::new()];
        for _ in 0..15 {
            times[0].push(time(&|p| split_path(p, false)));
            times[1].push(time(&|p| oracle.split_path(p, false)));
        }
        for (who, mut t) in ["ours", "regex"].into_iter().zip(times) {
            t.sort_by(f64::total_cmp);
            println!(
                "{name:<26} {who:<6} {:7.0} ns ({:.0} to {:.0})",
                t[7], t[0], t[14]
            );
        }
    }
}
